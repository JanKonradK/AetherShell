//! Settings ▸ System ▸ Display backend: per-monitor resolution, refresh, orientation and primary.
//!
//! v6.0-M1-W0 stub: W1B implements the bodies (`EnumDisplaySettingsExW`, then
//! `ChangeDisplaySettingsExW` with `CDS_TEST` before `CDS_UPDATEREGISTRY`; primary through
//! `CDS_SET_PRIMARY` + repositioned `DM_POSITION`). Every apply returns a [`DisplaySnapshot`] of
//! the previous modes so the Settings `RevertGuard` (15 s Keep/Revert) can roll back with
//! [`restore`]. DPI scale has no documented API: the page deep-links `ms-settings:display`.

/// Display rotation (`DMDO_*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Orientation {
    #[default]
    Landscape,
    Portrait,
    LandscapeFlipped,
    PortraitFlipped,
}

/// One supported mode of one output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

/// One attached display output (`\\.\DISPLAYn`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayInfo {
    /// GDI device name, passed back to the apply functions.
    pub device: String,
    /// Friendly monitor name for the UI (never a raw device path).
    pub name: String,
    pub primary: bool,
    pub current: DisplayMode,
    pub orientation: Orientation,
    /// Desktop position of the top-left corner (`DM_POSITION`).
    pub position: (i32, i32),
    /// Distinct supported modes, largest first.
    pub modes: Vec<DisplayMode>,
}

/// One device's mode before a change; opaque to the UI, handed back to [`restore`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplaySnapshot {
    pub devices: Vec<DisplayInfo>,
}

/// Every attached display with its current and supported modes.
pub fn list() -> Vec<DisplayInfo> {
    Vec::new()
}

/// Applies `mode` to `device` (tested first); returns the snapshot to roll back to.
pub fn apply_mode(_device: &str, _mode: DisplayMode) -> Result<DisplaySnapshot, String> {
    Err("not yet".into())
}

/// Rotates `device`; returns the snapshot to roll back to.
pub fn apply_orientation(_device: &str, _orientation: Orientation) -> Result<DisplaySnapshot, String> {
    Err("not yet".into())
}

/// Makes `device` the primary display; returns the snapshot to roll back to.
pub fn set_primary(_device: &str) -> Result<DisplaySnapshot, String> {
    Err("not yet".into())
}

/// Restores every device in `snapshot` (Revert or Keep/Revert timeout).
pub fn restore(_snapshot: &DisplaySnapshot) -> Result<(), String> {
    Err("not yet".into())
}
