//! UI-free imaging backend for Aether Photos (decode, EXIF, pyramid, edit stack, encode).
//!
//! M2-W0 scaffolding. WIC is reached only through `CoCreateInstance(CLSID_WICImagingFactory)`;
//! flat WIC functions and the Imaging D2D interop feature are banned (they would import
//! `windowscodecs.dll` into `aether-shell.exe`; see the PE-import gate and the CI grep).

// M2-W1 consumes these (manifests are frozen after W0).
use aether_types as _;
use aether_ui as _;
use dirs as _;
use image as _;
use parking_lot as _;
use serde as _;
use serde_json as _;
use windows as _;
use windows_core as _;

/// Largest decoded edge in pixels.
pub const MAX_DECODE_EDGE: u32 = 16_384;
/// Largest decoded buffer in bytes (32bpp).
pub const MAX_DECODE_BYTES: u64 = 1 << 30;

/// Whether a `w × h` 32bpp decode fits both caps.
pub fn decode_fits(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= MAX_DECODE_EDGE && h <= MAX_DECODE_EDGE && u64::from(w) * u64::from(h) * 4 <= MAX_DECODE_BYTES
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
    }
}
