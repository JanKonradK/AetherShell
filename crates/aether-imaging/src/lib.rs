//! UI-free imaging backend for Aether Photos: decode, EXIF, mip pyramid, non-destructive edit
//! stack, adjustments, annotations and encoders.
//!
//! Every buffer is premultiplied 32bpp BGRA ([`ImageBuf`]). WIC is reached only through
//! `CoCreateInstance(CLSID_WICImagingFactory)` and COM methods; flat WIC functions and the
//! Imaging D2D interop feature are banned (they would import `windowscodecs.dll` into
//! `aether-shell.exe`; see the PE-import gate and the CI grep). Annotation export renders through
//! `ID2D1Factory::CreateWicBitmapRenderTarget` with `D2D1_RENDER_TARGET_TYPE_SOFTWARE`.

pub mod adjust;
pub mod annotate;
pub mod decode;
pub mod edit;
pub mod encode;
pub mod exif;
pub mod geom;
pub mod par;
pub mod pyramid;
pub mod wic;

// Workspace manifest deps that only later waves use (manifests are frozen after W0).
use aether_types as _;
use dirs as _;
use parking_lot as _;
use windows_core as _;

pub use adjust::{AdjustParams, CancelToken};
pub use annotate::Annotation;
pub use decode::{decode_file, Decoded, ImageKind};
pub use edit::{EditOp, EditStack};
pub use encode::ExportFormat;
pub use exif::ExifInfo;
pub use pyramid::Pyramid;

/// Largest decoded edge in pixels.
pub const MAX_DECODE_EDGE: u32 = 16_384;
/// Largest decoded buffer in bytes (32bpp).
pub const MAX_DECODE_BYTES: u64 = 1 << 30;
/// Longest edge of the editor's preview proxy.
pub const PROXY_EDGE: u32 = 2048;

/// Whether a `w × h` 32bpp decode fits both caps.
pub fn decode_fits(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= MAX_DECODE_EDGE && h <= MAX_DECODE_EDGE && u64::from(w) * u64::from(h) * 4 <= MAX_DECODE_BYTES
}

/// Premultiplied 32bpp BGRA pixels, rows tightly packed (`stride = width * 4`).
#[derive(Clone, PartialEq, Eq)]
pub struct ImageBuf {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for ImageBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ImageBuf({}x{})", self.width, self.height)
    }
}

impl ImageBuf {
    /// A `w × h` buffer filled with one premultiplied BGRA pixel.
    pub fn filled(width: u32, height: u32, px: [u8; 4]) -> Self {
        let n = width as usize * height as usize;
        let mut bgra = Vec::with_capacity(n * 4);
        for _ in 0..n {
            bgra.extend_from_slice(&px);
        }
        Self { width, height, bgra }
    }

    /// Wraps `bgra`; `None` when the length doesn't match.
    pub fn from_bgra(width: u32, height: u32, bgra: Vec<u8>) -> Option<Self> {
        (bgra.len() == width as usize * height as usize * 4).then_some(Self { width, height, bgra })
    }

    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        [self.bgra[i], self.bgra[i + 1], self.bgra[i + 2], self.bgra[i + 3]]
    }

    pub fn long_edge(&self) -> u32 {
        self.width.max(self.height)
    }

    /// Whether any pixel is not fully opaque.
    pub fn has_alpha(&self) -> bool {
        self.bgra.chunks_exact(4).any(|p| p[3] != 255)
    }

    /// Stable 64-bit FNV-1a hash of the size and pixels (golden tests, cache keys).
    pub fn hash64(&self) -> u64 {
        let mut h = fnv1a(0xcbf2_9ce4_8422_2325, &self.width.to_le_bytes());
        h = fnv1a(h, &self.height.to_le_bytes());
        fnv1a(h, &self.bgra)
    }
}

/// FNV-1a over `bytes`, continuing from `h`.
pub fn fnv1a(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Straight (unpremultiplied) RGBA → premultiplied BGRA.
pub fn premultiply_rgba_to_bgra(rgba: &[u8], out: &mut [u8]) {
    for (s, d) in rgba.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let a = u32::from(s[3]);
        if a == 255 {
            d.copy_from_slice(&[s[2], s[1], s[0], 255]);
        } else {
            let m = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
            d.copy_from_slice(&[m(s[2]), m(s[1]), m(s[0]), a as u8]);
        }
    }
}

/// Premultiplied BGRA → straight RGBA.
pub fn unpremultiply_bgra_to_rgba(bgra: &[u8], out: &mut [u8]) {
    for (s, d) in bgra.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let a = u32::from(s[3]);
        match a {
            255 => d.copy_from_slice(&[s[2], s[1], s[0], 255]),
            0 => d.copy_from_slice(&[0, 0, 0, 0]),
            _ => {
                let u = |c: u8| ((u32::from(c) * 255 + a / 2) / a).min(255) as u8;
                d.copy_from_slice(&[u(s[2]), u(s[1]), u(s[0]), a as u8]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_caps() {
        assert!(decode_fits(6000, 4000));
        assert!(decode_fits(16_384, 16_384));
        assert!(!decode_fits(16_385, 10));
        assert!(!decode_fits(0, 10));
        assert!(!decode_fits(10, 0));
    }

    #[test]
    fn premultiply_round_trips() {
        let rgba = [200u8, 100, 50, 255, 200, 100, 50, 128, 1, 2, 3, 0];
        let mut bgra = [0u8; 12];
        premultiply_rgba_to_bgra(&rgba, &mut bgra);
        assert_eq!(&bgra[..4], &[50, 100, 200, 255]);
        assert_eq!(&bgra[4..8], &[25, 50, 100, 128]);
        assert_eq!(&bgra[8..], &[0, 0, 0, 0]);
        let mut back = [0u8; 12];
        unpremultiply_bgra_to_rgba(&bgra, &mut back);
        assert_eq!(&back[..4], &rgba[..4]);
        assert!(back[4].abs_diff(200) <= 2 && back[5].abs_diff(100) <= 2 && back[7] == 128);
    }

    #[test]
    fn image_buf_basics() {
        let b = ImageBuf::filled(3, 2, [1, 2, 3, 255]);
        assert_eq!(b.bgra.len(), 24);
        assert_eq!(b.pixel(2, 1), [1, 2, 3, 255]);
        assert!(!b.has_alpha());
        assert_eq!(b.long_edge(), 3);
        assert!(ImageBuf::from_bgra(2, 2, vec![0; 15]).is_none());
        assert_ne!(b.hash64(), ImageBuf::filled(2, 3, [1, 2, 3, 255]).hash64());
    }
}
