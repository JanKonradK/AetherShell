//! Settings ▸ System ▸ Personalization backend: per-monitor wallpaper through `IDesktopWallpaper`
//! (CoCreate, no load-time import).
//!
//! v6.0-M1-W0 stub: W1B implements the bodies. Slideshow state is read-only.

use std::path::{Path, PathBuf};

/// `DESKTOP_WALLPAPER_POSITION`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum WallpaperFit {
    Center,
    Tile,
    Stretch,
    Fit,
    #[default]
    Fill,
    Span,
}

/// One monitor's wallpaper.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MonitorWallpaper {
    /// `IDesktopWallpaper::GetMonitorDevicePathAt` id, passed back to [`set`].
    pub monitor_id: String,
    pub path: Option<PathBuf>,
}

/// Current wallpaper state of the desktop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WallpaperState {
    pub monitors: Vec<MonitorWallpaper>,
    pub fit: WallpaperFit,
    /// A Windows slideshow is running (read-only in AetherShell).
    pub slideshow: bool,
    /// Background colour (`COLORREF`) shown around non-filling images.
    pub background: u32,
}

/// Reads the per-monitor wallpaper, position and slideshow state.
pub fn get() -> Result<WallpaperState, String> {
    Err("not yet".into())
}

/// Sets `image` on one monitor (`Some(id)`) or on every monitor (`None`).
pub fn set(_monitor_id: Option<&str>, _image: &Path) -> Result<(), String> {
    Err("not yet".into())
}

/// Sets the wallpaper position for every monitor.
pub fn set_fit(_fit: WallpaperFit) -> Result<(), String> {
    Err("not yet".into())
}
