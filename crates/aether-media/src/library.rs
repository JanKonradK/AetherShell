//! Media index across Screenshots, OBS output and Downloads, with an LRU thumbnail cache.
//!
//! Scans reuse the `FindNextFileW` data behind `DirEntry::metadata()` / `DirEntry::file_type()`,
//! so listing a folder costs no per-file open (no `CreateFile` + query + close through the AV
//! minifilter). Recording / replay thumbnails come from `IShellItemImageFactory`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use aether_types::{MediaConfig, MediaItem, MediaKind};
use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IBindCtx, COINIT_MULTITHREADED};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_RESIZETOFIT,
    SIIGBF_THUMBNAILONLY,
};

use crate::convert::decode_bgra_fit;
use crate::metadata::{probe_media, MediaMeta};

pub const THUMB_W: u32 = 320;
pub const THUMB_H: u32 = 180;
/// OBS's default replay-buffer filename prefix.
pub const DEFAULT_REPLAY_PREFIX: &str = "Replay";
/// Newest items kept in the index; older files are simply not listed.
const MAX_ITEMS: usize = 2000;
/// Smallest thumbnail budget regardless of configuration.
const MIN_BUDGET_MB: usize = 4;

const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp"];
const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "mov", "ts", "flv"];
/// Extra shareable types listed from Downloads (no metadata / thumbnail).
const DOWNLOAD_EXTRA_EXTS: &[&str] = &[
    "gif", "webm", "avi", "pdf", "zip", "7z", "rar", "mp3", "wav", "ogg", "flac", "txt",
];

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_image(path: &Path) -> bool {
    IMAGE_EXTS.contains(&ext_of(path).as_str())
}

fn is_video(path: &Path) -> bool {
    VIDEO_EXTS.contains(&ext_of(path).as_str())
}

fn non_empty(s: Option<&str>) -> Option<PathBuf> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Folders the library scans. Built from [`MediaConfig`] or set directly (tests, overrides).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSources {
    pub screenshots: Option<PathBuf>,
    pub obs: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    /// OBS replay filename prefix (`RecRBPrefix`), see `aether_obs::discover_output_dirs`.
    pub replay_prefix: String,
}

impl Default for MediaSources {
    fn default() -> Self {
        Self {
            screenshots: None,
            obs: None,
            downloads: None,
            replay_prefix: DEFAULT_REPLAY_PREFIX.to_string(),
        }
    }
}

impl MediaSources {
    /// OBS falls back to the user's Videos folder and Downloads to the known folder.
    pub fn from_config(cfg: &MediaConfig, screenshots_dir: &str) -> Self {
        Self {
            screenshots: non_empty(Some(screenshots_dir)),
            obs: cfg
                .watch_obs
                .then(|| non_empty(cfg.obs_recordings_dir.as_deref()).or_else(dirs::video_dir))
                .flatten(),
            downloads: cfg
                .watch_downloads
                .then(|| non_empty(cfg.downloads_dir.as_deref()).or_else(dirs::download_dir))
                .flatten(),
            replay_prefix: DEFAULT_REPLAY_PREFIX.to_string(),
        }
    }
}

/// Classify a file found under the OBS output folder: a `<prefix>*` filename or any folder
/// named like `replay` between the OBS root and the file makes it a replay.
pub fn classify_obs_file(obs_root: &Path, path: &Path, replay_prefix: &str) -> MediaKind {
    let prefix = if replay_prefix.trim().is_empty() {
        DEFAULT_REPLAY_PREFIX
    } else {
        replay_prefix.trim()
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let in_replay_dir = path
        .parent()
        .and_then(|p| p.strip_prefix(obs_root).ok())
        .is_some_and(|rel| {
            rel.components().any(|c| {
                c.as_os_str()
                    .to_string_lossy()
                    .to_lowercase()
                    .contains("replay")
            })
        });
    if name.starts_with(&prefix.to_lowercase()) || in_replay_dir {
        MediaKind::ObsReplay
    } else {
        MediaKind::ObsRecording
    }
}

#[derive(Debug, Clone)]
struct Scanned {
    path: PathBuf,
    kind: MediaKind,
    modified: u64,
    size: u64,
}

/// `meta` comes from the directory enumeration (no extra syscall).
fn file_entry(path: PathBuf, meta: &fs::Metadata, kind: MediaKind) -> Option<Scanned> {
    if !meta.is_file() {
        return None;
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some(Scanned {
        path,
        kind,
        modified,
        size: meta.len(),
    })
}

/// One directory listing with metadata from `FindNextFileW` (`DirEntry::metadata` on Windows
/// does not reopen the file).
fn list_dir(dir: &Path) -> Vec<(PathBuf, fs::Metadata)> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.path(), e.metadata().ok()?)))
        .collect()
}

fn is_partial_download(path: &Path) -> bool {
    matches!(
        ext_of(path).as_str(),
        "tmp" | "crdownload" | "part" | "partial"
    )
}

fn scan_sources(src: &MediaSources) -> Vec<Scanned> {
    let mut out = Vec::new();
    if let Some(dir) = &src.screenshots {
        out.extend(
            list_dir(dir)
                .into_iter()
                .filter(|(p, _)| is_image(p))
                .filter_map(|(p, m)| file_entry(p, &m, MediaKind::Screenshot)),
        );
    }
    if let Some(root) = &src.obs {
        // Root plus one level of sub-folders (e.g. `Replays\`).
        let mut files = Vec::new();
        for (p, m) in list_dir(root) {
            if m.file_type().is_dir() {
                files.extend(list_dir(&p));
            } else {
                files.push((p, m));
            }
        }
        out.extend(
            files
                .into_iter()
                .filter(|(p, _)| is_video(p) || is_image(p))
                .filter_map(|(p, m)| {
                    let kind = classify_obs_file(root, &p, &src.replay_prefix);
                    file_entry(p, &m, kind)
                }),
        );
    }
    if let Some(dir) = &src.downloads {
        out.extend(
            list_dir(dir)
                .into_iter()
                .filter(|(p, _)| {
                    !is_partial_download(p)
                        && (is_image(p)
                            || is_video(p)
                            || DOWNLOAD_EXTRA_EXTS.contains(&ext_of(p).as_str()))
                })
                .filter_map(|(p, m)| file_entry(p, &m, MediaKind::Download)),
        );
    }
    out
}

/// Balanced COM initialisation for the shell thumbnailer.
struct ComScope(bool);

impl ComScope {
    fn enter() -> Self {
        // SAFETY: balanced in Drop only when this call initialised COM (S_OK / S_FALSE).
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: paired with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}

/// Explorer's thumbnail for `path` (videos included), aspect-fit inside `max_w × max_h`, as
/// premultiplied top-down BGRA. `None` when the shell has no thumbnail (never an icon).
pub fn shell_thumbnail(path: &Path, max_w: u32, max_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    let _com = ComScope::enter();
    let wide = HSTRING::from(path.as_os_str());
    // SAFETY: COM calls with valid arguments; the HBITMAP is deleted after conversion.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&wide, None::<&IBindCtx>).ok()?;
        let flags = SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY;
        let hbmp = factory.GetImage(SIZE { cx: max_w as i32, cy: max_h as i32 }, flags).ok()?;
        let out = hbitmap_bgra(hbmp);
        let _ = DeleteObject(hbmp.into());
        let (w, h, px) = out?;
        if w <= max_w && h <= max_h {
            return Some((w, h, px));
        }
        let img = image::RgbaImage::from_raw(w, h, px)?;
        let scale = (max_w as f32 / w as f32).min(max_h as f32 / h as f32);
        let nw = ((w as f32 * scale).round() as u32).clamp(1, max_w);
        let nh = ((h as f32 * scale).round() as u32).clamp(1, max_h);
        let small = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
        Some((nw, nh, small.into_raw()))
    }
}

/// Top-down BGRA; an all-zero alpha channel means opaque, else straight alpha is premultiplied.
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
    Some((w, h, buf))
}

/// Stable id: FNV-1a 64 over the lower-cased path.
fn item_id(path: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.to_string_lossy().to_lowercase().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[derive(Debug, Clone)]
struct CachedThumb {
    w: u32,
    h: u32,
    bgra: Arc<[u8]>,
    /// `(modified, size)` of the file the thumbnail was decoded from.
    stamp: (u64, u64),
}

/// LRU of decoded thumbnails bounded by total pixel bytes.
#[derive(Debug)]
struct ThumbCache {
    budget: usize,
    used: usize,
    /// Least recently used first.
    order: VecDeque<String>,
    map: HashMap<String, CachedThumb>,
}

impl ThumbCache {
    fn new(budget: usize) -> Self {
        Self {
            budget,
            used: 0,
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }

    fn touch(&mut self, id: &str) {
        if let Some(i) = self.order.iter().position(|k| k == id) {
            if let Some(k) = self.order.remove(i) {
                self.order.push_back(k);
            }
        }
    }

    fn get(&mut self, id: &str) -> Option<CachedThumb> {
        let hit = self.map.get(id).cloned()?;
        self.touch(id);
        Some(hit)
    }

    fn remove(&mut self, id: &str) -> bool {
        let Some(old) = self.map.remove(id) else {
            return false;
        };
        self.used -= old.bgra.len();
        self.order.retain(|k| k != id);
        true
    }

    /// Evict least recently used entries until `used <= budget`; returns evicted ids.
    fn shrink_to(&mut self, budget: usize) -> Vec<String> {
        let mut evicted = Vec::new();
        while self.used > budget {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(t) = self.map.remove(&oldest) {
                self.used -= t.bgra.len();
            }
            evicted.push(oldest);
        }
        evicted
    }

    /// Insert (replacing any previous entry). Thumbnails larger than the whole budget are not
    /// cached. Returns ids evicted to make room.
    fn insert(&mut self, id: String, thumb: CachedThumb) -> Vec<String> {
        self.remove(&id);
        let len = thumb.bgra.len();
        if len > self.budget {
            return Vec::new();
        }
        let evicted = self.shrink_to(self.budget - len);
        self.used += len;
        self.order.push_back(id.clone());
        self.map.insert(id, thumb);
        evicted
    }
}

/// Unified media item index with a bounded RAM thumbnail cache.
///
/// Item metadata is always kept; only decoded thumbnail pixels are evicted when the budget
/// (`clipboard_max_ram_mb`, min 4 MiB) is exhausted.
#[derive(Debug)]
pub struct MediaLibrary {
    items: Vec<MediaItem>,
    index: HashMap<String, usize>,
    meta_cache: HashMap<String, ((u64, u64), MediaMeta)>,
    thumbs: ThumbCache,
    replay_prefix: String,
}

/// Library shared between the scanning worker and the UI thread.
pub type SharedMediaLibrary = Arc<parking_lot::Mutex<MediaLibrary>>;

impl Default for MediaLibrary {
    fn default() -> Self {
        Self::with_ram_budget(Self::budget_for(&MediaConfig::default()))
    }
}

impl MediaLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wrap a fresh library for cross-thread use.
    pub fn shared(cfg: &MediaConfig) -> SharedMediaLibrary {
        Arc::new(parking_lot::Mutex::new(Self::with_ram_budget(
            Self::budget_for(cfg),
        )))
    }

    /// Library whose thumbnail cache holds at most `bytes` of pixel data.
    pub fn with_ram_budget(bytes: usize) -> Self {
        Self {
            items: Vec::new(),
            index: HashMap::new(),
            meta_cache: HashMap::new(),
            thumbs: ThumbCache::new(bytes),
            replay_prefix: DEFAULT_REPLAY_PREFIX.to_string(),
        }
    }

    /// `clipboard_max_ram_mb.max(4)` MiB.
    pub fn budget_for(cfg: &MediaConfig) -> usize {
        cfg.clipboard_max_ram_mb
            .max(MIN_BUDGET_MB)
            .saturating_mul(1024 * 1024)
    }

    /// Replay-buffer filename prefix reported by OBS (`RecRBPrefix`).
    pub fn set_replay_prefix(&mut self, prefix: &str) {
        self.replay_prefix = prefix.to_string();
    }

    pub fn ram_budget(&self) -> usize {
        self.thumbs.budget
    }

    /// Bytes of decoded thumbnail pixels currently held.
    pub fn thumb_ram_bytes(&self) -> usize {
        self.thumbs.used
    }

    pub fn set_ram_budget(&mut self, bytes: usize) {
        self.thumbs.budget = bytes;
        let evicted = self.thumbs.shrink_to(bytes);
        self.clear_item_thumbs(&evicted);
    }

    /// Rescan the configured sources.
    pub fn refresh(&mut self, cfg: &MediaConfig, screenshots_dir: &str) -> &[MediaItem] {
        self.set_ram_budget(Self::budget_for(cfg));
        let mut sources = MediaSources::from_config(cfg, screenshots_dir);
        sources.replay_prefix.clone_from(&self.replay_prefix);
        self.refresh_sources(&sources)
    }

    /// Rescan explicit sources (newest first, de-duplicated by path, capped).
    pub fn refresh_sources(&mut self, sources: &MediaSources) -> &[MediaItem] {
        let mut seen = HashSet::new();
        let mut scanned: Vec<(String, Scanned)> = scan_sources(sources)
            .into_iter()
            .filter_map(|s| {
                let id = item_id(&s.path);
                seen.insert(id.clone()).then_some((id, s))
            })
            .collect();
        scanned.sort_by(|a, b| {
            b.1.modified
                .cmp(&a.1.modified)
                .then_with(|| a.1.path.cmp(&b.1.path))
        });
        scanned.truncate(MAX_ITEMS);

        let live: HashMap<&str, (u64, u64)> = scanned
            .iter()
            .map(|(id, s)| (id.as_str(), (s.modified, s.size)))
            .collect();
        self.meta_cache
            .retain(|id, (stamp, _)| live.get(id.as_str()) == Some(stamp));
        let stale: Vec<String> = self
            .thumbs
            .map
            .iter()
            .filter(|(id, t)| live.get(id.as_str()) != Some(&t.stamp))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &stale {
            self.thumbs.remove(id);
        }

        let mut items = Vec::with_capacity(scanned.len());
        for (id, s) in scanned {
            let stamp = (s.modified, s.size);
            let meta = match self.meta_cache.get(&id) {
                Some((_, m)) => *m,
                None if is_image(&s.path) || is_video(&s.path) => {
                    let m = probe_media(&s.path, is_video(&s.path));
                    self.meta_cache.insert(id.clone(), (stamp, m));
                    m
                }
                None => MediaMeta::default(),
            };
            let mut item = MediaItem {
                id: id.clone(),
                path: s.path.to_string_lossy().into_owned(),
                name: s
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                kind: s.kind,
                modified_epoch: s.modified,
                size_bytes: s.size,
                width: meta.width,
                height: meta.height,
                duration_ms: meta.duration_ms,
                ..MediaItem::default()
            };
            if let Some(t) = self.thumbs.map.get(&id) {
                item.thumb_width = t.w;
                item.thumb_height = t.h;
                item.thumb_bgra = t.bgra.clone();
            }
            items.push(item);
        }
        self.index = items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id.clone(), i))
            .collect();
        self.items = items;
        &self.items
    }

    pub fn items(&self) -> &[MediaItem] {
        &self.items
    }

    pub fn item(&self, id: &str) -> Option<&MediaItem> {
        self.index.get(id).map(|i| &self.items[*i])
    }

    fn clear_item_thumbs(&mut self, ids: &[String]) {
        for id in ids {
            if let Some(&i) = self.index.get(id) {
                let it = &mut self.items[i];
                it.thumb_width = 0;
                it.thumb_height = 0;
                it.thumb_bgra = Arc::from([]);
            }
        }
    }

    /// Store a thumbnail produced elsewhere (e.g. by the sandboxed worker or a shell video
    /// thumbnailer). Returns `false` for unknown ids or malformed pixel buffers.
    pub fn insert_thumbnail(&mut self, id: &str, w: u32, h: u32, bgra: Arc<[u8]>) -> bool {
        let Some(&i) = self.index.get(id) else {
            return false;
        };
        if w == 0 || h == 0 || bgra.len() as u64 != u64::from(w) * u64::from(h) * 4 {
            return false;
        }
        let it = &self.items[i];
        let thumb = CachedThumb {
            w,
            h,
            bgra: bgra.clone(),
            stamp: (it.modified_epoch, it.size_bytes),
        };
        let evicted = self.thumbs.insert(id.to_string(), thumb);
        self.clear_item_thumbs(&evicted);
        if self.thumbs.map.contains_key(id) {
            let it = &mut self.items[i];
            it.thumb_width = w;
            it.thumb_height = h;
            it.thumb_bgra = bgra;
        }
        true
    }

    /// Cached 320×180-fit premultiplied BGRA thumbnail, decoding images in-process and asking
    /// the shell (`IShellItemImageFactory`) for recordings / replays on a miss. Other files
    /// return `None` unless a thumbnail was inserted for them.
    pub fn thumbnail(&mut self, id: &str) -> Option<(u32, u32, Arc<[u8]>)> {
        if let Some(t) = self.thumbs.get(id) {
            return Some((t.w, t.h, t.bgra));
        }
        let path = PathBuf::from(&self.item(id)?.path);
        let (w, h, px) = if is_image(&path) {
            decode_bgra_fit(&path, THUMB_W, THUMB_H).ok()?
        } else if is_video(&path) {
            shell_thumbnail(&path, THUMB_W, THUMB_H)?
        } else {
            return None;
        };
        let bgra: Arc<[u8]> = Arc::from(px);
        self.insert_thumbnail(id, w, h, bgra.clone());
        Some((w, h, bgra))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::temp_dir;

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    #[test]
    fn classifies_replays_by_prefix_and_folder() {
        let root = Path::new(r"D:\OBS");
        let c = |p: &str, pre: &str| classify_obs_file(root, Path::new(p), pre);
        assert_eq!(
            c(r"D:\OBS\Replay 2026-01-01 10-00-00.mkv", "Replay"),
            MediaKind::ObsReplay
        );
        assert_eq!(c(r"D:\OBS\replay_x.mp4", "Replay"), MediaKind::ObsReplay);
        assert_eq!(
            c(r"D:\OBS\2026-01-01 10-00-00.mkv", "Replay"),
            MediaKind::ObsRecording
        );
        assert_eq!(
            c(r"D:\OBS\Replays\2026-01-01.mp4", "Replay"),
            MediaKind::ObsReplay
        );
        assert_eq!(c(r"D:\OBS\Clip 1.mp4", "Clip"), MediaKind::ObsReplay);
        assert_eq!(c(r"D:\OBS\Replay 1.mp4", "Clip"), MediaKind::ObsRecording);
        assert_eq!(c(r"D:\OBS\Replay 1.mp4", "  "), MediaKind::ObsReplay);
        // A "replay" folder *above* the OBS root does not count.
        let up = Path::new(r"D:\Replays\OBS");
        assert_eq!(
            classify_obs_file(up, Path::new(r"D:\Replays\OBS\game.mkv"), "Replay"),
            MediaKind::ObsRecording
        );
    }

    #[test]
    fn scans_three_sources_with_kinds() {
        let dir = temp_dir("scan");
        let shots = dir.join("Screenshots");
        let obs = dir.join("OBS");
        let dl = dir.join("Downloads");
        for f in ["a.png", "b.JPG", "c.webp", "notes.txt", "d.mp4"] {
            touch(&shots.join(f));
        }
        for f in [
            "2026-01-01 10-00-00.mkv",
            "Replay 2026-01-01 10-05-00.mp4",
            "Screenshot 1.png",
            "log.txt",
            r"Replays\2026-01-02.mov",
            r"Sessions\s.ts",
            r"Deep\Deeper\x.mp4",
        ] {
            touch(&obs.join(f));
        }
        for f in [
            "doc.pdf",
            "pic.jpeg",
            "movie.flv",
            "setup.exe",
            "half.mp4.crdownload",
            "z.zip",
        ] {
            touch(&dl.join(f));
        }
        let sources = MediaSources {
            screenshots: Some(shots.clone()),
            obs: Some(obs.clone()),
            downloads: Some(dl.clone()),
            replay_prefix: "Replay".into(),
        };
        let mut lib = MediaLibrary::new();
        let mut got: Vec<(String, MediaKind)> = lib
            .refresh_sources(&sources)
            .iter()
            .map(|i| (i.name.clone(), i.kind))
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        let without_downloads = MediaSources {
            downloads: None,
            ..sources.clone()
        };
        let n_without = lib.refresh_sources(&without_downloads).len();
        let _ = fs::remove_dir_all(&dir);
        use MediaKind::*;
        let mut want = vec![
            ("a.png", Screenshot),
            ("b.JPG", Screenshot),
            ("c.webp", Screenshot),
            ("2026-01-01 10-00-00.mkv", ObsRecording),
            ("Replay 2026-01-01 10-05-00.mp4", ObsReplay),
            ("Screenshot 1.png", ObsRecording),
            ("2026-01-02.mov", ObsReplay),
            ("s.ts", ObsRecording),
            ("doc.pdf", Download),
            ("pic.jpeg", Download),
            ("movie.flv", Download),
            ("z.zip", Download),
        ]
        .into_iter()
        .map(|(n, k)| (n.to_string(), k))
        .collect::<Vec<_>>();
        want.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(got, want);
        assert_eq!(n_without, 8);
    }

    #[test]
    fn config_sources_respect_toggles() {
        let cfg = MediaConfig {
            watch_downloads: false,
            watch_obs: true,
            obs_recordings_dir: Some(r"E:\Rec".into()),
            ..MediaConfig::default()
        };
        let s = MediaSources::from_config(&cfg, r"C:\Shots");
        assert_eq!(s.screenshots, Some(PathBuf::from(r"C:\Shots")));
        assert_eq!(s.obs, Some(PathBuf::from(r"E:\Rec")));
        assert_eq!(s.downloads, None);
        let off = MediaConfig {
            watch_obs: false,
            downloads_dir: Some(r"F:\Dl".into()),
            ..MediaConfig::default()
        };
        let s = MediaSources::from_config(&off, "  ");
        assert_eq!((s.screenshots, s.obs), (None, None));
        assert_eq!(s.downloads, Some(PathBuf::from(r"F:\Dl")));
        assert_eq!(
            MediaLibrary::budget_for(&MediaConfig::default()),
            24 * 1024 * 1024
        );
        let tiny = MediaConfig {
            clipboard_max_ram_mb: 1,
            ..MediaConfig::default()
        };
        assert_eq!(MediaLibrary::budget_for(&tiny), 4 * 1024 * 1024);
    }

    #[test]
    fn image_metadata_and_thumbnail_decode() {
        let dir = temp_dir("lib-thumb");
        image::RgbaImage::from_pixel(1920, 1080, image::Rgba([1, 2, 3, 255]))
            .save(dir.join("big.png"))
            .unwrap();
        let sources = MediaSources {
            screenshots: Some(dir.clone()),
            ..MediaSources::default()
        };
        let mut lib = MediaLibrary::new();
        let item = lib.refresh_sources(&sources)[0].clone();
        let thumb = lib.thumbnail(&item.id).unwrap();
        let mirrored = lib.item(&item.id).unwrap().thumb_bgra.len();
        // Rescan keeps the cached thumbnail for an unchanged file.
        let kept = lib.refresh_sources(&sources)[0].thumb_bgra.len();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            (item.width, item.height, item.duration_ms),
            (1920, 1080, None)
        );
        assert_eq!((thumb.0, thumb.1), (THUMB_W, THUMB_H));
        assert_eq!(thumb.2.len(), (THUMB_W * THUMB_H * 4) as usize);
        assert_eq!(mirrored, thumb.2.len());
        assert_eq!(kept, thumb.2.len());
        assert_eq!(lib.thumbnail("missing"), None);
    }

    #[test]
    fn lru_budget_evicts_oldest_thumbs_but_keeps_items() {
        let dir = temp_dir("lru");
        for i in 0..6 {
            touch(&dir.join(format!("f{i}.png")));
        }
        let one = (THUMB_W * THUMB_H * 4) as usize; // 230_400 bytes
        let mut lib = MediaLibrary::with_ram_budget(one * 3 + one / 2);
        let ids: Vec<String> = lib
            .refresh_sources(&MediaSources {
                screenshots: Some(dir.clone()),
                ..MediaSources::default()
            })
            .iter()
            .map(|i| i.id.clone())
            .collect();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(ids.len(), 6);
        let px = || Arc::<[u8]>::from(vec![7u8; one]);
        for id in &ids[..3] {
            assert!(lib.insert_thumbnail(id, THUMB_W, THUMB_H, px()));
        }
        assert_eq!(lib.thumb_ram_bytes(), one * 3);
        // Touch the oldest so the second becomes least recently used.
        assert!(lib.thumbnail(&ids[0]).is_some());
        assert!(lib.insert_thumbnail(&ids[3], THUMB_W, THUMB_H, px()));
        assert_eq!(lib.thumb_ram_bytes(), one * 3);
        assert!(lib.thumb_ram_bytes() <= lib.ram_budget());
        let has = |lib: &MediaLibrary, id: &str| !lib.item(id).unwrap().thumb_bgra.is_empty();
        assert!(
            has(&lib, &ids[0]) && !has(&lib, &ids[1]) && has(&lib, &ids[2]) && has(&lib, &ids[3])
        );
        assert_eq!(lib.items().len(), 6, "metadata survives eviction");
        assert_eq!(lib.item(&ids[1]).unwrap().thumb_width, 0);

        // Shrinking the budget evicts in LRU order.
        lib.set_ram_budget(one);
        assert_eq!(lib.thumb_ram_bytes(), one);
        assert!(has(&lib, &ids[3]) && !has(&lib, &ids[0]));
        // Oversized and malformed thumbnails are refused / not cached.
        assert!(!lib.insert_thumbnail(&ids[4], THUMB_W, THUMB_H, Arc::from(vec![0u8; 3])));
        assert!(!lib.insert_thumbnail("nope", 1, 1, Arc::from(vec![0u8; 4])));
        assert!(lib.insert_thumbnail(&ids[5], 640, 360, Arc::from(vec![0u8; 640 * 360 * 4])));
        assert!(!has(&lib, &ids[5]));
        assert!(lib.thumb_ram_bytes() <= lib.ram_budget());
    }

    #[test]
    fn default_budget_holds_about_a_hundred_thumbs() {
        let lib = MediaLibrary::new();
        let one = (THUMB_W * THUMB_H * 4) as usize;
        assert_eq!(lib.ram_budget() / one, 109);
    }

    #[test]
    fn scan_never_stats_paths() {
        // Listing must reuse FindNextFileW metadata: no `fs::metadata(path)` / `is_dir()` per file.
        let src = include_str!("library.rs");
        let body = &src[..src.find("#[cfg(test)]").unwrap()];
        for banned in ["fs::metadata(", "p.is_dir()", "symlink_metadata("] {
            assert!(!body.contains(banned), "{banned} found in the scan path");
        }
    }

    #[test]
    fn five_thousand_files_scan_fast() {
        let dir = temp_dir("5k");
        let shots = dir.join("Screenshots");
        fs::create_dir_all(&shots).unwrap();
        for i in 0..5000 {
            fs::write(shots.join(format!("Screenshot {i:04}.png")), b"x").unwrap();
        }
        let sources = MediaSources { screenshots: Some(shots.clone()), ..MediaSources::default() };
        let mut lib = MediaLibrary::new();
        let first = lib.refresh_sources(&sources).len();
        // Warm rescan (metadata cached): just the enumeration, sort and ids.
        let t = std::time::Instant::now();
        let second = lib.refresh_sources(&sources).len();
        let warm = t.elapsed();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!((first, second), (MAX_ITEMS, MAX_ITEMS));
        let budget = if cfg!(debug_assertions) { 600 } else { 60 };
        assert!(warm.as_millis() < budget, "warm 5k scan took {warm:?}");
    }

    #[test]
    fn video_thumbnail_uses_shell_or_none() {
        let dir = temp_dir("vid");
        touch(&dir.join("rec.mp4"));
        let sources = MediaSources { obs: Some(dir.clone()), ..MediaSources::default() };
        let mut lib = MediaLibrary::new();
        let id = lib.refresh_sources(&sources)[0].id.clone();
        // A 1-byte "video" has no shell thumbnail; it must not fall back to an icon.
        let t = lib.thumbnail(&id);
        let _ = fs::remove_dir_all(&dir);
        if let Some((w, h, px)) = t {
            assert!(w <= THUMB_W && h <= THUMB_H && px.len() == (w * h * 4) as usize);
        }
    }

    #[test]
    fn changed_file_drops_stale_thumbnail() {
        let dir = temp_dir("stale");
        let p = dir.join("s.png");
        image::RgbaImage::new(10, 10).save(&p).unwrap();
        let sources = MediaSources {
            screenshots: Some(dir.clone()),
            ..MediaSources::default()
        };
        let mut lib = MediaLibrary::new();
        let id = lib.refresh_sources(&sources)[0].id.clone();
        lib.thumbnail(&id).unwrap();
        image::RgbaImage::new(20, 10).save(&p).unwrap();
        let item = lib.refresh_sources(&sources)[0].clone();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(item.width, 20, "metadata re-probed after size change");
        assert!(item.thumb_bgra.is_empty());
        assert_eq!(lib.thumb_ram_bytes(), 0);
    }
}
