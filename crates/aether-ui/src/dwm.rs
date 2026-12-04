//! Thin `DwmSetWindowAttribute` helpers shared by our own windows (`chrome`) and the window styler.
//!
//! Every setter is best effort: DWM refuses attributes on windows of other integrity levels or
//! sessions, and older builds ignore the Win11-only ones. Nothing here creates GPU resources.

use aether_types::{ThemePalette, WmCorners};
use windows::core::BOOL;
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_COLOR_NONE,
    DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DWMWINDOWATTRIBUTE, DWM_WINDOW_CORNER_PREFERENCE,
};

/// `COLORREF` that restores the system colour of a border / caption / text attribute.
pub const COLOR_DEFAULT: u32 = DWMWA_COLOR_DEFAULT;
/// `COLORREF` that hides the window border (`DWMWA_BORDER_COLOR` only).
pub const COLOR_NONE: u32 = DWMWA_COLOR_NONE;

/// Opaque `COLORREF` (`0x00BBGGRR`) of a palette colour (`0xRRGGBBAA`); alpha is ignored.
pub fn colorref(rgba: u32) -> COLORREF {
    let (r, g, b) = ((rgba >> 24) & 0xFF, (rgba >> 16) & 0xFF, (rgba >> 8) & 0xFF);
    COLORREF(r | (g << 8) | (b << 16))
}

/// Opaque `COLORREF` of `rgba` composited over `under` (translucent tokens on a window fill).
pub fn colorref_over(rgba: u32, under: u32) -> COLORREF {
    let (r, g, b, a) = ThemePalette::to_rgba_f32(rgba);
    let (ur, ug, ub, _) = ThemePalette::to_rgba_f32(under);
    let ch = |c: f32, u: f32| ((c * a + u * (1.0 - a)) * 255.0).round().clamp(0.0, 255.0) as u32;
    COLORREF(ch(r, ur) | (ch(g, ug) << 8) | (ch(b, ub) << 16))
}

/// DWM corner preference for a [`WmCorners`] value (`Default` hands the choice back to DWM).
pub fn corner_preference(c: WmCorners) -> DWM_WINDOW_CORNER_PREFERENCE {
    match c {
        WmCorners::Default => DWMWCP_DEFAULT,
        WmCorners::Round => DWMWCP_ROUND,
        WmCorners::RoundSmall => DWMWCP_ROUNDSMALL,
        WmCorners::Square => DWMWCP_DONOTROUND,
    }
}

fn set_u32(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, v: u32) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: the attribute pointer references a 4-byte local of the size passed.
    unsafe { DwmSetWindowAttribute(hwnd, attr, (&raw const v).cast(), 4).is_ok() }
}

/// `DWMWA_BORDER_COLOR` (Win11 22000+); [`COLOR_DEFAULT`] restores, [`COLOR_NONE`] hides it.
pub fn set_border(hwnd: HWND, cr: u32) -> bool {
    set_u32(hwnd, DWMWA_BORDER_COLOR, cr)
}

/// `DWMWA_CAPTION_COLOR` (Win11 22000+); [`COLOR_DEFAULT`] restores.
pub fn set_caption(hwnd: HWND, cr: u32) -> bool {
    set_u32(hwnd, DWMWA_CAPTION_COLOR, cr)
}

/// `DWMWA_TEXT_COLOR` (Win11 22000+); [`COLOR_DEFAULT`] restores.
pub fn set_text(hwnd: HWND, cr: u32) -> bool {
    set_u32(hwnd, DWMWA_TEXT_COLOR, cr)
}

/// `DWMWA_WINDOW_CORNER_PREFERENCE`; DWM draws the rounding (always well under `0.4 * min(w, h)`).
pub fn set_corners(hwnd: HWND, c: WmCorners) -> bool {
    set_u32(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, corner_preference(c).0 as u32)
}

/// `DWMWA_USE_IMMERSIVE_DARK_MODE`.
pub fn set_dark(hwnd: HWND, dark: bool) -> bool {
    set_u32(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL::from(dark).0 as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorrefs_swap_channels_and_composite() {
        assert_eq!(colorref(0x1122_33FF).0, 0x0033_2211);
        assert_eq!(colorref(0x1122_3300).0, 0x0033_2211, "alpha ignored");
        assert_eq!(colorref_over(0xFF00_00FF, 0x0000_FFFF).0, 0x0000_00FF);
        assert_eq!(colorref_over(0xFF00_0000, 0x0000_FFFF).0, 0x00FF_0000);
        let half = colorref_over(0xFFFF_FF80, 0x0000_00FF).0;
        assert!((0x7F..=0x81).contains(&(half & 0xFF)));
        assert_eq!(corner_preference(WmCorners::Square), DWMWCP_DONOTROUND);
        assert_eq!(corner_preference(WmCorners::Default), DWMWCP_DEFAULT);
        // Invalid windows are refused without calling DWM.
        assert!(!set_border(HWND::default(), COLOR_DEFAULT));
        assert!(!set_dark(HWND::default(), true));
    }
}
