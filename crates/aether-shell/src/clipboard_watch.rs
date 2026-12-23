//! Single-`OpenClipboard` privacy inspection and text / file / image reading for the clipboard lane.
//!
//! Images (`"PNG"`, `CF_DIBV5`, `CF_DIB`) are copied out inside the session and decoded after the
//! clipboard is closed, then recorded straight into the launcher's clipboard store so the Hub
//! clipboard view shows them (see [`forward_image`]).

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use aether_launcher::clipboard::{CaptureVerdict, ClipboardPrivacyMeta, SELF_COPY_FORMAT};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, GetClipboardData, GetClipboardOwner,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

/// Hard cap on decoded clipboard image pixels (≈128 MB as RGBA), checked before decoding.
const MAX_PIXELS: u64 = 32_000_000;
const CF_UNICODETEXT_FMT: u32 = 13;
const CF_HDROP_FMT: u32 = 15;
const CF_DIB_FMT: u32 = 8;
const CF_DIBV5_FMT: u32 = 17;
/// Clipboard images above this many bytes are skipped (never copied out of the HGLOBAL).
const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;

pub enum ClipboardReadResult {
    Text { text: String, meta: ClipboardPrivacyMeta },
    Files { files: Vec<String>, meta: ClipboardPrivacyMeta },
    Cleared,
    IgnoredOrEmpty,
    Busy,
}

/// Raw image bytes copied out of the clipboard session.
#[derive(Debug, Clone, PartialEq)]
pub enum RawImage {
    /// Registered `"PNG"` format: an encoded PNG file.
    Png(Vec<u8>),
    /// `CF_DIBV5` / `CF_DIB`: a packed DIB (header, optional masks, pixels).
    Dib(Vec<u8>),
}

/// Decoded clipboard image ready for `ClipboardStore::record_image`.
#[derive(Debug, Clone)]
pub struct ClipImage {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA of [`thumb_size`]`(width, height)`.
    pub thumb_bgra: Vec<u8>,
}

type PendingImage = Option<(RawImage, ClipboardPrivacyMeta)>;

/// Reads privacy formats, owner executable, and `CF_UNICODETEXT` inside ONE single `OpenClipboard` session.
///
/// With an `owner_hwnd` (the clipboard lane) an image-only clipboard is decoded after the session
/// closes and recorded into the clipboard store directly; the call then reports `IgnoredOrEmpty`.
pub fn read_clipboard_once(owner_hwnd: Option<HWND>) -> ClipboardReadResult {
    let mut image: PendingImage = None;
    let res = read_session(owner_hwnd, owner_hwnd.is_some().then_some(&mut image));
    if let Some((raw, meta)) = image {
        forward_image(raw, &meta);
    }
    res
}

fn read_session(owner_hwnd: Option<HWND>, image: Option<&mut PendingImage>) -> ClipboardReadResult {
    // SAFETY: All GlobalLock/GlobalSize calls operate on valid HGLOBAL clipboard handles while clipboard is open.
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(owner_hwnd).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !opened {
            return ClipboardReadResult::Busy;
        }

        let res = (|| {
            if CountClipboardFormats() == 0 {
                return ClipboardReadResult::Cleared;
            }

            let meta = inspect_privacy_formats();
            if IsClipboardFormatAvailable(CF_UNICODETEXT_FMT).is_ok() {
                if let Ok(handle) = GetClipboardData(CF_UNICODETEXT_FMT) {
                    let hmem = windows::Win32::Foundation::HGLOBAL(handle.0);
                    let byte_sz = GlobalSize(hmem);
                    if byte_sz >= 2 {
                        let ptr = GlobalLock(hmem) as *const u16;
                        if !ptr.is_null() {
                            let max_u16 = byte_sz / 2;
                            let slice = std::slice::from_raw_parts(ptr, max_u16);
                            let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(max_u16);
                            let text = String::from_utf16_lossy(&slice[..nul_pos]);
                            let _ = GlobalUnlock(hmem);
                            if !text.trim().is_empty() {
                                return ClipboardReadResult::Text { text, meta };
                            }
                        }
                    }
                }
            }
            if IsClipboardFormatAvailable(CF_HDROP_FMT).is_ok() {
                if let Ok(handle) = GetClipboardData(CF_HDROP_FMT) {
                    let hdrop = HDROP(handle.0);
                    let count = DragQueryFileW(hdrop, u32::MAX, None).min(128);
                    let mut files = Vec::with_capacity(count as usize);
                    for i in 0..count {
                        let len = DragQueryFileW(hdrop, i, None);
                        if len > 0 && len < 32_768 {
                            let mut buf = vec![0u16; (len + 1) as usize];
                            let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                            if copied > 0 {
                                files.push(String::from_utf16_lossy(&buf[..copied as usize]));
                            }
                        }
                    }
                    if !files.is_empty() {
                        return ClipboardReadResult::Files { files, meta };
                    }
                }
            }
            if let Some(slot) = image {
                // Skip the copy entirely when the owner opted out of monitoring.
                if meta.evaluate() == CaptureVerdict::Allow {
                    if let Some(raw) = read_raw_image() {
                        *slot = Some((raw, meta));
                    }
                }
            }
            ClipboardReadResult::IgnoredOrEmpty
        })();
        let _ = CloseClipboard();
        res
    }
}

/// Copies the best image format out of the open clipboard: `"PNG"`, then `CF_DIBV5`, then `CF_DIB`.
unsafe fn read_raw_image() -> Option<RawImage> {
    let png = RegisterClipboardFormatW(&HSTRING::from("PNG"));
    if png != 0 {
        if let Some(bytes) = read_global(png) {
            return Some(RawImage::Png(bytes));
        }
    }
    [CF_DIBV5_FMT, CF_DIB_FMT].into_iter().find_map(|f| read_global(f).map(RawImage::Dib))
}

/// Bytes of one clipboard format, if present and under [`MAX_IMAGE_BYTES`].
unsafe fn read_global(fmt: u32) -> Option<Vec<u8>> {
    IsClipboardFormatAvailable(fmt).ok()?;
    let handle = GetClipboardData(fmt).ok()?;
    let hmem = windows::Win32::Foundation::HGLOBAL(handle.0);
    let size = GlobalSize(hmem);
    if size == 0 || size > MAX_IMAGE_BYTES {
        return None;
    }
    let ptr = GlobalLock(hmem) as *const u8;
    if ptr.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
    let _ = GlobalUnlock(hmem);
    Some(bytes)
}

/// Decodes `raw` and records it in the launcher clipboard store, publishing the new history.
/// Runs on the clipboard lane (never the UI thread): PNG encoding of a large DIB takes a while.
fn forward_image(raw: RawImage, meta: &ClipboardPrivacyMeta) {
    let Some(img) = decode_image(raw) else { return };
    let s = crate::app::shared();
    let (budget, max_items) = {
        let cfg = s.config.lock();
        (cfg.media.clipboard_max_ram_mb.max(4) * 1024 * 1024, cfg.media.clipboard_max_items)
    };
    let source = meta.owner_exe.as_deref().and_then(|p| p.rsplit(['\\', '/']).next()).unwrap_or("").to_string();
    let thumb: Arc<[u8]> = img.thumb_bgra.into();
    let updated = s
        .engine
        .try_lock()
        .and_then(|mut g| {
            g.as_mut().and_then(|e| {
                e.clipboard_mut().set_image_budget(budget);
                e.clipboard_mut().set_max_entries(max_items);
                e.clipboard_mut()
                    .record_image(img.png, img.width, img.height, thumb, &source, meta)
                    .then(|| e.clipboard().rich_entries().to_vec())
            })
        });
    if let Some(entries) = updated {
        *s.clipboard.lock() = Arc::new(entries);
        s.post(crate::worker::WM_APP_CLIPBOARD);
        s.post(crate::worker::WM_APP_ENGINE);
    }
}

/// PNG bytes, size and Hub thumbnail of a raw clipboard image.
pub fn decode_image(raw: RawImage) -> Option<ClipImage> {
    let (png, (width, height, rgba)) = match raw {
        RawImage::Png(bytes) => {
            let rgba = decode_png(&bytes)?;
            (bytes, rgba)
        }
        RawImage::Dib(bytes) => {
            let (w, h, rgba) = dib_to_rgba(&bytes)?;
            (encode_png(w, h, &rgba)?, (w, h, rgba))
        }
    };
    let thumb_bgra = thumb_premul_bgra(width, height, &rgba);
    Some(ClipImage { png, width, height, thumb_bgra })
}

fn decode_png(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 4 + 64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    (w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS).then(|| (w, h, img.into_raw()))
}

fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Sub)
        .write_image(rgba, w, h, image::ExtendedColorType::Rgba8)
        .ok()?;
    Some(out)
}

fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Value of the `mask` bits of `px`, scaled to 8 bits.
fn channel(px: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let bits = mask.count_ones();
    let v = u64::from((px & mask) >> mask.trailing_zeros());
    let max = (1u64 << bits) - 1;
    ((v * 255 + max / 2) / max) as u8
}

/// Straight RGBA (top-down) from a packed 24/32 bpp DIB (`BI_RGB` or `BI_BITFIELDS`, any header
/// version). 32 bpp images whose alpha is entirely zero are treated as opaque.
pub fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;
    let header = le_u32(dib, 0)? as usize;
    if !(40..=dib.len()).contains(&header) {
        return None;
    }
    let width = i32::from_le_bytes(dib.get(4..8)?.try_into().ok()?);
    let height = i32::from_le_bytes(dib.get(8..12)?.try_into().ok()?);
    let bpp = le_u16(dib, 14)?;
    let compression = le_u32(dib, 16)?;
    let clr_used = le_u32(dib, 32)? as usize;
    let (w, h) = (width.unsigned_abs(), height.unsigned_abs());
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS || !matches!(bpp, 24 | 32) {
        return None;
    }
    // Masks sit at offset 40 both inside V4/V5 headers and right after a 40-byte header.
    let (masks, extra) = match compression {
        BI_RGB => ([0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0], 0),
        BI_BITFIELDS if bpp == 32 => {
            let alpha = if header >= 56 { le_u32(dib, 52)? } else { 0 };
            ([le_u32(dib, 40)?, le_u32(dib, 44)?, le_u32(dib, 48)?, alpha], if header == 40 { 12 } else { 0 })
        }
        _ => return None,
    };
    let offset = header + extra + clr_used.min(256) * 4;
    let stride = (w as usize * bpp as usize).div_ceil(32) * 4;
    let pixels = dib.get(offset..offset.checked_add(stride.checked_mul(h as usize)?)?)?;
    let (w_us, h_us) = (w as usize, h as usize);
    let mut out = vec![0u8; w_us * h_us * 4];
    let mut any_alpha = false;
    for y in 0..h_us {
        let src_row = if height > 0 { h_us - 1 - y } else { y };
        let src = &pixels[src_row * stride..][..stride];
        let dst = &mut out[y * w_us * 4..][..w_us * 4];
        for x in 0..w_us {
            let (r, g, b, a) = if bpp == 24 {
                let p = &src[x * 3..x * 3 + 3];
                (p[2], p[1], p[0], 255)
            } else {
                let px = u32::from_le_bytes(src[x * 4..x * 4 + 4].try_into().ok()?);
                let a = if compression == BI_RGB { (px >> 24) as u8 } else { channel(px, masks[3]) };
                (channel(px, masks[0]), channel(px, masks[1]), channel(px, masks[2]), a)
            };
            any_alpha |= a != 0;
            dst[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
        }
    }
    if bpp == 32 && (!any_alpha || (compression == BI_BITFIELDS && masks[3] == 0)) {
        out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    Some((w, h, out))
}

/// Hub thumbnail size for a `w × h` image: the aspect fit the Hub reads it back with
/// ([`crate::worker::clip_thumb_dims`], 320×180, never upscaled), so stride and size always agree.
pub fn thumb_size(w: u32, h: u32) -> (u32, u32) {
    crate::worker::clip_thumb_dims(w, h)
}

/// Box-filtered premultiplied BGRA thumbnail of straight RGBA, sized by [`thumb_size`].
pub fn thumb_premul_bgra(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let (tw, th) = thumb_size(w, h);
    if w == 0 || h == 0 || rgba.len() < w as usize * h as usize * 4 {
        return Vec::new();
    }
    let mut out = vec![0u8; tw as usize * th as usize * 4];
    for ty in 0..th {
        let y0 = ty * h / th;
        let y1 = ((ty + 1) * h / th).max(y0 + 1).min(h);
        for tx in 0..tw {
            let x0 = tx * w / tw;
            let x1 = ((tx + 1) * w / tw).max(x0 + 1).min(w);
            let mut acc = [0u64; 4];
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y as usize * w as usize + x as usize) * 4;
                    let a = u64::from(rgba[i + 3]);
                    // Premultiply before averaging so transparent pixels do not bleed colour.
                    acc[0] += u64::from(rgba[i + 2]) * a;
                    acc[1] += u64::from(rgba[i + 1]) * a;
                    acc[2] += u64::from(rgba[i]) * a;
                    acc[3] += a;
                }
            }
            let n = u64::from((y1 - y0) * (x1 - x0)).max(1);
            let o = (ty as usize * tw as usize + tx as usize) * 4;
            for c in 0..3 {
                out[o + c] = (acc[c] / (255 * n)) as u8;
            }
            out[o + 3] = (acc[3] / n) as u8;
        }
    }
    out
}

unsafe fn inspect_privacy_formats() -> ClipboardPrivacyMeta {
    let owner_exe = clipboard_owner_exe();
    let has_self_tag = has_reg_format(SELF_COPY_FORMAT);
    let has_exclude_monitor = has_reg_format("ExcludeClipboardContentFromMonitorProcessing");
    let has_viewer_ignore = has_reg_format("Clipboard Viewer Ignore");
    let can_include_history = read_reg_dword("CanIncludeInClipboardHistory");
    let can_upload_cloud = read_reg_dword("CanUploadToCloudClipboard");

    ClipboardPrivacyMeta {
        owner_exe,
        has_self_tag,
        has_exclude_monitor,
        has_viewer_ignore,
        can_include_history,
        can_upload_cloud,
    }
}

unsafe fn has_reg_format(name: &str) -> bool {
    let fmt = RegisterClipboardFormatW(&HSTRING::from(name));
    fmt != 0 && IsClipboardFormatAvailable(fmt).is_ok()
}

unsafe fn read_reg_dword(name: &str) -> Option<Result<u32, ()>> {
    let fmt = RegisterClipboardFormatW(&HSTRING::from(name));
    if fmt == 0 || IsClipboardFormatAvailable(fmt).is_err() {
        return None;
    }
    let Ok(handle) = GetClipboardData(fmt) else {
        return Some(Err(()));
    };
    let hmem = windows::Win32::Foundation::HGLOBAL(handle.0);
    if GlobalSize(hmem) < 4 {
        return Some(Err(()));
    }
    let ptr = GlobalLock(hmem) as *const u32;
    if ptr.is_null() {
        return Some(Err(()));
    }
    let val = *ptr;
    let _ = GlobalUnlock(hmem);
    Some(Ok(val))
}

unsafe fn clipboard_owner_exe() -> Option<String> {
    let owner = GetClipboardOwner().ok()?;
    let mut pid = 0u32;
    GetWindowThreadProcessId(owner, Some(&mut pid));
    if pid == 0 {
        return None;
    }
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
    let _ = CloseHandle(h);
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dibv5_round_trips_through_the_clean_writer() {
        let rgba: Vec<u8> = (0..6u8).flat_map(|i| [i * 10, 200, 7, 128]).collect();
        let dib = crate::ole_drag::build_dibv5(3, 2, &rgba).unwrap();
        assert_eq!(dib_to_rgba(&dib), Some((3, 2, rgba)));
    }

    #[test]
    fn plain_24bpp_dib_is_opaque_and_top_down() {
        // 2x2 BI_RGB 24 bpp, bottom-up, rows padded to 8 bytes.
        let mut dib = vec![0u8; 40];
        dib[0] = 40;
        dib[4] = 2;
        dib[8] = 2;
        dib[12] = 1;
        dib[14] = 24;
        dib.extend_from_slice(&[255, 0, 0, 255, 0, 0, 0, 0]); // bottom row: blue, blue
        dib.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]); // top row: red, green
        let (w, h, px) = dib_to_rgba(&dib).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(&px[..8], &[255, 0, 0, 255, 0, 255, 0, 255]);
        assert_eq!(&px[8..], &[0, 0, 255, 255, 0, 0, 255, 255]);
        // Truncated pixel data and unsupported depths are rejected.
        assert_eq!(dib_to_rgba(&dib[..50]), None);
        dib[14] = 8;
        assert_eq!(dib_to_rgba(&dib), None);
    }

    #[test]
    fn zero_alpha_32bpp_is_opaque_and_thumbs_fit_the_hub_slot() {
        let mut dib = vec![0u8; 40];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 1;
        dib[14] = 32;
        dib.extend_from_slice(&[1, 2, 3, 0]);
        assert_eq!(dib_to_rgba(&dib), Some((1, 1, vec![3, 2, 1, 255])));
        assert_eq!(thumb_size(1920, 1080), (320, 180));
        assert_eq!(thumb_size(100, 50), (100, 50));
        assert_eq!(thumb_size(1080, 1920), (101, 180), "portrait keeps its aspect");
        let portrait = thumb_premul_bgra(1080, 1920, &vec![255u8; 1080 * 1920 * 4]);
        let (tw, th) = crate::worker::clip_thumb_dims(1080, 1920);
        assert_eq!(portrait.len(), (tw * th * 4) as usize, "the Hub reads exactly this buffer");
        let thumb = thumb_premul_bgra(640, 360, &vec![255u8; 640 * 360 * 4]);
        assert_eq!(thumb.len(), 320 * 180 * 4);
        assert!(thumb.iter().all(|&b| b == 255));
        let img = decode_image(RawImage::Dib(crate::ole_drag::build_dibv5(4, 4, &[9u8; 64]).unwrap())).unwrap();
        assert_eq!((img.width, img.height, img.thumb_bgra.len()), (4, 4, 64));
        assert!(img.png.starts_with(b"\x89PNG"));
        let back = decode_image(RawImage::Png(img.png)).unwrap();
        assert_eq!((back.width, back.height), (4, 4));
    }
}
