//! OBS process discovery, launch and graceful shutdown.

use std::path::Path;
use std::process::{Command, Stdio};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};

fn exe_name(exe_path: &str) -> String {
    Path::new(exe_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "obs64.exe".into())
}

pub(crate) fn obs_pids(exe_path: &str) -> Vec<u32> {
    let name = exe_name(exe_path);
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    sys.processes()
        .iter()
        .filter(|(_, p)| p.name().eq_ignore_ascii_case(&name))
        .map(|(pid, _)| pid.as_u32())
        .collect()
}

/// `--minimize-to-tray` accompanies `--startreplaybuffer`: such launches are background launches.
pub(crate) fn launch_args(
    profile: Option<&str>,
    collection: Option<&str>,
    start_replay: bool,
) -> Vec<String> {
    let mut args = Vec::new();
    for (flag, value) in [("--profile", profile), ("--collection", collection)] {
        if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
            args.push(flag.to_string());
            args.push(v.to_string());
        }
    }
    if start_replay {
        args.push("--startreplaybuffer".into());
        args.push("--minimize-to-tray".into());
    }
    args
}

pub(crate) fn launch(exe_path: &str, args: &[String]) -> Result<(), String> {
    let exe = Path::new(exe_path);
    if !exe.is_absolute() || !exe.is_file() {
        return Err(format!("OBS executable not found: {exe_path}"));
    }
    let dir = exe
        .parent()
        .ok_or_else(|| "OBS executable has no parent directory".to_string())?;
    // A second instance would only raise OBS's blocking "already running" dialog.
    if !obs_pids(exe_path).is_empty() {
        return Err("OBS is already running".into());
    }
    Command::new(exe)
        .args(args)
        .current_dir(dir) // OBS resolves locale/data relative to bin\64bit.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| format!("Failed to launch OBS: {e}"))
}

struct CloseCtx {
    pids: Vec<u32>,
    posted: usize,
}

unsafe extern "system" fn close_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the `CloseCtx` passed by `stop`, alive for the whole enumeration.
    let ctx = unsafe { &mut *(lparam.0 as *mut CloseCtx) };
    let mut pid = 0u32;
    let mut title = [0u16; 64];
    // SAFETY: out-pointers are valid locals.
    let len = unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if !ctx.pids.contains(&pid) {
            return true.into();
        }
        GetWindowTextW(hwnd, &mut title)
    };
    let title = String::from_utf16_lossy(&title[..len.max(0) as usize]);
    if is_main_title(&title) {
        // SAFETY: posting a message has no memory preconditions.
        if unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok() {
            ctx.posted += 1;
        }
    }
    true.into()
}

/// e.g. `OBS 31.0.0 - Profile: A - Scenes: B`.
fn is_main_title(title: &str) -> bool {
    title.starts_with("OBS ") && title.contains(" - ")
}

/// Ask OBS to close via `WM_CLOSE`; never kills it, so recordings are finalized normally.
pub(crate) fn stop(exe_path: &str) -> Result<(), String> {
    let mut ctx = CloseCtx {
        pids: obs_pids(exe_path),
        posted: 0,
    };
    if ctx.pids.is_empty() {
        return Ok(());
    }
    // SAFETY: the callback only uses the context during this synchronous call.
    unsafe { EnumWindows(Some(close_proc), LPARAM(&raw mut ctx as isize)) }
        .map_err(|e| format!("Window enumeration failed: {e}"))?;
    if ctx.posted == 0 {
        return Err("OBS main window not found".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_launch_args() {
        assert!(launch_args(None, None, false).is_empty());
        assert!(launch_args(Some(" "), Some(""), false).is_empty());
        assert_eq!(
            launch_args(Some("My Profile"), Some("Coll"), true),
            [
                "--profile",
                "My Profile",
                "--collection",
                "Coll",
                "--startreplaybuffer",
                "--minimize-to-tray"
            ]
        );
        assert_eq!(launch_args(None, Some("C"), false), ["--collection", "C"]);
    }

    #[test]
    fn launch_rejects_missing_or_relative_exe() {
        assert!(launch(r"C:\missing\obs64.exe", &[]).is_err());
        assert!(launch("obs64.exe", &[]).is_err());
    }

    #[test]
    fn recognizes_main_window_title() {
        assert!(is_main_title("OBS 31.0.0 - Profile: A - Scenes: B"));
        assert!(!is_main_title("Settings"));
    }

    #[test]
    fn absent_process() {
        assert!(obs_pids(r"C:\x\aether-no-such-process.exe").is_empty());
        assert!(stop(r"C:\x\aether-no-such-process.exe").is_ok());
    }
}
