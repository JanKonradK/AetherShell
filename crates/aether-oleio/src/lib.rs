//! Shared OLE drag-and-drop and multi-format clipboard I/O for AetherShell and its app roles.
//!
//! v6.0-M1-W0 skeleton: the public names are frozen; W1A moves the bodies from
//! `aether-shell/src/ole_drag.rs` (generic) and the generic part of `ole_drop.rs` here. The dock's
//! `register()` adapter stays in the shell (T8).

pub mod drag;
pub mod drop;

// Locked §2.2 dependencies that W1A's moved bodies use (PNG/DIB encode, drop session state).
use image as _;
use parking_lot as _;
