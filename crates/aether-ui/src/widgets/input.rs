//! Single-line text input rendering.

use aether_types::DesignTokens;

use crate::scene::{mix, Align, Canvas, FontRole, Rect};

use super::{alpha, blend_t, centered_text, interact, ring, scaled, with_clip, Hit};

/// Single-line text box. Caret and selection are character indices into `text`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TextInputWidget<'a> {
    pub text: &'a str,
    pub placeholder: &'a str,
    pub icon: Option<&'a str>,
    pub role: FontRole,
    pub focused: bool,
    /// Blink phase; the caret is only drawn while focused.
    pub caret_visible: bool,
    pub caret: usize,
    /// Selection anchor/head in either order; an empty range draws nothing.
    pub selection: Option<(usize, usize)>,
    /// Horizontal scroll carried over from the previous frame's output.
    pub scroll_x: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextInputOutput {
    pub hit: Hit,
    /// Clipped text viewport.
    pub text_rect: Rect,
    /// Scroll offset to store for the next frame.
    pub scroll_x: f32,
}

impl TextInputOutput {
    /// Convert a pointer `x` into text-local DIPs, ready for `Gfx::hit_test_x`.
    pub fn local_x(&self, x: f32) -> f32 {
        x - self.text_rect.x + self.scroll_x
    }
}

/// Minimal scroll adjustment keeping the caret visible without leaving trailing blank space.
pub fn scroll_to_caret(scroll: f32, caret_x: f32, text_w: f32, view_w: f32) -> f32 {
    const CARET_ROOM: f32 = 2.0;
    let scroll = if scroll.is_finite() { scroll } else { 0.0 };
    let max = (text_w + CARET_ROOM - view_w).max(0.0);
    let lo = caret_x + CARET_ROOM - view_w;
    // Left-edge visibility wins when the viewport is narrower than the caret itself.
    scroll.max(lo).min(caret_x).clamp(0.0, max)
}

fn prefix(text: &str, chars: usize) -> &str {
    &text[..text.char_indices().nth(chars).map_or(text.len(), |(b, _)| b)]
}

impl TextInputWidget<'_> {
    fn icon_slot(tokens: &DesignTokens) -> f32 {
        tokens.body_size * 1.75
    }

    /// Viewport available to the text inside `rect`.
    pub fn text_rect(&self, tokens: &DesignTokens, rect: Rect) -> Rect {
        let mut inner = rect.inset(scaled(tokens, 10.0).min(rect.w * 0.25), 2.0);
        if self.icon.is_some() {
            let used = Self::icon_slot(tokens).min(inner.w);
            inner.x += used;
            inner.w -= used;
        }
        inner
    }

    /// Draw the box. `measure` returns the advance width of a string in `self.role`, typically
    /// `|s| gfx.measure(tokens, s, role)`.
    pub fn draw<A>(
        &self,
        c: &mut Canvas<A>,
        rect: Rect,
        action: Option<A>,
        measure: impl Fn(&str) -> f32,
    ) -> TextInputOutput {
        let enabled = action.is_some();
        let hit = interact(c, rect, action);
        let p = c.pal;
        let radius = c.tokens.pill_radius;
        let hover = blend_t(None, hit.hovered);
        let focused = self.focused && enabled;
        // Borderless level-1 field; keyboard focus draws the only outline.
        if focused {
            ring(c, rect, radius, p.accent, 1.0);
        }
        c.fill(rect, radius, mix(p.pill_bg, p.pill_hover, if focused { 1.0 } else { hover * 0.5 }));

        let view = self.text_rect(&c.tokens, rect);
        if let Some(icon) = self.icon {
            let slot = Self::icon_slot(&c.tokens);
            let ink = if focused { p.accent } else { p.muted };
            let left = scaled(&c.tokens, 10.0).min(rect.w * 0.25);
            let icon_rect = Rect::new(rect.x + left, rect.y, slot * 0.77, rect.h);
            centered_text(c, icon_rect, icon, FontRole::Icon, ink);
        }

        let caret_x = measure(prefix(self.text, self.caret));
        let text_w = measure(self.text);
        let scroll_x = if focused {
            scroll_to_caret(self.scroll_x, caret_x, text_w, view.w)
        } else {
            0.0
        };
        let origin = view.x - scroll_x;
        let line_h = (c.tokens.body_size * if self.role == FontRole::Input { 1.9 } else { 1.4 }).min(view.h);
        let line_y = view.y + (view.h - line_h) * 0.5;

        with_clip(c, view, |c| {
            if focused {
                if let Some((a, b)) = self.selection {
                    let x0 = measure(prefix(self.text, a.min(b)));
                    let x1 = measure(prefix(self.text, a.max(b)));
                    if x1 > x0 {
                        c.fill(Rect::new(origin + x0, line_y, x1 - x0, line_h), 2.0, alpha(p.accent, 0x58));
                    }
                }
            }
            if self.text.is_empty() {
                c.text(view, self.placeholder, self.role, alpha(p.muted, 0xB0), Align::Left);
            } else {
                // While focused the layout box spans the full text so nothing is ellipsized
                // mid-scroll; unfocused overflow trims at the viewport instead.
                let w = if focused { view.w.max(text_w + 4.0) } else { view.w };
                let ink = if enabled { p.text } else { alpha(p.muted, 0x90) };
                c.text(Rect::new(origin, view.y, w, view.h), self.text, self.role, ink, Align::Left);
            }
            if focused && self.caret_visible {
                c.fill(Rect::new(origin + caret_x, line_y, 1.5, line_h), 0.0, p.accent);
            }
        });
        TextInputOutput {
            hit,
            text_rect: view,
            scroll_x,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::Cmd;

    fn measure(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    #[test]
    fn caret_scroll_keeps_caret_visible() {
        assert_eq!(scroll_to_caret(0.0, 50.0, 80.0, 100.0), 0.0);
        assert_eq!(scroll_to_caret(0.0, 300.0, 300.0, 100.0), 202.0);
        assert_eq!(scroll_to_caret(202.0, 20.0, 300.0, 100.0), 20.0);
        assert_eq!(scroll_to_caret(202.0, 50.0, 50.0, 100.0), 0.0);
        assert_eq!(scroll_to_caret(f32::NAN, 0.0, 0.0, 0.0), 0.0);
    }

    #[test]
    fn scrolled_text_selection_and_caret_are_clipped() {
        let mut c = canvas(None);
        let rect = Rect::new(0.0, 0.0, 120.0, 30.0);
        let text = "a🎮".repeat(20);
        let out = TextInputWidget {
            text: &text,
            focused: true,
            caret_visible: true,
            caret: 40,
            selection: Some((40, 36)),
            ..Default::default()
        }
        .draw(&mut c, rect, Some(1u32), measure);
        assert!(out.scroll_x > 0.0);
        assert_eq!(out.local_x(out.text_rect.x), out.scroll_x);
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::PushClip(r) if *r == out.text_rect)));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::FillRect { rect, .. } if rect.w == 40.0)));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::FillRect { rect, .. } if rect.w == 1.5)));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { rect, .. } if rect.w >= 400.0)));
        assert_clips_balanced(&c.cmds);
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn placeholder_shows_only_when_empty_and_indices_saturate() {
        let rect = Rect::new(0.0, 0.0, 120.0, 30.0);
        let mut w = TextInputWidget {
            placeholder: "Search",
            icon: Some("\u{E721}"),
            caret: 99,
            focused: true,
            ..Default::default()
        };
        let shows = |c: &Canvas<u32>, s: &str| c.cmds.iter().any(|k| matches!(k, Cmd::Text { text, .. } if &**text == s));
        let mut c = canvas(None);
        w.draw(&mut c, rect, Some(1u32), measure);
        assert!(shows(&c, "Search"));
        let mut c = canvas(None);
        w.text = "hi";
        w.draw(&mut c, rect, Some(1u32), measure);
        assert!(shows(&c, "hi") && !shows(&c, "Search"));
    }
}
