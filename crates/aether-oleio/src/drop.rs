//! Incoming data: a generic `IDropTarget` that posts dropped paths to a window.
//!
//! [`DropTarget::new`]`(notify, msg)` describes the target; [`DropTarget::register`] binds it to a
//! window. On drop it posts `msg` to `notify` with `LPARAM = Box::into_raw(Box<DropPayload>)`;
//! the receiver takes ownership with [`take_payload`].
//!
//! Re-entrancy rules (OLE calls back inside the modal drag loop, possibly while the owner is
//! mid-update): the target never touches its owner's state. It writes only its own thread-local
//! [`DropSession`], reads drop zones from a snapshot the owner publishes with [`set_zones`], and
//! refuses drags that AetherShell itself started ([`crate::drag::drag_out_active`]).
//! Moved from the generic part of `aether-shell/src/ole_drop.rs` (v6.0); the dock's adapter stays
//! in the shell.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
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

const CF_HDROP: u16 = 15;
/// Upper bound on dropped paths kept in one payload.
pub const MAX_PATHS: usize = 4096;

/// What was dropped and where.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DropPayload {
    pub paths: Vec<PathBuf>,
    /// Zone `slot` under the cursor at drop time, if zones are published.
    pub slot: Option<usize>,
    /// Ctrl held: copy instead of the default action.
    pub copy: bool,
    /// Drop point in screen pixels.
    pub pt: (i32, i32),
    /// The `DROPEFFECT_*` reported to the source.
    pub effect: u32,
}

/// A region of the target window that accepts drops, in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropZone {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub slot: usize,
    /// The zone moves files by default (Recycle Bin, folders); otherwise drops copy.
    pub prefers_move: bool,
}

impl DropZone {
    fn contains(&self, x: i32, y: i32) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }
}

/// State of the drag currently over a target on this thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropSession {
    /// The data object carries `CF_HDROP` and the drag isn't ours.
    pub accept: bool,
    /// Window the drag is over (raw `HWND`).
    pub hwnd: isize,
    pub slot: Option<usize>,
    pub effect: u32,
}

thread_local! {
    static SESSION: RefCell<DropSession> = RefCell::new(DropSession::default());
    static ZONES: RefCell<HashMap<isize, Rc<[DropZone]>>> = RefCell::new(HashMap::new());
    /// Windows registered by [`DropTarget::register`], so [`revoke`] stays balanced.
    static REGISTERED: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    static LAST_POSTED: Cell<u64> = const { Cell::new(0) };
}

/// Publishes the drop zones of `hwnd` (screen pixels; empty = the whole window accepts). Cheap;
/// call after layout.
pub fn set_zones(hwnd: HWND, zones: &[DropZone]) {
    ZONES.with(|z| {
        let mut z = z.borrow_mut();
        if zones.is_empty() {
            z.remove(&(hwnd.0 as isize));
        } else {
            z.insert(hwnd.0 as isize, Rc::from(zones));
        }
    });
}

fn zones_snapshot(hwnd: isize) -> Option<Rc<[DropZone]>> {
    ZONES.with(|z| z.borrow().get(&hwnd).cloned())
}

/// Current drag session (for hover feedback in the owner's renderer).
pub fn session() -> DropSession {
    SESSION.with(|d| *d.borrow())
}

/// What a drag point lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneHit<'a> {
    /// No zones are published: the whole window accepts.
    Anywhere,
    Zone(&'a DropZone),
    /// Zones exist but none is under the point.
    Miss,
}

/// Zone under `(x, y)`.
pub fn hit(zones: Option<&[DropZone]>, x: i32, y: i32) -> ZoneHit<'_> {
    match zones {
        None | Some([]) => ZoneHit::Anywhere,
        Some(z) => z.iter().find(|z| z.contains(x, y)).map_or(ZoneHit::Miss, ZoneHit::Zone),
    }
}

/// Effect for a hover: Ctrl copies, move-preferring targets move, everything else copies; always
/// intersected with what the source allows (`DROPEFFECT_*` bits).
pub fn choose_effect(allowed: u32, ctrl: bool, prefers_move: bool) -> u32 {
    let order: [DROPEFFECT; 3] = if ctrl || !prefers_move {
        [DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE]
    } else {
        [DROPEFFECT_MOVE, DROPEFFECT_COPY, DROPEFFECT_LINK]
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
pub fn extract_paths(data: &IDataObject) -> Vec<PathBuf> {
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

/// Parses a `DROPFILES` block (wide or ANSI) into at most [`MAX_PATHS`] paths.
pub fn parse_hdrop_bytes(bytes: &[u8]) -> Vec<PathBuf> {
    let rd = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (Some(offset), Some(wide)) = (rd(0), rd(16)) else { return Vec::new() };
    let Some(list) = bytes.get(offset as usize..) else { return Vec::new() };
    let names: Vec<String> = if wide != 0 {
        let units: Vec<u16> = list.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        units.split(|&u| u == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    } else {
        list.split(|&b| b == 0).take_while(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
    };
    names.into_iter().take(MAX_PATHS).map(PathBuf::from).collect()
}

/// Takes ownership of the payload posted with a drop message.
///
/// # Safety
/// `lp` must be the `LPARAM` of a message posted by this module's target (or `0`), and each
/// message must be taken at most once.
pub unsafe fn take_payload(lp: LPARAM) -> Option<DropPayload> {
    if lp.0 == 0 {
        return None;
    }
    Some(*Box::from_raw(lp.0 as *mut DropPayload))
}

/// Generic drop target: accepts `CF_HDROP` and posts `msg` to `notify` on drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropTarget {
    notify: HWND,
    msg: u32,
}

impl DropTarget {
    pub fn new(notify: HWND, msg: u32) -> Self {
        Self { notify, msg }
    }

    /// Window that receives drop notifications.
    pub fn notify(&self) -> HWND {
        self.notify
    }

    /// Message posted on drop.
    pub fn msg(&self) -> u32 {
        self.msg
    }

    /// Registers `hwnd` as an OLE drop target posting to this target's window. Idempotent per
    /// window; `false` when OLE is unavailable (call `OleInitialize` on this thread first).
    pub fn register(&self, hwnd: HWND) -> bool {
        if hwnd.is_invalid() {
            return false;
        }
        if REGISTERED.with(|r| r.borrow().contains(&(hwnd.0 as isize))) {
            return true;
        }
        let target: IDropTarget = OleDropTarget { notify: self.notify, msg: self.msg, hwnd: hwnd.0 as isize }.into();
        // SAFETY: OLE runs on this thread; it keeps its own reference to `target`.
        let ok = unsafe { RegisterDragDrop(hwnd, &target) }.is_ok();
        if ok {
            REGISTERED.with(|r| r.borrow_mut().push(hwnd.0 as isize));
        }
        ok
    }
}

/// Undoes [`DropTarget::register`] and forgets the window's zones; call before it is destroyed.
pub fn revoke(hwnd: HWND) {
    set_zones(hwnd, &[]);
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

#[implement(IDropTarget)]
struct OleDropTarget {
    notify: HWND,
    msg: u32,
    /// Registered window (zone lookup key).
    hwnd: isize,
}

impl OleDropTarget {
    /// Updates the session for a hover at `pt` and returns the effect to report.
    fn hover(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, allowed: u32) -> u32 {
        SESSION.with(|d| {
            let mut s = d.borrow_mut();
            if !s.accept || crate::drag::drag_out_active() {
                *s = DropSession::default();
                return DROPEFFECT_NONE.0;
            }
            let zones = zones_snapshot(self.hwnd);
            let ctrl = keys & MK_CONTROL != MODIFIERKEYS_FLAGS(0);
            let (slot, effect) = match hit(zones.as_deref(), pt.x, pt.y) {
                ZoneHit::Anywhere => (None, choose_effect(allowed, ctrl, false)),
                ZoneHit::Zone(z) => (Some(z.slot), choose_effect(allowed, ctrl, z.prefers_move)),
                ZoneHit::Miss => (None, DROPEFFECT_NONE.0),
            };
            s.hwnd = self.hwnd;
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

impl IDropTarget_Impl for OleDropTarget_Impl {
    fn DragEnter(&self, data: Ref<'_, IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let accept = !crate::drag::drag_out_active() && data.as_ref().is_some_and(has_files);
        SESSION.with(|d| *d.borrow_mut() = DropSession { accept, hwnd: self.hwnd, ..Default::default() });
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
        SESSION.with(|d| *d.borrow_mut() = DropSession::default());
        Ok(())
    }

    fn Drop(&self, data: Ref<'_, IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: OLE passes a valid effect pointer.
        let allowed = unsafe { read_effect(effect) };
        let chosen = self.hover(keys, pt, allowed);
        let session = SESSION.with(|d| std::mem::take(&mut *d.borrow_mut()));
        let paths = match data.as_ref() {
            Some(obj) if chosen != DROPEFFECT_NONE.0 => extract_paths(obj),
            _ => Vec::new(),
        };
        if paths.is_empty() || self.notify.is_invalid() {
            // SAFETY: as above.
            unsafe { write_effect(effect, DROPEFFECT_NONE.0) };
            return Ok(());
        }
        let payload = Box::new(DropPayload {
            paths,
            slot: session.slot,
            copy: keys & MK_CONTROL != MODIFIERKEYS_FLAGS(0),
            pt: (pt.x, pt.y),
            effect: chosen,
        });
        let raw = Box::into_raw(payload);
        // SAFETY: ownership passes to the receiver ([`take_payload`]); reclaimed if the post fails
        // so it is freed exactly once.
        unsafe {
            if PostMessageW(Some(self.notify), self.msg, WPARAM(0), LPARAM(raw as isize)).is_err() {
                drop(Box::from_raw(raw));
                write_effect(effect, DROPEFFECT_NONE.0);
            } else {
                LAST_POSTED.with(|c| c.set(c.get() + 1));
                write_effect(effect, chosen);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(l: i32, r: i32, slot: usize, prefers_move: bool) -> DropZone {
        DropZone { left: l, top: 0, right: r, bottom: 50, slot, prefers_move }
    }

    #[test]
    fn effects_follow_modifiers_and_allowed_bits() {
        let all = DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0;
        assert_eq!(choose_effect(all, false, false), DROPEFFECT_COPY.0);
        assert_eq!(choose_effect(all, false, true), DROPEFFECT_MOVE.0);
        assert_eq!(choose_effect(all, true, true), DROPEFFECT_COPY.0);
        assert_eq!(choose_effect(DROPEFFECT_LINK.0, false, true), DROPEFFECT_LINK.0);
        assert_eq!(choose_effect(DROPEFFECT_MOVE.0, true, false), DROPEFFECT_MOVE.0);
        assert_eq!(choose_effect(0, false, false), DROPEFFECT_NONE.0);
    }

    #[test]
    fn parser_rejects_garbage_and_reads_wide_and_ansi() {
        assert!(parse_hdrop_bytes(&[]).is_empty());
        assert!(parse_hdrop_bytes(&[0xFF; 8]).is_empty());
        assert!(parse_hdrop_bytes(&[200, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]).is_empty());
        let mut ansi = Vec::new();
        for v in [20i32, 0, 0, 0, 0] {
            ansi.extend_from_slice(&v.to_le_bytes());
        }
        ansi.extend_from_slice(b"C:\\a.txt\0D:\\b.txt\0\0");
        assert_eq!(parse_hdrop_bytes(&ansi), [PathBuf::from(r"C:\a.txt"), PathBuf::from(r"D:\b.txt")]);
        let src = vec![r"C:\A\one.png".to_string(), r"C:\B\two words.txt".to_string()];
        assert_eq!(parse_hdrop_bytes(&crate::drag::build_hdrop_bytes(&src)), [PathBuf::from(&src[0]), PathBuf::from(&src[1])]);
        // Capped at MAX_PATHS.
        let many: Vec<String> = (0..MAX_PATHS + 10).map(|i| format!("C:\\{i}")).collect();
        assert_eq!(parse_hdrop_bytes(&crate::drag::build_hdrop_bytes(&many)).len(), MAX_PATHS);
    }

    #[test]
    fn zones_are_per_window_snapshots() {
        let (a, b) = (HWND(0x10 as *mut _), HWND(0x20 as *mut _));
        assert_eq!(hit(None, 5, 5), ZoneHit::Anywhere);
        assert_eq!(hit(Some(&[]), 5, 5), ZoneHit::Anywhere);
        set_zones(a, &[zone(0, 40, 0, false), zone(40, 80, 1, true)]);
        let z = zones_snapshot(0x10).unwrap();
        assert!(matches!(hit(Some(&z), 45, 10), ZoneHit::Zone(z) if z.slot == 1 && z.prefers_move));
        assert_eq!(hit(Some(&z), 200, 10), ZoneHit::Miss);
        assert!(zones_snapshot(0x20).is_none(), "zones are per window");
        set_zones(b, &[zone(0, 10, 7, false)]);
        assert_eq!(zones_snapshot(0x20).unwrap()[0].slot, 7);
        set_zones(a, &[]);
        assert!(zones_snapshot(0x10).is_none());
        revoke(b);
        assert!(zones_snapshot(0x20).is_none(), "revoke forgets zones");
        assert_eq!(session(), DropSession::default());
    }

    #[test]
    fn target_descriptor_payload_ownership_and_registration_guards() {
        let t = DropTarget::new(HWND::default(), 0x8001);
        assert_eq!((t.notify(), t.msg()), (HWND::default(), 0x8001));
        assert!(!t.register(HWND::default()), "invalid windows are refused");
        // SAFETY: `0` is the documented "no payload" value; a boxed payload is taken once.
        unsafe {
            assert_eq!(take_payload(LPARAM(0)), None);
            let p = DropPayload { paths: vec![PathBuf::from(r"C:\x")], slot: Some(2), copy: true, pt: (3, 4), effect: 1 };
            let raw = Box::into_raw(Box::new(p.clone()));
            assert_eq!(take_payload(LPARAM(raw as isize)), Some(p));
        }
        assert_eq!(LAST_POSTED.with(Cell::get), 0);
    }
}
