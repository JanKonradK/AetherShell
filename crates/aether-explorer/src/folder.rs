//! Rows of one tab: sorted entries merged batch by batch, the instant name filter, live
//! folder-watch updates and the load state (loading / ready / empty / unreadable).

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use aether_files::listing::{compare, sort_entries, Entry, SortSpec};
use aether_system::{EntryChange, EntryEvent};

use crate::session::same_path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadState {
    Loading,
    Ready,
    /// The folder couldn't be read (access denied, gone, offline).
    Error(String),
}

/// Sorted rows plus the filtered view the UI draws.
#[derive(Debug, Clone)]
pub struct FolderData {
    /// All entries, sorted by `sort`.
    pub entries: Vec<Entry>,
    /// Indices into `entries` that pass `filter`, in order.
    pub visible: Vec<u32>,
    pub filter: String,
    pub sort: SortSpec,
    pub state: LoadState,
    /// Listing generation the rows belong to.
    pub gen: u64,
    /// Bumped on every change (scene signatures).
    pub version: u64,
}

impl Default for FolderData {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            visible: Vec::new(),
            filter: String::new(),
            sort: SortSpec::default(),
            state: LoadState::Loading,
            gen: 0,
            version: 0,
        }
    }
}

/// Case-insensitive substring match (the instant in-folder filter).
pub fn name_matches(name: &str, needle_lower: &str) -> bool {
    needle_lower.is_empty() || name.to_lowercase().contains(needle_lower)
}

impl FolderData {
    /// Starts a new listing generation: drops rows and keeps sort and filter.
    pub fn reset(&mut self, gen: u64) {
        self.entries.clear();
        self.visible.clear();
        self.state = LoadState::Loading;
        self.gen = gen;
        self.version += 1;
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    /// Visible row `i`.
    pub fn row(&self, i: usize) -> Option<&Entry> {
        self.visible.get(i).and_then(|&k| self.entries.get(k as usize))
    }

    /// Visible index of `path`.
    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.visible.iter().position(|&k| same_path(&self.entries[k as usize].path, path))
    }

    /// Merges an unsorted batch into the sorted rows (sort the batch, then a linear merge).
    pub fn add_batch(&mut self, mut rows: Vec<Entry>) {
        if rows.is_empty() {
            return;
        }
        sort_entries(&mut rows, self.sort);
        let old = std::mem::take(&mut self.entries);
        let mut out = Vec::with_capacity(old.len() + rows.len());
        let (mut a, mut b) = (old.into_iter().peekable(), rows.into_iter().peekable());
        loop {
            let take_a = match (a.peek(), b.peek()) {
                (Some(x), Some(y)) => compare(x, y, self.sort) != Ordering::Greater,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            let next = if take_a { a.next() } else { b.next() };
            out.extend(next);
        }
        self.entries = out;
        self.refilter();
    }

    /// The listing finished.
    pub fn finish(&mut self, error: Option<String>) {
        self.state = match error {
            Some(e) if self.entries.is_empty() => LoadState::Error(e),
            _ => LoadState::Ready,
        };
        self.version += 1;
    }

    pub fn set_sort(&mut self, sort: SortSpec) {
        if self.sort == sort {
            return;
        }
        self.sort = sort;
        sort_entries(&mut self.entries, sort);
        self.refilter();
    }

    pub fn set_filter(&mut self, filter: &str) {
        if self.filter == filter {
            return;
        }
        self.filter = filter.to_string();
        self.refilter();
    }

    fn refilter(&mut self) {
        let needle = self.filter.to_lowercase();
        self.visible = (0..self.entries.len() as u32).filter(|&i| name_matches(&self.entries[i as usize].name, &needle)).collect();
        self.version += 1;
    }

    /// Inserts or replaces one entry, keeping order.
    pub fn upsert(&mut self, e: Entry) {
        if let Some(i) = self.entries.iter().position(|x| same_path(&x.path, &e.path)) {
            self.entries.remove(i);
        }
        let at = self.entries.partition_point(|x| compare(x, &e, self.sort) == Ordering::Less);
        self.entries.insert(at, e);
        self.refilter();
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.entries.len();
        self.entries.retain(|x| !same_path(&x.path, path));
        let changed = before != self.entries.len();
        if changed {
            self.refilter();
        }
        changed
    }

    /// Applies a folder-watch event (stats the entry on the calling thread). Returns whether the
    /// rows changed.
    pub fn apply_watch(&mut self, ev: &EntryEvent, include_hidden: bool) -> bool {
        match &ev.change {
            EntryChange::Removed => self.remove(&ev.path),
            EntryChange::Renamed { from } => {
                let removed = from.as_deref().is_some_and(|f| self.remove(f));
                self.stat_upsert(&ev.path, include_hidden) || removed
            }
            EntryChange::Added | EntryChange::Modified => self.stat_upsert(&ev.path, include_hidden),
        }
    }

    fn stat_upsert(&mut self, path: &Path, include_hidden: bool) -> bool {
        match stat_entry(path) {
            Some(e) if include_hidden || !(e.is_hidden || e.is_system) => {
                self.upsert(e);
                if self.state != LoadState::Loading {
                    self.state = LoadState::Ready;
                }
                true
            }
            Some(_) => false,
            None => self.remove(path),
        }
    }

    /// Paths of the visible rows in `sel`.
    pub fn paths_of(&self, sel: impl IntoIterator<Item = usize>) -> Vec<PathBuf> {
        sel.into_iter().filter_map(|i| self.row(i)).map(|e| e.path.clone()).collect()
    }

    /// Visible indices of `paths` (selection restore after a re-sort / refresh).
    pub fn indices_of(&self, paths: &[PathBuf]) -> Vec<usize> {
        paths.iter().filter_map(|p| self.index_of(p)).collect()
    }

    /// Total bytes of the visible rows in `sel`.
    pub fn size_of(&self, sel: impl IntoIterator<Item = usize>) -> u64 {
        sel.into_iter().filter_map(|i| self.row(i)).map(|e| e.size_bytes).sum()
    }
}

/// `Entry` for one existing path (attributes, size, mtime) via `std::fs::metadata`.
pub fn stat_entry(path: &Path) -> Option<Entry> {
    use std::os::windows::fs::MetadataExt;
    let md = std::fs::symlink_metadata(path).ok()?;
    let dir = path.parent()?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let is_dir = md.is_dir() || (md.file_attributes() & 0x10) != 0;
    let mut e = Entry::new(dir, &name, is_dir, if is_dir { 0 } else { md.file_size() }, md.last_write_time());
    let attrs = md.file_attributes();
    e.is_hidden = attrs & 0x2 != 0;
    e.is_system = attrs & 0x4 != 0;
    Some(e)
}

/// Explorer-style byte size (`1.4 MB`).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Local date and time of a raw `FILETIME` (100 ns since 1601), `""` for 0.
pub fn format_filetime(ft: u64) -> String {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    if ft <= EPOCH_DIFF_100NS {
        return String::new();
    }
    let unix_100ns = ft - EPOCH_DIFF_100NS;
    let secs = (unix_100ns / 10_000_000) as i64;
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(utc) => utc.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_files::listing::SortBy;
    use std::time::SystemTime;

    fn e(name: &str, is_dir: bool, size: u64) -> Entry {
        Entry::new(Path::new(r"C:\t"), name, is_dir, size, 0)
    }

    fn names(f: &FolderData) -> Vec<String> {
        (0..f.len()).map(|i| f.row(i).unwrap().name.clone()).collect()
    }

    #[test]
    fn batches_merge_in_natural_order_with_folders_first() {
        let mut f = FolderData::default();
        f.add_batch(vec![e("file10.txt", false, 1), e("b", true, 0), e("file2.txt", false, 1)]);
        f.add_batch(vec![e("a", true, 0), e("file1.txt", false, 1)]);
        assert_eq!(names(&f), ["a", "b", "file1.txt", "file2.txt", "file10.txt"]);
        f.set_sort(SortSpec { by: SortBy::Size, descending: true, folders_first: true });
        assert_eq!(names(&f)[..2], ["b", "a"], "folders stay first when descending");
        f.finish(None);
        assert_eq!(f.state, LoadState::Ready);
    }

    #[test]
    fn filter_upsert_remove_and_errors() {
        let mut f = FolderData::default();
        f.add_batch(vec![e("Report.pdf", false, 10), e("notes.txt", false, 20), e("photos", true, 0)]);
        f.set_filter("O");
        assert_eq!(names(&f), ["photos", "notes.txt", "Report.pdf"]);
        f.set_filter("rep");
        assert_eq!(names(&f), ["Report.pdf"]);
        f.set_filter("");
        f.upsert(e("archive.zip", false, 5));
        assert_eq!(names(&f), ["photos", "archive.zip", "notes.txt", "Report.pdf"]);
        assert!(f.remove(Path::new(r"c:\T\NOTES.TXT")), "case-insensitive");
        assert_eq!(f.index_of(Path::new(r"C:\t\Report.pdf")), Some(2));
        assert_eq!(f.size_of([1, 2]), 15);
        assert_eq!(f.indices_of(&f.paths_of([2, 0])), vec![2, 0]);
        let mut bad = FolderData::default();
        bad.finish(Some("Access is denied".into()));
        assert_eq!(bad.state, LoadState::Error("Access is denied".into()));
        assert!(bad.is_empty());
    }

    #[test]
    fn watch_events_add_rename_remove() {
        let dir = std::env::temp_dir().join(format!("aether-explorer-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = FolderData::default();
        f.finish(None);
        let a = dir.join("a.txt");
        std::fs::write(&a, b"hello").unwrap();
        let ev = |path: &Path, change| EntryEvent { dir: dir.clone(), path: path.to_path_buf(), change, at: SystemTime::now() };
        assert!(f.apply_watch(&ev(&a, EntryChange::Added), false));
        assert_eq!(f.row(0).unwrap().size_bytes, 5);
        let b = dir.join("b.txt");
        std::fs::rename(&a, &b).unwrap();
        assert!(f.apply_watch(&ev(&b, EntryChange::Renamed { from: Some(a.clone()) }), false));
        assert_eq!(names(&f), ["b.txt"]);
        std::fs::remove_file(&b).unwrap();
        assert!(f.apply_watch(&ev(&b, EntryChange::Modified), false), "a vanished entry is removed");
        assert!(f.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sizes_and_dates_format() {
        assert_eq!(format_size(512), "512 bytes");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(250 * 1024 * 1024), "250 MB");
        assert_eq!(format_filetime(0), "");
        assert_eq!(format_filetime(133_000_000_000_000_000).len(), 16);
    }
}
