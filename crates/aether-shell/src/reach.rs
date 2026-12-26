//! Keeps title bars in reach. A window that comes to the front, or is dropped, with its top edge
//! under the bar or above the screen moves down to the free area. It happens when a window was
//! placed while the bar's space was not reserved (Snow restarting, a display waking up).
//!
//! Only `SetWindowPos`, only for the window in front, never during a press or a drag, never for
//! maximized or fullscreen windows. Opt-in: `desktop.keep_in_reach`.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    IsZoomed, SetTimer, SetWindowPos, GUITHREADINFO, GUI_INMOVESIZE, GWL_EXSTYLE, GWL_STYLE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SWP_NOZORDER, WS_CAPTION, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_THICKFRAME,
};

use crate::{app, appbar};

/// First look, once a restore has settled; then one more for apps that place themselves late.
const LOOKS_MS: [u32; 2] = [150, 700];
/// Never squeeze a window below this height.
const MIN_HEIGHT: i32 = 240;

thread_local! {
    static LOOK: Cell<usize> = const { Cell::new(0) };
}

fn arm(look: usize) {
    let Some(&ms) = LOOKS_MS.get(look) else { return };
    LOOK.set(look);
    // SAFETY: own window; re-arming replaces the pending timer.
    unsafe {
        SetTimer(Some(app::windows().bar), app::TIMER_REACH, ms, None);
    }
}

/// The window in front changed, was dropped, or the free area of a display changed.
pub fn schedule() {
    if app::config().desktop.keep_in_reach {
        arm(0);
    }
}

/// `TIMER_REACH` (one-shot).
pub fn on_timer() {
    if !app::config().desktop.keep_in_reach {
        return;
    }
    // SAFETY: plain query.
    let front = unsafe { GetForegroundWindow() };
    if held(front) {
        return arm(LOOK.get());
    }
    pull_back(front);
    arm(LOOK.get() + 1);
}

/// A mouse button is down or the window is being dragged: moving it now would fight the user.
fn held(hwnd: HWND) -> bool {
    let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    // SAFETY: plain queries with a sized struct.
    unsafe {
        GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0
            || GetAsyncKeyState(i32::from(VK_RBUTTON.0)) < 0
            || GetGUIThreadInfo(GetWindowThreadProcessId(hwnd, None), &mut info).is_ok() && info.flags.contains(GUI_INMOVESIZE)
    }
}

fn pull_back(hwnd: HWND) -> bool {
    // SAFETY: queries on a window that may vanish at any time, then an asynchronous move that
    // does not wait for its thread.
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            return false;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if !movable(style, ex) {
            return false;
        }
        let mut outer = RECT::default();
        if GetWindowRect(hwnd, &mut outer).is_err() {
            return false;
        }
        // Without the invisible resize border.
        let mut seen = RECT::default();
        let size = std::mem::size_of::<RECT>() as u32;
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut seen).cast(), size).is_err() {
            seen = outer;
        }
        let areas: Vec<(RECT, RECT)> = appbar::enumerate().into_iter().map(|m| (m.rect, m.work)).collect();
        let Some(to) = target(seen, &areas, style & WS_THICKFRAME.0 != 0) else { return false };
        let (top, bottom) = (outer.top + to.top - seen.top, outer.bottom + to.bottom - seen.bottom);
        SetWindowPos(hwnd, None, outer.left, top, outer.right - outer.left, bottom - top, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok()
    }
}

/// An app window with a frame, not a popup, a tool palette or a borderless game.
fn movable(style: u32, ex: u32) -> bool {
    let framed = style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0;
    framed && style & WS_CHILD.0 == 0 && ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
}

/// Where a window seen at `win` belongs, or `None` when its top edge can be reached. `areas` holds
/// each display's rect and free area. Only the top moves; a resizable window that would then hang
/// over the bottom it respected before gets shorter instead.
fn target(win: RECT, areas: &[(RECT, RECT)], resizable: bool) -> Option<RECT> {
    let span = |a: RECT| i64::from((win.right.min(a.right) - win.left.max(a.left)).max(0));
    let share = |a: RECT| span(a) * i64::from((win.bottom.min(a.bottom) - win.top.max(a.top)).max(0));
    let covers = |a: RECT| win.left <= a.left && win.top <= a.top && win.right >= a.right && win.bottom >= a.bottom;
    if areas.iter().any(|&(display, _)| covers(display)) {
        return None;
    }
    let free: i64 = areas.iter().filter(|(_, work)| (work.top..work.bottom).contains(&win.top)).map(|&(_, work)| span(work)).sum();
    if free * 2 >= i64::from(win.right - win.left) {
        return None;
    }
    let &(display, work) = areas.iter().max_by_key(|&&(display, _)| share(display)).filter(|&&(display, _)| share(display) > 0)?;
    // Parked mostly off one side, with its top at a fine height: leave it.
    if win.top >= work.top {
        return None;
    }
    let mut bottom = win.bottom + work.top - win.top;
    if resizable && win.bottom <= display.bottom {
        bottom = bottom.min(work.bottom.max(work.top + MIN_HEIGHT.min(win.bottom - win.top)));
    }
    Some(RECT { top: work.top, bottom, ..win })
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    /// Bar on top and Dock at the side of the left display, nothing on the main one.
    const DESK: [(RECT, RECT); 2] =
        [(r(-2560, 0, 0, 1440), r(-2522, 32, 0, 1440)), (r(0, 0, 2560, 1440), r(0, 0, 2560, 1440))];

    #[test]
    fn a_title_under_the_bar_comes_down() {
        assert_eq!(target(r(-2000, 0, -1100, 800), &DESK, true), Some(r(-2000, 32, -1100, 832)));
        assert_eq!(target(r(-2000, 31, -1100, 800), &DESK, true), Some(r(-2000, 32, -1100, 801)));
    }

    #[test]
    fn a_title_above_the_screen_comes_down_and_keeps_its_size() {
        // Hangs over both displays; most of it is on the main one.
        assert_eq!(target(r(-102, -40, 2368, 1313), &DESK, true), Some(r(-102, 0, 2368, 1353)));
    }

    #[test]
    fn a_full_height_window_gets_shorter_when_it_can() {
        assert_eq!(target(r(-1261, 0, 0, 1440), &DESK, true), Some(r(-1261, 32, 0, 1440)));
        assert_eq!(target(r(-1261, 0, 0, 1440), &DESK, false), Some(r(-1261, 32, 0, 1472)));
    }

    #[test]
    fn windows_in_reach_stay() {
        for w in [
            r(-2522, 32, -1261, 1440), // snapped half
            r(200, 0, 1100, 800),      // top of the display without a bar
            r(200, 1400, 1100, 2200),  // parked low
            r(2400, 100, 3600, 900),   // parked off the right side
            r(-300, 0, 2000, 900),     // most of its top is free
            r(9000, -50, 9900, 700),   // on no display
        ] {
            assert_eq!(target(w, &DESK, true), None, "{w:?}");
        }
    }

    #[test]
    fn fullscreen_windows_stay() {
        assert_eq!(target(r(-2560, 0, 0, 1440), &DESK, true), None);
        // Windowed game whose picture fills the display: its title sits above on purpose.
        assert_eq!(target(r(-1, -31, 2561, 1441), &DESK, false), None);
    }

    #[test]
    fn a_title_on_the_display_above_stays() {
        let stacked = [(r(0, -1080, 1920, 0), r(0, -1080, 1920, 0)), (r(0, 0, 1920, 1080), r(0, 32, 1920, 1080))];
        assert_eq!(target(r(100, -20, 900, 700), &stacked, true), None);
    }

    #[test]
    fn only_framed_app_windows_move() {
        assert!(movable(WS_CAPTION.0, 0) && movable(WS_THICKFRAME.0, 0));
        assert!(!movable(0x9000_0000, 0) && !movable(WS_CAPTION.0 | WS_CHILD.0, 0));
        assert!(!movable(WS_CAPTION.0, WS_EX_TOOLWINDOW.0) && !movable(WS_CAPTION.0, WS_EX_NOACTIVATE.0));
    }
}
