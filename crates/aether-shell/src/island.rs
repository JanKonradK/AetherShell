//! Dynamic Island state machine and spring animation driver for the AetherShell topbar.
//!
//! Resolves the highest-priority live activity into a borderless center capsule, tracks
//! transient notifications with a 4-second TTL, and drives morph width and hover springs that
//! sleep once settled. The bar draws the capsule only when no visible pill already shows the
//! activity (see `bar_ui::live_layout`). The capsule never carries inline buttons: clicking it
//! opens a level-2 popover with the activity's actions ([`toggle_popover`]).

use std::cell::RefCell;

use aether_types::{
    media_caps, DesignTokens, GameStatus, MediaCmd, NowPlaying, PlaybackStatus, PomodoroPhase, PomodoroSnapshot, SystemSnapshot, ThemeName, ThemePalette,
};
use aether_audio::smtc::Timeline;
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{ListRow, ListRowStyle};

use aether_ui::motion::{ContentSwap, Spring};

/// Island width settles at 0.05 DIP / 2 DIP/s: the invisible tail frames of an absolute epsilon
/// would each redraw the strip.
const WIDTH_EPS: (f32, f32) = (0.05, 2.0);

/// Priority-ordered activity rendered inside the center Dynamic Island.
#[derive(Debug, Clone, PartialEq)]
pub enum IslandKind {
    Transient { label: String, ok: bool },
    Pomodoro { label: String, remaining_secs: u32, progress: f32, is_break: bool, paused: bool },
    /// Something plays (or was paused a moment ago).
    Media { title: String, artist: String, art: Option<std::sync::Arc<[u8]>>, gen: u64, playing: bool },
    GameArmed { game: String },
    Idle,
}

/// Resolved snapshot of what the island currently displays.
#[derive(Debug, Clone, PartialEq)]
pub struct IslandActivity {
    pub kind: IslandKind,
    pub compact_label: String,
    pub accent: u32,
    pub can_expand: bool,
    pub pulse_on: bool,
}

/// Inputs needed each frame to compute `IslandActivity` and target spring geometry.
pub struct IslandInputs<'a> {
    pub snap: &'a SystemSnapshot,
    pub game: &'a GameStatus,
    pub pomo: &'a PomodoroSnapshot,
    pub toast: Option<(&'a str, bool)>,
    pub media: Option<&'a NowPlaying>,
    /// Width of the held files beside it, see [`crate::bar_ui::files_width`].
    pub files: f32,
}

/// Live spring animation state kept on `Bar` across frames.
pub struct IslandAnim {
    pub width: Spring,
    /// The held files' part of the pill.
    files: Spring,
    pub expand: Spring,
    /// Cross-fade between activities of different kinds (alpha + rise only).
    pub swap: ContentSwap,
    /// Outgoing label and accent while [`Self::swap`] runs.
    old: Option<(String, u32)>,
    pub state: IslandState,
}

impl Default for IslandAnim {
    fn default() -> Self {
        Self {
            width: Spring::morph(0.0).with_eps(WIDTH_EPS.0, WIDTH_EPS.1),
            files: Spring::morph(0.0).with_eps(WIDTH_EPS.0, WIDTH_EPS.1),
            expand: Spring::snappy(0.0),
            swap: ContentSwap::default(),
            old: None,
            state: IslandState::default(),
        }
    }
}

/// The outgoing island content during a swap.
#[derive(Debug, Clone, PartialEq)]
pub struct SwapOld {
    pub label: String,
    pub accent: u32,
    /// `ContentSwap::alpha_old`.
    pub alpha: f32,
}

/// Pure visual values passed to `bar_ui::build`.
#[derive(Debug, Clone)]
pub struct IslandState {
    pub width: f32,
    /// Width of the held files' part, in front of [`Self::width`].
    pub files_w: f32,
    pub expand: f32,
    pub activity: IslandActivity,
    /// Outgoing content while a swap runs.
    pub swap_old: Option<SwapOld>,
    /// Incoming content alpha (`1.0` at rest).
    pub alpha_new: f32,
    /// Incoming content downward offset in DIPs (`0.0` at rest).
    pub rise: f32,
    /// The width is morphing: draw the capsule with live rounded-rect geometry.
    pub live: bool,
}

impl Default for IslandState {
    fn default() -> Self {
        Self {
            width: 0.0,
            files_w: 0.0,
            expand: 0.0,
            swap_old: None,
            alpha_new: 1.0,
            rise: 0.0,
            live: false,
            activity: IslandActivity {
                kind: IslandKind::Idle,
                compact_label: String::new(),
                accent: ThemeName::default().palette().accent,
                can_expand: false,
                pulse_on: false,
            },
        }
    }
}

/// Resolves the highest-priority live activity using palette colors. `_lux` is ignored: v5 has no
/// decorative second accent, so every state bar uses `pal.accent` or a semantic color.
pub fn resolve(inp: &IslandInputs<'_>, pal: &ThemePalette, _lux: u32) -> IslandActivity {
    // 1. Transient confirmation notice (snapshot copied, Win-key toggled).
    if let Some((msg, ok)) = inp.toast {
        let trimmed = msg.trim();
        if !trimmed.is_empty() {
            return IslandActivity {
                kind: IslandKind::Transient { label: trimmed.to_string(), ok },
                compact_label: truncate_chars(trimmed, 26),
                accent: if ok { pal.ok } else { pal.warn },
                can_expand: false,
                pulse_on: false,
            };
        }
    }

    // 2. Active or paused Pomodoro / break session.
    if inp.pomo.phase != PomodoroPhase::Idle {
        let paused = !inp.pomo.running;
        let mins = inp.pomo.remaining_secs / 60;
        let secs = inp.pomo.remaining_secs % 60;
        let is_break = inp.pomo.phase == PomodoroPhase::Break;
        let tag = if paused { "Paused" } else if is_break { "Break" } else { "Focus" };
        let pct = if inp.pomo.total_secs > 0 {
            1.0 - (inp.pomo.remaining_secs as f32 / inp.pomo.total_secs as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        return IslandActivity {
            kind: IslandKind::Pomodoro {
                label: tag.into(),
                remaining_secs: inp.pomo.remaining_secs,
                progress: pct,
                is_break,
                paused,
            },
            compact_label: format!("{tag} {mins:02}:{secs:02}"),
            accent: if is_break { pal.ok } else { pal.accent },
            can_expand: true,
            pulse_on: false,
        };
    }

    // 3. Music or video.
    if let Some(np) = inp.media.filter(|m| !m.title.trim().is_empty()) {
        let title = truncate_chars(np.title.trim(), 30);
        return IslandActivity {
            compact_label: title.clone(),
            kind: IslandKind::Media {
                title,
                artist: truncate_chars(np.artist.trim(), 24),
                art: np.art.clone(),
                gen: np.gen,
                playing: np.status == PlaybackStatus::Playing,
            },
            accent: pal.accent,
            can_expand: true,
            pulse_on: false,
        };
    }

    // 4. Game detected.
    if let Some(game) = inp.game.active_game.as_deref().filter(|s| !s.is_empty()) {
        let name = crate::bar_ui::game_label(game).to_string();
        return IslandActivity {
            kind: IslandKind::GameArmed { game: name.clone() },
            compact_label: name,
            accent: pal.accent,
            can_expand: true,
            pulse_on: false,
        };
    }

    // 5. Quiet idle jewel capsule.
    let accent = if inp.snap.cpu.usage_pct >= 85.0 { pal.warn } else { pal.accent };
    IslandActivity {
        kind: IslandKind::Idle,
        compact_label: String::new(),
        accent,
        can_expand: false,
        pulse_on: false,
    }
}

impl IslandAnim {
    /// Updates targets from `inp` and steps springs; returns `true` ONLY while springs move.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        inp: &IslandInputs<'_>,
        pal: &ThemePalette,
        lux: u32,
        measure: &dyn Fn(&str, crate::scene::Font) -> f32,
        dt: f32,
        hover_expand: bool,
        animations_on: bool,
    ) -> bool {
        let act = resolve(inp, pal, lux);
        let want_expand = hover_expand && act.can_expand;

        let compact_w = if let IslandKind::Media { title, artist, .. } = &act.kind {
            let tw = measure(title, crate::scene::Font::UiBold).ceil();
            let aw = if artist.is_empty() { 0.0 } else { measure(artist, crate::scene::Font::Small).ceil() + 7.0 };
            // Cover and paddings, title, artist; a long artist gives way before the title does.
            (tw + aw + 40.0).clamp(96.0, 320.0)
        } else if act.compact_label.is_empty() {
            0.0
        } else {
            let tw = measure(&act.compact_label, crate::scene::Font::Mono).ceil();
            (tw + 38.0).clamp(124.0, 270.0)
        };
        // Actions live in the island popover, so hover never grows the capsule.
        let target_w = compact_w;
        let target_expand = if want_expand { 1.0 } else { 0.0 };

        self.width.set(target_w);
        self.files.set(inp.files);
        self.expand.set(target_expand);

        // A different kind of activity cross-fades; ticking values of the same kind never do.
        let prev = &self.state.activity;
        let kind_changed = std::mem::discriminant(&prev.kind) != std::mem::discriminant(&act.kind);
        let both_live = !matches!(prev.kind, IslandKind::Idle) && !matches!(act.kind, IslandKind::Idle);
        self.swap.set_animate(animations_on);
        if kind_changed && both_live && animations_on {
            self.old = Some((prev.compact_label.clone(), prev.accent));
            self.swap.begin(Vec::new());
        }

        let moving = if animations_on {
            self.width.step(dt) | self.files.step(dt) | self.expand.step(dt) | self.swap.step(dt)
        } else {
            self.width.snap(target_w);
            self.files.snap(inp.files);
            self.expand.snap(target_expand);
            self.swap.step(0.0);
            false
        };
        let swapping = self.swap.is_moving();
        if !swapping {
            self.old = None;
        }
        let swap_old = self
            .old
            .as_ref()
            .filter(|_| swapping && self.swap.alpha_old() > 0.0)
            .map(|(label, accent)| SwapOld { label: label.clone(), accent: *accent, alpha: self.swap.alpha_old() });

        self.state = IslandState {
            width: self.width.value(),
            files_w: self.files.value(),
            expand: self.expand.value(),
            activity: act,
            swap_old,
            alpha_new: if swapping { self.swap.alpha_new() } else { 1.0 },
            rise: if swapping { self.swap.rise() } else { 0.0 },
            live: !self.width.settled() || !self.files.settled(),
        };
        moving
    }

    /// Whether any island motion still runs.
    pub fn is_moving(&self) -> bool {
        !self.width.settled() || !self.files.settled() || !self.expand.settled() || self.swap.is_moving()
    }
}

// ---- Island action popover ------------------------------------------------------------------

/// One action offered by the island popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandAction {
    PauseResume,
    ResetTimer,
    OpenGaming,
    Media(MediaCmd),
    StartFocus,
    OpenSound,
}

/// Popover width in DIPs.
pub const POPOVER_W: f32 = 280.0;
/// Width with a cover and transport controls.
pub const MEDIA_W: f32 = 340.0;

/// How long a paused player keeps its capsule, so it can be resumed from where it was.
pub const PAUSED_LINGER: std::time::Duration = std::time::Duration::from_secs(60);

/// The player worth a capsule: playing now, or paused within [`PAUSED_LINGER`].
pub fn live_media<'a>(np: Option<&'a NowPlaying>, last_playing: &mut Option<std::time::Instant>, now: std::time::Instant) -> Option<&'a NowPlaying> {
    let np = np?;
    if np.status == PlaybackStatus::Playing {
        *last_playing = Some(now);
        return Some(np);
    }
    (np.status == PlaybackStatus::Paused && last_playing.is_some_and(|t| now.saturating_duration_since(t) < PAUSED_LINGER)).then_some(np)
}

/// Sentence-case actions for `kind`; empty when the activity has nothing to act on.
pub fn actions(kind: &IslandKind) -> Vec<(&'static str, IslandAction)> {
    match kind {
        IslandKind::Pomodoro { paused, .. } => {
            vec![(if *paused { "Resume" } else { "Pause" }, IslandAction::PauseResume), ("Reset", IslandAction::ResetTimer)]
        }
        IslandKind::GameArmed { .. } => vec![("Open Gaming", IslandAction::OpenGaming)],
        IslandKind::Media { .. } => vec![("Start focus timer", IslandAction::StartFocus), ("Sound output", IslandAction::OpenSound)],
        IslandKind::Transient { .. } | IslandKind::Idle => Vec::new(),
    }
}

/// Popover width for an activity.
pub fn popover_w(kind: &IslandKind) -> f32 {
    if matches!(kind, IslandKind::Media { .. }) { MEDIA_W } else { POPOVER_W }
}

/// Now playing: a large cover, title over artist, then transport controls. Returns its bottom.
fn media_header(c: &mut Canvas<IslandAction>, act: &IslandActivity, np: Option<&NowPlaying>, pad: f32) -> f32 {
    use aether_ui::widgets::{Button, ButtonStyle};
    let IslandKind::Media { title, artist, art, gen, playing } = &act.kind else { return pad };
    let (text, muted, group) = (c.pal.text, c.pal.muted, c.pal.pill_bg);
    let side = 84.0;
    let cover = Rect::new(pad, pad, side, side);
    let px = aether_audio::smtc::ART_PX;
    match art.as_ref().filter(|a| a.len() >= (px * px * 4) as usize) {
        Some(bgra) => c.bitmap_cover(cover, 12.0, aether_ui::scene::BitmapData { key: gen ^ 0xBA2, width: px, height: px, bgra: bgra.clone() }),
        None => {
            c.fill(cover, 12.0, group);
            c.text(cover, "\u{E8D6}", FontRole::Icon, muted, Align::Center);
        }
    }
    // The capsule shortens names; the panel shows as much as fits.
    let (title, artist) = np.map_or((title.as_str(), artist.as_str()), |n| (n.title.trim(), n.artist.trim()));
    let x = cover.right() + 16.0;
    let w = MEDIA_W - pad - x;
    c.text(Rect::new(x, pad, w, 22.0), title, FontRole::BodyBold, text, Align::Left);
    c.text(Rect::new(x, pad + 22.0, w, 18.0), artist, FontRole::Small, muted, Align::Left);
    let caps = np.map_or(u8::MAX, |n| n.caps);
    let glyph = if *playing { "\u{E769}" } else { "\u{E768}" };
    let keys = [
        ("\u{E892}", MediaCmd::Prev, media_caps::PREV),
        (glyph, MediaCmd::PlayPause, media_caps::PLAY_PAUSE),
        ("\u{E893}", MediaCmd::Next, media_caps::NEXT),
    ];
    for (i, (glyph, cmd, cap)) in keys.into_iter().enumerate() {
        let r = Rect::new(x - 8.0 + i as f32 * 44.0, cover.bottom() - 36.0, 40.0, 36.0);
        Button::new("", ButtonStyle::Ghost).icon(glyph).draw(c, r, (caps & cap == cap).then_some(IslandAction::Media(cmd)));
    }
    cover.bottom() + 16.0
}

/// `m:ss`, or `h:mm:ss` from an hour on.
fn clock(d: std::time::Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Elapsed time, a progress line and the length. Returns its bottom.
fn progress(c: &mut Canvas<IslandAction>, t: &Timeline, x: f32, y: f32, w: f32) -> f32 {
    let (muted, track, ink) = (c.pal.muted, c.pal.pill_hover, c.pal.accent);
    let (at, h, label) = (t.position(), 16.0, if t.length.as_secs() >= 3600 { 52.0 } else { 36.0 });
    c.text(Rect::new(x, y, label, h), clock(at), FontRole::Small, muted, Align::Left);
    c.text(Rect::new(x + w - label, y, label, h), clock(t.length), FontRole::Small, muted, Align::Right);
    let line = Rect::new(x + label + 4.0, y + (h - 4.0) * 0.5, w - 2.0 * label - 8.0, 4.0);
    c.fill(line, 1.6, track);
    let done = (at.as_secs_f32() / t.length.as_secs_f32().max(1.0)).clamp(0.0, 1.0);
    c.fill(Rect { w: line.w * done, ..line }, 1.6, ink);
    y + h
}

/// Island popover content: the live label, then one row per action. Pure.
pub fn build_popover(act: &IslandActivity, np: Option<&NowPlaying>, time: Option<&Timeline>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<IslandAction>, f32) {
    let mut c: Canvas<IslandAction> = Canvas::new(tokens.clone(), mouse);
    let (pad, iw) = (16.0, popover_w(&act.kind) - 32.0);
    let text = c.pal.text;
    let y = if matches!(act.kind, IslandKind::Media { .. }) {
        let y = media_header(&mut c, act, np, pad);
        time.map_or(y, |t| progress(&mut c, t, pad, y - 4.0, iw) + 12.0)
    } else {
        // 3 DIP state bar: the same color as the capsule's, never a decorative stroke.
        c.fill(Rect::new(pad, pad + 8.0, 3.0, 20.0), 1.0, act.accent);
        c.text(Rect::new(pad + 12.0, pad, iw - 12.0, 36.0), act.compact_label.as_str(), FontRole::Body, text, Align::Left);
        pad + 36.0 + 8.0
    };
    let list = actions(&act.kind);
    let row_h = 44.0;
    let g = Rect::new(pad, y, iw, row_h * list.len() as f32);
    let fill = c.pal.pill_bg;
    c.fill(g, 12.0, fill);
    for (i, (label, a)) in list.iter().enumerate() {
        let row = ListRow { label, ..Default::default() };
        let style = ListRowStyle { separator: i + 1 < list.len(), ..Default::default() };
        row.draw(&mut c, Rect::new(pad, y + row_h * i as f32, iw, row_h), style, Some(*a));
    }
    (c, (g.bottom() + pad).ceil())
}

#[derive(Default)]
struct PopState {
    pop: Option<crate::control_center::pop::Pop<IslandAction>>,
    /// Player shown by an open media panel, newer than the bar's last painted activity.
    media: Option<NowPlaying>,
    /// The 1 Hz tick of a playing track's progress is armed.
    ticking: bool,
}

thread_local! {
    static POP: RefCell<PopState> = RefCell::new(PopState::default());
}

fn with_pop<R>(f: impl FnOnce(&mut PopState) -> R) -> Option<R> {
    POP.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

/// Current activity from the bar (`None` when the bar is busy).
fn live_activity() -> Option<IslandActivity> {
    crate::app::with_app(|a| a.bar.shared.island.state.activity.clone())
}

/// `HitAction::IslandPrimary`: opens (or closes) the island's action popover below the capsule.
/// Returns `false` for activities without actions, which the caller sends to their hub tab.
pub fn toggle_popover() -> bool {
    use crate::control_center::pop;
    if with_pop(|s| s.pop.as_ref().is_some_and(|p| p.is_visible())).unwrap_or(false) {
        hide_popover();
        return true;
    }
    let Some(act) = live_activity() else { return false };
    if actions(&act.kind).is_empty() {
        return false;
    }
    let anchor = crate::app::live_island_anchor().map_or_else(|| pop::bar_anchor(|a| *a == crate::bar_ui::HitAction::IslandPrimary), |a| a.popover());
    pop::hide_all_except("island");
    with_pop(|s| s.media = None);
    with_pop(|s| s.pop.get_or_insert_with(|| pop::Pop::new(pop::MSG_ISLAND)).show(anchor));
    render_popover();
    true
}

pub fn hide_popover() {
    with_pop(|s| {
        if let Some(p) = s.pop.as_mut() {
            p.hide();
        }
    });
    sync_tick(false);
}

/// 1 Hz tick of the progress line on the popover owner window.
pub const TICK_TIMER: usize = 0x7C;

/// Arms / disarms the tick; it stops while the session is locked.
fn sync_tick(want: bool) {
    if with_pop(|s| std::mem::replace(&mut s.ticking, want) == want).unwrap_or(true) {
        return;
    }
    let Some(owner) = crate::control_center::pop::owner() else { return };
    if want {
        crate::frame::arm_timer(owner, TICK_TIMER, 1000, None);
    } else {
        crate::frame::disarm_timer(owner, TICK_TIMER);
    }
}

pub fn tick() {
    refresh();
}

/// Drops the island popover state before OLE / COM teardown on process exit.
pub fn teardown() {
    sync_tick(false);
    with_pop(|s| *s = PopState::default());
}

fn render_popover() {
    let Some(act) = live_activity() else { return };
    // The activity ended while its panel was open: nothing left to act on.
    if actions(&act.kind).is_empty() {
        return hide_popover();
    }
    let np = with_pop(|s| s.media.clone()).flatten().or_else(|| crate::app::shared().control.lock().now_playing.clone());
    let act = match (&act.kind, &np) {
        (IslandKind::Media { .. }, Some(n)) => IslandActivity {
            kind: IslandKind::Media {
                title: n.title.trim().into(),
                artist: n.artist.trim().into(),
                art: n.art.clone(),
                gen: n.gen,
                playing: n.status == PlaybackStatus::Playing,
            },
            ..act
        },
        _ => act,
    };
    let tokens = crate::control_center::pop::tokens();
    let playing = matches!(act.kind, IslandKind::Media { playing: true, .. });
    let time = aether_audio::smtc::timeline().filter(|_| matches!(act.kind, IslandKind::Media { .. }));
    sync_tick(playing && time.is_some());
    with_pop(|s| {
        let Some(p) = s.pop.as_mut().filter(|p| p.is_visible()) else { return };
        let (canvas, h) = build_popover(&act, np.as_ref(), time.as_ref(), &tokens, p.mouse);
        p.present(&tokens, canvas, (popover_w(&act.kind), h));
    });
}

/// The player changed (`WM_APP_NET`): the bar takes the new activity on its next paint, so an open
/// panel follows from the player itself.
pub fn media_changed() {
    let np = crate::app::shared().control.lock().now_playing.clone();
    with_pop(|s| s.media = np);
    refresh();
}

/// Redraws an open popover (track change, pause).
fn refresh() {
    if with_pop(|s| s.pop.as_ref().is_some_and(|p| p.is_visible())).unwrap_or(false) {
        render_popover();
    }
}

/// Drains popover input (posted to the shared popover owner window).
pub fn pump_popover() {
    use crate::control_center::pop::Input;
    let Some(inputs) = with_pop(|s| s.pop.as_mut().map(|p| p.inputs())).flatten() else { return };
    let mut redraw = false;
    let mut run = None;
    for ev in inputs {
        match ev {
            Input::Move(x, y) => {
                redraw |= with_pop(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    before != p.hit_at_mouse().map(|(r, _)| r)
                })
                .unwrap_or(false);
            }
            Input::Leave => redraw |= with_pop(|s| s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some())).unwrap_or(false),
            Input::Up(x, y) => run = with_pop(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten(),
            Input::Dismissed => return sync_tick(false),
            _ => {}
        }
    }
    if let Some(IslandAction::Media(cmd)) = run {
        // Transport keeps the panel open; the player reports back through `refresh`.
        crate::app::media_command(cmd);
    } else if let Some(a) = run {
        hide_popover();
        run_action(a);
    } else if redraw {
        render_popover();
    }
}

/// The bar action an island action shares (one code path with the bar's own pills).
pub fn bar_equivalent(a: IslandAction) -> Option<crate::bar_ui::HitAction> {
    use crate::bar_ui::HitAction;
    Some(match a {
        IslandAction::PauseResume => HitAction::PauseResume,
        IslandAction::ResetTimer => HitAction::ResetTimer,
        _ => return None,
    })
}

fn run_action(a: IslandAction) {
    use aether_types::HubTab;
    if let Some(hit) = bar_equivalent(a) {
        return crate::app::bar_action(hit);
    }
    match a {
        IslandAction::OpenGaming => crate::app::open_hub_tab(HubTab::Gaming),
        IslandAction::OpenSound => crate::app::open_hub_tab(HubTab::Audio),
        IslandAction::StartFocus => crate::app::start_focus(),
        _ => {}
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 1 {
        let mut out: String = collected.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::ThemeName;

    fn inputs<'a>(snap: &'a SystemSnapshot, game: &'a GameStatus, pomo: &'a PomodoroSnapshot) -> IslandInputs<'a> {
        IslandInputs { snap, game, pomo, toast: None, media: None, files: 0.0 }
    }

    #[test]
    fn priority_toast_then_pomodoro_then_game() {
        let pal = ThemeName::Tourbillon.palette();
        let snap = SystemSnapshot::default();
        let game = GameStatus { active_game: Some("GenshinImpact.exe".into()), ..Default::default() };
        let pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, running: true, remaining_secs: 600, total_secs: 1500 };
        let mut inp = inputs(&snap, &game, &pomo);
        assert!(matches!(resolve(&inp, &pal, pal.accent).kind, IslandKind::Pomodoro { .. }));
        inp.toast = Some(("Copied", true));
        assert!(matches!(resolve(&inp, &pal, pal.accent).kind, IslandKind::Transient { ok: true, .. }));
        let idle = PomodoroSnapshot::default();
        let act = resolve(&inputs(&snap, &game, &idle), &pal, pal.accent);
        assert!(matches!(act.kind, IslandKind::GameArmed { .. }));
        assert_eq!(act.compact_label, "Genshin");
    }

    #[test]
    fn spring_animation_settles_and_sleeps() {
        let pal = ThemeName::Tourbillon.palette();
        let snap = SystemSnapshot::default();
        let game = GameStatus { active_game: Some("StarRail.exe".into()), ..Default::default() };
        let pomo = PomodoroSnapshot::default();
        let inp = inputs(&snap, &game, &pomo);
        let measure = |s: &str, _: crate::scene::Font| s.chars().count() as f32 * 7.0;

        let mut anim = IslandAnim::default();
        let mut animating = true;
        for _ in 0..240 {
            animating = anim.step(&inp, &pal, pal.accent, &measure, 1.0 / 60.0, false, true);
            if !animating {
                break;
            }
        }
        assert!(!animating, "island spring should settle cleanly");
        assert!(anim.state.width >= 124.0);
    }

    #[test]
    fn default_accent_is_a_palette_token_and_hover_never_grows_the_capsule() {
        assert_eq!(IslandState::default().activity.accent, ThemeName::default().palette().accent);
        let pal = ThemeName::Slate.palette();
        let snap = SystemSnapshot::default();
        let game = GameStatus::default();
        let pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, running: true, remaining_secs: 60, total_secs: 120 };
        let inp = inputs(&snap, &game, &pomo);
        let measure = |s: &str, _: crate::scene::Font| s.chars().count() as f32 * 7.0;
        let (mut a, mut b) = (IslandAnim::default(), IslandAnim::default());
        a.step(&inp, &pal, 0, &measure, 0.0, false, false);
        b.step(&inp, &pal, 0, &measure, 0.0, true, false);
        assert_eq!(a.state.width, b.state.width, "no inline action area");
        assert_eq!(resolve(&inp, &pal, 0x1234_56FF).accent, pal.accent);
    }

    #[test]
    fn island_popover_lists_sentence_case_actions_on_a_borderless_group() {
        let tokens = DesignTokens::from_config(&aether_types::Config::default());
        let pomo = IslandKind::Pomodoro { label: "Focus".into(), remaining_secs: 600, progress: 0.5, is_break: false, paused: false };
        assert_eq!(actions(&pomo).len(), 2);
        assert!(actions(&IslandKind::Idle).is_empty());
        assert_eq!(actions(&IslandKind::GameArmed { game: "ZZZ".into() }), vec![("Open Gaming", IslandAction::OpenGaming)]);
        let act = IslandActivity { kind: pomo, compact_label: "Focus 10:00".into(), accent: tokens.palette.accent, can_expand: true, pulse_on: false };
        let (c, h) = build_popover(&act, None, None, &tokens, None);
        assert_eq!(c.hits.len(), 2);
        assert!(h > 100.0);
        assert!(!c.cmds.iter().any(|k| matches!(k, aether_ui::scene::Cmd::StrokeRect { .. })));
        for (label, _) in actions(&act.kind) {
            assert!(!label.chars().filter(|c| c.is_alphabetic()).all(char::is_uppercase), "{label}");
        }
    }

    #[test]
    fn labels_use_sentence_case() {
        let pal = ThemeName::Tourbillon.palette();
        let snap = SystemSnapshot::default();
        let label = |game: GameStatus, pomo: PomodoroSnapshot| resolve(&inputs(&snap, &game, &pomo), &pal, pal.accent).compact_label;
        let genshin = || GameStatus { active_game: Some("GenshinImpact.exe".into()), ..Default::default() };
        let idle = PomodoroSnapshot::default;
        assert_eq!(label(genshin(), idle()), "Genshin");
        assert_eq!(label(GameStatus::default(), idle()), "");
        let pomo = |phase, running| PomodoroSnapshot { phase, running, remaining_secs: 600, total_secs: 1500 };
        assert_eq!(label(GameStatus::default(), pomo(PomodoroPhase::Focus, true)), "Focus 10:00");
        assert_eq!(label(GameStatus::default(), pomo(PomodoroPhase::Break, true)), "Break 10:00");
        assert_eq!(label(genshin(), pomo(PomodoroPhase::Focus, false)), "Paused 10:00");
    }
}
