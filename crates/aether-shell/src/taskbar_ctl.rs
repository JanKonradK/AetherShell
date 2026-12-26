//! Opt-in journaled Windows taskbar controller & tagged `Win+N` notification trigger.
//!
//! Safety invariants:
//! - Default `TaskbarMode::Untouched` never queries or mutates Explorer's taskbar.
//! - Every `AutoHide` / `Replace` change atomically writes `%LOCALAPPDATA%\AetherShell\taskbar-journal.json`
//!   BEFORE mutating Explorer and refuses to mutate if the out-of-process `--guard` watchdog fails to start.
//! - Clean exit and crash recovery restore the recorded state via `ShowWindowAsync` and retain the
//!   journal whenever Explorer is unavailable or rejects restoration.
//! - `trigger_notification_center()` uses `HOOK_TAG`-tagged `Win+N` (Probe C verified), or
//!   `ms-actioncenter:` while the read-only `NoWinKeys` policy makes Explorer ignore Win chords.
//! - v5.1 Full Shell desktop icons: the journal records `desktop_icons_hidden` BEFORE the icons are
//!   hidden; every restore path (exit, `WM_ENDSESSION`, guard EOF, startup recovery) shows them again.
//!   The journal keeps its v5.0 file name and only gains `#[serde(default)]` fields, so a v5.0
//!   build still parses it after a downgrade (trap T5).
//! - `Replace` = verified `ABS_AUTOHIDE` + `SW_HIDE`: auto-hide releases the 48 px work-area strip
//!   Explorer would otherwise keep reserved for a hidden taskbar.
//! - Every auto-hide write is read back through `ABM_GETSTATE`; a mismatch is an error, never `true`.
//! - While `Replace` is active, the `shell_guard` thread keeps `Shell_TrayWnd` /
//!   `Shell_SecondaryTrayWnd` hidden (uncapped WinEvent watcher, storm detector, optional hard lock);
//!   [`reassert`] retries at 0.5 s, 2 s and 5 s after Explorer restarts or displays change.
//!   [`peek_tray`] shows the tray until the first foreign foreground change or 8 s.
//! - v6.0 additive journal fields: `tray_lock` (trays disabled / pushed to the z-bottom) and
//!   `frozen` (suspended shell hosts). Every restore path resumes frozen hosts first, then
//!   re-enables the trays, then shows them.
//! - Mode state lives in atomics (timers and other threads never borrow `APP`).

use std::cell::Cell;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use aether_types::{FrozenHost, TaskbarMode, TrayLockJournal};
use serde::{Deserialize, Serialize};
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VK_LWIN,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetClassNameW, IsWindow, IsWindowVisible, KillTimer, SetTimer, ShowWindowAsync, SW_HIDE,
    SW_SHOWNOACTIVATE,
};

use crate::guard_role::{spawn_guard, GuardHandle};
use crate::win_key::HOOK_TAG;

/// Keep/Revert window after a taskbar mode change (single v6.0 window owned by `confirm`).
#[cfg(test)]
pub const CONFIRM_SECS: u64 = aether_types::CONFIRM_SECS;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskbarJournal {
    pub schema_version: u32,
    pub mode: TaskbarMode,
    pub prev_autohide: bool,
    pub owner_pid: u32,
    pub written_epoch: u64,
    /// v5.1: AetherShell hid the Explorer desktop icons (restored with the taskbar). Additive
    /// field: v5.0 ignores it, and v5.0 journals read as `false`.
    #[serde(default)]
    pub desktop_icons_hidden: bool,
    /// v6.0: the shell guard disabled the trays / pushed them to the z-bottom (additive).
    #[serde(default)]
    pub tray_lock: TrayLockJournal,
    /// v6.0: shell hosts suspended by the shell guard, journaled before each suspend (additive).
    #[serde(default)]
    pub frozen: Vec<FrozenHost>,
}

impl TaskbarJournal {
    fn new(mode: TaskbarMode, prev_autohide: bool, desktop_icons_hidden: bool) -> Self {
        Self {
            schema_version: 1,
            mode,
            prev_autohide,
            owner_pid: std::process::id(),
            written_epoch: chrono::Utc::now().timestamp().max(0) as u64,
            desktop_icons_hidden,
            tray_lock: TrayLockJournal::default(),
            frozen: Vec::new(),
        }
    }

    /// `self` with the guard's fields (`tray_lock`, `frozen`) carried over from `old`.
    fn carry(mut self, old: Option<&TaskbarJournal>) -> Self {
        if let Some(o) = old {
            self.tray_lock = o.tray_lock;
            self.frozen.clone_from(&o.frozen);
        }
        self
    }

    /// Nothing for a restore to do beyond the taskbar mode and icons.
    fn guard_idle(&self) -> bool {
        self.tray_lock == TrayLockJournal::default() && self.frozen.is_empty()
    }
}

/// Serialises read-modify-write of the journal between the UI and the guard threads.
static JOURNAL_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Guard thread: changes the guard's fields of the live journal (created as `Untouched` when the
/// taskbar has none). A no-op change never creates a journal.
pub fn update_journal(f: impl FnOnce(&mut TaskbarJournal)) -> Result<(), String> {
    let _g = JOURNAL_LOCK.lock();
    let path = default_journal_path();
    let existing = read_journal_at(&path);
    let had = existing.is_some();
    if !had && path.exists() {
        // Unparseable: never overwrite it (kept for manual inspection).
        return Err("Corrupt taskbar journal".into());
    }
    let mut j = existing.unwrap_or_else(|| TaskbarJournal::new(TaskbarMode::Untouched, query_autohide_state().unwrap_or(false), false));
    let before = j.clone();
    f(&mut j);
    if j == before || (!had && j.guard_idle()) {
        return Ok(());
    }
    write_journal_at(&path, &j)
}

/// Writes a controller journal, keeping the guard's fields of the journal on disk.
fn write_controller_journal(path: &Path, j: TaskbarJournal) -> Result<(), String> {
    let _g = JOURNAL_LOCK.lock();
    let old = read_journal_at(path);
    if old.is_none() && path.exists() {
        // Damaged: kept next to the new one for inspection.
        let _ = fs::rename(path, path.with_extension("bad.json"));
    }
    let j = j.carry(old.as_ref());
    write_journal_at(path, &j)
}

#[derive(Default)]
pub struct TaskbarController {
    current_mode: TaskbarMode,
    /// AetherShell hid the desktop icons (journaled).
    icons_hidden: bool,
    guard: Option<GuardHandle>,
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
        let leaving_replace = self.current_mode == TaskbarMode::Replace && mode != TaskbarMode::Replace;
        if leaving_replace {
            crate::shell_guard::set_replace(false);
            crate::shell_guard::tray_lock::release();
        }
        if mode == TaskbarMode::Untouched {
            let res = if self.icons_hidden {
                // Icons stay hidden: put the taskbar back but keep the journal for the icons.
                restore_taskbar_keep_icons(&default_journal_path())
            } else {
                restore_from_journal().map(|_| ())
            };
            if let Err(e) = res {
                if leaving_replace {
                    crate::shell_guard::set_replace(true);
                }
                return Err(e);
            }
            if !self.icons_hidden {
                self.guard = None;
            }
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

        let journal = TaskbarJournal::new(mode, prev_autohide, self.icons_hidden);
        write_controller_journal(&journal_path, journal)?;

        if let Err(e) = self.ensure_guard() {
            if !had_journal {
                let _ = fs::remove_file(&journal_path);
            }
            return Err(format!("{e}; taskbar left untouched"));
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
            if leaving_replace {
                crate::shell_guard::set_replace(true);
            }
            return Err(format!("Taskbar change failed: {e}"));
        }
        self.current_mode = mode;
        set_active(mode, prev_autohide);
        if mode == TaskbarMode::Replace {
            // Explorer may finish a delayed auto-hide reveal after the first hide: catch it.
            schedule_retries();
        }
        Ok(())
    }

    /// The guard may have been closed from outside: starts another one, or, when that fails, puts
    /// Windows back rather than run without a way back. `Ok(false)` = nothing was wrong.
    pub fn check_guard(&mut self) -> Result<bool, String> {
        let needed = self.current_mode != TaskbarMode::Untouched || self.icons_hidden;
        if !needed || self.guard.as_mut().is_some_and(GuardHandle::is_alive) {
            return Ok(false);
        }
        self.ensure_guard().map(|()| true).inspect_err(|_| self.restore_on_exit())
    }

    fn ensure_guard(&mut self) -> Result<(), String> {
        if self.guard.as_mut().is_some_and(|g| !g.is_alive()) {
            self.guard = None;
        }
        if self.guard.is_none() {
            self.guard = Some(spawn_guard().ok_or("Taskbar watchdog could not start")?);
        }
        Ok(())
    }

    /// Full Shell desktop icons. Hiding journals `desktop_icons_hidden` and starts the watchdog
    /// BEFORE touching Explorer, so a crash always shows them again; a user who already hides icons
    /// in Explorer is left alone (nothing to hide, nothing to restore later).
    pub fn set_desktop_icons_hidden(&mut self, hide: bool) -> Result<(), String> {
        if hide == self.icons_hidden {
            if hide {
                // Explorer may have recreated the desktop: assert again, journal untouched.
                aether_system::desktop_icons::set_hidden(true)?;
            }
            return Ok(());
        }
        let path = default_journal_path();
        if !hide {
            restore_icons()?;
            self.icons_hidden = false;
            ICONS_HIDDEN.store(false, Ordering::Release);
            return match read_journal_at(&path) {
                // The taskbar still needs its journal: keep it, without the icons flag.
                Some(mut j) if self.current_mode != TaskbarMode::Untouched || !j.guard_idle() => {
                    j.desktop_icons_hidden = false;
                    write_controller_journal(&path, j)
                }
                Some(_) => {
                    self.guard = None;
                    remove_journal(&path)
                }
                None => Ok(()),
            };
        }
        if aether_system::desktop_icons::user_hides_icons() {
            return Ok(());
        }
        let had_journal = path.exists();
        let journal = match read_journal_at(&path) {
            Some(j) => TaskbarJournal { desktop_icons_hidden: true, ..j },
            // Taskbar untouched: record its live auto-hide so a v5.0 restore of this journal is a no-op.
            None => TaskbarJournal::new(self.current_mode, query_autohide_state().unwrap_or(false), true),
        };
        write_controller_journal(&path, journal.clone())?;
        let undo = |path: &Path| {
            if had_journal {
                let _ = write_controller_journal(path, TaskbarJournal { desktop_icons_hidden: false, ..journal.clone() });
            } else {
                let _ = fs::remove_file(path);
            }
        };
        if let Err(e) = self.ensure_guard() {
            undo(&path);
            return Err(format!("{e}; desktop icons left visible"));
        }
        if let Err(e) = aether_system::desktop_icons::set_hidden(true) {
            undo(&path);
            if self.current_mode == TaskbarMode::Untouched {
                self.guard = None;
            }
            return Err(format!("Desktop icons: {e}"));
        }
        self.icons_hidden = true;
        ICONS_HIDDEN.store(true, Ordering::Release);
        Ok(())
    }

    /// Clean exit / `WM_ENDSESSION`: taskbar and desktop icons back exactly as journaled.
    pub fn restore_on_exit(&mut self) {
        // Frozen hosts first, then the lock, then the taskbar (v6.0 restore order).
        crate::shell_guard::stop_and_resume();
        if self.current_mode != TaskbarMode::Untouched || self.icons_hidden {
            let _ = restore_from_journal();
            self.current_mode = TaskbarMode::Untouched;
            self.icons_hidden = false;
        }
        ICONS_HIDDEN.store(false, Ordering::Release);
        set_active(TaskbarMode::Untouched, false);
        self.guard = None;
    }
}

/// Shows the desktop icons again unless the user hides them in Explorer anyway.
fn restore_icons() -> Result<(), String> {
    if aether_system::desktop_icons::user_hides_icons() {
        return Ok(());
    }
    aether_system::desktop_icons::set_hidden(false).map(|_| ())
}

fn remove_journal(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("journal remove: {e}")),
        _ => Ok(()),
    }
}

/// `apply_mode(Untouched)` while the icons stay hidden: resumes frozen hosts, unlocks and
/// shows the trays, restores auto-hide, and rewrites the journal as `Untouched` (clearing
/// `tray_lock` and `frozen`) with the live auto-hide state.
fn restore_taskbar_keep_icons(path: &Path) -> Result<(), String> {
    let Some(j) = read_journal_at(path) else { return Ok(()) };
    if !j.frozen.is_empty() {
        crate::shell_guard::host_freeze::resume_journaled(&j.frozen);
    }
    if j.mode != TaskbarMode::Untouched || j.tray_lock != TrayLockJournal::default() {
        let trays = collect_tray_hwnds();
        if trays.is_empty() {
            return Err("Explorer taskbar unavailable; retaining journal".into());
        }
        crate::shell_guard::tray_lock::unlock_with(&trays, j.tray_lock.prev_layered);
        if j.mode != TaskbarMode::Untouched {
            show_tray_hwnds(&trays);
            set_autohide_state(j.prev_autohide)
                .map_err(|e| format!("Could not restore taskbar auto-hide ({e}); retaining journal"))?;
        }
    }
    let updated = TaskbarJournal {
        mode: TaskbarMode::Untouched,
        tray_lock: TrayLockJournal::default(),
        frozen: Vec::new(),
        ..j
    };
    let _g = JOURNAL_LOCK.lock();
    write_journal_at(path, &updated)
}

/// Mode the UI thread last applied successfully (mirrors `TaskbarController::current_mode`, so
/// timers and other threads never need to borrow `APP`). `0` Untouched, `1` AutoHide, `2` Replace.
static ACTIVE: AtomicU8 = AtomicU8::new(0);
/// Auto-hide state before we took over (rewritten into the journal if it goes missing).
static PREV_AUTOHIDE: AtomicBool = AtomicBool::new(false);
/// The controller hides the desktop icons (mirrors `TaskbarController::icons_hidden`).
static ICONS_HIDDEN: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Pending reassert retry timers (UI-thread timers, `hwnd = NULL`).
    static RETRY_TIMERS: Cell<[usize; 3]> = const { Cell::new([0; 3]) };
}

const fn mode_bits(m: TaskbarMode) -> u8 {
    match m {
        TaskbarMode::Untouched => 0,
        TaskbarMode::AutoHide => 1,
        TaskbarMode::Replace => 2,
    }
}

const fn mode_of(b: u8) -> TaskbarMode {
    match b {
        1 => TaskbarMode::AutoHide,
        2 => TaskbarMode::Replace,
        _ => TaskbarMode::Untouched,
    }
}

fn active() -> TaskbarMode {
    mode_of(ACTIVE.load(Ordering::Acquire))
}

/// Retry schedule after `TaskbarCreated` / `WM_DISPLAYCHANGE`; the 5 s pass catches 24H2
/// secondary trays and desktop windows that Explorer recreates late.
const RETRY_MS: [u32; 3] = [500, 2_000, 5_000];
fn set_active(mode: TaskbarMode, prev_autohide: bool) {
    ACTIVE.store(mode_bits(mode), Ordering::Release);
    PREV_AUTOHIDE.store(prev_autohide, Ordering::Release);
    // The guard thread watches and locks the trays only while they are replaced.
    crate::shell_guard::set_replace(mode == TaskbarMode::Replace);
}

/// Mode currently enforced on Explorer.
#[cfg(test)]
pub fn active_mode() -> TaskbarMode {
    active()
}

/// `TaskbarCreated` / `WM_DISPLAYCHANGE`: re-applies the active mode (and hidden desktop icons)
/// now, then again at 0.5 s, 2 s and 5 s (Explorer recreates secondary trays and the desktop
/// late). Calls within the window are debounced: the retry schedule restarts instead of stacking.
pub fn reassert() {
    if active() == TaskbarMode::Untouched && !ICONS_HIDDEN.load(Ordering::Acquire) {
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
        for (id, ms) in ids.iter_mut().zip(RETRY_MS) {
            *id = SetTimer(None, 0, ms, Some(on_retry_timer));
        }
    }
    RETRY_TIMERS.with(|t| t.set(ids));
}

unsafe extern "system" fn on_retry_timer(_: HWND, _: u32, id: usize, _: u32) {
    let _ = KillTimer(None, id);
    let mut ids = RETRY_TIMERS.with(Cell::get);
    let last = ids[ids.len() - 1] == id;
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
    let mode = active();
    let icons = ICONS_HIDDEN.load(Ordering::Acquire);
    if (mode == TaskbarMode::Untouched && !icons) || is_peeking() {
        return Ok(());
    }
    let path = default_journal_path();
    if read_journal_at(&path).is_none() {
        let prev = if mode == TaskbarMode::Untouched {
            query_autohide_state().unwrap_or(false)
        } else {
            PREV_AUTOHIDE.load(Ordering::Acquire)
        };
        write_controller_journal(&path, TaskbarJournal::new(mode, prev, icons))?;
    }
    // Explorer restarts with its icons visible: hide them again (journal already says so).
    let icons_result = if icons { aether_system::desktop_icons::set_hidden(true).map(|_| ()) } else { Ok(()) };
    if mode == TaskbarMode::Untouched {
        return icons_result;
    }
    let trays = collect_tray_hwnds();
    if trays.is_empty() {
        return Err("Explorer taskbar unavailable".into());
    }
    set_autohide_state(true)?;
    if mode == TaskbarMode::Replace {
        hide_tray_hwnds(&trays);
    }
    // Re-scopes the guard's watcher to a restarted Explorer and re-applies the lock.
    crate::shell_guard::set_replace(mode == TaskbarMode::Replace);
    icons_result
}

/// Whether the hidden tray is currently peeking.
pub fn is_peeking() -> bool {
    crate::shell_guard::tray_lock::is_peeking()
}

/// `TrayPeek`: `true` shows the hidden tray (`SW_SHOWNA`, no focus change) while `Replace` is
/// active, until the first foreign foreground change or 8 s; `false` ends the peek (re-hidden by
/// the guard).
pub fn peek_tray(show: bool) {
    if active() != TaskbarMode::Replace {
        return;
    }
    if show {
        crate::shell_guard::tray_lock::start_peek();
    } else {
        crate::shell_guard::tray_lock::end_peek();
        reassert();
    }
}

/// Peeks the hidden Windows tray with an extended grace period for a tray context menu so hiding
/// AetherShell's own popover or opening a menu does not immediately cancel the peek.
pub fn peek_tray_for_menu() {
    if active() != TaskbarMode::Replace {
        return;
    }
    crate::shell_guard::tray_lock::start_peek_with_grace(6_000);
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
    // v6.0 order: resume frozen hosts, then unlock the trays, then show them.
    if !j.frozen.is_empty() {
        crate::shell_guard::host_freeze::resume_journaled(&j.frozen);
    }
    if j.mode != TaskbarMode::Untouched || j.tray_lock != TrayLockJournal::default() {
        let tray_hwnds = collect_tray_hwnds();
        if tray_hwnds.is_empty() {
            return Err("Explorer taskbar unavailable; retaining journal".into());
        }
        crate::shell_guard::tray_lock::unlock_with(&tray_hwnds, j.tray_lock.prev_layered);
    }
    if j.mode != TaskbarMode::Untouched {
        let tray_hwnds = collect_tray_hwnds();
        show_tray_hwnds(&tray_hwnds);
        set_autohide_state(j.prev_autohide)
            .map_err(|e| format!("Could not restore taskbar auto-hide ({e}); retaining journal"))?;
    }
    if j.desktop_icons_hidden {
        restore_icons().map_err(|e| format!("Could not show desktop icons ({e}); retaining journal"))?;
    }
    let _ = fs::remove_file(path);
    Ok(true)
}

/// Whether the journal at `path` (if readable) records hidden desktop icons for `owner_pid`.
pub fn journal_hides_icons(path: &Path, owner_pid: Option<u32>) -> bool {
    read_journal_at(path).is_some_and(|j| j.desktop_icons_hidden && owner_pid.is_none_or(|o| o == j.owner_pid))
}

/// Last resort when a journal can't be replayed: shows the desktop icons (the safe direction).
pub fn show_desktop_icons() -> bool {
    restore_icons().is_ok()
}

/// Emergency CLI recovery (`--restore-taskbar`): replays the journal if present, and always makes
/// sure every tray window is visible (even when the journal is corrupt).
pub fn restore_taskbar_emergency() -> Result<(), String> {
    let icons = journal_hides_icons(&default_journal_path(), None);
    let journal = restore_from_journal();
    if icons && journal.is_err() {
        let _ = show_desktop_icons();
    }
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
    crate::shell_guard::tray_lock::unlock(&trays);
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

/// How Windows' Notification Center is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationRoute {
    /// `HOOK_TAG`-tagged synthetic `Win+N` (Probe C verified).
    WinN,
    /// `ms-actioncenter:`: Explorer ignores synthetic Win chords under the `NoWinKeys` policy.
    ActionCenterUri,
}

/// Route for the current (read-only) Explorer key policy.
pub fn notification_route(policy: &aether_types::WinKeysPolicy) -> NotificationRoute {
    if policy.no_win_keys() {
        NotificationRoute::ActionCenterUri
    } else {
        NotificationRoute::WinN
    }
}

/// Opens the Windows 11 Notification Center: `ms-actioncenter:` while `NoWinKeys` is set (read
/// through `aether_system::policy`, never written), else a `HOOK_TAG`-tagged `Win+N`.
pub fn trigger_notification_center() -> Result<(), String> {
    match notification_route(&aether_system::policy::win_keys_policy()) {
        NotificationRoute::ActionCenterUri => aether_system::open_file("ms-actioncenter:"),
        NotificationRoute::WinN => send_win_n(),
    }
}

fn send_win_n() -> Result<(), String> {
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
/// through `ABM_GETSTATE`; `Err` unless Explorer reports the requested state. Already in the
/// requested state: no `ABM_SETSTATE` at all (every write makes Win11 re-evaluate and can reveal
/// `Shell_TrayWnd`, so the 0 / 0.5 / 2 / 5 s reasserts must be free when nothing changed).
fn set_autohide_state(autohide: bool) -> Result<(), String> {
    let tray = find_primary_tray().ok_or_else(|| "Explorer Shell_TrayWnd not found".to_string())?;
    let mut probe = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: tray, ..Default::default() };
    // SAFETY: `cbSize` set; read-only state query.
    let current = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut probe) } as u32;
    let want = autohide_bits(current, autohide);
    if want == current {
        return Ok(());
    }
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

pub(crate) fn collect_tray_hwnds() -> Vec<HWND> {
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
            desktop_icons_hidden: false,
            tray_lock: TrayLockJournal::default(),
            frozen: Vec::new(),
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

    /// The v5.0 journal struct, verbatim: a downgraded build must still parse what v5.1 writes.
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct V50Journal {
        schema_version: u32,
        mode: TaskbarMode,
        prev_autohide: bool,
        owner_pid: u32,
        written_epoch: u64,
    }

    #[test]
    fn v51_journal_stays_readable_by_v50_and_reads_v50_journals() {
        let (dir, path) = temp_journal("compat");
        assert_eq!(path.file_name().unwrap(), "taskbar-journal.json");
        assert!(default_journal_path().ends_with(Path::new("AetherShell").join("taskbar-journal.json")));
        let v51 = TaskbarJournal {
            schema_version: 1,
            mode: TaskbarMode::Replace,
            prev_autohide: true,
            owner_pid: 7,
            written_epoch: 1_800_000_000,
            desktop_icons_hidden: true,
            tray_lock: TrayLockJournal { disabled: true, z_bottom: true, ..Default::default() },
            frozen: vec![FrozenHost { name: "SearchHost.exe".into(), pid: 77, create_time: 5 }],
        };
        write_journal_at(&path, &v51).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"desktop_icons_hidden\": true"));
        let old: V50Journal = serde_json::from_str(&raw).expect("v5.0 parses the v5.1 journal");
        assert_eq!((old.mode, old.prev_autohide, old.owner_pid), (TaskbarMode::Replace, true, 7));

        let v50_raw = r#"{"schema_version":1,"mode":"auto_hide","prev_autohide":false,"owner_pid":9,"written_epoch":1}"#;
        let new: TaskbarJournal = serde_json::from_str(v50_raw).expect("v5.1 parses a v5.0 journal");
        assert_eq!((new.mode, new.desktop_icons_hidden), (TaskbarMode::AutoHide, false));

        assert!(journal_hides_icons(&path, Some(7)) && journal_hides_icons(&path, None));
        assert!(!journal_hides_icons(&path, Some(8)), "another owner's journal");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn untouched_journal_without_icons_restores_without_explorer() {
        let (dir, path) = temp_journal("untouched");
        write_journal_at(&path, &TaskbarJournal::new(TaskbarMode::Untouched, false, false)).unwrap();
        assert_eq!(restore_from_journal_at(&path, Some(std::process::id())), Ok(true));
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_win_keys_policy_opens_the_action_center_uri() {
        let mut p = aether_types::WinKeysPolicy::default();
        assert_eq!(notification_route(&p), NotificationRoute::WinN);
        p.hklm_no_win_keys = true;
        assert_eq!(notification_route(&p), NotificationRoute::ActionCenterUri);
        p = aether_types::WinKeysPolicy { hkcu_no_win_keys: true, ..Default::default() };
        assert_eq!(notification_route(&p), NotificationRoute::ActionCenterUri);
    }

    #[test]
    fn retries_cover_late_secondary_trays() {
        assert_eq!(RETRY_MS, [500, 2_000, 5_000]);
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
    fn autohide_bits_are_idempotent_so_reasserts_skip_abm_setstate() {
        const ABS_ALWAYSONTOP: u32 = 2;
        // `set_autohide_state` returns before ABM_SETSTATE exactly when `want == current`.
        for current in [0, ABS_ALWAYSONTOP, ABS_AUTOHIDE, ABS_ALWAYSONTOP | ABS_AUTOHIDE] {
            for autohide in [false, true] {
                let want = autohide_bits(current, autohide);
                assert_eq!(autohide_bits(want, autohide), want, "applying twice changes nothing");
                assert_eq!(want == current, (current & ABS_AUTOHIDE != 0) == autohide, "{current:#x} {autohide}");
            }
        }
    }

    #[test]
    fn v601_tray_lock_fields_are_additive() {
        let (dir, path) = temp_journal("v601");
        // A v6.0 journal (tray_lock without the cloak fields) parses with both off.
        let v60_raw = r#"{"schema_version":1,"mode":"replace","prev_autohide":true,"owner_pid":5,"written_epoch":1,"desktop_icons_hidden":false,"tray_lock":{"disabled":true,"z_bottom":true},"frozen":[]}"#;
        let j: TaskbarJournal = serde_json::from_str(v60_raw).expect("v6.0.1 parses a v6.0 journal");
        assert_eq!(j.tray_lock, TrayLockJournal { disabled: true, z_bottom: true, cloaked: false, prev_layered: false });
        let v51_raw = r#"{"schema_version":1,"mode":"replace","prev_autohide":false,"owner_pid":3,"written_epoch":1}"#;
        let old: TaskbarJournal = serde_json::from_str(v51_raw).expect("v6.0.1 parses a v5.x journal");
        assert_eq!(old.tray_lock, TrayLockJournal::default());
        // The cloak fields round-trip and keep the guard non-idle; v5.0 still reads the file.
        let v601 = TaskbarJournal {
            tray_lock: TrayLockJournal { disabled: false, z_bottom: true, cloaked: true, prev_layered: true },
            ..j
        };
        write_journal_at(&path, &v601).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"cloaked\": true") && raw.contains("\"prev_layered\": true"));
        assert_eq!(read_journal_at(&path), Some(v601.clone()));
        assert!(!v601.guard_idle());
        let v50: V50Journal = serde_json::from_str(&raw).expect("v5.0 still parses v6.0.1");
        assert_eq!(v50.owner_pid, 5);
        assert_eq!(TaskbarJournal::new(TaskbarMode::AutoHide, true, false).carry(Some(&v601)).tray_lock, v601.tray_lock);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn untouched_default_never_touches_explorer() {
        assert_eq!(active_mode(), TaskbarMode::Untouched);
        // No-ops while untouched: no timers, no hook, no journal writes.
        reassert();
        peek_tray(true);
        assert!(RETRY_TIMERS.with(Cell::get) == [0; 3]);
        assert!(!is_peeking());
    }

    #[test]
    fn v60_journal_adds_tray_lock_and_frozen_and_reads_v51_journals() {
        let (dir, path) = temp_journal("v60");
        // A v5.1 journal (no guard fields) parses with both defaulted.
        let v51_raw = r#"{"schema_version":1,"mode":"replace","prev_autohide":false,"owner_pid":3,"written_epoch":1,"desktop_icons_hidden":true}"#;
        let j: TaskbarJournal = serde_json::from_str(v51_raw).expect("v6.0 parses a v5.1 journal");
        assert_eq!((j.tray_lock, j.frozen.len()), (TrayLockJournal::default(), 0));
        assert!(j.guard_idle());
        // The v6.0 fields round-trip and a v5.0 reader still parses the file.
        let frozen = vec![FrozenHost { name: "StartMenuExperienceHost.exe".into(), pid: 4242, create_time: 99 }];
        let v60 = TaskbarJournal {
            tray_lock: TrayLockJournal { disabled: true, z_bottom: true, ..Default::default() },
            frozen: frozen.clone(),
            ..j
        };
        write_journal_at(&path, &v60).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"tray_lock\"") && raw.contains("\"frozen\"") && raw.contains("StartMenuExperienceHost.exe"));
        assert_eq!(read_journal_at(&path), Some(v60.clone()));
        let old: V50Journal = serde_json::from_str(&raw).expect("v5.0 still parses v6.0");
        assert_eq!(old.owner_pid, 3);
        assert!(!v60.guard_idle());
        // Controller rewrites keep the guard's fields.
        let fresh = TaskbarJournal::new(TaskbarMode::AutoHide, true, false).carry(Some(&v60));
        assert_eq!((fresh.tray_lock, fresh.frozen), (v60.tray_lock, frozen));
        assert_eq!(TaskbarJournal::new(TaskbarMode::AutoHide, true, false).carry(None).frozen.len(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn untouched_journal_with_stale_frozen_hosts_restores_and_drops_them() {
        let (dir, path) = temp_journal("stale");
        // pid 0 never matches a live process: the stale entry is dropped, the journal removed.
        let j = TaskbarJournal {
            frozen: vec![FrozenHost { name: "SearchHost.exe".into(), pid: 0, create_time: 1 }],
            ..TaskbarJournal::new(TaskbarMode::Untouched, false, false)
        };
        write_journal_at(&path, &j).unwrap();
        assert_eq!(restore_from_journal_at(&path, Some(std::process::id())), Ok(true));
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mode_bits_round_trip() {
        for m in [TaskbarMode::Untouched, TaskbarMode::AutoHide, TaskbarMode::Replace] {
            assert_eq!(mode_of(mode_bits(m)), m);
        }
        assert_eq!(CONFIRM_SECS, 30);
    }
}
