//! `IDropTarget` for the dock: files dragged onto a tile are posted to the bar as
//! `WM_APP_DOCK_DROP` with a boxed [`DropPayload`] (the receiver takes ownership).
//!
//! Re-entrancy rules (OLE calls back inside the modal drag loop, possibly while the dock is
//! mid-update): the target never borrows `DOCK` or `APP`. It writes only its own thread-local
//! [`DropSession`], reads drop zones from a `Cell` snapshot the dock publishes with
//! [`set_zones`], and refuses drags that AetherShell itself started (`ole_drag::DRAG_OUT_ACTIVE`).


use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use windows::core::{implement, Ref, Result};
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, POINTL, WPARAM};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY,
    DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::msg::WM_APP_DOCK_DROP;

const CF_HDROP: u16 = 15;
/// Upper bound on dropped paths kept in one payload.
const MAX_PATHS: usize = 4096;

/// What was dropped and where.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DropPayload {
    pub paths: Vec<PathBuf>,
    /// Dock slot under the cursor at drop time, if any.
    pub slot: Option<usize>,
    /// Ctrl held: copy instead of the default action.
    pub copy: bool,
}

/// A dock tile that accepts drops, in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropZone {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub slot: usize,
    /// The tile moves files by default (Recycle Bin, folder stacks); otherwise drops open/copy.
    pub prefers_move: bool,
}

impl DropZone {
    fn contains(&self, x: i32, y: i32) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }
}

/// State of the drag currently over the dock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropSession {
    /// The data object carries `CF_HDROP` and the drag isn't ours.
    pub accept: bool,
    pub slot: Option<usize>,
    pub effect: u32,
}

thread_local! {
    static DROP: RefCell<DropSession> = RefCell::new(DropSession::default());
    static ZONES: Cell<Option<Rc<[DropZone]>>> = const { Cell::new(None) };
}

/// Publishes the dock's current tile rectangles (screen pixels). Cheap; call after layout.
pub fn set_zones(zones: &[DropZone]) {
    ZONES.with(|z| z.set(Some(Rc::from(zones))));
}

fn zones_snapshot() -> Option<Rc<[DropZone]>> {
    ZONES.with(|z| {
        let v = z.take();
        z.set(v.clone());
        v
    })
}

/// Current drag session (for hover feedback in the dock renderer).
pub fn session() -> DropSession {
    DROP.with(|d| *d.borrow())
}

/// Slot under `(x, y)`: `Ok(None)` when no zones are published (whole dock accepts), `Err(())`
/// when zones exist but none is hit.
fn hit(zones: Option<&[DropZone]>, x: i32, y: i32) -> std::result::Result<Option<&DropZone>, ()> {
    match zones {
        None | Some([]) => Ok(None),
        Some(z) => z.iter().find(|z| z.contains(x, y)).map(Some).ok_or(()),
    }
}

/// Effect for a hover: Ctrl copies, move-preferring tiles move, everything else copies; always
/// intersected with what the source allows.
fn choose_effect(allowed: u32, ctrl: bool, prefers_move: bool) -> u32 {
    let order: [DROPEFFECT; 3] = if ctrl {
        [DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE]
    } else if prefers_move {
        [DROPEFFECT_MOVE, DROPEFFECT_COPY, DROPEFFECT_LINK]
    } else {
        [DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE]
    };
    order.iter().map(|e| e.0).find(|e| allowed & e != 0).unwrap_or(DROPEFFECT_NONE.0)
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn has_files(data: &IDataObject) -> bool {
    // SAFETY: plain query on a live data object.
    unsafe { data.QueryGetData(&hdrop_format()) }.is_ok()
}

/// Copies the `CF_HDROP` block out of `data` and parses it.
fn extract_paths(data: &IDataObject) -> Vec<PathBuf> {
    // SAFETY: the medium is released after copying; the HGLOBAL is locked only while read.
    unsafe {
        let Ok(mut medium) = data.GetData(&hdrop_format()) else { return Vec::new() };
        let h: HGLOBAL = medium.u.hGlobal;
        let mut bytes = Vec::new();
        let size = GlobalSize(h);
        let p = GlobalLock(h);
        if !p.is_null() && size > 0 {
            bytes.extend_from_slice(std::slice::from_raw_parts(p as *const u8, size));
            let _ = GlobalUnlock(h);
        }
        ReleaseStgMedium(&mut medium);
        parse_hdrop_bytes(&bytes)
    }
}

/// Parses a `DROPFILES` block (wide or ANSI) into paths.
pub fn parse_hdrop_bytes(bytes: &[u8]) -> Vec<PathBuf> {
    let rd = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (Some(offset), Some(wide)) = (rd(0), rd(16)) else { return Vec::new() };
    let Some(list) = bytes.get(offset as usize..) else { return Vec::new() };
    let names: Vec<String> = if wide != 0 {
        let units: Vec<u16> = list.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        units.split(|&u| u == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    } else {
        list.split(|&b| b == 0).take_while(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
    };
    names.into_iter().take(MAX_PATHS).map(PathBuf::from).collect()
}

#[implement(IDropTarget)]
struct DockDropTarget {
    /// Window that receives `WM_APP_DOCK_DROP` (the bar).
    notify: HWND,
}

impl DockDropTarget {
    /// Updates the session for a hover at `pt` and returns the effect to report.
    fn hover(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, allowed: u32) -> u32 {
        DROP.with(|d| {
            let mut s = d.borrow_mut();
            if !s.accept || crate::ole_drag::drag_out_active() {
                *s = DropSession::default();
                return DROPEFFECT_NONE.0;
            }
            let zones = zones_snapshot();
            let (slot, effect) = match hit(zones.as_deref(), pt.x, pt.y) {
                Ok(z) => {
                    let ctrl = keys & MK_CONTROL != MODIFIERKEYS_FLAGS(0);
                    (z.map(|z| z.slot), choose_effect(allowed, ctrl, z.is_some_and(|z| z.prefers_move)))
                }
                Err(()) => (None, DROPEFFECT_NONE.0),
            };
            s.slot = slot;
            s.effect = effect;
            effect
        })
    }
}

/// # Safety
/// `p` is either null or OLE's valid in/out effect pointer.
unsafe fn read_effect(p: *mut DROPEFFECT) -> u32 {
    if p.is_null() {
        0
    } else {
        (*p).0
    }
}

/// # Safety
/// As [`read_effect`].
unsafe fn write_effect(p: *mut DROPEFFECT, e: u32) {
    if !p.is_null() {
        *p = DROPEFFECT(e);
    }
}

impl IDropTarget_Impl for DockDropTarget_Impl {
    fn DragEnter(&self, data: Ref<'_, IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let accept = !crate::ole_drag::drag_out_active() && data.as_ref().is_some_and(has_files);
        DROP.with(|d| *d.borrow_mut() = DropSession { accept, ..Default::default() });
        // SAFETY: OLE passes a valid effect pointer.
        unsafe {
            let allowed = read_effect(effect);
            write_effect(effect, self.hover(keys, pt, allowed));
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: OLE passes a valid effect pointer.
        unsafe {
            let allowed = read_effect(effect);
            write_effect(effect, self.hover(keys, pt, allowed));
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        DROP.with(|d| *d.borrow_mut() = DropSession::default());
        Ok(())
    }

    fn Drop(&self, data: Ref<'_, IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: OLE passes a valid effect pointer.
        let allowed = unsafe { read_effect(effect) };
        let chosen = self.hover(keys, pt, allowed);
        let session = DROP.with(|d| std::mem::take(&mut *d.borrow_mut()));
        let paths = match data.as_ref() {
            Some(obj) if chosen != DROPEFFECT_NONE.0 => extract_paths(obj),
            _ => Vec::new(),
        };
        if paths.is_empty() || self.notify.is_invalid() {
            // SAFETY: as above.
            unsafe { write_effect(effect, DROPEFFECT_NONE.0) };
            return Ok(());
        }
        let payload = Box::new(DropPayload { paths, slot: session.slot, copy: keys & MK_CONTROL != MODIFIERKEYS_FLAGS(0) });
        let raw = Box::into_raw(payload);
        // SAFETY: ownership passes to the receiver (`dock::drop::take_payload`); reclaimed if the
        // post fails so it is freed exactly once.
        unsafe {
            if PostMessageW(Some(self.notify), WM_APP_DOCK_DROP, WPARAM(0), LPARAM(raw as isize)).is_err() {
                drop(Box::from_raw(raw));
                write_effect(effect, DROPEFFECT_NONE.0);
            } else {
                write_effect(effect, chosen);
            }
        }
        Ok(())
    }
}

thread_local! {
    /// Windows registered by [`register`], so [`revoke`] stays balanced.
    static REGISTERED: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

/// Registers the dock window as a drop target; `false` when OLE is unavailable.
pub fn register(hwnd: windows::Win32::Foundation::HWND) -> bool {
    if hwnd.is_invalid() || REGISTERED.with(|r| r.borrow().contains(&(hwnd.0 as isize))) {
        return !hwnd.is_invalid();
    }
    let target: IDropTarget = DockDropTarget { notify: crate::app::windows().bar }.into();
    // SAFETY: OleInitialize ran on this (UI) thread; OLE holds its own reference to `target`.
    let ok = unsafe { RegisterDragDrop(hwnd, &target) }.is_ok();
    if ok {
        REGISTERED.with(|r| r.borrow_mut().push(hwnd.0 as isize));
    }
    ok
}

/// Undoes [`register`]; call before the window is destroyed.
pub fn revoke(hwnd: windows::Win32::Foundation::HWND) {
    let was = REGISTERED.with(|r| {
        let mut r = r.borrow_mut();
        let before = r.len();
        r.retain(|&h| h != hwnd.0 as isize);
        before != r.len()
    });
    if was {
        // SAFETY: balanced with a successful RegisterDragDrop on this thread.
        unsafe {
            let _ = RevokeDragDrop(hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(l: i32, r: i32, slot: usize, prefers_move: bool) -> DropZone {
        DropZone { left: l, top: 0, right: r, bottom: 50, slot, prefers_move }
    }

    #[test]
    fn hdrop_round_trips_with_ole_drag() {
        let src = vec![r"C:\A\one.png".to_string(), r"C:\B\two words.txt".to_string()];
        let parsed = parse_hdrop_bytes(&crate::ole_drag::build_hdrop_bytes(&src));
        assert_eq!(parsed, vec![PathBuf::from(&src[0]), PathBuf::from(&src[1])]);
        assert!(parse_hdrop_bytes(&[]).is_empty());
        assert!(parse_hdrop_bytes(&[0xFF; 8]).is_empty());
        // ANSI DROPFILES.
        let mut ansi = vec![0u8; 20];
        ansi[0] = 20;
        ansi.extend_from_slice(b"C:\\x.txt\0\0");
        assert_eq!(parse_hdrop_bytes(&ansi), vec![PathBuf::from(r"C:\x.txt")]);
    }

    #[test]
    fn effects_follow_keys_tiles_and_source() {
        let all = DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0;
        assert_eq!(choose_effect(all, false, false), DROPEFFECT_COPY.0);
        assert_eq!(choose_effect(all, false, true), DROPEFFECT_MOVE.0);
        assert_eq!(choose_effect(all, true, true), DROPEFFECT_COPY.0);
        assert_eq!(choose_effect(DROPEFFECT_LINK.0, false, true), DROPEFFECT_LINK.0);
        assert_eq!(choose_effect(0, false, false), DROPEFFECT_NONE.0);
    }

    #[test]
    fn zones_hit_test_from_snapshot() {
        assert_eq!(hit(None, 5, 5), Ok(None));
        set_zones(&[zone(0, 40, 0, false), zone(40, 80, 1, true)]);
        let z = zones_snapshot().unwrap();
        assert_eq!(hit(Some(&z), 45, 10).map(|z| z.map(|z| z.slot)), Ok(Some(1)));
        assert_eq!(hit(Some(&z), 200, 10), Err(()));
        // The snapshot survives reads.
        assert!(zones_snapshot().is_some());
        set_zones(&[]);
        assert_eq!(hit(zones_snapshot().as_deref(), 200, 10), Ok(None));
        assert_eq!(session(), DropSession::default());
    }
}
