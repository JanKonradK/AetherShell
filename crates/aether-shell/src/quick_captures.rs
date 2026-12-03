//! v5.1 seam: the Quick Captures popover (owner W2B).
//!
//! W2B builds the 344 DIP popover (newest 6 screenshots, click = copy, "Capture" opens Lens).
//! Until then the entry point opens the Hub Captures tab.
#![allow(dead_code)] // TODO(seam): W2A/W2B callers.

use aether_types::HubTab;

use crate::anchor::BarAnchor;

/// Toggles the popover under `anchor`.
pub fn toggle_at(anchor: &BarAnchor) {
    // TODO(seam): W2B popover at `anchor.popover()`.
    let _ = anchor;
    crate::hub_window::toggle(HubTab::Captures);
}
