//! Floating Keep/Revert banner shown while a [`crate::confirm`] session is pending.
//!
//! - `WS_POPUP` with `WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`: never steals focus,
//!   stays above the App Menu and Settings, and is re-raised on every `EVENT_SYSTEM_FOREGROUND`.
//! - Top-centre of the monitor under the cursor, 12 DIP below the bar (the work-area top).
//! - Painted through `aether_ui::present::RetainedSurface` + `DirtyTracker`: `BeginPaint` →
//!   render(`rcPaint`) → `BitBlt` → `EndPaint`; never `UpdateLayeredWindow`. The 1 s tick
//!   (`WM_APP_CONFIRM`) invalidates only the countdown text and the bar fill.
//! - The countdown is a linear rounded bar (radius `<= 0.4 * h`), never a ring. Palette tokens
//!   only; one primary button ("Keep Full Shell"), "Revert" secondary (apple-craft).

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use aether_types::{DesignTokens, ThemePalette};
use aether_ui::dirty::{Dirty, DirtyTracker};
use aether_ui::present::RetainedSurface;
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, LoadCursorW, RegisterClassExW, SetWindowPos, ShowWindow, CS_DROPSHADOW,
    EVENT_SYSTEM_FOREGROUND, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE,
    WINEVENT_OUTOFCONTEXT, WM_GETOBJECT, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// `WM_MOUSELEAVE` (not exported by the `WindowsAndMessaging` bindings).
const WM_MOUSELEAVE: u32 = 0x02A3;

use crate::confirm::{self, Kind};
use crate::msg::WM_APP_CONFIRM;

/// Banner size in DIPs.
pub const W: f32 = 460.0;
pub const H: f32 = 84.0;
/// Gap below the bar.
pub const GAP_DIP: f32 = 12.0;
const PAD: f32 = 16.0;
const BTN_H: f32 = 32.0;
const KEEP_W: f32 = 136.0;
const REVERT_W: f32 = 84.0;
const BAR_H: f32 = 4.0;

/// Clickable parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hit {
    Keep,
    Revert,
}

/// Dirty-tracked items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Item {
    Question,
    Countdown,
    Bar,
    Keep,
    Revert,
}

/// Everything the banner shows this frame (pure input of [`build`]).
#[derive(Debug, Clone, PartialEq)]
pub struct BannerView {
    pub question: &'static str,
    pub keep_label: &'static str,
    pub secs_left: u64,
    /// Remaining share of the window `0..=1` (bar fill).
    pub fraction: f32,
    pub hover: Option<Hit>,
}

impl BannerView {
    pub fn of(kind: Kind, secs_left: u64, fraction: f32, hover: Option<Hit>) -> Self {
        let (question, keep_label) = confirm::banner_copy(kind);
        Self { question, keep_label, secs_left, fraction: fraction.clamp(0.0, 1.0), hover }
    }
}

pub fn keep_rect() -> Rect {
    Rect::new(W - PAD - KEEP_W, PAD, KEEP_W, BTN_H)
}

pub fn revert_rect() -> Rect {
    let k = keep_rect();
    Rect::new(k.x - 8.0 - REVERT_W, PAD, REVERT_W, BTN_H)
}

fn question_rect() -> Rect {
    Rect::new(PAD, 12.0, revert_rect().x - PAD - 8.0, 24.0)
}

fn countdown_rect() -> Rect {
    Rect::new(PAD, 38.0, revert_rect().x - PAD - 8.0, 20.0)
}

/// The countdown track (full width, bottom).
pub fn bar_track() -> Rect {
    Rect::new(PAD, H - PAD + 2.0 - BAR_H, W - 2.0 * PAD, BAR_H)
}

/// Bar fill for `fraction` left (shrinks from the right).
pub fn bar_fill(fraction: f32) -> Rect {
    let t = bar_track();
    Rect::new(t.x, t.y, (t.w * fraction.clamp(0.0, 1.0)).round(), t.h)
}

fn bar_radius(r: Rect) -> f32 {
    (r.h * 0.5).min(0.4 * r.w.min(r.h))
}

/// Root corner radius: `min(1.5 * corner_radius, 22)` clamped to `0.4 * min(w, h)`.
fn root_radius(t: &DesignTokens) -> f32 {
    (1.5 * t.corner_radius).min(22.0).min(0.4 * W.min(H))
}

/// Builds the banner display list (DIPs, `W × H`).
pub fn build(tokens: &DesignTokens, v: &BannerView) -> Canvas<Hit> {
    let mut c: Canvas<Hit> = Canvas::new(tokens.clone(), None);
    let pal = c.pal;
    let root = Rect::new(0.0, 0.0, W, H);
    // Level 2 popover: surface_hi + 1 px border (the class drop shadow separates it).
    c.fill(root, root_radius(tokens), tokens.surface_hi);
    c.stroke(root.inset(0.5, 0.5), root_radius(tokens), ThemePalette::with_alpha(pal.border, 0xC0), 1.0);
    c.text(question_rect(), v.question, FontRole::BodyBold, pal.text, Align::Left);
    c.text(countdown_rect(), confirm::countdown_text(v.secs_left), FontRole::Small, pal.muted, Align::Left);
    let control_r = 8.0f32;
    // Secondary: Revert.
    let rv = revert_rect();
    let rv_fill = if v.hover == Some(Hit::Revert) { pal.pill_hover } else { pal.pill_bg };
    c.fill(rv, control_r.min(0.4 * rv.h), rv_fill);
    c.text(rv, "Revert", FontRole::Body, pal.text, Align::Center);
    c.hit(rv, Hit::Revert);
    // Primary: Keep (the one accent use of this surface).
    let kp = keep_rect();
    let kp_fill = if v.hover == Some(Hit::Keep) { ThemePalette::with_alpha(pal.accent, 0xE0) } else { pal.accent };
    c.fill(kp, control_r.min(0.4 * kp.h), kp_fill);
    c.text(kp, v.keep_label, FontRole::BodyBold, pal.panel_bg, Align::Center);
    c.hit(kp, Hit::Keep);
    // Linear countdown: track + fill, rounded (never a ring).
    let track = bar_track();
    c.fill(track, bar_radius(track), ThemePalette::with_alpha(pal.text, 0x1C));
    let fill = bar_fill(v.fraction);
    if fill.w >= 1.0 {
        c.fill(fill, bar_radius(fill), ThemePalette::with_alpha(pal.text, 0x70));
    }
    c
}

fn sig(v: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// Reports every item to `t` (one frame) and returns what to redraw.
fn track(t: &mut DirtyTracker<Item>, v: &BannerView, scale: f32) -> Dirty {
    t.set_surface(W, H);
    t.begin();
    t.item(Item::Question, sig(v.question), question_rect());
    t.item(Item::Countdown, sig(v.secs_left), countdown_rect());
    t.item(Item::Bar, sig((bar_fill(v.fraction).w * 4.0) as i32), bar_track());
    t.item(Item::Keep, sig((v.keep_label, v.hover == Some(Hit::Keep))), keep_rect());
    t.item(Item::Revert, sig(v.hover == Some(Hit::Revert)), revert_rect());
    t.finish(scale)
}

// ---- Window ----------------------------------------------------------------------------------

#[derive(Default)]
struct Banner {
    hwnd: HWND,
    surface: RetainedSurface,
    tracker: DirtyTracker<Item>,
    dpi: u32,
    size_px: (i32, i32),
    hover: Option<Hit>,
    tracking: bool,
    fg_hook: Option<HWINEVENTHOOK>,
    visible: bool,
}

thread_local! {
    static BANNER: RefCell<Banner> = RefCell::new(Banner::default());
}

fn with_banner<R>(f: impl FnOnce(&mut Banner) -> R) -> Option<R> {
    BANNER.with(|b| b.try_borrow_mut().ok().map(|mut b| f(&mut b)))
}

fn view_now(hover: Option<Hit>) -> Option<BannerView> {
    let s = confirm::session()?;
    let now = Instant::now();
    Some(BannerView::of(s.kind, s.secs_left(now), s.fraction_left(now), hover))
}

fn ensure_window() -> HWND {
    if let Some(h) = with_banner(|b| b.hwnd).filter(|h| !h.is_invalid()) {
        return h;
    }
    // SAFETY: registers the class once and creates the hidden no-activate popup on the UI thread.
    let hwnd = unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return HWND::default() };
        let class = w!("AetherShellConfirm");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!("Snow Keep or Revert"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default()
    };
    if !hwnd.is_invalid() {
        crate::d2d::apply_dwm_style(hwnd, true);
        with_banner(|b| b.hwnd = hwnd);
    }
    hwnd
}

/// Shows (placed on the cursor's monitor) or refreshes the banner for the pending session.
pub fn sync() {
    if !confirm::is_pending() {
        hide();
        return;
    }
    let hwnd = ensure_window();
    if hwnd.is_invalid() {
        return;
    }
    let Some(mon) = crate::appbar::under_cursor() else { return };
    let dpi = mon.dpi.max(96);
    let (w, h) = (crate::appbar::scale_px(W, dpi), crate::appbar::scale_px(H, dpi));
    let x = (mon.work.left + mon.work.right) / 2 - w / 2;
    let y = mon.work.top + crate::appbar::scale_px(GAP_DIP, dpi);
    let opened = with_banner(|b| {
        let opened = !b.visible;
        if b.dpi != dpi || b.size_px != (w, h) {
            b.surface.reset();
            b.tracker.invalidate();
        }
        b.dpi = dpi;
        b.size_px = (w, h);
        b.visible = true;
        b.tracker.invalidate();
        if b.fg_hook.is_none() {
            // SAFETY: out-of-context foreground watch delivered to this (UI) thread while pending.
            let h = unsafe {
                SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT)
            };
            b.fg_hook = (!h.is_invalid()).then_some(h);
        }
        opened
    });
    if let Some(v) = view_now(None).filter(|_| opened == Some(true)) {
        // It never takes the focus, so a screen reader has to be told.
        aether_ui::uia::announce(hwnd, &format!("{} {}. {} or Revert.", v.question, confirm::countdown_text(v.secs_left), v.keep_label));
    }
    // SAFETY: own topmost no-activate popup.
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 1 s tick: posts `WM_APP_CONFIRM` so only the countdown's dirty rect repaints.
pub fn tick() {
    if let Some(h) = with_banner(|b| b.visible.then_some(b.hwnd)).flatten() {
        crate::app::post(h, WM_APP_CONFIRM);
    }
}

/// Hides the banner (Keep, Revert or timeout).
pub fn hide() {
    let Some((hwnd, hook)) = with_banner(|b| {
        b.visible = false;
        b.hover = None;
        (b.hwnd, b.fg_hook.take())
    }) else {
        return;
    };
    // SAFETY: own window; hook installed by this thread.
    unsafe {
        if let Some(h) = hook {
            let _ = UnhookWinEvent(h);
        }
        if !hwnd.is_invalid() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Destroys the banner window and drops its Direct2D surface before OLE / COM teardown.
pub fn teardown() {
    let taken = with_banner(|b| std::mem::take(b));
    let Some(b) = taken else { return };
    // SAFETY: own window and WinEvent hook created on this thread.
    unsafe {
        if let Some(h) = b.fg_hook {
            let _ = UnhookWinEvent(h);
        }
        if !b.hwnd.is_invalid() {
            let _ = DestroyWindow(b.hwnd);
        }
    }
    drop(b);
}

/// Whether the banner is on screen.
#[cfg(test)]
pub fn is_visible() -> bool {
    with_banner(|b| b.visible).unwrap_or(false)
}

/// Another window came to the front: put the banner back on top (no activation).
extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let Some(hwnd) = with_banner(|b| b.visible.then_some(b.hwnd)).flatten() else { return };
    // SAFETY: z-order only, own window.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                | SWP_NOACTIVATE
                | SWP_SHOWWINDOW,
        );
    }
}

/// Invalidates only what changed since the last frame.
fn refresh(hwnd: HWND) {
    let dirty = with_banner(|b| {
        let v = view_now(b.hover)?;
        Some(track(&mut b.tracker, &v, b.dpi.max(96) as f32 / 96.0))
    })
    .flatten();
    // SAFETY: own window.
    unsafe {
        match dirty {
            Some(Dirty::Rect(r)) => {
                let rc = RECT { left: r.l, top: r.t, right: r.r, bottom: r.b };
                let _ = InvalidateRect(Some(hwnd), Some(&rc), false);
            }
            Some(Dirty::Full) => {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            _ => {}
        }
    }
}

fn paint(hwnd: HWND) {
    let tokens = crate::app::tokens();
    let painted = crate::app::with_app(|a| {
        with_banner(|b| {
            let Some(v) = view_now(b.hover) else { return false };
            let canvas = build(&tokens, &v);
            aether_ui::uia::publish(hwnd, || {
                aether_ui::uia::canvas_tree("Keep or revert", &canvas, ((0, 0), b.dpi.max(96) as f32 / 96.0), |_| Some(Default::default()))
            });
            let _ = b.surface.paint(a.gfx.ui(), hwnd, b.size_px, b.dpi.max(96), &tokens, tokens.surface_hi, &canvas.cmds);
            true
        })
        .unwrap_or(false)
    })
    .unwrap_or(false);
    if !painted {
        // SAFETY: nothing to draw right now (state borrowed / no session): stop WM_PAINT repeating.
        unsafe {
            let _ = ValidateRect(Some(hwnd), None);
        }
    }
}

fn hit_at(lp: LPARAM) -> Option<Hit> {
    let dpi = with_banner(|b| b.dpi).unwrap_or(96).max(96) as f32 / 96.0;
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as f32 / dpi, ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / dpi);
    if keep_rect().contains((x, y)) {
        Some(Hit::Keep)
    } else if revert_rect().contains((x, y)) {
        Some(Hit::Revert)
    } else {
        None
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_GETOBJECT => aether_ui::uia::get_object(hwnd, wp, lp, || crate::app::invalidate(hwnd))
            // SAFETY: default handling with the original parameters.
            .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) }),
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_APP_CONFIRM => {
            refresh(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let hit = hit_at(lp);
            let changed = with_banner(|b| {
                if !b.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                    b.tracking = true;
                }
                std::mem::replace(&mut b.hover, hit) != hit
            });
            if changed == Some(true) {
                refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = with_banner(|b| {
                b.tracking = false;
                b.hover.take().is_some()
            });
            if changed == Some(true) {
                refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            match hit_at(lp) {
                Some(Hit::Keep) => {
                    if confirm::keep() {
                        crate::app::set_bar_toast("Kept".into(), true);
                    }
                }
                Some(Hit::Revert) => {
                    if confirm::revert() {
                        crate::app::set_bar_toast("Reverted \u{2014} your previous desktop is back".into(), true);
                    }
                }
                None => {}
            }
            crate::settings_window::refresh_config();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{Config, PresetId};
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn radius_ok(cmds: &[Cmd]) {
        for c in cmds {
            if let Cmd::FillRect { rect, radius, .. } | Cmd::StrokeRect { rect, radius, .. } = c {
                assert!(*radius <= 0.4 * rect.w.min(rect.h) + 1e-3, "{c:?}");
            }
        }
    }

    #[test]
    fn banner_has_two_buttons_a_linear_bar_and_clamped_radii() {
        let v = BannerView::of(Kind::Preset(PresetId::FullShell), 27, 0.9, None);
        let c = build(&tokens(), &v);
        radius_ok(&c.cmds);
        let texts: Vec<&str> = c.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(&**text) } else { None }).collect();
        assert!(texts.contains(&"Full Shell is on. Keep it?") && texts.contains(&"Reverting in 27 s"));
        assert!(texts.contains(&"Keep Full Shell") && texts.contains(&"Revert"));
        assert!(!texts.iter().any(|t| t.contains("10 s")));
        assert_eq!(c.hits.len(), 2);
        // Linear bar: a flat strip, fill inside the track.
        let (t, f) = (bar_track(), bar_fill(0.5));
        assert!(t.h <= 4.0 && t.w > 10.0 * t.h);
        assert!(f.x == t.x && f.w <= t.w && (f.w - t.w * 0.5).abs() <= 1.0);
        assert!(bar_radius(t) <= 0.4 * t.h + 1e-6);
        // Inside the surface, buttons apart.
        assert!(revert_rect().right() < keep_rect().x && keep_rect().right() <= W && bar_track().bottom() <= H);
        assert!(question_rect().right() < revert_rect().x);
    }

    #[test]
    fn countdown_tick_dirties_only_text_and_bar() {
        let mut t: DirtyTracker<Item> = DirtyTracker::new();
        let k = Kind::Preset(PresetId::FullShell);
        assert_eq!(track(&mut t, &BannerView::of(k, 30, 1.0, None), 1.5), Dirty::Full, "first frame");
        let d = track(&mut t, &BannerView::of(k, 29, 29.0 / 30.0, None), 1.5);
        let Dirty::Rect(r) = d else { panic!("{d:?}") };
        let full = (W * 1.5) as i64 * (H * 1.5) as i64;
        assert!(r.area() * 2 < full, "tick is a dirty rect: {r:?}");
        // Nothing changes inside the same second.
        assert_eq!(track(&mut t, &BannerView::of(k, 29, 29.0 / 30.0, None), 1.5), Dirty::None);
        // Hover dirties the button only.
        let d = track(&mut t, &BannerView::of(k, 29, 29.0 / 30.0, Some(Hit::Keep)), 1.5);
        assert!(matches!(d, Dirty::Rect(_)), "{d:?}");
    }

    #[test]
    fn hidden_by_default() {
        assert!(!is_visible());
        hide();
        tick();
        assert!(!is_visible());
    }
}
