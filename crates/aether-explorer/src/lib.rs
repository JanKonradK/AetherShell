//! Aether Files: the `--files` role, AetherShell's own file explorer.
//!
//! One host process (`AetherFilesHost` windows) serves every window and tab; a second launch
//! forwards its request with `WM_COPYDATA` and exits. Pure modules ([`model`], [`folder`],
//! [`session`], [`ops`] journal, [`search`], [`drives`], [`preview`], [`keys`], [`ui`]) hold the
//! logic and are unit-tested; `host` and `shell` own the Win32 / COM side.

pub mod cli;
pub mod dnd;
pub mod drives;
pub mod folder;
mod host;
mod paint;
#[cfg(test)]
mod perf;
pub mod keys;
pub mod model;
pub mod ops;
pub mod preview;
pub mod search;
pub mod session;
mod shell;
pub mod ui;

/// Runs the `--files` role and returns the process exit code (`0` on a clean exit or a forwarded
/// request, non-zero when the window couldn't be created).
pub fn run_role(args: &[String]) -> i32 {
    host::run(cli::Request::from_args(args))
}
