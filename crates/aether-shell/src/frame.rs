//! `WM_AETHER_FRAME` fan-out on the bar thread ([`FrameBus`]): shell surfaces that animate through
//! the bar window [`request`] paced frames, each frame is routed to its subscriber by the token in
//! `wParam`, and the subscription is [`release`]d once that surface settles (0 Hz at rest).
//!
//! The bus also feeds the pacer's pause switch: it registers the bar for
//! `WTSRegisterSessionNotification` and `GUID_SESSION_DISPLAY_STATUS`, and watches the resulting
//! `WM_WTSSESSION_CHANGE` / `WM_POWERBROADCAST` through a window subclass, so `main.rs` needs no
//! extra wiring. It also keeps live FPS / missed-vblank diagnostics ([`stats`]).
//!
//! v5.1 pause hygiene: the same lock / display-off signals feed [`is_paused`] (any thread), a
//! registry of UI-thread timers that stop while paused and re-arm on resume ([`arm_timer`]), and
//! pause/resume callbacks ([`on_pause_change`]). [`diag`] holds the process-wide idle counters.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aether_ui::pacer::{self, FrameInfo, FrameToken, RateCap};
use windows::core::GUID;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Power::{
    RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY, POWERBROADCAST_SETTING,
};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::System::SystemServices::{GUID_CONSOLE_DISPLAY_STATE, GUID_SESSION_DISPLAY_STATUS};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, SetTimer, DEVICE_NOTIFY_WINDOW_HANDLE, PBT_POWERSETTINGCHANGE, TIMERPROC, WM_NCDESTROY,
    WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

/// Subclass id of the bus on the bar window.
const SUBCLASS_ID: usize = 0xAE7F;

/// A shell surface animating through the bar window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Client {
    /// Bar pill glows, the Dynamic Island and the Shots pulse.
    Bar,
    Dock,
}

/// Live pacing diagnostics of the bar thread.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameStats {
    /// Frames delivered over the last second.
    pub fps: f32,
    /// Rate of the most recent frame's subscription.
    pub hz: f32,
    /// Frames delivered since start.
    pub frames: u64,
    /// Vertical blanks a subscription waited past (late or busy thread), since start.
    pub missed_vblanks: u64,
    /// Frames the pacer withheld because the previous one was still queued (process-wide).
    pub skipped: u64,
}

/// Shell frame subscriptions and diagnostics, owned by the bar thread.
#[derive(Default)]
pub struct FrameBus {
    bar: Option<isize>,
    power: Option<HPOWERNOTIFY>,
    session: bool,
    subs: Vec<(Client, FrameToken)>,
    recent: VecDeque<Instant>,
    frames: u64,
    missed: u64,
    hz: f32,
}

impl FrameBus {
    /// Records one delivered frame; returns the client it belongs to (`None`: stale token).
    fn route(&mut self, token: u64, info: FrameInfo, now: Instant) -> Option<Client> {
        let client = self.subs.iter().find(|(_, t)| t.id() & 0xFFFF_FFFF == token).map(|(c, _)| *c)?;
        self.frames += 1;
        self.hz = info.hz;
        if info.hz > 0.0 && info.dt.is_finite() {
            let periods = (info.dt * info.hz).round() as u64;
            self.missed += periods.saturating_sub(1);
        }
        self.recent.push_back(now);
        while self.recent.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(1)) {
            self.recent.pop_front();
        }
        Some(client)
    }

    fn stats(&self) -> FrameStats {
        FrameStats {
            fps: self.recent.len() as f32,
            hz: self.hz,
            frames: self.frames,
            missed_vblanks: self.missed,
            skipped: pacer::skipped(),
        }
    }

    fn request(&mut self, hwnd: HWND, client: Client, cap: RateCap) {
        match self.subs.iter().find(|(c, _)| *c == client) {
            Some((_, t)) => pacer::set_cap(t, cap),
            None => self.subs.push((client, pacer::subscribe(hwnd, cap))),
        }
    }

    fn release(&mut self, client: Client) {
        self.subs.retain(|(c, _)| *c != client);
    }
}

thread_local! {
    static BUS: RefCell<FrameBus> = RefCell::new(FrameBus::default());
}

/// Registers session-lock / display-power notifications on `bar` and starts routing; idempotent.
/// Undone automatically when `bar` is destroyed.
pub fn install(bar: HWND) {
    if bar.is_invalid() {
        return;
    }
    BUS.with(|b| {
        let Ok(mut bus) = b.try_borrow_mut() else { return };
        if bus.bar == Some(bar.0 as isize) {
            return;
        }
        // SAFETY: notifications and a subclass on the bar window, owned by this thread; all are
        // removed in `uninstall` (on `WM_NCDESTROY` at the latest).
        unsafe {
            let _ = SetWindowSubclass(bar, Some(bus_subclass), SUBCLASS_ID, 0);
            bus.session = WTSRegisterSessionNotification(bar, NOTIFY_FOR_THIS_SESSION).is_ok();
            bus.power =
                RegisterPowerSettingNotification(HANDLE(bar.0), &GUID_SESSION_DISPLAY_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE).ok();
        }
        bus.bar = Some(bar.0 as isize);
    });
}

/// Drops every subscription and notification registration.
pub fn uninstall() {
    BUS.with(|b| {
        let Ok(mut bus) = b.try_borrow_mut() else { return };
        bus.subs.clear();
        let Some(bar) = bus.bar.take().map(|h| HWND(h as *mut _)) else { return };
        // SAFETY: undoes `install` on the same window and thread.
        unsafe {
            if bus.session {
                let _ = WTSUnRegisterSessionNotification(bar);
            }
            if let Some(p) = bus.power.take() {
                let _ = UnregisterPowerSettingNotification(p);
            }
            let _ = RemoveWindowSubclass(bar, Some(bus_subclass), SUBCLASS_ID);
        }
        bus.session = false;
    });
}

fn bar_hwnd() -> HWND {
    let bar = crate::app::windows().bar;
    install(bar);
    bar
}

/// Starts (or re-caps) paced frames for `client`, delivered through the bar window.
pub fn request(client: Client, cap: RateCap) {
    let bar = bar_hwnd();
    BUS.with(|b| {
        if let Ok(mut bus) = b.try_borrow_mut() {
            bus.request(bar, client, cap);
        }
    });
}

/// Stops frames for `client` (it settled).
pub fn release(client: Client) {
    BUS.with(|b| {
        if let Ok(mut bus) = b.try_borrow_mut() {
            bus.release(client);
        }
    });
}

/// Live FPS / missed-vblank diagnostics.
pub fn stats() -> FrameStats {
    BUS.with(|b| b.try_borrow().map(|bus| bus.stats()).unwrap_or_default())
}

/// Bar window received a paced frame: re-arm the pacer and hand it to the owning surface.
pub fn on_frame(hwnd: HWND, wp: WPARAM, lp: LPARAM) {
    install(hwnd);
    let token = pacer::token_of(wp.0);
    let info = pacer::receive(wp.0, lp.0);
    let client = BUS.with(|b| b.try_borrow_mut().ok().and_then(|mut bus| bus.route(token, info, Instant::now())));
    match client {
        Some(Client::Bar) => {
            crate::app::with_app(|a| a.bar_frame(info.dt));
        }
        Some(Client::Dock) => crate::dock::on_frame(info),
        None => {}
    }
}

/// `WM_WTSSESSION_CHANGE`: frames (and registered timers) pause while the session is locked.
pub fn on_session_change(wp: WPARAM) {
    match wp.0 as u32 {
        WTS_SESSION_LOCK => {
            pacer::notify_session_lock(true);
            set_pause(&LOCKED, true);
        }
        WTS_SESSION_UNLOCK => {
            pacer::notify_session_lock(false);
            set_pause(&LOCKED, false);
        }
        _ => {}
    }
}

/// `WM_POWERBROADCAST` / `PBT_POWERSETTINGCHANGE`: frames (and registered timers) pause while the
/// displays are off.
pub fn on_power_setting(lp: LPARAM) {
    if let Some(on) = display_on(lp) {
        pacer::notify_display_power(on);
        set_pause(&DISPLAY_OFF, !on);
    }
}

// ---- Pause state, pausable timers and pause callbacks ------------------------------------------

/// The session is locked.
static LOCKED: AtomicBool = AtomicBool::new(false);
/// Every display is off.
static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);

/// Nothing is visible (session locked or displays off): non-essential work should stop.
/// Readable from any thread (worker loops slow down while it holds).
pub fn is_paused() -> bool {
    LOCKED.load(Ordering::Acquire) || DISPLAY_OFF.load(Ordering::Acquire)
}

/// A UI-thread timer that stops while paused.
#[derive(Clone, Copy)]
struct PausableTimer {
    hwnd: isize,
    id: usize,
    ms: u32,
    proc_: TIMERPROC,
}

thread_local! {
    static TIMERS: RefCell<Vec<PausableTimer>> = const { RefCell::new(Vec::new()) };
    static PAUSE_HOOKS: RefCell<Vec<fn(bool)>> = const { RefCell::new(Vec::new()) };
}

fn set_pause(flag: &AtomicBool, on: bool) {
    let before = is_paused();
    flag.store(on, Ordering::Release);
    let now = is_paused();
    if before != now {
        pause_changed(now);
    }
}

/// Kills (pause) or re-arms (resume) every registered timer, runs the callbacks, and wakes the
/// worker on resume so its idle cadence picks up right away.
fn pause_changed(paused: bool) {
    let timers = TIMERS.with(|t| t.borrow().clone());
    for t in timers {
        // SAFETY: timers registered on this (UI) thread for its own windows; a destroyed window
        // only makes the call fail.
        unsafe {
            if paused {
                let _ = KillTimer(Some(HWND(t.hwnd as *mut _)), t.id);
            } else {
                SetTimer(Some(HWND(t.hwnd as *mut _)), t.id, t.ms, t.proc_);
            }
        }
    }
    let hooks = PAUSE_HOOKS.with(|h| h.borrow().clone());
    hooks.into_iter().for_each(|f| f(paused));
    if !paused {
        if let Some(s) = crate::worker::live() {
            s.kick_fast();
        }
    }
    diag::log_now(if paused { "paused" } else { "resumed" });
}

/// `SetTimer(hwnd, id, ms, proc)` that stops while [`is_paused`] and re-arms on resume. Replaces a
/// previous registration of the same `(hwnd, id)`. UI thread only.
#[allow(dead_code)] // TODO(seam): W2A wires this up.
pub fn arm_timer(hwnd: HWND, id: usize, ms: u32, proc_: TIMERPROC) {
    let t = PausableTimer { hwnd: hwnd.0 as isize, id, ms, proc_ };
    TIMERS.with(|v| {
        let mut v = v.borrow_mut();
        v.retain(|x| (x.hwnd, x.id) != (t.hwnd, t.id));
        v.push(t);
    });
    if !is_paused() {
        // SAFETY: plain timer on the caller's own window.
        unsafe {
            SetTimer(Some(hwnd), id, ms, proc_);
        }
    }
}

/// Stops and forgets a timer armed with [`arm_timer`].
#[allow(dead_code)] // TODO(seam): W2A wires this up.
pub fn disarm_timer(hwnd: HWND, id: usize) {
    TIMERS.with(|v| v.borrow_mut().retain(|x| (x.hwnd, x.id) != (hwnd.0 as isize, id)));
    // SAFETY: the timer belongs to the caller's window; killing a dead timer only fails.
    unsafe {
        let _ = KillTimer(Some(hwnd), id);
    }
}

/// Registers `f(paused)` for every pause / resume transition (UI thread; once per function).
#[allow(dead_code)] // TODO(seam): W2A wires this up.
pub fn on_pause_change(f: fn(bool)) {
    PAUSE_HOOKS.with(|h| {
        let mut h = h.borrow_mut();
        if !h.iter().any(|g| std::ptr::fn_addr_eq(*g, f)) {
            h.push(f);
        }
    });
}

/// Process-wide idle diagnostics: relaxed counters bumped on hot paths (one atomic add each) and a
/// line logged every [`diag::LOG_EVERY`] when `AETHER_DIAG=1` (appended to
/// `%LOCALAPPDATA%\AetherShell\diag.log`). Off, the logger costs one cached env check.
pub mod diag {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// How often a counter line is logged (piggybacks on worker wakeups; adds none).
    pub const LOG_EVERY: Duration = Duration::from_secs(10);

    /// One counter per idle-relevant event.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Counter {
        /// Bar `WM_PAINT`s.
        BarPaints,
        /// Retained-surface frames that redrew only a dirty rect.
        RetainedDirty,
        /// Retained-surface frames that redrew everything.
        RetainedFull,
        /// Worker loop wakeups (fast + slow loops, lane ticks).
        WorkerWakeups,
        /// `WM_APP_METRICS` posts.
        MetricsPosts,
        /// Metrics samples that changed nothing visible (post skipped).
        MetricsSkipped,
        /// Process census samples.
        CensusSamples,
        /// Config flushes to disk.
        ConfigFlushes,
    }

    impl Counter {
        pub const ALL: [Counter; 8] = [
            Self::BarPaints,
            Self::RetainedDirty,
            Self::RetainedFull,
            Self::WorkerWakeups,
            Self::MetricsPosts,
            Self::MetricsSkipped,
            Self::CensusSamples,
            Self::ConfigFlushes,
        ];

        pub const fn name(self) -> &'static str {
            match self {
                Self::BarPaints => "bar_paints",
                Self::RetainedDirty => "retained_dirty",
                Self::RetainedFull => "retained_full",
                Self::WorkerWakeups => "worker_wakeups",
                Self::MetricsPosts => "metrics_posts",
                Self::MetricsSkipped => "metrics_skipped",
                Self::CensusSamples => "census_samples",
                Self::ConfigFlushes => "config_flushes",
            }
        }
    }

    static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    /// `0` unknown, `1` off, `2` on.
    static ENABLED: AtomicU8 = AtomicU8::new(0);
    static LAST_LOG: Mutex<Option<(Instant, [u64; 8])>> = Mutex::new(None);

    /// Adds one to `c` (relaxed; safe on any thread, never allocates).
    #[inline]
    pub fn bump(c: Counter) {
        COUNTS[c as usize].fetch_add(1, Ordering::Relaxed);
    }

    #[allow(dead_code)] // TODO(seam): W2A wires this up.
    pub fn get(c: Counter) -> u64 {
        COUNTS[c as usize].load(Ordering::Relaxed)
    }

    /// Every counter, in [`Counter::ALL`] order.
    pub fn snapshot() -> [u64; 8] {
        std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed))
    }

    /// `AETHER_DIAG=1` (read once).
    pub fn enabled() -> bool {
        match ENABLED.load(Ordering::Relaxed) {
            0 => {
                let on = std::env::var_os("AETHER_DIAG").is_some_and(|v| v == "1");
                ENABLED.store(if on { 2 } else { 1 }, Ordering::Relaxed);
                on
            }
            v => v == 2,
        }
    }

    /// `key=total(+delta)` pairs plus the pacer's wakeup / post counters.
    pub fn format_line(now: [u64; 8], prev: [u64; 8], secs: f32, pacer: (u64, u64)) -> String {
        let mut line = format!("diag {secs:.0}s");
        for (i, c) in Counter::ALL.iter().enumerate() {
            line.push_str(&format!(" {}={}(+{})", c.name(), now[i], now[i].saturating_sub(prev[i])));
        }
        line.push_str(&format!(" pacer_wakeups={} pacer_posted={}", pacer.0, pacer.1));
        line
    }

    /// Logs a counter line when enabled and [`LOG_EVERY`] has passed since the last one.
    pub fn tick(now: Instant) {
        if !enabled() {
            return;
        }
        let mut last = LAST_LOG.lock().unwrap_or_else(|e| e.into_inner());
        let counts = snapshot();
        let Some((at, prev)) = *last else {
            *last = Some((now, counts));
            return;
        };
        let elapsed = now.saturating_duration_since(at);
        if elapsed < LOG_EVERY {
            return;
        }
        *last = Some((now, counts));
        drop(last);
        let pacer = (aether_ui::pacer::wakeups(), aether_ui::pacer::posted());
        write(&format_line(counts, prev, elapsed.as_secs_f32(), pacer));
    }

    /// Logs `event` with the current totals right away (when enabled).
    pub fn log_now(event: &str) {
        if enabled() {
            write(&format!("{event}: {}", format_line(snapshot(), [0; 8], 0.0, (aether_ui::pacer::wakeups(), aether_ui::pacer::posted()))));
        }
    }

    fn write(line: &str) {
        let dir = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let path = dir.join("AetherShell").join("diag.log");
        let _ = std::fs::create_dir_all(dir.join("AetherShell"));
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%H:%M:%S"));
        }
    }
}

/// `Some(on)` for a display-state power setting (`0` off, `1` on, `2` dimmed counts as on).
fn display_on(lp: LPARAM) -> Option<bool> {
    let ptr = lp.0 as *const POWERBROADCAST_SETTING;
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Windows passes a valid `POWERBROADCAST_SETTING` with `DataLength` bytes of data.
    unsafe {
        let s = &*ptr;
        let watched: [GUID; 2] = [GUID_SESSION_DISPLAY_STATUS, GUID_CONSOLE_DISPLAY_STATE];
        if !watched.contains(&s.PowerSetting) || s.DataLength < 4 {
            return None;
        }
        let v = std::ptr::read_unaligned(s.Data.as_ptr().cast::<u32>());
        Some(v != 0)
    }
}

unsafe extern "system" fn bus_subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_WTSSESSION_CHANGE => on_session_change(wp),
        WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => on_power_setting(lp),
        WM_NCDESTROY => uninstall(),
        _ => {}
    }
    // SAFETY: forwards to the bar's own window procedure.
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_route_by_token_and_track_fps_and_missed_vblanks() {
        let mut bus = FrameBus::default();
        bus.request(HWND(std::ptr::null_mut()), Client::Dock, RateCap::Max(60));
        bus.request(HWND(std::ptr::null_mut()), Client::Bar, RateCap::Monitor);
        bus.request(HWND(std::ptr::null_mut()), Client::Dock, RateCap::Max(30));
        assert_eq!(bus.subs.len(), 2, "re-requesting only re-caps");
        let dock = bus.subs[0].1.id();
        let cc = bus.subs[1].1.id();
        let t0 = Instant::now();
        let on_time = FrameInfo { dt: 1.0 / 60.0, hz: 60.0, frame: 1 };
        assert_eq!(bus.route(dock, on_time, t0), Some(Client::Dock));
        assert_eq!(bus.route(cc, on_time, t0), Some(Client::Bar));
        assert_eq!(bus.route(9_999_999, on_time, t0), None, "stale token");
        // A frame three vblanks late counts two missed.
        let late = FrameInfo { dt: 3.0 / 60.0, hz: 60.0, frame: 2 };
        bus.route(dock, late, t0 + Duration::from_millis(50));
        let s = bus.stats();
        assert_eq!((s.frames, s.missed_vblanks, s.fps, s.hz), (3, 2, 3.0, 60.0));
        bus.route(dock, on_time, t0 + Duration::from_millis(1500));
        assert_eq!(bus.stats().fps, 1.0, "fps counts the last second only");
        bus.release(Client::Dock);
        assert_eq!(bus.route(dock, on_time, t0), None, "released");
        assert!(!pacer::is_subscribed(dock) && pacer::is_subscribed(cc));
    }

    #[test]
    fn display_power_settings_are_decoded() {
        #[repr(C)]
        struct Setting {
            guid: GUID,
            len: u32,
            data: u32,
        }
        let mk = |guid, data| Setting { guid, len: 4, data };
        let at = |s: &Setting| LPARAM(s as *const Setting as isize);
        assert_eq!(display_on(at(&mk(GUID_SESSION_DISPLAY_STATUS, 0))), Some(false));
        assert_eq!(display_on(at(&mk(GUID_SESSION_DISPLAY_STATUS, 1))), Some(true));
        assert_eq!(display_on(at(&mk(GUID_CONSOLE_DISPLAY_STATE, 2))), Some(true), "dimmed is on");
        assert_eq!(display_on(at(&mk(GUID::zeroed(), 0))), None);
        assert_eq!(display_on(LPARAM(0)), None);
    }

    #[test]
    fn session_changes_pause_the_pacer_timers_and_callbacks() {
        use std::sync::atomic::AtomicU32;
        static CALLS: AtomicU32 = AtomicU32::new(0);
        fn hook(paused: bool) {
            CALLS.fetch_add(if paused { 1 } else { 100 }, Ordering::Relaxed);
        }
        on_pause_change(hook);
        on_pause_change(hook);
        on_session_change(WPARAM(WTS_SESSION_LOCK as usize));
        assert!(pacer::paused() && is_paused());
        // A lock while the displays are also off resumes only once both are back.
        #[repr(C)]
        struct Setting {
            guid: GUID,
            len: u32,
            data: u32,
        }
        let off = Setting { guid: GUID_SESSION_DISPLAY_STATUS, len: 4, data: 0 };
        let on = Setting { guid: GUID_SESSION_DISPLAY_STATUS, len: 4, data: 1 };
        on_power_setting(LPARAM(&off as *const Setting as isize));
        on_session_change(WPARAM(WTS_SESSION_UNLOCK as usize));
        assert!(is_paused(), "display still off");
        on_power_setting(LPARAM(&on as *const Setting as isize));
        assert!(!is_paused());
        assert_eq!(CALLS.load(Ordering::Relaxed), 101, "one pause, one resume, registered once");
        on_session_change(WPARAM(WTS_SESSION_UNLOCK as usize));
        assert!(!pacer::paused());
    }

    #[test]
    fn pausable_timers_are_tracked_per_window_and_id() {
        let h = HWND(std::ptr::null_mut());
        arm_timer(h, 7, 500, None);
        arm_timer(h, 7, 250, None);
        arm_timer(h, 8, 1000, None);
        TIMERS.with(|t| {
            let t = t.borrow();
            assert_eq!(t.iter().map(|x| (x.id, x.ms)).collect::<Vec<_>>(), [(7, 250), (8, 1000)]);
        });
        disarm_timer(h, 7);
        disarm_timer(h, 8);
        TIMERS.with(|t| assert!(t.borrow().is_empty()));
    }

    #[test]
    fn diag_counters_and_line_format() {
        let before = diag::get(diag::Counter::MetricsSkipped);
        diag::bump(diag::Counter::MetricsSkipped);
        assert!(diag::get(diag::Counter::MetricsSkipped) > before);
        let mut now = [0u64; 8];
        now[0] = 5;
        let line = diag::format_line(now, [2; 8], 10.0, (3, 4));
        assert!(line.starts_with("diag 10s bar_paints=5(+3) retained_dirty=0(+0)"), "{line}");
        assert!(line.ends_with("pacer_wakeups=3 pacer_posted=4"));
        assert_eq!(diag::Counter::ALL.len(), diag::snapshot().len());
    }
}
