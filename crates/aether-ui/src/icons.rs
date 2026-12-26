//! Shell & executable icon extraction into cached premultiplied BGRA bitmaps.
//!
//! [`IconStore`] is a bounded LRU of `Ready` / `Pending` / `Failed` slots. `paint()` only looks
//! up; a miss queues a job on the process-wide [`IconWorker`], which owns ONE STA thread
//! (`aether-icons`) behind a watchdog: an extraction that exceeds [`EXTRACT_TIMEOUT`] (a hung
//! shell extension inside `GetImage`) is abandoned with its thread and a fresh STA thread takes
//! over, so one bad item never stalls the rest. Results land in the store's inbox and the owner
//! window gets one coalesced `PostMessageW(hwnd, msg)` (e.g. `WM_APP_DOCK_ICONS`).
//!
//! Also home of the vector AetherShell brand mark ([`draw_aether_mark`]).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, DestroyIcon, GetClassLongPtrW, GetIconInfo, IsWindow, PostMessageW, SendMessageTimeoutW, GCLP_HICON,
    GCLP_HICONSM, HICON, ICONINFO, ICON_BIG, ICON_SMALL2, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_GETICON,
};

const MAX_CACHED_ICONS: usize = 64;
/// First bitmap id handed out by an [`IconStore`]; keeps icon keys clear of other bitmap ids.
pub const ICON_ID_BASE: u64 = 0x000A_0000;
/// `Failed` slots are retried after this long.
pub const FAILED_RETRY: Duration = Duration::from_secs(60);
/// Per-item watchdog for one extraction on the STA thread.
pub const EXTRACT_TIMEOUT: Duration = Duration::from_secs(3);
/// Global cap on queued (not yet started) jobs across all stores.
pub const MAX_QUEUED: usize = 64;
/// Pixel buckets used for async keys (`round(icon_dip * scale)` is rounded up to one of these).
pub const PX_BUCKETS: [u32; 5] = [32, 48, 64, 96, 128];
/// Live-window icon query timeout (`WM_GETICON`), only ever spent on the icon thread.
const HWND_ICON_TIMEOUT_MS: u32 = 50;

/// Cached extracted icon ready for `Canvas::bitmap`.
#[derive(Debug, Clone)]
pub struct CachedIcon {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
}

/// Raw extraction output: `(width, height, premultiplied top-down BGRA)`.
pub type RawIcon = (u32, u32, Vec<u8>);

/// Async cache key: lowercase identity + pixel bucket (`0` = legacy synchronous path).
pub type IconKey = (String, u32);

/// Work closure run on the STA icon thread with the requested pixel size.
pub type CustomExtract = Box<dyn FnOnce(u32) -> Option<RawIcon> + Send>;

/// What the icon thread should extract.
pub enum IconSource {
    /// File, folder, `.exe` or `.lnk` path: shell item image first, `SHGetFileInfoW` fallback.
    Path(String),
    /// Any shell parsing name, e.g. `shell:AppsFolder\{AUMID}`.
    ShellItem(String),
    /// Live top-level window (borrowed HICON, copied before use).
    Hwnd(isize),
    /// Caller-supplied resolver + extraction (e.g. dock resolution), still under the watchdog.
    Custom(CustomExtract),
    #[cfg(test)]
    Sleep(Duration),
}

impl std::fmt::Debug for IconSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(p) => f.debug_tuple("Path").field(p).finish(),
            Self::ShellItem(p) => f.debug_tuple("ShellItem").field(p).finish(),
            Self::Hwnd(h) => f.debug_tuple("Hwnd").field(h).finish(),
            Self::Custom(_) => f.write_str("Custom(..)"),
            #[cfg(test)]
            Self::Sleep(d) => f.debug_tuple("Sleep").field(d).finish(),
        }
    }
}

/// Round a requested pixel size up to the nearest [`PX_BUCKETS`] entry (capped at the largest).
pub fn px_bucket(px: u32) -> u32 {
    PX_BUCKETS
        .iter()
        .copied()
        .find(|&b| b >= px)
        .unwrap_or(PX_BUCKETS[PX_BUCKETS.len() - 1])
}

/// Cache slot state.
#[derive(Debug, Clone)]
pub enum Slot {
    Ready(CachedIcon),
    Pending,
    Failed(Instant),
}

/// Result inbox + coalesced window notification shared between a store and the worker.
struct Sink {
    inbox: Mutex<Vec<(IconKey, Option<RawIcon>)>>,
    /// `(hwnd, msg)`; `hwnd == 0` disables notification.
    notify: Mutex<(isize, u32)>,
    posted: AtomicBool,
}

impl Sink {
    fn deliver(&self, key: IconKey, icon: Option<RawIcon>) {
        self.inbox.lock().push((key, icon));
        let (hwnd, msg) = *self.notify.lock();
        if hwnd != 0 && !self.posted.swap(true, Ordering::AcqRel) {
            // SAFETY: plain message post; a stale HWND only makes the call fail.
            let ok = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0)) };
            if ok.is_err() {
                self.posted.store(false, Ordering::Release);
            }
        }
    }
}

struct Job {
    key: IconKey,
    source: IconSource,
    px: u32,
    sink: Arc<Sink>,
}

/// Process-wide icon extraction service: lazy supervisor + STA thread that auto-exit after 15 s idle.
pub struct IconWorker {
    tx: Mutex<Option<Sender<Job>>>,
    queued: Arc<AtomicUsize>,
    timeout: Duration,
}

impl IconWorker {
    /// Create a lazy worker with a custom per-item watchdog (spawns threads only on first submit).
    pub fn spawn(timeout: Duration) -> Arc<Self> {
        Arc::new(Self { tx: Mutex::new(None), queued: Arc::new(AtomicUsize::new(0)), timeout })
    }

    /// The shared process worker (lazy, 0 threads at idle) used by Dock and Launcher.
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<IconWorker>> = OnceLock::new();
        SHARED.get_or_init(|| Self::spawn(EXTRACT_TIMEOUT)).clone()
    }

    /// Queue a job; lazily spawns the supervisor if it exited idle.
    fn submit(self: &Arc<Self>, job: Job) -> bool {
        if self.queued.fetch_add(1, Ordering::AcqRel) >= MAX_QUEUED {
            self.queued.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        let mut slot = self.tx.lock();
        let sent = if let Some(tx) = slot.as_ref() { tx.send(job) } else { Err(mpsc::SendError(job)) };
        match sent {
            Ok(()) => true,
            Err(mpsc::SendError(job)) => {
                let (tx, rx) = mpsc::channel::<Job>();
                let me = Arc::clone(self);
                let ok = std::thread::Builder::new()
                    .name("aether-icons-watch".into())
                    .stack_size(256 * 1024)
                    .spawn(move || supervise(me, rx))
                    .is_ok();
                if !ok || tx.send(job).is_err() {
                    *slot = None;
                    self.queued.fetch_sub(1, Ordering::AcqRel);
                    return false;
                }
                *slot = Some(tx);
                true
            }
        }
    }
}

type ExecReq = (u64, IconSource, u32);
type ExecResp = (u64, Option<RawIcon>);

/// One STA executor thread; dropping `tx` (on watchdog abandonment or idle) makes it exit cleanly.
struct Executor {
    tx: Sender<ExecReq>,
    rx: Receiver<ExecResp>,
}

fn spawn_executor() -> Option<Executor> {
    let (req_tx, req_rx) = mpsc::channel::<ExecReq>();
    let (resp_tx, resp_rx) = mpsc::channel::<ExecResp>();
    std::thread::Builder::new()
        .name("aether-icons".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            // SAFETY: initialises COM on this thread; the matching CoUninitialize runs only if this succeeded.
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
            while let Ok((gen, source, px)) = req_rx.recv() {
                let out = extract_source(source, px);
                if resp_tx.send((gen, out)).is_err() {
                    break;
                }
            }
            if com {
                // SAFETY: balances the successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        })
        .ok()?;
    Some(Executor { tx: req_tx, rx: resp_rx })
}

fn supervise(worker: Arc<IconWorker>, rx: Receiver<Job>) {
    const IDLE_EXIT: Duration = Duration::from_secs(15);
    let mut exec: Option<Executor> = None;
    let mut gen = 0u64;
    loop {
        let job = match rx.recv_timeout(IDLE_EXIT) {
            Ok(j) => j,
            Err(RecvTimeoutError::Timeout) => {
                exec = None; // drops STA thread + COM
                let mut slot = worker.tx.lock();
                if worker.queued.load(Ordering::Acquire) == 0 {
                    *slot = None;
                    return;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        worker.queued.fetch_sub(1, Ordering::AcqRel);
        let Job { key, source, px, sink } = job;
        if exec.is_none() {
            exec = spawn_executor();
        }
        let Some(ex) = exec.as_ref() else {
            sink.deliver(key, None);
            continue;
        };
        gen += 1;
        if ex.tx.send((gen, source, px)).is_err() {
            exec = None;
            sink.deliver(key, None);
            continue;
        }
        let deadline = Instant::now() + worker.timeout;
        let result = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match ex.rx.recv_timeout(left) {
                Ok((g, out)) if g == gen => break Ok(out),
                Ok(_) => continue,
                Err(e) => break Err(e),
            }
        };
        match result {
            Ok(out) => sink.deliver(key, out),
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                exec = None;
                sink.deliver(key, None);
            }
        }
    }
}

fn extract_source(source: IconSource, px: u32) -> Option<RawIcon> {
    match source {
        IconSource::Path(p) => extract_shell_item(&p, px).or_else(|| extract_icon_bgra(&p)),
        IconSource::ShellItem(name) => extract_shell_item(&name, px),
        IconSource::Hwnd(h) => extract_hwnd_icon_bgra(h),
        IconSource::Custom(f) => f(px),
        #[cfg(test)]
        IconSource::Sleep(d) => {
            std::thread::sleep(d);
            None
        }
    }
}

/// Bounded LRU cache of real Win32 file/app icons with async extraction and zero handle leaks.
pub struct IconStore {
    entries: HashMap<IconKey, Slot>,
    order: VecDeque<IconKey>,
    next_id: u64,
    sink: Arc<Sink>,
    worker: Option<Arc<IconWorker>>,
}

impl Default for IconStore {
    fn default() -> Self {
        Self::new()
    }
}

impl IconStore {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            next_id: ICON_ID_BASE,
            sink: Arc::new(Sink {
                inbox: Mutex::new(Vec::new()),
                notify: Mutex::new((0, 0)),
                posted: AtomicBool::new(false),
            }),
            worker: None,
        }
    }

    /// Use a specific worker instead of [`IconWorker::shared`].
    pub fn with_worker(worker: Arc<IconWorker>) -> Self {
        let mut s = Self::new();
        s.worker = Some(worker);
        s
    }

    /// Post `msg` to `hwnd` (once per drain cycle) when async results arrive. `hwnd = 0` disables.
    pub fn set_notify(&mut self, hwnd: isize, msg: u32) {
        *self.sink.notify.lock() = (hwnd, msg);
    }

    fn norm(identity: &str) -> String {
        identity.trim().to_ascii_lowercase()
    }

    fn alloc(&mut self, (width, height, bgra): RawIcon) -> CachedIcon {
        self.next_id += 1;
        CachedIcon {
            id: self.next_id,
            width,
            height,
            bgra: bgra.into(),
        }
    }

    fn put(&mut self, key: IconKey, slot: Slot) {
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= MAX_CACHED_ICONS {
                match self.order.pop_front() {
                    Some(oldest) => {
                        self.entries.remove(&oldest);
                    }
                    None => break,
                }
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, slot);
    }

    /// Current slot for `(identity, px)` without queueing anything.
    pub fn slot(&self, identity: &str, px: u32) -> Option<&Slot> {
        self.entries.get(&(Self::norm(identity), px_bucket(px)))
    }

    /// Non-blocking lookup. A miss (or an expired `Failed`) queues `source` on the icon thread
    /// and returns `None`; call [`IconStore::drain`] on the notification message.
    pub fn request(&mut self, identity: &str, px: u32, source: IconSource) -> Option<CachedIcon> {
        let id = Self::norm(identity);
        if id.is_empty() {
            return None;
        }
        let key = (id, px_bucket(px));
        match self.entries.get(&key) {
            Some(Slot::Ready(icon)) => return Some(icon.clone()),
            Some(Slot::Pending) => return None,
            Some(Slot::Failed(at)) if at.elapsed() < FAILED_RETRY => return None,
            _ => {}
        }
        let worker = self.worker.get_or_insert_with(IconWorker::shared).clone();
        let job = Job {
            key: key.clone(),
            source,
            px: key.1,
            sink: self.sink.clone(),
        };
        if worker.submit(job) {
            self.put(key, Slot::Pending);
        }
        None
    }

    /// Icon whose pixels the caller already has: cached at once, so a tile never waits for it.
    pub fn ready(&mut self, identity: &str, px: u32, raw: &RawIcon) -> CachedIcon {
        let key = (Self::norm(identity), px_bucket(px));
        if let Some(Slot::Ready(icon)) = self.entries.get(&key) {
            return icon.clone();
        }
        let icon = self.alloc(raw.clone());
        self.put(key, Slot::Ready(icon.clone()));
        icon
    }

    /// Move finished extractions into the cache. Returns `true` when anything changed.
    pub fn drain(&mut self) -> bool {
        self.sink.posted.store(false, Ordering::Release);
        let done = std::mem::take(&mut *self.sink.inbox.lock());
        let changed = !done.is_empty();
        for (key, icon) in done {
            let slot = match icon {
                Some(raw) => Slot::Ready(self.alloc(raw)),
                None => Slot::Failed(Instant::now()),
            };
            self.put(key, slot);
        }
        changed
    }

    /// Number of keys still waiting on the icon thread.
    pub fn pending_count(&self) -> usize {
        self.entries.values().filter(|s| matches!(s, Slot::Pending)).count()
    }

    /// Legacy synchronous lookup on the caller's thread (kept for existing call sites).
    /// Failures retry after [`FAILED_RETRY`] instead of being cached forever.
    pub fn get_or_extract(&mut self, path: &str) -> Option<CachedIcon> {
        let id = Self::norm(path);
        if id.is_empty() {
            return None;
        }
        let key = (id, 0);
        match self.entries.get(&key) {
            Some(Slot::Ready(icon)) => return Some(icon.clone()),
            Some(Slot::Failed(at)) if at.elapsed() < FAILED_RETRY => return None,
            _ => {}
        }
        match extract_icon_bgra(path) {
            Some(raw) => {
                let icon = self.alloc(raw);
                self.put(key, Slot::Ready(icon.clone()));
                Some(icon)
            }
            None => {
                self.put(key, Slot::Failed(Instant::now()));
                None
            }
        }
    }
}

struct OwnedIcon(HICON);
impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: owns extracted/copied icon handle.
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

struct OwnedBitmap(HBITMAP);
impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: owns the bitmap returned by `GetImage`.
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct OwnedIconInfo(ICONINFO);
impl Drop for OwnedIconInfo {
    fn drop(&mut self) {
        // SAFETY: `GetIconInfo` transfers bitmap handle ownership to caller.
        unsafe {
            if !self.0.hbmColor.is_invalid() {
                let _ = DeleteObject(self.0.hbmColor.into());
            }
            if !self.0.hbmMask.is_invalid() {
                let _ = DeleteObject(self.0.hbmMask.into());
            }
        }
    }
}

/// Extract the shell/exe large icon into top-down premultiplied BGRA bytes (`SHGetFileInfoW`).
pub fn extract_icon_bgra(path: &str) -> Option<RawIcon> {
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // Concurrent `SHGetFileInfoW(SHGFI_ICON)` calls (UI thread + icon thread) can report success
    // with a NULL icon; serialize them (bounded wait, never a hard block) and retry once.
    static SHGFI_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SHGFI_LOCK.try_lock_for(Duration::from_millis(250));
    for _ in 0..2 {
        let mut sfi = SHFILEINFOW::default();
        // SAFETY: valid NUL-terminated path and out `SHFILEINFOW`; `OwnedIcon` frees `hIcon`.
        unsafe {
            let ok = SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                Some(&mut sfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            );
            if ok == 0 {
                return None;
            }
            if !sfi.hIcon.is_invalid() {
                let icon = OwnedIcon(sfi.hIcon);
                return hicon_to_bgra(icon.0);
            }
        }
    }
    None
}

/// `SHCreateItemFromParsingName` + `IShellItemImageFactory::GetImage(SIIGBF_ICONONLY)` at exactly
/// `px`×`px`. Works for paths, `.lnk` (custom icons) and `shell:AppsFolder\{AUMID}` (plated UWP
/// logos). Requires COM on the calling thread (the icon thread is STA).
///
/// For an app without artwork that large, Windows draws the small icon in the middle of a thin
/// frame; the small icon alone is returned then, so it fills its tile.
pub fn extract_shell_item(parsing_name: &str, px: u32) -> Option<RawIcon> {
    let name = parsing_name.trim();
    if name.is_empty() {
        return None;
    }
    let px = px.clamp(16, 256) as i32;
    let wide = HSTRING::from(name);
    // SAFETY: COM calls with valid arguments; the returned HBITMAP is owned by `OwnedBitmap`.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&wide, None::<&IBindCtx>).ok()?;
        let at = |px: i32| {
            let bmp = OwnedBitmap(factory.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY).ok()?);
            hbitmap_to_bgra(bmp.0)
        };
        let icon = at(px)?;
        if !framed(&icon) {
            return Some(icon);
        }
        let smaller = [48, 32].into_iter().filter(|s| *s < px).filter_map(at).find(|i| !framed(i));
        Some(smaller.unwrap_or(icon))
    }
}

/// Whether this is a small icon inside the shell's thin frame: something along all four edges,
/// then an empty band around the middle.
fn framed((w, h, bgra): &RawIcon) -> bool {
    /// Frame and its soft edge, and the empty band inside it that no real artwork leaves.
    const FRAME: usize = 3;
    const BAND: usize = 3;
    let (w, h) = (*w as usize, *h as usize);
    if w != h || w <= 48 {
        return false;
    }
    let seen = |x: usize, y: usize| bgra[(y * w + x) * 4 + 3] > 0;
    let along = |f: &dyn Fn(usize) -> bool| (w / 8..w - w / 8).all(f);
    let edge = |at: &dyn Fn(usize, usize) -> bool| along(&|i| (0..FRAME).any(|d| at(i, d)));
    let empty = (FRAME..FRAME + BAND).all(|d| (d..w - d).all(|i| !seen(i, d) && !seen(i, h - 1 - d) && !seen(d, i) && !seen(w - 1 - d, i)));
    empty && edge(&seen) && edge(&|i, d| seen(i, h - 1 - d)) && edge(&|i, d| seen(d, i)) && edge(&|i, d| seen(w - 1 - d, i))
}

/// Icon of a live top-level window: `WM_GETICON(ICON_BIG)` → `ICON_SMALL2` → class icons.
/// These HICONs are borrowed, so they are `CopyIcon`'d and only the copy is destroyed.
/// Uses a 50 ms `SendMessageTimeoutW`; call only off the UI thread (the icon thread).
pub fn extract_hwnd_icon_bgra(hwnd: isize) -> Option<RawIcon> {
    if hwnd == 0 {
        return None;
    }
    let h = HWND(hwnd as *mut _);
    // SAFETY: `IsWindow` tolerates any value; message send is time-bounded.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return None;
        }
        for which in [ICON_BIG, ICON_SMALL2] {
            let mut out = 0usize;
            let ok = SendMessageTimeoutW(
                h,
                WM_GETICON,
                WPARAM(which as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                HWND_ICON_TIMEOUT_MS,
                Some(&mut out),
            );
            if ok.0 != 0 && out != 0 {
                if let Some(icon) = copy_borrowed_icon_bgra(HICON(out as *mut _)) {
                    return Some(icon);
                }
            }
        }
        for idx in [GCLP_HICON, GCLP_HICONSM] {
            let raw = GetClassLongPtrW(h, idx);
            if raw != 0 {
                if let Some(icon) = copy_borrowed_icon_bgra(HICON(raw as *mut _)) {
                    return Some(icon);
                }
            }
        }
    }
    None
}

/// Converts a borrowed HICON (never destroyed) by converting a private `CopyIcon` copy.
///
/// # Safety
/// `hicon` must be a valid icon handle for the duration of the call.
pub unsafe fn copy_borrowed_icon_bgra(hicon: HICON) -> Option<RawIcon> {
    if hicon.is_invalid() {
        return None;
    }
    let copy = OwnedIcon(CopyIcon(hicon).ok()?);
    hicon_to_bgra(copy.0)
}

unsafe fn hicon_to_bgra(hicon: HICON) -> Option<RawIcon> {
    let mut ii = ICONINFO::default();
    if GetIconInfo(hicon, &mut ii).is_err() {
        return None;
    }
    let ii = OwnedIconInfo(ii);
    if !ii.0.hbmColor.is_invalid() {
        return hbitmap_to_bgra(ii.0.hbmColor);
    }
    if ii.0.hbmMask.is_invalid() {
        return None;
    }
    // Monochrome icon: mask bitmap is AND over XOR stacked vertically; take the top half.
    let (w, h) = bitmap_size(ii.0.hbmMask)?;
    let mut buf = dib_bits(ii.0.hbmMask, w, (h / 2).max(1))?;
    premultiply_or_opaque(&mut buf);
    Some((w, (h / 2).max(1), buf))
}

unsafe fn bitmap_size(bmp: HBITMAP) -> Option<(u32, u32)> {
    let mut bm = BITMAP::default();
    if GetObjectW(bmp.into(), std::mem::size_of::<BITMAP>() as i32, Some((&raw mut bm).cast())) == 0 {
        return None;
    }
    Some((bm.bmWidth.max(1) as u32, bm.bmHeight.unsigned_abs().max(1)))
}

unsafe fn dib_bits(bmp: HBITMAP, w: u32, h: u32) -> Option<Vec<u8>> {
    let screen = GetDC(None);
    let dc = CreateCompatibleDC(Some(screen));
    let _ = ReleaseDC(None, screen);
    if dc.is_invalid() {
        return None;
    }
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    let lines = GetDIBits(dc, bmp, 0, h, Some(buf.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS);
    let _ = DeleteDC(dc);
    (lines != 0).then_some(buf)
}

/// Reads any (DIB or DDB) bitmap as top-down BGRA and premultiplies its straight alpha exactly
/// once. Bitmaps with an all-zero alpha channel are legacy RGB icons and become opaque.
///
/// # Safety
/// `hbmp` must be a valid bitmap handle not selected into any DC.
pub unsafe fn hbitmap_to_bgra(hbmp: HBITMAP) -> Option<RawIcon> {
    if hbmp.is_invalid() {
        return None;
    }
    let (w, h) = bitmap_size(hbmp)?;
    let mut buf = dib_bits(hbmp, w, h)?;
    premultiply_or_opaque(&mut buf);
    Some((w, h, buf))
}

/// Straight → premultiplied BGRA in place; an all-zero alpha channel means "no alpha": any
/// non-black pixel becomes opaque.
pub fn premultiply_or_opaque(buf: &mut [u8]) {
    let has_alpha = buf.chunks_exact(4).any(|px| px[3] != 0);
    for px in buf.chunks_exact_mut(4) {
        if !has_alpha {
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                px[3] = 0xFF;
            }
        } else {
            let a = u16::from(px[3]);
            px[0] = ((u16::from(px[0]) * a + 127) / 255) as u8;
            px[1] = ((u16::from(px[1]) * a + 127) / 255) as u8;
            px[2] = ((u16::from(px[2]) * a + 127) / 255) as u8;
        }
    }
}

/// Vector AetherShell brand mark centred in `rect`: three nested G2 squircles (a framed outer
/// squircle, a translucent mid layer and a solid core), all in `color` (pass a palette token).
///
/// Built only from rounded rects with `radius <= 0.4 * min(w, h)`; no ellipses or arcs. Sizes
/// are snapped to whole DIPs so the mark stays crisp at bar sizes (12-24 DIP).
pub fn draw_aether_mark<A>(c: &mut crate::scene::Canvas<A>, rect: crate::scene::Rect, color: u32) {
    use crate::scene::Rect;
    if !(rect.x.is_finite() && rect.y.is_finite() && rect.w.is_finite() && rect.h.is_finite()) {
        return;
    }
    let side = rect.w.min(rect.h).floor();
    if side < 4.0 {
        return;
    }
    let square = |s: f32| {
        let s = s.round().max(1.0);
        Rect::new((rect.x + (rect.w - s) * 0.5).round(), (rect.y + (rect.h - s) * 0.5).round(), s, s)
    };
    let frame_w = (side * 0.11).round().max(1.0);
    // Strokes are centred on their rect, so inset by half the width to stay inside `rect`.
    let frame = square(side).inset(frame_w * 0.5, frame_w * 0.5);
    c.stroke(frame, frame.w * 0.32, color, frame_w);
    let mid = square(side * 0.62);
    let mid_alpha = ((color & 0xFF) * 0x50 / 0xFF) as u8;
    c.fill(mid, mid.w * 0.26, aether_types::ThemePalette::with_alpha(color, mid_alpha));
    let core = square(side * 0.34);
    c.fill(core, core.w * 0.2, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aether_mark_is_nested_squircles_without_circles() {
        use crate::scene::{Canvas, Cmd, Rect};
        let tokens = aether_types::DesignTokens::from_config(&aether_types::Config::default());
        for size in [12.0, 16.0, 18.0, 24.0, 33.3, 64.0] {
            let mut c: Canvas<u32> = Canvas::new(tokens.clone(), None);
            let rect = Rect::new(3.0, 5.0, size + 10.0, size);
            let accent = c.pal.accent;
            draw_aether_mark(&mut c, rect, accent);
            assert_eq!(c.cmds.len(), 3, "frame + mid + core");
            let mut prev = f32::INFINITY;
            for cmd in &c.cmds {
                let (r, radius) = match cmd {
                    Cmd::FillRect { rect, radius, .. } | Cmd::StrokeRect { rect, radius, .. } => (*rect, *radius),
                    other => panic!("unexpected {other:?}"),
                };
                assert!(radius <= 0.4 * r.w.min(r.h) + 1e-3, "circular at {size}: {cmd:?}");
                assert!(r.w < prev && (r.w - r.h).abs() < 1e-3, "nested squares shrink inward");
                assert!(r.x >= rect.x - 1.0 && r.right() <= rect.right() + 1.0);
                assert!(r.y >= rect.y - 1.0 && r.bottom() <= rect.bottom() + 1.0);
                prev = r.w;
            }
            assert!(matches!(c.cmds[2], Cmd::FillRect { color, .. } if color == accent));
        }
        let mut c: Canvas<u32> = Canvas::new(tokens, None);
        draw_aether_mark(&mut c, Rect::new(0.0, 0.0, 2.0, 20.0), 1);
        draw_aether_mark(&mut c, Rect::new(0.0, 0.0, f32::NAN, 20.0), 1);
        assert!(c.cmds.is_empty());
    }

    const NOTEPAD: &str = r"C:\Windows\System32\notepad.exe";

    /// Shell icon APIs expect COM on the calling thread (the UI thread has `OleInitialize`).
    struct ComGuard(bool);
    impl ComGuard {
        fn sta() -> Self {
            // SAFETY: balanced in `Drop` on the same thread.
            Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: paired with a successful `CoInitializeEx`.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn wait_drain(store: &mut IconStore, until: Duration) {
        let end = Instant::now() + until;
        while store.pending_count() > 0 && Instant::now() < end {
            store.drain();
            std::thread::sleep(Duration::from_millis(10));
        }
        store.drain();
    }

    #[test]
    fn icon_store_extracts_windows_notepad_without_leaking() {
        let _com = ComGuard::sta();
        let mut store = IconStore::new();
        let first = store.get_or_extract(NOTEPAD).expect("notepad.exe icon");
        assert!(first.width >= 16 && first.height >= 16);
        assert_eq!(first.bgra.len(), (first.width * first.height * 4) as usize);
        assert!(first.id > ICON_ID_BASE);
        let second = store.get_or_extract(NOTEPAD).expect("cached icon");
        assert_eq!(first.id, second.id);
    }

    #[test]
    fn default_matches_new_id_base() {
        let _com = ComGuard::sta();
        let mut store = IconStore::default();
        let icon = store.get_or_extract(NOTEPAD).expect("icon");
        assert_eq!(icon.id, ICON_ID_BASE + 1);
    }

    #[test]
    fn px_bucket_rounds_up_and_caps() {
        assert_eq!(px_bucket(1), 32);
        assert_eq!(px_bucket(32), 32);
        assert_eq!(px_bucket(33), 48);
        assert_eq!(px_bucket(66), 96);
        assert_eq!(px_bucket(500), 128);
    }

    #[test]
    fn premultiply_once_and_legacy_opaque() {
        let mut px = vec![200, 100, 50, 128];
        premultiply_or_opaque(&mut px);
        assert_eq!(px, vec![100, 50, 25, 128]);
        let mut legacy = vec![10, 20, 30, 0, 0, 0, 0, 0];
        premultiply_or_opaque(&mut legacy);
        assert_eq!(legacy, vec![10, 20, 30, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn shell_item_extracts_exact_size_on_sta() {
        let _com = ComGuard::sta();
        let icon = extract_shell_item(NOTEPAD, 64).expect("shell item icon");
        assert_eq!((icon.0, icon.1), (64, 64));
        assert!(icon.2.chunks_exact(4).any(|p| p[3] == 255));
        // Premultiplied invariant: no channel exceeds alpha.
        assert!(icon.2.chunks_exact(4).all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
    }

    #[test]
    fn only_a_small_icon_in_the_shells_frame_counts_as_framed() {
        let icon = |on: &dyn Fn(usize, usize) -> bool| -> RawIcon {
            (64, 64, (0..64 * 64).flat_map(|i| [0, 0, 0, if on(i % 64, i / 64) { 90 } else { 0 }]).collect())
        };
        let middle = |x: usize, y: usize| (8..56).contains(&x) && (8..56).contains(&y);
        let edge = |x: usize, y: usize| x == 0 || y == 0 || x == 63 || y == 63;
        assert!(framed(&icon(&|x, y| middle(x, y) || edge(x, y))));
        assert!(!framed(&icon(&middle)), "a small logo without a frame");
        assert!(!framed(&icon(&|_, _| true)), "a full square");
        assert!(!framed(&icon(&|x, y| x < 4 || y < 4 || x > 59 || y > 59)), "a bold outline");
        assert!(!framed(&icon(&|x, y| middle(x, y) || y == 0)), "one line");
    }

    #[test]
    fn async_request_becomes_ready_with_dedupe() {
        let mut store = IconStore::with_worker(IconWorker::spawn(EXTRACT_TIMEOUT));
        assert!(store.request(NOTEPAD, 44, IconSource::Path(NOTEPAD.into())).is_none());
        assert!(matches!(store.slot(NOTEPAD, 44), Some(Slot::Pending)));
        // Second miss while pending must not queue again.
        assert!(store.request(NOTEPAD, 44, IconSource::Path(NOTEPAD.into())).is_none());
        assert_eq!(store.pending_count(), 1);
        wait_drain(&mut store, Duration::from_secs(10));
        let icon = store.request(NOTEPAD, 44, IconSource::Path(NOTEPAD.into())).expect("ready");
        assert_eq!((icon.width, icon.height), (48, 48));
        assert!(icon.id > ICON_ID_BASE);
    }

    #[test]
    fn failure_is_cached_with_retry_window() {
        let mut store = IconStore::with_worker(IconWorker::spawn(EXTRACT_TIMEOUT));
        let bogus = r"Z:\definitely\missing\nothing.exe";
        store.request(bogus, 32, IconSource::ShellItem(bogus.into()));
        wait_drain(&mut store, Duration::from_secs(10));
        assert!(matches!(store.slot(bogus, 32), Some(Slot::Failed(_))));
        assert!(store.request(bogus, 32, IconSource::ShellItem(bogus.into())).is_none());
        assert_eq!(store.pending_count(), 0, "failed slot must not requeue before retry");
    }

    #[test]
    fn watchdog_abandons_hung_item_and_recovers() {
        let mut store = IconStore::with_worker(IconWorker::spawn(Duration::from_millis(200)));
        store.request("hung", 32, IconSource::Sleep(Duration::from_secs(5)));
        store.request(NOTEPAD, 32, IconSource::Path(NOTEPAD.into()));
        let started = Instant::now();
        wait_drain(&mut store, Duration::from_secs(4));
        assert!(started.elapsed() < Duration::from_secs(4), "hung item stalled the queue");
        assert!(matches!(store.slot("hung", 32), Some(Slot::Failed(_))));
        assert!(matches!(store.slot(NOTEPAD, 32), Some(Slot::Ready(_))));
    }

    #[test]
    fn custom_source_runs_on_worker() {
        let mut store = IconStore::with_worker(IconWorker::spawn(EXTRACT_TIMEOUT));
        store.request("mono", 40, IconSource::Custom(Box::new(|px| Some((px, px, vec![255; (px * px * 4) as usize])))));
        wait_drain(&mut store, Duration::from_secs(5));
        let icon = store.slot("MONO", 40).cloned();
        assert!(matches!(icon, Some(Slot::Ready(ref c)) if c.width == 48));
    }

    #[test]
    fn hwnd_icon_rejects_invalid_window() {
        assert!(extract_hwnd_icon_bgra(0).is_none());
        assert!(extract_hwnd_icon_bgra(0x7FFF_FFF0).is_none());
    }
}
