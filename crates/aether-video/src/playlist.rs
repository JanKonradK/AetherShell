//! Folder playlist (W1B): the video files next to the open one, in Explorer's natural order
//! (`aether_files::listing` + `StrCmpLogicalW`), the current index, previous / next and the
//! drawer's open state. Listing is synchronous: the host runs [`list_folder`] on a worker thread.

use std::path::{Path, PathBuf};

use aether_files::listing::{self, Filter, SortSpec};

/// Extensions Aether Video opens, lists and offers Windows ("Register Aether Video").
pub const VIDEO_EXTENSIONS: [&str; 10] = [".mp4", ".m4v", ".mov", ".mkv", ".webm", ".avi", ".wmv", ".asf", ".ts", ".m2ts"];

/// Whether Aether Video opens `path` (by extension, any case).
pub fn is_video_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| VIDEO_EXTENSIONS.iter().any(|x| x[1..].eq_ignore_ascii_case(e)))
}

/// One playlist row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistItem {
    pub path: PathBuf,
    pub name: String,
}

/// The videos in `dir` (hidden / system files skipped), naturally sorted.
pub fn list_folder(dir: &Path) -> Vec<PlaylistItem> {
    let filter = Filter::files_with_extensions(&VIDEO_EXTENSIONS);
    let mut rows = listing::list_dir(dir, &filter).unwrap_or_default();
    rows.retain(|e| !e.is_dir);
    listing::sort_entries(&mut rows, SortSpec::default());
    rows.into_iter().map(|e| PlaylistItem { path: e.path, name: e.name }).collect()
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// The folder playlist of one window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Playlist {
    dir: Option<PathBuf>,
    items: Vec<PlaylistItem>,
    current: Option<usize>,
    open: bool,
    /// Drawer scroll offset in DIPs.
    pub scroll: f32,
}

impl Playlist {
    /// Lists the folder of `current` (blocking) and selects it.
    pub fn for_file(current: &Path) -> Self {
        let mut p = Self::default();
        if let Some(dir) = current.parent() {
            p.set_items(dir.to_path_buf(), list_folder(dir), current);
        }
        p
    }

    /// Replaces the rows (a finished folder listing) and selects `current` in them.
    pub fn set_items(&mut self, dir: PathBuf, items: Vec<PlaylistItem>, current: &Path) {
        self.dir = Some(dir);
        self.items = items;
        self.select(current);
    }

    /// Marks `path` current; `None` when it is not in the list (e.g. a dropped file elsewhere).
    pub fn select(&mut self, path: &Path) -> Option<usize> {
        self.current = self.items.iter().position(|i| same_path(&i.path, path));
        self.current
    }

    /// Whether `dir` is the listed folder.
    pub fn lists(&self, dir: &Path) -> bool {
        self.dir.as_deref().is_some_and(|d| same_path(d, dir))
    }

    pub fn items(&self) -> &[PlaylistItem] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    pub fn get(&self, i: usize) -> Option<&PlaylistItem> {
        self.items.get(i)
    }

    /// The previous video (none before the first or when the current one is unlisted).
    pub fn prev(&self) -> Option<&Path> {
        let i = self.current?.checked_sub(1)?;
        self.items.get(i).map(|i| i.path.as_path())
    }

    /// The next video (none after the last).
    pub fn next(&self) -> Option<&Path> {
        self.items.get(self.current? + 1).map(|i| i.path.as_path())
    }

    pub fn has_prev(&self) -> bool {
        self.prev().is_some()
    }

    pub fn has_next(&self) -> bool {
        self.next().is_some()
    }

    /// Opens or closes the drawer; returns the new state.
    pub fn toggle(&mut self) -> bool {
        self.open = !self.open;
        self.open
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Clamps the drawer scroll for `rows` of `row_h` in a viewport `view_h` tall.
    pub fn clamp_scroll(&mut self, row_h: f32, view_h: f32) {
        let max = (self.items.len() as f32 * row_h - view_h).max(0.0);
        self.scroll = if self.scroll.is_finite() { self.scroll.clamp(0.0, max) } else { 0.0 };
    }

    /// Scrolls so the current row is visible.
    pub fn reveal_current(&mut self, row_h: f32, view_h: f32) {
        if let Some(i) = self.current {
            let top = i as f32 * row_h;
            if top < self.scroll {
                self.scroll = top;
            } else if top + row_h > self.scroll + view_h {
                self.scroll = top + row_h - view_h;
            }
        }
        self.clamp_scroll(row_h, view_h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_extensions_match_any_case() {
        for ext in VIDEO_EXTENSIONS {
            assert!(ext.starts_with('.'));
            assert!(is_video_path(Path::new(&format!(r"C:\v\a{}", ext.to_uppercase()))), "{ext}");
        }
        for p in [r"C:\a.png", r"C:\a.srt", r"C:\noext", r"C:\a.mp4.txt"] {
            assert!(!is_video_path(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn lists_naturally_sorted_videos_and_steps() {
        let dir = std::env::temp_dir().join(format!("aether-video-playlist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub.mp4")).unwrap();
        for f in ["clip10.mp4", "clip2.mkv", "Clip1.MOV", "notes.txt", "clip2.srt", "z.webm"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let current = dir.join("clip2.mkv");
        let mut p = Playlist::for_file(&current);
        let names: Vec<&str> = p.items().iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Clip1.MOV", "clip2.mkv", "clip10.mp4", "z.webm"], "natural order, videos only, no folders");
        assert!(p.lists(&dir));
        assert_eq!(p.current(), Some(1));
        assert_eq!(p.prev(), Some(dir.join("Clip1.MOV").as_path()));
        assert_eq!(p.next(), Some(dir.join("clip10.mp4").as_path()));
        assert_eq!(p.select(&dir.join("CLIP1.mov")), Some(0), "case-insensitive");
        assert!(!p.has_prev() && p.has_next());
        p.select(&dir.join("z.webm"));
        assert!(p.has_prev() && !p.has_next());
        assert_eq!(p.select(&dir.join("elsewhere.mp4")), None);
        assert!(p.prev().is_none() && p.next().is_none(), "unlisted file has no neighbours");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drawer_toggle_and_scroll() {
        let items = (0..20).map(|i| PlaylistItem { path: PathBuf::from(format!(r"C:\v\{i}.mp4")), name: format!("{i}.mp4") }).collect();
        let mut p = Playlist::default();
        assert!(!p.is_open());
        assert!(p.toggle());
        assert!(!p.toggle());
        p.set_open(true);
        assert!(p.is_open());
        p.set_items(PathBuf::from(r"C:\v"), items, Path::new(r"C:\v\15.mp4"));
        p.reveal_current(44.0, 220.0);
        assert_eq!(p.scroll, 16.0 * 44.0 - 220.0, "current row brought into view");
        p.scroll = 1e9;
        p.clamp_scroll(44.0, 220.0);
        assert_eq!(p.scroll, 20.0 * 44.0 - 220.0);
        p.scroll = f32::NAN;
        p.clamp_scroll(44.0, 220.0);
        assert_eq!(p.scroll, 0.0);
        assert!(Playlist::for_file(Path::new("")).is_empty());
    }
}
