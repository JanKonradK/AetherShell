//! Outgoing data: native Win32 OLE drag-and-drop (`CF_HDROP` `IDataObject` + `IDropSource` + drag
//! image) and a single-session multi-format clipboard writer (`CF_HDROP` + `Preferred DropEffect`
//! + optional `CF_DIBV5` + optional `"PNG"` + optional self-copy tag).
//!
//! Moved from `aether-shell/src/ole_drag.rs` (v6.0) with no shell, media or launcher dependency;
//! the shell keeps `pub use aether_oleio::drag::*;`.

use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::core::{implement, Result, BOOL, HRESULT, HSTRING};
use windows::Win32::Foundation::{
    COLORREF, DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC,
    DV_E_TYMED, E_INVALIDARG, E_NOTIMPL, GlobalFree, HANDLE, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, POINT, SIZE,
    S_FALSE, S_OK,
};
use windows::Win32::Graphics::Gdi::{
    CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{
    CoCreateInstance, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumFORMATETC_Impl, IEnumSTATDATA,
    CLSCTX_INPROC_SERVER, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, ReleaseStgMedium, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDragSourceHelper, SHDRAGIMAGE};

const CF_HDROP_FMT: u16 = 15;
const CF_DIBV5_FMT: u16 = 17;
/// Files above this size get `CF_HDROP` only (no decoded DIB / PNG).
pub const MAX_CLIP_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Longest side of the drag preview bitmap.
pub const DRAG_THUMB_PX: u32 = 96;
/// Registered clipboard format that marks AetherShell's own copies (same string as
/// `aether_launcher::clipboard::SELF_COPY_FORMAT`).
pub const SELF_COPY_FORMAT: &str = "AetherShell.InternalCopy";
/// Largest decoded image (pixels) placed on the clipboard as DIB / PNG (same cap as
/// `MAX_PIXELS`).
pub const MAX_PIXELS: u64 = 32_000_000;
const BITMAPV5HEADER_LEN: usize = 124;
const LCS_SRGB: u32 = 0x7352_4742;
const LCS_GM_IMAGES: u32 = 4;
const BI_BITFIELDS_V: u32 = 3;

thread_local! {
    /// `true` while our own `DoDragDrop` runs on this (UI) thread, so drop targets refuse drops
    /// that started from AetherShell itself.
    pub static DRAG_OUT_ACTIVE: Cell<bool> = const { Cell::new(false) };
}

/// Whether a drag started by AetherShell is in progress on this thread.
pub fn drag_out_active() -> bool {
    DRAG_OUT_ACTIVE.with(Cell::get)
}

/// Sets [`DRAG_OUT_ACTIVE`] for the guard's lifetime (cleared even on unwind).
struct DragOutGuard(bool);

impl DragOutGuard {
    fn start() -> Self {
        Self(DRAG_OUT_ACTIVE.with(|d| d.replace(true)))
    }
}

impl Drop for DragOutGuard {
    fn drop(&mut self) {
        DRAG_OUT_ACTIVE.with(|d| d.set(self.0));
    }
}

/// Everything written to the clipboard in one `OpenClipboard` session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipPayload {
    pub paths: Vec<String>,
    /// Full `CF_DIBV5` block (BITMAPV5HEADER + bottom-up straight-alpha BGRA).
    pub dibv5: Option<Vec<u8>>,
    /// Registered `"PNG"` bytes.
    pub png: Option<Vec<u8>>,
    /// `true` writes [`SELF_COPY_FORMAT`] so clipboard history skips it (history re-copies only).
    pub self_tag: bool,
}

/// Clipboard formats a payload produces, in write order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipFormat {
    Hdrop,
    PreferredDropEffect,
    DibV5,
    Png,
    SelfTag,
}

impl ClipPayload {
    /// Plain file payload (`CF_HDROP` + drop effect).
    pub fn files(paths: Vec<String>, self_tag: bool) -> Self {
        Self {
            paths,
            dibv5: None,
            png: None,
            self_tag,
        }
    }

    pub fn formats(&self) -> Vec<ClipFormat> {
        let mut out = Vec::with_capacity(5);
        if !self.paths.is_empty() {
            out.push(ClipFormat::Hdrop);
            out.push(ClipFormat::PreferredDropEffect);
        }
        if self.dibv5.is_some() {
            out.push(ClipFormat::DibV5);
        }
        if self.png.is_some() {
            out.push(ClipFormat::Png);
        }
        if self.self_tag && !out.is_empty() {
            out.push(ClipFormat::SelfTag);
        }
        out
    }
}

/// Builds raw `DROPFILES` + UTF-16LE double-NUL-terminated byte payload for `CF_HDROP`.
pub fn build_hdrop_bytes(paths: &[String]) -> Vec<u8> {
    let header_len = 20usize;
    let total_chars: usize = paths.iter().map(|p| p.encode_utf16().count() + 1).sum::<usize>() + 1;
    let mut out = Vec::with_capacity(header_len + total_chars * 2);
    // DROPFILES struct: pFiles=20, pt=(0,0), fNC=0, fWide=1
    out.extend_from_slice(&(header_len as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&1i32.to_le_bytes());
    for p in paths {
        for u in p.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// `CF_DIBV5` block from straight RGBA: BI_BITFIELDS 32 bpp, sRGB, bottom-up rows, BGRA order.
/// The OS synthesizes `CF_DIB` / `CF_BITMAP` from it.
pub fn build_dibv5(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let px = (width as usize).checked_mul(height as usize)?;
    if width == 0 || height == 0 || rgba.len() != px.checked_mul(4)? {
        return None;
    }
    let size_image = u32::try_from(px * 4).ok()?;
    let mut out = Vec::with_capacity(BITMAPV5HEADER_LEN + px * 4);
    let push32 = |o: &mut Vec<u8>, v: u32| o.extend_from_slice(&v.to_le_bytes());
    push32(&mut out, BITMAPV5HEADER_LEN as u32); // bV5Size
    out.extend_from_slice(&(width as i32).to_le_bytes()); // bV5Width
    out.extend_from_slice(&(height as i32).to_le_bytes()); // bV5Height (+ = bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    push32(&mut out, BI_BITFIELDS_V); // bV5Compression
    push32(&mut out, size_image); // bV5SizeImage
    push32(&mut out, 2835); // bV5XPelsPerMeter (72 dpi)
    push32(&mut out, 2835); // bV5YPelsPerMeter
    push32(&mut out, 0); // bV5ClrUsed
    push32(&mut out, 0); // bV5ClrImportant
    push32(&mut out, 0x00FF_0000); // bV5RedMask
    push32(&mut out, 0x0000_FF00); // bV5GreenMask
    push32(&mut out, 0x0000_00FF); // bV5BlueMask
    push32(&mut out, 0xFF00_0000); // bV5AlphaMask
    push32(&mut out, LCS_SRGB); // bV5CSType
    out.extend_from_slice(&[0u8; 36]); // bV5Endpoints (CIEXYZTRIPLE)
    push32(&mut out, 0); // bV5GammaRed
    push32(&mut out, 0); // bV5GammaGreen
    push32(&mut out, 0); // bV5GammaBlue
    push32(&mut out, LCS_GM_IMAGES); // bV5Intent
    push32(&mut out, 0); // bV5ProfileData
    push32(&mut out, 0); // bV5ProfileSize
    push32(&mut out, 0); // bV5Reserved
    debug_assert_eq!(out.len(), BITMAPV5HEADER_LEN);
    let stride = width as usize * 4;
    for row in rgba.chunks_exact(stride).rev() {
        for p in row.chunks_exact(4) {
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    Some(out)
}

fn is_still_image_ext(path: &str) -> Option<&'static str> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" => Some("jpg"),
        "webp" => Some("webp"),
        _ => None,
    }
}

/// One still image → `CF_HDROP` + `CF_DIBV5` + `"PNG"` (raw bytes for `.png`, else re-encoded).
/// Anything else, over 64 MB, or over [`MAX_PIXELS`] → `CF_HDROP` only.
/// `self_tag = false` (new copy → captured into instant clipboard). Run off the UI thread.
pub fn build_image_clip_payload(path: &str) -> ClipPayload {
    let mut p = ClipPayload::files(vec![path.to_string()], false);
    let Some(kind) = is_still_image_ext(path) else {
        return p;
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return p;
    };
    if !meta.is_file() || meta.len() > MAX_CLIP_IMAGE_BYTES {
        return p;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return p;
    };
    let Some(rgba) = decode_capped(&bytes) else {
        return p;
    };
    let (w, h) = rgba.dimensions();
    p.dibv5 = build_dibv5(w, h, rgba.as_raw());
    p.png = if kind == "png" {
        Some(bytes)
    } else {
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .ok()
            .map(|_| out)
    };
    p
}

/// Payload for an arbitrary selection: a single still image gets image formats, else files only.
pub fn build_clip_payload(paths: &[String]) -> ClipPayload {
    match paths {
        [one] => build_image_clip_payload(one),
        _ => ClipPayload::files(paths.to_vec(), false),
    }
}

fn decode_capped(bytes: &[u8]) -> Option<image::RgbaImage> {
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if u64::from(w) * u64::from(h) > MAX_PIXELS || w == 0 || h == 0 {
        return None;
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    limits.max_alloc = Some(MAX_PIXELS * 4 + 64 * 1024 * 1024);
    reader.limits(limits);
    Some(reader.decode().ok()?.to_rgba8())
}

fn hdrop_formatetc() -> FORMATETC {
    formatetc(CF_HDROP_FMT)
}

fn formatetc(cf: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn hglobal_fmt(fmt: *const FORMATETC) -> Option<FORMATETC> {
    if fmt.is_null() {
        return None;
    }
    // SAFETY: valid pointer per COM contract when non-null.
    let f = unsafe { *fmt };
    ((f.tymed & (TYMED_HGLOBAL.0 as u32)) != 0 && f.dwAspect == DVASPECT_CONTENT.0).then_some(f)
}

unsafe fn alloc_hglobal(bytes: &[u8]) -> Result<HGLOBAL> {
    let hg = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
    let ptr = GlobalLock(hg) as *mut u8;
    if ptr.is_null() {
        let _ = GlobalFree(Some(hg));
        return Err(E_INVALIDARG.into());
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    let _ = GlobalUnlock(hg);
    Ok(hg)
}

unsafe fn read_hglobal(hg: HGLOBAL) -> Option<Vec<u8>> {
    let size = GlobalSize(hg);
    let ptr = GlobalLock(hg) as *const u8;
    if ptr.is_null() {
        return None;
    }
    let out = std::slice::from_raw_parts(ptr, size).to_vec();
    let _ = GlobalUnlock(hg);
    Some(out)
}

/// Sets one clipboard format from bytes; frees the HGLOBAL if the OS rejects it.
unsafe fn set_clip(fmt: u32, bytes: &[u8]) -> std::result::Result<(), String> {
    let hg = alloc_hglobal(bytes).map_err(|e| format!("GlobalAlloc: {e}"))?;
    if SetClipboardData(fmt, Some(HANDLE(hg.0))).is_err() {
        let _ = GlobalFree(Some(hg));
        return Err(format!("SetClipboardData({fmt}) failed"));
    }
    Ok(())
}

/// Writes `p` in ONE `OpenClipboard` session (5×10 ms retry) so formats never wipe each other.
/// `OpenClipboard(None)` from a job thread is fine (immediate data, no delayed rendering).
pub fn write_clipboard(owner: Option<HWND>, p: &ClipPayload) -> std::result::Result<(), String> {
    let formats = p.formats();
    if formats.is_empty() {
        return Err("No files selected".into());
    }
    // SAFETY: Win32 clipboard sequence opens with owner HWND, transfers HGLOBAL ownership to OS on
    // success, and always closes.
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(owner).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return Err("OpenClipboard failed (clipboard busy)".into());
        }
        let res = (|| {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard: {e}"))?;
            for f in formats {
                match f {
                    ClipFormat::Hdrop => set_clip(u32::from(CF_HDROP_FMT), &build_hdrop_bytes(&p.paths))?,
                    ClipFormat::PreferredDropEffect => {
                        let id = RegisterClipboardFormatW(&HSTRING::from("Preferred DropEffect"));
                        if id != 0 {
                            let _ = set_clip(id, &DROPEFFECT_COPY.0.to_le_bytes());
                        }
                    }
                    ClipFormat::DibV5 => {
                        if let Some(d) = &p.dibv5 {
                            let _ = set_clip(u32::from(CF_DIBV5_FMT), d);
                        }
                    }
                    ClipFormat::Png => {
                        let id = RegisterClipboardFormatW(&HSTRING::from("PNG"));
                        if let (true, Some(png)) = (id != 0, &p.png) {
                            let _ = set_clip(id, png);
                        }
                    }
                    ClipFormat::SelfTag => {
                        let id =
                            RegisterClipboardFormatW(&HSTRING::from(SELF_COPY_FORMAT));
                        if id != 0 {
                            let _ = set_clip(id, &1u32.to_le_bytes());
                        }
                    }
                }
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

/// Places one or more file/image paths onto the Windows clipboard as `CF_HDROP` with
/// `Preferred DropEffect = COPY`, tagged as a self-copy (legacy callers / history re-copies).
pub fn copy_files_to_clipboard(hwnd: Option<HWND>, paths: &[String]) -> std::result::Result<(), String> {
    if paths.is_empty() {
        return Err("No files selected".into());
    }
    write_clipboard(hwnd, &ClipPayload::files(paths.to_vec(), true))
}

/// The Recent panel's "Copy" payload for one capture: `CF_HDROP` (+ drop effect) so chat apps and
/// Explorer paste the file, plus `"PNG"` and `CF_DIBV5` so image editors paste pixels. Errors when
/// the file is gone or the image can't be decoded (a capture always is one).
pub fn capture_payload(path: &Path) -> std::result::Result<ClipPayload, String> {
    let meta = std::fs::metadata(path).map_err(|_| "Screenshot not found".to_string())?;
    if !meta.is_file() {
        return Err("Screenshot not found".into());
    }
    let text = path.to_str().ok_or("Screenshot path isn't valid Unicode")?;
    let payload = build_image_clip_payload(text);
    if payload.dibv5.is_none() || payload.png.is_none() {
        return Err("Couldn't read that screenshot".into());
    }
    Ok(payload)
}

/// Copies a capture so it pastes everywhere: `CF_HDROP` + `PNG` + `CF_DIBV5` written in a single
/// `OpenClipboard` session ([`write_clipboard`]). Not self-tagged: the copy lands in clipboard
/// history like any other. Decodes the image: call off the UI thread for large captures.
pub fn copy_capture(path: &Path) -> std::result::Result<(), String> {
    write_clipboard(None, &capture_payload(path)?)
}

/// Outcome of a modal OLE drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragResult {
    Dropped,
    Cancelled,
    /// `DoDragDrop` failed (e.g. OLE not initialized); carries the HRESULT.
    Failed(i32),
}

impl DragResult {
    pub fn from_hresult(hr: HRESULT) -> Self {
        if hr == DRAGDROP_S_DROP {
            Self::Dropped
        } else if hr.is_err() {
            Self::Failed(hr.0)
        } else {
            Self::Cancelled
        }
    }
}

/// Premultiplied BGRA thumbnail for the drag image (e.g. `MediaItem.thumb_bgra`).
#[derive(Debug, Clone, Copy)]
pub struct DragThumb<'a> {
    pub width: u32,
    pub height: u32,
    pub bgra: &'a [u8],
}

/// Box-filter downscale (never upscale) of premultiplied BGRA to fit `max`×`max`.
pub fn fit_thumb(width: u32, height: u32, bgra: &[u8], max: u32) -> Option<(u32, u32, Vec<u8>)> {
    if width == 0 || height == 0 || bgra.len() != (width as usize) * (height as usize) * 4 {
        return None;
    }
    let scale = (max as f32 / width.max(height) as f32).min(1.0);
    let tw = ((width as f32 * scale).round() as u32).max(1);
    let th = ((height as f32 * scale).round() as u32).max(1);
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for ty in 0..th {
        let y0 = ty * height / th;
        let y1 = ((ty + 1) * height / th).max(y0 + 1);
        for tx in 0..tw {
            let x0 = tx * width / tw;
            let x1 = ((tx + 1) * width / tw).max(x0 + 1);
            let mut acc = [0u32; 4];
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = ((y * width + x) * 4) as usize;
                    for c in 0..4 {
                        acc[c] += u32::from(bgra[i + c]);
                    }
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            let o = ((ty * tw + tx) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / n) as u8;
            }
        }
    }
    Some((tw, th, out))
}

/// Premultiplied top-down 32 bpp DIB section for `SHDRAGIMAGE`.
unsafe fn create_premul_bitmap(w: u32, h: u32, bgra: &[u8]) -> Option<HBITMAP> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    if bits.is_null() {
        let _ = DeleteObject(hbmp.into());
        return None;
    }
    std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
    Some(hbmp)
}

/// Attaches a drag image via `IDragSourceHelper::InitializeFromBitmap` (needs our `SetData`).
fn attach_drag_image(data_obj: &IDataObject, thumb: DragThumb<'_>) {
    let Some((w, h, px)) = fit_thumb(thumb.width, thumb.height, thumb.bgra, DRAG_THUMB_PX) else {
        return;
    };
    // SAFETY: COM on this (UI, OLE-initialized) thread; the helper owns the HBITMAP on success,
    // otherwise we delete it.
    unsafe {
        let Ok(helper) = CoCreateInstance::<_, IDragSourceHelper>(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER)
        else {
            return;
        };
        let Some(hbmp) = create_premul_bitmap(w, h, &px) else {
            return;
        };
        let img = SHDRAGIMAGE {
            sizeDragImage: SIZE { cx: w as i32, cy: h as i32 },
            ptOffset: POINT { x: (w / 2) as i32, y: h as i32 },
            hbmpDragImage: hbmp,
            crColorKey: COLORREF(0xFFFF_FFFF),
        };
        if helper.InitializeFromBitmap(&img, data_obj).is_err() {
            let _ = DeleteObject(hbmp.into());
        }
    }
}

/// Modal native OLE drag for `paths` (COPY | LINK, never MOVE) with an optional 96 px preview.
/// Call ONLY while `APP` is not borrowed (re-enters window message loop inside Explorer/apps).
pub fn drag_files_with(paths: &[String], thumb: Option<DragThumb<'_>>) -> DragResult {
    if paths.is_empty() {
        return DragResult::Cancelled;
    }
    let data_obj: IDataObject = HdropDataObject {
        bytes: build_hdrop_bytes(paths),
        extra: RefCell::new(Vec::new()),
    }
    .into();
    if let Some(t) = thumb {
        attach_drag_image(&data_obj, t);
    }
    let drop_src: IDropSource = HdropDropSource.into();
    let mut effect = DROPEFFECT(0);
    let _self_drag = DragOutGuard::start();
    // SAFETY: OleInitialize has been called on the UI thread; COM interfaces stay valid during call.
    let hr = unsafe { DoDragDrop(&data_obj, &drop_src, DROPEFFECT_COPY | DROPEFFECT_LINK, &mut effect) };
    match DragResult::from_hresult(hr) {
        // Let go where nothing takes files.
        DragResult::Dropped if effect.0 == 0 => DragResult::Cancelled,
        r => r,
    }
}

#[implement(IDataObject)]
struct HdropDataObject {
    bytes: Vec<u8>,
    /// Formats stored by `SetData` (drag image helper, drop descriptions, …).
    extra: RefCell<Vec<(FORMATETC, Vec<u8>)>>,
}

impl HdropDataObject {
    fn stored(&self, cf: u16) -> Option<Vec<u8>> {
        self.extra.borrow().iter().find(|(f, _)| f.cfFormat == cf).map(|(_, b)| b.clone())
    }

    fn all_formats(&self) -> Vec<FORMATETC> {
        let mut v = vec![hdrop_formatetc()];
        v.extend(self.extra.borrow().iter().map(|(f, _)| formatetc(f.cfFormat)));
        v
    }
}

impl IDataObject_Impl for HdropDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> Result<STGMEDIUM> {
        let f = hglobal_fmt(pformatetcin).ok_or(windows::core::Error::from(DV_E_FORMATETC))?;
        let bytes = if f.cfFormat == CF_HDROP_FMT {
            self.bytes.clone()
        } else {
            self.stored(f.cfFormat).ok_or(windows::core::Error::from(DV_E_FORMATETC))?
        };
        // SAFETY: fresh HGLOBAL handed to the caller, who releases it via `ReleaseStgMedium`.
        let hg = unsafe { alloc_hglobal(&bytes)? };
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hg },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(&self, _pformatetc: *const FORMATETC, _pmedium: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        match hglobal_fmt(pformatetc) {
            Some(f) if f.cfFormat == CF_HDROP_FMT || self.stored(f.cfFormat).is_some() => S_OK,
            _ => DV_E_FORMATETC,
        }
    }

    fn GetCanonicalFormatEtc(&self, _pformatectin: *const FORMATETC, pformatetcout: *mut FORMATETC) -> HRESULT {
        if !pformatetcout.is_null() {
            // SAFETY: caller-provided out pointer.
            unsafe {
                (*pformatetcout).ptd = std::ptr::null_mut();
            }
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(&self, pformatetc: *const FORMATETC, pmedium: *const STGMEDIUM, frelease: BOOL) -> Result<()> {
        if pformatetc.is_null() || pmedium.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: non-null COM in-parameters.
        let (f, medium) = unsafe { (*pformatetc, &*pmedium) };
        if f.cfFormat == CF_HDROP_FMT {
            return Err(DV_E_FORMATETC.into());
        }
        if medium.tymed != TYMED_HGLOBAL.0 as u32 {
            return Err(DV_E_TYMED.into());
        }
        // SAFETY: tymed checked → `hGlobal` is the active union member.
        let bytes = unsafe { read_hglobal(medium.u.hGlobal) }.ok_or(windows::core::Error::from(E_INVALIDARG))?;
        {
            let mut extra = self.extra.borrow_mut();
            extra.retain(|(e, _)| e.cfFormat != f.cfFormat);
            extra.push((formatetc(f.cfFormat), bytes));
        }
        if frelease.as_bool() {
            // SAFETY: with fRelease we own the medium and must release it exactly once.
            unsafe { ReleaseStgMedium(pmedium as *mut STGMEDIUM) };
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        Ok(FormatEnum {
            formats: self.all_formats(),
            idx: AtomicUsize::new(0),
        }
        .into())
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: windows::core::Ref<'_, IAdviseSink>,
    ) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IEnumFORMATETC)]
struct FormatEnum {
    formats: Vec<FORMATETC>,
    idx: AtomicUsize,
}

impl IEnumFORMATETC_Impl for FormatEnum_Impl {
    fn Next(&self, celt: u32, rgelt: *mut FORMATETC, pceltfetched: *mut u32) -> HRESULT {
        if rgelt.is_null() || (celt > 1 && pceltfetched.is_null()) {
            return E_INVALIDARG;
        }
        let start = self.idx.load(Ordering::Acquire).min(self.formats.len());
        let n = (celt as usize).min(self.formats.len() - start);
        for i in 0..n {
            // SAFETY: caller provides room for `celt` elements.
            unsafe {
                *rgelt.add(i) = self.formats[start + i];
            }
        }
        self.idx.store(start + n, Ordering::Release);
        if !pceltfetched.is_null() {
            // SAFETY: caller-provided out pointer.
            unsafe {
                *pceltfetched = n as u32;
            }
        }
        if n == celt as usize {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, celt: u32) -> Result<()> {
        let cur = self.idx.load(Ordering::Acquire);
        let next = cur.saturating_add(celt as usize);
        self.idx.store(next.min(self.formats.len()), Ordering::Release);
        if next > self.formats.len() {
            return Err(S_FALSE.into());
        }
        Ok(())
    }

    fn Reset(&self) -> Result<()> {
        self.idx.store(0, Ordering::Release);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumFORMATETC> {
        Ok(FormatEnum {
            formats: self.formats.clone(),
            idx: AtomicUsize::new(self.idx.load(Ordering::Acquire)),
        }
        .into())
    }
}

#[implement(IDropSource)]
struct HdropDropSource;

impl IDropSource_Impl for HdropDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if (grfkeystate & MK_LBUTTON) == MODIFIERKEYS_FLAGS(0) {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_payload_carries_files_png_and_dibv5_in_one_session() {
        let dir = std::env::temp_dir().join(format!("aether-copy-capture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.png");
        image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 255])).save(&png).unwrap();
        let p = capture_payload(&png).unwrap();
        assert_eq!(p.formats(), [ClipFormat::Hdrop, ClipFormat::PreferredDropEffect, ClipFormat::DibV5, ClipFormat::Png]);
        assert_eq!(p.paths, [png.to_string_lossy().into_owned()]);
        assert!(!p.self_tag, "captures enter clipboard history");
        assert_eq!(p.png.as_deref(), Some(std::fs::read(&png).unwrap().as_slice()), "PNG bytes verbatim");
        let dib = p.dibv5.unwrap();
        assert_eq!(dib.len(), BITMAPV5HEADER_LEN + 3 * 2 * 4);
        assert_eq!(&dib[BITMAPV5HEADER_LEN..BITMAPV5HEADER_LEN + 4], &[30, 20, 10, 255], "BGRA");

        let jpg = dir.join("shot.jpg");
        image::RgbImage::from_pixel(4, 4, image::Rgb([200, 0, 0])).save(&jpg).unwrap();
        let p = capture_payload(&jpg).unwrap();
        assert!(p.png.as_deref().is_some_and(|b| b.starts_with(b"\x89PNG")), "JPEG re-encoded as PNG");

        let txt = dir.join("note.txt");
        std::fs::write(&txt, b"not an image").unwrap();
        assert!(capture_payload(&txt).is_err());
        assert_eq!(capture_payload(&dir.join("missing.png")).unwrap_err(), "Screenshot not found");
        assert!(copy_capture(&dir.join("missing.png")).is_err(), "never touches the clipboard on error");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drag_out_flag_is_scoped() {
        assert!(!drag_out_active());
        {
            let _g = DragOutGuard::start();
            assert!(drag_out_active());
        }
        assert!(!drag_out_active());
    }

    #[test]
    fn hdrop_bytes_encode_utf16_dropfiles_header() {
        let paths = vec![r"C:\A\one.png".to_string(), r"C:\A\two.txt".to_string()];
        let bytes = build_hdrop_bytes(&paths);
        assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 20);
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 1);
        let u16s: Vec<u16> = bytes[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let expected: Vec<u16> = r"C:\A\one.png"
            .encode_utf16()
            .chain(Some(0))
            .chain(r"C:\A\two.txt".encode_utf16())
            .chain([0, 0])
            .collect();
        assert_eq!(u16s, expected);
    }

    #[test]
    fn payload_format_selection() {
        let multi = ClipPayload::files(vec!["a".into(), "b".into()], false);
        assert_eq!(multi.formats(), vec![ClipFormat::Hdrop, ClipFormat::PreferredDropEffect]);
        let history = ClipPayload::files(vec!["a".into()], true);
        assert_eq!(history.formats().last(), Some(&ClipFormat::SelfTag));
        let img = ClipPayload {
            paths: vec!["a.png".into()],
            dibv5: Some(vec![0]),
            png: Some(vec![1]),
            self_tag: false,
        };
        assert_eq!(
            img.formats(),
            vec![ClipFormat::Hdrop, ClipFormat::PreferredDropEffect, ClipFormat::DibV5, ClipFormat::Png]
        );
        assert!(ClipPayload::default().formats().is_empty());
    }

    #[test]
    fn dibv5_header_and_bottom_up_bgra() {
        // 1×2: top red half-transparent, bottom blue opaque (straight RGBA).
        let rgba = [255, 0, 0, 128, 0, 0, 255, 255];
        let d = build_dibv5(1, 2, &rgba).unwrap();
        let u32_at = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
        assert_eq!(u32_at(0), 124);
        assert_eq!(u32_at(4), 1);
        assert_eq!(u32_at(8) as i32, 2, "positive height = bottom-up");
        assert_eq!(u32_at(16), BI_BITFIELDS_V);
        assert_eq!(u32_at(20), 8);
        assert_eq!((u32_at(40), u32_at(44), u32_at(48), u32_at(52)), (0xFF0000, 0xFF00, 0xFF, 0xFF00_0000));
        assert_eq!(u32_at(56), LCS_SRGB);
        assert_eq!(u32_at(108), LCS_GM_IMAGES);
        assert_eq!(&d[124..], &[255, 0, 0, 255, 0, 0, 255, 128], "bottom row first, BGRA, straight alpha");
        assert!(build_dibv5(2, 2, &rgba).is_none());
        assert!(build_dibv5(0, 0, &[]).is_none());
    }

    fn temp_file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("aether-oledrag-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join(name)
    }

    #[test]
    fn image_payload_png_keeps_raw_bytes() {
        let path = temp_file("t.png");
        let img = image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8 * 80, y as u8 * 100, 7, 200]));
        img.save(&path).unwrap();
        let p = build_image_clip_payload(&path.to_string_lossy());
        assert_eq!(p.paths.len(), 1);
        assert!(!p.self_tag, "new copies must reach the instant clipboard");
        assert_eq!(p.png.as_deref(), Some(std::fs::read(&path).unwrap().as_slice()));
        let d = p.dibv5.expect("dibv5");
        assert_eq!(d.len(), 124 + 3 * 2 * 4);
        // Bottom-left pixel (x=0,y=1) is first: R=0,G=100,B=7,A=200 → BGRA.
        assert_eq!(&d[124..128], &[7, 100, 0, 200]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn image_payload_jpg_reencodes_png_and_others_are_files_only() {
        let jpg = temp_file("t.jpg");
        image::RgbImage::from_pixel(4, 4, image::Rgb([10, 20, 30])).save(&jpg).unwrap();
        let p = build_image_clip_payload(&jpg.to_string_lossy());
        let png = p.png.expect("png");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert!(p.dibv5.is_some());

        let txt = temp_file("t.txt");
        std::fs::write(&txt, b"hello").unwrap();
        let p = build_image_clip_payload(&txt.to_string_lossy());
        assert_eq!(p.formats(), vec![ClipFormat::Hdrop, ClipFormat::PreferredDropEffect]);

        let corrupt = temp_file("bad.png");
        std::fs::write(&corrupt, b"not a png").unwrap();
        let p = build_image_clip_payload(&corrupt.to_string_lossy());
        assert!(p.dibv5.is_none() && p.png.is_none());

        let multi = build_clip_payload(&[jpg.to_string_lossy().into_owned(), txt.to_string_lossy().into_owned()]);
        assert!(multi.dibv5.is_none() && multi.png.is_none() && multi.paths.len() == 2);
        for f in [jpg, txt, corrupt] {
            let _ = std::fs::remove_file(f);
        }
    }

    #[test]
    fn drag_result_mapping() {
        assert_eq!(DragResult::from_hresult(DRAGDROP_S_DROP), DragResult::Dropped);
        assert_eq!(DragResult::from_hresult(DRAGDROP_S_CANCEL), DragResult::Cancelled);
        assert_eq!(DragResult::from_hresult(E_INVALIDARG), DragResult::Failed(E_INVALIDARG.0));
        assert_eq!(drag_files_with(&[], None), DragResult::Cancelled);
    }

    #[test]
    fn fit_thumb_downscales_and_preserves_aspect() {
        let src = vec![255u8; 200 * 100 * 4];
        let (w, h, px) = fit_thumb(200, 100, &src, 96).unwrap();
        assert_eq!((w, h), (96, 48));
        assert!(px.iter().all(|&b| b == 255));
        let (w, h, _) = fit_thumb(10, 20, &vec![0u8; 800], 96).unwrap();
        assert_eq!((w, h), (10, 20), "never upscales");
        assert!(fit_thumb(2, 2, &[0; 3], 96).is_none());
    }

    #[test]
    fn data_object_set_get_enum_roundtrip() {
        let obj: IDataObject = HdropDataObject {
            bytes: build_hdrop_bytes(&["C:\\a.png".into()]),
            extra: RefCell::new(Vec::new()),
        }
        .into();
        let cf = 0xC123u16;
        let fmt = formatetc(cf);
        // SAFETY: COM calls on an in-proc object; mediums released per contract.
        unsafe {
            assert_eq!(obj.QueryGetData(&fmt), DV_E_FORMATETC);
            let hg = alloc_hglobal(b"drag-image-bits").unwrap();
            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: hg },
                pUnkForRelease: ManuallyDrop::new(None),
            };
            obj.SetData(&fmt, &medium, true).unwrap(); // releases `hg`
            assert_eq!(obj.QueryGetData(&fmt), S_OK);
            let mut got = obj.GetData(&fmt).unwrap();
            assert_eq!(read_hglobal(got.u.hGlobal).unwrap(), b"drag-image-bits");
            ReleaseStgMedium(&mut got);
            let mut hd = obj.GetData(&hdrop_formatetc()).unwrap();
            assert_eq!(u32::from_le_bytes(read_hglobal(hd.u.hGlobal).unwrap()[0..4].try_into().unwrap()), 20);
            ReleaseStgMedium(&mut hd);

            let en = obj.EnumFormatEtc(DATADIR_GET.0 as u32).unwrap();
            let mut buf = [FORMATETC::default(); 4];
            let mut n = 0u32;
            let hr = en.Next(&mut buf, Some(&mut n));
            assert_eq!(hr, S_FALSE);
            assert_eq!(n, 2);
            assert_eq!((buf[0].cfFormat, buf[1].cfFormat), (CF_HDROP_FMT, cf));
            en.Reset().unwrap();
            let mut one = [FORMATETC::default(); 1];
            assert_eq!(en.Next(&mut one, None), S_OK);
            assert_eq!(one[0].cfFormat, CF_HDROP_FMT);

            // HDROP is immutable through SetData; non-HGLOBAL mediums are refused.
            let bad = STGMEDIUM { tymed: 0, u: STGMEDIUM_0 { hGlobal: HGLOBAL::default() }, pUnkForRelease: ManuallyDrop::new(None) };
            assert!(obj.SetData(&fmt, &bad, false).is_err());
            assert!(obj.SetData(&hdrop_formatetc(), &bad, false).is_err());
        }
    }

    #[test]
    fn hdrop_bytes_roundtrip_through_the_drop_parser() {
        let paths = vec![r"C:\a b\x.png".to_string(), r"D:\ü.txt".to_string()];
        let back: Vec<String> = crate::drop::parse_hdrop_bytes(&build_hdrop_bytes(&paths))
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(back, paths);
        assert_eq!(build_hdrop_bytes(&[]).len(), 22, "header + final NUL");
    }
}
