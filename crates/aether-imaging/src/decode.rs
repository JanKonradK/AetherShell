//! Decode to premultiplied 32bpp BGRA with EXIF orientation applied.
//!
//! Magic-byte sniffing routes PNG, JPEG (zune-jpeg) and WebP (image-webp) through the `image`
//! crate; everything else (HEIC/HEIF, AVIF, JPEG XR, TIFF, GIF frame 0, BMP, ICO, camera RAW) goes
//! through WIC via `CoCreateInstance` ([`crate::wic`]). Decodes are capped at 16k × 16k / 1 GiB.

use std::io::{Cursor, Read};
use std::path::Path;

use image::{ColorType, ImageDecoder, ImageFormat, ImageReader, Limits};

use crate::exif::{self, ExifInfo};
use crate::{decode_fits, geom, par, premultiply_rgba_to_bgra, ImageBuf, MAX_DECODE_BYTES, MAX_DECODE_EDGE};

/// What the magic bytes say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageKind {
    Png,
    Jpeg,
    WebP,
    Gif,
    Bmp,
    Tiff,
    Heif,
    Avif,
    Ico,
    JpegXr,
    Other,
}

impl ImageKind {
    /// Decoded by the `image` crate (everything else goes through WIC).
    pub fn is_native(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg | Self::WebP)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::WebP => "WebP",
            Self::Gif => "GIF",
            Self::Bmp => "BMP",
            Self::Tiff => "TIFF",
            Self::Heif => "HEIF",
            Self::Avif => "AVIF",
            Self::Ico => "ICO",
            Self::JpegXr => "JPEG XR",
            Self::Other => "Image",
        }
    }
}

/// Lower-case extensions Photos lists in a folder (the WIC set is what Windows ships or offers
/// as Store codecs).
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "webp", "gif", "bmp", "dib", "tif", "tiff", "heic", "heif", "hif", "avif", "ico",
    "jxr", "wdp", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf", "srw", "pef",
];

/// Whether `path` has an image extension Photos opens.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Classifies a file by its first bytes (16 are enough).
pub fn sniff(head: &[u8]) -> ImageKind {
    let starts = |m: &[u8]| head.starts_with(m);
    if starts(b"\x89PNG\r\n\x1a\n") {
        ImageKind::Png
    } else if starts(&[0xFF, 0xD8, 0xFF]) {
        ImageKind::Jpeg
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        ImageKind::WebP
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        ImageKind::Gif
    } else if starts(b"BM") {
        ImageKind::Bmp
    } else if starts(b"II*\0") || starts(b"MM\0*") {
        ImageKind::Tiff
    } else if starts(&[0x49, 0x49, 0xBC]) {
        ImageKind::JpegXr
    } else if starts(&[0, 0, 1, 0]) {
        ImageKind::Ico
    } else if head.len() >= 12 && &head[4..8] == b"ftyp" {
        match &head[8..12] {
            b"avif" | b"avis" => ImageKind::Avif,
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" | b"heim" | b"heis" => ImageKind::Heif,
            _ => ImageKind::Other,
        }
    } else {
        ImageKind::Other
    }
}

/// A decoded image plus what the info HUD shows.
#[derive(Debug, Clone)]
pub struct Decoded {
    /// Orientation already applied.
    pub image: ImageBuf,
    pub kind: ImageKind,
    /// Container name for the HUD ("JPEG", "HEIF", ...).
    pub format: String,
    pub has_alpha: bool,
    /// EXIF orientation that was applied (`1` = none).
    pub orientation: u8,
    pub exif: ExifInfo,
    pub file_size: u64,
}

/// Decodes `path`, applying EXIF orientation.
pub fn decode_file(path: &Path) -> Result<Decoded, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Couldn't open the file ({e})"))?;
    let mut head = [0u8; 16];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| format!("Couldn't open the file ({e})"))?;
    let kind = sniff(&head[..n]);
    let mut d = if kind.is_native() {
        let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read the file ({e})"))?;
        decode_bytes(&bytes)?
    } else {
        let w = crate::wic::decode(path)?;
        let mut exif = w.exif;
        let mut orientation = w.orientation;
        if exif.is_empty() && meta.len() <= 64 << 20 {
            if let Some(parsed) = std::fs::read(path).ok().and_then(|b| exif::find_in_container(&b).and_then(exif::parse)) {
                orientation = parsed.orientation.unwrap_or(orientation);
                exif = parsed;
            }
        }
        let has_alpha = w.image.has_alpha();
        let image = geom::orient(w.image, orientation);
        Decoded {
            image,
            kind,
            format: if kind == ImageKind::Other { w.container } else { kind.label().to_string() },
            has_alpha,
            orientation,
            exif,
            file_size: 0,
        }
    };
    d.file_size = meta.len();
    Ok(d)
}

/// Decodes PNG / JPEG / WebP bytes with the `image` crate.
pub fn decode_bytes(bytes: &[u8]) -> Result<Decoded, String> {
    let kind = sniff(bytes);
    let fmt = match kind {
        ImageKind::Png => ImageFormat::Png,
        ImageKind::Jpeg => ImageFormat::Jpeg,
        ImageKind::WebP => ImageFormat::WebP,
        _ => return Err("Not a PNG, JPEG or WebP file".into()),
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), fmt);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let mut dec = reader.into_decoder().map_err(|e| format!("Couldn't decode the image ({e})"))?;
    let (w, h) = dec.dimensions();
    if !decode_fits(w, h) {
        return Err(format!("{w} \u{00D7} {h} is too large to open"));
    }
    let exif = dec.exif_metadata().ok().flatten().and_then(|raw| exif::parse(&raw)).unwrap_or_default();
    let orientation = exif
        .orientation
        .or_else(|| dec.orientation().ok().map(orientation_code))
        .unwrap_or(1);
    let ct = dec.color_type();
    let image = match ct {
        ColorType::Rgb8 | ColorType::Rgba8 | ColorType::L8 | ColorType::La8 => {
            let mut raw = vec![0u8; dec.total_bytes() as usize];
            dec.read_image(&mut raw).map_err(|e| format!("Couldn't decode the image ({e})"))?;
            expand_8bit(&raw, w, h, ct)
        }
        _ => {
            let rgba = image::DynamicImage::from_decoder(dec)
                .map_err(|e| format!("Couldn't decode the image ({e})"))?
                .into_rgba8();
            let mut out = vec![0u8; w as usize * h as usize * 4];
            premultiply_rgba_to_bgra(rgba.as_raw(), &mut out);
            ImageBuf { width: w, height: h, bgra: out }
        }
    };
    let has_alpha = matches!(ct, ColorType::Rgba8 | ColorType::La8 | ColorType::Rgba16 | ColorType::La16 | ColorType::Rgba32F)
        && image.has_alpha();
    Ok(Decoded {
        image: geom::orient(image, orientation),
        kind,
        format: kind.label().to_string(),
        has_alpha,
        orientation,
        exif,
        file_size: bytes.len() as u64,
    })
}

fn orientation_code(o: image::metadata::Orientation) -> u8 {
    use image::metadata::Orientation as O;
    match o {
        O::NoTransforms => 1,
        O::FlipHorizontal => 2,
        O::Rotate180 => 3,
        O::FlipVertical => 4,
        O::Rotate90FlipH => 5,
        O::Rotate90 => 6,
        O::Rotate270FlipH => 7,
        O::Rotate270 => 8,
    }
}

/// 8-bit gray / gray-alpha / RGB / RGBA → premultiplied BGRA, striped across threads.
fn expand_8bit(raw: &[u8], w: u32, h: u32, ct: ColorType) -> ImageBuf {
    let (wu, hu) = (w as usize, h as usize);
    let bpp = ct.bytes_per_pixel() as usize;
    let mut out = vec![0u8; wu * hu * 4];
    par::for_rows_mut(&mut out, wu * 4, hu, |y0, rows| {
        let n = rows.len() / (wu * 4);
        let src = &raw[y0 * wu * bpp..(y0 + n) * wu * bpp];
        match ct {
            ColorType::Rgb8 => {
                for (s, d) in src.chunks_exact(3).zip(rows.chunks_exact_mut(4)) {
                    d.copy_from_slice(&[s[2], s[1], s[0], 255]);
                }
            }
            ColorType::Rgba8 => premultiply_rgba_to_bgra(src, rows),
            ColorType::L8 => {
                for (s, d) in src.iter().zip(rows.chunks_exact_mut(4)) {
                    d.copy_from_slice(&[*s, *s, *s, 255]);
                }
            }
            _ => {
                for (s, d) in src.chunks_exact(2).zip(rows.chunks_exact_mut(4)) {
                    let v = ((u32::from(s[0]) * u32::from(s[1]) + 127) / 255) as u8;
                    d.copy_from_slice(&[v, v, v, s[1]]);
                }
            }
        }
    });
    ImageBuf { width: w, height: h, bgra: out }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::codecs::jpeg::JpegEncoder;
    use image::codecs::png::PngEncoder;
    use image::codecs::webp::WebPEncoder;
    use image::{ExtendedColorType, ImageEncoder};

    /// RGBA test pattern: red left half, blue right half, alpha 255.
    pub(crate) fn pattern(w: u32, h: u32) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for _y in 0..h {
            for x in 0..w {
                if x < w / 2 {
                    v.extend_from_slice(&[255, 0, 0, 255]);
                } else {
                    v.extend_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        v
    }

    pub(crate) fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        PngEncoder::new(&mut out).write_image(rgba, w, h, ExtendedColorType::Rgba8).unwrap();
        out
    }

    /// Minimal JPEG with an APP1 EXIF segment carrying `orientation`.
    pub(crate) fn jpeg_with_orientation(w: u32, h: u32, orientation: u16) -> Vec<u8> {
        let rgba = pattern(w, h);
        let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let mut jpg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpg, 95).encode(&rgb, w, h, ExtendedColorType::Rgb8).unwrap();
        let tiff = crate::exif::tests::synthetic_tiff(false, orientation);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let len = (app1.len() + 2) as u16;
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&jpg[2..]);
        out
    }

    #[test]
    fn sniffs_magic_bytes() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\nxxxx"), ImageKind::Png);
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), ImageKind::Jpeg);
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8L"), ImageKind::WebP);
        assert_eq!(sniff(b"RIFF\0\0\0\0WAVEfmt "), ImageKind::Other);
        assert_eq!(sniff(b"GIF89a"), ImageKind::Gif);
        assert_eq!(sniff(b"BM\0\0"), ImageKind::Bmp);
        assert_eq!(sniff(b"II*\0\x08\0\0\0"), ImageKind::Tiff);
        assert_eq!(sniff(b"MM\0*\0\0\0\x08"), ImageKind::Tiff);
        assert_eq!(sniff(b"\0\0\0\x18ftypheic\0\0"), ImageKind::Heif);
        assert_eq!(sniff(b"\0\0\0\x18ftypmif1\0\0"), ImageKind::Heif);
        assert_eq!(sniff(b"\0\0\0\x1cftypavif\0\0"), ImageKind::Avif);
        assert_eq!(sniff(&[0x49, 0x49, 0xBC, 0x01]), ImageKind::JpegXr);
        assert_eq!(sniff(&[0, 0, 1, 0, 1, 0]), ImageKind::Ico);
        assert_eq!(sniff(b""), ImageKind::Other);
        assert!(ImageKind::Jpeg.is_native() && !ImageKind::Heif.is_native());
        assert!(is_image_path(Path::new(r"C:\a\B.HEIC")) && !is_image_path(Path::new("a.txt")));
    }

    #[test]
    fn decodes_png_premultiplied() {
        let mut rgba = pattern(8, 4);
        rgba[3] = 128; // pixel (0,0) half transparent red
        let d = decode_bytes(&png(8, 4, &rgba)).unwrap();
        assert_eq!((d.image.width, d.image.height), (8, 4));
        assert_eq!(d.image.pixel(0, 0), [0, 0, 128, 128]);
        assert_eq!(d.image.pixel(7, 3), [255, 0, 0, 255]);
        assert!(d.has_alpha);
        assert_eq!(d.kind, ImageKind::Png);
        assert_eq!(d.orientation, 1);
    }

    #[test]
    fn decodes_jpeg_and_applies_exif_orientation() {
        let raw = jpeg_with_orientation(32, 16, 6);
        let d = decode_bytes(&raw).unwrap();
        assert_eq!(d.orientation, 6);
        // Rotated 90° clockwise: 16 wide, 32 tall; red (left) is now on top.
        assert_eq!((d.image.width, d.image.height), (16, 32));
        let top = d.image.pixel(8, 2);
        let bottom = d.image.pixel(8, 29);
        assert!(top[2] > 200 && top[0] < 60, "{top:?}");
        assert!(bottom[0] > 200 && bottom[2] < 60, "{bottom:?}");
        assert_eq!(d.exif.iso, Some(400));
        assert!(!d.has_alpha);
        let flat = decode_bytes(&jpeg_with_orientation(32, 16, 1)).unwrap();
        assert_eq!((flat.image.width, flat.image.height), (32, 16));
    }

    #[test]
    fn decodes_lossless_webp_exactly() {
        let rgba = pattern(10, 6);
        let mut out = Vec::new();
        WebPEncoder::new_lossless(&mut out).encode(&rgba, 10, 6, ExtendedColorType::Rgba8).unwrap();
        let d = decode_bytes(&out).unwrap();
        assert_eq!(d.kind, ImageKind::WebP);
        assert_eq!(d.image.pixel(0, 0), [0, 0, 255, 255]);
        assert_eq!(d.image.pixel(9, 5), [255, 0, 0, 255]);
    }

    #[test]
    fn rejects_oversized_and_garbage() {
        // A PNG header claiming 20000 × 10 pixels.
        let mut hdr = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        hdr.extend_from_slice(&20_000u32.to_be_bytes());
        hdr.extend_from_slice(&10u32.to_be_bytes());
        hdr.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert!(decode_bytes(&hdr).is_err());
        assert!(decode_bytes(b"not an image").is_err());
        assert!(decode_file(Path::new(r"C:\definitely\missing\x.png")).is_err());
    }

    #[test]
    fn decode_file_routes_by_magic_not_extension() {
        let dir = std::env::temp_dir().join(format!("aether-imaging-decode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A PNG named .jpg still decodes as PNG.
        let p = dir.join("really-a-png.jpg");
        std::fs::write(&p, png(4, 4, &pattern(4, 4))).unwrap();
        let d = decode_file(&p).unwrap();
        assert_eq!(d.kind, ImageKind::Png);
        assert!(d.file_size > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
