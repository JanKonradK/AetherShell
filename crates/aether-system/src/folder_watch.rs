//! Unified, event-driven folder watcher for capture pop-ups and the media dirty flag.
//!
//! One thread, one overlapped `ReadDirectoryChangesW` per folder, kernel-blocked in
//! `WaitForMultipleObjects` (0 CPU while idle). A file is reported once it is *stable*: 250 ms
//! after its last change its size is unchanged across two checks and a share-none `CreateFileW`
//! succeeds (the writer closed it). Partial-download names are ignored; Downloads also fire on
//! the final `FILE_ACTION_RENAMED_NEW_NAME`. Buffer overflow (`ERROR_NOTIFY_ENUM_DIR`) is reported
//! through `on_overflow` so the consumer can do one full rescan.
//!
//! Two watch modes share the same thread and plumbing ([`WatchMode`]): `Capture(kind)` (the
//! screenshot / download / recording pop-ups above, unchanged) and `Entries`, which reports every
//! file *and* folder change immediately (no settle, no name filter) for Aether Files listings.

use std::collections::HashMap;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NOTIFY_ENUM_DIR, GENERIC_READ, HANDLE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// Debounce after the last change before a file is checked.
pub const SETTLE: Duration = Duration::from_millis(250);
/// Longest re-check interval for a file that keeps growing (e.g. a live OBS recording).
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// Emitted paths are remembered this long to swallow trailing change notifications.
const EMITTED_TTL: Duration = Duration::from_secs(60);
/// Bytes per directory notification buffer (DWORD aligned).
const BUF_BYTES: usize = 64 * 1024;
const FILTER: FILE_NOTIFY_CHANGE =
    FILE_NOTIFY_CHANGE(FILE_NOTIFY_CHANGE_FILE_NAME.0 | FILE_NOTIFY_CHANGE_SIZE.0 | FILE_NOTIFY_CHANGE_LAST_WRITE.0);
/// `Entries` mode also sees folder names and attribute changes (hidden / read-only toggles).
const ENTRIES_FILTER: FILE_NOTIFY_CHANGE =
    FILE_NOTIFY_CHANGE(FILTER.0 | FILE_NOTIFY_CHANGE_DIR_NAME.0 | FILE_NOTIFY_CHANGE_ATTRIBUTES.0);

const ACTION_ADDED: u32 = 1;
const ACTION_REMOVED: u32 = 2;
const ACTION_MODIFIED: u32 = 3;
const ACTION_RENAMED_OLD: u32 = 4;
const ACTION_RENAMED_NEW: u32 = 5;

/// Partial / in-flight names written by browsers, download managers and editors.
const PARTIAL_EXTS: &[&str] = &["crdownload", "part", "partial", "tmp", "opdownload", "download"];
const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "jxr", "heic", "avif"];
const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "mov", "ts", "flv", "webm", "avi"];

/// Which watched folder a capture landed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DropKind {
    Screenshot,
    Download,
    Recording,
}

/// A newly landed, fully written file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureEvent {
    pub kind: DropKind,
    pub path: PathBuf,
    pub at: SystemTime,
}

/// What one watched folder reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WatchMode {
    /// Stable, fully written files relevant to a capture kind (pop-ups, media dirty flag).
    Capture(DropKind),
    /// Every directory entry change, files and folders, reported as soon as the kernel does.
    Entries,
}

impl WatchMode {
    const fn filter(self) -> FILE_NOTIFY_CHANGE {
        match self {
            Self::Capture(_) => FILTER,
            Self::Entries => ENTRIES_FILTER,
        }
    }
}

/// How a directory entry changed (`Entries` mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryChange {
    Added,
    Removed,
    /// Contents, size, timestamps or attributes changed.
    Modified,
    /// Renamed to `path`; `from` is the old full path when it was in the same notification.
    Renamed { from: Option<PathBuf> },
}

/// One directory entry change (`Entries` mode). The entry may be a file or a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryEvent {
    /// The watched folder the change was reported under.
    pub dir: PathBuf,
    pub path: PathBuf,
    pub change: EntryChange,
    pub at: SystemTime,
}

/// Any event a [`FolderWatcher`] can report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Capture(CaptureEvent),
    Entry(EntryEvent),
}

fn ext_lower(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Temporary / partial file names that must never be reported.
pub fn is_partial_name(p: &Path) -> bool {
    let name = p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    name.starts_with("~$") || name.starts_with(".~") || PARTIAL_EXTS.contains(&ext_lower(p).as_str())
}

/// Whether a final file name is relevant for `kind`.
pub fn wants(kind: DropKind, p: &Path) -> bool {
    if is_partial_name(p) {
        return false;
    }
    let ext = ext_lower(p);
    match kind {
        DropKind::Screenshot => IMAGE_EXTS.contains(&ext.as_str()),
        DropKind::Recording => VIDEO_EXTS.contains(&ext.as_str()) || IMAGE_EXTS.contains(&ext.as_str()),
        DropKind::Download => !ext.is_empty(),
    }
}

/// Owned kernel handle closed on drop.
struct Owned(HANDLE);

// SAFETY: kernel handles are process-wide values usable from any thread.
unsafe impl Send for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: handle came from a successful create and is closed exactly once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn manual_event() -> io::Result<Owned> {
    // SAFETY: unnamed manual-reset event, initially non-signalled.
    unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map(Owned).map_err(io::Error::other)
}

/// One watched folder with its pending overlapped read. Boxed: the kernel writes into
/// `overlapped` and `buf` until the read completes or is cancelled.
struct Watch {
    dir: PathBuf,
    mode: WatchMode,
    subtree: bool,
    handle: Owned,
    event: Owned,
    overlapped: OVERLAPPED,
    buf: Vec<u32>,
    armed: bool,
}

// SAFETY: only the watcher thread touches a `Watch` after `start` moves it there.
unsafe impl Send for Watch {}

impl Watch {
    fn open(dir: PathBuf, mode: WatchMode, subtree: bool) -> io::Result<Box<Self>> {
        let wide = HSTRING::from(dir.as_os_str());
        // SAFETY: directory handle for change notifications; closed by `Owned`.
        let handle = unsafe {
            CreateFileW(
                &wide,
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .map(Owned)
        .map_err(io::Error::other)?;
        let event = manual_event()?;
        let mut w = Box::new(Self {
            dir,
            mode,
            subtree,
            handle,
            event,
            overlapped: OVERLAPPED::default(),
            buf: vec![0u32; BUF_BYTES / 4],
            armed: false,
        });
        w.arm()?;
        Ok(w)
    }

    fn arm(&mut self) -> io::Result<()> {
        self.overlapped = OVERLAPPED { hEvent: self.event.0, ..Default::default() };
        // SAFETY: event handle is live; reset before re-issuing.
        unsafe {
            let _ = ResetEvent(self.event.0);
        }
        // SAFETY: `buf` and `overlapped` live in this boxed struct until the read completes or
        // is cancelled and drained in `Drop`.
        let r = unsafe {
            ReadDirectoryChangesW(
                self.handle.0,
                self.buf.as_mut_ptr().cast(),
                (self.buf.len() * 4) as u32,
                self.subtree,
                self.mode.filter(),
                None,
                Some(&mut self.overlapped),
                None,
            )
        };
        self.armed = r.is_ok();
        r.map_err(io::Error::other)
    }

    /// Completed read: `Ok(Some(bytes))`, `Ok(None)` on overflow, `Err` when the folder is gone.
    fn complete(&mut self) -> io::Result<Option<usize>> {
        let mut bytes = 0u32;
        // SAFETY: the read signalled its event; `overlapped` is the one passed to the read.
        let r = unsafe { GetOverlappedResult(self.handle.0, &self.overlapped, &mut bytes, false) };
        self.armed = false;
        match r {
            Ok(()) if bytes == 0 => Ok(None),
            Ok(()) => Ok(Some(bytes as usize)),
            Err(e) if e.code() == ERROR_NOTIFY_ENUM_DIR.to_hresult() => Ok(None),
            Err(e) => Err(io::Error::other(e)),
        }
    }

    /// `(action, relative name)` records of a completed read.
    fn records(&self, bytes: usize) -> Vec<(u32, PathBuf)> {
        // SAFETY: the kernel wrote `bytes` (<= buffer size) bytes into `buf`.
        let raw = unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), bytes.min(self.buf.len() * 4)) };
        parse_notify(raw)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.armed {
            let mut bytes = 0u32;
            // SAFETY: cancel the outstanding read and wait until the kernel stops using the buffer.
            unsafe {
                let _ = CancelIoEx(self.handle.0, Some(&self.overlapped));
                let _ = GetOverlappedResult(self.handle.0, &self.overlapped, &mut bytes, true);
            }
        }
    }
}

/// Turns one notification batch into entry changes: an `OLD_NAME` + `NEW_NAME` pair becomes one
/// `Renamed { from }`, an unpaired old name becomes `Removed`, and repeated `MODIFIED` records for
/// the same path collapse into one.
fn entry_changes(dir: &Path, records: Vec<(u32, PathBuf)>) -> Vec<(PathBuf, EntryChange)> {
    let mut out: Vec<(PathBuf, EntryChange)> = Vec::new();
    let mut old: Option<PathBuf> = None;
    for (action, rel) in records {
        let path = dir.join(rel);
        if action != ACTION_RENAMED_NEW {
            if let Some(o) = old.take() {
                out.push((o, EntryChange::Removed));
            }
        }
        let change = match action {
            ACTION_ADDED => EntryChange::Added,
            ACTION_REMOVED => EntryChange::Removed,
            ACTION_MODIFIED => {
                if out.iter().any(|(p, c)| *p == path && *c == EntryChange::Modified) {
                    continue;
                }
                EntryChange::Modified
            }
            ACTION_RENAMED_OLD => {
                old = Some(path);
                continue;
            }
            ACTION_RENAMED_NEW => EntryChange::Renamed { from: old.take() },
            _ => continue,
        };
        out.push((path, change));
    }
    if let Some(o) = old {
        out.push((o, EntryChange::Removed));
    }
    out
}

/// Parses a `FILE_NOTIFY_INFORMATION` chain.
fn parse_notify(raw: &[u8]) -> Vec<(u32, PathBuf)> {
    let rd = |o: usize| raw.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let mut out = Vec::new();
    let mut off = 0usize;
    while let (Some(next), Some(action), Some(len)) = (rd(off), rd(off + 4), rd(off + 8)) {
        let start = off + 12;
        let Some(name) = raw.get(start..start + len as usize) else { break };
        let wide: Vec<u16> = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        out.push((action, PathBuf::from(String::from_utf16_lossy(&wide))));
        if next == 0 {
            break;
        }
        off += next as usize;
    }
    out
}

struct Pending {
    kind: DropKind,
    due: Instant,
    last_size: Option<u64>,
    backoff: Duration,
}

/// Size if the file exists, is a regular file, and no other handle blocks a share-none open.
fn probe(path: &Path) -> Option<(u64, bool)> {
    let md = std::fs::metadata(path).ok()?;
    if !md.is_file() {
        return None;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL-terminated path; the handle (if any) is closed immediately by `Owned`.
    let exclusive = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map(Owned)
    .is_ok();
    Some((md.len(), exclusive))
}

/// Debounce + stability state machine (separate from the Win32 plumbing for clarity).
#[derive(Default)]
struct Gate {
    pending: HashMap<PathBuf, Pending>,
    emitted: HashMap<PathBuf, (u64, Instant)>,
}

impl Gate {
    fn note(&mut self, kind: DropKind, action: u32, path: PathBuf, now: Instant) {
        match action {
            ACTION_REMOVED | ACTION_RENAMED_OLD => {
                self.pending.remove(&path);
                self.emitted.remove(&path);
            }
            ACTION_ADDED | ACTION_MODIFIED | ACTION_RENAMED_NEW if wants(kind, &path) => {
                let due = now + SETTLE;
                self.pending
                    .entry(path)
                    .and_modify(|p| {
                        p.due = p.due.max(due);
                        p.last_size = None;
                    })
                    .or_insert(Pending { kind, due, last_size: None, backoff: SETTLE });
            }
            _ => {}
        }
    }

    fn next_due(&self) -> Option<Instant> {
        self.pending.values().map(|p| p.due).min()
    }

    /// Runs due stability checks; returns stable files to report.
    fn check(&mut self, now: Instant, probe: impl Fn(&Path) -> Option<(u64, bool)>) -> Vec<(DropKind, PathBuf)> {
        self.emitted.retain(|_, (_, t)| now.saturating_duration_since(*t) < EMITTED_TTL);
        let due: Vec<PathBuf> = self.pending.iter().filter(|(_, p)| p.due <= now).map(|(k, _)| k.clone()).collect();
        let mut out = Vec::new();
        for path in due {
            let Some(p) = self.pending.get_mut(&path) else { continue };
            match probe(&path) {
                None => {
                    self.pending.remove(&path);
                }
                Some((size, exclusive)) if size > 0 && exclusive && p.last_size == Some(size) => {
                    let kind = p.kind;
                    self.pending.remove(&path);
                    if self.emitted.get(&path).is_none_or(|(s, _)| *s != size) {
                        self.emitted.insert(path.clone(), (size, now));
                        out.push((kind, path));
                    }
                }
                Some((size, _)) => {
                    if p.last_size.is_some_and(|s| s != size) {
                        p.backoff = (p.backoff * 2).min(MAX_BACKOFF);
                    }
                    p.last_size = Some(size);
                    p.due = now + p.backoff;
                }
            }
        }
        out
    }
}

/// Background folder watcher; stops and joins its thread on drop.
pub struct FolderWatcher {
    thread: Option<JoinHandle<()>>,
    stop: Owned,
    dirs: usize,
}

impl FolderWatcher {
    /// Watches `dirs` (`(folder, kind, subtree)`). Missing folders are skipped; fails only when
    /// folders were given and none could be opened, or the thread cannot start.
    pub fn start(
        dirs: Vec<(PathBuf, DropKind, bool)>,
        on_event: impl Fn(CaptureEvent) + Send + 'static,
        on_overflow: impl Fn(DropKind) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_with(
            dirs.into_iter().map(|(d, k, s)| (d, WatchMode::Capture(k), s)).collect(),
            move |e| {
                if let WatchEvent::Capture(c) = e {
                    on_event(c);
                }
            },
            move |mode, _| {
                if let WatchMode::Capture(k) = mode {
                    on_overflow(k);
                }
            },
        )
    }

    /// Watches `dirs` (`(folder, subtree)`) in [`WatchMode::Entries`]: every file and folder
    /// change is reported at once. `on_overflow(dir)` asks the consumer to re-list `dir`.
    pub fn start_entries(
        dirs: Vec<(PathBuf, bool)>,
        on_entry: impl Fn(EntryEvent) + Send + 'static,
        on_overflow: impl Fn(&Path) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_with(
            dirs.into_iter().map(|(d, s)| (d, WatchMode::Entries, s)).collect(),
            move |e| {
                if let WatchEvent::Entry(x) = e {
                    on_entry(x);
                }
            },
            move |_, dir| on_overflow(dir),
        )
    }

    /// General form: each folder has its own [`WatchMode`]; one thread serves them all.
    pub fn start_with(
        dirs: Vec<(PathBuf, WatchMode, bool)>,
        on_event: impl Fn(WatchEvent) + Send + 'static,
        on_overflow: impl Fn(WatchMode, &Path) + Send + 'static,
    ) -> io::Result<Self> {
        let requested = dirs.len();
        let mut last_err = None;
        let mut watches = Vec::new();
        for (dir, mode, subtree) in dirs {
            if watches.len() >= 63 {
                break;
            }
            match Watch::open(dir, mode, subtree) {
                Ok(w) => watches.push(w),
                Err(e) => last_err = Some(e),
            }
        }
        if requested > 0 && watches.is_empty() {
            return Err(last_err.unwrap_or_else(|| io::Error::other("no folder to watch")));
        }
        let stop = manual_event()?;
        let stop_raw = stop.0 .0 as usize;
        let n = watches.len();
        let thread = std::thread::Builder::new()
            .name("aether-folder-watch".into())
            .stack_size(256 * 1024)
            .spawn(move || run(watches, HANDLE(stop_raw as *mut _), on_event, on_overflow))?;
        Ok(Self { thread: Some(thread), stop, dirs: n })
    }

    /// Number of folders actually being watched.
    pub fn watched(&self) -> usize {
        self.dirs
    }

    /// Whether the watcher thread is still alive.
    pub fn is_healthy(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        // SAFETY: the stop event outlives the thread (joined below before `stop` drops).
        unsafe {
            let _ = SetEvent(self.stop.0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(
    mut watches: Vec<Box<Watch>>,
    stop: HANDLE,
    on_event: impl Fn(WatchEvent),
    on_overflow: impl Fn(WatchMode, &Path),
) {
    let mut gate = Gate::default();
    loop {
        let live: Vec<usize> = (0..watches.len()).filter(|&i| watches[i].armed).collect();
        let mut handles = Vec::with_capacity(live.len() + 1);
        handles.push(stop);
        handles.extend(live.iter().map(|&i| watches[i].event.0));
        let timeout = gate.next_due().map_or(INFINITE, |d| {
            d.saturating_duration_since(Instant::now()).as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32
        });
        // SAFETY: every handle in the slice is a live event owned by this thread or the watcher.
        let w = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
        let now = Instant::now();
        if w == WAIT_OBJECT_0 {
            break;
        }
        if w != WAIT_TIMEOUT {
            let idx = w.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            let Some(&wi) = idx.checked_sub(1).and_then(|i| live.get(i)) else {
                break; // WAIT_FAILED / abandoned: never spin.
            };
            let watch = &mut watches[wi];
            match (watch.complete(), watch.mode) {
                (Ok(Some(bytes)), WatchMode::Capture(kind)) => {
                    for (action, rel) in watch.records(bytes) {
                        gate.note(kind, action, watch.dir.join(rel), now);
                    }
                }
                (Ok(Some(bytes)), WatchMode::Entries) => {
                    let at = SystemTime::now();
                    for (path, change) in entry_changes(&watch.dir, watch.records(bytes)) {
                        on_event(WatchEvent::Entry(EntryEvent { dir: watch.dir.clone(), path, change, at }));
                    }
                }
                (Ok(None), mode) => on_overflow(mode, &watch.dir),
                // Aborted / transient read error: simply re-arm below.
                (Err(_), _) => {}
            }
            if watch.arm().is_err() {
                // Folder deleted or unmounted: stop waiting on it and ask for a resync.
                on_overflow(watch.mode, &watch.dir);
            }
        }
        for (kind, path) in gate.check(Instant::now(), probe) {
            on_event(WatchEvent::Capture(CaptureEvent { kind, path, at: SystemTime::now() }));
        }
        if watches.iter().all(|w| !w.armed) && gate.next_due().is_none() && !watches.is_empty() {
            // Every folder vanished: just wait for stop.
            // SAFETY: stop is a live event.
            unsafe {
                let _ = WaitForMultipleObjects(&[stop], false, INFINITE);
            }
            break;
        }
    }
    drop(watches);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aether-fw-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn collect(rx: &mpsc::Receiver<CaptureEvent>, wait: Duration) -> Vec<CaptureEvent> {
        let end = Instant::now() + wait;
        let mut out = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(e) => out.push(e),
                Err(_) => break,
            }
        }
        out
    }

    fn watcher(dir: &Path, kind: DropKind) -> (FolderWatcher, mpsc::Receiver<CaptureEvent>) {
        let (tx, rx) = mpsc::channel();
        let w = FolderWatcher::start(vec![(dir.to_path_buf(), kind, false)], move |e| drop(tx.send(e)), |_| {}).unwrap();
        (w, rx)
    }

    #[test]
    fn png_write_yields_one_screenshot_event() {
        let d = temp("png");
        let (w, rx) = watcher(&d, DropKind::Screenshot);
        assert_eq!(w.watched(), 1);
        let p = d.join("Screenshot 1.png");
        image::RgbaImage::from_pixel(64, 64, image::Rgba([1, 2, 3, 255])).save(&p).unwrap();
        std::fs::write(d.join("notes.txt"), b"ignored").unwrap();
        let got = collect(&rx, Duration::from_millis(2500));
        drop(w);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].kind, got[0].path.as_path()), (DropKind::Screenshot, p.as_path()));
    }

    #[test]
    fn crdownload_rename_yields_one_download_event() {
        let d = temp("dl");
        let (w, rx) = watcher(&d, DropKind::Download);
        let part = d.join("setup.zip.crdownload");
        std::fs::write(&part, vec![7u8; 4096]).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        std::fs::write(&part, vec![7u8; 8192]).unwrap();
        let fin = d.join("setup.zip");
        std::fs::rename(&part, &fin).unwrap();
        let got = collect(&rx, Duration::from_millis(2500));
        drop(w);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].kind, got[0].path.as_path()), (DropKind::Download, fin.as_path()));
    }

    #[test]
    fn partial_temp_extensions_are_ignored() {
        let d = temp("tmp");
        let (w, rx) = watcher(&d, DropKind::Download);
        for name in ["a.tmp", "b.part", "c.opdownload", "d.download", "e.crdownload", "~$f.docx"] {
            std::fs::write(d.join(name), b"partial").unwrap();
        }
        let got = collect(&rx, Duration::from_millis(1200));
        drop(w);
        let _ = std::fs::remove_dir_all(&d);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn missing_folders_fail_and_drop_is_prompt() {
        let r = FolderWatcher::start(
            vec![(PathBuf::from(r"Z:\aether\missing\dir"), DropKind::Screenshot, true)],
            |_| {},
            |_| {},
        );
        assert!(r.is_err());
        let d = temp("drop");
        let (w, _rx) = watcher(&d, DropKind::Recording);
        assert!(w.is_healthy());
        let t = Instant::now();
        drop(w);
        assert!(t.elapsed() < Duration::from_secs(2));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn gate_waits_for_stable_size_and_exclusive_open() {
        let mut g = Gate::default();
        let t0 = Instant::now();
        let p = PathBuf::from(r"C:\x\rec.mkv");
        g.note(DropKind::Recording, ACTION_ADDED, p.clone(), t0);
        g.note(DropKind::Recording, ACTION_ADDED, PathBuf::from(r"C:\x\rec.mkv.tmp"), t0);
        assert_eq!(g.pending.len(), 1);
        assert!(g.check(t0, |_| Some((10, true))).is_empty(), "not due yet");
        let t1 = t0 + SETTLE;
        assert!(g.check(t1, |_| Some((10, true))).is_empty(), "first size sample");
        let t2 = g.next_due().unwrap();
        assert!(g.check(t2, |_| Some((20, true))).is_empty(), "grew");
        let t3 = g.next_due().unwrap();
        assert!(t3 - t2 >= SETTLE * 2, "backs off while growing");
        assert!(g.check(t3, |_| Some((20, false))).is_empty(), "still locked by writer");
        let t4 = g.next_due().unwrap();
        assert_eq!(g.check(t4, |_| Some((20, true))), [(DropKind::Recording, p.clone())]);
        // Trailing MODIFIED for the same content is swallowed.
        g.note(DropKind::Recording, ACTION_MODIFIED, p.clone(), t4);
        let t5 = t4 + SETTLE;
        assert!(g.check(t5, |_| Some((20, true))).is_empty());
        assert!(g.check(t5 + SETTLE, |_| Some((20, true))).is_empty());
        // Deleted before stable: dropped.
        g.note(DropKind::Recording, ACTION_ADDED, PathBuf::from(r"C:\x\gone.mp4"), t5);
        assert!(g.check(t5 + SETTLE, |_| None).is_empty());
        assert!(g.pending.is_empty());
    }

    #[test]
    fn entry_changes_pair_renames_and_collapse_modifies() {
        let d = Path::new(r"C:\w");
        let recs = vec![
            (ACTION_ADDED, PathBuf::from("a.txt")),
            (ACTION_MODIFIED, PathBuf::from("a.txt")),
            (ACTION_MODIFIED, PathBuf::from("a.txt")),
            (ACTION_RENAMED_OLD, PathBuf::from("a.txt")),
            (ACTION_RENAMED_NEW, PathBuf::from("b.txt")),
            (ACTION_RENAMED_NEW, PathBuf::from("c.txt")),
            (ACTION_RENAMED_OLD, PathBuf::from("gone")),
            (ACTION_REMOVED, PathBuf::from(r"sub\x.tmp")),
            (99, PathBuf::from("ignored")),
            (ACTION_RENAMED_OLD, PathBuf::from("moved_out")),
        ];
        let got = entry_changes(d, recs);
        assert_eq!(
            got,
            [
                (d.join("a.txt"), EntryChange::Added),
                (d.join("a.txt"), EntryChange::Modified),
                (d.join("b.txt"), EntryChange::Renamed { from: Some(d.join("a.txt")) }),
                (d.join("c.txt"), EntryChange::Renamed { from: None }),
                (d.join("gone"), EntryChange::Removed),
                (d.join(r"sub\x.tmp"), EntryChange::Removed),
                (d.join("moved_out"), EntryChange::Removed),
            ]
        );
        assert_eq!(WatchMode::Capture(DropKind::Download).filter(), FILTER);
        assert_ne!(WatchMode::Entries.filter(), FILTER);
    }

    #[test]
    fn entries_mode_reports_files_and_folders() {
        let d = temp("entries");
        let (tx, rx) = mpsc::channel();
        let w = FolderWatcher::start_entries(vec![(d.clone(), false)], move |e| drop(tx.send(e)), |_| {}).unwrap();
        std::fs::write(d.join("a.tmp"), b"x").unwrap();
        std::fs::create_dir(d.join("folder")).unwrap();
        std::fs::rename(d.join("a.tmp"), d.join("b.txt")).unwrap();
        std::fs::remove_file(d.join("b.txt")).unwrap();
        let end = Instant::now() + Duration::from_millis(1500);
        let mut got = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(e) => got.push(e),
                Err(_) => break,
            }
        }
        drop(w);
        let _ = std::fs::remove_dir_all(&d);
        let has = |p: &str, c: EntryChange| got.iter().any(|e| e.path == d.join(p) && e.change == c && e.dir == d);
        assert!(has("a.tmp", EntryChange::Added), "{got:?}");
        assert!(has("folder", EntryChange::Added), "{got:?}");
        assert!(has("b.txt", EntryChange::Renamed { from: Some(d.join("a.tmp")) }), "{got:?}");
        assert!(has("b.txt", EntryChange::Removed), "{got:?}");
    }

    #[test]
    fn kind_filters() {
        assert!(wants(DropKind::Screenshot, Path::new("a.PNG")));
        assert!(!wants(DropKind::Screenshot, Path::new("a.mp4")));
        assert!(wants(DropKind::Recording, Path::new("a.mkv")));
        assert!(wants(DropKind::Download, Path::new("a.pdf")));
        assert!(!wants(DropKind::Download, Path::new("a.pdf.crdownload")));
        assert!(!wants(DropKind::Download, Path::new("noext")));
        let mut raw = Vec::new();
        for (i, (action, name)) in [(1u32, "a.png"), (5, "b.zip")].iter().enumerate() {
            let w: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let rec_len = (12 + w.len()).next_multiple_of(4);
            let next = if i == 0 { rec_len as u32 } else { 0 };
            raw.extend(next.to_le_bytes());
            raw.extend(action.to_le_bytes());
            raw.extend((w.len() as u32).to_le_bytes());
            raw.extend(&w);
            raw.resize(raw.len().next_multiple_of(4), 0);
        }
        let recs = parse_notify(&raw);
        assert_eq!(recs, [(1, PathBuf::from("a.png")), (5, PathBuf::from("b.zip"))]);
        assert!(parse_notify(&raw[..10]).is_empty());
    }
}
