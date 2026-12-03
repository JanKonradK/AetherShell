//! v5.1 seam: shell glue for the unified OSD (owner W2A; engine `aether_ui::overlay::osd` by W1A).
//!
//! W2A anchors the `OsdHost` to the bar slot under the cursor (§1.2). Until then nothing shows.
#![allow(dead_code)] // TODO(seam): W2A/W2B callers.

use aether_types::OsdMsg;

/// Shows (or updates) the OSD for `msg`. UI thread only.
pub fn show(msg: OsdMsg) {
    // TODO(seam): W2A.
    let _ = msg;
}
