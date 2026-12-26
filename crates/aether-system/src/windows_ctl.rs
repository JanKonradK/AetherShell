//! Foreground-window placement helpers, top-level window enumeration, `ApplicationFrameHost`
//! child PID resolution and MRU tracking for the dock. Acts only on demand; installs no hooks and
//! never opens a process handle.

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetLastActivePopup, GetShellWindow,
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    InternalGetWindowText, IsIconic, IsWindowVisible, IsZoomed, SetWindowPos, ShowWindow, GA_ROOTOWNER, GWL_EXSTYLE, GWL_STYLE, GW_OWNER,
    HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_MAXIMIZE, SW_RESTORE,
    WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

fn target() -> Option<HWND> {
    // SAFETY: simple queries.
    unsafe {
        let h = GetForegroundWindow();
        if h.is_invalid() || h == GetShellWindow() {
            None
        } else {
            Some(h)
        }
    }
}

fn work_area(mon: HMONITOR) -> Option<RECT> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: cbSize set.
    unsafe { GetMonitorInfoW(mon, &mut mi).as_bool().then_some(mi.rcWork) }
}

fn restore_if_needed(h: HWND) {
    // SAFETY: valid window handle.
    unsafe {
        if IsZoomed(h).as_bool() || IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
}

fn place(h: HWND, x: i32, y: i32, w: i32, hgt: i32) -> bool {
    restore_if_needed(h);
    // SAFETY: valid window handle.
    unsafe { SetWindowPos(h, None, x, y, w, hgt, SWP_NOZORDER | SWP_NOACTIVATE).is_ok() }
}

fn with_area(f: impl FnOnce(HWND, RECT) -> bool) -> bool {
    let Some(h) = target() else { return false };
    // SAFETY: valid window handle.
    let mon = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
    match work_area(mon) {
        Some(r) => f(h, r),
        None => false,
    }
}

pub fn snap_active_left() -> bool {
    with_area(|h, r| place(h, r.left, r.top, (r.right - r.left) / 2, r.bottom - r.top))
}

pub fn snap_active_right() -> bool {
    with_area(|h, r| {
        let half = (r.right - r.left) / 2;
        place(h, r.left + half, r.top, r.right - r.left - half, r.bottom - r.top)
    })
}

pub fn snap_active_max() -> bool {
    let Some(h) = target() else { return false };
    // SAFETY: valid window handle.
    unsafe {
        let _ = ShowWindow(h, SW_MAXIMIZE);
    }
    true
}

pub(crate) fn centered(r: RECT) -> (i32, i32, i32, i32) {
    let (aw, ah) = (r.right - r.left, r.bottom - r.top);
    let w = aw * 75 / 100;
    let h = ah * 82 / 100;
    (r.left + (aw - w) / 2, r.top + (ah - h) / 2, w, h)
}

pub fn snap_active_center() -> bool {
    with_area(|h, r| {
        let (x, y, w, hh) = centered(r);
        place(h, x, y, w, hh)
    })
}

unsafe extern "system" fn collect_monitor(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
    let v = &mut *(lp.0 as *mut Vec<HMONITOR>);
    v.push(m);
    BOOL(1)
}

/// Maps rect `w` from work area `from` into `to`, preserving relative position/size.
pub(crate) fn map_rect(w: RECT, from: RECT, to: RECT) -> (i32, i32, i32, i32) {
    let fw = (from.right - from.left).max(1) as f64;
    let fh = (from.bottom - from.top).max(1) as f64;
    let tw = (to.right - to.left) as f64;
    let th = (to.bottom - to.top) as f64;
    let sx = tw / fw;
    let sy = th / fh;
    let x = to.left + ((w.left - from.left) as f64 * sx).round() as i32;
    let y = to.top + ((w.top - from.top) as f64 * sy).round() as i32;
    let ww = ((w.right - w.left) as f64 * sx).round() as i32;
    let hh = ((w.bottom - w.top) as f64 * sy).round() as i32;
    (x, y, ww.min(tw as i32), hh.min(th as i32))
}

pub fn move_active_to_other_monitor() -> bool {
    let Some(h) = target() else { return false };
    let mut mons: Vec<HMONITOR> = Vec::new();
    // SAFETY: callback only pushes into the Vec passed via LPARAM during this call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut mons as *mut _ as isize));
    }
    if mons.len() < 2 {
        return false;
    }
    // SAFETY: takes any handle value; a stale one only answers no.
    let cur = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
    let idx = mons.iter().position(|m| *m == cur).unwrap_or(0);
    let next = mons[(idx + 1) % mons.len()];
    let (Some(from), Some(to)) = (work_area(cur), work_area(next)) else { return false };
    // SAFETY: takes any handle value; a stale one only answers no.
    let was_max = unsafe { IsZoomed(h).as_bool() };
    restore_if_needed(h);
    let mut wr = RECT::default();
    // SAFETY: valid out-buffer; a stale window makes the call fail.
    if unsafe { GetWindowRect(h, &mut wr) }.is_err() {
        return false;
    }
    let (x, y, w, hh) = map_rect(wr, from, to);
    let ok = place(h, x, y, w, hh);
    if was_max {
        // SAFETY: a stale window makes the call fail.
        unsafe {
            let _ = ShowWindow(h, SW_MAXIMIZE);
        }
    }
    ok
}

pub fn toggle_active_topmost() -> bool {
    let Some(h) = target() else { return false };
    // SAFETY: valid window handle.
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let after = if ex & WS_EX_TOPMOST.0 != 0 { HWND_NOTOPMOST } else { HWND_TOPMOST };
        SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).is_ok()
    }
}

/// A visible, uncloaked, taskbar-worthy top-level window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopWindow {
    /// Raw `HWND`.
    pub hwnd: isize,
    /// Owning app's pid (the hosted `CoreWindow` pid for `ApplicationFrameHost` frames).
    pub pid: u32,
    pub title: String,
    pub minimized: bool,
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(hwnd: HWND, attr: u32, value: *mut core::ffi::c_void, size: u32) -> i32;
}

/// `DWMWA_CLOAKED`: hidden UWP frames and windows on other virtual desktops.
const DWMWA_CLOAKED: u32 = 14;

/// Whether DWM cloaks `hwnd` (UWP suspended frames, other virtual desktops).
pub fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: 4-byte out buffer matches DWMWA_CLOAKED.
    let hr = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4) };
    hr >= 0 && cloaked != 0
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: fixed buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: out-pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Whether `hwnd` is a UWP host frame (`ApplicationFrameWindow`).
pub fn is_application_frame(hwnd: HWND) -> bool {
    class_name(hwnd) == "ApplicationFrameWindow"
}

/// Pid of the app that owns `hwnd`. For `ApplicationFrameHost` frames this prefers the hosted
/// `Windows.UI.Core.CoreWindow` child's pid, falling back to any hosted child window with a
/// different pid (WinUI 3 / minimized UWP frames); `0` when the window is gone.
pub fn resolve_app_pid(hwnd: HWND) -> u32 {
    let pid = window_pid(hwnd);
    if pid == 0 || !is_application_frame(hwnd) {
        return pid;
    }
    struct Find {
        host: u32,
        core: u32,
        any: u32,
    }
    unsafe extern "system" fn cb(child: HWND, lp: LPARAM) -> BOOL {
        let f = &mut *(lp.0 as *mut Find);
        let p = window_pid(child);
        if p != 0 && p != f.host {
            if f.any == 0 {
                f.any = p;
            }
            if class_name(child) == "Windows.UI.Core.CoreWindow" {
                f.core = p;
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut find = Find { host: pid, core: 0, any: 0 };
    // SAFETY: callback only writes into `find`, which outlives the call.
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(cb), LPARAM(&raw mut find as isize));
    }
    if find.core != 0 {
        find.core
    } else if find.any != 0 {
        find.any
    } else {
        pid
    }
}

/// Taskbar / Alt-Tab rules: visible, uncloaked, not a tool/no-activate window (unless
/// `WS_EX_APPWINDOW`), unowned or owned only by an invisible helper window (`GetLastActivePopup`
/// matches), and titled (or a large captioned/app window briefly lacking a title).
fn is_app_window(hwnd: HWND) -> bool {
    // SAFETY: read-only queries on a live window.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let app = ex & WS_EX_APPWINDOW.0 != 0;
        if !app && (ex & WS_EX_TOOLWINDOW.0 != 0 || ex & WS_EX_NOACTIVATE.0 != 0) {
            return false;
        }
        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        if !app && !owner.is_invalid() {
            let root_owner = GetAncestor(hwnd, GA_ROOTOWNER);
            let visible_owner = IsWindowVisible(owner).as_bool();
            if visible_owner || root_owner.is_invalid() || GetLastActivePopup(root_owner) != hwnd {
                return false;
            }
        }
        if GetWindowTextLengthW(hwnd) == 0 {
            if IsIconic(hwnd).as_bool() {
                return false;
            }
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            if !app && (style & WS_CAPTION.0) == 0 {
                return false;
            }
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_err() || (rc.right - rc.left) < 120 || (rc.bottom - rc.top) < 80 {
                return false;
            }
        }
    }
    !is_cloaked(hwnd)
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: fixed buffer.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Every top-level app window in Z-order (topmost first), excluding this process.
pub fn top_level_windows() -> Vec<TopWindow> {
    list_windows(false)
}

/// [`top_level_windows`] and this process's own app windows (`WS_EX_APPWINDOW`, such as Settings).
/// Never sends a message, so a busy or hung window cannot hold up the caller.
pub fn switchable_windows() -> Vec<TopWindow> {
    list_windows(true)
}

/// Title of a window of this process: the plain query would send a message to its thread.
fn own_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: fixed buffer; reads the title without a message.
    let n = unsafe { InternalGetWindowText(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn list_windows(own: bool) -> Vec<TopWindow> {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<HWND>);
        v.push(hwnd);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::with_capacity(256);
    // SAFETY: callback only pushes into `all`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&raw mut all as isize));
    }
    let me = std::process::id();
    all.into_iter()
        .filter_map(|h| {
            if window_pid(h) == me {
                // SAFETY: read-only queries.
                let shown = own && unsafe { IsWindowVisible(h).as_bool() && GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_APPWINDOW.0 != 0 } && !is_cloaked(h);
                // SAFETY: read-only query.
                return shown.then(|| TopWindow { hwnd: h.0 as isize, pid: me, title: own_title(h), minimized: unsafe { IsIconic(h).as_bool() } });
            }
            if !is_app_window(h) {
                return None;
            }
            let pid = resolve_app_pid(h);
            (pid != 0 && pid != me).then(|| TopWindow {
                hwnd: h.0 as isize,
                pid,
                title: window_title(h),
                // SAFETY: read-only query.
                minimized: unsafe { IsIconic(h).as_bool() },
            })
        })
        .collect()
}

/// Most-recently-used order of windows (front = most recent), capped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MruTracker {
    order: std::collections::VecDeque<isize>,
}

impl MruTracker {
    pub const CAP: usize = 256;

    /// Marks `hwnd` as just activated.
    pub fn touch(&mut self, hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        self.remove(hwnd);
        self.order.push_front(hwnd);
        self.order.truncate(Self::CAP);
    }

    pub fn remove(&mut self, hwnd: isize) {
        self.order.retain(|&h| h != hwnd);
    }

    /// `0` = most recent; `None` for windows never activated.
    pub fn rank(&self, hwnd: isize) -> Option<usize> {
        self.order.iter().position(|&h| h == hwnd)
    }

    /// Drops windows not in `live` (call after [`top_level_windows`]).
    pub fn retain_live(&mut self, live: &[isize]) {
        self.order.retain(|h| live.contains(h));
    }

    /// Sorts `windows` most-recent first; never-activated windows keep their relative order last.
    pub fn sort(&self, windows: &mut [TopWindow]) {
        windows.sort_by_key(|w| self.rank(w.hwnd).unwrap_or(usize::MAX));
    }

    pub fn iter(&self) -> impl Iterator<Item = isize> + '_ {
        self.order.iter().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn r(l: i32, t: i32, rr: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: rr, bottom: b }
    }
    #[test]
    fn center_math() {
        assert_eq!(centered(r(0, 0, 1000, 1000)), (125, 90, 750, 820));
    }
    #[test]
    fn map_preserves_proportions() {
        let (x, y, w, h) = map_rect(r(100, 100, 600, 400), r(0, 0, 1000, 1000), r(1000, 0, 3000, 2000));
        assert_eq!((x, y, w, h), (1200, 200, 1000, 600));
    }
    #[test]
    fn mru_orders_and_prunes() {
        let mut m = MruTracker::default();
        m.touch(1);
        m.touch(2);
        m.touch(1);
        m.touch(0);
        assert_eq!(m.iter().collect::<Vec<_>>(), [1, 2]);
        assert_eq!((m.rank(1), m.rank(2), m.rank(3)), (Some(0), Some(1), None));
        let w = |h: isize| TopWindow { hwnd: h, pid: 1, title: String::new(), minimized: false };
        let mut v = vec![w(3), w(2), w(1)];
        m.sort(&mut v);
        assert_eq!(v.iter().map(|w| w.hwnd).collect::<Vec<_>>(), [1, 2, 3]);
        m.retain_live(&[2]);
        assert_eq!(m.iter().collect::<Vec<_>>(), [2]);
        for h in 1..=300 {
            m.touch(h);
        }
        assert_eq!(m.iter().count(), MruTracker::CAP);
    }
    #[test]
    fn enumeration_excludes_self_and_zero_pids() {
        let me = std::process::id();
        assert!(top_level_windows().iter().all(|w| w.pid != 0 && w.pid != me && w.hwnd != 0));
        assert_eq!(resolve_app_pid(HWND(std::ptr::null_mut())), 0);
    }
}
