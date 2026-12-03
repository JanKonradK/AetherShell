//! Monitor enumeration / selection and AppBar edge reservation.

use aether_types::{BarEdge, MonitorTarget};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED,
    APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, MONITORINFOF_PRIMARY};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Monitor {
    pub name: String,
    pub rect: RECT,
    pub work: RECT,
    pub primary: bool,
    pub dpi: u32,
}

impl Monitor {
    pub fn scale(&self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }
}

/// All displays, ordered by device name so `Index(n)` is stable.
pub fn enumerate() -> Vec<Monitor> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        (*(lp.0 as *mut Vec<HMONITOR>)).push(m);
        BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only touches `handles` during this call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&raw mut handles as isize));
    }
    let mut out: Vec<Monitor> = handles.into_iter().filter_map(describe).collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn describe(h: HMONITOR) -> Option<Monitor> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: cbSize announces the extended struct.
    unsafe {
        if !GetMonitorInfoW(h, (&raw mut mi).cast::<MONITORINFO>()).as_bool() {
            return None;
        }
        let (mut x, mut y) = (96u32, 96u32);
        if GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() {
            x = 96;
        }
        let len = mi.szDevice.iter().position(|c| *c == 0).unwrap_or(mi.szDevice.len());
        Some(Monitor {
            name: String::from_utf16_lossy(&mi.szDevice[..len]),
            rect: mi.monitorInfo.rcMonitor,
            work: mi.monitorInfo.rcWork,
            primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            dpi: x,
        })
    }
}

/// Monitor under the mouse cursor.
pub fn under_cursor() -> Option<Monitor> {
    let mut p = POINT::default();
    // SAFETY: out-pointer to a local.
    unsafe {
        let _ = GetCursorPos(&mut p);
        describe(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST))
    }
}

/// Index of the monitor matching `target`; falls back to the primary, then the first display.
pub fn select(monitors: &[Monitor], target: &MonitorTarget) -> Option<usize> {
    let primary = monitors.iter().position(|m| m.primary);
    let wanted = match target {
        MonitorTarget::Primary => primary,
        MonitorTarget::Secondary => monitors.iter().position(|m| !m.primary),
        MonitorTarget::Index(i) => (*i < monitors.len()).then_some(*i),
        MonitorTarget::Device(dev) => monitors.iter().position(|m| m.name.eq_ignore_ascii_case(dev)),
        // TODO(seam): W1C `plan_slots` gives `All` one bar per monitor; a single slot uses the primary.
        MonitorTarget::All => primary,
    };
    wanted.or(primary).or((!monitors.is_empty()).then_some(0))
}

/// Bar rectangle hugging `edge` of `area`, `height` physical pixels tall.
pub fn edge_rect(area: RECT, edge: BarEdge, height: i32) -> RECT {
    let height = height.clamp(1, (area.bottom - area.top).max(1));
    match edge {
        BarEdge::Top => RECT { bottom: area.top + height, ..area },
        BarEdge::Bottom => RECT { top: area.bottom - height, ..area },
    }
}

/// Keeps the edge the shell proposed but restores the full `height`
/// (`ABM_QUERYPOS` shifts the edge past other docked bars, squashing the rect).
pub fn adjust_proposed(proposed: RECT, mon: RECT, edge: BarEdge, height: i32) -> RECT {
    let span = match edge {
        BarEdge::Top => RECT { bottom: mon.bottom, ..proposed },
        BarEdge::Bottom => RECT { top: mon.top, ..proposed },
    };
    edge_rect(span, edge, height)
}

pub fn scale_px(dip: f32, dpi: u32) -> i32 {
    (dip * dpi.max(96) as f32 / 96.0).round() as i32
}

/// Origin of a `w`×`h` popup next to the bar, aligned to `anchor_x` and clamped to the monitor.
pub fn popup_origin(mon: RECT, bar: RECT, edge: BarEdge, anchor_x: i32, w: i32, h: i32, gap: i32) -> (i32, i32) {
    let max_x = (mon.right - w - gap).max(mon.left + gap);
    let x = anchor_x.clamp(mon.left + gap, max_x);
    let y = match edge {
        BarEdge::Top => bar.bottom + gap,
        BarEdge::Bottom => (bar.top - gap - h).max(mon.top),
    };
    (x, y)
}

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() }
}

/// Registers `hwnd` as an AppBar (`ABM_NEW`).
pub fn register(hwnd: HWND, callback: u32) -> bool {
    let mut d = data(hwnd);
    d.uCallbackMessage = callback;
    // SAFETY: struct sized correctly.
    unsafe { SHAppBarMessage(ABM_NEW, &mut d) != 0 }
}

/// Negotiates and reserves the edge (`ABM_QUERYPOS` + `ABM_SETPOS`); returns the granted rect.
pub fn reserve(hwnd: HWND, mon: &Monitor, edge: BarEdge, height: i32) -> RECT {
    let mut d = data(hwnd);
    d.uEdge = if edge == BarEdge::Top { ABE_TOP } else { ABE_BOTTOM };
    d.rc = edge_rect(mon.rect, edge, height);
    // SAFETY: struct sized correctly.
    unsafe {
        SHAppBarMessage(ABM_QUERYPOS, &mut d);
        d.rc = adjust_proposed(d.rc, mon.rect, edge, height);
        SHAppBarMessage(ABM_SETPOS, &mut d);
    }
    d.rc
}

pub fn notify_moved(hwnd: HWND) {
    let mut d = data(hwnd);
    // SAFETY: struct sized correctly.
    unsafe {
        SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut d);
    }
}

/// Releases the reserved edge (`ABM_REMOVE`).
pub fn remove(hwnd: HWND) {
    let mut d = data(hwnd);
    // SAFETY: struct sized correctly.
    unsafe {
        SHAppBarMessage(ABM_REMOVE, &mut d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(name: &str, l: i32, w: i32, primary: bool) -> Monitor {
        let r = RECT { left: l, top: 0, right: l + w, bottom: 1440 };
        Monitor { name: name.into(), rect: r, work: r, primary, dpi: 96 }
    }

    #[test]
    fn secondary_is_first_non_primary() {
        let m = [mon("D1", 0, 2560, true), mon("D2", -1920, 1920, false), mon("D3", 2560, 1080, false)];
        assert_eq!(select(&m, &MonitorTarget::Secondary), Some(1));
        assert_eq!(select(&m, &MonitorTarget::Primary), Some(0));
        assert_eq!(select(&m, &MonitorTarget::Index(2)), Some(2));
    }

    #[test]
    fn selection_falls_back_to_primary() {
        let single = [mon("D1", 0, 2560, true)];
        assert_eq!(select(&single, &MonitorTarget::Secondary), Some(0));
        assert_eq!(select(&single, &MonitorTarget::Index(9)), Some(0));
        let two = [mon("D1", -100, 100, false), mon("D2", 0, 100, true)];
        assert_eq!(select(&two, &MonitorTarget::Index(9)), Some(1));
        assert_eq!(select(&[], &MonitorTarget::Secondary), None);
    }

    #[test]
    fn edge_rects_stay_on_monitor() {
        let m = RECT { left: -2560, top: 0, right: 0, bottom: 1440 };
        assert_eq!(edge_rect(m, BarEdge::Top, 28), RECT { left: -2560, top: 0, right: 0, bottom: 28 });
        assert_eq!(edge_rect(m, BarEdge::Bottom, 28), RECT { left: -2560, top: 1412, right: 0, bottom: 1440 });
        assert_eq!(edge_rect(m, BarEdge::Top, 99_999).bottom, 1440);
    }

    #[test]
    fn stacked_bars_keep_full_height() {
        let m = RECT { left: 0, top: 0, right: 1000, bottom: 1000 };
        // The shell pushed our top edge below an existing 40px bar.
        let top = adjust_proposed(RECT { top: 40, bottom: 40, ..m }, m, BarEdge::Top, 28);
        assert_eq!((top.top, top.bottom), (40, 68));
        let bottom = adjust_proposed(RECT { top: 972, bottom: 952, ..m }, m, BarEdge::Bottom, 28);
        assert_eq!((bottom.top, bottom.bottom), (924, 952));
    }

    #[test]
    fn dpi_scaling() {
        assert_eq!(scale_px(28.0, 96), 28);
        assert_eq!(scale_px(28.0, 144), 42);
        assert_eq!(scale_px(28.0, 0), 28);
    }

    #[test]
    fn popups_are_clamped_to_monitor() {
        let m = RECT { left: -2560, top: 0, right: 0, bottom: 1440 };
        let top = edge_rect(m, BarEdge::Top, 28);
        assert_eq!(popup_origin(m, top, BarEdge::Top, -2500, 500, 400, 6), (-2500, 34));
        assert_eq!(popup_origin(m, top, BarEdge::Top, -100, 500, 400, 6).0, -506);
        assert_eq!(popup_origin(m, top, BarEdge::Top, -9000, 500, 400, 6).0, -2554);
        let bot = edge_rect(m, BarEdge::Bottom, 28);
        assert_eq!(popup_origin(m, bot, BarEdge::Bottom, -2500, 500, 400, 6), (-2500, 1006));
        // Wider than the monitor must not panic.
        assert_eq!(popup_origin(m, top, BarEdge::Top, 0, 9000, 400, 6).0, -2554);
    }
}
