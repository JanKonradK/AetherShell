//! Reusable interactive UI widgets composed from circle-free [`Canvas`] primitives.
//!
//! Widgets are plain descriptors: build one, then `draw` it into a rect. Layout and value math is
//! exposed as pure functions so surfaces can reuse it for dragging, and tests need no device.

pub mod collections;
pub mod controls;
pub mod data;
pub mod icon_picker;
pub mod input;
pub mod surface;
pub mod virtualized;

pub use collections::{
    Dropdown, DropdownLayout, EditableList, ListAction, ListRow, ListRowOutput, ListRowStyle, RowLayout, TabItem,
    TabStripMode, Tabs,
};
pub use controls::{
    format_value, value_at_x, Button, ButtonStyle, ControlTile, ControlTileLayout, Segmented, Slider, SliderLayout,
    Toggle, ToggleLayout,
};
pub use data::{clamp_scroll, max_scroll, ScrollArea};
pub use icon_picker::{is_valid_custom_glyph, IconPicker, IconPreset, FLUENT_ICONS};
pub use input::{scroll_to_caret, TextInputOutput, TextInputWidget};
pub use surface::{draw_luminous_aura, Badge, Card, SectionHeader, Tone, CARD_RADIUS_DIP};
pub use virtualized::VirtualList;

use aether_types::{DesignTokens, ThemePalette};

use crate::motion::{preset, Preset, Spring};
use crate::scene::{Align, Canvas, Cmd, FontRole, Rect};

pub const GLYPH_UP: &str = "\u{E70E}";
pub const GLYPH_DOWN: &str = "\u{E70D}";
pub const GLYPH_REMOVE: &str = "\u{E711}";
pub const GLYPH_ADD: &str = "\u{E710}";
pub const GLYPH_CHECK: &str = "\u{E73E}";

/// Interactive result of drawing a widget: the visible hit region and its hover state.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Hit {
    /// Clipped interactive region; empty when disabled or scrolled out of view.
    pub rect: Rect,
    pub hovered: bool,
}

impl Hit {
    /// Whether a click at `pt` activates the widget.
    pub fn clicked(&self, pt: (f32, f32)) -> bool {
        self.rect.contains(pt)
    }
}

/// Clip active on a canvas whose clips were pushed with `begin_clip` / [`with_clip`].
pub(crate) fn active_clip<A>(c: &Canvas<A>) -> Option<Rect> {
    c.cmds.iter().rev().find_map(|cmd| match cmd {
        Cmd::PushClip(r) => Some(Some(*r)),
        Cmd::PopClip => Some(None),
        _ => None,
    })?
}

/// Draw inside `rect`, intersected with any enclosing clip, then restore the enclosing clip.
///
/// [`Canvas`] tracks a single clip level, so nesting is flattened into sibling clips, keeping
/// push/pop commands balanced and hit regions confined to what is actually visible.
pub fn with_clip<A, R>(c: &mut Canvas<A>, rect: Rect, draw: impl FnOnce(&mut Canvas<A>) -> R) -> R {
    let outer = active_clip(c);
    let clip = match outer {
        Some(o) => {
            c.end_clip();
            o.intersect(&rect).unwrap_or(Rect::new(rect.x, rect.y, 0.0, 0.0))
        }
        None => rect,
    };
    c.begin_clip(clip);
    let out = draw(c);
    c.end_clip();
    if let Some(o) = outer {
        c.begin_clip(o);
    }
    out
}

/// Register a hit target (when `action` is present) and resolve its visible region.
pub(crate) fn interact<A>(c: &mut Canvas<A>, rect: Rect, action: Option<A>) -> Hit {
    let Some(action) = action else {
        return Hit::default();
    };
    let visible = match active_clip(c) {
        Some(clip) => clip.intersect(&rect),
        None => (rect.w > 0.0 && rect.h > 0.0).then_some(rect),
    };
    let Some(visible) = visible else {
        return Hit::default();
    };
    c.hit(visible, action);
    Hit {
        rect: visible,
        hovered: c.hovered(&visible),
    }
}

/// Scale a design-time DIP length by the user's UI scale.
pub(crate) fn scaled(tokens: &DesignTokens, v: f32) -> f32 {
    v * tokens.ui_scale
}

pub(crate) fn alpha(color: u32, a: u8) -> u32 {
    ThemePalette::with_alpha(color, a)
}

/// Near-black or near-white ink, whichever reads better on `bg`.
pub(crate) fn ink_on(bg: u32) -> u32 {
    let (r, g, b, _) = ThemePalette::to_rgba_f32(bg);
    if 0.299 * r + 0.587 * g + 0.114 * b > 0.55 {
        0x1012_16FF
    } else {
        0xFFFF_FFFF
    }
}

/// `None` follows `on` instantly; a supplied animation value is sanitized into `[0, 1]`.
pub(crate) fn blend_t(anim: Option<f32>, on: bool) -> f32 {
    match anim {
        Some(t) if t.is_finite() => t.clamp(0.0, 1.0),
        _ => f32::from(u8::from(on)),
    }
}

/// Hover lift in DIPs at full hover.
pub const LIFT_DIP: f32 = 1.0;
/// Scale lost at full press (`1 - 0.04 = 0.96`).
pub const PRESS_SQUISH: f32 = 0.04;

/// Press progress for transforms: unlike [`blend_t`] it keeps a spring's release overshoot
/// (slightly negative values scale just past 1.0), bounded so bad input cannot distort.
pub(crate) fn press_t(anim: Option<f32>) -> f32 {
    match anim {
        Some(p) if p.is_finite() => p.clamp(-0.5, 1.25),
        _ => 0.0,
    }
}

/// Draws `f` while keeping the target and label still (`DESIGN.md` §8: press/hover change fill,
/// never shift or scale text/targets). Kept as a compatibility helper for callers.
pub fn lift_press<A, R>(c: &mut Canvas<A>, _rect: Rect, _hover: f32, _press: f32, f: impl FnOnce(&mut Canvas<A>) -> R) -> R {
    f(c)
}

/// Soft 1 px accent halo just outside `rect`, `0x30` alpha at full `hover` (replaces the hover ring).
pub fn halo<A>(c: &mut Canvas<A>, rect: Rect, radius: f32, color: u32, hover: f32) {
    let a = (hover.clamp(0.0, 1.0) * 48.0).round() as u8;
    if a > 0 {
        let r = rect.inset(-1.0, -1.0);
        c.stroke(r, radius + 1.0, alpha(color, a), 1.0);
    }
}

/// One shared hover/selection highlight per list that springs between rows instead of jumping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glide {
    pub x: Spring,
    pub y: Spring,
    pub w: Spring,
    pub h: Spring,
    shown: bool,
}

impl Default for Glide {
    fn default() -> Self {
        let s = preset::GLIDE.spring(0.0);
        Self { x: s, y: s, w: s, h: s, shown: false }
    }
}

impl Glide {
    /// Springs towards `target`; the first target (or any while `!animate`) is taken instantly.
    pub fn to(&mut self, target: Rect, animate: bool) {
        self.to_with(target, animate, preset::GLIDE);
    }

    pub fn to_with(&mut self, target: Rect, animate: bool, p: Preset) {
        let first = !self.shown;
        self.shown = true;
        for (s, v) in self.springs_mut().into_iter().zip([target.x, target.y, target.w, target.h]) {
            s.retune(p);
            if animate && !first {
                s.set(v);
            } else {
                s.snap(v);
            }
        }
    }

    /// Forgets the position, so the next target appears in place.
    pub fn hide(&mut self) {
        self.shown = false;
    }

    pub fn shown(&self) -> bool {
        self.shown
    }

    /// Current rect, or `None` before the first target.
    pub fn rect(&self) -> Option<Rect> {
        self.shown.then(|| Rect::new(self.x.x, self.y.x, self.w.x.max(0.0), self.h.x.max(0.0)))
    }

    pub fn target(&self) -> Option<Rect> {
        self.shown.then(|| Rect::new(self.x.target, self.y.target, self.w.target, self.h.target))
    }

    /// Advances by `dt`; `true` while moving.
    pub fn step(&mut self, dt: f32) -> bool {
        self.springs_mut().into_iter().fold(false, |m, s| s.step(dt) | m)
    }

    pub fn settled(&self) -> bool {
        [self.x, self.y, self.w, self.h].iter().all(Spring::settled)
    }

    fn springs_mut(&mut self) -> [&mut Spring; 4] {
        [&mut self.x, &mut self.y, &mut self.w, &mut self.h]
    }
}

/// Standard `DESIGN.md` keyboard focus outline (2 DIP stroke with 2 DIP gap outside `rect`).
pub fn focus_ring<A>(c: &mut Canvas<A>, rect: Rect, radius: f32, color: u32) {
    ring(c, rect, radius, color, 1.0);
}

/// Stroke width of a focus ring; no other accent outline around a target is this thick (`uia` finds the
/// focus by it).
pub(crate) const RING_W: f32 = 2.0;

/// Outer accent focus ring (`DESIGN.md` §6: 2-unit outline with a 2-unit gap, full contrast).
pub(crate) fn ring<A>(c: &mut Canvas<A>, rect: Rect, radius: f32, color: u32, strength: f32) {
    let a = (strength.clamp(0.0, 1.0) * 255.0).round() as u8;
    if a > 0 {
        c.stroke(rect.inset(-3.0, -3.0), radius + 3.0, alpha(color, a), RING_W);
    }
}

pub(crate) fn centered_text<A>(c: &mut Canvas<A>, rect: Rect, text: &str, role: FontRole, color: u32) {
    c.text(rect, text, role, color, Align::Center);
}

#[cfg(test)]
pub(crate) mod test_util {
    use super::*;
    use aether_types::Config;

    pub fn canvas<A>(mouse: Option<(f32, f32)>) -> Canvas<A> {
        Canvas::new(DesignTokens::from_config(&Config::default()), mouse)
    }

    /// Every emitted rounded primitive must obey the zero-circles radius cap. Transforms only scale
    /// uniformly, so the cap holds in device space too; they must come in balanced pairs.
    pub fn assert_no_circles(cmds: &[Cmd]) {
        crate::scene::assert_transforms_balanced(cmds);
        for cmd in cmds {
            if let Some((rect, radius)) = cmd.rounded_shape() {
                assert!(radius <= 0.4 * rect.w.min(rect.h).max(0.0) + 1e-3, "circular: {cmd:?}");
            }
        }
    }

    pub fn assert_clips_balanced(cmds: &[Cmd]) {
        let mut depth = 0i32;
        for cmd in cmds {
            match cmd {
                Cmd::PushClip(_) => depth += 1,
                Cmd::PopClip => depth -= 1,
                _ => {}
            }
            assert!((0..=1).contains(&depth));
        }
        assert_eq!(depth, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::*;
    use super::*;

    #[test]
    fn nested_clips_intersect_balance_and_restore() {
        let mut c = canvas::<u32>(Some((45.0, 10.0)));
        with_clip(&mut c, Rect::new(0.0, 0.0, 50.0, 50.0), |c| {
            with_clip(c, Rect::new(40.0, 0.0, 40.0, 40.0), |c| {
                let hit = interact(c, Rect::new(30.0, 0.0, 100.0, 20.0), Some(1));
                assert_eq!(hit.rect, Rect::new(40.0, 0.0, 10.0, 20.0));
                assert!(hit.hovered);
            });
            with_clip(c, Rect::new(90.0, 0.0, 10.0, 10.0), |c| {
                assert_eq!(interact(c, Rect::new(0.0, 0.0, 100.0, 100.0), Some(2)), Hit::default());
            });
            assert_eq!(active_clip(c), Some(Rect::new(0.0, 0.0, 50.0, 50.0)));
            interact(c, Rect::new(-10.0, 0.0, 20.0, 10.0), Some(3));
        });
        assert_eq!(c.hits.len(), 2);
        assert_eq!(c.hits[1], (Rect::new(0.0, 0.0, 10.0, 10.0), 3));
        assert_clips_balanced(&c.cmds);
    }

    #[test]
    fn glide_springs_between_rows_and_settles() {
        let mut g = Glide::default();
        assert_eq!(g.rect(), None);
        g.to(Rect::new(0.0, 0.0, 100.0, 30.0), true);
        assert_eq!(g.rect(), Some(Rect::new(0.0, 0.0, 100.0, 30.0)), "first target appears in place");
        g.to(Rect::new(0.0, 34.0, 100.0, 30.0), true);
        assert!(g.step(1.0 / 60.0));
        let mid = g.rect().unwrap();
        assert!(mid.y > 0.0 && mid.y < 34.0);
        let mut frames = 0;
        while g.step(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 60);
        }
        assert!(g.settled());
        assert_eq!(g.rect(), g.target());
        g.to(Rect::new(0.0, 68.0, 100.0, 30.0), false);
        assert!(g.settled() && g.rect().unwrap().y == 68.0);
        g.hide();
        assert_eq!(g.rect(), None);
    }

    #[test]
    fn lift_press_and_halo() {
        let mut c = canvas::<u32>(None);
        let r = Rect::new(10.0, 10.0, 80.0, 30.0);
        lift_press(&mut c, r, 0.0, 0.0, |c| c.fill(r, 8.0, 1));
        assert_eq!(c.cmds.len(), 1, "rest state is transform-free");
        lift_press(&mut c, r, 1.0, 1.0, |c| c.fill(r, 8.0, 1));
        // DESIGN.md §8: hover and press change tone, not text or target geometry.
        assert_eq!(c.cmds.len(), 2, "pressed state keeps target and text still without PushTransform");
        lift_press(&mut c, r, 0.0, -0.25, |c| c.fill(r, 8.0, 1));
        assert_eq!(c.cmds.len(), 3, "release state keeps target still");
        halo(&mut c, r, 8.0, 0xFF00_00FF, 1.0);
        assert!(matches!(c.cmds.last(), Some(Cmd::StrokeRect { color, width, rect, .. })
            if *color & 0xFF == 0x30 && *width == 1.0 && rect.w == 82.0));
        assert_no_circles(&c.cmds);
    }
}
