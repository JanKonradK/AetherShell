//! Full Shell guard thread (`aether-shellguard`): taskbar hard lock, frozen Start/Search/Widgets
//! hosts and a hang watchdog.
//!
//! Threading: the UI thread only stores atomics and posts [`MSG_SYNC`]; every Explorer call that
//! may block (`EnableWindow`, WinEvent callbacks, process suspend/resume) runs on this dedicated
//! thread with its own message loop (the `win_key` hook-thread pattern), so the UI never waits on
//! Explorer. The watchdog runs on a third thread so a guard thread stuck in a call into a hung
//! Explorer can still resume the hosts.
//!
//! Prerequisites are enforced at runtime, never by rewriting config: the guard locks or freezes
//! only while `taskbar_mode == Replace && replace_win_key` ([`wants`]), and resumes hosts the
//! moment that stops being true. Hosts are suspended, never terminated.

pub mod host_freeze;
pub mod tray_lock;
pub mod watchdog;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::time::Duration;

use aether_system::host_freeze::HostKind;
use aether_types::{Config, TaskbarMode};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, KillTimer, PeekMessageW, PostMessageW, PostThreadMessageW, SetTimer, TranslateMessage,
    MSG, PM_NOREMOVE, WM_APP, WM_QUIT, WM_TIMER,
};

/// What the guard should enforce for a config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardWants {
    pub hard_lock: bool,
    pub freeze: Vec<HostKind>,
}

impl GuardWants {
    pub fn is_idle(&self) -> bool {
        !self.hard_lock && self.freeze.is_empty()
    }
}

/// The guard's target for `cfg`: nothing unless the taskbar is replaced and the Win key is ours.
pub fn wants(cfg: &Config) -> GuardWants {
    if cfg.desktop.taskbar_mode != TaskbarMode::Replace || !cfg.replace_win_key {
        return GuardWants::default();
    }
    let s = &cfg.shell;
    let freeze = [(s.freeze_start, HostKind::Start), (s.freeze_search, HostKind::Search), (s.freeze_widgets, HostKind::Widgets)]
        .into_iter()
        .filter_map(|(on, kind)| on.then_some(kind))
        .collect();
    GuardWants { hard_lock: s.hard_lock, freeze }
}

// ---- Shared state (lock-free; written by the UI thread, read by the guard thread) ------------

/// Explorer's taskbar is being replaced right now (`taskbar_ctl` really enforces `Replace`).
static REPLACE: AtomicBool = AtomicBool::new(false);
/// `hard_lock` wanted (already gated by [`wants`]).
static HARD_LOCK: AtomicBool = AtomicBool::new(false);
/// Bitmask of [`HostKind`]s to keep frozen (already gated by [`wants`]).
static FREEZE: AtomicU8 = AtomicU8::new(0);
/// The watchdog turned freezing off for this session.
static FREEZE_TRIPPED: AtomicBool = AtomicBool::new(false);
/// The App Menu escape hatch has Start resumed until it loses the foreground.
static START_HATCH: AtomicBool = AtomicBool::new(false);
/// Guard thread id (`0` = not running).
static GUARD_TID: AtomicU32 = AtomicU32::new(0);
/// Bar window for [`crate::msg::WM_APP_GUARD_EVENT`] notifications.
static NOTIFY_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Re-read the atomics and enforce them.
pub(crate) const MSG_SYNC: u32 = WM_APP + 0x51;
/// Guard-thread timer slots ([`arm_timer`] / [`kill_timer`]).
pub(crate) const TIMER_RESCAN: usize = 0;
pub(crate) const TIMER_COALESCE: usize = 1;
pub(crate) const TIMER_PEEK: usize = 2;
/// Low-frequency self-heal of the tray lock ([`tray_lock::sweep`]) while `Replace`.
pub(crate) const TIMER_SWEEP: usize = 3;
/// Self-heal period; a sweep that finds nothing drifted makes no Win32 mutation.
const SWEEP_MS: u32 = 2_000;

thread_local! {
    /// Thread-timer ids of the guard thread by slot (`SetTimer(NULL, …)` picks its own ids).
    static TIMER_IDS: std::cell::Cell<[usize; 4]> = const { std::cell::Cell::new([0; 4]) };
}

fn timer_armed(slot: usize) -> bool {
    TIMER_IDS.with(std::cell::Cell::get)[slot] != 0
}

/// Arms (or re-arms) guard-thread timer `slot`.
pub(crate) fn arm_timer(slot: usize, ms: u32) {
    let mut ids = TIMER_IDS.with(std::cell::Cell::get);
    // SAFETY: thread timer of the calling (guard) thread; an existing id is replaced in place.
    ids[slot] = unsafe { SetTimer(None, ids[slot], ms, None) };
    TIMER_IDS.with(|t| t.set(ids));
}

/// Kills guard-thread timer `slot` (no-op when not armed).
pub(crate) fn kill_timer(slot: usize) {
    let mut ids = TIMER_IDS.with(std::cell::Cell::get);
    if ids[slot] != 0 {
        // SAFETY: id came from SetTimer on this thread.
        unsafe {
            let _ = KillTimer(None, ids[slot]);
        }
        ids[slot] = 0;
        TIMER_IDS.with(|t| t.set(ids));
    }
}

fn timer_slot(id: usize) -> Option<usize> {
    TIMER_IDS.with(std::cell::Cell::get).iter().position(|&x| x != 0 && x == id)
}

/// `WM_APP_GUARD_EVENT` `wParam` codes.
pub const EVENT_STORM: usize = 1;
pub const EVENT_WATCHDOG: usize = 2;
pub const EVENT_FREEZE_FAILED: usize = 3;

const fn kind_bit(k: HostKind) -> u8 {
    match k {
        HostKind::Start => 1,
        HostKind::Search => 2,
        HostKind::Widgets => 4,
    }
}

fn kinds_from_bits(bits: u8) -> Vec<HostKind> {
    [HostKind::Start, HostKind::Search, HostKind::Widgets].into_iter().filter(|k| bits & kind_bit(*k) != 0).collect()
}

/// Host kinds the guard should hold frozen right now (watchdog trip and escape hatch applied).
pub(crate) fn freeze_now() -> Vec<HostKind> {
    if FREEZE_TRIPPED.load(Ordering::Acquire) || !REPLACE.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut kinds = kinds_from_bits(FREEZE.load(Ordering::Acquire));
    if START_HATCH.load(Ordering::Acquire) {
        kinds.retain(|k| *k != HostKind::Start);
    }
    kinds
}

/// `hard_lock` enforced right now.
pub(crate) fn hard_lock_now() -> bool {
    HARD_LOCK.load(Ordering::Acquire) && REPLACE.load(Ordering::Acquire)
}

/// The tray must be hidden right now (Replace active and no peek).
pub(crate) fn replace_now() -> bool {
    REPLACE.load(Ordering::Acquire)
}

// ---- UI-thread API ---------------------------------------------------------------------------

/// Brings the guard in line with `cfg` (start, update or stop). Never blocks.
pub fn sync(cfg: &Config) {
    let w = wants(cfg);
    HARD_LOCK.store(w.hard_lock, Ordering::Release);
    FREEZE.store(w.freeze.iter().fold(0, |b, k| b | kind_bit(*k)), Ordering::Release);
    if w.is_idle() && !REPLACE.load(Ordering::Acquire) && host_freeze::frozen_count() == 0 && GUARD_TID.load(Ordering::Acquire) == 0 {
        return;
    }
    if w.freeze.is_empty() || !REPLACE.load(Ordering::Acquire) {
        // Freezing off (or the taskbar back): resume right away, never after the next tick.
        host_freeze::resume_all();
    }
    ensure_thread();
    post_sync();
}

/// `taskbar_ctl`: whether `Replace` is really enforced (tray watcher on/off).
pub fn set_replace(on: bool) {
    if REPLACE.swap(on, Ordering::AcqRel) == on && (!on || GUARD_TID.load(Ordering::Acquire) != 0) {
        if on {
            post_sync();
        }
        return;
    }
    if !on {
        host_freeze::resume_all();
        tray_lock::end_peek();
    }
    if on {
        ensure_thread();
    }
    post_sync();
}

/// OS signal that may have revealed the tray (work area / `TraySettings` change): re-enforce on
/// the guard thread while `Replace`. Never touches `ABM_SETSTATE`, so it cannot feed back.
pub fn request_sync() {
    if replace_now() {
        post_sync();
    }
}

/// Bar window that receives [`crate::msg::WM_APP_GUARD_EVENT`].
pub fn set_notify(hwnd: HWND) {
    NOTIFY_HWND.store(hwnd.0 as isize, Ordering::Release);
}

/// Resumes every frozen host now (synchronously, from any thread). Used first by every restore
/// path: exit, `WM_QUERYENDSESSION`, preset revert.
pub fn resume_now() {
    host_freeze::resume_all();
}

/// Stops the guard: resumes every frozen host and releases the lock (exit, end session).
pub fn stop_and_resume() {
    REPLACE.store(false, Ordering::Release);
    HARD_LOCK.store(false, Ordering::Release);
    FREEZE.store(0, Ordering::Release);
    host_freeze::resume_all();
    tray_lock::release();
    watchdog::stop();
    let tid = GUARD_TID.swap(0, Ordering::AcqRel);
    if tid != 0 {
        // SAFETY: ends our own guard thread's message loop.
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// App Menu "Windows Start…": Start stays resumed until it loses the foreground.
pub fn open_start_hatch() {
    START_HATCH.store(true, Ordering::Release);
    tray_lock::hatch_opened();
    host_freeze::resume_kind(HostKind::Start);
    post_sync();
}

/// Start lost the foreground after the escape hatch: freeze it again (if still configured).
pub(crate) fn close_start_hatch() {
    if START_HATCH.swap(false, Ordering::AcqRel) {
        crate::win_key::revoke_windows_start();
        post_sync();
    }
}

pub(crate) fn start_hatch_open() -> bool {
    START_HATCH.load(Ordering::Acquire)
}

/// Watchdog trip: freezing stays off for the rest of the session.
pub(crate) fn trip_freeze() {
    FREEZE_TRIPPED.store(true, Ordering::Release);
    post_sync();
}

/// Posts a [`crate::msg::WM_APP_GUARD_EVENT`] to the bar (toasts are shown on the UI thread).
pub(crate) fn notify(code: usize) {
    let h = NOTIFY_HWND.load(Ordering::Acquire);
    if h != 0 {
        // SAFETY: asynchronous post to our own bar window.
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), crate::msg::WM_APP_GUARD_EVENT, WPARAM(code), LPARAM(0));
        }
    }
}

/// `WM_APP_GUARD_EVENT` on the bar: the toast for a guard event.
pub fn event_text(code: usize) -> Option<(&'static str, bool)> {
    match code {
        EVENT_STORM => Some(("Windows keeps showing its taskbar \u{2014} AetherShell is holding it back", false)),
        EVENT_WATCHDOG => Some(("Windows Start needed attention, unfrozen", false)),
        EVENT_FREEZE_FAILED => Some(("Couldn't pause Windows Start or Search; they keep running", false)),
        _ => None,
    }
}

fn post_sync() {
    let tid = GUARD_TID.load(Ordering::Acquire);
    if tid != 0 {
        // SAFETY: posting our private message to our own guard thread.
        unsafe {
            let _ = PostThreadMessageW(tid, MSG_SYNC, WPARAM(0), LPARAM(0));
        }
    }
}

fn ensure_thread() {
    if GUARD_TID.load(Ordering::Acquire) != 0 {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("aether-shellguard".into()).stack_size(256 * 1024).spawn(move || guard_thread(tx));
    if spawned.is_ok() {
        let tid = rx.recv_timeout(Duration::from_millis(500)).unwrap_or(0);
        GUARD_TID.store(tid, Ordering::Release);
    }
}

fn guard_thread(tx: std::sync::mpsc::Sender<u32>) {
    let mut msg = MSG::default();
    // SAFETY: creates this thread's message queue before its id is published.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    // SAFETY: plain query.
    let tid = unsafe { GetCurrentThreadId() };
    let _ = tx.send(tid);
    let mut hooks = tray_lock::Hooks::default();
    let mut rescan = false;
    enforce(&mut hooks, &mut rescan);
    // SAFETY: dedicated message loop of the guard thread; hooks and timers belong to it.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let slot = if msg.message == WM_TIMER && msg.hwnd.is_invalid() { timer_slot(msg.wParam.0) } else { None };
            match (msg.message, slot) {
                (MSG_SYNC, _) => enforce(&mut hooks, &mut rescan),
                (WM_TIMER, Some(TIMER_RESCAN)) => {
                    host_freeze::sync(&freeze_now());
                    watchdog::sync(host_freeze::frozen_count() > 0);
                }
                (WM_TIMER, Some(TIMER_COALESCE)) => {
                    kill_timer(TIMER_COALESCE);
                    tray_lock::on_coalesce_timer();
                }
                (WM_TIMER, Some(TIMER_PEEK)) => {
                    kill_timer(TIMER_PEEK);
                    tray_lock::end_peek();
                }
                (WM_TIMER, Some(TIMER_SWEEP)) => {
                    if replace_now() && !tray_lock::is_peeking() && !crate::frame::is_paused() {
                        tray_lock::sweep(hard_lock_now(), &mut hooks);
                    }
                }
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
    hooks.clear();
    host_freeze::resume_all();
    tray_lock::release();
    let _ = GUARD_TID.compare_exchange(tid, 0, Ordering::AcqRel, Ordering::Acquire);
}

/// Guard thread: hooks, lock and freezing to match the atomics.
fn enforce(hooks: &mut tray_lock::Hooks, rescan: &mut bool) {
    let replace = replace_now();
    hooks.sync(replace);
    if replace {
        tray_lock::apply(hard_lock_now());
        if !timer_armed(TIMER_SWEEP) {
            // Armed once: a MSG_SYNC never restarts the 2 s cadence.
            arm_timer(TIMER_SWEEP, SWEEP_MS);
        }
    } else {
        tray_lock::release();
        kill_timer(TIMER_SWEEP);
    }
    let kinds = freeze_now();
    host_freeze::sync(&kinds);
    let want_rescan = !kinds.is_empty();
    if want_rescan != *rescan {
        if want_rescan {
            arm_timer(TIMER_RESCAN, (host_freeze::RESCAN_SECS * 1000) as u32);
        } else {
            kill_timer(TIMER_RESCAN);
        }
        *rescan = want_rescan;
    }
    watchdog::sync(host_freeze::frozen_count() > 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_needs_replace_and_win_key() {
        let mut cfg = Config::default();
        assert!(wants(&cfg).is_idle());
        cfg.shell.hard_lock = true;
        cfg.shell.freeze_search = true;
        cfg.shell.freeze_widgets = true;
        assert!(wants(&cfg).is_idle(), "flags alone never lock or freeze");
        cfg.desktop.taskbar_mode = TaskbarMode::Replace;
        assert!(wants(&cfg).is_idle(), "the Win key must be ours too");
        cfg.replace_win_key = true;
        assert_eq!(wants(&cfg), GuardWants { hard_lock: true, freeze: vec![HostKind::Search, HostKind::Widgets] });
        cfg.desktop.taskbar_mode = TaskbarMode::AutoHide;
        assert!(wants(&cfg).is_idle());
    }

    #[test]
    fn default_config_never_starts_the_guard_thread() {
        sync(&Config::default());
        assert_eq!(GUARD_TID.load(Ordering::Acquire), 0);
        assert!(freeze_now().is_empty() && !hard_lock_now() && !replace_now());
        assert_eq!(kinds_from_bits(0b111), vec![HostKind::Start, HostKind::Search, HostKind::Widgets]);
        assert_eq!(kinds_from_bits(kind_bit(HostKind::Search)), vec![HostKind::Search]);
        assert!(event_text(EVENT_WATCHDOG).is_some_and(|(t, _)| t.contains("unfrozen")));
        assert_eq!(event_text(0), None);
        // No guard thread: a settings-change sync request is a no-op.
        request_sync();
        assert_eq!(GUARD_TID.load(Ordering::Acquire), 0);
        assert_eq!((TIMER_SWEEP, SWEEP_MS), (3, 2_000));
        assert!(!timer_armed(TIMER_SWEEP));
    }
}
