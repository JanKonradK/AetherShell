//! In-process Screen Lens, Color Picker, OCR and Pin Host role library for `aether-shell.exe`.

mod capture;
mod gesture;
mod gfx2d;
mod lens_ui;
mod ocr;
mod picker;
mod pin_window;
mod search;

pub use search::open_image_search_file;

use std::path::Path;

use aether_ui as _;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

struct ComApartment(bool);

impl Drop for ComApartment {
    fn drop(&mut self) {
        aether_ui::overlay::clear_thread_gfx();
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Identifies an auxiliary Lens/OCR/Picker/Pin CLI role from `args`.
pub fn parse_role(args: &[String]) -> Option<&'static str> {
    match args.get(1).map(String::as_str)? {
        "--lens" => Some("--lens"),
        "--pick" => Some("--pick"),
        "--ocr" => Some("--ocr"),
        "--pin-host" => Some("--pin-host"),
        _ => None,
    }
}

/// Handle `--lens`, `--pick`, `--ocr`, or `--pin-host` CLI role arguments.
/// Returns `None` when `args` does not request a Lens role.
pub fn run_role_args(args: &[String]) -> Option<i32> {
    let role = parse_role(args)?;
    // SAFETY: per-process DPI awareness and per-thread STA COM init balanced cleanly via ComApartment.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _com = ComApartment(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() });

    let code = match role {
        "--ocr" => {
            // SAFETY: attaching to parent console for CLI text output only.
            unsafe {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
            match args.get(2) {
                Some(path) => match ocr::ocr_file(Path::new(path)) {
                    Ok(text) => {
                        println!("{text}");
                        0
                    }
                    Err(e) => {
                        eprintln!("aether-lens OCR error: {e}");
                        1
                    }
                },
                None => {
                    eprintln!("Usage: aether-shell --ocr <image-path>");
                    2
                }
            }
        }
        "--pin-host" => match args.get(2) {
            Some(path) => {
                let x = args.get(3).and_then(|s| s.parse::<i32>().ok());
                let y = args.get(4).and_then(|s| s.parse::<i32>().ok());
                match pin_window::run_pinned_file(Path::new(path), x, y) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("aether-lens pin-host error: {e}");
                        1
                    }
                }
            }
            None => {
                eprintln!("Usage: aether-shell --pin-host <image-path> [x y]");
                2
            }
        },
        "--pick" => match picker::run() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("aether-lens picker error: {e}");
                1
            }
        },
        _ => match lens_ui::run() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("aether-lens error: {e}");
                1
            }
        },
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn parses_lens_roles_and_ignores_unrelated_flags() {
        assert_eq!(parse_role(&[s("exe"), s("--lens")]), Some("--lens"));
        assert_eq!(parse_role(&[s("exe"), s("--pick")]), Some("--pick"));
        assert_eq!(parse_role(&[s("exe"), s("--ocr"), s("x.png")]), Some("--ocr"));
        assert_eq!(parse_role(&[s("exe"), s("--pin-host"), s("x.png")]), Some("--pin-host"));
        assert_eq!(parse_role(&[s("exe"), s("--guard"), s("42")]), None);
        assert_eq!(parse_role(&[s("exe")]), None);
    }

    #[test]
    fn ocr_and_pin_host_validate_required_path() {
        assert_eq!(run_role_args(&[s("exe"), s("--ocr")]), Some(2));
        assert_eq!(run_role_args(&[s("exe"), s("--pin-host")]), Some(2));
        assert_eq!(run_role_args(&[s("exe")]), None);
    }
}
