//! Shared configuration, theme palettes, metrics, W16 hub, and launcher data models for AetherShell.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

mod palette;
mod v5;
mod v6;
pub mod v7;

pub use palette::*;
pub use v5::*;
pub use v6::*;
pub use v7::*;

/// Target monitor for docking the AetherShell passive bar and hub panels.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorTarget {
    Secondary,
    #[default]
    Primary,
    Index(usize),
    Device(String),
    /// Explicit display paths (GDI names when unavailable). Empty keeps the controller hidden.
    Selected(Vec<String>),
    /// v5.1: one bar per connected monitor (Full Shell). v5.0 builds cannot parse this value.
    #[serde(rename = "all")]
    All,
}

/// Auto keeps the existing compact clock below a 1000 DIP display width.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockDate {
    #[default]
    Auto,
    Always,
    Never,
}

/// Screen edge where the passive AppBar reserves space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarEdge {
    #[default]
    Top,
    Bottom,
}

/// Interactive dropdown hubs anchored under the passive bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubTab {
    Metrics,
    AiUsage,
    Audio,
    /// `obs` / `obs_gaming` (retired OBS hub) load as Gaming.
    #[serde(alias = "obs", alias = "obs_gaming")]
    Gaming,
    /// The Today panel (serialized `schedule` for config compatibility).
    Schedule,
    Network,
    Files,
    Captures,
    Productivity,
}

impl HubTab {
    /// The v5 hub tab that now hosts a legacy tab's content. Every variant still deserializes;
    /// quick audio/network controls moved to the Control Center, their deep views to Gaming.
    pub const fn canonical(self) -> HubTab {
        match self {
            Self::Audio | Self::Network | Self::Metrics => Self::Gaming,
            Self::Productivity => Self::Schedule,
            other => other,
        }
    }

    /// Whether this tab only survives for config/back-compat and routes elsewhere in v5.
    pub const fn is_legacy(self) -> bool {
        matches!(self, Self::Audio | Self::Network | Self::Metrics | Self::Productivity)
    }

    /// All hub tabs in navigation strip order.
    pub const ALL: &'static [HubTab] = &[
        Self::Metrics,
        Self::AiUsage,
        Self::Audio,
        Self::Gaming,
        Self::Schedule,
        Self::Network,
        Self::Files,
        Self::Captures,
        Self::Productivity,
    ];

    /// Display title for the hub pill and panel header.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Metrics => "Metrics",
            Self::AiUsage => "AI Usage",
            Self::Audio => "Audio",
            Self::Gaming => "Gaming",
            Self::Schedule => "Today",
            Self::Network => "Network",
            Self::Files => "Files",
            Self::Captures => "Captures",
            Self::Productivity => "Focus",
        }
    }
}

/// Favorite quick-jump folder displayed in the Files hub and launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FavoriteFolder {
    pub name: String,
    pub path: String,
}

/// Native file index behind Spotlight (`[file_index]`). Local only: nothing leaves the PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileIndexConfig {
    /// Extra folders to skip: absolute paths (`D:\Scratch`) or bare folder names matched at any
    /// depth (`node_modules`).
    pub exclude: Vec<String>,
    /// Skip system noise: `System Volume Information`, `$Recycle.Bin`, `$Extend`,
    /// pagefile / hiberfil / swapfile and `Windows\WinSxS` / `Windows\Installer`.
    pub skip_system_noise: bool,
    /// Also crawl removable / USB drives present at crawl time (never watched, so they stay ejectable).
    pub removable_drives: bool,
}

impl Default for FileIndexConfig {
    fn default() -> Self {
        Self { exclude: Vec::new(), skip_system_noise: true, removable_drives: true }
    }
}

/// `%USERPROFILE%`, falling back to the temp dir when neither `dirs` nor the env var resolve.
fn home_dir() -> PathBuf {
    dirs::home_dir()
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir)
}

/// Returns the default favorite folders under the current user's profile.
pub fn default_favorite_folders() -> Vec<FavoriteFolder> {
    let home = home_dir();
    vec![
        FavoriteFolder { name: "Home".into(), path: home.to_string_lossy().into_owned() },
        FavoriteFolder { name: "Downloads".into(), path: home.join("Downloads").to_string_lossy().into_owned() },
        FavoriteFolder { name: "Documents".into(), path: home.join("Documents").to_string_lossy().into_owned() },
        FavoriteFolder { name: "Desktop".into(), path: home.join("Desktop").to_string_lossy().into_owned() },
        FavoriteFolder {
            name: "Screenshots".into(),
            path: home.join("Pictures").join("Screenshots").to_string_lossy().into_owned(),
        },
    ]
}

/// Supported AI provider families.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    Claude,
    ChatGpt,
    /// Deprecated: ignored since v4.2
    Gemini,
    /// Deprecated: ignored since v4.2
    Antigravity,
    OpenCode,
    #[default]
    Custom,
}

impl AiProviderKind {
    /// Whether usage for this provider is still collected and displayed.
    pub fn is_tracked(self) -> bool {
        !matches!(self, Self::Gemini | Self::Antigravity)
    }
}

/// Where an AI account's quota metrics are fetched from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiSourceKind {
    T3Cache,
    ClaudeOAuth,
    CodexAuth,
    GeminiCli,
    #[default]
    CustomJson,
}

/// User-configured AI account quota entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiAccountConfig {
    pub label: String,
    pub provider: AiProviderKind,
    pub source: AiSourceKind,
    pub path_or_url: String,
    pub enabled: bool,
}

impl Default for AiAccountConfig {
    fn default() -> Self {
        Self {
            label: String::new(),
            provider: AiProviderKind::Custom,
            source: AiSourceKind::CustomJson,
            path_or_url: String::new(),
            enabled: true,
        }
    }
}

/// Single rate-limit window (e.g. 5h session, 7d weekly, monthly quota).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AiWindowLimit {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub used_percent: f32,
    pub window_mins: u32,
    pub resets_at_iso: Option<String>,
    pub resets_in_text: String,
}

/// Coarse classification of an AI quota window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSpan {
    FiveHour,
    Weekly,
    Other,
}

impl AiWindowLimit {
    /// Remaining capacity in percent (`100 - used`, clamped to `0..=100`).
    pub fn left_percent(&self) -> f32 {
        (100.0 - self.used_percent).clamp(0.0, 100.0)
    }

    /// Whether this window's reset timestamp is known and has already passed at `now_epoch`.
    pub fn is_expired(&self, now_epoch: i64) -> bool {
        self.resets_at_iso.as_deref().and_then(iso_to_epoch).is_some_and(|reset| reset <= now_epoch)
    }

    /// Remaining capacity at `now_epoch`; a window whose reset time has passed is full again.
    pub fn left_at(&self, now_epoch: i64) -> f32 {
        if self.is_expired(now_epoch) {
            100.0
        } else {
            self.left_percent()
        }
    }

    /// Classifies the window by unambiguous `id`, then `kind`, then `window_mins`, then generic
    /// `primary`/`secondary` fallback (so ChatGPT Free's monthly `primary` window is never
    /// misclassified as a 5-hour session).
    pub fn span(&self) -> WindowSpan {
        match self.id.as_str() {
            "five_hour" => return WindowSpan::FiveHour,
            "seven_day" => return WindowSpan::Weekly,
            _ => {}
        }
        if self.kind.eq_ignore_ascii_case("session") || self.kind.eq_ignore_ascii_case("five_hour") {
            return WindowSpan::FiveHour;
        }
        if self.kind.eq_ignore_ascii_case("weekly") || self.kind.eq_ignore_ascii_case("seven_day") {
            return WindowSpan::Weekly;
        }
        if self.kind.eq_ignore_ascii_case("monthly")
            || self.kind.eq_ignore_ascii_case("daily")
            || self.kind.eq_ignore_ascii_case("extra_usage")
            || self.kind.eq_ignore_ascii_case("code_review")
            || self.kind.eq_ignore_ascii_case("model")
        {
            return WindowSpan::Other;
        }
        if self.window_mins > 0 {
            return match self.window_mins {
                1..=720 => WindowSpan::FiveHour,
                2881..=20160 => WindowSpan::Weekly,
                _ => WindowSpan::Other,
            };
        }
        match self.id.as_str() {
            "primary" => WindowSpan::FiveHour,
            "secondary" => WindowSpan::Weekly,
            _ => WindowSpan::Other,
        }
    }
}

/// Parses an RFC 3339 / ISO 8601 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) to Unix seconds.
fn iso_to_epoch(iso: &str) -> Option<i64> {
    let s = iso.trim().as_bytes();
    if s.len() < 19 || !matches!(s[10], b'T' | b't' | b' ') {
        return None;
    }
    let num = |a: usize, b: usize| -> Option<i64> {
        std::str::from_utf8(s.get(a..b)?).ok()?.parse::<i64>().ok()
    };
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if s[4] != b'-' || s[7] != b'-' || s[13] != b':' || s[16] != b':' || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let mut i = 19;
    if s.get(i) == Some(&b'.') {
        i += 1;
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    let offset = match s.get(i) {
        None | Some(b'Z') | Some(b'z') => 0,
        Some(&sign @ (b'+' | b'-')) => {
            let (oh, om) = (num(i + 1, i + 3)?, num(i + 4, i + 6)?);
            let off = oh * 3600 + om * 60;
            if sign == b'+' { off } else { -off }
        }
        _ => return None,
    };
    // Howard Hinnant's days_from_civil.
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + sec - offset)
}

/// Aggregated usage state for a single AI account/profile.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AiAccountUsage {
    pub id: String,
    pub label: String,
    pub provider: AiProviderKind,
    pub plan_label: String,
    pub status: String,
    pub windows: Vec<AiWindowLimit>,
    pub reset_credits: u32,
    pub checked_at_iso: String,
    pub error: Option<String>,
}

impl AiAccountUsage {
    /// The primary 5-hour (session) window, if reported.
    pub fn five_hour(&self) -> Option<&AiWindowLimit> {
        self.windows
            .iter()
            .find(|w| matches!(w.id.as_str(), "five_hour" | "primary") && w.span() == WindowSpan::FiveHour)
            .or_else(|| self.windows.iter().find(|w| w.span() == WindowSpan::FiveHour))
    }

    /// The primary weekly window, if reported.
    pub fn weekly(&self) -> Option<&AiWindowLimit> {
        self.windows
            .iter()
            .find(|w| matches!(w.id.as_str(), "seven_day" | "secondary") && w.span() == WindowSpan::Weekly)
            .or_else(|| self.windows.iter().find(|w| w.span() == WindowSpan::Weekly))
    }

    /// Minimum remaining % across all non-expired windows (including model-specific, monthly, and
    /// code-review limits). Returns `None` when no live (non-expired) windows exist so callers
    /// never fabricate "100% left" from stale/reset or missing data.
    pub fn min_left(&self, now_epoch: i64) -> Option<f32> {
        self.windows
            .iter()
            .filter(|w| !w.is_expired(now_epoch))
            .map(AiWindowLimit::left_percent)
            .fold(None, |acc: Option<f32>, l| Some(acc.map_or(l, |a| a.min(l))))
    }
}

/// Complete multi-account AI usage snapshot consumed by the top bar & AI Usage hub.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AiUsageSnapshot {
    pub accounts: Vec<AiAccountUsage>,
    /// Tightest remaining % across all accounts/windows.
    pub min_left_pct: f32,
    /// `"{account} · {window}"` of the tightest window.
    pub tightest_label: String,
    /// Max over ready accounts of [`AiAccountUsage::min_left`].
    pub best_left_pct: Option<f32>,
    pub last_updated_epoch: u64,
}

/// Custom CLI toggle for any third-party VPN client.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomVpnCommand {
    pub name: String,
    pub connect_cmd: String,
    pub disconnect_cmd: String,
}

/// VPN controller configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnConfig {
    pub proton_exe: String,
    pub custom_toggles: Vec<CustomVpnCommand>,
}

impl Default for VpnConfig {
    fn default() -> Self {
        Self {
            proton_exe: r"C:\Program Files\Proton\VPN\ProtonVPN.Launcher.exe".to_string(),
            custom_toggles: Vec::new(),
        }
    }
}

/// Custom parameterized web search / quicklink triggered with `@<keyword> <query>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuicklinkConfig {
    pub keyword: String,
    pub name: String,
    pub url_template: String,
}

/// Default web quicklinks inspired by Raycast Quicklinks.
pub fn default_quicklinks() -> Vec<QuicklinkConfig> {
    [
        ("g", "Google Search", "https://www.google.com/search?q={query}"),
        ("yt", "YouTube Search", "https://www.youtube.com/results?search_query={query}"),
        ("gh", "GitHub Search", "https://github.com/search?q={query}"),
        ("r", "Reddit Search", "https://www.reddit.com/search/?q={query}"),
        ("w", "Wikipedia", "https://en.wikipedia.org/wiki/Special:Search?search={query}"),
        ("gpt", "ChatGPT", "https://chatgpt.com/?q={query}"),
        ("claude", "Claude", "https://claude.ai/new?q={query}"),
        ("gemini", "Gemini", "https://gemini.google.com/app"),
    ]
    .into_iter()
    .map(|(k, n, u)| QuicklinkConfig {
        keyword: k.to_string(),
        name: n.to_string(),
        url_template: u.to_string(),
    })
    .collect()
}

/// Reusable text snippet copied on demand via `;<keyword>` in the launcher.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SnippetConfig {
    pub keyword: String,
    pub name: String,
    pub text: String,
}

/// Default pinned commands/executables displayed on the empty-query Bento Start Deck.
pub fn default_pinned_apps() -> Vec<String> {
    vec!["explorer.exe".to_string(), "wt.exe".to_string(), "ms-settings:".to_string()]
}

/// Surface elevation aesthetic applied across panels and pills.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceStyle {
    Matte,
    #[default]
    Elevated,
    Oled,
    Glass,
}

/// User typography preferences resolved through [`DesignTokens`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypographyConfig {
    pub font_family: String,
    pub mono_font: String,
    pub ui_scale: f32,
    pub base_font_size: f32,
    pub bar_font_size: f32,
    pub weight: u16,
}

impl Default for TypographyConfig {
    fn default() -> Self {
        Self {
            font_family: "Segoe UI Variable Text".into(),
            mono_font: "Cascadia Mono".into(),
            ui_scale: 1.0,
            base_font_size: 13.0,
            bar_font_size: 12.0,
            weight: 400,
        }
    }
}

/// Visual spacing, border, shadow and corner radius preferences.
fn default_corner_smoothing() -> f32 {
    0.6
}

pub(crate) fn default_true() -> bool {
    true
}

fn default_translate_target() -> String {
    "en".to_string()
}

/// Floating panel & bar geometry and surface tokens persisted under `[appearance]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub surface_style: SurfaceStyle,
    pub corner_radius: f32,
    pub bar_padding_h: f32,
    pub bar_gap: f32,
    pub pill_radius: f32,
    #[serde(default = "default_corner_smoothing")]
    pub corner_smoothing: f32,
    pub border_width: f32,
    pub shadow_strength: f32,
    /// Accent override (`theme` keeps the palette's own accent; frozen palettes stay untouched).
    #[serde(default)]
    pub accent: AccentChoice,
    /// `#RRGGBB` used when `accent = "custom"`; an invalid value falls back to the theme accent.
    #[serde(default = "default_custom_accent")]
    pub custom_accent: String,
    /// Show the night sky and its brief snowfall reveal in Hearth.
    pub winter_scene: bool,
}

/// Soft snow-sky blue offered as the starting custom accent.
pub const DEFAULT_CUSTOM_ACCENT: &str = "#6FA8DC";

fn default_custom_accent() -> String {
    DEFAULT_CUSTOM_ACCENT.into()
}

impl AppearanceConfig {
    /// `0xRRGGBB` accent override for `theme`, or `None` for the theme's own accent.
    pub fn accent_rgb(&self, theme: ThemeName) -> Option<u32> {
        self.accent.rgb(theme, &self.custom_accent)
    }
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            surface_style: SurfaceStyle::Elevated,
            corner_radius: 12.0,
            bar_padding_h: 8.0,
            bar_gap: 6.0,
            pill_radius: 8.0,
            corner_smoothing: 0.6,
            border_width: 1.0,
            shadow_strength: 1.0,
            accent: AccentChoice::Theme,
            custom_accent: default_custom_accent(),
            winter_scene: true,
        }
    }
}

/// Clamped runtime design tokens derived from [`Config`].
#[derive(Debug, Clone, PartialEq)]
pub struct DesignTokens {
    pub theme: ThemeName,
    pub winter_scene: bool,
    pub high_contrast: bool,
    pub palette: ThemePalette,
    pub accent2: u32,
    pub surface_hi: u32,
    pub control_hi: u32,
    pub selected_bg: u32,
    pub on_accent: u32,
    pub surface_style: SurfaceStyle,
    pub opacity: f32,
    pub font_family: String,
    pub mono_font: String,
    pub ui_scale: f32,
    pub weight: u16,
    pub title_size: f32,
    pub body_size: f32,
    pub small_size: f32,
    pub tiny_size: f32,
    pub bar_size: f32,
    pub bar_height: f32,
    pub corner_radius: f32,
    pub pill_radius: f32,
    pub corner_smoothing: f32,
    pub window_radius: f32,
    pub bar_padding_h: f32,
    pub bar_gap: f32,
    pub border_width: f32,
    pub shadow_strength: f32,
}

impl DesignTokens {
    /// Snap arbitrary weights to real Segoe UI Variable faces `[300, 400, 500, 600, 700]`.
    pub fn snap_weight(w: u16) -> u16 {
        const FACES: [u16; 5] = [300, 400, 500, 600, 700];
        *FACES
            .iter()
            .min_by_key(|&&f| f.abs_diff(w))
            .unwrap_or(&400)
    }

    /// Derive clamped, validated tokens from a [`Config`].
    pub fn from_config(cfg: &Config) -> Self {
        Self::from_config_with_high_contrast(cfg, None)
    }

    /// Derive tokens from [`Config`], overriding surface and ink tokens with Windows High Contrast
    /// system colors (opaque Matte, crisp borders, no glass or winter scenery) when `hc` is `Some`.
    pub fn from_config_with_high_contrast(cfg: &Config, hc: Option<SystemHighContrast>) -> Self {
        let high_contrast = hc.is_some();
        let theme = hc.map_or_else(|| cfg.resolved_theme(), SystemHighContrast::resolve);
        let mut pal = theme.palette;
        let opacity = if high_contrast { 1.0 } else { cfg.opacity.clamp(0.5, 1.0) };
        let surface_style = if high_contrast { SurfaceStyle::Matte } else { cfg.appearance.surface_style };
        let light = cfg.theme.is_light();
        if !high_contrast {
            match surface_style {
                // Light themes have no true-black variant (dark ink would vanish): OLED reads as Matte.
                SurfaceStyle::Oled if light => {
                    pal.bar_bg = ThemePalette::with_alpha(pal.bar_bg, 0xFF);
                    pal.panel_bg = ThemePalette::with_alpha(pal.panel_bg, 0xFF);
                }
                // Dark ink needs a light backing whatever the wallpaper: light glass keeps a high floor.
                SurfaceStyle::Glass if light => {
                    pal.bar_bg = ThemePalette::with_alpha(pal.bar_bg, (218.0 * opacity).round().max(0xE6 as f32) as u8);
                    pal.panel_bg = ThemePalette::with_alpha(pal.panel_bg, (232.0 * opacity).round().max(0xF0 as f32) as u8);
                }
                SurfaceStyle::Oled if cfg.theme == ThemeName::Hearth => {}
                SurfaceStyle::Oled => {
                    pal.bar_bg = 0x000000F5;
                    pal.panel_bg = 0x050507FC;
                }
                SurfaceStyle::Glass => {
                    pal.bar_bg = ThemePalette::with_alpha(pal.bar_bg, (218.0 * opacity).round() as u8);
                    pal.panel_bg = ThemePalette::with_alpha(pal.panel_bg, (232.0 * opacity).round() as u8);
                    // Groups on glass are a translucent lift of the ink, so the wallpaper colour runs
                    // through them instead of stopping at an opaque box.
                    let lift = |t: f32, a: u8| ThemePalette::with_alpha(palette::mix_rgb(pal.text, pal.panel_bg, t), a);
                    (pal.pill_bg, pal.pill_hover) = (lift(0.32, 0x40), lift(0.38, 0x73));
                    // Hairlines take this colour at their own alpha, so it is quiet by itself.
                    pal.border = lift(0.30, 0x99);
                }
                SurfaceStyle::Matte => {
                    pal.bar_bg = ThemePalette::with_alpha(pal.bar_bg, 0xFF);
                    pal.panel_bg = ThemePalette::with_alpha(pal.panel_bg, 0xFF);
                }
                SurfaceStyle::Elevated => {}
            }
        }
        let ui_scale = cfg.typography.ui_scale.clamp(0.85, 1.35);
        let body_size = cfg.typography.base_font_size.clamp(11.0, 18.0) * ui_scale;
        let bar_size = cfg.typography.bar_font_size.clamp(10.5, 16.0) * ui_scale;
        let corner_radius = cfg.appearance.corner_radius.clamp(0.0, 16.0);
        let pill_radius = cfg.appearance.pill_radius.clamp(0.0, 14.0);
        let corner_smoothing = cfg.appearance.corner_smoothing.clamp(0.0, 0.6);
        let window_radius = (corner_radius * 1.5).min(22.0);
        Self {
            theme: cfg.theme,
            winter_scene: !high_contrast && cfg.theme == ThemeName::Hearth && cfg.appearance.winter_scene,
            high_contrast,
            palette: pal,
            accent2: theme.accent2,
            surface_hi: theme.surface_hi,
            control_hi: theme.control_hi,
            selected_bg: theme.selected_bg,
            on_accent: theme.on_accent,
            surface_style,
            opacity,
            font_family: if cfg.typography.font_family.trim().is_empty() {
                "Segoe UI Variable Text".into()
            } else {
                cfg.typography.font_family.clone()
            },
            mono_font: if cfg.typography.mono_font.trim().is_empty() {
                "Cascadia Mono".into()
            } else {
                cfg.typography.mono_font.clone()
            },
            ui_scale,
            weight: Self::snap_weight(cfg.typography.weight),
            title_size: (body_size * 1.38).round(),
            body_size,
            small_size: (body_size * 0.88).max(10.0),
            tiny_size: (body_size * 0.78).max(9.5),
            bar_size,
            bar_height: (cfg.bar_height.clamp(24, 56)) as f32,
            corner_radius,
            pill_radius,
            corner_smoothing,
            window_radius,
            bar_padding_h: cfg.appearance.bar_padding_h.clamp(4.0, 18.0),
            bar_gap: cfg.appearance.bar_gap.clamp(2.0, 14.0),
            border_width: if high_contrast { cfg.appearance.border_width.clamp(1.0, 2.0) } else { cfg.appearance.border_width.clamp(0.0, 2.0) },
            shadow_strength: if high_contrast { 0.0 } else { cfg.appearance.shadow_strength.clamp(0.0, 1.5) },
        }
    }
}

/// Top bar placement zone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarZone {
    #[default]
    Left,
    Center,
    Right,
}

/// Presentation style for an individual bar module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarDisplayMode {
    #[default]
    IconAndText,
    IconOnly,
    TextOnly,
}

/// Built-in or custom top bar module identifiers.
///
/// Serialized as a snake_case string (`"clock"`) or `{ custom = "name" }`. Unknown strings written by
/// a newer build load as [`BarModuleId::Unknown`] and are written back verbatim, never dropped.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BarModuleId {
    Clock,
    Cpu,
    Ram,
    Gpu,
    Network,
    Audio,
    Keyboard,
    AiUsage,
    Gaming,
    Focus,
    Files,
    Captures,
    Notifications,
    Lens,
    Launcher,
    Settings,
    Custom(String),
    /// v5: foreground app name next to the launcher.
    AppTitle,
    /// v5: Wi-Fi / volume / battery cluster opening the Control Center.
    StatusCluster,
    /// v5: overflow tray icons.
    TrayPeek,
    /// v5: anchor slot of the live activity island.
    Island,
    /// v5.1: adaptive center action (screenshots, Lens, clipboard, ...), see [`QuickActionPref`].
    QuickAction,
    Spotlight,
    WindowPicker,
    QuickNote,
    ShowDesktop,
    /// A module id this build does not know; round-trips unchanged.
    Unknown(String),
}

impl BarModuleId {
    /// Every named (unit) variant with its serialized key.
    const NAMED: [(&'static str, BarModuleId); 25] = [
        ("clock", Self::Clock),
        ("cpu", Self::Cpu),
        ("ram", Self::Ram),
        ("gpu", Self::Gpu),
        ("network", Self::Network),
        ("audio", Self::Audio),
        ("keyboard", Self::Keyboard),
        ("ai_usage", Self::AiUsage),
        ("gaming", Self::Gaming),
        ("focus", Self::Focus),
        ("files", Self::Files),
        ("captures", Self::Captures),
        ("notifications", Self::Notifications),
        ("lens", Self::Lens),
        ("launcher", Self::Launcher),
        ("settings", Self::Settings),
        ("app_title", Self::AppTitle),
        ("status_cluster", Self::StatusCluster),
        ("tray_peek", Self::TrayPeek),
        ("island", Self::Island),
        ("quick_action", Self::QuickAction),
        ("spotlight", Self::Spotlight),
        ("window_picker", Self::WindowPicker),
        ("quick_note", Self::QuickNote),
        ("show_desktop", Self::ShowDesktop),
    ];

    /// Parses a serialized key; unknown keys map to [`BarModuleId::Unknown`].
    pub fn from_key(key: &str) -> Self {
        Self::NAMED
            .iter()
            .find(|(k, _)| *k == key)
            .map_or_else(|| Self::Unknown(key.to_owned()), |(_, id)| id.clone())
    }

    /// Serialized key of a named or unknown variant; `None` for [`BarModuleId::Custom`].
    pub fn key(&self) -> Option<&str> {
        match self {
            Self::Unknown(s) => Some(s),
            Self::Custom(_) => None,
            named => Self::NAMED.iter().find(|(_, id)| id == named).map(|(k, _)| *k),
        }
    }

    /// Telemetry readouts that v5 hides by default (they live in hubs and the Control Center).
    pub fn is_telemetry(&self) -> bool {
        matches!(self, Self::Cpu | Self::Ram | Self::Gpu | Self::Network | Self::Audio | Self::Keyboard | Self::AiUsage)
    }
}

impl Serialize for BarModuleId {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Self::Custom(name) => {
                let mut map = ser.serialize_map(Some(1))?;
                map.serialize_entry("custom", name)?;
                map.end()
            }
            other => ser.serialize_str(other.key().unwrap_or_default()),
        }
    }
}

impl<'de> Deserialize<'de> for BarModuleId {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = BarModuleId;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a bar module name or { custom = \"name\" }")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<BarModuleId, E> {
                Ok(BarModuleId::from_key(v))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<BarModuleId, A::Error> {
                let mut out = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "custom" && out.is_none() {
                        out = Some(BarModuleId::Custom(map.next_value::<String>()?));
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                        out.get_or_insert(BarModuleId::Unknown(key));
                    }
                }
                out.ok_or_else(|| serde::de::Error::custom("empty bar module id"))
            }
        }
        de.deserialize_any(V)
    }
}

/// Bar module metadata configured in [`BarLayoutConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarModuleConfig {
    pub id: BarModuleId,
    pub zone: BarZone,
    pub order: u16,
    pub visible: bool,
    pub display_mode: BarDisplayMode,
    pub icon: Option<String>,
    pub label: Option<String>,
    /// Lower number stays visible longer during overflow drop (`0` = never drop).
    pub priority: u8,
}

impl Default for BarModuleConfig {
    fn default() -> Self {
        Self {
            id: BarModuleId::Launcher,
            zone: BarZone::Left,
            order: 0,
            visible: true,
            display_mode: BarDisplayMode::IconAndText,
            icon: None,
            label: None,
            priority: 50,
        }
    }
}

/// Ordered bar layout across left, center, and right zones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarLayoutConfig {
    /// Layout schema; `0` = written before v5 (see `aether_config::migrate_v4_to_v5`), `5` = v5.0,
    /// `6` = v5.1 (see `aether_config::migrate_bar_v51`).
    #[serde(default)]
    pub version: u8,
    pub modules: Vec<BarModuleConfig>,
    /// v5.1: what the center [`BarModuleId::QuickAction`] pill shows.
    #[serde(default)]
    pub quick_action: QuickActionPref,
}

/// Current [`BarLayoutConfig::version`].
pub const BAR_LAYOUT_VERSION: u8 = 6;

fn bar_module(
    id: BarModuleId,
    zone: BarZone,
    order: u16,
    visible: bool,
    display_mode: BarDisplayMode,
    priority: u8,
) -> BarModuleConfig {
    BarModuleConfig { id, zone, order, visible, display_mode, icon: None, label: None, priority }
}

impl Default for BarLayoutConfig {
    fn default() -> Self {
        Self::v51_default()
    }
}

impl BarLayoutConfig {
    /// The v4 shipping layout (18 modules, telemetry visible), kept for migration and tests.
    pub fn v4_default() -> Self {
        use BarDisplayMode::{IconAndText, IconOnly};
        use BarModuleId::*;
        use BarZone::{Center, Left, Right};
        let m = bar_module;
        let retired = |k: &str| BarModuleId::Unknown(k.into());
        Self {
            version: 0,
            quick_action: QuickActionPref::Auto,
            modules: vec![
                m(Launcher, Left, 10, true, IconOnly, 5),
                m(Cpu, Left, 20, true, IconAndText, 20),
                m(Ram, Left, 30, true, IconAndText, 25),
                m(Gpu, Left, 40, true, IconAndText, 45),
                m(Network, Left, 50, true, IconAndText, 60),
                m(Audio, Left, 60, true, IconAndText, 30),
                m(Keyboard, Left, 70, true, IconAndText, 70),
                m(retired("schedule"), Center, 10, true, IconAndText, 10),
                m(Focus, Center, 20, true, IconAndText, 35),
                m(Gaming, Right, 10, true, IconAndText, 40),
                m(retired("obs"), Right, 20, true, IconAndText, 42),
                m(AiUsage, Right, 30, true, IconAndText, 38),
                m(Captures, Right, 40, true, IconOnly, 55),
                m(Files, Right, 50, true, IconOnly, 65),
                m(Lens, Right, 60, true, IconOnly, 50),
                m(Settings, Right, 70, true, IconOnly, 48),
                m(Notifications, Right, 80, false, IconOnly, 46),
                m(Clock, Right, 90, true, IconAndText, 0),
            ],
        }
    }

    /// The frozen v5.0 shipping layout: launcher + app title + focus | clock + island | gaming, OBS,
    /// captures, tray peek and the status cluster. Every v4 telemetry/utility module stays listed but
    /// hidden. Kept verbatim for migration (`classify_bar`) and tests; never edit it.
    pub fn v5_0_default() -> Self {
        use BarDisplayMode::{IconAndText, IconOnly, TextOnly};
        use BarModuleId::*;
        use BarZone::{Center, Left, Right};
        let m = bar_module;
        let retired = |k: &str| BarModuleId::Unknown(k.into());
        Self {
            version: 5,
            quick_action: QuickActionPref::Auto,
            modules: vec![
                m(Launcher, Left, 10, true, IconOnly, 5),
                m(AppTitle, Left, 20, true, TextOnly, 30),
                m(Focus, Left, 30, true, IconAndText, 35),
                m(Clock, Center, 10, true, IconAndText, 0),
                m(Island, Center, 20, true, TextOnly, 1),
                m(Gaming, Right, 10, true, IconAndText, 40),
                m(retired("obs"), Right, 20, true, IconAndText, 42),
                m(Captures, Right, 30, true, IconOnly, 55),
                m(TrayPeek, Right, 40, true, IconOnly, 60),
                m(StatusCluster, Right, 50, true, IconOnly, 2),
                m(Cpu, Left, 100, false, IconAndText, 20),
                m(Ram, Left, 110, false, IconAndText, 25),
                m(Gpu, Left, 120, false, IconAndText, 45),
                m(Network, Left, 130, false, IconAndText, 60),
                m(Audio, Left, 140, false, IconAndText, 30),
                m(Keyboard, Left, 150, false, IconAndText, 70),
                m(retired("schedule"), Center, 100, false, IconAndText, 10),
                m(AiUsage, Right, 100, false, IconAndText, 38),
                m(Files, Right, 110, false, IconOnly, 65),
                m(Lens, Right, 120, false, IconOnly, 50),
                m(Settings, Right, 130, false, IconOnly, 48),
                m(Notifications, Right, 140, false, IconOnly, 46),
            ],
        }
    }

    /// The v5.1 layout: launcher + app title | clock (text) + quick action + island | status cluster,
    /// with gaming and tray peek contextual on the right. Telemetry, Focus, Captures and the utility
    /// pills stay listed but hidden so the composer can re-enable them.
    pub fn v51_default() -> Self {
        use BarDisplayMode::{IconAndText, IconOnly, TextOnly};
        use BarModuleId::*;
        use BarZone::{Center, Left, Right};
        let m = bar_module;
        Self {
            version: BAR_LAYOUT_VERSION,
            quick_action: QuickActionPref::Auto,
            modules: vec![
                m(Launcher, Left, 10, true, IconOnly, 5),
                m(AppTitle, Left, 20, true, TextOnly, 30),
                m(Clock, Center, 20, true, TextOnly, 0),
                m(QuickAction, Center, 30, true, IconOnly, 3),
                m(Island, Center, 40, true, TextOnly, 1),
                m(StatusCluster, Right, 50, true, IconOnly, 2),
                m(Gaming, Right, 10, true, IconAndText, 40),
                m(TrayPeek, Right, 40, true, IconOnly, 60),
                m(Cpu, Left, 100, false, IconAndText, 20),
                m(Ram, Left, 110, false, IconAndText, 25),
                m(Gpu, Left, 120, false, IconAndText, 45),
                m(Network, Left, 130, false, IconAndText, 60),
                m(Audio, Left, 140, false, IconAndText, 30),
                m(Keyboard, Left, 150, false, IconAndText, 70),
                m(Focus, Center, 100, false, IconAndText, 35),
                m(Captures, Right, 110, false, IconOnly, 55),
                m(AiUsage, Right, 120, false, IconAndText, 38),
                m(Files, Right, 130, false, IconOnly, 65),
                m(Lens, Right, 140, false, IconOnly, 50),
                m(Settings, Right, 150, false, IconOnly, 48),
                m(Notifications, Right, 160, false, IconOnly, 46),
            ],
        }
    }

    /// Window overview on the left, live activity in the center, status and clock on the right.
    pub fn workspace() -> Self {
        let mut layout = Self::v51_default();
        let clock = layout.modules.iter_mut().find(|m| m.id == BarModuleId::Clock).unwrap();
        clock.zone = BarZone::Right;
        clock.order = 60;
        for id in Self::SHORTCUTS {
            layout.set_shortcut(id, true);
        }
        // Keep navigation together, capture and notes near live activity,
        // and leave the right edge for system controls and the clock.
        for m in &mut layout.modules {
            match m.id {
                BarModuleId::Spotlight => { m.zone = BarZone::Left; m.order = 12; }
                BarModuleId::QuickNote => { m.zone = BarZone::Center; m.order = 50; }
                _ => {}
            }
        }
        layout
    }

    pub const SHORTCUTS: [BarModuleId; 4] = [
        BarModuleId::WindowPicker, BarModuleId::Spotlight, BarModuleId::QuickNote, BarModuleId::ShowDesktop,
    ];

    /// Add on demand so existing layouts and module ordering survive unchanged.
    pub fn set_shortcut(&mut self, id: BarModuleId, visible: bool) -> bool {
        let (zone, order) = match id {
            BarModuleId::WindowPicker => (BarZone::Left, 15),
            BarModuleId::Spotlight => (BarZone::Right, 30),
            BarModuleId::QuickNote => (BarZone::Right, 20),
            BarModuleId::ShowDesktop => (BarZone::Right, 200),
            _ => return false,
        };
        if let Some(m) = self.modules.iter_mut().find(|m| m.id == id) {
            return std::mem::replace(&mut m.visible, visible) != visible;
        }
        if visible {
            self.modules.push(bar_module(id, zone, order, true, BarDisplayMode::IconOnly, 45));
        }
        visible
    }

    /// [`BarLayoutConfig::v51_default`] with CPU, RAM and GPU visible at Left 30/40/50.
    pub fn telemetry() -> Self {
        let mut l = Self::v51_default();
        for m in &mut l.modules {
            let order = match m.id {
                BarModuleId::Cpu => 30,
                BarModuleId::Ram => 40,
                BarModuleId::Gpu => 50,
                _ => continue,
            };
            (m.order, m.visible) = (order, true);
        }
        l
    }
}

/// Action triggered when dwelling on a screen hot corner.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CornerAction {
    #[default]
    None,
    Launcher,
    Dock,
    Captures,
    /// `obs` (retired OBS hub) loads as Gaming.
    #[serde(alias = "obs")]
    Gaming,
    Settings,
    NotificationCenter,
    Lens,
    /// Minimizes every app window; the next trigger restores exactly those windows.
    ShowDesktop,
    ControlCenter,
    Today,
    Clipboard,
    WindowPicker,
    Files,
    AppMenu,
    QuickNote,
    Sound,
    BackgroundApps,
    ColorPicker,
    PowerUserMenu,
}

/// A display can replace all four shared actions, including with four "None" choices.
/// Order is top left, top right, bottom left, bottom right.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayCorners {
    pub display: String,
    pub actions: [CornerAction; 4],
}

/// Hot-corner trigger detection mechanism.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CornerDetectionMode {
    #[default]
    AdaptivePoll,
    Sentinel,
}

/// Hot corners configuration (disabled by default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotCornersConfig {
    pub enabled: bool,
    pub mode: CornerDetectionMode,
    pub dwell_ms: u32,
    pub top_left: CornerAction,
    pub top_right: CornerAction,
    pub bottom_left: CornerAction,
    pub bottom_right: CornerAction,
    pub edge_margin_px: i32,
    pub overrides: Vec<DisplayCorners>,
    /// Kept separate from routing until restored for an individual screen.
    pub saved_overrides: Vec<DisplayCorners>,
    pub saved_shared: Option<[CornerAction; 4]>,
}

impl Default for HotCornersConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: CornerDetectionMode::AdaptivePoll,
            dwell_ms: 120,
            top_left: CornerAction::None,
            top_right: CornerAction::None,
            bottom_left: CornerAction::Launcher,
            bottom_right: CornerAction::Dock,
            edge_margin_px: 4,
            overrides: Vec::new(),
            saved_overrides: Vec::new(),
            saved_shared: None,
        }
    }
}

/// Floating App Dock screen anchor edge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockPosition {
    #[default]
    Bottom,
    Left,
    Right,
}

/// Colours of the ring around the active app; they turn slowly around its icon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RingColors {
    #[default]
    Google,
    Gemini,
    Ice,
}

impl RingColors {
    pub const ALL: [Self; 3] = [Self::Google, Self::Gemini, Self::Ice];
}

/// Floating ULW App Dock configuration (disabled by default).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockConfig {
    pub enabled: bool,
    pub position: DockPosition,
    pub hotkey: String,
    pub icon_size: f32,
    pub show_labels: bool,
    /// Keep pinned apps and utilities, hiding other windows from the tile strip.
    pub pinned_only: bool,
    /// Hover zoom as a percentage of the resting size. Capped at 15 to keep tiles disjoint.
    pub magnification_pct: u8,
    pub pin_apps: Vec<String>,
    /// Shortcut or launcher -> actual window executable, for multi-game launchers.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub window_exes: std::collections::BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub auto_hide: bool,
    /// Shows a tile for each of [`Self::folders`].
    #[serde(default = "default_true")]
    pub stacks: bool,
    /// Folders with a tile of their own, in order: `screenshots`, `downloads` or a full path.
    pub folders: Vec<String>,
    /// Trailing Recycle Bin tile (opt-in).
    #[serde(default)]
    pub trash: bool,
    /// Unread counts and a sound mark on app icons.
    #[serde(default = "default_true")]
    pub activity: bool,
    /// Colours of the active app's ring.
    pub ring_colors: RingColors,
    /// Pure macOS-style dock (icon-only, clean macOS spacing, no persistent title labels).
    #[serde(default)]
    pub pure_macos: bool,
    /// Empty uses automatic placement. Explicit paths pin a Dock to each selected screen
    /// when locked, and limit edge reveal to those screens when auto-hidden.
    pub displays: Vec<String>,
    /// Follow the active app in automatic placement mode.
    #[serde(default)]
    pub multi_monitor: bool,
    /// Keep the Dock on `lock_display` and its current edge, with or without auto-hide.
    #[serde(default)]
    pub lock_position: bool,
    /// Device path of the locked display. Kept while that display is disconnected; empty until
    /// the shell records where the Dock is.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lock_display: String,
}

impl DockConfig {
    /// Icon edge range in DIP.
    pub const ICON_MIN: f32 = 20.0;
    pub const ICON_MAX: f32 = 60.0;
    pub const ICON_DEFAULT: f32 = 48.0;
    /// Entries of [`Self::folders`] that follow the system instead of naming a path.
    pub const SCREENSHOTS: &'static str = "screenshots";
    pub const DOWNLOADS: &'static str = "downloads";
    /// Folder tiles at most.
    pub const FOLDERS_MAX: usize = 8;

    pub fn default_folders() -> Vec<String> {
        vec![Self::SCREENSHOTS.into(), Self::DOWNLOADS.into()]
    }

    /// The folders to show: no blanks, none twice, [`Self::FOLDERS_MAX`] at most.
    pub fn folder_list(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for f in self.folders.iter().map(|f| f.trim()).filter(|f| !f.is_empty()) {
            if out.len() < Self::FOLDERS_MAX && !out.iter().any(|o| o.eq_ignore_ascii_case(f)) {
                out.push(f);
            }
        }
        out
    }

    /// Adds a folder tile; `false` when it is there already or the list is full.
    pub fn add_folder(&mut self, folder: &str) -> bool {
        let folder = folder.trim();
        let list = self.folder_list();
        if folder.is_empty() || list.len() >= Self::FOLDERS_MAX || list.iter().any(|f| f.eq_ignore_ascii_case(folder)) {
            return false;
        }
        self.folders.push(folder.into());
        true
    }

    /// Takes a folder tile away. Without the last one the tiles are off, and turning them on
    /// again brings Screenshots and Downloads back.
    pub fn remove_folder(&mut self, folder: &str) {
        self.folders.retain(|f| !f.trim().eq_ignore_ascii_case(folder.trim()));
        if self.folder_list().is_empty() {
            self.stacks = false;
            self.folders = Self::default_folders();
        }
    }

    /// Icon edge in range; not-a-number falls back to the default.
    pub fn clamp_icon(size: f32) -> f32 {
        if size.is_nan() { Self::ICON_DEFAULT } else { size.clamp(Self::ICON_MIN, Self::ICON_MAX) }
    }

    /// Turns the position lock on or off. A change forgets the saved display, so the next lock
    /// records where the Dock is then.
    pub fn set_locked(&mut self, on: bool) {
        if self.lock_position != on {
            self.lock_position = on;
            self.lock_display.clear();
        }
    }
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            position: DockPosition::Bottom,
            hotkey: "Win+Alt+D".into(),
            icon_size: Self::ICON_DEFAULT,
            show_labels: false,
            pinned_only: false,
            magnification_pct: 15,
            pin_apps: default_pinned_apps(),
            window_exes: Default::default(),
            auto_hide: true,
            stacks: true,
            folders: Self::default_folders(),
            trash: false,
            activity: true,
            ring_colors: RingColors::Google,
            pure_macos: false,
            displays: Vec::new(),
            multi_monitor: false,
            lock_position: false,
            lock_display: String::new(),
        }
    }
}

/// Windows native taskbar management mode (opt-in only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskbarMode {
    #[default]
    Untouched,
    AutoHide,
    Replace,
}

/// Opt-in Windows desktop integration flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    pub taskbar_mode: TaskbarMode,
    pub replace_win_s: bool,
    pub win_n_button: bool,
    pub first_run_banner_dismissed: bool,
    /// v5.1 (Full Shell): hide the Explorer desktop icons; restored on exit and by the guard.
    #[serde(default)]
    pub hide_desktop_icons: bool,
    /// v5.1 (Full Shell): Win+A/N/V/D/W/X/1..9, Win+Shift+S, Ctrl+Esc route to AetherShell.
    #[serde(default)]
    pub shell_chords: bool,
    /// v5.1 (Full Shell): volume/media keys show the AetherShell OSD instead of the Windows flyout.
    #[serde(default)]
    pub replace_osd: bool,
    /// Alt+Tab opens Snow's window switcher. The only switch that lets the shell see Tab at all.
    #[serde(default)]
    pub alt_tab: bool,
    /// Bring a window's title bar back from under the bar or above the screen (`reach`). Off by
    /// default: it moves other apps' windows.
    #[serde(default)]
    pub keep_in_reach: bool,
    /// With `replace_osd`: let media keys reach Windows (SMTC) instead of AetherShell.
    #[serde(default)]
    pub pass_media_keys: bool,
    /// The bar monitor before Full Shell switched it to [`MonitorTarget::All`]; restored by
    /// Companion / Gamer and then cleared.
    #[serde(default)]
    pub restore_monitor: Option<MonitorTarget>,
    /// Read the tray icons through UI Automation (read-only; not an OS replacement).
    #[serde(default = "default_true")]
    pub tray_uia: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            taskbar_mode: TaskbarMode::Untouched,
            replace_win_s: false,
            win_n_button: false,
            first_run_banner_dismissed: false,
            hide_desktop_icons: false,
            shell_chords: false,
            replace_osd: false,
            alt_tab: false,
            keep_in_reach: false,
            pass_media_keys: false,
            restore_monitor: None,
            tray_uia: true,
        }
    }
}

/// Capture pop-ups, the Downloads watch and privacy-first Clipboard configuration. Retired media
/// library / OBS keys in an existing config are ignored on load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaConfig {
    pub watch_downloads: bool,
    pub downloads_dir: Option<String>,
    pub clipboard_max_items: usize,
    pub clipboard_max_ram_mb: usize,
    pub clipboard_disk_cache: bool,
    #[serde(default = "default_true")]
    pub capture_popups: bool,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            watch_downloads: true,
            downloads_dir: None,
            clipboard_max_items: 40,
            clipboard_max_ram_mb: 24,
            clipboard_disk_cache: false,
            capture_popups: true,
        }
    }
}

/// Dedicated Gaming Hub & RTSS FPS cap configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GamingConfig {
    pub rtss_exe: String,
    pub default_fps_cap: Option<u32>,
    pub auto_cap_margin_hz: u32,
    pub extra_game_dirs: Vec<String>,
    #[serde(default)]
    pub presentmon_fallback: bool,
    /// Per-game override (`game.id -> true` for direct `.exe` launch, `false` for storefront URI).
    #[serde(default)]
    pub direct_launch_overrides: std::collections::HashMap<String, bool>,
    /// Start games whose manifest asks for administrator rights but that ship no kernel
    /// anti-cheat with `__COMPAT_LAYER=RunAsInvoker` in the child environment (no UAC prompt).
    #[serde(default = "default_true")]
    pub run_as_invoker: bool,
    /// Per-game extra command-line arguments for direct launches (`game.id -> args`), replacing
    /// the detected defaults (for example Wuthering Waves' `-krqlv=hd`).
    #[serde(default)]
    pub launch_args_overrides: std::collections::HashMap<String, String>,
    /// Opt-in prompt-free launches: games that need administrator rights and for which the user
    /// approved one UAC prompt to register `\AetherShell\Games\<task>` (see SECURITY.md).
    #[serde(default)]
    pub elevated_game_tasks: Vec<ElevatedGameTask>,
}

/// One user-approved elevated launch task (`schtasks` under `\AetherShell\Games`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElevatedGameTask {
    /// `DiscoveredGame::id`.
    pub game_id: String,
    pub name: String,
    /// Task name below `\AetherShell\Games`.
    pub task: String,
    /// Exact executable the task runs; launches refuse the task if the game resolves elsewhere.
    pub exe_path: String,
}

impl Default for GamingConfig {
    fn default() -> Self {
        Self {
            rtss_exe: r"C:\Program Files (x86)\RivaTuner Statistics Server\RTSS.exe".into(),
            default_fps_cap: None,
            auto_cap_margin_hz: 3,
            extra_game_dirs: Vec::new(),
            presentmon_fallback: false,
            direct_launch_overrides: std::collections::HashMap::new(),
            run_as_invoker: true,
            launch_args_overrides: std::collections::HashMap::new(),
            elevated_game_tasks: Vec::new(),
        }
    }
}

/// Privacy-disclosed web lookup settings for launcher currency & translation answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherWebConfig {
    #[serde(default = "default_true")]
    pub fx_enabled: bool,
    #[serde(default = "default_true")]
    pub translate_enabled: bool,
    pub fx_default_target: String,
    #[serde(default = "default_translate_target")]
    pub translate_default_target: String,
}

impl Default for LauncherWebConfig {
    fn default() -> Self {
        Self {
            fx_enabled: true,
            translate_enabled: true,
            fx_default_target: String::new(),
            translate_default_target: "en".to_string(),
        }
    }
}

/// One configured card in the optional Spotlight launcher widget row (`[launcher_widgets]`).
///
/// Unknown `id` values are preserved on disk and ignored in the view so forward-compatible
/// configs survive round-trips.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherWidgetItem {
    pub id: String,
    #[serde(default = "default_widget_weight")]
    pub weight: u8,
}

fn default_widget_weight() -> u8 {
    1
}

fn default_widget_items() -> Vec<LauncherWidgetItem> {
    ["now_playing", "focus", "ai_usage"]
        .into_iter()
        .map(|id| LauncherWidgetItem { id: id.into(), weight: 1 })
        .collect()
}

/// Spotlight empty-query widget row (`[launcher_widgets]`, enabled with default cards).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherWidgetsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_widget_items")]
    pub items: Vec<LauncherWidgetItem>,
}

impl Default for LauncherWidgetsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            items: default_widget_items(),
        }
    }
}

/// Persisted user configuration stored at `%APPDATA%\AetherShell\config.v3.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub monitor: MonitorTarget,
    pub edge: BarEdge,
    pub bar_height: i32,
    pub theme: ThemeName,
    pub opacity: f32,
    /// Empty = resolve `FOLDERID_Screenshots` at runtime; explicit paths are preserved.
    #[serde(default)]
    pub screenshots_dir: String,
    pub launcher_hotkey: String,
    pub show_seconds: bool,
    pub twelve_hour_clock: bool,
    pub clock_date: ClockDate,
    pub pomodoro_focus_mins: u32,
    pub pomodoro_break_mins: u32,
    pub game_executables: Vec<String>,
    pub animations_enabled: bool,
    pub preferred_terminal: String,
    /// `auto` (default) = File Pilot when installed, else File Explorer; or an exe name / path.
    pub preferred_file_manager: String,
    pub everything_exe: String,
    pub localsend_exe: String,
    pub auto_discover_t3_caches: bool,
    pub favorite_folders: Vec<FavoriteFolder>,
    pub file_index: FileIndexConfig,
    pub ai_accounts: Vec<AiAccountConfig>,
    pub vpn: VpnConfig,
    pub replace_win_key: bool,
    pub lens_hotkey: String,
    pub lens_search_engine: String,
    pub lens_auto_search: bool,
    pub quicklinks: Vec<QuicklinkConfig>,
    pub snippets: Vec<SnippetConfig>,
    pub pinned_apps: Vec<String>,
    pub typography: TypographyConfig,
    pub appearance: AppearanceConfig,
    pub bar_layout: BarLayoutConfig,
    pub hot_corners: HotCornersConfig,
    pub dock: DockConfig,
    pub desktop: DesktopConfig,
    pub media: MediaConfig,
    pub gaming: GamingConfig,
    #[serde(default)]
    pub launcher_web: LauncherWebConfig,
    /// Optional Spotlight empty-query widget row (off by default).
    #[serde(default)]
    pub launcher_widgets: LauncherWidgetsConfig,
    /// v5 app menu (Launcher `Apps` mode) pins and recents.
    #[serde(default)]
    pub app_menu: AppMenuConfig,
    /// v6.0 `[shell]`: takeover hardening (all off by default).
    #[serde(default)]
    pub shell: ShellConfig,
    /// v6.0 `[wm]`: window styler and tiling chords (all off by default).
    #[serde(default)]
    pub wm: WmConfig,
    /// v6.0 `[apps]`: Win+E / Win+I / internal routing to AetherShell apps (all off by default).
    #[serde(default)]
    pub apps: AppsConfig,
    /// Schema version written by the last migration; `0` = pre-v5 file.
    #[serde(default)]
    pub config_version: u32,
}

impl Config {
    /// Theme tokens with the user's accent applied (`[appearance] accent`).
    pub fn resolved_theme(&self) -> ResolvedTheme {
        self.theme.resolve(self.appearance.accent_rgb(self.theme))
    }

    /// Accent-aware palette for surfaces that read colors without [`DesignTokens`] (window styler,
    /// tooltips, Dock indicators). Prefer this over `theme.palette()`.
    pub fn theme_palette(&self) -> ThemePalette {
        self.resolved_theme().palette
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            monitor: MonitorTarget::Primary,
            edge: BarEdge::Top,
            bar_height: 32,
            theme: ThemeName::default(),
            opacity: 0.94,
            screenshots_dir: String::new(),
            launcher_hotkey: "Alt+Space".to_string(),
            // v5.1: minute ticks keep the idle bar at 1/60 Hz. Files keep their explicit value.
            show_seconds: false,
            twelve_hour_clock: false,
            clock_date: ClockDate::Auto,
            pomodoro_focus_mins: 25,
            pomodoro_break_mins: 5,
            game_executables: Vec::new(),
            animations_enabled: true,
            preferred_terminal: "wt.exe".to_string(),
            preferred_file_manager: "auto".into(),
            everything_exe: String::new(),
            localsend_exe: r"C:\Program Files\LocalSend\localsend_app.exe".to_string(),
            auto_discover_t3_caches: true,
            favorite_folders: default_favorite_folders(),
            file_index: FileIndexConfig::default(),
            ai_accounts: Vec::new(),
            vpn: VpnConfig::default(),
            replace_win_key: false,
            lens_hotkey: "Win+Alt+Q".to_string(),
            lens_search_engine: "google".to_string(),
            lens_auto_search: true,
            quicklinks: default_quicklinks(),
            snippets: Vec::new(),
            pinned_apps: default_pinned_apps(),
            typography: TypographyConfig::default(),
            appearance: AppearanceConfig::default(),
            bar_layout: BarLayoutConfig::default(),
            hot_corners: HotCornersConfig::default(),
            dock: DockConfig::default(),
            desktop: DesktopConfig::default(),
            media: MediaConfig::default(),
            gaming: GamingConfig::default(),
            launcher_web: LauncherWebConfig::default(),
            launcher_widgets: LauncherWidgetsConfig::default(),
            app_menu: AppMenuConfig::default(),
            shell: ShellConfig::default(),
            wm: WmConfig::default(),
            apps: AppsConfig::default(),
            config_version: CONFIG_VERSION,
        }
    }
}

impl Config {
    /// Directory under `%APPDATA%\AetherShell` holding config and state JSON files.
    pub fn app_dir() -> PathBuf {
        dirs::config_dir()
            .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
            .unwrap_or_else(std::env::temp_dir)
            .join("AetherShell")
    }
}

/// Real-time CPU usage and per-core breakdown (zero GPU polling).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CpuSnapshot {
    pub usage_pct: f32,
    pub per_core: Vec<f32>,
    pub freq_mhz: u64,
    pub cores_physical: usize,
    pub cores_logical: usize,
    pub brand: String,
}

/// Physical RAM and swap statistics in bytes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub usage_pct: f32,
    pub swap_used_bytes: u64,
    pub swap_total_bytes: u64,
}

/// Single mounted volume capacity snapshot.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskSnapshot {
    pub mount: String,
    pub available_bytes: u64,
    pub total_bytes: u64,
    pub fs: String,
}

/// Network throughput and active interface summary.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NetworkSnapshot {
    pub rx_bytes_per_sec: u64,
    pub tx_bytes_per_sec: u64,
    pub interface_name: String,
}

/// Running process entry sorted by memory usage.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub memory_bytes: u64,
    pub cpu_pct: f32,
}

/// Default playback endpoint audio state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSnapshot {
    pub volume_pct: u8,
    pub muted: bool,
    pub device_name: String,
}

/// Hardware audio flow direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFlow {
    #[default]
    Render,
    Capture,
}

/// Hardware playback or capture endpoint with volume and peak meter.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioDeviceItem {
    pub id: String,
    pub name: String,
    pub flow: AudioFlow,
    pub is_default: bool,
    pub volume_pct: u8,
    pub muted: bool,
    pub peak: f32,
}

/// Software application audio session on the default playback device.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioSessionItem {
    pub id: String,
    pub pid: u32,
    pub process_name: String,
    pub display_name: String,
    pub volume_pct: u8,
    pub muted: bool,
    pub peak: f32,
}

/// Full hardware + per-app software volume mixer state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioMixerSnapshot {
    pub default_output: AudioSnapshot,
    pub default_input: AudioSnapshot,
    pub outputs: Vec<AudioDeviceItem>,
    pub inputs: Vec<AudioDeviceItem>,
    pub sessions: Vec<AudioSessionItem>,
}

/// VPN tunnel family.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VpnKind {
    Proton,
    WindowsRas,
    WireGuard,
    Tailscale,
    #[default]
    Custom,
}

/// Single discovered VPN profile, client, or adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnEntry {
    pub id: String,
    pub name: String,
    pub kind: VpnKind,
    pub connected: bool,
    pub status_text: String,
    pub adapter_name: Option<String>,
}

/// Combined VPN state for the Network hub and top bar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnSnapshot {
    pub any_connected: bool,
    pub active_name: Option<String>,
    pub entries: Vec<VpnEntry>,
}

/// Connected external/Bluetooth device category.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Headphones,
    Phone,
    Tablet,
    Audio,
    Peripheral,
    #[default]
    Other,
}

/// Bluetooth or USB/MTP device with battery and quick-action links.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedDevice {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub connected: bool,
    pub battery_pct: Option<u8>,
    pub detail: String,
    pub audio_device_id: Option<String>,
    pub storage_path: Option<String>,
}

/// Snapshot of Bluetooth and connected mobile/audio devices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicesSnapshot {
    pub devices: Vec<ConnectedDevice>,
}

/// Discovered LocalSend LAN peer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSendPeer {
    pub alias: String,
    pub device_model: String,
    pub device_type: String,
    pub ip: String,
    pub port: u16,
    pub protocol: String,
    pub last_seen_epoch: u64,
}

/// LocalSend daemon/app status and live discovered peers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSendSnapshot {
    pub installed: bool,
    pub running: bool,
    pub listening: bool,
    pub peers: Vec<LocalSendPeer>,
    pub receive_dir: String,
}

/// File or directory item shown in Downloads / Recent / Everything results.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub dir: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_epoch: u64,
}

/// Recently installed Windows application discovered from Uninstall registry keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledAppEntry {
    pub name: String,
    pub version: String,
    pub install_date: String,
    pub install_location: String,
}

/// Aggregated state for the Files & Quick-Tools hub.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesHubSnapshot {
    pub everything_running: bool,
    pub everything_installed: bool,
    pub favorites: Vec<FavoriteFolder>,
    pub recent_downloads: Vec<FileEntry>,
    pub recent_files: Vec<FileEntry>,
    pub recent_installs: Vec<InstalledAppEntry>,
    pub available_terminals: Vec<String>,
    pub available_file_managers: Vec<String>,
}

/// Instant result returned by Voidtools Everything IPC query.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EverythingResult {
    pub name: String,
    pub path: String,
    pub full_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

/// Zero-injection Windows PDH + PresentMon/RTSS GPU and frame pacing metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuTelemetry {
    pub active: bool,
    pub load_pct: f32,
    pub vram_used_bytes: u64,
    pub process_name: String,
    pub fps: Option<f32>,
    pub frame_time_ms: Option<f32>,
    pub frame_time_p99_ms: Option<f32>,
}

/// Complete telemetry snapshot consumed by the top bar and Metrics hub.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SystemSnapshot {
    pub cpu: CpuSnapshot,
    pub memory: MemorySnapshot,
    pub disks: Vec<DiskSnapshot>,
    pub network: NetworkSnapshot,
    pub top_processes: Vec<ProcessEntry>,
    pub uptime_secs: u64,
    pub audio: AudioSnapshot,
    pub keyboard_layout: String,
    pub cpu_history: Vec<f32>,
    pub ram_history: Vec<f32>,
    pub gpu: GpuTelemetry,
    pub gpu_history: Vec<f32>,
}

/// Recent screenshot item with pre-decoded `BGRA` pixels ready for Direct2D bitmap upload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotItem {
    pub path: String,
    pub name: String,
    pub modified_epoch: u64,
    pub size_bytes: u64,
    pub thumb_width: u32,
    pub thumb_height: u32,
    #[serde(skip)]
    pub thumb_bgra: Arc<[u8]>,
}

/// Lightweight process descriptor gathered without retaining long-lived process handles.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub exe_path: String,
    pub memory_bytes: u64,
}

/// Storefront / launcher source that registered a discovered PC game.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameLauncherKind {
    Steam,
    Epic,
    HoYoPlay,
    Kuro,
    Hypergryph,
    Gog,
    Xbox,
    Riot,
    BattleNet,
    Ea,
    Ubisoft,
    /// Perfect World / Hotta Studio (Neverness to Everness).
    PerfectWorld,
    #[default]
    Custom,
}

impl GameLauncherKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Steam => "Steam",
            Self::Epic => "Epic Games",
            Self::HoYoPlay => "HoYoPlay",
            Self::Kuro => "Kuro Games",
            Self::Hypergryph => "Gryphline",
            Self::Gog => "GOG",
            Self::Xbox => "Xbox",
            Self::Riot => "Riot",
            Self::BattleNet => "Battle.net",
            Self::Ea => "EA",
            Self::Ubisoft => "Ubisoft",
            Self::PerfectWorld => "Perfect World",
            Self::Custom => "Game",
        }
    }
}

/// Installed PC game discovered across storefronts or custom directories.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredGame {
    pub id: String,
    pub name: String,
    pub exe_name: String,
    /// Full path to the direct game executable when discovered.
    #[serde(default)]
    pub exe_path: String,
    /// Working directory for direct executable launches (usually `exe_path.parent()`).
    #[serde(default)]
    pub working_dir: String,
    /// Optional arguments needed when launching directly or via a lightweight launcher CLI.
    #[serde(default)]
    pub launch_args: String,
    pub install_dir: String,
    pub launch_uri: String,
    pub icon_path: Option<String>,
    pub launcher: GameLauncherKind,
    /// Whether launching `exe_path` directly (skipping the storefront launcher) is recommended.
    #[serde(default)]
    pub prefer_direct_exe: bool,
    /// How the game was recognised (store manifest, uninstall entry, engine layout, ...).
    #[serde(default)]
    pub detected_via: String,
    /// The developer / store launcher, used only as a fallback when the game itself can't start.
    #[serde(default)]
    pub launcher_exe: String,
    /// `exe_path`'s manifest requests administrator rights (`requireAdministrator` / `highestAvailable`).
    #[serde(default)]
    pub requires_admin: bool,
    /// A kernel anti-cheat (ACE, EAC, BattlEye, mhyprot, Vanguard, ...) ships with the game.
    #[serde(default)]
    pub kernel_anticheat: bool,
    /// Direct launch needs the store client (DRM / ownership token): `launch_uri` is used instead.
    #[serde(default)]
    pub needs_store_client: bool,
}

/// How a direct game launch gets the rights its executable asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameElevation {
    /// The manifest asks for nothing special.
    Invoker,
    /// The manifest asks for administrator rights the game doesn't need: started with
    /// `__COMPAT_LAYER=RunAsInvoker` in its own environment, no UAC prompt.
    RunAsInvoker,
    /// Needs administrator rights (kernel anti-cheat): a user-approved `\AetherShell\Games` task.
    Task,
    /// Needs administrator rights and no task is registered: one standard UAC prompt.
    Prompt,
}

/// Where a game can be opened instead of starting its executable: the place that updates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameLauncher<'a> {
    /// Its developer launcher.
    Program(&'a str),
    /// Its page in the Steam library, by app id.
    SteamPage(&'a str),
    /// Its store's run link, which updates the game before starting it.
    Store(&'a str),
}

impl DiscoveredGame {
    /// The game starts by its own executable under `cfg`: the user's choice, else the recommendation.
    pub fn starts_direct(&self, cfg: &GamingConfig) -> bool {
        self.has_exe() && cfg.direct_launch_overrides.get(&self.id).copied().unwrap_or(self.prefer_direct_exe)
    }

    /// Its executable can be started without the store client.
    pub fn can_start_direct(&self) -> bool {
        self.has_exe() && !self.needs_store_client
    }

    fn has_exe(&self) -> bool {
        !self.exe_path.trim().is_empty()
    }

    /// Where this game gets its updates, `None` when nothing but the executable is known.
    pub fn launcher_route(&self) -> Option<GameLauncher<'_>> {
        if self.launcher == GameLauncherKind::Steam {
            let id = self.id.strip_prefix("steam:")?;
            return (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(GameLauncher::SteamPage(id));
        }
        if !self.launcher_exe.is_empty() {
            return Some(GameLauncher::Program(&self.launcher_exe));
        }
        self.launch_uri.contains("://").then_some(GameLauncher::Store(&self.launch_uri))
    }

    /// The elevation route of a direct launch of `exe_path` under `cfg`.
    pub fn elevation(&self, cfg: &GamingConfig) -> GameElevation {
        if !self.requires_admin {
            GameElevation::Invoker
        } else if !self.kernel_anticheat && cfg.run_as_invoker {
            GameElevation::RunAsInvoker
        } else if cfg.elevated_game_tasks.iter().any(|t| {
            t.game_id == self.id && !t.task.is_empty() && t.exe_path.eq_ignore_ascii_case(&self.exe_path)
        }) {
            GameElevation::Task
        } else {
            GameElevation::Prompt
        }
    }
}

/// Where live FPS / frame-time telemetry comes from.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FpsSource {
    #[default]
    None,
    RtssComputed,
    RtssNative,
    PresentMon,
}

/// Non-invasive frame-pacing telemetry derived from present/frame intervals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FramePacingStats {
    pub avg_fps: f32,
    pub one_percent_low_fps: f32,
    pub p99_frame_ms: f32,
    pub stutter_count: u32,
    pub sample_count: u32,
    pub target_cap_fps: Option<u32>,
    pub cap_holding_pct: f32,
    #[serde(default)]
    pub point_one_percent_low_fps: f32,
    #[serde(default)]
    pub live_fps: f32,
    #[serde(default)]
    pub frame_time_ms: f32,
    #[serde(default)]
    pub max_frame_ms: f32,
    #[serde(default)]
    pub hitch_count: u32,
    #[serde(default)]
    pub window_secs: f32,
    #[serde(default)]
    pub source: FpsSource,
    /// Recent frame-time strip for live rendering; never serialised.
    #[serde(skip, default = "empty_strip")]
    pub strip: std::sync::Arc<[u16]>,
}

fn empty_strip() -> std::sync::Arc<[u16]> {
    std::sync::Arc::from([])
}

impl Default for FramePacingStats {
    fn default() -> Self {
        Self {
            avg_fps: 0.0,
            one_percent_low_fps: 0.0,
            p99_frame_ms: 0.0,
            stutter_count: 0,
            sample_count: 0,
            target_cap_fps: None,
            cap_holding_pct: 0.0,
            point_one_percent_low_fps: 0.0,
            live_fps: 0.0,
            frame_time_ms: 0.0,
            max_frame_ms: 0.0,
            hitch_count: 0,
            window_secs: 0.0,
            source: FpsSource::None,
            strip: empty_strip(),
        }
    }
}

/// Live gaming environment state (non-invasive detection only).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GameStatus {
    pub active_game: Option<String>,
    pub game_mode_enabled: bool,
    pub rtss_running: bool,
    pub power_plan_name: String,
}

/// Availability state of the elevated RTSS profile helper.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperState {
    Ready,
    TaskInstalled,
    #[default]
    Missing,
}

/// Per-executable RTSS profile override read from `Profiles\<exe>.cfg`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RtssOverride {
    pub exe: String,
    pub limit: Option<f32>,
    pub stealth: Option<bool>,
}

/// Live process actively hooked by RTSS (`RTSSSharedMemoryV2`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RtssHookedApp {
    pub pid: u32,
    pub exe: String,
    pub fps: f32,
    pub api: u16,
    pub x64: bool,
}

/// Live Medium-IL readout of RTSS state, profile cap, overrides, and hooked games.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RtssLive {
    pub installed: bool,
    pub running: bool,
    pub helper: HelperState,
    pub api_ok: Option<bool>,
    pub global_limit: Option<f32>,
    pub global_from_template: bool,
    pub detection_level: Option<u32>,
    pub overrides: Vec<RtssOverride>,
    pub hooked: Vec<RtssHookedApp>,
}

/// Unified gaming hub snapshot shared across `aether-games` and `aether-shell`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GameState {
    pub status: GameStatus,
    pub discovered: Vec<DiscoveredGame>,
    pub pacing: FramePacingStats,
    pub display_refresh_hz: u32,
    pub recommended_cap_fps: u32,
    pub elevated_helper_available: bool,
    #[serde(default)]
    pub rtss: RtssLive,
}

/// Payload type stored in a privacy-filtered clipboard entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardContentKind {
    #[default]
    Text,
    Image,
    Files,
}

/// Visual/privacy-filtered clipboard history item kept in bounded RAM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub id: u64,
    pub kind: ClipboardContentKind,
    pub preview: String,
    pub text: Option<String>,
    pub files: Vec<String>,
    #[serde(skip)]
    pub image_png: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    #[serde(skip)]
    pub thumb_bgra: Arc<[u8]>,
    pub source_app: String,
    pub captured_epoch: u64,
    pub byte_size: usize,
}

impl Default for ClipboardEntry {
    fn default() -> Self {
        Self {
            id: 0,
            kind: ClipboardContentKind::Text,
            preview: String::new(),
            text: None,
            files: Vec::new(),
            image_png: Arc::from([]),
            width: 0,
            height: 0,
            thumb_bgra: Arc::from([]),
            source_app: String::new(),
            captured_epoch: 0,
            byte_size: 0,
        }
    }
}

/// Running window / pinned item shown on the floating App Dock.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockAppItem {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub exe_path: String,
    pub aumid: Option<String>,
    pub is_active: bool,
    pub is_minimized: bool,
    pub is_cloaked: bool,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub display_name: String,
    /// What opens this window again when its program alone would not: a quoted command line or a
    /// shortcut. Empty for ordinary apps.
    #[serde(default)]
    pub relaunch: String,
    /// Icon file or shortcut that shows this window better than its program does.
    #[serde(default)]
    pub icon_path: String,
}

/// Current phase of the productivity Pomodoro timer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PomodoroPhase {
    #[default]
    Idle,
    Focus,
    Break,
}

/// Snapshot of Pomodoro timer countdown and state.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PomodoroSnapshot {
    pub phase: PomodoroPhase,
    pub remaining_secs: u32,
    pub total_secs: u32,
    pub running: bool,
}

/// Persisted quick task/note item shown in Productivity hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickNote {
    pub id: u64,
    pub text: String,
    pub done: bool,
    pub created_epoch: u64,
}

/// Output from the inline calculator / unit converter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalcResult {
    pub expression: String,
    pub display: String,
    pub copy_value: String,
}

/// Rich inline answer kind displayed above launcher search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerKind {
    Calculation,
    Currency,
    Translation,
}

/// Structured answer card model produced alongside `items[0]` by `aether-launcher` / `worker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherAnswer {
    pub kind: AnswerKind,
    pub source: String,
    pub source_label: String,
    pub result: String,
    pub result_label: String,
    pub note: String,
    pub pending: bool,
    pub stale: bool,
}

/// Visual badge category for launcher search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LauncherCategory {
    Calculator,
    Currency,
    Translation,
    App,
    Command,
    Clipboard,
    WindowAction,
    Hub,
    File,
    Folder,
    Terminal,
    Vpn,
    AudioDevice,
    Quicklink,
    Snippet,
    Emoji,
    Lens,
    Settings,
    Game,
}

impl LauncherCategory {
    /// Short uppercase tag displayed next to each launcher item.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Calculator => "CALC",
            Self::Currency => "FX",
            Self::Translation => "TR",
            Self::App => "APP",
            Self::Command => "CMD",
            Self::Clipboard => "CLIP",
            Self::WindowAction => "WIN",
            Self::Hub => "HUB",
            Self::File => "FILE",
            Self::Folder => "DIR",
            Self::Terminal => "TERM",
            Self::Vpn => "VPN",
            Self::AudioDevice => "AUD",
            Self::Quicklink => "WEB",
            Self::Snippet => "SNIP",
            Self::Emoji => "EMOJI",
            Self::Lens => "LENS",
            Self::Settings => "SET",
            Self::Game => "GAME",
        }
    }

    /// Sentence-case category label for calm UI presentation.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Calculator => "Calculator",
            Self::Currency => "Currency",
            Self::Translation => "Translation",
            Self::App => "Application",
            Self::Command => "Command",
            Self::Clipboard => "Clipboard",
            Self::WindowAction => "Window",
            Self::Hub => "Hub",
            Self::File => "File",
            Self::Folder => "Folder",
            Self::Terminal => "Terminal",
            Self::Vpn => "VPN",
            Self::AudioDevice => "Audio",
            Self::Quicklink => "Quicklink",
            Self::Snippet => "Snippet",
            Self::Emoji => "Emoji",
            Self::Lens => "Screen Lens",
            Self::Settings => "Settings",
            Self::Game => "Game",
        }
    }
}

/// Executable action bound to a launcher result item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum LauncherAction {
    CopyText(String),
    LaunchApp { path: String, args: Option<String> },
    RunCommand(String),
    KillProcess(u32),
    OpenHub(HubTab),
    ReloadConfig,
    OpenConfig,
    RunDebloat,
    OpenPath(String),
    RevealPath(String),
    OpenTerminal { terminal: Option<String>, cwd: Option<String>, admin: bool },
    OpenFileManager { manager: Option<String>, path: String },
    StartEverything,
    VpnToggle(String),
    LaunchLocalSend,
    RefreshAiUsage,
    SwitchAudioOutput(String),
    OpenUrl(String),
    LaunchAppAdmin { path: String },
    LensCapture,
    LensColorPick,
    ToggleWinKey,
    OpenSettings,
    DisplaySettings,
    ManageWidgets,
    LaunchGame(String),
    OpenSystemSetting(String),
    AdjustMouseScroll(u32),
    AdjustMouseSpeed(u32),
    ToggleEnhancePointerPrecision,
    ToggleWindowsTheme,
    SetDisplayRefresh { device: String, hz: u32 },
    ToggleDock,
    /// Win+W picker row: bring this top-level window (raw `HWND`) to the front. Session only.
    #[serde(skip)]
    FocusWindow(isize),
}

/// Ranked launcher result row rendered inside the launcher overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherItem {
    pub title: String,
    pub subtitle: String,
    pub category: LauncherCategory,
    pub score: i32,
    pub action: LauncherAction,
}

/// Typed interactive hit-target identifier shared across `aether-ui` widgets and surfaces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActionId(pub u32);

/// Dynamically editable setting value emitted by the Settings UI schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SettingValue {
    Bool(bool),
    Int(i64),
    Float(f32),
    Text(String),
    Choice(String),
}

/// Widget descriptor for a schema-driven settings row.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingKind {
    Toggle,
    Slider { min: f32, max: f32, step: f32, suffix: &'static str },
    Dropdown { choices: &'static [(&'static str, &'static str)] },
    Text { placeholder: &'static str },
    IconPicker,
    Action { button_label: &'static str },
}

/// Declarative specification for a searchable Settings control row.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingSpec {
    pub id: &'static str,
    pub section: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub keywords: &'static [&'static str],
    pub kind: SettingKind,
    pub requires_restart: bool,
    pub elevated_note: Option<&'static str>,
}

/// Whether `ShellExecute` should get no verb for `target`: shortcuts and Start menu items.
///
/// The default action of both is to open. Asked for `"open"` by name, Windows builds the whole
/// context menu and leaves 10 to 65 registry keys open in our process with every launch.
pub fn opens_without_verb(target: &str) -> bool {
    let t = target.trim().trim_matches('"').to_ascii_lowercase();
    t.ends_with(".lnk") || t.starts_with(r"shell:appsfolder\")
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_shortcuts_and_start_items_open_without_a_verb() {
        for t in [r"C:\Menu\App.LNK", r#""C:\a b.lnk""#, r"shell:AppsFolder\Family_1!App"] {
            assert!(super::opens_without_verb(t), "{t}");
        }
        for t in ["notes.txt", r"C:\app.exe", "ms-settings:display", "shell:Downloads", "https://example.com/a.lnk?x", ""] {
            assert!(!super::opens_without_verb(t), "{t}");
        }
    }

    use super::*;

    #[test]
    fn hearth_is_default_theme_and_cycles_all() {
        assert_eq!(ThemeName::default(), ThemeName::Hearth);
        assert_eq!(ThemeName::all().len(), 11);
        let mut t = ThemeName::Slate;
        for _ in ThemeName::all() {
            t = t.next();
        }
        assert_eq!(t, ThemeName::Slate);
        assert_ne!(ThemeName::Slate.accent2(), 0);
        assert_ne!(ThemeName::Slate.surface_hi(), 0);
        assert_eq!(ThemeName::CarbonGlass.label(), "Carbon Glass");
        assert_ne!(ThemeName::CarbonGlass.palette().bar_bg, 0);
    }

    #[test]
    fn tokens_apply_accent_and_keep_light_surfaces_readable() {
        let mut cfg = Config { theme: ThemeName::Snow, ..Config::default() };
        let base = DesignTokens::from_config(&cfg);
        assert_eq!(base.palette.accent, ThemeName::Snow.palette().accent);
        cfg.appearance.accent = AccentChoice::Custom;
        cfg.appearance.custom_accent = "#E0457B".into();
        let t = DesignTokens::from_config(&cfg);
        assert_eq!((t.palette, t.selected_bg, t.on_accent), {
            let r = cfg.resolved_theme();
            (r.palette, r.selected_bg, r.on_accent)
        });
        assert_ne!(t.palette.accent, base.palette.accent);
        assert_eq!(cfg.theme_palette().accent, t.palette.accent);
        // Light themes never go true-black (OLED) or see-through (Glass at minimum opacity).
        for style in [SurfaceStyle::Oled, SurfaceStyle::Glass, SurfaceStyle::Matte] {
            cfg.appearance.surface_style = style;
            cfg.opacity = 0.5;
            let p = DesignTokens::from_config(&cfg).palette;
            assert!(p.panel_bg & 0xFF >= 0xF0 && p.bar_bg & 0xFF >= 0xE6, "{style:?}");
            assert_eq!(p.panel_bg >> 8, ThemeName::Snow.palette().panel_bg >> 8, "{style:?}");
        }
        // Dark themes keep the true-black OLED surface.
        cfg.theme = ThemeName::Glacier;
        cfg.appearance.surface_style = SurfaceStyle::Oled;
        assert_eq!(DesignTokens::from_config(&cfg).palette.bar_bg, 0x000000F5);
    }

    #[test]
    fn appearance_accent_round_trips_and_tolerates_bad_values() {
        let mut cfg = Config::default();
        assert_eq!((cfg.appearance.accent, cfg.appearance.custom_accent.as_str()), (AccentChoice::Theme, DEFAULT_CUSTOM_ACCENT));
        (cfg.theme, cfg.appearance.accent, cfg.appearance.custom_accent) = (ThemeName::Snow, AccentChoice::Custom, "#123ABC".into());
        let txt = toml::to_string(&cfg).unwrap();
        assert!(txt.contains("theme = \"snow\"") && txt.contains("accent = \"custom\"") && txt.contains("custom_accent = \"#123ABC\""));
        let back: Config = toml::from_str(&txt).unwrap();
        assert_eq!((back.theme, back.appearance.accent, back.appearance.custom_accent.as_str()), (ThemeName::Snow, AccentChoice::Custom, "#123ABC"));
        let odd: Config = toml::from_str("theme = \"glacier\"\n[appearance]\naccent = 7\n").unwrap();
        assert_eq!((odd.theme, odd.appearance.accent, odd.appearance.custom_accent.as_str()), (ThemeName::Glacier, AccentChoice::Theme, DEFAULT_CUSTOM_ACCENT));
        let future: Config = toml::from_str("[appearance]\naccent = \"neon\"\ncustom_accent = \"zz\"\n").unwrap();
        assert_eq!(future.appearance.accent, AccentChoice::Theme);
        assert_eq!(DesignTokens::from_config(&future).palette, ThemeName::Hearth.palette());
    }

    #[test]
    fn hub_tab_gaming_and_obs_deserialize() {
        let gaming: HubTab = serde_json::from_str("\"gaming\"").unwrap();
        let obs_legacy: HubTab = serde_json::from_str("\"obs_gaming\"").unwrap();
        let obs: HubTab = serde_json::from_str("\"obs\"").unwrap();
        assert_eq!(gaming, HubTab::Gaming);
        assert_eq!(obs_legacy, HubTab::Gaming);
        assert_eq!(obs, HubTab::Gaming);
        assert_eq!(HubTab::ALL.len(), 9);
        let corner: CornerAction = serde_json::from_str("\"obs\"").unwrap();
        assert_eq!(corner, CornerAction::Gaming);
    }

    #[test]
    fn old_config_toml_deserializes_with_v4_defaults() {
        let old = r#"
monitor = "secondary"
edge = "top"
bar_height = 28
theme = "obsidian"
launcher_hotkey = "Alt+Space"
calendar_feeds = [{ name = "Work", kind = "dayforce", source = "https://example.invalid/a.ics" }]

[obs]
port = 4455

[media]
discord_limit_mb = 8
watch_obs = true
replay_toast_secs = 6

[apps]
files_internal = true
"#;
        // Retired keys (OBS, calendars, media library, Aether apps) still load.
        let cfg: Config = toml::from_str(old).unwrap();
        assert_eq!(cfg.theme, ThemeName::Obsidian);
        assert_eq!(cfg.preferred_terminal, "wt.exe");
        assert_eq!(cfg.preferred_file_manager, "auto");
        assert!(cfg.animations_enabled);
        assert!(cfg.auto_discover_t3_caches);
        assert!(!cfg.favorite_folders.is_empty());
        assert_eq!(cfg.desktop.taskbar_mode, TaskbarMode::Untouched);
        assert!(!cfg.hot_corners.enabled);
        assert!(!cfg.dock.enabled);
        assert!(cfg.media.watch_downloads);
        assert!(!cfg.media.clipboard_disk_cache);
        let tokens = DesignTokens::from_config(&cfg);
        assert!(tokens.corner_radius <= 16.0);
        assert_eq!(DesignTokens::snap_weight(460), 500);
    }

    #[test]
    fn launcher_action_roundtrip() {
        let action = LauncherAction::OpenTerminal {
            terminal: Some("pwsh.exe".into()),
            cwd: Some(r"C:\Users\me".into()),
            admin: true,
        };
        let json = serde_json::to_string(&action).unwrap();
        let back: LauncherAction = serde_json::from_str(&json).unwrap();
        assert_eq!(back, action);
        assert_eq!(LauncherCategory::File.tag(), "FILE");
        assert_eq!(LauncherCategory::Terminal.tag(), "TERM");
        assert_eq!(LauncherCategory::Settings.tag(), "SET");
        assert_eq!(LauncherCategory::Game.tag(), "GAME");
    }

    fn win(id: &str, kind: &str, mins: u32, used: f32, reset: Option<&str>) -> AiWindowLimit {
        AiWindowLimit {
            id: id.into(),
            kind: kind.into(),
            window_mins: mins,
            used_percent: used,
            resets_at_iso: reset.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn left_percent_clamps() {
        assert_eq!(win("", "", 0, 30.0, None).left_percent(), 70.0);
        assert_eq!(win("", "", 0, 130.0, None).left_percent(), 0.0);
        assert_eq!(win("", "", 0, -5.0, None).left_percent(), 100.0);
    }

    #[test]
    fn left_at_resets_expired_windows() {
        let now = iso_to_epoch("2026-11-29T00:00:00Z").unwrap();
        assert_eq!(now, 1_795_910_400);
        assert_eq!(iso_to_epoch("2026-11-29T02:00:00.123+02:00"), Some(now));
        assert_eq!(win("", "", 0, 90.0, Some("2026-11-28T23:59:59Z")).left_at(now), 100.0);
        assert_eq!(win("", "", 0, 90.0, Some("2026-11-29T00:00:01Z")).left_at(now), 10.0);
        assert_eq!(win("", "", 0, 90.0, Some("garbage")).left_at(now), 10.0);
    }

    #[test]
    fn span_detection() {
        use WindowSpan::*;
        assert_eq!(win("five_hour", "weekly", 0, 0.0, None).span(), FiveHour);
        assert_eq!(win("primary", "", 0, 0.0, None).span(), FiveHour);
        assert_eq!(win("primary", "monthly", 43_200, 0.0, None).span(), Other);
        assert_eq!(win("primary", "", 43_200, 0.0, None).span(), Other);
        assert_eq!(win("seven_day", "session", 0, 0.0, None).span(), Weekly);
        assert_eq!(win("secondary", "", 0, 0.0, None).span(), Weekly);
        assert_eq!(win("x", "session", 10_080, 0.0, None).span(), FiveHour);
        assert_eq!(win("x", "weekly", 300, 0.0, None).span(), Weekly);
        assert_eq!(win("x", "", 300, 0.0, None).span(), FiveHour);
        assert_eq!(win("x", "", 10_080, 0.0, None).span(), Weekly);
        assert_eq!(win("x", "", 1440, 0.0, None).span(), Other);
        assert_eq!(win("x", "", 0, 0.0, None).span(), Other);
    }

    #[test]
    fn min_left_checks_all_live_windows_and_skips_expired() {
        let now = iso_to_epoch("2026-11-29T00:00:00Z").unwrap();
        let mut a = AiAccountUsage {
            windows: vec![
                win("seven_day_opus", "model", 10_080, 99.0, Some("2026-11-30T00:00:00Z")),
                win("five_hour", "session", 300, 20.0, Some("2026-11-29T05:00:00Z")),
                win("seven_day", "weekly", 10_080, 60.0, Some("2026-12-01T00:00:00Z")),
            ],
            ..Default::default()
        };
        assert_eq!(a.five_hour().map(|w| w.used_percent), Some(20.0));
        assert_eq!(a.weekly().map(|w| w.used_percent), Some(60.0));
        // Tightest across ALL live windows (Opus 99% used -> 1% left).
        assert_eq!(a.min_left(now), Some(1.0));
        // Expired windows do not fabricate 100% left or count as live limits.
        a.windows[0].resets_at_iso = Some("2026-11-28T23:00:00Z".into());
        assert!(a.windows[0].is_expired(now));
        assert_eq!(a.min_left(now), Some(40.0));
        // When all windows have expired, min_left returns None ("Needs refresh").
        a.windows.truncate(1);
        assert_eq!(a.min_left(now), None);
        a.windows.clear();
        assert_eq!(a.min_left(now), None);
    }

    #[test]
    fn deprecated_providers_untracked() {
        assert!(!AiProviderKind::Gemini.is_tracked());
        assert!(!AiProviderKind::Antigravity.is_tracked());
        assert!(AiProviderKind::Claude.is_tracked() && AiProviderKind::ChatGpt.is_tracked());
    }

    #[test]
    fn v42_config_defaults() {
        let c: Config = toml::from_str("").unwrap();
        assert_eq!(c.screenshots_dir, "");
        assert!(c.media.capture_popups && c.dock.stacks && !c.gaming.presentmon_fallback);
        let c: Config = toml::from_str(r"screenshots_dir = 'D:\Shots'").unwrap();
        assert_eq!(c.screenshots_dir, r"D:\Shots");
        let p = FramePacingStats::default();
        assert_eq!((p.source, p.strip.len()), (FpsSource::None, 0));
        let back: FramePacingStats = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn default_config_keeps_every_os_replacement_off_and_is_generic() {
        let c = Config::default();
        assert!(!c.replace_win_key, "replace_win_key");
        assert!(!c.desktop.replace_win_s, "replace_win_s");
        assert_eq!(c.desktop.taskbar_mode, TaskbarMode::Untouched, "taskbar_mode");
        assert!(!c.dock.enabled, "dock.enabled");
        assert!(!c.hot_corners.enabled, "hot_corners.enabled");
        assert!(!c.desktop.win_n_button, "win_n_button");
        assert!(!c.media.clipboard_disk_cache, "clipboard_disk_cache");
        assert!(OsSurfaceState::from_config(&c).all_off());
        // Same from an empty file.
        assert!(OsSurfaceState::from_config(&toml::from_str::<Config>("").unwrap()).all_off());

        assert_eq!(c.monitor, MonitorTarget::Primary);
        assert_eq!(c.preferred_file_manager, "auto");
        assert!(c.everything_exe.is_empty() && c.game_executables.is_empty());
        assert_eq!(c.pinned_apps, ["explorer.exe", "wt.exe", "ms-settings:"]);
        assert!(c.favorite_folders.iter().all(|f| f.name != "AetherShell"));
        assert!(!c.dock.trash && c.dock.stacks && c.dock.auto_hide);
        assert_eq!(c.dock.folder_list(), ["screenshots", "downloads"]);
        assert_eq!((c.config_version, c.bar_layout.version), (CONFIG_VERSION, BAR_LAYOUT_VERSION));
        // No developer checkout path is baked into the defaults.
        // `Debug` escapes `\` as `\\`; normalize separators before matching.
        let dbg = format!("{c:?}").replace(r"\\", r"\").replace('/', r"\").to_ascii_lowercase();
        assert!(!dbg.contains(r"documents\aethershell") && !dbg.contains(r"target\release"));
    }

    #[test]
    fn dock_folders_are_added_once_and_come_back_after_the_last() {
        let mut d: DockConfig = toml::from_str("folders = [' screenshots ', '', 'Screenshots', 'D:\\Work']").unwrap();
        assert_eq!(d.folder_list(), ["screenshots", r"D:\Work"]);
        assert!(!d.add_folder(r"d:\work") && !d.add_folder("  ") && d.add_folder(DockConfig::DOWNLOADS));
        for i in 0..20 {
            d.add_folder(&format!(r"D:\{i}"));
        }
        assert_eq!(d.folder_list().len(), DockConfig::FOLDERS_MAX);
        for f in d.folder_list().into_iter().map(String::from).collect::<Vec<_>>() {
            assert!(d.stacks);
            d.remove_folder(&f);
        }
        assert!(!d.stacks && d.folders == DockConfig::default_folders());
    }

    #[test]
    fn bar_module_ids_roundtrip_including_unknown_and_custom() {
        let text = r#"
version = 5
[[modules]]
id = "app_title"
[[modules]]
id = "status_cluster"
[[modules]]
id = "hologram_from_v9"
[[modules]]
id = { custom = "weather" }
[[modules]]
id = "clock"
"#;
        let l: BarLayoutConfig = toml::from_str(text).unwrap();
        let ids: Vec<_> = l.modules.iter().map(|m| m.id.clone()).collect();
        assert_eq!(
            ids,
            [
                BarModuleId::AppTitle,
                BarModuleId::StatusCluster,
                BarModuleId::Unknown("hologram_from_v9".into()),
                BarModuleId::Custom("weather".into()),
                BarModuleId::Clock
            ]
        );
        let back: BarLayoutConfig = toml::from_str(&toml::to_string(&l).unwrap()).unwrap();
        assert_eq!(back, l);
        let json = serde_json::to_string(&BarModuleId::Unknown("x".into())).unwrap();
        assert_eq!(json, "\"x\"");
        assert_eq!(serde_json::to_string(&BarModuleId::Custom("w".into())).unwrap(), r#"{"custom":"w"}"#);
        assert_eq!(serde_json::from_str::<BarModuleId>("\"ai_usage\"").unwrap(), BarModuleId::AiUsage);
        // A layout table without `version` predates v5.
        let old: BarLayoutConfig = toml::from_str("[[modules]]\nid = \"cpu\"\n").unwrap();
        assert_eq!(old.version, 0);
    }

    #[test]
    fn v4_and_v5_layouts() {
        let v4 = BarLayoutConfig::v4_default();
        assert_eq!((v4.version, v4.modules.len()), (0, 18));
        assert!(v4.modules.iter().all(|m| BarModuleId::from_key(m.id.key().unwrap()) == m.id));
        let v5 = BarLayoutConfig::v5_0_default();
        assert_eq!((v5.version, v5.modules.len()), (5, 22));
        let visible = |z: BarZone| -> Vec<BarModuleId> {
            let mut v: Vec<_> = v5.modules.iter().filter(|m| m.visible && m.zone == z).collect();
            v.sort_by_key(|m| m.order);
            v.into_iter().map(|m| m.id.clone()).collect()
        };
        use BarModuleId::*;
        assert_eq!(visible(BarZone::Left), [Launcher, AppTitle, Focus]);
        assert_eq!(visible(BarZone::Center), [Clock, Island]);
        assert_eq!(visible(BarZone::Right), [Gaming, Unknown("obs".into()), Captures, TrayPeek, StatusCluster]);
        assert!(v5.modules.iter().filter(|m| m.id.is_telemetry()).all(|m| !m.visible));
        // Every v4 module is still listed so the composer can re-enable it.
        assert!(v4.modules.iter().all(|m| v5.modules.iter().any(|n| n.id == m.id)));
    }

    fn visible_ids(l: &BarLayoutConfig, z: BarZone) -> Vec<BarModuleId> {
        let mut v: Vec<_> = l.modules.iter().filter(|m| m.visible && m.zone == z).collect();
        v.sort_by_key(|m| m.order);
        v.into_iter().map(|m| m.id.clone()).collect()
    }

    #[test]
    fn v51_layout_is_unchanged_and_workspace_adds_only_optional_shortcuts() {
        use BarModuleId::*;
        let v51 = BarLayoutConfig::v51_default();
        assert_eq!(BarLayoutConfig::default(), v51);
        assert_eq!((v51.version, v51.modules.len(), BAR_LAYOUT_VERSION), (6, 21, 6));
        assert_eq!(v51.quick_action, QuickActionPref::Auto);
        assert_eq!(visible_ids(&v51, BarZone::Left), [Launcher, AppTitle]);
        assert_eq!(visible_ids(&v51, BarZone::Center), [Clock, QuickAction, Island]);
        assert_eq!(visible_ids(&v51, BarZone::Right), [Gaming, TrayPeek, StatusCluster]);
        let clock = v51.modules.iter().find(|m| m.id == Clock).unwrap();
        assert_eq!(clock.display_mode, BarDisplayMode::TextOnly);
        let workspace = BarLayoutConfig::workspace();
        assert_eq!(visible_ids(&workspace, BarZone::Left), [Launcher, Spotlight, WindowPicker, AppTitle]);
        assert_eq!(visible_ids(&workspace, BarZone::Center), [QuickAction, Island, QuickNote]);
        assert_eq!(visible_ids(&workspace, BarZone::Right), [Gaming, TrayPeek, StatusCluster, Clock, ShowDesktop]);
        assert_eq!(workspace.modules.len(), v51.modules.len() + BarLayoutConfig::SHORTCUTS.len());
        let back: BarLayoutConfig = toml::from_str(&toml::to_string(&workspace).unwrap()).unwrap();
        assert_eq!(back, workspace);
        for (key, id) in BarModuleId::NAMED.iter() {
            assert_eq!(workspace.modules.iter().filter(|m| m.id == *id).count(), 1, "{key}");
            assert_eq!(v51.modules.iter().any(|m| m.id == *id), !BarLayoutConfig::SHORTCUTS.contains(id));
            assert_eq!(BarModuleId::from_key(key), *id);
        }
        assert!(v51.modules.iter().filter(|m| m.id.is_telemetry()).all(|m| !m.visible));
        let t = BarLayoutConfig::telemetry();
        assert_eq!(visible_ids(&t, BarZone::Left), [Launcher, AppTitle, Cpu, Ram, Gpu]);
        assert_eq!(t.modules.len(), v51.modules.len());
        let back: BarLayoutConfig = toml::from_str(&toml::to_string(&v51).unwrap()).unwrap();
        assert_eq!(back, v51);
        assert_eq!(serde_json::to_string(&QuickAction).unwrap(), "\"quick_action\"");
    }

    #[test]
    fn v51_desktop_flags_default_off_and_monitor_all_roundtrips() {
        let c = Config::default();
        let d = &c.desktop;
        assert!(!d.hide_desktop_icons && !d.shell_chords && !d.replace_osd && !d.pass_media_keys && !d.alt_tab);
        assert!(d.restore_monitor.is_none() && d.tray_uia);
        assert!(!c.show_seconds);
        let empty: Config = toml::from_str("[desktop]\nreplace_win_s = false\n").unwrap();
        assert!(empty.desktop.tray_uia && !empty.desktop.shell_chords);
        let all: Config = toml::from_str("monitor = \"all\"\n[desktop]\nrestore_monitor = \"secondary\"\n").unwrap();
        assert_eq!(all.monitor, MonitorTarget::All);
        assert_eq!(all.desktop.restore_monitor, Some(MonitorTarget::Secondary));
        let text = toml::to_string(&all).unwrap();
        assert!(text.contains("monitor = \"all\""), "{text}");
        let dev: Config = toml::from_str("[monitor]\ndevice = 'DISPLAY2'\n").unwrap();
        assert!(matches!(dev.monitor, MonitorTarget::Device(_)));
    }

    #[test]
    fn hub_tab_canonical_keeps_serde_variants() {
        for tab in HubTab::ALL {
            let json = serde_json::to_string(tab).unwrap();
            assert_eq!(serde_json::from_str::<HubTab>(&json).unwrap(), *tab);
            assert!(!tab.canonical().is_legacy(), "{tab:?}");
            assert_eq!(tab.canonical() == *tab, !tab.is_legacy());
        }
        assert_eq!(HubTab::Productivity.canonical(), HubTab::Schedule);
        assert_eq!(HubTab::Metrics.canonical(), HubTab::Gaming);
    }
}
