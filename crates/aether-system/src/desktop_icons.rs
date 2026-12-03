//! v5.1 seam: hide and restore the Explorer desktop icons (Full Shell) (owner W1B).
//!
//! W1B finds `Progman`/`WorkerW` -> `SHELLDLL_DefView` -> `SysListView32` and toggles it the way
//! Explorer's own "Show desktop icons" does, never touching the user's setting on disk.

use windows::Win32::Foundation::HWND;

/// The desktop folder view (`SysListView32` under `SHELLDLL_DefView`), if Explorer has one.
pub fn find_folder_view() -> Option<HWND> {
    // TODO(seam): W1B.
    None
}

/// Hides (`true`) or shows the desktop icons. `Ok(true)` when the visible state changed.
pub fn set_hidden(hidden: bool) -> Result<bool, String> {
    // TODO(seam): W1B.
    let _ = hidden;
    Err("Desktop icon control isn't available yet".into())
}

/// Whether the user already hides desktop icons in Explorer (View ▸ Show desktop icons off), so
/// restoring never shows icons the user had hidden.
pub fn user_hides_icons() -> bool {
    // TODO(seam): W1B reads `HideIcons`.
    false
}
