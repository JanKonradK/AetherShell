//! Standalone wrapper binary delegating to [`aether_lens::run_role_args`].
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        args.push("--lens".to_string());
    }
    if let Some(code) = aether_lens::run_role_args(&args) {
        if code != 0 {
            std::process::exit(code);
        }
    }
}
