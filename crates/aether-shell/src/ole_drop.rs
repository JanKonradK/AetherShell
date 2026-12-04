//! Dock adapter over `aether_oleio::drop`: one OLE drop target on the Dock window that posts
//! `WM_APP_DOCK_DROP` (an owned `Box<DropPayload>`) to the bar, plus the Dock's tile zones.
//!
//! The shared target refuses our own drag-outs (`aether_oleio::drag::drag_out_active`), accepts
//! `CF_HDROP` only, and reports `DROPEFFECT_NONE` outside every published zone.

use std::cell::Cell;

use aether_oleio::drop as od;
use windows::Win32::Foundation::{HWND, LPARAM};

pub use od::{DropPayload, DropZone};

use crate::msg::WM_APP_DOCK_DROP;

thread_local! {
    /// The Dock window registered by [`register`] (raw `HWND`, `0` = none).
    static DOCK: Cell<isize> = const { Cell::new(0) };
}

fn dock() -> HWND {
    HWND(DOCK.with(Cell::get) as *mut _)
}

/// Dock-facing drag state: `slot` / `effect` only while the drag is over the Dock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropSession {
    pub accept: bool,
    pub slot: Option<usize>,
    pub effect: u32,
}

/// Publishes the Dock's tile rectangles (screen pixels; empty = the whole Dock accepts).
pub fn set_zones(zones: &[DropZone]) {
    let hwnd = dock();
    if !hwnd.is_invalid() {
        od::set_zones(hwnd, zones);
    }
}

/// The drag over the Dock right now (default when it is over another target or none).
pub fn session() -> DropSession {
    let s = od::session();
    if s.hwnd == 0 || s.hwnd != DOCK.with(Cell::get) {
        return DropSession::default();
    }
    DropSession { accept: s.accept, slot: s.slot, effect: s.effect }
}

/// Registers the Dock window as a drop target posting to the bar; `false` when OLE is unavailable.
pub fn register(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let ok = od::DropTarget::new(crate::app::windows().bar, WM_APP_DOCK_DROP).register(hwnd);
    if ok {
        DOCK.with(|d| d.set(hwnd.0 as isize));
    }
    ok
}

/// Undoes [`register`] (and forgets the zones); call before the window is destroyed.
pub fn revoke(hwnd: HWND) {
    od::revoke(hwnd);
    DOCK.with(|d| {
        if d.get() == hwnd.0 as isize {
            d.set(0);
        }
    });
}

/// Takes ownership of a `WM_APP_DOCK_DROP` payload so it is freed exactly once.
pub fn take_payload(lp: LPARAM) -> Option<DropPayload> {
    // SAFETY: `WM_APP_DOCK_DROP` is posted only by the target registered in [`register`], whose
    // `LPARAM` is a `Box::into_raw(Box<DropPayload>)` it gave up; each message is delivered once.
    unsafe { od::take_payload(lp) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_oleio::drop::ZoneHit;

    fn zone(l: i32, r: i32, slot: usize, prefers_move: bool) -> DropZone {
        DropZone { left: l, top: 0, right: r, bottom: 50, slot, prefers_move }
    }

    #[test]
    fn hdrop_round_trips_with_ole_drag() {
        let src = vec![r"C:\A\one.png".to_string(), r"C:\B\two words.txt".to_string()];
        let parsed = od::parse_hdrop_bytes(&crate::ole_drag::build_hdrop_bytes(&src));
        assert_eq!(parsed, vec![std::path::PathBuf::from(&src[0]), std::path::PathBuf::from(&src[1])]);
        assert!(od::parse_hdrop_bytes(&[]).is_empty());
    }

    #[test]
    fn zones_hit_test_and_no_dock_session_without_a_drag() {
        let z = [zone(0, 40, 0, false), zone(40, 80, 1, true)];
        assert_eq!(od::hit(None, 5, 5), ZoneHit::Anywhere);
        assert!(matches!(od::hit(Some(&z), 45, 10), ZoneHit::Zone(z) if z.slot == 1 && z.prefers_move));
        assert_eq!(od::hit(Some(&z), 200, 10), ZoneHit::Miss);
        // Unregistered: zones are ignored and the session stays empty.
        set_zones(&z);
        assert_eq!(session(), DropSession::default());
        assert_eq!(take_payload(LPARAM(0)), None);
    }
}
