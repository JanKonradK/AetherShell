//! Data-driven topbar: modules come from `Config::bar_layout`, geometry from
//! `aether_ui::bar_layout::solve`, and live status expands as one more center module only
//! when no visible pill already shows it.
//!
//! v5: the Launcher pill carries the vector Aether mark, the foreground app's name sits next to it,
//! contextual pills (Focus, Gaming, OBS, Captures, AI usage, Tray peek) hide while idle
//! ([`BarContext`]), and Wi-Fi · sound · battery read as one `StatusCluster` hit target that opens
//! the Control Center. The clock opens the Today popover.

use std::sync::Arc;

use aether_types::{
    AiAccountUsage, AiUsageSnapshot, BarDisplayMode, BarLayoutConfig, BarModuleConfig, BarModuleId, BarZone,
    Config, ControlCenterSnapshot, DesignTokens, DevicesSnapshot, ForegroundApp, FramePacingStats, GameStatus, HubTab,
    LocalSendSnapshot, ObsSnapshot, PomodoroPhase, PomodoroSnapshot, RadioState, ScheduleSnapshot, SystemSnapshot,
    TaskbarMode, ThemePalette, VpnSnapshot,
};
use aether_ui::bar_layout::{self, BarContext, ModuleMeasure, SolvedPill};
use chrono::{Local, TimeZone};

use crate::island::{IslandKind, IslandState};
use crate::scene::{fmt_bytes, icon, left_color, load_color, mix, Align, Canvas, Cmd, Font, Rect};

/// Id of the injected live-status module; not a name users can type by accident.
const ISLAND_ID: &str = "\u{1}island";
/// Narrowest status strip that is still readable.
const ISLAND_MIN_W: f32 = 80.0;
/// Horizontal padding inside a module.
const PAD: f32 = 7.0;
/// Space between a module's glyph and its text.
const INNER_GAP: f32 = 5.0;
/// Width of one AI account micro-bar including its gap.
const MICRO_BAR_W: f32 = 5.0;
const MAX_MICRO_BARS: usize = 8;
/// Recording square: a rounded rect, never a circle (`2 <= 0.4 * 8`).
const DOT: f32 = 8.0;
const DOT_R: f32 = 2.0;
/// Latest-capture thumbnail of the Shots pill.
pub const THUMB_W: f32 = 28.0;
pub const THUMB_H: f32 = 18.0;
pub const THUMB_R: f32 = 4.0;
/// Frames at least this long count as a hitch.
pub const HITCH_MS: f32 = 100.0;
/// Peak scale of the Shots pill pulse on a new capture.
pub const SHOTS_PULSE_PEAK: f32 = 1.08;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitAction {
    Launcher,
    Lens,
    Hub(HubTab),
    IslandPrimary,
    ObsRecord,
    ObsSaveReplay,
    Overlay,
    PauseResume,
    ResetTimer,
    MuteMaster,
    Settings,
    Notifications,
    Dock,
    /// Shows the hidden Windows tray for a moment (taskbar `Replace` mode).
    TrayPeek,
}

/// `StatusCluster` click. Quick network and sound controls moved from the legacy Network / Audio
/// hub tabs to the Control Center, so `hub_window::toggle` routes this tab there.
pub const STATUS_ACTION: HitAction = HitAction::Hub(HubTab::Network);
/// Clock click. The legacy Productivity tab's timer and notes live in the Today popover, so
/// `hub_window::toggle` routes this tab there (the Focus pill shares it).
pub const CLOCK_ACTION: HitAction = HitAction::Hub(HubTab::Productivity);
/// Tray peek click: toggles `taskbar_ctl::peek_tray`.
const TRAY_PEEK_ACTION: Option<HitAction> = Some(HitAction::TrayPeek);
/// Longest foreground app name shown by `AppTitle`.
pub const APP_TITLE_MAX: usize = 28;

/// v5 live state the bar reads from the worker without widening [`BarData`].
#[derive(Debug, Clone, Default)]
pub struct BarLive {
    pub foreground: Option<Arc<ForegroundApp>>,
    pub control: Arc<ControlCenterSnapshot>,
}

impl BarLive {
    /// Current worker state; empty in unit tests (workers never start there).
    pub fn current() -> Self {
        match crate::worker::live() {
            Some(s) => Self { foreground: s.foreground_app(), control: s.control.lock().clone() },
            None => Self::default(),
        }
    }
}

/// Which contextual pills carry information right now.
pub fn bar_context(d: &BarData<'_>, live: &BarLive) -> BarContext {
    BarContext {
        focus_active: d.pomo.phase != PomodoroPhase::Idle || live.control.aether_quiet,
        game_active: d.game.active_game.as_deref().is_some_and(|g| !g.is_empty()),
        obs_running: d.obs.running,
        unseen_captures: d.shots.unseen,
        ai_accounts: d.ai.accounts.len() as u32,
        tray_peek: d.cfg.desktop.taskbar_mode == TaskbarMode::Replace && TRAY_PEEK_ACTION.is_some(),
    }
}

impl HitAction {
    /// Whether this action belongs to the center active-status strip.
    pub fn is_island(self) -> bool {
        matches!(
            self,
            Self::IslandPrimary
                | Self::ObsRecord
                | Self::ObsSaveReplay
                | Self::Overlay
                | Self::PauseResume
                | Self::ResetTimer
        )
    }
}

/// Breathing alpha of the recording square: 4 levels over 2 s. Only the alpha changes, never
/// the layout, so each step repaints the same geometry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecPulse {
    step: u8,
}

impl RecPulse {
    /// One-shot timer period between steps.
    pub const STEP_MS: u32 = 500;
    const LEVELS: [u8; 4] = [0xFF, 0xB0, 0x70, 0xB0];

    pub fn alpha(self) -> u8 {
        Self::LEVELS[usize::from(self.step % 4)]
    }

    pub fn advance(&mut self) {
        self.step = (self.step + 1) % 4;
    }

    /// Back to solid, e.g. when animations are off or recording stops.
    pub fn reset(&mut self) {
        self.step = 0;
    }
}

/// Scale of the Shots pill `t` seconds after a capture: 1.0 → 1.08 → 1.0 over `SHOTS_PULSE_SECS`.
pub const SHOTS_PULSE_SECS: f32 = 0.36;

pub fn shots_pulse_scale(t: f32) -> f32 {
    if !(0.0..SHOTS_PULSE_SECS).contains(&t) {
        return 1.0;
    }
    1.0 + (SHOTS_PULSE_PEAK - 1.0) * (std::f32::consts::PI * t / SHOTS_PULSE_SECS).sin()
}

/// Latest capture shown by the Shots pill.
#[derive(Debug, Clone, Copy)]
pub struct ShotsPill<'a> {
    /// Path of the latest screenshot; its pixels are passed to the surface by path.
    pub latest: Option<&'a str>,
    pub unseen: u32,
    /// Pulse scale, `1.0` at rest.
    pub scale: f32,
}

impl Default for ShotsPill<'_> {
    fn default() -> Self {
        Self { latest: None, unseen: 0, scale: 1.0 }
    }
}

pub struct BarData<'a> {
    pub cfg: &'a Config,
    pub snap: &'a SystemSnapshot,
    pub ai: &'a AiUsageSnapshot,
    pub schedule: &'a ScheduleSnapshot,
    pub vpn: &'a VpnSnapshot,
    pub devices: &'a DevicesSnapshot,
    pub localsend: &'a LocalSendSnapshot,
    pub obs: &'a ObsSnapshot,
    pub game: &'a GameStatus,
    pub pacing: &'a FramePacingStats,
    pub pomo: &'a PomodoroSnapshot,
    pub island: &'a IslandState,
    /// Longest recent hitch in ms while it is still worth showing (5 s after it happened).
    pub hitch_ms: Option<f32>,
    /// Current [`RecPulse::alpha`].
    pub rec_alpha: u8,
    pub shots: ShotsPill<'a>,
    pub win_key_active: bool,
    pub overlay_on: bool,
    pub now: i64,
    pub hover: Option<HitAction>,
    pub glow: &'a dyn Fn(HitAction) -> f32,
    pub measure: &'a dyn Fn(&str, Font) -> f32,
}

type C = Canvas<HitAction>;

/// Returns volume percentage step for a `WM_MOUSEWHEEL` detent increment (`120` per notch).
pub fn wheel_volume_delta(acc: &mut i32, delta: i16) -> i32 {
    *acc += delta as i32;
    let steps = *acc / 120;
    *acc -= steps * 120;
    steps * 2
}

/// Milliseconds until the next second or minute boundary for clock updates.
pub fn next_clock_tick_ms(ms_in_minute: u32, show_seconds: bool) -> u32 {
    if show_seconds {
        (1000 - (ms_in_minute % 1000)).max(25)
    } else {
        (60_000 - (ms_in_minute % 60_000)).max(50)
    }
}

/// Human-friendly short title for a known game executable.
pub fn game_label(exe: &str) -> &str {
    let stem = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let base = stem.strip_suffix(".exe").or_else(|| stem.strip_suffix(".EXE")).unwrap_or(stem);
    match base.to_ascii_lowercase().as_str() {
        "genshinimpact" | "yuanshen" => "Genshin",
        "starrail" => "Star Rail",
        "zenlesszonezero" => "ZZZ",
        "wuthering waves" | "client-win64-shipping" => "WuWa",
        "cyberpunk2077" => "Cyberpunk",
        "eldenring" => "Elden Ring",
        "valorant-win64-shipping" | "valorant" => "VALORANT",
        "cs2" => "CS2",
        "overwatch" => "Overwatch",
        _ => {
            if let Some((idx, _)) = base.char_indices().nth(14) {
                &base[..idx]
            } else {
                base
            }
        }
    }
}

/// Remaining % of one account right now; an account without windows has its full quota.
fn account_left(a: &AiAccountUsage, now: i64) -> f32 {
    a.min_left(now).unwrap_or(100.0).clamp(0.0, 100.0)
}

/// Ready accounts (no error, more than 5% left), total accounts and the remaining % of each.
pub fn ai_ready_counts(ai: &AiUsageSnapshot) -> (usize, usize, Vec<f32>) {
    ai_ready_counts_at(ai, chrono::Utc::now().timestamp())
}

/// [`ai_ready_counts`] at `now` (Unix seconds), so expired windows count as full.
pub fn ai_ready_counts_at(ai: &AiUsageSnapshot, now: i64) -> (usize, usize, Vec<f32>) {
    let lefts: Vec<f32> = ai.accounts.iter().map(|a| account_left(a, now)).collect();
    let ready = ai.accounts.iter().zip(&lefts).filter(|(a, l)| a.error.is_none() && **l > 5.0).count();
    (ready, ai.accounts.len(), lefts)
}

/// Index and remaining % of the account that can do the most right now: the best ready
/// account, else the best of all.
fn ai_best(ai: &AiUsageSnapshot, now: i64) -> Option<(usize, f32)> {
    let best = |ready_only: bool| {
        ai.accounts
            .iter()
            .enumerate()
            .map(|(i, a)| (i, a, account_left(a, now)))
            .filter(|(_, a, l)| !ready_only || (a.error.is_none() && *l > 5.0))
            .max_by(|x, y| x.2.total_cmp(&y.2))
            .map(|(i, _, l)| (i, l))
    };
    best(true).or_else(|| best(false))
}

/// `"AI 5h 78% · wk 41% left"` for the best account, plus the ready count with several accounts.
fn ai_tooltip(ai: &AiUsageSnapshot, now: i64) -> Option<String> {
    let (i, left) = ai_best(ai, now)?;
    let a = &ai.accounts[i];
    let spans: Vec<String> = [("5h", a.five_hour()), ("wk", a.weekly())]
        .into_iter()
        .filter_map(|(tag, w)| w.map(|w| format!("{tag} {:.0}%", w.left_at(now))))
        .collect();
    let mut tip = if spans.is_empty() { format!("AI {left:.0}% left") } else { format!("AI {} left", spans.join(" · ")) };
    if ai.accounts.len() > 1 {
        let (ready, total, _) = ai_ready_counts_at(ai, now);
        tip.push_str(&format!(" · {ready}/{total} ready"));
    }
    Some(tip)
}

/// `"00:04:12.400"` → `"04:12"`; hours are kept once they count.
fn short_timecode(tc: &str) -> String {
    let whole = tc.split('.').next().unwrap_or("").trim();
    let parts: Vec<&str> = whole.split(':').collect();
    match parts.as_slice() {
        [h, m, s] if h.trim_start_matches('0').is_empty() => format!("{m}:{s}"),
        [h, m, s] => format!("{}:{m}:{s}", h.trim_start_matches('0')),
        _ => whole.to_string(),
    }
}

/// Caps every corner radius at the shared [`aether_ui::scene::Rect::clamped_radius`] limit, so no
/// rectangle can degenerate into a circle or capsule. Transforms only scale about a centre, so
/// clamping at rest geometry stays valid inside `PushTransform`/`PopTransform`.
pub fn clamp_radii(cmds: &mut [Cmd]) {
    for cmd in cmds {
        let (rect, radius) = match cmd {
            Cmd::Fill { rect, radius, .. }
            | Cmd::Stroke { rect, radius, .. }
            | Cmd::VuMeter { rect, radius, .. }
            | Cmd::BitmapRounded { rect, radius, .. } => (rect, radius),
            _ => continue,
        };
        *radius = aether_ui::scene::Rect::new(rect.x, rect.y, rect.w, rect.h).clamped_radius(*radius);
    }
}

/// Live content of one module before the solver decides how much of it is shown.
struct Content {
    glyph: &'static str,
    /// Text next to the glyph; empty when there is nothing to report.
    label: String,
    /// Text when no glyph explains the value.
    text_only: String,
    font: Font,
    tint: u32,
    glyph_tint: u32,
    action: Option<HitAction>,
    /// Recording square drawn instead of the glyph (colour including the breathing alpha).
    dot: Option<u32>,
    /// Latest capture drawn instead of the glyph.
    thumb: Option<String>,
    /// Count drawn after the glyph even when the pill shows its icon only.
    badge: Option<String>,
    /// Widest text the label can take, so a ticking value never resizes the pill.
    reserve: Option<&'static str>,
    tip: Option<String>,
    /// Vector Aether mark drawn instead of the glyph (Launcher).
    mark: bool,
    /// Glyph row drawn instead of glyph + label (StatusCluster): one hit target.
    glyphs: Vec<(&'static str, u32)>,
}

impl Content {
    fn plain(glyph: &'static str, label: String, text_only: String, font: Font, tint: u32, glyph_tint: u32, action: Option<HitAction>) -> Self {
        Self {
            glyph,
            label,
            text_only,
            font,
            tint,
            glyph_tint,
            action,
            dot: None,
            thumb: None,
            badge: None,
            reserve: None,
            tip: None,
            mark: false,
            glyphs: Vec::new(),
        }
    }
}

/// Gap between StatusCluster glyphs.
const CLUSTER_GAP: f32 = 8.0;

/// "File Explorer" clamped to [APP_TITLE_MAX] characters with an ellipsis.
pub fn app_title(name: &str) -> String {
    let name = name.trim();
    if name.chars().count() <= APP_TITLE_MAX {
        return name.to_string();
    }
    let mut out: String = name.chars().take(APP_TITLE_MAX - 1).collect::<String>().trim_end().to_string();
    out.push('…');
    out
}

/// Network · sound · battery (or Bluetooth) glyphs of the status cluster, plus a muted quiet
/// glyph while Aether Quiet is on. Muted and disconnected are normal states: muted ink.
fn status_glyphs(d: &BarData<'_>, live: &BarLive, pal: &ThemePalette) -> Vec<(&'static str, u32)> {
    let cc = &live.control;
    let mut out = Vec::new();
    if cc.aether_quiet {
        out.push(("\u{E708}", pal.muted));
    }
    let wifi = cc.wifi.as_ref().filter(|w| w.state == RadioState::On && w.detail.is_some());
    let net = if cc.ethernet_connected {
        ("\u{E839}", pal.text)
    } else if let Some(w) = wifi {
        let glyph = match w.signal.unwrap_or(100) {
            0..=33 => "\u{E872}",
            34..=66 => "\u{E873}",
            _ => "\u{E701}",
        };
        (glyph, pal.text)
    } else if d.vpn.any_connected {
        ("\u{E705}", pal.text)
    } else {
        ("\u{E871}", pal.muted)
    };
    out.push(net);
    let a = &d.snap.audio;
    out.push(if a.muted { (icon::MUTED, pal.muted) } else { (icon::SPEAKER, pal.text) });
    if let Some(b) = cc.battery {
        let ink = if b.pct <= 10 && !b.plugged { pal.crit } else { pal.text };
        out.push((if b.charging || b.plugged { "\u{EA93}" } else { "\u{E83F}" }, ink));
    } else if d.devices.devices.iter().any(|x| x.connected) {
        out.push(("\u{E702}", pal.text));
    }
    out
}

fn cluster_w(d: &BarData<'_>, tokens: &DesignTokens, glyphs: &[(&'static str, u32)]) -> f32 {
    let g = glyph_w(tokens);
    let total: f32 = glyphs.iter().map(|(s, _)| (d.measure)(s, Font::Icon).ceil().max(g)).sum();
    total + CLUSTER_GAP * glyphs.len().saturating_sub(1) as f32 + 2.0 * PAD
}

/// Whether `name` is a custom module the bar knows how to act on.
fn known_custom(name: &str) -> bool {
    name == ISLAND_ID || name.trim().eq_ignore_ascii_case("dock")
}

/// Content of a built-in or custom module; `None` for the status strip, which draws itself,
/// and for custom modules nothing would happen on click (those are hidden).
fn content(d: &BarData<'_>, live: &BarLive, pal: &ThemePalette, id: &BarModuleId, with_date: bool) -> Option<Content> {
    let named = |glyph, name: &str, action| {
        Content::plain(glyph, name.into(), name.into(), Font::Small, pal.text, pal.muted, Some(action))
    };
    // `label` is the live value; alone it would be ambiguous, so text-only modules name it.
    let value = |glyph, name: &str, label: String, tint, tab| {
        let text_only = if label.is_empty() { name.into() } else { format!("{name} {label}") };
        Content::plain(glyph, label, text_only, Font::Mono, tint, mix(pal.muted, tint, 0.5), Some(HitAction::Hub(tab)))
    };
    let snap = d.snap;
    let game_active = d.game.active_game.as_deref().is_some_and(|g| !g.is_empty());
    Some(match id {
        BarModuleId::Launcher => Content { glyph_tint: pal.accent, mark: true, ..named("", "Start", HitAction::Launcher) },
        BarModuleId::Lens => named("\u{E721}", "Lens", HitAction::Lens),
        BarModuleId::Files => named("\u{E8B7}", "Files", HitAction::Hub(HubTab::Files)),
        BarModuleId::Captures => shots_content(d, pal),
        BarModuleId::Settings => named("\u{E713}", "Settings", HitAction::Settings),
        BarModuleId::Notifications => named("\u{EA8F}", "Alerts", HitAction::Notifications),
        BarModuleId::Focus => focus_content(d, pal),
        BarModuleId::Gaming => gaming_content(d, pal),
        BarModuleId::Obs => obs_content(d, pal),
        BarModuleId::Cpu => {
            let pct = snap.cpu.usage_pct;
            value("\u{EEA1}", "CPU", format!("{pct:.0}%"), load_tint(pal, pct), HubTab::Metrics)
        }
        BarModuleId::Ram => {
            let pct = snap.memory.usage_pct;
            value("\u{EEA0}", "RAM", format!("{pct:.0}%"), load_tint(pal, pct), HubTab::Metrics)
        }
        BarModuleId::Gpu => {
            let gpu = &snap.gpu;
            // The Gaming pill owns FPS while a game runs; never repeat it here.
            let label = match (game_active, gpu.active, gpu.fps, gpu.frame_time_ms) {
                (true, ..) | (false, true, None, _) | (false, true, _, None) => {
                    format!("{:.0}% · {}", gpu.load_pct, fmt_bytes(gpu.vram_used_bytes))
                }
                (false, true, Some(fps), Some(ft)) => format!("{fps:.0} FPS · {ft:.1}ms · {:.0}%", gpu.load_pct),
                _ => format!("{:.0}%", gpu.load_pct),
            };
            let tint = match gpu.frame_time_ms {
                Some(ft) if !game_active && gpu.active && ft > 25.0 => pal.warn,
                _ => load_tint(pal, gpu.load_pct),
            };
            value("\u{E7F4}", "GPU", label, tint, HubTab::Metrics)
        }
        BarModuleId::Network => {
            let (label, glyph_tint) = bt_or_vpn_summary(d, pal).unwrap_or((String::new(), pal.muted));
            let base = value("\u{E968}", "Net", label, pal.text, HubTab::Network);
            Content { font: Font::Small, glyph_tint, ..base }
        }
        BarModuleId::Audio => {
            let (pct, muted) = (snap.audio.volume_pct, snap.audio.muted);
            let label = if muted { "Muted".into() } else { format!("{pct}%") };
            // Muted is a normal state: muted ink, not a warning.
            let (glyph, tint) = if muted { (icon::MUTED, pal.muted) } else { (icon::SPEAKER, pal.text) };
            Content { glyph_tint: tint, ..value(glyph, "Vol", label, tint, HubTab::Audio) }
        }
        BarModuleId::Keyboard => {
            value("\u{E765}", "KB", snap.keyboard_layout.clone(), pal.text, HubTab::Productivity)
        }
        BarModuleId::AiUsage => {
            let best = ai_best(d.ai, d.now);
            let (label, tint) = match best {
                None => (String::new(), pal.muted),
                Some((_, left)) => (format!("{left:.0}% left"), left_color(pal, left)),
            };
            let base = value("\u{E99A}", "AI", label, tint, HubTab::AiUsage);
            Content { tip: ai_tooltip(d.ai, d.now), ..base }
        }
        BarModuleId::Schedule => {
            let label = schedule_whisper(d).unwrap_or_default();
            let text_only = if label.is_empty() { "Schedule".into() } else { label.clone() };
            let soon = matches!(d.island.activity.kind, IslandKind::ImminentShift { in_progress: false, .. });
            let glyph_tint = if soon { pal.warn } else { pal.muted };
            Content { label, text_only, glyph_tint, ..named("\u{E787}", "", HitAction::Hub(HubTab::Schedule)) }
        }
        BarModuleId::Clock => {
            let (time, date) = format_clock(d.now, d.cfg.show_seconds, with_date);
            let label = if date.is_empty() { time } else { format!("{date}  {time}") };
            let base = named("\u{E823}", &label, CLOCK_ACTION);
            Content { font: Font::UiBold, ..base }
        }
        // The foreground app's name: a label, not a button.
        BarModuleId::AppTitle => {
            let app = live.foreground.as_ref().filter(|a| !a.display_name.trim().is_empty())?;
            let title = app_title(&app.display_name);
            Content::plain("", title.clone(), title, Font::UiBold, pal.text, pal.muted, None)
        }
        BarModuleId::StatusCluster => Content {
            glyphs: status_glyphs(d, live, pal),
            ..Content::plain("", String::new(), String::new(), Font::Icon, pal.text, pal.text, Some(STATUS_ACTION))
        },
        BarModuleId::TrayPeek => Content::plain("\u{2303}", String::new(), "Tray".into(), Font::Small, pal.text, pal.muted, Some(TRAY_PEEK_ACTION?)),
        // The live strip is injected by live_layout; unknown ids from newer builds stay hidden.
        // TODO(seam): W2A draws `QuickAction` (`quick_content`); hidden until then.
        BarModuleId::Island | BarModuleId::QuickAction | BarModuleId::Unknown(_) => return None,
        BarModuleId::Custom(name) if !known_custom(name) || name == ISLAND_ID => return None,
        BarModuleId::Custom(name) => named("\u{E734}", name, HitAction::Dock),
    })
}

/// One OBS pill for every OBS state; the island never repeats it while this pill is visible.
fn obs_content(d: &BarData<'_>, pal: &ThemePalette) -> Content {
    let obs = d.obs;
    let base = |label: String, glyph_tint| Content {
        font: Font::Mono,
        ..Content::plain("\u{E714}", label.clone(), label, Font::Mono, pal.text, glyph_tint, Some(HitAction::Hub(HubTab::Obs)))
    };
    let error = obs.ws_error.as_deref().map(str::trim).filter(|e| obs.running && !e.is_empty());
    if let Some(err) = error {
        return Content { font: Font::Small, tip: Some(format!("OBS: {err}")), ..base("OBS".into(), pal.warn) };
    }
    let tc = short_timecode(&obs.record_timecode);
    let join = |tag: &str| if tc.is_empty() { tag.to_string() } else { format!("{tag} {tc}") };
    let dot = Some(ThemePalette::with_alpha(pal.crit, d.rec_alpha));
    let ct = match (obs.recording, obs.streaming) {
        (true, true) => Content { dot, reserve: Some("Live · Rec 00:00:00"), ..base(join("Live · Rec"), pal.crit) },
        (true, false) => Content { dot, reserve: Some("Rec 00:00:00"), ..base(join("Rec"), pal.crit) },
        (false, true) => Content { reserve: Some("Live 00:00:00"), ..base(join("Live"), pal.crit) },
        _ if obs.replay_active => Content { font: Font::Small, ..base("Replay".into(), pal.ok) },
        _ => Content { font: Font::Small, ..base("OBS".into(), pal.muted) },
    };
    // The input overlay has no pill of its own; its state rides on the OBS tooltip.
    if d.overlay_on {
        Content { tip: Some("Input overlay on".into()), ..ct }
    } else {
        ct
    }
}

/// `118 fps · 1% 96` while a game runs, `Hitch 512 ms` for 5 s after a hitch, else `Gaming`.
fn gaming_content(d: &BarData<'_>, pal: &ThemePalette) -> Content {
    let action = Some(HitAction::Hub(HubTab::Gaming));
    let glyph = "\u{E7FC}";
    let Some(exe) = d.game.active_game.as_deref().filter(|g| !g.is_empty()) else {
        return Content::plain(glyph, "Gaming".into(), "Gaming".into(), Font::Small, pal.text, pal.muted, action);
    };
    let name = game_label(exe);
    if let Some(ms) = d.hitch_ms.filter(|ms| *ms >= HITCH_MS) {
        let tint = if ms >= 250.0 { pal.crit } else { pal.warn };
        let label = format!("Hitch {ms:.0} ms");
        let base = Content::plain(glyph, label.clone(), format!("{name} · {label}"), Font::Mono, tint, tint, action);
        return Content { reserve: Some("Hitch 0000 ms"), ..base };
    }
    let p = d.pacing;
    let fps = if p.live_fps > 0.0 { p.live_fps } else { p.avg_fps };
    if fps <= 0.0 {
        return Content::plain(glyph, name.into(), name.into(), Font::Small, pal.text, pal.ok, action);
    }
    let low = p.one_percent_low_fps;
    let uneven = low > 0.0 && p.avg_fps > 0.0 && low < 0.6 * p.avg_fps;
    let tint = if uneven { pal.warn } else { pal.text };
    let label = if low > 0.0 { format!("{fps:.0} fps · 1% {low:.0}") } else { format!("{fps:.0} fps") };
    let base = Content::plain(glyph, label.clone(), format!("{name} {label}"), Font::Mono, tint, pal.ok, action);
    Content { reserve: Some("000 fps · 1% 000"), ..base }
}

/// `Focus 12:34` while a Pomodoro runs, so the island never repeats it.
fn focus_content(d: &BarData<'_>, pal: &ThemePalette) -> Content {
    let action = Some(HitAction::Hub(HubTab::Productivity));
    let p = d.pomo;
    if p.phase == PomodoroPhase::Idle {
        return Content::plain("\u{E708}", "Focus".into(), "Focus".into(), Font::Small, pal.text, pal.muted, action);
    }
    let is_break = p.phase == PomodoroPhase::Break;
    let tag = if !p.running { "Paused" } else if is_break { "Break" } else { "Focus" };
    let label = format!("{tag} {:02}:{:02}", p.remaining_secs / 60, p.remaining_secs % 60);
    let glyph_tint = if is_break { pal.ok } else { pal.accent };
    let base = Content::plain("\u{E708}", label.clone(), label, Font::Mono, pal.text, glyph_tint, action);
    Content { reserve: Some("Paused 00:00"), ..base }
}

/// Latest capture thumbnail plus the unseen count.
fn shots_content(d: &BarData<'_>, pal: &ThemePalette) -> Content {
    let n = d.shots.unseen;
    let (label, text_only) = if n > 0 { (format!("{n} new"), format!("Shots · {n} new")) } else { ("Shots".into(), "Shots".into()) };
    let base = Content::plain("\u{EB9F}", label, text_only, Font::Small, pal.text, pal.muted, Some(HitAction::Hub(HubTab::Captures)));
    Content {
        thumb: d.shots.latest.filter(|p| !p.is_empty()).map(str::to_owned),
        badge: (n > 0).then(|| n.to_string()),
        ..base
    }
}

/// Hover text per pill, for the bar tooltip.
pub fn tooltips(d: &BarData<'_>) -> Vec<(HitAction, String)> {
    let pal = d.cfg.theme.palette();
    [BarModuleId::Obs, BarModuleId::AiUsage]
        .iter()
        .filter_map(|id| content(d, &BarLive::default(), &pal, id, false))
        .filter_map(|ct| Some((ct.action?, ct.tip?)))
        .collect()
}

/// Neutral until a load is worth noticing.
fn load_tint(pal: &ThemePalette, pct: f32) -> u32 {
    if pct >= 65.0 {
        load_color(pal, pct)
    } else {
        pal.text
    }
}

/// Width of the glyph column.
fn glyph_w(tokens: &DesignTokens) -> f32 {
    (tokens.body_size * 1.3).ceil()
}

/// Custom glyphs may be icon-font code points, emoji or a letter.
fn glyph_font(glyph: &str) -> Font {
    if glyph.chars().any(|ch| matches!(ch as u32, 0xE000..=0xF8FF)) {
        Font::Icon
    } else {
        Font::UiBold
    }
}

fn custom_icon(m: &BarModuleConfig) -> Option<&str> {
    m.icon.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Width of the cell left of the label: thumbnail, custom icon or glyph.
fn cell_w(d: &BarData<'_>, tokens: &DesignTokens, custom: Option<&str>, ct: &Content) -> f32 {
    match (custom, &ct.thumb) {
        (Some(g), _) => ((d.measure)(g, glyph_font(g)).ceil()).max(glyph_w(tokens)),
        (None, Some(_)) => THUMB_W,
        (None, None) => glyph_w(tokens),
    }
}

/// Width of the badge drawn after the icon cell, including its gap.
fn badge_w(d: &BarData<'_>, ct: &Content) -> f32 {
    ct.badge.as_deref().map_or(0.0, |b| INNER_GAP + (d.measure)(b, Font::Small).ceil() + 2.0)
}

/// Micro-bars drawn between the AI glyph and its count.
fn extra_w(d: &BarData<'_>, id: &BarModuleId) -> f32 {
    match id {
        BarModuleId::AiUsage if !d.ai.accounts.is_empty() => {
            d.ai.accounts.len().min(MAX_MICRO_BARS) as f32 * MICRO_BAR_W + 3.0
        }
        _ => 0.0,
    }
}

fn measure_module(d: &BarData<'_>, tokens: &DesignTokens, m: &BarModuleConfig, ct: &Content) -> ModuleMeasure {
    if !ct.glyphs.is_empty() {
        let w = cluster_w(d, tokens, &ct.glyphs);
        return ModuleMeasure { config: m.clone(), full_width: w, icon_width: w, label: String::new() };
    }
    if text_only_content(ct) {
        let w = (d.measure)(&ct.text_only, ct.font).ceil() + 2.0 + 2.0 * PAD;
        return ModuleMeasure { config: m.clone(), full_width: w, icon_width: 0.0, label: ct.text_only.clone() };
    }
    let label = if m.display_mode == BarDisplayMode::TextOnly { &ct.text_only } else { &ct.label };
    // The solver paints the override verbatim, so that is what must fit.
    let shown = m.label.as_deref().unwrap_or(label).trim();
    let icon_width = cell_w(d, tokens, custom_icon(m), ct) + 2.0 * PAD + badge_w(d, ct);
    let mut text_w = (d.measure)(shown, ct.font).ceil() + 2.0;
    if let (None, Some(widest)) = (&m.label, ct.reserve) {
        // Only the template for the shown mode counts: text-only labels carry a name prefix.
        if m.display_mode != BarDisplayMode::TextOnly {
            text_w = text_w.max((d.measure)(widest, ct.font).ceil() + 2.0);
        }
    }
    let full_width = match m.display_mode {
        BarDisplayMode::TextOnly => text_w + extra_w(d, &m.id) + 2.0 * PAD,
        _ => icon_width - badge_w(d, ct) + INNER_GAP + extra_w(d, &m.id) + text_w,
    };
    ModuleMeasure { config: m.clone(), full_width, icon_width, label: label.clone() }
}

/// Content with nothing to draw but its text (`AppTitle`).
fn text_only_content(ct: &Content) -> bool {
    ct.glyph.is_empty() && !ct.mark && ct.glyphs.is_empty()
}

/// Visible pill that already shows what the status strip would say.
fn absorbing_module(kind: &IslandKind) -> Option<BarModuleId> {
    match kind {
        IslandKind::Recording { .. } | IslandKind::Alert { .. } => Some(BarModuleId::Obs),
        IslandKind::GameArmed { .. } => Some(BarModuleId::Gaming),
        IslandKind::ImminentShift { .. } => Some(BarModuleId::Schedule),
        IslandKind::Pomodoro { .. } => Some(BarModuleId::Focus),
        _ => None,
    }
}

/// Configured layout plus, while something is live that no visible pill shows, the status strip
/// in the middle of the center zone.
fn live_layout(d: &BarData<'_>, live: &BarLive, w: f32) -> (BarLayoutConfig, Option<f32>) {
    let mut layout = bar_context(d, live).apply(&d.cfg.bar_layout);
    let kind = &d.island.activity.kind;
    if matches!(kind, IslandKind::Idle) || d.island.width < 30.0 {
        return (layout, None);
    }
    // The pill absorbs the strip; it stays only as a fallback when that pill is hidden.
    if let Some(owner) = absorbing_module(kind) {
        if layout.modules.iter().any(|m| m.visible && m.id == owner) {
            // It carries live status now, so it survives overflow like the strip would.
            for m in layout.modules.iter_mut().filter(|m| m.id == owner) {
                m.priority = m.priority.min(1);
            }
            return (layout, None);
        }
    }
    let visible = layout.modules.iter().filter(|m| m.visible && m.zone == BarZone::Center);
    let mut orders: Vec<u16> = visible.map(|m| m.order).collect();
    orders.sort_unstable();
    // Ties sort by position in the list, which places the strip right after this neighbour.
    let order = match orders.len() {
        0 => 0,
        n => orders[(n / 2).saturating_sub(1)],
    };
    layout.modules.push(BarModuleConfig {
        id: BarModuleId::Custom(ISLAND_ID.into()),
        zone: BarZone::Center,
        order,
        display_mode: BarDisplayMode::TextOnly,
        priority: 1,
        ..Default::default()
    });
    let width = d.island.width.min((w * 0.42).max(ISLAND_MIN_W)).min(420.0);
    (layout, Some(width))
}

fn is_island(id: &BarModuleId) -> bool {
    matches!(id, BarModuleId::Custom(name) if name == ISLAND_ID)
}

/// Builds the flat topbar display list and hit regions for `w × h` DIPs.
pub fn build(d: &BarData<'_>, w: f32, h: f32, mouse: Option<(f32, f32)>) -> C {
    build_live(d, &BarLive::current(), w, h, mouse)
}

/// [`build`] with explicit v5 live state.
pub fn build_live(d: &BarData<'_>, live: &BarLive, w: f32, h: f32, mouse: Option<(f32, f32)>) -> C {
    let tokens = DesignTokens::from_config(d.cfg);
    let mut c = Canvas::new(d.cfg.theme, mouse);
    c.pal = tokens.palette;
    let pal = c.pal;

    // Flat matte bar surface + a soft 1px bottom hairline.
    c.fill(Rect::new(0.0, 0.0, w, h), 0.0, pal.bar_bg | 0xFF);
    c.push(Cmd::Line {
        a: (0.0, h - 0.5),
        b: (w, h - 0.5),
        color: ThemePalette::with_alpha(pal.border, 0x50),
        width: 1.0,
    });

    let item_h = (h - 6.0).clamp(20.0, 28.0);
    let py = ((h - item_h) * 0.5).round();
    let with_date = w >= 1320.0;

    let solved = {
        let (layout, island_w) = live_layout(d, live, w);
        // Modules without a measurement (unknown custom ones) are skipped by the solver.
        let measures: Vec<ModuleMeasure> = layout
            .modules
            .iter()
            .filter(|m| m.visible)
            .filter_map(|m| match content(d, live, &pal, &m.id, with_date) {
                Some(ct) => Some(measure_module(d, &tokens, m, &ct)),
                None if is_island(&m.id) => island_w.map(|full_width| ModuleMeasure {
                    config: m.clone(),
                    full_width,
                    icon_width: 0.0,
                    label: d.island.activity.compact_label.clone(),
                }),
                None => None,
            })
            .collect();
        bar_layout::solve(&layout, &measures, w, h, tokens.bar_padding_h, tokens.bar_gap)
    };
    for pill in &solved.pills {
        let r = Rect::new(pill.x, py, pill.w, item_h);
        match content(d, live, &pal, &pill.id, with_date) {
            Some(ct) => {
                let scale = if pill.id == BarModuleId::Captures { d.shots.scale } else { 1.0 };
                c.with_transform(r, scale, (0.0, 0.0), |c| draw_module(c, d, &tokens, pill, &ct, r));
            }
            None if is_island(&pill.id) => build_active_strip(&mut c, d, r, &pal),
            None => {}
        }
    }
    clamp_radii(&mut c.cmds);
    c
}

/// Glyph, recording square or thumbnail in `cell`.
fn draw_cell(c: &mut C, ct: &Content, glyph: &str, custom: bool, cell: Rect, tint: u32) {
    if let (false, Some(color)) = (custom, ct.dot) {
        let sq = Rect::new((cell.x + (cell.w - DOT) * 0.5).round(), (cell.y + (cell.h - DOT) * 0.5).round(), DOT, DOT);
        c.fill(sq, DOT_R, color);
    } else if let (false, Some(path)) = (custom, &ct.thumb) {
        let tr = Rect::new(cell.x + (cell.w - THUMB_W) * 0.5, (cell.y + (cell.h - THUMB_H) * 0.5).round(), THUMB_W, THUMB_H);
        // Placeholder under the image, so a missing thumbnail still reads as a capture.
        c.fill(tr, THUMB_R, c.pal.pill_bg);
        c.push(Cmd::BitmapRounded { rect: tr, radius: THUMB_R, path: path.clone() });
    } else if !custom && ct.mark {
        // Vector Aether mark: a square glyph box centred in the cell, never a text diamond.
        let side = (cell.w.min(cell.h) * 0.62).round().max(8.0);
        let glyph_rect = Rect::new((cell.x + (cell.w - side) * 0.5).round(), (cell.y + (cell.h - side) * 0.5).round(), side, side);
        c.aether_mark(glyph_rect, tint);
    } else {
        c.text(cell, glyph, glyph_font(glyph), tint, Align::Center);
    }
}

/// `StatusCluster`: crisp glyphs in a row, one hit target for the whole cluster.
fn draw_cluster(c: &mut C, d: &BarData<'_>, tokens: &DesignTokens, ct: &Content, r: Rect, g: f32) {
    let pal = c.pal;
    let mut x = r.x + PAD;
    let min = glyph_w(tokens);
    for (glyph, tint) in &ct.glyphs {
        let w = (d.measure)(glyph, Font::Icon).ceil().max(min);
        c.text(Rect::new(x, r.y, w, r.h), *glyph, Font::Icon, mix(*tint, pal.text, g * 0.4), Align::Center);
        x += w + CLUSTER_GAP;
    }
}

fn draw_module(c: &mut C, d: &BarData<'_>, tokens: &DesignTokens, pill: &SolvedPill, ct: &Content, r: Rect) {
    let pal = c.pal;
    let audio_split = pill.id == BarModuleId::Audio && pill.mode == BarDisplayMode::IconAndText;
    let mut g = ct.action.map_or(0.0, |a| (d.glow)(a));
    if audio_split {
        g = g.max((d.glow)(HitAction::MuteMaster));
    }
    if g > 0.01 {
        c.fill(r, tokens.pill_radius, ThemePalette::with_alpha(pal.pill_hover, (g.min(1.0) * 220.0) as u8));
    }

    if !ct.glyphs.is_empty() {
        draw_cluster(c, d, tokens, ct, r, g);
        if let Some(action) = ct.action {
            c.hit(r, action);
        }
        return;
    }
    if text_only_content(ct) {
        let text = Rect::new(r.x + PAD, r.y, (r.w - 2.0 * PAD).max(0.0) + 2.0, r.h);
        c.text(text, &*pill.text, ct.font, ct.tint, Align::Left);
        if let Some(action) = ct.action {
            c.hit(r, action);
        }
        return;
    }
    let custom = pill.icon.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let glyph = custom.unwrap_or(ct.glyph);
    let glyph_tint = mix(ct.glyph_tint, pal.text, g * 0.6);
    let column = match (custom, &ct.thumb) {
        (None, Some(_)) => THUMB_W,
        _ => ((d.measure)(glyph, glyph_font(glyph)).ceil()).max(glyph_w(tokens)),
    };
    let mut x = r.x;
    match pill.mode {
        BarDisplayMode::IconOnly => {
            let badge = badge_w(d, ct);
            let cell = Rect::new(r.x, r.y, r.w - badge, r.h);
            draw_cell(c, ct, glyph, custom.is_some(), cell, glyph_tint);
            if let Some(b) = ct.badge.as_deref().filter(|_| badge > 0.0) {
                let br = Rect::new(cell.right() - PAD + INNER_GAP, r.y, badge, r.h);
                c.text(br, b, Font::Small, pal.accent, Align::Left);
            }
        }
        BarDisplayMode::IconAndText => {
            let cell = Rect::new(r.x + PAD, r.y, column, r.h);
            draw_cell(c, ct, glyph, custom.is_some(), cell, glyph_tint);
            x = cell.right() + INNER_GAP;
        }
        BarDisplayMode::TextOnly => x += PAD,
    }
    if pill.mode != BarDisplayMode::IconOnly {
        let extra = extra_w(d, &pill.id);
        // Squeezed modules give the micro-bars up before their text.
        if extra > 0.0 && x + extra + PAD < r.right() {
            micro_bars(c, d, x, r);
            x += extra;
        }
        let text = Rect::new(x, r.y, (r.right() - PAD - x).max(0.0) + 2.0, r.h);
        c.text(text, &*pill.text, ct.font, ct.tint, Align::Left);
    }
    if pill.id == BarModuleId::Launcher && d.win_key_active {
        c.fill(Rect::new(r.x + r.w * 0.5 - 8.0, r.bottom() - 2.0, 16.0_f32.min(r.w), 2.0), 0.5, pal.ok);
    }
    if pill.id == BarModuleId::Focus && pill.mode != BarDisplayMode::IconOnly && d.pomo.phase != PomodoroPhase::Idle {
        if let Some(total) = (d.pomo.total_secs > 0).then_some(d.pomo.total_secs as f32) {
            let done = 1.0 - (d.pomo.remaining_secs as f32 / total).clamp(0.0, 1.0);
            let fw = ((r.w - 2.0 * PAD) * done).max(2.0);
            c.fill(Rect::new(r.x + PAD, r.bottom() - 2.0, fw, 2.0), 0.5, ct.glyph_tint);
        }
    }

    if audio_split {
        let mute_w = (PAD + column + INNER_GAP * 0.5).min(r.w * 0.5);
        c.hit(Rect::new(r.x, r.y, mute_w, r.h), HitAction::MuteMaster);
        c.hit(Rect::new(r.x + mute_w, r.y, r.w - mute_w, r.h), HitAction::Hub(HubTab::Audio));
    } else if let Some(action) = ct.action {
        c.hit(r, action);
    }
}

/// Remaining quota per AI account: height and colour both mean "left".
fn micro_bars(c: &mut C, d: &BarData<'_>, x: f32, r: Rect) {
    let pal = c.pal;
    let (_, _, lefts) = ai_ready_counts_at(d.ai, d.now);
    let full_h = 11.0;
    let top = r.y + (r.h - full_h) * 0.5;
    for (i, left) in lefts.into_iter().take(MAX_MICRO_BARS).enumerate() {
        let color = match left_color(&pal, left) {
            crit if crit == pal.crit => ThemePalette::with_alpha(pal.crit, 0x85),
            other => other,
        };
        let h = (left / 100.0 * full_h).clamp(2.5, full_h);
        let bx = x + i as f32 * MICRO_BAR_W;
        c.fill(Rect::new(bx, top, 3.0, full_h), 1.0, ThemePalette::with_alpha(pal.border, 0x55));
        c.fill(Rect::new(bx, top + full_h - h, 3.0, h), 1.0, color);
    }
}

/// Borderless live capsule: `pill_bg` (one step up on hover), a 3 DIP state bar and the label.
/// Actions are never inline: a click opens the island popover.
fn build_active_strip(c: &mut C, d: &BarData<'_>, r: Rect, pal: &ThemePalette) {
    let act = &d.island.activity;
    let hover = d.hover.is_some_and(HitAction::is_island);
    // Hover wash follows the island's expand spring (no width change: hover never grows it).
    let g = (d.glow)(HitAction::IslandPrimary).max(d.island.expand.clamp(0.0, 1.0)).max(if hover { 0.7 } else { 0.0 });
    c.fill(r, 8.0, mix(pal.pill_bg, pal.pill_hover, g));

    // Recording breathes with the same alpha as the OBS square.
    let accent = if matches!(act.kind, IslandKind::Recording { .. }) {
        ThemePalette::with_alpha(act.accent, d.rec_alpha)
    } else {
        act.accent
    };
    // State square (not a tick): the same 8 DIP mark as the OBS pill.
    c.fill(Rect::new(r.x + 6.0, r.y + (r.h - 8.0) * 0.5, 8.0, 8.0), 2.0, accent);

    if let IslandKind::Pomodoro { progress, .. } = &act.kind {
        let fw = ((r.w - 16.0) * progress.clamp(0.0, 1.0)).max(2.0);
        c.fill(Rect::new(r.x + 8.0, r.bottom() - 2.0, fw, 2.0), 1.0, act.accent);
    }

    let text_r = Rect::new(r.x + 16.0, r.y, (r.w - 22.0).max(20.0), r.h);
    c.text(text_r, act.compact_label.as_str(), Font::Mono, pal.text, Align::Left);
    c.hit(r, HitAction::IslandPrimary);
}
fn schedule_whisper(d: &BarData<'_>) -> Option<String> {
    if let Some(ev) = d.schedule.current_event.as_ref().or(d.schedule.next_event.as_ref()) {
        let title: String = ev.title.chars().take(16).collect();
        let when = if ev.all_day {
            "Today".into()
        } else if let Some(dt) = Local.timestamp_opt(ev.start_epoch, 0).single() {
            let diff = ev.start_epoch - d.now;
            if diff <= 0 {
                "Now".into()
            } else if diff < 3600 {
                format!("In {}m", (diff + 59) / 60)
            } else {
                dt.format("%H:%M").to_string()
            }
        } else {
            String::new()
        };
        let s = if when.is_empty() { title } else { format!("{when} · {title}") };
        return Some(s.chars().take(24).collect());
    }
    None
}

fn bt_or_vpn_summary(d: &BarData<'_>, pal: &ThemePalette) -> Option<(String, u32)> {
    if let Some(dev) = d.devices.devices.iter().find(|x| x.connected && x.battery_pct.is_some()) {
        let bat = dev.battery_pct.unwrap_or(0);
        let col = if bat <= 20 { pal.warn } else { pal.ok };
        return Some((format!("BT {bat}%"), col));
    }
    if d.localsend.running && !d.localsend.peers.is_empty() {
        return Some((format!("LS {}", d.localsend.peers.len()), pal.ok));
    }
    if !d.vpn.entries.is_empty() {
        // "VPN off" is a normal state: muted ink.
        let col = if d.vpn.any_connected { pal.ok } else { pal.muted };
        return Some((if d.vpn.any_connected { "VPN".into() } else { "VPN off".into() }, col));
    }
    None
}

fn format_clock(now: i64, show_seconds: bool, with_date: bool) -> (String, String) {
    let dt = Local.timestamp_opt(now, 0).single().unwrap_or_else(Local::now);
    let time = dt.format(if show_seconds { "%H:%M:%S" } else { "%H:%M" }).to_string();
    let date = if with_date { dt.format("%a %d").to_string() } else { String::new() };
    (time, date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{AiAccountUsage, AiWindowLimit, CalendarEvent, CalendarKind, GpuTelemetry};

    fn measure(s: &str, _: Font) -> f32 {
        s.chars().count() as f32 * 6.5
    }

    struct Fix {
        cfg: Config,
        snap: SystemSnapshot,
        ai: AiUsageSnapshot,
        sched: ScheduleSnapshot,
        vpn: VpnSnapshot,
        dev: DevicesSnapshot,
        ls: LocalSendSnapshot,
        obs: ObsSnapshot,
        game: GameStatus,
        pacing: FramePacingStats,
        pomo: PomodoroSnapshot,
        island: IslandState,
        hitch_ms: Option<f32>,
        rec_alpha: u8,
        latest: Option<String>,
        unseen: u32,
        shots_scale: f32,
    }

    fn account(label: &str, used_percent: f32) -> AiAccountUsage {
        AiAccountUsage {
            label: label.into(),
            windows: vec![AiWindowLimit { used_percent, ..Default::default() }],
            ..Default::default()
        }
    }

    impl Fix {
        fn new() -> Self {
            let cfg = Config {
                theme: aether_types::ThemeName::Slate,
                bar_layout: BarLayoutConfig::v4_default(),
                ..Default::default()
            };
            let sched = ScheduleSnapshot {
                next_event: Some(CalendarEvent {
                    title: "Engineering Review".into(),
                    start_epoch: 1_796_005_400,
                    end_epoch: 1_796_009_000,
                    kind: CalendarKind::Custom,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let mut snap = SystemSnapshot::default();
            snap.gpu = GpuTelemetry {
                active: true,
                load_pct: 68.0,
                vram_used_bytes: 5 * 1024 * 1024 * 1024,
                process_name: "GenshinImpact.exe".into(),
                fps: Some(143.8),
                frame_time_ms: Some(6.9),
                frame_time_p99_ms: Some(9.2),
            };
            snap.keyboard_layout = "PL".into();
            let ai = AiUsageSnapshot {
                accounts: vec![account("Claude 1", 100.0), account("Claude 2", 24.0)],
                min_left_pct: 0.0,
                tightest_label: "Claude 1 · 5-hour".into(),
                best_left_pct: Some(76.0),
                ..Default::default()
            };
            Self {
                cfg,
                snap,
                ai,
                sched,
                vpn: VpnSnapshot::default(),
                dev: DevicesSnapshot::default(),
                ls: LocalSendSnapshot::default(),
                obs: ObsSnapshot::default(),
                game: GameStatus::default(),
                pacing: FramePacingStats::default(),
                pomo: PomodoroSnapshot::default(),
                island: IslandState::default(),
                hitch_ms: None,
                rec_alpha: 0xFF,
                latest: None,
                unseen: 0,
                shots_scale: 1.0,
            }
        }

        /// Replaces the layout with `modules`.
        fn with(modules: Vec<BarModuleConfig>) -> Self {
            let mut f = Self::new();
            f.cfg.bar_layout.modules = modules;
            f
        }

        fn live(mut self, kind: IslandKind, label: &str, width: f32, expand: f32) -> Self {
            self.island.width = width;
            self.island.expand = expand;
            self.island.activity.kind = kind;
            self.island.activity.compact_label = label.into();
            self
        }

        /// Hides the module `id`, so the status strip falls back for it.
        fn hide(mut self, id: BarModuleId) -> Self {
            self.cfg.bar_layout.modules.iter_mut().filter(|m| m.id == id).for_each(|m| m.visible = false);
            self
        }

        fn recording(mut self) -> Self {
            self.obs = ObsSnapshot {
                running: true,
                ws_connected: true,
                recording: true,
                record_timecode: "00:04:12.400".into(),
                ..Default::default()
            };
            self.live(recording(), "Rec 04:12", 400.0, 1.0)
        }

        fn gaming(mut self) -> Self {
            self.game.active_game = Some("GenshinImpact.exe".into());
            self.pacing = FramePacingStats { live_fps: 118.4, avg_fps: 117.0, one_percent_low_fps: 96.2, ..Default::default() };
            self
        }

        fn data(&self) -> BarData<'_> {
            BarData {
                cfg: &self.cfg,
                snap: &self.snap,
                ai: &self.ai,
                schedule: &self.sched,
                vpn: &self.vpn,
                devices: &self.dev,
                localsend: &self.ls,
                obs: &self.obs,
                game: &self.game,
                pacing: &self.pacing,
                pomo: &self.pomo,
                island: &self.island,
                hitch_ms: self.hitch_ms,
                rec_alpha: self.rec_alpha,
                shots: ShotsPill { latest: self.latest.as_deref(), unseen: self.unseen, scale: self.shots_scale },
                win_key_active: true,
                overlay_on: false,
                now: 1_796_000_000,
                hover: None,
                glow: &|_| 1.0,
                measure: &measure,
            }
        }

        fn build(&self, w: f32) -> C {
            build(&self.data(), w, 32.0, None)
        }
    }

    fn module(id: BarModuleId, zone: BarZone, order: u16, mode: BarDisplayMode) -> BarModuleConfig {
        BarModuleConfig { id, zone, order, display_mode: mode, ..Default::default() }
    }

    fn texts(c: &C) -> Vec<String> {
        c.cmds
            .iter()
            .filter_map(|c| match c {
                Cmd::Text { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    fn text_color(c: &C, want: &str) -> u32 {
        c.cmds
            .iter()
            .find_map(|c| match c {
                Cmd::Text { text, color, .. } if &**text == want => Some(*color),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {want}: {:?}", texts(c)))
    }

    fn has(c: &C, action: HitAction) -> bool {
        c.hits.iter().any(|(_, a)| *a == action)
    }

    fn hit(c: &C, action: HitAction) -> Rect {
        c.hits.iter().find(|(_, a)| *a == action).unwrap_or_else(|| panic!("{action:?}")).0
    }

    fn pomo_kind() -> IslandKind {
        IslandKind::Pomodoro { label: "Focus".into(), remaining_secs: 60, progress: 0.5, is_break: false, paused: false }
    }

    fn recording() -> IslandKind {
        IslandKind::Recording { timecode: "00:04:12".into(), scene: "Game".into(), streaming: false }
    }

    fn pal() -> ThemePalette {
        DesignTokens::from_config(&Config { theme: aether_types::ThemeName::Slate, ..Default::default() }).palette
    }

    /// Every rounded rect obeys `r <= 0.4 * min(w, h)` (no circles, capsules or arcs).
    fn assert_circle_free(c: &C, ctx: &str) {
        for cmd in &c.cmds {
            match cmd {
                Cmd::Fill { rect, radius, .. }
                | Cmd::Stroke { rect, radius, .. }
                | Cmd::BitmapRounded { rect, radius, .. } => {
                    assert!(*radius <= rect.w.min(rect.h) * 0.4 + 0.001, "{ctx}: {cmd:?}");
                }
                _ => {}
            }
        }
    }

    #[test]
    fn layout_is_disjoint_and_circle_free_at_every_width() {
        use BarDisplayMode::*;
        let mut scenes = vec![Fix::new(), Fix::new().recording(), Fix::new().recording().hide(BarModuleId::Obs)];
        for expand in [0.0, 0.5, 1.0] {
            scenes.push(Fix::new().gaming().hide(BarModuleId::Gaming).live(
                IslandKind::GameArmed { game: "ZZZ".into(), replay_armed: true, overlay_on: true },
                "ZZZ · Replay",
                170.0 + 120.0 * expand,
                expand,
            ));
        }
        scenes.push(Fix::new().live(IslandKind::Transient { label: "Saved".into(), ok: true }, "Saved", 124.0, 0.0));
        let mut shots = Fix::new();
        shots.latest = Some("C:\\s.png".into());
        shots.unseen = 3;
        shots.shots_scale = 1.08;
        scenes.push(shots);
        for mode in [IconAndText, IconOnly, TextOnly] {
            let mut f = Fix::new().recording().gaming();
            f.latest = Some("C:\\s.png".into());
            f.unseen = 12;
            f.cfg.bar_layout.modules.iter_mut().for_each(|m| {
                m.display_mode = mode;
                m.visible = true;
            });
            scenes.push(f);
        }
        for (n, f) in scenes.iter().enumerate() {
            for w in [2560.0, 1280.0, 900.0, 500.0] {
                let c = f.build(w);
                assert!(c.hits.len() >= 5, "scene {n}: bar at {w}px should contain core slots");
                for (i, (a, act)) in c.hits.iter().enumerate() {
                    assert!(a.x >= 0.0 && a.right() <= w + 0.01 && a.y >= 0.0 && a.bottom() <= 32.0, "{n}@{w} {act:?} {a:?}");
                    for (b, other) in &c.hits[i + 1..] {
                        let overlap = a.intersect(b).filter(|r| r.w > 0.01 && r.h > 0.01);
                        assert!(overlap.is_none(), "{n}@{w}: {act:?} {a:?} overlaps {other:?} {b:?}");
                    }
                }
                assert_circle_free(&c, &format!("{n}@{w}"));
                let depth = c.cmds.iter().fold(0i32, |d, cmd| match cmd {
                    Cmd::PushTransform { .. } => d + 1,
                    Cmd::PopTransform => d - 1,
                    _ => d,
                });
                assert_eq!(depth, 0, "{n}@{w}: transforms are balanced");
            }
        }
    }

    #[test]
    fn default_layout_exposes_every_module_and_keeps_the_clock_when_narrow() {
        let c = Fix::new().build(2560.0);
        for a in [
            HitAction::Launcher,
            HitAction::Lens,
            HitAction::Settings,
            HitAction::MuteMaster,
            HitAction::Hub(HubTab::Metrics),
            HitAction::Hub(HubTab::AiUsage),
            HitAction::Hub(HubTab::Audio),
            HitAction::Hub(HubTab::Schedule),
            HitAction::Hub(HubTab::Network),
            HitAction::Hub(HubTab::Files),
            HitAction::Hub(HubTab::Productivity),
        ] {
            assert!(has(&c, a), "{a:?}");
        }
        assert!(!has(&c, HitAction::Notifications), "hidden by default");
        // Contextual modules stay hidden at rest: no game, OBS closed, no unseen capture, timer idle.
        for a in [HitAction::Hub(HubTab::Gaming), HitAction::Hub(HubTab::Obs), HitAction::Hub(HubTab::Captures)] {
            assert!(!has(&c, a), "{a:?} hidden at rest");
        }
        let t = texts(&c);
        for want in ["144 FPS · 6.9ms · 68%", "76% left", "PL", "0%"] {
            assert!(t.iter().any(|x| x == want), "missing {want}: {t:?}");
        }
        for gone in ["Gaming", "OBS", "Focus"] {
            assert!(!t.iter().any(|x| x == gone), "{gone} at rest: {t:?}");
        }
        // ...and appear with their context.
        let mut busy = Fix::new().gaming();
        busy.obs.running = true;
        busy.unseen = 1;
        busy.pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 60, total_secs: 120, running: true };
        let c = busy.build(2560.0);
        for a in [HitAction::Hub(HubTab::Gaming), HitAction::Hub(HubTab::Obs), HitAction::Hub(HubTab::Captures)] {
            assert!(has(&c, a), "{a:?} shown in context");
        }
        let count = |w| Fix::new().build(w).hits.len();
        assert!(count(500.0) < count(1280.0), "overflow drops modules");
        let time = format_clock(1_796_000_000, Config::default().show_seconds, false).0;
        for w in [1280.0, 900.0, 500.0, 260.0] {
            assert!(texts(&Fix::new().build(w)).iter().any(|x| *x == time), "clock is never dropped ({w})");
        }
    }

    #[test]
    fn zones_order_visibility_and_overrides_are_respected() {
        use BarDisplayMode::*;
        let mut hidden = module(BarModuleId::Lens, BarZone::Left, 5, IconAndText);
        hidden.visible = false;
        let mut files = module(BarModuleId::Files, BarZone::Right, 10, IconAndText);
        files.icon = Some("★".into());
        files.label = Some("Docs".into());
        let f = Fix::with(vec![
            module(BarModuleId::Clock, BarZone::Left, 20, TextOnly),
            module(BarModuleId::Settings, BarZone::Left, 10, IconOnly),
            module(BarModuleId::Cpu, BarZone::Center, 0, TextOnly),
            files,
            module(BarModuleId::Notifications, BarZone::Right, 20, TextOnly),
            module(BarModuleId::Custom("dock".into()), BarZone::Right, 30, IconOnly),
            hidden,
        ]);
        let c = f.build(1600.0);
        let xs = [
            HitAction::Settings,
            HitAction::Hub(HubTab::Productivity),
            HitAction::Hub(HubTab::Metrics),
            HitAction::Hub(HubTab::Files),
            HitAction::Notifications,
            HitAction::Dock,
        ]
        .map(|a| hit(&c, a));
        assert!(xs.windows(2).all(|p| p[0].right() < p[1].x), "{xs:?}");
        let tokens = DesignTokens::from_config(&f.cfg);
        assert_eq!(xs[0].x, tokens.bar_padding_h);
        assert!((xs[5].right() - (1600.0 - tokens.bar_padding_h)).abs() < 0.01);
        assert!((xs[2].x + xs[2].w * 0.5 - 800.0).abs() < 0.01, "center zone is centered");
        assert!(!has(&c, HitAction::Lens), "hidden");
        let t = texts(&c);
        for want in ["★", "Docs", "CPU 0%", "Alerts", "\u{E713}"] {
            assert!(t.iter().any(|x| x == want), "missing {want}: {t:?}");
        }
        for absent in ["\u{E8B7}", "Settings", "\u{E823}", "dock"] {
            assert!(!t.iter().any(|x| x == absent), "{absent}");
        }
    }

    #[test]
    fn unknown_custom_modules_are_hidden_not_drawn_clickless() {
        use BarDisplayMode::*;
        let f = Fix::with(vec![
            module(BarModuleId::Custom("weather".into()), BarZone::Left, 0, IconAndText),
            module(BarModuleId::Custom("Dock".into()), BarZone::Left, 1, IconAndText),
            module(BarModuleId::Clock, BarZone::Right, 0, IconAndText),
        ]);
        let c = f.build(1600.0);
        let t = texts(&c);
        assert!(!t.iter().any(|x| x == "weather"), "{t:?}");
        assert!(t.iter().any(|x| x == "Dock"));
        assert!(has(&c, HitAction::Dock));
        // Every drawn pill is clickable: hits = Dock + clock.
        assert_eq!(c.hits.len(), 2, "{:?}", c.hits);
    }

    #[test]
    fn audio_splits_mute_and_mixer_only_with_text() {
        use BarDisplayMode::*;
        for (mode, split) in [(IconAndText, true), (IconOnly, false), (TextOnly, false)] {
            let c = Fix::with(vec![module(BarModuleId::Audio, BarZone::Right, 0, mode)]).build(900.0);
            assert_eq!(has(&c, HitAction::MuteMaster), split, "{mode:?}");
            assert!(has(&c, HitAction::Hub(HubTab::Audio)), "{mode:?}");
        }
    }

    #[test]
    fn single_obs_pill_absorbs_recording_without_a_duplicate_strip() {
        let f = Fix::new().recording();
        let c = f.build(2560.0);
        assert!(!has(&c, HitAction::IslandPrimary), "the OBS pill already shows recording");
        assert!(!has(&c, HitAction::ObsRecord));
        let t = texts(&c);
        assert_eq!(t.iter().filter(|x| x.contains("04:12")).count(), 1, "one timecode: {t:?}");
        assert!(t.iter().any(|x| x == "Rec 04:12"), "{t:?}");
        assert!(!t.iter().any(|x| x.contains("REC")), "sentence case: {t:?}");
        // The glyph cell becomes the 8×8 square with r=2 in crit.
        let pal = pal();
        let dot = c.cmds.iter().find_map(|cmd| match cmd {
            Cmd::Fill { rect, radius, color } if rect.w == DOT && rect.h == DOT => Some((*radius, *color)),
            _ => None,
        });
        assert_eq!(dot, Some((DOT_R, ThemePalette::with_alpha(pal.crit, 0xFF))));
        assert!(!texts(&c).iter().any(|x| x == "\u{E714}"), "no glyph while recording");

        // Narrow bars keep the absorbing pill (at least its breathing square) instead of dropping it.
        for w in [900.0, 500.0, 360.0] {
            let c = Fix::new().recording().build(w);
            assert!(has(&c, HitAction::Hub(HubTab::Obs)), "{w}: recording never vanishes");
            assert!(!has(&c, HitAction::IslandPrimary), "{w}");
        }

        // Hidden OBS pill: the borderless strip is the fallback; its actions live in the island
        // popover, so the strip carries one hit and never grows.
        let c = Fix::new().recording().hide(BarModuleId::Obs).build(2560.0);
        assert!(has(&c, HitAction::IslandPrimary));
        for a in [HitAction::ObsRecord, HitAction::ObsSaveReplay, HitAction::Overlay] {
            assert!(!has(&c, a), "{a:?} moved to the island popover");
        }
        // The launcher mark glyph is a stroked outline; the strip itself must not be.
        let strokes: Vec<_> =
            c.cmds.iter().filter(|cmd| matches!(cmd, Cmd::Stroke { rect, .. } if rect.w.max(rect.h) > 24.0)).collect();
        assert!(strokes.is_empty(), "borderless strip: {strokes:?}");
        let strip = hit(&c, HitAction::IslandPrimary);
        assert!(hit(&c, HitAction::Hub(HubTab::Schedule)).right() < strip.x);
        assert!(c.hits.iter().any(|(r, a)| *a == HitAction::Hub(HubTab::Productivity) && r.x > strip.right()));
        for w in [2560.0, 1280.0, 900.0, 500.0] {
            let c = Fix::new().recording().hide(BarModuleId::Obs).build(w);
            assert!(hit(&c, HitAction::IslandPrimary).w >= 30.0, "{w}");
        }
    }

    #[test]
    fn rec_pulse_breathes_alpha_only_and_never_moves_layout() {
        let mut p = RecPulse::default();
        let mut seen = Vec::new();
        for _ in 0..8 {
            seen.push(p.alpha());
            p.advance();
        }
        assert_eq!(seen, [0xFF, 0xB0, 0x70, 0xB0, 0xFF, 0xB0, 0x70, 0xB0]);
        p.reset();
        assert_eq!(p.alpha(), 0xFF);
        let geometry = |alpha| {
            let mut f = Fix::new().recording();
            f.rec_alpha = alpha;
            let c = f.build(1600.0);
            let rects: Vec<Rect> = c.cmds.iter().filter_map(|cmd| match cmd {
                Cmd::Fill { rect, .. } | Cmd::Text { rect, .. } => Some(*rect),
                _ => None,
            }).collect();
            (rects, c.hits.iter().map(|h| h.0).collect::<Vec<_>>())
        };
        let solid = geometry(0xFF);
        for a in [0xB0, 0x70] {
            assert_eq!(geometry(a), solid, "alpha {a:#x} changes layout");
        }
        // The ticking timecode keeps the pill width: it reserves "Rec 00:00:00".
        let width = |tc: &str| {
            let mut f = Fix::new().recording();
            f.obs.record_timecode = tc.into();
            hit(&f.build(2560.0), HitAction::Hub(HubTab::Obs)).w
        };
        assert_eq!(width("00:00:01.000"), width("01:59:59.000"));
    }

    #[test]
    fn obs_pill_states_use_sentence_case() {
        let pal = pal();
        let label = |obs: ObsSnapshot| {
            let mut f = Fix::new();
            f.obs = obs;
            let c = f.build(2560.0);
            let r = hit(&c, HitAction::Hub(HubTab::Obs));
            let t: Vec<(String, u32)> = c
                .cmds
                .iter()
                .filter_map(|cmd| match cmd {
                    Cmd::Text { rect, text, color, .. } if rect.x >= r.x && rect.right() <= r.right() + 3.0 => {
                        Some((text.to_string(), *color))
                    }
                    _ => None,
                })
                .collect();
            (t, tooltips(&f.data()))
        };
        let tc = "00:04:12.000".to_string();
        let (t, _) = label(ObsSnapshot { running: true, streaming: true, record_timecode: tc.clone(), ..Default::default() });
        assert!(t.iter().any(|(x, _)| x == "Live 04:12"), "{t:?}");
        let (t, _) = label(ObsSnapshot { running: true, streaming: true, recording: true, record_timecode: tc, ..Default::default() });
        assert!(t.iter().any(|(x, _)| x == "Live · Rec 04:12"), "{t:?}");
        let (t, _) = label(ObsSnapshot { running: true, replay_active: true, ..Default::default() });
        assert!(t.iter().any(|(x, _)| x == "Replay"), "{t:?}");
        assert!(t.iter().any(|(x, c)| x == "\u{E714}" && *c == mix(pal.ok, pal.text, 0.6)), "ok glyph: {t:?}");
        let (t, tips) = label(ObsSnapshot { running: true, ws_error: Some("Auth failed".into()), ..Default::default() });
        assert!(t.iter().any(|(x, _)| x == "OBS"), "{t:?}");
        assert!(t.iter().any(|(x, c)| x == "\u{E714}" && *c == mix(pal.warn, pal.text, 0.6)), "warn glyph: {t:?}");
        assert!(tips.contains(&(HitAction::Hub(HubTab::Obs), "OBS: Auth failed".into())), "{tips:?}");
        // An OBS error is absorbed too: one OBS element.
        let mut f = Fix::new().live(IslandKind::Alert { label: "Auth failed".into(), critical: true }, "OBS: Auth failed", 200.0, 0.0);
        f.obs = ObsSnapshot { running: true, ws_error: Some("Auth failed".into()), ..Default::default() };
        assert!(!has(&f.build(2560.0), HitAction::IslandPrimary));
        assert_eq!(short_timecode("01:02:03.5"), "1:02:03");
        assert_eq!(short_timecode(""), "");
    }

    #[test]
    fn gaming_pill_shows_fps_lows_and_hitches_and_absorbs_the_island() {
        let pal = pal();
        let armed = IslandKind::GameArmed { game: "Genshin".into(), replay_armed: true, overlay_on: false };
        let f = Fix::new().gaming().live(armed.clone(), "Genshin · Replay", 200.0, 0.0);
        let c = f.build(2560.0);
        assert!(!has(&c, HitAction::IslandPrimary), "Gaming pill absorbs the game strip");
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "118 fps · 1% 96"), "{t:?}");
        assert_eq!(text_color(&c, "118 fps · 1% 96"), pal.text);
        // GPU drops FPS and frame time while the Gaming pill owns them.
        assert!(t.iter().any(|x| x == "68% · 5.0 GB" || x.starts_with("68% · ")), "{t:?}");
        assert!(!t.iter().any(|x| x.contains("FPS")), "no duplicate FPS: {t:?}");

        let mut uneven = Fix::new().gaming();
        uneven.pacing.one_percent_low_fps = 40.0;
        assert_eq!(text_color(&uneven.build(2560.0), "118 fps · 1% 40"), pal.warn);

        let mut hitch = Fix::new().gaming();
        hitch.hitch_ms = Some(512.0);
        let c = hitch.build(2560.0);
        assert_eq!(text_color(&c, "Hitch 512 ms"), pal.crit);
        hitch.hitch_ms = Some(140.0);
        assert_eq!(text_color(&hitch.build(2560.0), "Hitch 140 ms"), pal.warn);
        hitch.hitch_ms = Some(40.0);
        assert!(texts(&hitch.build(2560.0)).iter().any(|x| x == "118 fps · 1% 96"), "below the hitch threshold");

        // Hidden Gaming pill: the strip falls back.
        let c = Fix::new().gaming().hide(BarModuleId::Gaming).live(armed, "Genshin · Replay", 200.0, 0.0).build(2560.0);
        assert!(has(&c, HitAction::IslandPrimary));
        assert!(!texts(&Fix::new().build(2560.0)).iter().any(|x| x == "Gaming"), "Gaming hides without a game");
    }

    #[test]
    fn schedule_and_focus_absorb_their_island_kinds() {
        let shift = IslandKind::ImminentShift { title: "Sync".into(), mins_left: 7, in_progress: false };
        assert!(!has(&Fix::new().live(shift.clone(), "In 7m · Sync", 160.0, 0.0).build(2560.0), HitAction::IslandPrimary));
        let c = Fix::new().hide(BarModuleId::Schedule).live(shift, "In 7m · Sync", 160.0, 0.0).build(2560.0);
        assert!(has(&c, HitAction::IslandPrimary));

        let pomo = IslandKind::Pomodoro { label: "Focus".into(), remaining_secs: 60, progress: 0.5, is_break: false, paused: false };
        let mut f = Fix::new().live(pomo.clone(), "Focus 01:00", 260.0, 1.0);
        f.pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 60, total_secs: 120, running: true };
        let c = f.build(2560.0);
        assert!(!has(&c, HitAction::IslandPrimary));
        assert!(texts(&c).iter().any(|t| t == "Focus 01:00"), "{:?}", texts(&c));
        let c = Fix::new().hide(BarModuleId::Focus).live(pomo, "Focus 01:00", 260.0, 1.0).build(2560.0);
        assert!(has(&c, HitAction::IslandPrimary));
        assert!(!has(&c, HitAction::PauseResume) && !has(&c, HitAction::ResetTimer), "actions live in the popover");
        let acts = crate::island::actions(&pomo_kind(), false);
        assert!(acts.iter().any(|(l, _)| *l == "Pause"), "sentence case popover actions: {acts:?}");
    }

    #[test]
    fn shots_pill_shows_rounded_thumbnail_unseen_count_and_pulses() {
        let mut f = Fix::new();
        let c = f.build(2560.0);
        assert!(!c.cmds.iter().any(|c| matches!(c, Cmd::BitmapRounded { .. })), "no capture yet");
        f.latest = Some("C:\\Shots\\a.png".into());
        f.unseen = 3;
        let c = f.build(2560.0);
        let thumb = c.cmds.iter().find_map(|c| match c {
            Cmd::BitmapRounded { rect, radius, path } => Some((*rect, *radius, path.clone())),
            _ => None,
        });
        let (rect, radius, path) = thumb.expect("thumbnail");
        assert_eq!((rect.w, rect.h, radius, path.as_str()), (THUMB_W, THUMB_H, THUMB_R, "C:\\Shots\\a.png"));
        assert!(texts(&c).iter().any(|t| t == "3"), "unseen badge in icon-only mode: {:?}", texts(&c));
        assert!(!c.cmds.iter().any(|c| matches!(c, Cmd::PushTransform { .. })), "no transform at rest");

        let mut shots = Fix::with(vec![module(BarModuleId::Captures, BarZone::Right, 0, BarDisplayMode::IconAndText)]);
        assert!(!texts(&shots.build(900.0)).iter().any(|t| t == "Shots"), "hidden with nothing new");
        shots.unseen = 2;
        assert!(texts(&shots.build(900.0)).iter().any(|t| t == "2 new"));

        f.shots_scale = shots_pulse_scale(SHOTS_PULSE_SECS * 0.5);
        let c = f.build(2560.0);
        let scales: Vec<f32> = c.cmds.iter().filter_map(|c| match c {
            Cmd::PushTransform { scale, .. } => Some(*scale),
            _ => None,
        }).collect();
        assert_eq!(scales.len(), 1);
        assert!((scales[0] - SHOTS_PULSE_PEAK).abs() < 0.001);
        assert_eq!(shots_pulse_scale(0.0), 1.0);
        assert_eq!(shots_pulse_scale(SHOTS_PULSE_SECS), 1.0);
        assert_eq!(shots_pulse_scale(-1.0), 1.0);
        // Hit regions stay at rest geometry while pulsing.
        assert_eq!(hit(&c, HitAction::Hub(HubTab::Captures)), hit(&{ f.shots_scale = 1.0; f.build(2560.0) }, HitAction::Hub(HubTab::Captures)));
        let mut cmds = c.cmds.clone();
        clamp_radii(&mut cmds);
        assert_eq!(cmds, c.cmds, "clamp_radii leaves transforms alone");
    }

    #[test]
    fn tokens_drive_palette_padding_and_gap() {
        let two = || {
            Fix::with(vec![
                module(BarModuleId::Lens, BarZone::Left, 0, BarDisplayMode::IconOnly),
                module(BarModuleId::Files, BarZone::Left, 1, BarDisplayMode::IconOnly),
            ])
        };
        let mut f = two();
        f.cfg.appearance.bar_padding_h = 16.0;
        f.cfg.appearance.bar_gap = 12.0;
        f.cfg.appearance.surface_style = aether_types::SurfaceStyle::Oled;
        let c = f.build(900.0);
        let (a, b) = (hit(&c, HitAction::Lens), hit(&c, HitAction::Hub(HubTab::Files)));
        assert_eq!(a.x, 16.0);
        assert!((b.x - a.right() - 12.0).abs() < 0.01);
        assert!(matches!(c.cmds[0], Cmd::Fill { color: 0x000000FF, .. }));
    }

    #[test]
    fn ai_bar_counts_ready_accounts_by_remaining_percent() {
        let ai = AiUsageSnapshot {
            accounts: vec![account("A", 100.0), account("B", 60.0), account("C", 12.0), account("D", 96.0)],
            ..Default::default()
        };
        let (ready, total, lefts) = ai_ready_counts(&ai);
        assert_eq!((ready, total), (2, 4));
        assert_eq!(lefts, vec![0.0, 40.0, 88.0, 4.0], "values are % left");
        let mut err = ai.clone();
        err.accounts[2].error = Some("stale".into());
        assert_eq!(ai_ready_counts(&err).0, 1);
        assert_eq!(ai_best(&err, 0), Some((1, 40.0)), "best ready account wins over a fuller errored one");
    }

    #[test]
    fn ai_pill_shows_left_percent_tinted_and_micro_bars_measure_left() {
        let pal = pal();
        let f = Fix::with(vec![module(BarModuleId::AiUsage, BarZone::Right, 0, BarDisplayMode::IconAndText)]);
        let c = f.build(900.0);
        assert_eq!(text_color(&c, "76% left"), pal.ok);
        assert!(!texts(&c).iter().any(|t| t == "1/2" || t.contains("Gemini") || t.contains("Antigravity")));
        // Bars: track + fill per account, fill height = left share of 11 px.
        let fills: Vec<(Rect, u32)> = c.cmds.iter().filter_map(|c| match c {
            Cmd::Fill { rect, color, .. } if rect.w == 3.0 => Some((*rect, *color)),
            _ => None,
        }).collect();
        assert_eq!(fills.len(), 4);
        assert!((fills[1].0.h - 2.5).abs() < 0.01, "0% left keeps a stub");
        assert_eq!(fills[1].1, ThemePalette::with_alpha(pal.crit, 0x85));
        assert!((fills[3].0.h - 11.0 * 0.76).abs() < 0.01);
        assert_eq!(fills[3].1, pal.ok);

        let mut one = Fix::with(vec![module(BarModuleId::AiUsage, BarZone::Right, 0, BarDisplayMode::IconAndText)]);
        one.ai.accounts = vec![account("Codex", 85.0)];
        assert_eq!(text_color(&one.build(900.0), "15% left"), pal.warn);
        one.ai.accounts = vec![account("Codex", 95.0)];
        assert_eq!(text_color(&one.build(900.0), "5% left"), pal.crit);

        let mut five = account("Claude", 22.0);
        five.windows[0].id = "five_hour".into();
        five.windows.push(AiWindowLimit { id: "seven_day".into(), used_percent: 59.0, ..Default::default() });
        let ai = AiUsageSnapshot { accounts: vec![five, account("Codex", 100.0)], ..Default::default() };
        assert_eq!(ai_tooltip(&ai, 0).as_deref(), Some("AI 5h 78% · wk 41% left · 1/2 ready"));
        let mut tf = Fix::new();
        tf.ai = ai;
        let tips = tooltips(&tf.data());
        assert!(tips.iter().any(|(a, t)| *a == HitAction::Hub(HubTab::AiUsage) && t.starts_with("AI 5h 78%")), "{tips:?}");
        assert_eq!(ai_tooltip(&AiUsageSnapshot::default(), 0), None);
    }

    #[test]
    fn copy_is_sentence_case_everywhere() {
        let mut f = Fix::new().recording();
        f.snap.audio.muted = true;
        f.vpn.entries = vec![aether_types::VpnEntry::default()];
        let t = texts(&f.build(2560.0));
        assert!(t.iter().any(|x| x == "Muted"), "{t:?}");
        assert!(t.iter().any(|x| x == "VPN off"), "{t:?}");
        for caps in ["MUTE", "NO VPN", "REC", "LIVE", "ARMED", "FOCUS", "Ovl"] {
            assert!(!t.iter().any(|x| x.contains(caps)), "{caps}: {t:?}");
        }
    }

    #[test]
    fn known_games_map_to_short_labels() {
        assert_eq!(game_label("C:\\Games\\GenshinImpact.exe"), "Genshin");
        assert_eq!(game_label("StarRail.exe"), "Star Rail");
        assert_eq!(game_label("ИграКиберпанкТестОченьДлинная.exe").chars().count(), 14);
    }
}
