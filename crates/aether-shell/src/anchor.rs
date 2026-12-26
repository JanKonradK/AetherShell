//! Where a bar-launched surface hangs from (popovers, OSD, menus): a pill on one bar slot
//! (`app::BarSlot::anchor_for`) or a point at the cursor for keyboard and chord invocations.

use aether_types::BarEdge;
use aether_ui::{Anchor, Joint};
use windows::Win32::Foundation::{HWND, RECT};

/// A bar pill (or point) on one monitor, in physical virtual-screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarAnchor {
    /// The bar window that owns the pill (`HWND::default()` when there is none).
    pub hwnd: HWND,
    /// The pill rectangle; a 1x1 rect at a point for keyboard invocations.
    pub pill: RECT,
    /// Where a panel leaves the bar; `None` for a point away from it.
    pub joint: Option<Joint>,
    pub monitor_rect: RECT,
    pub work: RECT,
    pub dpi: u32,
    pub edge: BarEdge,
}

impl BarAnchor {
    /// The popover anchor: out of the bar under the pill, else below or above the point.
    pub fn popover(&self) -> Anchor {
        if let Some(joint) = self.joint {
            return Anchor::Frame(joint);
        }
        match self.edge {
            BarEdge::Top => Anchor::Below(self.pill),
            BarEdge::Bottom => Anchor::Above(self.pill),
        }
    }

    /// A point anchor at the cursor on the monitor under it (shell chords, hot corners), owned
    /// by the bar slot on that monitor (else the controller bar).
    pub fn from_cursor() -> Self {
        let monitor = crate::appbar::under_cursor();
        let mut p = windows::Win32::Foundation::POINT::default();
        // SAFETY: plain out-parameter call.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p);
        }
        let (monitor_rect, work, dpi) = monitor.map_or((RECT::default(), RECT::default(), 96), |m| (m.rect, m.work, m.dpi));
        Self {
            hwnd: crate::app::slot_hwnd_on(monitor_rect).unwrap_or_else(|| crate::app::windows().bar),
            pill: RECT { left: p.x, top: p.y, right: p.x + 1, bottom: p.y + 1 },
            joint: None,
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
        let mut a = BarAnchor { hwnd: HWND::default(), pill, joint: None, monitor_rect: pill, work: pill, dpi: 96, edge: BarEdge::Top };
        assert_eq!(a.popover(), Anchor::Below(pill));
        a.edge = BarEdge::Bottom;
        assert_eq!(a.popover(), Anchor::Above(pill));
        let joint = Joint { from: RECT { top: 0, bottom: 0, ..pill }, side: aether_ui::Side::Bottom, beside: None };
        a.joint = Some(joint);
        assert_eq!(a.popover(), Anchor::Frame(joint));
    }
}
