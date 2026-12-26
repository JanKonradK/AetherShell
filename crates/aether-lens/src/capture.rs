//! GDI screen capture, region cropping, pixel color sampling, clipboard, and image export.

use std::borrow::Cow;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use image::{ImageFormat, RgbImage};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// Frozen screen capture covering the single monitor under the cursor.
#[derive(Clone)]
pub struct CapturedScreen {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
    /// Top-down opaque pixels, `0xFFRRGGBB` (BGRA bytes in memory).
    pub px: Vec<u32>,
}

impl CapturedScreen {
    /// The pixels as top-down BGRA bytes (crop, OCR, clipboard).
    pub fn bgra_bytes(&self) -> &[u8] {
        as_bgra_bytes(&self.px)
    }
}

/// Reinterprets `0xAARRGGBB` pixels as little-endian BGRA bytes without copying.
pub fn as_bgra_bytes(px: &[u32]) -> &[u8] {
    // SAFETY: u8 has no alignment requirement and the length covers exactly the same bytes.
    unsafe { std::slice::from_raw_parts(px.as_ptr().cast::<u8>(), std::mem::size_of_val(px)) }
}

/// Captures the physical monitor currently containing the mouse cursor via GDI `BitBlt`.
pub fn capture_cursor_monitor() -> Result<CapturedScreen, String> {
    let mut pt = POINT::default();
    // SAFETY: local POINT out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `mi.cbSize` is set and `mi` is a valid out-pointer.
    let ok = unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() };
    if !ok {
        return Err("GetMonitorInfoW failed".into());
    }
    let RECT { left, top, right, bottom } = mi.rcMonitor;
    let width = (right - left).max(1);
    let height = (bottom - top).max(1);

    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    // SAFETY: two valid out-pointers.
    if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
        dpi_x = 96;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    // SAFETY: desktop DC and memory DIB section handles cleaned up unconditionally before return.
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err("GetDC failed".into());
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err("CreateCompatibleDC failed".into());
        }
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) => b,
            Err(e) => {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return Err(format!("CreateDIBSection failed: {e}"));
            }
        };
        let old = SelectObject(mem_dc, hbmp.into());
        let blit_ok = BitBlt(mem_dc, 0, 0, width, height, Some(screen_dc), left, top, SRCCOPY | CAPTUREBLT).is_ok();
        let _ = GdiFlush();

        let len = (width as usize) * (height as usize);
        let mut px = Vec::new();
        if blit_ok && !bits.is_null() {
            // Single pass: copy the DIB and force alpha=255 (GDI leaves 0, WinRT/PNG need opaque).
            let src = std::slice::from_raw_parts(bits as *const u32, len);
            px = src.iter().map(|&p| p | 0xFF00_0000).collect();
        }

        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        if px.len() != len {
            return Err("BitBlt capture failed".into());
        }
        Ok(CapturedScreen { origin_x: left, origin_y: top, width, height, dpi: dpi_x.max(96), px })
    }
}

/// Crops `[x..x+w, y..y+h]` from top-down BGRA image `src`, clamping cleanly to source bounds.
pub fn crop_bgra(src: &[u8], src_w: i32, src_h: i32, x: i32, y: i32, w: i32, h: i32) -> (u32, u32, Vec<u8>) {
    if src_w <= 0 || src_h <= 0 || w <= 0 || h <= 0 || src.len() < (src_w as usize) * (src_h as usize) * 4 {
        return (0, 0, Vec::new());
    }
    let x0 = x.clamp(0, src_w - 1);
    let y0 = y.clamp(0, src_h - 1);
    let x1 = (x + w).clamp(x0 + 1, src_w);
    let y1 = (y + h).clamp(y0 + 1, src_h);
    let cw = (x1 - x0) as usize;
    let ch = (y1 - y0) as usize;
    let src_stride = src_w as usize * 4;
    let mut out = Vec::with_capacity(cw * ch * 4);
    for row in (y0 as usize)..(y1 as usize) {
        let start = row * src_stride + (x0 as usize) * 4;
        out.extend_from_slice(&src[start..start + cw * 4]);
    }
    (cw as u32, ch as u32, out)
}

/// Reads `(R, G, B)` at `(x, y)` from a top-down BGRA buffer.
pub fn sample_rgb(src: &[u8], w: i32, h: i32, x: i32, y: i32) -> (u8, u8, u8) {
    if w <= 0 || h <= 0 {
        return (0, 0, 0);
    }
    let cx = x.clamp(0, w - 1) as usize;
    let cy = y.clamp(0, h - 1) as usize;
    let idx = (cy * w as usize + cx) * 4;
    if idx + 3 > src.len() {
        return (0, 0, 0);
    }
    (src[idx + 2], src[idx + 1], src[idx])
}

pub fn encode_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

pub fn encode_rgb(r: u8, g: u8, b: u8) -> String {
    format!("rgb({r}, {g}, {b})")
}

/// Converts top-down opaque BGRA pixels into straight RGBA bytes.
pub fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 0xFF]);
    }
    rgba
}

pub fn copy_text_clipboard(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("Clipboard open: {e}"))?;
    cb.set_text(text.to_string()).map_err(|e| format!("Clipboard text: {e}"))
}

pub fn copy_image_clipboard(bgra: &[u8], w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return Err("Empty crop".into());
    }
    let rgba = bgra_to_rgba(bgra);
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("Clipboard open: {e}"))?;
    cb.set_image(arboard::ImageData {
        width: w as usize,
        height: h as usize,
        bytes: Cow::Owned(rgba),
    })
    .map_err(|e| format!("Clipboard image: {e}"))
}

/// Encodes first, then writes a file that did not exist before: a full disk or a second capture of
/// the same moment never costs an older picture, and a half-written one is removed.
fn save_new(img: &image::DynamicImage, format: ImageFormat, dir: &Path, stem: &str, ext: &str) -> Result<PathBuf, String> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    img.write_to(&mut bytes, format).map_err(|e| format!("Encode {ext}: {e}"))?;
    fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    for n in 0..1000 {
        let path = dir.join(if n == 0 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") });
        let mut file = match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Create {}: {e}", path.display())),
        };
        if let Err(e) = file.write_all(bytes.get_ref()) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(format!("Write {}: {e}", path.display()));
        }
        return Ok(path);
    }
    Err(format!("No free name in {}", dir.display()))
}

pub fn save_crop_jpg(bgra: &[u8], w: u32, h: u32, dir: &Path) -> Result<PathBuf, String> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return Err("Empty crop".into());
    }
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in bgra.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let img = RgbImage::from_raw(w, h, rgb).ok_or_else(|| "Invalid image dimensions".to_string())?;
    let stem = format!("AetherLens_{}", chrono::Local::now().format("%Y%m%d_%H%M%S"));
    save_new(&img.into(), ImageFormat::Jpeg, dir, &stem, "jpg")
}

/// A picture for another program (LocalSend), which reads it whenever the user picks a device.
/// Ones older than a day are removed on the way.
pub fn save_crop_png_temp(bgra: &[u8], w: u32, h: u32) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir();
    remove_old_temp(&dir, std::time::Duration::from_secs(86_400));
    save_crop_png(bgra, w, h, &dir)
}

fn remove_old_temp(dir: &Path, age: std::time::Duration) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let old = || e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a >= age));
        if name.starts_with("AetherLens_") && name.ends_with(".png") && old() {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Saves the crop as a lossless `AetherLens_<stamp>.png` in `dir` (created when missing).
pub fn save_crop_png(bgra: &[u8], w: u32, h: u32, dir: &Path) -> Result<PathBuf, String> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return Err("Empty crop".into());
    }
    let img = image::RgbaImage::from_raw(w, h, bgra_to_rgba(bgra)).ok_or_else(|| "Invalid PNG buffer".to_string())?;
    let stem = format!("AetherLens_{}", chrono::Local::now().format("%Y%m%d_%H%M%S_%3f"));
    save_new(&img.into(), ImageFormat::Png, dir, &stem, "png")
}

/// Where Lens saves captures: `screenshots_dir` when set, else `FOLDERID_Screenshots`, else
/// `Pictures\Screenshots` (the same order AetherShell's capture list scans).
pub fn resolve_capture_dir(configured: &str) -> PathBuf {
    let configured = configured.trim().trim_matches('"');
    if !configured.is_empty() {
        return PathBuf::from(configured);
    }
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Screenshots)
        .or_else(|| known_folder(&windows::Win32::UI::Shell::FOLDERID_Pictures).map(|p| p.join("Screenshots")))
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Pictures").join("Screenshots")))
        .unwrap_or_else(std::env::temp_dir)
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned buffer is ours to free with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            b' ' => out.push('+'),
            other => {
                out.push('%');
                out.push_str(&format!("{other:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_and_color_sample_clamp_correctly() {
        // 4x4 synthetic BGRA image where pixel (x, y) has B=x, G=y, R=x+y, A=255
        let mut src = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4u8 {
            for x in 0..4u8 {
                src.extend_from_slice(&[x, y, x + y, 255]);
            }
        }
        let (cw, ch, crop) = crop_bgra(&src, 4, 4, 2, 1, 10, 2);
        assert_eq!((cw, ch), (2, 2));
        // Top-left of crop corresponds to (2, 1) -> B=2, G=1, R=3
        assert_eq!(&crop[0..4], &[2, 1, 3, 255]);
        assert_eq!(sample_rgb(&src, 4, 4, 3, 2), (5, 2, 3));
        assert_eq!(encode_hex(0x1E, 0xAF, 0x05), "#1EAF05");
        assert_eq!(bgra_to_rgba(&[10, 20, 30, 0]), vec![30, 20, 10, 255]);
        assert_eq!(as_bgra_bytes(&[0xFF11_2233, 0xFF44_5566]), &[0x33, 0x22, 0x11, 0xFF, 0x66, 0x55, 0x44, 0xFF]);
    }

    #[test]
    fn saves_never_replace_a_file_and_old_temp_pictures_go() {
        let dir = std::env::temp_dir().join(format!("aether-lens-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let img: image::DynamicImage = image::RgbaImage::new(2, 1).into();
        let a = save_new(&img, ImageFormat::Png, &dir, "AetherLens_x", "png").unwrap();
        std::fs::write(&a, b"mine").unwrap();
        let b = save_new(&img, ImageFormat::Png, &dir, "AetherLens_x", "png").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), b"mine");
        // A folder that cannot be made is an error, not a silent loss.
        assert!(save_new(&img, ImageFormat::Png, &a, "AetherLens_x", "png").is_err());

        let other = dir.join("holiday.png");
        std::fs::write(&other, b"x").unwrap();
        remove_old_temp(&dir, std::time::Duration::from_secs(3600));
        assert!(a.exists() && b.exists());
        remove_old_temp(&dir, std::time::Duration::ZERO);
        assert!(!a.exists() && !b.exists() && other.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_save_is_lossless_and_edit_args_stay_separate() {
        let dir = std::env::temp_dir().join(format!("aether-lens-png-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let bgra = [10u8, 20, 30, 255, 40, 50, 60, 255];
        let a = save_crop_png(&bgra, 2, 1, &dir).unwrap();
        let b = save_crop_png(&bgra, 2, 1, &dir).unwrap();
        assert_ne!(a, b, "never overwrites a capture");
        assert_eq!(a.extension().and_then(|e| e.to_str()), Some("png"));
        let img = image::open(&a).unwrap().to_rgba8();
        assert_eq!((img.width(), img.height()), (2, 1));
        assert_eq!(img.get_pixel(1, 0).0, [60, 50, 40, 255]);
        assert!(save_crop_png(&[], 0, 0, &dir).is_err());
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(resolve_capture_dir(r" D:\Shots "), PathBuf::from(r"D:\Shots"));
        assert!(resolve_capture_dir("").is_absolute());
    }
}
