//! Image decoding (pixel-capped) and share-friendly re-encoding into a staging folder.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{DynamicImage, ExtendedColorType, ImageReader, Limits, RgbImage};

/// Hard cap on decoded pixels (≈128 MB as RGBA). Checked from the header before decoding.
pub const MAX_PIXELS: u64 = 32_000_000;
const JPEG_QUALITY: u8 = 92;

/// Supported image export formats for quick sharing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertFormat {
    Png,
    Jpg,
    /// JPEG with transparency flattened onto opaque white.
    WhiteBgJpg,
    WebpLossless,
}

impl ConvertFormat {
    /// Parse a UI / command-line name (`png`, `jpg`, `white_jpg`, `webp`).
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpg),
            "white_jpg" | "whitebgjpg" | "white-bg-jpg" | "jpg_white" => Some(Self::WhiteBgJpg),
            "webp" | "webp_lossless" | "webplossless" => Some(Self::WebpLossless),
            _ => None,
        }
    }

    fn file_suffix(self) -> (&'static str, &'static str) {
        match self {
            Self::Png => ("", "png"),
            Self::Jpg => ("", "jpg"),
            Self::WhiteBgJpg => ("_white", "jpg"),
            Self::WebpLossless => ("", "webp"),
        }
    }
}

/// Reject images whose pixel count exceeds [`MAX_PIXELS`].
pub fn check_pixel_cap(w: u32, h: u32) -> Result<(), String> {
    let pixels = u64::from(w) * u64::from(h);
    if pixels > MAX_PIXELS {
        Err(format!(
            "Image is {w}x{h} ({:.1} MP); the limit is {} MP",
            pixels as f64 / 1e6,
            MAX_PIXELS / 1_000_000
        ))
    } else if pixels == 0 {
        Err("Image has no pixels".into())
    } else {
        Ok(())
    }
}

/// Decode after validating the header dimensions against the pixel cap. The decoder is also
/// given matching limits, so a file swapped between the two reads is still bounded.
fn decode_capped(path: &Path) -> Result<DynamicImage, String> {
    let (w, h) = image::image_dimensions(path).map_err(|e| format!("Unreadable image: {e}"))?;
    check_pixel_cap(w, h)?;
    let mut reader = ImageReader::open(path)
        .and_then(ImageReader::with_guessed_format)
        .map_err(|e| format!("Cannot open image: {e}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    limits.max_alloc = Some(MAX_PIXELS * 4 + 64 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|e| format!("Decode failed: {e}"))
}

/// Premultiplied BGRA (Direct2D / layered-window friendly) from straight RGBA bytes.
fn rgba_to_premul_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let a = u16::from(px[3]);
        let mul = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
        out.extend_from_slice(&[mul(px[2]), mul(px[1]), mul(px[0]), px[3]]);
    }
    out
}

/// Decode `path` and downscale (never upscale) to fit `max_w`×`max_h`, aspect preserved.
/// Returns `(width, height, premultiplied BGRA)`.
pub fn decode_bgra_fit(path: &Path, max_w: u32, max_h: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let img = decode_capped(path)?;
    let img = if img.width() > max_w.max(1) || img.height() > max_h.max(1) {
        img.thumbnail(max_w.max(1), max_h.max(1))
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok((w, h, rgba_to_premul_bgra(rgba.as_raw())))
}

/// On-demand larger preview for the lightbox (e.g. `load_preview_bgra(path, 960, 540)`).
pub fn load_preview_bgra(path: &Path, max_w: u32, max_h: u32) -> Option<(u32, u32, Arc<[u8]>)> {
    decode_bgra_fit(path, max_w, max_h)
        .ok()
        .map(|(w, h, px)| (w, h, Arc::from(px)))
}

/// `%LOCALAPPDATA%\Temp\AetherShellMediaStaging`. Deliberately outside `Pictures\Screenshots`
/// so screenshot watchers (e.g. Windhawk `snap-sentry`) never see temporary exports.
pub fn default_staging_dir() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| d.join("Temp"))
        .unwrap_or_else(std::env::temp_dir)
        .join("AetherShellMediaStaging")
}

/// Flatten straight alpha onto opaque white.
fn flatten_on_white(img: &DynamicImage) -> RgbImage {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut out = RgbImage::new(w, h);
    for (dst, src) in out.pixels_mut().zip(rgba.pixels()) {
        let a = u32::from(src[3]);
        let blend = |c: u8| ((u32::from(c) * a + 255 * (255 - a) + 127) / 255) as u8;
        dst.0 = [blend(src[0]), blend(src[1]), blend(src[2])];
    }
    out
}

fn encode(img: &DynamicImage, fmt: ConvertFormat, out: &mut impl Write) -> Result<(), String> {
    let err = |e: image::ImageError| format!("Encode failed: {e}");
    match fmt {
        ConvertFormat::Png => img.write_with_encoder(PngEncoder::new(out)).map_err(err),
        ConvertFormat::Jpg => DynamicImage::ImageRgb8(img.to_rgb8())
            .write_with_encoder(JpegEncoder::new_with_quality(out, JPEG_QUALITY))
            .map_err(err),
        ConvertFormat::WhiteBgJpg => DynamicImage::ImageRgb8(flatten_on_white(img))
            .write_with_encoder(JpegEncoder::new_with_quality(out, JPEG_QUALITY))
            .map_err(err),
        ConvertFormat::WebpLossless => {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            WebPEncoder::new_lossless(out)
                .encode(rgba.as_raw(), w, h, ExtendedColorType::Rgba8)
                .map_err(err)
        }
    }
}

fn sanitize_stem(stem: &str) -> String {
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim().trim_end_matches('.').to_string();
    if clean.is_empty() {
        "image".into()
    } else {
        clean
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
    }
}

/// Convert `src` into `staging_dir`, returning the written file. Writes `<name>.tmp` first and
/// renames, so watchers never observe a half-written export. Images above [`MAX_PIXELS`] are
/// rejected from their header, before any full-size buffer is allocated.
pub fn convert_image_file(
    src: &Path,
    fmt: ConvertFormat,
    staging_dir: &Path,
) -> Result<PathBuf, String> {
    let img = decode_capped(src)?;
    fs::create_dir_all(staging_dir).map_err(|e| format!("Cannot create staging folder: {e}"))?;
    let stem = sanitize_stem(&src.file_stem().unwrap_or_default().to_string_lossy());
    let (suffix, ext) = fmt.file_suffix();
    let mut dest = staging_dir.join(format!("{stem}{suffix}.{ext}"));
    if same_path(&dest, src) {
        dest = staging_dir.join(format!("{stem}{suffix}_converted.{ext}"));
    }
    let tmp = staging_dir.join(format!("{stem}{suffix}.{ext}.tmp"));
    let written = File::create(&tmp)
        .map_err(|e| format!("Cannot write staging file: {e}"))
        .and_then(|f| {
            let mut w = BufWriter::new(f);
            encode(&img, fmt, &mut w)?;
            w.into_inner()
                .map_err(|e| e.to_string())?
                .sync_all()
                .map_err(|e| format!("Cannot flush staging file: {e}"))
        })
        .and_then(|()| fs::rename(&tmp, &dest).map_err(|e| format!("Cannot finalise export: {e}")));
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(dest)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::test_util::temp_dir;
    use image::{Rgba, RgbaImage};

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for b in bytes {
            crc ^= u32::from(*b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// A PNG whose header claims `w`×`h` but carries no real pixel data.
    pub(crate) fn fake_png_header(w: u32, h: u32) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc32(&body).to_be_bytes());
        };
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        chunk(b"IHDR", &ihdr);
        chunk(b"IDAT", &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
        chunk(b"IEND", &[]);
        out
    }

    /// 4×2 image: left half fully transparent red, right half opaque blue.
    fn transparent_sample(dir: &Path) -> PathBuf {
        let mut img = RgbaImage::new(4, 2);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = if x < 2 {
                Rgba([255, 0, 0, 0])
            } else {
                Rgba([0, 0, 255, 255])
            };
        }
        let p = dir.join("shot.png");
        img.save(&p).unwrap();
        p
    }

    #[test]
    fn white_bg_jpg_flattens_alpha() {
        let dir = temp_dir("conv-white");
        let src = transparent_sample(&dir);
        let staging = dir.join("staging");
        let out = convert_image_file(&src, ConvertFormat::WhiteBgJpg, &staging).unwrap();
        assert_eq!(out, staging.join("shot_white.jpg"));
        let img = image::open(&out).unwrap().to_rgb8();
        let left = img.get_pixel(0, 0).0;
        let right = img.get_pixel(3, 1).0;
        let leftovers: Vec<_> = fs::read_dir(&staging).unwrap().flatten().collect();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            left.iter().all(|c| *c > 235),
            "transparent → white, got {left:?}"
        );
        assert!(
            right[2] > 180 && right[0] < 80,
            "opaque blue kept, got {right:?}"
        );
        assert_eq!(leftovers.len(), 1, "no .tmp left behind");
    }

    #[test]
    fn webp_lossless_roundtrips_exactly() {
        let dir = temp_dir("conv-webp");
        let mut img = RgbaImage::new(5, 3);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = Rgba([x as u8 * 40, y as u8 * 70, 9, if x == 0 { 0 } else { 200 }]);
        }
        let src = dir.join("a.png");
        img.save(&src).unwrap();
        let out = convert_image_file(&src, ConvertFormat::WebpLossless, &dir.join("s")).unwrap();
        let back = image::open(&out).unwrap().to_rgba8();
        let ext = out.extension().unwrap().to_string_lossy().into_owned();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(ext, "webp");
        // Lossless: every visible pixel survives bit-exactly.
        for (a, b) in img.pixels().zip(back.pixels()) {
            assert_eq!(a[3], b[3]);
            if a[3] != 0 {
                assert_eq!(a, b);
            }
        }
    }

    #[test]
    fn png_and_jpg_exports() {
        let dir = temp_dir("conv-basic");
        let src = transparent_sample(&dir);
        let staging = dir.join("s");
        let png = convert_image_file(&src, ConvertFormat::Png, &staging).unwrap();
        let jpg = convert_image_file(&src, ConvertFormat::Jpg, &staging).unwrap();
        let dims = (
            image::image_dimensions(&png).unwrap(),
            image::image_dimensions(&jpg).unwrap(),
        );
        // Converting a file already in the staging folder never overwrites its source.
        let again = convert_image_file(&png, ConvertFormat::Png, &staging).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(dims, ((4, 2), (4, 2)));
        assert_ne!(again, png);
    }

    #[test]
    fn rejects_over_32_megapixels_before_decoding() {
        let dir = temp_dir("conv-cap");
        let big = dir.join("huge.png");
        fs::write(&big, fake_png_header(8000, 4001)).unwrap(); // 32.008 MP
        let staging = dir.join("s");
        let err = convert_image_file(&big, ConvertFormat::Png, &staging).unwrap_err();
        let thumb = decode_bgra_fit(&big, 320, 180).unwrap_err();
        let staged = staging.exists();
        let _ = fs::remove_dir_all(&dir);
        assert!(err.contains("limit"), "{err}");
        assert!(thumb.contains("limit"), "{thumb}");
        assert!(!staged, "nothing written for rejected input");
        assert!(check_pixel_cap(8000, 4000).is_ok());
        assert!(check_pixel_cap(8000, 4001).is_err());
        assert!(check_pixel_cap(u32::MAX, u32::MAX).is_err());
        assert!(check_pixel_cap(0, 10).is_err());
    }

    #[test]
    fn staging_dir_is_outside_screenshots() {
        let staging = default_staging_dir();
        assert!(staging.ends_with("AetherShellMediaStaging"));
        assert!(!staging
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case("Screenshots")));
        if let Some(pics) = dirs::picture_dir() {
            assert!(!staging.starts_with(pics));
        }
        if let Some(local) = dirs::data_local_dir() {
            assert_eq!(staging, local.join("Temp").join("AetherShellMediaStaging"));
        }
    }

    #[test]
    fn thumbnail_fits_box_and_premultiplies() {
        let dir = temp_dir("conv-thumb");
        let mut img = RgbaImage::from_pixel(1280, 720, Rgba([200, 100, 50, 128]));
        img.put_pixel(0, 0, Rgba([255, 255, 255, 255]));
        let src = dir.join("wide.png");
        img.save(&src).unwrap();
        let (w, h, px) = decode_bgra_fit(&src, 320, 180).unwrap();
        let small = decode_bgra_fit(&transparent_sample(&dir), 320, 180).unwrap();
        let preview = load_preview_bgra(&src, 960, 540).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!((w, h, px.len()), (320, 180, 320 * 180 * 4));
        let mid = &px[(90 * 320 + 160) * 4..][..4];
        assert_eq!(mid, [25, 50, 100, 128], "BGRA premultiplied by alpha");
        assert_eq!((small.0, small.1), (4, 2), "never upscaled");
        assert_eq!((preview.0, preview.1), (960, 540));
    }

    #[test]
    fn format_names_parse() {
        assert_eq!(ConvertFormat::parse("PNG"), Some(ConvertFormat::Png));
        assert_eq!(ConvertFormat::parse("jpeg"), Some(ConvertFormat::Jpg));
        assert_eq!(
            ConvertFormat::parse("white_jpg"),
            Some(ConvertFormat::WhiteBgJpg)
        );
        assert_eq!(
            ConvertFormat::parse("webp"),
            Some(ConvertFormat::WebpLossless)
        );
        assert_eq!(ConvertFormat::parse("gif"), None);
    }
}
