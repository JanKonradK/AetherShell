//! Settings ▸ System ▸ Power & storage backend: per-drive free space and a safe cleanup
//! (`%TEMP%` files older than 7 days that are not locked, plus `SHEmptyRecycleBinW`).
//!
//! v6.0-M1-W0 stub: W1B implements the bodies. Cleanup is always a dry run first; the UI shows the
//! exact byte count in a menu + confirm before [`clean`] runs.

/// One fixed or removable volume.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriveInfo {
    /// Root path, e.g. `C:\`.
    pub root: String,
    pub label: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// Dry-run result of a cleanup.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupPlan {
    /// Bytes in `%TEMP%` files older than 7 days that are not locked.
    pub temp_bytes: u64,
    pub temp_files: u32,
    /// Bytes in the Recycle Bin.
    pub recycle_bytes: u64,
}

/// Which parts of a [`CleanupPlan`] to run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupChoice {
    pub temp: bool,
    pub recycle_bin: bool,
}

/// Free and total space of every drive.
pub fn drives() -> Vec<DriveInfo> {
    Vec::new()
}

/// Measures what a cleanup would free, without deleting anything.
pub fn plan_cleanup() -> Result<CleanupPlan, String> {
    Err("not yet".into())
}

/// Runs the chosen cleanup; returns the bytes freed.
pub fn clean(_choice: CleanupChoice) -> Result<u64, String> {
    Err("not yet".into())
}
