//! v5.1 seam: where a bar-launched surface hangs from (popovers, OSD, menus).
//!
//! W0 ships the type and a safe cursor-based constructor; W2A builds anchors from each `BarSlot`
//! (multi-monitor) and replaces the single-bar lookups in `control_center::pop::bar_anchor`.
#![allow(dead_code)] // TODO(seam): W2A/W2B callers.

use aether_types::BarEdge;
use aether_ui::Anchor;
use windows::Win32::Foundation::{HWND, RECT};

/// A bar pill (or point) on one monitor, in physical virtual-screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarAnchor {
    /// The bar window that owns the pill (`HWND::default()` when there is none).
    pub hwnd: HWND,
    /// The pill rectangle; a 1x1 rect at a point for keyboard invocations.
    pub pill: RECT,
    pub monitor_rect: RECT,
    pub work: RECT,
    pub dpi: u32,
    pub edge: BarEdge,
}

impl BarAnchor {
    /// The popover anchor: below a top-edge pill, above a bottom-edge one.
    pub fn popover(&self) -> Anchor {
        match self.edge {
            BarEdge::Top => Anchor::Below(self.pill),
            BarEdge::Bottom => Anchor::Above(self.pill),
        }
    }

    /// A point anchor at the cursor on the monitor under it (shell chords, hot corners).
    pub fn from_cursor() -> Self {
        let monitor = crate::appbar::under_cursor();
        let mut p = windows::Win32::Foundation::POINT::default();
        // SAFETY: plain out-parameter call.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p);
        }
        let (monitor_rect, work, dpi) = monitor.map_or((RECT::default(), RECT::default(), 96), |m| (m.rect, m.work, m.dpi));
        Self {
            hwnd: crate::app::windows().bar,
            pill: RECT { left: p.x, top: p.y, right: p.x + 1, bottom: p.y + 1 },
            monitor_rect,
            work,
            dpi: dpi.max(96),
            edge: crate::app::config().edge,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popover_side_follows_the_bar_edge() {
        let pill = RECT { left: 10, top: 0, right: 40, bottom: 32 };
        let mut a = BarAnchor { hwnd: HWND::default(), pill, monitor_rect: pill, work: pill, dpi: 96, edge: BarEdge::Top };
        assert_eq!(a.popover(), Anchor::Below(pill));
        a.edge = BarEdge::Bottom;
        assert_eq!(a.popover(), Anchor::Above(pill));
    }
}
