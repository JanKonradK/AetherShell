//! Searchable catalog of every AetherShell setting and its binding onto [`Config`].

use aether_types::{
    AccentChoice, BarEdge, BarLayoutConfig, Config, CornerAction, DesignTokens, DockConfig, DockPosition, QuickActionPref, RingColors, SettingKind,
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

/// All 7 flat, non-collapsing Snow Settings sections in visual & `Ctrl+Tab` order.
pub static SECTIONS: &[Section] = &[
    section("quick", "Quick setup", "\u{E945}"),
    section("bar", "Top bar", "\u{E8A9}"),
    section("displays", "Displays", "\u{E7F8}"),
    section("desktop", "Dock & desktop", "\u{E7F4}"),
    section("launcher", "Spotlight & files", "\u{E721}"),
    section("appearance", "Appearance", "\u{E790}"),
    section("gaming", "System", "\u{E713}"),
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

macro_rules! choices {
    ($name:ident, $vals:ident: $ty:ty => [$(($k:expr, $l:expr, $v:expr)),+ $(,)?]) => {
        const $name: Choices = &[$(($k, $l)),+];
        const $vals: &[$ty] = &[$($v),+];
    };
}

const THEMES: Choices = &[
    ("slate", "Carbon Slate"),
    ("tourbillon", "Bugatti Tourbillon"),
    ("obsidian", "Obsidian"),
    ("catppuccin", "Catppuccin Mocha"),
    ("nord", "Nord"),
    ("tokyo_night", "Tokyo Night"),
    ("pure_oled", "Pure OLED"),
    ("carbon_glass", "Carbon Glass"),
    ("snow", "Snow"),
    ("glacier", "Glacier"),
    ("hearth", "Hearth"),
];
choices!(ACCENTS, ACCENT_VALUES: AccentChoice => [
    ("theme", "Theme", AccentChoice::Theme),
    ("ice", "Ice", AccentChoice::Ice),
    ("pine", "Pine", AccentChoice::Pine),
    ("ember", "Ember", AccentChoice::Ember),
    ("rose", "Rose", AccentChoice::Rose),
    ("lilac", "Lilac", AccentChoice::Lilac),
    ("frost", "Frost", AccentChoice::Frost),
    ("custom", "Custom", AccentChoice::Custom),
]);
choices!(SURFACES, SURFACE_VALUES: SurfaceStyle => [
    ("matte", "Matte", SurfaceStyle::Matte),
    ("elevated", "Elevated", SurfaceStyle::Elevated),
    ("oled", "OLED", SurfaceStyle::Oled),
    ("glass", "Glass", SurfaceStyle::Glass),
]);
choices!(EDGES, EDGE_VALUES: BarEdge => [("top", "Top", BarEdge::Top), ("bottom", "Bottom", BarEdge::Bottom)]);
/// `preferred_file_manager` keys: `auto` resolves to File Pilot when installed, else File Explorer.
const FILE_MANAGERS: Choices =
    &[("auto", "Automatic"), ("FPilot.exe", "File Pilot"), ("explorer.exe", "File Explorer")];
choices!(TASKBAR, TASKBAR_VALUES: TaskbarMode => [
    ("untouched", "Untouched", TaskbarMode::Untouched),
    ("auto_hide", "Auto-hide", TaskbarMode::AutoHide),
    ("replace", "Replace", TaskbarMode::Replace),
]);
choices!(CORNERS, CORNER_VALUES: CornerAction => [
    ("none", "None", CornerAction::None),
    ("launcher", "Launcher", CornerAction::Launcher),
    ("dock", "App Dock", CornerAction::Dock),
    ("captures", "Captures", CornerAction::Captures),
    ("gaming", "Gaming", CornerAction::Gaming),
    ("settings", "Settings", CornerAction::Settings),
    ("notification_center", "Notification center", CornerAction::NotificationCenter),
    ("lens", "Lens", CornerAction::Lens),
    ("show_desktop", "Show desktop", CornerAction::ShowDesktop),
    ("control_center", "Control Center", CornerAction::ControlCenter),
    ("today", "Today", CornerAction::Today),
    ("clipboard", "Clipboard history", CornerAction::Clipboard),
    ("window_picker", "Switch windows", CornerAction::WindowPicker),
    ("files", "Files", CornerAction::Files),
    ("app_menu", "App Menu", CornerAction::AppMenu),
    ("quick_note", "Quick note", CornerAction::QuickNote),
    ("sound", "Sound & media", CornerAction::Sound),
    ("background_apps", "Background apps", CornerAction::BackgroundApps),
    ("color_picker", "Pick a colour", CornerAction::ColorPicker),
    ("power_user_menu", "Power user menu", CornerAction::PowerUserMenu),
]);
choices!(DOCK_POS, DOCK_POS_VALUES: DockPosition => [
    ("bottom", "Bottom", DockPosition::Bottom),
    ("left", "Left", DockPosition::Left),
    ("right", "Right", DockPosition::Right),
]);
choices!(RING_COLORS, RING_COLOR_VALUES: RingColors => [
    ("google", "Google", RingColors::Google),
    ("gemini", "Gemini", RingColors::Gemini),
    ("ice", "Ice", RingColors::Ice),
]);
pub(crate) fn corner_choices() -> (&'static [CornerAction], Choices) {
    (CORNER_VALUES, CORNERS)
}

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
choices!(CLOCK_DATE, CLOCK_DATES: aether_types::ClockDate => [
    ("auto", "Auto", aether_types::ClockDate::Auto),
    ("always", "Always", aether_types::ClockDate::Always),
    ("never", "Never", aether_types::ClockDate::Never),
]);
/// Bar layout presets; `custom` is derived, never applied.
const LAYOUTS: Choices = &[("minimal", "Minimal"), ("telemetry", "Telemetry"), ("workspace", "Workspace")];
// Window styler corners (`[wm] corners`); `default` never touches a window.
choices!(WM_CORNERS, WM_CORNER_VALUES: WmCorners => [
    ("default", "Windows default", WmCorners::Default),
    ("round", "Round", WmCorners::Round),
    ("round_small", "Small round", WmCorners::RoundSmall),
    ("square", "Square", WmCorners::Square),
]);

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

const fn elevated(s: SettingSpec) -> SettingSpec {
    SettingSpec { elevated_note: ELEVATED, ..s }
}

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
    spec("preset.companion", "quick", "Companion", "Snow next to Windows; every Windows replacement off", &["preset", "default", "safe", "untouched", "restore windows"], action("Restore Windows")),
    spec("preset.gamer", "quick", "Gamer", "Gaming on the bar; nothing in Windows changes", &["preset", "games", "fps"], action("Use")),
    // ---- Top bar ----
    spec("bar.quick_action", "bar", "Center action", "", &["quick action", "screenshots", "lens", "clipboard", "most used"], select(QUICK)),
    spec("bar.layout_preset", "bar", "Layout", "", &["minimal", "telemetry", "workspace", "cpu", "custom", "preset", "switch windows", "show desktop", "quick note", "spotlight"], select(LAYOUTS)),
    spec("bar.layout", "bar", "Bar layout", "Reorder, move, hide and relabel modules", &["modules", "pills", "zone", "icon", "composer"], action("Open composer")),
    spec("bar.reset", "bar", "Reset bar layout", "", &["default", "modules", "order", "restore"], action("Reset\u{2026}")),
    spec("bar.clear_usage", "bar", "Clear usage history", "What the center action learned from your use", &["usage", "privacy", "history", "quick action"], action("Clear")),
    spec("edge", "bar", "Screen edge", "", &["position", "top", "bottom"], select(EDGES)),
    spec("clock_date", "bar", "Show date", "", &["clock", "day", "month", "calendar"], select(CLOCK_DATE)),
    spec("twelve_hour_clock", "bar", "12-hour clock", "", &["time", "am", "pm", "24-hour"], TOGGLE),
    spec("show_seconds", "bar", "Show seconds", "", &["clock", "time"], TOGGLE),
    // ---- Displays ----
    spec("display.layout", "displays", "Displays & corners", "Choose where the top bar and dock appear", &["screens", "monitor", "multi-monitor", "placement", "hot corners", "app dock", "top-left", "top-right", "bottom-left", "bottom-right", "top left", "top right", "bottom left", "bottom right"], action("Configure")),
    spec("hot_corners.dwell_ms", "displays", "Corner delay", "", &["hot corners", "dwell", "timing"], slider(0.0, 1000.0, 20.0, " ms")),
    spec("hot_corners.edge_margin_px", "displays", "Corner size", "", &["hot corners", "edge", "margin"], slider(1.0, 32.0, 1.0, " px")),
    // ---- Dock & desktop ----
    spec("dock.enabled", "desktop", "App Dock", "Floating dock for pinned and open apps", &["apps", "open windows", "taskbar", "opt-in"], TOGGLE),
    spec("dock.auto_hide", "desktop", "Auto-hide dock", "Reveal at the screen edge and hide when idle", &["dock", "hide", "edge", "reveal"], TOGGLE),
    spec("dock.lock_position", "desktop", "Lock dock position", "Keep it on this display and edge, even when it auto-hides", &["dock", "lock", "pin", "monitor", "display", "stay"], TOGGLE),
    spec("dock.pure_macos", "desktop", "Pure macOS dock", "Hide inline labels and window previews", &["dock", "macos", "apple", "minimal", "icons", "magnification"], TOGGLE),
    spec("dock.show_labels", "desktop", "Show running app labels", "Show app names under icons on the bottom edge", &["dock", "labels", "text", "open apps", "titles"], TOGGLE),
    spec("dock.multi_monitor", "desktop", "Follow the active app", "Move the dock when you switch displays", &["dock", "monitor", "display", "multi-monitor"], TOGGLE),
    spec("dock.position", "desktop", "Dock position", "", &["apps", "bottom", "left", "right"], select(DOCK_POS)),
    spec("dock.pinned_only", "desktop", "Pinned apps only", "Hide unpinned apps while keeping Recent and Trash", &["dock", "favorites", "running", "open apps"], TOGGLE),
    spec("dock.magnification_pct", "desktop", "Hover zoom", "Enlarge icons under the pointer", &["dock", "size", "magnification", "zoom"], slider(0.0, 15.0, 1.0, "%")),
    spec("dock.icon_size", "desktop", "Dock icon size", "", &["apps", "size", "large", "small"], slider(DockConfig::ICON_MIN, DockConfig::ICON_MAX, 1.0, " px")),
    spec("dock.activity", "desktop", "Show app activity", "Unread counts and a sound mark on icons", &["dock", "badges", "unread", "notifications", "audio", "mute"], TOGGLE),
    spec("dock.ring_colors", "desktop", "Active app ring", "Colours that turn slowly around the app in front", &["dock", "ring", "glow", "gemini", "google", "ice", "active", "color"], select(RING_COLORS)),
    spec("dock.stacks", "desktop", "Show folders", "Screenshots, Downloads and your own. Right-click one to add or remove it", &["dock", "apps", "folders", "recent", "stacks", "captures", "downloads", "screenshots"], TOGGLE),
    spec("dock.trash", "desktop", "Show Recycle Bin", "", &["apps", "trash", "bin", "delete"], TOGGLE),
    spec("dock.hotkey", "desktop", "Dock hotkey", "", &["shortcut", "keyboard", "apps"], text("Win+Alt+D")),
    spec("desktop.taskbar_mode", "desktop", "Windows taskbar", "", &["windows", "hide", "replace", "opt-in"], select(TASKBAR)),
    elevated(spec("replace_win_key", "desktop", "Replace Win key", "Tap Win to open the App Drawer", &["start", "keyboard", "opt-in"], TOGGLE)),
    elevated(spec("desktop.replace_win_s", "desktop", "Replace Win+S", "Open Spotlight instead of Windows Search", &["search", "keyboard", "opt-in"], TOGGLE)),
    elevated(spec("desktop.alt_tab", "desktop", "Alt+Tab", "Switch between live windows with Snow", &["switcher", "windows", "keyboard", "alt+tab", "opt-in"], TOGGLE)),
    spec("desktop.keep_in_reach", "desktop", "Keep title bars in reach", "Moves a window down when its top is under the bar or off the screen", &["windows", "title bar", "offscreen", "alt+tab"], TOGGLE),
    elevated(spec("desktop.shell_chords", "desktop", "Windows shortcuts", "Win+A, Win+N, Win+V and Win+1\u{2026}9 open Snow", &["chords", "keyboard", "win+a", "win+w", "opt-in"], TOGGLE)),
    elevated(spec("apps.settings_win_i", "desktop", "Win+I opens these Settings", "Instead of Windows Settings", &["win+i", "keyboard", "system", "opt-in"], TOGGLE)),
    spec("desktop.hide_desktop_icons", "desktop", "Hide desktop icons", "", &["icons", "desktop", "clean", "opt-in"], TOGGLE),
    elevated(spec("desktop.replace_osd", "desktop", "Volume indicator", "Volume and media keys show the Snow indicator", &["osd", "volume", "brightness", "media keys", "opt-in"], TOGGLE)),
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
    elevated(spec("wm.tiling_chords", "desktop", "Window tiling", "Win+Alt with an arrow, C or F arranges the active window", &["tile", "snap", "layout", "keyboard", "opt-in"], TOGGLE)),
    spec("wm.gap_dip", "desktop", "Tiling gap", "", &["tile", "spacing", "margin"], slider(0.0, 32.0, 1.0, "px")),
    spec("wm.exclude_exes", "desktop", "Excluded apps", "Never styled or tiled", &["styler", "tile", "exceptions", "games"], text("game.exe, app.exe")),
    spec("hot_corners.enabled", "desktop", "Enable saved corners", "Includes shared defaults. Choose individual corners in Displays", &["edge", "mouse", "opt-in"], TOGGLE),
    spec("hot_corners.top_left", "desktop", "Shared top left", "", &["edge", "hot corner", "action", "top-left"], select(CORNERS)),
    spec("hot_corners.top_right", "desktop", "Shared top right", "", &["edge", "hot corner", "action", "top-right"], select(CORNERS)),
    spec("hot_corners.bottom_left", "desktop", "Shared bottom left", "", &["edge", "hot corner", "action", "bottom-left"], select(CORNERS)),
    spec("hot_corners.bottom_right", "desktop", "Shared bottom right", "", &["edge", "hot corner", "action", "bottom-right"], select(CORNERS)),
    // ---- Spotlight & files ----
    spec("launcher_widgets.enabled", "launcher", "Spotlight widgets", "Show a compact row of glanceable cards in empty Spotlight", &["widgets", "spotlight", "media", "focus", "ai", "cards"], TOGGLE),
    spec("files.reindex", "launcher", "Native file index", "Fast local filename index replacing external search tools", &["file", "search", "index", "rebuild", "drives", "spotlight"], action("Rebuild index")),
    spec("launcher_hotkey", "launcher", "Spotlight hotkey", "", &["shortcut", "keyboard", "search"], text("Alt+Space")),
    spec("lens_hotkey", "launcher", "Screen Lens hotkey", "", &["shortcut", "screen search", "keyboard", "ocr"], text("Win+Alt+Q")),
    spec("lens_auto_search", "launcher", "Search after selecting", "Screen Lens searches the web as soon as you select an area", &["lens", "screen search", "image", "automatic"], TOGGLE),
    spec("launcher_web.fx_enabled", "launcher", "Currency conversion", "Amounts and currencies you type are sent to Google", &["google", "web", "privacy", "exchange", "rate", "fx"], TOGGLE),
    spec("launcher_web.translate_enabled", "launcher", "Translation", "Text you translate is sent to Google", &["google", "web", "privacy", "language"], TOGGLE),
    spec("launcher.quicklinks", "launcher", "Quicklinks", "Web searches run with @keyword", &["web", "url", "search"], action("Edit in config")),
    spec("launcher.snippets", "launcher", "Snippets", "Text copied with ;keyword", &["text", "template"], action("Edit in config")),
    spec("preferred_terminal", "launcher", "Terminal", "", &["executable", "path", "console", "shell", "wt"], text("wt.exe")),
    spec("preferred_file_manager", "launcher", "File manager", "Opens folders, the Recycle Bin and Reveal; Automatic picks File Pilot when installed", &["explorer", "folder", "fpilot", "file pilot", "recycle bin"], select(FILE_MANAGERS)),
    // ---- Appearance ----
    spec("theme", "appearance", "Theme", "Color palette for every surface", &["color", "palette", "dark", "light", "snow", "glacier", "hearth", "winter", "cream", "orange"], select(THEMES)),
    spec("appearance.accent", "appearance", "Accent color", "Selection, focus and primary buttons", &["accent", "color", "highlight", "tint", "personal"], select(ACCENTS)),
    spec("appearance.custom_accent", "appearance", "Custom color", "Adjusted for contrast on each theme", &["accent", "hex", "rgb", "custom color"], text(aether_types::DEFAULT_CUSTOM_ACCENT)),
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
    spec("appearance.reset", "appearance", "Reset appearance", "Theme, accent, sizes and surfaces return to defaults; you can revert for 15 seconds", &["default", "restore", "look", "colors"], action("Reset")),
    spec("appearance.winter_scene", "appearance", "Winter scenery", "Night sky and drifting snow in Hearth", &["stars", "hearth", "sky", "snowfall"], TOGGLE),
    spec("animations_enabled", "appearance", "Animations", "", &["hover", "island", "motion", "reduce"], TOGGLE),
    // ---- Gaming, AI & system ----
    spec("gaming.rtss_exe", "gaming", "RTSS", "", &["rivatuner", "statistics server", "path", "fps", "cap"], text("RTSS.exe")),
    spec("gaming.auto_cap_margin_hz", "gaming", "Auto cap margin", "Hz kept below the refresh rate", &["fps", "refresh", "vrr"], slider(0.0, 10.0, 1.0, " Hz")),
    spec("gaming.extra_game_dirs", "gaming", "Extra game folders", "Scanned for direct-launch games (right-click a game in the Gaming flyout to toggle direct launch)", &["library", "directory", "steam", "epic", "direct"], action("Manage folders")),
    spec("ai.auto_discover_t3", "gaming", "Find AI accounts", "Use local Claude and Codex logins and T3 Code caches when you refresh AI usage", &["ai", "claude", "codex", "chatgpt", "t3", "quota", "usage"], TOGGLE),
    spec("ai.edit_accounts", "gaming", "AI accounts", "Configure extra OAuth or JSON endpoints in ai_accounts.toml", &["ai", "claude", "codex", "usage", "quota", "accounts"], action("Edit accounts")),
    spec("ai.refresh", "gaming", "Refresh AI usage", "Poll connected AI accounts immediately", &["ai", "usage", "refresh", "quota"], action("Refresh now")),
    spec("media.watch_downloads", "gaming", "Watch Downloads", "List new media from your Downloads folder", &["folder", "media"], TOGGLE),
    spec("media.clipboard_max_items", "gaming", "Clipboard items", "", &["history", "entries", "limit"], slider(10.0, 200.0, 5.0, "")),
    spec("media.clipboard_max_ram_mb", "gaming", "Clipboard memory", "", &["history", "limit", "ram"], slider(8.0, 128.0, 4.0, " MB")),
    // Snow System actions.
    spec("win.picture", "gaming", "Desktop picture", "Choose an image for one or all displays", &["wallpaper", "background"], action("Choose")),
    spec("win.storage", "gaming", "Storage", "Free space on each drive", &["disk", "volume"], action("Open")),
    spec("win.about", "gaming", "About this PC", "Processor and memory", &["device", "specs"], action("Open")),
    spec("win.focus", "gaming", "Focus timer", "Open Today", &["timer", "pomodoro"], action("Open")),
    spec("win.display", "gaming", "Display settings", "Resolution and refresh rate for each screen", &["windows", "monitor", "resolution", "refresh", "scale", "dpi"], action("Open")),
    spec("win.sound", "gaming", "Sound", "Output, input and volume", &["windows", "audio", "speakers", "microphone", "volume"], action("Open")),
    spec("win.network", "gaming", "Wi-Fi & network", "Networks and VPN", &["windows", "wifi", "wi-fi", "ethernet", "vpn", "internet"], action("Open")),
    spec("win.bluetooth", "gaming", "Bluetooth", "Pair and connect devices", &["windows", "bluetooth", "pair", "headphones"], action("Open")),
    spec("win.startup", "gaming", "Startup apps", "Manage apps that launch at Windows sign-in", &["windows", "startup", "autostart", "boot", "login"], action("Open")),
    spec("win.defaults", "gaming", "Default apps", "File associations and default handlers in Windows", &["windows", "default apps", "associations", "open with", "photos"], action("Open")),
    spec("win.power", "gaming", "Power & sleep", "Screen timeout, sleep and power mode", &["windows", "power", "battery", "sleep", "storage"], action("Open")),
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

macro_rules! bool_fields {
    ($($id:literal => $($f:ident).+),+ $(,)?) => {
        fn get_bool(cfg: &Config, id: &str) -> Option<bool> {
            Some(match id { $($id => cfg.$($f).+,)+ _ => return None })
        }
        fn bool_slot<'a>(cfg: &'a mut Config, id: &str) -> Option<&'a mut bool> {
            Some(match id { $($id => &mut cfg.$($f).+,)+ _ => return None })
        }
    };
}

macro_rules! choice_fields {
    ($($id:literal => ($ch:expr, $vs:expr, $($f:ident).+)),+ $(,)?) => {
        fn get_choice(cfg: &Config, id: &str) -> Option<SettingValue> {
            Some(match id { $($id => choice($ch, $vs, &cfg.$($f).+),)+ _ => return None })
        }
        fn set_choice_mapped(cfg: &mut Config, id: &str, v: &SettingValue) -> Option<bool> {
            Some(match id { $($id => assign($ch, $vs, v, &mut cfg.$($f).+),)+ _ => return None })
        }
    };
}

macro_rules! text_fields {
    ($($id:literal => $($f:ident).+),+ $(,)?) => {
        fn get_text(cfg: &Config, id: &str) -> Option<String> {
            Some(match id { $($id => cfg.$($f).+.clone(),)+ _ => return None })
        }
        fn text_slot<'a>(cfg: &'a mut Config, id: &str) -> Option<&'a mut String> {
            Some(match id { $($id => &mut cfg.$($f).+,)+ _ => return None })
        }
    };
}

macro_rules! float_fields {
    ($($id:literal => $($f:ident).+),+ $(,)?) => {
        fn get_float(cfg: &Config, id: &str) -> Option<f32> {
            Some(match id { $($id => cfg.$($f).+,)+ _ => return None })
        }
        fn float_slot<'a>(cfg: &'a mut Config, id: &str) -> Option<&'a mut f32> {
            Some(match id { $($id => &mut cfg.$($f).+,)+ _ => return None })
        }
    };
}

bool_fields! {
    "animations_enabled" => animations_enabled,
    "appearance.winter_scene" => appearance.winter_scene,
    "show_seconds" => show_seconds,
    "twelve_hour_clock" => twelve_hour_clock,
    "launcher_widgets.enabled" => launcher_widgets.enabled,
    "launcher_web.fx_enabled" => launcher_web.fx_enabled,
    "launcher_web.translate_enabled" => launcher_web.translate_enabled,
    "media.watch_downloads" => media.watch_downloads,
    "lens_auto_search" => lens_auto_search,
    "ai.auto_discover_t3" => auto_discover_t3_caches,
    "replace_win_key" => replace_win_key,
    "desktop.replace_win_s" => desktop.replace_win_s,
    "desktop.win_n_button" => desktop.win_n_button,
    "desktop.shell_chords" => desktop.shell_chords,
    "desktop.alt_tab" => desktop.alt_tab,
    "desktop.keep_in_reach" => desktop.keep_in_reach,
    "desktop.hide_desktop_icons" => desktop.hide_desktop_icons,
    "desktop.replace_osd" => desktop.replace_osd,
    "desktop.pass_media_keys" => desktop.pass_media_keys,
    "hot_corners.enabled" => hot_corners.enabled,
    "dock.enabled" => dock.enabled,
    "dock.auto_hide" => dock.auto_hide,
    "dock.pure_macos" => dock.pure_macos,
    "dock.show_labels" => dock.show_labels,
    "dock.pinned_only" => dock.pinned_only,
    "dock.multi_monitor" => dock.multi_monitor,
    "dock.lock_position" => dock.lock_position,
    "dock.activity" => dock.activity,
    "dock.stacks" => dock.stacks,
    "dock.trash" => dock.trash,
    "shell.hard_lock" => shell.hard_lock,
    "shell.freeze_start" => shell.freeze_start,
    "shell.freeze_search" => shell.freeze_search,
    "shell.freeze_widgets" => shell.freeze_widgets,
    "apps.settings_win_i" => apps.settings_win_i,
    "wm.enabled" => wm.enabled,
    "wm.focus_border" => wm.focus_border,
    "wm.caption_tint" => wm.caption_tint,
    "wm.dark_titlebars" => wm.dark_titlebars,
    "wm.tiling_chords" => wm.tiling_chords,
}

choice_fields! {
    "theme" => (THEMES, ThemeName::all(), theme),
    "appearance.accent" => (ACCENTS, ACCENT_VALUES, appearance.accent),
    "appearance.surface_style" => (SURFACES, SURFACE_VALUES, appearance.surface_style),
    "edge" => (EDGES, EDGE_VALUES, edge),
    "clock_date" => (CLOCK_DATE, CLOCK_DATES, clock_date),
    "desktop.taskbar_mode" => (TASKBAR, TASKBAR_VALUES, desktop.taskbar_mode),
    "hot_corners.top_left" => (CORNERS, CORNER_VALUES, hot_corners.top_left),
    "hot_corners.top_right" => (CORNERS, CORNER_VALUES, hot_corners.top_right),
    "hot_corners.bottom_left" => (CORNERS, CORNER_VALUES, hot_corners.bottom_left),
    "hot_corners.bottom_right" => (CORNERS, CORNER_VALUES, hot_corners.bottom_right),
    "dock.position" => (DOCK_POS, DOCK_POS_VALUES, dock.position),
    "dock.ring_colors" => (RING_COLORS, RING_COLOR_VALUES, dock.ring_colors),
    "wm.corners" => (WM_CORNERS, WM_CORNER_VALUES, wm.corners),
}

text_fields! {
    "launcher_hotkey" => launcher_hotkey,
    "lens_hotkey" => lens_hotkey,
    "preferred_terminal" => preferred_terminal,
    "gaming.rtss_exe" => gaming.rtss_exe,
    "dock.hotkey" => dock.hotkey,
    "appearance.custom_accent" => appearance.custom_accent,
}

float_fields! {
    "opacity" => opacity,
    "typography.ui_scale" => typography.ui_scale,
    "typography.base_font_size" => typography.base_font_size,
    "typography.bar_font_size" => typography.bar_font_size,
    "appearance.bar_padding_h" => appearance.bar_padding_h,
    "appearance.bar_gap" => appearance.bar_gap,
    "appearance.border_width" => appearance.border_width,
    "appearance.shadow_strength" => appearance.shadow_strength,
}

/// Assigns an already clamped slider value.
pub(super) fn set_number(cfg: &mut Config, id: &str, v: f32) -> bool {
    if let Some(slot) = float_slot(cfg, id) {
        *slot = v;
        return true;
    }
    match id {
        "typography.weight" => cfg.typography.weight = DesignTokens::snap_weight(v as u16),
        "appearance.corner_radius" => cfg.appearance.corner_radius = v.clamp(0.0, 16.0),
        "appearance.pill_radius" => cfg.appearance.pill_radius = v.clamp(0.0, 14.0),
        "bar_height" => cfg.bar_height = (v as i32).clamp(24, 56),
        "media.clipboard_max_items" => cfg.media.clipboard_max_items = v as usize,
        "media.clipboard_max_ram_mb" => cfg.media.clipboard_max_ram_mb = v as usize,
        "gaming.auto_cap_margin_hz" => cfg.gaming.auto_cap_margin_hz = v as u32,
        "hot_corners.dwell_ms" => cfg.hot_corners.dwell_ms = v.round() as u32,
        "dock.magnification_pct" => cfg.dock.magnification_pct = v.round().clamp(0., 15.) as u8,
        "dock.icon_size" => cfg.dock.icon_size = DockConfig::clamp_icon(v),
        "hot_corners.edge_margin_px" => cfg.hot_corners.edge_margin_px = v.round() as i32,
        "wm.gap_dip" => cfg.wm.gap_dip = (v.round() as u16).min(32),
        _ => return false,
    }
    true
}

/// Current value of a setting; `None` for pure actions.
pub fn get(cfg: &Config, id: &str) -> Option<SettingValue> {
    use SettingValue::{Bool, Choice, Float, Int, Text};
    if let Some(b) = get_bool(cfg, id) {
        return Some(Bool(b));
    }
    if let Some(f) = get_float(cfg, id) {
        return Some(Float(f));
    }
    if let Some(c) = get_choice(cfg, id) {
        return Some(c);
    }
    if let Some(t) = get_text(cfg, id) {
        return Some(Text(t));
    }
    Some(match id {
        "typography.weight" => Int(DesignTokens::snap_weight(cfg.typography.weight).into()),
        "appearance.corner_radius" => Float(cfg.appearance.corner_radius),
        "appearance.pill_radius" => Float(cfg.appearance.pill_radius),
        "bar_height" => Int(cfg.bar_height.into()),
        "media.clipboard_max_items" => Int(cfg.media.clipboard_max_items as i64),
        "media.clipboard_max_ram_mb" => Int(cfg.media.clipboard_max_ram_mb as i64),
        "gaming.auto_cap_margin_hz" => Int(cfg.gaming.auto_cap_margin_hz.into()),
        "hot_corners.dwell_ms" => Int(cfg.hot_corners.dwell_ms.into()),
        "hot_corners.edge_margin_px" => Int(cfg.hot_corners.edge_margin_px.into()),
        "wm.gap_dip" => Int(cfg.wm.gap_dip.into()),
        "bar.quick_action" => Choice(cfg.bar_layout.quick_action.key().into()),
        "bar.layout_preset" => Choice(layout_preset(&cfg.bar_layout).into()),
        "dock.magnification_pct" => Int(cfg.dock.magnification_pct.min(15).into()),
        "dock.icon_size" => Float(DockConfig::clamp_icon(cfg.dock.icon_size)),
        "preferred_file_manager" => Choice(file_manager_key(&cfg.preferred_file_manager).into()),
        "wm.exclude_exes" => Text(cfg.wm.exclude_exes.join(", ")),
        _ => return None,
    })
}

/// Which layout preset `layout` matches: `"minimal"`, `"telemetry"`, `"workspace"` or `"custom"`. Module lists
/// compare exactly; the center action choice is not part of a layout.
pub fn layout_preset(layout: &BarLayoutConfig) -> &'static str {
    if layout.modules == BarLayoutConfig::v51_default().modules {
        "minimal"
    } else if layout.modules == BarLayoutConfig::telemetry().modules {
        "telemetry"
    } else if layout.modules == BarLayoutConfig::workspace().modules {
        "workspace"
    } else {
        "custom"
    }
}

/// Applies a layout preset's modules (keeping the center action); `custom` is never applied.
pub fn apply_layout_preset(layout: &mut BarLayoutConfig, key: &str) -> bool {
    let next = match key {
        "minimal" => BarLayoutConfig::v51_default(),
        "telemetry" => BarLayoutConfig::telemetry(),
        "workspace" => BarLayoutConfig::workspace(),
        _ => return false,
    };
    if layout.modules == next.modules {
        return false;
    }
    layout.modules = next.modules;
    layout.version = next.version;
    true
}

/// Why a setting has no effect right now; `None` when it does.
pub fn hidden_note(cfg: &Config, id: &str) -> Option<&'static str> {
    let (effective, note) = match id {
        "dock.multi_monitor" | "dock.position" if cfg.dock.enabled && cfg.dock.lock_position => (false, "Turn off Lock dock position first"),
        "dock.multi_monitor" if cfg.dock.enabled && cfg.dock.auto_hide => (false, "Applies when Auto-hide dock is off"),
        "dock.multi_monitor" if !cfg.dock.displays.is_empty() => (false, "Choose Automatic dock placement in Displays first"),
        "hot_corners.dwell_ms" | "hot_corners.edge_margin_px"
        | "hot_corners.top_left"
        | "hot_corners.top_right"
        | "hot_corners.bottom_left"
        | "hot_corners.bottom_right" => (cfg.hot_corners.enabled, "Applies when Hot corners is on"),
        "dock.magnification_pct" if !cfg.animations_enabled => (false, "Turn on animations in Appearance to use hover zoom"),
        "dock.auto_hide"
        | "dock.lock_position"
        | "dock.pinned_only"
        | "dock.magnification_pct"
        | "dock.pure_macos"
        | "dock.multi_monitor"
        | "dock.position"
        | "dock.hotkey"
        | "dock.icon_size"
        | "dock.activity"
        | "dock.ring_colors"
        | "dock.stacks"
        | "dock.trash" => (cfg.dock.enabled, "Applies when App Dock is on"),
        "dock.show_labels" => (
            cfg.dock.enabled && !cfg.dock.pure_macos && cfg.dock.position == DockPosition::Bottom,
            "Applies to the bottom Dock when Pure macOS dock is off",
        ),
        "desktop.pass_media_keys" => (cfg.desktop.replace_osd, "Applies when Volume indicator is on"),
        "appearance.winter_scene" => (cfg.theme == ThemeName::Hearth, "Choose Hearth to use winter scenery"),
        "appearance.custom_accent" => (cfg.appearance.accent == AccentChoice::Custom, "Applies when Accent color is Custom"),
        "appearance.reset" => (!appearance::look_is_default(cfg), "Already the default look"),
        // `shell_guard` only acts while Full Shell owns the taskbar and the Win key.
        "shell.hard_lock" | "shell.freeze_start" | "shell.freeze_search" | "shell.freeze_widgets" => {
            (full_shell_core(cfg), "Applies when the taskbar is replaced and Win is replaced")
        }
        "wm.focus_border" | "wm.caption_tint" | "wm.corners" | "wm.dark_titlebars" => {
            (cfg.wm.enabled, "Applies when Window styling is on")
        }
        "wm.gap_dip" => (cfg.wm.tiling_chords, "Applies when Window tiling is on"),
        "wm.exclude_exes" => (cfg.wm.enabled || cfg.wm.tiling_chords, "Applies when Window styling or tiling is on"),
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
        "preferred_terminal" | "gaming.rtss_exe" => {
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
    if id == "dock.lock_position" {
        cfg.dock.set_locked(b);
        return true;
    }
    let Some(slot) = bool_slot(cfg, id) else { return false };
    *slot = b;
    true
}

/// [`FILE_MANAGERS`] key of a `preferred_file_manager` value (by file name, any case); `""` for
/// another program set in `config.v3.toml`.
fn file_manager_key(value: &str) -> &'static str {
    let v = value.trim().trim_matches('"');
    let name = std::path::Path::new(v).file_name().and_then(|n| n.to_str()).unwrap_or(v).to_ascii_lowercase();
    match name.as_str() {
        "" | "auto" => "auto",
        "fpilot.exe" | "fpilot" => "FPilot.exe",
        "explorer.exe" | "explorer" => "explorer.exe",
        _ => "",
    }
}

fn set_choice(cfg: &mut Config, id: &str, v: &SettingValue) -> bool {
    if let Some(ok) = set_choice_mapped(cfg, id, v) {
        return ok;
    }
    match id {
        "preferred_file_manager" => {
            let SettingValue::Choice(key) = v else { return false };
            if !FILE_MANAGERS.iter().any(|c| c.0 == key) || file_manager_key(&cfg.preferred_file_manager) == key {
                return false;
            }
            cfg.preferred_file_manager = key.clone();
            true
        }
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
    if id == "appearance.custom_accent" {
        let Some(rgb) = aether_types::parse_hex_rgb(t) else { return false };
        cfg.appearance.custom_accent = aether_types::format_hex_rgb(rgb);
        return true;
    }
    if id == "wm.exclude_exes" {
        cfg.wm.exclude_exes = parse_exes(t);
        return true;
    }
    if t.is_empty() || (id.ends_with("hotkey") && crate::hotkeys::parse(t).is_none()) {
        return false;
    }
    let Some(slot) = text_slot(cfg, id) else { return false };
    *slot = t.to_string();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_invariants_search_sections_and_defaults() {
        let ids = |q: &str| filter_specs(q).iter().map(|s| s.id).collect::<Vec<_>>();
        for (query, id) in [
            ("CORNER radius", "appearance.corner_radius"), ("composer", "bar.layout"),
            ("file index", "files.reindex"), ("file pilot", "preferred_file_manager"),
            ("rivatuner", "gaming.rtss_exe"), ("auto search", "lens_auto_search"),
            ("recycle", "dock.trash"), ("macos", "dock.pure_macos"),
            ("labels", "dock.show_labels"), ("badges", "dock.activity"), ("multi-monitor", "dock.multi_monitor"),
            ("taskbar preset", "preset.full_shell"), ("hide windows", "preset.full_shell"),
            ("screenshots", "bar.quick_action"), ("telemetry", "bar.layout_preset"),
            ("usage", "bar.clear_usage"), ("toml", "advanced.open_config"),
            ("claude", "ai.edit_accounts"), ("display", "win.display"),
        ] {
            assert!(ids(query).contains(&id), "{query} should find {id}");
        }
        for s in SECTIONS {
            let found = filter_specs(s.label);
            assert!(SPECS.iter().filter(|x| x.section == s.id).all(|x| found.iter().any(|f| f.id == x.id)));
        }
        assert_eq!(filter_specs("  ").len(), SPECS.len());
        assert!(ids("zzz-nothing").is_empty() && ids("theme zzz").is_empty());

        for (i, s) in SPECS.iter().enumerate() {
            assert_eq!(index_of(s.id), Some(i), "duplicate {}", s.id);
            assert!(section_index(s.section).is_some(), "{}", s.section);
        }
        assert_eq!(SECTIONS.iter().map(|s| s.id).collect::<Vec<_>>(), ["quick", "bar", "displays", "desktop", "launcher", "appearance", "gaming"]);
        for (alias, canon) in [("top_bar", "bar"), ("quick_setup", "quick"), ("dock", "desktop"), ("advanced", "gaming"), ("system_display", "gaming")] {
            assert_eq!(section_index(alias), section_index(canon), "{alias}");
        }
        for gone in ["preset.clean_desktop", "hot_corners.mode", "media.clipboard_disk_cache", "everything_exe"] {
            assert_eq!(index_of(gone), None, "{gone}");
        }
        assert!(filter_specs("sentinel").is_empty() && filter_specs("disk cache").is_empty());
        assert!(SECTIONS.iter().all(|s| SPECS.iter().any(|x| x.section == s.id)));
        assert_eq!(THEMES.len(), ThemeName::all().len());
        assert!(ACCENTS.iter().zip(ACCENT_VALUES).all(|(c, a)| (c.0, c.1) == (a.key(), a.label())) && ACCENT_VALUES == AccentChoice::ALL);
        assert!(THEMES.iter().zip(ThemeName::all()).all(|(c, t)| c.1 == t.label()));
        assert_eq!(CORNERS.len(), CORNER_VALUES.len());
        for id in ["launcher_web.fx_enabled", "launcher_web.translate_enabled"] {
            let s = &SPECS[index_of(id).unwrap()];
            assert!(s.section == "launcher" && s.description.contains("Google"), "{id}");
        }
        assert_eq!(filter_specs("google").len(), 3, "two web searches and the ring colours");
        assert_eq!(display_text("preferred_terminal", "wt.exe"), "wt");
        assert_eq!(display_text("preferred_terminal", ""), "");
        assert_eq!(display_text("gaming.rtss_exe", r"C:\RTSS\RTSS.exe"), "RTSS");
        assert_eq!(get(&Config::default(), "preferred_file_manager"), Some(SettingValue::Choice("auto".into())));
        for (raw, key) in [("", "auto"), (r"C:\Tools\FPilot.exe", "FPilot.exe"), ("EXPLORER.EXE", "explorer.exe"), ("other.exe", "")] {
            assert_eq!(file_manager_key(raw), key, "{raw}");
        }

        // OS replacements are OFF by default.
        let def = Config::default();
        assert_eq!(def.desktop.taskbar_mode, TaskbarMode::Untouched);
        for id in [
            "replace_win_key", "desktop.replace_win_s", "desktop.win_n_button", "dock.enabled",
            "hot_corners.enabled", "shell.hard_lock", "shell.freeze_start", "shell.freeze_search",
            "shell.freeze_widgets", "wm.enabled", "wm.tiling_chords", "apps.settings_win_i",
        ] {
            assert_eq!(get(&def, id), Some(SettingValue::Bool(false)), "{id} must default off");
        }
    }

    #[test]
    fn every_spec_round_trips_resets_formats_and_rejects_bad_values() {
        for s in SPECS {
            let mut cfg = Config::default();
            assert!(is_default(&cfg, s.id) && !reset(&mut cfg, s.id), "{}", s.id);
            let before = get(&cfg, s.id);
            let next = match &s.kind {
                SettingKind::Action { .. } | SettingKind::IconPicker => {
                    assert!(before.is_none() && value_text(&cfg, s.id).is_none(), "{}", s.id);
                    continue;
                }
                SettingKind::Toggle => SettingValue::Bool(!matches!(before, Some(SettingValue::Bool(true)))),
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
                    id if id.ends_with("hotkey") => "Ctrl+Shift+F9".into(),
                    "appearance.custom_accent" => "#E0457B".into(),
                    _ => "other.exe".into(),
                }),
            };
            let before_txt = value_text(&cfg, s.id).unwrap();
            assert!(set(&mut cfg, s.id, &next) && !is_default(&cfg, s.id), "{}", s.id);
            let after = get(&cfg, s.id);
            assert_ne!(after, before, "{}", s.id);
            assert_ne!(value_text(&cfg, s.id).unwrap(), before_txt, "{}", s.id);
            match &next {
                SettingValue::Float(f) => assert_eq!(number(&after.unwrap()), Some(*f), "{}", s.id),
                _ => assert_eq!(after, Some(next), "{}", s.id),
            }
            assert!(reset(&mut cfg, s.id) && is_default(&cfg, s.id), "{}", s.id);
        }
        let mut cfg = Config::default();
        assert_eq!((value_text(&cfg, "desktop.taskbar_mode").unwrap(), value_text(&cfg, "bar_height").unwrap()), ("Untouched".into(), "32px".into()));
        for (id, val) in [
            ("launcher_hotkey", SettingValue::Text("Space".into())), ("preferred_terminal", SettingValue::Text("  ".into())),
            ("preferred_file_manager", SettingValue::Choice("nautilus".into())),
            ("theme", SettingValue::Choice("nope".into())), ("theme", SettingValue::Bool(true)),
            ("appearance.accent", SettingValue::Choice("neon".into())),
            ("appearance.custom_accent", SettingValue::Text("blue".into())), ("appearance.custom_accent", SettingValue::Text("#12345".into())),
            ("opacity", SettingValue::Float(f32::NAN)), ("missing", SettingValue::Bool(true)),
        ] {
            assert!(!set(&mut cfg, id, &val), "{id} {val:?}");
        }
        assert_eq!(format!("{cfg:?}"), format!("{:?}", Config::default()));
    }

    #[test]
    fn dock_wm_widgets_and_visibility_gates_behave_as_specified() {
        let mut c = Config::default();
        assert_eq!(get(&c, "dock.magnification_pct"), Some(SettingValue::Int(15)));
        assert!(set_number(&mut c, "dock.magnification_pct", 7.0));
        assert_eq!(get(&c, "dock.magnification_pct"), Some(SettingValue::Int(7)));
        assert_eq!((c.dock.icon_size, value_text(&c, "dock.icon_size").unwrap()), (48.0, "48 px".into()));
        for (v, want) in [(20.0, 20.0), (37.0, 37.0), (60.0, 60.0), (5.0, 20.0), (99.0, 60.0)] {
            assert!(set(&mut c, "dock.icon_size", &SettingValue::Float(v)) && c.dock.icon_size == want);
            assert_eq!(get(&c, "dock.icon_size"), Some(SettingValue::Float(want)));
        }
        for id in ["dock.stacks", "dock.auto_hide"] {
            assert!(get(&c, id) == Some(SettingValue::Bool(true)) && set(&mut c, id, &SettingValue::Bool(false)));
        }
        assert!(!c.dock.stacks && !c.dock.auto_hide);
        for id in ["dock.trash", "dock.pure_macos", "dock.show_labels", "dock.multi_monitor", "dock.pinned_only"] {
            assert!(set(&mut c, id, &SettingValue::Bool(true)));
        }
        assert!(c.dock.trash && c.dock.pure_macos && c.dock.show_labels && c.dock.multi_monitor && c.dock.pinned_only);
        assert!(set(&mut c, "hot_corners.top_left", &SettingValue::Choice("show_desktop".into())));
        assert_eq!((c.hot_corners.top_left, value_text(&c, "hot_corners.top_left").unwrap()), (CornerAction::ShowDesktop, "Show desktop".into()));

        // Visibility gates.
        let base = Config::default();
        for (ids, enable) in [
            (&["hot_corners.top_left", "hot_corners.top_right", "hot_corners.bottom_left", "hot_corners.bottom_right"][..], "hot_corners.enabled"),
            (&["dock.auto_hide", "dock.lock_position", "dock.pure_macos", "dock.show_labels", "dock.position", "dock.hotkey", "dock.icon_size", "dock.stacks", "dock.trash"], "dock.enabled"),
            (&["desktop.pass_media_keys"], "desktop.replace_osd"),
        ] {
            for on in [false, true] {
                let mut cfg = base.clone();
                assert!(set(&mut cfg, enable, &SettingValue::Bool(on)) && visible(&cfg, enable));
                assert!(ids.iter().all(|id| visible(&cfg, id) == on), "{enable}={on}");
            }
        }
        let mut pin = base.clone();
        pin.dock.enabled = true;
        assert!(!visible(&pin, "dock.multi_monitor"), "focus never moves an auto-hide Dock");
        pin.dock.auto_hide = false;
        assert!(visible(&pin, "dock.multi_monitor"));
        assert!(set(&mut pin, "dock.lock_position", &SettingValue::Bool(true)) && pin.dock.lock_position);
        assert!(!visible(&pin, "dock.multi_monitor") && !visible(&pin, "dock.position") && visible(&pin, "dock.lock_position"));
        pin.dock.lock_display = "panel".into();
        assert!(set(&mut pin, "dock.lock_position", &SettingValue::Bool(false)) && pin.dock.lock_display.is_empty());
        let mut mac = base.clone();
        (mac.dock.enabled, mac.dock.pure_macos) = (true, true);
        assert!(!visible(&mac, "dock.show_labels"));
        assert!(SPECS.iter().filter(|s| !visible(&base, s.id)).count() >= 10);
        assert!(SECTIONS.iter().all(|s| SPECS.iter().any(|x| x.section == s.id && visible(&base, x.id))));

        // First wm.enabled seeds visible look; subsequent enables preserve user choices; exclude_exes dedupes.
        let mut cfg = Config::default();
        assert!(set(&mut cfg, "wm.enabled", &SettingValue::Bool(true)));
        assert!(cfg.wm.focus_border && cfg.wm.caption_tint && cfg.wm.corners == WmCorners::Round && !cfg.wm.dark_titlebars);
        assert!(set(&mut cfg, "wm.enabled", &SettingValue::Bool(false)));
        (cfg.wm.focus_border, cfg.wm.caption_tint, cfg.wm.corners) = (false, false, WmCorners::Square);
        assert!(set(&mut cfg, "wm.enabled", &SettingValue::Bool(true)));
        assert!(!cfg.wm.focus_border && !cfg.wm.caption_tint && cfg.wm.corners == WmCorners::Square);
        cfg.wm.enabled = false;
        assert!(hidden_note(&cfg, "wm.focus_border").is_some() && hidden_note(&cfg, "shell.hard_lock").is_some());
        (cfg.desktop.taskbar_mode, cfg.replace_win_key) = (TaskbarMode::Replace, true);
        assert!(hidden_note(&cfg, "shell.hard_lock").is_none());
        assert!(set(&mut cfg, "wm.exclude_exes", &SettingValue::Text("Game.exe; app.exe, game.exe".into())));
        assert_eq!(cfg.wm.exclude_exes, ["game.exe", "app.exe"]);
        assert!(set(&mut cfg, "wm.exclude_exes", &SettingValue::Text(String::new())) && cfg.wm.exclude_exes.is_empty());

        // Launcher widgets toggle preserves saved layout and reseeds when empty.
        let mut cfg = Config::default();
        assert_eq!((get(&cfg, "launcher_widgets.enabled"), cfg.launcher_widgets.items.len()), (Some(SettingValue::Bool(true)), 3));
        cfg.launcher_widgets.items = vec![
            aether_types::LauncherWidgetItem { id: "schedule".into(), weight: 2 },
            aether_types::LauncherWidgetItem { id: "focus".into(), weight: 1 },
        ];
        let saved = cfg.launcher_widgets.items.clone();
        assert!(set(&mut cfg, "launcher_widgets.enabled", &SettingValue::Bool(false)) && cfg.launcher_widgets.items == saved);
        assert!(set(&mut cfg, "launcher_widgets.enabled", &SettingValue::Bool(true)) && cfg.launcher_widgets.items == saved);
        cfg.launcher_widgets.enabled = false;
        cfg.launcher_widgets.items.clear();
        assert!(set(&mut cfg, "launcher_widgets.enabled", &SettingValue::Bool(true)) && cfg.launcher_widgets.items.len() == 3);
        assert!(["widgets", "spotlight", "media", "focus", "ai", "cards"]
            .iter()
            .all(|q| filter_specs(q).iter().any(|s| s.id == "launcher_widgets.enabled")));
    }
}
