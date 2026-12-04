//! Outgoing data: native OLE drag (`CF_HDROP` + drag image) and one-session clipboard writes.
//!
//! v6.0-M1-W0 skeleton. Signatures mirror `aether-shell/src/ole_drag.rs` so the shell can later
//! become `pub use aether_oleio::drag::*;` without call-site changes. Bodies that need Win32 return
//! a neutral value until W1A moves them.

use std::cell::Cell;

use windows::Win32::Foundation::HWND;

/// Files above this size get `CF_HDROP` only (no decoded DIB / PNG).
pub const MAX_CLIP_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Longest side of the drag preview bitmap.
pub const DRAG_THUMB_PX: u32 = 96;
/// Registered clipboard format that marks AetherShell's own copies (same string as
/// `aether_launcher::clipboard::SELF_COPY_FORMAT`).
pub const SELF_COPY_FORMAT: &str = "AetherShell.InternalCopy";

thread_local! {
    static DRAG_OUT_ACTIVE: Cell<bool> = const { Cell::new(false) };
}

/// Whether a drag started by AetherShell is in progress on this thread.
pub fn drag_out_active() -> bool {
    DRAG_OUT_ACTIVE.with(Cell::get)
}

/// Everything written to the clipboard in one `OpenClipboard` session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipPayload {
    pub paths: Vec<String>,
    /// Full `CF_DIBV5` block (BITMAPV5HEADER + bottom-up straight-alpha BGRA).
    pub dibv5: Option<Vec<u8>>,
    /// Registered `"PNG"` bytes.
    pub png: Option<Vec<u8>>,
    /// `true` writes [`SELF_COPY_FORMAT`] so clipboard history skips it.
    pub self_tag: bool,
}

impl ClipPayload {
    /// Plain file payload (`CF_HDROP` + drop effect).
    pub fn files(paths: Vec<String>, self_tag: bool) -> Self {
        Self { paths, dibv5: None, png: None, self_tag }
    }
}

/// Outcome of a modal OLE drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragResult {
    Dropped,
    Cancelled,
    /// `DoDragDrop` failed (e.g. OLE not initialized); carries the HRESULT.
    Failed(i32),
}

/// Premultiplied BGRA thumbnail for the drag image.
#[derive(Debug, Clone, Copy)]
pub struct DragThumb<'a> {
    pub width: u32,
    pub height: u32,
    pub bgra: &'a [u8],
}

/// Raw `DROPFILES` + UTF-16LE double-NUL-terminated payload for `CF_HDROP`.
pub fn build_hdrop_bytes(paths: &[String]) -> Vec<u8> {
    const HEADER_LEN: u32 = 20;
    let mut out = Vec::with_capacity(HEADER_LEN as usize + 2);
    // DROPFILES: pFiles = 20, pt = (0, 0), fNC = 0, fWide = 1.
    for v in [HEADER_LEN as i32, 0, 0, 0, 1] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for p in paths {
        p.encode_utf16().chain(std::iter::once(0)).for_each(|u| out.extend_from_slice(&u.to_le_bytes()));
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// One still image -> `CF_HDROP` + `CF_DIBV5` + `"PNG"`. Skeleton: files only.
pub fn build_image_clip_payload(path: &str) -> ClipPayload {
    ClipPayload::files(vec![path.to_string()], false)
}

/// Writes `p` in one `OpenClipboard` session. Skeleton: not implemented yet.
pub fn write_clipboard(_owner: Option<HWND>, _p: &ClipPayload) -> Result<(), String> {
    Err("not yet".into())
}

/// Modal native OLE drag for `paths` (COPY | LINK, never MOVE). Skeleton: always cancelled.
pub fn drag_files_with(_paths: &[String], _thumb: Option<DragThumb<'_>>) -> DragResult {
    DragResult::Cancelled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdrop_bytes_roundtrip_through_the_drop_parser() {
        let paths = vec![r"C:\a b\x.png".to_string(), r"D:\ü.txt".to_string()];
        let bytes = build_hdrop_bytes(&paths);
        assert_eq!(&bytes[..4], &20u32.to_le_bytes());
        let back: Vec<String> = crate::drop::parse_hdrop_bytes(&bytes).into_iter().map(|p| p.to_string_lossy().into_owned()).collect();
        assert_eq!(back, paths);
        assert!(!drag_out_active());
        assert_eq!(drag_files_with(&paths, None), DragResult::Cancelled);
    }
}
