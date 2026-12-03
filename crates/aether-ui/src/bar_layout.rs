//! Deterministic bar layout & overflow solver.
//!
//! The solver walks a fixed overflow ladder and stops at the first rung that fits:
//! ideal placement, center nudge, icon-only demotion, dropping, then proportional clamping.
//! It is a pure function of its inputs, so equal inputs always give equal geometry.

use aether_types::{BarDisplayMode, BarLayoutConfig, BarModuleConfig, BarModuleId, BarZone, QuickActionPref};

/// A single solved bar slot with pixel-clean geometry ready to paint.
#[derive(Debug, Clone, PartialEq)]
pub struct SolvedPill {
    pub id: BarModuleId,
    pub zone: BarZone,
    pub mode: BarDisplayMode,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub text: String,
    pub icon: Option<String>,
}

/// Complete bar solution across Left, Center, and Right zones.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SolvedBar {
    pub pills: Vec<SolvedPill>,
    pub dropped: Vec<BarModuleId>,
}

/// Measured content inputs for one module prior to overflow solving.
#[derive(Debug, Clone)]
pub struct ModuleMeasure {
    pub config: BarModuleConfig,
    pub full_width: f32,
    pub icon_width: f32,
    pub label: String,
}

/// Rounding slack (px) allowed when testing whether content fits.
const FIT_EPSILON: f32 = 0.001;
/// Largest share of the usable width that gaps may take in the extreme-width guard.
const MAX_GAP_SHARE: f32 = 0.5;

/// One module still taking part in the solve.
struct Slot {
    id: BarModuleId,
    zone: BarZone,
    order: u16,
    index: usize,
    priority: u8,
    mode: BarDisplayMode,
    width: f32,
    icon_width: f32,
    label: String,
    icon: Option<String>,
}

impl Slot {
    /// Merge authoritative layout config with its measurement; `None` if nothing is paintable.
    fn resolve(index: usize, config: &BarModuleConfig, measure: &ModuleMeasure) -> Option<Self> {
        let full_width = non_negative(measure.full_width);
        let icon_width = non_negative(measure.icon_width);
        let label = config.label.as_deref().unwrap_or(&measure.label).trim();

        let mode = if label.is_empty() || (full_width <= 0.0 && icon_width > 0.0) {
            BarDisplayMode::IconOnly
        } else {
            config.display_mode
        };
        let width = if mode == BarDisplayMode::IconOnly && icon_width > 0.0 {
            icon_width
        } else {
            full_width
        };
        (width > 0.0).then(|| Self {
            id: config.id.clone(),
            zone: config.zone,
            order: config.order,
            index,
            priority: config.priority,
            mode,
            width,
            icon_width,
            label: label.to_owned(),
            icon: config.icon.clone(),
        })
    }

    fn can_demote(&self) -> bool {
        self.priority > 0
            && self.mode == BarDisplayMode::IconAndText
            && self.icon_width > 0.0
            && self.icon_width < self.width
    }

    fn demote(&mut self) {
        self.mode = BarDisplayMode::IconOnly;
        self.width = self.icon_width;
    }

    /// Shrink to `width`, cutting the label in proportion to the text space left.
    fn clamp_width(&mut self, width: f32) {
        if self.mode != BarDisplayMode::IconOnly {
            let icon = match self.mode {
                BarDisplayMode::IconAndText => self.icon_width.min(self.width),
                _ => 0.0,
            };
            let old_text = self.width - icon;
            let new_text = (width - icon).max(0.0);
            let ratio = if old_text > 0.0 {
                new_text / old_text
            } else {
                0.0
            };
            let max_chars = (self.label.chars().count() as f32 * ratio).floor() as usize;
            self.label = truncate_with_ellipsis(&self.label, max_chars);
            if self.label.is_empty() && self.mode == BarDisplayMode::IconAndText {
                self.mode = BarDisplayMode::IconOnly;
            }
        }
        self.width = width;
    }

    fn into_pill(self, x: f32, height: f32) -> SolvedPill {
        let (text, icon) = match self.mode {
            BarDisplayMode::IconAndText => (self.label, self.icon),
            BarDisplayMode::IconOnly => (String::new(), self.icon),
            BarDisplayMode::TextOnly => (self.label, None),
        };
        SolvedPill {
            id: self.id,
            zone: self.zone,
            mode: self.mode,
            x,
            y: 0.0,
            w: self.width,
            h: height,
            text,
            icon,
        }
    }
}

/// Solve non-overlapping module geometry across `width` and `height`.
///
/// `layout` is authoritative for visibility, zone, order, mode, priority and overrides;
/// `measures` supplies only widths and the live label. Visible modules without a usable
/// measurement are skipped. `SolvedBar::pills` is in visual order and `SolvedBar::dropped`
/// in drop order. Modules with priority `0` are dropped only when `width` leaves no room
/// between the two horizontal paddings.
pub fn solve(
    layout: &BarLayoutConfig,
    measures: &[ModuleMeasure],
    width: f32,
    height: f32,
    padding_h: f32,
    gap: f32,
) -> SolvedBar {
    let width = non_negative(width);
    let height = non_negative(height);
    let padding = non_negative(padding_h);
    let gap = non_negative(gap);
    let available = width - 2.0 * padding;

    let mut slots = collect_slots(layout, measures);
    let mut dropped = Vec::new();

    if available <= 0.0 {
        while let Some(i) = least_critical(&slots, |_| true) {
            dropped.push(slots.remove(i).id);
        }
        return SolvedBar {
            pills: Vec::new(),
            dropped,
        };
    }

    // Stage C: demote to icons, least critical first.
    while !fits(&slots, available, gap) {
        let Some(i) = least_critical(&slots, Slot::can_demote) else {
            break;
        };
        slots[i].demote();
    }

    // Stage D: drop, least critical first.
    while !fits(&slots, available, gap) {
        let Some(i) = least_critical(&slots, |slot| slot.priority > 0) else {
            break;
        };
        dropped.push(slots.remove(i).id);
    }

    // Stage E: only protected modules remain and they still overflow.
    let gap = if fits(&slots, available, gap) {
        gap
    } else {
        clamp_to_width(&mut slots, available, gap)
    };

    // Stages A and B: ideal placement, nudging the center only if needed.
    SolvedBar {
        pills: place(slots, width, height, padding, gap),
        dropped,
    }
}

/// Visible measured modules, sorted by zone then stably by `(order, original_index)`.
fn collect_slots(layout: &BarLayoutConfig, measures: &[ModuleMeasure]) -> Vec<Slot> {
    let mut used = vec![false; measures.len()];
    let mut slots = Vec::with_capacity(layout.modules.len());
    let visible = layout.modules.iter().enumerate().filter(|(_, m)| m.visible);
    for (index, config) in visible {
        // Duplicate ids each consume their own measurement, preferring one with equal placement.
        let find = |exact: bool| {
            measures.iter().enumerate().position(|(i, m)| {
                !used[i]
                    && m.config.id == config.id
                    && (!exact || (m.config.zone, m.config.order) == (config.zone, config.order))
            })
        };
        if let Some(i) = find(true).or_else(|| find(false)) {
            used[i] = true;
            slots.extend(Slot::resolve(index, config, &measures[i]));
        }
    }
    slots.sort_by_key(|slot| (zone_rank(slot.zone), slot.order, slot.index));
    slots
}

fn zone_rank(zone: BarZone) -> u8 {
    match zone {
        BarZone::Left => 0,
        BarZone::Center => 1,
        BarZone::Right => 2,
    }
}

/// Eligible slot with the highest priority number; ties go to the latest `(order, index)`.
fn least_critical(slots: &[Slot], eligible: impl Fn(&Slot) -> bool) -> Option<usize> {
    slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| eligible(slot))
        .max_by_key(|(_, slot)| (slot.priority, slot.order, slot.index))
        .map(|(i, _)| i)
}

/// Content width of a run of slots, including the gaps between them.
fn run_width(slots: &[Slot], gap: f32) -> f32 {
    let content: f32 = slots.iter().map(|slot| slot.width).sum();
    content + gap * slots.len().saturating_sub(1) as f32
}

/// Whether every zone fits with `gap` between neighbours. The center may be nudged anywhere in
/// its free span, so this is exactly the condition for a non-overlapping placement to exist.
fn fits(slots: &[Slot], available: f32, gap: f32) -> bool {
    run_width(slots, gap) <= available + FIT_EPSILON
}

/// Scale every slot down to fill `available`, returning the gap that remains usable.
fn clamp_to_width(slots: &mut [Slot], available: f32, gap: f32) -> f32 {
    let gap_count = slots.len().saturating_sub(1) as f32;
    let gap = if gap_count > 0.0 {
        gap.min(available * MAX_GAP_SHARE / gap_count)
    } else {
        0.0
    };
    let scale = ((available - gap * gap_count) / run_width(slots, 0.0)).clamp(0.0, 1.0);
    for slot in slots {
        let width = slot.width * scale;
        slot.clamp_width(width);
    }
    gap
}

/// Position zone-sorted slots that are known to fit.
fn place(slots: Vec<Slot>, width: f32, height: f32, padding: f32, gap: f32) -> Vec<SolvedPill> {
    let left_count = slots.partition_point(|slot| slot.zone == BarZone::Left);
    let right_at = slots.partition_point(|slot| slot.zone != BarZone::Right);
    let mut xs = vec![0.0; slots.len()];

    // Each bound carries its trailing gap only when that side is occupied.
    let mut lo = padding;
    for i in 0..left_count {
        xs[i] = lo;
        lo += slots[i].width + gap;
    }
    let mut hi = width - padding;
    for i in (right_at..slots.len()).rev() {
        xs[i] = hi - slots[i].width;
        hi = xs[i] - gap;
    }

    let center_width = run_width(&slots[left_count..right_at], gap);
    let mut x = ((width - center_width) * 0.5)
        .min(hi - center_width)
        .max(lo);
    for i in left_count..right_at {
        xs[i] = x;
        x += slots[i].width + gap;
    }

    slots
        .into_iter()
        .zip(xs)
        .map(|(slot, x)| slot.into_pill(x, height))
        .collect()
}

/// `value`, or `0.0` when it is negative or not finite.
fn non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Longest prefix of `text` with at most `max_chars` Unicode scalar values.
fn truncate_utf8_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

/// Truncate to `max_chars` scalars, spending the last one on an ellipsis so a cut label
/// (such as a clock) never reads as a complete value.
fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let kept = truncate_utf8_chars(text, max_chars);
    if kept.len() == text.len() {
        return text.to_owned();
    }
    let mut out = truncate_utf8_chars(text, max_chars - 1)
        .trim_end()
        .to_owned();
    out.push('…');
    out
}

/// Live state deciding which v5 contextual pills are shown at rest.
///
/// Contextual pills (Focus, Gaming, OBS, Captures, AI usage, Tray peek) only take bar space
/// while they carry information; every other module follows the authoritative layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BarContext {
    /// Pomodoro running or Aether Quiet on.
    pub focus_active: bool,
    pub game_active: bool,
    pub obs_running: bool,
    pub unseen_captures: u32,
    /// Configured or detected AI accounts.
    pub ai_accounts: u32,
    /// The taskbar is replaced, so the tray needs a peek button.
    pub tray_peek: bool,
}

impl BarContext {
    /// Whether module `id` may show; non-contextual modules always may.
    pub fn shows(&self, id: &BarModuleId) -> bool {
        match id {
            BarModuleId::Focus => self.focus_active,
            BarModuleId::Gaming => self.game_active,
            BarModuleId::Obs => self.obs_running,
            BarModuleId::Captures => self.unseen_captures > 0,
            BarModuleId::AiUsage => self.ai_accounts > 0,
            BarModuleId::TrayPeek => self.tray_peek,
            _ => true,
        }
    }

    /// `layout` with idle contextual modules hidden; other visibility is unchanged.
    pub fn apply(&self, layout: &BarLayoutConfig) -> BarLayoutConfig {
        let mut out = layout.clone();
        for m in &mut out.modules {
            m.visible = m.visible && self.shows(&m.id);
        }
        out
    }
}

/// Live v5.1 context: [`BarContext`] plus the QuickAction and contextual Schedule inputs.
///
/// Kept beside [`BarContext`] (whose v5.0 struct literal callers keep compiling) until the bar
/// owner switches over; [`Self::apply`] is a superset of [`BarContext::apply`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BarContextV51 {
    pub base: BarContext,
    /// The QuickAction pill currently shows captures, so the Captures pill would duplicate it.
    pub quick_owns_captures: bool,
    /// An event starts within 12 h or is in progress.
    pub schedule_soon: bool,
}

impl From<BarContext> for BarContextV51 {
    fn from(base: BarContext) -> Self {
        Self { base, ..Default::default() }
    }
}

impl BarContextV51 {
    /// Whether module `id` may show with QuickAction preference `quick`.
    pub fn shows(&self, id: &BarModuleId, quick: &QuickActionPref) -> bool {
        match id {
            // Always present unless switched off; it adapts its content instead of disappearing.
            BarModuleId::QuickAction => *quick != QuickActionPref::None,
            BarModuleId::Schedule => self.schedule_soon,
            BarModuleId::Captures => {
                self.base.shows(id) && !(self.quick_owns_captures && *quick != QuickActionPref::None)
            }
            _ => self.base.shows(id),
        }
    }

    /// `layout` with idle contextual modules hidden; user-hidden modules stay hidden.
    pub fn apply(&self, layout: &BarLayoutConfig) -> BarLayoutConfig {
        let mut out = layout.clone();
        for m in &mut out.modules {
            m.visible = m.visible && self.shows(&m.id, &layout.quick_action);
        }
        out
    }
}

/// QuickAction pill width (icon only, never demoted further) for a bar `height`: a rounded
/// square-ish control between 28 and 40 DIPs, scaled with the bar.
pub fn quick_action_width(height: f32) -> f32 {
    let h = non_negative(height);
    (h - 4.0).clamp(28.0, 40.0)
}

/// Measurement of the QuickAction module (icon only; its content changes, its size does not).
pub fn quick_action_measure(config: &BarModuleConfig, height: f32) -> ModuleMeasure {
    let w = quick_action_width(height);
    ModuleMeasure { config: config.clone(), full_width: w, icon_width: w, label: String::new() }
}

#[cfg(test)]
mod v51_context_tests {
    use super::*;
    use BarModuleId::*;

    fn visible(layout: &BarLayoutConfig) -> Vec<BarModuleId> {
        layout.modules.iter().filter(|m| m.visible).map(|m| m.id.clone()).collect()
    }

    #[test]
    fn quick_action_shows_unless_none_and_dedupes_captures() {
        let mut layout = BarLayoutConfig::v51_default();
        let rest = BarContextV51::default().apply(&layout);
        assert_eq!(visible(&rest), vec![Launcher, AppTitle, Clock, QuickAction, Island, StatusCluster]);
        // Captures enabled by the user and unseen captures waiting...
        layout.modules.iter_mut().filter(|m| m.id == Captures).for_each(|m| m.visible = true);
        let base = BarContext { unseen_captures: 3, ..Default::default() };
        let ctx = BarContextV51 { base, ..Default::default() };
        assert!(visible(&ctx.apply(&layout)).contains(&Captures));
        // ...unless QuickAction already shows them.
        let owned = BarContextV51 { quick_owns_captures: true, ..ctx };
        assert!(!visible(&owned.apply(&layout)).contains(&Captures));
        layout.quick_action = QuickActionPref::None;
        let off = owned.apply(&layout);
        assert!(!visible(&off).contains(&QuickAction));
        assert!(visible(&off).contains(&Captures), "no QuickAction: Captures is back");
        assert_eq!(BarContextV51::from(base).base, base);
    }

    #[test]
    fn schedule_is_contextual_and_user_hidden_stays_hidden() {
        let mut layout = BarLayoutConfig::v51_default();
        let soon = BarContextV51 { schedule_soon: true, ..Default::default() };
        assert!(!visible(&soon.apply(&layout)).contains(&Schedule), "hidden by the layout");
        layout.modules.iter_mut().filter(|m| m.id == Schedule).for_each(|m| m.visible = true);
        assert!(visible(&soon.apply(&layout)).contains(&Schedule));
        assert!(!visible(&BarContextV51::default().apply(&layout)).contains(&Schedule));
    }

    #[test]
    fn quick_action_sits_between_clock_and_island_and_survives_narrow_bars() {
        let layout = BarContextV51::default().apply(&BarLayoutConfig::v51_default());
        for (width, h) in [(2560.0, 32.0), (1280.0, 40.0), (800.0, 28.0)] {
            let measures: Vec<ModuleMeasure> = layout
                .modules
                .iter()
                .map(|c| match c.id {
                    QuickAction => quick_action_measure(c, h),
                    _ => ModuleMeasure { config: c.clone(), full_width: 120.0, icon_width: 28.0, label: "Label".into() },
                })
                .collect();
            let bar = solve(&layout, &measures, width, h, 8.0, 6.0);
            let ids: Vec<_> = bar.pills.iter().filter(|p| p.zone == BarZone::Center).map(|p| p.id.clone()).collect();
            assert_eq!(ids, vec![Clock, QuickAction, Island], "{width}");
            let qa = bar.pills.iter().find(|p| p.id == QuickAction).unwrap();
            assert_eq!(qa.w, quick_action_width(h));
            assert!(qa.w >= 28.0 && qa.w <= 40.0 && qa.mode == BarDisplayMode::IconOnly);
        }
        assert_eq!(quick_action_width(f32::NAN), 28.0);
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    fn visible(layout: &BarLayoutConfig) -> Vec<BarModuleId> {
        layout.modules.iter().filter(|m| m.visible).map(|m| m.id.clone()).collect()
    }

    #[test]
    fn idle_contextual_pills_hide_at_rest() {
        use BarModuleId::*;
        let base = BarLayoutConfig::v5_0_default();
        let rest = BarContext::default().apply(&base);
        assert_eq!(visible(&rest), vec![Launcher, AppTitle, Clock, Island, StatusCluster]);
        let busy = BarContext {
            focus_active: true,
            game_active: true,
            obs_running: true,
            unseen_captures: 2,
            ai_accounts: 1,
            tray_peek: true,
        }
        .apply(&base);
        assert_eq!(
            visible(&busy),
            vec![Launcher, AppTitle, Focus, Clock, Island, Gaming, Obs, Captures, TrayPeek, StatusCluster]
        );
        // Hidden-by-user stays hidden even when its context is live.
        assert!(!busy.modules.iter().any(|m| m.id == AiUsage && m.visible));
    }

    #[test]
    fn non_contextual_modules_always_pass() {
        let ctx = BarContext::default();
        for id in [BarModuleId::Clock, BarModuleId::Cpu, BarModuleId::StatusCluster, BarModuleId::Island] {
            assert!(ctx.shows(&id));
        }
        assert!(!ctx.shows(&BarModuleId::TrayPeek));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use BarDisplayMode::{IconAndText, IconOnly, TextOnly};
    use BarZone::{Center, Left, Right};

    const WIDTHS: [f32; 7] = [2560.0, 1920.0, 1280.0, 1024.0, 800.0, 500.0, 260.0];
    const SCALES: [f32; 3] = [0.85, 1.0, 1.25];
    const HEIGHT: f32 = 32.0;
    const PAD: f32 = 8.0;
    const GAP: f32 = 6.0;

    fn custom(name: &str) -> BarModuleId {
        BarModuleId::Custom(name.into())
    }

    fn module(name: &str, zone: BarZone, order: u16, priority: u8) -> BarModuleConfig {
        BarModuleConfig {
            id: custom(name),
            zone,
            order,
            priority,
            ..Default::default()
        }
    }

    fn measure(config: &BarModuleConfig, full_width: f32, icon_width: f32) -> ModuleMeasure {
        ModuleMeasure {
            config: config.clone(),
            full_width,
            icon_width,
            label: "label".into(),
        }
    }

    /// Solve custom modules of `(config, full_width, icon_width)`.
    fn solve_all(modules: &[(BarModuleConfig, f32, f32)], width: f32) -> SolvedBar {
        let layout = BarLayoutConfig {
            modules: modules.iter().map(|(c, _, _)| c.clone()).collect(),
            ..Default::default()
        };
        let measures: Vec<_> = modules
            .iter()
            .map(|(c, full, icon)| measure(c, *full, *icon))
            .collect();
        solve(&layout, &measures, width, HEIGHT, PAD, GAP)
    }

    fn pill<'a>(bar: &'a SolvedBar, name: &str) -> &'a SolvedPill {
        let id = custom(name);
        bar.pills.iter().find(|p| p.id == id).expect("pill present")
    }

    fn ids(bar: &SolvedBar) -> Vec<BarModuleId> {
        bar.pills.iter().map(|p| p.id.clone()).collect()
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    fn assert_geometry(bar: &SolvedBar, width: f32, case: &str) {
        for p in &bar.pills {
            assert!(p.x.is_finite() && p.w.is_finite(), "{case}: {p:?}");
            assert!(p.x >= PAD - 0.01, "{case}: left bound {p:?}");
            assert!(p.w >= 0.0, "{case}: negative width {p:?}");
            assert!(p.x + p.w <= width - PAD + 0.01, "{case}: right bound {p:?}");
        }
        for (i, a) in bar.pills.iter().enumerate() {
            for b in &bar.pills[i + 1..] {
                assert!(
                    a.x + a.w + 0.01 <= b.x || b.x + b.w + 0.01 <= a.x,
                    "{case}: overlap {a:?} / {b:?}"
                );
            }
        }
    }

    /// Default shell layout plus two long multi-byte custom modules.
    fn matrix_input(scale: f32) -> (BarLayoutConfig, Vec<ModuleMeasure>) {
        let mut layout = BarLayoutConfig::v4_default();
        layout.modules.push(module("music", Center, 30, 80));
        layout.modules.push(module("game", Right, 15, 75));
        let measures = layout
            .modules
            .iter()
            .map(|config| {
                let label = match &config.id {
                    BarModuleId::Custom(name) if name == "music" => "Яндекс Музыка 🎵",
                    BarModuleId::Custom(_) => "ИграКиберпанк",
                    BarModuleId::Clock => "Пн 30 ноя 12:34",
                    BarModuleId::Schedule => "Встреча 14:00",
                    _ => "Метка 42%",
                };
                ModuleMeasure {
                    config: config.clone(),
                    full_width: (28.0 + 7.0 * label.chars().count() as f32) * scale,
                    icon_width: 28.0 * scale,
                    label: label.into(),
                }
            })
            .collect();
        (layout, measures)
    }

    /// Expected ladder order, derived from config alone: demotable or droppable modules,
    /// highest priority number first (priorities in the matrix layout are unique).
    fn ladder_order(layout: &BarLayoutConfig, demotable: bool) -> Vec<BarModuleId> {
        let mut modules: Vec<_> = layout
            .modules
            .iter()
            .filter(|m| m.visible && m.priority > 0)
            .filter(|m| !demotable || m.display_mode == IconAndText)
            .collect();
        modules.sort_by_key(|m| std::cmp::Reverse(m.priority));
        modules.iter().map(|m| m.id.clone()).collect()
    }

    /// `(demoted, dropped)` counts per width (rows) and scale (columns).
    const GOLDEN: [[(usize, usize); 3]; 7] = [
        [(0, 0), (0, 0), (0, 0)],
        [(0, 0), (0, 0), (2, 0)],
        [(2, 0), (6, 0), (9, 0)],
        [(7, 0), (10, 0), (13, 0)],
        [(11, 0), (13, 0), (13, 3)],
        [(13, 6), (13, 8), (13, 11)],
        [(13, 14), (13, 15), (13, 17)],
    ];

    #[test]
    fn golden_layout_matrix() {
        let mut actual = Vec::new();
        for width in WIDTHS {
            let mut row = Vec::new();
            for scale in SCALES {
                let case = format!("{width}px @{scale}");
                let (layout, measures) = matrix_input(scale);
                let bar = solve(&layout, &measures, width, HEIGHT, PAD, GAP);
                assert_geometry(&bar, width, &case);
                let again = solve(&layout, &measures, width, HEIGHT, PAD, GAP);
                assert_eq!(bar, again, "{case}: deterministic");

                let clock = bar.pills.iter().find(|p| p.id == BarModuleId::Clock);
                let clock = clock.unwrap_or_else(|| panic!("{case}: clock dropped"));
                assert_eq!(clock.mode, IconAndText, "{case}");
                assert_eq!(clock.text, "Пн 30 ноя 12:34", "{case}");

                // Every visible module is accounted for exactly once.
                let seen: HashSet<_> = ids(&bar).into_iter().chain(bar.dropped.clone()).collect();
                let visible = layout.modules.iter().filter(|m| m.visible).count();
                assert_eq!(seen.len(), visible, "{case}");
                assert_eq!(bar.pills.len() + bar.dropped.len(), visible, "{case}");

                // Drops are the exact head of the priority order.
                let drop_order = ladder_order(&layout, false);
                let drops = bar.dropped.len();
                assert_eq!(bar.dropped, drop_order[..drops], "{case}");

                // Demotions are the exact head too, and exhausted before any drop.
                let demote_order = ladder_order(&layout, true);
                let is_full = |id: &BarModuleId| {
                    bar.pills
                        .iter()
                        .any(|p| p.id == *id && p.mode == IconAndText)
                };
                let full = demote_order.iter().filter(|id| is_full(id)).count();
                let demoted = demote_order.len() - full;
                assert!(demote_order[demoted..].iter().all(is_full), "{case}");
                assert!(drops == 0 || full == 0, "{case}: dropped before demoting");

                // Undoing the last step must overflow, so no step was unnecessary.
                let measured = |id: &BarModuleId| {
                    measures
                        .iter()
                        .find(|m| m.config.id == *id)
                        .expect("measured")
                };
                let undo = match (bar.dropped.last(), demoted) {
                    (Some(id), _) => Some(measured(id).icon_width + GAP),
                    (None, 0) => None,
                    (None, n) => {
                        let m = measured(&demote_order[n - 1]);
                        Some(m.full_width - m.icon_width)
                    }
                };
                let used =
                    bar.pills.iter().map(|p| p.w).sum::<f32>() + GAP * (bar.pills.len() - 1) as f32;
                if let Some(undo) = undo {
                    assert!(used + undo > width - 2.0 * PAD, "{case}: overshoot");
                }

                for p in &bar.pills {
                    let m = measured(&p.id);
                    let (w, text) = match p.mode {
                        IconOnly => (m.icon_width, ""),
                        _ => (m.full_width, m.label.as_str()),
                    };
                    assert!(near(p.w, w) && p.text == text, "{case}: {p:?}");
                }
                row.push((demoted, drops));
            }
            actual.push(row);
        }
        assert_eq!(actual, GOLDEN.map(|row| row.to_vec()));
    }

    #[test]
    fn every_width_is_safe_and_keeps_the_clock() {
        for scale in SCALES {
            let (layout, measures) = matrix_input(scale);
            for width in 17..2600 {
                let width = width as f32;
                let bar = solve(&layout, &measures, width, HEIGHT, PAD, GAP);
                assert_geometry(&bar, width, &format!("{width}px @{scale}"));
                assert!(bar.pills.iter().any(|p| p.id == BarModuleId::Clock));
            }
        }
    }

    #[test]
    fn ideal_layout_anchors_each_zone() {
        let bar = solve_all(
            &[
                (module("l1", Left, 1, 10), 50.0, 20.0),
                (module("l2", Left, 2, 10), 60.0, 20.0),
                (module("c", Center, 1, 10), 100.0, 20.0),
                (module("r1", Right, 1, 10), 70.0, 20.0),
                (module("r2", Right, 2, 10), 80.0, 20.0),
            ],
            1000.0,
        );
        let xs: Vec<_> = bar.pills.iter().map(|p| p.x).collect();
        assert_eq!(xs, [8.0, 64.0, 450.0, 836.0, 912.0]);
        assert!(bar.pills.iter().all(|p| p.y == 0.0 && p.h == HEIGHT));
        assert!(bar.pills.iter().all(|p| p.mode == IconAndText));
    }

    #[test]
    fn center_is_nudged_minimally_before_shrinking() {
        let center = || (module("c", Center, 1, 90), 100.0, 20.0);
        let wide = |zone| (module("side", zone, 1, 90), 300.0, 20.0);

        let bar = solve_all(&[wide(Left), center()], 500.0);
        assert!(near(pill(&bar, "c").x, 8.0 + 300.0 + GAP));
        assert_eq!(pill(&bar, "c").mode, IconAndText);

        let bar = solve_all(&[center(), wide(Right)], 500.0);
        assert!(near(pill(&bar, "c").x, 500.0 - 8.0 - 300.0 - GAP - 100.0));
        assert_eq!(pill(&bar, "side").mode, IconAndText);
    }

    #[test]
    fn exact_fit_is_accepted_and_one_pixel_less_demotes() {
        let modules = [
            (module("l", Left, 1, 10), 100.0, 20.0),
            (module("c", Center, 1, 30), 100.0, 20.0),
            (module("r", Right, 1, 20), 100.0, 20.0),
        ];
        let exact = 300.0 + 2.0 * GAP + 2.0 * PAD;
        let bar = solve_all(&modules, exact);
        assert_geometry(&bar, exact, "exact");
        assert!(bar.pills.iter().all(|p| p.mode == IconAndText));

        let bar = solve_all(&modules, exact - 1.0);
        assert_eq!(pill(&bar, "c").mode, IconOnly);
        assert_eq!(pill(&bar, "l").mode, IconAndText);
        assert_eq!(pill(&bar, "r").mode, IconAndText);
    }

    #[test]
    fn demotion_skips_protected_and_non_saving_modules() {
        let mut text_only = module("text", Left, 1, 99);
        text_only.display_mode = TextOnly;
        let bar = solve_all(
            &[
                (text_only, 100.0, 20.0),
                (module("same", Left, 2, 98), 60.0, 60.0),
                (module("noicon", Left, 3, 97), 60.0, 0.0),
                (module("zero", Left, 4, 0), 60.0, 20.0),
                (module("low", Left, 5, 1), 60.0, 20.0),
            ],
            350.0,
        );
        assert!(bar.dropped.is_empty());
        assert_eq!(pill(&bar, "text").mode, TextOnly);
        assert_eq!(pill(&bar, "low").mode, IconOnly);
        for name in ["same", "noicon", "zero"] {
            assert_eq!(pill(&bar, name).mode, IconAndText, "{name}");
        }
    }

    #[test]
    fn equal_priorities_shrink_and_drop_from_the_latest() {
        let modules: Vec<_> = ["a", "b", "c"]
            .iter()
            .map(|n| (module(n, Left, 1, 10), 100.0, 20.0))
            .collect();
        let bar = solve_all(&modules, 300.0);
        assert_eq!(pill(&bar, "b").mode, IconAndText);
        assert_eq!(pill(&bar, "c").mode, IconOnly);

        let bar = solve_all(&modules, 2.0 * PAD + 20.0);
        assert_eq!(ids(&bar), [custom("a")]);
        assert_eq!(bar.dropped, [custom("c"), custom("b")]);
    }

    #[test]
    fn layout_is_authoritative_and_missing_measures_are_skipped() {
        let mut hidden = module("hidden", Left, 1, 10);
        hidden.visible = false;
        let first = module("first", Left, 10, 10);
        let tie = module("tie", Left, 10, 10);
        let early = module("early", Left, 5, 10);
        let layout = BarLayoutConfig {
            modules: vec![
                first.clone(),
                tie.clone(),
                hidden.clone(),
                module("unmeasured", Left, 2, 0),
                early.clone(),
            ],
            ..Default::default()
        };
        let mut stale = measure(&early, 50.0, 20.0);
        stale.config.order = 900;
        stale.config.zone = Right;
        let measures = [
            measure(&module("not-in-layout", Left, 0, 0), 50.0, 20.0),
            measure(&tie, 50.0, 20.0),
            measure(&hidden, 50.0, 20.0),
            stale,
            measure(&first, 50.0, 20.0),
        ];
        let bar = solve(&layout, &measures, 800.0, HEIGHT, PAD, GAP);
        assert_eq!(ids(&bar), ["early", "first", "tie"].map(custom));
        assert!(bar.pills.iter().all(|p| p.zone == Left));
        assert!(bar.dropped.is_empty());
    }

    #[test]
    fn duplicate_ids_use_separate_measures() {
        let a = module("dup", Left, 1, 10);
        let b = module("dup", Right, 2, 10);
        let layout = BarLayoutConfig {
            modules: vec![a.clone(), b.clone()],
            ..Default::default()
        };
        let measures = [measure(&b, 90.0, 20.0), measure(&a, 40.0, 20.0)];
        let bar = solve(&layout, &measures, 800.0, HEIGHT, PAD, GAP);
        let got: Vec<_> = bar.pills.iter().map(|p| (p.zone, p.w)).collect();
        assert_eq!(got, [(Left, 40.0), (Right, 90.0)]);
    }

    #[test]
    fn overrides_and_display_modes_resolve() {
        let mut over = module("over", Left, 1, 10);
        over.label = Some("Ярлык".into());
        over.icon = Some("star".into());
        let mut icon = module("icon", Left, 2, 10);
        icon.display_mode = IconOnly;
        icon.icon = Some("gear".into());
        let mut text = module("text", Left, 3, 10);
        text.display_mode = TextOnly;
        text.icon = Some("hidden".into());
        let mut blank = module("blank", Left, 4, 10);
        blank.label = Some("  ".into());
        let mut no_icon_width = module("no-icon-width", Left, 5, 10);
        no_icon_width.display_mode = IconOnly;
        let bar = solve_all(
            &[
                (over, 80.0, 20.0),
                (icon, 80.0, 20.0),
                (text, 60.0, 20.0),
                (blank, 80.0, 20.0),
                (no_icon_width, 80.0, 0.0),
                (module("no-full-width", Left, 6, 10), 0.0, 20.0),
                (module("nothing", Left, 7, 10), 0.0, 0.0),
            ],
            1000.0,
        );
        let got: Vec<_> = bar
            .pills
            .iter()
            .map(|p| (p.mode, p.w, p.text.as_str(), p.icon.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                (IconAndText, 80.0, "Ярлык", Some("star")),
                (IconOnly, 20.0, "", Some("gear")),
                (TextOnly, 60.0, "label", None),
                (IconOnly, 20.0, "", None),
                (IconOnly, 80.0, "", None),
                (IconOnly, 20.0, "", None),
            ]
        );
    }

    #[test]
    fn extreme_width_clamps_protected_pills_proportionally() {
        let mut a = module("a", Left, 1, 0);
        a.label = Some("Яндекс Музыка 🎵".into());
        let mut b = module("b", Center, 1, 0);
        b.label = Some("🎵🎮👩\u{200d}🚀🇺🇦".into());
        b.display_mode = TextOnly;
        let mut c = module("c", Right, 1, 0);
        c.label = Some("ИграКиберпанк".into());
        let modules = [
            (a, 160.0, 20.0),
            (b, 80.0, 20.0),
            (c, 120.0, 20.0),
            (module("extra", Left, 2, 1), 50.0, 20.0),
        ];
        for step in 170..4000 {
            let width = step as f32 * 0.1;
            let bar = solve_all(&modules, width);
            assert_geometry(&bar, width, &format!("{width}px"));
            assert_eq!(bar.pills.len() + bar.dropped.len(), 4);
            for name in ["a", "b", "c"] {
                pill(&bar, name);
            }
        }

        let bar = solve_all(&modules, 2.0 * PAD + 2.0 * GAP + 180.0);
        for (name, w) in [("a", 80.0), ("b", 40.0), ("c", 60.0)] {
            assert!(near(pill(&bar, name).w, w), "{name}");
        }
        assert_eq!(bar.dropped, [custom("extra")]);
        // (80 - 20) / (160 - 20) of 15 scalars is 6, the last being the ellipsis.
        assert_eq!(pill(&bar, "a").text, "Яндек…");
        // (60 - 20) / (120 - 20) of 13 scalars is 5.
        assert_eq!(pill(&bar, "c").text, "Игра…");
    }

    #[test]
    fn no_usable_width_drops_everything() {
        let (layout, measures) = matrix_input(1.0);
        for width in [0.0, 8.0, 16.0, -50.0, f32::NAN, f32::INFINITY] {
            let bar = solve(&layout, &measures, width, HEIGHT, PAD, GAP);
            assert!(bar.pills.is_empty());
            assert_eq!(bar.dropped.last(), Some(&BarModuleId::Clock));
        }
    }

    #[test]
    fn invalid_numbers_and_empty_inputs_are_harmless() {
        let bar = solve_all(
            &[
                (module("bad", Left, 1, 10), f32::NAN, -5.0),
                (module("inf", Left, 2, 10), f32::INFINITY, 20.0),
            ],
            500.0,
        );
        assert_eq!(ids(&bar), [custom("inf")]);
        assert_eq!(pill(&bar, "inf").w, 20.0);

        let (layout, measures) = matrix_input(1.0);
        let bar = solve(&layout, &measures, 800.0, f32::NAN, -8.0, f32::NAN);
        assert!(bar.pills.iter().all(|p| p.x >= 0.0 && p.h == 0.0));
        let unmeasured = solve(&layout, &[], 800.0, HEIGHT, PAD, GAP);
        assert_eq!(unmeasured, SolvedBar::default());
        assert_eq!(solve_all(&[], 800.0), SolvedBar::default());
    }

    #[test]
    fn truncation_respects_scalar_boundaries() {
        for text in [
            "Яндекс Музыка 🎵",
            "ИграКиберпанк",
            "👩\u{200d}🚀🇺🇦",
            "e\u{301}",
            "",
        ] {
            let count = text.chars().count();
            for max in 0..count + 2 {
                let cut = truncate_utf8_chars(text, max);
                assert!(text.starts_with(cut));
                assert_eq!(cut.chars().count(), max.min(count));
                assert!(truncate_with_ellipsis(text, max).chars().count() <= max);
            }
        }
        assert_eq!(truncate_utf8_chars("🎵Музыка", 1), "🎵");
        assert_eq!(truncate_with_ellipsis("Яндекс Музыка", 8), "Яндекс…");
        assert_eq!(truncate_with_ellipsis("12:34", 5), "12:34");
        assert_eq!(truncate_with_ellipsis("12:34", 1), "…");
    }
}
