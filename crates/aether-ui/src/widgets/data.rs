//! Scrollable viewports.

use aether_types::DesignTokens;

use crate::scene::{Canvas, Rect};

use super::{alpha, interact, scaled, with_clip, Hit};

/// Furthest scroll offset for `content_h` inside `viewport_h`.
pub fn max_scroll(content_h: f32, viewport_h: f32) -> f32 {
    let max = content_h - viewport_h;
    if max.is_finite() {
        max.max(0.0)
    } else {
        0.0
    }
}

/// Clamp a scroll offset into `[0, max_scroll]`; NaN resets to the top.
pub fn clamp_scroll(scroll: f32, content_h: f32, viewport_h: f32) -> f32 {
    if scroll.is_nan() {
        return 0.0;
    }
    scroll.clamp(0.0, max_scroll(content_h, viewport_h))
}

/// Vertically scrolling clipped viewport with a proportional scrollbar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollArea {
    pub viewport: Rect,
    pub content_h: f32,
    pub scroll: f32,
}

impl ScrollArea {
    /// `scroll` is clamped to the content.
    pub fn new(viewport: Rect, content_h: f32, scroll: f32) -> Self {
        Self {
            viewport,
            content_h,
            scroll: clamp_scroll(scroll, content_h, viewport.h),
        }
    }

    pub fn max_scroll(&self) -> f32 {
        max_scroll(self.content_h, self.viewport.h)
    }

    /// Scrolled content rect; lay children out from its origin.
    pub fn content_rect(&self) -> Rect {
        Rect::new(
            self.viewport.x,
            self.viewport.y - clamp_scroll(self.scroll, self.content_h, self.viewport.h),
            self.viewport.w,
            self.content_h.max(self.viewport.h),
        )
    }

    /// Scrollbar track along the right edge.
    pub fn track_rect(&self, tokens: &DesignTokens) -> Rect {
        let v = self.viewport;
        let w = scaled(tokens, 5.0).min(v.w.max(0.0));
        Rect::new(v.right() - w, v.y, w, v.h)
    }

    /// Proportional thumb, or `None` when everything already fits.
    pub fn thumb_rect(&self, tokens: &DesignTokens) -> Option<Rect> {
        let max = self.max_scroll();
        let track = self.track_rect(tokens);
        if max <= 0.0 || track.h <= 0.0 {
            return None;
        }
        let h = (track.h * self.viewport.h / self.content_h)
            .max(scaled(tokens, 24.0))
            .min(track.h);
        let t = clamp_scroll(self.scroll, self.content_h, self.viewport.h) / max;
        Some(Rect::new(track.x, track.y + (track.h - h) * t, track.w, h))
    }

    /// Scroll offset that puts the thumb's top edge at `thumb_y` while dragging.
    pub fn scroll_for_thumb_y(&self, tokens: &DesignTokens, thumb_y: f32) -> f32 {
        let Some(thumb) = self.thumb_rect(tokens) else {
            return 0.0;
        };
        let track = self.track_rect(tokens);
        let travel = track.h - thumb.h;
        if travel <= 0.0 {
            return 0.0;
        }
        clamp_scroll(
            (thumb_y - track.y) / travel * self.max_scroll(),
            self.content_h,
            self.viewport.h,
        )
    }

    /// Draw `content` clipped to the viewport, then the scrollbar on top. The returned hit covers
    /// the thumb when `thumb_action` is supplied and the content overflows.
    pub fn draw<A>(
        &self,
        c: &mut Canvas<A>,
        thumb_action: Option<A>,
        content: impl FnOnce(&mut Canvas<A>, Rect),
    ) -> Hit {
        with_clip(c, self.viewport, |c| {
            content(c, self.content_rect());
            let Some(thumb) = self.thumb_rect(&c.tokens) else {
                return Hit::default();
            };
            let hit = interact(c, thumb, thumb_action);
            let ink = alpha(c.pal.muted, if hit.hovered { 0xD0 } else { 0x70 });
            c.fill(thumb, thumb.w, ink);
            hit
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::hit_test;

    #[test]
    fn scroll_clamps() {
        assert_eq!(max_scroll(500.0, 200.0), 300.0);
        assert_eq!(max_scroll(100.0, 200.0), 0.0);
        assert_eq!(max_scroll(f32::NAN, 200.0), 0.0);
        assert_eq!(clamp_scroll(-5.0, 500.0, 200.0), 0.0);
        assert_eq!(clamp_scroll(120.0, 500.0, 200.0), 120.0);
        assert_eq!(clamp_scroll(999.0, 500.0, 200.0), 300.0);
        assert_eq!(clamp_scroll(f32::INFINITY, 500.0, 200.0), 300.0);
        assert_eq!(clamp_scroll(f32::NAN, 500.0, 200.0), 0.0);
        assert_eq!(clamp_scroll(50.0, 100.0, 200.0), 0.0);
    }

    #[test]
    fn scrollbar_thumb_is_proportional_and_draggable() {
        let c = canvas::<u32>(None);
        let v = Rect::new(0.0, 10.0, 100.0, 200.0);
        let top = ScrollArea::new(v, 400.0, 0.0).thumb_rect(&c.tokens).unwrap();
        let end = ScrollArea::new(v, 400.0, 1e9).thumb_rect(&c.tokens).unwrap();
        assert_eq!((top.y, top.h), (10.0, 100.0));
        assert!((end.bottom() - v.bottom()).abs() < 1e-3);
        assert!(ScrollArea::new(v, 200.0, 0.0).thumb_rect(&c.tokens).is_none());
        let huge = ScrollArea::new(v, 1e6, 0.0).thumb_rect(&c.tokens).unwrap();
        assert!(huge.h >= 20.0);
        let a = ScrollArea::new(v, 400.0, 70.0);
        let y = a.thumb_rect(&c.tokens).unwrap().y;
        assert!((a.scroll_for_thumb_y(&c.tokens, y) - 70.0).abs() < 0.01);
        assert_eq!(a.scroll_for_thumb_y(&c.tokens, -999.0), 0.0);
    }

    #[test]
    fn scroll_area_clips_content_hits() {
        let mut c = canvas(None);
        let v = Rect::new(0.0, 0.0, 100.0, 50.0);
        ScrollArea::new(v, 200.0, 30.0).draw(&mut c, Some(99u32), |c, r| {
            for i in 0..10u32 {
                interact(c, Rect::new(r.x, r.y + i as f32 * 20.0, 80.0, 20.0), Some(i));
            }
        });
        assert_eq!(hit_test(&c.hits, (5.0, 5.0)), Some(1));
        assert_eq!(hit_test(&c.hits, (5.0, 55.0)), None);
        assert!(c.hits.iter().any(|(_, a)| *a == 99));
        assert!(c.hits.iter().all(|(r, _)| r.y >= v.y && r.bottom() <= v.bottom() && r.right() <= v.right()));
        assert_clips_balanced(&c.cmds);
        assert_no_circles(&c.cmds);
    }
}
