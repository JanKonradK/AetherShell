//! Settings ▸ System ▸ Apps & startup backend: startup entries from HKCU/HKLM `Run` and the Startup
//! folders, toggled through `Explorer\StartupApproved` exactly like Task Manager.
//!
//! v6.0-M1-W0 stub: W1B implements the bodies. Rules: `Run` values are never deleted; only HKCU
//! `StartupApproved\{Run,StartupFolder}` 12-byte values are written (`02` enabled / `03` disabled
//! + FILETIME); HKLM rows are read-only ("Managed by an administrator").

use std::path::PathBuf;

/// Where a startup entry is registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupSource {
    HkcuRun,
    HklmRun,
    HklmRunWow64,
    UserStartupFolder,
    CommonStartupFolder,
}

impl StartupSource {
    /// Whether AetherShell may toggle entries from this source (HKCU only).
    pub const fn user_writable(self) -> bool {
        matches!(self, Self::HkcuRun | Self::UserStartupFolder)
    }
}

/// One startup entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupEntry {
    /// `Run` value name or shortcut file name; the key passed back to [`set_enabled`].
    pub name: String,
    pub source: StartupSource,
    /// Resolved executable, if any (shown only in a collapsed detail, never by default).
    pub target: Option<PathBuf>,
    pub enabled: bool,
}

/// Every startup entry from all sources.
pub fn list() -> Vec<StartupEntry> {
    Vec::new()
}

/// Enables or disables `entry` through HKCU `StartupApproved`; HKLM rows return `Err`.
pub fn set_enabled(_entry: &StartupEntry, _enabled: bool) -> Result<(), String> {
    Err("not yet".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_user_sources_are_writable() {
        assert!(StartupSource::HkcuRun.user_writable() && StartupSource::UserStartupFolder.user_writable());
        assert!(!StartupSource::HklmRun.user_writable() && !StartupSource::CommonStartupFolder.user_writable());
    }
}
