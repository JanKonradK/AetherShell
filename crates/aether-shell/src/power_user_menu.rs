//! v5.1 seam: the Win+X power-user menu (owner W2A).
//!
//! W2A builds the menu on the shared context-menu host. Until then nothing shows.
#![allow(dead_code)] // TODO(seam): W2A callers.

use crate::anchor::BarAnchor;

/// Opens the menu at `anchor`.
pub fn show_at(anchor: &BarAnchor) {
    // TODO(seam): W2A.
    let _ = anchor;
}
