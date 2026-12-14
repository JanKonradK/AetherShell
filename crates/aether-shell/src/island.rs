//! Dynamic Island state machine and spring animation driver for the AetherShell topbar.
//!
//! Resolves the highest-priority live activity into a borderless center capsule, tracks
//! transient notifications with a 4-second TTL, and drives morph width and hover springs that
//! sleep once settled. The bar draws the capsule only when no visible pill already shows the
//! activity (see `bar_ui::live_layout`). The capsule never carries inline buttons: clicking it
//! opens a level-2 popover with the activity's actions ([`toggle_popover`]).

use std::cell::RefCell;

use aether_types::{
    DesignTokens, GameStatus, ObsSnapshot, PomodoroPhase, PomodoroSnapshot, ScheduleSnapshot, SystemSnapshot,
    ThemeName, ThemePalette,
};
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{ListRow, ListRowStyle};

use aether_ui::motion::{ContentSwap, Spring};

/// Island width settles at 0.05 DIP / 2 DIP/s: the invisible tail frames of an absolute epsilon
/// would each redraw the strip.
const WIDTH_EPS: (f32, f32) = (0.05, 2.0);

/// Priority-ordered activity rendered inside the center Dynamic Island.
#[derive(Debug, Clone, PartialEq)]
pub enum IslandKind {
    Alert { label: String, critical: bool },
    Recording { timecode: String, scene: String, streaming: bool },
    Transient { label: String, ok: bool },
    ImminentShift { title: String, mins_left: i64, in_progress: bool },
    Pomodoro { label: String, remaining_secs: u32, progress: f32, is_break: bool, paused: bool },
    GameArmed { game: String, replay_armed: bool, overlay_on: bool },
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
    pub obs: &'a ObsSnapshot,
    pub pomo: &'a PomodoroSnapshot,
    pub schedule: &'a ScheduleSnapshot,
    pub overlay_on: bool,
    pub toast: Option<(&'a str, bool)>,
    pub now: i64,
}

/// Live spring animation state kept on `Bar` across frames.
pub struct IslandAnim {
    pub width: Spring,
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
    // 1. Critical alert (OBS error banner when OBS is running).
    if let Some(err) = inp.obs.ws_error.as_deref().filter(|e| !e.is_empty() && inp.obs.running) {
        return IslandActivity {
            kind: IslandKind::Alert { label: truncate_chars(err, 22), critical: true },
            compact_label: format!("OBS: {}", truncate_chars(err, 18)),
            accent: pal.crit,
            can_expand: true,
            pulse_on: true,
        };
    }

    // 2. Active OBS recording or stream.
    if inp.obs.recording || inp.obs.streaming {
        let full = inp.obs.record_timecode.split('.').next().unwrap_or("").trim();
        // `00:04:12` reads as `04:12`; hours stay once they count.
        let tc = match full.strip_prefix("00:") {
            Some(rest) if full.len() == 8 => rest.to_string(),
            _ => full.to_string(),
        };
        let tag = if inp.obs.recording && inp.obs.streaming {
            "Live · Rec"
        } else if inp.obs.recording {
            "Rec"
        } else {
            "Live"
        };
        let label = if tc.is_empty() { tag.into() } else { format!("{tag} {tc}") };
        return IslandActivity {
            kind: IslandKind::Recording {
                timecode: tc,
                scene: inp.obs.current_scene.clone(),
                streaming: inp.obs.streaming,
            },
            compact_label: label,
            accent: pal.crit,
            can_expand: true,
            pulse_on: true,
        };
    }

    // 3. Transient confirmation notice (replay saved, snapshot copied, Win-key toggled).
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

    // 4. Imminent shift / meeting (starting within 15m or finishing within 10m).
    if let Some(ev) = inp.schedule.next_event.as_ref().or(inp.schedule.current_event.as_ref()) {
        if !ev.all_day {
            let until_start = ev.start_epoch - inp.now;
            let until_end = ev.end_epoch - inp.now;
            if (0..=900).contains(&until_start) {
                let mins = (until_start + 59) / 60;
                let title = truncate_chars(&ev.title, 18);
                return IslandActivity {
                    kind: IslandKind::ImminentShift { title: title.clone(), mins_left: mins, in_progress: false },
                    compact_label: format!("In {mins}m · {title}"),
                    accent: pal.warn,
                    can_expand: false,
                    pulse_on: false,
                };
            } else if until_start < 0 && (0..=600).contains(&until_end) {
                let mins = (until_end + 59) / 60;
                let title = truncate_chars(&ev.title, 16);
                return IslandActivity {
                    kind: IslandKind::ImminentShift { title: title.clone(), mins_left: mins, in_progress: true },
                    compact_label: format!("{title} · {mins}m left"),
                    accent: pal.accent,
                    can_expand: false,
                    pulse_on: false,
                };
            }
        }
    }

    // 5. Active or paused Pomodoro / break session.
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

    // 6. Game detected or OBS Replay Buffer armed.
    if inp.game.active_game.is_some() || inp.obs.replay_active {
        let name = inp
            .game
            .active_game
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| crate::bar_ui::game_label(s).to_string())
            .unwrap_or_else(|| "Replay".into());
        let suffix = if inp.obs.replay_active && inp.game.active_game.is_some() { " · Replay" } else { "" };
        return IslandActivity {
            kind: IslandKind::GameArmed {
                game: name.clone(),
                replay_armed: inp.obs.replay_active,
                overlay_on: inp.overlay_on,
            },
            compact_label: format!("{name}{suffix}"),
            accent: if inp.obs.replay_active { pal.ok } else { pal.accent },
            can_expand: true,
            pulse_on: false,
        };
    }

    // 7. Quiet idle jewel capsule.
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
    /// Recording breathes through `bar_ui::RecPulse` (alpha only), never through this spring.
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

        let compact_w = if act.compact_label.is_empty() {
            0.0
        } else {
            let tw = measure(&act.compact_label, crate::scene::Font::Mono).ceil();
            (tw + 38.0).clamp(124.0, 270.0)
        };
        // Actions live in the island popover, so hover never grows the capsule.
        let target_w = compact_w;
        let target_expand = if want_expand { 1.0 } else { 0.0 };

        self.width.set(target_w);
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
            self.width.step(dt) | self.expand.step(dt) | self.swap.step(dt)
        } else {
            self.width.snap(target_w);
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
            expand: self.expand.value(),
            activity: act,
            swap_old,
            alpha_new: if swapping { self.swap.alpha_new() } else { 1.0 },
            rise: if swapping { self.swap.rise() } else { 0.0 },
            live: !self.width.settled(),
        };
        moving
    }

    /// Whether any island motion still runs.
    pub fn is_moving(&self) -> bool {
        !self.width.settled() || !self.expand.settled() || self.swap.is_moving()
    }
}

// ---- Island action popover ------------------------------------------------------------------

/// One action offered by the island popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandAction {
    StopRecording,
    SaveReplay,
    Overlay,
    PauseResume,
    ResetTimer,
    OpenObs,
    OpenGaming,
    OpenSchedule,
}

/// Popover width in DIPs.
pub const POPOVER_W: f32 = 280.0;

/// Sentence-case actions for `kind`; empty when the activity has nothing to act on.
pub fn actions(kind: &IslandKind, overlay_on: bool) -> Vec<(&'static str, IslandAction)> {
    let overlay = if overlay_on { "Hide overlay" } else { "Show overlay" };
    match kind {
        IslandKind::Recording { .. } => {
            vec![("Stop recording", IslandAction::StopRecording), ("Save replay", IslandAction::SaveReplay), (overlay, IslandAction::Overlay)]
        }
        IslandKind::Pomodoro { paused, .. } => {
            vec![(if *paused { "Resume" } else { "Pause" }, IslandAction::PauseResume), ("Reset", IslandAction::ResetTimer)]
        }
        IslandKind::GameArmed { replay_armed, .. } => {
            let mut v = Vec::new();
            if *replay_armed {
                v.push(("Save clip", IslandAction::SaveReplay));
            }
            v.push((overlay, IslandAction::Overlay));
            v.push(("Open Gaming", IslandAction::OpenGaming));
            v
        }
        IslandKind::Alert { .. } => vec![("Open OBS", IslandAction::OpenObs)],
        IslandKind::ImminentShift { .. } => vec![("Open schedule", IslandAction::OpenSchedule)],
        IslandKind::Transient { .. } | IslandKind::Idle => Vec::new(),
    }
}

/// Island popover content: the live label, then one row per action. Pure.
pub fn build_popover(act: &IslandActivity, overlay_on: bool, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<IslandAction>, f32) {
    let mut c: Canvas<IslandAction> = Canvas::new(tokens.clone(), mouse);
    let (pad, iw) = (16.0, POPOVER_W - 32.0);
    let text = c.pal.text;
    // 3 DIP state bar: the same color as the capsule's, never a decorative stroke.
    c.fill(Rect::new(pad, pad + 8.0, 3.0, 20.0), 1.0, act.accent);
    c.text(Rect::new(pad + 12.0, pad, iw - 12.0, 36.0), act.compact_label.as_str(), FontRole::Body, text, Align::Left);
    let list = actions(&act.kind, overlay_on);
    let y = pad + 36.0 + 8.0;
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
}

thread_local! {
    static POP: RefCell<PopState> = RefCell::new(PopState::default());
}

fn with_pop<R>(f: impl FnOnce(&mut PopState) -> R) -> Option<R> {
    POP.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

/// Current activity and overlay state from the bar (`None` when the bar is busy).
fn live_activity() -> Option<(IslandActivity, bool)> {
    let overlay = crate::app::config().obs.overlay_enabled || crate::app::shared().obs.lock().input_overlay_visible;
    crate::app::with_app(|a| (a.bar.shared.island.state.activity.clone(), overlay))
}

/// `HitAction::IslandPrimary`: opens (or closes) the island's action popover below the capsule.
/// Returns `false` for activities without actions, which the caller sends to their hub tab.
pub fn toggle_popover() -> bool {
    use crate::control_center::pop;
    if with_pop(|s| s.pop.as_ref().is_some_and(|p| p.is_visible())).unwrap_or(false) {
        hide_popover();
        return true;
    }
    let Some((act, overlay)) = live_activity() else { return false };
    if actions(&act.kind, overlay).is_empty() {
        return false;
    }
    let anchor = crate::app::live_island_anchor().map_or_else(|| pop::bar_anchor(|a| *a == crate::bar_ui::HitAction::IslandPrimary), |a| a.popover());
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
}

/// Drops the island popover state before OLE / COM teardown on process exit.
pub fn teardown() {
    with_pop(|s| *s = PopState::default());
}

fn render_popover() {
    let Some((act, overlay)) = live_activity() else { return };
    let tokens = crate::control_center::pop::tokens();
    with_pop(|s| {
        let Some(p) = s.pop.as_mut().filter(|p| p.is_visible()) else { return };
        let (canvas, h) = build_popover(&act, overlay, &tokens, p.mouse);
        p.present(&tokens, canvas, (POPOVER_W, h));
    });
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
            Input::Dismissed => return,
            _ => {}
        }
    }
    if let Some(a) = run {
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
        IslandAction::StopRecording => HitAction::ObsRecord,
        IslandAction::SaveReplay => HitAction::ObsSaveReplay,
        IslandAction::Overlay => HitAction::Overlay,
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
        IslandAction::OpenObs => crate::app::open_hub_tab(HubTab::Obs),
        IslandAction::OpenGaming => crate::app::open_hub_tab(HubTab::Gaming),
        IslandAction::OpenSchedule => crate::app::open_hub_tab(HubTab::Schedule),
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
    use aether_types::{CalendarEvent, CalendarKind, ThemeName};

    fn empty_inputs<'a>(
        snap: &'a SystemSnapshot,
        game: &'a GameStatus,
        obs: &'a ObsSnapshot,
        pomo: &'a PomodoroSnapshot,
        schedule: &'a ScheduleSnapshot,
    ) -> IslandInputs<'a> {
        IslandInputs {
            snap,
            game,
            obs,
            pomo,
            schedule,
            overlay_on: false,
            toast: None,
            now: 1_796_000_000,
        }
    }

    #[test]
    fn priority_recording_beats_pomodoro_and_shift() {
        let pal = ThemeName::Tourbillon.palette();
        let snap = SystemSnapshot::default();
        let game = GameStatus { active_game: Some("GenshinImpact.exe".into()), ..Default::default() };
        let obs = ObsSnapshot {
            running: true,
            ws_connected: true,
            recording: true,
            record_timecode: "00:04:12.400".into(),
            current_scene: "Game".into(),
            ..Default::default()
        };
        let pomo = PomodoroSnapshot {
            phase: PomodoroPhase::Focus,
            running: true,
            remaining_secs: 600,
            total_secs: 1500,
        };
        let schedule = ScheduleSnapshot {
            next_event: Some(CalendarEvent {
                title: "Standup".into(),
                start_epoch: 1_796_000_300,
                end_epoch: 1_796_001_200,
                kind: CalendarKind::Custom,
                ..Default::default()
            }),
            ..Default::default()
        };
        let inp = empty_inputs(&snap, &game, &obs, &pomo, &schedule);
        let act = resolve(&inp, &pal, pal.accent);
        assert!(matches!(act.kind, IslandKind::Recording { .. }));
        assert_eq!(act.compact_label, "Rec 04:12");
    }

    #[test]
    fn imminent_shift_surfaces_before_pomodoro() {
        let pal = ThemeName::Tourbillon.palette();
        let snap = SystemSnapshot::default();
        let game = GameStatus::default();
        let obs = ObsSnapshot::default();
        let pomo = PomodoroSnapshot {
            phase: PomodoroPhase::Focus,
            running: true,
            remaining_secs: 600,
            total_secs: 1500,
        };
        let schedule = ScheduleSnapshot {
            next_event: Some(CalendarEvent {
                title: "Sync".into(),
                start_epoch: 1_796_000_420,
                end_epoch: 1_796_002_220,
                kind: CalendarKind::Custom,
                ..Default::default()
            }),
            ..Default::default()
        };
        let inp = empty_inputs(&snap, &game, &obs, &pomo, &schedule);
        let act = resolve(&inp, &pal, pal.accent);
        assert!(matches!(act.kind, IslandKind::ImminentShift { mins_left: 7, in_progress: false, .. }));
    }

    #[test]
    fn spring_animation_settles_and_sleeps() {
        let pal = ThemeName::Tourbillon.palette();
        let snap = SystemSnapshot::default();
        let game = GameStatus { active_game: Some("StarRail.exe".into()), ..Default::default() };
        let obs = ObsSnapshot { replay_active: true, ..Default::default() };
        let pomo = PomodoroSnapshot::default();
        let schedule = ScheduleSnapshot::default();
        let inp = empty_inputs(&snap, &game, &obs, &pomo, &schedule);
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
        assert!(anim.state.width >= 132.0);
    }

    #[test]
    fn default_accent_is_a_palette_token_and_hover_never_grows_the_capsule() {
        assert_eq!(IslandState::default().activity.accent, ThemeName::default().palette().accent);
        let pal = ThemeName::Slate.palette();
        let snap = SystemSnapshot::default();
        let obs = ObsSnapshot { running: true, recording: true, record_timecode: "00:01:00".into(), ..Default::default() };
        let (game, pomo, schedule) = (GameStatus::default(), PomodoroSnapshot::default(), ScheduleSnapshot::default());
        let inp = empty_inputs(&snap, &game, &obs, &pomo, &schedule);
        let measure = |s: &str, _: crate::scene::Font| s.chars().count() as f32 * 7.0;
        let (mut a, mut b) = (IslandAnim::default(), IslandAnim::default());
        a.step(&inp, &pal, 0, &measure, 0.0, false, false);
        b.step(&inp, &pal, 0, &measure, 0.0, true, false);
        assert_eq!(a.state.width, b.state.width, "no inline action area");
        let pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, running: true, remaining_secs: 60, total_secs: 120 };
        let idle_obs = ObsSnapshot::default();
        assert_eq!(resolve(&empty_inputs(&snap, &game, &idle_obs, &pomo, &schedule), &pal, 0x1234_56FF).accent, pal.accent);
    }

    #[test]
    fn island_popover_lists_sentence_case_actions_on_a_borderless_group() {
        let tokens = DesignTokens::from_config(&aether_types::Config::default());
        let rec = IslandKind::Recording { timecode: "04:12".into(), scene: "Game".into(), streaming: false };
        assert_eq!(actions(&rec, false).len(), 3);
        assert!(actions(&IslandKind::Idle, false).is_empty());
        let armed = IslandKind::GameArmed { game: "ZZZ".into(), replay_armed: false, overlay_on: true };
        assert!(!actions(&armed, true).iter().any(|(_, a)| *a == IslandAction::SaveReplay));
        let act = IslandActivity { kind: rec, compact_label: "Rec 04:12".into(), accent: tokens.palette.crit, can_expand: true, pulse_on: true };
        let (c, h) = build_popover(&act, false, &tokens, None);
        assert_eq!(c.hits.len(), 3);
        assert!(h > 100.0);
        assert!(!c.cmds.iter().any(|k| matches!(k, aether_ui::scene::Cmd::StrokeRect { .. })));
        for (label, _) in actions(&act.kind, false) {
            assert!(!label.chars().filter(|c| c.is_alphabetic()).all(char::is_uppercase), "{label}");
        }
    }

    #[test]
    fn labels_use_sentence_case_and_short_timecodes() {
        let pal = ThemeName::Tourbillon.palette();
        let snap = SystemSnapshot::default();
        let schedule = ScheduleSnapshot::default();
        let label = |game: GameStatus, obs: ObsSnapshot, pomo: PomodoroSnapshot| {
            resolve(&empty_inputs(&snap, &game, &obs, &pomo, &schedule), &pal, pal.accent).compact_label
        };
        let genshin = || GameStatus { active_game: Some("GenshinImpact.exe".into()), ..Default::default() };
        let rec = |recording, streaming, tc: &str| ObsSnapshot {
            running: true,
            recording,
            streaming,
            record_timecode: tc.into(),
            ..Default::default()
        };
        let idle = PomodoroSnapshot::default;
        assert_eq!(label(GameStatus::default(), rec(true, true, "00:04:12.4"), idle()), "Live · Rec 04:12");
        assert_eq!(label(GameStatus::default(), rec(false, true, "01:04:12.4"), idle()), "Live 01:04:12");
        assert_eq!(label(GameStatus::default(), rec(true, false, ""), idle()), "Rec");
        let replay = ObsSnapshot { replay_active: true, ..Default::default() };
        assert_eq!(label(genshin(), replay.clone(), idle()), "Genshin · Replay");
        assert_eq!(label(GameStatus::default(), replay, idle()), "Replay");
        assert_eq!(label(genshin(), ObsSnapshot::default(), idle()), "Genshin");
        let pomo = |phase, running| PomodoroSnapshot { phase, running, remaining_secs: 600, total_secs: 1500 };
        assert_eq!(label(GameStatus::default(), ObsSnapshot::default(), pomo(PomodoroPhase::Focus, true)), "Focus 10:00");
        assert_eq!(label(GameStatus::default(), ObsSnapshot::default(), pomo(PomodoroPhase::Break, true)), "Break 10:00");
        assert_eq!(label(GameStatus::default(), ObsSnapshot::default(), pomo(PomodoroPhase::Focus, false)), "Paused 10:00");
        for caps in ["REC", "LIVE", "ARMED", "FOCUS", "BREAK", "PAUSED"] {
            for l in [
                label(genshin(), rec(true, true, "00:00:01"), idle()),
                label(genshin(), ObsSnapshot { replay_active: true, ..Default::default() }, pomo(PomodoroPhase::Focus, false)),
            ] {
                assert!(!l.contains(caps), "{caps} in {l}");
            }
        }
    }
}
