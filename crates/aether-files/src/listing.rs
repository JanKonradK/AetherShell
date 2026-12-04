//! Streaming directory listing for Aether Files and the Aether Photos filmstrip.
//!
//! A background worker enumerates one folder with `FindFirstFileExW(FindExInfoBasic,
//! FIND_FIRST_EX_LARGE_FETCH)` (no 8.3 names, 64 KiB fetches) and streams [`BATCH_ROWS`]-row
//! batches over `mpsc`, optionally waking a window with `PostMessageW`. Every listing carries a
//! generation id and a shared cancel token, so a newer navigation simply cancels the old one and
//! ignores stale batches. Sorting is natural (`StrCmpLogicalW`, Explorer's order) and happens on
//! the consumer side with [`sort_entries`], so batches stream as fast as the disk returns them.

use std::cmp::Ordering;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};
use windows::Win32::UI::Shell::StrCmpLogicalW;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Rows per streamed batch.
pub const BATCH_ROWS: usize = 512;

/// One directory entry.
#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub is_system: bool,
    /// File size in bytes (`0` for folders).
    pub size_bytes: u64,
    /// Last write time as a raw `FILETIME` (100 ns ticks since 1601-01-01 UTC).
    pub mtime_100ns: u64,
    /// Lower-case extension without the dot (`""` for folders and extension-less files).
    pub extension: String,
    /// Pre-computed sort key: NUL-terminated UTF-16 name for `StrCmpLogicalW`.
    name_w: Arc<[u16]>,
    /// Pre-computed sort key: NUL-terminated UTF-16 extension.
    ext_w: Arc<[u16]>,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("name", &self.name)
            .field("is_dir", &self.is_dir)
            .field("size_bytes", &self.size_bytes)
            .field("mtime_100ns", &self.mtime_100ns)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Entry {
    fn eq(&self, o: &Self) -> bool {
        self.path == o.path
            && self.is_dir == o.is_dir
            && self.is_hidden == o.is_hidden
            && self.is_system == o.is_system
            && self.size_bytes == o.size_bytes
            && self.mtime_100ns == o.mtime_100ns
    }
}

impl Entry {
    /// Builds an entry (also used for synthetic rows, e.g. live folder-watch updates).
    pub fn new(dir: &Path, name: &str, is_dir: bool, size_bytes: u64, mtime_100ns: u64) -> Self {
        let extension = if is_dir { String::new() } else { extension_of(name) };
        Self {
            path: dir.join(name),
            name_w: wide_z(name),
            ext_w: wide_z(&extension),
            name: name.to_string(),
            is_dir,
            is_hidden: false,
            is_system: false,
            size_bytes: if is_dir { 0 } else { size_bytes },
            mtime_100ns,
            extension,
        }
    }

    fn from_find(dir: &Path, fd: &WIN32_FIND_DATAW) -> Option<Self> {
        let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
        let raw = &fd.cFileName[..len];
        if raw == [b'.' as u16] || raw == [b'.' as u16, b'.' as u16] || raw.is_empty() {
            return None;
        }
        let name = OsString::from_wide(raw).to_string_lossy().into_owned();
        let attrs = fd.dwFileAttributes;
        let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        let size = (u64::from(fd.nFileSizeHigh) << 32) | u64::from(fd.nFileSizeLow);
        let mtime = (u64::from(fd.ftLastWriteTime.dwHighDateTime) << 32) | u64::from(fd.ftLastWriteTime.dwLowDateTime);
        let mut e = Self::new(dir, &name, is_dir, size, mtime);
        e.is_hidden = attrs & FILE_ATTRIBUTE_HIDDEN.0 != 0;
        e.is_system = attrs & FILE_ATTRIBUTE_SYSTEM.0 != 0;
        Some(e)
    }
}

fn wide_z(s: &str) -> Arc<[u16]> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Lower-case extension of `name` without the dot (`""` when none; a leading dot is a name).
pub fn extension_of(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// Sort column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SortBy {
    #[default]
    Name,
    Modified,
    Size,
    /// By extension, then name.
    Kind,
}

/// Sort order; `folders_first` keeps folders above files in both directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SortSpec {
    pub by: SortBy,
    pub descending: bool,
    pub folders_first: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        Self { by: SortBy::Name, descending: false, folders_first: true }
    }
}

/// Explorer's natural string order (`"file2" < "file10"`, case-insensitive).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    logical_cmp(&wide_z(a), &wide_z(b))
}

fn logical_cmp(a: &[u16], b: &[u16]) -> Ordering {
    debug_assert!(a.last() == Some(&0) && b.last() == Some(&0));
    // SAFETY: both slices are NUL-terminated UTF-16 that outlive the call.
    unsafe { StrCmpLogicalW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr())) }.cmp(&0)
}

/// Total order of two entries under `spec` (ties on the column fall back to the natural name).
pub fn compare(a: &Entry, b: &Entry, spec: SortSpec) -> Ordering {
    if spec.folders_first && a.is_dir != b.is_dir {
        return if a.is_dir { Ordering::Less } else { Ordering::Greater };
    }
    let by_name = || logical_cmp(&a.name_w, &b.name_w);
    let ord = match spec.by {
        SortBy::Name => by_name(),
        SortBy::Modified => a.mtime_100ns.cmp(&b.mtime_100ns).then_with(by_name),
        SortBy::Size => a.size_bytes.cmp(&b.size_bytes).then_with(by_name),
        SortBy::Kind => logical_cmp(&a.ext_w, &b.ext_w).then_with(by_name),
    };
    if spec.descending {
        ord.reverse()
    } else {
        ord
    }
}

/// Stable in-place sort of `rows` under `spec`.
pub fn sort_entries(rows: &mut [Entry], spec: SortSpec) {
    rows.sort_by(|a, b| compare(a, b, spec));
}

/// Extra row predicate (runs on the worker thread).
pub type Predicate = Arc<dyn Fn(&Entry) -> bool + Send + Sync>;

/// Which rows a listing yields.
#[derive(Clone)]
pub struct Filter {
    /// Lower-case extensions without the dot; empty = every file. Never applies to folders.
    pub extensions: Vec<String>,
    pub include_dirs: bool,
    /// Include hidden and system entries.
    pub include_hidden: bool,
    pub predicate: Option<Predicate>,
}

impl Default for Filter {
    fn default() -> Self {
        Self { extensions: Vec::new(), include_dirs: true, include_hidden: false, predicate: None }
    }
}

impl std::fmt::Debug for Filter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Filter")
            .field("extensions", &self.extensions)
            .field("include_dirs", &self.include_dirs)
            .field("include_hidden", &self.include_hidden)
            .field("predicate", &self.predicate.is_some())
            .finish()
    }
}

impl Filter {
    /// Files only, limited to `exts` (case-insensitive, with or without a leading dot).
    pub fn files_with_extensions<S: AsRef<str>>(exts: &[S]) -> Self {
        Self {
            extensions: exts.iter().map(|e| e.as_ref().trim_start_matches('.').to_lowercase()).collect(),
            include_dirs: false,
            ..Self::default()
        }
    }

    pub fn accepts(&self, e: &Entry) -> bool {
        if !self.include_hidden && (e.is_hidden || e.is_system) {
            return false;
        }
        if e.is_dir {
            if !self.include_dirs {
                return false;
            }
        } else if !self.extensions.is_empty() && !self.extensions.contains(&e.extension) {
            return false;
        }
        self.predicate.as_ref().is_none_or(|p| p(e))
    }
}

/// What the worker streams.
#[derive(Debug, Clone, PartialEq)]
pub enum ListingEvent {
    /// Up to [`BATCH_ROWS`] rows in enumeration order.
    Batch { gen: u64, rows: Vec<Entry> },
    /// The listing finished (`total` rows sent); `error` is set when the folder couldn't be read.
    Done { gen: u64, total: usize, cancelled: bool, error: Option<String> },
}

impl ListingEvent {
    pub fn gen(&self) -> u64 {
        match self {
            Self::Batch { gen, .. } | Self::Done { gen, .. } => *gen,
        }
    }
}

/// Window to wake after every event: `(raw HWND, msg, wparam)`; `lparam` is always 0.
pub type NotifyTarget = (isize, u32, u64);

/// A listing request.
#[derive(Debug, Clone, Default)]
pub struct ListRequest {
    pub dir: PathBuf,
    pub gen: u64,
    pub filter: Filter,
    pub notify: Option<NotifyTarget>,
}

/// A running listing. Dropping it cancels the worker (which then exits on its own).
pub struct Listing {
    pub gen: u64,
    pub rx: Receiver<ListingEvent>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Listing {
    /// Shared cancel token (e.g. for a folder watcher that restarts the listing).
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, AtomicOrdering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(AtomicOrdering::Acquire)
    }

    /// Blocks until the worker exits (tests and synchronous callers).
    pub fn join(mut self) {
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Starts listing `req.dir` on a background thread.
pub fn start(req: ListRequest) -> Listing {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let gen = req.gen;
    let token = cancel.clone();
    let worker = std::thread::Builder::new()
        .name("aether-listing".into())
        .spawn(move || run_listing(req, &token, &tx))
        .ok();
    if worker.is_none() {
        // No thread: report the failure through the channel like any other listing error.
        let (tx2, rx2) = mpsc::channel();
        let _ = tx2.send(ListingEvent::Done { gen, total: 0, cancelled: false, error: Some("Couldn't start the listing".into()) });
        return Listing { gen, rx: rx2, cancel, worker: None };
    }
    Listing { gen, rx, cancel, worker }
}

/// Lists `dir` synchronously on the calling thread (unsorted, enumeration order).
pub fn list_dir(dir: &Path, filter: &Filter) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    let cancel = AtomicBool::new(false);
    enumerate(dir, &cancel, |e| {
        if filter.accepts(&e) {
            out.push(e);
        }
        true
    })?;
    Ok(out)
}

fn notify(target: Option<NotifyTarget>) {
    if let Some((hwnd, msg, wp)) = target {
        // SAFETY: posting to a caller-supplied window; a stale handle only fails.
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(wp as usize), LPARAM(0));
        }
    }
}

fn run_listing(req: ListRequest, cancel: &AtomicBool, tx: &Sender<ListingEvent>) {
    let ListRequest { dir, gen, filter, notify: target } = req;
    let mut batch = Vec::with_capacity(BATCH_ROWS);
    let mut total = 0usize;
    let mut disconnected = false;
    let result = enumerate(&dir, cancel, |e| {
        if !filter.accepts(&e) {
            return true;
        }
        batch.push(e);
        if batch.len() == BATCH_ROWS {
            total += BATCH_ROWS;
            let rows = std::mem::replace(&mut batch, Vec::with_capacity(BATCH_ROWS));
            if tx.send(ListingEvent::Batch { gen, rows }).is_err() {
                disconnected = true;
                return false;
            }
            notify(target);
        }
        true
    });
    if disconnected {
        return;
    }
    let cancelled = cancel.load(AtomicOrdering::Acquire);
    if !batch.is_empty() && !cancelled {
        total += batch.len();
        let _ = tx.send(ListingEvent::Batch { gen, rows: batch });
    }
    let _ = tx.send(ListingEvent::Done { gen, total, cancelled, error: result.err() });
    notify(target);
}

/// `dir\*` as a wide string, `\\?\`-prefixed when long enough to need it.
fn search_pattern(dir: &Path) -> Vec<u16> {
    let mut s: OsString = dir.as_os_str().to_owned();
    let raw = s.to_string_lossy();
    if raw.len() > 240 && dir.is_absolute() && !raw.starts_with(r"\\?\") && !raw.starts_with(r"\\") {
        let mut p = OsString::from(r"\\?\");
        p.push(&s);
        s = p;
    }
    let mut w: Vec<u16> = s.encode_wide().collect();
    if w.last().is_some_and(|&c| c != u16::from(b'\\') && c != u16::from(b'/')) {
        w.push(u16::from(b'\\'));
    }
    w.extend([u16::from(b'*'), 0]);
    w
}

/// Calls `f` for every entry until it returns `false` or `cancel` is set.
fn enumerate(dir: &Path, cancel: &AtomicBool, mut f: impl FnMut(Entry) -> bool) -> Result<(), String> {
    let pattern = search_pattern(dir);
    let mut fd = WIN32_FIND_DATAW::default();
    // SAFETY: NUL-terminated pattern and a valid out-struct; the handle is closed below.
    let handle = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            (&raw mut fd).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    let handle = match handle {
        Ok(h) => h,
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
        Err(e) => return Err(format!("Couldn't open {}: {}", dir.display(), e.message())),
    };
    let result = loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            break Ok(());
        }
        if let Some(e) = Entry::from_find(dir, &fd) {
            if !f(e) {
                break Ok(());
            }
        }
        // SAFETY: valid find handle and out-struct.
        if unsafe { FindNextFileW(handle, &mut fd) }.is_err() {
            // SAFETY: plain thread-local error read right after the failing call.
            let err = unsafe { GetLastError() };
            break if err == ERROR_NO_MORE_FILES {
                Ok(())
            } else {
                Err(format!("Listing {} stopped: {}", dir.display(), windows::core::Error::from(err.to_hresult()).message()))
            };
        }
    };
    // SAFETY: closes the handle opened above exactly once.
    unsafe {
        let _ = FindClose(handle);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, AtomicOrdering::Relaxed);
            let p = std::env::temp_dir().join(format!("aether-listing-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn touch(&self, name: &str, bytes: usize) {
            std::fs::write(self.0.join(name), vec![b'x'; bytes]).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn e(name: &str, is_dir: bool, size: u64, mtime: u64) -> Entry {
        Entry::new(Path::new(r"C:\x"), name, is_dir, size, mtime)
    }

    fn names(rows: &[Entry]) -> Vec<&str> {
        rows.iter().map(|r| r.name.as_str()).collect()
    }

    fn collect(l: &Listing) -> (Vec<usize>, Vec<Entry>, ListingEvent) {
        let mut sizes = Vec::new();
        let mut rows = Vec::new();
        loop {
            match l.rx.recv_timeout(Duration::from_secs(30)).expect("listing event") {
                ListingEvent::Batch { gen, rows: r } => {
                    assert_eq!(gen, l.gen);
                    sizes.push(r.len());
                    rows.extend(r);
                }
                done @ ListingEvent::Done { .. } => return (sizes, rows, done),
            }
        }
    }

    #[test]
    fn natural_sort_matches_explorer() {
        assert_eq!(natural_cmp("file2.txt", "file10.txt"), Ordering::Less);
        assert_eq!(natural_cmp("File10.txt", "file2.txt"), Ordering::Greater);
        assert_eq!(natural_cmp("a.txt", "A.TXT"), Ordering::Equal);
        let mut rows = vec![e("file10.txt", false, 1, 1), e("file2.txt", false, 1, 1), e("file1.txt", false, 1, 1)];
        sort_entries(&mut rows, SortSpec { folders_first: false, ..SortSpec::default() });
        assert_eq!(names(&rows), ["file1.txt", "file2.txt", "file10.txt"]);
    }

    #[test]
    fn folders_first_holds_in_both_directions() {
        let base = vec![e("b.txt", false, 30, 3), e("zdir", true, 0, 1), e("a.png", false, 10, 2), e("adir", true, 0, 9)];
        let mut rows = base.clone();
        sort_entries(&mut rows, SortSpec::default());
        assert_eq!(names(&rows), ["adir", "zdir", "a.png", "b.txt"]);
        sort_entries(&mut rows, SortSpec { descending: true, ..SortSpec::default() });
        assert_eq!(names(&rows), ["zdir", "adir", "b.txt", "a.png"]);
        sort_entries(&mut rows, SortSpec { folders_first: false, ..SortSpec::default() });
        assert_eq!(names(&rows), ["a.png", "adir", "b.txt", "zdir"]);
        sort_entries(&mut rows, SortSpec { by: SortBy::Size, ..SortSpec::default() });
        assert_eq!(names(&rows), ["adir", "zdir", "a.png", "b.txt"]);
        sort_entries(&mut rows, SortSpec { by: SortBy::Modified, descending: true, folders_first: false });
        assert_eq!(names(&rows), ["adir", "b.txt", "a.png", "zdir"]);
        sort_entries(&mut rows, SortSpec { by: SortBy::Kind, ..SortSpec::default() });
        assert_eq!(names(&rows), ["adir", "zdir", "a.png", "b.txt"]);
    }

    #[test]
    fn extension_filter_and_metadata() {
        assert_eq!(extension_of("Photo.JPG"), "jpg");
        assert_eq!(extension_of(".gitignore"), "");
        assert_eq!(extension_of("noext"), "");
        let t = TempDir::new("filter");
        t.touch("a.JPG", 3);
        t.touch("b.png", 1);
        t.touch("c.txt", 1);
        std::fs::create_dir(t.0.join("sub.jpg")).unwrap();
        let f = Filter::files_with_extensions(&[".jpg", "PNG"]);
        let mut rows = list_dir(&t.0, &f).unwrap();
        sort_entries(&mut rows, SortSpec::default());
        assert_eq!(names(&rows), ["a.JPG", "b.png"]);
        assert_eq!(rows[0].size_bytes, 3);
        assert!(rows[0].mtime_100ns > 116_444_736_000_000_000, "FILETIME after 1970");
        assert_eq!(rows[0].path, t.0.join("a.JPG"));
        let all = list_dir(&t.0, &Filter::default()).unwrap();
        assert_eq!(all.len(), 4);
        assert!(all.iter().any(|r| r.is_dir && r.name == "sub.jpg" && r.extension.is_empty()));
        let pred = Filter { predicate: Some(Arc::new(|e: &Entry| e.size_bytes > 1)), ..Filter::default() };
        assert_eq!(names(&list_dir(&t.0, &pred).unwrap()), ["a.JPG"]);
        assert!(list_dir(&t.0.join("missing"), &Filter::default()).is_err());
    }

    #[test]
    fn cancellation_stops_the_worker() {
        let t = TempDir::new("cancel");
        for i in 0..3000 {
            t.touch(&format!("f{i}.bin"), 0);
        }
        // The predicate holds the worker on its first row until the cancel is in place.
        let go = Arc::new(AtomicBool::new(false));
        let gate = go.clone();
        let filter = Filter {
            predicate: Some(Arc::new(move |_: &Entry| {
                while !gate.load(AtomicOrdering::Acquire) {
                    std::thread::yield_now();
                }
                true
            })),
            ..Filter::default()
        };
        let l = start(ListRequest { dir: t.0.clone(), gen: 7, filter, notify: None });
        l.cancel();
        go.store(true, AtomicOrdering::Release);
        let (_, rows, done) = collect(&l);
        assert!(matches!(done, ListingEvent::Done { gen: 7, cancelled: true, error: None, .. }), "{done:?}");
        assert!(rows.is_empty(), "a cancelled listing sends no partial batch");
        l.join();
        // Dropping the receiver side ends a running worker too.
        let l = start(ListRequest { dir: t.0.clone(), gen: 8, ..ListRequest::default() });
        let token = l.cancel_token();
        drop(l);
        assert!(token.load(AtomicOrdering::Acquire));
    }

    #[test]
    fn streams_10k_entries_in_512_row_batches() {
        let t = TempDir::new("10k");
        for i in 0..10_000 {
            t.touch(&format!("file{i}.dat"), 0);
        }
        let started = Instant::now();
        let l = start(ListRequest { dir: t.0.clone(), gen: 42, ..ListRequest::default() });
        let first = l.rx.recv_timeout(Duration::from_secs(30)).expect("first batch");
        let first_at = started.elapsed();
        let mut sizes = vec![match &first {
            ListingEvent::Batch { rows, .. } => rows.len(),
            other => panic!("{other:?}"),
        }];
        let (more, _, done) = collect(&l);
        let total_at = started.elapsed();
        sizes.extend(more);
        assert_eq!(done, ListingEvent::Done { gen: 42, total: 10_000, cancelled: false, error: None });
        assert_eq!(sizes.iter().sum::<usize>(), 10_000);
        assert_eq!(sizes.len(), 10_000usize.div_ceil(BATCH_ROWS));
        assert!(sizes[..sizes.len() - 1].iter().all(|&n| n == BATCH_ROWS), "{sizes:?}");
        assert_eq!(*sizes.last().unwrap(), 10_000 % BATCH_ROWS);
        eprintln!("10k listing: first batch {first_at:?}, done {total_at:?}");
        // Generous bound for debug builds on loaded CI; the release gate (M2-W2) is 100/500 ms.
        assert!(total_at < Duration::from_secs(10), "10k listing took {total_at:?}");
        l.join();
        let mut sorted = list_dir(&t.0, &Filter::default()).unwrap();
        sort_entries(&mut sorted, SortSpec::default());
        assert_eq!(sorted[1].name, "file1.dat");
        assert_eq!(sorted[2].name, "file2.dat");
        assert_eq!(sorted[9_999].name, "file9999.dat");
    }
}
