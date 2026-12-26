//! Outer and multi-monitor seam hot-corner detector (coalesced adaptive poll).
//!
//! Every `CornerDetectionMode` (including a persisted legacy `Sentinel`) runs the adaptive poll:
//! the old click-through sentinel windows saw no input and behaved identically.
//!
//! Also owns the auto-hide Dock's edge reveal (outer edges only: a monitor seam never reveals,
//! a wider band while a drag is in flight) and the Show Desktop toggle that replaced the Dock's
//! old Show Desktop tile ([`toggle_show_desktop`]).

use std::time::{Duration, Instant};

use aether_types::{CornerAction, DockConfig, DockPosition, HotCornersConfig};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetCursorPos, IsIconic, IsWindow, KillTimer, SetCoalescableTimer, ShowWindowAsync, SW_MINIMIZE, SW_RESTORE,
};

const POLL_MS: u32 = 100;
const COALESCABLE_TOLERANCE_MS: u32 = 32;
/// Cursor distance (physical px) from the Dock edge that counts as "at the edge".
pub const DOCK_EDGE_PX: i32 = 2;
/// Edge band while the left button is held (a file drag reveals the Dock to drop on it).
pub const DOCK_EDGE_DRAG_PX: i32 = 8;
/// Edge ends left to the hot corners (physical px from each monitor corner).
pub const DOCK_EDGE_END_PX: i32 = 48;
/// Dwell at the Dock edge before revealing.
pub const DOCK_EDGE_DWELL: Duration = Duration::from_millis(120);
/// Minimum gap between self-heal re-enumerations of a stale monitor cache.
const MONITOR_RESYNC: Duration = Duration::from_secs(2);

/// The cursor is always on some monitor: outside every cached bound means the cache is stale (a
/// topology / DPI change whose `WM_DISPLAYCHANGE` resync was lost), which silently kills corners
/// and the edge reveal on the new area.
fn cache_stale(pt: (i32, i32), monitors: &[MonitorBounds], last: Option<Instant>, now: Instant) -> bool {
    !monitors.iter().any(|r| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom)
        && last.is_none_or(|t| now.saturating_duration_since(t) >= MONITOR_RESYNC)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CornerId {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Detect whether `(x, y)` lies inside any monitor's outer or seam corner box.
pub fn detect_corner(
    x: i32,
    y: i32,
    monitors: &[MonitorBounds],
    margin_px: i32,
) -> Option<(usize, CornerId)> {
    let m = margin_px.clamp(1, 32);
    for (idx, r) in monitors.iter().enumerate() {
        let near_l = x >= r.left && x < r.left + m;
        let near_r = x < r.right && x >= r.right - m;
        let near_t = y >= r.top && y < r.top + m;
        let near_b = y < r.bottom && y >= r.bottom - m;
        if near_t && near_l {
            return Some((idx, CornerId::TopLeft));
        }
        if near_t && near_r {
            return Some((idx, CornerId::TopRight));
        }
        if near_b && near_l {
            return Some((idx, CornerId::BottomLeft));
        }
        if near_b && near_r {
            return Some((idx, CornerId::BottomRight));
        }
    }
    None
}

/// Monitor index whose Dock edge (per `position`) the cursor touches, within `edge_px` of the
/// edge and at least `end_px` away from both edge ends (those belong to the hot corners). Only
/// outer edges count: where another monitor continues past the edge (a seam) the pointer is just
/// crossing over, so it never reveals.
pub fn detect_dock_edge(
    x: i32,
    y: i32,
    monitors: &[MonitorBounds],
    position: DockPosition,
    edge_px: i32,
    end_px: i32,
) -> Option<usize> {
    let e = edge_px.clamp(1, 16);
    monitors.iter().position(|r| {
        let inside = x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if !inside {
            return false;
        }
        let (at_edge, beyond) = match position {
            DockPosition::Bottom => (y >= r.bottom - e && x >= r.left + end_px && x < r.right - end_px, (x, r.bottom)),
            DockPosition::Left => (x < r.left + e && y >= r.top + end_px && y < r.bottom - end_px, (r.left - 1, y)),
            DockPosition::Right => (x >= r.right - e && y >= r.top + end_px && y < r.bottom - end_px, (r.right, y)),
        };
        at_edge && !monitors.iter().any(|o| beyond.0 >= o.left && beyond.0 < o.right && beyond.1 >= o.top && beyond.1 < o.bottom)
    })
}

/// Show Desktop as a toggle: the first call minimizes every app window and remembers them, the
/// next call restores exactly those (if they are all still minimized).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShowDesktopState {
    minimized: Vec<isize>,
}

/// What one Show Desktop toggle does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShowDesktopStep {
    Minimize(Vec<isize>),
    Restore(Vec<isize>),
    Nothing,
}

impl ShowDesktopState {
    /// `live` = every app window with its minimized flag, in Z-order (topmost first).
    pub fn toggle(&mut self, live: &[(isize, bool)]) -> ShowDesktopStep {
        let still: Vec<isize> = self.minimized.iter().copied().filter(|h| live.iter().any(|(w, min)| w == h && *min)).collect();
        let restored_any = live.iter().any(|(w, min)| !*min && self.minimized.contains(w));
        let others_shown = live.iter().any(|(w, min)| !*min && !self.minimized.contains(w));
        if !still.is_empty() && !restored_any && !others_shown {
            self.minimized.clear();
            // Restore bottom-up so the previous top window ends up on top again.
            return ShowDesktopStep::Restore(still.into_iter().rev().collect());
        }
        let shown: Vec<isize> = live.iter().filter(|(_, min)| !*min).map(|(w, _)| *w).collect();
        if shown.is_empty() {
            self.minimized.clear();
            return ShowDesktopStep::Nothing;
        }
        self.minimized = shown.clone();
        ShowDesktopStep::Minimize(shown)
    }
}

thread_local! {
    static SHOW_DESKTOP: std::cell::RefCell<ShowDesktopState> = std::cell::RefCell::new(ShowDesktopState::default());
}

fn is_shell_surface(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    // SAFETY: fixed buffer on a window handle (stale handles return 0).
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Hot-corner Show Desktop: minimizes every app window, or restores the ones it minimized.
pub fn toggle_show_desktop() {
    let live: Vec<(isize, bool)> = aether_system::windows_ctl::top_level_windows()
        .into_iter()
        .filter(|w| !is_shell_surface(HWND(w.hwnd as *mut _)))
        .map(|w| (w.hwnd, w.minimized))
        .collect();
    let step = SHOW_DESKTOP.with(|s| s.borrow_mut().toggle(&live));
    let (list, cmd) = match step {
        ShowDesktopStep::Minimize(v) => (v, SW_MINIMIZE),
        ShowDesktopStep::Restore(v) => (v, SW_RESTORE),
        ShowDesktopStep::Nothing => return,
    };
    for raw in list {
        let h = HWND(raw as *mut _);
        // SAFETY: asynchronous show-state change of a live top-level window (never blocks on a
        // hung app).
        unsafe {
            if IsWindow(Some(h)).as_bool() && (cmd == SW_RESTORE) == IsIconic(h).as_bool() {
                let _ = ShowWindowAsync(h, cmd);
            }
        }
    }
}

fn action_for(cfg: &HotCornersConfig, corner: CornerId) -> CornerAction {
    match corner {
        CornerId::TopLeft => cfg.top_left,
        CornerId::TopRight => cfg.top_right,
        CornerId::BottomLeft => cfg.bottom_left,
        CornerId::BottomRight => cfg.bottom_right,
    }
}

/// Hot-corner controller supporting zero-overhead disabled mode, cached multi-monitor bounds and
/// coalesced `SetCoalescableTimer` polling.
#[derive(Default)]
pub struct HotCornerTracker {
    active_zone: Option<(usize, CornerId)>,
    entered_at: Option<Instant>,
    fired_for_visit: bool,
    timer_armed: bool,
    monitors: Vec<MonitorBounds>,
    routes: Vec<([CornerAction; 4], bool)>,
    dock_monitor: Option<usize>,
    /// Dock edge dwell start and whether this visit already revealed the Dock.
    dock_edge_since: Option<Instant>,
    dock_edge_anchor: Option<(i32, i32)>,
    dock_edge_fired: bool,
    resynced_at: Option<Instant>,
    editing: bool,
}

impl HotCornerTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_visit(&mut self) {
        self.active_zone = None;
        self.entered_at = None;
        self.fired_for_visit = false;
    }

    /// Keep all bounds, including excluded displays. They still define interior seams.
    fn configure(&mut self, cfg: &HotCornersConfig, dock: &DockConfig, screens: &[crate::appbar::MonitorInfo]) {
        let bounds: Vec<_> = screens.iter().map(|m| MonitorBounds {
            left: m.rect.left, top: m.rect.top, right: m.rect.right, bottom: m.rect.bottom,
        }).collect();
        let routes: Vec<_> = screens.iter().enumerate().map(|(i, m)| {
            (m.actions(cfg), crate::dock::placement::reveals_on(dock, screens, i))
        }).collect();
        if self.monitors != bounds || self.routes != routes {
            self.reset_visit();
            self.reset_dock_edge();
            self.monitors = bounds;
            self.routes = routes;
        }
    }

    pub fn sync_runtime(
        &mut self, hwnd: HWND, timer: usize, cfg: &HotCornersConfig, dock: &DockConfig,
        screens: &[crate::appbar::MonitorInfo], paused: bool,
    ) -> bool {
        self.configure(cfg, dock, screens);
        let edge = dock.enabled && dock.auto_hide && self.routes.iter().any(|r| r.1);
        let corners = cfg.enabled && self.routes.iter().any(|r| r.0 != [CornerAction::None; 4]);
        if !edge {
            self.reset_dock_edge();
        }
        if !corners {
            self.reset_visit();
        }
        if paused || !(corners || edge) {
            self.pause(hwnd, timer);
        } else if !self.timer_armed && !hwnd.is_invalid() {
            // SAFETY: timer belongs to the controller, including while its bar is hidden.
            self.timer_armed = unsafe {
                SetCoalescableTimer(Some(hwnd), timer, POLL_MS, None, COALESCABLE_TOLERANCE_MS) != 0
            };
        }
        paused || !(corners || edge) || self.timer_armed
    }

    /// Pure testable state step at cursor `(x, y)` and timestamp `now`.
    pub fn poll_at(
        &mut self,
        pt: (i32, i32),
        monitors: &[MonitorBounds],
        cfg: &HotCornersConfig,
        fullscreen_block: bool,
        now: Instant,
    ) -> Option<CornerAction> {
        if !cfg.enabled || fullscreen_block {
            self.reset_visit();
            return None;
        }
        let Some((idx, corner)) = detect_corner(pt.0, pt.1, monitors, cfg.edge_margin_px) else {
            self.reset_visit();
            return None;
        };
        let action = self.routes.get(idx).map_or_else(|| action_for(cfg, corner), |r| r.0[corner as usize]);
        if action == CornerAction::None {
            self.reset_visit();
            return None;
        }
        let zone = (idx, corner);
        if self.active_zone != Some(zone) {
            self.active_zone = Some(zone);
            self.entered_at = Some(now);
            self.fired_for_visit = false;
        }
        if self.fired_for_visit {
            return None;
        }
        let entered = self.entered_at.unwrap_or(now);
        if now.saturating_duration_since(entered) >= Duration::from_millis(cfg.dwell_ms as u64) {
            self.fired_for_visit = true;
            return Some(action);
        }
        None
    }

    /// Moving over a corner in the editor must never run the action just assigned.
    /// Require a fresh visit after closing it with the keyboard while still at the edge.
    fn suppress_editor_visit(&mut self, editing: bool, at_edge: bool) -> bool {
        self.editing = editing || (self.editing && at_edge);
        if self.editing {
            self.reset_visit();
            self.reset_dock_edge();
        }
        self.editing
    }

    /// One pointer sample for both gestures. Check foreground occlusion only at a
    /// potential trigger, including on screens without an AppBar registration.
    pub fn poll(&mut self, cfg: &HotCornersConfig, dock: &DockConfig) -> (Option<CornerAction>, bool) {
        let mut pt = POINT::default();
        // SAFETY: stateless input queries with a local out pointer.
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            self.reset_visit();
            self.reset_dock_edge();
            return (None, false);
        }
        let now = Instant::now();
        if cache_stale((pt.x, pt.y), &self.monitors, self.resynced_at, now) {
            self.resynced_at = Some(now);
            self.configure(cfg, dock, &crate::appbar::enumerate_info());
        }
        // SAFETY: reads key state, no pointers.
        let dragging = unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) } as u16 & 0x8000 != 0;
        let band = if dragging { DOCK_EDGE_DRAG_PX } else { DOCK_EDGE_PX };
        let mons = std::mem::take(&mut self.monitors);
        let candidate = detect_corner(pt.x, pt.y, &mons, cfg.edge_margin_px).map(|p| p.0)
            .or_else(|| detect_dock_edge(pt.x, pt.y, &mons, dock.position, band, DOCK_EDGE_END_PX));
        if self.suppress_editor_visit(crate::settings_window::editing_corners(), candidate.is_some()) {
            self.monitors = mons;
            return (None, false);
        }
        let blocked = candidate.is_some_and(|i| {
            let MonitorBounds { left, top, right, bottom } = mons[i];
            // SAFETY: read-only foreground query.
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            crate::dock::fullscreen_on(fg, windows::Win32::Foundation::RECT { left, top, right, bottom })
        });
        let p = (pt.x, pt.y);
        let action = self.poll_at(p, &mons, cfg, blocked || dragging, now);
        let occupied = candidate.is_some() && dock.auto_hide && crate::dock::edge_occupied(p);
        let reveal = self.poll_dock_edge_band(p, &mons, dock, occupied, blocked, band, now);
        self.monitors = mons;
        (action, reveal)
    }

    /// Pure Dock-edge dwell step: `true` once per visit after [`DOCK_EDGE_DWELL`].
    #[cfg(test)]
    pub fn poll_dock_edge_at(
        &mut self,
        pt: (i32, i32),
        monitors: &[MonitorBounds],
        dock: &DockConfig,
        dock_visible: bool,
        fullscreen_block: bool,
        now: Instant,
    ) -> bool {
        self.poll_dock_edge_band(pt, monitors, dock, dock_visible, fullscreen_block, DOCK_EDGE_PX, now)
    }

    /// [`Self::poll_dock_edge_at`] with an explicit edge band (wider while dragging).
    #[allow(clippy::too_many_arguments)]
    pub fn poll_dock_edge_band(
        &mut self,
        pt: (i32, i32),
        monitors: &[MonitorBounds],
        dock: &DockConfig,
        dock_visible: bool,
        fullscreen_block: bool,
        band: i32,
        now: Instant,
    ) -> bool {
        if !dock.enabled || !dock.auto_hide || fullscreen_block {
            self.reset_dock_edge();
            return false;
        }
        let Some(idx) = detect_dock_edge(pt.0, pt.1, monitors, dock.position, band, DOCK_EDGE_END_PX)
            .filter(|&idx| self.routes.get(idx).is_none_or(|r| r.1)) else {
            self.reset_dock_edge();
            return false;
        };
        if self.dock_monitor != Some(idx) {
            self.reset_dock_edge();
            self.dock_monitor = Some(idx);
        }
        if dock_visible {
            // Already shown: latch the visit so leaving the Dock onto the edge does not re-fire.
            self.dock_edge_fired = true;
            return false;
        }
        // A sweep along the screen edge is usually a trip to a corner.
        // Tolerate hand jitter and let a file drag keep its larger target.
        let anchor = *self.dock_edge_anchor.get_or_insert(pt);
        if band == DOCK_EDGE_PX && (anchor.0.abs_diff(pt.0) > 16 || anchor.1.abs_diff(pt.1) > 16) {
            self.dock_edge_anchor = Some(pt);
            self.dock_edge_since = Some(now);
        }
        let since = *self.dock_edge_since.get_or_insert(now);
        if self.dock_edge_fired || now.saturating_duration_since(since) < DOCK_EDGE_DWELL {
            return false;
        }
        self.dock_edge_fired = true;
        true
    }

    fn reset_dock_edge(&mut self) {
        self.dock_monitor = None;
        self.dock_edge_since = None;
        self.dock_edge_anchor = None;
        self.dock_edge_fired = false;
    }

    /// Session lock / display off: stops polling (0 Hz). The next `sync_runtime*` re-arms it.
    pub fn pause(&mut self, bar_hwnd: HWND, timer_id: usize) {
        self.reset_visit();
        self.reset_dock_edge();
        self.stop_timer(bar_hwnd, timer_id);
    }

    fn stop_timer(&mut self, bar_hwnd: HWND, timer_id: usize) {
        if self.timer_armed && !bar_hwnd.is_invalid() {
            // SAFETY: owns `bar_hwnd` timer ID.
            unsafe {
                let _ = KillTimer(Some(bar_hwnd), timer_id);
            }
            self.timer_armed = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_a_corner_requires_a_new_visit_before_activation() {
        let mut tracker = HotCornerTracker::new();
        assert!(tracker.suppress_editor_visit(true, false));
        assert!(tracker.suppress_editor_visit(true, true));
        assert!(tracker.suppress_editor_visit(false, true));
        assert!(!tracker.suppress_editor_visit(false, false));
        assert!(!tracker.suppress_editor_visit(false, true));
    }

    fn dual_monitors() -> Vec<MonitorBounds> {
        vec![
            MonitorBounds { left: 0, top: 0, right: 1920, bottom: 1080 },
            MonitorBounds { left: 1920, top: 0, right: 3840, bottom: 1080 },
        ]
    }

    #[test]
    fn outer_and_seam_corners_trigger_once_after_dwell() {
        let mons = dual_monitors();
        let cfg = HotCornersConfig {
            enabled: true,
            dwell_ms: 120,
            edge_margin_px: 4,
            bottom_left: CornerAction::Launcher,
            top_right: CornerAction::Dock,
            ..HotCornersConfig::default()
        };
        let mut tracker = HotCornerTracker::new();
        let t0 = Instant::now();

        // Enter seam corner on monitor 1 (x = 3839, y = 1)
        assert_eq!(tracker.poll_at((3839, 1), &mons, &cfg, false, t0), None);
        assert_eq!(
            tracker.poll_at((3839, 1), &mons, &cfg, false, t0 + Duration::from_millis(80)),
            None
        );
        // Fires once past dwell
        assert_eq!(
            tracker.poll_at((3839, 1), &mons, &cfg, false, t0 + Duration::from_millis(125)),
            Some(CornerAction::Dock)
        );
        // Does not repeat while lingering inside the corner
        assert_eq!(
            tracker.poll_at((3838, 2), &mons, &cfg, false, t0 + Duration::from_millis(400)),
            None
        );
        // Exit resets latch
        assert_eq!(
            tracker.poll_at((2500, 500), &mons, &cfg, false, t0 + Duration::from_millis(450)),
            None
        );
        assert_eq!(
            tracker.poll_at((1, 1078), &mons, &cfg, false, t0 + Duration::from_millis(500)),
            None
        );
        assert_eq!(
            tracker.poll_at((1, 1078), &mons, &cfg, false, t0 + Duration::from_millis(630)),
            Some(CornerAction::Launcher)
        );
    }

    #[test]
    fn routes_bind_actions_and_dwell_to_the_screen_including_negative_coordinates() {
        use crate::appbar::{Monitor, MonitorInfo};
        use windows::Win32::Foundation::RECT;
        let screens = [("left", -1920), ("right", 0)].map(|(id, left)| MonitorInfo {
            monitor: Monitor { rect: RECT { left, top: -50, right: left + 1920, bottom: 1030 }, ..Default::default() },
            device_path: Some(id.into()), ..Default::default()
        });
        let mut cfg = HotCornersConfig { enabled: true, dwell_ms: 100, ..Default::default() };
        let actions = [CornerAction::Today, CornerAction::ControlCenter, CornerAction::WindowPicker, CornerAction::Clipboard];
        cfg.overrides.push(aether_types::DisplayCorners { display: "LEFT".into(), actions });
        let mut dock = DockConfig { enabled: true, displays: vec!["right".into()], ..Default::default() };
        let mut tracker = HotCornerTracker::default();
        tracker.configure(&cfg, &dock, &screens);
        let m = tracker.monitors.clone();
        let t = Instant::now();
        let later = t + Duration::from_millis(150);
        for (pt, action) in [(-1920, -50), (-1, -50), (-1920, 1029), (-1, 1029)].into_iter().zip(actions) {
            assert_eq!(tracker.poll_at(pt, &m, &cfg, false, t), None);
            assert_eq!(tracker.poll_at(pt, &m, &cfg, false, later), Some(action));
            assert_eq!(tracker.poll_at(pt, &m, &cfg, false, later), None);
        }
        assert_eq!(tracker.poll_at((0, -50), &m, &cfg, false, later), None);
        assert!(!tracker.poll_dock_edge_at((-300, 1029), &m, &dock, false, false, t));
        assert!(!tracker.poll_dock_edge_at((-300, 1029), &m, &dock, false, false, later));
        assert!(!tracker.poll_dock_edge_at((300, 1029), &m, &dock, false, false, t));
        assert!(tracker.poll_dock_edge_at((300, 1029), &m, &dock, false, false, later));
        dock.displays.clear();
        tracker.configure(&cfg, &dock, &screens);
        assert!(!tracker.poll_dock_edge_at((-300, 1029), &m, &dock, false, false, t));
        assert!(!tracker.poll_dock_edge_at((300, 1029), &m, &dock, false, false, later));
    }

    #[test]
    fn dock_edge_detection_respects_position_and_corner_ends() {
        let mons = dual_monitors();
        let b = DockPosition::Bottom;
        assert_eq!(detect_dock_edge(960, 1079, &mons, b, 2, 48), Some(0));
        assert_eq!(detect_dock_edge(2880, 1078, &mons, b, 2, 48), Some(1));
        assert_eq!(detect_dock_edge(960, 1076, &mons, b, 2, 48), None, "too far from the edge");
        assert_eq!(detect_dock_edge(10, 1079, &mons, b, 2, 48), None, "corner end belongs to hot corners");
        assert_eq!(detect_dock_edge(1900, 1079, &mons, b, 2, 48), None);
        assert_eq!(detect_dock_edge(0, 540, &mons, DockPosition::Left, 2, 48), Some(0));
        assert_eq!(detect_dock_edge(1920, 540, &mons, DockPosition::Left, 2, 48), None, "seam edge of monitor 2 never reveals");
        assert_eq!(detect_dock_edge(1919, 540, &mons, DockPosition::Right, 2, 48), None, "seam edge of monitor 1 never reveals");
        assert_eq!(detect_dock_edge(5, 540, &mons, DockPosition::Left, 8, 48), Some(0), "drag band is wider");
        assert_eq!(detect_dock_edge(5, 540, &mons, DockPosition::Left, 2, 48), None);
        assert_eq!(detect_dock_edge(3839, 540, &mons, DockPosition::Right, 2, 48), Some(1));
        assert_eq!(detect_dock_edge(3839, 20, &mons, DockPosition::Right, 2, 48), None);
        assert_eq!(detect_dock_edge(5000, 540, &mons, DockPosition::Right, 2, 48), None, "off-screen");
    }

    #[test]
    fn dock_edge_dwell_fires_once_per_visit() {
        let mons = dual_monitors();
        let dock = DockConfig { enabled: true, auto_hide: true, ..DockConfig::default() };
        let mut t = HotCornerTracker::new();
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut sweep = HotCornerTracker::new();
        for (i, x) in [300, 450, 600, 750].into_iter().enumerate() {
            assert!(!sweep.poll_dock_edge_at((x, 1079), &mons, &dock, false, false, ms(i as u64 * 70)));
        }
        assert!(sweep.poll_dock_edge_at((753, 1079), &mons, &dock, false, false, ms(340)));
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &dock, false, false, t0));
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &dock, false, false, ms(100)));
        assert!(t.poll_dock_edge_at((961, 1079), &mons, &dock, false, false, ms(121)));
        assert!(!t.poll_dock_edge_at((961, 1079), &mons, &dock, false, false, ms(500)), "latched");
        // Leaving resets the visit.
        assert!(!t.poll_dock_edge_at((960, 500), &mons, &dock, false, false, ms(600)));
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &dock, false, false, ms(700)));
        assert!(t.poll_dock_edge_at((960, 1079), &mons, &dock, false, false, ms(900)));
        // Left Dock (the author's setup) reveals on the outer left edge only.
        let left = DockConfig { position: DockPosition::Left, ..dock.clone() };
        let mut t = HotCornerTracker::new();
        assert!(!t.poll_dock_edge_at((0, 540), &mons, &left, false, false, t0));
        assert!(t.poll_dock_edge_at((0, 540), &mons, &left, false, false, ms(130)));
        let mut t = HotCornerTracker::new();
        assert!(!t.poll_dock_edge_at((1920, 540), &mons, &left, false, false, t0));
        assert!(!t.poll_dock_edge_at((1920, 540), &mons, &left, false, false, ms(400)), "seam");
        // Visible Dock, fullscreen, disabled or pinned (no auto-hide) never fire.
        let mut t = HotCornerTracker::new();
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &dock, true, false, t0));
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &dock, false, false, ms(400)), "visit latched while shown");
        let mut t = HotCornerTracker::new();
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &dock, false, true, t0));
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &dock, false, true, ms(400)));
        let locked = DockConfig { auto_hide: false, ..dock.clone() };
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &locked, false, false, t0));
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &locked, false, false, ms(400)));
        let off = DockConfig { enabled: false, ..dock };
        assert!(!t.poll_dock_edge_at((960, 1079), &mons, &off, false, false, ms(800)));
    }

    #[test]
    fn stale_monitor_cache_resyncs_at_most_every_two_seconds() {
        let mons = dual_monitors();
        let t0 = Instant::now();
        assert!(!cache_stale((100, 100), &mons, None, t0), "on a known screen");
        assert!(cache_stale((100, 100), &[], None, t0), "empty cache");
        assert!(cache_stale((4000, 100), &mons, None, t0), "a newly attached screen");
        assert!(!cache_stale((4000, 100), &mons, Some(t0), t0 + Duration::from_millis(500)), "rate limited");
        assert!(cache_stale((4000, 100), &mons, Some(t0), t0 + MONITOR_RESYNC));
    }

    #[test]
    fn show_desktop_toggles_and_restores_only_what_it_minimized() {
        let mut s = ShowDesktopState::default();
        // 1, 2 shown; 3 already minimized.
        assert_eq!(s.toggle(&[(1, false), (2, false), (3, true)]), ShowDesktopStep::Minimize(vec![1, 2]));
        assert_eq!(s.toggle(&[(1, true), (2, true), (3, true)]), ShowDesktopStep::Restore(vec![2, 1]), "bottom-up; 3 stays");
        assert_eq!(s.toggle(&[(1, false), (2, false), (3, true)]), ShowDesktopStep::Minimize(vec![1, 2]));
        // The user opened something meanwhile: the next toggle minimizes again instead.
        assert_eq!(s.toggle(&[(4, false), (1, true), (2, true)]), ShowDesktopStep::Minimize(vec![4]));
        assert_eq!(s.toggle(&[(4, true), (1, true), (2, true)]), ShowDesktopStep::Restore(vec![4]));
        let mut empty = ShowDesktopState::default();
        assert_eq!(empty.toggle(&[(1, true)]), ShowDesktopStep::Nothing);
        assert_eq!(empty.toggle(&[]), ShowDesktopStep::Nothing);
    }

    #[test]
    fn fullscreen_or_disabled_suppresses_corners() {
        let mons = dual_monitors();
        let mut cfg = HotCornersConfig {
            enabled: true,
            bottom_left: CornerAction::Launcher,
            ..HotCornersConfig::default()
        };
        let mut tracker = HotCornerTracker::new();
        let t0 = Instant::now();
        assert_eq!(
            tracker.poll_at((1, 1078), &mons, &cfg, true, t0 + Duration::from_millis(500)),
            None
        );
        cfg.enabled = false;
        assert_eq!(
            tracker.poll_at((1, 1078), &mons, &cfg, false, t0 + Duration::from_millis(500)),
            None
        );
    }
}
