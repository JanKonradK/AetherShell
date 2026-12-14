//! Empty-query Start Deck: one strip of pins and a short list of suggestions.
//!
//! [`idle_entries`] is the only model. Layout, icons, keyboard navigation, the context menu and
//! Enter all index the same slice, so nothing invisible can ever be launched.

use std::collections::HashMap;
use std::path::Path;

use aether_launcher::indexer::is_setup_noise;
use aether_types::{
    AiUsageSnapshot, AppRef, Config, DesignTokens, HubTab, LauncherAction, LauncherCategory, LauncherItem,
    ScheduleSnapshot,
    ThemePalette,
};
use aether_ui::scene::{inner_radius, BitmapData};

use crate::launcher_widgets as lw;
use crate::scene::{Align, Canvas, Cmd, Font, Rect};

/// Bitmaps ready to draw, by the path they were requested for.
pub type IconMap = HashMap<String, BitmapData>;

/// Pin tiles in the strip.
pub const MAX_PINS: usize = 7;
/// Suggestion rows below the strip, or on their own when nothing is pinned.
pub const ROWS_WITH_PINS: usize = 5;
pub const ROWS_ALONE: usize = 8;
/// Icon sizes in DIPs.
pub const PIN_ICON: f32 = 40.0;
pub const ROW_ICON: f32 = 22.0;
/// Horizontal inset of list rows from the window edge.
pub const ROW_INSET: f32 = 8.0;

const M: f32 = 16.0;
const GAP: f32 = 8.0;
const LABEL_Y: f32 = 66.0;
const STRIP_Y: f32 = 86.0;
const TILE_H: f32 = 88.0;
const SUGGESTED_Y: f32 = 184.0;
const ROW_H: f32 = 38.0;
/// An event this close counts as imminent.
const SOON_SECS: i64 = 3600;

/// One thing the idle launcher offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleEntry {
    pub title: String,
    pub action: LauncherAction,
    /// Local path whose shell icon represents the entry.
    pub icon: Option<String>,
    /// Shortcut or category on the right of a suggestion.
    pub hint: String,
    pub pinned: bool,
    /// True when backed by real launch / usage frecency (switches heading to "Most used").
    pub frequent: bool,
}

impl IdleEntry {
    fn new(title: String, action: LauncherAction, hint: String, pinned: bool, frequent: bool) -> Self {
        let icon = icon_path(&action).map(str::to_string);
        Self { title, action, icon, hint, pinned, frequent }
    }
}

/// Pins first, then suggestions, exactly as drawn. `items` are the blank-query results.
pub fn idle_entries(cfg: &Config, items: &[LauncherItem]) -> Vec<IdleEntry> {
    let mut out: Vec<IdleEntry> = Vec::new();
    for key in pin_keys(cfg) {
        let raw = key.as_str();
        if out.len() == MAX_PINS {
            break;
        }
        let (title, action) = resolve_pin(raw, cfg);
        if !out.iter().any(|e| e.action == action) {
            out.push(IdleEntry::new(title, action, String::new(), true, false));
        }
    }

    let tools = [
        ("Screen Lens", LauncherAction::LensCapture, cfg.lens_hotkey.as_str()),
        ("Color Picker", LauncherAction::LensColorPick, "Win+Alt+C"),
    ];
    let rows = if out.is_empty() { ROWS_ALONE } else { ROWS_WITH_PINS };
    let apps_end = out.len() + rows - tools.len();
    let tools: Vec<IdleEntry> = tools
        .into_iter()
        .filter(|(_, action, _)| !out.iter().any(|e| e.action == *action))
        .map(|(title, action, hint)| IdleEntry::new(title.into(), action, hint.into(), false, false))
        .collect();

    for item in items {
        if out.len() >= apps_end {
            break;
        }
        let LauncherAction::LaunchApp { path, .. } = &item.action else { continue };
        let noise = is_setup_noise(&item.title, path)
            || (looks_like_path(&item.subtitle) && is_setup_noise(&item.title, &item.subtitle));
        let shown = out.iter().any(|e| e.action == item.action || e.title.eq_ignore_ascii_case(&item.title));
        if item.category == LauncherCategory::App && !noise && !shown {
            out.push(IdleEntry::new(
                item.title.clone(),
                item.action.clone(),
                item.category.label().into(),
                false,
                item.score >= 40,
            ));
        }
    }
    out.extend(tools);
    out
}

/// Direction of one idle navigation key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleKey {
    Left,
    Right,
    Up,
    Down,
}

fn pin_count(entries: &[IdleEntry]) -> usize {
    entries.iter().take_while(|e| e.pinned).count()
}

/// Entry reached from `sel`: ←/→ walk the pins, ↓ enters the rows, ↑ returns to the pins.
pub fn step_idle(entries: &[IdleEntry], sel: usize, key: IdleKey) -> usize {
    let len = entries.len();
    if len == 0 {
        return 0;
    }
    let pins = pin_count(entries);
    let sel = sel.min(len - 1);
    match key {
        IdleKey::Left if sel < pins => sel.saturating_sub(1),
        IdleKey::Right if sel < pins => (sel + 1).min(pins - 1),
        IdleKey::Left | IdleKey::Right => sel,
        IdleKey::Down if sel < pins => pins.min(len - 1).max(sel),
        IdleKey::Down => (sel + 1) % len,
        IdleKey::Up if sel < pins => len - 1,
        IdleKey::Up if sel == pins && pins > 0 => 0,
        IdleKey::Up => (sel + len - 1) % len,
    }
}

// ---------- Footer glance ----------

/// The one thing worth mentioning at rest; clicking it opens `tab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glance {
    pub text: String,
    /// Needs action (warn ink) rather than plain information.
    pub alert: bool,
    pub tab: HubTab,
}

/// Current event, else an event within the hour, else an exhausted AI fleet, else nothing.
pub fn glance(schedule: &ScheduleSnapshot, ai: &AiUsageSnapshot, now: i64) -> Option<Glance> {
    let event = |text: String| Some(Glance { text, alert: false, tab: HubTab::Schedule });
    if let Some(ev) = &schedule.current_event {
        return event(format!("{} · now", ev.title));
    }
    if let Some(ev) = &schedule.next_event {
        let left = ev.start_epoch - now;
        if (0..=SOON_SECS).contains(&left) && !ev.all_day {
            return event(format!("{} · in {} min", ev.title, (left + 59) / 60));
        }
    }
    let (ready, total, lefts) = crate::bar_ui::ai_ready_counts(ai);
    let any_err = ai.accounts.iter().any(|a| a.error.is_some());
    let any_live = lefts.iter().any(Option::is_some);
    (total > 0 && ready == 0 && (any_err || any_live)).then(|| Glance {
        text: if any_live { "AI · 0% left" } else { "AI · check failed" }.into(),
        alert: true,
        tab: HubTab::AiUsage,
    })
}

// ---------- Pins ----------

/// Display title and action of one `pinned_apps` entry.
pub fn resolve_pin(raw: &str, cfg: &Config) -> (String, LauncherAction) {
    use LauncherAction as A;
    let target = raw.trim();
    let lower = target.to_ascii_lowercase();
    let (title, action) = match lower.as_str() {
        "aether:lens" => ("Screen Lens", A::LensCapture),
        "aether:color" => ("Color Picker", A::LensColorPick),
        "aether:win_key" => ("Win key", A::ToggleWinKey),
        "aether:settings" => ("Settings", A::OpenSettings),
        "aether:dock" => ("App Dock", A::ToggleDock),
        "aether:terminal" | "wt.exe" => (
            "Terminal",
            A::OpenTerminal { terminal: Some(cfg.preferred_terminal.clone()), cwd: None, admin: false },
        ),
        "aether:files" => (
            "Files",
            A::OpenFileManager {
                manager: Some(cfg.preferred_file_manager.clone()),
                path: cfg.favorite_folders.first().map_or_else(|| r"C:\".into(), |f| f.path.clone()),
            },
        ),
        "aether:obs" | "obs64.exe" => ("OBS Studio", A::ObsLaunch(None)),
        "localsend_app.exe" => ("LocalSend", A::LaunchLocalSend),
        "aether:ai" => ("AI Usage", A::OpenHub(HubTab::AiUsage)),
        "aether:schedule" => ("Schedule", A::OpenHub(HubTab::Schedule)),
        "aether:audio" => ("Audio Mixer", A::OpenHub(HubTab::Audio)),
        "aether:network" => ("Network", A::OpenHub(HubTab::Network)),
        "aether:captures" => ("Captures", A::OpenHub(HubTab::Captures)),
        "aether:notes" | "aether:focus" => ("Focus", A::OpenHub(HubTab::Productivity)),
        "aether:metrics" => ("Metrics", A::OpenHub(HubTab::Metrics)),
        "aether:gaming" => ("Gaming", A::OpenHub(HubTab::Gaming)),
        "aether:obs_hub" => ("OBS hub", A::OpenHub(HubTab::Obs)),
        "aether:files_hub" => ("Files hub", A::OpenHub(HubTab::Files)),
        _ if lower.starts_with("http://") || lower.starts_with("https://") => {
            return (url_title(target), A::OpenUrl(target.to_string()));
        }
        // Packaged and AppsFolder apps launch (and count as recent) like any other app.
        _ if is_apps_folder(target) => {
            return (uri_title(target), A::LaunchApp { path: target.to_string(), args: None });
        }
        _ if lower.starts_with("shell:") || lower.starts_with("ms-settings:") => {
            return (uri_title(target), A::OpenPath(target.to_string()));
        }
        _ => return (pin_title(target), A::LaunchApp { path: target.to_string(), args: None }),
    };
    (title.to_string(), action)
}

/// File stem, so neither a folder nor `.lnk` / `.exe` ever shows.
fn pin_title(target: &str) -> String {
    Path::new(target).file_stem().map_or_else(|| "App".into(), |s| s.to_string_lossy().into_owned())
}

fn url_title(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.trim_start_matches("www.").to_string()
}

/// Last readable part of a `shell:` / `ms-settings:` target.
fn uri_title(uri: &str) -> String {
    let rest = uri.split_once(':').map_or(uri, |(_, r)| r);
    let leaf = rest.rsplit(['\\', '/']).next().unwrap_or(rest);
    let name = leaf.split(['!', '_']).next().unwrap_or(leaf);
    if name.is_empty() {
        "System".into()
    } else {
        name.to_string()
    }
}

/// `pinned_apps` entry that reproduces `action`; `None` when it cannot be pinned.
pub fn pin_key(action: &LauncherAction) -> Option<String> {
    use LauncherAction as A;
    let key = match action {
        A::LaunchApp { path, args: None } | A::OpenPath(path) => path.as_str(),
        A::OpenUrl(url) => url.as_str(),
        A::LensCapture => "aether:lens",
        A::LensColorPick => "aether:color",
        A::ToggleWinKey => "aether:win_key",
        A::OpenSettings => "aether:settings",
        A::ToggleDock => "aether:dock",
        A::OpenHub(HubTab::AiUsage) => "aether:ai",
        A::OpenHub(HubTab::Schedule) => "aether:schedule",
        A::OpenHub(HubTab::Audio) => "aether:audio",
        A::OpenHub(HubTab::Network) => "aether:network",
        A::OpenHub(HubTab::Captures) => "aether:captures",
        A::OpenHub(HubTab::Productivity) => "aether:focus",
        A::OpenHub(HubTab::Metrics) => "aether:metrics",
        A::OpenHub(HubTab::Gaming) => "aether:gaming",
        A::OpenHub(HubTab::Obs) => "aether:obs_hub",
        A::OpenHub(HubTab::Files) => "aether:files_hub",
        _ => return None,
    };
    let key = key.trim();
    (!key.is_empty()).then(|| key.to_string())
}

fn pin_matches(raw: &str, action: &LauncherAction, cfg: &Config) -> bool {
    resolve_pin(raw, cfg).1 == *action || pin_key(action).is_some_and(|k| k.eq_ignore_ascii_case(raw.trim()))
}

/// `shell:AppsFolder\<id>` target.
pub fn is_apps_folder(target: &str) -> bool {
    target.get(..17).is_some_and(|p| p.eq_ignore_ascii_case(r"shell:AppsFolder\")) && target.len() > 17
}

/// Pin key of one `[app_menu] pinned` entry (what [`resolve_pin`] reads).
pub fn ref_key(r: &AppRef) -> String {
    match r {
        AppRef::Lnk(p) | AppRef::Exe(p) => p.to_string_lossy().trim().to_string(),
        AppRef::Aumid(id) if id.trim().to_ascii_lowercase().starts_with("shell:") => id.trim().to_string(),
        AppRef::Aumid(id) => format!(r"shell:AppsFolder\{}", id.trim()),
    }
}

/// `[app_menu] pinned` entry for a pin key; [`ref_key`] is its inverse.
pub fn key_ref(key: &str) -> AppRef {
    let key = key.trim();
    if is_apps_folder(key) {
        return AppRef::Aumid(key[17..].into());
    }
    AppRef::from_legacy(key)
}

/// The App Menu pins (`[app_menu] pinned`, seeded from v4 `pinned_apps` by the config loader)
/// as pin keys, blank and duplicate entries dropped.
pub fn pin_keys(cfg: &Config) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in cfg.app_menu.pinned.iter().map(ref_key).filter(|k| !k.is_empty()) {
        if !out.iter().any(|k| k.eq_ignore_ascii_case(&key)) {
            out.push(key);
        }
    }
    out
}

pub fn is_pinned(cfg: &Config, action: &LauncherAction) -> bool {
    pin_keys(cfg).iter().any(|raw| pin_matches(raw, action, cfg))
}

/// `[app_menu] pinned` without every entry that resolves to `action`.
pub fn without_pin(cfg: &Config, action: &LauncherAction) -> Vec<AppRef> {
    cfg.app_menu.pinned.iter().filter(|r| !pin_matches(&ref_key(r), action, cfg)).cloned().collect()
}

// ---------- Token-aware primitives shared with the launcher ----------

/// Canvas whose palette and surface colors follow the configured tokens, not just the theme.
pub fn token_canvas<A>(cfg: &Config, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> Canvas<A> {
    let mut c = Canvas::new(cfg.theme, mouse);
    c.pal = tokens.palette;
    c.hi = tokens.surface_hi;
    c.lux = tokens.accent2;
    c
}

/// Filled, bordered rectangle. The border disappears when its width is zero.
pub fn surface<A>(c: &mut Canvas<A>, r: Rect, radius: f32, fill: u32, border: u32, width: f32) {
    c.fill(r, radius, fill);
    if width > 0.0 {
        c.push(Cmd::Stroke { rect: r, radius, color: border, width });
    }
}

/// Borderless button, one fill step up when hovered or current.
#[allow(clippy::too_many_arguments)]
pub fn button<A>(c: &mut Canvas<A>, t: &DesignTokens, r: Rect, label: &str, font: Font, ink: u32, on: bool, hit: A) {
    let fill = if on || c.hovered(&r) { c.pal.pill_hover } else { c.pal.pill_bg };
    c.fill(r, t.pill_radius, fill);
    // Selection is a fill step only: the weight never changes.
    c.text(r, label, font, ink, Align::Center);
    c.hit(r, hit);
}

/// Radius of list rows nested [`ROW_INSET`] inside the window.
pub fn row_radius(t: &DesignTokens) -> f32 {
    inner_radius(t.window_radius, ROW_INSET)
}

/// Highlight of a hovered row that is not selected.
pub fn hover_fill(pal: &ThemePalette) -> u32 {
    ThemePalette::with_alpha(pal.pill_hover, 0x70)
}

/// Bitmap of `path` filling `r`, or a plain muted glyph while none is available.
pub fn icon_slot<A>(c: &mut Canvas<A>, r: Rect, icons: &IconMap, path: Option<&str>, glyph: &str) {
    match path.filter(|p| icons.contains_key(*p)) {
        Some(path) => c.push(Cmd::Bitmap { rect: r, path: path.to_string() }),
        None => {
            let ink = c.pal.muted;
            c.text(r, glyph, Font::Icon, ink, Align::Center);
        }
    }
}

/// Absolute drive path such as `C:\Tools`.
pub fn looks_like_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

/// Local file or `shell:AppsFolder\…` item whose shell icon represents `action` (packaged apps
/// included). Network and other URI targets have none, so extraction never waits for a remote host.
pub fn icon_path(action: &LauncherAction) -> Option<&str> {
    let path = match action {
        LauncherAction::LaunchApp { path, .. }
        | LauncherAction::LaunchAppAdmin { path }
        | LauncherAction::OpenPath(path)
        | LauncherAction::RevealPath(path)
        | LauncherAction::OpenFileManager { path, .. }
        | LauncherAction::LaunchGame(path)
        | LauncherAction::CopyMediaFile(path)
        | LauncherAction::ConvertMedia { path, .. } => path,
        _ => return None,
    };
    (looks_like_path(path) || is_apps_folder(path)).then_some(path)
}

/// Fluent glyph shown for `action` when it has no extracted icon.
pub fn action_glyph(action: &LauncherAction) -> &'static str {
    use LauncherAction as A;
    match action {
        A::LaunchApp { .. } | A::LaunchAppAdmin { .. } => "\u{ECAA}",
        A::CopyText(_) => "\u{E8C8}",
        A::RunCommand(_) => "\u{E945}",
        A::KillProcess(_) => "\u{E711}",
        A::OpenHub(tab) => hub_glyph(*tab),
        A::ReloadConfig | A::RefreshAiUsage | A::RefreshCalendars => "\u{E72C}",
        A::OpenConfig => "\u{E943}",
        A::RunDebloat | A::VpnToggle(_) => "\u{EA18}",
        A::OpenPath(_) | A::RevealPath(_) => "\u{E8A5}",
        A::OpenTerminal { .. } => "\u{E756}",
        A::OpenFileManager { .. } => "\u{E8B7}",
        A::StartEverything | A::LensCapture => "\u{E721}",
        A::ObsToggleReplay | A::ObsSaveReplay | A::ObsToggleRecord | A::ObsToggleOverlay | A::ObsLaunch(_) => "\u{E714}",
        A::LaunchLocalSend => "\u{E72D}",
        A::SwitchAudioOutput(_) => "\u{E767}",
        A::OpenUrl(_) => "\u{E774}",
        A::LensColorPick => "\u{E790}",
        A::ToggleWinKey => "\u{E8A9}",
        A::OpenSettings | A::ManageWidgets | A::OpenSystemSetting(_) => "\u{E713}",
        A::LaunchGame(_) => "\u{E7FC}",
        A::AdjustMouseScroll(_) | A::AdjustMouseSpeed(_) | A::ToggleEnhancePointerPrecision => "\u{E962}",
        A::ToggleWindowsTheme => "\u{E708}",
        A::SetDisplayRefresh { .. } => "\u{E7F4}",
        A::ToggleDock => "\u{E737}",
        A::ConvertMedia { .. } | A::CopyMediaFile(_) => "\u{EB9F}",
        A::FocusWindow(_) => "\u{E8A7}",
    }
}

fn hub_glyph(tab: HubTab) -> &'static str {
    match tab {
        HubTab::Metrics => "\u{E9D9}",
        HubTab::AiUsage => "\u{E99A}",
        HubTab::Audio => "\u{E767}",
        HubTab::Gaming => "\u{E7FC}",
        HubTab::Obs => "\u{E714}",
        HubTab::Schedule => "\u{E787}",
        HubTab::Network => "\u{E968}",
        HubTab::Files => "\u{E8B7}",
        HubTab::Captures => "\u{E722}",
        HubTab::Productivity => "\u{E734}",
    }
}

// ---------- Deck layout ----------

/// What the idle body draws.
pub struct StartDeckView<'a> {
    pub tokens: &'a DesignTokens,
    pub icons: &'a IconMap,
    pub entries: &'a [IdleEntry],
    /// Index past the end: nothing is highlighted (a widget is selected).
    pub selected: usize,
    /// Gliding selection highlight; `None` draws it at the selected entry.
    pub highlight: Option<Rect>,
}

/// Rectangle of entry `idx`, in launcher DIPs, for a window `width` wide.
pub fn entry_rect(entries: &[IdleEntry], idx: usize, width: f32) -> Rect {
    let pins = pin_count(entries);
    if idx < pins {
        let w = (width - 2.0 * M - GAP * (MAX_PINS - 1) as f32) / MAX_PINS as f32;
        return Rect::new(M + idx as f32 * (w + GAP), STRIP_Y, w, TILE_H);
    }
    let top = if pins > 0 { SUGGESTED_Y + 20.0 } else { STRIP_Y };
    Rect::new(ROW_INSET, top + (idx - pins) as f32 * ROW_H, width - 2.0 * ROW_INSET, ROW_H)
}

/// Draws every entry and pushes one `hit(index)` per entry onto `c`.
pub fn build_into<A>(c: &mut Canvas<A>, v: &StartDeckView<'_>, width: f32, hit: impl Fn(usize) -> A) {
    let suggested = if pin_count(v.entries) > 0 { SUGGESTED_Y } else { LABEL_Y };
    draw_deck(c, v, width, (LABEL_Y, suggested), |i| entry_rect(v.entries, i, width), hit);
}

/// [`build_into`] below a visible widget row that is `row_height_extra` taller than its base.
pub fn build_into_shifted<A>(
    c: &mut Canvas<A>,
    v: &StartDeckView<'_>,
    width: f32,
    row_height_extra: f32,
    hit: impl Fn(usize) -> A,
) {
    let extra = row_height_extra.max(0.0);
    let suggested = if pin_count(v.entries) > 0 {
        lw::SHIFTED_SUGGESTED_WITH_PINS_LABEL_Y
    } else {
        lw::SHIFTED_SUGGESTED_ALONE_LABEL_Y
    };
    let labels = (lw::SHIFTED_PIN_LABEL_Y + extra, suggested + extra);
    draw_deck(c, v, width, labels, |i| lw::shifted_entry_rect(v.entries, i, width, extra), hit);
}

/// The deck with its `(Pinned, Suggested)` label tops and the rectangle of each entry.
fn draw_deck<A>(
    c: &mut Canvas<A>,
    v: &StartDeckView<'_>,
    width: f32,
    (pinned_y, suggested_y): (f32, f32),
    rect_of: impl Fn(usize) -> Rect,
    hit: impl Fn(usize) -> A,
) {
    let pins = pin_count(v.entries);
    let label = |c: &mut Canvas<A>, y: f32, text: &str| {
        let ink = c.pal.muted;
        c.text(Rect::new(M, y, width - 2.0 * M, 16.0), text, Font::Small, ink, Align::Left);
    };
    if pins > 0 {
        label(c, pinned_y, "Pinned");
    }
    if v.entries.len() > pins {
        let heading = if v.entries[pins..].iter().any(|e| e.frequent) { "Most used" } else { "Suggested" };
        label(c, suggested_y, heading);
    }
    let radius_of = |entry: &IdleEntry| if entry.pinned { v.tokens.corner_radius } else { row_radius(v.tokens) };
    if let Some(entry) = v.entries.get(v.selected) {
        // One highlight that glides between entries instead of jumping.
        let r = v.highlight.unwrap_or_else(|| rect_of(v.selected));
        let fill = c.pal.pill_hover;
        c.fill(r, radius_of(entry), fill);
    }
    for (idx, entry) in v.entries.iter().enumerate() {
        let r = rect_of(idx);
        let selected = idx == v.selected;
        let radius = radius_of(entry);
        if !selected && c.hovered(&r) {
            let fill = hover_fill(&c.pal);
            c.fill(r, radius, fill);
        }
        if entry.pinned {
            draw_pin(c, v, r, entry);
        } else {
            draw_row(c, v, r, entry);
        }
        c.hit(r, hit(idx));
    }
}

fn draw_pin<A>(c: &mut Canvas<A>, v: &StartDeckView<'_>, r: Rect, entry: &IdleEntry) {
    let pal = c.pal;
    let icon_r = Rect::new((r.x + (r.w - PIN_ICON) * 0.5).round(), r.y + 10.0, PIN_ICON, PIN_ICON);
    icon_slot(c, icon_r, v.icons, entry.icon.as_deref(), action_glyph(&entry.action));
    c.text(Rect::new(r.x + 4.0, r.y + 58.0, r.w - 8.0, 20.0), &*entry.title, Font::Small, pal.text, Align::Center);
}

fn draw_row<A>(c: &mut Canvas<A>, v: &StartDeckView<'_>, r: Rect, entry: &IdleEntry) {
    const HINT_W: f32 = 160.0;
    let pal = c.pal;
    let icon_r = Rect::new(r.x + 12.0, r.y + (r.h - ROW_ICON) * 0.5, ROW_ICON, ROW_ICON);
    icon_slot(c, icon_r, v.icons, entry.icon.as_deref(), action_glyph(&entry.action));
    let font = Font::Ui;
    let title_r = Rect::new(r.x + 46.0, r.y, r.w - 46.0 - HINT_W - 24.0, r.h);
    c.text(title_r, &*entry.title, font, pal.text, Align::Left);
    c.text(Rect::new(r.right() - HINT_W - 12.0, r.y, HINT_W, r.h), &*entry.hint, Font::Small, pal.muted, Align::Right);
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{AiAccountUsage, AiProviderKind, CalendarEvent, ThemeName};

    const WIDTH: f32 = 720.0;
    /// Body between the search hairline and the footer.
    const BODY: Rect = Rect::new(0.0, 57.0, WIDTH, 347.0);
    const NOW: i64 = 1_796_000_000;

    fn app(title: &str, path: &str) -> LauncherItem {
        LauncherItem {
            title: title.into(),
            subtitle: path.into(),
            category: LauncherCategory::App,
            score: 1,
            action: LauncherAction::LaunchApp { path: path.into(), args: None },
        }
    }

    fn apps(n: usize) -> Vec<LauncherItem> {
        (0..n).map(|i| app(&format!("App {i}"), &format!(r"C:\Apps\{i}.exe"))).collect()
    }

    fn cfg_with(pins: &[&str]) -> Config {
        let mut cfg = Config::default();
        cfg.app_menu.pinned = pins.iter().map(|p| key_ref(p)).filter(|r| !ref_key(r).is_empty()).collect();
        cfg
    }

    fn build(cfg: &Config, entries: &[IdleEntry], icons: &IconMap, selected: usize) -> Canvas<usize> {
        let tokens = DesignTokens::from_config(cfg);
        let mut c = token_canvas(cfg, &tokens, None);
        build_into(&mut c, &StartDeckView { tokens: &tokens, icons, entries, selected, highlight: None }, WIDTH, |i| i);
        c
    }

    fn texts(c: &Canvas<usize>) -> Vec<&str> {
        c.cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Text { text, .. } => Some(&**text),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn deck_is_at_most_twelve_calm_hits_inside_the_body() {
        let many: Vec<String> = (0..12).map(|i| format!(r"C:\Pins\Tool {i}.lnk")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        for theme in ThemeName::all() {
            for pins in [&[][..], &["wt.exe"][..], &many[..]] {
                let cfg = Config { theme: *theme, ..cfg_with(pins) };
                let entries = idle_entries(&cfg, &apps(20));
                let c = build(&cfg, &entries, &IconMap::new(), 0);
                assert!(c.hits.len() <= 12 && c.hits.len() == entries.len());
                for (i, (r1, idx)) in c.hits.iter().enumerate() {
                    assert_eq!(i, *idx);
                    assert!(r1.x >= BODY.x && r1.right() <= BODY.right() + 0.5, "{r1:?}");
                    assert!(r1.y >= BODY.y && r1.bottom() <= BODY.bottom(), "{r1:?}");
                    for (r2, _) in &c.hits[i + 1..] {
                        assert!(r1.intersect(r2).is_none_or(|o| o.w < 0.5 || o.h < 0.5), "{r1:?} {r2:?}");
                    }
                }
                // Calm: no borders, and exactly one filled (selected) region at rest.
                assert!(!c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Stroke { .. } | Cmd::Spark { .. })));
                assert_eq!(c.cmds.iter().filter(|cmd| matches!(cmd, Cmd::Fill { .. })).count(), 1);
            }
        }
    }

    #[test]
    fn the_shifted_deck_moves_labels_and_entries_together() {
        for pins in [&[][..], &["wt.exe", "aether:settings"][..]] {
            let cfg = cfg_with(pins);
            let entries = idle_entries(&cfg, &apps(20));
            let tokens = DesignTokens::from_config(&cfg);
            let icons = IconMap::new();
            for extra in [0.0, 12.0] {
                let mut c = token_canvas(&cfg, &tokens, None);
                let v = StartDeckView { tokens: &tokens, icons: &icons, entries: &entries, selected: usize::MAX, highlight: None };
                build_into_shifted(&mut c, &v, WIDTH, extra, |i| i);
                for (r, i) in &c.hits {
                    assert_eq!(*r, lw::shifted_entry_rect(&entries, *i, WIDTH, extra));
                }
                assert!(!c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { .. })), "no entry is highlighted");
                let y = |want: &str| {
                    c.cmds.iter().find_map(|cmd| match cmd {
                        Cmd::Text { text, rect, .. } if &**text == want => Some(rect.y - extra),
                        _ => None,
                    })
                };
                assert_eq!(y("Pinned"), (!pins.is_empty()).then_some(170.0));
                assert_eq!(y("Suggested"), Some(if pins.is_empty() { 170.0 } else { 288.0 }));
            }
        }
    }

    #[test]
    fn row_counts_and_tools_follow_pins() {
        let entries = idle_entries(&cfg_with(&["aether:settings"]), &apps(20));
        let rows: Vec<_> = entries.iter().filter(|e| !e.pinned).collect();
        assert_eq!(rows.len(), ROWS_WITH_PINS);
        assert_eq!(rows[0].hint, "Application");
        assert_eq!((rows[3].title.as_str(), rows[3].hint.as_str()), ("Screen Lens", "Win+Alt+Q"));
        assert_eq!(rows[4].action, LauncherAction::LensColorPick);

        let alone = idle_entries(&cfg_with(&[]), &apps(20));
        assert_eq!(alone.len(), ROWS_ALONE);
        assert!(alone.iter().all(|e| !e.pinned));

        // Already pinned tools are not suggested twice, and the app count stays put.
        let pinned_lens = idle_entries(&cfg_with(&["aether:lens"]), &apps(20));
        assert_eq!(pinned_lens.iter().filter(|e| e.action == LauncherAction::LensCapture).count(), 1);
        assert_eq!(pinned_lens.iter().filter(|e| !e.pinned).count(), 4);
        assert_eq!(idle_entries(&cfg_with(&[]), &[]).len(), 2);
    }

    #[test]
    fn installers_are_never_suggested() {
        let items = vec![
            app("Install AMD Software", r"C:\Start\Install AMD Software.lnk"),
            app("Uninstall Foo", r"C:\Start\Uninstall Foo.lnk"),
            app("Foo Maintenance", r"C:\Foo\unins000.exe"),
            app("Visual Studio Installer", r"C:\VS\setup.exe"),
            app("Steam", r"C:\Steam\steam.exe"),
        ];
        let titles: Vec<_> = idle_entries(&cfg_with(&[]), &items).into_iter().map(|e| e.title).collect();
        assert_eq!(titles, ["Visual Studio Installer", "Steam", "Screen Lens", "Color Picker"]);
        // Only apps are suggested, never files or commands.
        let mut file = app("report.txt", r"C:\report.txt");
        file.category = LauncherCategory::File;
        assert_eq!(idle_entries(&cfg_with(&[]), &[file]).len(), 2);
    }

    #[test]
    fn idle_text_never_leaks_paths_or_extensions() {
        let cfg = cfg_with(&[
            r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Discord.lnk",
            r"D:\Games\Elden Ring\eldenring.exe",
            "https://www.example.com/a/b?c",
            r"shell:AppsFolder\Spotify.Music_zpd!Spotify",
            "ms-settings:display",
            "aether:files",
            "  ",
        ]);
        let entries = idle_entries(&cfg, &apps(3));
        let titles: Vec<_> = entries.iter().filter(|e| e.pinned).map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Discord", "eldenring", "example.com", "Spotify.Music", "display", "Files"]);
        for t in texts(&build(&cfg, &entries, &IconMap::new(), 0)) {
            assert!(!t.contains(r":\") && !t.contains(".lnk") && !t.contains(".exe"), "{t}");
        }
    }

    #[test]
    fn suggestions_skip_pinned_apps_and_dedupe_pins() {
        let entries = idle_entries(&cfg_with(&[r"C:\Apps\0.exe", r"C:\Apps\0.exe"]), &apps(3));
        assert_eq!(entries.iter().filter(|e| e.action == apps(1)[0].action).count(), 1);
        assert_eq!(entries.iter().filter(|e| e.pinned).count(), 1);
    }

    #[test]
    fn keyboard_walks_exactly_the_visible_entries() {
        let entries = idle_entries(&cfg_with(&["aether:ai", "aether:audio", "aether:settings"]), &apps(9));
        let step = |sel, key| step_idle(&entries, sel, key);
        assert_eq!(step(0, IdleKey::Left), 0);
        assert_eq!(step(0, IdleKey::Right), 1);
        assert_eq!(step(2, IdleKey::Right), 2);
        assert_eq!(step(1, IdleKey::Down), 3);
        assert_eq!(step(3, IdleKey::Up), 0);
        assert_eq!(step(4, IdleKey::Up), 3);
        assert_eq!(step(4, IdleKey::Left), 4);
        assert_eq!(step(entries.len() - 1, IdleKey::Down), 0);
        assert_eq!(step(1, IdleKey::Up), entries.len() - 1);
        for sel in 0..=entries.len() + 3 {
            for key in [IdleKey::Left, IdleKey::Right, IdleKey::Up, IdleKey::Down] {
                assert!(step(sel, key) < entries.len());
            }
        }
        assert_eq!(step_idle(&[], 4, IdleKey::Down), 0);
        let rows = idle_entries(&cfg_with(&[]), &apps(9));
        assert_eq!(step_idle(&rows, 0, IdleKey::Up), rows.len() - 1);
        assert_eq!(step_idle(&rows, 0, IdleKey::Right), 0);
    }

    #[test]
    fn pinning_round_trips() {
        let mut cfg = cfg_with(&["wt.exe"]);
        let action = LauncherAction::LaunchApp { path: r"C:\Apps\Foo.lnk".into(), args: None };
        assert!(!is_pinned(&cfg, &action));
        cfg.app_menu.pinned.push(key_ref(&pin_key(&action).unwrap()));
        assert!(is_pinned(&cfg, &action));
        assert_eq!(idle_entries(&cfg, &[]).iter().find(|e| e.title == "Foo").map(|e| &e.action), Some(&action));
        assert_eq!(without_pin(&cfg, &action), [key_ref("wt.exe")]);
        // Aliased pins are found through the action they resolve to.
        let terminal = idle_entries(&cfg, &[])[0].action.clone();
        assert!(is_pinned(&cfg, &terminal));
        assert_eq!(without_pin(&cfg, &terminal), [key_ref(r"C:\Apps\Foo.lnk")]);
        // Packaged apps round-trip through `[app_menu] pinned` as AUMIDs.
        let calc = r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        assert_eq!(key_ref(calc), AppRef::Aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
        assert_eq!(ref_key(&key_ref(calc)), calc);
        assert_eq!(resolve_pin(calc, &cfg).1, LauncherAction::LaunchApp { path: calc.into(), args: None });
        assert_eq!(pin_key(&LauncherAction::KillProcess(1)), None);
        for key in ["aether:lens", "aether:color", "aether:settings", "aether:ai", "aether:focus"] {
            assert_eq!(pin_key(&resolve_pin(key, &cfg).1).as_deref(), Some(key));
        }
        // Every hub can be pinned, including the ones whose app pin means something else.
        for (key, tab) in [
            ("aether:metrics", HubTab::Metrics),
            ("aether:gaming", HubTab::Gaming),
            ("aether:obs_hub", HubTab::Obs),
            ("aether:files_hub", HubTab::Files),
        ] {
            assert_eq!(resolve_pin(key, &cfg).1, LauncherAction::OpenHub(tab), "{key}");
            assert_eq!(pin_key(&LauncherAction::OpenHub(tab)).as_deref(), Some(key));
        }
        for tab in HubTab::ALL {
            assert!(pin_key(&LauncherAction::OpenHub(*tab)).is_some(), "{tab:?} cannot be pinned");
        }
        assert_eq!(resolve_pin("aether:obs", &cfg).1, LauncherAction::ObsLaunch(None));
    }

    #[test]
    fn glance_is_only_events_or_an_exhausted_fleet() {
        let event = |start: i64| CalendarEvent { title: "Review".into(), start_epoch: start, ..Default::default() };
        let idle_ai = AiUsageSnapshot::default();
        assert_eq!(glance(&ScheduleSnapshot::default(), &idle_ai, NOW), None);

        let soon = ScheduleSnapshot { next_event: Some(event(NOW + 600)), ..Default::default() };
        assert_eq!(glance(&soon, &idle_ai, NOW).unwrap().text, "Review · in 10 min");
        let far = ScheduleSnapshot { next_event: Some(event(NOW + SOON_SECS + 1)), ..Default::default() };
        assert_eq!(glance(&far, &idle_ai, NOW), None);
        let now = ScheduleSnapshot { current_event: Some(event(NOW - 60)), ..soon };
        assert_eq!(glance(&now, &idle_ai, NOW).unwrap().tab, HubTab::Schedule);

        let account = |error: Option<&str>| AiAccountUsage {
            id: String::new(),
            label: String::new(),
            provider: AiProviderKind::Custom,
            plan_label: String::new(),
            status: String::new(),
            windows: Vec::new(),
            reset_credits: 0,
            checked_at_iso: String::new(),
            error: error.map(str::to_string),
        };
        let fleet = |error| AiUsageSnapshot { accounts: vec![account(error)], ..Default::default() };
        let g = glance(&far, &fleet(Some("limit")), NOW).unwrap();
        assert!(g.alert && g.tab == HubTab::AiUsage);
        assert_eq!(g.text, "AI · check failed");
        let mut spent = account(None);
        spent.windows = vec![aether_types::AiWindowLimit { used_percent: 100.0, ..Default::default() }];
        let g = glance(&far, &AiUsageSnapshot { accounts: vec![spent], ..Default::default() }, NOW).unwrap();
        assert_eq!(g.text, "AI · 0% left");
        assert_eq!(glance(&far, &fleet(None), NOW), None);
    }

    #[test]
    fn extracted_icons_replace_glyphs() {
        let cfg = cfg_with(&[]);
        let entries = idle_entries(&cfg, &apps(2));
        let path = r"C:\Apps\0.exe";
        assert_eq!(entries[0].icon.as_deref(), Some(path));
        let mut icons = IconMap::new();
        icons.insert(path.into(), BitmapData { key: 1, width: 1, height: 1, bgra: vec![0u8; 4].into() });
        let c = build(&cfg, &entries, &icons, 0);
        let drawn: Vec<_> = c
            .cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Bitmap { path, .. } => Some(path.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(drawn, [path]);
    }

    #[test]
    fn only_local_files_have_icon_paths() {
        let app = |p: &str| LauncherAction::LaunchApp { path: p.into(), args: None };
        assert_eq!(icon_path(&app(r"C:\a.exe")), Some(r"C:\a.exe"));
        let packaged = r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        assert_eq!(icon_path(&app(packaged)), Some(packaged));
        for p in ["wt.exe", r"\\server\share\a.exe", "https://example.com", "shell:AppsFolder", r"shell:AppsFolder\", "C:", "", "é:\\a"] {
            assert_eq!(icon_path(&app(p)), None, "{p}");
        }
        assert_eq!(icon_path(&LauncherAction::LaunchGame("steam://rungameid/1".into())), None);
        assert_eq!(icon_path(&LauncherAction::OpenSettings), None);
    }
}
