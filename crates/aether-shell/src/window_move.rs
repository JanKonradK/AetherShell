//! Shared drag-to-move for the hub, launcher and settings windows: system drag threshold,
//! multi-monitor work-area clamping with 8 DIP magnets (edges + horizontal centre), and per-window
//! positions persisted to `%LOCALAPPDATA%\AetherShell\state.toml` (never a config file).

use std::path::PathBuf;

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};

use crate::appbar::{self, Monitor};

/// Snap distance to work-area edges and the horizontal centre, in DIPs.
pub const MAGNET_DIP: f32 = 8.0;
/// A saved position is restored only if at least this share of the window lands in place.
pub const RESTORE_MIN_VISIBLE: f32 = 0.90;
/// Our own state file; deliberately distinct from every config file.
pub const STATE_FILE: &str = "state.toml";

/// Result of feeding a cursor position to a [`MoveDrag`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MoveStep {
    /// Still inside the drag threshold: treat the gesture as a click.
    Pending,
    /// The window should now occupy this rect.
    Moved(RECT),
}

/// One press-drag-release gesture moving a window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveDrag {
    grab: POINT,
    origin: RECT,
    threshold: (i32, i32),
    moving: bool,
}

impl MoveDrag {
    /// Arms a drag at `cursor` for a window at `window`, using the system drag rectangle.
    pub fn arm(cursor: POINT, window: RECT) -> Self {
        // SAFETY: plain metric queries.
        let t = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
        Self::with_threshold(cursor, window, t)
    }

    /// Like [`arm`](Self::arm) with an explicit `(cx, cy)` drag rectangle.
    pub fn with_threshold(cursor: POINT, window: RECT, (cx, cy): (i32, i32)) -> Self {
        Self { grab: cursor, origin: window, threshold: (cx.max(1), cy.max(1)), moving: false }
    }

    /// Unclamped rect for `cursor`.
    #[cfg(test)]
    pub fn update(&mut self, cursor: POINT) -> MoveStep {
        self.update_with(cursor, |r| r)
    }

    /// Rect for `cursor`, passed through `clamp` (e.g. [`clamp`]) once past the threshold.
    pub fn update_with(&mut self, cursor: POINT, clamp: impl FnOnce(RECT) -> RECT) -> MoveStep {
        let (dx, dy) = (cursor.x - self.grab.x, cursor.y - self.grab.y);
        // The drag rectangle is centred on the press point.
        if !self.moving && dx.abs() * 2 <= self.threshold.0 && dy.abs() * 2 <= self.threshold.1 {
            return MoveStep::Pending;
        }
        self.moving = true;
        MoveStep::Moved(clamp(offset(self.origin, dx, dy)))
    }

    pub fn is_moving(&self) -> bool {
        self.moving
    }
}

fn offset(r: RECT, dx: i32, dy: i32) -> RECT {
    RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy }
}

fn size(r: &RECT) -> (i32, i32) {
    ((r.right - r.left).max(0), (r.bottom - r.top).max(0))
}

fn overlap(a: &RECT, b: &RECT) -> i64 {
    let w = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    let h = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64;
    w * h
}

fn magnet_px(m: &Monitor) -> i32 {
    (MAGNET_DIP * m.scale()).round() as i32
}

/// Snaps one axis to `lo`/`hi` (and `mid`, if given) within `magnet`, then clamps into `lo..=hi`.
/// Oversized windows pin their leading edge to `lo`.
fn snap_axis(start: i32, len: i32, lo: i32, hi: i32, mid: Option<i32>, magnet: i32) -> i32 {
    if len >= hi - lo {
        return lo;
    }
    let mut s = start;
    if let Some(mid) = mid.filter(|m| (start + len / 2 - m).abs() <= magnet) {
        s = mid - len / 2;
    }
    if (s - lo).abs() <= magnet {
        s = lo;
    } else if (s + len - hi).abs() <= magnet {
        s = hi - len;
    }
    s.clamp(lo, hi - len)
}

/// Keeps `r` fully inside `work`, snapping to its edges and horizontal centre within `magnet` px.
pub fn clamp_to(r: RECT, work: RECT, magnet: i32) -> RECT {
    let (w, h) = size(&r);
    let mid = work.left + (work.right - work.left) / 2;
    let left = snap_axis(r.left, w, work.left, work.right, Some(mid), magnet);
    let top = snap_axis(r.top, h, work.top, work.bottom, None, magnet);
    RECT { left, top, right: left + w, bottom: top + h }
}

/// The monitor holding most of `r`, or the nearest one when `r` is off every screen.
fn host<'a>(r: &RECT, monitors: &'a [Monitor]) -> Option<&'a Monitor> {
    let best = monitors.iter().max_by_key(|m| overlap(r, &m.rect))?;
    if overlap(r, &best.rect) > 0 {
        return Some(best);
    }
    let (cx, cy) = ((r.left + r.right) as i64 / 2, (r.top + r.bottom) as i64 / 2);
    monitors.iter().min_by_key(|m| {
        let (mx, my) = ((m.rect.left + m.rect.right) as i64 / 2, (m.rect.top + m.rect.bottom) as i64 / 2);
        (mx - cx).pow(2) + (my - cy).pow(2)
    })
}

/// [`clamp_to`] the work area of the monitor hosting `r`, with that monitor's magnet.
pub fn clamp_among(r: RECT, monitors: &[Monitor]) -> RECT {
    match host(&r, monitors) {
        Some(m) => clamp_to(r, m.work, magnet_px(m)),
        None => r,
    }
}

/// [`clamp_among`] the live monitors.
pub fn clamp(r: RECT) -> RECT {
    clamp_among(r, &appbar::enumerate())
}

/// Window position relative to its monitor's work area, independent of resolution changes.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedPos {
    /// Device name (`\\.\DISPLAYn`).
    pub monitor: String,
    /// Top-left as a fraction of the work area.
    pub fx: f32,
    pub fy: f32,
}

impl SavedPos {
    /// Position of `r` on the monitor holding most of it.
    pub fn capture(r: RECT, monitors: &[Monitor]) -> Option<Self> {
        let m = host(&r, monitors)?;
        let (ww, wh) = size(&m.work);
        if ww == 0 || wh == 0 {
            return None;
        }
        Some(Self {
            monitor: m.name.clone(),
            fx: (r.left - m.work.left) as f32 / ww as f32,
            fy: (r.top - m.work.top) as f32 / wh as f32,
        })
    }

    /// Rect of `(w, h)` at this position, or `None` when the monitor is gone or less than
    /// [`RESTORE_MIN_VISIBLE`] of the window would stay in place.
    pub fn restore(&self, (w, h): (i32, i32), monitors: &[Monitor]) -> Option<RECT> {
        if !(self.fx.is_finite() && self.fy.is_finite()) || w <= 0 || h <= 0 {
            return None;
        }
        let m = monitors.iter().find(|m| m.name == self.monitor)?;
        let (ww, wh) = size(&m.work);
        let left = m.work.left + (self.fx * ww as f32).round() as i32;
        let top = m.work.top + (self.fy * wh as f32).round() as i32;
        let r = RECT { left, top, right: left + w, bottom: top + h };
        let visible = overlap(&r, &m.work) as f64 / (w as i64 * h as i64) as f64;
        (visible >= RESTORE_MIN_VISIBLE as f64).then(|| clamp_to(r, m.work, 0))
    }
}

/// Remembered positions of the movable windows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WindowState {
    pub hub: Option<SavedPos>,
    pub launcher: Option<SavedPos>,
    pub settings: Option<SavedPos>,
    /// The v5.1 "Clock and date moved to the center" notice in Settings was dismissed.
    pub bar_notice_dismissed: bool,
}

impl WindowState {
    /// `%LOCALAPPDATA%\AetherShell\state.toml`.
    pub fn path() -> Option<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(base).join("AetherShell").join(STATE_FILE))
    }

    /// Saved state; a missing or unreadable file means nothing is remembered.
    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| Self::from_toml(&s))
            .unwrap_or_default()
    }

    /// Atomically replaces the state file (temp file + rename).
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "LOCALAPPDATA"))?;
        self.save_to(&path)
    }

    fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if path.file_name().and_then(|n| n.to_str()) != Some(STATE_FILE) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not the state file"));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml())?;
        std::fs::rename(&tmp, path)
    }

    fn slots(&self) -> [(&'static str, &Option<SavedPos>); 3] {
        [("hub", &self.hub), ("launcher", &self.launcher), ("settings", &self.settings)]
    }

    pub fn to_toml(&self) -> String {
        let mut out = String::from("# AetherShell window positions (written automatically).\n");
        for (name, slot) in self.slots() {
            if let Some(p) = slot {
                out.push_str(&format!(
                    "\n[{name}]\nmonitor = \"{}\"\nfx = {:?}\nfy = {:?}\n",
                    escape(&p.monitor),
                    p.fx,
                    p.fy
                ));
            }
        }
        if self.bar_notice_dismissed {
            out.push_str("\n[notices]\nbar_v51 = true\n");
        }
        out
    }

    /// Lenient parser for [`to_toml`](Self::to_toml) output; incomplete tables are dropped.
    pub fn from_toml(s: &str) -> Self {
        #[derive(Default)]
        struct Partial {
            monitor: Option<String>,
            fx: Option<f32>,
            fy: Option<f32>,
        }
        let mut tables: [(&str, Partial); 3] =
            [("hub", Partial::default()), ("launcher", Partial::default()), ("settings", Partial::default())];
        let mut current: Option<usize> = None;
        let (mut notices, mut bar_notice_dismissed) = (false, false);
        for line in s.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                current = tables.iter().position(|(n, _)| *n == name.trim());
                notices = name.trim() == "notices";
                continue;
            }
            if notices {
                if let Some((key, value)) = line.split_once('=') {
                    if key.trim() == "bar_v51" {
                        bar_notice_dismissed = value.trim() == "true";
                    }
                }
                continue;
            }
            let (Some(i), Some((key, value))) = (current, line.split_once('=')) else { continue };
            let (key, value) = (key.trim(), value.trim());
            let t = &mut tables[i].1;
            match key {
                "monitor" => t.monitor = unquote(value),
                "fx" => t.fx = value.parse().ok(),
                "fy" => t.fy = value.parse().ok(),
                _ => {}
            }
        }
        let [hub, launcher, settings] = tables.map(|(_, t)| match (t.monitor, t.fx, t.fy) {
            (Some(monitor), Some(fx), Some(fy)) if fx.is_finite() && fy.is_finite() => Some(SavedPos { monitor, fx, fy }),
            _ => None,
        });
        Self { hub, launcher, settings, bar_notice_dismissed }
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn unquote(v: &str) -> Option<String> {
    let inner = v.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?),
            '"' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, w: i32, h: i32) -> RECT {
        RECT { left, top, right: left + w, bottom: top + h }
    }

    fn monitor(name: &str, r: RECT, dpi: u32) -> Monitor {
        let work = RECT { bottom: r.bottom - 48, ..r };
        Monitor { name: name.into(), rect: r, work, primary: false, dpi }
    }

    fn inside(r: &RECT, work: &RECT) -> bool {
        r.left >= work.left && r.top >= work.top && r.right <= work.right && r.bottom <= work.bottom
    }

    #[test]
    fn clamp_keeps_inside_work_area() {
        // A secondary monitor left of and above the primary (negative coordinates).
        let left = monitor(r"\\.\DISPLAY2", rect(-1920, -200, 1920, 1080), 96);
        let main = monitor(r"\\.\DISPLAY1", rect(0, 0, 2560, 1440), 144);
        let monitors = [left.clone(), main.clone()];
        for (x, y) in [(-2500, -900), (-1000, 500), (-300, 900), (2000, 1400), (40, -50), (5000, 5000)] {
            let r = clamp_among(rect(x, y, 880, 640), &monitors);
            assert_eq!((r.right - r.left, r.bottom - r.top), (880, 640), "size kept");
            assert!(inside(&r, &left.work) || inside(&r, &main.work), "{x},{y} -> {r:?}");
        }
        // Mostly on the left monitor: stays there, flush with its edges.
        let r = clamp_among(rect(-2000, -300, 880, 640), &monitors);
        assert_eq!((r.left, r.top), (left.work.left, left.work.top));
        // Oversized windows pin to the top-left of the work area.
        let r = clamp_to(rect(100, 100, 4000, 3000), main.work, 0);
        assert_eq!((r.left, r.top), (0, 0));
    }

    #[test]
    fn magnets_snap_to_edges_and_horizontal_centre() {
        let work = rect(-1920, 0, 1920, 1032);
        // Within 8 px of the left edge and of the bottom.
        let r = clamp_to(rect(-1913, 1032 - 640 - 7, 880, 640), work, 8);
        assert_eq!((r.left, r.bottom), (-1920, 1032));
        // Within 8 px of the horizontal centre.
        let r = clamp_to(rect(-1920 + 520 + 6, 200, 880, 640), work, 8);
        assert_eq!(r.left + 440, -960);
        // Outside every magnet: untouched.
        assert_eq!(clamp_to(rect(-1800, 100, 880, 640), work, 8), rect(-1800, 100, 880, 640));
    }

    #[test]
    fn saved_pos_rejected_when_monitor_gone() {
        let a = monitor(r"\\.\DISPLAY1", rect(0, 0, 1920, 1080), 96);
        let b = monitor(r"\\.\DISPLAY2", rect(1920, 0, 2560, 1440), 144);
        let saved = SavedPos::capture(rect(2400, 300, 880, 640), &[a.clone(), b.clone()]).unwrap();
        assert_eq!(saved.monitor, b.name);
        assert_eq!(saved.restore((880, 640), &[a.clone(), b.clone()]), Some(rect(2400, 300, 880, 640)));
        assert_eq!(saved.restore((880, 640), &[a.clone()]), None, "monitor unplugged");
        // Same name, smaller work area: under 90 % would stay in place.
        let shrunk = SavedPos { monitor: a.name.clone(), fx: 0.9, fy: 0.1 };
        assert_eq!(shrunk.restore((880, 640), &[a.clone()]), None);
        let fine = SavedPos { monitor: a.name.clone(), fx: 0.5, fy: 0.2 };
        assert!(fine.restore((880, 640), &[a]).is_some_and(|r| r.left == 960));
    }

    #[test]
    fn drag_waits_for_the_threshold_then_follows_the_cursor() {
        let mut d = MoveDrag::with_threshold(POINT { x: 100, y: 100 }, rect(0, 0, 880, 640), (4, 4));
        assert_eq!(d.update(POINT { x: 102, y: 98 }), MoveStep::Pending);
        assert!(!d.is_moving());
        assert_eq!(d.update(POINT { x: 110, y: 100 }), MoveStep::Moved(rect(10, 0, 880, 640)));
        // Once moving, small offsets still move.
        assert_eq!(d.update(POINT { x: 101, y: 100 }), MoveStep::Moved(rect(1, 0, 880, 640)));
        let work = rect(0, 0, 1920, 1032);
        assert_eq!(d.update_with(POINT { x: 50, y: 50 }, |r| clamp_to(r, work, 8)), MoveStep::Moved(rect(0, 0, 880, 640)));
    }

    #[test]
    fn state_round_trips_and_only_writes_state_toml() {
        let s = WindowState {
            hub: Some(SavedPos { monitor: r#"\\.\DISPLAY1 "x""#.into(), fx: 0.25, fy: 0.125 }),
            launcher: None,
            settings: Some(SavedPos { monitor: r"\\.\DISPLAY2".into(), fx: -0.5, fy: 1.0 }),
            bar_notice_dismissed: true,
        };
        assert_eq!(WindowState::from_toml(&s.to_toml()), s);
        let kept = WindowState { bar_notice_dismissed: false, ..s.clone() };
        assert!(!kept.to_toml().contains("notices") && WindowState::from_toml(&kept.to_toml()) == kept);
        assert!(!WindowState::from_toml("[notices]\nbar_v51 = false\n").bar_notice_dismissed);
        assert_eq!(WindowState::from_toml("[hub]\nmonitor = 3\nfx = 1\nfy = 1\n[nope]\nfx = 2"), WindowState::default());
        assert!(WindowState::path().is_none_or(|p| p.ends_with(r"AetherShell\state.toml")));
        let dir = std::env::temp_dir().join(format!("aether-window-move-{}", std::process::id()));
        let path = dir.join(STATE_FILE);
        s.save_to(&path).unwrap();
        assert_eq!(WindowState::from_toml(&std::fs::read_to_string(&path).unwrap()), s);
        assert!(s.save_to(&dir.join("config.v3.toml")).is_err(), "never writes config files");
        let _ = std::fs::remove_dir_all(dir);
    }
}
