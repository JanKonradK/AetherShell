//! Custom ULW tooltip: hover delay, edge-clamped placement and click-through host.
//! Appears and fades with 120 ms alpha + 4 DIP glide via cached transforms (no redraws). A warm
//! swap (new text or target while one is already on screen) repaints in place without re-revealing.

use std::time::{Duration, Instant};

use aether_types::{ActionId, DesignTokens};
use windows::core::Result;
use windows::Win32::Foundation::HWND;

use super::{
    clamp_into, estimate_text_width, phys_size, popup_card, present_popup, scale_of, to_win_rect, Curve, OverlayKind,
    OverlayWindow, Pose, Transit, POPUP_MS,
};
use crate::gfx::Gfx;
use crate::present::LayeredSurface;
use crate::scene::{Align, Canvas, FontRole, Rect};

pub const DEFAULT_TOOLTIP_DELAY_MS: u64 = 450;
const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 6.0;
const GAP: f32 = 6.0;
const MAX_W: f32 = 380.0;
const MAX_LINES: usize = 8;
/// Glide distance of the reveal, in DIPs.
const GLIDE_DIP: f32 = 4.0;

/// Tracks how long one target has been hovered.
#[derive(Debug, Clone, PartialEq)]
pub struct TooltipState {
    pub hover_target: Option<ActionId>,
    pub started_at: Option<Instant>,
    pub delay_ms: u64,
    pub text: String,
}

impl Default for TooltipState {
    fn default() -> Self {
        Self::new(DEFAULT_TOOLTIP_DELAY_MS)
    }
}

impl TooltipState {
    pub fn new(delay_ms: u64) -> Self {
        Self {
            hover_target: None,
            started_at: None,
            delay_ms,
            text: String::new(),
        }
    }

    /// Report the hovered target. Staying on one target keeps its timer (its text may change);
    /// a new target restarts the delay.
    pub fn hover(&mut self, target: ActionId, text: &str, now: Instant) {
        if self.hover_target != Some(target) {
            self.hover_target = Some(target);
            self.started_at = Some(now);
        }
        if self.text != text {
            self.text = text.to_owned();
        }
    }

    /// Like [`Self::hover`], but a new target skips the delay while `now` is before `warm_until`, i.e.
    /// shortly after another tooltip was visible.
    pub fn hover_warm(&mut self, target: ActionId, text: &str, now: Instant, warm_until: impl Into<Option<Instant>>) {
        let fresh = self.hover_target != Some(target);
        self.hover(target, text, now);
        if fresh && warm_until.into().is_some_and(|t| now < t) {
            // Backdated; a process younger than the delay just waits out the rest of it.
            self.started_at = now.checked_sub(Duration::from_millis(self.delay_ms)).or(self.started_at);
        }
    }

    pub fn clear(&mut self) {
        self.hover_target = None;
        self.started_at = None;
        self.text.clear();
    }

    /// Time left before the tooltip is due; `None` when there is nothing to show.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.hover_target?;
        if self.text.trim().is_empty() {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.started_at?);
        Some(Duration::from_millis(self.delay_ms).saturating_sub(elapsed))
    }

    pub fn is_visible(&self, now: Instant) -> bool {
        self.remaining(now).is_some_and(|d| d.is_zero())
    }
}

/// Preferred side of the target a tooltip appears on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TipSide {
    #[default]
    Above,
    Below,
    Left,
    Right,
}

/// Center on `side` of `target`, or on the opposite side when there is no room, never leaving
/// `work_area`. All arguments share one unit.
pub fn place_tooltip(target: Rect, size: (f32, f32), work_area: Rect, gap: f32, side: TipSide) -> Rect {
    let (w, h) = size;
    let above = target.y - gap - h;
    let below = target.bottom() + gap;
    let left = target.x - gap - w;
    let right = target.right() + gap;
    let pick = |want: f32, fits: bool, other: f32| if fits { want } else { other };
    let centered_x = target.x + (target.w - w) * 0.5;
    let centered_y = target.y + (target.h - h) * 0.5;
    let (x, y) = match side {
        TipSide::Above => (centered_x, pick(above, above >= work_area.y, below)),
        TipSide::Below => (centered_x, pick(below, below + h <= work_area.bottom(), above)),
        TipSide::Left => (pick(left, left >= work_area.x, right), centered_y),
        TipSide::Right => (pick(right, right + w <= work_area.right(), left), centered_y),
    };
    clamp_into(Rect::new(x, y, w, h), work_area)
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.trim().lines().take(MAX_LINES)
}

fn line_height(tokens: &DesignTokens) -> f32 {
    (tokens.small_size * 1.45).ceil()
}

/// Tooltip size in DIPs.
pub fn tooltip_size(tokens: &DesignTokens, text: &str) -> (f32, f32) {
    let w = lines(text)
        .map(|l| estimate_text_width(l, tokens.small_size))
        .fold(0.0, f32::max);
    let n = lines(text).count().max(1) as f32;
    (
        (w + 2.0 * PAD_X).ceil().clamp(32.0, MAX_W),
        n * line_height(tokens) + 2.0 * PAD_Y,
    )
}

/// Build the tooltip card at `size` DIPs. Tooltips are click-through and carry no hits.
pub fn build_tooltip_scene(tokens: &DesignTokens, text: &str, size: (f32, f32)) -> Canvas<ActionId> {
    let mut c = Canvas::new(tokens.clone(), None);
    let (border, fg) = (c.pal.border, c.pal.text);
    popup_card(&mut c, Rect::new(0.0, 0.0, size.0, size.1), border);
    let lh = line_height(tokens);
    // Centering hides width estimate error on single lines; multi-line text reads better left aligned.
    let (pad, align) = if lines(text).nth(1).is_none() {
        (PAD_X * 0.5, Align::Center)
    } else {
        (PAD_X, Align::Left)
    };
    for (i, line) in lines(text).enumerate() {
        let r = Rect::new(pad, PAD_Y + i as f32 * lh, (size.0 - 2.0 * pad).max(0.0), lh);
        c.text(r, line, FontRole::Small, fg, align);
    }
    c
}

/// Click-through popup presenting a [`TooltipState`].
pub struct TooltipHost {
    pub state: TooltipState,
    pub side: TipSide,
    window: OverlayWindow,
    surface: LayeredSurface,
    /// Text, physical rect and DPI currently on screen.
    shown: Option<(String, [i32; 4], u32)>,
}

impl Default for TooltipHost {
    fn default() -> Self {
        Self {
            state: TooltipState::default(),
            side: TipSide::default(),
            window: OverlayWindow::new(OverlayKind::ClickThrough),
            surface: LayeredSurface::default(),
            shown: None,
        }
    }
}

impl TooltipHost {
    pub fn hwnd(&self) -> Option<HWND> {
        self.window.hwnd()
    }

    /// Show, move or hide to match `state`. `target` and `work_area` are physical pixels.
    pub fn sync(
        &mut self,
        gfx: &Gfx,
        tokens: &DesignTokens,
        target: Rect,
        work_area: Rect,
        dpi: u32,
        now: Instant,
    ) -> Result<()> {
        if !self.state.is_visible(now) {
            self.hide();
            return Ok(());
        }
        let scale = scale_of(dpi);
        let size = tooltip_size(tokens, &self.state.text);
        let placed = place_tooltip(target, phys_size(size, dpi), work_area, GAP * scale, self.side);
        let rect = to_win_rect(placed);
        let key = (
            self.state.text.clone(),
            [rect.left, rect.top, rect.right, rect.bottom],
            dpi,
        );
        if self.shown.as_ref() == Some(&key) {
            return Ok(());
        }
        let canvas = build_tooltip_scene(tokens, &self.state.text, (placed.w / scale, placed.h / scale));
        self.window.ensure_created()?;
        if let Some(transit) = self.reveal_transit(placed, target, scale) {
            self.window.begin_transit(transit);
        }
        if let Err(e) = present_popup(&mut self.surface, gfx, &self.window, rect, dpi, &canvas) {
            self.hide_now();
            self.surface.reset();
            return Err(e);
        }
        self.window.show_raised();
        self.shown = Some(key);
        Ok(())
    }

    /// Reveal for a tooltip about to show at `placed` (physical px); `None` for a warm swap, which
    /// repaints in place so moving between targets never re-runs the glide.
    fn reveal_transit(&self, placed: Rect, target: Rect, scale: f32) -> Option<Transit> {
        if self.shown.is_some() {
            return None;
        }
        // Glide away from the target: up when above it, down when below.
        let away = if placed.y < target.y { 1.0 } else { -1.0 };
        let from = Pose::new(0.0, away * GLIDE_DIP * scale, 0.0);
        let curve = Curve::EaseOut(Duration::from_millis(POPUP_MS));
        let rest = to_win_rect(placed);
        Some(Transit::new((rest.left, rest.top), from, Pose::REST, curve))
    }

    /// Force a repaint on the next [`Self::sync`], e.g. after a theme change.
    pub fn invalidate(&mut self) {
        self.shown = None;
    }

    /// Fade out (or stay hidden).
    pub fn hide(&mut self) {
        match self.shown.take() {
            Some((_, [left, top, ..], _)) => {
                let curve = Curve::EaseOut(Duration::from_millis(POPUP_MS));
                let from = self.window.pose();
                let to = Pose::new(from.dx, from.dy, 0.0);
                self.window.begin_transit(Transit::new((left, top), from, to, curve).hiding());
            }
            None if !self.window.exiting() => self.window.hide(),
            None => {}
        }
    }

    /// Hide at once, without the fade.
    pub fn hide_now(&mut self) {
        self.shown = None;
        self.window.hide();
        self.surface.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;

    const WA: Rect = Rect::new(0.0, 0.0, 1920.0, 1040.0);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn appears_only_after_delay() {
        let t0 = Instant::now();
        let mut s = TooltipState::new(400);
        assert!(!s.is_visible(t0));
        s.hover(ActionId(1), "Volume", t0);
        assert!(!s.is_visible(t0 + ms(399)));
        assert_eq!(s.remaining(t0 + ms(300)), Some(ms(100)));
        assert!(s.is_visible(t0 + ms(400)));
        s.clear();
        assert!(!s.is_visible(t0 + ms(9000)));
    }

    #[test]
    fn same_target_keeps_timer_and_new_target_restarts_it() {
        let t0 = Instant::now();
        let mut s = TooltipState::new(400);
        s.hover(ActionId(1), "50%", t0);
        s.hover(ActionId(1), "51%", t0 + ms(300));
        assert!(s.is_visible(t0 + ms(400)));
        assert_eq!(s.text, "51%");
        s.hover(ActionId(2), "Other", t0 + ms(500));
        assert!(!s.is_visible(t0 + ms(899)));
        assert!(s.is_visible(t0 + ms(900)));
    }

    #[test]
    fn empty_text_never_shows() {
        let t0 = Instant::now();
        let mut s = TooltipState::new(0);
        s.hover(ActionId(1), "  ", t0);
        assert!(!s.is_visible(t0 + ms(1000)));
    }

    #[test]
    fn placement_prefers_above_then_below() {
        let r = place_tooltip(Rect::new(900.0, 500.0, 40.0, 20.0), (100.0, 30.0), WA, 6.0, TipSide::Above);
        assert_eq!(r, Rect::new(870.0, 464.0, 100.0, 30.0));
        let r = place_tooltip(Rect::new(900.0, 0.0, 40.0, 32.0), (100.0, 30.0), WA, 6.0, TipSide::Above);
        assert_eq!(r.y, 38.0);
    }

    #[test]
    fn every_side_is_honoured_and_flips_at_the_edge() {
        let mid = Rect::new(900.0, 500.0, 40.0, 20.0);
        for (side, want) in [
            (TipSide::Below, (870.0, 526.0)),
            (TipSide::Left, (794.0, 495.0)),
            (TipSide::Right, (946.0, 495.0)),
        ] {
            let r = place_tooltip(mid, (100.0, 30.0), WA, 6.0, side);
            assert_eq!((r.x, r.y), want, "{side:?}");
        }
        let flip = |t, side| place_tooltip(t, (100.0, 30.0), WA, 6.0, side);
        assert_eq!(flip(Rect::new(900.0, 1000.0, 40.0, 40.0), TipSide::Below).y, 964.0);
        assert_eq!(flip(Rect::new(0.0, 500.0, 40.0, 40.0), TipSide::Left).x, 46.0);
        assert_eq!(flip(Rect::new(1880.0, 500.0, 40.0, 40.0), TipSide::Right).x, 1774.0);
    }

    #[test]
    fn warm_hover_skips_the_delay_only_for_new_targets() {
        let t0 = Instant::now() + ms(1000);
        let mut s = TooltipState::new(400);
        s.hover_warm(ActionId(1), "A", t0, None);
        assert!(!s.is_visible(t0));
        s.hover_warm(ActionId(1), "A", t0 + ms(10), t0 + ms(500));
        assert!(!s.is_visible(t0 + ms(10)), "an ongoing hover keeps its timer");
        s.hover_warm(ActionId(2), "B", t0 + ms(20), Some(t0 + ms(500)));
        assert!(s.is_visible(t0 + ms(20)));
        s.hover_warm(ActionId(3), "C", t0 + ms(600), t0 + ms(500));
        assert!(!s.is_visible(t0 + ms(600)), "cooled down");
    }

    #[test]
    fn placement_never_leaves_work_area() {
        for x in [-50.0, 0.0, 1900.0, 2500.0] {
            for y in [-50.0, 0.0, 1030.0, 2000.0] {
                for size in [(300.0, 40.0), (4000.0, 4000.0)] {
                    for side in [TipSide::Above, TipSide::Below, TipSide::Left, TipSide::Right] {
                        let r = place_tooltip(Rect::new(x, y, 24.0, 24.0), size, WA, 6.0, side);
                        assert!(inside(r, WA), "{r:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn warm_swap_repaints_without_re_reveal() {
        let mut host = TooltipHost::default();
        let target = Rect::new(900.0, 500.0, 40.0, 20.0);
        let placed = Rect::new(870.0, 464.0, 100.0, 30.0);
        let cold = host.reveal_transit(placed, target, 1.0).expect("first show reveals");
        assert_eq!(cold.pose().dy, GLIDE_DIP);
        host.shown = Some(("A".into(), [870, 464, 970, 494], 96));
        assert!(host.reveal_transit(Rect { x: 990.0, ..placed }, target, 1.0).is_none());
        host.hide_now();
        assert!(host.reveal_transit(placed, target, 1.0).is_some());
    }

    #[test]
    fn scene_is_circle_free_and_multiline() {
        let t = tokens();
        let text = "CPU 42%\nGPU 10%";
        let size = tooltip_size(&t, text);
        assert!(size.1 > tooltip_size(&t, "CPU").1);
        assert!(tooltip_size(&t, &"x".repeat(500)).0 <= MAX_W);
        let c = build_tooltip_scene(&t, text, size);
        assert_circle_free(&c.cmds);
        assert_eq!(c.cmds.len(), 4);
        assert!(c.hits.is_empty());
    }
}
