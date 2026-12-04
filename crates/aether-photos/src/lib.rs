//! Aether Photos: the `--photos` role (image viewer / editor). M2-W0 stub; the UI lands in M2-W1.

// M2-W1 consumes these (manifests are frozen after W0).
use aether_config as _;
use aether_files as _;
use aether_imaging as _;
use aether_oleio as _;
use aether_system as _;
use aether_types as _;
use aether_ui as _;
use chrono as _;
use dirs as _;
use parking_lot as _;
use serde as _;
use serde_json as _;
use windows as _;
use windows_core as _;

/// Runs the `--photos` role and returns the process exit code (`2` = not implemented yet).
pub fn run_role(args: &[String]) -> i32 {
    let _ = args;
    2
}

#[cfg(test)]
mod tests {
    #[test]
    fn stub_role_returns_2() {
        assert_eq!(super::run_role(&["aether-shell.exe".into(), "--photos".into()]), 2);
    }
}
