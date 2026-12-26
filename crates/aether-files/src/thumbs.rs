//! Asynchronous thumbnails for Aether Files and the Aether Photos filmstrip.
//!
//! Two STA worker threads call `IShellItemImageFactory::GetImage` (Explorer's thumbnail cache,
//! covers images and videos) and fall back to the shell file-type icon (`SHGetFileInfoW`) when no
//! thumbnail exists. Output is top-down premultiplied 32bpp BGRA, ready for `Canvas::bitmap`.
//! Results land in a 48 MiB byte-budget LRU keyed `(path, mtime, size, px_bucket)`, so a file
//! that changes gets a new key. Requests carry a generation: bumping it drops every queued job of
//! an older view. No WIC, DXGI or D3D is touched here (PE-import gate).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SIIGBF_RESIZETOFIT, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, PostMessageW, HICON, ICONINFO};

/// LRU byte budget.
pub const CACHE_BUDGET_BYTES: usize = 48 * 1024 * 1024;
/// STA worker threads.
pub const WORKERS: usize = 2;
/// Requested edges are rounded up to one of these (capped at the largest).
pub const PX_BUCKETS: [u32; 9] = [32, 48, 64, 96, 128, 192, 256, 384, 512];
/// Queued (not started) jobs beyond this drop the oldest.
pub const MAX_QUEUED: usize = 1024;
/// Idle duration after which a thumbnail worker exits cleanly and releases its STA COM apartment.
const WORKER_IDLE_EXIT: Duration = Duration::from_secs(20);

/// Round a requested edge in device pixels up to the nearest [`PX_BUCKETS`] entry.
pub fn px_bucket(px: u32) -> u32 {
    PX_BUCKETS.iter().copied().find(|&b| b >= px).unwrap_or(PX_BUCKETS[PX_BUCKETS.len() - 1])
}

/// Cache key: a changed file (mtime or size) is a different key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    /// Raw `FILETIME` of the last write (as in [`crate::listing::Entry::mtime_100ns`]).
    pub mtime: u64,
    pub size: u64,
    pub px_bucket: u32,
}

impl ThumbKey {
    /// Key for a thumbnail at most `px` device pixels on its long edge (quantized).
    pub fn new(path: impl Into<PathBuf>, mtime: u64, size: u64, px: u32) -> Self {
        Self { path: path.into(), mtime, size, px_bucket: px_bucket(px) }
    }
}

/// A decoded thumbnail: top-down premultiplied BGRA, at most `px_bucket` on each edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
    /// `true` when this is the file-type icon, not a content thumbnail.
    pub is_icon: bool,
}

impl Thumb {
    pub fn bytes(&self) -> usize {
        self.bgra.len()
    }
}

struct Slot {
    thumb: Thumb,
    stamp: u64,
}

/// Byte-budget LRU of thumbnails.
pub struct ThumbCache {
    map: HashMap<ThumbKey, Slot>,
    order: BTreeMap<u64, ThumbKey>,
    bytes: usize,
    budget: usize,
    clock: u64,
}

impl Default for ThumbCache {
    fn default() -> Self {
        Self::with_budget(CACHE_BUDGET_BYTES)
    }
}

impl ThumbCache {
    pub fn with_budget(budget: usize) -> Self {
        Self { map: HashMap::new(), order: BTreeMap::new(), bytes: 0, budget, clock: 0 }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn budget(&self) -> usize {
        self.budget
    }

    pub fn contains(&self, k: &ThumbKey) -> bool {
        self.map.contains_key(k)
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Returns a hit and marks it most recently used.
    pub fn get(&mut self, k: &ThumbKey) -> Option<Thumb> {
        let stamp = self.tick();
        let slot = self.map.get_mut(k)?;
        self.order.remove(&slot.stamp);
        slot.stamp = stamp;
        self.order.insert(stamp, k.clone());
        Some(slot.thumb.clone())
    }

    /// Inserts (or replaces) `k`, evicting least recently used entries to stay within budget.
    /// A thumbnail larger than the whole budget is not cached; returns whether it was stored.
    pub fn insert(&mut self, k: ThumbKey, thumb: Thumb) -> bool {
        self.remove(&k);
        let need = thumb.bytes();
        if need > self.budget {
            return false;
        }
        while self.bytes + need > self.budget {
            let Some((_, oldest)) = self.order.pop_first() else { break };
            if let Some(old) = self.map.remove(&oldest) {
                self.bytes -= old.thumb.bytes();
            }
        }
        let stamp = self.tick();
        self.bytes += need;
        self.order.insert(stamp, k.clone());
        self.map.insert(k, Slot { thumb, stamp });
        true
    }

    pub fn remove(&mut self, k: &ThumbKey) -> Option<Thumb> {
        let slot = self.map.remove(k)?;
        self.order.remove(&slot.stamp);
        self.bytes -= slot.thumb.bytes();
        Some(slot.thumb)
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }
}

/// A finished job (`thumb == None` when neither a thumbnail nor an icon could be made).
#[derive(Debug, Clone)]
pub struct ThumbResult {
    pub key: ThumbKey,
    pub gen: u64,
    pub thumb: Option<Thumb>,
}

/// Window woken after every result: `(raw HWND, msg)`; `wparam` is the job's generation.
pub type ThumbNotify = (isize, u32);

struct Job {
    key: ThumbKey,
    gen: u64,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    queued: HashSet<ThumbKey>,
    in_flight: HashSet<ThumbKey>,
    active_workers: usize,
    next_worker_id: u64,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    cache: Mutex<ThumbCache>,
    gen: AtomicU64,
    shutdown: AtomicBool,
    notify: Option<ThumbNotify>,
    idle_exit: Duration,
}

/// Thumbnail service: up to [`WORKERS`] lazy, idle-exiting STA threads, a shared LRU and a bounded
/// result channel.
pub struct ThumbService {
    shared: Arc<Shared>,
    tx: SyncSender<ThumbResult>,
    rx: Receiver<ThumbResult>,
}

impl ThumbService {
    /// Creates a lazy thumbnail service (0 threads until the first request). `notify` is posted
    /// after every result.
    pub fn new(notify: Option<ThumbNotify>) -> Self {
        Self::with_budget(notify, CACHE_BUDGET_BYTES)
    }

    pub fn with_budget(notify: Option<ThumbNotify>, budget: usize) -> Self {
        Self::with_budget_and_idle(notify, budget, WORKER_IDLE_EXIT)
    }

    fn with_budget_and_idle(notify: Option<ThumbNotify>, budget: usize, idle_exit: Duration) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            ready: Condvar::new(),
            cache: Mutex::new(ThumbCache::with_budget(budget)),
            gen: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            notify,
            idle_exit,
        });
        let (tx, rx) = mpsc::sync_channel(MAX_QUEUED);
        Self { shared, tx, rx }
    }

    /// Number of currently live STA worker threads (0 at rest).
    pub fn active_workers(&self) -> usize {
        self.shared.queue.lock().active_workers
    }

    fn maybe_spawn_worker(&self, q: &mut Queue) {
        if self.shared.shutdown.load(Ordering::Acquire) || q.active_workers >= WORKERS {
            return;
        }
        // Only spawn an additional worker when backlog exceeds idle capacity.
        let busy = q.in_flight.len();
        let wanted = (busy + q.jobs.len()).min(WORKERS);
        if q.active_workers >= wanted {
            return;
        }
        let id = q.next_worker_id;
        q.next_worker_id = q.next_worker_id.wrapping_add(1);
        q.active_workers += 1;
        let (shared, tx) = (self.shared.clone(), self.tx.clone());
        let ok = std::thread::Builder::new()
            .name(format!("aether-thumbs-{}", id % WORKERS as u64))
            .stack_size(512 * 1024)
            .spawn(move || worker(&shared, &tx))
            .is_ok();
        if !ok {
            q.active_workers = q.active_workers.saturating_sub(1);
        }
    }

    /// Current generation (stamped on new requests).
    pub fn generation(&self) -> u64 {
        self.shared.gen.load(Ordering::Acquire)
    }

    /// Starts a new generation (e.g. a navigation) and drops every queued job of older ones.
    pub fn bump_generation(&self) -> u64 {
        let gen = self.shared.gen.fetch_add(1, Ordering::AcqRel) + 1;
        let mut q = self.shared.queue.lock();
        q.jobs.clear();
        q.queued.clear();
        gen
    }

    /// Cached thumbnail, else queues a job at the current generation and returns `None`.
    pub fn request(&self, path: &Path, mtime: u64, size: u64, px: u32) -> Option<Thumb> {
        let key = ThumbKey::new(path, mtime, size, px);
        if let Some(hit) = self.shared.cache.lock().get(&key) {
            return Some(hit);
        }
        let gen = self.generation();
        let mut q = self.shared.queue.lock();
        if q.in_flight.contains(&key) || !q.queued.insert(key.clone()) {
            return None;
        }
        // Newest first: the rows on screen now matter more than those scrolled past.
        q.jobs.push_front(Job { key, gen });
        if q.jobs.len() > MAX_QUEUED {
            if let Some(old) = q.jobs.pop_back() {
                q.queued.remove(&old.key);
            }
        }
        self.maybe_spawn_worker(&mut q);
        drop(q);
        self.shared.ready.notify_one();
        None
    }

    /// Cache lookup only.
    pub fn cached(&self, path: &Path, mtime: u64, size: u64, px: u32) -> Option<Thumb> {
        self.shared.cache.lock().get(&ThumbKey::new(path, mtime, size, px))
    }

    /// Finished jobs since the last call (results of stale generations included; check `gen`).
    pub fn drain(&self) -> Vec<ThumbResult> {
        self.rx.try_iter().collect()
    }

    pub fn recv_timeout(&self, d: std::time::Duration) -> Option<ThumbResult> {
        self.rx.recv_timeout(d).ok()
    }

    pub fn cache_bytes(&self) -> usize {
        self.shared.cache.lock().bytes()
    }

    pub fn clear_cache(&self) {
        self.shared.cache.lock().clear();
    }
}

impl Drop for ThumbService {
    fn drop(&mut self) {
        // Workers may be inside a slow shell extension: signal and detach, never join on the UI thread.
        self.shared.shutdown.store(true, Ordering::Release);
        self.shared.queue.lock().jobs.clear();
        self.shared.ready.notify_all();
    }
}

/// RAII STA for a worker thread (`S_FALSE` is balanced too; `RPC_E_CHANGED_MODE` is not).
struct Sta(bool);

impl Sta {
    fn enter() -> Self {
        // SAFETY: per-thread COM init, balanced in Drop only on success.
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok())
    }
}

impl Drop for Sta {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn worker(shared: &Shared, tx: &SyncSender<ThumbResult>) {
    let _sta = Sta::enter();
    loop {
        let job = {
            let mut q = shared.queue.lock();
            loop {
                if shared.shutdown.load(Ordering::Acquire) {
                    q.active_workers = q.active_workers.saturating_sub(1);
                    return;
                }
                if let Some(job) = q.jobs.pop_front() {
                    q.queued.remove(&job.key);
                    if job.gen != shared.gen.load(Ordering::Acquire) {
                        continue;
                    }
                    q.in_flight.insert(job.key.clone());
                    break job;
                }
                if shared.ready.wait_for(&mut q, shared.idle_exit).timed_out()
                    && q.jobs.is_empty()
                {
                    q.active_workers = q.active_workers.saturating_sub(1);
                    return;
                }
            }
        };
        let thumb = make_thumb(&job.key.path, job.key.px_bucket);
        if let Some(t) = &thumb {
            shared.cache.lock().insert(job.key.clone(), t.clone());
        }
        shared.queue.lock().in_flight.remove(&job.key);
        let gen = job.gen;
        match tx.try_send(ThumbResult { key: job.key, gen, thumb }) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                let mut q = shared.queue.lock();
                q.active_workers = q.active_workers.saturating_sub(1);
                return;
            }
        }
        if let Some((hwnd, msg)) = shared.notify {
            // SAFETY: posting to a caller-supplied window; a stale handle only fails.
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(gen as usize), LPARAM(0));
            }
        }
    }
}

/// Content thumbnail at most `px × px`, else the file-type icon. Needs COM on this thread.
pub fn make_thumb(path: &Path, px: u32) -> Option<Thumb> {
    // A picture of a file that is only in the cloud would download it.
    let picture = if in_cloud(path) { None } else { shell_image(path, px, false) };
    picture.or_else(|| shell_image(path, px, true)).or_else(|| file_icon(path))
}

/// Whether the content of `path` is not on this PC (an online-only OneDrive file).
fn in_cloud(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0)
}

/// Content thumbnail of `path`, never an icon.
pub fn shell_thumbnail(path: &Path, px: u32) -> Option<Thumb> {
    shell_image(path, px, false)
}

/// `IShellItemImageFactory::GetImage`: the content thumbnail, or the file-type icon at that size.
fn shell_image(path: &Path, px: u32, icon: bool) -> Option<Thumb> {
    let what = if icon { SIIGBF_ICONONLY } else { SIIGBF_THUMBNAILONLY };
    let px = px.clamp(16, 1024) as i32;
    let wide = HSTRING::from(path.as_os_str());
    // SAFETY: COM calls with valid arguments on a COM-initialised thread; the HBITMAP is owned
    // here and deleted after conversion.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&wide, None::<&IBindCtx>).ok()?;
        let hbmp = factory.GetImage(SIZE { cx: px, cy: px }, what | SIIGBF_RESIZETOFIT).ok()?;
        let out = hbitmap_bgra(hbmp);
        let _ = DeleteObject(hbmp.into());
        let (width, height, bgra) = out?;
        Some(Thumb { width, height, bgra: bgra.into(), is_icon: icon })
    }
}

/// Shell file-type icon (`SHGetFileInfoW(SHGFI_ICON | SHGFI_LARGEICON)`) as BGRA.
pub fn file_icon(path: &Path) -> Option<Thumb> {
    let wide: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    };
    // Concurrent SHGFI_ICON calls can report success with a NULL icon: serialize (bounded) and retry once.
    static SHGFI_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SHGFI_LOCK.try_lock_for(std::time::Duration::from_millis(250));
    for _ in 0..2 {
        let mut sfi = SHFILEINFOW::default();
        // SAFETY: NUL-terminated path and a valid out-struct; the returned HICON is destroyed below.
        unsafe {
            let ok = SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_ATTRIBUTE_NORMAL,
                Some(&mut sfi),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            );
            if ok == 0 {
                return None;
            }
            if !sfi.hIcon.is_invalid() {
                let out = hicon_bgra(sfi.hIcon);
                let _ = DestroyIcon(sfi.hIcon);
                let (width, height, bgra) = out?;
                return Some(Thumb { width, height, bgra: bgra.into(), is_icon: true });
            }
        }
    }
    None
}

/// # Safety
/// `hicon` must be a valid icon handle (not destroyed here).
unsafe fn hicon_bgra(hicon: HICON) -> Option<(u32, u32, Vec<u8>)> {
    let mut ii = ICONINFO::default();
    GetIconInfo(hicon, &mut ii).ok()?;
    // GetIconInfo hands ownership of both bitmaps to the caller.
    let out = if !ii.hbmColor.is_invalid() { hbitmap_bgra(ii.hbmColor) } else { None };
    if !ii.hbmColor.is_invalid() {
        let _ = DeleteObject(ii.hbmColor.into());
    }
    if !ii.hbmMask.is_invalid() {
        let _ = DeleteObject(ii.hbmMask.into());
    }
    out
}

/// Top-down premultiplied BGRA of `hbmp`.
///
/// # Safety
/// `hbmp` must be a valid bitmap handle not selected into any DC.
unsafe fn hbitmap_bgra(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bm = BITMAP::default();
    if GetObjectW(hbmp.into(), size_of::<BITMAP>() as i32, Some((&raw mut bm).cast())) == 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth.max(1) as u32, bm.bmHeight.unsigned_abs().max(1));
    let screen = GetDC(None);
    let dc = CreateCompatibleDC(Some(screen));
    let _ = ReleaseDC(None, screen);
    if dc.is_invalid() {
        return None;
    }
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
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
    let lines = GetDIBits(dc, hbmp, 0, h, Some(buf.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS);
    let _ = DeleteDC(dc);
    if lines == 0 {
        return None;
    }
    premultiply_or_opaque(&mut buf);
    Some((w, h, buf))
}

/// Straight → premultiplied BGRA in place; an all-zero alpha channel means an opaque RGB bitmap.
pub fn premultiply_or_opaque(buf: &mut [u8]) {
    let has_alpha = buf.chunks_exact(4).any(|px| px[3] != 0);
    for px in buf.chunks_exact_mut(4) {
        if has_alpha {
            let a = u16::from(px[3]);
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        } else {
            px[3] = 0xFF;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn thumb(bytes: usize) -> Thumb {
        Thumb { width: 1, height: (bytes / 4) as u32, bgra: vec![0u8; bytes].into(), is_icon: false }
    }

    #[test]
    fn px_bucket_quantizes_up_and_caps() {
        assert_eq!(px_bucket(0), 32);
        assert_eq!(px_bucket(32), 32);
        assert_eq!(px_bucket(33), 48);
        assert_eq!(px_bucket(100), 128);
        assert_eq!(px_bucket(257), 384);
        assert_eq!(px_bucket(512), 512);
        assert_eq!(px_bucket(4000), 512);
    }

    #[test]
    fn cache_key_equality() {
        let a = ThumbKey::new(r"C:\p\a.jpg", 10, 100, 90);
        assert_eq!(a, ThumbKey::new(r"C:\p\a.jpg", 10, 100, 96), "same bucket");
        assert_eq!(a.px_bucket, 96);
        assert_ne!(a, ThumbKey::new(r"C:\p\a.jpg", 11, 100, 96), "mtime");
        assert_ne!(a, ThumbKey::new(r"C:\p\a.jpg", 10, 101, 96), "size");
        assert_ne!(a, ThumbKey::new(r"C:\p\a.jpg", 10, 100, 97), "bucket");
        assert_ne!(a, ThumbKey::new(r"C:\p\b.jpg", 10, 100, 96), "path");
        let set: HashSet<_> = [a.clone(), ThumbKey::new(r"C:\p\a.jpg", 10, 100, 96)].into_iter().collect();
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn cache_insert_and_get() {
        let mut c = ThumbCache::default();
        assert_eq!(c.budget(), 48 * 1024 * 1024);
        let k = ThumbKey::new(r"C:\a.png", 1, 2, 64);
        assert!(c.insert(k.clone(), thumb(64 * 64 * 4)));
        assert_eq!(c.get(&k).map(|t| t.bytes()), Some(16_384));
        assert_eq!(c.bytes(), 16_384);
        // Replacing the same key does not double-count.
        assert!(c.insert(k.clone(), thumb(1024)));
        assert_eq!((c.len(), c.bytes()), (1, 1024));
        assert_eq!(c.remove(&k).map(|t| t.bytes()), Some(1024));
        assert!(c.is_empty() && c.bytes() == 0);
        assert!(c.get(&k).is_none());
    }

    #[test]
    fn lru_evicts_oldest_within_48_mib() {
        let mut c = ThumbCache::default();
        let one = 512 * 512 * 4; // 1 MiB
        let key = |i: u32| ThumbKey::new(format!(r"C:\f{i}.jpg"), 0, 0, 512);
        for i in 0..48 {
            assert!(c.insert(key(i), thumb(one)));
        }
        assert_eq!((c.len(), c.bytes()), (48, CACHE_BUDGET_BYTES));
        // Touch #0 so #1 becomes the least recently used.
        assert!(c.get(&key(0)).is_some());
        assert!(c.insert(key(48), thumb(one)));
        assert!(c.contains(&key(0)) && !c.contains(&key(1)) && c.contains(&key(48)));
        assert!(c.bytes() <= CACHE_BUDGET_BYTES);
        // A 3 MiB insert evicts the next three oldest.
        assert!(c.insert(key(99), thumb(3 * one)));
        assert!(!c.contains(&key(2)) && !c.contains(&key(3)) && !c.contains(&key(4)) && c.contains(&key(5)));
        assert_eq!(c.bytes(), CACHE_BUDGET_BYTES);
        // Larger than the whole budget: refused, nothing evicted.
        let before = c.len();
        assert!(!c.insert(key(100), thumb(CACHE_BUDGET_BYTES + 4)));
        assert_eq!(c.len(), before);
    }

    #[test]
    fn premultiply_rules() {
        let mut opaque = vec![10, 20, 30, 0, 0, 0, 0, 0];
        premultiply_or_opaque(&mut opaque);
        assert_eq!(opaque, [10, 20, 30, 255, 0, 0, 0, 255]);
        let mut half = vec![200, 100, 50, 128];
        premultiply_or_opaque(&mut half);
        assert_eq!(half, [100, 50, 25, 128]);
    }

    #[test]
    fn service_produces_a_thumb_or_icon_and_caches_it() {
        let dir = std::env::temp_dir().join(format!("aether-thumbs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        let svc = ThumbService::new(None);
        let gen = svc.bump_generation();
        assert_eq!(svc.request(&file, 1, 5, 48), None);
        assert_eq!(svc.request(&file, 1, 5, 48), None, "deduped while queued or in flight");
        let res = svc.recv_timeout(Duration::from_secs(20)).expect("thumb result");
        assert_eq!((res.gen, &res.key), (gen, &ThumbKey::new(&file, 1, 5, 48)));
        if let Some(t) = &res.thumb {
            assert_eq!(t.bytes(), (t.width * t.height * 4) as usize);
            assert_eq!(svc.cached(&file, 1, 5, 48).as_ref(), Some(t));
            assert_eq!(svc.request(&file, 1, 5, 48).as_ref(), Some(t));
        }
        // Stale generations are dropped before work.
        let _ = svc.request(&dir.join("other.txt"), 1, 1, 48);
        svc.bump_generation();
        drop(svc);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn service_is_lazy_and_idle_exits_cleanly() {
        let dir = std::env::temp_dir().join(format!("aether-thumbs-idle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("one.txt");
        let f2 = dir.join("two.txt");
        std::fs::write(&f1, b"a").unwrap();
        std::fs::write(&f2, b"b").unwrap();

        let svc = ThumbService::with_budget_and_idle(None, CACHE_BUDGET_BYTES, Duration::from_millis(80));
        assert_eq!(svc.active_workers(), 0, "no threads at construction");
        assert_eq!(svc.request(&f1, 1, 1, 48), None);
        let _ = svc.recv_timeout(Duration::from_secs(15)).expect("first thumb");
        // Wait for the worker to idle-exit and release its STA apartment.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while svc.active_workers() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(svc.active_workers(), 0, "worker must exit after idle timeout");
        // A later request spawns cleanly again.
        assert_eq!(svc.request(&f2, 2, 1, 48), None);
        let res = svc.recv_timeout(Duration::from_secs(15)).expect("second thumb after respawn");
        assert_eq!(res.key, ThumbKey::new(&f2, 2, 1, 48));
        drop(svc);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
