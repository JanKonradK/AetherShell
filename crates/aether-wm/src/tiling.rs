//! Gap-padded tiling of one window inside its monitor's work area.
//!
//! The geometry is pure ([`tile_rect`], [`gap_px`], [`outer_rect`]); [`apply`] places a window on
//! the wm thread. Targets are the *visible* frame (`DWMWA_EXTENDED_FRAME_BOUNDS`), so the gaps are
//! exact despite Windows 10/11's invisible resize borders.

use aether_types::TileCmd;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsZoomed, SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE, SW_RESTORE,
};

use crate::facts::{win_rect, work_area};
use crate::WinRect;

/// Largest gap honoured, in DIPs (`wm.gap_dip` is clamped to `0..=32`).
pub const MAX_GAP_DIP: u16 = 32;
/// Centered window size as a share of the work area (matches `windows_ctl::snap_active_center`).
const CENTER_W: i32 = 75;
const CENTER_H: i32 = 82;

/// `gap_dip` in physical pixels at `dpi`.
pub fn gap_px(gap_dip: u16, dpi: u32) -> i32 {
    (f32::from(gap_dip.min(MAX_GAP_DIP)) * dpi.max(96) as f32 / 96.0).round() as i32
}

/// Visible frame for `cmd` inside `work`, `gap` px from the edges and between halves.
/// `None` when the work area is too small to hold anything.
pub fn tile_rect(cmd: TileCmd, work: WinRect, gap: i32) -> Option<WinRect> {
    let g = gap.max(0);
    let (w, h) = (work.width(), work.height());
    if w <= 4 * g + 2 || h <= 4 * g + 2 {
        return None;
    }
    let inner = WinRect::new(work.left + g, work.top + g, work.right - g, work.bottom - g);
    let (mid_x, mid_y) = (work.left + w / 2, work.top + h / 2);
    let half = g / 2;
    Some(match cmd {
        TileCmd::Left => WinRect::new(inner.left, inner.top, mid_x - (g - half), inner.bottom),
        TileCmd::Right => WinRect::new(mid_x + half, inner.top, inner.right, inner.bottom),
        TileCmd::Top => WinRect::new(inner.left, inner.top, inner.right, mid_y - (g - half)),
        TileCmd::Bottom => WinRect::new(inner.left, mid_y + half, inner.right, inner.bottom),
        TileCmd::Max => inner,
        TileCmd::Center => {
            let (cw, ch) = (w * CENTER_W / 100, h * CENTER_H / 100);
            let (x, y) = (work.left + (w - cw) / 2, work.top + (h - ch) / 2);
            WinRect::new(x, y, x + cw, y + ch)
        }
    })
}

/// Window rect that puts the visible frame at `visible`, given the current window rect and its
/// visible (extended-frame) bounds.
pub fn outer_rect(visible: WinRect, window: WinRect, frame: WinRect) -> WinRect {
    let clamp = |v: i32| v.clamp(0, 64);
    WinRect::new(
        visible.left - clamp(frame.left - window.left),
        visible.top - clamp(frame.top - window.top),
        visible.right + clamp(window.right - frame.right),
        visible.bottom + clamp(window.bottom - frame.bottom),
    )
}

/// Places `hwnd` for `cmd` with a `gap_dip` gap. With no gap, `Max` truly maximizes.
pub(crate) fn apply(hwnd: HWND, cmd: TileCmd, gap_dip: u16) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: placement calls on another process's top-level window (no injection; SetWindowPos
    // is a plain cross-process request); out-buffers are sized locals.
    unsafe {
        let gap = gap_px(gap_dip, GetDpiForWindow(hwnd));
        if cmd == TileCmd::Max && gap == 0 {
            let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            return true;
        }
        let Some(work) = work_area(hwnd) else { return false };
        let Some(target) = tile_rect(cmd, work, gap) else { return false };
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let mut wr = RECT::default();
        if GetWindowRect(hwnd, &mut wr).is_err() {
            return false;
        }
        let mut fr = RECT::default();
        let frame = if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut fr).cast(), std::mem::size_of::<RECT>() as u32).is_ok() {
            win_rect(fr)
        } else {
            win_rect(wr)
        };
        let o = outer_rect(target, win_rect(wr), frame);
        SetWindowPos(hwnd, None, o.left, o.top, o.width(), o.height(), SWP_NOZORDER | SWP_NOACTIVATE).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: WinRect = WinRect::new(0, 0, 1920, 1032);

    #[test]
    fn gaps_scale_with_dpi_and_clamp() {
        assert_eq!(gap_px(8, 96), 8);
        assert_eq!(gap_px(8, 144), 12);
        assert_eq!(gap_px(8, 192), 16);
        assert_eq!(gap_px(500, 96), 32, "clamped to 32 DIP");
        assert_eq!(gap_px(0, 192), 0);
        assert_eq!(gap_px(8, 0), 8, "bad dpi reads as 96");
    }

    #[test]
    fn halves_leave_equal_gaps_everywhere() {
        let g = 8;
        let l = tile_rect(TileCmd::Left, WORK, g).unwrap();
        let r = tile_rect(TileCmd::Right, WORK, g).unwrap();
        assert_eq!(l, WinRect::new(8, 8, 956, 1024));
        assert_eq!(r, WinRect::new(964, 8, 1912, 1024));
        assert_eq!(r.left - l.right, g, "gap between halves");
        assert_eq!(l.width(), r.width());
        let t = tile_rect(TileCmd::Top, WORK, g).unwrap();
        let b = tile_rect(TileCmd::Bottom, WORK, g).unwrap();
        assert_eq!(b.top - t.bottom, g);
        assert_eq!((t.left, t.right, b.bottom), (8, 1912, 1024));
        assert_eq!(tile_rect(TileCmd::Max, WORK, g), Some(WinRect::new(8, 8, 1912, 1024)));
        // Odd gaps still meet exactly; zero gap halves the area.
        let (l, r) = (tile_rect(TileCmd::Left, WORK, 7).unwrap(), tile_rect(TileCmd::Right, WORK, 7).unwrap());
        assert_eq!(r.left - l.right, 7);
        assert_eq!(tile_rect(TileCmd::Left, WORK, 0), Some(WinRect::new(0, 0, 960, 1032)));
        // Offset monitors (second screen left of the primary).
        let off = WinRect::new(-2560, 0, 0, 1400);
        let r = tile_rect(TileCmd::Right, off, 16).unwrap();
        assert_eq!((r.left, r.right), (-1280 + 8, -16));
    }

    #[test]
    fn center_matches_the_shell_snap_and_tiny_areas_refuse() {
        let c = tile_rect(TileCmd::Center, WORK, 8).unwrap();
        assert_eq!((c.width(), c.height()), (1440, 846));
        assert_eq!((c.left, c.top), (240, 93));
        assert_eq!(tile_rect(TileCmd::Left, WinRect::new(0, 0, 30, 30), 8), None);
        assert_eq!(tile_rect(TileCmd::Max, WinRect::default(), 0), None);
    }

    #[test]
    fn invisible_borders_are_compensated() {
        // Win11: 7 px invisible borders left/right/bottom, none on top.
        let window = WinRect::new(93, 100, 907, 707);
        let frame = WinRect::new(100, 100, 900, 700);
        let o = outer_rect(WinRect::new(8, 8, 956, 1024), window, frame);
        assert_eq!(o, WinRect::new(1, 8, 963, 1031));
        assert_eq!(outer_rect(frame, frame, frame), frame, "no borders, no change");
        // Garbage frame bounds are clamped.
        let o = outer_rect(frame, WinRect::new(0, 0, 10, 10), WinRect::new(500, 500, 600, 600));
        assert_eq!(o, WinRect::new(100 - 64, 100 - 64, 900, 700));
    }
}
