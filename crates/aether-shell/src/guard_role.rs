//! Out-of-process `--guard` taskbar watchdog & `--restore-taskbar` recovery role.
//!
//! The main shell creates an anonymous pipe non-inheritably, marks ONLY the read end inheritable,
//! and spawns `aether-shell.exe --guard <read_handle> <owner_pid>` (breaking away from any kill-on-close
//! job if allowed). If the parent crashes or exits without cleaning up, Windows closes the write end
//! automatically and the guard restores only journals matching `<owner_pid>`.
//!
//! Restoration retries while Explorer is restarting (up to [`RESTORE_ATTEMPTS`] x
//! [`RESTORE_INTERVAL`]), and if the owner's journal still can't be replayed the guard at least
//! shows `Shell_TrayWnd` again, so a crash can never leave the taskbar hidden.
//!
//! v5.1: the journal also records Full Shell's hidden desktop icons (`desktop_icons_hidden`). The
//! replay shows them again, and the last-resort fallback calls `desktop_icons::set_hidden(false)`
//! when the owner's journal says they were hidden, so a crash never leaves an empty desktop.
//!
//! v6.0 restore order (guard EOF and `--restore-windows`): resume frozen shell hosts first (from
//! the journal, then by name as a last resort), re-enable and show the trays, restore auto-hide
//! and the desktop icons, then give back the windows the styler has on record.

use std::io::Read;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use windows::Win32::Foundation::{CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
use windows::Win32::System::Pipes::CreatePipe;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Explorer may be restarting when the owner dies; keep trying for ~30 s.
const RESTORE_ATTEMPTS: u32 = 30;
const RESTORE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Owned parent pipe handle; dropping it closes the write end and signals the guard child.
pub struct GuardHandle {
    write_handle: HANDLE,
    child: std::process::Child,
}

impl GuardHandle {
    /// Whether the guard process still runs. Without it a crash would leave the desktop replaced.
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for GuardHandle {
    fn drop(&mut self) {
        if !self.write_handle.is_invalid() {
            // SAFETY: parent exclusively owns `write_handle` and closes it once.
            unsafe {
                let _ = CloseHandle(self.write_handle);
            }
            self.write_handle = HANDLE::default();
        }
    }
}

/// Parses `--guard <decimal_handle> [owner_pid]` from CLI args.
pub fn parse_guard_args(args: &[String]) -> Option<(usize, Option<u32>)> {
    let pos = args.iter().position(|a| a == "--guard")?;
    let handle = args.get(pos + 1)?.parse::<usize>().ok()?;
    if handle == 0 {
        return None;
    }
    let owner_pid = args
        .get(pos + 2)
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&p| p != 0);
    Some((handle, owner_pid))
}

/// Spawns `aether-shell.exe --guard <read_handle> <owner_pid>` without letting any child inherit `write_handle`.
pub fn spawn_guard() -> Option<GuardHandle> {
    let exe = std::env::current_exe().ok()?;
    let (mut read_h, mut write_h) = (HANDLE::default(), HANDLE::default());
    // SAFETY: created non-inheritable (`None`), then only `read_h` is marked inheritable so `write_h`
    // can never leak to unrelated concurrent child spawns.
    unsafe {
        CreatePipe(&mut read_h, &mut write_h, None, 0).ok()?;
        if SetHandleInformation(read_h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT).is_err() {
            let _ = CloseHandle(read_h);
            let _ = CloseHandle(write_h);
            return None;
        }
    }

    let handle_arg = (read_h.0 as usize).to_string();
    let pid_arg = std::process::id().to_string();
    let spawned = Command::new(&exe)
        .args(["--guard", &handle_arg, &pid_arg])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| {
            Command::new(&exe)
                .args(["--guard", &handle_arg, &pid_arg])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
        });

    // SAFETY: parent must always close its copy of the read end so EOF depends solely on `write_h`.
    unsafe {
        let _ = CloseHandle(read_h);
    }

    match spawned {
        Ok(child) => Some(GuardHandle { write_handle: write_h, child }),
        Err(_) => {
            // SAFETY: failed spawn still requires closing `write_h`.
            unsafe {
                let _ = CloseHandle(write_h);
            }
            None
        }
    }
}

/// Blocks on the inherited anonymous pipe handle until parent exits/crashes, then restores matching journal.
pub fn run_guard_role(args: &[String]) -> i32 {
    let Some((raw, owner_pid)) = parse_guard_args(args) else {
        return 2;
    };
    let mut buf = [0u8; 16];
    // SAFETY: `raw` is a valid inherited anonymous pipe read handle passed exclusively to `--guard`.
    let mut pipe = unsafe { std::fs::File::from_raw_handle(raw as RawHandle) };
    let _ = pipe.read(&mut buf);
    drop(pipe);
    let mut restore = crate::taskbar_ctl::restore_from_journal_for_owner;
    let journal = crate::taskbar_ctl::default_journal_path();
    let mut show = || {
        let icons = crate::taskbar_ctl::journal_hides_icons(&journal, owner_pid);
        // The journal could not be replayed: never leave a host suspended.
        if journal_may_freeze(&journal) {
            crate::shell_guard::host_freeze::resume_all_by_name();
        }
        last_resort(icons, &mut crate::taskbar_ctl::show_hidden_trays, &mut crate::taskbar_ctl::show_desktop_icons)
    };
    let mut ours = || {
        crate::taskbar_ctl::read_journal_at(&journal).is_none_or(|j| owner_pid.is_none_or(|o| o == j.owner_pid))
    };
    let code = restore_with_retry(owner_pid, RESTORE_ATTEMPTS, RESTORE_INTERVAL, &mut restore, &mut show, &mut ours);
    // A shell that is already back replays (and keeps) its own record of styled windows.
    if ours() && !shell_is_back() {
        aether_wm::restore_recorded();
    }
    code
}

/// Replays the owner's journal, retrying while Explorer is unavailable. If every attempt fails and
/// the journal (if readable) is ours, the tray is shown as a last resort. Exit code: 0 restored or
/// nothing to do, 1 fell back to showing the tray.
fn restore_with_retry(
    owner_pid: Option<u32>,
    attempts: u32,
    interval: std::time::Duration,
    restore: &mut dyn FnMut(Option<u32>) -> Result<bool, String>,
    show_trays: &mut dyn FnMut() -> bool,
    journal_is_ours: &mut dyn FnMut() -> bool,
) -> i32 {
    for i in 0..attempts.max(1) {
        if restore(owner_pid).is_ok() {
            return 0;
        }
        if i + 1 < attempts {
            std::thread::sleep(interval);
        }
    }
    if journal_is_ours() {
        let _ = show_trays();
    }
    1
}

/// Whether a new shell already runs (the guard outlives its owner by up to 30 s).
fn shell_is_back() -> bool {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    // SAFETY: plain window lookup.
    unsafe { FindWindowW(w!("AetherShellBar"), None) }.is_ok_and(|h| !h.is_invalid())
}

/// Whether hosts might still be suspended: the journal lists frozen hosts or cannot be read.
fn journal_may_freeze(path: &std::path::Path) -> bool {
    match crate::taskbar_ctl::read_journal_at(path) {
        Some(j) => !j.frozen.is_empty(),
        None => path.exists(),
    }
}

/// Shows the trays and, when the owner's journal hid them, the desktop icons. `true` when a tray exists.
fn last_resort(icons_hidden: bool, show_trays: &mut dyn FnMut() -> bool, show_icons: &mut dyn FnMut() -> bool) -> bool {
    let trays = show_trays();
    if icons_hidden {
        let _ = show_icons();
    }
    trays
}

/// Explicit CLI emergency recovery (`--restore-taskbar`).
pub fn restore_taskbar_role() -> i32 {
    // Hosts first: journaled ones (pid + create time verified) and, as the explicit emergency,
    // every allowlisted host by name (a resume of a running host is a no-op).
    if let Some(j) = crate::taskbar_ctl::read_journal_at(&crate::taskbar_ctl::default_journal_path()) {
        crate::shell_guard::host_freeze::resume_journaled(&j.frozen);
    }
    crate::shell_guard::host_freeze::resume_all_by_name();
    let code = match crate::taskbar_ctl::restore_taskbar_emergency() {
        Ok(()) => 0,
        Err(_) => 1,
    };
    aether_wm::restore_recorded();
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guard_handle_and_owner_pid() {
        let s = |v: &str| v.to_string();
        assert_eq!(
            parse_guard_args(&[s("exe"), s("--guard"), s("1240"), s("9912")]),
            Some((1240, Some(9912)))
        );
        assert_eq!(
            parse_guard_args(&[s("exe"), s("--guard"), s("1240")]),
            Some((1240, None))
        );
        assert_eq!(parse_guard_args(&[s("exe"), s("--guard"), s("0")]), None);
        assert_eq!(parse_guard_args(&[s("exe"), s("--guard"), s("abc")]), None);
        assert_eq!(parse_guard_args(&[s("exe"), s("--guard")]), None);
        assert_eq!(parse_guard_args(&[s("exe")]), None);
    }

    #[test]
    fn guard_retries_then_falls_back_to_showing_the_tray() {
        let zero = std::time::Duration::ZERO;
        let mut shown = 0;

        // Explorer back after two failures: restored, tray untouched.
        let mut calls = 0;
        let mut flaky = |o: Option<u32>| {
            assert_eq!(o, Some(7));
            calls += 1;
            if calls < 3 {
                Err("explorer restarting".to_string())
            } else {
                Ok(true)
            }
        };
        let code = restore_with_retry(Some(7), 5, zero, &mut flaky, &mut || { shown += 1; true }, &mut || true);
        assert_eq!((code, calls, shown), (0, 3, 0));

        // Never recovers: every attempt used, then the tray is shown.
        let mut calls = 0;
        let mut gone = |_: Option<u32>| {
            calls += 1;
            Err("gone".to_string())
        };
        let code = restore_with_retry(None, 4, zero, &mut gone, &mut || { shown += 1; true }, &mut || true);
        assert_eq!((code, calls, shown), (1, 4, 1));

        // Another owner's journal: never touch the tray.
        let mut fail = |_: Option<u32>| Err("x".to_string());
        let code = restore_with_retry(Some(1), 2, zero, &mut fail, &mut || { shown += 1; true }, &mut || false);
        assert_eq!((code, shown), (1, 1));
    }

    #[test]
    fn last_resort_shows_icons_only_when_the_journal_hid_them() {
        let (mut trays, mut icons) = (0, 0);
        assert!(last_resort(true, &mut || { trays += 1; true }, &mut || { icons += 1; true }));
        assert_eq!((trays, icons), (1, 1));
        assert!(!last_resort(false, &mut || { trays += 1; false }, &mut || { icons += 1; true }));
        assert_eq!((trays, icons), (2, 1));
    }
}
