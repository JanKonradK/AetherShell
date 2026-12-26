//! What the styler changed, on disk before it changes it: `%LOCALAPPDATA%\AetherShell\styled-windows.json`.
//!
//! A restore after a crash (`--restore-windows`, the guard, the next start) reads this list and
//! touches nothing else. An entry counts only while the same process still owns the window: pid and
//! creation time have to match, so a reused handle is never "restored".

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HWND;

use crate::facts;
use crate::styler::{give_back, Touched};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub hwnd: isize,
    pub pid: u32,
    /// `GetProcessTimes` creation time of `pid`.
    pub created: u64,
    pub touched: Touched,
}

impl Entry {
    /// Whether the window still belongs to the process it was recorded for.
    pub(crate) fn is_same(&self) -> bool {
        let h = HWND(self.hwnd as *mut _);
        facts::is_root(h) && facts::window_pid(h) == self.pid && facts::created(self.pid) == Some(self.created)
    }
}

pub(crate) fn default_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("AetherShell").join("styled-windows.json"))
}

pub(crate) fn write(path: &Path, entries: &[Entry]) -> std::io::Result<()> {
    if entries.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(entries)?)?;
    std::fs::rename(&tmp, path)
}

/// Gives every recorded window back and drops the record. Returns how many windows it touched.
pub(crate) fn replay(path: &Path) -> usize {
    let Ok(raw) = std::fs::read(path) else { return 0 };
    let entries: Vec<Entry> = serde_json::from_slice(&raw).unwrap_or_default();
    let mut n = 0;
    for e in entries.iter().filter(|e| e.is_same()) {
        give_back(HWND(e.hwnd as *mut _), &e.touched);
        n += 1;
    }
    let _ = std::fs::remove_file(path);
    n
}
