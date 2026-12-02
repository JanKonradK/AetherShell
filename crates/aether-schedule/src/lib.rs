//! Dayforce, Proton Calendar, and ICS shift schedule manager for AetherShell.

mod fetch;
mod ics;
mod manager;
mod manual;
mod recur;
mod summary;
mod tz;

use std::path::{Path, PathBuf};

use aether_types::Config;

pub use ics::parse_ics;
pub use manager::ScheduleManager;

/// Path to the manually entered shifts (`%APPDATA%\AetherShell\manual_shifts.json`).
pub fn manual_shifts_path() -> PathBuf {
    Config::app_dir().join(manual::FILE_NAME)
}

/// Drop-in folder whose `.ics` files are loaded automatically.
pub fn calendars_dir() -> PathBuf {
    Config::app_dir().join(manager::CALENDARS_DIR)
}

/// Create [`calendars_dir`] if needed and return it.
pub fn ensure_calendars_dir() -> Result<PathBuf, String> {
    let dir = calendars_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not create calendars folder: {e}"))?;
    Ok(dir)
}

/// Append a manual shift to [`manual_shifts_path`]; it appears after the next sync.
pub fn add_manual_shift(title: &str, start_epoch: i64, end_epoch: i64, location: &str) -> Result<(), String> {
    manual::add(&manual_shifts_path(), title, start_epoch, end_epoch, location)
}

/// Write via a temporary sibling file so a crash cannot leave a truncated file behind.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}
