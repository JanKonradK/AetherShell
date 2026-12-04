//! Pre-mutex auxiliary CLI role dispatcher for single-binary `aether-shell.exe`.
//!
//! Dispatches `--lens`, `--pick`, `--ocr`, `--pin-host`, `--convert`, `--thumb-worker`,
//! `--guard`, `--restore-windows` (alias `--restore-taskbar`), `--probe-tray` and
//! `--reset-appearance` before mutex acquisition, and validates `--preset full-shell|companion`
//! (forwarded to a running instance with `WM_COPYDATA`, else applied after startup).
//! App roles (`--files`, `--photos`, `--video`) go through [`try_run_app_role`] after de-elevation.

use std::path::PathBuf;

use aether_games as _;
use aether_types::{Config, PresetId};
use windows::core::w;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA};

use crate::msg::WM_APP_PRESET_IPC;

/// A request a second `aether-shell.exe` hands to the running one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcRequest {
    Preset(PresetId),
    /// Every OS replacement off and kept (`--restore-windows`).
    Restore,
}

impl IpcRequest {
    /// The `WM_COPYDATA` payload.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Preset(PresetId::FullShell) => "full_shell",
            Self::Preset(_) => "companion",
            Self::Restore => "restore",
        }
    }

    /// Strict payload parser (anything else is ignored).
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        match bytes {
            b"full_shell" => Some(Self::Preset(PresetId::FullShell)),
            b"companion" => Some(Self::Preset(PresetId::Companion)),
            b"restore" => Some(Self::Restore),
            _ => None,
        }
    }
}

/// `--preset <name>`: `None` without the flag, `Some(Err)` for a missing / unknown name.
pub fn preset_arg(args: &[String]) -> Option<Result<IpcRequest, String>> {
    let i = args.iter().position(|a| a == "--preset")?;
    Some(match args.get(i + 1).map(|v| v.trim().to_ascii_lowercase().replace('_', "-")).as_deref() {
        Some("full-shell") => Ok(IpcRequest::Preset(PresetId::FullShell)),
        Some("companion") => Ok(IpcRequest::Preset(PresetId::Companion)),
        Some(other) => Err(format!("Unknown preset '{other}' (expected full-shell or companion)")),
        None => Err("Usage: aether-shell --preset full-shell|companion".into()),
    })
}

/// Hands `req` to the running instance's bar window. `false` when none answers.
pub fn send_ipc(req: IpcRequest) -> bool {
    let payload = req.key().as_bytes();
    // SAFETY: `payload` outlives the synchronous send; the receiver only reads it.
    unsafe {
        let Ok(bar) = FindWindowW(w!("AetherShellBar"), None) else { return false };
        if bar.is_invalid() {
            return false;
        }
        let cds = COPYDATASTRUCT { dwData: WM_APP_PRESET_IPC, cbData: payload.len() as u32, lpData: payload.as_ptr() as *mut _ };
        let mut result = 0usize;
        let sent = SendMessageTimeoutW(
            bar,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut result),
        );
        sent.0 != 0 && result == 1
    }
}

/// `WM_COPYDATA` on a bar window: runs a valid preset request; returns whether it was one.
///
/// # Safety
/// `lp` must be the `COPYDATASTRUCT` pointer of a `WM_COPYDATA` being handled.
pub unsafe fn on_copydata(lp: LPARAM) -> bool {
    let cds = lp.0 as *const COPYDATASTRUCT;
    if cds.is_null() || (*cds).dwData != WM_APP_PRESET_IPC || (*cds).lpData.is_null() || (*cds).cbData > 64 {
        return false;
    }
    let bytes = std::slice::from_raw_parts((*cds).lpData as *const u8, (*cds).cbData as usize);
    let Some(req) = IpcRequest::parse(bytes) else { return false };
    // Out of the sender's synchronous call: apply from the queue.
    PENDING.set(Some(req));
    crate::app::post(crate::app::windows().bar, crate::msg::WM_APP_REDRAW);
    true
}

thread_local! {
    static PENDING: std::cell::Cell<Option<IpcRequest>> = const { std::cell::Cell::new(None) };
}

/// Runs a request queued by [`on_copydata`] (called from the bar's `WM_APP_REDRAW`).
pub fn run_pending() {
    if let Some(req) = PENDING.take() {
        run_request(req);
    }
}

/// Applies `req` in this (running) instance. An explicit CLI request is consent: it is kept.
pub fn run_request(req: IpcRequest) {
    let preset = match req {
        IpcRequest::Preset(p) => p,
        IpcRequest::Restore => PresetId::Companion,
    };
    match crate::desktop_preset::apply(preset) {
        Ok(()) => {
            crate::desktop_preset::keep();
            let text = match req {
                IpcRequest::Preset(PresetId::FullShell) => "AetherShell is your desktop",
                _ => "Windows desktop restored",
            };
            crate::app::set_bar_toast(text.into(), true);
        }
        Err(e) => crate::app::set_bar_toast(e, false),
    }
}

/// If `args` specifies an auxiliary sub-role, execute it and return its exit code.
pub fn try_run_role(args: &[String]) -> Option<i32> {
    if let Some(code) = aether_lens::run_role_args(args) {
        return Some(code);
    }
    if let Some(Err(e)) = preset_arg(args) {
        attach_parent_console();
        eprintln!("{e}");
        return Some(2);
    }
    let role = args.get(1).map(String::as_str)?;
    match role {
        "--guard" => Some(crate::guard_role::run_guard_role(args)),
        "--restore-windows" | "--restore-taskbar" => Some(run_restore_windows_role()),
        "--probe-tray" => Some(run_probe_tray_role()),
        "--thumb-worker" => Some(aether_media::run_thumb_worker(args)),
        "--convert" => Some(run_convert_role(args)),
        "--reset-appearance" => Some(run_reset_appearance_role()),
        _ => None,
    }
}

/// App roles (`--files`, `--photos`, `--video`), dispatched after de-elevation and before the
/// single-instance mutex (T9): they run at medium IL for OLE drag and drop and never hold the shell
/// mutex. Aether Video runs one process per window (no host forwarding).
pub fn try_run_app_role(args: &[String]) -> Option<i32> {
    match app_role_of(args)? {
        aether_types::AppRole::Files => Some(aether_explorer::run_role(args)),
        aether_types::AppRole::Photos => Some(aether_photos::run_role(args)),
        aether_types::AppRole::Video => Some(aether_video::run_role(args)),
    }
}

/// The app role `args` asks for: only as the first argument.
fn app_role_of(args: &[String]) -> Option<aether_types::AppRole> {
    match args.get(1).map(String::as_str)? {
        "--files" => Some(aether_types::AppRole::Files),
        "--photos" => Some(aether_types::AppRole::Photos),
        "--video" => Some(aether_types::AppRole::Video),
        _ => None,
    }
}

fn attach_parent_console() {
    // SAFETY: best-effort console attachment when invoked from a terminal.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// `--restore-windows`: emergency taskbar restore, then every OS replacement off — in the running
/// instance (IPC) or, without one, in the config (only when it parses; never the legacy file).
fn run_restore_windows_role() -> i32 {
    attach_parent_console();
    let taskbar = crate::guard_role::restore_taskbar_role();
    if send_ipc(IpcRequest::Restore) {
        println!("Restored the Windows desktop in the running AetherShell.");
        return taskbar;
    }
    let mut store = aether_config::ConfigStore::load();
    if let Some(bad) = store.unparseable_file() {
        eprintln!("Config not changed: {} does not parse.", bad.display());
        return taskbar.max(1);
    }
    let plan = aether_config::preset_plan(PresetId::Companion, store.config());
    if !plan.is_noop() {
        store.update(|c| plan.after.apply_to(c));
        if let Err(e) = store.flush(false) {
            eprintln!("Failed to save config: {e}");
            return 1;
        }
    }
    println!("Restored the Windows desktop.");
    taskbar
}

/// `--probe-tray`: the tray's UIA elements (control type, class, automation id, rect only).
fn run_probe_tray_role() -> i32 {
    attach_parent_console();
    let Some(worker) = aether_system::tray_icons::TrayWorker::spawn() else {
        eprintln!("Couldn't start the tray probe");
        return 1;
    };
    let rows = worker.probe(std::time::Duration::from_secs(5));
    if rows.is_empty() {
        eprintln!("No tray elements found");
        return 1;
    }
    for r in rows {
        let rc = r.rect;
        println!("{}\t{}\t{}\t{},{},{},{}", r.control_type, r.class_name, r.automation_id, rc.left, rc.top, rc.right, rc.bottom);
    }
    0
}

fn run_convert_role(args: &[String]) -> i32 {
    attach_parent_console();
    let Some(src) = args.get(2) else {
        eprintln!("Usage: aether-shell --convert <src_path> <png|jpg|white_jpg|webp> [staging_dir]");
        return 2;
    };
    let Some(fmt_raw) = args.get(3) else {
        eprintln!("Usage: aether-shell --convert <src_path> <png|jpg|white_jpg|webp> [staging_dir]");
        return 2;
    };
    let Some(fmt) = aether_media::ConvertFormat::parse(fmt_raw) else {
        eprintln!("Unsupported format '{fmt_raw}' (expected png|jpg|white_jpg|webp)");
        return 2;
    };
    let out_dir = args
        .get(4)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(aether_media::default_staging_dir);
    match aether_media::convert_image_file(std::path::Path::new(src), fmt, &out_dir) {
        Ok(out) => {
            println!("{}", out.display());
            0
        }
        Err(e) => {
            eprintln!("aether-shell convert error: {e}");
            1
        }
    }
}

fn run_reset_appearance_role() -> i32 {
    attach_parent_console();
    let mut store = aether_config::ConfigStore::load();
    let def = Config::default();
    store.update(|c| {
        c.theme = def.theme;
        c.opacity = def.opacity;
        c.bar_height = def.bar_height;
        c.typography = def.typography.clone();
        c.appearance = def.appearance.clone();
        c.bar_layout = def.bar_layout.clone();
    });
    match store.flush(true) {
        Ok(_) => {
            println!("Reset AetherShell appearance settings to defaults.");
            0
        }
        Err(e) => {
            eprintln!("Failed to reset appearance: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn roles_validate_args_and_pass_through_normal_launch() {
        assert_eq!(try_run_role(&[s("aether-shell.exe")]), None);
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--unknown")]), None);
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--convert")]), Some(2));
        assert_eq!(
            try_run_role(&[s("aether-shell.exe"), s("--convert"), s("img.png"), s("bogus")]),
            Some(2)
        );
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--guard"), s("0")]), Some(2));
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--preset"), s("gamer")]), Some(2));
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--preset")]), Some(2));
    }

    #[test]
    fn app_roles_dispatch_only_on_the_first_argument() {
        let args = |v: &[&str]| v.iter().map(|x| s(x)).collect::<Vec<_>>();
        use aether_types::AppRole;
        // `--files` starts a real Aether Files host (window + message loop), so dispatch is
        // checked through the pure mapping; `--photos` / `--video` with a bad path exit 2 before
        // any UI.
        assert_eq!(try_run_app_role(&args(&["exe"])), None);
        assert_eq!(app_role_of(&args(&["exe", "--files"])), Some(AppRole::Files));
        assert_eq!(app_role_of(&args(&["exe", "--files", "--recycle-bin"])), Some(AppRole::Files));
        assert_eq!(try_run_app_role(&args(&["exe", "--photos", r"C:\aether-missing\a b.png"])), Some(2), "missing file");
        assert_eq!(app_role_of(&args(&["exe", "--video", "a.mp4"])), Some(AppRole::Video));
        assert_eq!(try_run_app_role(&args(&["exe", "--video", r"C:ether-missing b.mp4"])), Some(2), "missing file");
        assert_eq!(try_run_app_role(&args(&["exe", "--video"])), Some(2), "missing path");
        assert_eq!(app_role_of(&args(&["exe", "--no-deelevate", "--video"])), None);
        assert_eq!(try_run_app_role(&args(&["exe", "--no-deelevate", "--files"])), None);
        assert_eq!(try_run_app_role(&args(&["exe", "--lens"])), None);
        // App roles are not auxiliary roles: the pre-mutex aux dispatcher leaves them alone.
        assert_eq!(try_run_role(&args(&["exe", "--files"])), None);
        assert_eq!(try_run_role(&args(&["exe", "--photos"])), None);
        assert_eq!(try_run_role(&args(&["exe", "--video", "a.mp4"])), None);
        for role in AppRole::ALL {
            assert_eq!(app_role_of(&args(&["exe", role.flag()])), Some(role), "{role:?}");
        }
    }

    #[test]
    fn preset_args_and_ipc_payloads_are_strict() {
        let args = |v: &[&str]| v.iter().map(|x| s(x)).collect::<Vec<_>>();
        assert_eq!(preset_arg(&args(&["exe"])), None);
        assert_eq!(preset_arg(&args(&["exe", "--preset", "full-shell"])), Some(Ok(IpcRequest::Preset(PresetId::FullShell))));
        assert_eq!(preset_arg(&args(&["exe", "--preset", "Companion"])), Some(Ok(IpcRequest::Preset(PresetId::Companion))));
        assert!(matches!(preset_arg(&args(&["exe", "--preset", "clean-desktop"])), Some(Err(_))));
        for req in [IpcRequest::Preset(PresetId::FullShell), IpcRequest::Preset(PresetId::Companion), IpcRequest::Restore] {
            assert_eq!(IpcRequest::parse(req.key().as_bytes()), Some(req));
        }
        assert_eq!(IpcRequest::parse(b"full_shell "), None);
        assert_eq!(IpcRequest::parse(b"gamer"), None);
        assert_eq!(IpcRequest::parse(b""), None);
    }
}
