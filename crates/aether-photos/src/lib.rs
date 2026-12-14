//! Aether Photos: the `--photos <path> [--edit]` role — a viewer (zoom / pan pyramid, folder
//! navigation, filmstrip, info HUD) and a non-destructive editor (crop, adjust, markup, resize,
//! export) on top of `aether-imaging`.

// Manifest dependencies used only indirectly (manifests are frozen).
use chrono as _;
use dirs as _;
use parking_lot as _;
use serde as _;
use serde_json as _;
use windows_core as _;

pub mod host;
pub mod model;
pub mod scene;

use std::path::PathBuf;

use aether_types::AppRole;
use aether_ui::role_host;
use host::Request;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

/// Parses `--photos <path> [--edit]`; `None` unless `path` is an absolute, existing file.
pub fn parse_args(args: &[String]) -> Option<Request> {
    let i = args.iter().position(|a| a == "--photos")?;
    let path = PathBuf::from(args.get(i + 1)?);
    let edit = args.iter().skip(i + 2).any(|a| a == "--edit");
    (path.is_absolute() && path.is_file()).then_some(Request { path, edit })
}

/// Runs the `--photos` role and returns the process exit code: `2` for missing / invalid
/// arguments (checked before any side effect), `0` when forwarded to a running host or after
/// the last window closes, `1` when the UI could not start.
pub fn run_role(args: &[String]) -> i32 {
    let Some(req) = parse_args(args) else { return 2 };
    let class = AppRole::Photos.host_class().unwrap_or("AetherPhotosHost");
    if role_host::find_and_forward(class, &req.payload()) {
        return 0;
    }
    // A failed cap (e.g. already inside a job that forbids nesting) is not fatal. The job kills
    // its processes when its handle closes, so it must live until the process exits.
    if let Ok(job) = role_host::apply_job_memory_cap(AppRole::Photos.mem_cap_mb()) {
        std::mem::forget(job);
    }
    let com = role_host::ComApartment::sta();
    if !com.is_usable() {
        return 1;
    }
    // SAFETY: process DPI mode (may already be set by the shell) and OLE on this STA thread.
    let ole = unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OleInitialize(None).is_ok()
    };
    let code = host::run(req);
    aether_ui::overlay::clear_thread_gfx();
    if ole {
        // SAFETY: balances the successful OleInitialize above on this thread.
        unsafe { OleUninitialize() };
    }
    drop(com);
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn invalid_arguments_return_2_without_side_effects() {
        assert_eq!(run_role(&args(&["aether-shell.exe", "--photos"])), 2);
        assert_eq!(run_role(&args(&["exe", "--photos", r"C: b.png"])), 2);
        assert_eq!(run_role(&args(&["exe", "--photos", "relative.png", "--edit"])), 2);
        assert_eq!(run_role(&args(&["exe", "--photos", r"C:\definitely\missing\x.png"])), 2);
    }

    #[test]
    fn parses_edit_flag() {
        let dir = std::env::temp_dir().join(format!("aether-photos-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.png");
        std::fs::write(&p, b"x").unwrap();
        let s = p.to_string_lossy().into_owned();
        assert_eq!(parse_args(&args(&["exe", "--photos", &s])), Some(Request { path: p.clone(), edit: false }));
        assert_eq!(parse_args(&args(&["exe", "--photos", &s, "--edit"])), Some(Request { path: p, edit: true }));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
