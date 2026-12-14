//! Taskbar lock on the guard thread: every Explorer tray (`Shell_TrayWnd`,
//! `Shell_SecondaryTrayWnd`) stays hidden while `taskbar_mode == Replace`.
//!
//! - Cloak (v6.0.1) = `WS_EX_LAYERED | WS_EX_TRANSPARENT`, layered alpha 0 and an empty window
//!   region, so even a tray Explorer reveals (auto-hide hover under the Dock, flashing apps,
//!   Explorer restart, wake/unlock, game exit) is invisible and click-through. Never moved or
//!   resized (that would make Explorer recompute the work area in a loop). Journaled first as
//!   `tray_lock.cloaked` / `prev_layered`.
//! - Hide = `ShowWindowAsync(SW_HIDE)` + `SetWindowPos(HWND_BOTTOM, … SWP_HIDEWINDOW |
//!   SWP_ASYNCWINDOWPOS)`; with `hard_lock` also `EnableWindow(FALSE)` (journaled first as
//!   `tray_lock` in `taskbar-journal.json`). The only place in the shell allowed to call
//!   `EnableWindow` (CI gate).
//! - Every enforcement is idempotent: a tray that is already cloaked, hidden (and disabled) gets
//!   zero Win32 mutations, so the lock never feeds Explorer events back into itself.
//! - Out-of-context WinEvent hooks scoped to Explorer's pid (`OBJID_WINDOW` + tray HWNDs only):
//!   `CREATE..SHOW`, `REORDER`, `STATECHANGE..LOCATIONCHANGE`, `UNCLOAKED`; plus a global
//!   `EVENT_SYSTEM_FOREGROUND`. No burst cap: every event re-hides at once (async calls).
//! - Storm detector: more than [`STORM_PER_SEC`] events/s for [`STORM_SECS`] s switches to one
//!   coalesced re-hide per [`COALESCE_MS`] (the cloak itself is still re-applied at once, so a
//!   storm never flashes) and shows a one-time toast.
//! - Self-heal: [`sweep`] every 2 s re-applies the lock only when a tray drifted.
//! - `TrayPeek` shows the tray until the first foreign foreground change or [`PEEK_SECS`].

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use aether_types::TrayLockJournal;
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GetWindowRgnBox, SetWindowRgn, NULLREGION};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetLayeredWindowAttributes, GetWindowLongPtrW, GetWindowThreadProcessId, IsHungAppWindow, IsWindow,
    IsWindowVisible, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindowAsync,
    EVENT_OBJECT_CREATE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER, EVENT_OBJECT_SHOW, EVENT_OBJECT_STATECHANGE,
    EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, HWND_BOTTOM, HWND_TOPMOST,
    LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNA, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_LAYERED,
    WS_EX_TRANSPARENT,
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
/// The trays were cloaked by us (layered alpha 0, click-through, empty region).
static CLOAKED: AtomicBool = AtomicBool::new(false);
/// The primary tray already had `WS_EX_LAYERED` before the cloak (kept on uncloak).
static PREV_LAYERED: AtomicBool = AtomicBool::new(false);
/// `TrayPeek` is showing the trays.
static PEEKING: AtomicBool = AtomicBool::new(false);
/// `GetTickCount64` deadline before which a foreground change will NOT prematurely end a peek
/// (prevents hiding our own popover or opening a tray app's context menu from cancelling the peek).
static PEEK_GRACE_UNTIL: AtomicU64 = AtomicU64::new(0);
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

const CLOAK_EX: isize = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;

fn ex_style(h: HWND) -> isize {
    // SAFETY: plain style query.
    unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) }
}

/// `(alpha, flags)` set through `SetLayeredWindowAttributes`, if any.
fn layered_alpha(h: HWND) -> Option<(u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS)> {
    let mut alpha = 0u8;
    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
    // SAFETY: out-pointers to locals; fails for windows without SLWA attributes.
    unsafe { GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut flags)) }.ok().map(|()| (alpha, flags))
}

/// The window region is set and empty.
fn region_empty(h: HWND) -> bool {
    let mut rc = RECT::default();
    // SAFETY: out-pointer to a local; returns ERROR (0) when no region is set.
    unsafe { GetWindowRgnBox(h, &mut rc) == NULLREGION }
}

/// Read-only: the tray is fully cloaked (layered + click-through, alpha 0, empty region).
fn is_cloaked(h: HWND) -> bool {
    // SAFETY: plain query.
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        return false;
    }
    ex_style(h) & CLOAK_EX == CLOAK_EX
        && layered_alpha(h).is_some_and(|(alpha, flags)| flags.0 & LWA_ALPHA.0 != 0 && alpha == 0)
        && region_empty(h)
}

/// Cloaks one tray, touching only what is missing. Never moves or resizes it.
fn cloak_one(h: HWND) {
    // SAFETY: style/attribute/region changes on a live, responsive tray window; the region handle
    // is owned by Windows once `SetWindowRgn` succeeds and deleted by us otherwise.
    unsafe {
        if !IsWindow(Some(h)).as_bool() || IsHungAppWindow(h).as_bool() {
            return;
        }
        let ex = ex_style(h);
        if ex & CLOAK_EX != CLOAK_EX {
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex | CLOAK_EX);
        }
        if !layered_alpha(h).is_some_and(|(alpha, flags)| flags.0 & LWA_ALPHA.0 != 0 && alpha == 0) {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
        }
        if !region_empty(h) {
            let rgn = CreateRectRgn(0, 0, 0, 0);
            if !rgn.is_invalid() && SetWindowRgn(h, Some(rgn), true) == 0 {
                let _ = DeleteObject(rgn.into());
            }
        }
    }
}

/// Undoes [`cloak_one`]: full region, alpha 255, click-through off; `WS_EX_LAYERED` is kept when
/// the tray had it before the cloak.
fn uncloak_one(h: HWND, preserve_layered: bool) {
    // SAFETY: style/attribute/region changes on a live, responsive tray window.
    unsafe {
        if !IsWindow(Some(h)).as_bool() || IsHungAppWindow(h).as_bool() {
            return;
        }
        let _ = SetWindowRgn(h, None, true);
        let ex = ex_style(h);
        if ex & WS_EX_LAYERED.0 as isize != 0 {
            // Opaque again before the style changes, so nothing flashes half-transparent.
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
        }
        let mut new_ex = ex & !(WS_EX_TRANSPARENT.0 as isize);
        if !preserve_layered {
            new_ex &= !(WS_EX_LAYERED.0 as isize);
        }
        if new_ex != ex {
            SetWindowLongPtrW(h, GWL_EXSTYLE, new_ex);
        }
    }
}

/// Read-only: the tray drifted from the lock (visible, uncloaked, or enabled under `hard`).
fn needs_rehide(h: HWND, hard: bool) -> bool {
    // SAFETY: plain queries.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return false;
        }
        IsWindowVisible(h).as_bool() || !is_cloaked(h) || (hard && IsWindowEnabled(h).as_bool())
    }
}

/// Brings one tray in line with the lock; strictly idempotent (no call when nothing drifted).
fn enforce_one(h: HWND, hard: bool) {
    if !is_cloaked(h) {
        cloak_one(h);
    }
    // SAFETY: plain visibility query.
    if unsafe { IsWindowVisible(h) }.as_bool() {
        hide_one(h);
    }
    set_enabled(h, !hard);
}

fn journal_lock(j: TrayLockJournal) {
    let _ = crate::taskbar_ctl::update_journal(|journal| journal.tray_lock = j);
}

fn lock_state() -> TrayLockJournal {
    TrayLockJournal {
        disabled: DISABLED.load(Ordering::Acquire),
        z_bottom: Z_BOTTOM.load(Ordering::Acquire),
        cloaked: CLOAKED.load(Ordering::Acquire),
        prev_layered: PREV_LAYERED.load(Ordering::Acquire),
    }
}

/// Guard thread: cloaks and hides every tray (and disables them with `hard`). Journals first.
pub fn apply(hard: bool) {
    if PEEKING.load(Ordering::Acquire) {
        return;
    }
    let trays = crate::taskbar_ctl::collect_tray_hwnds();
    if trays.is_empty() {
        return;
    }
    let had = lock_state();
    let prev_layered = if had.cloaked {
        had.prev_layered
    } else {
        let layered = ex_style(trays[0]) & WS_EX_LAYERED.0 as isize != 0;
        PREV_LAYERED.store(layered, Ordering::Release);
        layered
    };
    let want = TrayLockJournal { disabled: hard, z_bottom: true, cloaked: true, prev_layered };
    if want != had {
        // Journal before touching Explorer, so a crash always uncloaks and re-enables the trays.
        journal_lock(TrayLockJournal { disabled: want.disabled || had.disabled, ..want });
    }
    Z_BOTTOM.store(true, Ordering::Release);
    CLOAKED.store(true, Ordering::Release);
    for &h in &trays {
        enforce_one(h, hard);
    }
    DISABLED.store(hard, Ordering::Release);
    if want != had {
        journal_lock(want);
    }
}

/// Guard thread, every [`super::SWEEP_MS`]: re-scopes the hooks to a restarted Explorer and
/// re-applies the lock only when a tray drifted (otherwise zero mutations, zero journal writes).
pub(super) fn sweep(hard: bool, hooks: &mut Hooks) {
    let trays = crate::taskbar_ctl::collect_tray_hwnds();
    let pid = trays.first().map_or(0, |h| window_pid(*h));
    if pid != 0 && pid != hooks.explorer_pid {
        hooks.sync(true);
    }
    if trays.iter().any(|&h| needs_rehide(h, hard)) {
        apply(hard);
    }
}

/// Undoes [`apply`]: trays uncloaked, enabled and back in the topmost band (not shown: the
/// controller does that when the taskbar returns). Safe to call from any thread and when nothing
/// was applied.
pub fn release() {
    if !DISABLED.load(Ordering::Acquire) && !Z_BOTTOM.load(Ordering::Acquire) && !CLOAKED.load(Ordering::Acquire) {
        return;
    }
    unlock_with(&crate::taskbar_ctl::collect_tray_hwnds(), PREV_LAYERED.load(Ordering::Acquire));
    DISABLED.store(false, Ordering::Release);
    Z_BOTTOM.store(false, Ordering::Release);
    CLOAKED.store(false, Ordering::Release);
    PREV_LAYERED.store(false, Ordering::Release);
    journal_lock(TrayLockJournal::default());
}

/// Emergency restore (`--restore-taskbar`, `show_hidden_trays`): [`unlock_with`] dropping
/// `WS_EX_LAYERED`.
pub fn unlock(trays: &[HWND]) {
    unlock_with(trays, false);
}

/// Restore paths (exit, `--restore-windows`, guard EOF): uncloaks and re-enables `trays` and
/// returns them to the topmost band, before they are shown. `preserve_layered` keeps
/// `WS_EX_LAYERED` (journaled `prev_layered`).
pub fn unlock_with(trays: &[HWND], preserve_layered: bool) {
    for &h in trays {
        uncloak_one(h, preserve_layered);
        set_enabled(h, true);
        // SAFETY: async z-order change of a verified tray window.
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                let _ = SetWindowPos(
                    h,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS,
                );
            }
        }
    }
}

// ---- Peek ------------------------------------------------------------------------------------

/// `TrayPeek` on: shows (and enables) the trays without activation; ends after [`PEEK_SECS`] or on
/// a foreign foreground change once the short grace window elapses. Uncloak, enable and show all
/// run on the guard thread ([`peek_enforce`]), in that order and never blocking the UI.
pub fn start_peek() {
    start_peek_with_grace(1_200);
}

/// Like [`start_peek`], with an extended grace window so a tray app's right-click menu can open
/// and be interacted with without `on_foreground_change` immediately hiding the tray.
pub fn start_peek_with_grace(grace_ms: u64) {
    PEEK_GRACE_UNTIL.store(now_ms().saturating_add(grace_ms), Ordering::Release);
    PEEKING.store(true, Ordering::Release);
    super::post_sync();
}

/// Guard thread: a peek just started, so uncloak, enable, raise and show the trays (in that
/// order) once, and arm its end timer.
pub(super) fn peek_enforce() {
    if !PEEKING.load(Ordering::Acquire) || PEEK_ARMED.with(|a| a.replace(true)) {
        return;
    }
    let preserve = PREV_LAYERED.load(Ordering::Acquire);
    for h in crate::taskbar_ctl::collect_tray_hwnds() {
        uncloak_one(h, preserve);
        set_enabled(h, true);
        // SAFETY: async z-order change and show of a verified tray window without activation.
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                let _ = SetWindowPos(
                    h,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS,
                );
                let _ = ShowWindowAsync(h, SW_SHOWNA);
            }
        }
    }
    super::arm_timer(TIMER_PEEK, (PEEK_SECS * 1000) as u32);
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

/// A tray showed / moved / changed / was created: re-lock it now, or once per [`COALESCE_MS`]
/// while storming (the cloak is re-applied at once even then, so a storm never flashes).
fn on_tray_event(hwnd: HWND) {
    if !super::replace_now() || PEEKING.load(Ordering::Acquire) {
        return;
    }
    let hard = super::hard_lock_now();
    if !needs_rehide(hwnd, hard) {
        return;
    }
    let verdict = STORM.with(|s| s.borrow_mut().on_event(now_ms()));
    match verdict {
        StormVerdict::Immediate => enforce_one(hwnd, hard),
        StormVerdict::Coalesce | StormVerdict::CoalesceAndToast => {
            if !is_cloaked(hwnd) {
                cloak_one(hwnd);
            }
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

fn is_tray_popup_or_menu(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    // SAFETY: stack buffer of 64 UTF-16 units.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    if n == 0 {
        return false;
    }
    let cls = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    matches!(
        cls.as_str(),
        "#32768" | "TopLevelWindowForOverflowXamlIsland" | "NotifyIconOverflowWindow" | "Xaml_WindowedPopupClass"
    )
}

/// `EVENT_SYSTEM_FOREGROUND`: a tray in front is hidden and the previous window restored; a
/// foreign window ends a peek and closes the Start escape hatch once Start was left.
fn on_foreground_change(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    if is_tray(hwnd) {
        if super::replace_now() && !PEEKING.load(Ordering::Acquire) {
            enforce_one(hwnd, super::hard_lock_now());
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
        if PEEKING.load(Ordering::Acquire)
            && now_ms() >= PEEK_GRACE_UNTIL.load(Ordering::Acquire)
            && !is_tray_popup_or_menu(hwnd)
        {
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
    if is_tray_event(event) && is_tray(hwnd) {
        on_tray_event(hwnd);
    }
}

/// WinEvent ranges the tray lock hooks (scoped to Explorer's pid).
const TRAY_EVENT_RANGES: [(u32, u32); 4] = [
    (EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW),
    (EVENT_OBJECT_REORDER, EVENT_OBJECT_REORDER),
    (EVENT_OBJECT_STATECHANGE, EVENT_OBJECT_LOCATIONCHANGE),
    (EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED),
];

fn is_tray_event(event: u32) -> bool {
    TRAY_EVENT_RANGES.iter().any(|&(lo, hi)| (lo..=hi).contains(&event))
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
            for (lo, hi) in TRAY_EVENT_RANGES {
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
        assert!(!DISABLED.load(Ordering::Acquire) && !Z_BOTTOM.load(Ordering::Acquire) && !CLOAKED.load(Ordering::Acquire));
        assert_eq!(lock_state(), TrayLockJournal::default());
        release();
        assert!(!is_peeking());
        end_peek();
        assert!(!is_peeking());
    }

    #[test]
    fn hooks_cover_reveal_events_only() {
        for e in [
            EVENT_OBJECT_CREATE,
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_REORDER,
            EVENT_OBJECT_STATECHANGE,
            EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_UNCLOAKED,
        ] {
            assert!(is_tray_event(e), "{e:#x}");
        }
        assert_eq!((EVENT_OBJECT_REORDER, EVENT_OBJECT_STATECHANGE, EVENT_OBJECT_UNCLOAKED), (0x8004, 0x800A, 0x8018));
        // FOCUS (0x8005), NAMECHANGE (0x800C) and CLOAKED (0x8017) are not reveals.
        for e in [0x8005, 0x800C, 0x8017, EVENT_SYSTEM_FOREGROUND] {
            assert!(!is_tray_event(e), "{e:#x}");
        }
    }

    /// Real Win32 on a private, never-shown `STATIC` window of this test process (never Explorer).
    #[test]
    fn cloak_and_uncloak_round_trip_on_a_private_window() {
        use windows::core::w;
        use windows::Win32::Graphics::Gdi::RGN_ERROR;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP};

        // SAFETY: creates (and below destroys) a window owned by this test thread.
        let hwnd = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("aether-tray-lock-test"), WS_POPUP, 0, 0, 120, 40, None, None, None, None)
        }
        .expect("test window");
        let rgn = |h| {
            let mut rc = RECT::default();
            // SAFETY: out-pointer to a local.
            unsafe { GetWindowRgnBox(h, &mut rc) }
        };
        // SAFETY: plain query.
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        assert!(!is_cloaked(hwnd));
        assert_eq!(rgn(hwnd), RGN_ERROR, "no region yet");
        assert!(needs_rehide(hwnd, false));

        // 1. Cloak: layered + click-through, alpha 0, empty region; then strictly idempotent.
        cloak_one(hwnd);
        assert_eq!(ex_style(hwnd) & CLOAK_EX, CLOAK_EX);
        let (alpha, flags) = layered_alpha(hwnd).expect("SLWA attributes");
        assert!(alpha == 0 && flags.0 & LWA_ALPHA.0 != 0);
        assert_eq!(rgn(hwnd), NULLREGION, "GetWindowRgnBox works on a hidden window");
        assert!(is_cloaked(hwnd));
        assert!(!needs_rehide(hwnd, false));
        let before = ex_style(hwnd);
        enforce_one(hwnd, false);
        assert!(is_cloaked(hwnd) && ex_style(hwnd) == before && !needs_rehide(hwnd, false));
        // SAFETY: plain query; a hard lock also wants the window disabled.
        assert_eq!(needs_rehide(hwnd, true), unsafe { IsWindowEnabled(hwnd) }.as_bool());

        // 2. Uncloak without `prev_layered`: both styles gone, region and alpha restored.
        uncloak_one(hwnd, false);
        assert_eq!(ex_style(hwnd) & CLOAK_EX, 0);
        assert!(layered_alpha(hwnd).is_none(), "not layered any more");
        assert_eq!(rgn(hwnd), RGN_ERROR, "full window region again");
        assert!(!is_cloaked(hwnd));

        // 3. Re-cloak, uncloak with `prev_layered`: WS_EX_LAYERED kept opaque, click-through off.
        cloak_one(hwnd);
        assert!(is_cloaked(hwnd));
        uncloak_one(hwnd, true);
        let ex = ex_style(hwnd);
        assert!(ex & WS_EX_LAYERED.0 as isize != 0 && ex & WS_EX_TRANSPARENT.0 as isize == 0);
        let (alpha, flags) = layered_alpha(hwnd).expect("SLWA attributes");
        assert!(alpha == 255 && flags.0 & LWA_ALPHA.0 != 0);
        assert_eq!(rgn(hwnd), RGN_ERROR);
        assert!(!is_cloaked(hwnd));

        // SAFETY: our own window, destroyed on its creating thread.
        unsafe { DestroyWindow(hwnd) }.expect("destroy test window");
    }
}
