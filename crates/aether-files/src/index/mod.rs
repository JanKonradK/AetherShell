//! Native whole-PC file index behind Spotlight (local only: nothing leaves the PC).
//!
//! - **Coverage**: every file and folder on every fixed drive (plus removable / USB drives present at
//!   crawl time, `file_index.removable_drives`), any depth, any extension, hidden files, AppData,
//!   dot-folders, Unicode names, long paths. Junctions / symlinks are indexed but never followed.
//!   Only a tiny, overridable system-noise list is skipped ([`rules`]).
//! - **Base**: one memory-mapped `file-index.v3.<ms>.bin` ([`base`]); queries read OS file-backed
//!   pages, so private RAM stays small even with millions of entries.
//! - **Freshness**: one watcher thread blocks in the kernel on overlapped `ReadDirectoryChangesW`
//!   for every watched drive root ([`watch`]); creates / renames / deletes land in an in-memory
//!   overlay within ~1 s ([`live`]). Buffer overflows and changes made while AetherShell was not
//!   running are recovered by a background catch-up that stats every indexed folder and re-lists
//!   only those whose timestamp moved. A merge-compaction folds a large overlay back into a new
//!   base without re-crawling; a full crawl runs on first start and weekly.
//! - **Priority**: crawl / catch-up / compaction run on one transient
//!   `THREAD_MODE_BACKGROUND_BEGIN` thread (low CPU + I/O priority); nothing runs on the UI thread.

mod base;
mod fs;
mod live;
mod query;
mod rules;
mod watch;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use aether_types::{Config, EverythingResult};
use parking_lot::{Mutex, RwLock};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, WaitForSingleObject, THREAD_MODE_BACKGROUND_BEGIN,
    THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::System::IO::DeviceIoControl;

pub use base::IndexBuilder;
pub use fs::unix_to_filetime;

use base::{Base, FLAG_DIR, FLAG_HIDDEN, FLAG_LINK, FLAG_USER};
use fs::{fold, fold_path, join, list_dir, path_strictly_under, path_under, stat, unix_now};
use live::{Entry, Live, Op, Touch};
use rules::Rules;

/// A full re-crawl refreshes sizes / times of files edited in place (folder listings don't change).
const RECRAWL_AFTER_SECS: u64 = 7 * 86_400;
/// Merge the overlay into a new base past this many entries / tombstones (bounds overlay RAM to
/// ~20 MB and its per-query scan to < 1 ms). Short-lived churn never accumulates: a file created
/// and deleted between two bases leaves no trace. Restarts need no compaction: catch-up re-finds
/// the delta from folder times.
const COMPACT_OVERLAY: usize = 64_000;
const COMPACT_DEAD: usize = 250_000;
/// Threads of the start-up catch-up stat walk (background priority); overflow catch-ups use 2.
const CATCHUP_THREADS: usize = 4;
/// After a watcher overflow, recently changed folders are re-listed at once; a full stat walk
/// follows at most this often (build bursts can overflow every few seconds).
const FULL_CATCHUP_EVERY: Duration = Duration::from_secs(600);
/// Recently touched folders remembered for overflow recovery.
const HOT_DIRS: usize = 4_096;
/// Ops applied per write-lock hold (keeps queries responsive during big catch-ups).
const APPLY_CHUNK: usize = 2_048;

/// Current lifecycle phase of the native file indexer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum IndexPhase {
    Cold = 0,
    PriorityReady = 1,
    Indexing = 2,
    Ready = 3,
}

impl IndexPhase {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PriorityReady,
            2 => Self::Indexing,
            3 => Self::Ready,
            _ => Self::Cold,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cold => "Starting",
            Self::PriorityReady => "Indexing drives",
            Self::Indexing => "Catching up",
            Self::Ready => "Ready",
        }
    }
}

/// Read-only status snapshot for Settings UI and Spotlight diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIndexStatus {
    pub phase: IndexPhase,
    pub entry_count: usize,
    pub updated_epoch: u64,
}

/// One ranked hit returned by [`FileIndex::search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHit {
    pub name: String,
    pub dir: String,
    pub full_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_epoch: u64,
    pub score: i32,
}

impl From<FileHit> for EverythingResult {
    fn from(h: FileHit) -> Self {
        Self { name: h.name, path: h.dir, full_path: h.full_path, is_dir: h.is_dir, size_bytes: h.size_bytes }
    }
}

/// Indexer configuration (`[file_index]` in `config.v3.toml`, plus test overrides).
#[derive(Debug, Clone)]
pub struct IndexOptions {
    /// Favorite folders: rank as user files; crawled as extra roots when outside every drive.
    pub favorites: Vec<String>,
    /// Extra skips: absolute folders, or bare folder names matched at any depth.
    pub exclude: Vec<String>,
    /// Skip the built-in system-noise list.
    pub skip_system_noise: bool,
    /// Crawl removable / USB drives present at crawl time (never watched, so they stay ejectable).
    pub removable_drives: bool,
    /// Replaces drive discovery: these roots are crawled and watched (tests, tools).
    pub roots: Option<Vec<PathBuf>>,
    /// Where `file-index.v3.*.bin` lives (`None` = `%LOCALAPPDATA%\AetherShell`).
    pub cache_dir: Option<PathBuf>,
    /// Delay before the first crawl / catch-up (keeps shell start-up I/O quiet).
    pub start_delay: Duration,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            favorites: Vec::new(),
            exclude: Vec::new(),
            skip_system_noise: true,
            removable_drives: true,
            roots: None,
            cache_dir: None,
            start_delay: Duration::from_secs(4),
        }
    }
}

impl IndexOptions {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            favorites: cfg.favorite_folders.iter().map(|f| f.path.clone()).collect(),
            exclude: cfg.file_index.exclude.clone(),
            skip_system_noise: cfg.file_index.skip_system_noise,
            removable_drives: cfg.file_index.removable_drives,
            ..Self::default()
        }
    }
}

// ---------- Searchable view ----------

/// Live searchable view (base + overlay). Cheap to clone; always reflects the latest state.
#[derive(Clone, Default)]
pub struct FileIndex {
    live: Arc<RwLock<Live>>,
    /// Drop hits on drive letters that are currently absent (unplugged USB drives).
    drive_filter: bool,
}

impl FileIndex {
    fn from_base(base: Base) -> Self {
        Self { live: Arc::new(RwLock::new(Live::with_base(Arc::new(base)))), drive_filter: false }
    }

    pub fn len(&self) -> usize {
        self.live.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.live.read().is_empty()
    }

    /// `dir` lies inside an indexed root.
    pub fn covers_dir(&self, dir: &Path) -> bool {
        let key = fold_path(&dir.to_string_lossy());
        self.live.read().base_roots().iter().any(|r| path_under(&key, r))
    }

    /// Ranked search: multi-term AND, quoted phrases, `ext:pdf;docx`, `*.pdf`, `.pdf`, `*` / `?`
    /// wildcards, path fragments (`docs\rep`, `C:\Users\me\Documents\`), optional `scope_dir`.
    pub fn search(&self, raw_query: &str, scope_dir: Option<&Path>, limit: usize) -> Vec<FileHit> {
        let scope = scope_dir.map(|p| fold_path(&p.to_string_lossy()));
        // SAFETY: trivial Win32 call without arguments.
        let drives = if self.drive_filter { unsafe { GetLogicalDrives() } } else { u32::MAX };
        query::search(&self.live.read(), raw_query, scope.as_deref(), limit, unix_now(), drives)
    }

    /// Writes the current base (without overlay) as a memory-mappable `v3` file.
    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        let base = self.live.read().base.clone();
        base.save(path)
    }

    /// Memory-maps a `v3` file read-only.
    pub fn load_from_path(path: &Path) -> Option<Self> {
        Base::load(path).map(Self::from_base)
    }
}

impl IndexBuilder {
    /// Finishes into a searchable, in-memory [`FileIndex`].
    pub fn finish(self) -> FileIndex {
        FileIndex::from_base(self.finish_base(None))
    }
}

/// Crawls `root` (and everything below it, breadth first) into `builder`.
pub fn crawl_root_into(root: &Path, builder: &mut IndexBuilder, stop: &AtomicBool, max_entries: usize) {
    if root.is_dir() {
        builder.add_root(root);
        builder.crawl(stop, max_entries);
    }
}

// ---------- Drives ----------

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

/// Fixed drive is on a detachable bus (USB / SD / MMC / 1394): crawl it, but never hold a watch
/// handle on it (that would block "Safely remove").
fn on_detachable_bus(letter: char) -> bool {
    let dev = HSTRING::from(format!(r"\\.\{letter}:"));
    // SAFETY: zero-access device open (no admin needed) for one property query; handle closed below.
    unsafe {
        let Ok(h) = CreateFileW(PCWSTR(dev.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, Default::default(), None)
        else {
            return false;
        };
        if h == INVALID_HANDLE_VALUE {
            return false;
        }
        const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
        let query = [0u32; 3]; // StorageDeviceProperty, PropertyStandardQuery
        let mut out = [0u8; 512];
        let mut got = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(query.as_ptr().cast()),
            12,
            Some(out.as_mut_ptr().cast()),
            out.len() as u32,
            Some(&mut got),
            None,
        )
        .is_ok();
        let _ = CloseHandle(h);
        // STORAGE_DEVICE_DESCRIPTOR.BusType at byte 28: Usb 7, 1394 4, Sd 12, Mmc 13.
        ok && got >= 32 && matches!(u32::from_le_bytes([out[28], out[29], out[30], out[31]]), 4 | 7 | 12 | 13)
    }
}

fn volume_ready(root: &str) -> bool {
    let w = HSTRING::from(root);
    // SAFETY: NUL-terminated root path; no out-buffers requested.
    unsafe { GetVolumeInformationW(PCWSTR(w.as_ptr()), None, None, None, None, None) }.is_ok()
}

/// `(watched, crawl_only)` drive roots (`C:\`).
fn drive_roots(removable: bool) -> (Vec<String>, Vec<String>) {
    let (mut watched, mut crawl_only) = (Vec::new(), Vec::new());
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i) as char;
        let root = format!("{letter}:\\");
        let w = HSTRING::from(&root);
        // SAFETY: NUL-terminated root path.
        let kind = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        if (kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE) || !volume_ready(&root) {
            continue;
        }
        if kind == DRIVE_FIXED && !on_detachable_bus(letter) {
            watched.push(root);
        } else if removable {
            crawl_only.push(root);
        }
    }
    (watched, crawl_only)
}

/// Fixed (internal, watched) drive roots.
pub fn fixed_drives() -> Vec<PathBuf> {
    drive_roots(false).0.into_iter().map(PathBuf::from).collect()
}

/// Desktop, Documents, Downloads, Pictures, Videos, Music, OneDrive and favorites that exist.
pub fn user_priority_roots(extra_favorites: &[String]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_dir() && !roots.iter().any(|e| fold_path(&e.to_string_lossy()) == fold_path(&p.to_string_lossy())) {
            roots.push(p);
        }
    };
    for p in [dirs::desktop_dir(), dirs::download_dir(), dirs::document_dir(), dirs::picture_dir(), dirs::video_dir(), dirs::audio_dir()]
        .into_iter()
        .flatten()
    {
        push(p);
    }
    for var in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Some(p) = std::env::var_os(var) {
            push(PathBuf::from(p));
        }
    }
    for f in extra_favorites.iter().map(|f| f.trim()).filter(|f| !f.is_empty()) {
        push(PathBuf::from(f));
    }
    roots
}

pub fn default_cache_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("AetherShell"))
}

/// Path of the newest `v3` base file (kept for diagnostics / older callers).
pub fn default_cache_path() -> Option<PathBuf> {
    newest_cache(&default_cache_dir()?)
}

fn newest_cache(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(u64, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(stamp) = name.strip_prefix("file-index.v3.").and_then(|r| r.strip_suffix(".bin")) else { continue };
        let Ok(stamp) = stamp.parse::<u64>() else { continue };
        if best.as_ref().is_none_or(|(s, _)| stamp > *s) {
            best = Some((stamp, e.path()));
        }
    }
    best.map(|(_, p)| p)
}

/// Removes every index file in `dir` except `keep` (older v1/v2 caches, superseded v3 bases, temps).
fn prune_caches(dir: &Path, keep: Option<&Path>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("file-index.v") && keep.is_none_or(|k| e.path() != k) {
            // A still-mapped old base is deleted once its last view closes (FILE_SHARE_DELETE).
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ---------- Handle & service ----------

const T_CATCHUP: u8 = 1;
const T_COMPACT: u8 = 2;
const T_REBUILD: u8 = 4;
const T_HOT: u8 = 8;

struct Inner {
    index: FileIndex,
    phase: AtomicU8,
    stop: AtomicBool,
    stop_event: AtomicIsize,
    pending: AtomicU8,
    busy: AtomicBool,
    readonly: bool,
    service: bool,
    opts: IndexOptions,
    rules: Rules,
    user: Vec<String>,
    cache_dir: Option<PathBuf>,
    /// Loaded cache file + when we last looked for a newer one.
    loaded: Mutex<(Option<PathBuf>, Option<Instant>)>,
    /// Parent folders of recently touched paths (overflow recovery), newest last.
    hot_dirs: Mutex<(std::collections::VecDeque<String>, std::collections::HashSet<String>)>,
    /// Last full catch-up, and whether an overflow is waiting for the next allowed one.
    full_catchup: Mutex<(Option<Instant>, bool)>,
}

impl Inner {
    fn new(opts: IndexOptions, readonly: bool, service: bool) -> Self {
        let rules = Rules::new(opts.skip_system_noise, &opts.exclude);
        let user = user_priority_roots(&opts.favorites).iter().map(|p| fold_path(&p.to_string_lossy())).collect();
        let cache_dir = opts.cache_dir.clone().or_else(default_cache_dir);
        // SAFETY: unnamed manual-reset event, owned by this handle until process exit.
        let ev = unsafe { CreateEventW(None, true, false, None) }.map_or(0, |h| h.0 as isize);
        Self {
            index: FileIndex { live: Arc::default(), drive_filter: opts.roots.is_none() },
            phase: AtomicU8::new(IndexPhase::Cold as u8),
            stop: AtomicBool::new(false),
            stop_event: AtomicIsize::new(ev),
            pending: AtomicU8::new(0),
            busy: AtomicBool::new(false),
            readonly,
            service,
            opts,
            rules,
            user,
            cache_dir,
            loaded: Mutex::new((None, None)),
            hot_dirs: Mutex::new(Default::default()),
            full_catchup: Mutex::new((None, false)),
        }
    }

    fn remember_hot(&self, paths: &[String]) {
        let mut g = self.hot_dirs.lock();
        let (order, set) = &mut *g;
        for p in paths {
            let Some(i) = p.rfind('\\') else { continue };
            let dir = &p[..i];
            if set.contains(dir) {
                continue;
            }
            set.insert(dir.to_owned());
            order.push_back(dir.to_owned());
            if order.len() > HOT_DIRS {
                if let Some(old) = order.pop_front() {
                    set.remove(&old);
                }
            }
        }
    }

    /// Re-lists recently active folders (most overflowed events land there).
    fn catch_up_hot(&self) {
        let dirs: Vec<String> = self.hot_dirs.lock().0.iter().rev().cloned().collect();
        for d in dirs {
            if self.stopped() {
                return;
            }
            let id = self.index.live.read().base.lookup(&fold_path(&d));
            self.diff_dir(&d, id);
        }
    }

    /// Overflow: hot folders now, a full stat walk when allowed (else flagged for later).
    fn on_overflow(self: &Arc<Self>) {
        let full = {
            let mut g = self.full_catchup.lock();
            let allowed = g.0.is_none_or(|t| t.elapsed() >= FULL_CATCHUP_EVERY);
            g.1 = !allowed;
            allowed
        };
        schedule(self, if full { T_HOT | T_CATCHUP } else { T_HOT });
    }

    fn due_full_catchup(self: &Arc<Self>) {
        let due = {
            let g = self.full_catchup.lock();
            g.1 && g.0.is_none_or(|t| t.elapsed() >= FULL_CATCHUP_EVERY)
        };
        if due {
            self.full_catchup.lock().1 = false;
            schedule(self, T_CATCHUP);
        }
    }

    fn stop_handle(&self) -> HANDLE {
        HANDLE(self.stop_event.load(Ordering::Acquire) as *mut _)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn set_phase(&self, p: IndexPhase) {
        self.phase.store(p as u8, Ordering::Release);
    }

    fn phase(&self) -> IndexPhase {
        IndexPhase::from_u8(self.phase.load(Ordering::Acquire))
    }

    /// Maps the newest base file if it is not mapped yet (readonly handles also pick up newer ones).
    fn ensure_loaded(&self) {
        let Some(dir) = self.cache_dir.as_deref() else { return };
        let mut g = self.loaded.lock();
        let recheck = self.readonly && g.1.is_none_or(|t| t.elapsed() > Duration::from_secs(5));
        if g.0.is_some() && !recheck {
            return;
        }
        if self.service && g.1.is_some() {
            return; // the service owns base swaps after the first load attempt
        }
        g.1 = Some(Instant::now());
        let Some(newest) = newest_cache(dir) else { return };
        if g.0.as_deref() == Some(newest.as_path()) {
            return;
        }
        if let Some(base) = Base::load(&newest) {
            g.0 = Some(newest);
            drop(g);
            self.publish(Arc::new(base), u64::MAX);
            if self.phase() == IndexPhase::Cold {
                self.set_phase(IndexPhase::Ready);
            }
        }
    }

    fn publish(&self, base: Arc<Base>, cutoff: u64) {
        self.index.live.write().rebase(base, cutoff);
    }

    /// Persists `base`, maps it back and swaps it in (falls back to the owned copy on I/O errors).
    fn persist_and_publish(&self, base: Base, cutoff: u64) {
        if let Some(dir) = self.cache_dir.as_deref() {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let path = dir.join(format!("file-index.v3.{stamp}.bin"));
            if base.save(&path).is_ok() {
                if let Some(mapped) = Base::load(&path) {
                    drop(base);
                    self.publish(Arc::new(mapped), cutoff);
                    *self.loaded.lock() = (Some(path.clone()), Some(Instant::now()));
                    prune_caches(dir, Some(&path));
                    return;
                }
            }
            let _ = std::fs::remove_file(&path);
        }
        self.publish(Arc::new(base), cutoff);
    }

    /// Plans mutations for touched paths (stat + subtree crawl, outside the lock), then applies them.
    fn apply_paths(&self, paths: Vec<String>) {
        // One spelling per path, or a removal would miss the entry stored under its long name.
        let mut paths: Vec<String> = paths.iter().map(|p| fs::long_name(p)).collect();
        paths.sort_by_key(String::len);
        let mut crawled: Vec<String> = Vec::new();
        let mut ops: Vec<Op> = Vec::new();
        for raw in paths {
            if self.stopped() {
                return;
            }
            let key = fold_path(&raw);
            if crawled.iter().any(|c| path_strictly_under(&key, c)) {
                continue;
            }
            match stat(&raw) {
                Some(st) => {
                    if self.rules.excluded(&key, st.is_dir()) {
                        continue;
                    }
                    let mut flags = self.index.live.read().parent_flags(&key);
                    if self.user.iter().any(|u| path_under(&key, u)) {
                        flags |= FLAG_USER;
                    }
                    if st.hidden() {
                        flags |= FLAG_HIDDEN;
                    }
                    if st.is_dir() {
                        flags |= FLAG_DIR;
                        if st.is_link() {
                            flags |= FLAG_LINK;
                        }
                    }
                    let crawl = st.is_dir() && !st.is_link();
                    if crawl {
                        // The crawl lists all there is now: forget what the folder held before.
                        ops.push(Op::Remove(raw.clone()));
                    }
                    ops.push(Op::Upsert(Entry::new(raw.clone(), flags, if st.is_dir() { 0 } else { st.size }, st.time)));
                    if crawl {
                        self.crawl_ops(&raw, flags, &mut ops);
                        crawled.push(key);
                    }
                }
                None => {
                    if !self.rules.excluded(&key, true) {
                        ops.push(Op::Remove(raw));
                    }
                }
            }
            if ops.len() >= APPLY_CHUNK {
                self.index.live.write().apply(std::mem::take(&mut ops));
            }
        }
        if !ops.is_empty() {
            self.index.live.write().apply(ops);
        }
    }

    /// Breadth-first crawl of a new / moved-in folder into overlay upserts.
    fn crawl_ops(&self, dir: &str, flags: u8, ops: &mut Vec<Op>) {
        let mut queue = std::collections::VecDeque::from([(dir.to_owned(), flags)]);
        while let Some((d, pf)) = queue.pop_front() {
            if self.stopped() {
                return;
            }
            let key = fold_path(&d);
            list_dir(&d, |name, st| {
                let nk = fold(name);
                if (st.is_dir() && st.is_link() && st.hidden_and_system()) || self.rules.skip(&key, &nk, st.is_dir()) {
                    return;
                }
                let mut f = pf & (FLAG_USER | FLAG_HIDDEN);
                if st.hidden() {
                    f |= FLAG_HIDDEN;
                }
                let full = join(&d, name);
                if st.is_dir() {
                    f |= FLAG_DIR;
                    if st.is_link() {
                        f |= FLAG_LINK;
                    } else {
                        queue.push_back((full.clone(), f));
                    }
                }
                ops.push(Op::Upsert(Entry::new(full, f, if st.is_dir() { 0 } else { st.size }, st.time)));
            });
            if ops.len() >= APPLY_CHUNK {
                self.index.live.write().apply(std::mem::take(ops));
            }
        }
    }

    /// Re-lists one folder and feeds the differences against the live view through `apply_paths`.
    fn diff_dir(&self, full: &str, base_id: Option<u32>) {
        let key = fold_path(full);
        let mut on_disk: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let listed = list_dir(full, |name, st| {
            let nk = fold(name).into_owned();
            if !(st.is_dir() && st.is_link() && st.hidden_and_system()) && !self.rules.skip(&key, &nk, st.is_dir()) {
                on_disk.insert(nk, name.to_owned());
            }
        });
        if !listed {
            if stat(full).is_none() {
                self.apply_paths(vec![full.to_owned()]);
            }
            return; // access denied / not ready: never treat as "everything deleted"
        }
        let mut indexed: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let l = self.index.live.read();
            if let Some(id) = base_id.filter(|&id| l.alive(id)) {
                for c in l.base.children(id) {
                    if l.is_killed(c as u32) {
                        continue;
                    }
                    let nk = fold(l.base.name(c)).into_owned();
                    if !l.overlay.contains_key(&format!("{key}\\{nk}")) {
                        indexed.insert(nk);
                    }
                }
            }
            for (k, present) in l.overlay_children(&key) {
                if present {
                    indexed.insert(k[key.len() + 1..].to_owned());
                }
            }
        }
        let mut touched: Vec<String> =
            on_disk.iter().filter(|(k, _)| !indexed.contains(*k)).map(|(_, n)| join(full, n)).collect();
        touched.extend(indexed.iter().filter(|k| !on_disk.contains_key(*k)).map(|k| join(full, k)));
        if !touched.is_empty() {
            self.apply_paths(touched);
        }
    }

    /// Stats every indexed folder (user folders first, a few background threads) and re-lists
    /// those whose time moved.
    fn catch_up(&self, threads: usize) -> usize {
        self.full_catchup.lock().0 = Some(Instant::now());
        let base = self.index.live.read().base.clone();
        let nodes = base.nodes();
        let relisted = std::sync::atomic::AtomicUsize::new(0);
        let swapped = AtomicBool::new(false);
        for user_pass in [true, false] {
            let dirs: Vec<u32> = (0..nodes.len() as u32)
                .filter(|&i| {
                    let n = nodes[i as usize];
                    n.is_dir() && n.flags & FLAG_LINK == 0 && (n.flags & FLAG_USER != 0) == user_pass
                })
                .collect();
            let chunk = dirs.len().div_ceil(threads.max(1)).max(1);
            std::thread::scope(|sc| {
                for part in dirs.chunks(chunk) {
                    let (base, relisted, swapped) = (&base, &relisted, &swapped);
                    let _ = std::thread::Builder::new().stack_size(512 * 1024).spawn_scoped(sc, move || {
                        background_thread();
                        for &id in part {
                            if self.stopped() || swapped.load(Ordering::Relaxed) {
                                return;
                            }
                            let recorded = {
                                let l = self.index.live.read();
                                if !Arc::ptr_eq(&l.base, base) {
                                    swapped.store(true, Ordering::Relaxed); // a rebuild swapped the base
                                    return;
                                }
                                if !l.alive(id) {
                                    continue;
                                }
                                l.dir_time.get(&id).copied().unwrap_or(nodes[id as usize].mtime)
                            };
                            let full = base.full(id as usize);
                            let Some(st) = stat(&full) else {
                                self.apply_paths(vec![full]);
                                continue;
                            };
                            let now_t = st.time.min(u64::from(u32::MAX)) as u32;
                            if now_t == recorded {
                                continue;
                            }
                            self.diff_dir(&full, Some(id));
                            relisted.fetch_add(1, Ordering::Relaxed);
                            self.index.live.write().dir_time.insert(id, now_t);
                        }
                    });
                }
            });
            if self.stopped() || swapped.load(Ordering::Relaxed) {
                return relisted.into_inner();
            }
        }
        let mut relisted = relisted.into_inner();
        // Folders that only exist in the overlay.
        let dirs: Vec<(String, u64)> = self
            .index
            .live
            .read()
            .overlay
            .values()
            .filter_map(|t| match t {
                Touch::Present(e) if e.is_dir() && e.flags & FLAG_LINK == 0 => Some((e.full.to_string(), e.mtime)),
                _ => None,
            })
            .collect();
        for (full, recorded) in dirs {
            if self.stopped() {
                break;
            }
            if let Some(st) = stat(&full) {
                if st.time != recorded {
                    self.diff_dir(&full, None);
                    relisted += 1;
                    if let Some(Touch::Present(e)) = self.index.live.write().overlay.get_mut(&fold_path(&full)) {
                        e.mtime = st.time;
                    }
                }
            }
        }
        relisted
    }

    fn crawl_roots(&self) -> (Vec<String>, Vec<String>) {
        if let Some(r) = &self.opts.roots {
            return (r.iter().map(|p| fs::long_name(&p.to_string_lossy())).collect(), Vec::new());
        }
        let (watched, mut extra) = drive_roots(self.opts.removable_drives);
        for f in self.opts.favorites.iter().map(|f| fs::long_name(f)) {
            let k = fold_path(&f);
            if !k.is_empty() && !watched.iter().chain(&extra).any(|r| path_under(&k, &fold_path(r))) && Path::new(&f).is_dir() {
                extra.push(f);
            }
        }
        (watched, extra)
    }

    /// Full breadth-first crawl of every root into a new base. Publishes a user-folder base first
    /// when nothing is indexed yet, so Spotlight has the important files within seconds.
    fn rebuild(&self) {
        self.set_building(true);
        self.rebuild_inner();
        self.set_building(false);
    }

    fn rebuild_inner(&self) {
        let cutoff = self.index.live.read().seq;
        let (watched, extra) = self.crawl_roots();
        if self.index.live.read().base.len() == 0 && self.opts.roots.is_none() {
            let mut b = IndexBuilder::with_rules(self.user.clone(), self.rules.clone());
            for r in user_priority_roots(&self.opts.favorites) {
                b.add_root(&r);
            }
            b.crawl(&self.stop, 400_000);
            if self.stopped() {
                return;
            }
            self.publish(Arc::new(b.finish_base(Some(0))), 0);
            self.set_phase(IndexPhase::PriorityReady);
        }
        let mut b = IndexBuilder::with_rules(self.user.clone(), self.rules.clone());
        for r in watched.iter().chain(&extra) {
            b.add_root(Path::new(r));
        }
        b.crawl(&self.stop, u32::MAX as usize - 1);
        if self.stopped() {
            return;
        }
        self.persist_and_publish(b.finish_base(None), cutoff);
    }

    /// Folds the overlay into a new base (no disk crawl).
    fn compact(&self) {
        self.set_building(true);
        self.compact_inner();
        self.set_building(false);
    }

    fn compact_inner(&self) {
        let (base, dead, entries, dir_time, cutoff) = self.index.live.read().compaction_input();
        let crawled = base.crawled_epoch();
        let b = live::merge(&base, &dead, entries, &dir_time, self.rules.clone());
        drop(base);
        if self.stopped() {
            return;
        }
        self.persist_and_publish(b.finish_base(Some(crawled)), cutoff);
    }

    fn needs_compaction(&self) -> bool {
        let l = self.index.live.read();
        l.present > COMPACT_OVERLAY || l.dead_count > COMPACT_DEAD || l.overlay.len() > 2 * COMPACT_OVERLAY
    }

    fn set_building(&self, on: bool) {
        self.index.live.write().building = on;
    }
}

fn background_thread() {
    // SAFETY: lowers this thread's CPU + I/O priority for its whole (worker) lifetime.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

fn schedule(inner: &Arc<Inner>, task: u8) {
    if inner.readonly || inner.stopped() {
        return;
    }
    inner.pending.fetch_or(task, Ordering::AcqRel);
    if inner.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let me = inner.clone();
    let spawned = std::thread::Builder::new().name("aether-file-crawl".into()).stack_size(1 << 20).spawn(move || {
        background_thread();
        loop {
            let t = me.pending.swap(0, Ordering::AcqRel);
            if t == 0 || me.stopped() {
                me.busy.store(false, Ordering::Release);
                if me.stopped() || me.pending.load(Ordering::Acquire) == 0 || me.busy.swap(true, Ordering::AcqRel) {
                    break;
                }
                continue;
            }
            if me.phase() != IndexPhase::Cold {
                me.set_phase(IndexPhase::Indexing);
            }
            if t & T_REBUILD != 0 {
                me.rebuild();
            } else {
                if t & T_HOT != 0 {
                    me.catch_up_hot();
                }
                if t & T_CATCHUP != 0 {
                    let first = me.full_catchup.lock().0.is_none();
                    me.catch_up(if first { CATCHUP_THREADS } else { 2 });
                }
                if t & T_COMPACT != 0 || me.needs_compaction() {
                    me.compact();
                }
            }
            if !me.index.is_empty() {
                me.set_phase(IndexPhase::Ready);
            }
        }
    });
    if spawned.is_err() {
        inner.busy.store(false, Ordering::Release);
    }
}

/// Watcher thread: initial catch-up / crawl, then blocks in the kernel for changes.
fn service(inner: Arc<Inner>) {
    // Below-normal CPU priority but normal I/O priority: the few stats per change batch must not
    // queue behind other processes' disk traffic (freshness), while bulk work runs on the
    // background-mode crawl thread.
    // SAFETY: adjusts this thread only.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let delay = inner.opts.start_delay.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: valid event handle owned by `inner`.
    if delay > 0 && unsafe { WaitForSingleObject(inner.stop_handle(), delay) } == WAIT_OBJECT_0 {
        return;
    }
    inner.ensure_loaded();
    let (watched, _) = inner.crawl_roots();
    // Arm the watches before crawling / catching up so nothing slips between the two.
    let mut watcher = watch::Watcher::new(&watched, inner.stop_handle());
    let (needs_rebuild, missing_root) = {
        let l = inner.index.live.read();
        let have = l.base_roots();
        let missing = watched.iter().any(|r| !have.contains(&fold_path(r)));
        let old = unix_now().saturating_sub(l.base.crawled_epoch()) > RECRAWL_AFTER_SECS;
        (l.base.len() == 0 || old, missing)
    };
    schedule(&inner, if needs_rebuild || missing_root { T_REBUILD } else { T_CATCHUP });
    loop {
        match watcher.next() {
            watch::Batch::Stop => return,
            watch::Batch::Changes { paths, overflow } => {
                if !paths.is_empty() {
                    inner.remember_hot(&paths);
                    inner.apply_paths(paths);
                }
                if !overflow.is_empty() {
                    inner.on_overflow();
                } else {
                    inner.due_full_catchup();
                    if inner.needs_compaction() {
                        schedule(&inner, T_COMPACT);
                    }
                }
            }
        }
        if inner.stopped() {
            return;
        }
    }
}

/// Cloneable handle to the live native file index.
#[derive(Clone)]
pub struct FileIndexHandle {
    inner: Arc<Inner>,
}

impl FileIndexHandle {
    /// Main-shell index: maps the cached base, then one watcher thread + background catch-up.
    pub fn start(favorites: Vec<String>) -> Self {
        Self::start_with(IndexOptions { favorites, ..IndexOptions::default() })
    }

    pub fn start_with(opts: IndexOptions) -> Self {
        let inner = Arc::new(Inner::new(opts, false, true));
        if let Some((n, _)) = inner.cache_dir.as_deref().and_then(newest_cache).and_then(|p| base::peek_header(&p)) {
            inner.set_phase(if n > 0 { IndexPhase::Indexing } else { IndexPhase::Cold });
        }
        let me = inner.clone();
        let _ = std::thread::Builder::new().name("aether-file-watch".into()).stack_size(256 * 1024).spawn(move || service(me));
        Self { inner }
    }

    /// Read-only view of the newest base in `cache` (a `file-index.v3.*.bin` file or its folder);
    /// no threads, no watcher. Picks up newer bases written by the main shell.
    pub fn start_readonly_at(cache: Option<PathBuf>) -> Self {
        let dir = cache.map(|p| if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or(p) });
        let opts = IndexOptions { cache_dir: dir.clone(), ..IndexOptions::default() };
        let mut inner = Inner::new(opts, true, false);
        inner.cache_dir = dir;
        inner.stop.store(true, Ordering::Release);
        Self { inner: Arc::new(inner) }
    }

    /// Wraps a pre-built index (tests, tools).
    pub fn from_static(index: FileIndex) -> Self {
        let mut inner = Inner::new(IndexOptions { cache_dir: None, roots: Some(Vec::new()), ..IndexOptions::default() }, true, false);
        inner.cache_dir = None;
        inner.index = index;
        inner.phase = AtomicU8::new(IndexPhase::Ready as u8);
        inner.stop.store(true, Ordering::Release);
        Self { inner: Arc::new(inner) }
    }

    /// Live view (base + overlay).
    pub fn snapshot(&self) -> Arc<FileIndex> {
        self.inner.ensure_loaded();
        Arc::new(self.inner.index.clone())
    }

    /// The index has entries (possibly still catching up).
    pub fn has_data(&self) -> bool {
        self.inner.ensure_loaded();
        !self.inner.index.is_empty()
    }

    pub fn status(&self) -> FileIndexStatus {
        let l = self.inner.index.live.read();
        FileIndexStatus { phase: self.inner.phase(), entry_count: l.len(), updated_epoch: l.base.built_epoch() }
    }

    /// Ranked hits. While nothing is indexed yet, answers from a bounded direct scan of the user
    /// folders instead of returning nothing.
    pub fn query(&self, raw_query: &str, limit: usize) -> Vec<FileHit> {
        if self.has_data() {
            self.inner.index.search(raw_query, None, limit)
        } else {
            quick_scan(raw_query, limit, &self.inner.opts.favorites)
        }
    }

    pub fn query_in_dir(&self, dir: &Path, raw_query: &str, limit: usize) -> Option<Vec<FileHit>> {
        let snap = self.snapshot();
        snap.covers_dir(dir).then(|| snap.search(raw_query, Some(dir), limit))
    }

    /// Schedules a full background re-crawl.
    pub fn request_rescan(&self) {
        if self.inner.service {
            schedule(&self.inner, T_REBUILD);
        } else {
            *self.inner.loaded.lock() = (None, None);
            self.inner.ensure_loaded();
        }
    }

    pub fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::Release);
        let h = self.inner.stop_handle();
        if !h.is_invalid() {
            // SAFETY: valid event handle.
            unsafe {
                let _ = SetEvent(h);
            }
        }
    }
}

/// Bounded direct scan (Desktop / Downloads / Documents / favorites, 3 levels, 4 000 entries).
fn quick_scan(raw: &str, limit: usize, favorites: &[String]) -> Vec<FileHit> {
    let p = query::Parsed::parse(raw);
    if p.is_empty() || limit == 0 {
        return Vec::new();
    }
    let now = unix_now();
    let mut roots: Vec<PathBuf> = [dirs::desktop_dir(), dirs::download_dir(), dirs::document_dir()].into_iter().flatten().collect();
    roots.extend(favorites.iter().map(PathBuf::from));
    let mut hits: Vec<FileHit> = Vec::new();
    let mut budget = 4_000usize;
    let mut queue: std::collections::VecDeque<(String, u8)> =
        roots.iter().map(|r| (r.to_string_lossy().into_owned(), 0)).collect();
    while let Some((dir, depth)) = queue.pop_front() {
        if budget == 0 {
            break;
        }
        list_dir(&dir, |name, st| {
            budget = budget.saturating_sub(1);
            let full = join(&dir, name);
            let flags = FLAG_USER | if st.is_dir() { FLAG_DIR } else { 0 } | if st.hidden() { FLAG_HIDDEN } else { 0 };
            if let Some(score) = query::score_loose(&p, name, flags, st.time, &fold_path(&full), now) {
                hits.push(FileHit {
                    name: name.to_owned(),
                    dir: dir.clone(),
                    full_path: full.clone(),
                    is_dir: st.is_dir(),
                    size_bytes: st.size,
                    modified_epoch: st.time,
                    score,
                });
            }
            if st.is_dir() && !st.is_link() && depth < 3 {
                queue.push_back((full, depth + 1));
            }
        });
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score).then(b.modified_epoch.cmp(&a.modified_epoch)));
    hits.dedup_by(|a, b| a.full_path.eq_ignore_ascii_case(&b.full_path));
    hits.truncate(limit);
    hits
}

static GLOBAL_INDEX: OnceLock<FileIndexHandle> = OnceLock::new();
static READONLY_INDEX: OnceLock<FileIndexHandle> = OnceLock::new();

pub fn global_index() -> &'static FileIndexHandle {
    GLOBAL_INDEX.get_or_init(|| FileIndexHandle::start(Vec::new()))
}

pub fn init_global_index(favorites: Vec<String>) -> &'static FileIndexHandle {
    GLOBAL_INDEX.get_or_init(|| FileIndexHandle::start(favorites))
}

/// Starts the shell's index from config (`[file_index]` + favorite folders).
pub fn init_global_index_with(opts: IndexOptions) -> &'static FileIndexHandle {
    GLOBAL_INDEX.get_or_init(|| FileIndexHandle::start_with(opts))
}

pub fn readonly_index() -> &'static FileIndexHandle {
    READONLY_INDEX.get_or_init(|| FileIndexHandle::start_readonly_at(default_cache_dir()))
}

#[cfg(test)]
mod tests;
