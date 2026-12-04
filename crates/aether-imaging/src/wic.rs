//! WIC through `CoCreateInstance(CLSID_WICImagingFactory)` and COM methods only (no flat WIC
//! function, so no `windowscodecs.dll` import): decode to 32bpp PBGRA with orientation and EXIF
//! from the frame's metadata query reader, and CPU-backed `IWICBitmap`s for software D2D export.

use std::path::Path;

use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GENERIC_READ, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICBitmapFrameDecode, IWICImagingFactory,
    IWICMetadataQueryReader, WICBitmapCacheOnLoad, WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

use crate::exif::ExifInfo;
use crate::{decode_fits, ImageBuf};

/// Balanced COM initialisation for worker threads (MTA unless the thread already chose STA).
pub struct ComScope(bool);

impl ComScope {
    pub fn mta() -> Self {
        // SAFETY: per-thread COM init; balanced in `Drop` only when it succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(hr.is_ok() && hr != RPC_E_CHANGED_MODE)
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the successful `CoInitializeEx` above on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// The WIC factory (COM must be initialised on this thread).
pub fn factory() -> Result<IWICImagingFactory, String> {
    // SAFETY: plain in-proc COM activation.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| format!("WIC unavailable: {}", e.message()))
}

/// Result of a WIC decode.
pub struct WicDecoded {
    pub image: ImageBuf,
    pub orientation: u8,
    pub exif: ExifInfo,
    pub container: String,
}

/// Decodes frame 0 of `path` to premultiplied BGRA (orientation not applied yet).
pub fn decode(path: &Path) -> Result<WicDecoded, String> {
    let _com = ComScope::mta();
    let f = factory()?;
    let wide = HSTRING::from(path.as_os_str());
    // SAFETY: COM calls on interfaces owned by this function; buffers sized from GetSize.
    unsafe {
        let dec = f
            .CreateDecoderFromFilename(PCWSTR(wide.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .map_err(|e| format!("No decoder for this file ({})", e.message()))?;
        let container = dec.GetContainerFormat().map(|g| container_name(&g)).unwrap_or_default();
        let frame: IWICBitmapFrameDecode = dec.GetFrame(0).map_err(|e| e.message().to_string())?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).map_err(|e| e.message().to_string())?;
        if !decode_fits(w, h) {
            return Err(format!("{w} \u{00D7} {h} is too large to open"));
        }
        let conv = f.CreateFormatConverter().map_err(|e| e.message().to_string())?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)
            .map_err(|e| e.message().to_string())?;
        let stride = w * 4;
        let mut buf = vec![0u8; stride as usize * h as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut buf).map_err(|e| e.message().to_string())?;
        let reader = frame.GetMetadataQueryReader().ok();
        let (orientation, exif) = match reader {
            Some(r) => read_metadata(&r),
            None => (1, ExifInfo::default()),
        };
        Ok(WicDecoded { image: ImageBuf { width: w, height: h, bgra: buf }, orientation, exif, container })
    }
}

fn container_name(g: &windows::core::GUID) -> String {
    use windows::Win32::Graphics::Imaging::*;
    let n = [
        (GUID_ContainerFormatHeif, "HEIF"),
        (GUID_ContainerFormatTiff, "TIFF"),
        (GUID_ContainerFormatGif, "GIF"),
        (GUID_ContainerFormatBmp, "BMP"),
        (GUID_ContainerFormatIco, "ICO"),
        (GUID_ContainerFormatWmp, "JPEG XR"),
        (GUID_ContainerFormatDds, "DDS"),
        (GUID_ContainerFormatJpeg, "JPEG"),
        (GUID_ContainerFormatPng, "PNG"),
        (GUID_ContainerFormatWebp, "WebP"),
        (GUID_ContainerFormatRaw, "RAW"),
        (GUID_ContainerFormatAdng, "PNG"),
    ];
    n.iter().find(|(id, _)| id == g).map_or_else(|| "Image".to_string(), |(_, s)| (*s).to_string())
}

/// Raw `PROPVARIANT` layout (x64/x86: `vt` + 3 reserved words + 16-byte union). Read through the
/// query reader's vtable so no extra `windows` feature is needed.
#[repr(C)]
#[derive(Default)]
struct RawPropVariant {
    vt: u16,
    _r1: u16,
    _r2: u16,
    _r3: u16,
    data: [u64; 2],
}

const VT_I2: u16 = 2;
const VT_I4: u16 = 3;
const VT_UI1: u16 = 17;
const VT_UI2: u16 = 18;
const VT_UI4: u16 = 19;
const VT_I8: u16 = 20;
const VT_UI8: u16 = 21;
const VT_LPSTR: u16 = 30;
const VT_LPWSTR: u16 = 31;
const VT_BLOB: u16 = 65;

/// A metadata value we understand.
#[derive(Debug, Clone, PartialEq)]
enum MetaValue {
    UInt(u64),
    Str(String),
}

type GetMetadataByNameFn =
    unsafe extern "system" fn(*mut core::ffi::c_void, PCWSTR, *mut RawPropVariant) -> windows::core::HRESULT;

/// `IWICMetadataQueryReader::GetMetadataByName` (vtable slot 5: IUnknown ×3, GetContainerFormat,
/// GetLocation, GetMetadataByName).
fn query(r: &IWICMetadataQueryReader, name: &str) -> Option<MetaValue> {
    let wide = HSTRING::from(name);
    let mut pv = RawPropVariant::default();
    // SAFETY: slot 5 of the IWICMetadataQueryReader vtable is GetMetadataByName with this ABI;
    // the PROPVARIANT is owned here and its CoTaskMem payloads are freed below.
    unsafe {
        let vtbl = *(r.as_raw() as *const *const usize);
        let f: GetMetadataByNameFn = std::mem::transmute(*vtbl.add(5));
        if f(r.as_raw(), PCWSTR(wide.as_ptr()), &mut pv).is_err() {
            return None;
        }
        let lo = pv.data[0];
        match pv.vt {
            VT_UI1 => Some(MetaValue::UInt(lo & 0xFF)),
            VT_UI2 | VT_I2 => Some(MetaValue::UInt(lo & 0xFFFF)),
            VT_UI4 | VT_I4 => Some(MetaValue::UInt(lo & 0xFFFF_FFFF)),
            VT_UI8 | VT_I8 => Some(MetaValue::UInt(lo)),
            VT_LPSTR => {
                let p = lo as *mut u8;
                if p.is_null() {
                    return None;
                }
                let s = std::ffi::CStr::from_ptr(p.cast()).to_string_lossy().trim().to_string();
                CoTaskMemFree(Some(p as *const _));
                Some(MetaValue::Str(s))
            }
            VT_LPWSTR => {
                let p = lo as *mut u16;
                if p.is_null() {
                    return None;
                }
                let s = PCWSTR(p).to_string().unwrap_or_default().trim().to_string();
                CoTaskMemFree(Some(p as *const _));
                Some(MetaValue::Str(s))
            }
            VT_BLOB => {
                // { cbSize: u32, pBlobData: *mut u8 }.
                let p = pv.data[1] as *mut u8;
                if !p.is_null() {
                    CoTaskMemFree(Some(p as *const _));
                }
                None
            }
            _ => None,
        }
    }
}

fn read_metadata(r: &IWICMetadataQueryReader) -> (u8, ExifInfo) {
    let prefixes = ["/app1/ifd", "/ifd"];
    let get = |path: &str| prefixes.iter().find_map(|p| query(r, &format!("{p}{path}")));
    let uint = |path: &str| match get(path) {
        Some(MetaValue::UInt(v)) => Some(v),
        _ => None,
    };
    let text = |path: &str| match get(path) {
        Some(MetaValue::Str(s)) if !s.is_empty() => Some(s),
        _ => None,
    };
    // Rationals arrive as VT_UI8: numerator in the low, denominator in the high 32 bits.
    let rational = |path: &str| uint(path).map(|v| ((v & 0xFFFF_FFFF) as u32, (v >> 32) as u32)).filter(|r| r.1 != 0);
    let orientation = uint("/{ushort=274}").and_then(|v| u8::try_from(v).ok()).filter(|v| (1..=8).contains(v));
    let exif = ExifInfo {
        make: text("/{ushort=271}"),
        model: text("/{ushort=272}"),
        lens: text("/exif/{ushort=42036}"),
        date_time: text("/exif/{ushort=36867}"),
        exposure: rational("/exif/{ushort=33434}"),
        f_number: rational("/exif/{ushort=33437}").map(|(n, d)| n as f32 / d as f32),
        iso: uint("/exif/{ushort=34855}").map(|v| v as u32),
        focal_mm: rational("/exif/{ushort=37386}").map(|(n, d)| n as f32 / d as f32),
        orientation,
    };
    (orientation.unwrap_or(1), exif)
}

/// A CPU-backed `w × h` 32bpp PBGRA `IWICBitmap` (render target for software D2D export).
pub fn create_bitmap(f: &IWICImagingFactory, w: u32, h: u32) -> Result<IWICBitmap, String> {
    // SAFETY: plain COM factory call.
    unsafe { f.CreateBitmap(w.max(1), h.max(1), &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad) }
        .map_err(|e| format!("CreateBitmap failed: {}", e.message()))
}

/// Copies the pixels of a PBGRA `IWICBitmap` out.
pub fn read_bitmap(bmp: &IWICBitmap) -> Result<ImageBuf, String> {
    // SAFETY: COM calls on an owned bitmap; the buffer is sized from GetSize.
    unsafe {
        let (mut w, mut h) = (0u32, 0u32);
        bmp.GetSize(&mut w, &mut h).map_err(|e| e.message().to_string())?;
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        let rc = WICRect { X: 0, Y: 0, Width: w as i32, Height: h as i32 };
        bmp.CopyPixels(&rc, w * 4, &mut buf).map_err(|e| e.message().to_string())?;
        Ok(ImageBuf { width: w, height: h, bgra: buf })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bmp_through_wic_cocreate() {
        // 2×1 24-bit BMP: blue, red (bottom-up rows, padded to 4 bytes).
        let mut bmp = Vec::new();
        let pixels: [u8; 8] = [255, 0, 0, 0, 0, 255, 0, 0];
        let size = 14 + 40 + pixels.len() as u32;
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&size.to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&2i32.to_le_bytes());
        bmp.extend_from_slice(&1i32.to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 24]);
        bmp.extend_from_slice(&pixels[..6]);
        bmp.extend_from_slice(&[0, 0]);
        let dir = std::env::temp_dir().join(format!("aether-imaging-wic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("two.bmp");
        std::fs::write(&p, &bmp).unwrap();
        let d = decode(&p).expect("wic decode");
        assert_eq!((d.image.width, d.image.height), (2, 1));
        assert_eq!(d.image.pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(d.image.pixel(1, 0), [0, 0, 255, 255]);
        assert_eq!(d.orientation, 1);
        assert_eq!(d.container, "BMP");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wic_bitmap_round_trip() {
        let _com = ComScope::mta();
        let f = factory().unwrap();
        let b = create_bitmap(&f, 3, 2).unwrap();
        let img = read_bitmap(&b).unwrap();
        assert_eq!((img.width, img.height), (3, 2));
        assert!(img.bgra.iter().all(|v| *v == 0));
    }
}
