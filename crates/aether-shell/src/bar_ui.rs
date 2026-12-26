//! Data-driven topbar: modules come from `Config::bar_layout`, geometry from
//! `aether_ui::bar_layout::solve`, and live status expands as one more center module only
//! when no visible pill already shows it.
//!
//! v5: the Launcher pill carries the Snow crystal, the foreground app's name sits next to it,
//! contextual pills (Focus, Gaming, OBS, Captures, AI usage, Tray peek) hide while idle
//! ([`BarContext`]), and Wi-Fi · sound · battery read as one `StatusCluster` hit target that opens
//! the Control Center. The clock opens the Today popover.
//!
//! v5.1 centerpiece: the clock reads `Thu 3 Dec · 11:37` with a fixed-width reserve (the center
//! never jitters), the adaptive [`HitAction::QuickAction`] pill sits next to it, the live strip
//! takes the `Island` anchor's zone and order, and one gliding hover backdrop plus press tint
//! replace the per-pill glow. [`build_frame`] also reports per-pill command ranges so the bar's
//! `RetainedSurface` redraws only the pills that changed.

use std::sync::Arc;

use aether_types::{
    AiAccountUsage, AiUsageSnapshot, BarDisplayMode, BarLayoutConfig, BarModuleConfig, BarModuleId, BarZone,
    Config, ControlCenterSnapshot, DesignTokens, DevicesSnapshot, ForegroundApp, FramePacingStats, GameStatus, HubTab,
    LocalSendSnapshot, PomodoroPhase, PomodoroSnapshot, QuickActionKind, RadioState,
    SystemSnapshot, TaskbarMode, ThemePalette, VpnSnapshot,
};
use aether_ui::bar_layout::{self, BarContext, BarContextV51, ModuleMeasure, SolvedPill};
use aether_ui::Side;
use chrono::{Local, TimeZone};

use crate::island::{IslandKind, IslandState};
use crate::shelf::PillFiles;
use crate::scene::{fmt_bytes, icon, left_color, load_color, mix, Align, Canvas, Cmd, Font, Rect};

/// Id of the injected live-status module; not a name users can type by accident.
const ISLAND_ID: &str = "\u{1}island";
/// Narrowest status strip that is still readable.
const ISLAND_MIN_W: f32 = 80.0;
/// Horizontal padding inside a module (4-grid).
const PAD: f32 = 8.0;
/// Space between a module's glyph and its text.
const INNER_GAP: f32 = 6.0;
/// Hover intent: a pointer in the gap between two pills (or anywhere above / below one) still
/// targets the nearest pill within this many DIPs, so the backdrop never blinks off mid-glide.
pub const HIT_SLOP: f32 = 6.0;
/// The outermost pills reach the bar's side edges from this far away (Fitts: throw to the corner).
pub const EDGE_REACH: f32 = 32.0;
/// After a bar tooltip was visible, the next pill's tip shows without the delay for this long.
pub const TIP_WARM: std::time::Duration = std::time::Duration::from_millis(500);

/// Width and height of the accent mark under a pill whose surface is open.
const ACTIVE_MARK_W: f32 = 14.0;
const ACTIVE_MARK_H: f32 = 2.0;
/// Width of one AI account micro-bar including its gap.
const MICRO_BAR_W: f32 = 5.0;
const MAX_MICRO_BARS: usize = 8;
/// Latest-capture thumbnail of the Shots pill.
pub const THUMB_W: f32 = 28.0;
pub const THUMB_H: f32 = 18.0;
pub const THUMB_R: f32 = 4.0;
/// Frames at least this long count as a hitch.
pub const HITCH_MS: f32 = 100.0;
/// Peak scale of the Shots pill pulse on a new capture.
pub const SHOTS_PULSE_PEAK: f32 = 1.08;
/// QuickAction unseen badge: a rounded rect (never a dot), `r <= 0.4 * 16`.
const BADGE: f32 = 16.0;
const BADGE_R: f32 = 5.0;
/// Content entrance travel on bar show / fullscreen exit, in DIPs.
pub const ENTRANCE_DIP: f32 = 6.0;
/// Album art in the live capsule.
const ART: f32 = 18.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HitAction {
    Launcher,
    Spotlight,
    WindowPicker,
    QuickNote,
    ShowDesktop,
    Lens,
    Hub(HubTab),
    IslandPrimary,
    /// Files held in the centre pill.
    Files,
    PauseResume,
    ResetTimer,
    /// Sound (`91%`) pill: opens the dedicated Sound & Media flyout.
    Sound,
    /// Keyboard layout (`PL` / `US`) pill: opens the Keyboard Layout switcher flyout.
    KeyboardLayout,
    Settings,
    Notifications,
    Dock,
    /// Background apps (notification area): the tray UIA popover, peek as its fallback.
    TrayPeek,
    /// The adaptive center pill showing `kind`.
    QuickAction(QuickActionKind),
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

/// Which contextual pills carry information right now (v5.1: QuickAction dedupes Captures).
pub fn bar_context(d: &View<'_, '_>, live: &BarLive) -> BarContextV51 {
    let base = BarContext {
        focus_active: d.pomo.phase != PomodoroPhase::Idle || live.control.aether_quiet,
        game_active: d.game.active_game.as_deref().is_some_and(|g| !g.is_empty()),
        unseen_captures: d.shots.unseen,
        ai_accounts: d.ai.accounts.len() as u32,
        tray_peek: (d.cfg.desktop.tray_uia || d.cfg.desktop.taskbar_mode == TaskbarMode::Replace)
            && TRAY_PEEK_ACTION.is_some(),
    };
    BarContextV51 {
        base,
        quick_owns_captures: d.fx.quick == Some(QuickActionKind::Captures),
    }
}

impl HitAction {
    /// Whether this action belongs to the center active-status strip.
    pub fn is_island(self) -> bool {
        matches!(self, Self::IslandPrimary | Self::PauseResume | Self::ResetTimer)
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

/// The slot's gliding hover backdrop, drawn once under the pills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Backdrop {
    pub rect: Rect,
    pub alpha: f32,
    /// Its size is animating (rounded-rect geometry until it settles).
    pub live: bool,
}

pub struct BarData<'a> {
    pub cfg: &'a Config,
    pub snap: &'a SystemSnapshot,
    pub ai: &'a AiUsageSnapshot,
    pub vpn: &'a VpnSnapshot,
    pub devices: &'a DevicesSnapshot,
    pub localsend: &'a LocalSendSnapshot,
    pub game: &'a GameStatus,
    pub pacing: &'a FramePacingStats,
    pub pomo: &'a PomodoroSnapshot,
    pub island: &'a IslandState,
    /// Files held in the centre pill.
    pub files: &'a PillFiles,
    /// Longest recent hitch in ms while it is still worth showing (5 s after it happened).
    pub hitch_ms: Option<f32>,
    pub shots: ShotsPill<'a>,
    pub win_key_active: bool,
    pub now: i64,
    pub hover: Option<HitAction>,
    /// Active state per pill (its hub or popover is open): `0..=1`.
    pub glow: &'a dyn Fn(HitAction) -> f32,
    pub measure: &'a dyn Fn(&str, Font) -> f32,
}

fn no_press(_: HitAction) -> f32 {
    0.0
}

/// Per-slot v5.1 state of a frame: press feedback, the gliding hover backdrop, the Quick Action,
/// the entrance and whether this slot draws the island. [`Default`] is a settled single bar.
#[derive(Clone, Copy)]
pub struct BarFx<'a> {
    /// Press tint per pill: `0..=1`.
    pub press: &'a dyn Fn(HitAction) -> f32,
    pub backdrop: Option<Backdrop>,
    /// The Quick Action the center pill offers (`None`: switched off).
    pub quick: Option<QuickActionKind>,
    /// Content entrance progress `0..=1` (slide + alpha); `1.0` at rest.
    pub entrance: f32,
    /// This slot draws the live island strip (the active monitor's slot).
    pub live_island: bool,
    /// The side Dock this bar is one sheet with, and its width: Snow sits right over its icons.
    pub dock: Option<(Side, f32)>,
}

impl Default for BarFx<'_> {
    fn default() -> Self {
        Self { press: &no_press, backdrop: None, quick: None, entrance: 1.0, live_island: true, dock: None }
    }
}

/// [`BarData`] plus [`BarFx`]: what every builder reads (derefs to the data).
pub struct View<'d, 'a> {
    pub d: &'d BarData<'a>,
    pub fx: &'d BarFx<'a>,
}

impl<'a> std::ops::Deref for View<'_, 'a> {
    type Target = BarData<'a>;

    fn deref(&self) -> &BarData<'a> {
        self.d
    }
}

impl View<'_, '_> {
    /// Hover backdrop alpha over `a` (`0` elsewhere).
    fn hover_alpha(&self, a: HitAction) -> f32 {
        if self.d.hover == Some(a) {
            self.fx.backdrop.map_or(1.0, |b| b.alpha)
        } else {
            0.0
        }
    }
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

/// Remaining % of one account right now; `None` when the account has no live (non-expired)
/// quota windows, so windowless or expired accounts never fabricate "100% left".
fn account_left(a: &AiAccountUsage, now: i64) -> Option<f32> {
    a.min_left(now).map(|v| v.clamp(0.0, 100.0))
}

/// Ready accounts (no error, live window with more than 5% left), total accounts, and the
/// remaining % of each account (`None` when no live quota window is reported).
pub fn ai_ready_counts(ai: &AiUsageSnapshot) -> (usize, usize, Vec<Option<f32>>) {
    ai_ready_counts_at(ai, chrono::Utc::now().timestamp())
}

/// [`ai_ready_counts`] at `now` (Unix seconds); expired windows do not fabricate 100% capacity.
pub fn ai_ready_counts_at(ai: &AiUsageSnapshot, now: i64) -> (usize, usize, Vec<Option<f32>>) {
    let lefts: Vec<Option<f32>> = ai.accounts.iter().map(|a| account_left(a, now)).collect();
    let ready = ai
        .accounts
        .iter()
        .zip(&lefts)
        .filter(|(a, l)| a.error.is_none() && l.is_some_and(|v| v > 5.0))
        .count();
    (ready, ai.accounts.len(), lefts)
}

/// Index and remaining % of the account that can do the most right now: the best ready
/// account, else the best account with live windows.
fn ai_best(ai: &AiUsageSnapshot, now: i64) -> Option<(usize, f32)> {
    let best = |ready_only: bool| {
        ai.accounts
            .iter()
            .enumerate()
            .filter_map(|(i, a)| Some((i, a, account_left(a, now)?)))
            .filter(|(_, a, l)| !ready_only || (a.error.is_none() && *l > 5.0))
            .max_by(|x, y| x.2.total_cmp(&y.2))
            .map(|(i, _, l)| (i, l))
    };
    best(true).or_else(|| best(false))
}

/// `"AI 5h 78% · wk 41% left"` for the best account, plus the ready count with several accounts.
fn ai_tooltip(ai: &AiUsageSnapshot, now: i64) -> Option<String> {
    if let Some((i, left)) = ai_best(ai, now) {
        let a = &ai.accounts[i];
        let spans: Vec<String> = [("5h", a.five_hour()), ("wk", a.weekly())]
            .into_iter()
            .filter_map(|(tag, w)| {
                let w = w.filter(|w| !w.is_expired(now))?;
                Some(format!("{tag} {:.0}%", w.left_percent()))
            })
            .collect();
        let mut tip = if spans.is_empty() {
            format!("AI {left:.0}% left")
        } else {
            format!("AI {} left", spans.join(" · "))
        };
        if ai.accounts.len() > 1 {
            let (ready, total, _) = ai_ready_counts_at(ai, now);
            tip.push_str(&format!(" · {ready}/{total} ready"));
        }
        return Some(tip);
    }
    if ai.accounts.is_empty() {
        return None;
    }
    let all_err = ai.accounts.iter().all(|a| a.error.is_some());
    Some(if all_err { "AI · Check failed".into() } else { "AI · Needs refresh".into() })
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
    /// Latest capture drawn instead of the glyph.
    thumb: Option<String>,
    /// Count drawn after the glyph even when the pill shows its icon only.
    badge: Option<String>,
    /// Widest text the label can take, so a ticking value never resizes the pill.
    reserve: Option<&'static str>,
    tip: Option<String>,
    /// Snow crystal drawn instead of the glyph (Launcher).
    mark: bool,
    /// Glyph row drawn instead of glyph + label (StatusCluster): one hit target.
    glyphs: Vec<(&'static str, u32)>,
    /// The badge is a filled rounded rect (QuickAction) instead of accent text.
    boxed_badge: bool,
    /// Label centred in its (reserved-width) pill.
    centered: bool,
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
            thumb: None,
            badge: None,
            reserve: None,
            tip: None,
            mark: false,
            glyphs: Vec::new(),
            boxed_badge: false,
            centered: false,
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
fn status_glyphs(d: &View<'_, '_>, live: &BarLive, pal: &ThemePalette) -> Vec<(&'static str, u32)> {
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

fn cluster_w(d: &View<'_, '_>, tokens: &DesignTokens, glyphs: &[(&'static str, u32)]) -> f32 {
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
fn content(d: &View<'_, '_>, live: &BarLive, pal: &ThemePalette, id: &BarModuleId, with_date: bool) -> Option<Content> {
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
        BarModuleId::Spotlight => named("\u{E721}", "Spotlight", HitAction::Spotlight),
        BarModuleId::WindowPicker => named("\u{E7C4}", "Windows", HitAction::WindowPicker),
        BarModuleId::QuickNote => named("\u{E70B}", "Quick note", HitAction::QuickNote),
        BarModuleId::ShowDesktop => named("\u{E7F4}", "Desktop", HitAction::ShowDesktop),
        BarModuleId::Lens => named("\u{E721}", "Lens", HitAction::Lens),
        BarModuleId::Files => named("\u{E8B7}", "Files", HitAction::Hub(HubTab::Files)),
        BarModuleId::Captures => shots_content(d, pal),
        BarModuleId::Settings => named("\u{E713}", "Settings", HitAction::Settings),
        BarModuleId::Notifications => named("\u{EA8F}", "Alerts", HitAction::Notifications),
        BarModuleId::Focus => focus_content(d, pal),
        BarModuleId::Gaming => gaming_content(d, pal),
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
            let text_only = if muted { "Muted".into() } else { format!("Vol {pct}%") };
            Content {
                glyph_tint: tint,
                tip: Some("Sound & Media · Right-click to mute".into()),
                ..Content::plain(glyph, label, text_only, Font::Ui, tint, tint, Some(HitAction::Sound))
            }
        }
        BarModuleId::Keyboard => {
            let lay = snap.keyboard_layout.clone();
            let text_only = if lay.is_empty() { "KB".into() } else { format!("KB {lay}") };
            Content {
                tip: Some("Keyboard layout · Right-click to cycle".into()),
                ..Content::plain("\u{E765}", lay, text_only, Font::Ui, pal.text, pal.muted, Some(HitAction::KeyboardLayout))
            }
        }
        BarModuleId::AiUsage => {
            let best = ai_best(d.ai, d.now);
            let (label, tint) = match best {
                None if !d.ai.accounts.is_empty() => ("AI —".into(), pal.muted),
                None => (String::new(), pal.muted),
                Some((_, left)) => (format!("AI {left:.0}%"), left_color(pal, left)),
            };
            let text_only = if label.is_empty() { "AI".into() } else { label.clone() };
            Content {
                tip: ai_tooltip(d.ai, d.now),
                ..Content::plain(
                    "\u{E99A}",
                    label,
                    text_only,
                    Font::Mono,
                    tint,
                    mix(pal.muted, tint, 0.5),
                    Some(HitAction::Hub(HubTab::AiUsage)),
                )
            }
        }
        BarModuleId::Clock => {
            let (time, date) = format_clock(d.now, d.cfg.show_seconds, with_date, d.cfg.twelve_hour_clock);
            let label = if date.is_empty() { time } else { format!("{date} · {time}") };
            let base = named("\u{E823}", &label, CLOCK_ACTION);
            Content { font: Font::UiBold, reserve: Some(clock_reserve(d.cfg.show_seconds, with_date, d.cfg.twelve_hour_clock)), centered: true, ..base }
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
        BarModuleId::QuickAction => quick_content(d, pal)?,
        // The live strip is injected by live_layout; unknown ids from newer builds stay hidden.
        BarModuleId::Island | BarModuleId::Unknown(_) => return None,
        BarModuleId::Custom(name) if !known_custom(name) || name == ISLAND_ID => return None,
        BarModuleId::Custom(name) => named("\u{E734}", name, HitAction::Dock),
    })
}

/// `118 fps · 1% 96` while a game runs, `Hitch 512 ms` for 5 s after a hitch, else `Gaming`.
fn gaming_content(d: &View<'_, '_>, pal: &ThemePalette) -> Content {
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
fn focus_content(d: &View<'_, '_>, pal: &ThemePalette) -> Content {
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
fn shots_content(d: &View<'_, '_>, pal: &ThemePalette) -> Content {
    let n = d.shots.unseen;
    let (label, text_only) = if n > 0 { (format!("{n} new"), format!("Shots · {n} new")) } else { ("Shots".into(), "Shots".into()) };
    let base = Content::plain("\u{EB9F}", label, text_only, Font::Small, pal.text, pal.muted, Some(HitAction::Hub(HubTab::Captures)));
    Content {
        thumb: d.shots.latest.filter(|p| !p.is_empty()).map(str::to_owned),
        badge: (n > 0).then(|| n.to_string()),
        ..base
    }
}

/// Glyph of a Quick Action.
pub const fn quick_glyph(kind: QuickActionKind) -> &'static str {
    match kind {
        QuickActionKind::Captures => "\u{E722}",
        QuickActionKind::Lens => "\u{E721}",
        QuickActionKind::Clipboard => "\u{E77F}",
        QuickActionKind::Files => "\u{E8B7}",
        QuickActionKind::Media => "\u{E8D6}",
        QuickActionKind::Notes => "\u{E70B}",
    }
}

/// Sentence-case name of a Quick Action (pill text, tooltip, menu).
pub const fn quick_label(kind: QuickActionKind) -> &'static str {
    match kind {
        QuickActionKind::Captures => "Screenshots",
        QuickActionKind::Lens => "Screen Lens",
        QuickActionKind::Clipboard => "Clipboard",
        QuickActionKind::Files => "Files",
        QuickActionKind::Media => "Media",
        QuickActionKind::Notes => "Notes",
    }
}

/// The center Quick Action pill; Captures carries the unseen badge and latest thumbnail.
fn quick_content(d: &View<'_, '_>, pal: &ThemePalette) -> Option<Content> {
    let kind = d.fx.quick?;
    let name = quick_label(kind);
    let base = Content::plain(quick_glyph(kind), name.into(), name.into(), Font::Small, pal.text, pal.text, Some(HitAction::QuickAction(kind)));
    let n = if kind == QuickActionKind::Captures { d.shots.unseen } else { 0 };
    if n == 0 {
        return Some(Content { tip: Some(name.into()), ..base });
    }
    Some(Content {
        thumb: d.shots.latest.filter(|p| !p.is_empty()).map(str::to_owned),
        badge: Some(if n > 9 { "9+".into() } else { n.to_string() }),
        boxed_badge: true,
        tip: Some(format!("{name} · {n} new")),
        ..base
    })
}

/// Hover text per pill, for the bar tooltip.
#[cfg(test)]
pub fn tooltips(d: &BarData<'_>) -> Vec<(HitAction, String)> {
    let fx = BarFx::default();
    let d = &View { d, fx: &fx };
    let pal = d.cfg.theme_palette();
    [BarModuleId::AiUsage, BarModuleId::QuickAction]
        .iter()
        .filter_map(|id| content(d, &BarLive::default(), &pal, id, false))
        .filter_map(|ct| Some((ct.action?, ct.tip?)))
        .collect()
}

/// Hover text of one pill (built only when the hovered pill changes).
pub fn tooltip_for(d: &BarData<'_>, fx: &BarFx<'_>, action: HitAction) -> Option<String> {
    let d = &View { d, fx };
    let id = match action {
        HitAction::Spotlight => return Some(format!("Spotlight · {}", d.cfg.launcher_hotkey)),
        HitAction::WindowPicker => return Some("Switch windows".into()),
        HitAction::QuickNote => return Some("New quick note".into()),
        HitAction::Files => return Some(format!("{} · Drag out to use", crate::shelf::count_text(d.files.count))),
        HitAction::ShowDesktop => return Some("Show or restore the desktop".into()),
        CLOCK_ACTION => return Some("Calendar, focus and notes · Right-click for notifications".into()),
        HitAction::Hub(HubTab::AiUsage) => BarModuleId::AiUsage,
        HitAction::QuickAction(_) => BarModuleId::QuickAction,
        HitAction::Sound => BarModuleId::Audio,
        HitAction::KeyboardLayout => BarModuleId::Keyboard,
        _ => return None,
    };
    let pal = d.cfg.theme_palette();
    content(d, &BarLive::default(), &pal, &id, false).and_then(|ct| ct.tip)
}

/// Elements of a frame for assistive tools: every pill says what it is, then what it shows.
pub fn elements(d: &BarData<'_>, fx: &BarFx<'_>, frame: &BarFrame, scale: f32) -> aether_ui::uia::Tree {
    use aether_ui::uia::Info;
    let modules = &d.cfg.bar_layout.modules;
    let module_at = |r: &Rect| {
        let mid = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let key = frame.segments.iter().find(|s| s.bounds.contains(mid))?.key;
        let m = modules.iter().find(|m| aether_ui::dirty::signature(&m.id) == key)?;
        Some(crate::settings_ui::bar_composer::module_info(&m.id).0)
    };
    let hits: Vec<_> = frame.canvas.hits.iter().map(|(r, a)| (*r, (*a, module_at(r)))).collect();
    crate::scene::uia_tree("Snow bar", &frame.canvas.cmds, &hits, ((0, 0), scale), |(a, module)| {
        let full = |s: &str| Info { name: Some(s.into()), ..Info::default() };
        let label = |s: &str| Info { label: Some(s.into()), ..Info::default() };
        Some(match *a {
            HitAction::Launcher => full("Apps"),
            HitAction::Notifications => full("Notifications"),
            HitAction::Settings => full("Settings"),
            HitAction::TrayPeek => full("Background apps"),
            HitAction::Lens => full("Screen Lens"),
            HitAction::PauseResume => full("Pause or resume the timer"),
            HitAction::ResetTimer => full("Reset the timer"),
            HitAction::IslandPrimary => label("Activity"),
            CLOCK_ACTION => label("Calendar"),
            STATUS_ACTION => label("Control Center"),
            HitAction::Sound => label("Sound"),
            HitAction::KeyboardLayout => label("Keyboard layout"),
            a => match (tooltip_for(d, fx, a), module) {
                (Some(tip), _) => full(&tip),
                (None, Some(m)) => label(m),
                (None, None) => Info::default(),
            },
        })
    })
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
fn cell_w(d: &View<'_, '_>, tokens: &DesignTokens, custom: Option<&str>, ct: &Content) -> f32 {
    match (custom, &ct.thumb) {
        (Some(g), _) => ((d.measure)(g, glyph_font(g)).ceil()).max(glyph_w(tokens)),
        (None, Some(_)) => THUMB_W,
        (None, None) => glyph_w(tokens),
    }
}

/// Width of the badge drawn after the icon cell, including its gap.
fn badge_w(d: &View<'_, '_>, ct: &Content) -> f32 {
    match ct.badge.as_deref() {
        None => 0.0,
        Some(b) if ct.boxed_badge => INNER_GAP + ((d.measure)(b, Font::Tiny).ceil() + 6.0).max(BADGE),
        Some(b) => INNER_GAP + (d.measure)(b, Font::Small).ceil() + 2.0,
    }
}

/// Micro-bars drawn between the AI glyph and its count.
fn extra_w(d: &View<'_, '_>, id: &BarModuleId) -> f32 {
    match id {
        BarModuleId::AiUsage if !d.ai.accounts.is_empty() => {
            d.ai.accounts.len().min(MAX_MICRO_BARS) as f32 * MICRO_BAR_W + 3.0
        }
        _ => 0.0,
    }
}

fn measure_module(d: &View<'_, '_>, tokens: &DesignTokens, m: &BarModuleConfig, ct: &Content) -> ModuleMeasure {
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
        // Only the template for the shown mode counts: text-only labels carry a name prefix
        // (unless the label is its own text, like the clock).
        if m.display_mode != BarDisplayMode::TextOnly || ct.text_only == ct.label {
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
        IslandKind::GameArmed { .. } => Some(BarModuleId::Gaming),
        IslandKind::Pomodoro { .. } => Some(BarModuleId::Focus),
        _ => None,
    }
}

/// Widths of the centre pill's two parts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Strip {
    /// Held files (every bar).
    files: f32,
    /// What is going on (the active display's bar).
    live: f32,
}

/// Configured layout plus, while files are held or something is live that no visible pill shows,
/// the centre pill at the `Island` anchor's zone and order (the center median only without an
/// anchor).
fn live_layout(d: &View<'_, '_>, live: &BarLive, w: f32) -> (BarLayoutConfig, Option<Strip>) {
    let mut layout = bar_context(d, live).apply(&d.cfg.bar_layout);
    let kind = &d.island.activity.kind;
    let mut strip = Strip { files: if d.island.files_w >= FILES_MIN_W { d.island.files_w } else { 0.0 }, live: 0.0 };
    // The pill absorbs the strip; it stays only as a fallback when that pill is hidden.
    let owner = absorbing_module(kind).filter(|o| layout.modules.iter().any(|m| m.visible && m.id == *o));
    if d.fx.live_island && !matches!(kind, IslandKind::Idle) && d.island.width >= 30.0 {
        if let Some(owner) = owner {
            // It carries live status now, so it survives overflow like the strip would.
            for m in layout.modules.iter_mut().filter(|m| m.id == owner) {
                m.priority = m.priority.min(1);
            }
        } else if strip.files == 0.0 || w >= FILES_ALONE_W {
            strip.live = d.island.width.min((w * 0.42).max(ISLAND_MIN_W)).min(420.0);
        }
    }
    if strip == Strip::default() {
        return (layout, None);
    }
    let (zone, order) = island_slot(&layout);
    layout.modules.push(BarModuleConfig {
        id: BarModuleId::Custom(ISLAND_ID.into()),
        zone,
        order,
        display_mode: BarDisplayMode::TextOnly,
        priority: 1,
        ..Default::default()
    });
    (layout, Some(strip))
}

/// Where the live strip goes: right after a visible `Island` anchor (ties sort by list position,
/// and the strip is appended), else after the median visible center module.
fn island_slot(layout: &BarLayoutConfig) -> (BarZone, u16) {
    if let Some(a) = layout.modules.iter().find(|m| m.visible && m.id == BarModuleId::Island) {
        return (a.zone, a.order);
    }
    let visible = layout.modules.iter().filter(|m| m.visible && m.zone == BarZone::Center);
    let mut orders: Vec<u16> = visible.map(|m| m.order).collect();
    orders.sort_unstable();
    let order = match orders.len() {
        0 => 0,
        n => orders[(n / 2).saturating_sub(1)],
    };
    (BarZone::Center, order)
}

/// Snow in the corner of the frame, as wide as the icons of the Dock below it.
fn corner_snow(side: Side, thick: f32, w: f32, h: f32) -> SolvedPill {
    let edge = 3.0;
    let right = side == Side::Right;
    SolvedPill {
        id: BarModuleId::Launcher,
        zone: if right { BarZone::Right } else { BarZone::Left },
        mode: BarDisplayMode::IconOnly,
        x: if right { w - thick + edge } else { edge },
        y: 0.0,
        w: thick - 2.0 * edge,
        h,
        text: String::new(),
        icon: None,
    }
}

fn is_island(id: &BarModuleId) -> bool {
    matches!(id, BarModuleId::Custom(name) if name == ISLAND_ID)
}

/// One pill's share of a frame: its dirty key, bounds (DIPs) and command range.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub key: u64,
    pub bounds: Rect,
    pub range: std::ops::Range<usize>,
}

/// A built bar frame: the display list plus what a retained, dirty-rect surface needs.
pub struct BarFrame {
    pub canvas: C,
    /// Static background (continuous fill) command range.
    pub background: std::ops::Range<usize>,
    /// The hover backdrop command range and bounds.
    pub backdrop: Option<(Rect, std::ops::Range<usize>)>,
    pub segments: Vec<Segment>,
    /// Sorted indices of size-animating `Fill`s (drawn with live rounded-rect geometry).
    pub live: Vec<usize>,
    /// Clock pill bounds, for minute ticks that touch only the clock.
    pub clock: Option<Rect>,
}

/// Builds the flat topbar display list and hit regions for `w × h` DIPs.
#[cfg(test)]
pub fn build(d: &BarData<'_>, w: f32, h: f32, mouse: Option<(f32, f32)>) -> C {
    build_live(d, &BarLive::current(), w, h, mouse)
}

/// [`build`] with explicit v5 live state.
#[cfg(test)]
pub fn build_live(d: &BarData<'_>, live: &BarLive, w: f32, h: f32, mouse: Option<(f32, f32)>) -> C {
    build_frame(d, &BarFx::default(), live, &DesignTokens::from_config(d.cfg), w, h, mouse).canvas
}

/// [`build_live`] with borrowed tokens, reporting per-pill segments.
#[allow(clippy::too_many_arguments)]
pub fn build_frame(
    d: &BarData<'_>,
    fx: &BarFx<'_>,
    live: &BarLive,
    tokens: &DesignTokens,
    w: f32,
    h: f32,
    mouse: Option<(f32, f32)>,
) -> BarFrame {
    let d = &View { d, fx };
    let mut c = Canvas::new(d.cfg.theme, mouse);
    c.pal = tokens.palette;
    let pal = c.pal;

    // One sheet for the whole bar, continuous with the side Dock: glass samples the wallpaper by
    // screen position, so the two windows meet without a seam.
    let sheet = Rect::new(0.0, 0.0, w, h);
    if aether_ui::frost::wanted(tokens) {
        c.push(Cmd::Frost { rect: sheet, radius: 0.0, fallback: pal.bar_bg | 0xFF });
    } else {
        c.fill(sheet, 0.0, pal.bar_bg | 0xFF);
    }
    let background = 0..c.cmds.len();
    let mut live_cmds = Vec::new();

    let item_h = (h - 8.0).clamp(20.0, 28.0);
    let py = ((h - item_h) * 0.5).round();
    let with_date = match d.cfg.clock_date {
        aether_types::ClockDate::Auto => w >= 1000.0,
        aether_types::ClockDate::Always => true,
        aether_types::ClockDate::Never => false,
    };

    let strip;
    let solved = {
        let (mut layout, parts) = live_layout(d, live, w);
        strip = parts.unwrap_or_default();
        let snow = d.fx.dock.filter(|_| layout.modules.iter().any(|m| m.visible && m.id == BarModuleId::Launcher));
        if snow.is_some() {
            layout.modules.retain(|m| m.id != BarModuleId::Launcher);
        }
        // Modules without a measurement (unknown custom ones) are skipped by the solver.
        let measures: Vec<ModuleMeasure> = layout
            .modules
            .iter()
            .filter(|m| m.visible)
            .filter_map(|m| match content(d, live, &pal, &m.id, with_date) {
                Some(ct) => Some(measure_module(d, tokens, m, &ct)),
                None if is_island(&m.id) => parts.map(|p| ModuleMeasure {
                    config: m.clone(),
                    full_width: p.files + p.live,
                    icon_width: 0.0,
                    label: d.island.activity.compact_label.clone(),
                }),
                None => None,
            })
            .collect();
        let mut pad = (tokens.bar_padding_h, tokens.bar_padding_h);
        match snow {
            Some((Side::Right, thick)) => pad.1 = thick + tokens.bar_gap,
            Some((_, thick)) => pad.0 = thick + tokens.bar_gap,
            None => {}
        }
        let mut solved = bar_layout::solve_between(&layout, &measures, w, h, pad, tokens.bar_gap);
        solved.pills.extend(snow.map(|(side, thick)| corner_snow(side, thick, w, h)));
        solved
    };
    let mut segments = Vec::with_capacity(solved.pills.len() + 3);
    // One gliding hover backdrop under every pill (replaces per-pill glows).
    let backdrop = d.fx.backdrop.filter(|b| b.alpha > 0.004 && b.rect.w > 0.5).map(|b| {
        let start = c.cmds.len();
        let r = Rect::new(b.rect.x, py, b.rect.w, item_h);
        let a = (b.alpha.min(1.0) * 200.0 * d.fx.entrance.clamp(0.0, 1.0)) as u8;
        c.fill(r, tokens.pill_radius, ThemePalette::with_alpha(pal.pill_hover, a));
        if b.live {
            live_cmds.push(start);
        }
        (r, start..c.cmds.len())
    });

    let entrance = d.fx.entrance.clamp(0.0, 1.0);
    let slide = (1.0 - entrance) * ENTRANCE_DIP * if d.cfg.edge == aether_types::BarEdge::Bottom { 1.0 } else { -1.0 };
    let mut clock = None;
    c.with_transform(Rect::new(0.0, 0.0, w, h), 1.0, (0.0, slide), |c| {
        for pill in &solved.pills {
            let r = Rect::new(pill.x, py, pill.w, item_h);
            let start = c.cmds.len();
            match content(d, live, &pal, &pill.id, with_date) {
                Some(ct) => {
                    let scale = if pill.id == BarModuleId::Captures { d.shots.scale } else { 1.0 };
                    c.with_transform(r, scale, (0.0, 0.0), |c| draw_module(c, d, tokens, pill, &ct, r));
                }
                None if is_island(&pill.id) => {
                    let files = Rect::new(r.x, r.y, strip.files.min(r.w), r.h);
                    if strip.files > 0.0 {
                        if d.island.live {
                            live_cmds.push(c.cmds.len());
                        }
                        c.fill(r, 8.0, pal.pill_bg);
                        draw_files(c, d, files);
                    }
                    if strip.live > 0.0 {
                        let rest = Rect::new(files.right(), r.y, r.w - files.w, r.h);
                        live_cmds.extend(build_active_strip(c, d, rest, &pal));
                    }
                }
                None => {}
            }
            if entrance < 1.0 {
                fade_cmds(&mut c.cmds[start..], entrance);
            }
            let bounds = Rect::new(pill.x - 4.0, 0.0, pill.w + 8.0, h);
            if pill.id == BarModuleId::Clock {
                clock = Some(bounds);
            }
            let key = aether_ui::dirty::signature(&pill.id);
            segments.push(Segment { key, bounds, range: start..c.cmds.len() });
        }
    });
    clamp_radii(&mut c.cmds);
    live_cmds.sort_unstable();
    BarFrame { canvas: c, background, backdrop, segments, live: live_cmds, clock }
}

/// Multiplies the alpha of every colour in `cmds` by `a` (entrance fade; never `PushLayer`).
fn fade_cmds(cmds: &mut [Cmd], a: f32) {
    let k = a.clamp(0.0, 1.0);
    let fade = |c: &mut u32| *c = ThemePalette::with_alpha(*c, ((*c & 0xFF) as f32 * k).round() as u8);
    for cmd in cmds {
        match cmd {
            Cmd::Fill { color, .. } | Cmd::Stroke { color, .. } | Cmd::Text { color, .. } | Cmd::Line { color, .. } => fade(color),
            _ => {}
        }
    }
}

/// Order-sensitive signature of a command range (dirty-rect tracking).
pub fn cmds_signature(cmds: &[Cmd]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let r = |h: &mut std::hash::DefaultHasher, r: &Rect| {
        for v in [r.x, r.y, r.w, r.h] {
            v.to_bits().hash(h);
        }
    };
    for cmd in cmds {
        std::mem::discriminant(cmd).hash(&mut h);
        match cmd {
            Cmd::Fill { rect, radius, color } => {
                r(&mut h, rect);
                radius.to_bits().hash(&mut h);
                color.hash(&mut h);
            }
            Cmd::Stroke { rect, radius, color, width } => {
                r(&mut h, rect);
                (radius.to_bits(), *color, width.to_bits()).hash(&mut h);
            }
            Cmd::Text { rect, text, font, color, align } => {
                r(&mut h, rect);
                text.hash(&mut h);
                (*font as u8, *color, *align as u8).hash(&mut h);
            }
            Cmd::Line { a, b, color, width } => {
                (a.0.to_bits(), a.1.to_bits(), b.0.to_bits(), b.1.to_bits(), *color, width.to_bits()).hash(&mut h);
            }
            Cmd::Spark { points, color, fill, base_y } => {
                points.iter().for_each(|p| (p.0.to_bits(), p.1.to_bits()).hash(&mut h));
                (*color, *fill, base_y.to_bits()).hash(&mut h);
            }
            Cmd::VuMeter { rect, level, radius } => {
                r(&mut h, rect);
                (level.to_bits(), radius.to_bits()).hash(&mut h);
            }
            Cmd::Bitmap { rect, path } => {
                r(&mut h, rect);
                path.hash(&mut h);
            }
            Cmd::BitmapRounded { rect, radius, path } => {
                r(&mut h, rect);
                radius.to_bits().hash(&mut h);
                path.hash(&mut h);
            }
            Cmd::Image { rect, radius, key, .. } => {
                r(&mut h, rect);
                (radius.to_bits(), *key).hash(&mut h);
            }
            Cmd::Frost { rect, radius, fallback } => {
                r(&mut h, rect);
                (radius.to_bits(), *fallback, aether_ui::frost::generation()).hash(&mut h);
            }
            Cmd::PushClip(rect) => r(&mut h, rect),
            Cmd::PushTransform { cx, cy, scale, dx, dy } => {
                [cx, cy, scale, dx, dy].iter().for_each(|v| v.to_bits().hash(&mut h));
            }
            Cmd::PopClip | Cmd::PopTransform => {}
        }
    }
    h.finish()
}

/// Glyph or thumbnail in `cell`.
fn draw_cell(c: &mut C, ct: &Content, glyph: &str, custom: bool, cell: Rect, tint: u32) {
    if let (false, Some(path)) = (custom, &ct.thumb) {
        let tr = Rect::new(cell.x + (cell.w - THUMB_W) * 0.5, (cell.y + (cell.h - THUMB_H) * 0.5).round(), THUMB_W, THUMB_H);
        // Placeholder under the image, so a missing thumbnail still reads as a capture.
        c.fill(tr, THUMB_R, c.pal.pill_bg);
        c.push(Cmd::BitmapRounded { rect: tr, radius: THUMB_R, path: path.clone() });
    } else if !custom && ct.mark {
        // Snow crystal: a square glyph box centred in the cell, never a text diamond.
        let side = (cell.w.min(cell.h) * 0.62).round().max(8.0);
        let glyph_rect = Rect::new((cell.x + (cell.w - side) * 0.5).round(), (cell.y + (cell.h - side) * 0.5).round(), side, side);
        let radius = glyph_rect.w * 0.5;
        crate::hearth::crystal(glyph_rect.x + radius, glyph_rect.y + radius, radius, |a,b| {
            c.push(Cmd::Line { a,b,color:tint,width:(side * 0.09).max(1.35) });
        });
    } else {
        c.text(cell, glyph, glyph_font(glyph), tint, Align::Center);
    }
}

/// `StatusCluster`: crisp glyphs in a row, one hit target for the whole cluster.
fn draw_cluster(c: &mut C, d: &View<'_, '_>, tokens: &DesignTokens, ct: &Content, r: Rect, g: f32) {
    let pal = c.pal;
    let mut x = r.x + PAD;
    let min = glyph_w(tokens);
    for (glyph, tint) in &ct.glyphs {
        let w = (d.measure)(glyph, Font::Icon).ceil().max(min);
        c.text(Rect::new(x, r.y, w, r.h), *glyph, Font::Icon, mix(*tint, pal.text, g * 0.4), Align::Center);
        x += w + CLUSTER_GAP;
    }
}

fn draw_module(c: &mut C, d: &View<'_, '_>, tokens: &DesignTokens, pill: &SolvedPill, ct: &Content, r: Rect) {
    let pal = c.pal;
    let level = |f: &dyn Fn(HitAction) -> f32| ct.action.map_or(0.0, f);
    // Active (its surface is open): a static wash. Hover is the shared backdrop drawn under all
    // pills; press adds a tint on top. Fills only, never a text scale.
    let active = level(d.glow).clamp(0.0, 1.0);
    let press = level(d.fx.press).clamp(0.0, 1.0);
    let hover = level(&|a| d.hover_alpha(a));
    let wash = (active * 150.0).max(press * 255.0);
    if wash > 2.0 {
        c.fill(r, tokens.pill_radius, ThemePalette::with_alpha(pal.pill_hover, wash.min(255.0) as u8));
    }
    let g = active.max(hover).max(press);
    let winter = tokens.theme == aether_types::ThemeName::Hearth;
    let paper = winter && pill.id == BarModuleId::Clock && !aether_ui::frost::wanted(tokens);
    let ink = if paper {
        let p = aether_types::HEARTH_PAPER;
        c.fill(r, tokens.pill_radius, mix(p.panel_bg, p.pill_hover, g));
        p.text
    } else { ct.tint };

    if !ct.glyphs.is_empty() {
        draw_cluster(c, d, tokens, ct, r, g);
        if active > 0.01 {
            active_mark(c, r, active);
        }
        if let Some(action) = ct.action {
            c.hit(r, action);
        }
        return;
    }
    if text_only_content(ct) {
        let text = Rect::new(r.x + PAD, r.y, (r.w - 2.0 * PAD).max(0.0) + 2.0, r.h);
        c.text(text, &*pill.text, ct.font, ink, if ct.centered { Align::Center } else { Align::Left });
        if let Some(action) = ct.action {
            c.hit(r, action);
        }
        return;
    }
    let custom = pill.icon.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let glyph = custom.unwrap_or(ct.glyph);
    let glyph_tint = if paper {
        aether_types::HEARTH_PAPER.accent
    } else if winter && ct.mark {
        mix(pal.accent, pal.text, g)
    } else { mix(ct.glyph_tint, pal.text, g * 0.6) };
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
            match ct.badge.as_deref().filter(|_| badge > 0.0) {
                Some(b) if ct.boxed_badge => {
                    let bw = badge - INNER_GAP;
                    let br = Rect::new((cell.right() - PAD + INNER_GAP).round(), (r.y + (r.h - BADGE) * 0.5).round(), bw, BADGE);
                    c.fill(br, BADGE_R, pal.accent);
                    c.text(br, b, Font::Tiny, pal.bar_bg | 0xFF, Align::Center);
                }
                Some(b) => {
                    let br = Rect::new(cell.right() - PAD + INNER_GAP, r.y, badge, r.h);
                    c.text(br, b, Font::Small, pal.accent, Align::Left);
                }
                None => {}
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
        c.text(text, &*pill.text, ct.font, ink, if ct.centered && pill.mode == BarDisplayMode::TextOnly { Align::Center } else { Align::Left });
    }
    if active > 0.01 || (pill.id == BarModuleId::Launcher && d.win_key_active) {
        active_mark(c, r, active.max(if d.win_key_active { 1.0 } else { 0.0 }));
    }
    if pill.id == BarModuleId::Focus && pill.mode != BarDisplayMode::IconOnly && d.pomo.phase != PomodoroPhase::Idle {
        if let Some(total) = (d.pomo.total_secs > 0).then_some(d.pomo.total_secs as f32) {
            let done = 1.0 - (d.pomo.remaining_secs as f32 / total).clamp(0.0, 1.0);
            let fw = ((r.w - 2.0 * PAD) * done).max(2.0);
            c.fill(Rect::new(r.x + PAD, r.bottom() - 2.0, fw, 2.0), 0.5, ct.glyph_tint);
        }
    }

    if let Some(action) = ct.action {
        c.hit(r, action);
    }
}

/// Restrained accent (apricot in Aether palettes): a short bar under a pill whose surface is open.
/// The only accent fill on the bar at rest besides the Launcher mark.
fn active_mark(c: &mut C, r: Rect, a: f32) {
    let w = ACTIVE_MARK_W.min((r.w - 2.0 * PAD).max(4.0));
    let mark = Rect::new((r.x + (r.w - w) * 0.5).round(), r.bottom() - ACTIVE_MARK_H, w, ACTIVE_MARK_H);
    let accent = c.pal.accent;
    c.fill(mark, 1.0, ThemePalette::with_alpha(accent, ((accent & 0xFF) as f32 * a.clamp(0.0, 1.0)) as u8));
}

/// Bar hit test with hover intent: an exact pill hit wins; otherwise the nearest pill whose
/// horizontal span is within [`HIT_SLOP`] (any `y` inside the bar), and finally the outermost pill
/// when the pointer sits in the [`EDGE_REACH`] margin next to it. Pills never overlap, so the
/// nearest one is unambiguous; hit rects themselves stay visual (backdrop, anchors, tooltips).
pub fn hit_test(hits: &[(Rect, HitAction)], p: (f32, f32), bar_w: f32) -> Option<HitAction> {
    if let Some(a) = crate::scene::hit_test(hits, p) {
        return Some(a);
    }
    let (x, _) = p;
    let gap = |r: &Rect| if x < r.x { r.x - x } else { (x - r.right()).max(0.0) };
    let near = hits
        .iter()
        .map(|(r, a)| (gap(r), *a))
        .filter(|(g, _)| *g <= HIT_SLOP)
        .min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, a)) = near {
        return Some(a);
    }
    let first = hits.iter().min_by(|a, b| a.0.x.total_cmp(&b.0.x))?;
    if x < first.0.x && first.0.x <= EDGE_REACH {
        return Some(first.1);
    }
    let last = hits.iter().max_by(|a, b| a.0.right().total_cmp(&b.0.right()))?;
    (x > last.0.right() && bar_w - last.0.right() <= EDGE_REACH).then_some(last.1)
}

/// Remaining quota per AI account: height and colour both mean "left".
/// Accounts without live windows render an empty track rather than a fabricated full bar.
fn micro_bars(c: &mut C, d: &View<'_, '_>, x: f32, r: Rect) {
    let pal = c.pal;
    let (_, _, lefts) = ai_ready_counts_at(d.ai, d.now);
    let full_h = 11.0;
    let top = r.y + (r.h - full_h) * 0.5;
    for (i, left_opt) in lefts.into_iter().take(MAX_MICRO_BARS).enumerate() {
        let bx = x + i as f32 * MICRO_BAR_W;
        c.fill(Rect::new(bx, top, 3.0, full_h), 1.0, ThemePalette::with_alpha(pal.border, 0x55));
        if let Some(left) = left_opt {
            let color = match left_color(&pal, left) {
                crit if crit == pal.crit => ThemePalette::with_alpha(pal.crit, 0x85),
                other => other,
            };
            let h = (left / 100.0 * full_h).clamp(2.5, full_h);
            c.fill(Rect::new(bx, top + full_h - h, 3.0, h), 1.0, color);
        }
    }
}

/// Picture of a held file in the pill, and how far the next one is shifted.
const FILE: f32 = 20.0;
const FILE_STEP: f32 = 12.0;
/// Below this the files' part is still opening: nothing to draw yet.
const FILES_MIN_W: f32 = 12.0;
/// On narrower bars held files take the place of what is playing.
const FILES_ALONE_W: f32 = 900.0;

/// Width of the held files in the pill (`0` without any).
pub fn files_width(count: usize, measure: &dyn Fn(&str, Font) -> f32) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let shown = count.min(crate::shelf::FAN);
    4.0 + FILE + FILE_STEP * (shown - 1) as f32 + 6.0 + measure(&count.to_string(), Font::UiBold).ceil() + 10.0
}

/// The held files: the newest ones fanned out, then how many there are.
fn draw_files(c: &mut C, d: &View<'_, '_>, r: Rect) {
    let pal = c.pal;
    let g = d.hover_alpha(HitAction::Files).max((d.glow)(HitAction::Files)).max((d.fx.press)(HitAction::Files));
    if g > 0.0 {
        c.fill(r, 8.0, mix(pal.pill_bg, pal.pill_hover, g));
    }
    let y = r.y + ((r.h - FILE) * 0.5).round();
    for (i, t) in d.files.tiles.iter().enumerate() {
        let at = Rect::new(r.x + 4.0 + FILE_STEP * i as f32, y, FILE, FILE);
        if at.right() > r.right() {
            break;
        }
        // The rim keeps overlapping pictures apart.
        c.fill(at.inset(-1.5, -1.5), 6.0, pal.pill_bg | 0xFF);
        c.fill(at, 5.0, mix(pal.pill_bg, pal.text, 0.18) | 0xFF);
        if let Some(t) = t {
            let inner = if t.icon { at.inset(2.0, 2.0) } else { at };
            c.push(Cmd::Image { rect: inner, radius: if t.icon { 0.0 } else { 5.0 }, key: t.key, px: t.px, bgra: t.bgra.clone() });
        }
    }
    let x = r.x + 4.0 + FILE + FILE_STEP * d.files.tiles.len().saturating_sub(1) as f32 + 6.0;
    if d.files.count > 0 && r.right() - x > 8.0 {
        c.text(Rect::new(x, r.y, r.right() - x, r.h), d.files.count.to_string(), Font::UiBold, pal.text, Align::Left);
    }
    c.hit(r, HitAction::Files);
}

/// What is playing: cover, title, then the artist while there is room.
fn draw_media_strip(c: &mut C, d: &View<'_, '_>, r: Rect, (title, artist): (&str, &str), art: Option<&Arc<[u8]>>, gen: u64, playing: bool) {
    let pal = c.pal;
    let cover = Rect::new(r.x + 4.0, r.y + ((r.h - ART) * 0.5).round(), ART, ART);
    let px = aether_audio::smtc::ART_PX;
    match art.filter(|a| a.len() >= (px * px * 4) as usize) {
        Some(bgra) => c.push(Cmd::Image { rect: cover, radius: 5.0, key: gen ^ 0xBA2, px, bgra: bgra.clone() }),
        None => c.text(cover, "\u{E8D6}", Font::Icon, pal.accent, Align::Center),
    }
    let ink = if playing { pal.text } else { pal.muted };
    let x = cover.right() + 8.0;
    let end = r.right() - PAD;
    let tw = (d.measure)(title, Font::UiBold).ceil().min((end - x).max(0.0));
    c.text(Rect::new(x, r.y, tw + 1.0, r.h), title, Font::UiBold, ink, Align::Left);
    let ax = x + tw + 6.0;
    if !artist.is_empty() && end - ax >= 40.0 {
        c.text(Rect::new(ax, r.y, end - ax, r.h), artist, Font::Small, pal.muted, Align::Left);
    }
}

/// Borderless live capsule: `pill_bg` (one step up on hover), a 3 DIP state bar and the label.
/// Actions are never inline: a click opens the island popover. Content swaps cross-fade
/// (`ContentSwap` alphas on [`IslandState`]); while the width morphs the capsule uses live
/// rounded-rect geometry. Returns the indices of its size-animating fills.
fn build_active_strip(c: &mut C, d: &View<'_, '_>, r: Rect, pal: &ThemePalette) -> Option<usize> {
    let act = &d.island.activity;
    let hover = d.hover.is_some_and(HitAction::is_island);
    // Hover wash follows the island's expand spring (no width change: hover never grows it).
    let g = (d.glow)(HitAction::IslandPrimary)
        .max(d.island.expand.clamp(0.0, 1.0))
        .max(if hover { 0.7 } else { 0.0 })
        .max((d.fx.press)(HitAction::IslandPrimary));
    let capsule = c.cmds.len();
    c.fill(r, 8.0, mix(pal.pill_bg, pal.pill_hover, g));
    if let IslandKind::Media { title, artist, art, gen, playing } = &act.kind {
        draw_media_strip(c, d, r, (title, artist), art.as_ref(), *gen, *playing);
        c.hit(r, HitAction::IslandPrimary);
        return d.island.live.then_some(capsule);
    }
    let text_r = Rect::new(r.x + 16.0, r.y, (r.w - 22.0).max(20.0), r.h);
    if let Some(old) = d.island.swap_old.as_ref() {
        // Outgoing content fades through in place; the incoming content rises in below.
        let a = (old.alpha.clamp(0.0, 1.0) * 255.0) as u8;
        c.fill(Rect::new(r.x + 6.0, r.y + (r.h - 8.0) * 0.5, 8.0, 8.0), 2.0, ThemePalette::with_alpha(old.accent, a));
        c.text(text_r, old.label.as_str(), Font::Mono, ThemePalette::with_alpha(pal.text, a), Align::Left);
    }
    let start = c.cmds.len();

    // State square (not a tick).
    c.fill(Rect::new(r.x + 6.0, r.y + (r.h - 8.0) * 0.5, 8.0, 8.0), 2.0, act.accent);

    if let IslandKind::Pomodoro { progress, .. } = &act.kind {
        let fw = ((r.w - 16.0) * progress.clamp(0.0, 1.0)).max(2.0);
        c.fill(Rect::new(r.x + 8.0, r.bottom() - 2.0, fw, 2.0), 1.0, act.accent);
    }

    c.text(text_r, act.compact_label.as_str(), Font::Mono, pal.text, Align::Left);
    let fresh = d.island.alpha_new.clamp(0.0, 1.0);
    if fresh < 1.0 {
        fade_cmds(&mut c.cmds[start..], fresh);
        let rise = d.island.rise;
        if rise.abs() > 0.01 {
            for cmd in &mut c.cmds[start..] {
                if let Cmd::Fill { rect, .. } | Cmd::Text { rect, .. } = cmd {
                    rect.y += rise;
                }
            }
        }
    }
    c.hit(r, HitAction::IslandPrimary);
    d.island.live.then_some(capsule)
}
fn bt_or_vpn_summary(d: &View<'_, '_>, pal: &ThemePalette) -> Option<(String, u32)> {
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

/// `("11:37", "Thu 3 Dec")`: 24-hour time (`:SS` with `show_seconds`) and, when there is room,
/// the weekday, day and month.
fn format_clock(now: i64, show_seconds: bool, with_date: bool, twelve_hour: bool) -> (String, String) {
    let dt = Local.timestamp_opt(now, 0).single().unwrap_or_else(Local::now);
    let pattern = match (show_seconds, twelve_hour) {
        (false, false) => "%H:%M",
        (true, false) => "%H:%M:%S",
        (false, true) => "%-I:%M %p",
        (true, true) => "%-I:%M:%S %p",
    };
    let time = dt.format(pattern).to_string();
    let date = if with_date { dt.format("%a %-d %b").to_string() } else { String::new() };
    (time, date)
}

/// Widest clock text for its mode, so ticking digits and dates never move the center.
const fn clock_reserve(show_seconds: bool, with_date: bool, twelve_hour: bool) -> &'static str {
    if twelve_hour {
        return match (with_date, show_seconds) {
            (true, false) => "Wed 30 Sep · 00:00 AM",
            (true, true) => "Wed 30 Sep · 00:00:00 AM",
            (false, false) => "00:00 AM",
            (false, true) => "00:00:00 AM",
        };
    }
    match (with_date, show_seconds) {
        (true, false) => "Wed 30 Sep · 00:00",
        (true, true) => "Wed 30 Sep · 00:00:00",
        (false, false) => "00:00",
        (false, true) => "00:00:00",
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use aether_types::{AiAccountUsage, AiWindowLimit, GpuTelemetry};

    fn measure(s: &str, _: Font) -> f32 {
        s.chars().count() as f32 * 6.5
    }

    struct Fix {
        cfg: Config,
        snap: SystemSnapshot,
        ai: AiUsageSnapshot,
        vpn: VpnSnapshot,
        dev: DevicesSnapshot,
        ls: LocalSendSnapshot,
        game: GameStatus,
        pacing: FramePacingStats,
        pomo: PomodoroSnapshot,
        island: IslandState,
        files: PillFiles,
        hitch_ms: Option<f32>,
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
                vpn: VpnSnapshot::default(),
                dev: DevicesSnapshot::default(),
                ls: LocalSendSnapshot::default(),
                game: GameStatus::default(),
                pacing: FramePacingStats::default(),
                pomo: PomodoroSnapshot::default(),
                island: IslandState::default(),
                files: PillFiles::default(),
                hitch_ms: None,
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
                vpn: &self.vpn,
                devices: &self.dev,
                localsend: &self.ls,
                game: &self.game,
                pacing: &self.pacing,
                pomo: &self.pomo,
                island: &self.island,
                files: &self.files,
                hitch_ms: self.hitch_ms,
                shots: ShotsPill { latest: self.latest.as_deref(), unseen: self.unseen, scale: self.shots_scale },
                win_key_active: true,
                now: 1_796_000_000,
                hover: None,
                glow: &|_| 1.0,
                measure: &measure,
            }
        }

        fn build(&self, w: f32) -> C {
            build(&self.data(), w, 32.0, None)
        }

        fn build_fx(&self, w: f32, fx: &BarFx<'_>) -> C {
            build_frame(&self.data(), fx, &BarLive::default(), &DesignTokens::from_config(&self.cfg), w, 32.0, None).canvas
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
        let mut scenes = vec![Fix::new(), Fix::new().live(pomo_kind(), "Focus 01:00", 160.0, 0.0)];
        for expand in [0.0, 0.5, 1.0] {
            scenes.push(Fix::new().gaming().hide(BarModuleId::Gaming).live(
                IslandKind::GameArmed { game: "ZZZ".into() },
                "ZZZ",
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
            let mut f = Fix::new().gaming();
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
            HitAction::Sound,
            HitAction::KeyboardLayout,
            HitAction::Hub(HubTab::Metrics),
            HitAction::Hub(HubTab::AiUsage),
            HitAction::Hub(HubTab::Network),
            HitAction::Hub(HubTab::Files),
            HitAction::Hub(HubTab::Productivity),
        ] {
            assert!(has(&c, a), "{a:?}");
        }
        assert!(!has(&c, HitAction::Notifications), "hidden by default");
        // Contextual modules stay hidden at rest: no game, no unseen capture, timer idle.
        for a in [HitAction::Hub(HubTab::Gaming), HitAction::Hub(HubTab::Captures)] {
            assert!(!has(&c, a), "{a:?} hidden at rest");
        }
        let t = texts(&c);
        for want in ["144 FPS · 6.9ms · 68%", "AI 76%", "PL", "0%"] {
            assert!(t.iter().any(|x| x == want), "missing {want}: {t:?}");
        }
        for gone in ["Gaming", "Focus"] {
            assert!(!t.iter().any(|x| x == gone), "{gone} at rest: {t:?}");
        }
        // ...and appear with their context.
        let mut busy = Fix::new().gaming();
        busy.unseen = 1;
        busy.pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 60, total_secs: 120, running: true };
        let c = busy.build(2560.0);
        for a in [HitAction::Hub(HubTab::Gaming), HitAction::Hub(HubTab::Captures)] {
            assert!(has(&c, a), "{a:?} shown in context");
        }
        let count = |w| Fix::new().build(w).hits.len();
        assert!(count(320.0) < count(1280.0), "overflow drops modules");
        let time = format_clock(1_796_000_000, Config::default().show_seconds, false, false).0;
        for w in [1280.0, 900.0, 500.0, 260.0] {
            // Wide bars prefix the date ("Wed 30 Sep · 12:00").
            assert!(texts(&Fix::new().build(w)).iter().any(|x| x.ends_with(&time)), "clock is never dropped ({w})");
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
    fn audio_pill_has_single_uniform_sound_hit_target() {
        use BarDisplayMode::*;
        for mode in [IconAndText, IconOnly, TextOnly] {
            let c = Fix::with(vec![module(BarModuleId::Audio, BarZone::Right, 0, mode)]).build(900.0);
            assert_eq!(c.hits.len(), 1, "{mode:?}: single uniform hit rect");
            assert!(has(&c, HitAction::Sound), "{mode:?}");
        }
    }

    #[test]
    fn hidden_pill_falls_back_to_a_borderless_single_hit_strip() {
        let pomo = || Fix::new().hide(BarModuleId::Focus).live(pomo_kind(), "Focus 01:00", 160.0, 0.0);
        let c = pomo().build(2560.0);
        assert!(has(&c, HitAction::IslandPrimary));
        assert!(!has(&c, HitAction::PauseResume), "actions live in the island popover");
        // The launcher mark glyph is a stroked outline; the strip itself must not be.
        let strokes: Vec<_> =
            c.cmds.iter().filter(|cmd| matches!(cmd, Cmd::Stroke { rect, .. } if rect.w.max(rect.h) > 24.0)).collect();
        assert!(strokes.is_empty(), "borderless strip: {strokes:?}");
        for w in [2560.0, 1280.0, 900.0, 500.0] {
            assert!(hit(&pomo().build(w), HitAction::IslandPrimary).w >= 30.0, "{w}");
        }
    }

    #[test]
    fn gaming_pill_shows_fps_lows_and_hitches_and_absorbs_the_island() {
        let pal = pal();
        let armed = IslandKind::GameArmed { game: "Genshin".into() };
        let f = Fix::new().gaming().live(armed.clone(), "Genshin", 200.0, 0.0);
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
        let c = Fix::new().gaming().hide(BarModuleId::Gaming).live(armed, "Genshin", 200.0, 0.0).build(2560.0);
        assert!(has(&c, HitAction::IslandPrimary));
        assert!(!texts(&Fix::new().build(2560.0)).iter().any(|x| x == "Gaming"), "Gaming hides without a game");
    }

    #[test]
    fn held_files_share_the_centre_pill_on_every_bar() {
        let mut f = Fix::new().live(media_kind(true), "Winter Lights", 214.0, 0.0);
        f.files = crate::shelf::tests::sample_pill();
        f.island.files_w = files_width(3, &measure);
        let c = f.build(2560.0);
        let (files, song) = (hit(&c, HitAction::Files), hit(&c, HitAction::IslandPrimary));
        assert!((files.right() - song.x).abs() < 0.5, "one pill: {files:?} {song:?}");
        assert_eq!(c.cmds.iter().filter(|k| matches!(k, Cmd::Image { .. })).count(), 4, "three files and the cover");
        assert!(texts(&c).iter().any(|t| t == "3"));
        assert_circle_free(&c, "files");
        // Other displays show the files without the song; a narrow bar gives them the song's place.
        let other = f.build_fx(2560.0, &BarFx { live_island: false, ..BarFx::default() });
        assert!(has(&other, HitAction::Files) && !has(&other, HitAction::IslandPrimary));
        let narrow = f.build(FILES_ALONE_W - 1.0);
        assert!(has(&narrow, HitAction::Files) && !has(&narrow, HitAction::IslandPrimary));
        // Nothing held, nothing shown.
        assert_eq!(files_width(0, &measure), 0.0);
        f.island.files_w = 0.0;
        assert!(!has(&f.build(2560.0), HitAction::Files));
    }

    #[test]
    fn focus_absorbs_its_island_kind() {
        let pomo = IslandKind::Pomodoro { label: "Focus".into(), remaining_secs: 60, progress: 0.5, is_break: false, paused: false };
        let mut f = Fix::new().live(pomo.clone(), "Focus 01:00", 260.0, 1.0);
        f.pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 60, total_secs: 120, running: true };
        let c = f.build(2560.0);
        assert!(!has(&c, HitAction::IslandPrimary));
        assert!(texts(&c).iter().any(|t| t == "Focus 01:00"), "{:?}", texts(&c));
        let c = Fix::new().hide(BarModuleId::Focus).live(pomo, "Focus 01:00", 260.0, 1.0).build(2560.0);
        assert!(has(&c, HitAction::IslandPrimary));
        assert!(!has(&c, HitAction::PauseResume) && !has(&c, HitAction::ResetTimer), "actions live in the popover");
        let acts = crate::island::actions(&pomo_kind());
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
        assert_eq!(lefts, vec![Some(0.0), Some(40.0), Some(88.0), Some(4.0)], "values are % left");
        let mut err = ai.clone();
        err.accounts[2].error = Some("stale".into());
        assert_eq!(ai_ready_counts(&err).0, 1);
        assert_eq!(ai_best(&err, 0), Some((1, 40.0)), "best ready account wins over a fuller errored one");
        // Windowless account never fabricates 100% left.
        let empty_win = AiUsageSnapshot {
            accounts: vec![AiAccountUsage { label: "NoQuota".into(), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(ai_ready_counts(&empty_win), (0, 1, vec![None]));
        assert_eq!(ai_best(&empty_win, 0), None);
    }

    #[test]
    fn ai_pill_shows_left_percent_tinted_and_micro_bars_measure_left() {
        let pal = pal();
        let f = Fix::with(vec![module(BarModuleId::AiUsage, BarZone::Right, 0, BarDisplayMode::IconAndText)]);
        let c = f.build(900.0);
        assert_eq!(text_color(&c, "AI 76%"), pal.ok);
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
        assert_eq!(text_color(&one.build(900.0), "AI 15%"), pal.warn);
        one.ai.accounts = vec![account("Codex", 95.0)];
        assert_eq!(text_color(&one.build(900.0), "AI 5%"), pal.crit);
        one.ai.accounts = vec![AiAccountUsage { label: "Codex".into(), ..Default::default() }];
        assert_eq!(text_color(&one.build(900.0), "AI —"), pal.muted);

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
        let mut f = Fix::new().gaming();
        f.snap.audio.muted = true;
        f.vpn.entries = vec![aether_types::VpnEntry::default()];
        let t = texts(&f.build(2560.0));
        assert!(t.iter().any(|x| x == "Muted"), "{t:?}");
        assert!(t.iter().any(|x| x == "VPN off"), "{t:?}");
        for caps in ["MUTE", "NO VPN", "ARMED", "FOCUS"] {
            assert!(!t.iter().any(|x| x.contains(caps)), "{caps}: {t:?}");
        }
    }

    #[test]
    fn every_pill_has_a_name_for_a_screen_reader() {
        let v4 = Fix::new();
        for (what, layout) in [("v4", v4.cfg.bar_layout.clone()), ("default", BarLayoutConfig::default()), ("workspace", BarLayoutConfig::workspace())] {
            let mut f = Fix::new();
            f.cfg.bar_layout = layout;
            let fx = BarFx { quick: Some(QuickActionKind::Captures), ..BarFx::default() };
            let data = f.data();
            let frame = build_frame(&data, &fx, &BarLive::default(), &DesignTokens::from_config(&f.cfg), 1920.0, 32.0, None);
            let tree = elements(&data, &fx, &frame, 1.0);
            let names: Vec<_> = tree.nodes.iter().filter(|n| n.at.is_some()).map(|n| n.name()).collect();
            println!("{what}: {}", names.join(" | "));
            let guessed: Vec<_> = tree.nodes.iter().filter(|n| n.guessed).map(|n| n.name()).collect();
            assert!(!names.is_empty() && guessed.is_empty(), "{what}: {guessed:?}");
        }
    }

    #[test]
    fn known_games_map_to_short_labels() {
        assert_eq!(game_label("C:\\Games\\GenshinImpact.exe"), "Genshin");
        assert_eq!(game_label("StarRail.exe"), "Star Rail");
        assert_eq!(game_label("ИграКиберпанкТестОченьДлинная.exe").chars().count(), 14);
    }

    #[test]
    fn native_workspace_bar_shortcuts_and_clock_modes() {
        use aether_types::{ClockDate, ThemeName};
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let mut f = Fix::new();
        f.cfg.bar_layout = BarLayoutConfig::workspace();
        let now = Local.with_ymd_and_hms(2026, 12, 18, 14, 30, 0).single().unwrap().timestamp();
        assert_eq!(format_clock(now, true, true, true), ("2:30:00 PM".into(), "Fri 18 Dec".into()));
        assert_eq!(format_clock(now, false, false, false), ("14:30".into(), String::new()));
        for (theme, name, scale, dpi, w, date) in [
            (ThemeName::Hearth, "hearth", 1., 96, 1120., ClockDate::Always),
            (ThemeName::Snow, "compact", 0.85, 96, 720., ClockDate::Always),
            (ThemeName::Glacier, "standard", 1., 96, 1120., ClockDate::Auto),
            (ThemeName::Snow, "large", 1.35, 192, 1440., ClockDate::Never),
        ] {
            f.cfg.theme = theme;
            f.cfg.typography.ui_scale = scale;
            f.cfg.clock_date = date;
            f.cfg.twelve_hour_clock = dpi == 96;
            let tokens = DesignTokens::from_config(&f.cfg);
            let mut data = f.data();
            let measure = |s: &str, font| gfx.measure(&tokens, s, crate::d2d::map_font(font)).ceil();
            data.now = now;
            data.glow = &|_| 0.;
            data.measure = &measure;
            let fx = BarFx { quick: Some(QuickActionKind::Captures), ..BarFx::default() };
            let live = BarLive {
                foreground: Some(Arc::new(ForegroundApp {
                    pid: 1, create_time: 0, exe: "explorer.exe".into(), display_name: "File Explorer".into(), aumid: None, is_game: false,
                })),
                ..BarLive::default()
            };
            let c = build_frame(&data, &fx, &live, &tokens, w, 32., None).canvas;
            assert_circle_free(&c, name);
            assert!(has(&c, CLOCK_ACTION), "{name}");
            assert_eq!(texts(&c).iter().any(|t| t.contains("Fri 18 Dec")), date != ClockDate::Never, "{name} {:?}", texts(&c));
            if w > 1000. {
                for action in [HitAction::WindowPicker, HitAction::Spotlight, HitAction::QuickNote, HitAction::ShowDesktop] {
                    assert!(has(&c, action), "{name}: {action:?}");
                    assert!(tooltip_for(&data, &fx, action).is_some());
                }
            }
            crate::d2d::review_scene(&gfx, &tokens, &crate::d2d::to_ui_cmds(&c.cmds, &[]), (w, 32.), dpi, &format!("bar-{name}"));
        }
    }

    #[test]
    fn wide_clocks_show_the_date_inside_a_fixed_reserve() {
        let (time, date) = format_clock(1_796_000_000, false, true, false);
        assert_eq!(date.split(' ').count(), 3, "{date}");
        let wide = texts(&Fix::new().build(1280.0));
        assert!(wide.contains(&format!("{date} \u{b7} {time}")), "{wide:?}");
        let narrow = texts(&Fix::new().build(900.0));
        assert!(narrow.contains(&time), "{narrow:?}");
        for t in [0, 1_796_000_000, 1_801_000_000, 1_790_000_000] {
            for secs in [false, true] {
                let (time, date) = format_clock(t, secs, true, false);
                let shown = format!("{date} \u{b7} {time}").chars().count();
                assert!(shown <= clock_reserve(secs, true, false).chars().count(), "{date} {time}");
                assert!(time.chars().count() <= clock_reserve(secs, false, false).chars().count());
            }
        }
    }

    #[test]
    fn the_quick_action_pill_dedupes_captures_and_carries_the_badge() {
        let mut f = Fix::new();
        f.cfg.bar_layout = BarLayoutConfig::v51_default();
        // The user enabled the Captures pill (off in the v5.1 default).
        f.cfg.bar_layout.modules.iter_mut().filter(|m| m.id == BarModuleId::Captures).for_each(|m| m.visible = true);
        f.unseen = 3;
        let captures = BarFx { quick: Some(QuickActionKind::Captures), ..BarFx::default() };
        let c = f.build_fx(2560.0, &captures);
        assert!(has(&c, HitAction::QuickAction(QuickActionKind::Captures)));
        assert!(!has(&c, HitAction::Hub(HubTab::Captures)), "the Quick Action owns captures");
        assert!(texts(&c).iter().any(|x| x == "3"), "boxed unseen badge");
        let lens = BarFx { quick: Some(QuickActionKind::Lens), ..BarFx::default() };
        let c = f.build_fx(2560.0, &lens);
        assert!(has(&c, HitAction::QuickAction(QuickActionKind::Lens)));
        assert!(has(&c, HitAction::Hub(HubTab::Captures)), "unseen captures get their own pill back");
        assert_eq!(tooltip_for(&f.data(), &lens, HitAction::QuickAction(QuickActionKind::Lens)).as_deref(), Some("Screen Lens"));
        f.cfg.bar_layout.quick_action = aether_types::QuickActionPref::None;
        let c = f.build_fx(2560.0, &BarFx::default());
        assert!(!c.hits.iter().any(|(_, a)| matches!(a, HitAction::QuickAction(_))), "None hides the pill");
    }

    #[test]
    fn the_island_strip_sits_at_its_anchor_and_only_on_the_live_slot() {
        let mut f = Fix::new().live(pomo_kind(), "Focus 01:00", 160.0, 0.0).hide(BarModuleId::Focus);
        f.cfg.bar_layout.modules.retain(|m| m.id != BarModuleId::Island);
        f.cfg.bar_layout.modules.push(module(BarModuleId::Island, BarZone::Right, 0, BarDisplayMode::TextOnly));
        let c = f.build_fx(2560.0, &BarFx::default());
        let strip = hit(&c, HitAction::IslandPrimary);
        assert!(strip.x > 1280.0, "right-zone anchor: {strip:?}");
        let other = f.build_fx(2560.0, &BarFx { live_island: false, ..BarFx::default() });
        assert!(!has(&other, HitAction::IslandPrimary), "only the active monitor's slot draws the island");
    }

    #[test]
    fn frames_report_segments_backdrop_and_clock_for_dirty_tracking() {
        let f = Fix::new();
        let tokens = DesignTokens::from_config(&f.cfg);
        let fx = BarFx { backdrop: Some(Backdrop { rect: Rect::new(100.0, 0.0, 60.0, 32.0), alpha: 1.0, live: true }), ..BarFx::default() };
        let frame = build_frame(&f.data(), &fx, &BarLive::default(), &tokens, 1280.0, 32.0, None);
        let (r, range) = frame.backdrop.clone().expect("backdrop drawn");
        assert_eq!(r.x, 100.0);
        assert_eq!(frame.live, vec![range.start], "a resizing backdrop uses live geometry");
        assert!(frame.clock.is_some());
        assert!(!frame.segments.is_empty());
        for s in &frame.segments {
            assert!(s.range.end <= frame.canvas.cmds.len() && s.bounds.w > 0.0);
        }
        // Same input, same signatures; a moved backdrop changes only its own range.
        let again = build_frame(&f.data(), &fx, &BarLive::default(), &tokens, 1280.0, 32.0, None);
        for (a, b) in frame.segments.iter().zip(&again.segments) {
            assert_eq!(cmds_signature(&frame.canvas.cmds[a.range.clone()]), cmds_signature(&again.canvas.cmds[b.range.clone()]));
        }
        // Entrance: content starts transparent and offset, settles at rest.
        let start = build_frame(&f.data(), &BarFx { entrance: 0.0, ..BarFx::default() }, &BarLive::default(), &tokens, 1280.0, 32.0, None);
        assert!(start.canvas.cmds.iter().any(|c| matches!(c, Cmd::PushTransform { dy, .. } if (dy.abs() - ENTRANCE_DIP).abs() < 0.01)));
    }

    #[test]
    fn hover_intent_bridges_gaps_and_reaches_the_bar_edges() {
        let a = Rect::new(8.0, 4.0, 40.0, 24.0);
        let b = Rect::new(54.0, 4.0, 40.0, 24.0);
        let z = Rect::new(1392.0, 4.0, 40.0, 24.0);
        let hits = vec![(a, HitAction::Launcher), (b, HitAction::Spotlight), (z, CLOCK_ACTION)];
        let at = |x: f32, y: f32| hit_test(&hits, (x, y), 1440.0);
        assert_eq!(at(20.0, 16.0), Some(HitAction::Launcher), "exact");
        assert_eq!(at(20.0, 0.0), Some(HitAction::Launcher), "top edge row still targets the pill");
        assert_eq!(at(49.0, 16.0), Some(HitAction::Launcher), "gap: nearer pill");
        assert_eq!(at(53.0, 31.0), Some(HitAction::Spotlight), "gap: nearer pill");
        assert_eq!(at(0.0, 0.0), Some(HitAction::Launcher), "corner throw");
        assert_eq!(at(1439.0, 0.0), Some(CLOCK_ACTION), "corner throw");
        assert_eq!(at(700.0, 16.0), None, "open negative space stays inert");
        assert_eq!(hit_test(&[], (0.0, 0.0), 1440.0), None);
        // A far-inset outermost pill does not steal the corner.
        let inset = vec![(Rect::new(200.0, 4.0, 40.0, 24.0), HitAction::Launcher)];
        assert_eq!(hit_test(&inset, (2.0, 2.0), 1440.0), None);
        // Real frames: every hit is reachable and slop never crosses into a neighbour.
        let c = Fix::new().build(1600.0);
        for (r, act) in &c.hits {
            assert_eq!(hit_test(&c.hits, (r.x + r.w * 0.5, 0.0), 1600.0), Some(*act));
        }
    }

    #[test]
    fn open_surfaces_get_one_restrained_accent_mark_and_the_hairline_stays_quiet() {
        let f = Fix::new();
        let pal = DesignTokens::from_config(&f.cfg).palette;
        let only_clock = |a: HitAction| if a == CLOCK_ACTION { 1.0 } else { 0.0 };
        let data = BarData { glow: &only_clock, win_key_active: false, ..f.data() };
        let c = build_frame(&data, &BarFx::default(), &BarLive::default(), &DesignTokens::from_config(&f.cfg), 1600.0, 32.0, None).canvas;
        let clock = hit(&c, CLOCK_ACTION);
        let marks: Vec<Rect> = c
            .cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Fill { rect, color, .. } if *color == pal.accent && rect.h <= ACTIVE_MARK_H => Some(*rect),
                _ => None,
            })
            .collect();
        assert_eq!(marks.len(), 1, "exactly one accent mark: {marks:?}");
        let m = marks[0];
        assert!(m.x >= clock.x && m.right() <= clock.right() && (m.bottom() - clock.bottom()).abs() < 0.01, "{m:?} in {clock:?}");
        assert!(((m.x + m.w * 0.5) - (clock.x + clock.w * 0.5)).abs() <= 0.5, "centred");
        // Nothing open: no accent bars at all.
        let rest = BarData { glow: &|_| 0.0, win_key_active: false, ..f.data() };
        let c = build_frame(&rest, &BarFx::default(), &BarLive::default(), &DesignTokens::from_config(&f.cfg), 1600.0, 32.0, None).canvas;
        assert!(!c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, color, .. } if *color == pal.accent && rect.h <= ACTIVE_MARK_H)));
        assert!(!c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Line { a,b,.. } if a.0 == 0. && b.0 == 1600.)));
    }

    #[test]
    fn module_geometry_sits_on_the_four_grid() {
        assert_eq!(PAD % 4.0, 0.0);
        assert_eq!(INNER_GAP % 2.0, 0.0);
        let c = Fix::new().build(1600.0);
        for (r, act) in &c.hits {
            assert_eq!(r.h, 24.0, "{act:?}: 24 DIP pills in a 32 DIP bar");
            assert_eq!(r.y, 4.0, "{act:?}");
        }
    }

    fn media_kind(playing: bool) -> IslandKind {
        let px = aether_audio::smtc::ART_PX;
        // A warm diagonal sweep stands in for a cover.
        let art: Vec<u8> = (0..px * px).flat_map(|i| {
            let t = ((i % px + i / px) * 255 / (2 * px)) as u8;
            [90 - t / 3, 60 + t / 3, 150 + t / 3, 255]
        }).collect();
        IslandKind::Media { title: "Winter Lights".into(), artist: "Aurora Field".into(), art: Some(art.into()), gen: 7, playing }
    }

    #[test]
    fn glass_and_solid_bars_are_one_sheet() {
        let mut f = Fix::new().live(media_kind(true), "Winter Lights", 210.0, 0.0);
        f.cfg.bar_layout = BarLayoutConfig::workspace();
        for w in [720.0, 1280.0, 2560.0] {
            let whole = Rect::new(0.0, 0.0, w, 32.0);
            f.cfg.appearance.surface_style = aether_types::SurfaceStyle::Glass;
            let c = f.build(w);
            assert_circle_free(&c, "glass");
            let glass: Vec<Rect> = c.cmds.iter().filter_map(|k| if let Cmd::Frost { rect, .. } = k { Some(*rect) } else { None }).collect();
            assert_eq!(glass, [whole], "{w}");
            f.cfg.appearance.surface_style = aether_types::SurfaceStyle::Oled;
            let c = f.build(w);
            assert!(matches!(&c.cmds[0], Cmd::Fill { rect, radius, .. } if *rect == whole && *radius == 0.0));
            assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::Frost { .. })));
        }
    }

    #[test]
    fn playing_media_shows_its_cover_and_title_and_opens_the_panel() {
        let mut f = Fix::new().live(media_kind(true), "Winter Lights", 230.0, 0.0);
        f.cfg.bar_layout = BarLayoutConfig::workspace();
        let c = f.build(1600.0);
        assert!(texts(&c).iter().any(|t| t == "Winter Lights") && texts(&c).iter().any(|t| t == "Aurora Field"));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Image { .. })));
        assert!(has(&c, HitAction::IslandPrimary));
        // Tight space keeps the title and drops the artist.
        f.island.width = 120.0;
        assert!(!texts(&f.build(1600.0)).iter().any(|t| t == "Aurora Field"));
    }

    /// A dusk landscape drawn in code: warm sky, cool ridges.
    pub(crate) fn landscape(w: u32, h: u32) -> Vec<u8> {
        let mix = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] { std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0)) };
        let ridges = [
            (0.46, 0.050, 3.1, [196.0, 98.0, 120.0]),
            (0.58, 0.070, 5.3, [120.0, 72.0, 140.0]),
            (0.72, 0.060, 7.9, [52.0, 60.0, 122.0]),
            (0.86, 0.050, 11.0, [18.0, 40.0, 78.0]),
        ];
        (0..w * h)
            .flat_map(|i| {
                let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
                let mut c = mix([44.0, 62.0, 150.0], [250.0, 160.0, 110.0], y * 1.9);
                c = mix(c, [40.0, 170.0, 190.0], (0.75 - ((x - 0.12).hypot(y * 0.6)) * 2.2).max(0.0));
                for (base, amp, freq, ink) in ridges {
                    let top: f32 = base + amp * ((x * freq).sin() + 0.5 * (x * freq * 2.3 + base * 9.0).sin());
                    if y > top {
                        c = mix(ink, [250.0, 160.0, 110.0], 0.25 * (1.0 - (y - top) * 6.0).max(0.0));
                    }
                }
                c.map(|v| v as u8)
            })
            .collect()
    }

    /// The whole frame, with this PC's own Dock, over a drawn landscape: stills of both styles, and
    /// every 60 Hz frame of two panels opening and folding.
    #[test]
    #[ignore = "draws this PC's own Dock (settings, open windows, icons) into AETHER_DISPLAY_PROOFS"]
    fn native_frame_proof() {
        use aether_types::{SurfaceStyle, ThemeName};
        use aether_ui::frost::{build, Fit, Picture};
        use aether_ui::overlay::popover::PanelPreview;
        use aether_ui::scene::{BitmapData, Cmd as Ui, Rect as UiRect};
        use windows::Win32::Foundation::RECT;
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let (w, h) = (1600u32, 900u32);
        let rgb = landscape(w, h);
        let screen = aether_ui::present::RectPx::new(0, 0, w as i32, h as i32);
        let sources = vec![build(&Picture { width: w, height: h, rgb: &rgb }, Fit::Fill, screen, screen, [0; 3]).unwrap()];
        let bgra: Vec<u8> = rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        let desktop = BitmapData { key: 1, width: w, height: h, bgra: bgra.into() };
        let work = RECT { left: 0, top: 32, right: w as i32, bottom: h as i32 };
        for (theme, style, name) in [
            (ThemeName::Hearth, SurfaceStyle::Oled, "oled"),
            (ThemeName::Hearth, SurfaceStyle::Glass, "glass"),
            (ThemeName::Snow, SurfaceStyle::Glass, "glass-light"),
        ] {
            let mut f = Fix::new().live(media_kind(true), "Winter Lights", 214.0, 0.0);
            f.files = crate::shelf::tests::sample_pill();
            f.cfg.theme = theme;
            f.cfg.bar_layout = BarLayoutConfig::workspace();
            f.cfg.appearance.surface_style = style;
            let tokens = DesignTokens::from_config(&f.cfg);
            if style == SurfaceStyle::Glass {
                aether_ui::frost::publish(sources.clone(), &tokens);
            } else {
                aether_ui::frost::clear();
            }
            let measure = |s: &str, font| gfx.measure(&tokens, s, crate::d2d::map_font(font)).ceil();
            f.island.files_w = files_width(3, &measure);
            let mut data = f.data();
            data.glow = &|_| 0.;
            data.win_key_active = false;
            data.measure = &measure;
            let live = BarLive {
                foreground: Some(Arc::new(ForegroundApp {
                    pid: 1, create_time: 0, exe: "explorer.exe".into(), display_name: "File Explorer".into(), aumid: None, is_game: false,
                })),
                ..BarLive::default()
            };
            let (dock, thick, tray) = crate::dock::tests::own_strip(&tokens, work, 96, Some(f.cfg.edge));
            let fx = BarFx { quick: Some(QuickActionKind::Lens), dock: Some((Side::Left, thick)), ..BarFx::default() };
            let bar = build_frame(&data, &fx, &live, &tokens, w as f32, 32., None);
            let mut base = vec![Ui::BitmapCover { rect: UiRect::new(0., 0., w as f32, h as f32), radius: 0., bitmap: desktop.clone() }];
            base.extend(crate::d2d::to_ui_cmds(&bar.canvas.cmds, &[]));
            base.push(Ui::PushTransform { cx: 0., cy: 0., scale: 1., dx: work.left as f32, dy: work.top as f32 });
            base.extend(dock);
            base.push(Ui::PopTransform);
            let base = aether_ui::frost::resolve(&base, (0, 0), 96).unwrap_or(base);
            let inner = RECT { left: work.left + thick as i32, ..work };
            let joint = |a: HitAction| {
                let r = hit(&bar.canvas, a);
                aether_ui::Joint {
                    from: RECT { left: r.x as i32, top: work.top, right: r.right() as i32, bottom: work.top },
                    side: Side::Top,
                    beside: Some(Side::Left),
                }
            };
            let secs = std::time::Duration::from_secs;
            let time = aether_audio::smtc::Timeline::new(secs(74), secs(228), false);
            let (media, mh) = crate::island::build_popover(&f.island.activity, None, Some(&time), &tokens, None);
            let (today, th) = crate::today::tests::sample(&tokens);
            let shot = |p: Option<&PanelPreview>, file: String| {
                let mut cmds = base.clone();
                cmds.extend(p.map(PanelPreview::cmds).unwrap_or_default());
                crate::d2d::review_scene(&gfx, &tokens, &cmds, (w as f32, h as f32), 96, &file);
            };
            let mut n = 0;
            let mut film = |p: Option<&PanelPreview>, frames: usize| {
                shot(p, format!("motion-{name}-{n:04}"));
                let dir = std::path::PathBuf::from(std::env::var_os("AETHER_DISPLAY_PROOFS").unwrap());
                for i in 1..frames {
                    std::fs::copy(dir.join(format!("motion-{name}-{n:04}.png")), dir.join(format!("motion-{name}-{:04}.png", n + i))).unwrap();
                }
                n += frames;
            };
            let (recent, rh) = crate::recent::tests::sample(&tokens);
            let (files, fh) = crate::shelf::tests::sample(&tokens);
            let tray = tray.unwrap_or(UiRect::new(3., 800., 32., 32.));
            let edge = work.left + thick as i32;
            let (top, end) = (work.top + tray.y as i32, work.top + tray.bottom() as i32);
            let beside_dock = aether_ui::Joint { from: RECT { left: edge, top, right: edge, bottom: end }, side: Side::Left, beside: Some(Side::Top) };
            for (tag, joint, size, content) in [
                ("media", joint(HitAction::IslandPrimary), (crate::island::MEDIA_W, mh), media.cmds),
                ("today", joint(CLOCK_ACTION), (crate::today::WIDTH, th), today),
                ("files", joint(HitAction::Files), (crate::shelf::WIDTH, fh), files),
                ("aim", joint(HitAction::Files), crate::shelf::AIM, crate::shelf::tests::aim_sample(&tokens)),
                ("recent", beside_dock, (crate::recent::WIDTH, rh), recent),
            ] {
                let mut p = PanelPreview::new(joint, (size.0 as i32, size.1 as i32), inner, tokens.clone(), content);
                if std::env::var_os("AETHER_FILM").is_none() {
                    while p.step(1. / 60.) {}
                    shot(Some(&p), format!("frame-{name}-{tag}"));
                    continue;
                }
                film(None, 24);
                film(Some(&p), 1);
                while p.step(1. / 60.) {
                    film(Some(&p), 1);
                }
                film(Some(&p), 55);
                p.fold();
                while p.step(1. / 60.) {
                    film(Some(&p), 1);
                }
            }
            shot(None, format!("frame-{name}-rest"));
        }
        aether_ui::frost::clear();
    }

    /// Native software-D2D renders of the bar (`AETHER_BAR_RENDER_DIR=<dir>` writes PNGs).
    #[test]
    fn native_render_keeps_negative_space_and_the_accent_mark() {
        use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
        use windows::Win32::Graphics::Direct2D::{ID2D1RenderTarget, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        use windows::Win32::Graphics::Gdi::*;
        use windows::Win32::Foundation::RECT;
        use windows::core::Interface;

        let Ok(gfx) = crate::d2d::Gfx::new() else { return };
        let out = std::env::var_os("AETHER_BAR_RENDER_DIR").map(std::path::PathBuf::from);
        for theme in [aether_types::ThemeName::Hearth, aether_types::ThemeName::PureOled, aether_types::ThemeName::Snow] {
            for (w, h, dpi) in [(1440.0f32, 32.0f32, 96u32), (1440.0, 32.0, 192)] {
                let mut f = Fix::new();
                f.cfg.theme = theme;
                f.cfg.bar_layout = BarLayoutConfig::default();
                let tokens = DesignTokens::from_config(&f.cfg);
                let pal = tokens.palette;
                let meas = |s: &str, font: Font| gfx.measure_with(&tokens, s, font);
                let only_clock = |a: HitAction| if a == CLOCK_ACTION { 1.0 } else { 0.0 };
                let data = BarData { glow: &only_clock, win_key_active: false, measure: &meas, ..f.data() };
                let hover_r = Rect::new(8.0, 0.0, 44.0, h);
                let fx = BarFx { backdrop: Some(Backdrop { rect: hover_r, alpha: 1.0, live: false }), ..BarFx::default() };
                let frame = build_frame(&data, &fx, &BarLive::default(), &tokens, w, h, None);
                let cmds = crate::d2d::to_ui_cmds(&frame.canvas.cmds, &[]);
                let s = dpi as f32 / 96.0;
                let (pw, ph) = ((w * s) as i32, (h * s) as i32);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: pw,
                        biHeight: -ph,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                // SAFETY: test-local memory DC + DIB, released before the next iteration.
                let px: Vec<u32> = unsafe {
                    let dc = CreateCompatibleDC(None);
                    let mut bits = std::ptr::null_mut();
                    let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
                    let old = SelectObject(dc, bmp.into());
                    let props = D2D1_RENDER_TARGET_PROPERTIES {
                        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                        dpiX: dpi as f32,
                        dpiY: dpi as f32,
                        ..Default::default()
                    };
                    let rt = gfx.ui().factory.CreateDCRenderTarget(&props).unwrap();
                    rt.BindDC(dc, &RECT { left: 0, top: 0, right: pw, bottom: ph }).unwrap();
                    let rt: ID2D1RenderTarget = rt.cast().unwrap();
                    aether_ui::gfx::render_cmds(gfx.ui(), &rt, &mut Default::default(), &tokens, pal.bar_bg | 0xFF, &cmds).unwrap();
                    let v = std::slice::from_raw_parts(bits as *const u32, (pw * ph) as usize).to_vec();
                    SelectObject(dc, old);
                    let _ = DeleteObject(bmp.into());
                    let _ = DeleteDC(dc);
                    v
                };
                let at = |x: f32, y: f32| px[((y * s) as i32 * pw + (x * s) as i32) as usize] & 0x00FF_FFFF;
                let rgb = |c: u32| c >> 8;
                let name = format!("{theme:?}@{dpi}");
                // Empty center-left space is exactly the bar fill.
                assert_eq!(at(w * 0.3, h * 0.5), rgb(pal.bar_bg), "{name}: negative space");
                let clock = frame.canvas.hits.iter().find(|(_, a)| *a == CLOCK_ACTION).map(|(r, _)| *r).expect("clock");
                let mark = at(clock.x + clock.w * 0.5, clock.bottom() - 1.0);
                let near = |a: u32, b: u32| (0..3).all(|k| (((a >> (k * 8)) & 0xFF) as i32 - ((b >> (k * 8)) & 0xFF) as i32).abs() <= 24);
                assert!(near(mark, rgb(pal.accent)), "{name}: accent mark {mark:06X} vs {:06X}", rgb(pal.accent));
                if let Some(dir) = &out {
                    let _ = std::fs::create_dir_all(dir);
                    let rgba: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 0xFF]).collect();
                    image::save_buffer(dir.join(format!("bar-{theme:?}-{dpi}.png")), &rgba, pw as u32, ph as u32, image::ColorType::Rgba8).unwrap();
                }
            }
        }
    }
}
