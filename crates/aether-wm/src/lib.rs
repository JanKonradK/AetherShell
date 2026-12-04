//! Window styler and tiling for AetherShell v6.0 (`[wm]`).
//!
//! v6.0-M1-W0 skeleton: the public API below is frozen; W1A implements it. Design rules:
//! - Everything runs on the wm's own thread with WinEvent hooks (SHOW, DESTROY, FOREGROUND), paused
//!   while a game owns the foreground. The UI thread only posts requests.
//! - Every touched window is remembered and restored by [`WmHandle::stop_and_restore`] (and best
//!   effort by [`restore_all_best_effort`] for `--restore-windows`).
//! - [`eligible`] never accepts our own windows, games, cloaked, elevated or tool windows.
//! - Default-off: nothing here runs unless `wm.enabled` or `wm.tiling_chords` is on.

use std::sync::atomic::AtomicU8;
use std::sync::Arc;

use aether_types::{TileCmd, WmConfig};
// Locked §2.2 dependency used by W1A (process identity, integrity level).
use aether_system as _;

/// Styler colours (`COLORREF`, `0x00BBGGRR`), taken from the active palette tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct WmColors {
    pub accent: u32,
    pub border: u32,
    pub caption: u32,
    pub text: u32,
}

/// A one-shot action on a window (Window Picker / Win+W).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WinAction {
    ToggleTopmost,
    Center,
    /// Experimental; never offered for games. `255` = opaque.
    Opacity(u8),
    /// Experimental; never offered for games.
    ToggleBorderless,
}

/// Running window styler. Dropping it without [`WmHandle::stop_and_restore`] leaves touched
/// windows as they are; always stop it explicitly.
#[derive(Debug)]
pub struct WmHandle {
    _private: (),
}

/// Starts the wm thread. `game` is the worker's `GameFocus::as_u8` atomic (non-zero pauses styling).
pub fn start(_cfg: &WmConfig, _colors: WmColors, _game: Arc<AtomicU8>) -> WmHandle {
    WmHandle { _private: () }
}

impl WmHandle {
    /// Applies a new config/palette; windows no longer covered are restored.
    pub fn update(&self, _cfg: &WmConfig, _colors: WmColors) {}

    /// Tiles the foreground window (runs on the wm thread, never the UI thread).
    pub fn tile(&self, _c: TileCmd) {}

    /// Runs `a` on `hwnd` (raw `HWND` value) if it is eligible.
    pub fn window_action(&self, _hwnd: isize, _a: WinAction) {}

    /// Stops the thread and restores every window it touched.
    pub fn stop_and_restore(self) {}
}

/// Restores DWM attributes on every top-level window to the system default (`--restore-windows`).
pub fn restore_all_best_effort() {}

/// Screen rectangle in physical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct WinRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Facts about a top-level window, gathered on the wm thread, that decide [`eligible`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WinFacts {
    /// `GWL_STYLE`.
    pub style: u32,
    /// `GWL_EXSTYLE`.
    pub ex_style: u32,
    /// Window class name.
    pub class: String,
    /// Lower-case exe file name.
    pub exe: String,
    /// `DWMWA_CLOAKED` is non-zero.
    pub cloaked: bool,
    /// The owning process runs above our integrity level.
    pub elevated: bool,
    pub rect: WinRect,
    /// Work area of the monitor the window is on.
    pub monitor_rect: WinRect,
    /// The window belongs to AetherShell itself.
    pub own_pid: bool,
    /// The owning process is a detected game.
    pub is_game: bool,
}

/// Whether the styler/tiler may touch a window. Skeleton: nothing is eligible until W1A.
pub fn eligible(_f: &WinFacts) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_is_inert() {
        let h = start(&WmConfig::default(), WmColors::default(), Arc::new(AtomicU8::new(0)));
        h.update(&WmConfig::default(), WmColors::default());
        h.tile(TileCmd::Left);
        h.window_action(0, WinAction::Center);
        h.stop_and_restore();
        restore_all_best_effort();
        assert!(!eligible(&WinFacts::default()));
    }
}
