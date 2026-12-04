//! Shared OLE drag-and-drop and multi-format clipboard I/O for AetherShell and its app roles.
//!
//! - [`drag`]: outgoing `CF_HDROP` drags (with a drag image) and single-session clipboard writes
//!   (`CF_HDROP`, `Preferred DropEffect`, `CF_DIBV5`, `"PNG"`, self-copy tag).
//! - [`drop`]: a generic `IDropTarget` posting dropped paths to any window
//!   ([`drop::DropTarget::new`]`(notify, msg)`).
//!
//! No dependency on the shell, media or launcher crates. The dock's drop adapter stays in the
//! shell (T8).

pub mod drag;
pub mod drop;

// Locked §2.2 dependencies (kept for the moved bodies' future use; `image` encodes PNG/DIB).
use parking_lot as _;
use windows_core as _;
