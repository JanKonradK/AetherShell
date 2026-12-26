//! Pointer and keyboard routing for the Dock window.
//!
//! Pointer: hover lift + label, press squish, click on release over the same tile, pointer
//! capture drag-to-reorder (`drag::DragState`), middle click = new window, right click = menus
//! (Shift held adds Open as administrator and Force quit). As on the Windows taskbar, Shift+click
//! opens a new window, Ctrl+Shift+click starts elevated and Ctrl+click steps through windows. The
//! wheel steps through an app's windows, with Ctrl changes that app's volume, and anywhere else
//! on the Dock changes the master volume. Esc, `WM_CAPTURECHANGED` and
//! `WM_CANCELMODE` cancel a drag.
//!
//! Keyboard session (Dock hotkey on a visible Dock): the Dock takes focus, arrows move the
//! selection, Enter clicks, Shift+Enter opens a new window, Apps / Shift+F10 opens the menu,
//! Esc ends the session and gives focus back. No global keys are registered here.

use std::time::Instant;

use aether_types::DockPosition;
use aether_ui::motion::preset;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_APPS, VK_CONTROL, VK_DOWN, VK_END,
    VK_ESCAPE, VK_F10, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::drag::{exceeds_drag, DragOutcome, DragState};
use super::layout::MARGIN;
use super::state::TileKey;
use super::stacks;
use super::window::{self, with_dock, CH_PRESS};
use crate::app;
use crate::autohide::{Fg, Signal};

const WM_MOUSELEAVE_EVT: u32 = 0x02A3;


/// Keyboard navigation state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KbSession {
    pub sel: TileKey,
    /// Window that had focus before the session (focus returns there on Esc).
    pub prev: isize,
}

pub fn kb_active() -> bool {
    window::host().keyboard.get()
}

/// Next selection along the Dock's tile order; arrows follow the Dock's axis, the other pair
/// also works so muscle memory never fails.
pub fn step_selection(keys: &[TileKey], cur: TileKey, vk: u16, pos: DockPosition) -> TileKey {
    let Some(i) = keys.iter().position(|k| *k == cur) else { return keys.first().copied().unwrap_or(cur) };
    let n = keys.len();
    let _ = pos;
    let next = match vk {
        v if v == VK_LEFT.0 || v == VK_UP.0 => i.saturating_sub(1),
        v if v == VK_RIGHT.0 || v == VK_DOWN.0 => (i + 1).min(n - 1),
        v if v == VK_HOME.0 => 0,
        v if v == VK_END.0 => n - 1,
        _ => i,
    };
    keys[next]
}

fn tile_keys() -> Vec<TileKey> {
    with_dock(|s| s.geom.as_ref().map(|g| g.tiles.iter().map(|(t, _)| t.key).collect()).unwrap_or_default()).unwrap_or_default()
}

pub fn begin_session() {
    let hwnd = window::dock_hwnd();
    if hwnd.is_invalid() || kb_active() {
        return;
    }
    let keys = tile_keys();
    let Some(first) = keys.iter().copied().find(|k| k.is_app()).or_else(|| keys.first().copied()) else { return };
    // SAFETY: own window style change + foreground request (the hotkey grants it).
    let prev = unsafe {
        let prev = GetForegroundWindow();
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE.0 as isize));
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        prev.0 as isize
    };
    window::host().keyboard.set(true);
    with_dock(|s| s.kb = Some(KbSession { sel: first, prev }));
    window::hold(true);
    window::show_label(first, true);
    window::repaint();
}

/// Moves the keyboard selection to the next tile and starts over after the last.
pub fn advance() {
    let keys = tile_keys();
    let next = with_dock(|s| {
        let k = s.kb.as_mut()?;
        let i = keys.iter().position(|x| *x == k.sel).map_or(0, |i| (i + 1) % keys.len());
        k.sel = *keys.get(i)?;
        Some(k.sel)
    })
    .flatten();
    if let Some(k) = next {
        window::show_label(k, false);
        window::repaint();
    }
}

/// Ends the keyboard session; `yield_focus` hands focus back to the previous window.
pub fn end_session(yield_focus: bool) {
    if !window::host().keyboard.replace(false) {
        return;
    }
    let hwnd = window::dock_hwnd();
    let session = with_dock(|s| s.kb.take()).flatten();
    if !hwnd.is_invalid() {
        // SAFETY: own window style restore; focus goes back to a live window only.
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
            if yield_focus {
                if let Some(s) = session {
                    let _ = app::yield_focus(hwnd, HWND(s.prev as *mut _));
                }
            }
        }
    }
    window::hide_label();
    window::hold(false);
    window::repaint();
}

/// Shift and Ctrl as `(shift, ctrl)`.
fn modifiers() -> (bool, bool) {
    // SAFETY: stateless key-state queries.
    unsafe { (GetKeyState(i32::from(VK_SHIFT.0)) < 0, GetKeyState(i32::from(VK_CONTROL.0)) < 0) }
}

fn on_key(vk: u16) -> bool {
    let (shift, ctrl) = modifiers();
    let Some((sel, pos)) = with_dock(|s| s.kb.map(|k| (k.sel, s.geom.as_ref().map_or(DockPosition::Bottom, |g| g.pos)))).flatten() else {
        return false;
    };
    match vk {
        v if v == VK_ESCAPE.0 => end_session(true),
        v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
            if shift && sel.is_app() {
                window::click_with(sel, shift, ctrl);
            } else {
                end_session(false);
                window::click_tile(sel);
            }
        }
        v if v == VK_APPS.0 || (v == VK_F10.0 && shift) => {
            let anchor = with_dock(|s| {
                let g = s.geom.as_ref()?;
                let (_, m) = g.tile(sel)?;
                let r = g.to_screen(s.origin, g.icon_rect(m, 0.0));
                Some(((r.left + r.right) / 2, (r.top + r.bottom) / 2))
            })
            .flatten();
            if let Some(menu) = window::menu_for(Some(sel), false) {
                window::open_menu_at(menu, anchor);
            }
        }
        v if [VK_LEFT.0, VK_RIGHT.0, VK_UP.0, VK_DOWN.0, VK_HOME.0, VK_END.0].contains(&v) => {
            let next = step_selection(&tile_keys(), sel, v, pos);
            with_dock(|s| {
                if let Some(k) = s.kb.as_mut() {
                    k.sel = next;
                }
            });
            window::show_label(next, false);
            window::repaint();
        }
        _ => return false,
    }
    true
}

fn hit_at(lp: LPARAM) -> Option<TileKey> {
    with_dock(|s| {
        let (x, y) = app::mouse_dip(lp, s.monitor.scale());
        aether_ui::scene::hit_test(&s.hits, (x, y))
    })
    .flatten()
}

fn cursor() -> POINT {
    let mut pt = POINT::default();
    // SAFETY: local out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

fn on_mouse_move(hwnd: HWND, lp: LPARAM) {
    let cur = cursor();
    // SAFETY: stateless metrics.
    let drag_px = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    let hit = hit_at(lp);
    let first = with_dock(|s| {
        let first = !s.tracking;
        s.tracking = true;
        first
    })
    .unwrap_or(false);
    if first {
        let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
        // SAFETY: struct sized correctly; own window.
        unsafe {
            let _ = TrackMouseEvent(&mut t);
        }
        let v = with_dock(|s| s.policy.on(Signal::PointerEnter, Fg::OWN, Instant::now()));
        if let Some(v) = v {
            window::apply_verdict(v);
        }
    }
    // Start / continue a drag.
    let dragging = with_dock(|s| {
        let pt = app::mouse_dip(lp, s.monitor.scale());
        let g = s.geom.clone()?;
        if s.drag.is_none() {
            let (key, p0) = s.pressed?;
            if !key.is_app() || !exceeds_drag((p0.x, p0.y), (cur.x, cur.y), drag_px) {
                return None;
            }
            let grp = s.group(key)?.clone();
            let (_, rest) = g.tile(key)?;
            let start = s.slots.get(key).unwrap_or(rest);
            s.drag = Some(DragState::new(key, grp.spec.clone().or_else(|| grp.pin_spec()), grp.pinned, start, g.main_of(pt)));
            s.motion.to((key, CH_PRESS), 0.0, preset::PRESS);
        }
        let rest_c = MARGIN + g.pad + g.icon * 0.5;
        let d = s.drag.as_mut()?;
        d.update(&g, pt, rest_c);
        let (key, main, preview, removing) = (d.key, d.main, d.preview(&g), d.removing);
        s.slots.snap(key, main);
        for (k, m) in preview {
            s.slots.place(k, m);
        }
        Some((key, removing))
    })
    .flatten();
    if let Some((key, removing)) = dragging {
        stacks::close(false);
        if removing {
            window::show_label(key, false);
        } else {
            window::hide_label();
        }
        window::request_frames();
        window::paint();
        return;
    }
    window::set_hover(hit);
}

fn on_mouse_leave() {
    let v = with_dock(|s| {
        s.tracking = false;
        if s.drag.is_some() {
            return None;
        }
        Some(s.policy.on(Signal::PointerLeave, Fg::OWN, Instant::now()))
    })
    .flatten();
    window::set_hover(None);
    if let Some(v) = v {
        // The pointer may only have moved onto the popover or into the hold band.
        let v = if window::cursor_in_dock() { crate::autohide::Verdict::Stay } else { v };
        window::apply_verdict(v);
    }
}

fn press(hwnd: HWND, lp: LPARAM) {
    let hit = hit_at(lp);
    // Whatever is open belongs to something else, unless its own tile is pressed: that closes it.
    if hit.is_none_or(|k| crate::recent::shown().map(TileKey::Folder) != Some(k)) {
        app::hide_all_popovers();
    }
    if stacks::open_app().is_some_and(|k| Some(k) != hit) {
        stacks::close(true);
    }
    let pt = cursor();
    with_dock(|s| {
        s.pressed = hit.map(|k| (k, pt));
        if let Some(k) = hit {
            s.motion.to((k, CH_PRESS), 1.0, preset::PRESS);
        }
    });
    if hit.is_some() {
        // SAFETY: own window capture for click / drag tracking.
        unsafe {
            SetCapture(hwnd);
        }
        // A press answers the hover: no label or window list may open over it.
        window::hide_label();
        window::hold(true);
    }
    window::request_frames();
    window::paint();
}

fn release(hwnd: HWND, lp: LPARAM) {
    let hit = hit_at(lp);
    let (pressed, drag) = with_dock(|s| {
        let p = s.pressed.take();
        if let Some((k, _)) = p {
            s.motion.to((k, CH_PRESS), 0.0, preset::PRESS);
        }
        (p, s.drag.take())
    })
    .unwrap_or((None, None));
    // SAFETY: own window.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
    if pressed.is_some() {
        window::hold(false);
    }
    if let Some(mut d) = drag {
        if d.insert.is_some() && !d.was_pinned {
            // A web app is kept through a shortcut written now.
            let group = with_dock(|s| s.group(d.key).cloned()).flatten();
            d.spec = group.and_then(|g| super::web::keep(&g, &super::web::shortcuts_dir()));
        }
        let pins = app::config().dock.pin_apps.clone();
        if let DragOutcome::Pins(next) = d.outcome(&pins) {
            app::edit_config(|c| c.dock.pin_apps = next);
            window::refresh_config();
        } else {
            window::relayout();
        }
        window::hide_label();
        window::request_frames();
        window::paint();
        return;
    }
    window::request_frames();
    window::paint();
    if let Some((k, _)) = pressed.filter(|(k, _)| Some(*k) == hit) {
        window::hide_label();
        let (shift, ctrl) = modifiers();
        window::click_with(k, shift, ctrl);
    }
}

/// Drops a drag without changing anything; tiles glide back.
fn cancel_drag() {
    let (pressed, had) = with_dock(|s| {
        let pressed = s.pressed.take();
        if let Some((k, _)) = pressed {
            s.motion.to((k, CH_PRESS), 0.0, preset::PRESS);
        }
        (pressed.is_some(), s.drag.take().is_some())
    })
    .unwrap_or((false, false));
    if pressed {
        window::hold(false);
    }
    if had {
        window::relayout();
        window::hide_label();
        window::request_frames();
        window::paint();
    }
}

fn wheel(hwnd: HWND, wp: WPARAM, lp: LPARAM) {
    let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16;
    let mut pt = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
    // SAFETY: own window coordinate conversion.
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    let lp_client = LPARAM(((pt.y as u16 as isize) << 16) | (pt.x as u16 as isize));
    match hit_at(lp_client).filter(|k| k.is_app()) {
        // MK_CONTROL
        Some(k) if wp.0 & 0x0008 != 0 => window::app_volume(k, delta),
        Some(k) => {
            // Smooth wheels and touchpads send many small steps; one notch is one window.
            let n = with_dock(|s| super::activity::notches(&mut s.wheel, delta)).unwrap_or(0);
            if n != 0 {
                window::hide_label();
                window::cycle(k, n < 0);
            }
        }
        None => app::wheel_volume(hwnd, delta),
    }
}

/// Dock window input; `None` = not an input message (the caller handles it).
pub fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_MOUSEMOVE => on_mouse_move(hwnd, lp),
        WM_MOUSELEAVE_EVT => on_mouse_leave(),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => press(hwnd, lp),
        WM_LBUTTONUP => release(hwnd, lp),
        WM_CAPTURECHANGED => {
            if HWND(lp.0 as *mut _) != hwnd {
                cancel_drag();
            }
        }
        WM_CANCELMODE => {
            cancel_drag();
            // SAFETY: own window.
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
        }
        WM_MBUTTONUP => {
            if let Some(k) = hit_at(lp).filter(|k| k.is_app()) {
                window::hide_label();
                window::new_window(k);
            }
        }
        WM_RBUTTONUP => {
            let (shift, _) = modifiers();
            let key = hit_at(lp);
            if let Some(m) = window::menu_for(key, shift) {
                window::open_menu(m);
            }
        }
        WM_MOUSEWHEEL => wheel(hwnd, wp, lp),
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u16;
            if vk == VK_ESCAPE.0 && with_dock(|s| s.drag.is_some()).unwrap_or(false) {
                cancel_drag();
                // SAFETY: own window.
                unsafe {
                    let _ = ReleaseCapture();
                }
                return Some(LRESULT(0));
            }
            if kb_active() && on_key(vk) {
                return Some(LRESULT(0));
            }
            return None;
        }
        WM_KILLFOCUS => {
            if kb_active() && !stacks::popover_open() {
                // Focus moved to the Dock menu or elsewhere: the menu keeps the hold itself.
                let menu = HWND(wp.0 as *mut _);
                let to_menu = !menu.is_invalid() && app::fg_class(menu, hwnd).class == crate::autohide::FgClass::OwnMenu;
                if !to_menu {
                    end_session(false);
                }
            }
            return None;
        }
        _ => return None,
    }
    Some(LRESULT(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_selection_walks_tiles_on_every_edge() {
        let keys = [TileKey::Apps, TileKey::App(1), TileKey::App(2), TileKey::Folder(1), TileKey::Trash];
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            assert_eq!(step_selection(&keys, TileKey::App(1), VK_RIGHT.0, pos), TileKey::App(2));
            assert_eq!(step_selection(&keys, TileKey::App(1), VK_DOWN.0, pos), TileKey::App(2));
            assert_eq!(step_selection(&keys, TileKey::App(1), VK_LEFT.0, pos), TileKey::Apps);
            assert_eq!(step_selection(&keys, TileKey::App(1), VK_UP.0, pos), TileKey::Apps);
            assert_eq!(step_selection(&keys, TileKey::Apps, VK_LEFT.0, pos), TileKey::Apps, "clamped");
            assert_eq!(step_selection(&keys, TileKey::Trash, VK_RIGHT.0, pos), TileKey::Trash, "clamped");
            assert_eq!(step_selection(&keys, TileKey::App(2), VK_HOME.0, pos), TileKey::Apps);
            assert_eq!(step_selection(&keys, TileKey::App(2), VK_END.0, pos), TileKey::Trash);
            assert_eq!(step_selection(&keys, TileKey::More, VK_RIGHT.0, pos), TileKey::Apps, "stale selection resets");
        }

    }
}
