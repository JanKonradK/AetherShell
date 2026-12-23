//! v6.0 (config schema 7) shared contracts: `[shell]` takeover hardening, `[wm]` window styler and
//! tiling, `[apps]` Aether Files/Settings routing, app roles and the role IPC constants.
//!
//! Plain data only, like `v5.rs`/`v6.rs`. Every new `bool` defaults to `false` (OS replacements
//! stay off until the user, or a preset with Keep/Revert, turns them on).

use serde::{Deserialize, Serialize};

/// Current `Config::config_version`: `5` = v5.0, `6` = v5.1, `7` = v6.0 (see `aether_config::read_one`).
pub const CONFIG_VERSION: u32 = 7;
/// Single Keep/Revert window for every OS-surface confirmation.
pub const CONFIRM_SECS: u64 = 30;

/// `[shell]`: Full Shell takeover hardening.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    /// Explorer taskbar pinned to the z-bottom and disabled, with an uncapped re-hide watcher.
    pub hard_lock: bool,
    /// Suspend `StartMenuExperienceHost.exe`.
    pub freeze_start: bool,
    /// Suspend `SearchHost.exe`.
    pub freeze_search: bool,
    /// Suspend `Widgets.exe` and `WidgetService.exe`.
    pub freeze_widgets: bool,
}

/// DWM corner preference the window styler applies; `Default` never touches a window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WmCorners {
    #[default]
    Default,
    Round,
    RoundSmall,
    Square,
}

/// `[wm]`: window styler and tiling chords.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WmConfig {
    /// Master styler switch.
    pub enabled: bool,
    pub focus_border: bool,
    pub caption_tint: bool,
    pub corners: WmCorners,
    pub dark_titlebars: bool,
    /// Win+Alt+arrows/C/F tiling; independent of `enabled`.
    pub tiling_chords: bool,
    /// Gap between tiled windows in DIPs (clamped to `0..=32`).
    pub gap_dip: u16,
    /// Lower-case exe names the styler never touches (deduped by `clamp_config`).
    pub exclude_exes: Vec<String>,
}

impl Default for WmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            focus_border: false,
            caption_tint: false,
            corners: WmCorners::Default,
            dark_titlebars: false,
            tiling_chords: false,
            gap_dip: 8,
            exclude_exes: Vec::new(),
        }
    }
}

/// `[apps]`: route Windows entry points to AetherShell. Retired keys (`files_win_e`,
/// `files_internal`) in an existing config are ignored on load.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsConfig {
    /// Win+I opens AetherShell Settings ▸ System.
    pub settings_win_i: bool,
}

/// Window tiling target (Win+Alt chords).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileCmd {
    Left,
    Right,
    Top,
    Bottom,
    Center,
    Max,
}

/// Journal entry for a suspended host (`taskbar-journal.json` `frozen`, additive).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenHost {
    pub name: String,
    pub pid: u32,
    /// Process creation time (FILETIME ticks); guards against pid reuse.
    pub create_time: u64,
}

/// Journal entry for the taskbar hard lock (`taskbar-journal.json` `tray_lock`, additive).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayLockJournal {
    pub disabled: bool,
    pub z_bottom: bool,
    /// v6.0.1: trays cloaked (`WS_EX_LAYERED | WS_EX_TRANSPARENT`, alpha 0, empty window region).
    #[serde(default)]
    pub cloaked: bool,
    /// v6.0.1: the primary tray already had `WS_EX_LAYERED` before the cloak (kept on uncloak).
    #[serde(default)]
    pub prev_layered: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v7_defaults_are_all_off() {
        assert_eq!(ShellConfig::default(), ShellConfig { hard_lock: false, freeze_start: false, freeze_search: false, freeze_widgets: false });
        let wm = WmConfig::default();
        assert!(!wm.enabled && !wm.focus_border && !wm.caption_tint && !wm.dark_titlebars && !wm.tiling_chords);
        assert_eq!((wm.corners, wm.gap_dip, wm.exclude_exes.len()), (WmCorners::Default, 8, 0));
        assert_eq!(AppsConfig::default(), AppsConfig { settings_win_i: false });
        assert_eq!(
            TrayLockJournal::default(),
            TrayLockJournal { disabled: false, z_bottom: false, cloaked: false, prev_layered: false }
        );
    }

    #[test]
    fn v7_tables_parse_partial_toml() {
        let wm: WmConfig = toml::from_str("enabled = true\ncorners = \"round_small\"").unwrap();
        assert!(wm.enabled && wm.corners == WmCorners::RoundSmall && wm.gap_dip == 8);
        let text = toml::to_string(&wm).unwrap();
        assert_eq!(toml::from_str::<WmConfig>(&text).unwrap(), wm);
        let apps: AppsConfig = toml::from_str("settings_win_i = true").unwrap();
        assert!(apps.settings_win_i);
        // Retired keys from v6.0 configs still load.
        let old: AppsConfig = toml::from_str("files_win_e = true\nfiles_internal = true").unwrap();
        assert_eq!(old, AppsConfig::default());
        let j: TrayLockJournal = serde_json::from_str("{}").unwrap();
        assert_eq!(j, TrayLockJournal::default());
        let f = FrozenHost { name: "SearchHost.exe".into(), pid: 4, create_time: 9 };
        assert_eq!(serde_json::from_str::<FrozenHost>(&serde_json::to_string(&f).unwrap()).unwrap(), f);
    }

    #[test]
    fn tray_lock_journal_v601_fields_are_additive() {
        let j: TrayLockJournal = serde_json::from_str("{}").unwrap();
        assert_eq!(j, TrayLockJournal::default());
        // A v6.0 journal entry parses with the v6.0.1 fields off.
        let v60: TrayLockJournal = serde_json::from_str(r#"{"disabled":true,"z_bottom":true}"#).unwrap();
        assert_eq!(v60, TrayLockJournal { disabled: true, z_bottom: true, cloaked: false, prev_layered: false });
        let v601 = TrayLockJournal { disabled: false, z_bottom: true, cloaked: true, prev_layered: true };
        let raw = serde_json::to_string(&v601).unwrap();
        assert!(raw.contains("\"cloaked\":true") && raw.contains("\"prev_layered\":true"));
        assert_eq!(serde_json::from_str::<TrayLockJournal>(&raw).unwrap(), v601);
    }

    #[test]
    fn confirm_and_config_version_constants() {
        assert_eq!((CONFIRM_SECS, CONFIG_VERSION), (30, 7));
    }
}
