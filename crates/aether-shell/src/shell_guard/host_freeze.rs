//! Freeze driver: suspends the wanted shell hosts through `aether_system::host_freeze` and rescans
//! every 15 s (hosts restart). Journals each [`FrozenHost`] in `taskbar-journal.json` (`frozen`).
//!
//! v6.0-M1-W0 stub: W2A implements it. Never terminates a host.

use aether_system::host_freeze::HostKind;
use aether_types::FrozenHost;

/// Rescan period for restarted hosts.
pub const RESCAN_SECS: u64 = 15;

/// Freezes running hosts of `kinds` that are not frozen yet; returns the hosts now frozen.
pub fn sync(kinds: &[HostKind]) -> Vec<FrozenHost> {
    let _ = kinds;
    Vec::new()
}

/// Resumes every host this process froze (journal first, then by name as a last resort).
pub fn resume_all() {}
