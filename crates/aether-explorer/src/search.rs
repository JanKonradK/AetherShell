//! Recursive search under a folder: Everything when it runs, else a bounded background `walkdir`.
//!
//! The in-folder name filter is instant and lives in [`crate::folder::FolderData::set_filter`].
//! A recursive search streams [`SearchEvent`]s; it stops at [`MAX_RESULTS`] or as soon as its
//! cancel token is set (a new query, navigation or tab close).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use aether_files::listing::Entry;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Result cap of the fallback walk.
pub const MAX_RESULTS: usize = 5_000;
/// Rows per streamed batch.
pub const BATCH: usize = 256;
/// Everything's own cap per query (its IPC caps at 1000).
pub const EVERYTHING_MAX: u32 = 1_000;

#[derive(Debug, Clone, PartialEq)]
pub enum SearchEvent {
    Batch { gen: u64, rows: Vec<Entry> },
    Done { gen: u64, total: usize, capped: bool, cancelled: bool, engine: Engine },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Everything,
    Walk,
}

/// A running search; dropping it cancels.
pub struct SearchJob {
    pub gen: u64,
    pub rx: Receiver<SearchEvent>,
    cancel: Arc<AtomicBool>,
}

impl SearchJob {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Drop for SearchJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Lower-case query terms (all must appear in the name).
pub fn terms(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

pub fn name_matches_terms(name: &str, terms: &[String]) -> bool {
    let n = name.to_lowercase();
    !terms.is_empty() && terms.iter().all(|t| n.contains(t.as_str()))
}

/// Everything query restricted to `root` (`path:"<root>\" <query>`).
pub fn everything_query(root: &Path, query: &str) -> String {
    let mut r = root.to_string_lossy().into_owned();
    if !r.ends_with('\\') {
        r.push('\\');
    }
    format!("path:\"{r}\" {}", query.trim())
}

/// Starts a search of `root` for `query`. `notify = (raw HWND, msg)` is posted after each event.
pub fn start(root: PathBuf, query: String, gen: u64, notify: Option<(isize, u32)>, use_everything: bool) -> SearchJob {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let token = cancel.clone();
    let spawned = std::thread::Builder::new().name("aether-files-search".into()).spawn(move || {
        let sink = Sink { tx, notify };
        if use_everything && aether_files::is_everything_running() {
            if let Ok(found) = aether_files::query_everything_sorted(&everything_query(&root, &query), EVERYTHING_MAX, aether_files::everything::EVERYTHING_IPC_SORT_NAME_ASCENDING) {
                let rows: Vec<Entry> = found
                    .into_iter()
                    .filter_map(|r| {
                        let p = PathBuf::from(&r.full_path);
                        let dir = p.parent()?.to_path_buf();
                        Some(Entry::new(&dir, &r.name, r.is_dir, r.size_bytes, 0))
                    })
                    .collect();
                let total = rows.len();
                if !token.load(Ordering::Acquire) {
                    sink.send(SearchEvent::Batch { gen, rows });
                }
                sink.send(SearchEvent::Done { gen, total, capped: total >= EVERYTHING_MAX as usize, cancelled: token.load(Ordering::Acquire), engine: Engine::Everything });
                return;
            }
        }
        walk(&root, &query, gen, &token, MAX_RESULTS, &sink);
    });
    if spawned.is_err() {
        cancel.store(true, Ordering::Release);
    }
    SearchJob { gen, rx, cancel }
}

struct Sink {
    tx: Sender<SearchEvent>,
    notify: Option<(isize, u32)>,
}

impl Sink {
    fn send(&self, ev: SearchEvent) {
        let _ = self.tx.send(ev);
        if let Some((hwnd, msg)) = self.notify {
            // SAFETY: posting to a window that may be gone only fails.
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Bounded walk: name matches under `root`, at most `cap`, stopping as soon as `cancel` is set.
fn walk(root: &Path, query: &str, gen: u64, cancel: &AtomicBool, cap: usize, sink: &Sink) {
    use std::os::windows::fs::MetadataExt;
    let terms = terms(query);
    let mut batch = Vec::with_capacity(BATCH);
    let mut total = 0usize;
    let mut cancelled = false;
    for e in walkdir::WalkDir::new(root).min_depth(1).follow_links(false).into_iter().filter_map(Result::ok) {
        if cancel.load(Ordering::Acquire) {
            cancelled = true;
            break;
        }
        let name = e.file_name().to_string_lossy();
        if !name_matches_terms(&name, &terms) {
            continue;
        }
        let Some(dir) = e.path().parent() else { continue };
        let md = e.metadata().ok();
        let is_dir = e.file_type().is_dir();
        let (size, mtime) = md.as_ref().map_or((0, 0), |m| (m.file_size(), m.last_write_time()));
        batch.push(Entry::new(dir, &name, is_dir, size, mtime));
        total += 1;
        if batch.len() >= BATCH {
            sink.send(SearchEvent::Batch { gen, rows: std::mem::take(&mut batch) });
        }
        if total >= cap {
            break;
        }
    }
    if !batch.is_empty() && !cancelled {
        sink.send(SearchEvent::Batch { gen, rows: batch });
    }
    sink.send(SearchEvent::Done { gen, total, capped: total >= cap, cancelled, engine: Engine::Walk });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn tree(name: &str, files: usize) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aether-explorer-search-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for sub in 0..4 {
            let s = d.join(format!("sub{sub}"));
            std::fs::create_dir_all(&s).unwrap();
            for i in 0..files {
                std::fs::write(s.join(format!("match-{i}.txt")), b"").unwrap();
                std::fs::write(s.join(format!("other-{i}.log")), b"").unwrap();
            }
        }
        d
    }

    fn collect(job: &SearchJob) -> (Vec<Entry>, SearchEvent) {
        let mut rows = Vec::new();
        loop {
            match job.rx.recv_timeout(Duration::from_secs(20)).expect("search event") {
                SearchEvent::Batch { rows: r, .. } => rows.extend(r),
                done => return (rows, done),
            }
        }
    }

    #[test]
    fn terms_and_everything_query() {
        assert!(name_matches_terms("Holiday Photo 2024.JPG", &terms("photo 2024")));
        assert!(!name_matches_terms("Holiday.jpg", &terms("photo")));
        assert!(!name_matches_terms("x", &terms("   ")), "an empty query matches nothing");
        assert_eq!(everything_query(Path::new(r"C:\Data"), " cat "), r#"path:"C:\Data\" cat"#);
        assert_eq!(everything_query(Path::new(r"C:\"), "x"), r#"path:"C:\" x"#);
    }

    #[test]
    fn walk_finds_matches_and_respects_the_cap() {
        let d = tree("cap", 30);
        let job = start(d.clone(), "MATCH".into(), 7, None, false);
        let (rows, done) = collect(&job);
        assert_eq!(rows.len(), 120);
        assert!(rows.iter().all(|e| e.name.starts_with("match-")));
        assert_eq!(done, SearchEvent::Done { gen: 7, total: 120, capped: false, cancelled: false, engine: Engine::Walk });
        let (tx, rx) = mpsc::channel();
        walk(&d, "match", 1, &AtomicBool::new(false), 50, &Sink { tx, notify: None });
        let mut n = 0;
        let mut last = None;
        for ev in rx.try_iter() {
            match ev {
                SearchEvent::Batch { rows, .. } => n += rows.len(),
                d => last = Some(d),
            }
        }
        assert_eq!(n, 50);
        assert!(matches!(last, Some(SearchEvent::Done { capped: true, total: 50, .. })));
        assert_eq!(MAX_RESULTS, 5_000);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_stops_the_walk_promptly() {
        let d = tree("cancel", 200);
        let cancel = AtomicBool::new(true);
        let (tx, rx) = mpsc::channel();
        let t0 = Instant::now();
        walk(&d, "match", 3, &cancel, MAX_RESULTS, &Sink { tx, notify: None });
        let evs: Vec<_> = rx.try_iter().collect();
        assert_eq!(evs, vec![SearchEvent::Done { gen: 3, total: 0, capped: false, cancelled: true, engine: Engine::Walk }]);
        assert!(t0.elapsed() < Duration::from_millis(200));
        // Cancelling a running job (drop) ends its thread with a cancelled Done.
        let job = start(d.clone(), "match".into(), 9, None, false);
        job.cancel();
        let (_, done) = collect(&job);
        assert!(matches!(done, SearchEvent::Done { gen: 9, .. }));
        let _ = std::fs::remove_dir_all(&d);
    }
}
