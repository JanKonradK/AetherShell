//! Monitor enumeration / selection and AppBar edge reservation.
//!
//! v5.1 multi-monitor: [`MonitorInfo`] adds the EDID-stable `monitorDevicePath`
//! (`QueryDisplayConfig` + `DISPLAYCONFIG_TARGET_DEVICE_NAME`), which survives the GDI renumbering
//! (`\\.\DISPLAY1` <-> `\\.\DISPLAY2`) that happens on hot-plug or after a driver reset.
//! [`plan_slots`] is the pure reconciler from the bars that exist to the bars `monitor` asks for.

use aether_types::{BarEdge, MonitorTarget};
use windows::core::BOOL;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HWND, LPARAM, POINT, RECT};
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
        // One bar per monitor comes from `plan_slots`; a single-slot caller uses the primary.
        MonitorTarget::All | MonitorTarget::Selected(_) => primary,
    };
    wanted.or(primary).or((!monitors.is_empty()).then_some(0))
}

// ---- v5.1 multi-monitor ------------------------------------------------------------------------

/// A display plus its EDID-stable identity.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MonitorInfo {
    pub monitor: Monitor,
    /// `DISPLAYCONFIG_TARGET_DEVICE_NAME::monitorDevicePath` (`\\?\DISPLAY#...`), when known.
    pub device_path: Option<String>,
    pub friendly: String,
    /// The only connected display of its model, so a saved id of that model means this one.
    pub sole_model: bool,
}

/// EDID model (`DELA1B2`) of a `\\?\DISPLAY#DELA1B2#5&aa&0&UID1#{...}` device path. The
/// instance part after it changes when a cable moves to another port or the GPU driver is reset.
fn edid_model(path: &str) -> Option<&str> {
    let mut parts = path.split('#');
    let display = parts.next()?.to_ascii_uppercase().ends_with("DISPLAY");
    parts.next().filter(|m| display && !m.is_empty())
}

impl MonitorInfo {
    pub fn id(&self) -> &str {
        self.device_path.as_deref().unwrap_or(&self.name)
    }

    /// `id` names this display: its device path, its GDI name, or its model when no other
    /// connected display could be meant.
    pub fn matches(&self, id: &str) -> bool {
        self.id().eq_ignore_ascii_case(id)
            || self.name.eq_ignore_ascii_case(id)
            || self.sole_model
                && edid_model(self.id()).zip(edid_model(id)).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    }

    pub fn listed(&self, ids: &[String]) -> bool {
        ids.iter().any(|id| self.matches(id))
    }

    pub fn actions(&self, cfg: &aether_types::HotCornersConfig) -> [aether_types::CornerAction; 4] {
        cfg.overrides.iter().find(|o| self.matches(&o.display)).map_or(
            [cfg.top_left, cfg.top_right, cfg.bottom_left, cfg.bottom_right], |o| o.actions,
        )
    }
}

impl std::ops::Deref for MonitorInfo {
    type Target = Monitor;

    fn deref(&self) -> &Monitor {
        &self.monitor
    }
}

/// All displays with their device paths (ordered like [`enumerate`]).
pub fn enumerate_info() -> Vec<MonitorInfo> {
    let paths = display_device_paths();
    let mut list: Vec<MonitorInfo> = enumerate().into_iter().map(|monitor| with_device_path(monitor, &paths)).collect();
    mark_sole_models(&mut list);
    list
}

fn mark_sole_models(list: &mut [MonitorInfo]) {
    let models: Vec<Option<String>> = list.iter().map(|m| edid_model(m.id()).map(str::to_ascii_uppercase)).collect();
    for (m, model) in list.iter_mut().zip(&models) {
        m.sole_model = model.is_some() && models.iter().filter(|o| *o == model).count() == 1;
    }
}

fn with_device_path(monitor: Monitor, paths: &[(String, String, String)]) -> MonitorInfo {
    let entry = paths.iter().find(|(gdi, ..)| gdi.eq_ignore_ascii_case(&monitor.name));
    let device_path = entry.map(|(_, p, _)| p.clone());
    let friendly = entry.map(|(_, _, f)| f.clone()).unwrap_or_default();
    MonitorInfo { monitor, device_path, friendly, sole_model: false }
}

fn utf16_z(buf: &[u16]) -> String {
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// `(GDI device name, monitorDevicePath)` of every active path. Empty when the display config
/// can't be read (remote sessions, driver resets): callers then match by name and rect.
fn display_device_paths() -> Vec<(String, String, String)> {
    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::new();
    let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = Vec::new();
    // SAFETY: buffers are sized from `GetDisplayConfigBufferSizes` and re-sized on
    // `ERROR_INSUFFICIENT_BUFFER` (topology changed in between); request packets carry their size.
    unsafe {
        let mut ok = false;
        for _ in 0..3 {
            let (mut np, mut nm) = (0u32, 0u32);
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
                return Vec::new();
            }
            paths.resize(np as usize, DISPLAYCONFIG_PATH_INFO::default());
            modes.resize(nm as usize, DISPLAYCONFIG_MODE_INFO::default());
            let r = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
            if r == ERROR_SUCCESS {
                paths.truncate(np as usize);
                ok = true;
                break;
            }
            if r != ERROR_INSUFFICIENT_BUFFER {
                return Vec::new();
            }
        }
        if !ok {
            return Vec::new();
        }
        let mut out: Vec<(String, String, String)> = Vec::with_capacity(paths.len());
        for p in &paths {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source.header.adapterId = p.sourceInfo.adapterId;
            source.header.id = p.sourceInfo.id;
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            target.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            target.header.adapterId = p.targetInfo.adapterId;
            target.header.id = p.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 || DisplayConfigGetDeviceInfo(&mut target.header) != 0 {
                continue;
            }
            let (gdi, path) = (utf16_z(&source.viewGdiDeviceName), utf16_z(&target.monitorDevicePath));
            // Clone mode: one GDI source drives several targets; the first one names it.
            if !gdi.is_empty() && !path.is_empty() && !out.iter().any(|(g, ..)| g.eq_ignore_ascii_case(&gdi)) {
                out.push((gdi, path, utf16_z(&target.monitorFriendlyDeviceName)));
            }
        }
        out
    }
}

/// Indices of the monitors that get a bar with `MonitorTarget::All`: every display with an area,
/// duplicates (same rect) once, primary first, then left-to-right, top-to-bottom.
pub fn all_indices(monitors: &[MonitorInfo]) -> Vec<usize> {
    let mut idx: Vec<usize> = Vec::with_capacity(monitors.len());
    for (i, m) in monitors.iter().enumerate() {
        let r = m.rect;
        if r.right > r.left && r.bottom > r.top && !idx.iter().any(|&j| monitors[j].rect == r) {
            idx.push(i);
        }
    }
    idx.sort_by_key(|&i| (!monitors[i].primary, monitors[i].rect.left, monitors[i].rect.top));
    idx
}

/// The monitors that get one bar each with `MonitorTarget::All` (see [`all_indices`]); the bar
/// itself goes through [`plan_slots`].
#[cfg(test)]
pub fn select_all(monitors: &[MonitorInfo]) -> Vec<MonitorInfo> {
    all_indices(monitors).into_iter().map(|i| monitors[i].clone()).collect()
}

/// [`select`] with `Device` also matching the EDID-stable device path (before the GDI name).
pub fn select_info(monitors: &[MonitorInfo], target: &MonitorTarget) -> Option<usize> {
    if let MonitorTarget::Device(dev) = target {
        let by_path = monitors.iter().position(|m| m.device_path.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(dev)));
        if by_path.is_some() {
            return by_path;
        }
    }
    let plain: Vec<Monitor> = monitors.iter().map(|m| m.monitor.clone()).collect();
    select(&plain, target)
}

/// What identifies an existing bar slot.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SlotKey {
    pub device_path: Option<String>,
    pub name: String,
    pub rect: RECT,
    pub dpi: u32,
}

impl SlotKey {
    pub fn of(m: &MonitorInfo) -> Self {
        Self { device_path: m.device_path.clone(), name: m.name.clone(), rect: m.rect, dpi: m.dpi }
    }
}

/// An existing slot that stays, now on `monitor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotMatch {
    pub slot: usize,
    pub monitor: usize,
    /// Rect, DPI or GDI name changed: re-reserve and re-render that slot.
    pub moved: bool,
}

/// Reconciliation from the current bar slots to the wanted ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlotPlan {
    /// In wanted-monitor order.
    pub keep: Vec<SlotMatch>,
    /// Monitor indices that need a new slot, in wanted order.
    pub create: Vec<usize>,
    /// Slot indices to destroy (their monitor left or is no longer targeted).
    pub remove: Vec<usize>,
}

impl SlotPlan {
    #[cfg(test)]
    pub fn is_noop(&self) -> bool {
        self.create.is_empty() && self.remove.is_empty() && self.keep.iter().all(|k| !k.moved)
    }
}

/// Explicit selections never spill onto an unselected screen when a display disconnects.
pub fn bar_indices(monitors: &[MonitorInfo], target: &MonitorTarget) -> Vec<usize> {
    match target {
        MonitorTarget::All => all_indices(monitors),
        MonitorTarget::Selected(ids) => selection(monitors, ids, false),
        other => select_info(monitors, other).into_iter().collect(),
    }
}

/// Displays listed in `ids`. With `borrow` (the Windows taskbar is hidden) the primary display
/// stands in while none of them is connected, so a screen is never left without any taskbar. The
/// saved choice stays as it is and applies again once its display is back.
pub fn selection(monitors: &[MonitorInfo], ids: &[String], borrow: bool) -> Vec<usize> {
    let all = all_indices(monitors);
    let listed: Vec<usize> = all.iter().copied().filter(|&i| monitors[i].listed(ids)).collect();
    if listed.is_empty() && borrow && !ids.is_empty() {
        return all.first().copied().into_iter().collect();
    }
    listed
}

/// The bar target to use now (see [`selection`]).
pub fn effective_target(monitors: &[MonitorInfo], target: &MonitorTarget, borrow: bool) -> MonitorTarget {
    match target {
        MonitorTarget::Selected(ids) if borrow => {
            MonitorTarget::Selected(selection(monitors, ids, true).into_iter().map(|i| monitors[i].id().to_owned()).collect())
        }
        t => t.clone(),
    }
}

/// Pure slot reconciler. Slots match in three passes: EDID device path, then GDI name, then identical rect; a
/// name/rect match is refused when both sides know different device paths (another panel on the
/// same port).
pub fn plan_slots(current: &[SlotKey], monitors: &[MonitorInfo], target: &MonitorTarget) -> SlotPlan {
    let wanted = bar_indices(monitors, target);
    let conflict = |s: &SlotKey, m: &MonitorInfo| match (&s.device_path, &m.device_path) {
        (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
        _ => false,
    };
    let passes: [&dyn Fn(&SlotKey, &MonitorInfo) -> bool; 3] = [
        &|s, m| matches!((&s.device_path, &m.device_path), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b)),
        &|s, m| !conflict(s, m) && s.name.eq_ignore_ascii_case(&m.name),
        &|s, m| !conflict(s, m) && s.rect == m.rect,
    ];
    let mut slot_of: Vec<Option<usize>> = vec![None; wanted.len()];
    let mut taken = vec![false; current.len()];
    for pass in passes {
        for (w, &mi) in wanted.iter().enumerate() {
            if slot_of[w].is_some() {
                continue;
            }
            if let Some(si) = (0..current.len()).find(|&si| !taken[si] && pass(&current[si], &monitors[mi])) {
                taken[si] = true;
                slot_of[w] = Some(si);
            }
        }
    }
    let mut plan = SlotPlan::default();
    for (w, &mi) in wanted.iter().enumerate() {
        match slot_of[w] {
            Some(si) => {
                let (s, m) = (&current[si], &monitors[mi]);
                let moved = s.rect != m.rect || s.dpi != m.dpi || !s.name.eq_ignore_ascii_case(&m.name);
                plan.keep.push(SlotMatch { slot: si, monitor: mi, moved });
            }
            None => plan.create.push(mi),
        }
    }
    plan.remove = (0..current.len()).filter(|&si| !taken[si]).collect();
    plan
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
#[cfg(test)]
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
pub fn reserve(hwnd: HWND, mon: &Monitor, edge: BarEdge, height: i32, previous: Option<RECT>) -> RECT {
    let mut d = data(hwnd);
    d.uEdge = if edge == BarEdge::Top { ABE_TOP } else { ABE_BOTTOM };
    d.rc = edge_rect(mon.rect, edge, height);
    // SAFETY: struct sized correctly.
    unsafe {
        SHAppBarMessage(ABM_QUERYPOS, &mut d);
        d.rc = adjust_proposed(d.rc, mon.rect, edge, height);
        if previous != Some(d.rc) {
            SHAppBarMessage(ABM_SETPOS, &mut d);
        }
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

    fn info(name: &str, l: i32, w: i32, primary: bool, path: Option<&str>) -> MonitorInfo {
        MonitorInfo { monitor: mon(name, l, w, primary), device_path: path.map(Into::into), ..Default::default() }
    }

    const P1: &str = r"\\?\DISPLAY#DELA1B2#5&aa&0&UID1#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
    const P2: &str = r"\\?\DISPLAY#GSM5B7F#5&bb&0&UID2#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";

    #[test]
    fn select_all_orders_primary_first_and_drops_duplicates() {
        let mut mirror = info(r"\\.\DISPLAY3", 0, 2560, false, None);
        mirror.monitor.primary = false;
        let m = [
            info(r"\\.\DISPLAY1", 2560, 1920, false, Some(P2)),
            info(r"\\.\DISPLAY2", 0, 2560, true, Some(P1)),
            mirror,
            MonitorInfo { monitor: Monitor { rect: RECT::default(), ..mon("Z", 0, 0, false) }, ..Default::default() },
            info(r"\\.\DISPLAY4", -1920, 1920, false, None),
        ];
        let names: Vec<String> = select_all(&m).into_iter().map(|x| x.name.clone()).collect();
        assert_eq!(names, [r"\\.\DISPLAY2", r"\\.\DISPLAY4", r"\\.\DISPLAY1"]);
        assert!(select_all(&[]).is_empty());
    }

    #[test]
    fn device_targets_match_the_edid_path_before_the_gdi_name() {
        let m = [info(r"\\.\DISPLAY1", 0, 2560, true, Some(P1)), info(r"\\.\DISPLAY2", 2560, 1920, false, Some(P2))];
        assert_eq!(select_info(&m, &MonitorTarget::Device(P2.to_ascii_lowercase())), Some(1));
        assert_eq!(select_info(&m, &MonitorTarget::Device(r"\\.\display2".into())), Some(1));
        assert_eq!(select_info(&m, &MonitorTarget::Device("gone".into())), Some(0), "falls back to primary");
        assert_eq!(select_info(&m, &MonitorTarget::Secondary), Some(1));
        assert_eq!(select_info(&m, &MonitorTarget::All), Some(0));
        let paths = vec![(r"\\.\DISPLAY2".to_string(), P2.to_string(), "Panel".into())];
        assert_eq!(with_device_path(mon(r"\\.\display2", 0, 10, false), &paths).device_path.as_deref(), Some(P2));
        assert_eq!(with_device_path(mon(r"\\.\DISPLAY9", 0, 10, false), &paths).device_path, None);
    }

    #[test]
    fn explicit_bars_can_park_and_reconnect_without_falling_back_to_primary() {
        let a = info(r"\\.\DISPLAY1", 0, 2560, true, Some(P1));
        let b = info(r"\\.\DISPLAY2", -1920, 1920, false, Some(P2));
        let both = [a.clone(), b.clone()];
        let slots = [SlotKey::of(&a), SlotKey::of(&b)];
        let target = MonitorTarget::Selected(vec![P2.to_lowercase()]);
        let plan = plan_slots(&slots, &both, &target);
        assert_eq!(crate::app::home_controller(&plan), (vec![(0, 1)], vec![], vec![1]));
        let plan = plan_slots(&slots, &both[..1], &target);
        assert!(plan.keep.is_empty() && plan.create.is_empty());
        assert_eq!(plan.remove, [0, 1]);
        assert!(bar_indices(&both, &MonitorTarget::Selected(vec![])).is_empty());
        let plan = plan_slots(&[], &both, &target);
        assert_eq!(crate::app::home_controller(&plan), (vec![(0, 1)], vec![], vec![]));
    }

    #[test]
    fn a_display_keeps_its_place_on_another_port_and_the_taskbar_never_vanishes() {
        // The saved id carries UID2; the same panel came back as UID9.
        let moved = P2.replace("UID2", "UID9");
        let mut list = vec![info(r"\\.\DISPLAY1", 0, 2560, true, Some(P1)), info(r"\\.\DISPLAY2", -2560, 2560, false, Some(&moved))];
        let saved = vec![P2.to_string()];
        mark_sole_models(&mut list);
        assert_eq!(selection(&list, &saved, false), [1]);
        assert_eq!(bar_indices(&list, &MonitorTarget::Selected(saved.clone())), [1]);
        assert!(!list[0].matches(P2));

        // Two panels of one model are only told apart by the exact path.
        let twin = info(r"\\.\DISPLAY3", 2560, 2560, false, Some(&P2.replace("UID2", "UID3")));
        list.push(twin);
        mark_sole_models(&mut list);
        assert!(selection(&list, &saved, false).is_empty());
        assert_eq!(selection(&list, &[moved], false), [1]);

        // Unplugged: nothing next to the Windows taskbar, the primary display when it is hidden.
        let one = &list[..1];
        assert!(selection(one, &saved, false).is_empty());
        assert_eq!(selection(one, &saved, true), [0]);
        assert!(selection(one, &[], true).is_empty(), "choosing no display is a choice");
        let target = MonitorTarget::Selected(saved);
        assert_eq!(effective_target(one, &target, false), target);
        assert_eq!(bar_indices(one, &effective_target(one, &target, true)), [0]);
        assert_eq!(effective_target(one, &MonitorTarget::All, true), MonitorTarget::All);

        for id in ["", "gone", r"\\.\DISPLAY1", "a#b", r"\\?\DISPLAY##x"] {
            assert_eq!(edid_model(id), None, "{id}");
        }
    }

    #[test]
    fn plan_slots_reconciles_hot_plug_renumbering_and_targets() {
        let a = info(r"\\.\DISPLAY1", 0, 2560, true, Some(P1));
        let b = info(r"\\.\DISPLAY2", 2560, 1920, false, Some(P2));
        let both = [a.clone(), b.clone()];
        let slots_ab = [SlotKey::of(&a), SlotKey::of(&b)];

        // Steady state: nothing to do.
        let plan = plan_slots(&slots_ab, &both, &MonitorTarget::All);
        assert!(plan.is_noop(), "{plan:?}");
        assert_eq!(plan.keep.iter().map(|k| (k.slot, k.monitor)).collect::<Vec<_>>(), [(0, 0), (1, 1)]);

        // Hot-plug: one new slot; unplug: one removed.
        let plan = plan_slots(&slots_ab[..1], &both, &MonitorTarget::All);
        assert_eq!((plan.create.clone(), plan.remove.clone()), (vec![1], vec![]));
        let plan = plan_slots(&slots_ab, &both[..1], &MonitorTarget::All);
        assert_eq!((plan.create.clone(), plan.remove.clone()), (vec![], vec![1]));

        // GDI renumbering: names swapped, EDID paths stable -> same slots, marked moved by name.
        let a2 = MonitorInfo { monitor: Monitor { name: r"\\.\DISPLAY2".into(), ..a.monitor.clone() }, ..a.clone() };
        let b2 = MonitorInfo { monitor: Monitor { name: r"\\.\DISPLAY1".into(), ..b.monitor.clone() }, ..b.clone() };
        let plan = plan_slots(&slots_ab, &[b2, a2], &MonitorTarget::All);
        assert_eq!(plan.keep.iter().map(|k| (k.slot, k.monitor, k.moved)).collect::<Vec<_>>(), [(0, 1, true), (1, 0, true)]);
        assert!(plan.create.is_empty() && plan.remove.is_empty());

        // A different panel on the same port (same GDI name, other EDID): replace the slot.
        let other = info(r"\\.\DISPLAY2", 2560, 1920, false, Some("other"));
        let plan = plan_slots(&slots_ab, &[a.clone(), other], &MonitorTarget::All);
        assert_eq!((plan.create.clone(), plan.remove.clone()), (vec![1], vec![1]));

        // No device paths anywhere (remote session): GDI name, then rect.
        let bare = [info(r"\\.\DISPLAY1", 0, 2560, true, None), info(r"\\.\DISPLAY7", 2560, 1920, false, None)];
        let plan = plan_slots(&slots_ab, &bare, &MonitorTarget::All);
        assert_eq!(plan.keep.iter().map(|k| (k.slot, k.monitor, k.moved)).collect::<Vec<_>>(), [(0, 0, false), (1, 1, true)]);

        // DPI change keeps the slot but marks it moved.
        let mut hi = b.clone();
        hi.monitor.dpi = 144;
        assert!(plan_slots(&slots_ab, &[a.clone(), hi], &MonitorTarget::All).keep[1].moved);

        // Leaving Full Shell (All -> Secondary): keep the secondary slot, drop the primary one.
        let plan = plan_slots(&slots_ab, &both, &MonitorTarget::Secondary);
        assert_eq!(plan.keep, [SlotMatch { slot: 1, monitor: 1, moved: false }]);
        assert_eq!((plan.create.clone(), plan.remove.clone()), (vec![], vec![0]));
        // First bar ever.
        let plan = plan_slots(&[], &both, &MonitorTarget::Primary);
        assert_eq!((plan.create.clone(), plan.keep.len()), (vec![0], 0));
        assert!(plan_slots(&[], &[], &MonitorTarget::All).is_noop());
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
