//! Button, toggle, segmented and slider controls.

use aether_types::DesignTokens;

use crate::scene::{inner_radius, mix, Align, Canvas, FontRole, Rect};

use super::{alpha, blend_t, centered_text, halo, ink_on, interact, lift_press, press_t, ring, scaled, Hit};
use crate::motion::ToggleThumb;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ButtonStyle {
    Primary,
    #[default]
    Secondary,
    Ghost,
    Danger,
}

/// Push button with an optional leading Fluent icon.
#[derive(Debug, Clone, Copy, Default)]
pub struct Button<'a> {
    pub label: &'a str,
    pub icon: Option<&'a str>,
    pub style: ButtonStyle,
    /// Pressed or latched state.
    pub active: bool,
    /// Animated hover progress; `None` follows the pointer immediately.
    pub glow: Option<f32>,
    /// Measured label width; `None` uses a font-size estimate to center icon + label.
    pub label_width: Option<f32>,
    /// Animated press progress (a `PRESS` spring; may dip below 0 on release); `None` = no squish.
    pub press: Option<f32>,
    /// Keyboard focus: the only state that draws the accent ring.
    pub focused: bool,
}

impl<'a> Button<'a> {
    pub fn new(label: &'a str, style: ButtonStyle) -> Self {
        Self {
            label,
            style,
            ..Self::default()
        }
    }

    pub fn icon(mut self, glyph: &'a str) -> Self {
        self.icon = Some(glyph);
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn glow(mut self, t: f32) -> Self {
        self.glow = Some(t);
        self
    }

    /// Animated press progress: scales to `0.96` at `1.0`, overshoots slightly past `1.0` below 0.
    pub fn press(mut self, p: f32) -> Self {
        self.press = Some(p);
        self
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Draw the button; a `None` action renders it disabled.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, action: Option<A>) -> Hit {
        let enabled = action.is_some();
        let hit = interact(c, rect, action);
        let t = if enabled { blend_t(self.glow, hit.hovered) } else { 0.0 };
        let squish = if enabled { press_t(self.press) } else { 0.0 };
        let press = blend_t(None, self.active && enabled).max(squish.clamp(0.0, 1.0));
        let p = c.pal;
        // Level-1 fills only: no stroke at rest or hover; the focus ring is the only outline.
        let (tint, base, over) = match self.style {
            ButtonStyle::Primary => (p.accent, p.accent, mix(p.accent, p.text, 0.12)),
            ButtonStyle::Secondary => (p.accent, p.pill_bg, p.pill_hover),
            ButtonStyle::Ghost => (p.accent, alpha(p.pill_hover, 0), p.pill_hover),
            ButtonStyle::Danger => (p.crit, alpha(p.crit, 0x24), alpha(p.crit, 0x48)),
        };
        let mut fill = mix(base, over, t);
        if press > 0.0 {
            fill = match self.style {
                ButtonStyle::Primary => mix(fill, p.panel_bg, 0.12),
                ButtonStyle::Danger => mix(fill, alpha(tint, 0x60), 0.6),
                _ => mix(fill, p.pill_hover, 0.6),
            };
        }
        let mut ink = match self.style {
            ButtonStyle::Primary => c.tokens.on_accent,
            ButtonStyle::Danger => p.crit,
            ButtonStyle::Secondary => p.text,
            ButtonStyle::Ghost => mix(p.readable_muted(p.panel_bg), p.text, t.max(press)),
        };
        if !enabled {
            fill = if self.style == ButtonStyle::Ghost { base } else { mix(base, alpha(p.pill_bg, 0x60), 0.7) };
            ink = alpha(p.muted, 0x80);
        }
        let radius = c.tokens.pill_radius;
        if self.focused && enabled {
            ring(c, rect, radius, tint, 1.0);
        }
        lift_press(c, rect, t, squish, |c| {
            c.fill(rect, radius, fill);

            let pad = scaled(&c.tokens, 10.0).min(rect.w * 0.2);
            match self.icon {
                Some(icon) if self.label.is_empty() => centered_text(c, rect, icon, FontRole::Icon, ink),
                Some(icon) => {
                    let icon_w = c.tokens.body_size * 1.35;
                    let gap = scaled(&c.tokens, 6.0);
                    let est = self.label.chars().count() as f32 * c.tokens.body_size * 0.56;
                    let label_w = self.label_width.unwrap_or(est);
                    let x = rect.x + ((rect.w - icon_w - gap - label_w) * 0.5).max(pad);
                    let text_x = x + icon_w + gap;
                    centered_text(c, Rect::new(x, rect.y, icon_w, rect.h), icon, FontRole::Icon, ink);
                    let text = Rect::new(text_x, rect.y, (rect.right() - 2.0 - text_x).max(0.0), rect.h);
                    c.text(text, self.label, FontRole::Body, ink, Align::Left);
                }
                None => centered_text(c, rect.inset(pad, 0.0), self.label, FontRole::Body, ink),
            }
        });
        hit
    }
}

/// On/off switch. Drive `position` / `press` from a [`ToggleThumb`] spring and a `PRESS` spring for
/// a gliding thumb that squashes while held.
#[derive(Debug, Clone, Copy, Default)]
pub struct Toggle {
    pub checked: bool,
    pub focused: bool,
    /// Animated thumb position; `None` snaps to `checked`.
    pub position: Option<f32>,
    /// Animated press progress; squashes the thumb width to `0.92` (height untouched).
    pub press: Option<f32>,
}

/// Thumb width kept at full press.
pub const TOGGLE_SQUASH: f32 = 0.92;

/// Resolved toggle geometry. Both radii satisfy the zero-circles cap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToggleLayout {
    pub track: Rect,
    pub track_radius: f32,
    pub thumb: Rect,
    pub thumb_radius: f32,
}

impl Toggle {
    pub fn new(checked: bool) -> Self {
        Self {
            checked,
            ..Self::default()
        }
    }

    /// Thumb travel from a [`ToggleThumb`] spring (overshoot is clamped by the layout).
    pub fn thumb(mut self, thumb: &ToggleThumb) -> Self {
        self.position = Some(thumb.t());
        self
    }

    /// Animated press progress (`PRESS` spring); squashes the thumb width only.
    pub fn press(mut self, p: f32) -> Self {
        self.press = Some(p);
        self
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Default `(width, height)` for the current UI scale.
    pub fn size(tokens: &DesignTokens) -> (f32, f32) {
        (scaled(tokens, 38.0), scaled(tokens, 20.0))
    }

    pub fn layout(tokens: &DesignTokens, rect: Rect, position: f32) -> ToggleLayout {
        Self::layout_pressed(tokens, rect, position, 0.0)
    }

    /// [`Self::layout`] with the thumb squashed horizontally by `press` about its own centre.
    pub fn layout_pressed(tokens: &DesignTokens, rect: Rect, position: f32, press: f32) -> ToggleLayout {
        let h = rect.h.max(0.0);
        let pad = (h * 0.15).min(3.0);
        let side = (h - 2.0 * pad).min(rect.w - 2.0 * pad).max(0.0);
        let travel = (rect.w - 2.0 * pad - side).max(0.0);
        let squash = 1.0 - (1.0 - TOGGLE_SQUASH) * press_t(Some(press)).clamp(0.0, 1.0);
        let thumb_w = side * squash;
        let thumb = Rect::new(
            rect.x + pad + travel * blend_t(Some(position), false) + (side - thumb_w) * 0.5,
            rect.y + pad,
            thumb_w,
            side,
        );
        let radius = tokens.pill_radius;
        ToggleLayout {
            track: rect,
            track_radius: rect.clamped_radius(radius),
            thumb,
            thumb_radius: thumb.clamped_radius(radius - pad),
        }
    }

    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, action: Option<A>) -> Hit {
        let enabled = action.is_some();
        let hit = interact(c, rect, action);
        let t = blend_t(self.position, self.checked);
        let press = if enabled { press_t(self.press) } else { 0.0 };
        let l = Self::layout_pressed(&c.tokens, rect, t, press);
        let p = c.pal;
        let hover = blend_t(None, hit.hovered && enabled);
        if self.focused && enabled {
            ring(c, l.track, l.track_radius, p.accent, 1.0);
        }
        let mut on = p.accent;
        let mut thumb = mix(mix(p.muted, p.text, hover), ink_on(p.accent), t);
        if !enabled {
            on = alpha(on, 0x60);
            thumb = alpha(thumb, 0x80);
        }
        // Borderless track: the off fill is one step up from the group, the on fill is accent.
        c.fill(l.track, l.track_radius, mix(p.pill_hover, on, t));
        c.fill(l.thumb, l.thumb_radius, thumb);
        hit
    }
}

/// Exclusive choice between a few short labels: one track with a raised thumb.
#[derive(Debug, Clone, Copy, Default)]
pub struct Segmented<'a> {
    pub items: &'a [&'a str],
    /// `None` draws no thumb, e.g. for a value outside the list.
    pub selected: Option<usize>,
}

impl Segmented<'_> {
    const INSET: f32 = 2.0;

    /// Intrinsic width for equally wide cells. `measure` returns a label's width in
    /// [`FontRole::Body`].
    pub fn width(&self, tokens: &DesignTokens, measure: impl Fn(&str) -> f32) -> f32 {
        let widest = self.items.iter().map(|t| measure(t)).fold(0.0, f32::max);
        let cell = (widest + scaled(tokens, 24.0)).ceil();
        cell * self.items.len() as f32 + 2.0 * Self::INSET
    }

    /// Rect of cell `i`; also the thumb when that cell is selected.
    pub fn cell_rect(&self, rect: Rect, i: usize) -> Rect {
        let inner = rect.inset(Self::INSET, Self::INSET);
        let w = inner.w / self.items.len().max(1) as f32;
        Rect::new(inner.x + i as f32 * w, inner.y, w, inner.h)
    }

    /// Draw the control and return the hovered cell, if any.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, action: impl Fn(usize) -> A) -> Option<usize> {
        self.draw_with_thumb(c, rect, None, action)
    }

    /// Resting thumb `x` for the selected cell: the target for a `THUMB` spring.
    pub fn thumb_x(&self, rect: Rect) -> Option<f32> {
        self.selected.filter(|&i| i < self.items.len()).map(|i| self.cell_rect(rect, i).x)
    }

    /// Like [`Self::draw`], with the thumb at the animated `thumb_x` (`None` = resting on the
    /// selected cell). Label ink crossfades by each cell's distance to the thumb.
    pub fn draw_with_thumb<A>(
        &self,
        c: &mut Canvas<A>,
        rect: Rect,
        thumb_x: Option<f32>,
        action: impl Fn(usize) -> A,
    ) -> Option<usize> {
        let p = c.pal;
        let (radius, track, thumb) = (c.tokens.pill_radius, p.pill_bg, c.tokens.control_hi);
        c.fill(rect, radius, track);
        let thumb_rect = self.thumb_x(rect).map(|rest_x| {
            let first = self.cell_rect(rect, 0);
            let last = self.cell_rect(rect, self.items.len().saturating_sub(1));
            let x = thumb_x.filter(|x| x.is_finite()).unwrap_or(rest_x).clamp(first.x, last.x);
            Rect { x, ..first }
        });
        if let Some(t) = thumb_rect {
            c.fill(t, inner_radius(radius, Self::INSET), alpha(thumb, 0xFF));
        }
        let mut hovered = None;
        let unselected_ink = p.readable_muted(track);
        for (i, label) in self.items.iter().enumerate() {
            let cell = self.cell_rect(rect, i);
            let hit = interact(c, cell, Some(action(i)));
            if hit.hovered {
                hovered = Some(i);
            }
            let near = thumb_rect.map_or(0.0, |t| (1.0 - (t.x - cell.x).abs() / cell.w.max(1.0)).clamp(0.0, 1.0));
            // Selection is shown by the thumb and ink only; the weight never shifts.
            let ink = mix(unselected_ink, p.text, near.max(blend_t(None, hit.hovered)));
            centered_text(c, cell, label, FontRole::Body, ink);
        }
        hovered
    }
}

/// Map a pointer `x` over `rect` to a value quantized to `step` increments from `min`.
///
/// A non-positive `step` is continuous. The result is always finite and never leaves
/// `[min, max]`; when `step` does not divide the range, the last whole step is the limit.
pub fn value_at_x(rect: Rect, min: f32, max: f32, step: f32, x: f32) -> f32 {
    let (lo, hi) = ordered(min, max);
    if rect.w <= 0.0 || hi <= lo {
        return lo;
    }
    let frac = (x - rect.x) / rect.w;
    let frac = if frac.is_nan() { 0.0 } else { f64::from(frac.clamp(0.0, 1.0)) };
    let (lo64, span) = (f64::from(lo), f64::from(hi) - f64::from(lo));
    let value = if step.is_finite() && step > 0.0 {
        let step = f64::from(step);
        let last = (span / step + 1e-4).floor();
        lo64 + (frac * span / step).round().min(last) * step
    } else {
        lo64 + frac * span
    };
    (value as f32).clamp(lo, hi)
}

fn ordered(min: f32, max: f32) -> (f32, f32) {
    let min = if min.is_finite() { min } else { 0.0 };
    let max = if max.is_finite() { max } else { min };
    (min.min(max), min.max(max))
}

/// Format a slider readout with just enough decimals for `step`, e.g. `"12px"` or `"0.25s"`.
pub fn format_value(value: f32, step: f32, suffix: &str) -> String {
    let value = if value.is_finite() { value } else { 0.0 };
    let decimals = if step.is_finite() && step > 0.0 {
        (0..3usize)
            .find(|&d| {
                let s = step * 10f32.powi(d as i32);
                s >= 0.999 && (s - s.round()).abs() < 1e-3
            })
            .unwrap_or(3)
    } else {
        2
    };
    let mut text = format!("{value:.decimals$}");
    if text.starts_with('-') && text.bytes().all(|b| matches!(b, b'-' | b'0' | b'.')) {
        text.remove(0);
    }
    text.push_str(suffix);
    text
}

/// Horizontal value slider with a trailing readout.
#[derive(Debug, Clone, Copy)]
pub struct Slider<'a> {
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub suffix: &'a str,
    /// Focused or currently dragged.
    pub active: bool,
    /// Animated drag/press progress; grows the handle to `1.1x` via a transform.
    pub press: Option<f32>,
    /// Readout opacity; `None` always shows it, `Some(press)` fades it in only while dragging.
    pub readout_alpha: Option<f32>,
}

/// Handle scale at full press.
pub const SLIDER_PRESS_SCALE: f32 = 1.1;

/// Resolved slider geometry; pass `track` to [`value_at_x`] while dragging.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderLayout {
    pub track: Rect,
    pub fill: Rect,
    pub handle: Rect,
    pub readout: Rect,
    pub hit: Rect,
}

impl<'a> Slider<'a> {
    pub fn new(value: f32, min: f32, max: f32, step: f32, suffix: &'a str) -> Self {
        Self {
            value,
            min,
            max,
            step,
            suffix,
            active: false,
            press: None,
            readout_alpha: None,
        }
    }

    pub fn press(mut self, p: f32) -> Self {
        self.press = Some(p);
        self
    }

    pub fn readout_alpha(mut self, a: f32) -> Self {
        self.readout_alpha = Some(a);
        self
    }

    /// Filled portion of the track in `[0, 1]`.
    pub fn fraction(&self) -> f32 {
        let (lo, hi) = ordered(self.min, self.max);
        if hi > lo && self.value.is_finite() {
            ((self.value - lo) / (hi - lo)).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    pub fn readout(&self) -> String {
        format_value(self.value, self.step, self.suffix)
    }

    pub fn layout(&self, tokens: &DesignTokens, rect: Rect) -> SliderLayout {
        let (w, h) = (rect.w.max(0.0), rect.h.max(0.0));
        let readout_w = scaled(tokens, 58.0).min(w * 0.35);
        let hit = Rect::new(rect.x, rect.y, w - readout_w, h);
        let handle_w = scaled(tokens, 10.0).min(hit.w);
        let handle_h = scaled(tokens, 18.0).min(h);
        let track_h = scaled(tokens, 4.0).min(h);
        let cy = rect.y + h * 0.5;
        // Inset so the handle stays inside `hit` while its center maps linearly onto the track.
        let track = Rect::new(
            hit.x + handle_w * 0.5,
            cy - track_h * 0.5,
            hit.w - handle_w,
            track_h,
        );
        let fill_w = track.w * self.fraction();
        SliderLayout {
            track,
            fill: Rect { w: fill_w, ..track },
            handle: Rect::new(track.x + fill_w - handle_w * 0.5, cy - handle_h * 0.5, handle_w, handle_h),
            readout: Rect::new(hit.right(), rect.y, readout_w, h),
            hit,
        }
    }

    /// Value under pointer `x` for a slider drawn into `rect`.
    pub fn value_at(&self, tokens: &DesignTokens, rect: Rect, x: f32) -> f32 {
        value_at_x(self.layout(tokens, rect).track, self.min, self.max, self.step, x)
    }

    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, action: Option<A>) -> Hit {
        let enabled = action.is_some();
        let l = self.layout(&c.tokens, rect);
        let hit = interact(c, l.hit, action);
        let p = c.pal;
        let hover = blend_t(None, hit.hovered);
        let active = self.active && enabled;
        let (accent, text) = if enabled {
            (p.accent, mix(p.muted, p.text, hover.max(blend_t(None, active))))
        } else {
            (alpha(p.accent, 0x60), alpha(p.muted, 0x80))
        };
        c.fill(l.track, l.track.h, p.pill_hover);
        if l.fill.w > 0.5 {
            c.fill(l.fill, l.track.h, accent);
        }
        let radius = c.tokens.pill_radius;
        let press = if enabled { press_t(self.press).clamp(0.0, 1.0) } else { 0.0 };
        if active {
            ring(c, l.handle, radius, p.accent, 1.0);
        }
        c.with_transform(l.handle, 1.0 + (SLIDER_PRESS_SCALE - 1.0) * press, (0.0, 0.0), |c| {
            halo(c, l.handle, radius, p.accent, hover.max(press));
            c.fill(l.handle, radius, accent);
            c.stroke(l.handle, radius, alpha(p.panel_bg, 0xC0), 1.0);
        });
        let shown = blend_t(self.readout_alpha, true);
        if shown > 0.0 {
            let a = ((text & 0xFF) as f32 * shown).round() as u8;
            c.text(l.readout, self.readout(), FontRole::Mono, alpha(text, a), Align::Right);
        }
        hit
    }
}

/// Control Center tile: 156x64 r12 group squircle (`pill_bg`, no stroke) with a leading 32x32 r8
/// icon squircle (accent + `ink_on(accent)` when on, `pill_hover` when off), a Body title and a
/// Small muted state line. The whole tile toggles; a tile that cannot act is hidden by the caller.
#[derive(Debug, Clone, Copy, Default)]
pub struct ControlTile<'a> {
    pub icon: &'a str,
    pub label: &'a str,
    /// State line (SSID, device, percentage); `None` shows "On" / "Off".
    pub detail: Option<&'a str>,
    pub on: bool,
    /// Animated on/off blend; `None` follows `on` instantly.
    pub blend: Option<f32>,
    /// Animated hover progress; `None` follows the pointer.
    pub glow: Option<f32>,
    /// Keyboard focus: the only state that draws an outline.
    pub focused: bool,
}

/// Resolved [`ControlTile`] geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlTileLayout {
    pub tile: Rect,
    pub tile_radius: f32,
    pub icon: Rect,
    pub icon_radius: f32,
    pub title: Rect,
    pub state: Rect,
}

impl<'a> ControlTile<'a> {
    /// Design size in DIPs before UI scale.
    pub const SIZE_DIP: (f32, f32) = (156.0, 64.0);

    pub fn new(icon: &'a str, label: &'a str, on: bool) -> Self {
        Self { icon, label, on, ..Self::default() }
    }

    /// Intrinsic `(width, height)` for the current UI scale.
    pub fn size(tokens: &DesignTokens) -> (f32, f32) {
        (scaled(tokens, Self::SIZE_DIP.0), scaled(tokens, Self::SIZE_DIP.1))
    }

    pub fn layout(tokens: &DesignTokens, rect: Rect) -> ControlTileLayout {
        let pad = scaled(tokens, 12.0).min(rect.w * 0.2).min(rect.h * 0.25);
        let side = scaled(tokens, 32.0).min(rect.h - 2.0 * pad).min(rect.w - 2.0 * pad).max(0.0);
        let icon = Rect::new(rect.x + pad, rect.y + (rect.h - side) * 0.5, side, side);
        let x = icon.right() + pad;
        let w = (rect.right() - pad - x).max(0.0);
        let line = (tokens.body_size * 1.35).round();
        let small = (tokens.small_size * 1.35).round();
        let top = rect.y + ((rect.h - line - small) * 0.5).max(0.0);
        ControlTileLayout {
            tile: rect,
            tile_radius: rect.clamped_radius(scaled(tokens, 12.0)),
            icon,
            icon_radius: icon.clamped_radius(scaled(tokens, 8.0)),
            title: Rect::new(x, top, w, line),
            state: Rect::new(x, top + line, w, small),
        }
    }

    /// Draws the tile into `rect` and registers `action` on it.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, action: Option<A>) -> Hit {
        let enabled = action.is_some();
        let hit = interact(c, rect, action);
        let t = blend_t(self.blend, self.on);
        let hover = if enabled { blend_t(self.glow, hit.hovered) } else { 0.0 };
        let p = c.pal;
        let l = Self::layout(&c.tokens, rect);
        if self.focused && enabled {
            ring(c, l.tile, l.tile_radius, p.accent, 1.0);
        }
        c.fill(l.tile, l.tile_radius, mix(p.pill_bg, p.pill_hover, hover * 0.6));
        c.fill(l.icon, l.icon_radius, mix(p.pill_hover, p.accent, t));
        centered_text(c, l.icon, self.icon, FontRole::Icon, mix(p.text, ink_on(p.accent), t));
        c.text(l.title, self.label, FontRole::Body, p.text, Align::Left);
        let state = self.detail.unwrap_or(if self.on { "On" } else { "Off" });
        c.text(l.state, state, FontRole::Small, p.muted, Align::Left);
        hit
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::{hit_test, Cmd};

    const TRACK: Rect = Rect::new(10.0, 0.0, 100.0, 4.0);

    #[test]
    fn control_tile_fills_icon_squircle_when_on_and_registers_hit() {
        let mut c = canvas::<u8>(None);
        let (w, h) = ControlTile::size(&c.tokens);
        assert_eq!((w, h), (156.0, 64.0));
        let rect = Rect::new(0.0, 0.0, w, h);
        let tile = ControlTile { detail: Some("Home"), ..ControlTile::new("\u{E701}", "Wi-Fi", true) };
        tile.draw(&mut c, rect, Some(7));
        assert_eq!(c.hits.len(), 1);
        let p = c.pal;
        let l = ControlTile::layout(&c.tokens, rect);
        assert_eq!((l.icon.w, l.icon.h, l.icon_radius, l.tile_radius), (32.0, 32.0, 8.0, 12.0));
        assert!(matches!(c.cmds[0], Cmd::FillRect { rect: r, color, .. } if r == rect && color == p.pill_bg));
        assert!(matches!(c.cmds[1], Cmd::FillRect { rect: r, color, .. } if r == l.icon && color == p.accent));
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. })), "tiles are borderless");
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { text, role: FontRole::Body, .. } if &**text == "Wi-Fi")));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { text, role: FontRole::Small, color, .. }
            if &**text == "Home" && *color == p.muted)));
        let mut c = canvas::<u8>(None);
        ControlTile::new("\u{E702}", "Bluetooth", false).draw(&mut c, rect, None::<u8>);
        assert!(c.hits.is_empty());
        assert!(matches!(c.cmds[1], Cmd::FillRect { color, .. } if color == p.pill_hover));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { text, .. } if &**text == "Off")));
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn slider_quantizes_and_clamps() {
        assert_eq!(value_at_x(TRACK, 0.0, 100.0, 5.0, 10.0), 0.0);
        assert_eq!(value_at_x(TRACK, 0.0, 100.0, 5.0, 42.0), 30.0);
        assert_eq!(value_at_x(TRACK, 0.0, 100.0, 5.0, 43.0), 35.0);
        assert_eq!(value_at_x(TRACK, 0.0, 100.0, 5.0, -999.0), 0.0);
        assert_eq!(value_at_x(TRACK, 0.0, 100.0, 5.0, 999.0), 100.0);
        assert_eq!(value_at_x(TRACK, 0.0, 1.0, 0.1, 40.0), 0.3);
        assert_eq!(value_at_x(TRACK, 0.0, 1.0, 0.1, 110.0), 1.0);
        // Steps are anchored at `min`, and a partial trailing step is unreachable.
        assert_eq!(value_at_x(TRACK, 1.0, 10.0, 4.0, 110.0), 9.0);
        assert_eq!(value_at_x(TRACK, 0.0, 10.0, 4.0, 110.0), 8.0);
    }

    #[test]
    fn slider_survives_degenerate_input() {
        assert_eq!(value_at_x(TRACK, 0.0, 10.0, 0.0, 35.0), 2.5);
        assert_eq!(value_at_x(TRACK, 0.0, 10.0, 1.0, f32::NAN), 0.0);
        assert_eq!(value_at_x(TRACK, 0.0, 10.0, f32::NAN, 35.0), 2.5);
        assert_eq!(value_at_x(Rect::default(), 3.0, 10.0, 1.0, 35.0), 3.0);
        assert_eq!(value_at_x(TRACK, 4.0, 4.0, 1.0, 35.0), 4.0);
        assert_eq!(value_at_x(TRACK, 10.0, 0.0, 1.0, 110.0), 10.0);
        let s = Slider::new(f32::NAN, 0.0, 1.0, 0.1, "");
        assert_eq!(s.fraction(), 0.0);
        assert_eq!(s.readout(), "0.0");
    }

    #[test]
    fn slider_readout_matches_step_precision() {
        assert_eq!(format_value(12.4, 1.0, "px"), "12px");
        assert_eq!(format_value(0.5, 0.1, "x"), "0.5x");
        assert_eq!(format_value(0.25, 0.05, "s"), "0.25s");
        assert_eq!(format_value(2.5, 2.5, ""), "2.5");
        assert_eq!(format_value(-0.01, 1.0, "%"), "0%");
    }

    #[test]
    fn slider_handle_roundtrips_through_pointer_math() {
        let mut c = canvas::<u32>(None);
        let rect = Rect::new(20.0, 10.0, 260.0, 28.0);
        for v in [0.0, 25.0, 60.0, 100.0] {
            let s = Slider::new(v, 0.0, 100.0, 5.0, "%");
            let l = s.layout(&c.tokens, rect);
            assert_eq!(s.value_at(&c.tokens, rect, l.handle.x + l.handle.w * 0.5), v);
            assert!(l.handle.x >= l.hit.x - 0.01 && l.handle.right() <= l.hit.right() + 0.01);
            assert!(l.readout.right() <= rect.right() + 0.01);
            assert_eq!(s.draw(&mut c, rect, Some(1)).rect, l.hit);
        }
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn toggle_is_never_circular() {
        let mut c = canvas::<u32>(None);
        c.tokens.pill_radius = 14.0;
        for (w, h) in [(38.0, 20.0), (20.0, 20.0), (60.0, 32.0), (4.0, 2.0), (0.0, 0.0)] {
            for pos in [0.0, 0.5, 1.0, f32::NAN, 9.0] {
                let rect = Rect::new(5.0, 5.0, w, h);
                let l = Toggle::layout(&c.tokens, rect, pos);
                let cap = |r: Rect| 0.4 * r.w.min(r.h) + 1e-3;
                assert!(l.track_radius <= cap(l.track) && l.thumb_radius <= cap(l.thumb));
                if h > 0.0 {
                    assert!(l.track_radius < 0.5 * l.track.w.min(l.track.h));
                    assert!(l.thumb_radius < 0.5 * l.thumb.w.min(l.thumb.h));
                }
                assert!(l.thumb.x >= rect.x && l.thumb.right() <= rect.right() + 1e-3);
            }
        }
        let toggle = Toggle { checked: true, focused: true, position: None, press: Some(1.0) };
        toggle.draw(&mut c, Rect::new(0.0, 0.0, 38.0, 20.0), Some(1));
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn toggle_follows_thumb_spring_and_is_borderless_without_focus() {
        let mut thumb = ToggleThumb::new(false);
        thumb.set(true);
        thumb.step(1.0 / 60.0);
        let mid = thumb.t();
        assert!(mid > 0.0 && mid < 1.0);
        let rect = Rect::new(0.0, 0.0, 38.0, 20.0);
        let mut c = canvas::<u32>(Some((5.0, 5.0)));
        Toggle::new(true).thumb(&thumb).press(0.5).draw(&mut c, rect, Some(1));
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. })), "hover adds no outline");
        let l = Toggle::layout_pressed(&c.tokens, rect, mid, 0.5);
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::FillRect { rect: r, .. } if *r == l.thumb)));
        let rest = Toggle::layout(&c.tokens, rect, 0.0).thumb;
        assert!(l.thumb.x > rest.x && l.thumb.w < rest.w);
        let mut c = canvas::<u32>(None);
        Toggle::new(false).focused(true).draw(&mut c, rect, Some(1));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { width, .. } if *width == 2.0)), "focus ring");
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn toggle_squashes_thumb_width_only() {
        let c = canvas::<u32>(None);
        let rect = Rect::new(0.0, 0.0, 40.0, 20.0);
        let rest = Toggle::layout(&c.tokens, rect, 0.0);
        let pressed = Toggle::layout_pressed(&c.tokens, rect, 0.0, 1.0);
        assert!((pressed.thumb.w - rest.thumb.w * TOGGLE_SQUASH).abs() < 1e-4);
        assert_eq!(pressed.thumb.h, rest.thumb.h);
        let mid = |r: Rect| r.x + r.w * 0.5;
        assert!((mid(pressed.thumb) - mid(rest.thumb)).abs() < 1e-4);
        assert!(pressed.thumb_radius <= 0.4 * pressed.thumb.w.min(pressed.thumb.h) + 1e-3);
    }

    #[test]
    fn segmented_thumb_glides_and_crossfades_ink() {
        let items = ["One", "Two", "Three"];
        let seg = Segmented { items: &items, selected: Some(2) };
        let rect = Rect::new(0.0, 0.0, 300.0, 30.0);
        let (a, b) = (seg.cell_rect(rect, 0), seg.cell_rect(rect, 1));
        assert_eq!(seg.thumb_x(rect), Some(seg.cell_rect(rect, 2).x));
        let mut c = canvas::<usize>(None);
        seg.draw_with_thumb(&mut c, rect, Some((a.x + b.x) * 0.5), |i| i);
        let thumb = c
            .cmds
            .iter()
            .find_map(|k| match k {
                Cmd::FillRect { rect: r, .. } if r.w < rect.w => Some(*r),
                _ => None,
            })
            .unwrap();
        assert_eq!(thumb.x, (a.x + b.x) * 0.5);
        let ink = |label: &str| {
            c.cmds
                .iter()
                .find_map(|k| match k {
                    Cmd::Text { text, color, .. } if &**text == label => Some(*color),
                    _ => None,
                })
                .unwrap()
        };
        let p = c.pal;
        assert_eq!(ink("Three"), p.muted, "far from the thumb");
        assert_eq!(ink("One"), ink("Two"), "half way between both");
        assert_ne!(ink("One"), p.muted);
        // Out of range thumbs are clamped to the track.
        let mut c = canvas::<usize>(None);
        seg.draw_with_thumb(&mut c, rect, Some(-500.0), |i| i);
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::FillRect { rect: r, .. } if r.x == a.x && r.w < rect.w)));
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn button_keeps_target_still_and_changes_fill_on_hover_and_press() {
        let rect = Rect::new(0.0, 0.0, 120.0, 32.0);
        let stroked = |c: &Canvas<u32>| c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. }));
        let mut c = canvas::<u32>(None);
        Button::new("Save", ButtonStyle::Secondary).draw(&mut c, rect, Some(1));
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::PushTransform { .. })), "rest buttons are transform-free");
        let p = c.pal;
        assert!(matches!(c.cmds[0], Cmd::FillRect { color, .. } if color == p.pill_bg), "level-1 rest fill");
        assert!(!stroked(&c), "no stroke at rest");
        let mut c = canvas::<u32>(Some((5.0, 5.0)));
        Button::new("Save", ButtonStyle::Secondary).draw(&mut c, rect, Some(1));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::FillRect { color, .. } if *color == p.pill_hover)));
        assert!(!stroked(&c), "no stroke on hover");
        let mut c = canvas::<u32>(Some((5.0, 5.0)));
        Button::new("Save", ButtonStyle::Secondary).press(1.0).draw(&mut c, rect, Some(1));
        assert!(
            !c.cmds.iter().any(|k| matches!(k, Cmd::PushTransform { .. })),
            "press keeps target and label still per DESIGN.md"
        );
        assert_eq!(c.hits[0].0, rect, "hit region stays at rest geometry");
        assert_no_circles(&c.cmds);
        let mut c = canvas::<u32>(None);
        Button::new("Save", ButtonStyle::Secondary).focused(true).draw(&mut c, rect, Some(1));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { width, .. } if *width == 2.0)), "focus ring");
    }

    #[test]
    fn slider_handle_grows_on_press_and_readout_fades() {
        let rect = Rect::new(0.0, 0.0, 260.0, 28.0);
        let mut c = canvas::<u32>(None);
        Slider::new(50.0, 0.0, 100.0, 1.0, "%").press(1.0).readout_alpha(0.0).draw(&mut c, rect, Some(1));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::PushTransform { scale, .. } if (*scale - 1.1).abs() < 1e-6)));
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::Text { .. })), "readout hidden at rest");
        let mut c = canvas::<u32>(None);
        Slider::new(50.0, 0.0, 100.0, 1.0, "%").draw(&mut c, rect, Some(1));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { text, .. } if &**text == "50%")));
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn toggle_thumb_moves_when_checked() {
        let c = canvas::<u32>(None);
        let rect = Rect::new(0.0, 0.0, 40.0, 20.0);
        assert!(Toggle::layout(&c.tokens, rect, 1.0).thumb.x > Toggle::layout(&c.tokens, rect, 0.0).thumb.x);
    }

    #[test]
    fn segmented_has_one_thumb_and_a_hit_per_cell() {
        let items = ["Top", "Bottom", "Left"];
        let seg = Segmented { items: &items, selected: Some(1) };
        let rect = Rect::new(10.0, 10.0, 240.0, 30.0);
        let mut c = canvas(Some((20.0, 20.0)));
        assert_eq!(seg.draw(&mut c, rect, |i| i), Some(0));
        for i in 0..3 {
            let r = seg.cell_rect(rect, i);
            assert_eq!(hit_test(&c.hits, (r.x + r.w * 0.5, r.y + r.h * 0.5)), Some(i));
            assert!(r.x >= rect.x && r.right() <= rect.right() + 1e-3);
        }
        let fills = c.cmds.iter().filter(|k| matches!(k, Cmd::FillRect { .. })).count();
        assert_eq!(fills, 2, "one track and one thumb");
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. })));
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::Text { role: FontRole::BodyBold, .. })), "no bold on selection");
        assert_no_circles(&c.cmds);
        let w = seg.width(&c.tokens, |t| t.len() as f32 * 7.0);
        assert!(w >= 3.0 * 42.0);

        let mut c = canvas(None);
        Segmented { items: &items, selected: None }.draw(&mut c, rect, |i| i);
        assert_eq!(c.cmds.iter().filter(|k| matches!(k, Cmd::FillRect { .. })).count(), 1);
    }

    #[test]
    fn button_hits_hovers_and_disables() {
        let rect = Rect::new(0.0, 0.0, 120.0, 32.0);
        for style in [ButtonStyle::Primary, ButtonStyle::Secondary, ButtonStyle::Ghost, ButtonStyle::Danger] {
            let mut c = canvas(Some((5.0, 5.0)));
            let hit = Button::new("Save", style).icon("\u{E74E}").active(true).draw(&mut c, rect, Some(7u32));
            assert!(hit.hovered && hit.clicked((60.0, 16.0)) && !hit.clicked((121.0, 16.0)));
            assert_eq!(hit_test(&c.hits, (60.0, 16.0)), Some(7));
            assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. })), "{style:?}: outline only on focus");
            assert_no_circles(&c.cmds);

            let mut c = canvas::<u32>(Some((5.0, 5.0)));
            let hit = Button::new("Save", style).draw(&mut c, rect, None);
            assert!(c.hits.is_empty() && !hit.hovered && !hit.clicked((5.0, 5.0)));
        }
    }
}
