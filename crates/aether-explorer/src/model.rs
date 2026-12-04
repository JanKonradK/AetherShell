//! Navigation model: locations, per-tab history, view, sort and multi-selection.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use aether_files::listing::{SortBy, SortSpec};
use serde::{Deserialize, Serialize};

/// Most history entries a tab keeps (oldest dropped first).
pub const HISTORY_CAP: usize = 64;

/// What a tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Location {
    Folder(PathBuf),
    Drives,
    RecycleBin,
    Search { root: PathBuf, query: String },
}

impl Location {
    /// The folder a location lists or searches, if any.
    pub fn folder(&self) -> Option<&Path> {
        match self {
            Self::Folder(p) | Self::Search { root: p, .. } => Some(p),
            Self::Drives | Self::RecycleBin => None,
        }
    }

    /// Short human title (tab label).
    pub fn title(&self) -> String {
        match self {
            Self::Folder(p) => display_name(p),
            Self::Drives => "This PC".into(),
            Self::RecycleBin => "Recycle Bin".into(),
            Self::Search { query, .. } => format!("Search \u{201C}{query}\u{201D}"),
        }
    }

    /// Parent location (`Alt+Up`): a drive root goes to Drives.
    pub fn parent(&self) -> Option<Location> {
        match self {
            Self::Folder(p) => Some(p.parent().map_or(Self::Drives, |q| Self::Folder(q.to_path_buf()))),
            Self::Search { root, .. } => Some(Self::Folder(root.clone())),
            Self::RecycleBin => Some(Self::Drives),
            Self::Drives => None,
        }
    }
}

/// Last path component, or the path itself for roots (`C:\`).
pub fn display_name(p: &Path) -> String {
    match p.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => {
            let s = p.to_string_lossy();
            s.trim_end_matches('\\').to_string() + "\\"
        }
    }
}

/// Breadcrumb segments of a folder: `(label, path)` from the root down.
pub fn crumbs(p: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = p.ancestors().map(|a| (display_name(a), a.to_path_buf())).collect();
    out.reverse();
    out
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ViewMode {
    #[default]
    List,
    Grid,
}

/// Serializable [`SortSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortPref {
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub descending: bool,
}

impl From<SortSpec> for SortPref {
    fn from(s: SortSpec) -> Self {
        let by = match s.by {
            SortBy::Name => "name",
            SortBy::Modified => "modified",
            SortBy::Size => "size",
            SortBy::Kind => "kind",
        };
        Self { by: by.into(), descending: s.descending }
    }
}

impl From<&SortPref> for SortSpec {
    fn from(p: &SortPref) -> Self {
        let by = match p.by.as_str() {
            "modified" => SortBy::Modified,
            "size" => SortBy::Size,
            "kind" => SortBy::Kind,
            _ => SortBy::Name,
        };
        SortSpec { by, descending: p.descending, folders_first: true }
    }
}

/// One tab: history, view, sort, selection and scroll.
#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    pub history: Vec<Location>,
    pub cursor: usize,
    pub view: ViewMode,
    pub sort: SortSpec,
    /// Selected row indices (into the visible, sorted rows).
    pub selection: BTreeSet<usize>,
    /// Shift+click anchor.
    pub anchor: Option<usize>,
    /// Keyboard focus row.
    pub focus: Option<usize>,
    /// Scroll offset in DIPs.
    pub scroll: f32,
    /// Select this entry once the listing delivers it (`--select`, new folder, rename).
    pub select_after_load: Option<PathBuf>,
}

impl Tab {
    pub fn new(loc: Location) -> Self {
        Self {
            history: vec![loc],
            cursor: 0,
            view: ViewMode::List,
            sort: SortSpec::default(),
            selection: BTreeSet::new(),
            anchor: None,
            focus: None,
            scroll: 0.0,
            select_after_load: None,
        }
    }

    pub fn location(&self) -> &Location {
        &self.history[self.cursor.min(self.history.len() - 1)]
    }

    /// Goes to `loc`, dropping forward history. Returns `false` when already there.
    pub fn navigate(&mut self, loc: Location) -> bool {
        if *self.location() == loc {
            return false;
        }
        self.history.truncate(self.cursor + 1);
        self.history.push(loc);
        if self.history.len() > HISTORY_CAP {
            let drop = self.history.len() - HISTORY_CAP;
            self.history.drain(..drop);
        }
        self.cursor = self.history.len() - 1;
        self.reset_view_state();
        true
    }

    /// Replaces the current entry without growing history (e.g. a live search query edit).
    pub fn replace(&mut self, loc: Location) {
        let c = self.cursor.min(self.history.len() - 1);
        self.history[c] = loc;
        self.reset_view_state();
    }

    pub fn can_back(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_forward(&self) -> bool {
        self.cursor + 1 < self.history.len()
    }

    pub fn back(&mut self) -> bool {
        if !self.can_back() {
            return false;
        }
        let from = self.location().clone();
        self.cursor -= 1;
        self.reset_view_state();
        // Coming back out of a folder selects it, as Explorer does.
        if let (Location::Folder(child), Some(Location::Folder(parent))) = (&from, Some(self.location())) {
            if child.parent() == Some(parent.as_path()) {
                self.select_after_load = Some(child.clone());
            }
        }
        true
    }

    pub fn forward(&mut self) -> bool {
        if !self.can_forward() {
            return false;
        }
        self.cursor += 1;
        self.reset_view_state();
        true
    }

    /// Goes to the parent and selects the folder we came from.
    pub fn up(&mut self) -> bool {
        let from = self.location().clone();
        let Some(parent) = from.parent() else { return false };
        let came_from = match &from {
            Location::Folder(p) => Some(p.clone()),
            _ => None,
        };
        let moved = self.navigate(parent);
        if moved {
            self.select_after_load = came_from;
        }
        moved
    }

    fn reset_view_state(&mut self) {
        self.selection.clear();
        self.anchor = None;
        self.focus = None;
        self.scroll = 0.0;
        self.select_after_load = None;
    }

    /// Mouse selection of row `i` among `count` rows.
    pub fn click(&mut self, i: usize, count: usize, ctrl: bool, shift: bool) {
        if i >= count {
            if !ctrl && !shift {
                self.clear_selection();
            }
            return;
        }
        if shift {
            let a = self.anchor.unwrap_or(i).min(count - 1);
            let (lo, hi) = (a.min(i), a.max(i));
            if !ctrl {
                self.selection.clear();
            }
            self.selection.extend(lo..=hi);
        } else if ctrl {
            if !self.selection.remove(&i) {
                self.selection.insert(i);
            }
            self.anchor = Some(i);
        } else {
            self.selection.clear();
            self.selection.insert(i);
            self.anchor = Some(i);
        }
        self.focus = Some(i);
    }

    /// Keyboard move of the focus by `delta` rows (Shift extends from the anchor).
    pub fn move_focus(&mut self, delta: isize, count: usize, shift: bool) -> Option<usize> {
        if count == 0 {
            return None;
        }
        let cur = self.focus.or_else(|| self.selection.iter().next_back().copied());
        let next = match cur {
            None => {
                if delta < 0 {
                    count - 1
                } else {
                    0
                }
            }
            Some(c) => (c as isize + delta).clamp(0, count as isize - 1) as usize,
        };
        self.click(next, count, false, shift);
        Some(next)
    }

    pub fn select_all(&mut self, count: usize) {
        self.selection = (0..count).collect();
        self.anchor = (count > 0).then_some(0);
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.anchor = None;
    }

    /// Clamps selection and focus to `count` rows.
    pub fn clamp_selection(&mut self, count: usize) {
        self.selection.retain(|&i| i < count);
        self.focus = self.focus.filter(|&f| f < count);
        self.anchor = self.anchor.filter(|&a| a < count);
    }
}

/// Opening location when no path is given: the user's home, else Desktop, else This PC.
pub fn default_location() -> Location {
    default_location_from(dirs::home_dir(), dirs::desktop_dir())
}

pub fn default_location_from(home: Option<PathBuf>, desktop: Option<PathBuf>) -> Location {
    [home, desktop].into_iter().flatten().find(|p| p.is_dir()).map_or(Location::Drives, Location::Folder)
}

/// Where a launch path should open: a folder opens itself; a file opens its parent with the file
/// selected; a missing path falls back to the default location.
pub fn resolve_launch(path: Option<&Path>, select: Option<&Path>) -> (Location, Option<PathBuf>) {
    match path {
        Some(p) if p.is_dir() => (Location::Folder(p.to_path_buf()), select.map(Path::to_path_buf)),
        Some(p) if p.is_file() => match p.parent() {
            Some(parent) => (Location::Folder(parent.to_path_buf()), Some(p.to_path_buf())),
            None => (default_location(), None),
        },
        _ => match select.and_then(Path::parent).filter(|d| d.is_dir()) {
            Some(dir) => (Location::Folder(dir.to_path_buf()), select.map(Path::to_path_buf)),
            None => (default_location(), None),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(p: &str) -> Location {
        Location::Folder(PathBuf::from(p))
    }

    #[test]
    fn history_back_forward_truncates_and_caps() {
        let mut t = Tab::new(f(r"C:\a"));
        assert!(t.navigate(f(r"C:\a\b")));
        assert!(!t.navigate(f(r"C:\a\b")), "same location is a no-op");
        assert!(t.navigate(f(r"C:\a\b\c")));
        assert!(t.back());
        assert_eq!(t.location(), &f(r"C:\a\b"));
        assert_eq!(t.select_after_load.as_deref(), Some(Path::new(r"C:\a\b\c")), "back selects the child");
        assert!(t.can_forward());
        t.navigate(f(r"C:\x"));
        assert!(!t.can_forward(), "navigate drops forward history");
        assert_eq!(t.history.len(), 3);
        assert!(t.back() && t.back() && !t.back());
        assert!(t.forward());
        for i in 0..100 {
            t.navigate(f(&format!(r"C:\n{i}")));
        }
        assert_eq!(t.history.len(), HISTORY_CAP);
        assert_eq!(t.location(), &f(r"C:\n99"));
    }

    #[test]
    fn up_goes_to_parent_then_drives_and_selects_origin() {
        let mut t = Tab::new(f(r"C:\a\b"));
        assert!(t.up());
        assert_eq!(t.location(), &f(r"C:\a"));
        assert_eq!(t.select_after_load.as_deref(), Some(Path::new(r"C:\a\b")));
        assert!(t.up());
        assert_eq!(t.location(), &f(r"C:\"));
        assert!(t.up());
        assert_eq!(t.location(), &Location::Drives);
        assert!(!t.up());
        let s = Location::Search { root: PathBuf::from(r"C:\a"), query: "x".into() };
        assert_eq!(s.parent(), Some(f(r"C:\a")));
        assert_eq!(Location::RecycleBin.parent(), Some(Location::Drives));
    }

    #[test]
    fn selection_click_ctrl_shift_and_all() {
        let mut t = Tab::new(Location::Drives);
        t.click(2, 10, false, false);
        assert_eq!(t.selection, BTreeSet::from([2]));
        t.click(5, 10, false, true);
        assert_eq!(t.selection, (2..=5).collect());
        t.click(3, 10, true, false);
        assert_eq!(t.selection, BTreeSet::from([2, 4, 5]));
        t.click(0, 10, true, true);
        assert_eq!(t.selection, (0..=5).collect(), "ctrl+shift adds the range from the anchor");
        t.select_all(10);
        assert_eq!(t.selection.len(), 10);
        t.click(99, 10, false, false);
        assert!(t.selection.is_empty(), "click on empty space clears");
        assert_eq!(t.move_focus(1, 10, false), Some(1), "focus survives a click on empty space");
        assert_eq!(t.move_focus(3, 10, true), Some(4));
        assert_eq!(t.selection, (1..=4).collect());
        let mut fresh = Tab::new(Location::Drives);
        assert_eq!(fresh.move_focus(1, 10, false), Some(0));
        assert_eq!(fresh.move_focus(-1, 0, false), None);
        assert_eq!(t.move_focus(100, 10, false), Some(9));
        t.clamp_selection(4);
        assert!(t.selection.is_empty() && t.focus.is_none());
    }

    #[test]
    fn titles_crumbs_and_launch_resolution() {
        assert_eq!(display_name(Path::new(r"C:\")), r"C:\");
        assert_eq!(display_name(Path::new(r"C:\Users")), "Users");
        let c = crumbs(Path::new(r"C:\a\b"));
        assert_eq!(c.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), [r"C:\", "a", "b"]);
        assert_eq!(c[1].1, PathBuf::from(r"C:\a"));
        assert_eq!(Location::Drives.title(), "This PC");
        let dir = std::env::temp_dir().join(format!("aether-explorer-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(resolve_launch(Some(&dir), None), (Location::Folder(dir.clone()), None));
        assert_eq!(resolve_launch(Some(&file), None), (Location::Folder(dir.clone()), Some(file.clone())));
        assert_eq!(resolve_launch(None, Some(&file)), (Location::Folder(dir.clone()), Some(file.clone())));
        assert_eq!(default_location_from(None, Some(dir.clone())), Location::Folder(dir.clone()));
        assert_eq!(default_location_from(Some(dir.join("missing")), None), Location::Drives);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sort_pref_round_trips() {
        for by in [SortBy::Name, SortBy::Modified, SortBy::Size, SortBy::Kind] {
            let s = SortSpec { by, descending: true, folders_first: true };
            assert_eq!(SortSpec::from(&SortPref::from(s)), s);
        }
        assert_eq!(SortSpec::from(&SortPref { by: "bogus".into(), descending: false }), SortSpec::default());
    }
}
