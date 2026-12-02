//! Pre-mutex auxiliary CLI role dispatcher for single-binary `aether-shell.exe`.
//!
//! Dispatches `--lens`, `--pick`, `--ocr`, `--pin-host`, `--convert`, `--thumb-worker`,
//! `--guard`, `--restore-taskbar`, and `--reset-appearance` before mutex acquisition.

use std::path::PathBuf;

use aether_games as _;
use aether_types::Config;
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};

/// If `args` specifies an auxiliary sub-role, execute it and return its exit code.
pub fn try_run_role(args: &[String]) -> Option<i32> {
    if let Some(code) = aether_lens::run_role_args(args) {
        return Some(code);
    }
    let role = args.get(1).map(String::as_str)?;
    match role {
        "--guard" => Some(crate::guard_role::run_guard_role(args)),
        "--restore-taskbar" => Some(crate::guard_role::restore_taskbar_role()),
        "--thumb-worker" => Some(aether_media::run_thumb_worker(args)),
        "--convert" => Some(run_convert_role(args)),
        "--reset-appearance" => Some(run_reset_appearance_role()),
        _ => None,
    }
}

fn attach_parent_console() {
    // SAFETY: best-effort console attachment when invoked from a terminal.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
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
    }
}
