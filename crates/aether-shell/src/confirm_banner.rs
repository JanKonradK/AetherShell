//! Topmost, no-activate Keep/Revert banner (`RetainedSurface`, linear countdown bar) shown while a
//! [`crate::confirm`] session is pending, re-raised on `EVENT_SYSTEM_FOREGROUND`.
//!
//! v6.0-M1-W0 stub: W2A implements the surface. No circles, palette tokens only (apple-craft).
#![allow(dead_code)] // Wired by M1-W2.

/// Shows or refreshes the banner for the current [`crate::confirm::view`]. Stub: no surface yet.
pub fn sync() {}

/// Hides the banner (Keep, Revert or timeout).
pub fn hide() {}

/// Whether the banner is on screen.
pub fn is_visible() -> bool {
    false
}
