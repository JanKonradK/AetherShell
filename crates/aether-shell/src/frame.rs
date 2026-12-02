//! `WM_AETHER_FRAME` fan-out on the bar thread ([`FrameBus`]): shell surfaces that animate through
//! the bar window [`request`] paced frames, each frame is routed to its subscriber by the token in
//! `wParam`, and the subscription is [`release`]d once that surface settles (0 Hz at rest).
//!
//! The bus also feeds the pacer's pause switch: it registers the bar for
//! `WTSRegisterSessionNotification` and `GUID_SESSION_DISPLAY_STATUS`, and watches the resulting
//! `WM_WTSSESSION_CHANGE` / `WM_POWERBROADCAST` through a window subclass, so `main.rs` needs no
//! extra wiring. It also keeps live FPS / missed-vblank diagnostics ([`stats`]).

use std::cell::RefCell;
use std::collections::VecDeque;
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
    DEVICE_NOTIFY_WINDOW_HANDLE, PBT_POWERSETTINGCHANGE, WM_NCDESTROY, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
    WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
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

/// `WM_WTSSESSION_CHANGE`: frames pause while the session is locked.
pub fn on_session_change(wp: WPARAM) {
    match wp.0 as u32 {
        WTS_SESSION_LOCK => pacer::notify_session_lock(true),
        WTS_SESSION_UNLOCK => pacer::notify_session_lock(false),
        _ => {}
    }
}

/// `WM_POWERBROADCAST` / `PBT_POWERSETTINGCHANGE`: frames pause while the displays are off.
pub fn on_power_setting(lp: LPARAM) {
    if let Some(on) = display_on(lp) {
        pacer::notify_display_power(on);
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
    fn session_changes_pause_the_pacer() {
        on_session_change(WPARAM(WTS_SESSION_LOCK as usize));
        assert!(pacer::paused());
        on_session_change(WPARAM(WTS_SESSION_UNLOCK as usize));
        assert!(!pacer::paused());
    }
}
