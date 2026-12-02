//! Opt-in journaled Windows taskbar controller & tagged `Win+N` notification trigger.
//!
//! Safety invariants:
//! - Default `TaskbarMode::Untouched` never queries or mutates Explorer's taskbar.
//! - Every `AutoHide` / `Replace` change atomically writes `%LOCALAPPDATA%\AetherShell\taskbar-journal.json`
//!   BEFORE mutating Explorer and refuses to mutate if the out-of-process `--guard` watchdog fails to start.
//! - Clean exit and crash recovery restore the recorded state via `ShowWindowAsync` and retain the
//!   journal whenever Explorer is unavailable or rejects restoration.
//! - `trigger_notification_center()` uses `HOOK_TAG`-tagged `Win+N` (Probe C verified).
//! - `Replace` = verified `ABS_AUTOHIDE` + `SW_HIDE`: auto-hide releases the 48 px work-area strip
//!   Explorer would otherwise keep reserved for a hidden taskbar.
//! - Every auto-hide write is read back through `ABM_GETSTATE`; a mismatch is an error, never `true`.
//! - While `Replace` is active, a rate-limited out-of-context `EVENT_OBJECT_SHOW` hook (Explorer's
//!   pid only) re-hides `Shell_TrayWnd` / `Shell_SecondaryTrayWnd`; [`reassert`] retries at 0.5 s and
//!   2 s after Explorer restarts or displays change. [`peek_tray`] shows the tray temporarily.

use std::cell::Cell;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aether_types::TaskbarMode;
use serde::{Deserialize, Serialize};
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VK_LWIN,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetClassNameW, GetWindowThreadProcessId, IsWindow, IsWindowVisible, KillTimer,
    SetTimer, ShowWindowAsync, EVENT_OBJECT_SHOW, SW_HIDE, SW_SHOWNA, SW_SHOWNOACTIVATE, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS,
};

use crate::guard_role::{spawn_guard, GuardHandle};
use crate::win_key::HOOK_TAG;

pub const CONFIRM_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskbarJournal {
    pub schema_version: u32,
    pub mode: TaskbarMode,
    pub prev_autohide: bool,
    pub owner_pid: u32,
    pub written_epoch: u64,
}

/// 10-second Keep/Revert guard for opt-in taskbar mode transitions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskbarConfirmGuard {
    previous_mode: Option<TaskbarMode>,
    deadline: Option<Instant>,
}

impl TaskbarConfirmGuard {
    /// Starts or extends the countdown while preserving the original unconfirmed `previous_mode`.
    pub fn arm(&mut self, prev: TaskbarMode, now: Instant) {
        if self.previous_mode.is_none() {
            self.previous_mode = Some(prev);
        }
        self.deadline = Some(now + Duration::from_secs(CONFIRM_SECS));
    }

    pub fn confirm(&mut self) -> bool {
        let had = self.previous_mode.take().is_some();
        self.deadline = None;
        had
    }

    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.previous_mode.is_some()
    }

    #[cfg(test)]
    pub fn remaining_secs(&self, now: Instant) -> Option<u64> {
        let d = self.deadline?;
        self.previous_mode?;
        Some(d.saturating_duration_since(now).as_secs())
    }

    pub fn revert_if_expired(&mut self, now: Instant) -> Option<TaskbarMode> {
        let deadline = self.deadline?;
        if now < deadline {
            return None;
        }
        self.deadline = None;
        self.previous_mode.take()
    }
}

#[derive(Default)]
pub struct TaskbarController {
    current_mode: TaskbarMode,
    guard: Option<GuardHandle>,
    pub confirm_guard: TaskbarConfirmGuard,
}

impl TaskbarController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_mode(&self) -> TaskbarMode {
        self.current_mode
    }

    pub fn apply_mode(&mut self, mode: TaskbarMode) -> Result<(), String> {
        if mode == self.current_mode {
            return Ok(());
        }
        if mode == TaskbarMode::Untouched {
            restore_from_journal()?;
            self.guard = None;
            self.current_mode = TaskbarMode::Untouched;
            set_active(TaskbarMode::Untouched, false);
            return Ok(());
        }

        let journal_path = default_journal_path();
        let had_journal = journal_path.exists();
        let prev_autohide = match read_journal_at(&journal_path) {
            Some(existing) => existing.prev_autohide,
            None => query_autohide_state()?,
        };
        let tray_hwnds = collect_tray_hwnds();
        if tray_hwnds.is_empty() {
            return Err("Explorer taskbar window unavailable".into());
        }

        let journal = TaskbarJournal {
            schema_version: 1,
            mode,
            prev_autohide,
            owner_pid: std::process::id(),
            written_epoch: chrono::Utc::now().timestamp().max(0) as u64,
        };
        write_journal_at(&journal_path, &journal)?;

        if self.guard.is_none() {
            let Some(guard) = spawn_guard() else {
                if !had_journal {
                    let _ = fs::remove_file(&journal_path);
                }
                return Err("Taskbar watchdog could not start; taskbar left untouched".into());
            };
            self.guard = Some(guard);
        }

        let applied = match mode {
            TaskbarMode::AutoHide => {
                show_tray_hwnds(&tray_hwnds);
                set_autohide_state(true)
            }
            // Auto-hide first: a hidden tray that still reserves its work area leaves a dead strip.
            TaskbarMode::Replace => set_autohide_state(true).map(|()| hide_tray_hwnds(&tray_hwnds)),
            TaskbarMode::Untouched => Ok(()),
        };
        if let Err(e) = applied {
            if !had_journal {
                // Nothing was ours before this call: put Explorer back exactly as journaled.
                let _ = restore_from_journal_at(&journal_path, None);
            }
            return Err(format!("Taskbar change failed: {e}"));
        }
        self.current_mode = mode;
        set_active(mode, prev_autohide);
        Ok(())
    }

    pub fn restore_on_exit(&mut self) {
        if self.current_mode != TaskbarMode::Untouched {
            let _ = restore_from_journal();
            self.current_mode = TaskbarMode::Untouched;
        }
        set_active(TaskbarMode::Untouched, false);
        self.guard = None;
    }
}

thread_local! {
    /// Mode the UI thread last applied successfully (mirrors `TaskbarController::current_mode`, so
    /// timers and WinEvent callbacks never need to borrow `APP`).
    static ACTIVE: Cell<TaskbarMode> = const { Cell::new(TaskbarMode::Untouched) };
    /// Auto-hide state before we took over (rewritten into the journal if it goes missing).
    static PREV_AUTOHIDE: Cell<bool> = const { Cell::new(false) };
    /// `TrayPeek` is showing the tray: the watcher and reassert leave it alone.
    static PEEKING: Cell<bool> = const { Cell::new(false) };
    /// `EVENT_OBJECT_SHOW` hook and the Explorer pid it is scoped to.
    static SHOW_HOOK: Cell<Option<(HWINEVENTHOOK, u32)>> = const { Cell::new(None) };
    /// Watcher rate limit: window start and hides performed in it.
    static HIDE_BUDGET: Cell<Option<(Instant, u32)>> = const { Cell::new(None) };
    /// Pending reassert retry timers (thread timers, `hwnd = NULL`).
    static RETRY_TIMERS: Cell<[usize; 2]> = const { Cell::new([0, 0]) };
}

/// Retry schedule after `TaskbarCreated` / `WM_DISPLAYCHANGE`.
const RETRY_MS: [u32; 2] = [500, 2_000];
/// Immediate re-hides allowed per window before the watcher defers to [`reassert`].
const HIDE_BURST: u32 = 4;
const HIDE_WINDOW: Duration = Duration::from_secs(1);

fn set_active(mode: TaskbarMode, prev_autohide: bool) {
    ACTIVE.with(|a| a.set(mode));
    PREV_AUTOHIDE.with(|p| p.set(prev_autohide));
    if mode != TaskbarMode::Replace {
        PEEKING.with(|p| p.set(false));
    }
    sync_show_hook(mode == TaskbarMode::Replace);
}

/// Mode currently enforced on Explorer.
#[cfg(test)]
pub fn active_mode() -> TaskbarMode {
    ACTIVE.with(Cell::get)
}

/// `TaskbarCreated` / `WM_DISPLAYCHANGE`: re-applies the active mode now, then again at 0.5 s and
/// 2 s (Explorer recreates secondary trays late). Calls within the window are debounced: the retry
/// schedule restarts instead of stacking.
pub fn reassert() {
    if ACTIVE.with(Cell::get) == TaskbarMode::Untouched {
        return;
    }
    let _ = reassert_now();
    schedule_retries();
}

fn schedule_retries() {
    let mut ids = RETRY_TIMERS.with(Cell::get);
    // SAFETY: thread timers owned by this (UI) thread; ids came from SetTimer.
    unsafe {
        for id in ids.iter_mut() {
            if *id != 0 {
                let _ = KillTimer(None, *id);
                *id = 0;
            }
        }
        ids[0] = SetTimer(None, 0, RETRY_MS[0], Some(on_retry_timer));
        ids[1] = SetTimer(None, 0, RETRY_MS[1], Some(on_retry_timer));
    }
    RETRY_TIMERS.with(|t| t.set(ids));
}

unsafe extern "system" fn on_retry_timer(_: HWND, _: u32, id: usize, _: u32) {
    let _ = KillTimer(None, id);
    let mut ids = RETRY_TIMERS.with(Cell::get);
    let last = ids[1] == id;
    for slot in ids.iter_mut() {
        if *slot == id {
            *slot = 0;
        }
    }
    RETRY_TIMERS.with(|t| t.set(ids));
    if let Err(e) = reassert_now() {
        if last {
            crate::app::set_bar_toast(format!("Taskbar: {e}"), false);
        }
    }
}

/// Re-applies the active mode without touching the controller: journal present (rewritten from
/// the cached previous state if it vanished), verified auto-hide, trays hidden for `Replace`.
fn reassert_now() -> Result<(), String> {
    let mode = ACTIVE.with(Cell::get);
    if mode == TaskbarMode::Untouched || PEEKING.with(Cell::get) {
        return Ok(());
    }
    let trays = collect_tray_hwnds();
    if trays.is_empty() {
        return Err("Explorer taskbar unavailable".into());
    }
    let path = default_journal_path();
    if read_journal_at(&path).is_none() {
        write_journal_at(
            &path,
            &TaskbarJournal {
                schema_version: 1,
                mode,
                prev_autohide: PREV_AUTOHIDE.with(Cell::get),
                owner_pid: std::process::id(),
                written_epoch: chrono::Utc::now().timestamp().max(0) as u64,
            },
        )?;
    }
    set_autohide_state(true)?;
    if mode == TaskbarMode::Replace {
        hide_tray_hwnds(&trays);
    }
    sync_show_hook(mode == TaskbarMode::Replace);
    Ok(())
}

/// Whether the hidden tray is currently peeking.
pub fn is_peeking() -> bool {
    PEEKING.with(Cell::get)
}

/// `TrayPeek`: `true` shows the hidden tray (`SW_SHOWNA`, no focus change) while `Replace` is
/// active; `false` ends the peek and re-hides it through [`reassert`].
pub fn peek_tray(show: bool) {
    if ACTIVE.with(Cell::get) != TaskbarMode::Replace {
        return;
    }
    if show {
        PEEKING.with(|p| p.set(true));
        // SAFETY: async show of verified tray windows without activation.
        unsafe {
            for h in collect_tray_hwnds() {
                let _ = ShowWindowAsync(h, SW_SHOWNA);
            }
        }
    } else {
        PEEKING.with(|p| p.set(false));
        reassert();
    }
}

/// Installs (or re-scopes after an Explorer restart) / removes the `EVENT_OBJECT_SHOW` watcher.
fn sync_show_hook(want: bool) {
    let explorer_pid = if want { find_primary_tray().map(window_pid).unwrap_or(0) } else { 0 };
    let current = SHOW_HOOK.with(Cell::get);
    if let Some((hook, pid)) = current {
        if want && pid == explorer_pid && explorer_pid != 0 {
            return;
        }
        // SAFETY: hook installed by this thread.
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
        SHOW_HOOK.with(|h| h.set(None));
    }
    if !want || explorer_pid == 0 {
        return;
    }
    // SAFETY: out-of-context hook scoped to Explorer's pid; callbacks arrive on this thread's
    // message loop; unhooked when Replace ends.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(on_object_show),
            explorer_pid,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if !hook.is_invalid() {
        SHOW_HOOK.with(|h| h.set(Some((hook, explorer_pid))));
    }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: out-pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn is_tray_class(hwnd: HWND) -> bool {
    let mut cls = [0u16; 64];
    // SAFETY: fixed buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut cls) };
    let name = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
    name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd"
}

/// Takes one unit of the watcher's hide budget; `false` once the burst is spent.
fn take_hide_budget(now: Instant) -> bool {
    let (start, used) = match HIDE_BUDGET.with(Cell::get) {
        Some((start, used)) if now.duration_since(start) < HIDE_WINDOW => (start, used),
        _ => (now, 0),
    };
    HIDE_BUDGET.with(|b| b.set(Some((start, used + 1))));
    used < HIDE_BURST
}

unsafe extern "system" fn on_object_show(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // OBJID_WINDOW / CHILDID_SELF only: the tray window itself, not its children.
    if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    if ACTIVE.with(Cell::get) != TaskbarMode::Replace || PEEKING.with(Cell::get) || !is_tray_class(hwnd) {
        return;
    }
    if take_hide_budget(Instant::now()) {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    } else {
        // Explorer keeps re-showing: stop fighting per event, settle through the retry schedule.
        schedule_retries();
    }
}

pub fn default_journal_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("AetherShell").join("taskbar-journal.json")
}

pub fn write_journal_at(path: &Path, journal: &TaskbarJournal) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("journal dir: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(journal).map_err(|e| format!("journal json: {e}"))?;
    {
        let mut f = File::create(&tmp).map_err(|e| format!("journal tmp: {e}"))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("journal write: {e}"))?;
        let _ = f.sync_all();
    }
    // `std::fs::rename` maps to `MOVEFILE_REPLACE_EXISTING` on Windows — atomic without pre-delete.
    fs::rename(&tmp, path)
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .map_err(|e| format!("journal commit: {e}"))
}

pub fn read_journal_at(path: &Path) -> Option<TaskbarJournal> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<TaskbarJournal>(&raw).ok()
}

/// Restores taskbar state if a journal exists on disk. Strict NO-OP when no journal exists.
pub fn restore_from_journal() -> Result<bool, String> {
    restore_from_journal_at(&default_journal_path(), None)
}

/// Restores taskbar state only if a journal belongs to `owner_pid` (when provided).
pub fn restore_from_journal_for_owner(owner_pid: Option<u32>) -> Result<bool, String> {
    restore_from_journal_at(&default_journal_path(), owner_pid)
}

pub fn restore_from_journal_at(path: &Path, expected_owner: Option<u32>) -> Result<bool, String> {
    if !path.exists() {
        return Ok(false);
    }
    let Some(j) = read_journal_at(path) else {
        return Err("Corrupt taskbar journal; keeping file for manual inspection".into());
    };
    if let Some(exp) = expected_owner {
        if j.owner_pid != exp {
            return Ok(false);
        }
    }
    let tray_hwnds = collect_tray_hwnds();
    if tray_hwnds.is_empty() {
        return Err("Explorer taskbar unavailable; retaining journal".into());
    }
    show_tray_hwnds(&tray_hwnds);
    set_autohide_state(j.prev_autohide)
        .map_err(|e| format!("Could not restore taskbar auto-hide ({e}); retaining journal"))?;
    let _ = fs::remove_file(path);
    Ok(true)
}

/// Emergency CLI recovery (`--restore-taskbar`): replays the journal if present, and always makes
/// sure every tray window is visible (even when the journal is corrupt).
pub fn restore_taskbar_emergency() -> Result<(), String> {
    let journal = restore_from_journal();
    let shown = show_hidden_trays();
    match journal {
        Ok(_) => Ok(()),
        Err(e) if shown => Err(format!("{e}; taskbar shown")),
        Err(e) => Err(e),
    }
}

/// Shows every hidden `Shell_TrayWnd` / `Shell_SecondaryTrayWnd`; `true` when any tray exists.
/// Showing is always the safe direction, so this needs no journal.
pub fn show_hidden_trays() -> bool {
    let trays = collect_tray_hwnds();
    for &hwnd in &trays {
        // SAFETY: read-only visibility query + non-blocking async restore on shell tray window.
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() && !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }
    !trays.is_empty()
}

/// Actual OS taskbar state for preset probing: `(autohide, primary tray visible)`; `None` when
/// Explorer's tray is unavailable.
pub fn probe_os_state() -> Option<(bool, bool)> {
    let tray = find_primary_tray()?;
    let autohide = query_autohide_state().ok()?;
    // SAFETY: read-only visibility query.
    let visible = unsafe { IsWindowVisible(tray).as_bool() };
    Some((autohide, visible))
}

/// Sends `HOOK_TAG`-tagged `Win+N` (`SendInput`) to open Windows 11 Notification Center (Probe C verified).
pub fn trigger_notification_center() -> Result<(), String> {
    let kb = |vk: u16, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: HOOK_TAG,
            },
        },
    };
    let seq = [
        kb(VK_LWIN.0, KEYBD_EVENT_FLAGS(0)),
        kb(b'N' as u16, KEYBD_EVENT_FLAGS(0)),
        kb(b'N' as u16, KEYEVENTF_KEYUP),
        kb(VK_LWIN.0, KEYEVENTF_KEYUP),
    ];
    // SAFETY: valid fixed-size keyboard INPUT array.
    let sent = unsafe { SendInput(&seq, std::mem::size_of::<INPUT>() as i32) };
    if sent == seq.len() as u32 {
        Ok(())
    } else {
        Err("Notification Center shortcut blocked by UIPI".into())
    }
}

fn find_primary_tray() -> Option<HWND> {
    // SAFETY: safe query against shell tray window class.
    let h = unsafe { FindWindowW(w!("Shell_TrayWnd"), None).ok()? };
    (!h.is_invalid()).then_some(h)
}

fn query_autohide_state() -> Result<bool, String> {
    let tray = find_primary_tray().ok_or_else(|| "Explorer Shell_TrayWnd not found".to_string())?;
    let mut abd = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: tray,
        ..Default::default()
    };
    // SAFETY: `cbSize` set; `ABM_GETSTATE` returns state bitmask cleanly.
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) };
    Ok((state as u32 & ABS_AUTOHIDE) != 0)
}

/// Writes the auto-hide bit (keeping always-on-top as Explorer reports it) and reads it back
/// through `ABM_GETSTATE`; `Err` unless Explorer reports the requested state.
fn set_autohide_state(autohide: bool) -> Result<(), String> {
    let tray = find_primary_tray().ok_or_else(|| "Explorer Shell_TrayWnd not found".to_string())?;
    let mut probe = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: tray, ..Default::default() };
    // SAFETY: `cbSize` set; read-only state query.
    let current = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut probe) } as u32;
    let want = autohide_bits(current, autohide);
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(25));
        }
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: tray,
            lParam: LPARAM(want as isize),
            ..Default::default()
        };
        // SAFETY: `cbSize` initialized; updates shell auto-hide state on live `Shell_TrayWnd`.
        unsafe {
            let _ = SHAppBarMessage(ABM_SETSTATE, &mut abd);
        }
        if query_autohide_state()? == autohide {
            return Ok(());
        }
    }
    Err(format!("Explorer kept auto-hide {}", if autohide { "off" } else { "on" }))
}

/// `ABM_SETSTATE` value: `current` with only `ABS_AUTOHIDE` changed.
fn autohide_bits(current: u32, autohide: bool) -> u32 {
    if autohide {
        current | ABS_AUTOHIDE
    } else {
        current & !ABS_AUTOHIDE
    }
}

fn collect_tray_hwnds() -> Vec<HWND> {
    let mut out = Vec::new();
    // SAFETY: read-only window enumeration of verified `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` classes.
    unsafe {
        if let Some(primary) = find_primary_tray() {
            out.push(primary);
        }
        unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
            let list = &mut *(lp.0 as *mut Vec<HWND>);
            let mut cls = [0u16; 64];
            let len = GetClassNameW(hwnd, &mut cls);
            if len > 0 {
                let name = String::from_utf16_lossy(&cls[..len as usize]);
                if name == "Shell_SecondaryTrayWnd" && !list.contains(&hwnd) {
                    list.push(hwnd);
                }
            }
            BOOL(1)
        }
        let _ = EnumWindows(Some(cb), LPARAM(&raw mut out as isize));
    }
    out
}

fn show_tray_hwnds(hwnds: &[HWND]) {
    // SAFETY: async non-blocking restore of valid verified tray HWNDs without stealing focus.
    unsafe {
        for &h in hwnds {
            if !h.is_invalid() && IsWindow(Some(h)).as_bool() {
                let _ = ShowWindowAsync(h, SW_SHOWNOACTIVATE);
            }
        }
    }
}

fn hide_tray_hwnds(hwnds: &[HWND]) {
    // SAFETY: async non-blocking hide of valid verified tray HWNDs per opt-in user setting.
    unsafe {
        for &h in hwnds {
            if !h.is_invalid() && IsWindow(Some(h)).as_bool() {
                let _ = ShowWindowAsync(h, SW_HIDE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_journal(tag: &str) -> (PathBuf, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aether-taskbar-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("taskbar-journal.json");
        (dir, file)
    }

    #[test]
    fn journal_atomic_round_trip_owner_check_and_missing_noop() {
        let (dir, path) = temp_journal("rt");
        // Missing journal must be a clean no-op without mutating anything.
        assert_eq!(restore_from_journal_at(&path, None), Ok(false));

        let j = TaskbarJournal {
            schema_version: 1,
            mode: TaskbarMode::AutoHide,
            prev_autohide: false,
            owner_pid: 42,
            written_epoch: 1_700_000_000,
        };
        write_journal_at(&path, &j).unwrap();
        assert_eq!(read_journal_at(&path), Some(j.clone()));
        // Rewriting over existing journal atomically updates it without leaving .tmp behind
        let mut j2 = j;
        j2.mode = TaskbarMode::Replace;
        write_journal_at(&path, &j2).unwrap();
        assert_eq!(read_journal_at(&path), Some(j2));
        assert!(!path.with_extension("json.tmp").exists());

        // Guard with mismatched owner PID leaves the newer journal untouched.
        assert_eq!(restore_from_journal_at(&path, Some(99)), Ok(false));
        assert!(path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn autohide_bits_touch_only_the_autohide_flag() {
        const ABS_ALWAYSONTOP: u32 = 2;
        assert_eq!(autohide_bits(0, true), ABS_AUTOHIDE);
        assert_eq!(autohide_bits(ABS_ALWAYSONTOP, true), ABS_ALWAYSONTOP | ABS_AUTOHIDE);
        assert_eq!(autohide_bits(ABS_ALWAYSONTOP | ABS_AUTOHIDE, false), ABS_ALWAYSONTOP);
        assert_eq!(autohide_bits(0, false), 0);
    }

    #[test]
    fn watcher_budget_limits_bursts() {
        let t0 = Instant::now();
        HIDE_BUDGET.with(|b| b.set(None));
        assert!((0..HIDE_BURST).all(|_| take_hide_budget(t0)));
        assert!(!take_hide_budget(t0 + Duration::from_millis(500)));
        assert!(take_hide_budget(t0 + HIDE_WINDOW + Duration::from_millis(1)));
    }

    #[test]
    fn untouched_default_never_touches_explorer() {
        assert_eq!(active_mode(), TaskbarMode::Untouched);
        // No-ops while untouched: no timers, no hook, no journal writes.
        reassert();
        peek_tray(true);
        assert!(RETRY_TIMERS.with(Cell::get) == [0, 0] && SHOW_HOOK.with(Cell::get).is_none());
        assert!(!PEEKING.with(Cell::get));
    }

    #[test]
    fn confirm_guard_preserves_original_mode_and_times_out() {
        let t0 = Instant::now();
        let mut g = TaskbarConfirmGuard::default();
        assert!(!g.is_active());
        g.arm(TaskbarMode::Untouched, t0);
        // Second mode transition before Keep/Expiry must keep original Untouched!
        g.arm(TaskbarMode::AutoHide, t0 + Duration::from_secs(2));
        assert!(g.is_active());
        assert_eq!(g.remaining_secs(t0 + Duration::from_secs(6)), Some(6));
        assert_eq!(g.revert_if_expired(t0 + Duration::from_secs(9)), None);
        assert_eq!(
            g.revert_if_expired(t0 + Duration::from_secs(CONFIRM_SECS + 2)),
            Some(TaskbarMode::Untouched)
        );
        assert!(!g.is_active());

        g.arm(TaskbarMode::AutoHide, t0);
        assert!(g.confirm());
        assert!(!g.is_active());
        assert_eq!(g.revert_if_expired(t0 + Duration::from_secs(20)), None);
    }
}
