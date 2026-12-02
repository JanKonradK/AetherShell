//! Elevated card panels and compact tinted badges.

use aether_types::{DesignTokens, ThemePalette};

use crate::scene::{mix, Align, Canvas, FontRole, Rect};

use super::{alpha, centered_text, scaled};

/// Card corner radius in DIPs (apple-craft `card = 12`), before UI scale.
pub const CARD_RADIUS_DIP: f32 = 12.0;

/// Grouped panel with an optional title row.
///
/// Level 1 (default): `pill_bg` fill, r12 G2 squircle, no stroke, no shadow. Level 2
/// ([`Card::popover`]): `surface_hi` fill, 1 px `border` stroke and a soft shadow.
#[derive(Debug, Clone, Copy, Default)]
pub struct Card<'a> {
    pub title: Option<&'a str>,
    /// Leading title icon; ignored without a title.
    pub icon: Option<&'a str>,
    /// Selected or hovered: one fill step up (`pill_hover`), never an accent border.
    pub highlighted: bool,
    /// Elevation level 2 (floating popover) instead of level 1 (group).
    pub popover: bool,
}

impl Card<'_> {
    /// Level-2 floating card.
    pub fn popover() -> Self {
        Self { popover: true, ..Self::default() }
    }

    /// Corner radius for the current UI scale.
    pub fn radius(tokens: &DesignTokens) -> f32 {
        scaled(tokens, CARD_RADIUS_DIP)
    }

    /// Content area left after padding and the optional title row.
    pub fn content_rect(&self, tokens: &DesignTokens, rect: Rect) -> Rect {
        let pad = scaled(tokens, 16.0);
        let mut body = rect.inset(pad, pad);
        if self.title.is_some() {
            let used = (tokens.body_size * 1.5 + scaled(tokens, 8.0)).min(body.h);
            body.y += used;
            body.h -= used;
        }
        body
    }

    /// Draw the panel and return its content rect.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect) -> Rect {
        let radius = Self::radius(&c.tokens);
        let p = c.pal;
        if self.popover {
            let shadow = c.tokens.shadow_strength.clamp(0.0, 1.5);
            if shadow > 0.0 {
                for (spread, a) in [(3.0, 10.0), (1.5, 18.0)] {
                    let mut s = rect.inset(-spread, -spread);
                    s.y += spread;
                    c.fill(s, radius + spread, alpha(p.bar_bg, (a * shadow) as u8));
                }
            }
            let fill = if self.highlighted { mix(c.tokens.surface_hi, p.pill_hover, 0.5) } else { c.tokens.surface_hi };
            c.fill(rect, radius, fill);
            c.stroke(rect, radius, p.border, 1.0);
        } else {
            c.fill(rect, radius, if self.highlighted { p.pill_hover } else { p.pill_bg });
        }
        let content = self.content_rect(&c.tokens, rect);
        if let Some(title) = self.title {
            let pad = scaled(&c.tokens, 16.0);
            let mut row = Rect::new(content.x, rect.y + pad, content.w, c.tokens.body_size * 1.5);
            if let Some(icon) = self.icon {
                let w = (c.tokens.body_size * 1.5).min(row.w);
                c.text(Rect { w, ..row }, icon, FontRole::Icon, p.muted, Align::Left);
                row.x += w;
                row.w -= w;
            }
            c.text(row, title, FontRole::BodyBold, p.text, Align::Left);
        }
        content
    }
}

/// Semantic badge color.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Tone {
    #[default]
    Neutral,
    Accent,
    Ok,
    Warn,
    Crit,
    /// Explicit `0xRRGGBBAA` tint.
    Custom(u32),
}

impl Tone {
    pub fn color(self, pal: &ThemePalette) -> u32 {
        match self {
            Self::Neutral => pal.muted,
            Self::Accent => pal.accent,
            Self::Ok => pal.ok,
            Self::Warn => pal.warn,
            Self::Crit => pal.crit,
            Self::Custom(rgba) => rgba,
        }
    }
}

/// Compact sentence-case tag chip: tinted fill, no stroke, [`FontRole::Small`] ink.
///
/// [`Tone::Neutral`] (the default) is a `pill_hover` chip with muted ink; semantic tones are
/// reserved for state that needs action.
#[derive(Debug, Clone, Copy, Default)]
pub struct Badge<'a> {
    pub text: &'a str,
    pub tone: Tone,
}

impl<'a> Badge<'a> {
    /// Font role of the label; measure text with it before calling [`Self::size`].
    pub const ROLE: FontRole = FontRole::Small;

    pub fn new(text: &'a str, tone: Tone) -> Self {
        Self { text, tone }
    }

    /// Chip `(width, height)` for a text width measured in [`Self::ROLE`].
    pub fn size(tokens: &DesignTokens, text_width: f32) -> (f32, f32) {
        (
            text_width.max(0.0).ceil() + scaled(tokens, 12.0),
            (tokens.small_size * 1.6).round(),
        )
    }

    /// Corner radius: `min(6, pill_radius)`, clamped by the canvas to `0.4 * min(w, h)`.
    pub fn radius(tokens: &DesignTokens) -> f32 {
        scaled(tokens, 6.0).min(tokens.pill_radius)
    }

    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect) {
        let p = c.pal;
        let (fill, ink) = match self.tone {
            Tone::Neutral => (p.pill_hover, p.muted),
            tone => {
                let tint = tone.color(&p);
                (alpha(tint, 0x24), tint)
            }
        };
        c.fill(rect, Self::radius(&c.tokens), fill);
        centered_text(c, rect, self.text, Self::ROLE, ink);
    }
}

/// Group label 8 DIP above a level-1 group: small muted sentence-case text, no accent tick.
/// The optional trailing slot is for a real action only, never an instruction caption.
#[derive(Debug, Clone, Copy, Default)]
pub struct SectionHeader<'a> {
    pub title: &'a str,
    /// Trailing text action, e.g. "Edit"; drawn in accent ink.
    pub action: Option<&'a str>,
}

impl<'a> SectionHeader<'a> {
    pub fn new(title: &'a str) -> Self {
        Self { title, action: None }
    }

    /// Header height: one small line plus the 8 DIP label->group gap.
    pub fn height(tokens: &DesignTokens) -> f32 {
        (tokens.small_size * 1.5 + scaled(tokens, 8.0)).round()
    }

    /// Draws the header; returns the action's hit rect when an action is shown.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, action: Option<A>) -> Option<Rect> {
        let line = Rect { h: (c.tokens.small_size * 1.5).min(rect.h), ..rect };
        let muted = c.pal.muted;
        c.text(line, self.title, FontRole::Small, muted, Align::Left);
        let label = self.action?;
        let w = (label.chars().count() as f32 * c.tokens.small_size * 0.6 + scaled(&c.tokens, 8.0)).min(line.w);
        let hit = Rect { x: line.right() - w, w, ..line };
        let accent = c.pal.accent;
        c.text(hit, label, FontRole::Small, accent, Align::Right);
        super::interact(c, hit, action);
        Some(hit)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::Cmd;

    #[test]
    fn card_content_stays_inside_and_title_reserves_space() {
        let mut c = canvas::<u32>(None);
        let rect = Rect::new(10.0, 10.0, 300.0, 120.0);
        let plain = Card::default().draw(&mut c, rect);
        let card = Card { title: Some("Audio"), icon: Some("\u{E767}"), highlighted: true, popover: false };
        let titled = card.draw(&mut c, rect);
        assert!(titled.y > plain.y && titled.bottom() <= rect.bottom());
        assert!(titled.x >= rect.x && titled.right() <= rect.right());
        assert_eq!(card.content_rect(&c.tokens, Rect::default()).h, 0.0);
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn section_header_reports_action_rect() {
        let mut c = canvas::<u32>(None);
        let rect = Rect::new(0.0, 0.0, 300.0, SectionHeader::height(&c.tokens));
        assert!(SectionHeader::new("Pinned").draw(&mut c, rect, Some(1)).is_none());
        let hit = SectionHeader { title: "Pinned", action: Some("Edit") }.draw(&mut c, rect, Some(2)).unwrap();
        assert!(hit.right() <= rect.right() + 0.01 && hit.x > rect.x);
        assert_eq!(c.hits.len(), 1);
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn level_one_card_is_borderless_and_popover_is_elevated() {
        let mut c = canvas::<u32>(None);
        let rect = Rect::new(0.0, 0.0, 300.0, 120.0);
        Card::default().draw(&mut c, rect);
        let p = c.pal;
        assert_eq!(c.cmds.len(), 1, "level 1: one fill, no stroke, no shadow");
        assert!(matches!(c.cmds[0], Cmd::FillRect { color, radius, .. } if color == p.pill_bg && radius == 12.0));
        let mut c = canvas::<u32>(None);
        Card::popover().draw(&mut c, rect);
        let hi = c.tokens.surface_hi;
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::FillRect { color, rect: r, .. } if *color == hi && *r == rect)));
        let strokes: Vec<_> = c.cmds.iter().filter(|k| matches!(k, Cmd::StrokeRect { .. })).collect();
        assert!(matches!(strokes[..], [Cmd::StrokeRect { color, width, .. }] if *color == p.border && *width == 1.0));
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn badge_uses_tone_and_stays_rounded_rect() {
        let mut c = canvas::<u32>(None);
        let (w, h) = Badge::size(&c.tokens, 20.0);
        Badge::new("New", Tone::Ok).draw(&mut c, Rect::new(0.0, 0.0, w, h));
        assert!(w > 20.0);
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. })), "badges have no stroke");
        let ok = c.pal.ok;
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { role: FontRole::Small, color, .. } if *color == ok)));
        assert!(c.cmds.iter().all(|k| !matches!(k, Cmd::FillRect { radius, .. } if *radius > 6.0)));
        let mut c = canvas::<u32>(None);
        Badge::new("Off", Tone::Neutral).draw(&mut c, Rect::new(0.0, 0.0, w, h));
        let muted = c.pal.muted;
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { color, .. } if *color == muted)));
        assert_eq!(Tone::Crit.color(&c.pal), c.pal.crit);
        assert_eq!(Tone::Custom(0x1122_33FF).color(&c.pal), 0x1122_33FF);
        assert_no_circles(&c.cmds);
    }
}
