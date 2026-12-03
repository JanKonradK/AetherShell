//! v5.1 seam: read-only Explorer key policy (`NoWinKeys`, `DisabledHotkeys`) (owner W1B).
//!
//! Strictly read-only: W1B fills this with `RegGetValueW` on
//! `HKCU`/`HKLM\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer\NoWinKeys` and
//! `HKCU\...\Explorer\Advanced\DisabledHotkeys`. A CI grep bans registry writes in this file.

use aether_types::WinKeysPolicy;

/// The current policy; unreadable values read as "not set".
pub fn win_keys_policy() -> WinKeysPolicy {
    // TODO(seam): W1B registry reads.
    WinKeysPolicy::default()
}
