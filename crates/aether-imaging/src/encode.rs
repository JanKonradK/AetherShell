//! Encoders (PNG, JPEG with quality, lossless WebP) and atomic saves.
//!
//! No metadata is written: EXIF, GPS, XMP and ICC are stripped from every export
//! ([`METADATA_WRITTEN`] is `false`). The WebP encoder (`image-webp`) is lossless only. Saves go
//! to a temp file next to the destination (`sync_all`), then
//! `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, ImageEncoder};
use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};

use crate::{unpremultiply_bgra_to_rgba, ImageBuf};

/// Exports never carry EXIF / GPS / XMP / ICC metadata.
pub const METADATA_WRITTEN: bool = false;
/// Shown in the export sheet.
pub const METADATA_NOTE: &str = "Location and camera details (EXIF, GPS) are removed.";
/// Shown in the export sheet when WebP is chosen.
pub const WEBP_NOTE: &str = "WebP saves losslessly.";

/// Output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportFormat {
    Png,
    /// Quality `1..=100`.
    Jpeg { quality: u8 },
    /// Lossless only.
    WebpLossless,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg { .. } => "jpg",
            Self::WebpLossless => "webp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg { .. } => "JPEG",
            Self::WebpLossless => "WebP",
        }
    }

    /// Format implied by a destination's extension (overwrite keeps the original's format).
    pub fn for_path(path: &Path, jpeg_quality: u8) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" | "jpe" | "jfif" => Some(Self::Jpeg { quality: jpeg_quality }),
            "webp" => Some(Self::WebpLossless),
            _ => None,
        }
    }
}

/// Encodes `img` (premultiplied BGRA). JPEG has no alpha: transparent pixels are flattened onto
/// white.
pub fn encode(img: &ImageBuf, fmt: ExportFormat) -> Result<Vec<u8>, String> {
    if img.is_empty() {
        return Err("Nothing to save".into());
    }
    let (w, h) = (img.width, img.height);
    let mut rgba = vec![0u8; img.bgra.len()];
    unpremultiply_bgra_to_rgba(&img.bgra, &mut rgba);
    let mut out = Vec::new();
    let err = |e: image::ImageError| format!("Couldn't encode the image ({e})");
    match fmt {
        ExportFormat::Png => PngEncoder::new(&mut out).write_image(&rgba, w, h, ExtendedColorType::Rgba8).map_err(err)?,
        ExportFormat::Jpeg { quality } => {
            let rgb: Vec<u8> = img
                .bgra
                .chunks_exact(4)
                .flat_map(|p| {
                    // Premultiplied over white: c + (255 - a).
                    let k = 255 - u16::from(p[3]);
                    [p[2], p[1], p[0]].map(|c| (u16::from(c) + k).min(255) as u8)
                })
                .collect();
            JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100))
                .encode(&rgb, w, h, ExtendedColorType::Rgb8)
                .map_err(err)?
        }
        ExportFormat::WebpLossless => WebPEncoder::new_lossless(&mut out).encode(&rgba, w, h, ExtendedColorType::Rgba8).map_err(err)?,
    }
    Ok(out)
}

static TMP_SEQ: AtomicU32 = AtomicU32::new(0);

/// Temp file next to `dest` (same volume, so the final move is a rename).
fn temp_path(dest: &Path) -> PathBuf {
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "image".into());
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dest.with_file_name(format!(".{name}.{}-{n}.aether-tmp", std::process::id()))
}

/// Writes `bytes` to `dest` atomically: temp file + `sync_all` + `MoveFileExW(REPLACE_EXISTING |
/// WRITE_THROUGH)`. The destination is untouched on failure.
pub fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = temp_path(dest);
    let res = (|| -> Result<(), String> {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("Couldn't write the file ({e})"))?;
        f.write_all(bytes).map_err(|e| format!("Couldn't write the file ({e})"))?;
        f.sync_all().map_err(|e| format!("Couldn't write the file ({e})"))?;
        drop(f);
        let (src, dst) = (HSTRING::from(tmp.as_os_str()), HSTRING::from(dest.as_os_str()));
        // SAFETY: both strings outlive the synchronous call.
        unsafe { MoveFileExW(&src, &dst, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) }
            .map_err(|e| format!("Couldn't replace the file ({})", e.message()))
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// What an export wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub path: PathBuf,
    pub bytes: u64,
    pub format: ExportFormat,
    /// Always `false`: metadata is stripped.
    pub metadata_written: bool,
}

/// Encodes and atomically saves `img` to `dest`.
pub fn export(img: &ImageBuf, fmt: ExportFormat, dest: &Path) -> Result<ExportReport, String> {
    let bytes = encode(img, fmt)?;
    write_atomic(dest, &bytes)?;
    Ok(ExportReport { path: dest.to_path_buf(), bytes: bytes.len() as u64, format: fmt, metadata_written: METADATA_WRITTEN })
}

/// `"<stem> edited.<ext>"`, then `"<stem> edited 2.<ext>"`, … next to `original` (first free).
pub fn copy_name(original: &Path, fmt: ExportFormat) -> PathBuf {
    let dir = original.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = original.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "image".into());
    let ext = fmt.extension();
    let mut n = 1;
    loop {
        let name = if n == 1 { format!("{stem} edited.{ext}") } else { format!("{stem} edited {n}.{ext}") };
        let p = dir.join(name);
        if !p.exists() || n > 9999 {
            return p;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode_bytes;

    fn gradient(w: u32, h: u32) -> ImageBuf {
        let mut b = ImageBuf::filled(w, h, [0, 0, 0, 255]);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                b.bgra[i] = (x * 255 / w.max(1)) as u8;
                b.bgra[i + 1] = (y * 255 / h.max(1)) as u8;
                b.bgra[i + 2] = 128;
            }
        }
        b
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aether-imaging-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn png_and_webp_round_trip_losslessly() {
        let mut img = gradient(37, 21);
        img.bgra[3] = 0;
        img.bgra[0..3].copy_from_slice(&[0, 0, 0]);
        for fmt in [ExportFormat::Png, ExportFormat::WebpLossless] {
            let bytes = encode(&img, fmt).unwrap();
            let back = decode_bytes(&bytes).unwrap();
            assert_eq!(back.image, img, "{fmt:?}");
        }
    }

    #[test]
    fn jpeg_quality_changes_size_and_flattens_alpha() {
        let img = gradient(64, 64);
        let hi = encode(&img, ExportFormat::Jpeg { quality: 95 }).unwrap();
        let lo = encode(&img, ExportFormat::Jpeg { quality: 20 }).unwrap();
        assert!(lo.len() < hi.len());
        let back = decode_bytes(&hi).unwrap();
        let (a, b) = (back.image.pixel(10, 50), img.pixel(10, 50));
        assert!((0..3).all(|c| a[c].abs_diff(b[c]) <= 12), "{a:?} vs {b:?}");
        let clear = ImageBuf::filled(8, 8, [0, 0, 0, 0]);
        let white = decode_bytes(&encode(&clear, ExportFormat::Jpeg { quality: 90 }).unwrap()).unwrap();
        assert!(white.image.pixel(4, 4)[0] > 245);
    }

    #[test]
    fn metadata_is_stripped() {
        // The source carries EXIF (orientation + camera); exports carry none.
        let src = crate::decode::tests::jpeg_with_orientation(16, 8, 1);
        let d = decode_bytes(&src).unwrap();
        assert!(d.exif.make.is_some());
        for fmt in [ExportFormat::Png, ExportFormat::Jpeg { quality: 80 }, ExportFormat::WebpLossless] {
            let out = encode(&d.image, fmt).unwrap();
            assert!(!out.windows(4).any(|w| w == b"Exif" || w == b"eXIf" || w == b"EXIF" || w == b"iCCP" || w == b"XMP "), "{fmt:?}");
            let back = decode_bytes(&out).unwrap();
            assert!(back.exif.is_empty() && back.exif.orientation.is_none());
        }
        assert!(!METADATA_WRITTEN);
    }

    #[test]
    fn atomic_write_replaces_and_cleans_up() {
        let d = tmpdir("atomic");
        let dest = d.join("out.png");
        std::fs::write(&dest, b"old").unwrap();
        write_atomic(&dest, b"new").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        let leftovers = std::fs::read_dir(&d).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".aether-tmp")).count();
        assert_eq!(leftovers, 0);
        // Failure (missing folder) leaves nothing behind.
        assert!(write_atomic(&d.join("missing").join("x.png"), b"x").is_err());
        let rep = export(&gradient(4, 4), ExportFormat::WebpLossless, &d.join("e.webp")).unwrap();
        assert!(rep.bytes > 0 && !rep.metadata_written);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_names_never_collide() {
        let d = tmpdir("names");
        let orig = d.join("IMG_1.HEIC");
        let a = copy_name(&orig, ExportFormat::Png);
        assert_eq!(a.file_name().unwrap(), "IMG_1 edited.png");
        std::fs::write(&a, b"x").unwrap();
        assert_eq!(copy_name(&orig, ExportFormat::Png).file_name().unwrap(), "IMG_1 edited 2.png");
        assert_eq!(ExportFormat::for_path(Path::new("a.JPEG"), 80), Some(ExportFormat::Jpeg { quality: 80 }));
        assert_eq!(ExportFormat::for_path(Path::new("a.heic"), 80), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
