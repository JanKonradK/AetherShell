//! Shared borderless window chrome for AetherShell app windows (Files, Photos, Video).
//!
//! - `WM_NCCALCSIZE` removes the caption but keeps the native resize borders (left / right /
//!   bottom stay non-client; the top border is resolved by [`hit_test`]).
//! - `WM_NCHITTEST` returns `HTCAPTION` over the drag band, the resize edges, and
//!   `HTMINBUTTON` / `HTMAXBUTTON` / `HTCLOSE` over our caption buttons. `HTMAXBUTTON` is what
//!   keeps the Windows 11 Snap Layouts flyout working on a custom title bar.
//! - `DWMWA_WINDOW_CORNER_PREFERENCE = Round` plus a 1 px `DwmExtendFrameIntoClientArea` give the
//!   native rounded corners and shadow. Buttons are rectangular hover fills with Segoe Fluent
//!   glyphs (`E921` / `E922` / `E923` / `E8BB`): zero circles.

use std::sync::OnceLock;

use aether_types::WmCorners;
use windows::core::{s, w};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClientRect, IsZoomed, PostMessageW, SetWindowPos, ShowWindow, HTCAPTION, HTCLIENT, HTCLOSE,
    HTMAXBUTTON, HTMINBUTTON, HTTOP, HTTOPLEFT, HTTOPRIGHT, NCCALCSIZE_PARAMS, SC_CLOSE, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CYSIZEFRAME, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WM_NCCALCSIZE,
    WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE,
    WM_SYSCOMMAND,
};

use crate::present::RectPx;
use crate::scene::{Align, Canvas, FontRole, Rect};

/// Segoe Fluent glyphs of the caption buttons.
pub const GLYPH_MINIMIZE: &str = "\u{E921}";
pub const GLYPH_MAXIMIZE: &str = "\u{E922}";
pub const GLYPH_RESTORE: &str = "\u{E923}";
pub const GLYPH_CLOSE: &str = "\u{E8BB}";

/// Caption band height in DIPs (Windows 11 standard caption).
pub const CAPTION_DIP: f32 = 32.0;
/// Caption button width in DIPs (Windows 11 standard).
pub const BUTTON_DIP: f32 = 46.0;

/// One of the three caption buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptionButton {
    Minimize,
    Maximize,
    Close,
}

impl CaptionButton {
    pub const ALL: [CaptionButton; 3] = [Self::Minimize, Self::Maximize, Self::Close];

    /// `WM_NCHITTEST` code of the button.
    pub const fn ht(self) -> u32 {
        match self {
            Self::Minimize => HTMINBUTTON,
            Self::Maximize => HTMAXBUTTON,
            Self::Close => HTCLOSE,
        }
    }

    pub fn from_ht(ht: u32) -> Option<Self> {
        match ht {
            HTMINBUTTON => Some(Self::Minimize),
            HTMAXBUTTON => Some(Self::Maximize),
            HTCLOSE => Some(Self::Close),
            _ => None,
        }
    }

    pub const fn glyph(self, maximized: bool) -> &'static str {
        match self {
            Self::Minimize => GLYPH_MINIMIZE,
            Self::Maximize if maximized => GLYPH_RESTORE,
            Self::Maximize => GLYPH_MAXIMIZE,
            Self::Close => GLYPH_CLOSE,
        }
    }
}

/// Caption geometry and interactive state of one window. Owned by the window's state and passed
/// to [`handle`] / [`draw_caption`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChromeState {
    /// Caption height in DIPs (`0` = [`CAPTION_DIP`]).
    pub caption_dip: f32,
    /// Interactive rects inside the caption band (tabs, search box, back button) in DIPs; they
    /// hit-test as client so the window gets normal mouse input there.
    pub interactive: Vec<Rect>,
    pub hover: Option<CaptionButton>,
    pub pressed: Option<CaptionButton>,
    pub maximized: bool,
}

impl ChromeState {
    pub fn caption(&self) -> f32 {
        if self.caption_dip > 0.0 {
            self.caption_dip
        } else {
            CAPTION_DIP
        }
    }
}

/// Rects of the minimize / maximize / close buttons for a window `width_dip` wide.
pub fn button_rects(width_dip: f32, caption_dip: f32) -> [Rect; 3] {
    let w = BUTTON_DIP.min(width_dip / 3.0).max(0.0);
    [2.0, 1.0, 0.0].map(|k| Rect::new(width_dip - w * (k + 1.0), 0.0, w, caption_dip))
}

/// Pure `WM_NCHITTEST` decision for a point in client pixels (top-left origin).
///
/// `border_px` is the resize border thickness; while maximized there are no resize edges.
pub fn hit_test(pt: (i32, i32), size_px: (i32, i32), dpi: u32, border_px: i32, state: &ChromeState) -> u32 {
    let (x, y) = pt;
    let (w, h) = size_px;
    if x < 0 || y < 0 || x >= w || y >= h {
        return HTCLIENT;
    }
    let s = dpi.max(96) as f32 / 96.0;
    let dip = ((x as f32 + 0.5) / s, (y as f32 + 0.5) / s);
    let caption = state.caption();
    for (r, b) in button_rects(w as f32 / s, caption).iter().zip(CaptionButton::ALL) {
        // The topmost edge pixel row of the close button still resizes (Win11 behaviour) unless
        // maximized; the buttons own the rest of the band.
        if r.contains(dip) && (state.maximized || y >= border_px.min(2)) {
            return b.ht();
        }
    }
    if !state.maximized {
        // Left / right / bottom borders stay non-client (DefWindowProc resolves them); only the
        // top border lives inside the client area.
        let b = border_px.max(1);
        if y < b {
            return if x < b {
                HTTOPLEFT
            } else if x >= w - b {
                HTTOPRIGHT
            } else {
                HTTOP
            };
        }
    }
    if dip.1 < caption && !state.interactive.iter().any(|r| r.contains(dip)) {
        return HTCAPTION;
    }
    HTCLIENT
}

#[repr(C)]
struct Margins {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}

type ExtendFrameFn = unsafe extern "system" fn(HWND, *const Margins) -> i32;

/// `DwmExtendFrameIntoClientArea`, resolved from the already-imported `dwmapi.dll` (the typed
/// binding needs a crate feature this crate does not enable).
fn extend_frame_fn() -> Option<ExtendFrameFn> {
    static F: OnceLock<Option<usize>> = OnceLock::new();
    let addr = *F.get_or_init(|| {
        // SAFETY: module lookup / system32-only load of a system DLL, then a named export.
        unsafe {
            let module = GetModuleHandleW(w!("dwmapi.dll"))
                .or_else(|_| LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32))
                .ok()?;
            GetProcAddress(module, s!("DwmExtendFrameIntoClientArea")).map(|p| p as usize)
        }
    });
    // SAFETY: the export has exactly this signature (HWND, const MARGINS*) -> HRESULT.
    addr.map(|a| unsafe { std::mem::transmute::<usize, ExtendFrameFn>(a) })
}

/// Turns `hwnd` into a borderless chrome window: rounded DWM corners, 1 px extended frame (native
/// shadow) and a frame recalculation so [`handle`] owns `WM_NCCALCSIZE`. Call once after creation.
pub fn install(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    crate::dwm::set_corners(hwnd, WmCorners::Round);
    let margins = Margins { left: 0, right: 0, top: 1, bottom: 0 };
    // SAFETY: `margins` outlives the call; `hwnd` is our own live window.
    let extended = extend_frame_fn().is_some_and(|f| unsafe { f(hwnd, &margins) } >= 0);
    // SAFETY: frame-change notification on our own window.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    extended
}

/// Resize border thickness of `hwnd` in physical pixels (size frame + padded border).
pub fn resize_border_px(hwnd: HWND) -> (i32, i32) {
    // SAFETY: metric queries.
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        (GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + pad, GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + pad)
    }
}

/// What [`handle`] wants the window to do after a caption-button interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeEvent {
    /// Hover or press state changed: repaint the caption band.
    Repaint,
    Minimize,
    ToggleMaximize,
    Close,
}

/// Chrome part of a window procedure. Returns the result for messages it fully handles; the
/// event tells the caller to repaint or what button fired (the action is already performed).
pub fn handle(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    state: &mut ChromeState,
) -> Option<(LRESULT, Option<ChromeEvent>)> {
    match msg {
        WM_NCCALCSIZE if wp.0 != 0 => {
            // SAFETY: with wParam TRUE, lParam points at NCCALCSIZE_PARAMS for this call.
            unsafe {
                let p = lp.0 as *mut NCCALCSIZE_PARAMS;
                let top = (*p).rgrc[0].top;
                let r = DefWindowProcW(hwnd, msg, wp, lp);
                if r.0 != 0 {
                    return Some((r, None));
                }
                // Keep the native left / right / bottom borders; drop the caption. A maximized
                // window hangs its frame off-screen, so pull the top in by the border.
                let maximized = IsZoomed(hwnd).as_bool();
                state.maximized = maximized;
                (*p).rgrc[0].top = if maximized { top + resize_border_px(hwnd).1 } else { top };
            }
            Some((LRESULT(0), None))
        }
        WM_NCHITTEST => {
            let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
            let mut rc = RECT::default();
            // SAFETY: coordinate conversion and client-rect query on our own window.
            let (dpi, maximized) = unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
                let _ = GetClientRect(hwnd, &mut rc);
                (GetDpiForWindow(hwnd), IsZoomed(hwnd).as_bool())
            };
            state.maximized = maximized;
            let border = resize_border_px(hwnd).1;
            let ht = hit_test((pt.x, pt.y), (rc.right - rc.left, rc.bottom - rc.top), dpi, border, state);
            if ht == HTCLIENT {
                return None;
            }
            Some((LRESULT(ht as isize), None))
        }
        WM_NCMOUSEMOVE => {
            let hover = CaptionButton::from_ht(wp.0 as u32);
            if hover != state.hover {
                state.hover = hover;
                if hover.is_none() {
                    state.pressed = None;
                }
                // Let DefWindowProc keep tracking (Snap Layouts on HTMAXBUTTON) but repaint ours.
                return Some((unsafe_def(hwnd, msg, wp, lp), Some(ChromeEvent::Repaint)));
            }
            None
        }
        WM_NCMOUSELEAVE => {
            let changed = state.hover.take().is_some() | state.pressed.take().is_some();
            changed.then(|| (unsafe_def(hwnd, msg, wp, lp), Some(ChromeEvent::Repaint)))
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
            // Swallow presses on our buttons so DefWindowProc never draws classic ones.
            let b = CaptionButton::from_ht(wp.0 as u32)?;
            state.pressed = Some(b);
            Some((LRESULT(0), Some(ChromeEvent::Repaint)))
        }
        WM_NCLBUTTONUP => {
            let b = CaptionButton::from_ht(wp.0 as u32)?;
            let fire = state.pressed.take() == Some(b);
            if !fire {
                return Some((LRESULT(0), Some(ChromeEvent::Repaint)));
            }
            Some((LRESULT(0), Some(perform(hwnd, b))))
        }
        _ => None,
    }
}

fn unsafe_def(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: default processing of a message addressed to our own window.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Runs a caption button's action on `hwnd`.
pub fn perform(hwnd: HWND, b: CaptionButton) -> ChromeEvent {
    // SAFETY: show / close requests on our own window.
    unsafe {
        match b {
            CaptionButton::Minimize => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                ChromeEvent::Minimize
            }
            CaptionButton::Maximize => {
                let _ = ShowWindow(hwnd, if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                ChromeEvent::ToggleMaximize
            }
            CaptionButton::Close => {
                let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
                ChromeEvent::Close
            }
        }
    }
}

/// Physical-pixel dirty rect of the caption buttons (hover / press changes).
pub fn buttons_dirty(width_dip: f32, caption_dip: f32, dpi: u32) -> RectPx {
    let [a, _, c] = button_rects(width_dip, caption_dip);
    RectPx::from_dip(Rect::new(a.x, 0.0, c.right() - a.x, caption_dip), dpi)
}

/// Draws the three caption buttons at the right of a `width_dip` wide window: rectangular hover
/// fills (`pill_hover`, `crit` for close) and Fluent glyphs. Square corners, so zero circles.
pub fn draw_caption<A>(c: &mut Canvas<A>, width_dip: f32, state: &ChromeState, active: bool) {
    let pal = c.pal;
    let ink = if active { pal.text } else { pal.muted };
    for (r, b) in button_rects(width_dip, state.caption()).into_iter().zip(CaptionButton::ALL) {
        let hot = state.hover == Some(b);
        let down = hot && state.pressed == Some(b);
        let (fill, glyph_ink) = match (b, hot) {
            (CaptionButton::Close, true) => (Some(if down { crate::scene::mix(pal.crit, pal.panel_bg, 0.2) } else { pal.crit }), 0xFFFF_FFFF),
            (_, true) => (Some(if down { pal.pill_bg } else { pal.pill_hover }), pal.text),
            _ => (None, ink),
        };
        if let Some(f) = fill {
            c.fill(r, 0.0, f);
        }
        let small = c.tokens.small_size.max(10.0);
        let g = Rect::new(r.x, r.y + (r.h - small) * 0.5, r.w, small);
        c.text(g, b.glyph(state.maximized), FontRole::Icon, glyph_ink, Align::Center);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_util::{assert_no_circles, canvas};

    fn st() -> ChromeState {
        ChromeState { interactive: vec![Rect::new(100.0, 4.0, 200.0, 24.0)], ..Default::default() }
    }

    #[test]
    fn hit_test_covers_caption_buttons_edges_and_client() {
        let s = st();
        let size = (1000, 700);
        // Caption band drags; interactive rects inside it are client.
        assert_eq!(hit_test((50, 16), size, 96, 8, &s), HTCAPTION);
        assert_eq!(hit_test((150, 16), size, 96, 8, &s), HTCLIENT);
        assert_eq!(hit_test((500, 300), size, 96, 8, &s), HTCLIENT);
        // Buttons right-aligned: close, maximize (Snap Layouts), minimize.
        assert_eq!(hit_test((990, 16), size, 96, 8, &s), HTCLOSE);
        assert_eq!(hit_test((1000 - 46 - 10, 16), size, 96, 8, &s), HTMAXBUTTON);
        assert_eq!(hit_test((1000 - 92 - 10, 16), size, 96, 8, &s), HTMINBUTTON);
        // Resize edges.
        assert_eq!(hit_test((2, 300), size, 96, 8, &s), HTCLIENT, "left/right/bottom borders are non-client already");
        assert_eq!(hit_test((500, 2), size, 96, 8, &s), HTTOP);
        assert_eq!(hit_test((2, 2), size, 96, 8, &s), HTTOPLEFT);
        assert_eq!(hit_test((998, 1), size, 96, 8, &s), HTTOPRIGHT);
        assert_eq!(hit_test((998, 698), size, 96, 8, &s), HTCLIENT, "bottom border is non-client");
        // Maximized: no resize edges, the very top row is caption / button.
        let max = ChromeState { maximized: true, ..st() };
        assert_eq!(hit_test((500, 0), size, 96, 8, &max), HTCAPTION);
        assert_eq!(hit_test((1000 - 46 - 10, 0), size, 96, 8, &max), HTMAXBUTTON);
        // 200% DPI scales the DIP geometry.
        assert_eq!(hit_test((2000 - 92 - 20, 40), (2000, 1400), 192, 16, &s), HTMAXBUTTON);
        assert_eq!(hit_test((300, 40), (2000, 1400), 192, 16, &s), HTCLIENT, "interactive rect at 200%");
        assert_eq!(hit_test((300, 70), (2000, 1400), 192, 16, &s), HTCLIENT, "below the caption");
        assert_eq!(hit_test((-1, 5), size, 96, 8, &s), HTCLIENT);
    }

    #[test]
    fn buttons_map_to_hit_codes_and_glyphs() {
        for b in CaptionButton::ALL {
            assert_eq!(CaptionButton::from_ht(b.ht()), Some(b));
        }
        assert_eq!(CaptionButton::from_ht(HTCAPTION), None);
        assert_eq!(CaptionButton::Maximize.glyph(false), "\u{E922}");
        assert_eq!(CaptionButton::Maximize.glyph(true), "\u{E923}");
        assert_eq!(CaptionButton::Close.glyph(false), "\u{E8BB}");
        assert_eq!(CaptionButton::Minimize.glyph(false), "\u{E921}");
        let r = button_rects(1000.0, 32.0);
        assert_eq!(r[2], Rect::new(954.0, 0.0, 46.0, 32.0));
        assert_eq!(r[0].x, 862.0);
        assert_eq!(buttons_dirty(1000.0, 32.0, 96), RectPx::new(862, 0, 1000, 32));
        // Narrow windows shrink the buttons instead of overlapping.
        assert!(button_rects(60.0, 32.0).iter().all(|r| r.x >= 0.0));
    }

    #[test]
    fn caption_draws_rect_buttons_without_circles() {
        let mut c = canvas::<u32>(None);
        let s = ChromeState { hover: Some(CaptionButton::Close), pressed: Some(CaptionButton::Close), ..st() };
        draw_caption(&mut c, 1000.0, &s, true);
        assert_no_circles(&c.cmds);
        let fills: Vec<_> = c.cmds.iter().filter_map(|k| k.rounded_shape()).collect();
        assert_eq!(fills.len(), 1, "only the hovered button fills");
        assert_eq!(fills[0].1, 0.0, "square hover fill");
        let glyphs = c.cmds.iter().filter(|k| matches!(k, crate::scene::Cmd::Text { role: FontRole::Icon, .. })).count();
        assert_eq!(glyphs, 3);
    }
}
