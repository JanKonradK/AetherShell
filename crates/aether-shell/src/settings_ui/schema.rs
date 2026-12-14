//! Searchable catalog of every AetherShell setting and its binding onto [`Config`].

use aether_types::{
    BarEdge, BarLayoutConfig, Config, CornerAction, DesignTokens, DockPosition, QuickActionPref, SettingKind,
    SettingSpec, SettingValue, SurfaceStyle, TaskbarMode, ThemeName, WmCorners,
};

use super::appearance;

pub struct Section {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
}

const fn section(id: &'static str, label: &'static str, icon: &'static str) -> Section {
    Section { id, label, icon }
}

/// All 6 flat, non-collapsing AetherShell Settings sections in visual & `Ctrl+Tab` order.
pub static SECTIONS: &[Section] = &[
    section("quick", "Quick setup", "\u{E945}"),
    section("bar", "Top bar", "\u{E8A9}"),
    section("desktop", "Dock & desktop", "\u{E7F4}"),
    section("launcher", "Spotlight & files", "\u{E721}"),
    section("appearance", "Appearance", "\u{E790}"),
    section("gaming", "Gaming, AI & system", "\u{E7FC}"),
];

/// Index of a section by its id or a legacy/entry-point alias.
pub fn section_index(id: &str) -> Option<usize> {
    let canonical = match id {
        "quick_setup" => "quick",
        "top_bar" => "bar",
        "dock" => "desktop",
        "spotlight" | "files" => "launcher",
        "media" | "ai" | "advanced" | "system" => "gaming",
        s if s.starts_with("system_") => "gaming",
        other => other,
    };
    SECTIONS.iter().position(|s| s.id == canonical)
}

type Choices = &'static [(&'static str, &'static str)];

const THEMES: Choices = &[
    ("slate", "Carbon Slate"),
    ("tourbillon", "Bugatti Tourbillon"),
    ("obsidian", "Obsidian"),
    ("catppuccin", "Catppuccin Mocha"),
    ("nord", "Nord"),
    ("tokyo_night", "Tokyo Night"),
    ("pure_oled", "Pure OLED"),
    ("carbon_glass", "Carbon Glass"),
];
const SURFACES: Choices = &[("matte", "Matte"), ("elevated", "Elevated"), ("oled", "OLED"), ("glass", "Glass")];
const SURFACE_VALUES: &[SurfaceStyle] =
    &[SurfaceStyle::Matte, SurfaceStyle::Elevated, SurfaceStyle::Oled, SurfaceStyle::Glass];
const EDGES: Choices = &[("top", "Top"), ("bottom", "Bottom")];
const EDGE_VALUES: &[BarEdge] = &[BarEdge::Top, BarEdge::Bottom];
const DISCORD: Choices = &[("10", "10 MB"), ("50", "50 MB"), ("100", "100 MB"), ("500", "500 MB")];
const DISCORD_VALUES: &[u32] = &[10, 50, 100, 500];
const TASKBAR: Choices = &[("untouched", "Untouched"), ("auto_hide", "Auto-hide"), ("replace", "Replace")];
const TASKBAR_VALUES: &[TaskbarMode] = &[TaskbarMode::Untouched, TaskbarMode::AutoHide, TaskbarMode::Replace];
const CORNERS: Choices = &[
    ("none", "None"),
    ("launcher", "Launcher"),
    ("dock", "App Dock"),
    ("captures", "Captures"),
    ("obs", "OBS"),
    ("gaming", "Gaming"),
    ("settings", "Settings"),
    ("notification_center", "Notification center"),
    ("lens", "Lens"),
    ("show_desktop", "Show desktop"),
];
const CORNER_VALUES: &[CornerAction] = &[
    CornerAction::None,
    CornerAction::Launcher,
    CornerAction::Dock,
    CornerAction::Captures,
    CornerAction::Obs,
    CornerAction::Gaming,
    CornerAction::Settings,
    CornerAction::NotificationCenter,
    CornerAction::Lens,
    CornerAction::ShowDesktop,
];
const DOCK_POS: Choices = &[("bottom", "Bottom"), ("left", "Left"), ("right", "Right")];
const DOCK_POS_VALUES: &[DockPosition] = &[DockPosition::Bottom, DockPosition::Left, DockPosition::Right];
/// Center action (`[bar_layout] quick_action`).
const QUICK: Choices = &[
    ("auto", "Auto (most used)"),
    ("captures", "Screenshots"),
    ("lens", "Screen Lens"),
    ("clipboard", "Clipboard"),
    ("files", "Files"),
    ("media", "Media"),
    ("notes", "Notes"),
    ("none", "None"),
];
/// Bar layout presets; `custom` is derived, never applied.
const LAYOUTS: Choices = &[("minimal", "Minimal"), ("telemetry", "Telemetry"), ("custom", "Custom")];
/// Dock icon grid.
const DOCK_ICONS: Choices = &[("40", "40"), ("48", "48"), ("56", "56")];
const DOCK_ICON_VALUES: &[f32] = &[40.0, 48.0, 56.0];
/// Window styler corners (`[wm] corners`); `default` never touches a window.
const WM_CORNERS: Choices =
    &[("default", "Windows default"), ("round", "Round"), ("round_small", "Small round"), ("square", "Square")];
const WM_CORNER_VALUES: &[WmCorners] = &[WmCorners::Default, WmCorners::Round, WmCorners::RoundSmall, WmCorners::Square];

const fn spec(
    id: &'static str,
    section: &'static str,
    title: &'static str,
    description: &'static str,
    keywords: &'static [&'static str],
    kind: SettingKind,
) -> SettingSpec {
    SettingSpec { id, section, title, description, keywords, kind, requires_restart: false, elevated_note: None }
}

/// Our medium-integrity input hooks see nothing while an elevated window has focus.
const ELEVATED: Option<&str> = Some("inactive over elevated apps");

const fn slider(min: f32, max: f32, step: f32, suffix: &'static str) -> SettingKind {
    SettingKind::Slider { min, max, step, suffix }
}

const fn select(choices: Choices) -> SettingKind {
    SettingKind::Dropdown { choices }
}

const fn text(placeholder: &'static str) -> SettingKind {
    SettingKind::Text { placeholder }
}

const fn action(button_label: &'static str) -> SettingKind {
    SettingKind::Action { button_label }
}

const TOGGLE: SettingKind = SettingKind::Toggle;

/// Every setting, in display order within its section.
pub static SPECS: &[SettingSpec] = &[
    // ---- Quick setup (drawn as preset cards) ----
    spec("preset.full_shell", "quick", "Full Shell", "Hides the taskbar and desktop icons; pauses Windows Start, Search and Widgets", &["preset", "taskbar", "dock", "replace", "start", "hide windows", "zero", "freeze", "lock"], action("Hide Windows")),
    spec("preset.companion", "quick", "Companion", "AetherShell next to Windows; every Windows replacement off", &["preset", "default", "safe", "untouched", "restore windows"], action("Restore Windows")),
    spec("preset.gamer", "quick", "Gamer", "Gaming and OBS on the bar; nothing in Windows changes", &["preset", "games", "obs", "fps"], action("Use")),
    // ---- Top bar ----
    spec("bar.quick_action", "bar", "Center action", "", &["quick action", "screenshots", "lens", "clipboard", "most used"], select(QUICK)),
    spec("bar.layout_preset", "bar", "Layout", "", &["minimal", "telemetry", "cpu", "custom", "preset"], select(LAYOUTS)),
    spec("bar.layout", "bar", "Bar layout", "Reorder, move, hide and relabel modules", &["modules", "pills", "zone", "icon", "composer"], action("Open composer")),
    spec("bar.reset", "bar", "Reset bar layout", "", &["default", "modules", "order", "restore"], action("Reset\u{2026}")),
    spec("bar.clear_usage", "bar", "Clear usage history", "What the center action learned from your use", &["usage", "privacy", "history", "quick action"], action("Clear")),
    spec("edge", "bar", "Screen edge", "", &["position", "top", "bottom"], select(EDGES)),
    spec("show_seconds", "bar", "Show seconds", "", &["clock", "time"], TOGGLE),
    // ---- Dock & desktop ----
    spec("dock.enabled", "desktop", "App Dock", "Floating dock for pinned and open apps", &["apps", "open windows", "taskbar", "opt-in"], TOGGLE),
    spec("dock.auto_hide", "desktop", "Auto-hide dock", "Reveal at the screen edge and hide when idle", &["dock", "hide", "edge", "reveal"], TOGGLE),
    spec("dock.pure_macos", "desktop", "Pure macOS dock", "Icon-only dock with running dots and magnification, without window preview cards", &["dock", "macos", "apple", "minimal", "icons", "magnification"], TOGGLE),
    spec("dock.show_labels", "desktop", "Show running app labels", "Display app titles beside open windows in the dock", &["dock", "labels", "text", "open apps", "titles"], TOGGLE),
    spec("dock.multi_monitor", "desktop", "Show dock on active monitor", "Follow the pointer across displays", &["dock", "monitor", "display", "multi-monitor"], TOGGLE),
    spec("dock.position", "desktop", "Dock position", "", &["apps", "bottom", "left", "right"], select(DOCK_POS)),
    spec("dock.icon_size", "desktop", "Dock icon size", "", &["apps", "size", "large", "small"], select(DOCK_ICONS)),
    spec("dock.stacks", "desktop", "Show Downloads / Screenshots stacks", "", &["apps", "folders", "downloads", "screenshots"], TOGGLE),
    spec("dock.trash", "desktop", "Show Recycle Bin", "", &["apps", "trash", "bin", "delete"], TOGGLE),
    spec("dock.hotkey", "desktop", "Dock hotkey", "", &["shortcut", "keyboard", "apps"], text("Win+Alt+D")),
    spec("desktop.taskbar_mode", "desktop", "Windows taskbar", "", &["windows", "hide", "replace", "opt-in"], select(TASKBAR)),
    SettingSpec {
        elevated_note: ELEVATED,
        ..spec("replace_win_key", "desktop", "Replace Win key", "Tap Win to open the App Drawer", &["start", "keyboard", "opt-in"], TOGGLE)
    },
    SettingSpec {
        elevated_note: ELEVATED,
        ..spec("desktop.replace_win_s", "desktop", "Replace Win+S", "Open Spotlight instead of Windows Search", &["search", "keyboard", "opt-in"], TOGGLE)
    },
    SettingSpec {
        elevated_note: ELEVATED,
        ..spec("desktop.shell_chords", "desktop", "Windows shortcuts", "Win+A, Win+N, Win+V and Win+1\u{2026}9 open AetherShell", &["chords", "keyboard", "win+a", "win+w", "opt-in"], TOGGLE)
    },
    SettingSpec {
        elevated_note: ELEVATED,
        ..spec("apps.settings_win_i", "desktop", "Win+I opens these Settings", "Instead of Windows Settings", &["win+i", "keyboard", "system", "opt-in"], TOGGLE)
    },
    SettingSpec {
        elevated_note: ELEVATED,
        ..spec("apps.files_win_e", "desktop", "Win+E opens Aether Files", "Instead of File Explorer", &["win+e", "explorer", "files", "folders", "keyboard", "opt-in"], TOGGLE)
    },
    spec("apps.files_internal", "desktop", "Open in Aether Files and Photos", "Folders, the Recycle Bin and images you open from AetherShell", &["explorer", "files", "photos", "images", "folders", "recycle bin", "opt-in"], TOGGLE),
    spec("desktop.hide_desktop_icons", "desktop", "Hide desktop icons", "", &["icons", "desktop", "clean", "opt-in"], TOGGLE),
    SettingSpec {
        elevated_note: ELEVATED,
        ..spec("desktop.replace_osd", "desktop", "Volume indicator", "Volume and media keys show the AetherShell indicator", &["osd", "volume", "brightness", "media keys", "opt-in"], TOGGLE)
    },
    spec("desktop.pass_media_keys", "desktop", "Media keys reach Windows", "Play, pause and skip go to the Windows media controls", &["osd", "media keys", "smtc"], TOGGLE),
    spec("desktop.win_n_button", "desktop", "Win+N button", "Notification center button on the bar", &["notification", "opt-in"], TOGGLE),
    spec("shell.hard_lock", "desktop", "Keep the taskbar locked away", "Stops the hidden Windows taskbar from coming back", &["full shell", "taskbar", "lock", "opt-in"], TOGGLE),
    spec("shell.freeze_start", "desktop", "Pause Windows Start", "Start sleeps while Full Shell runs", &["full shell", "freeze", "suspend", "start menu", "opt-in"], TOGGLE),
    spec("shell.freeze_search", "desktop", "Pause Windows Search", "Search sleeps while Full Shell runs", &["full shell", "freeze", "suspend", "opt-in"], TOGGLE),
    spec("shell.freeze_widgets", "desktop", "Pause Windows Widgets", "Widgets sleep while Full Shell runs", &["full shell", "freeze", "suspend", "news", "opt-in"], TOGGLE),
    spec("wm.enabled", "desktop", "Window styling", "Accent border, tinted title bars and rounded corners on app windows", &["styler", "border", "accent", "titlebar", "opt-in"], TOGGLE),
    spec("wm.focus_border", "desktop", "Focus border", "Accent outline on the active window", &["styler", "border", "active"], TOGGLE),
    spec("wm.caption_tint", "desktop", "Tinted title bars", "", &["styler", "titlebar", "caption", "color"], TOGGLE),
    spec("wm.corners", "desktop", "Window corners", "", &["styler", "rounded", "square", "radius"], select(WM_CORNERS)),
    spec("wm.dark_titlebars", "desktop", "Dark title bars", "", &["styler", "titlebar", "dark mode"], TOGGLE),
    SettingSpec {
        elevated_note: ELEVATED,
        ..spec("wm.tiling_chords", "desktop", "Window tiling", "Win+Alt with an arrow, C or F arranges the active window", &["tile", "snap", "layout", "keyboard", "opt-in"], TOGGLE)
    },
    spec("wm.gap_dip", "desktop", "Tiling gap", "", &["tile", "spacing", "margin"], slider(0.0, 32.0, 1.0, "px")),
    spec("wm.exclude_exes", "desktop", "Excluded apps", "Never styled or tiled", &["styler", "tile", "exceptions", "games"], text("game.exe, app.exe")),
    spec("hot_corners.enabled", "desktop", "Hot corners", "Run an action by pushing the pointer into a screen corner", &["edge", "mouse", "opt-in"], TOGGLE),
    spec("hot_corners.top_left", "desktop", "Top-left corner", "", &["edge", "hot corner", "action"], select(CORNERS)),
    spec("hot_corners.top_right", "desktop", "Top-right corner", "", &["edge", "hot corner", "action"], select(CORNERS)),
    spec("hot_corners.bottom_left", "desktop", "Bottom-left corner", "", &["edge", "hot corner", "action"], select(CORNERS)),
    spec("hot_corners.bottom_right", "desktop", "Bottom-right corner", "", &["edge", "hot corner", "action"], select(CORNERS)),
    // ---- Spotlight & files ----
    spec(
        "launcher_widgets.enabled",
        "launcher",
        "Spotlight widgets",
        "Show a compact row of glanceable cards in empty Spotlight",
        &["widgets", "spotlight", "schedule", "media", "focus", "ai", "cards"],
        TOGGLE,
    ),
    spec(
        "files.reindex",
        "launcher",
        "Native file index",
        "Fast local filename index replacing external search tools",
        &["file", "search", "index", "rebuild", "drives", "spotlight"],
        action("Rebuild index"),
    ),
    spec("launcher_hotkey", "launcher", "Spotlight hotkey", "", &["shortcut", "keyboard", "search"], text("Alt+Space")),
    spec("lens_hotkey", "launcher", "Screen Lens hotkey", "", &["shortcut", "screen search", "keyboard", "ocr"], text("Win+Alt+Q")),
    spec("lens_auto_search", "launcher", "Search after selecting", "Screen Lens searches the web as soon as you select an area", &["lens", "screen search", "image", "automatic"], TOGGLE),
    spec("launcher_web.fx_enabled", "launcher", "Currency conversion", "Amounts and currencies you type are sent to Google", &["google", "web", "privacy", "exchange", "rate", "fx"], TOGGLE),
    spec("launcher_web.translate_enabled", "launcher", "Translation", "Text you translate is sent to Google", &["google", "web", "privacy", "language"], TOGGLE),
    spec("launcher.quicklinks", "launcher", "Quicklinks", "Web searches run with @keyword", &["web", "url", "search"], action("Edit in config")),
    spec("launcher.snippets", "launcher", "Snippets", "Text copied with ;keyword", &["text", "template"], action("Edit in config")),
    spec("preferred_terminal", "launcher", "Terminal", "", &["executable", "path", "console", "shell", "wt"], text("wt.exe")),
    spec("preferred_file_manager", "launcher", "File manager", "", &["executable", "path", "explorer", "folder", "fpilot"], text("explorer.exe")),
    // ---- Appearance ----
    spec("theme", "appearance", "Theme", "Color palette for every surface", &["color", "palette", "dark", "accent"], select(THEMES)),
    spec("appearance.surface_style", "appearance", "Surface style", "", &["material", "glass", "oled", "matte", "elevated", "blur"], select(SURFACES)),
    spec("opacity", "appearance", "Opacity", "", &["transparency", "alpha", "bar"], slider(0.5, 1.0, 0.01, "")),
    spec("typography.ui_scale", "appearance", "UI scale", "", &["zoom", "text", "controls", "size", "dpi"], slider(0.85, 1.35, 0.05, "x")),
    spec("typography.base_font_size", "appearance", "Base font size", "", &["text", "panels", "typography"], slider(11.0, 18.0, 0.5, "px")),
    spec("typography.bar_font_size", "appearance", "Bar font size", "", &["text", "typography"], slider(10.5, 16.0, 0.5, "px")),
    spec("typography.weight", "appearance", "Font weight", "", &["bold", "light", "typography"], slider(300.0, 700.0, 100.0, "")),
    spec("appearance.corner_radius", "appearance", "Corner radius", "", &["round", "panels", "cards", "border"], slider(0.0, 16.0, 1.0, "px")),
    spec("appearance.pill_radius", "appearance", "Pill radius", "", &["round", "controls", "border"], slider(0.0, 14.0, 1.0, "px")),
    spec("bar_height", "appearance", "Bar height", "", &["size", "thickness"], slider(24.0, 56.0, 1.0, "px")),
    spec("appearance.bar_padding_h", "appearance", "Bar padding", "", &["margin", "spacing"], slider(4.0, 18.0, 1.0, "px")),
    spec("appearance.bar_gap", "appearance", "Bar gap", "", &["pills", "spacing"], slider(2.0, 14.0, 1.0, "px")),
    spec("appearance.border_width", "appearance", "Border width", "", &["thickness", "outline", "stroke"], slider(0.0, 2.0, 0.5, "px")),
    spec("appearance.shadow_strength", "appearance", "Shadow strength", "", &["depth", "elevation"], slider(0.0, 1.5, 0.1, "x")),
    spec("animations_enabled", "appearance", "Animations", "", &["hover", "island", "motion", "reduce"], TOGGLE),
    // ---- Gaming, AI & system ----
    spec("gaming.rtss_exe", "gaming", "RTSS", "", &["rivatuner", "statistics server", "path", "fps", "cap"], text("RTSS.exe")),
    spec("gaming.auto_cap_margin_hz", "gaming", "Auto cap margin", "Hz kept below the refresh rate", &["fps", "refresh", "vrr"], slider(0.0, 10.0, 1.0, " Hz")),
    spec("gaming.extra_game_dirs", "gaming", "Extra game folders", "Scanned for direct-launch games (right-click a game in the Gaming flyout to toggle direct launch)", &["library", "directory", "steam", "epic", "direct"], action("Manage folders")),
    spec("ai.auto_discover_t3", "gaming", "Discover T3 Code caches", "Combine T3 provider caches with local Claude and Codex CLI logins", &["ai", "claude", "codex", "chatgpt", "t3", "quota", "usage"], TOGGLE),
    spec("ai.edit_accounts", "gaming", "AI accounts", "Configure extra OAuth or JSON endpoints in ai_accounts.toml", &["ai", "claude", "codex", "usage", "quota", "accounts"], action("Edit accounts")),
    spec("ai.refresh", "gaming", "Refresh AI usage", "Poll connected AI accounts immediately", &["ai", "usage", "refresh", "quota"], action("Refresh now")),
    spec("obs.overlay_enabled", "gaming", "Input overlay", "On-screen keyboard and mouse display", &["obs", "keys", "hud", "mouse"], TOGGLE),
    spec("obs.auto_read_ws_config", "gaming", "Read OBS WebSocket config", "Use the port and password stored by OBS", &["websocket", "password"], TOGGLE),
    spec("obs.host", "gaming", "OBS WebSocket host", "", &["websocket", "server"], text("127.0.0.1")),
    spec("obs.port", "gaming", "OBS WebSocket port", "", &["websocket", "server"], text("4455")),
    spec("media.discord_limit_mb", "gaming", "Discord upload limit", "Target size for compressed clips", &["compress", "size", "nitro", "media"], select(DISCORD)),
    spec("media.watch_downloads", "gaming", "Watch Downloads", "List new media from your Downloads folder", &["folder", "media"], TOGGLE),
    spec("media.watch_obs", "gaming", "Watch OBS recordings", "List new OBS recordings and replays", &["folder", "video", "media"], TOGGLE),
    spec("media.replay_toast_enabled", "gaming", "Replay toast", "Show a toast when a replay is saved", &["notification", "clip", "media"], TOGGLE),
    spec("media.replay_toast_secs", "gaming", "Replay toast duration", "", &["notification", "seconds", "media"], slider(2.0, 15.0, 1.0, "s")),
    spec("media.clipboard_max_items", "gaming", "Clipboard items", "", &["history", "entries", "limit"], slider(10.0, 200.0, 5.0, "")),
    spec("media.clipboard_max_ram_mb", "gaming", "Clipboard memory", "", &["history", "limit", "ram"], slider(8.0, 128.0, 4.0, " MB")),
    // Windows Settings deep links (`ms-settings:`) instead of cloned OS pages.
    spec("win.display", "gaming", "Display settings", "Resolution, refresh rate, HDR and scaling in Windows", &["windows", "monitor", "resolution", "refresh", "scale", "dpi"], action("Open")),
    spec("win.sound", "gaming", "Sound settings", "Audio devices and advanced mixer in Windows", &["windows", "audio", "speakers", "microphone", "volume"], action("Open")),
    spec("win.network", "gaming", "Network & Wi-Fi", "Connections, proxy and Ethernet in Windows", &["windows", "wifi", "wi-fi", "ethernet", "vpn", "internet"], action("Open")),
    spec("win.bluetooth", "gaming", "Bluetooth & devices", "Pair headphones and peripherals in Windows", &["windows", "bluetooth", "pair", "headphones"], action("Open")),
    spec("win.startup", "gaming", "Startup apps", "Manage apps that launch at Windows sign-in", &["windows", "startup", "autostart", "boot", "login"], action("Open")),
    spec("win.defaults", "gaming", "Default apps", "File associations and default handlers in Windows", &["windows", "default apps", "associations", "open with", "photos"], action("Open")),
    spec("win.power", "gaming", "Power & sleep", "Sleep timers, battery and power mode in Windows", &["windows", "power", "battery", "sleep", "storage"], action("Open")),
    spec("advanced.open_config", "gaming", "Config file", "", &["edit", "text", "toml", "file", "advanced"], action("Open in editor")),
    spec("advanced.reimport", "gaming", "Legacy config", "Replaces your current settings", &["import", "migrate", "toml", "advanced"], action("Import again")),
];

pub fn index_of(id: &str) -> Option<usize> {
    SPECS.iter().position(|s| s.id == id)
}

/// Specs matching every whitespace-separated term in title, description, keywords or section.
pub fn filter_specs(query: &str) -> Vec<&'static SettingSpec> {
    let query = query.to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    SPECS
        .iter()
        .filter(|s| {
            let label = section_index(s.section).map_or("", |i| SECTIONS[i].label);
            let hay = [s.title, s.description, s.section, label, &s.keywords.join(" ")].join(" ").to_lowercase();
            terms.iter().all(|t| hay.contains(t))
        })
        .collect()
}

fn choice<T: PartialEq>(choices: Choices, values: &[T], v: &T) -> SettingValue {
    let key = values.iter().position(|x| x == v).and_then(|i| choices.get(i)).map_or("", |c| c.0);
    SettingValue::Choice(key.into())
}

fn assign<T: Copy>(choices: Choices, values: &[T], key: &SettingValue, out: &mut T) -> bool {
    let SettingValue::Choice(key) = key else { return false };
    let Some(v) = choices.iter().position(|c| c.0 == key).and_then(|i| values.get(i)) else { return false };
    *out = *v;
    true
}

/// Current value of a setting; `None` for pure actions.
pub fn get(cfg: &Config, id: &str) -> Option<SettingValue> {
    use SettingValue::{Bool, Float, Int, Text};
    Some(match id {
        "theme" => choice(THEMES, ThemeName::all(), &cfg.theme),
        "appearance.surface_style" => choice(SURFACES, SURFACE_VALUES, &cfg.appearance.surface_style),
        "opacity" => Float(cfg.opacity),
        "typography.ui_scale" => Float(cfg.typography.ui_scale),
        "typography.base_font_size" => Float(cfg.typography.base_font_size),
        "typography.bar_font_size" => Float(cfg.typography.bar_font_size),
        "typography.weight" => Int(DesignTokens::snap_weight(cfg.typography.weight).into()),
        "appearance.corner_radius" => Float(cfg.appearance.corner_radius),
        "appearance.pill_radius" => Float(cfg.appearance.pill_radius),
        "bar_height" => Int(cfg.bar_height.into()),
        "appearance.bar_padding_h" => Float(cfg.appearance.bar_padding_h),
        "appearance.bar_gap" => Float(cfg.appearance.bar_gap),
        "appearance.border_width" => Float(cfg.appearance.border_width),
        "appearance.shadow_strength" => Float(cfg.appearance.shadow_strength),
        "animations_enabled" => Bool(cfg.animations_enabled),
        "edge" => choice(EDGES, EDGE_VALUES, &cfg.edge),
        "bar.quick_action" => SettingValue::Choice(cfg.bar_layout.quick_action.key().into()),
        "bar.layout_preset" => SettingValue::Choice(layout_preset(&cfg.bar_layout).into()),
        "show_seconds" => Bool(cfg.show_seconds),
        "launcher_widgets.enabled" => Bool(cfg.launcher_widgets.enabled),
        "launcher_hotkey" => Text(cfg.launcher_hotkey.clone()),
        "lens_hotkey" => Text(cfg.lens_hotkey.clone()),
        "lens_auto_search" => Bool(cfg.lens_auto_search),
        "preferred_terminal" => Text(cfg.preferred_terminal.clone()),
        "preferred_file_manager" => Text(cfg.preferred_file_manager.clone()),
        "launcher_web.fx_enabled" => Bool(cfg.launcher_web.fx_enabled),
        "launcher_web.translate_enabled" => Bool(cfg.launcher_web.translate_enabled),
        "media.discord_limit_mb" => choice(DISCORD, DISCORD_VALUES, &cfg.media.discord_limit_mb),
        "media.watch_downloads" => Bool(cfg.media.watch_downloads),
        "media.watch_obs" => Bool(cfg.media.watch_obs),
        "media.replay_toast_enabled" => Bool(cfg.media.replay_toast_enabled),
        "media.replay_toast_secs" => Int(cfg.media.replay_toast_secs.into()),
        "media.clipboard_max_items" => Int(cfg.media.clipboard_max_items as i64),
        "media.clipboard_max_ram_mb" => Int(cfg.media.clipboard_max_ram_mb as i64),
        "gaming.rtss_exe" => Text(cfg.gaming.rtss_exe.clone()),
        "gaming.auto_cap_margin_hz" => Int(cfg.gaming.auto_cap_margin_hz.into()),
        "ai.auto_discover_t3" => Bool(cfg.auto_discover_t3_caches),
        "obs.host" => Text(cfg.obs.host.clone()),
        "obs.port" => Text(cfg.obs.port.to_string()),
        "obs.auto_read_ws_config" => Bool(cfg.obs.auto_read_ws_config),
        "obs.overlay_enabled" => Bool(cfg.obs.overlay_enabled),
        "desktop.taskbar_mode" => choice(TASKBAR, TASKBAR_VALUES, &cfg.desktop.taskbar_mode),
        "replace_win_key" => Bool(cfg.replace_win_key),
        "desktop.replace_win_s" => Bool(cfg.desktop.replace_win_s),
        "desktop.win_n_button" => Bool(cfg.desktop.win_n_button),
        "desktop.shell_chords" => Bool(cfg.desktop.shell_chords),
        "desktop.hide_desktop_icons" => Bool(cfg.desktop.hide_desktop_icons),
        "desktop.replace_osd" => Bool(cfg.desktop.replace_osd),
        "desktop.pass_media_keys" => Bool(cfg.desktop.pass_media_keys),
        "hot_corners.enabled" => Bool(cfg.hot_corners.enabled),
        "hot_corners.top_left" => choice(CORNERS, CORNER_VALUES, &cfg.hot_corners.top_left),
        "hot_corners.top_right" => choice(CORNERS, CORNER_VALUES, &cfg.hot_corners.top_right),
        "hot_corners.bottom_left" => choice(CORNERS, CORNER_VALUES, &cfg.hot_corners.bottom_left),
        "hot_corners.bottom_right" => choice(CORNERS, CORNER_VALUES, &cfg.hot_corners.bottom_right),
        "dock.enabled" => Bool(cfg.dock.enabled),
        "dock.auto_hide" => Bool(cfg.dock.auto_hide),
        "dock.pure_macos" => Bool(cfg.dock.pure_macos),
        "dock.show_labels" => Bool(cfg.dock.show_labels),
        "dock.multi_monitor" => Bool(cfg.dock.multi_monitor),
        "dock.position" => choice(DOCK_POS, DOCK_POS_VALUES, &cfg.dock.position),
        "dock.hotkey" => Text(cfg.dock.hotkey.clone()),
        "dock.icon_size" => choice(DOCK_ICONS, DOCK_ICON_VALUES, &dock_icon_step(cfg.dock.icon_size)),
        "dock.stacks" => Bool(cfg.dock.stacks),
        "dock.trash" => Bool(cfg.dock.trash),
        "shell.hard_lock" => Bool(cfg.shell.hard_lock),
        "shell.freeze_start" => Bool(cfg.shell.freeze_start),
        "shell.freeze_search" => Bool(cfg.shell.freeze_search),
        "shell.freeze_widgets" => Bool(cfg.shell.freeze_widgets),
        "apps.settings_win_i" => Bool(cfg.apps.settings_win_i),
        "apps.files_win_e" => Bool(cfg.apps.files_win_e),
        "apps.files_internal" => Bool(cfg.apps.files_internal),
        "wm.enabled" => Bool(cfg.wm.enabled),
        "wm.focus_border" => Bool(cfg.wm.focus_border),
        "wm.caption_tint" => Bool(cfg.wm.caption_tint),
        "wm.corners" => choice(WM_CORNERS, WM_CORNER_VALUES, &cfg.wm.corners),
        "wm.dark_titlebars" => Bool(cfg.wm.dark_titlebars),
        "wm.tiling_chords" => Bool(cfg.wm.tiling_chords),
        "wm.gap_dip" => Int(cfg.wm.gap_dip.into()),
        "wm.exclude_exes" => Text(cfg.wm.exclude_exes.join(", ")),
        _ => return None,
    })
}

/// Which layout preset `layout` matches: `"minimal"`, `"telemetry"` or `"custom"`. Module lists
/// compare exactly; the center action choice is not part of a layout.
pub fn layout_preset(layout: &BarLayoutConfig) -> &'static str {
    if layout.modules == BarLayoutConfig::v51_default().modules {
        "minimal"
    } else if layout.modules == BarLayoutConfig::telemetry().modules {
        "telemetry"
    } else {
        "custom"
    }
}

/// Applies a layout preset's modules (keeping the center action); `custom` is never applied.
pub fn apply_layout_preset(layout: &mut BarLayoutConfig, key: &str) -> bool {
    let next = match key {
        "minimal" => BarLayoutConfig::v51_default(),
        "telemetry" => BarLayoutConfig::telemetry(),
        _ => return false,
    };
    if layout.modules == next.modules {
        return false;
    }
    layout.modules = next.modules;
    layout.version = next.version;
    true
}

/// Nearest step of the Dock icon grid (older configs store e.g. 44).
fn dock_icon_step(size: f32) -> f32 {
    DOCK_ICON_VALUES.iter().copied().fold(DOCK_ICON_VALUES[1], |best, v| if (v - size).abs() < (best - size).abs() { v } else { best })
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Why a setting has no effect right now; `None` when it does.
pub fn hidden_note(cfg: &Config, id: &str) -> Option<&'static str> {
    let (effective, note) = match id {
        "hot_corners.top_left"
        | "hot_corners.top_right"
        | "hot_corners.bottom_left"
        | "hot_corners.bottom_right" => (cfg.hot_corners.enabled, "Applies when Hot corners is on"),
        "dock.auto_hide"
        | "dock.pure_macos"
        | "dock.multi_monitor"
        | "dock.position"
        | "dock.hotkey"
        | "dock.icon_size"
        | "dock.stacks"
        | "dock.trash" => (cfg.dock.enabled, "Applies when App Dock is on"),
        "dock.show_labels" => (
            cfg.dock.enabled && !cfg.dock.pure_macos,
            "Applies when App Dock is on and Pure macOS dock is off",
        ),
        "media.replay_toast_secs" => (cfg.media.replay_toast_enabled, "Applies when Replay toast is on"),
        "desktop.pass_media_keys" => (cfg.desktop.replace_osd, "Applies when Volume indicator is on"),
        // `shell_guard` only acts while Full Shell owns the taskbar and the Win key.
        "shell.hard_lock" | "shell.freeze_start" | "shell.freeze_search" | "shell.freeze_widgets" => {
            (full_shell_core(cfg), "Applies when the taskbar is replaced and Win is replaced")
        }
        "wm.focus_border" | "wm.caption_tint" | "wm.corners" | "wm.dark_titlebars" => {
            (cfg.wm.enabled, "Applies when Window styling is on")
        }
        "wm.gap_dip" => (cfg.wm.tiling_chords, "Applies when Window tiling is on"),
        "wm.exclude_exes" => (cfg.wm.enabled || cfg.wm.tiling_chords, "Applies when Window styling or tiling is on"),
        // Matches `ObsController::connect`.
        "obs.port" => {
            (!(cfg.obs.auto_read_ws_config && is_loopback(&cfg.obs.host)), "Read from the OBS config")
        }
        _ => return None,
    };
    (!effective).then_some(note)
}

/// Full Shell's prerequisites for the shell guard: Replace taskbar mode and the Win key replaced.
pub fn full_shell_core(cfg: &Config) -> bool {
    cfg.desktop.taskbar_mode == TaskbarMode::Replace && cfg.replace_win_key
}

/// `wm.enabled` turned on while every styler part is off: seeds a visible default look (focus
/// border, tinted title bars, round corners) in the same edit, so `Config::default()` stays all off.
fn seed_wm_styler(cfg: &mut Config) {
    let wm = &mut cfg.wm;
    if !wm.focus_border && !wm.caption_tint && !wm.dark_titlebars && wm.corners == WmCorners::Default {
        wm.focus_border = true;
        wm.caption_tint = true;
        wm.corners = WmCorners::Round;
    }
}

/// `wm.exclude_exes` from a comma/semicolon separated list: trimmed, lower-case, deduped.
fn parse_exes(t: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in t.split([',', ';']).map(|e| e.trim().trim_matches('"').to_lowercase()).filter(|e| !e.is_empty()) {
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

/// Whether a section shows the setting. Search ignores this.
pub fn visible(cfg: &Config, id: &str) -> bool {
    hidden_note(cfg, id).is_none()
}

/// Whether the setting still has its default value (true for pure actions).
pub fn is_default(cfg: &Config, id: &str) -> bool {
    get(cfg, id) == get(&Config::default(), id)
}

/// Restores a setting's default; returns whether `cfg` changed.
pub fn reset(cfg: &mut Config, id: &str) -> bool {
    match get(&Config::default(), id) {
        Some(v) if !is_default(cfg, id) => set(cfg, id, &v),
        _ => false,
    }
}

/// Current value as the user sees it; `None` for pure actions.
pub fn value_text(cfg: &Config, id: &str) -> Option<String> {
    let kind = &SPECS[index_of(id)?].kind;
    Some(match (get(cfg, id)?, kind) {
        (SettingValue::Bool(b), _) => if b { "On" } else { "Off" }.to_string(),
        (SettingValue::Choice(k), SettingKind::Dropdown { choices }) => {
            choices.iter().find(|c| c.0 == k).map_or(k, |c| c.1.to_string())
        }
        (SettingValue::Text(t) | SettingValue::Choice(t), _) => t,
        (v, SettingKind::Slider { step, suffix, .. }) => {
            aether_ui::widgets::format_value(number(&v)?, *step, suffix)
        }
        (v, _) => number(&v)?.to_string(),
    })
}

/// Text shown while a field is not being edited: program paths appear as the program's name.
pub fn display_text<'a>(id: &str, text: &'a str) -> &'a str {
    match id {
        "preferred_terminal" | "preferred_file_manager" | "gaming.rtss_exe" => {
            std::path::Path::new(text).file_stem().and_then(|s| s.to_str()).unwrap_or(text)
        }
        _ => text,
    }
}

/// Value as a slider position.
pub fn number(v: &SettingValue) -> Option<f32> {
    match v {
        SettingValue::Int(i) => Some(*i as f32),
        SettingValue::Float(f) => Some(*f),
        _ => None,
    }
}

/// Applies `value`, clamped to the spec's range. Returns `false` (leaving `cfg` untouched) when the
/// value has the wrong type or is not acceptable.
pub fn set(cfg: &mut Config, id: &str, value: &SettingValue) -> bool {
    let Some(spec) = index_of(id).map(|i| &SPECS[i]) else { return false };
    match (&spec.kind, value) {
        (SettingKind::Toggle, SettingValue::Bool(b)) => set_bool(cfg, id, *b),
        (SettingKind::Slider { min, max, step, .. }, v) => match number(v) {
            Some(v) if v.is_finite() => appearance::set_number(cfg, id, appearance::tidy(v.clamp(*min, *max), *step)),
            _ => false,
        },
        (SettingKind::Dropdown { .. }, v) => set_choice(cfg, id, v),
        (SettingKind::Text { .. }, SettingValue::Text(t)) => set_text(cfg, id, t.trim()),
        _ => false,
    }
}

fn set_bool(cfg: &mut Config, id: &str, b: bool) -> bool {
    if id == "wm.enabled" && b && !cfg.wm.enabled {
        seed_wm_styler(cfg);
    }
    if id == "launcher_widgets.enabled" && b && !cfg.launcher_widgets.enabled && cfg.launcher_widgets.items.is_empty() {
        cfg.launcher_widgets.items = aether_types::LauncherWidgetsConfig::default().items;
    }
    *match id {
        "animations_enabled" => &mut cfg.animations_enabled,
        "show_seconds" => &mut cfg.show_seconds,
        "launcher_widgets.enabled" => &mut cfg.launcher_widgets.enabled,
        "launcher_web.fx_enabled" => &mut cfg.launcher_web.fx_enabled,
        "launcher_web.translate_enabled" => &mut cfg.launcher_web.translate_enabled,
        "media.watch_downloads" => &mut cfg.media.watch_downloads,
        "media.watch_obs" => &mut cfg.media.watch_obs,
        "media.replay_toast_enabled" => &mut cfg.media.replay_toast_enabled,
        "lens_auto_search" => &mut cfg.lens_auto_search,
        "ai.auto_discover_t3" => &mut cfg.auto_discover_t3_caches,
        "obs.auto_read_ws_config" => &mut cfg.obs.auto_read_ws_config,
        "obs.overlay_enabled" => &mut cfg.obs.overlay_enabled,
        "replace_win_key" => &mut cfg.replace_win_key,
        "desktop.replace_win_s" => &mut cfg.desktop.replace_win_s,
        "desktop.win_n_button" => &mut cfg.desktop.win_n_button,
        "desktop.shell_chords" => &mut cfg.desktop.shell_chords,
        "desktop.hide_desktop_icons" => &mut cfg.desktop.hide_desktop_icons,
        "desktop.replace_osd" => &mut cfg.desktop.replace_osd,
        "desktop.pass_media_keys" => &mut cfg.desktop.pass_media_keys,
        "hot_corners.enabled" => &mut cfg.hot_corners.enabled,
        "dock.enabled" => &mut cfg.dock.enabled,
        "dock.auto_hide" => &mut cfg.dock.auto_hide,
        "dock.pure_macos" => &mut cfg.dock.pure_macos,
        "dock.show_labels" => &mut cfg.dock.show_labels,
        "dock.multi_monitor" => &mut cfg.dock.multi_monitor,
        "dock.stacks" => &mut cfg.dock.stacks,
        "dock.trash" => &mut cfg.dock.trash,
        "shell.hard_lock" => &mut cfg.shell.hard_lock,
        "shell.freeze_start" => &mut cfg.shell.freeze_start,
        "shell.freeze_search" => &mut cfg.shell.freeze_search,
        "shell.freeze_widgets" => &mut cfg.shell.freeze_widgets,
        "apps.settings_win_i" => &mut cfg.apps.settings_win_i,
        "apps.files_win_e" => &mut cfg.apps.files_win_e,
        "apps.files_internal" => &mut cfg.apps.files_internal,
        "wm.enabled" => &mut cfg.wm.enabled,
        "wm.focus_border" => &mut cfg.wm.focus_border,
        "wm.caption_tint" => &mut cfg.wm.caption_tint,
        "wm.dark_titlebars" => &mut cfg.wm.dark_titlebars,
        "wm.tiling_chords" => &mut cfg.wm.tiling_chords,
        _ => return false,
    } = b;
    true
}

fn set_choice(cfg: &mut Config, id: &str, v: &SettingValue) -> bool {
    let hc = &mut cfg.hot_corners;
    match id {
        "theme" => assign(THEMES, ThemeName::all(), v, &mut cfg.theme),
        "appearance.surface_style" => assign(SURFACES, SURFACE_VALUES, v, &mut cfg.appearance.surface_style),
        "edge" => assign(EDGES, EDGE_VALUES, v, &mut cfg.edge),
        "media.discord_limit_mb" => assign(DISCORD, DISCORD_VALUES, v, &mut cfg.media.discord_limit_mb),
        "desktop.taskbar_mode" => assign(TASKBAR, TASKBAR_VALUES, v, &mut cfg.desktop.taskbar_mode),
        "hot_corners.top_left" => assign(CORNERS, CORNER_VALUES, v, &mut hc.top_left),
        "hot_corners.top_right" => assign(CORNERS, CORNER_VALUES, v, &mut hc.top_right),
        "hot_corners.bottom_left" => assign(CORNERS, CORNER_VALUES, v, &mut hc.bottom_left),
        "hot_corners.bottom_right" => assign(CORNERS, CORNER_VALUES, v, &mut hc.bottom_right),
        "dock.position" => assign(DOCK_POS, DOCK_POS_VALUES, v, &mut cfg.dock.position),
        "dock.icon_size" => assign(DOCK_ICONS, DOCK_ICON_VALUES, v, &mut cfg.dock.icon_size),
        "wm.corners" => assign(WM_CORNERS, WM_CORNER_VALUES, v, &mut cfg.wm.corners),
        "bar.quick_action" => {
            let SettingValue::Choice(key) = v else { return false };
            if !QUICK.iter().any(|c| c.0 == key) {
                return false;
            }
            let next = QuickActionPref::from_key(key);
            std::mem::replace(&mut cfg.bar_layout.quick_action, next.clone()) != next
        }
        "bar.layout_preset" => match v {
            SettingValue::Choice(key) => apply_layout_preset(&mut cfg.bar_layout, key),
            _ => false,
        },
        _ => false,
    }
}

fn set_text(cfg: &mut Config, id: &str, t: &str) -> bool {
    if id == "wm.exclude_exes" {
        cfg.wm.exclude_exes = parse_exes(t);
        return true;
    }
    if t.is_empty() || (id.ends_with("hotkey") && crate::hotkeys::parse(t).is_none()) {
        return false;
    }
    let slot = match id {
        "obs.port" => {
            return match t.parse::<u16>() {
                Ok(p) if p > 0 => {
                    cfg.obs.port = p;
                    true
                }
                _ => false,
            }
        }
        "launcher_hotkey" => &mut cfg.launcher_hotkey,
        "lens_hotkey" => &mut cfg.lens_hotkey,
        "preferred_terminal" => &mut cfg.preferred_terminal,
        "preferred_file_manager" => &mut cfg.preferred_file_manager,
        "gaming.rtss_exe" => &mut cfg.gaming.rtss_exe,
        "obs.host" => &mut cfg.obs.host,
        "dock.hotkey" => &mut cfg.dock.hotkey,
        _ => return false,
    };
    *slot = t.to_string();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_title_description_keyword_and_section() {
        let ids = |q: &str| filter_specs(q).iter().map(|s| s.id).collect::<Vec<_>>();
        for (query, id) in [
            ("CORNER radius", "appearance.corner_radius"),
            ("composer", "bar.layout"),
            ("file index", "files.reindex"),
            ("compressed clips", "media.discord_limit_mb"),
            ("rivatuner", "gaming.rtss_exe"),
            ("auto search", "lens_auto_search"),
            ("recycle", "dock.trash"),
            ("macos", "dock.pure_macos"),
            ("labels", "dock.show_labels"),
            ("multi-monitor", "dock.multi_monitor"),
            ("taskbar preset", "preset.full_shell"),
            ("hide windows", "preset.full_shell"),
            ("screenshots", "bar.quick_action"),
            ("telemetry", "bar.layout_preset"),
            ("usage", "bar.clear_usage"),
            ("toml", "advanced.open_config"),
            ("claude", "ai.edit_accounts"),
            ("display", "win.display"),
        ] {
            assert!(ids(query).contains(&id), "{query} should find {id}");
        }
        for s in SECTIONS {
            let found = filter_specs(s.label);
            assert!(SPECS.iter().filter(|x| x.section == s.id).all(|x| found.iter().any(|f| f.id == x.id)));
        }
        assert_eq!(filter_specs("  ").len(), SPECS.len());
        assert!(ids("zzz-nothing").is_empty());
        assert!(ids("theme zzz").is_empty(), "every term must match");
    }

    #[test]
    fn ids_are_unique_and_six_flat_sections_populated() {
        for (i, s) in SPECS.iter().enumerate() {
            assert_eq!(index_of(s.id), Some(i), "duplicate {}", s.id);
            assert!(section_index(s.section).is_some(), "{}", s.section);
        }
        let ids: Vec<&str> = SECTIONS.iter().map(|s| s.id).collect();
        assert_eq!(ids, ["quick", "bar", "desktop", "launcher", "appearance", "gaming"]);
        assert_eq!(section_index("top_bar"), section_index("bar"));
        assert_eq!(section_index("quick_setup"), Some(0));
        assert_eq!(section_index("dock"), section_index("desktop"));
        assert_eq!(section_index("advanced"), section_index("gaming"));
        assert_eq!(section_index("system_display"), section_index("gaming"));
        assert_eq!(index_of("preset.clean_desktop"), None);
        assert_eq!(index_of("everything_exe"), None, "Voidtools Everything replaced by native file index");
        assert!(SECTIONS.iter().all(|s| SPECS.iter().any(|x| x.section == s.id)));
    }

    /// Every non-action spec must be readable, and a changed value must stick.
    #[test]
    fn every_spec_is_bound_both_ways() {
        for s in SPECS {
            let mut cfg = Config::default();
            let before = get(&cfg, s.id);
            let next = match &s.kind {
                SettingKind::Action { .. } | SettingKind::IconPicker => {
                    assert!(before.is_none(), "{}", s.id);
                    continue;
                }
                SettingKind::Toggle => {
                    let Some(SettingValue::Bool(b)) = before else { panic!("{}", s.id) };
                    SettingValue::Bool(!b)
                }
                SettingKind::Slider { min, max, .. } => {
                    let v = number(before.as_ref().unwrap()).unwrap();
                    assert!((*min..=*max).contains(&v), "default of {} outside its slider", s.id);
                    SettingValue::Float(if v == *max { *min } else { *max })
                }
                SettingKind::Dropdown { choices } => {
                    let Some(SettingValue::Choice(k)) = &before else { panic!("{}", s.id) };
                    let i = choices.iter().position(|c| c.0 == k).unwrap_or_else(|| panic!("{}", s.id));
                    SettingValue::Choice(choices[(i + 1) % choices.len()].0.into())
                }
                SettingKind::Text { .. } => SettingValue::Text(match s.id {
                    "obs.port" => "5000".into(),
                    id if id.ends_with("hotkey") => "Ctrl+Shift+F9".into(),
                    _ => "other.exe".into(),
                }),
            };
            assert!(set(&mut cfg, s.id, &next), "{}", s.id);
            let after = get(&cfg, s.id);
            assert_ne!(after, before, "{}", s.id);
            match &next {
                SettingValue::Float(f) => assert_eq!(number(&after.unwrap()), Some(*f), "{}", s.id),
                _ => assert_eq!(after, Some(next), "{}", s.id),
            }
        }
    }

    #[test]
    fn choice_tables_line_up() {
        assert_eq!(THEMES.len(), ThemeName::all().len());
        for (c, t) in THEMES.iter().zip(ThemeName::all()) {
            assert_eq!(c.1, t.label());
        }
        assert_eq!(CORNERS.len(), CORNER_VALUES.len());
        assert_eq!(DOCK_ICONS.len(), DOCK_ICON_VALUES.len());
    }

    #[test]
    fn dock_extras_and_show_desktop_are_bound() {
        let mut c = Config::default();
        assert_eq!(c.dock.icon_size, 48.0);
        assert_eq!(value_text(&c, "dock.icon_size").unwrap(), "48");
        assert!(set(&mut c, "dock.icon_size", &SettingValue::Choice("56".into())) && c.dock.icon_size == 56.0);
        c.dock.icon_size = 44.0;
        assert_eq!(get(&c, "dock.icon_size"), Some(SettingValue::Choice("48".into())));
        for id in ["dock.stacks", "dock.trash", "dock.auto_hide"] {
            assert_eq!(get(&c, id), Some(SettingValue::Bool(true)), "{id}");
            assert!(set(&mut c, id, &SettingValue::Bool(false)));
        }
        assert!(!c.dock.stacks && !c.dock.trash && !c.dock.auto_hide);
        assert!(set(&mut c, "dock.pure_macos", &SettingValue::Bool(true)) && c.dock.pure_macos);
        assert!(set(&mut c, "dock.show_labels", &SettingValue::Bool(true)) && c.dock.show_labels);
        assert!(set(&mut c, "dock.multi_monitor", &SettingValue::Bool(true)) && c.dock.multi_monitor);
        let corner = SettingValue::Choice("show_desktop".into());
        assert!(set(&mut c, "hot_corners.top_left", &corner));
        assert_eq!(c.hot_corners.top_left, CornerAction::ShowDesktop);
        assert_eq!(value_text(&c, "hot_corners.top_left").unwrap(), "Show desktop");
    }

    #[test]
    fn bad_values_are_rejected_untouched() {
        let mut cfg = Config::default();
        let t = |s: &str| SettingValue::Text(s.into());
        assert!(!set(&mut cfg, "launcher_hotkey", &t("Space")));
        assert!(!set(&mut cfg, "obs.port", &t("0")));
        assert!(!set(&mut cfg, "obs.port", &t("70000")));
        assert!(!set(&mut cfg, "obs.host", &t("  ")));
        assert!(!set(&mut cfg, "theme", &SettingValue::Choice("nope".into())));
        assert!(!set(&mut cfg, "theme", &SettingValue::Bool(true)));
        assert!(!set(&mut cfg, "opacity", &SettingValue::Float(f32::NAN)));
        assert!(!set(&mut cfg, "missing", &SettingValue::Bool(true)));
        assert_eq!(format!("{cfg:?}"), format!("{:?}", Config::default()));
    }

    #[test]
    fn rows_without_effect_are_hidden() {
        let base = Config::default();
        for (ids, enable) in [
            (
                &[
                    "hot_corners.top_left",
                    "hot_corners.top_right",
                    "hot_corners.bottom_left",
                    "hot_corners.bottom_right",
                ][..],
                "hot_corners.enabled",
            ),
            (
                &[
                    "dock.auto_hide",
                    "dock.pure_macos",
                    "dock.show_labels",
                    "dock.multi_monitor",
                    "dock.position",
                    "dock.hotkey",
                    "dock.icon_size",
                    "dock.stacks",
                    "dock.trash",
                ],
                "dock.enabled",
            ),
            (&["media.replay_toast_secs"], "media.replay_toast_enabled"),
            (&["desktop.pass_media_keys"], "desktop.replace_osd"),
        ] {
            for on in [false, true] {
                let mut c = base.clone();
                assert!(set(&mut c, enable, &SettingValue::Bool(on)));
                assert!(visible(&c, enable));
                for id in ids {
                    assert_eq!(visible(&c, id), on, "{id}");
                }
            }
        }
        // `dock.show_labels` hides when Pure macOS dock is enabled.
        let mut mac = base.clone();
        mac.dock.enabled = true;
        mac.dock.pure_macos = true;
        assert!(!visible(&mac, "dock.show_labels"));

        for (host, auto, want) in [
            ("127.0.0.1", true, false),
            ("localhost", true, false),
            ("::1", true, false),
            ("127.0.0.1", false, true),
            ("192.168.1.9", true, true),
        ] {
            let mut c = base.clone();
            c.obs.host = host.into();
            c.obs.auto_read_ws_config = auto;
            assert_eq!(visible(&c, "obs.port"), want, "{host} {auto}");
        }
        let gated = SPECS.iter().filter(|s| !visible(&base, s.id)).count();
        assert!(gated >= 10, "{gated}");
        assert!(SECTIONS.iter().all(|s| SPECS.iter().any(|x| x.section == s.id && visible(&base, x.id))));
    }

    #[test]
    fn every_value_resets_and_has_a_copyable_text() {
        for s in SPECS {
            let mut c = Config::default();
            assert!(is_default(&c, s.id) && !reset(&mut c, s.id), "{}", s.id);
            let Some(default) = get(&c, s.id) else {
                assert!(value_text(&c, s.id).is_none());
                continue;
            };
            let other = match (&s.kind, &default) {
                (SettingKind::Toggle, SettingValue::Bool(b)) => SettingValue::Bool(!b),
                (SettingKind::Slider { min, max, .. }, v) => {
                    SettingValue::Float(if number(v) == Some(*max) { *min } else { *max })
                }
                (SettingKind::Dropdown { choices }, SettingValue::Choice(k)) => {
                    let i = choices.iter().position(|c| c.0 == k).unwrap();
                    SettingValue::Choice(choices[(i + 1) % choices.len()].0.into())
                }
                _ => SettingValue::Text(match s.id {
                    "obs.port" => "5000".into(),
                    id if id.ends_with("hotkey") => "Ctrl+Shift+F9".into(),
                    _ => "other.exe".into(),
                }),
            };
            let before = value_text(&c, s.id).unwrap();
            assert!(set(&mut c, s.id, &other) && !is_default(&c, s.id), "{}", s.id);
            assert_ne!(value_text(&c, s.id).unwrap(), before, "{}", s.id);
            assert!(reset(&mut c, s.id) && is_default(&c, s.id), "{}", s.id);
        }
        let c = Config::default();
        assert_eq!(value_text(&c, "desktop.taskbar_mode").unwrap(), "Untouched");
        assert_eq!(value_text(&c, "bar_height").unwrap(), "32px");
    }

    #[test]
    fn web_lookups_disclose_where_the_query_goes() {
        for id in ["launcher_web.fx_enabled", "launcher_web.translate_enabled"] {
            let s = &SPECS[index_of(id).unwrap()];
            assert!(s.section == "launcher" && s.description.contains("Google"), "{id}");
        }
        assert_eq!(filter_specs("google").len(), 2);
    }

    #[test]
    fn dead_rows_are_gone_and_lens_auto_search_lives_in_launcher() {
        for id in ["hot_corners.mode", "media.clipboard_disk_cache", "everything_exe"] {
            assert_eq!(index_of(id), None, "{id}");
        }
        assert!(filter_specs("sentinel").is_empty() && filter_specs("disk cache").is_empty());
        let s = &SPECS[index_of("lens_auto_search").unwrap()];
        assert!(s.section == "launcher" && matches!(s.kind, SettingKind::Toggle));
        let mut cfg = Config::default();
        let was = cfg.lens_auto_search;
        assert!(set(&mut cfg, "lens_auto_search", &SettingValue::Bool(!was)));
        assert_eq!(cfg.lens_auto_search, !was);
    }

    #[test]
    fn program_paths_are_shown_by_name() {
        assert_eq!(display_text("preferred_terminal", "wt.exe"), "wt");
        assert_eq!(display_text("preferred_terminal", ""), "");
        assert_eq!(display_text("obs.host", "obs.example.com"), "obs.example.com");
    }

    #[test]
    fn first_wm_enable_seeds_a_visible_look_and_later_ones_keep_choices() {
        let mut cfg = Config::default();
        assert!(!cfg.wm.enabled && !cfg.wm.focus_border && cfg.wm.corners == WmCorners::Default);
        assert!(set(&mut cfg, "wm.enabled", &SettingValue::Bool(true)));
        assert!(cfg.wm.focus_border && cfg.wm.caption_tint && cfg.wm.corners == WmCorners::Round);
        assert!(!cfg.wm.dark_titlebars, "dark title bars stay opt-in");
        assert!(set(&mut cfg, "wm.enabled", &SettingValue::Bool(false)));
        cfg.wm.focus_border = false;
        cfg.wm.caption_tint = false;
        cfg.wm.corners = WmCorners::Square;
        assert!(set(&mut cfg, "wm.enabled", &SettingValue::Bool(true)));
        assert!(!cfg.wm.focus_border && !cfg.wm.caption_tint && cfg.wm.corners == WmCorners::Square);
        cfg.wm.enabled = false;
        assert!(hidden_note(&cfg, "wm.focus_border").is_some());
        assert!(hidden_note(&cfg, "shell.hard_lock").is_some(), "Full Shell lock needs Full Shell");
        cfg.desktop.taskbar_mode = TaskbarMode::Replace;
        cfg.replace_win_key = true;
        assert!(hidden_note(&cfg, "shell.hard_lock").is_none());
        assert!(set(&mut cfg, "wm.exclude_exes", &SettingValue::Text("Game.exe; app.exe, game.exe".into())));
        assert_eq!(cfg.wm.exclude_exes, ["game.exe", "app.exe"]);
        assert!(set(&mut cfg, "wm.exclude_exes", &SettingValue::Text(String::new())));
        assert!(cfg.wm.exclude_exes.is_empty());
    }

    #[test]
    fn launcher_widgets_enabled_round_trips_and_is_searchable() {
        let mut cfg = Config::default();
        assert_eq!(get(&cfg, "launcher_widgets.enabled"), Some(SettingValue::Bool(true)));
        assert_eq!(cfg.launcher_widgets.items.len(), 4);
        cfg.launcher_widgets.items = vec![
            aether_types::LauncherWidgetItem { id: "schedule".into(), weight: 2 },
            aether_types::LauncherWidgetItem { id: "focus".into(), weight: 1 },
        ];
        let saved = cfg.launcher_widgets.items.clone();
        assert!(set(&mut cfg, "launcher_widgets.enabled", &SettingValue::Bool(false)));
        assert_eq!(get(&cfg, "launcher_widgets.enabled"), Some(SettingValue::Bool(false)));
        assert_eq!(cfg.launcher_widgets.items, saved, "toggling off preserves saved layout");
        assert!(set(&mut cfg, "launcher_widgets.enabled", &SettingValue::Bool(true)));
        assert_eq!(get(&cfg, "launcher_widgets.enabled"), Some(SettingValue::Bool(true)));
        assert_eq!(cfg.launcher_widgets.items, saved);
        cfg.launcher_widgets.enabled = false;
        cfg.launcher_widgets.items.clear();
        assert!(set(&mut cfg, "launcher_widgets.enabled", &SettingValue::Bool(true)));
        assert_eq!(cfg.launcher_widgets.items.len(), 4);
        for q in ["widgets", "spotlight", "schedule", "media", "focus", "ai", "cards"] {
            assert!(
                filter_specs(q).iter().any(|s| s.id == "launcher_widgets.enabled"),
                "query {q:?} should find launcher_widgets.enabled"
            );
        }
    }
}
