//! Recent screenshots with crisp, DPI-aware BGRA (premultiplied) thumbnails.
//!
//! Thumbnails are decoded at the target's device pixels ([`ThumbSize`] × DPI scale) through
//! `IShellItemImageFactory::GetImage` first (Explorer's thumbnail cache, ~ms; also covers videos)
//! with an `image` crate fallback, and kept in a 48 MB LRU keyed by `(path, mtime, bucket)`.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;

use aether_types::{MediaItem, MediaKind, ScreenshotItem};
use image::{codecs::jpeg::JpegEncoder, DynamicImage, RgbImage};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, COINIT_MULTITHREADED};
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::{
    FOLDERID_Pictures, FOLDERID_Screenshots, IShellItemImageFactory, SHCreateItemFromParsingName,
    SHGetKnownFolderPath, KF_FLAG_DEFAULT, SIIGBF_BIGGERSIZEOK, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};

/// Legacy default thumbnail size (kept for existing callers).
pub const THUMB_W: u32 = 160;
pub const THUMB_H: u32 = 90;
pub const MAX_ITEMS: usize = 12;
/// RAM budget of the thumbnail LRU.
pub const THUMB_CACHE_BYTES: usize = 48 * 1024 * 1024;
const EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

type Thumb = (u32, u32, Arc<[u8]>);

/// Target surfaces, in DIPs; multiply by the DPI scale for device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThumbSize {
    /// Hub Captures grid card (368×207).
    Card,
    /// Hub Captures hero (748×421).
    Hero,
    /// Dock stack tile (48×48).
    Dock,
    /// Bar pill (28×18).
    Pill,
    /// Capture pop-up (256×144).
    Popup,
    /// Quick Captures popover tile (152×86).
    Quick,
    /// Legacy 160×90.
    Legacy,
}

impl ThumbSize {
    pub const fn dip(self) -> (u32, u32) {
        match self {
            Self::Card => (368, 207),
            Self::Hero => (748, 421),
            Self::Dock => (48, 48),
            Self::Pill => (28, 18),
            Self::Popup => (256, 144),
            Self::Quick => (152, 86),
            Self::Legacy => (THUMB_W, THUMB_H),
        }
    }

    /// Device pixels at `dpi_scale` (1.0 = 96 DPI), clamped to sane bounds.
    pub fn px(self, dpi_scale: f32) -> (u32, u32) {
        let s = if dpi_scale.is_finite() { dpi_scale.clamp(0.5, 4.0) } else { 1.0 };
        let (w, h) = self.dip();
        (((w as f32 * s).round() as u32).max(1), ((h as f32 * s).round() as u32).max(1))
    }
}

/// `(path, mtime, (w, h))` cache key: the bucket is the device-pixel size.
type ThumbKey = (String, u64, (u32, u32));

/// Byte-bounded LRU of decoded thumbnails.
#[derive(Default)]
struct ThumbLru {
    used: usize,
    order: VecDeque<ThumbKey>,
    map: HashMap<ThumbKey, Thumb>,
}

impl ThumbLru {
    fn get(&mut self, k: &ThumbKey) -> Option<Thumb> {
        let hit = self.map.get(k).cloned()?;
        if let Some(i) = self.order.iter().position(|x| x == k) {
            if let Some(key) = self.order.remove(i) {
                self.order.push_back(key);
            }
        }
        Some(hit)
    }

    fn insert(&mut self, k: ThumbKey, t: Thumb) {
        if let Some(old) = self.map.remove(&k) {
            self.used -= old.2.len();
            self.order.retain(|x| x != &k);
        }
        let len = t.2.len();
        if len > THUMB_CACHE_BYTES {
            return;
        }
        while self.used + len > THUMB_CACHE_BYTES {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(old) = self.map.remove(&oldest) {
                self.used -= old.2.len();
            }
        }
        self.used += len;
        self.order.push_back(k.clone());
        self.map.insert(k, t);
    }
}

pub struct ScreenshotStore {
    cache: ThumbLru,
    items: Vec<ScreenshotItem>,
    size: ThumbSize,
    dpi_scale: f32,
}

impl Default for ScreenshotStore {
    fn default() -> Self {
        Self { cache: ThumbLru::default(), items: Vec::new(), size: ThumbSize::Legacy, dpi_scale: 1.0 }
    }
}

fn mtime_secs(md: &fs::Metadata) -> u64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

impl ScreenshotStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Store whose item thumbnails are decoded for `size` at `dpi_scale`.
    pub fn with_thumb(size: ThumbSize, dpi_scale: f32) -> Self {
        Self { size, dpi_scale, ..Self::default() }
    }

    /// Changes the item thumbnail target (takes effect on the next refresh).
    pub fn set_thumb(&mut self, size: ThumbSize, dpi_scale: f32) {
        self.size = size;
        self.dpi_scale = dpi_scale;
    }

    pub fn items(&self) -> &[ScreenshotItem] {
        &self.items
    }

    /// Bytes of thumbnail pixels held by the LRU.
    pub fn cache_bytes(&self) -> usize {
        self.cache.used
    }

    /// Thumbnail of `path` for `size` × `dpi_scale` (cached; shell first, `image` fallback).
    pub fn thumbnail(&mut self, path: &Path, mtime: u64, size: ThumbSize, dpi_scale: f32) -> Option<Thumb> {
        let (w, h) = size.px(dpi_scale);
        let key = (path.to_string_lossy().into_owned(), mtime, (w, h));
        if let Some(t) = self.cache.get(&key) {
            return Some(t);
        }
        let t = make_thumb_sized(path, w, h)?;
        self.cache.insert(key, t.clone());
        Some(t)
    }

    /// Aspect-preserved thumbnail scaled to fit within `(max_w, max_h)` WITHOUT baked transparent
    /// letterboxing (for `Cmd::BitmapCover` cards — zero dark pillars and zero portrait squashing).
    pub fn thumbnail_natural(&mut self, path: &Path, mtime: u64, max_w: u32, max_h: u32) -> Option<Thumb> {
        let (mw, mh) = (max_w.max(16), max_h.max(16));
        let key = (format!("nat:{}", path.to_string_lossy()), mtime, (mw, mh));
        if let Some(t) = self.cache.get(&key) {
            return Some(t);
        }
        let t = make_thumb_natural(path, mw, mh)?;
        self.cache.insert(key, t.clone());
        Some(t)
    }

    fn item_for(&mut self, p: &Path, mtime: u64, size: u64) -> ScreenshotItem {
        let (tw, th) = self.size.px(self.dpi_scale);
        let thumb = self
            .thumbnail(p, mtime, self.size, self.dpi_scale)
            .unwrap_or_else(|| (tw, th, vec![0; (tw * th * 4) as usize].into()));
        ScreenshotItem {
            name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            path: p.to_string_lossy().into_owned(),
            modified_epoch: mtime,
            size_bytes: size,
            thumb_width: thumb.0,
            thumb_height: thumb.1,
            thumb_bgra: thumb.2,
        }
    }

    /// Rescans `dir` (empty = `FOLDERID_Screenshots`) for the newest images; decodes only
    /// new/changed files.
    pub fn refresh(&mut self, dir: &str) -> &[ScreenshotItem] {
        let dir = if dir.trim().is_empty() {
            resolve_screenshots_dir().unwrap_or_default()
        } else {
            PathBuf::from(dir)
        };
        let mut files: Vec<(PathBuf, u64, u64)> = Vec::new();
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if !is_image(&p) {
                    continue;
                }
                // FindNextFileW data: no extra open per file.
                let Ok(md) = e.metadata() else { continue };
                if md.is_file() {
                    files.push((p, mtime_secs(&md), md.len()));
                }
            }
        }
        self.set_items(files)
    }

    /// Builds the newest screenshots from an existing [`MediaItem`] index (no directory read).
    pub fn refresh_from_items(&mut self, items: &[MediaItem]) -> &[ScreenshotItem] {
        let files = items
            .iter()
            .filter(|i| i.kind == MediaKind::Screenshot)
            .map(|i| (PathBuf::from(&i.path), i.modified_epoch, i.size_bytes))
            .collect();
        self.set_items(files)
    }

    fn set_items(&mut self, mut files: Vec<(PathBuf, u64, u64)>) -> &[ScreenshotItem] {
        files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        files.truncate(MAX_ITEMS);
        self.items = files.into_iter().map(|(p, mtime, size)| self.item_for(&p, mtime, size)).collect();
        &self.items
    }
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    // SAFETY: the returned PWSTR is CoTaskMemAlloc'd and freed below.
    unsafe {
        let p: PWSTR = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

/// `FOLDERID_Screenshots` (follows a relocated Pictures\Screenshots folder), falling back to
/// `Pictures\Screenshots` on fresh installs / headless runners where Screenshots is unregistered.
pub fn resolve_screenshots_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Screenshots)
        .or_else(|| known_folder(&FOLDERID_Pictures).map(|p| p.join("Screenshots")))
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Pictures").join("Screenshots")))
}

fn is_image(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| EXTS.iter().any(|x| e.eq_ignore_ascii_case(x)))
        .unwrap_or(false)
}

fn make_thumb(p: &Path) -> Option<Thumb> {
    make_thumb_sized(p, THUMB_W, THUMB_H)
}

/// Shell thumbnail first, `image` decode fallback (images only), letterboxed into `w × h`.
fn make_thumb_sized(p: &Path, w: u32, h: u32) -> Option<Thumb> {
    if let Some(t) = shell_thumb(p, w, h) {
        return Some(t);
    }
    if !is_image(p) {
        return None;
    }
    let img = image::open(p).ok()?;
    Some(fit_bgra(&img, w, h))
}

/// Shell thumbnail first, `image` decode fallback (images only), keeping natural aspect ratio
/// without baked transparent letterboxing so `BitmapCover` fills cards cleanly.
fn make_thumb_natural(p: &Path, max_w: u32, max_h: u32) -> Option<Thumb> {
    if let Some(t) = shell_thumb_natural(p, max_w, max_h) {
        return Some(t);
    }
    if !is_image(p) {
        return None;
    }
    let img = image::open(p).ok()?;
    Some(natural_bgra(&img, max_w, max_h))
}

/// `IShellItemImageFactory::GetImage` keeping the bitmap's natural aspect dimensions.
fn shell_thumb_natural(p: &Path, max_w: u32, max_h: u32) -> Option<Thumb> {
    let _com = ComScope::enter();
    let wide = HSTRING::from(p.as_os_str());
    // SAFETY: COM calls with valid arguments; HBITMAP is deleted after pixel readback.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&wide, None::<&IBindCtx>).ok()?;
        let edge = max_w.max(max_h) as i32;
        let flags = SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY;
        let hbmp = factory.GetImage(SIZE { cx: edge, cy: edge }, flags).ok()?;
        let out = hbitmap_bgra(hbmp);
        let _ = DeleteObject(hbmp.into());
        let (bw, bh, px) = out?;
        Some((bw, bh, px.into()))
    }
}

/// Aspect-preserving premultiplied BGRA thumbnail without transparent padding.
pub(crate) fn natural_bgra(img: &DynamicImage, max_w: u32, max_h: u32) -> Thumb {
    let small = img.thumbnail(max_w, max_h).to_rgba8();
    let (w, h) = small.dimensions();
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for px in small.pixels() {
        let [r, g, b, a] = px.0;
        let pm = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
        out.extend_from_slice(&[pm(b), pm(g), pm(r), a]);
    }
    (w, h, out.into())
}

/// Balanced COM initialisation for shell calls on threads that may not have COM yet.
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

/// `IShellItemImageFactory::GetImage` at `w × h` (aspect kept), letterboxed and premultiplied.
pub(crate) fn shell_thumb(p: &Path, w: u32, h: u32) -> Option<Thumb> {
    let _com = ComScope::enter();
    let wide = HSTRING::from(p.as_os_str());
    // SAFETY: COM calls with valid arguments; the HBITMAP is deleted after conversion.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&wide, None::<&IBindCtx>).ok()?;
        let flags = SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY;
        let hbmp = factory.GetImage(SIZE { cx: w as i32, cy: h as i32 }, flags).ok()?;
        let out = hbitmap_bgra(hbmp);
        let _ = DeleteObject(hbmp.into());
        let (bw, bh, px) = out?;
        Some(letterbox(bw, bh, &px, w, h))
    }
}

/// Top-down BGRA of `hbmp`; an all-zero alpha channel means opaque, else straight alpha is
/// premultiplied.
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

/// Centers premultiplied `src` (scaled down to fit when larger) into a transparent `w × h` canvas.
fn letterbox(sw: u32, sh: u32, src: &[u8], w: u32, h: u32) -> Thumb {
    if sw > w || sh > h {
        if let Some(img) = image::RgbaImage::from_raw(sw, sh, src.to_vec()) {
            let scale = (w as f32 / sw as f32).min(h as f32 / sh as f32);
            let (nw, nh) = (((sw as f32 * scale).round() as u32).clamp(1, w), ((sh as f32 * scale).round() as u32).clamp(1, h));
            let small = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
            return letterbox(nw, nh, small.as_raw(), w, h);
        }
    }
    let (ox, oy) = ((w - sw.min(w)) / 2, (h - sh.min(h)) / 2);
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..sh.min(h) {
        let s = (y * sw * 4) as usize;
        let d = (((y + oy) * w + ox) * 4) as usize;
        let n = (sw.min(w) * 4) as usize;
        out[d..d + n].copy_from_slice(&src[s..s + n]);
    }
    (w, h, out.into())
}

/// Decodes 160x90 thumbnails for image entries inside a browsed folder (capped to `max_thumbs`).
pub fn load_folder_thumbs(entries: &[aether_types::FileEntry], max_thumbs: usize) -> Vec<ScreenshotItem> {
    let mut out = Vec::new();
    for entry in entries {
        if out.len() >= max_thumbs {
            break;
        }
        if entry.is_dir {
            continue;
        }
        let p = Path::new(&entry.path);
        if !is_image(p) {
            continue;
        }
        if let Some((w, h, bgra)) = make_thumb(p) {
            out.push(ScreenshotItem {
                name: entry.name.clone(),
                path: entry.path.clone(),
                modified_epoch: entry.modified_epoch,
                size_bytes: entry.size_bytes,
                thumb_width: w,
                thumb_height: h,
                thumb_bgra: bgra,
            });
        }
    }
    out
}

/// Aspect-fit `img` centered into a `w x h` transparent canvas, as premultiplied BGRA.
pub(crate) fn fit_bgra(img: &DynamicImage, w: u32, h: u32) -> Thumb {
    let small = img.thumbnail(w, h).to_rgba8();
    let (sw, sh) = small.dimensions();
    let ox = (w.saturating_sub(sw)) / 2;
    let oy = (h.saturating_sub(sh)) / 2;
    let mut out = vec![0u8; (w * h * 4) as usize];
    for (x, y, px) in small.enumerate_pixels() {
        let (dx, dy) = (x + ox, y + oy);
        if dx >= w || dy >= h {
            continue;
        }
        let [r, g, b, a] = px.0;
        let pm = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
        let i = ((dy * w + dx) * 4) as usize;
        out[i] = pm(b);
        out[i + 1] = pm(g);
        out[i + 2] = pm(r);
        out[i + 3] = a;
    }
    (w, h, out.into())
}

pub fn copy_image_to_clipboard(path: &str) -> Result<(), String> {
    let img = image::open(path).map_err(|e| format!("decode {path}: {e}"))?.to_rgba8();
    let (w, h) = img.dimensions();
    let data = arboard::ImageData {
        width: w as usize,
        height: h as usize,
        bytes: std::borrow::Cow::Owned(img.into_raw()),
    };
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_image(data))
        .map_err(|e| format!("clipboard: {e}"))
}

pub fn copy_path_to_clipboard(path: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(path.to_string()))
        .map_err(|e| format!("clipboard: {e}"))
}

pub fn open_file(path: &str) -> Result<(), String> {
    use windows::core::{HSTRING, PCWSTR, w};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if !Path::new(path).exists() {
        return Err(format!("file not found: {path}"));
    }
    let hpath = HSTRING::from(path);
    // SAFETY: valid null-terminated wide strings.
    let r = unsafe { ShellExecuteW(None, w!("open"), &hpath, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed (code {})", r.0 as isize))
    }
}

/// Launches a game by direct `.exe` path (passing `working_dir` and optional `args`) OR by
/// storefront / shell URI (`steam://`, `com.epicgames.launcher://`, `shell:AppsFolder\...`).
pub fn launch_game(target: &str, working_dir: Option<&str>, args: Option<&str>) -> Result<(), String> {
    use windows::core::{HSTRING, PCWSTR, w};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("empty game launch target".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let is_uri = trimmed.contains("://") || lower.starts_with("shell:") || lower.starts_with("ms-");
    if !is_uri && !Path::new(trimmed).exists() {
        return Err(format!("game executable not found: {trimmed}"));
    }
    let fallback_cwd = if !is_uri {
        Path::new(trimmed).parent().map(|p| p.to_string_lossy().into_owned())
    } else {
        None
    };
    let cwd_owned = working_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fallback_cwd);
    let h_target = HSTRING::from(trimmed);
    let h_args = args.map(str::trim).filter(|s| !s.is_empty()).map(HSTRING::from);
    let h_cwd = cwd_owned.as_deref().map(HSTRING::from);
    // SAFETY: valid null-terminated wide strings for ShellExecuteW.
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &h_target,
            h_args.as_ref().map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr())),
            h_cwd.as_ref().map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr())),
            SW_SHOWNORMAL,
        )
    };
    if r.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed (code {})", r.0 as isize))
    }
}

fn app_path(root: HKEY, exe: &str) -> Option<PathBuf> {
    let key = HSTRING::from(format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}"));
    let mut buf = [0u16; 520];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: fixed UTF-16 buffer with its byte size; REG_SZ default value only.
    let rc = unsafe { RegGetValueW(root, &key, None, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    let p = PathBuf::from(s.trim().trim_matches('"'));
    (rc == ERROR_SUCCESS && p.is_file()).then_some(p)
}

/// FPilot via App Paths (HKCU, HKLM), the WinGet links folder, then `where FPilot.exe`. Cached.
fn file_pilot_exe() -> Option<PathBuf> {
    static FPILOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    FPILOT
        .get_or_init(|| {
            use std::os::windows::process::CommandExt;
            [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
                .into_iter()
                .find_map(|root| app_path(root, "FPilot.exe"))
                .or_else(|| {
                    std::env::var_os("LOCALAPPDATA")
                        .map(|d| PathBuf::from(d).join(r"Microsoft\WinGet\Links\FPilot.exe"))
                        .filter(|p| p.is_file())
                })
                .or_else(|| {
                    let out = std::process::Command::new("where")
                        .arg("FPilot.exe")
                        .creation_flags(crate::CREATE_NO_WINDOW)
                        .output()
                        .ok()?;
                    let text = String::from_utf8_lossy(&out.stdout);
                    out.status
                        .success()
                        .then(|| text.lines().map(str::trim).map(PathBuf::from).find(|p| p.is_file()))
                        .flatten()
                })
        })
        .clone()
}

fn preferred_manager() -> &'static parking_lot::Mutex<String> {
    static P: OnceLock<parking_lot::Mutex<String>> = OnceLock::new();
    P.get_or_init(|| parking_lot::Mutex::new("explorer.exe".into()))
}

/// Mirrors `Config::preferred_file_manager` so [`reveal_in_file_pilot`] honours it.
pub fn set_preferred_file_manager(manager: &str) {
    *preferred_manager().lock() = manager.trim().to_string();
}

/// Reveals `path` in the preferred file manager ([`set_preferred_file_manager`], default Explorer).
pub fn reveal_in_file_pilot(path: &str) -> Result<(), String> {
    let manager = preferred_manager().lock().clone();
    reveal_in_file_manager(&manager, path)
}

/// Which file manager a `preferred_file_manager` value names.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Manager {
    Explorer,
    FilePilot(Option<PathBuf>),
    Other(PathBuf),
}

fn classify_manager(manager: &str) -> Manager {
    let m = manager.trim().trim_matches('"');
    let stem = Path::new(m).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    match stem.as_str() {
        "" | "explorer" => Manager::Explorer,
        "fpilot" => Manager::FilePilot(Path::new(m).is_absolute().then(|| PathBuf::from(m))),
        _ => Manager::Other(PathBuf::from(m)),
    }
}

/// Reveals `path` in `manager` (`explorer.exe`, `FPilot.exe`, or any file manager path); Explorer's
/// `/select,` is the fallback whenever the preferred manager can't be started.
pub fn reveal_in_file_manager(manager: &str, path: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let started = match classify_manager(manager) {
        Manager::Explorer => false,
        Manager::FilePilot(explicit) => explicit
            .filter(|p| p.is_file())
            .or_else(file_pilot_exe)
            .is_some_and(|fp| std::process::Command::new(fp).arg(path).spawn().is_ok()),
        Manager::Other(exe) => {
            let dir = Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(path));
            std::process::Command::new(exe).arg(dir).spawn().is_ok()
        }
    };
    if started {
        return Ok(());
    }
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{path}\""))
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("explorer: {e}"))
}

/// Returns `<stem>.jpg`, `<stem> (1).jpg`, ... in `dir`, the first not existing.
pub(crate) fn collision_free_jpg(dir: &Path, stem: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.jpg"));
    if !first.exists() {
        return first;
    }
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}).jpg")))
        .find(|p| !p.exists())
        .expect("unbounded")
}

/// Converts to JPEG, compositing alpha over white. Never overwrites; returns new path.
pub fn convert_to_jpg(path: &str) -> Result<String, String> {
    let src = Path::new(path);
    let img = image::open(src).map_err(|e| format!("decode {path}: {e}"))?.to_rgba8();
    let (w, h) = img.dimensions();
    let mut rgb = RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels() {
        let [r, g, b, a] = px.0;
        let a = a as u32;
        let c = |v: u8| ((v as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        rgb.put_pixel(x, y, image::Rgb([c(r), c(g), c(b)]));
    }
    let dir = src.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "image".into());
    // create_new guards against races: retry with next candidate if taken.
    for _ in 0..1000 {
        let out = collision_free_jpg(dir, &stem);
        let file = match fs::OpenOptions::new().write(true).create_new(true).open(&out) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create {}: {e}", out.display())),
        };
        let mut bw = BufWriter::new(file);
        if let Err(e) = JpegEncoder::new_with_quality(&mut bw, 92).encode_image(&rgb) {
            drop(bw);
            let _ = fs::remove_file(&out);
            return Err(format!("encode jpeg: {e}"));
        }
        return Ok(out.to_string_lossy().into_owned());
    }
    Err("could not find free output name".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aether-sys-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn convert_composites_alpha_over_white_and_never_overwrites() {
        let d = tmpdir("jpg");
        let mut img = RgbaImage::new(32, 16);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = if x < 16 { Rgba([0, 0, 0, 0]) } else { Rgba([255, 0, 0, 255]) };
        }
        let src = d.join("shot.png");
        img.save(&src).unwrap();

        let out1 = convert_to_jpg(src.to_str().unwrap()).unwrap();
        assert!(out1.ends_with("shot.jpg"));
        let j = image::open(&out1).unwrap().to_rgb8();
        let px = j.get_pixel(4, 8).0;
        assert!(px.iter().all(|&c| c > 240), "transparent → white, got {px:?}");
        let red = j.get_pixel(28, 8).0;
        assert!(red[0] > 200 && red[1] < 60 && red[2] < 60, "got {red:?}");

        let before = fs::read(&out1).unwrap();
        let out2 = convert_to_jpg(src.to_str().unwrap()).unwrap();
        assert!(out2.ends_with("shot (1).jpg"));
        assert_eq!(fs::read(&out1).unwrap(), before);
        let out3 = convert_to_jpg(src.to_str().unwrap()).unwrap();
        assert!(out3.ends_with("shot (2).jpg"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn thumb_is_160x90_bgra_letterboxed() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(100, 100, Rgba([10, 20, 30, 255])));
        let (w, h, b) = fit_bgra(&img, THUMB_W, THUMB_H);
        assert_eq!((w, h, b.len()), (160, 90, 160 * 90 * 4));
        let c = ((45 * 160 + 80) * 4) as usize;
        assert_eq!(&b[c..c + 4], &[30, 20, 10, 255]);
        assert_eq!(b[3], 0, "letterbox corner transparent");
    }

    #[test]
    fn thumb_sizes_scale_with_dpi() {
        assert_eq!(ThumbSize::Card.px(1.0), (368, 207));
        assert_eq!(ThumbSize::Hero.px(1.5), (1122, 632));
        assert_eq!(ThumbSize::Dock.px(2.0), (96, 96));
        assert_eq!(ThumbSize::Pill.px(1.25), (35, 23));
        assert_eq!(ThumbSize::Popup.px(f32::NAN), (256, 144));
        assert_eq!(ThumbSize::Quick.px(1.0), (152, 86));
        assert_eq!(ThumbSize::Quick.px(1.5), (228, 129));
    }

    #[test]
    fn crisp_thumbs_are_cached_per_bucket() {
        let d = tmpdir("crisp");
        let p = d.join("big.png");
        RgbaImage::from_pixel(1920, 1080, Rgba([200, 100, 50, 255])).save(&p).unwrap();
        let mut s = ScreenshotStore::new();
        let card = s.thumbnail(&p, 1, ThumbSize::Card, 1.5).unwrap();
        assert_eq!((card.0, card.1, card.2.len()), (552, 311, 552 * 311 * 4));
        let mid = ((155 * 552 + 276) * 4) as usize;
        assert_eq!(card.2[mid + 3], 255, "opaque centre");
        let again = s.thumbnail(&p, 1, ThumbSize::Card, 1.5).unwrap();
        assert!(Arc::ptr_eq(&card.2, &again.2), "LRU hit");
        let hero = s.thumbnail(&p, 1, ThumbSize::Hero, 1.0).unwrap();
        assert_eq!((hero.0, hero.1), (748, 421));
        assert_eq!(s.cache_bytes(), card.2.len() + hero.2.len());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn lru_evicts_beyond_48mb() {
        let mut lru = ThumbLru::default();
        let big = 20 * 1024 * 1024;
        for i in 0..3u64 {
            lru.insert((format!("p{i}"), i, (1, 1)), (1, 1, vec![0u8; big].into()));
        }
        assert!(lru.used <= THUMB_CACHE_BYTES);
        assert_eq!(lru.map.len(), 2);
        assert!(!lru.map.contains_key(&("p0".to_string(), 0, (1, 1))));
    }

    #[test]
    fn refresh_from_media_items_skips_directory_scan() {
        let d = tmpdir("items");
        let mut items = Vec::new();
        for i in 0..15u64 {
            let p = d.join(format!("s{i}.png"));
            RgbaImage::from_pixel(8, 8, Rgba([1, 2, 3, 255])).save(&p).unwrap();
            items.push(MediaItem { path: p.to_string_lossy().into_owned(), kind: MediaKind::Screenshot, modified_epoch: i, ..Default::default() });
        }
        items.push(MediaItem { path: d.join("clip.mp4").to_string_lossy().into_owned(), kind: MediaKind::ObsRecording, modified_epoch: 99, ..Default::default() });
        let mut s = ScreenshotStore::with_thumb(ThumbSize::Popup, 1.0);
        let got = s.refresh_from_items(&items);
        assert_eq!(got.len(), MAX_ITEMS);
        assert_eq!(got[0].name, "s14.png");
        assert!(got.iter().all(|i| i.thumb_width == 256 && i.thumb_height == 144));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn screenshots_known_folder_resolves() {
        let p = resolve_screenshots_dir().expect("FOLDERID_Screenshots");
        assert!(p.is_absolute());
    }

    #[test]
    fn refresh_lists_newest_images_only() {
        let d = tmpdir("scan");
        for i in 0..14 {
            RgbaImage::from_pixel(8, 8, Rgba([1, 2, 3, 255])).save(d.join(format!("s{i}.png"))).unwrap();
        }
        fs::write(d.join("notes.txt"), "x").unwrap();
        let mut s = ScreenshotStore::new();
        let items = s.refresh(d.to_str().unwrap());
        assert_eq!(items.len(), MAX_ITEMS);
        assert!(items.iter().all(|i| i.name.ends_with(".png") && i.thumb_bgra.len() == 160 * 90 * 4));
        assert!(s.refresh("Z:\\definitely\\missing").is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn reveal_respects_preferred_manager() {
        assert_eq!(classify_manager(""), Manager::Explorer);
        assert_eq!(classify_manager("explorer.exe"), Manager::Explorer);
        assert_eq!(classify_manager(r"C:\Windows\EXPLORER.EXE"), Manager::Explorer);
        assert_eq!(classify_manager("FPilot.exe"), Manager::FilePilot(None));
        assert_eq!(classify_manager(r"C:\Tools\FPilot.exe"), Manager::FilePilot(Some(r"C:\Tools\FPilot.exe".into())));
        assert_eq!(classify_manager(r"C:\Apps\Files.exe"), Manager::Other(r"C:\Apps\Files.exe".into()));
        assert_eq!(preferred_manager().lock().as_str(), "explorer.exe");
    }
}
