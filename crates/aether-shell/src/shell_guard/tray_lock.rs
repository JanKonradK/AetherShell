//! Taskbar lock on the guard thread: every Explorer tray (`Shell_TrayWnd`,
//! `Shell_SecondaryTrayWnd`) stays hidden while `taskbar_mode == Replace`.
//!
//! - Hide = `ShowWindowAsync(SW_HIDE)` + `SetWindowPos(HWND_BOTTOM, … SWP_HIDEWINDOW |
//!   SWP_ASYNCWINDOWPOS)`; with `hard_lock` also `EnableWindow(FALSE)` (journaled first as
//!   `tray_lock` in `taskbar-journal.json`). The only place in the shell allowed to call
//!   `EnableWindow` (CI gate).
//! - Out-of-context WinEvent hooks: `EVENT_OBJECT_CREATE..EVENT_OBJECT_SHOW` and
//!   `EVENT_OBJECT_LOCATIONCHANGE` scoped to Explorer's pid (`OBJID_WINDOW` + tray HWNDs only), and a
//!   global `EVENT_SYSTEM_FOREGROUND`. No burst cap: every event re-hides at once (async calls).
//! - Storm detector: more than [`STORM_PER_SEC`] events/s for [`STORM_SECS`] s switches to one
//!   coalesced re-hide per [`COALESCE_MS`] and shows a one-time toast.
//! - `TrayPeek` shows the tray until the first foreign foreground change or [`PEEK_SECS`].

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use aether_types::TrayLockJournal;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetWindowThreadProcessId, IsHungAppWindow, IsWindow, IsWindowVisible, SetForegroundWindow,
    SetWindowPos, ShowWindowAsync, EVENT_OBJECT_CREATE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW,
    EVENT_SYSTEM_FOREGROUND, HWND_BOTTOM, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SW_HIDE, SW_SHOWNA, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

use super::{TIMER_COALESCE, TIMER_PEEK};

/// Storm threshold: events per second …
pub const STORM_PER_SEC: u32 = 20;
/// … sustained for this many seconds.
pub const STORM_SECS: u32 = 3;
/// Coalesced re-hide period while storming.
pub const COALESCE_MS: u32 = 250;
/// A peek ends on its own after this long.
pub const PEEK_SECS: u64 = 8;

/// The trays are disabled by us (`EnableWindow(FALSE)`).
static DISABLED: AtomicBool = AtomicBool::new(false);
/// The trays were pushed to `HWND_BOTTOM` by us.
static Z_BOTTOM: AtomicBool = AtomicBool::new(false);
/// `TrayPeek` is showing the trays.
static PEEKING: AtomicBool = AtomicBool::new(false);
/// Escape hatch opened at (`GetTickCount64` ms) / Start seen in front since.
static HATCH_AT: AtomicU64 = AtomicU64::new(0);
static HATCH_SEEN: AtomicBool = AtomicBool::new(false);

/// One-second event buckets: `Immediate` hides at once, `Coalesce` defers to the 250 ms timer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StormDetector {
    bucket_start: u64,
    count: u32,
    hot_secs: u32,
    coalescing: bool,
    toasted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StormVerdict {
    Immediate,
    Coalesce,
    /// Coalesce, and show the one-time toast.
    CoalesceAndToast,
}

impl StormDetector {
    pub fn on_event(&mut self, now_ms: u64) -> StormVerdict {
        let elapsed = now_ms.saturating_sub(self.bucket_start);
        if elapsed >= 1000 {
            // Close the bucket; a gap of more than one second cools everything down.
            let hot = self.count > STORM_PER_SEC && elapsed < 2000;
            self.hot_secs = if hot { self.hot_secs + 1 } else { 0 };
            if self.hot_secs == 0 {
                self.coalescing = false;
            }
            self.bucket_start = now_ms;
            self.count = 0;
        }
        self.count += 1;
        if !self.coalescing && self.hot_secs >= STORM_SECS {
            self.coalescing = true;
            if !std::mem::replace(&mut self.toasted, true) {
                return StormVerdict::CoalesceAndToast;
            }
        }
        if self.coalescing {
            StormVerdict::Coalesce
        } else {
            StormVerdict::Immediate
        }
    }

    #[cfg(test)]
    pub fn is_coalescing(&self) -> bool {
        self.coalescing
    }
}

thread_local! {
    static STORM: RefCell<StormDetector> = RefCell::new(StormDetector::default());
    static COALESCE_ARMED: Cell<bool> = const { Cell::new(false) };
    /// Last foreground window that was not a tray (restored when the tray grabs the foreground).
    static LAST_FG: Cell<isize> = const { Cell::new(0) };
    /// The peek end timer is armed.
    static PEEK_ARMED: Cell<bool> = const { Cell::new(false) };
}

fn now_ms() -> u64 {
    // SAFETY: plain query.
    unsafe { GetTickCount64() }
}

/// `Shell_TrayWnd` / `Shell_SecondaryTrayWnd`.
pub fn is_tray(hwnd: HWND) -> bool {
    let mut cls = [0u16; 64];
    // SAFETY: fixed buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut cls) };
    let name = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
    name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd"
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: out-pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Async hide of one tray: never blocks on Explorer.
fn hide_one(h: HWND) {
    // SAFETY: async calls on a verified tray window.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return;
        }
        let _ = ShowWindowAsync(h, SW_HIDE);
        let _ = SetWindowPos(
            h,
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_HIDEWINDOW | SWP_ASYNCWINDOWPOS,
        );
    }
}

/// `EnableWindow` on a tray unless Explorer is hung (a hung window would block this thread).
fn set_enabled(h: HWND, on: bool) {
    // SAFETY: plain queries; EnableWindow on a live, responsive tray window.
    unsafe {
        if !IsWindow(Some(h)).as_bool() || IsHungAppWindow(h).as_bool() {
            return;
        }
        if IsWindowEnabled(h).as_bool() != on {
            let _ = EnableWindow(h, on);
        }
    }
}

fn journal_lock(j: TrayLockJournal) {
    let _ = crate::taskbar_ctl::update_journal(|journal| journal.tray_lock = j);
}

/// Guard thread: hides every tray (and disables them with `hard`). Journals first.
pub fn apply(hard: bool) {
    if PEEKING.load(Ordering::Acquire) {
        return;
    }
    let trays = crate::taskbar_ctl::collect_tray_hwnds();
    if trays.is_empty() {
        return;
    }
    let want = TrayLockJournal { disabled: hard, z_bottom: true };
    let had = TrayLockJournal { disabled: DISABLED.load(Ordering::Acquire), z_bottom: Z_BOTTOM.load(Ordering::Acquire) };
    if want != had {
        // Journal before touching Explorer, so a crash always re-enables the trays.
        journal_lock(TrayLockJournal { disabled: want.disabled || had.disabled, z_bottom: true });
    }
    Z_BOTTOM.store(true, Ordering::Release);
    for &h in &trays {
        hide_one(h);
        set_enabled(h, !hard);
    }
    DISABLED.store(hard, Ordering::Release);
    if want != had {
        journal_lock(want);
    }
}

/// Undoes [`apply`]: trays enabled and back in the topmost band (not shown: the controller does
/// that when the taskbar returns). Safe to call from any thread and when nothing was applied.
pub fn release() {
    if !DISABLED.load(Ordering::Acquire) && !Z_BOTTOM.load(Ordering::Acquire) {
        return;
    }
    unlock(&crate::taskbar_ctl::collect_tray_hwnds());
    DISABLED.store(false, Ordering::Release);
    Z_BOTTOM.store(false, Ordering::Release);
    journal_lock(TrayLockJournal::default());
}

/// Restore paths (exit, `--restore-windows`, guard EOF): re-enables `trays` and returns them to
/// the topmost band, before they are shown.
pub fn unlock(trays: &[HWND]) {
    for &h in trays {
        set_enabled(h, true);
        // SAFETY: async z-order change of a verified tray window.
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            }
        }
    }
}

// ---- Peek ------------------------------------------------------------------------------------

/// `TrayPeek` on: shows (and enables) the trays without activation; ends after [`PEEK_SECS`] or on
/// the first foreign foreground change.
pub fn start_peek() {
    PEEKING.store(true, Ordering::Release);
    // Enabling (EnableWindow may block on Explorer) and the end timer run on the guard thread.
    super::post_sync();
    for h in crate::taskbar_ctl::collect_tray_hwnds() {
        // SAFETY: async show of a verified tray window without activation.
        unsafe {
            let _ = ShowWindowAsync(h, SW_SHOWNA);
        }
    }
}

/// Guard thread: a peek is running, so enable the trays and arm its end timer.
pub(super) fn peek_enforce() {
    if !PEEKING.load(Ordering::Acquire) {
        return;
    }
    for h in crate::taskbar_ctl::collect_tray_hwnds() {
        set_enabled(h, true);
    }
    if !PEEK_ARMED.with(|a| a.replace(true)) {
        super::arm_timer(TIMER_PEEK, (PEEK_SECS * 1000) as u32);
    }
}

/// Ends a peek (timer, foreground change, toggle). Re-hiding follows on the next enforce.
pub fn end_peek() {
    if PEEKING.swap(false, Ordering::AcqRel) {
        super::post_sync();
    }
}

pub fn is_peeking() -> bool {
    PEEKING.load(Ordering::Acquire)
}

/// Escape hatch: opened now; [`on_foreground_change`] closes it once Start lost the foreground.
pub fn hatch_opened() {
    HATCH_AT.store(now_ms(), Ordering::Release);
    HATCH_SEEN.store(false, Ordering::Release);
}

// ---- Event handling (guard thread) -----------------------------------------------------------

/// A tray showed / moved / was created: hide it now, or once per [`COALESCE_MS`] while storming.
fn on_tray_event(hwnd: HWND) {
    if !super::replace_now() || PEEKING.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: plain visibility query.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return;
    }
    let verdict = STORM.with(|s| s.borrow_mut().on_event(now_ms()));
    match verdict {
        StormVerdict::Immediate => hide_one(hwnd),
        StormVerdict::Coalesce | StormVerdict::CoalesceAndToast => {
            if verdict == StormVerdict::CoalesceAndToast {
                super::notify(super::EVENT_STORM);
            }
            if !COALESCE_ARMED.with(|c| c.replace(true)) {
                super::arm_timer(TIMER_COALESCE, COALESCE_MS);
            }
        }
    }
}

/// The coalesced re-hide.
pub(super) fn on_coalesce_timer() {
    COALESCE_ARMED.with(|c| c.set(false));
    if super::replace_now() && !PEEKING.load(Ordering::Acquire) {
        apply(super::hard_lock_now());
    }
}

/// `EVENT_SYSTEM_FOREGROUND`: a tray in front is hidden and the previous window restored; a
/// foreign window ends a peek and closes the Start escape hatch once Start was left.
fn on_foreground_change(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    if is_tray(hwnd) {
        if super::replace_now() && !PEEKING.load(Ordering::Acquire) {
            hide_one(hwnd);
            let last = LAST_FG.with(Cell::get);
            if last != 0 {
                // SAFETY: best effort; Windows may refuse the foreground change.
                unsafe {
                    let _ = SetForegroundWindow(HWND(last as *mut _));
                }
            }
        }
        return;
    }
    let own = window_pid(hwnd) == std::process::id();
    if !own {
        LAST_FG.with(|c| c.set(hwnd.0 as isize));
        if PEEKING.load(Ordering::Acquire) {
            end_peek();
        }
    }
    if super::start_hatch_open() {
        let start = crate::dock::window::query_exe(window_pid(hwnd))
            .is_some_and(|p| p.rsplit(['\\', '/']).next().is_some_and(|f| f.eq_ignore_ascii_case("StartMenuExperienceHost.exe")));
        if start {
            HATCH_SEEN.store(true, Ordering::Release);
        } else if HATCH_SEEN.load(Ordering::Acquire) || now_ms().saturating_sub(HATCH_AT.load(Ordering::Acquire)) > 10_000 {
            super::close_start_hatch();
        }
    }
}

unsafe extern "system" fn on_object(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    // OBJID_WINDOW / CHILDID_SELF only: the tray window itself, never its children.
    if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    if (event == EVENT_OBJECT_LOCATIONCHANGE || (EVENT_OBJECT_CREATE..=EVENT_OBJECT_SHOW).contains(&event)) && is_tray(hwnd) {
        on_tray_event(hwnd);
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    on_foreground_change(hwnd);
}

/// The guard thread's WinEvent hooks, re-scoped when Explorer restarts.
#[derive(Default)]
pub struct Hooks {
    explorer_pid: u32,
    object: Vec<HWINEVENTHOOK>,
    foreground: Option<HWINEVENTHOOK>,
}

impl Hooks {
    /// Installs the hooks while `replace` (or a peek / escape hatch needs the foreground watch).
    pub fn sync(&mut self, replace: bool) {
        let pid = if replace { crate::taskbar_ctl::collect_tray_hwnds().first().map_or(0, |h| window_pid(*h)) } else { 0 };
        if pid != self.explorer_pid || !replace {
            for h in self.object.drain(..) {
                // SAFETY: installed by this thread.
                unsafe {
                    let _ = UnhookWinEvent(h);
                }
            }
            self.explorer_pid = 0;
        }
        if replace && pid != 0 && self.object.is_empty() {
            for (lo, hi) in [(EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW), (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE)] {
                // SAFETY: out-of-context hook scoped to Explorer's pid; callbacks arrive on this
                // thread's message loop.
                let h = unsafe { SetWinEventHook(lo, hi, None, Some(on_object), pid, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
                if !h.is_invalid() {
                    self.object.push(h);
                }
            }
            self.explorer_pid = pid;
        }
        let want_fg = replace || super::start_hatch_open();
        match (want_fg, self.foreground) {
            (true, None) => {
                // SAFETY: global out-of-context foreground hook on this thread.
                let h = unsafe {
                    SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT)
                };
                self.foreground = (!h.is_invalid()).then_some(h);
            }
            (false, Some(h)) => {
                // SAFETY: installed by this thread.
                unsafe {
                    let _ = UnhookWinEvent(h);
                }
                self.foreground = None;
            }
            _ => {}
        }
        peek_enforce();
        if !PEEKING.load(Ordering::Acquire) && PEEK_ARMED.with(|a| a.replace(false)) {
            super::kill_timer(TIMER_PEEK);
        }
    }

    pub fn clear(&mut self) {
        self.sync(false);
        if let Some(h) = self.foreground.take() {
            // SAFETY: installed by this thread.
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storm_detector_needs_three_hot_seconds_then_coalesces_and_toasts_once() {
        let mut s = StormDetector::default();
        // A burst of 30 events in one second is still handled immediately (no burst cap).
        for i in 0..30 {
            assert_eq!(s.on_event(1000 + i), StormVerdict::Immediate);
        }
        // Two more hot seconds.
        for sec in 1..3u64 {
            for i in 0..25 {
                assert_eq!(s.on_event(1000 + sec * 1000 + i), StormVerdict::Immediate, "sec {sec}");
            }
        }
        // The fourth second closes the third hot bucket: coalesce, toast once.
        assert_eq!(s.on_event(4000), StormVerdict::CoalesceAndToast);
        assert!(s.is_coalescing());
        assert_eq!(s.on_event(4001), StormVerdict::Coalesce);
        // A calm second ends the storm; a later storm never toasts again.
        assert_eq!(s.on_event(5500), StormVerdict::Immediate, "only 2 events in the last bucket");
        assert!(!s.is_coalescing());
        let mut t = 7000;
        for _ in 0..3 {
            for i in 0..25 {
                s.on_event(t + i);
            }
            t += 1000;
        }
        assert_eq!(s.on_event(t), StormVerdict::Coalesce, "toast is one-time");
    }

    #[test]
    fn quiet_gaps_reset_the_detector() {
        let mut s = StormDetector::default();
        for sec in 0..2u64 {
            for i in 0..25 {
                s.on_event(10_000 + sec * 1000 + i);
            }
        }
        // A 5 s gap: the hot streak is gone.
        assert_eq!(s.on_event(17_000), StormVerdict::Immediate);
        assert_eq!(s.on_event(17_001), StormVerdict::Immediate);
        assert!(STORM_PER_SEC == 20 && STORM_SECS == 3 && COALESCE_MS == 250 && PEEK_SECS == 8);
    }

    #[test]
    fn release_without_a_lock_touches_nothing() {
        assert!(!DISABLED.load(Ordering::Acquire) && !Z_BOTTOM.load(Ordering::Acquire));
        release();
        assert!(!is_peeking());
        end_peek();
        assert!(!is_peeking());
    }
}
