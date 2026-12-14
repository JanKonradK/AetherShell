//! Keyboard & mouse HUD for recordings: a click-to-drag glass window that never takes focus.
//!
//! This is the only caller of [`aether_obs::poll_input_overlay`]. Polling runs on a 30 Hz timer that
//! exists only while the window is visible; no hooks are installed.

use aether_types::{InputOverlayState, ThemeName, ThemePalette};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, HDC, PAINTSTRUCT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, with_app, App};
use crate::appbar::{self, scale_px};
use crate::d2d::Retained;
use crate::scene::{Align, Canvas, Cmd, Font, Rect};
use crate::worker::WM_APP_REDRAW;

const TIMER_POLL: usize = 1;
/// 30 Hz.
const POLL_MS: u32 = 33;
const ALPHA: u8 = 232;
pub const WIDTH: f32 = 430.0;
pub const HEIGHT: f32 = 186.0;

#[derive(Default)]
pub struct Overlay {
    pub visible: bool,
    /// Retained DIB blitted in `WM_PAINT` (the window uses `LWA_ALPHA`, never ULW).
    surface: Retained,
    /// The state changed since the last render.
    stale: bool,
    /// Theme of the retained frame.
    drawn: Option<ThemeName>,
    state: InputOverlayState,
    prev_pos: Option<(i32, i32)>,
    stamps: Vec<u64>,
    /// Smoothed pointer velocity in `-1..=1` per axis.
    velocity: (f32, f32),
    /// Cursor offset inside the window while dragging, in pixels.
    drag: Option<(i32, i32)>,
    /// Game profile whose automatic overlay the user dismissed.
    dismissed: Option<String>,
    dpi: u32,
}

pub fn create() -> windows::core::Result<HWND> {
    // Omit WS_EX_TOOLWINDOW so OBS Studio Window Capture can select this HUD.
    let ex = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE;
    let hwnd = app::create_window(w!("AetherShellOverlay"), w!("AetherShell Input Overlay"), ex, Some(wndproc))?;
    crate::d2d::apply_dwm_style(hwnd, true);
    app::set_alpha(hwnd, ALPHA);
    Ok(hwnd)
}

// ---- Layout --------------------------------------------------------------------------------

/// Keycaps as `(label reported by the poller, caption, x, y, width)` in 34-DIP key units.
const KEYS: [(&str, &str, f32, f32, f32); 17] = [
    ("Tab", "Tab", 0.0, 0.0, 1.4),
    ("1", "1", 1.5, 0.0, 1.0),
    ("2", "2", 2.6, 0.0, 1.0),
    ("3", "3", 3.7, 0.0, 1.0),
    ("4", "4", 4.8, 0.0, 1.0),
    ("5", "5", 5.9, 0.0, 1.0),
    ("Q", "Q", 1.5, 1.1, 1.0),
    ("W", "W", 2.6, 1.1, 1.0),
    ("E", "E", 3.7, 1.1, 1.0),
    ("R", "R", 4.8, 1.1, 1.0),
    ("Shift", "Shift", 0.0, 2.2, 1.4),
    ("A", "A", 1.5, 2.2, 1.0),
    ("S", "S", 2.6, 2.2, 1.0),
    ("D", "D", 3.7, 2.2, 1.0),
    ("F", "F", 4.8, 2.2, 1.0),
    ("Ctrl", "Ctrl", 0.0, 3.3, 1.4),
    ("Space", "Space", 1.5, 3.3, 4.3),
];
const UNIT: f32 = 34.0;

fn key(c: &mut Canvas<()>, r: Rect, label: &str, on: bool) {
    let (pal, lux) = (c.pal, c.lux);
    if on {
        c.fill(r, 4.0, lux);
        c.stroke(r, 4.0, lux);
    } else {
        c.fill(r, 4.0, pal.pill_bg);
        c.stroke(r, 4.0, pal.border);
    }
    c.text(r, label, Font::UiBold, if on { pal.bar_bg | 0xFF } else { pal.muted }, Align::Center);
}

/// Builds the HUD; `velocity` is the smoothed pointer motion in `-1..=1`.
pub fn build(s: &InputOverlayState, velocity: (f32, f32), theme: ThemeName) -> Canvas<()> {
    let mut c = Canvas::new(theme, None);
    let (pal, lux) = (c.pal, c.lux);
    let panel = Rect::new(0.0, 0.0, WIDTH, HEIGHT);
    c.fill(panel, 4.0, pal.panel_bg | 0xFF);
    c.stroke(panel, 4.0, pal.border);

    let down = |k: &str| s.pressed_keys.iter().any(|p| p == k);
    for (name, caption, x, y, w) in KEYS {
        key(&mut c, Rect::new(16.0 + x * UNIT, 16.0 + y * UNIT, w * UNIT, UNIT), caption, down(name));
    }

    // Mouse: two buttons over a body with the wheel between them and side buttons on the left.
    let (mx, my) = (306.0, 16.0);
    let zone = |x: f32, y: f32, w: f32, h: f32| Rect::new(mx + x, my + y, w, h);
    key(&mut c, zone(0.0, 0.0, 46.0, 54.0), "L", s.lmb);
    key(&mut c, zone(62.0, 0.0, 46.0, 54.0), "R", s.rmb);
    key(&mut c, zone(49.0, 8.0, 10.0, 34.0), "", s.mmb);
    let body = zone(0.0, 58.0, 108.0, 68.0);
    c.fill(body, 4.0, pal.pill_bg);
    c.stroke(body, 4.0, pal.border);
    key(&mut c, zone(-18.0, 60.0, 15.0, 24.0), "", s.x2);
    key(&mut c, zone(-18.0, 88.0, 15.0, 24.0), "", s.x1);
    let (cx, cy) = (body.x + body.w / 2.0, body.y + body.h / 2.0);
    c.push(Cmd::Line { a: (cx - 26.0, cy), b: (cx + 26.0, cy), color: ThemePalette::with_alpha(lux, 0x38), width: 1.0 });
    c.push(Cmd::Line { a: (cx, cy - 26.0), b: (cx, cy + 26.0), color: ThemePalette::with_alpha(lux, 0x38), width: 1.0 });
    let (vx, vy) = (velocity.0.clamp(-1.0, 1.0), velocity.1.clamp(-1.0, 1.0));
    c.dot(cx + vx * 40.0, cy + vy * 26.0, 5.0, pal.accent);

    let aps = Rect::new(mx, HEIGHT - 38.0, 108.0, 22.0);
    let heat = if s.actions_per_sec >= 10 { pal.crit } else if s.actions_per_sec >= 6 { lux } else { pal.ok };
    c.badge(aps, &format!("{} APS", s.actions_per_sec), heat);
    c
}

/// Maps a per-poll pointer delta to `-1..=1`, easing back to rest.
fn ease_velocity(v: (f32, f32), dx: i32, dy: i32) -> (f32, f32) {
    let axis = |old: f32, d: i32| {
        let target = (d as f32 / 60.0).clamp(-1.0, 1.0);
        aether_ui::motion::approach(old, target, POLL_MS as f32 / 1000.0, 18.0)
    };
    (axis(v.0, dx), axis(v.1, dy))
}

// ---- Window --------------------------------------------------------------------------------

impl App {
    /// `WM_PAINT` body: re-renders only after a state change, then blits `rc`. Returns whether a
    /// retry is due (failed render within its budget).
    fn paint_overlay(&mut self, hwnd: HWND, hdc: HDC, rc: RECT) -> bool {
        let o = &mut self.overlay;
        if !o.visible {
            return false;
        }
        let mut retry = false;
        let theme = app::shared().config.lock().theme;
        if o.stale || o.drawn != Some(theme) || !o.surface.has_frame() {
            let c = build(&o.state, o.velocity, theme);
            let mut client = RECT::default();
            // SAFETY: own window; out-pointer to a local.
            let _ = unsafe { GetClientRect(hwnd, &mut client) };
            let size = (client.right - client.left, client.bottom - client.top);
            let tokens = app::tokens();
            match o.surface.render(&self.gfx, size, o.dpi.max(96), &tokens, theme.palette().panel_bg, &c.cmds, None) {
                Ok(_) => (o.stale, o.drawn) = (false, Some(theme)),
                Err(_) => retry = o.surface.should_retry(),
            }
        }
        let _ = o.surface.blit(hdc, rc);
        retry
    }
}

/// `BeginPaint` → render (when stale) → blit `rcPaint` → `EndPaint`.
fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: own window inside its `WM_PAINT`; `EndPaint` always runs.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let retry = with_app(|a| a.paint_overlay(hwnd, hdc, ps.rcPaint));
    // SAFETY: pairs the `BeginPaint` above.
    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
    match retry {
        None => app::post(hwnd, WM_APP_REDRAW),
        Some(true) => app::invalidate(hwnd),
        Some(false) => {}
    }
}

/// Whether the overlay should be visible for the current config and game profile.
fn wanted(enabled: bool, auto: Option<&str>, dismissed: Option<&str>) -> bool {
    enabled || (auto.is_some() && auto != dismissed)
}

/// Active game profile that asks for the overlay.
fn auto_profile() -> Option<String> {
    let active = app::shared().obs.lock().active_game_profile.clone()?;
    let cfg = app::config();
    let wants = cfg.obs.game_profiles.iter().any(|p| p.name == active && p.enable_input_overlay);
    wants.then_some(active)
}

/// Shows or hides the window to match the config and per-game automation.
pub fn sync() {
    let enabled = app::config().obs.overlay_enabled;
    let auto = auto_profile();
    let Some((on, visible)) = with_app(|a| {
        if auto.is_none() {
            a.overlay.dismissed = None;
        }
        (wanted(enabled, auto.as_deref(), a.overlay.dismissed.as_deref()), a.overlay.visible)
    }) else {
        return;
    };
    match (on, visible) {
        (true, false) => show(),
        (false, true) => hide(),
        _ => {}
    }
}

/// User toggle; also silences automation for the rest of the current game.
pub fn toggle() {
    let on = !with_app(|a| a.overlay.visible).unwrap_or(false);
    app::edit_obs(|o| o.overlay_enabled = on);
    let auto = auto_profile();
    with_app(|a| a.overlay.dismissed = if on { None } else { auto });
    sync();
    app::invalidate_bars();
    crate::gaming_flyout::refresh();
}

/// Keeps at least part of the window reachable after monitor changes.
fn clamp_origin(x: i32, y: i32, w: i32, h: i32, monitors: &[RECT]) -> (i32, i32) {
    let inside = |r: &RECT| x + w > r.left + 40 && x < r.right - 40 && y >= r.top && y < r.bottom - 40;
    if monitors.is_empty() || monitors.iter().any(inside) {
        return (x, y);
    }
    let r = monitors[0];
    (x.clamp(r.left, (r.right - w).max(r.left)), y.clamp(r.top, (r.bottom - h).max(r.top)))
}

fn show() {
    let hwnd = app::windows().overlay;
    let cfg = app::config();
    let monitors: Vec<RECT> = appbar::enumerate().iter().map(|m| m.rect).collect();
    // SAFETY: own window, nothing borrowed. Moving first makes the DPI query see the target monitor.
    unsafe {
        let guess = (scale_px(WIDTH, 96), scale_px(HEIGHT, 96));
        let (x, y) = clamp_origin(cfg.obs.overlay_x, cfg.obs.overlay_y, guess.0, guess.1, &monitors);
        app::move_window(hwnd, x, y);
        let dpi = GetDpiForWindow(hwnd).max(96);
        with_app(|a| {
            a.overlay.dpi = dpi;
            a.overlay.visible = true;
            a.overlay.state = InputOverlayState::default();
            a.overlay.prev_pos = None;
            a.overlay.stamps.clear();
            a.overlay.velocity = (0.0, 0.0);
            a.overlay.stale = true;
        });
        let (w, h) = (scale_px(WIDTH, dpi), scale_px(HEIGHT, dpi));
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
    // Pausable: no polling while the session is locked or the display is off.
    crate::frame::arm_timer(hwnd, TIMER_POLL, POLL_MS, None);
    app::invalidate(hwnd);
}

fn hide() {
    let hwnd = app::windows().overlay;
    app::stop_timer(hwnd, TIMER_POLL);
    with_app(|a| {
        a.overlay.visible = false;
        a.overlay.drag = None;
        a.overlay.surface.release();
    });
    // SAFETY: own window, nothing borrowed.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

fn poll(hwnd: HWND) {
    let changed = with_app(|a| {
        let o = &mut a.overlay;
        if !o.visible {
            return false;
        }
        let state = aether_obs::poll_input_overlay(&mut o.prev_pos, &mut o.stamps);
        let velocity = ease_velocity(o.velocity, state.mouse_dx, state.mouse_dy);
        let changed = state != o.state || velocity != o.velocity;
        (o.state, o.velocity) = (state, velocity);
        o.stale |= changed;
        changed
    });
    if changed == Some(true) {
        app::invalidate(hwnd);
    }
}

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: out-pointer to a local.
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

fn drag_move(hwnd: HWND) {
    if let Some((dx, dy)) = with_app(|a| a.overlay.drag).flatten() {
        let (x, y) = cursor();
        app::move_window(hwnd, x - dx, y - dy);
    }
}

/// Persists the final position.
fn drag_end(hwnd: HWND) {
    if with_app(|a| a.overlay.drag.take()).flatten().is_none() {
        return;
    }
    let mut r = RECT::default();
    // SAFETY: own window, nothing borrowed.
    unsafe {
        let _ = ReleaseCapture();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            app::edit_obs(|o| (o.overlay_x, o.overlay_y) = (r.left, r.top));
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure; all handles are our own.
    unsafe {
        match msg {
            WM_PAINT => {
                paint(hwnd);
                return LRESULT(0);
            }
            WM_APP_REDRAW => app::invalidate(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_TIMER if wp.0 == TIMER_POLL => {
                poll(hwnd);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let mut r = RECT::default();
                if GetWindowRect(hwnd, &mut r).is_ok() {
                    let (x, y) = cursor();
                    with_app(|a| a.overlay.drag = Some((x - r.left, y - r.top)));
                    SetCapture(hwnd);
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                drag_move(hwnd);
                return LRESULT(0);
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                drag_end(hwnd);
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xFFFF) as u32;
                with_app(|a| {
                    a.overlay.dpi = dpi;
                    a.overlay.stale = true;
                });
                let (w, h) = (scale_px(WIDTH, dpi), scale_px(HEIGHT, dpi));
                let _ = SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
                app::invalidate(hwnd);
                return LRESULT(0);
            }
            WM_CLOSE => return LRESULT(0),
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(c: &Canvas<()>) -> Vec<(String, u32)> {
        c.cmds
            .iter()
            .filter_map(|c| match c {
                Cmd::Text { text, color, .. } if !text.is_empty() => Some((text.to_string(), *color)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn every_key_is_drawn_inside_the_panel_without_overlap() {
        let keys: Vec<Rect> = KEYS
            .iter()
            .map(|(_, _, x, y, w)| Rect::new(16.0 + x * UNIT, 16.0 + y * UNIT, w * UNIT, UNIT))
            .collect();
        for (i, a) in keys.iter().enumerate() {
            assert!(a.right() <= 280.0 && a.bottom() <= HEIGHT, "{a:?}");
            assert!(keys[i + 1..].iter().all(|b| a.intersect(b).is_none_or(|r| r.w < 0.1 || r.h < 0.1)));
        }
        let c = build(&InputOverlayState::default(), (0.0, 0.0), ThemeName::Tourbillon);
        let l = labels(&c);
        for want in ["W", "A", "S", "D", "Q", "E", "R", "F", "1", "5", "Tab", "Shift", "Ctrl", "Space", "L", "R", "0 APS"] {
            assert!(l.iter().any(|(t, _)| t == want), "{want}");
        }
    }

    #[test]
    fn pressed_keys_light_up() {
        let s = InputOverlayState { pressed_keys: vec!["W".into()], lmb: true, actions_per_sec: 12, ..Default::default() };
        let l = labels(&build(&s, (9.0, -9.0), ThemeName::Tourbillon));
        let color = |t: &str| l.iter().find(|(x, _)| x == t).unwrap().1;
        assert_ne!(color("W"), color("A"));
        assert_eq!(color("W"), color("L"));
        assert_eq!(color("12 APS"), ThemeName::Tourbillon.palette().crit);
    }

    #[test]
    fn visibility_rules() {
        assert!(!wanted(false, None, None));
        assert!(wanted(true, None, None));
        assert!(wanted(false, Some("g"), None));
        assert!(!wanted(false, Some("g"), Some("g")), "dismissed for this game");
        assert!(wanted(false, Some("other"), Some("g")));
    }

    #[test]
    fn off_screen_positions_are_recovered() {
        let m = [RECT { left: 0, top: 0, right: 1920, bottom: 1080 }];
        assert_eq!(clamp_origin(40, 40, 430, 186, &m), (40, 40));
        assert_eq!(clamp_origin(5000, 5000, 430, 186, &m), (1490, 894));
        assert_eq!(clamp_origin(-9000, 10, 430, 186, &m), (0, 10));
        assert_eq!(clamp_origin(7, 7, 430, 186, &[]), (7, 7));
    }

    #[test]
    fn velocity_is_bounded_and_returns_to_rest() {
        let mut v = (0.0, 0.0);
        for _ in 0..50 {
            v = ease_velocity(v, 5000, -5000);
        }
        assert_eq!(v, (1.0, -1.0));
        for _ in 0..50 {
            v = ease_velocity(v, 0, 0);
        }
        assert_eq!(v, (0.0, 0.0), "a resting pointer stops repainting");
    }
}
