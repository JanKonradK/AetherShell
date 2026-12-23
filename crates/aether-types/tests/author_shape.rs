//! Regression: an explicit v4 config must load unchanged by the v5 default sanitization.

use aether_types::*;

const AUTHOR: &str = include_str!("fixtures/author_shape.toml");

#[test]
fn explicit_v4_author_config_survives_new_defaults() {
    let c: Config = toml::from_str(AUTHOR).expect("fixture parses");
    assert_eq!(c.monitor, MonitorTarget::Secondary);
    assert_eq!(c.theme, ThemeName::PureOled);
    assert_eq!(c.appearance.surface_style, SurfaceStyle::Oled);
    assert_eq!(c.preferred_file_manager, "FPilot.exe");
    assert_eq!(c.everything_exe, r"C:\Program Files (x86)\Everything\Everything.exe");
    assert_eq!(c.game_executables.len(), 5);
    assert_eq!(c.pinned_apps[0], "FPilot.exe");
    // Retired `[obs]`, `calendar_feeds` and media-library keys are ignored, never rejected.
    assert!(AUTHOR.contains("[obs]") && AUTHOR.contains("calendar_feeds") && AUTHOR.contains("watch_obs"));
    assert!(c.favorite_folders.iter().any(|f| f.name == "AetherShell"));

    // Explicit opt-ins stay on; nothing else flips.
    assert!(c.dock.enabled);
    assert_eq!(c.dock.position, DockPosition::Left);
    assert!(!c.dock.trash, "Recycle Bin tile is opt-in");
    assert!(!c.replace_win_key && !c.desktop.replace_win_s && !c.desktop.win_n_button);
    assert!(!c.hot_corners.enabled && !c.media.clipboard_disk_cache);
    assert_eq!(c.desktop.taskbar_mode, TaskbarMode::Untouched);

    // Pre-v5 markers: the migration in `aether-config` keys off these.
    assert_eq!(c.config_version, 0);
    assert_eq!(c.bar_layout.version, 0);
    assert_eq!(c.bar_layout.modules.len(), 18);
    assert_eq!(c.bar_layout.modules, BarLayoutConfig::v4_default().modules);
    assert!(c.app_menu.pinned.is_empty() && c.app_menu.show_recent);
}

#[test]
fn author_config_reserializes_losslessly() {
    let c: Config = toml::from_str(AUTHOR).unwrap();
    let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
    assert_eq!(format!("{back:?}"), format!("{c:?}"));
}
