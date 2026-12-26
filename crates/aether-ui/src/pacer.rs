//! Shared frame pacer: one background thread posts `WM_AETHER_FRAME` to subscribed windows in
//! phase with the display's vertical blank, so animating surfaces stop owning ad-hoc `SetTimer`
//! loops.
//!
//! - Clock: a `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` waitable timer anchored to
//!   `DwmGetCompositionTimingInfo(NULL)` (`qpcVBlank` + refresh period), re-anchored every 250 ms.
//!   Never `timeBeginPeriod`, never DXGI / DComp.
//! - Rate per subscriber: `min(DWM rate, its monitor's dmDisplayFrequency, cap)`, where the cap is
//!   the [`RateCap`] (`Monitor` = 240) and at most 120 Hz for surfaces over 1 Mpx.
//! - Back-pressure: each subscriber has an in-flight `AtomicBool`; a frame is posted only after the
//!   previous one was [`receive`]d, so a busy or modal thread (`DoDragDrop`, `TrackPopupMenu`)
//!   never builds a backlog and resumes on the next vblank.
//! - Idle: with no live subscriber, or while [`paused`] (session locked / displays off), the
//!   thread parks on an event: 0 Hz, zero wakeups.
//!
//! Message layout: `wParam = token_id << 32 | frame (low 32 bits)`, `lParam` = [`FrameInfo::pack`].

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow, DEVMODEW, ENUM_CURRENT_SETTINGS, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetEvent, SetThreadPriority, SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, THREAD_PRIORITY_HIGHEST, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow, PostMessageW, WM_APP};

/// Posted to a subscribed window once per paced frame; decode with [`receive`] (which also
/// re-arms the subscription) or [`FrameInfo::unpack`].
pub const WM_AETHER_FRAME: u32 = WM_APP + 0x3A0;

/// Upper bound of a subscription's frame rate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum RateCap {
    /// The refresh rate of the window's monitor.
    #[default]
    Monitor,
    /// At most this many frames per second (also capped by the monitor).
    Max(u16),
}

impl RateCap {
    /// Cap for clients that redraw their whole surface every frame (bar, settings, launcher when a
    /// frame is not transform-only): 120 Hz. Transform-only reveals and small dirty frames keep
    /// [`RateCap::Monitor`].
    pub const FULL_REDRAW: RateCap = RateCap::Max(120);
    /// Dirty frames up to this many physical pixels may run at the monitor rate.
    pub const SMALL_DIRTY_PX: i64 = 64_000;

    /// The cap for a frame that redraws `dirty_px` physical pixels (`None` = transform only).
    pub fn for_frame(dirty_px: Option<i64>) -> RateCap {
        match dirty_px {
            Some(px) if px > Self::SMALL_DIRTY_PX => Self::FULL_REDRAW,
            _ => RateCap::Monitor,
        }
    }
}

/// One paced frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameInfo {
    /// Seconds since the previous frame delivered to this window.
    pub dt: f32,
    /// Effective pacing rate.
    pub hz: f32,
    /// Monotonic frame counter of this subscription.
    pub frame: u64,
}

impl FrameInfo {
    /// `(wParam, lParam)` of `WM_AETHER_FRAME`: frame counter; `dt` in µs (low 32 bits) and
    /// `hz * 100` (next 16 bits). The pacer ORs the token id into the high half of `wParam`.
    pub fn pack(&self) -> (usize, isize) {
        let dt_us = (self.dt.max(0.0) * 1e6).round().min(u32::MAX as f32) as u64;
        let hz_c = (self.hz.max(0.0) * 100.0).round().min(u16::MAX as f32) as u64;
        ((self.frame & FRAME_MASK) as usize, ((hz_c << 32) | dt_us) as isize)
    }

    pub fn unpack(wparam: usize, lparam: isize) -> Self {
        let lp = lparam as u64;
        Self {
            dt: (lp & 0xFFFF_FFFF) as f32 / 1e6,
            hz: ((lp >> 32) & 0xFFFF) as f32 / 100.0,
            frame: wparam as u64 & FRAME_MASK,
        }
    }
}

const FRAME_MASK: u64 = 0xFFFF_FFFF;

/// Subscription id carried in the high half of a `WM_AETHER_FRAME` `wParam`.
pub fn token_of(wparam: usize) -> u64 {
    (wparam as u64) >> 32
}

/// A live subscription; dropping it unsubscribes.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct FrameToken(u64);

impl FrameToken {
    pub fn id(&self) -> u64 {
        self.0
    }
}

impl Drop for FrameToken {
    fn drop(&mut self) {
        let removed = {
            let mut st = STATE.lock();
            let before = st.subs.len();
            st.subs.retain(|s| s.id != self.0);
            st.subs.len() != before
        };
        if removed {
            wake();
        }
    }
}

/// Default cap for [`RateCap::Monitor`].
const MONITOR_CAP_HZ: f32 = 240.0;
/// Cap for surfaces larger than [`BIG_SURFACE_PX`] physical pixels.
const BIG_SURFACE_HZ: f32 = 120.0;
const BIG_SURFACE_PX: i64 = 1_000_000;
/// Refresh rate assumed when DWM reports nonsense.
const FALLBACK_HZ: f32 = 60.0;
/// A `qpcVBlank` older than this many periods is extrapolated instead of trusted.
const STALE_PERIODS: i64 = 4;
/// An unacknowledged frame older than this is presumed lost and the guard re-armed.
const LOST_FRAME_SECS: f64 = 1.0;
/// How often the vblank phase and per-subscriber monitor rates are refreshed.
const REANCHOR_SECS: f64 = 0.25;
const PROBE_SECS: f64 = 1.0;

/// How long the parked thread stays before it ends (short in tests).
const PARK_MS: u32 = if cfg!(test) { 200 } else { 5_000 };

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static SESSION_LOCKED: AtomicBool = AtomicBool::new(false);
static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);
static WAKEUPS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static POSTED: AtomicU64 = AtomicU64::new(0);
static DISPLAY_HZ_C: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<State> = Mutex::new(State { subs: Vec::new() });
static THREAD: Mutex<Option<Handles>> = Mutex::new(None);

struct State {
    subs: Vec<Sub>,
}

struct Sub {
    id: u64,
    hwnd: isize,
    cap: RateCap,
    /// Physical size and monitor rate from the last probe.
    area_px: i64,
    monitor_hz: f32,
    probed_at: i64,
    in_flight: Arc<AtomicBool>,
    posted_at: i64,
    last_post: Option<i64>,
    next_due: Option<i64>,
    frame: u64,
    dead: bool,
}

impl Sub {
    fn hz(&self, display_hz: f32) -> f32 {
        effective_hz(display_hz, self.monitor_hz, self.cap, self.area_px)
    }
}

/// Wait handles of the pacing thread (raw values; kernel handles are thread-agnostic).
#[derive(Clone, Copy)]
struct Handles {
    wake: isize,
    timer: isize,
}

/// `min(display, monitor, cap)`, with surfaces over 1 Mpx held to 120 Hz. Pure.
pub fn effective_hz(display_hz: f32, monitor_hz: f32, cap: RateCap, area_px: i64) -> f32 {
    let display = valid_hz(display_hz).unwrap_or(FALLBACK_HZ);
    let monitor = valid_hz(monitor_hz).unwrap_or(display);
    let mut cap_hz = match cap {
        RateCap::Monitor => MONITOR_CAP_HZ,
        RateCap::Max(n) => f32::from(n.max(1)),
    };
    if area_px > BIG_SURFACE_PX {
        cap_hz = cap_hz.min(BIG_SURFACE_HZ);
    }
    display.min(monitor).min(cap_hz).max(1.0)
}

/// `Some(hz)` for a plausible refresh rate (`0` / `1` mean "hardware default" to GDI).
fn valid_hz(hz: f32) -> Option<f32> {
    (hz.is_finite() && (20.0..=1000.0).contains(&hz)).then_some(hz)
}

/// Vertical-blank grid in QPC ticks.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Vsync {
    /// A vblank at or before the query time.
    anchor: i64,
    period: i64,
    hz: f32,
    queried_at: i64,
    /// DWM's vblank was older than [`STALE_PERIODS`] and had to be extrapolated.
    stale: bool,
}

impl Vsync {
    /// Validates raw DWM timing: a zero ratio falls back to 60 Hz, an implausible period is
    /// derived from the rate, and a stale or future vblank is moved onto the grid near `now`.
    fn from_dwm(num: u32, den: u32, qpc_period: u64, qpc_vblank: u64, now: i64, freq: i64) -> Self {
        let freq = freq.max(1);
        let hz = if num == 0 || den == 0 { FALLBACK_HZ } else { num as f32 / den as f32 };
        let hz = valid_hz(hz).unwrap_or(FALLBACK_HZ);
        let derived = (freq as f64 / hz as f64).round() as i64;
        let period = i64::try_from(qpc_period).unwrap_or(0);
        let period = if (period - derived).abs() * 10 <= derived { period } else { derived }.max(1);
        let vblank = i64::try_from(qpc_vblank).unwrap_or(0);
        let (anchor, stale) = if vblank <= 0 {
            (now, true)
        } else if vblank > now {
            // Some drivers report the upcoming vblank.
            (vblank - ((vblank - now) / period + 1) * period, false)
        } else {
            let age = now - vblank;
            let stale = age > STALE_PERIODS * period;
            (vblank + (age / period) * period, stale)
        };
        Self { anchor, period, hz: freq as f32 / period as f32, queried_at: now, stale }
    }

    fn query(freq: i64) -> Self {
        let mut info = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
        // SAFETY: `info` is a sized local; a NULL window asks for the desktop composition timing.
        let ok = unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.is_ok();
        let now = qpc();
        let v = if ok {
            Self::from_dwm(
                info.rateRefresh.uiNumerator,
                info.rateRefresh.uiDenominator,
                info.qpcRefreshPeriod,
                info.qpcVBlank,
                now,
                freq,
            )
        } else {
            Self::from_dwm(0, 0, 0, 0, now, freq)
        };
        DISPLAY_HZ_C.store((v.hz * 100.0).round() as u64, Ordering::Relaxed);
        v
    }

    /// First vblank at or after `t`.
    fn at_or_after(&self, t: i64) -> i64 {
        let k = (t - self.anchor + self.period - 1).div_euclid(self.period);
        self.anchor + k * self.period
    }
}

// Declared directly: `windows` gates these behind features (`Win32_System_Performance`,
// `Win32_Security`) this crate does not enable.
#[link(name = "kernel32")]
extern "system" {
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
    fn CreateEventW(attrs: *const core::ffi::c_void, manual_reset: i32, initial: i32, name: *const u16) -> isize;
    fn CreateWaitableTimerExW(attrs: *const core::ffi::c_void, name: *const u16, flags: u32, access: u32) -> isize;
}

fn qpc() -> i64 {
    let mut v = 0i64;
    // SAFETY: writes one i64 into a local.
    unsafe {
        QueryPerformanceCounter(&mut v);
    }
    v
}

fn qpc_freq() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut v = 0i64;
        // SAFETY: writes one i64 into a local.
        unsafe {
            QueryPerformanceFrequency(&mut v);
        }
        v.max(1)
    })
}

/// `(physical area, monitor refresh rate)` of a window; `(0, 0.0)` when it is gone.
fn probe(hwnd: isize) -> (i64, f32) {
    let hwnd = HWND(hwnd as *mut _);
    if hwnd.is_invalid() {
        return (0, 0.0);
    }
    let mut rc = RECT::default();
    // SAFETY: plain queries on a possibly dead window, which only fail.
    unsafe {
        let area = if GetWindowRect(hwnd, &mut rc).is_ok() {
            i64::from((rc.right - rc.left).max(0)) * i64::from((rc.bottom - rc.top).max(0))
        } else {
            0
        };
        (area, monitor_hz(hwnd))
    }
}

/// `dmDisplayFrequency` of the monitor showing `hwnd`, cached per monitor for [`PROBE_SECS`].
fn monitor_hz(hwnd: HWND) -> f32 {
    static CACHE: Mutex<Vec<(isize, f32, i64)>> = Mutex::new(Vec::new());
    // SAFETY: monitor queries into sized locals.
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if mon.is_invalid() {
            return 0.0;
        }
        let now = qpc();
        let fresh = (PROBE_SECS * qpc_freq() as f64) as i64;
        if let Some(&(_, hz, _)) = CACHE.lock().iter().find(|(m, _, at)| *m == mon.0 as isize && now - at < fresh) {
            return hz;
        }
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(mon, (&raw mut mi).cast::<MONITORINFO>()).as_bool() {
            return 0.0;
        }
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let hz = if EnumDisplaySettingsW(windows::core::PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm)
            .as_bool()
        {
            dm.dmDisplayFrequency as f32
        } else {
            0.0
        };
        let mut c = CACHE.lock();
        c.retain(|(m, _, _)| *m != mon.0 as isize);
        c.push((mon.0 as isize, hz, now));
        hz
    }
}

fn handles() -> Option<Handles> {
    let mut guard = THREAD.lock();
    if let Some(h) = *guard {
        return Some(h);
    }
    // SAFETY: creates two kernel objects owned by the pacing thread until it exits idle.
    let h = unsafe {
        let wake = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        if wake == 0 {
            return None;
        }
        let timer = CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        );
        if timer == 0 {
            let _ = CloseHandle(HANDLE(wake as *mut _));
            return None;
        }
        Handles { wake, timer }
    };
    if std::thread::Builder::new().name("aether-pacer".into()).stack_size(256 * 1024).spawn(move || run(h)).is_err() {
        // SAFETY: both handles are ours; no one else can reach them now (`THREAD` is empty).
        unsafe {
            let _ = CloseHandle(HANDLE(h.wake as *mut _));
            let _ = CloseHandle(HANDLE(h.timer as *mut _));
        }
        return None;
    }
    *guard = Some(h);
    Some(h)
}

/// After a pause: the thread may have ended meanwhile although subscriptions are still there.
fn resume() {
    if paused() || STATE.lock().subs.is_empty() {
        return;
    }
    if handles().is_some() {
        wake();
    }
}

fn wake() {
    // The lock is held across the call: the thread clears `THREAD` before it closes the handles.
    let guard = THREAD.lock();
    if let Some(h) = *guard {
        // SAFETY: event stays valid while `THREAD` holds `Some(h)`, which the guard keeps.
        unsafe {
            let _ = SetEvent(HANDLE(h.wake as *mut _));
        }
    }
}

/// Pacing thread: deliver due frames, sleep until next vblank, or auto-exit after 5 s idle.
fn run(h: Handles) {
    let (wake_ev, timer) = (HANDLE(h.wake as *mut _), HANDLE(h.timer as *mut _));
    // SAFETY: the pseudo handle of this thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let freq = qpc_freq();
    let mut vsync: Option<Vsync> = None;
    loop {
        let next = if paused() { None } else { tick(&mut vsync, freq) };
        match next {
            None => {
                vsync = None;
                // Park for a while; if still idle, tear down the thread & handles cleanly.
                // SAFETY: this thread owns both handles until it closes them below.
                let wait = unsafe { WaitForSingleObject(wake_ev, PARK_MS) };
                if wait.0 == 258 {
                    let mut tg = THREAD.lock();
                    let idle = paused() || STATE.lock().subs.is_empty();
                    if idle {
                        *tg = None;
                        drop(tg);
                        // SAFETY: both handles are ours; no one else can reach them now (`THREAD` is empty).
                        unsafe {
                            let _ = CloseHandle(wake_ev);
                            let _ = CloseHandle(timer);
                        }
                        return;
                    }
                }
            }
            Some(at) => {
                let ticks = (at - qpc()).max(0) as i128 * 10_000_000 / freq as i128;
                let due = -(ticks.max(1) as i64);
                // SAFETY: this thread owns both handles until it ends.
                unsafe {
                    if SetWaitableTimer(timer, &due, 0, None, None, false).is_err() {
                        WaitForSingleObject(wake_ev, 1);
                    } else {
                        WaitForMultipleObjects(&[wake_ev, timer], false, INFINITE);
                    }
                }
            }
        }
        WAKEUPS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Delivers every due frame; returns the QPC time to wake next, `None` to park.
fn tick(vsync: &mut Option<Vsync>, freq: i64) -> Option<i64> {
    let now = qpc();
    let secs = |s: f64| (s * freq as f64) as i64;
    if vsync.is_none_or(|v| now - v.queried_at > secs(REANCHOR_SECS)) {
        *vsync = Some(Vsync::query(freq));
    }
    let v = (*vsync)?;
    // Refresh stale probes outside the lock: window and display queries may block briefly.
    let stale: Vec<(u64, isize)> = {
        let st = STATE.lock();
        st.subs.iter().filter(|s| !s.dead && now - s.probed_at > secs(PROBE_SECS)).map(|s| (s.id, s.hwnd)).collect()
    };
    let probed: Vec<(u64, (i64, f32))> = stale.into_iter().map(|(id, h)| (id, probe(h))).collect();

    let mut st = STATE.lock();
    for (id, (area, hz)) in probed {
        if let Some(s) = st.subs.iter_mut().find(|s| s.id == id) {
            (s.area_px, s.monitor_hz, s.probed_at) = (area, hz, now);
        }
    }
    let tol = v.period / 2;
    let mut wake_at: Option<i64> = None;
    for s in st.subs.iter_mut().filter(|s| !s.dead) {
        let hz = s.hz(v.hz);
        let sub_period = ((freq as f64) / hz as f64).round() as i64;
        let due = *s.next_due.get_or_insert(now);
        if now + tol >= due {
            post(s, now, hz, freq);
            let mut next = due + sub_period;
            if next + tol < now {
                next = now + sub_period;
            }
            s.next_due = Some(next);
        }
        if s.dead {
            continue;
        }
        let at = v.at_or_after(s.next_due.unwrap_or(now) - tol).max(now + 1);
        wake_at = Some(wake_at.map_or(at, |w| w.min(at)));
    }
    wake_at
}

/// Posts one frame unless the previous one is still unacknowledged.
fn post(s: &mut Sub, now: i64, hz: f32, freq: i64) {
    let lost = (LOST_FRAME_SECS * freq as f64) as i64;
    if s.in_flight.load(Ordering::Acquire) && now - s.posted_at < lost {
        SKIPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let hwnd = HWND(s.hwnd as *mut _);
    // SAFETY: `IsWindow` is a plain query; a NULL handle would post to this thread's own queue.
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        s.dead = true;
        return;
    }
    let dt = s.last_post.map_or(1.0 / hz as f64, |t| (now - t) as f64 / freq as f64).min(1.0);
    s.frame = s.frame.wrapping_add(1);
    let (wp, lp) = FrameInfo { dt: dt as f32, hz, frame: s.frame }.pack();
    let wp = ((s.id & FRAME_MASK) << 32) as usize | wp;
    s.in_flight.store(true, Ordering::Release);
    // SAFETY: posting to a window that may die meanwhile only fails.
    match unsafe { PostMessageW(Some(hwnd), WM_AETHER_FRAME, WPARAM(wp), LPARAM(lp)) } {
        Ok(()) => {
            s.posted_at = now;
            s.last_post = Some(now);
            POSTED.fetch_add(1, Ordering::Relaxed);
        }
        Err(_) => {
            s.in_flight.store(false, Ordering::Release);
            // ERROR_INVALID_WINDOW_HANDLE: stop; anything else (queue quota): retry next vblank.
            // SAFETY: reads this thread's last error.
            if unsafe { GetLastError() }.0 == 1400 {
                s.dead = true;
            }
        }
    }
}

/// Starts frame delivery to `hwnd` until the returned token is dropped.
pub fn subscribe(hwnd: HWND, cap: RateCap) -> FrameToken {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (area_px, monitor_hz) = probe(hwnd.0 as isize);
    STATE.lock().subs.push(Sub {
        id,
        hwnd: hwnd.0 as isize,
        cap,
        area_px,
        monitor_hz,
        probed_at: qpc(),
        in_flight: Arc::new(AtomicBool::new(false)),
        posted_at: 0,
        last_post: None,
        next_due: None,
        frame: 0,
        dead: hwnd.is_invalid(),
    });
    if handles().is_some() {
        wake();
    }
    FrameToken(id)
}

/// Decodes a `WM_AETHER_FRAME` and re-arms its subscription, so the next vblank may post again.
/// Call it from the window procedure for every frame message.
pub fn receive(wparam: usize, lparam: isize) -> FrameInfo {
    let id = token_of(wparam);
    if let Some(s) = STATE.lock().subs.iter().find(|s| s.id & FRAME_MASK == id) {
        s.in_flight.store(false, Ordering::Release);
    }
    FrameInfo::unpack(wparam, lparam)
}

/// Changes a live subscription's cap (e.g. 60 Hz while a game has the focus).
pub fn set_cap(token: &FrameToken, cap: RateCap) {
    let changed = STATE.lock().subs.iter_mut().find(|s| s.id == token.0).is_some_and(|s| {
        let changed = s.cap != cap;
        s.cap = cap;
        changed
    });
    if changed {
        wake();
    }
}

/// Current effective rate of a live subscription.
pub fn rate_of(token: &FrameToken) -> Option<f32> {
    let display = display_hz();
    STATE.lock().subs.iter().find(|s| s.id == token.0).map(|s| s.hz(display))
}

/// Last validated DWM refresh rate (60 before the pacer first ran).
pub fn display_hz() -> f32 {
    let c = DISPLAY_HZ_C.load(Ordering::Relaxed);
    if c == 0 {
        FALLBACK_HZ
    } else {
        c as f32 / 100.0
    }
}

/// Number of live subscriptions.
pub fn subscribers() -> usize {
    STATE.lock().subs.len()
}

/// Whether `id` is a live subscription.
pub fn is_subscribed(id: u64) -> bool {
    STATE.lock().subs.iter().any(|s| s.id == id)
}

/// Times the pacing thread woke up (diagnostics; constant while parked).
pub fn wakeups() -> u64 {
    WAKEUPS.load(Ordering::Relaxed)
}

/// Frames posted since start.
pub fn posted() -> u64 {
    POSTED.load(Ordering::Relaxed)
}

/// Frames withheld because the previous one was not yet received.
pub fn skipped() -> u64 {
    SKIPPED.load(Ordering::Relaxed)
}

/// Whether frames are currently withheld (session locked or displays off).
pub fn paused() -> bool {
    SESSION_LOCKED.load(Ordering::Relaxed) || DISPLAY_OFF.load(Ordering::Relaxed)
}

/// `WM_WTSSESSION_CHANGE` lock / unlock.
pub fn notify_session_lock(locked: bool) {
    if SESSION_LOCKED.swap(locked, Ordering::Relaxed) != locked {
        if locked { wake() } else { resume() }
    }
}

/// `GUID_SESSION_DISPLAY_STATUS` / `GUID_CONSOLE_DISPLAY_STATE` on / off (dimmed counts as on).
pub fn notify_display_power(on: bool) {
    if DISPLAY_OFF.swap(!on, Ordering::Relaxed) != !on {
        if on { resume() } else { wake() }
    }
}

/// Serialises tests that subscribe or toggle the global pause flags.
#[cfg(test)]
pub(crate) fn test_guard() -> parking_lot::MutexGuard<'static, ()> {
    static GUARD: Mutex<()> = Mutex::new(());
    GUARD.lock()
}

#[cfg(test)]
pub(crate) mod test_util {
    use super::*;
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> windows::Win32::Foundation::LRESULT {
        // SAFETY: forwards messages received by this window procedure to DefWindowProcW.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// Hidden popup window on the calling thread, destroyed on drop.
    pub struct TestWindow(pub HWND);

    impl TestWindow {
        pub fn new(w: i32, h: i32) -> Self {
            // SAFETY: idempotent class registration and a hidden window owned by this thread.
            unsafe {
                let hinst = GetModuleHandleW(None).unwrap();
                let class = w!("AetherUiPacerTest");
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(proc_),
                    hInstance: hinst.into(),
                    lpszClassName: class,
                    ..Default::default()
                };
                let _ = RegisterClassExW(&wc);
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class,
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    w,
                    h,
                    None,
                    None,
                    Some(hinst.into()),
                    None,
                )
                .unwrap();
                Self(hwnd)
            }
        }

        /// Pumps this window's frames for `ms`; returns `(frames, max queued at once)`.
        pub fn pump_frames(&self, ms: u64, ack: bool) -> (u32, u32) {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let (mut n, mut max_q) = (0, 0);
            while std::time::Instant::now() < end {
                let mut q = 0;
                // SAFETY: drains this thread's queue for our own window.
                unsafe {
                    let mut m = MSG::default();
                    while PeekMessageW(&mut m, Some(self.0), WM_AETHER_FRAME, WM_AETHER_FRAME, PM_REMOVE).as_bool() {
                        q += 1;
                        n += 1;
                        if ack {
                            receive(m.wParam.0, m.lParam.0);
                        }
                    }
                }
                max_q = max_q.max(q);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            (n, max_q)
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: owned window on its own thread.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::TestWindow;
    use super::*;
    use std::time::Duration;

    #[test]
    fn frame_info_packs_losslessly_enough() {
        let f = FrameInfo { dt: 1.0 / 120.0, hz: 119.88, frame: 77 };
        let (wp, lp) = f.pack();
        let back = FrameInfo::unpack(wp, lp);
        assert_eq!(back.frame, 77);
        assert!((back.dt - f.dt).abs() < 1e-6 && (back.hz - f.hz).abs() < 0.01);
        assert_eq!(FrameInfo::unpack(0, 0), FrameInfo::default());
        assert_eq!(WM_AETHER_FRAME, 0x8000 + 0x3A0);
        // The token rides in the high half of wParam without disturbing the frame counter.
        let with_token = (42usize << 32) | wp;
        assert_eq!(token_of(with_token), 42);
        assert_eq!(FrameInfo::unpack(with_token, lp).frame, 77);
    }

    #[test]
    fn tokens_unsubscribe_on_drop_and_pause_tracks_power() {
        let _g = test_guard();
        let t = subscribe(HWND(std::ptr::null_mut()), RateCap::Max(60));
        let id = t.id();
        assert!(is_subscribed(id));
        drop(t);
        assert!(!is_subscribed(id));

        assert!(!paused());
        notify_session_lock(true);
        assert!(paused());
        notify_session_lock(false);
        notify_display_power(false);
        assert!(paused());
        notify_display_power(true);
        assert!(!paused());
    }

    #[test]
    fn rates_respect_display_monitor_cap_and_size() {
        assert_eq!(effective_hz(144.0, 144.0, RateCap::Monitor, 100), 144.0);
        assert_eq!(effective_hz(240.0, 240.0, RateCap::Monitor, 100), 240.0);
        assert_eq!(effective_hz(360.0, 360.0, RateCap::Monitor, 100), 240.0);
        assert_eq!(effective_hz(240.0, 240.0, RateCap::Monitor, 1560 * 1240), 120.0, "big surfaces cap at 120");
        assert_eq!(effective_hz(240.0, 240.0, RateCap::Max(60), 100), 60.0);
        assert_eq!(effective_hz(60.0, 144.0, RateCap::Monitor, 100), 60.0, "never above DWM");
        assert_eq!(effective_hz(144.0, 60.0, RateCap::Monitor, 100), 60.0, "never above the monitor");
        assert_eq!(effective_hz(144.0, 1.0, RateCap::Monitor, 100), 144.0, "GDI 'default' rate ignored");
        assert_eq!(effective_hz(f32::NAN, 0.0, RateCap::Max(0), 0), 1.0);
        assert_eq!(effective_hz(0.0, 0.0, RateCap::Monitor, 0), 60.0);
    }

    #[test]
    fn full_redraw_cap_is_120_hz_on_every_display() {
        for (display, want) in [(60.0, 60.0), (120.0, 120.0), (144.0, 120.0), (165.0, 120.0), (240.0, 120.0), (360.0, 120.0)] {
            assert_eq!(effective_hz(display, display, RateCap::FULL_REDRAW, 3840 * 64), want, "{display} Hz");
        }
        assert_eq!(effective_hz(240.0, 240.0, RateCap::FULL_REDRAW, 3840 * 2160), 120.0, "composes with the big-surface cap");
        assert_eq!(RateCap::for_frame(None), RateCap::Monitor);
        assert_eq!(RateCap::for_frame(Some(20_000)), RateCap::Monitor);
        assert_eq!(RateCap::for_frame(Some(1_000_000)), RateCap::FULL_REDRAW);
    }

    #[test]
    fn dwm_timing_is_validated_and_extrapolated() {
        let freq = 10_000_000;
        // Zero ratio -> 60 Hz fallback with a derived period.
        let v = Vsync::from_dwm(0, 0, 0, 1_000, 2_000, freq);
        assert!((v.hz - 60.0).abs() < 0.01 && v.period == 166_667);
        // 144 Hz, fresh vblank: anchor is the latest vblank at or before now.
        let p = (freq as f64 / 144.0).round() as u64;
        let v = Vsync::from_dwm(144, 1, p, 5_000_000, 5_000_000 + p as i64 + 10, freq);
        assert_eq!(v.anchor, 5_000_000 + p as i64);
        assert!(!v.stale);
        // Stale by 100 periods: extrapolated onto the grid near now, flagged stale.
        let now = 5_000_000 + 100 * p as i64 + 7;
        let v = Vsync::from_dwm(144, 1, p, 5_000_000, now, freq);
        assert!(v.stale && v.anchor <= now && now - v.anchor < p as i64);
        assert_eq!((v.anchor - 5_000_000) % p as i64, 0, "phase preserved");
        // A nonsense period is replaced by the rate's.
        let v = Vsync::from_dwm(60, 1, 3, 100, 200, freq);
        assert_eq!(v.period, 166_667);
        // A future vblank still yields an anchor at or before now.
        let v = Vsync::from_dwm(60, 1, 166_667, 1_000_000, 900_000, freq);
        assert!(v.anchor <= 900_000 && v.at_or_after(900_000) >= 900_000);
        assert_eq!(v.at_or_after(v.anchor), v.anchor);
        assert_eq!(v.at_or_after(v.anchor + 1), v.anchor + v.period);
    }

    #[test]
    fn idle_pacer_parks_with_zero_wakeups() {
        let _g = test_guard();
        let win = TestWindow::new(64, 64);
        // Start the thread with one subscription, then drop it: the thread must park.
        drop(subscribe(win.0, RateCap::Max(60)));
        std::thread::sleep(Duration::from_millis(50));
        let before = wakeups();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(wakeups(), before, "0 Hz with no subscribers");

        // Paused (session locked): a live subscription receives nothing and the thread parks.
        notify_session_lock(true);
        let t = subscribe(win.0, RateCap::Monitor);
        std::thread::sleep(Duration::from_millis(30));
        let before = wakeups();
        let (frames, _) = win.pump_frames(200, true);
        assert_eq!((frames, wakeups()), (0, before), "0 Hz while paused");
        notify_session_lock(false);
        let (frames, _) = win.pump_frames(200, true);
        assert!(frames >= 5, "resumes after unlock: {frames}");
        drop(t);
    }

    #[test]
    fn frames_return_after_a_long_lock() {
        let _g = test_guard();
        let win = test_util::TestWindow::new(64, 64);
        let _token = subscribe(win.0, RateCap::Monitor);
        assert!(win.pump_frames(200, true).0 > 0);
        notify_session_lock(true);
        std::thread::sleep(std::time::Duration::from_millis(u64::from(PARK_MS) * 3));
        assert!(THREAD.lock().is_none(), "nothing runs while locked");
        win.pump_frames(50, true); // a frame posted just before the lock
        notify_session_lock(false);
        assert!(win.pump_frames(300, true).0 > 0, "the same subscription gets frames again");
    }

    #[test]
    fn frames_flow_at_the_capped_rate_without_backlog() {
        let _g = test_guard();
        let win = TestWindow::new(64, 64);
        let t = subscribe(win.0, RateCap::Max(60));
        assert!(rate_of(&t).is_some_and(|hz| hz <= 60.0));
        let (frames, _) = win.pump_frames(500, true);
        assert!((20..=34).contains(&frames), "~30 frames in 500ms at 60 Hz: {frames}");

        // A thread that stops pumping (modal loop / long work) gets at most one queued frame.
        let skipped_before = skipped();
        std::thread::sleep(Duration::from_millis(200));
        let (_, max_q) = win.pump_frames(5, false);
        assert_eq!(max_q, 1, "in-flight guard: no backlog");
        assert!(skipped() > skipped_before);
        // Unacknowledged frames stall the subscription until `receive`.
        let (n, _) = win.pump_frames(100, false);
        assert_eq!(n, 0);
        set_cap(&t, RateCap::Max(30));
        assert_eq!(rate_of(&t), Some(30.0f32.min(display_hz())));
        drop(t);
    }

    #[test]
    fn destroyed_and_invalid_windows_cancel_cleanly_without_stalling_peers() {
        let _g = test_guard();
        // Invalid HWND subscription never panics and drops cleanly.
        let invalid = subscribe(HWND::default(), RateCap::Monitor);
        drop(invalid);
        // Subscribing to a window that is then destroyed never stalls another live subscriber.
        let doomed = TestWindow::new(32, 32);
        let doomed_token = subscribe(doomed.0, RateCap::Monitor);
        let alive = TestWindow::new(32, 32);
        let alive_token = subscribe(alive.0, RateCap::Monitor);
        drop(doomed);
        let (frames, _) = alive.pump_frames(200, true);
        assert!(frames >= 3, "live subscriber keeps getting frames after peer destruction: {frames}");
        drop(doomed_token);
        drop(alive_token);
    }
}
