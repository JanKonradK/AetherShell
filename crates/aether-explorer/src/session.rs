//! `%LOCALAPPDATA%\AetherShell\files-session.json`: open windows and tabs plus Quick Access pins.
//!
//! The schema is additive only: every field has a serde default, unknown fields are ignored, and a
//! file that doesn't parse is left untouched (the session simply starts fresh). Saves are atomic
//! (`aether_config::write_state_atomic`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{Location, SortPref, Tab, ViewMode};

pub const SESSION_VERSION: u32 = 1;
/// Most Quick Access pins kept.
pub const MAX_PINS: usize = 32;
/// Most tabs restored per window.
pub const MAX_TABS: usize = 24;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabSession {
    pub location: Location,
    #[serde(default)]
    pub view: ViewMode,
    #[serde(default = "default_sort")]
    pub sort: SortPref,
}

fn default_sort() -> SortPref {
    SortPref::from(aether_files::listing::SortSpec::default())
}

impl TabSession {
    pub fn of(t: &Tab) -> Self {
        // A search is restored as the folder it searched.
        let location = match t.location() {
            Location::Search { root, .. } => Location::Folder(root.clone()),
            l => l.clone(),
        };
        Self { location, view: t.view, sort: t.sort.into() }
    }

    pub fn to_tab(&self) -> Tab {
        let mut t = Tab::new(self.location.clone());
        t.view = self.view;
        t.sort = (&self.sort).into();
        t
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowSession {
    #[serde(default)]
    pub tabs: Vec<TabSession>,
    #[serde(default)]
    pub active: usize,
    /// Restored window rect `[left, top, right, bottom]` in physical pixels.
    #[serde(default)]
    pub rect: Option<[i32; 4]>,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub preview: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    #[serde(default = "version")]
    pub version: u32,
    #[serde(default)]
    pub windows: Vec<WindowSession>,
    #[serde(default)]
    pub quick_access: Vec<PathBuf>,
}

fn version() -> u32 {
    SESSION_VERSION
}

impl Default for Session {
    fn default() -> Self {
        Self { version: SESSION_VERSION, windows: Vec::new(), quick_access: Vec::new() }
    }
}

impl Session {
    pub fn parse(text: &str) -> Option<Self> {
        let mut s: Session = serde_json::from_str(text).ok()?;
        s.sanitize();
        Some(s)
    }

    /// Drops relative or empty paths and caps list sizes (a hand-edited file can't break startup).
    pub fn sanitize(&mut self) {
        self.quick_access.retain(|p| p.is_absolute());
        dedup_paths(&mut self.quick_access);
        self.quick_access.truncate(MAX_PINS);
        for w in &mut self.windows {
            w.tabs.retain(|t| t.location.folder().is_none_or(Path::is_absolute));
            w.tabs.truncate(MAX_TABS);
            w.active = w.active.min(w.tabs.len().saturating_sub(1));
        }
        self.windows.retain(|w| !w.tabs.is_empty());
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    pub fn is_pinned(&self, p: &Path) -> bool {
        self.quick_access.iter().any(|q| same_path(q, p))
    }

    /// Pins `p` (absolute folders only); `false` when already pinned or invalid.
    pub fn pin(&mut self, p: &Path) -> bool {
        if !p.is_absolute() || self.is_pinned(p) || self.quick_access.len() >= MAX_PINS {
            return false;
        }
        self.quick_access.push(p.to_path_buf());
        true
    }

    pub fn unpin(&mut self, p: &Path) -> bool {
        let before = self.quick_access.len();
        self.quick_access.retain(|q| !same_path(q, p));
        before != self.quick_access.len()
    }
}

/// Case-insensitive path equality (NTFS default).
pub fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str().to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(b.as_os_str().to_string_lossy().trim_end_matches('\\'))
}

fn dedup_paths(v: &mut Vec<PathBuf>) {
    let mut out: Vec<PathBuf> = Vec::with_capacity(v.len());
    for p in v.drain(..) {
        if !out.iter().any(|q| same_path(q, &p)) {
            out.push(p);
        }
    }
    *v = out;
}

/// `%LOCALAPPDATA%\AetherShell\files-session.json`.
pub fn session_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("AetherShell").join("files-session.json"))
}

pub fn load_from(path: &Path) -> Session {
    std::fs::read_to_string(path).ok().and_then(|t| Session::parse(&t)).unwrap_or_default()
}

/// Atomic save; an existing file that doesn't parse is never overwritten.
pub fn save_to(path: &Path, s: &Session) -> Result<(), String> {
    if let Ok(text) = std::fs::read_to_string(path) {
        if !text.trim().is_empty() && serde_json::from_str::<serde_json::Value>(&text).is_err() {
            return Err(format!("{} doesn't parse; left untouched", path.display()));
        }
    }
    aether_config::write_state_atomic(path, s.to_json().as_bytes())
}

pub fn load() -> Session {
    session_path().map(|p| load_from(&p)).unwrap_or_default()
}

pub fn save(s: &Session) -> Result<(), String> {
    let p = session_path().ok_or("No local app data folder")?;
    save_to(&p, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_files::listing::{SortBy, SortSpec};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aether-explorer-session-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn round_trip_tabs_views_sort_and_pins() {
        let dir = tmp("rt");
        let mut t = Tab::new(Location::Folder(dir.clone()));
        t.view = ViewMode::Grid;
        t.sort = SortSpec { by: SortBy::Size, descending: true, folders_first: true };
        let search = Tab::new(Location::Search { root: dir.clone(), query: "q".into() });
        let mut s = Session::default();
        s.windows.push(WindowSession {
            tabs: vec![TabSession::of(&t), TabSession::of(&search), TabSession::of(&Tab::new(Location::Drives))],
            active: 1,
            rect: Some([10, 20, 900, 700]),
            maximized: false,
            preview: true,
        });
        assert!(s.pin(&dir));
        assert!(!s.pin(&dir), "no duplicate pins");
        assert!(!s.pin(Path::new("relative")), "relative paths are refused");
        let file = dir.join("files-session.json");
        save_to(&file, &s).unwrap();
        let back = load_from(&file);
        assert_eq!(back, s);
        let restored = back.windows[0].tabs[0].to_tab();
        assert_eq!((restored.view, restored.sort.by, restored.sort.descending), (ViewMode::Grid, SortBy::Size, true));
        assert_eq!(back.windows[0].tabs[1].location, Location::Folder(dir.clone()), "search restores as its folder");
        assert!(back.is_pinned(&PathBuf::from(dir.to_string_lossy().to_uppercase())), "pins compare case-insensitively");
        assert!(s.unpin(&dir) && !s.unpin(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn additive_schema_and_sanitize() {
        let s = Session::parse(r#"{"windows":[{"tabs":[{"location":"Drives"}],"active":7,"future":1}],"quick_access":["rel", "C:\\x", "c:\\X\\"],"extra":true}"#).unwrap();
        assert_eq!(s.version, SESSION_VERSION);
        assert_eq!(s.windows[0].active, 0, "active clamped");
        assert_eq!(s.windows[0].tabs[0].view, ViewMode::List);
        assert_eq!(s.quick_access, vec![PathBuf::from(r"C:\x")], "relative dropped, duplicates merged");
        let empty = Session::parse(r#"{"windows":[{"tabs":[]}]}"#).unwrap();
        assert!(empty.windows.is_empty());
        assert!(Session::parse("not json").is_none());
    }

    #[test]
    fn unparseable_file_is_never_overwritten() {
        let dir = tmp("bad");
        let file = dir.join("files-session.json");
        std::fs::write(&file, b"{ broken").unwrap();
        assert!(save_to(&file, &Session::default()).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{ broken");
        assert_eq!(load_from(&file), Session::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
