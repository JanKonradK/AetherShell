//! Hide and restore the Explorer desktop icons (Full Shell), runtime only.
//!
//! Finds `Progman` / `WorkerW` -> `SHELLDLL_DefView` -> `SysListView32 "FolderView"` and shows or
//! hides that window with `ShowWindowAsync`. Nothing is persisted: an Explorer restart shows the
//! icons again, and the user's own "Show desktop icons" setting is only ever *read*
//! (`SHGetSetSettings(SSF_HIDEICONS, FALSE)`), never written. `WM_COMMAND 0x7402` is never sent
//! (it toggles and persists `HideIcons`).

use windows::core::{w, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Shell::{SHGetSetSettings, SHELLSTATEA, SSF_HIDEICONS};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, IsWindowVisible, ShowWindowAsync, SW_HIDE,
    SW_SHOWNA,
};

/// `SHELLSTATE::fHideIcons` bit inside the first bitfield DWORD.
const HIDE_ICONS_BIT: i32 = 1 << 12;

/// The desktop folder view (`SysListView32` under `SHELLDLL_DefView`), if Explorer has one.
pub fn find_folder_view() -> Option<HWND> {
    // SAFETY: plain window lookups; every handle is only used for further lookups.
    unsafe {
        if let Ok(progman) = FindWindowW(w!("Progman"), None) {
            if let Some(lv) = list_view_under(progman) {
                return Some(lv);
            }
            // 24H2 can parent DefView under a WorkerW child of Progman.
            let mut child: Option<HWND> = None;
            while let Ok(worker) = FindWindowExW(Some(progman), child, w!("WorkerW"), None) {
                if let Some(lv) = list_view_under(worker) {
                    return Some(lv);
                }
                child = Some(worker);
            }
        }
        // Classic wallpaper-slideshow layout: DefView under a top-level WorkerW.
        let mut found: Option<HWND> = None;
        let _ = EnumWindows(Some(enum_worker), LPARAM(std::ptr::from_mut(&mut found) as isize));
        found
    }
}

/// `FolderView` list view under `parent`'s `SHELLDLL_DefView`.
unsafe fn list_view_under(parent: HWND) -> Option<HWND> {
    // SAFETY: window lookups by class name; a stale parent only finds nothing.
    unsafe {
        let defview = FindWindowExW(Some(parent), None, w!("SHELLDLL_DefView"), None).ok()?;
        FindWindowExW(Some(defview), None, w!("SysListView32"), w!("FolderView"))
            .or_else(|_| FindWindowExW(Some(defview), None, w!("SysListView32"), None))
            .ok()
    }
}

unsafe extern "system" fn enum_worker(hwnd: HWND, lp: LPARAM) -> BOOL {
    let mut class = [0u16; 16];
    // SAFETY: `class` length is passed by the slice; `lp` points at the caller's `Option<HWND>`.
    unsafe {
        let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
        if String::from_utf16_lossy(&class[..n]) != "WorkerW" {
            return BOOL(1);
        }
        match list_view_under(hwnd) {
            Some(lv) => {
                *(lp.0 as *mut Option<HWND>) = Some(lv);
                BOOL(0)
            }
            None => BOOL(1),
        }
    }
}

/// Hides (`true`) or shows the desktop icons. `Ok(true)` when the visible state changed.
///
/// When the user already hides desktop icons in Explorer, nothing is touched in either direction
/// (`Ok(false)`), so restoring never shows icons the user had hidden.
pub fn set_hidden(hidden: bool) -> Result<bool, String> {
    if user_hides_icons() {
        return Ok(false);
    }
    let lv = find_folder_view().ok_or_else(|| "Couldn't find the desktop icons".to_string())?;
    // SAFETY: `lv` is a window handle just returned by FindWindowExW; a stale handle only fails.
    unsafe {
        if plan(IsWindowVisible(lv).as_bool(), hidden).is_none() {
            return Ok(false);
        }
        // Async: never blocks on a hung Explorer.
        let cmd = if hidden { SW_HIDE } else { SW_SHOWNA };
        if ShowWindowAsync(lv, cmd).as_bool() {
            Ok(true)
        } else {
            Err("Windows refused to change the desktop icons".into())
        }
    }
}

/// `Some(new_visible)` when a change is needed.
fn plan(visible: bool, hidden: bool) -> Option<bool> {
    (visible == hidden).then_some(!hidden)
}

/// Whether the user already hides desktop icons in Explorer (View ▸ Show desktop icons off).
/// Read-only (`bSet = FALSE`).
pub fn user_hides_icons() -> bool {
    let mut ss = SHELLSTATEA::default();
    // SAFETY: read-only query (bSet = FALSE) into a properly sized struct.
    unsafe { SHGetSetSettings(Some(&mut ss), SSF_HIDEICONS, false) };
    hide_icons_from_bits(ss._bitfield1)
}

fn hide_icons_from_bits(bits: i32) -> bool {
    bits & HIDE_ICONS_BIT != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_only_changes_when_needed() {
        assert_eq!(plan(true, true), Some(false));
        assert_eq!(plan(false, false), Some(true));
        assert_eq!(plan(true, false), None);
        assert_eq!(plan(false, true), None);
    }

    #[test]
    fn hide_icons_bit() {
        assert!(!hide_icons_from_bits(0));
        assert!(hide_icons_from_bits(1 << 12));
        assert!(!hide_icons_from_bits(!(1 << 12)));
    }

    #[test]
    fn live_reads_are_side_effect_free() {
        // Never calls `set_hidden`: that would change the live desktop.
        let a = user_hides_icons();
        assert_eq!(a, user_hides_icons());
        let _ = find_folder_view();
    }
}
