//! v5.1 seam: the Background apps (tray UIA) popover (owner W2B).
//!
//! W2B lists `aether_system::tray_icons` items and falls back to TrayPeek on
//! `TrayState::Unavailable`. Until then the entry point does nothing.
#![allow(dead_code)] // TODO(seam): W2A/W2B callers.

use crate::anchor::BarAnchor;

/// Toggles the popover under `anchor`.
pub fn toggle_at(anchor: &BarAnchor) {
    // TODO(seam): W2B.
    let _ = anchor;
}
