//! Hub panel layouts (pure): every tab is built into a display list plus hit regions.
//!
//! The panel has a fixed size; the active view lives in one submodule, is laid out from `y` downwards
//! at its natural height and scrolls inside a clipped viewport. A rail on the left switches between
//! the six v5 tabs ([`RAIL_TABS`]); Metrics stays reachable off the rail. The content column spans
//! `L..R` below the header. Groups are borderless level-1 fills; the window has no stroke.

mod ai;
mod audio;
mod captures;
mod files;
mod gaming;
mod metrics;
mod network;
mod obs;
mod productivity;
mod schedule;

use aether_types::{
    AiUsageSnapshot, AudioMixerSnapshot, ClipboardEntry, Config, DevicesSnapshot, FileEntry,
    FilesHubSnapshot, GameState, GameStatus, HubTab, LocalSendSnapshot, MediaItem, ObsSnapshot,
    PomodoroSnapshot, QuickNote, ScheduleSnapshot, ScreenshotItem, SystemSnapshot,
    ThemePalette, VpnSnapshot,
};

use crate::scene::{fmt_uptime, icon, Align, Canvas, Font, Rect};
pub use crate::worker::VolTarget;
pub use captures::{card_span, clip_key, clipboard_menu, default_filter, hero_candidates, hero_key, media_menu, preview_key, MenuRow, COLS as MEDIA_COLS};

/// File operations on one capture (hero action bar, hotkeys, menus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotOp {
    Copy,
    Path,
    Open,
    /// Reveal in the preferred file manager.
    Reveal,
    LocalSend,
    Search,
    Delete,
}

/// List shown at the bottom of the Files hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilesFilter {
    #[default]
    Downloads,
    Recent,
    Installed,
}

/// Active sub-filter inside the unified Media & Clipboard (`HubTab::Captures`) tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaFilter {
    #[default]
    All,
    Screenshots,
    Recordings,
    Downloads,
    Clipboard,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HubAction {
    Close,
    /// Screen Lens region capture (`app::launch_lens("--lens")`).
    Lens,
    Tab(HubTab),
    Kill { pid: u32, name: String },
    // AI usage
    AiRefresh,
    AiEdit,
    // Audio
    SetDefault(String),
    /// Slider; the pointer position inside the hit region selects the volume.
    Volume(VolTarget),
    Mute(VolTarget),
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    // OBS and gaming
    ObsLaunch,
    ObsStop,
    ObsRecord,
    ObsStream,
    ObsReplay,
    ObsSaveReplay,
    ObsProfile(String),
    ObsCollection(String),
    ObsScene(String),
    Overlay,
    RunScript(String),
    GameMode,
    LaunchRtss,
    PlanBalanced,
    PlanHighPerf,
    TrimRam,
    // Schedule
    CalendarRefresh,
    CalendarFolder,
    OpenConfig,
    // Network
    VpnToggle(String),
    UseAudio(String),
    OpenStorage(String),
    BluetoothSettings,
    OpenLocalSend,
    ReceiveFolder,
    NetRefresh,
    // Files
    Terminal { admin: bool },
    /// Opens the home folder in the given file manager.
    Manager(String),
    StartEverything,
    OpenFolder(String),
    BrowseFolder(String),
    BrowseClose,
    SelectFile { path: String, is_dir: bool },
    ToggleSelect(String),
    SelectAllVisible,
    ClearSelection,
    CopySelectedFiles,
    SendSelectedFiles,
    /// Drag source on the selection toolbar: starts an OLE drag of every selected path.
    DragSelected,
    OpenPath(String),
    Reveal(String),
    Filter(FilesFilter),
    // Captures
    Shot(ShotOp, String),
    // Productivity
    Focus(u32),
    Break(u32),
    PauseResume,
    ResetTimer,
    CycleLayout,
    FocusNoteInput,
    AddNote,
    ToggleNote(u64),
    DeleteNote(u64),
    // Settings, Gaming, Media & Clipboard extensions (v4 / v4.1)
    OpenSettings,
    ToggleLock,
    LaunchGame(String),
    SetRtssCap(u32),
    /// Applies the named game's cap as the global RTSS limit.
    UseGlobalCap(String),
    RtssToggleStealth(String),
    RtssSetupHelper,
    RtssFixDetection,
    MediaTab(MediaFilter),
    /// Whole media card: press selects (Explorer rules) and arms the OLE drag; double-click previews.
    MediaCard(String),
    MediaCopySelection,
    MediaPreview(Option<String>),
    MediaCopyFile(String),
    MediaCopyImage(String),
    MediaConvert { path: String, format: String },
    /// Converts every still image of the selection and copies the results.
    MediaConvertMany { paths: Vec<String>, format: String },
    MediaLocalSend(String),
    /// Opens the media context menu for `path` (lightbox "More" button).
    MediaMenu(String),
    ClipCopy(u64),
    ClipClear,
}

/// What a right click on `action` does, if anything.
pub fn secondary(action: &HubAction) -> Option<HubAction> {
    match action {
        HubAction::OpenPath(p) => Some(HubAction::Reveal(p.clone())),
        HubAction::OpenFolder(p) | HubAction::BrowseFolder(p) => Some(HubAction::OpenFolder(p.clone())),
        HubAction::SelectFile { path, .. } => Some(HubAction::Reveal(path.clone())),
        HubAction::Volume(t) => Some(HubAction::Mute(t.clone())),
        HubAction::MediaPreview(Some(p)) => Some(HubAction::Reveal(p.clone())),
        HubAction::Shot(ShotOp::Open, p) => Some(HubAction::Shot(ShotOp::Reveal, p.clone())),
        _ => None,
    }
}

pub struct HubView<'a> {
    pub tab: HubTab,
    pub cfg: &'a Config,
    pub snapshot: &'a SystemSnapshot,
    pub shots: &'a [ScreenshotItem],
    pub media: &'a [MediaItem],
    pub clipboard: &'a [ClipboardEntry],
    pub game: &'a GameStatus,
    pub game_state: &'a GameState,
    pub media_tab: MediaFilter,
    pub media_preview: Option<&'a str>,
    pub pomodoro: &'a PomodoroSnapshot,
    pub ai: &'a AiUsageSnapshot,
    pub ai_busy: bool,
    pub schedule: &'a ScheduleSnapshot,
    pub schedule_busy: bool,
    pub obs: &'a ObsSnapshot,
    pub obs_collections: &'a [String],
    /// Profile and collection chosen for the next OBS launch.
    pub obs_pick: (Option<&'a str>, Option<&'a str>),
    pub overlay_on: bool,
    pub vpn: &'a VpnSnapshot,
    pub devices: &'a DevicesSnapshot,
    pub localsend: &'a LocalSendSnapshot,
    pub files: &'a FilesHubSnapshot,
    pub files_filter: FilesFilter,
    pub browse_dir: Option<&'a str>,
    pub browse_entries: &'a [FileEntry],
    pub selected_paths: &'a [String],
    /// Session lock: the Hub ignores blur while set.
    pub locked: bool,
    pub mixer: &'a AudioMixerSnapshot,
    /// Slider being dragged and its live value.
    pub drag: Option<(&'a VolTarget, u8)>,
    /// Smoothed meter level by device or session id.
    pub vu: &'a dyn Fn(&str) -> f32,
    pub notes: &'a [QuickNote],
    pub input: &'a str,
    pub input_focused: bool,
    /// PID whose Kill button is awaiting its confirming second click.
    pub armed_kill: Option<u32>,
    pub toast: Option<(&'a str, bool)>,
    /// `Some(device)` when the bar is on a non-primary display.
    pub bar_off_primary: Option<&'a str>,
    /// Current Unix time in seconds.
    pub now: i64,
    pub measure: &'a dyn Fn(&str, Font) -> f32,
}

type C = Canvas<HubAction>;

pub const WIDTH: f32 = 780.0;
pub const HEIGHT: f32 = 620.0;
/// The v5 rail: Media/Captures, Files, Gaming, OBS, Schedule, AI. Audio and Network moved to the
/// Control Center, Productivity to the Today popover; Metrics opens from the Control Center.
pub const RAIL_TABS: &[HubTab] =
    &[HubTab::Captures, HubTab::Files, HubTab::Gaming, HubTab::Obs, HubTab::Schedule, HubTab::AiUsage];
/// Width of the navigation rail.
const RAIL_W: f32 = 148.0;
/// Horizontal margin (group padding).
const M: f32 = 16.0;
/// Window corner radius (`min(1.5 * corner_radius, 22)` at the default 12).
const WINDOW_R: f32 = 18.0;
/// Rail row height.
const RAIL_ROW: f32 = 44.0;
/// Left edge of the content column.
const L: f32 = RAIL_W + M;
/// Right edge of the content column.
const R: f32 = WIDTH - M;
/// Content width.
const IW: f32 = R - L;
const GAP: f32 = 8.0;
/// Space between groups.
const GROUP_GAP: f32 = 12.0;
/// Top of the scrolling viewport.
const TOP: f32 = 50.0;

/// Height of the scrolling viewport in a panel `h` DIPs tall.
pub fn viewport_height(h: f32) -> f32 {
    (h - TOP - 8.0).max(1.0)
}

pub fn max_scroll(content: f32, h: f32) -> f32 {
    (content - viewport_height(h)).max(0.0)
}

/// The scrolling viewport (DIP), the dirty rect of a scroll-only frame.
pub fn viewport_rect(h: f32) -> Rect {
    Rect::new(RAIL_W + 1.0, TOP, WIDTH - RAIL_W - 1.0, viewport_height(h))
}

fn nav_label(tab: HubTab) -> &'static str {
    match tab {
        HubTab::Captures => "Media",
        HubTab::AiUsage => "AI",
        HubTab::Obs => "OBS",
        t => t.label(),
    }
}

/// Header title of the active tab.
fn title(tab: HubTab) -> &'static str {
    match tab {
        HubTab::Captures => "Media & Clipboard",
        HubTab::Obs => "OBS Studio",
        t => t.label(),
    }
}

/// Segoe Fluent glyph of a tab.
fn tab_icon(tab: HubTab) -> &'static str {
    match tab {
        HubTab::Metrics => "\u{E9D9}",
        HubTab::AiUsage => "\u{E99A}",
        HubTab::Audio => icon::SPEAKER,
        HubTab::Gaming => "\u{E7FC}",
        HubTab::Obs => "\u{E714}",
        HubTab::Schedule => "\u{E787}",
        HubTab::Network => "\u{E968}",
        HubTab::Files => "\u{E8B7}",
        HubTab::Captures => "\u{EB9F}",
        HubTab::Productivity => "\u{E823}",
    }
}

/// Window-owned animation state fed into a build (all at rest by default).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HubFx {
    /// Fractional rail index of the gliding selection wash (`None` = on the current tab).
    pub rail: Option<f32>,
    /// Captures hero cross-fade after a new capture, `0..=1` (1 = fully shown).
    pub hero_fade: f32,
    /// Tab-switch fade-through of the content column, `0..=1` (1 = fully shown).
    pub content_alpha: f32,
    /// Rise of the incoming content (DIP, `0` at rest).
    pub content_dy: f32,
}

impl Default for HubFx {
    fn default() -> Self {
        Self { rail: None, hero_fade: 1.0, content_alpha: 1.0, content_dy: 0.0 }
    }
}

/// Builds the panel; returns the canvas and the height of the scrollable content.
#[cfg(test)]
pub fn build(v: &HubView, h: f32, scroll: f32, mouse: Option<(f32, f32)>) -> (C, f32) {
    build_with(v, h, scroll, mouse, &HubFx::default())
}

/// [`build`] with the window's animation state.
pub fn build_with(v: &HubView, h: f32, scroll: f32, mouse: Option<(f32, f32)>, fx: &HubFx) -> (C, f32) {
    let mut c = Canvas::new(v.cfg.theme, mouse);
    let pal = c.pal;
    let panel = Rect::new(0.0, 0.0, WIDTH, h);
    c.fill(panel, WINDOW_R, pal.panel_bg | 0xFF);

    header(&mut c, v);
    rail(&mut c, v.tab, h, fx.rail);

    let view = viewport_rect(h);
    c.begin_clip(view);
    let dy = if fx.content_dy.is_finite() { fx.content_dy.clamp(0.0, 32.0) } else { 0.0 };
    let y0 = TOP - scroll + 2.0 + dy;
    let bottom = match v.tab {
        HubTab::Metrics => metrics::build(&mut c, v, y0),
        HubTab::AiUsage => ai::build(&mut c, v, y0),
        HubTab::Audio => audio::build(&mut c, v, y0),
        HubTab::Gaming => gaming::build(&mut c, v, y0),
        HubTab::Obs => obs::build(&mut c, v, y0),
        HubTab::Schedule => schedule::build(&mut c, v, y0),
        HubTab::Network => network::build(&mut c, v, y0),
        HubTab::Files => files::build(&mut c, v, y0),
        HubTab::Captures => captures::build(&mut c, v, y0),
        HubTab::Productivity => productivity::build(&mut c, v, y0),
    };
    // A new capture fades the newest card in from the panel (reveal only, no layout change).
    let veil = (1.0 - fx.hero_fade.clamp(0.0, 1.0)) * 255.0;
    if v.tab == HubTab::Captures && v.media_preview.is_none() && v.media_tab != MediaFilter::Clipboard && veil >= 1.0 {
        let r = capture_hero_rect(y0);
        c.fill(r, 12.0, ThemePalette::with_alpha(pal.panel_bg, veil.round() as u8));
    }
    // Tab switch: the incoming content fades through the window fill (no layer, no transform).
    let fade = (1.0 - fx.content_alpha.clamp(0.0, 1.0)) * 255.0;
    if fade >= 1.0 {
        c.fill(view, 0.0, ThemePalette::with_alpha(pal.panel_bg, fade.round() as u8));
    }
    c.end_clip();

    let content = bottom - y0 + M;
    if content > view.h {
        let len = (view.h * view.h / content).max(24.0);
        let travel = (scroll / max_scroll(content, h)).clamp(0.0, 1.0);
        let thumb = Rect::new(WIDTH - 5.0, view.y + (view.h - len) * travel, 3.0, len);
        c.fill(thumb, 1.2, ThemePalette::with_alpha(pal.muted, 0x70));
    }
    crate::bar_ui::clamp_radii(&mut c.cmds);
    (c, content)
}

/// Edge of the header's icon-only buttons.
pub const HEADER_ICON: f32 = 28.0;
const HEADER_GAP: f32 = 4.0;

/// Rects of the header buttons: Settings, Lock, Close (right-aligned at `R`).
pub fn header_buttons() -> [Rect; 3] {
    let y = (TOP - 4.0 - HEADER_ICON) * 0.5;
    let close = Rect::new(R - HEADER_ICON, y, HEADER_ICON, HEADER_ICON);
    let lock = Rect::new(close.x - HEADER_GAP - HEADER_ICON, y, HEADER_ICON, HEADER_ICON);
    let settings = Rect::new(lock.x - HEADER_GAP - HEADER_ICON, y, HEADER_ICON, HEADER_ICON);
    [settings, lock, close]
}

/// Cuts `text` to fit `max_w`, ending with an ellipsis.
pub fn ellipsize(text: &str, max_w: f32, font: Font, measure: &dyn Fn(&str, Font) -> f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    if measure(text, font) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if measure(&cand, font) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return "…".into();
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

/// Title on the left, ellipsized status or toast, then icon-only Settings · Lock · Close.
fn header(c: &mut C, v: &HubView) {
    let pal = c.pal;
    let name = title(v.tab);
    let title_w = ((v.measure)(name, Font::Title).ceil() + 8.0).min(220.0);
    c.text(Rect::new(L, 8.0, title_w, 32.0), name, Font::Title, pal.text, Align::Left);
    let [settings, lock, close] = header_buttons();
    let (note, color) = match v.toast {
        Some((t, ok)) => (t.to_string(), if ok { pal.ok } else { pal.crit }),
        None => (subtitle(v), pal.muted),
    };
    let x = L + title_w + 8.0;
    let w = (settings.x - 12.0 - x).max(0.0);
    let note = ellipsize(&note, w, Font::Small, v.measure);
    c.text(Rect::new(x, 8.0, w, 32.0), note, Font::Small, color, Align::Right);
    c.icon_button(settings, "\u{E713}", pal.muted, false, HubAction::OpenSettings);
    let glyph = if v.locked { "\u{E840}" } else { "\u{E718}" };
    c.icon_button(lock, glyph, pal.muted, v.locked, HubAction::ToggleLock);
    c.icon_button(close, icon::CLOSE, pal.muted, false, HubAction::Close);
    c.fill(Rect::new(L, TOP - 4.0, IW, 1.0), 0.0, ThemePalette::with_alpha(pal.border, 0x80));
}

/// Index of `tab` on the rail (off-rail tabs such as Metrics map to the first row).
pub fn tab_index(tab: HubTab) -> usize {
    RAIL_TABS.iter().position(|t| *t == tab).unwrap_or(0)
}

/// Top and row pitch of the rail in a panel `h` DIPs tall.
fn rail_metrics(h: f32) -> (f32, f32) {
    let y = TOP.min((h - RAIL_TABS.len() as f32 * 18.0).max(8.0));
    (y, ((h - y - 8.0) / RAIL_TABS.len() as f32).clamp(1.0, RAIL_ROW))
}

/// Vertical tab rail; rows shrink so that every tab fits any panel height. The selection pill
/// sits at `glide` (a fractional row index springing between tabs) while it moves; an off-rail tab
/// (Metrics) shows no selection.
fn rail(c: &mut C, current: HubTab, h: f32, glide: Option<f32>) {
    let pal = c.pal;
    // Level-1 rail fill: rounded on the window's corners, square against the content.
    c.fill(Rect::new(0.0, 0.0, RAIL_W, h), WINDOW_R, pal.bar_bg | 0xFF);
    c.fill(Rect::new(RAIL_W - WINDOW_R, 0.0, WINDOW_R, h), 0.0, pal.bar_bg | 0xFF);
    let (top, step) = rail_metrics(h);
    let row = |i: f32| Rect::new(8.0, top + step * i, RAIL_W - 16.0, (step - 4.0).max(1.0));
    let on_rail = RAIL_TABS.contains(&current);
    for (i, tab) in RAIL_TABS.iter().enumerate() {
        let r = row(i as f32);
        if *tab != current && c.hovered(&r) {
            c.fill(r, 8.0, pal.pill_bg);
        }
    }
    if on_rail {
        let last = (RAIL_TABS.len() - 1) as f32;
        let at = glide.filter(|g| g.is_finite()).unwrap_or(tab_index(current) as f32).clamp(0.0, last);
        c.fill(row(at), 8.0, ThemePalette::with_alpha(pal.accent, 0x24));
    }
    for (i, tab) in RAIL_TABS.iter().enumerate() {
        let r = row(i as f32);
        let on = *tab == current;
        let ink = if on { pal.accent } else { pal.muted };
        c.text(Rect::new(r.x + 10.0, r.y, 22.0, r.h), tab_icon(*tab), Font::Icon, ink, Align::Center);
        let ink = if on { pal.text } else { pal.muted };
        c.text(Rect::new(r.x + 40.0, r.y, r.w - 46.0, r.h), nav_label(*tab), Font::Ui, ink, Align::Left);
        c.hit(r, HubAction::Tab(*tab));
    }
}

/// Settings section that owns the preferences of `tab`.
pub fn settings_section(tab: HubTab) -> &'static str {
    match tab {
        HubTab::Gaming | HubTab::Obs => "gaming",
        HubTab::Captures => "media",
        HubTab::Files => "launcher",
        HubTab::Productivity => "appearance",
        HubTab::Metrics | HubTab::AiUsage | HubTab::Audio | HubTab::Schedule | HubTab::Network => "desktop",
    }
}

/// Whether `p` lies in the header band (title row above the content), where a press moves the Hub.
pub fn in_header(p: (f32, f32)) -> bool {
    p.1 < TOP - 4.0 && p.0 >= RAIL_W
}

/// The newest capture card (or hero) of the Captures grid for a content origin `y0`.
fn capture_hero_rect(y0: f32) -> Rect {
    let (top, bottom) = card_span(0);
    let w = (IW - 12.0 * (MEDIA_COLS - 1) as f32) / MEDIA_COLS as f32;
    Rect::new(L, y0 + top, w, bottom - top)
}

fn subtitle(v: &HubView) -> String {
    match v.tab {
        HubTab::Metrics => format!("Uptime {}", fmt_uptime(v.snapshot.uptime_secs)),
        HubTab::AiUsage if v.ai_busy => "Refreshing…".into(),
        HubTab::AiUsage if v.ai.last_updated_epoch > 0 => {
            format!("{} accounts · updated {} ago", v.ai.accounts.len(), age(v.now, v.ai.last_updated_epoch))
        }
        HubTab::AiUsage => "Collecting…".into(),
        HubTab::Audio => v.mixer.default_output.device_name.clone(),
        HubTab::Obs => match (v.obs.running, v.obs.ws_connected) {
            (_, true) if !v.obs.current_profile.is_empty() => format!("Profile · {}", v.obs.current_profile),
            (_, true) => "Connected".into(),
            (true, false) => "Not connected".into(),
            _ => "Not running".into(),
        },
        HubTab::Gaming => match &v.game.active_game {
            Some(g) => format!("Playing {}", crate::bar_ui::game_label(g)),
            None => v.game.power_plan_name.clone(),
        },
        HubTab::Schedule if v.schedule_busy => "Syncing…".into(),
        HubTab::Schedule if v.schedule.last_sync_epoch > 0 => {
            format!("Synced {} ago", age(v.now, v.schedule.last_sync_epoch))
        }
        HubTab::Schedule => "Not synced yet".into(),
        HubTab::Network => v.vpn.active_name.clone().map_or("No active VPN".into(), |n| format!("VPN · {n}")),
        HubTab::Files => if v.files.everything_running { "Everything is running" } else { "Everything is stopped" }.into(),
        HubTab::Captures => match v.media_tab {
            MediaFilter::Clipboard if v.media_preview.is_none() => format!("{} clipboard items", v.clipboard.len()),
            _ if !v.selected_paths.is_empty() => format!("{} selected", v.selected_paths.len()),
            _ => format!("{} items", captures::items(v).len()),
        },
        HubTab::Productivity => {
            let open = v.notes.iter().filter(|n| !n.done).count();
            format!("{open} open notes")
        }
    }
}

// ---- Shared pieces ---------------------------------------------------------------------------

/// Coarse age such as `12s`, `5m`, `3h`, `2d`.
fn age(now: i64, epoch: u64) -> String {
    let s = (now - epoch as i64).max(0);
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

fn percent(used: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (used as f64 / total as f64 * 100.0) as f32
    }
}

/// Group label (sentence case, no tick) with an optional muted value on the right; 8 DIP to the
/// group below.
fn section(c: &mut C, y: f32, label: &str, right: &str) -> f32 {
    let pal = c.pal;
    c.text(Rect::new(L, y, IW / 2.0, 18.0), label, Font::UiBold, pal.text, Align::Left);
    c.text(Rect::new(L + IW / 2.0, y, IW / 2.0, 18.0), right, Font::Small, pal.muted, Align::Right);
    y + 18.0 + GAP
}

/// Muted one-line placeholder.
fn empty(c: &mut C, y: f32, text: &str) -> f32 {
    let color = c.pal.muted;
    c.text(Rect::new(L, y, IW, 28.0), text, Font::Small, color, Align::Left);
    y + 34.0
}

struct Btn<'a> {
    label: &'a str,
    tint: u32,
    on: bool,
    action: HubAction,
}

fn btn(label: &str, tint: u32, on: bool, action: HubAction) -> Btn<'_> {
    Btn { label, tint, on, action }
}

/// Equal-width buttons across `IW`.
fn buttons<const N: usize>(c: &mut C, y: f32, h: f32, list: [Btn; N]) -> f32 {
    let w = (IW - 6.0 * (N - 1) as f32) / N as f32;
    for (i, b) in list.into_iter().enumerate() {
        c.button(Rect::new(L + (w + 6.0) * i as f32, y, w, h), b.label, Font::Small, b.tint, b.on, b.action);
    }
    y + h + GAP
}

/// Wrapping row of selectable chips.
fn chips<'s>(
    c: &mut C,
    v: &HubView,
    y: f32,
    list: impl IntoIterator<Item = (&'s str, bool)>,
    action: impl Fn(String) -> HubAction,
) -> f32 {
    let (mut x, mut y) = (L, y);
    for (label, on) in list {
        let w = ((v.measure)(label, Font::Small).ceil() + 22.0).min(220.0);
        if x > L && x + w > L + IW {
            x = L;
            y += 30.0;
        }
        let tint = if on { c.pal.accent } else { c.pal.text };
        c.button(Rect::new(x, y, w, 25.0), label, Font::Small, tint, on, action(label.to_string()));
        x += w + 6.0;
    }
    y + 25.0 + GAP
}

/// Multi-file selection status and batch action strip shared by Files & Captures hubs.
pub fn selection_toolbar(c: &mut C, v: &HubView, y: f32) -> f32 {
    if v.selected_paths.is_empty() {
        return y;
    }
    let pal = c.pal;
    let r = Rect::new(L, y, IW, 32.0);
    c.fill(r, 8.0, ThemePalette::with_alpha(pal.accent, 0x22));
    let n = v.selected_paths.len();
    let label = format!("{n} selected");
    c.text(Rect::new(r.x + 10.0, r.y, 260.0, r.h), label, Font::Small, pal.text, Align::Left);
    // Drag handle over the label region; ends before the buttons starting at `r.right() - 216.0`.
    c.hit(Rect::new(r.x, r.y, r.w - 220.0, r.h), HubAction::DragSelected);
    c.button(Rect::new(r.right() - 216.0, r.y + 4.0, 76.0, 24.0), "Copy files", Font::Small, pal.accent, false, HubAction::CopySelectedFiles);
    c.button(Rect::new(r.right() - 134.0, r.y + 4.0, 68.0, 24.0), "Send", Font::Small, pal.text, false, HubAction::SendSelectedFiles);
    c.button(Rect::new(r.right() - 60.0, r.y + 4.0, 52.0, 24.0), "Clear", Font::Small, pal.muted, false, HubAction::ClearSelection);
    y + 38.0
}

/// Ordered selectable paths currently displayed on the Files or Captures tab.
pub fn visible_selectable_paths(v: &HubView) -> Vec<String> {
    match v.tab {
        HubTab::Captures => captures::visible_paths(v),
        HubTab::Files => {
            if v.browse_dir.is_some() {
                // Same order as `files::build_browser`: image thumbnail cards first, then the list.
                let is_thumb = |e: &FileEntry| !e.is_dir && v.shots.iter().any(|s| s.path == e.path);
                let thumbs = v.browse_entries.iter().filter(|e| is_thumb(e));
                let rest = v.browse_entries.iter().filter(|e| !is_thumb(e));
                thumbs.chain(rest).map(|e| e.path.clone()).collect()
            } else {
                match v.files_filter {
                    FilesFilter::Downloads => v.files.recent_downloads.iter().map(|e| e.path.clone()).collect(),
                    FilesFilter::Recent => v.files.recent_files.iter().map(|e| e.path.clone()).collect(),
                    FilesFilter::Installed => v
                        .files
                        .recent_installs
                        .iter()
                        .filter_map(|a| {
                            let p = a.install_location.trim().trim_matches('"');
                            (!p.is_empty()).then(|| p.to_string())
                        })
                        .collect(),
                }
            }
        }
        _ => Vec::new(),
    }
}

/// Last `n` characters, so the caret stays visible in long inputs.
pub fn tail(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n {
        s.to_string()
    } else {
        std::iter::once('…').chain(s.chars().skip(count - n + 1)).collect()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod wave2b_tests {
    use super::*;

    #[test]
    fn settings_sections_and_header_zone() {
        assert_eq!(settings_section(HubTab::Gaming), "gaming");
        assert_eq!(settings_section(HubTab::Obs), "gaming");
        assert_eq!(settings_section(HubTab::Captures), "media");
        assert_eq!(settings_section(HubTab::Files), "launcher");
        assert_eq!(settings_section(HubTab::Metrics), "desktop");
        assert!(in_header((RAIL_W + 10.0, 10.0)));
        assert!(!in_header((RAIL_W - 1.0, 10.0)), "the rail is not the header");
        assert!(!in_header((RAIL_W + 10.0, TOP)), "content starts below");
        for (i, t) in RAIL_TABS.iter().enumerate() {
            assert_eq!(tab_index(*t), i);
        }
    }

    #[test]
    fn rail_glide_metrics_interpolate_between_rows() {
        let (top, step) = rail_metrics(HEIGHT);
        assert!(top > 0.0 && step >= 18.0 && step <= RAIL_ROW);
        let (top, small) = rail_metrics(240.0);
        assert!(top + small * RAIL_TABS.len() as f32 <= 240.0, "every tab fits");
        let fx = HubFx::default();
        assert_eq!((fx.hero_fade, fx.content_alpha, fx.content_dy), (1.0, 1.0, 0.0));
        assert!(fx.rail.is_none());
    }

    #[test]
    fn v5_rail_has_six_tabs_and_spacing_tokens() {
        assert_eq!(
            RAIL_TABS,
            &[HubTab::Captures, HubTab::Files, HubTab::Gaming, HubTab::Obs, HubTab::Schedule, HubTab::AiUsage]
        );
        assert!(!RAIL_TABS.iter().any(|t| t.is_legacy() || *t == HubTab::Metrics));
        assert_eq!((M, GAP, GROUP_GAP, RAIL_ROW), (16.0, 8.0, 12.0, 44.0));
        assert_eq!(nav_label(HubTab::AiUsage), "AI");
    }
}
