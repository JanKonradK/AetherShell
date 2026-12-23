//! Virtualized collection: [`VirtualList`] (fixed-height rows).
//!
//! It emits commands only for what is visible (plus a small overscan), clipped to the viewport,
//! and report each visible item to a [`DirtyTracker`] under a caller key, so a scroll or a hover
//! repaints only what changed. Pair a scroll with [`crate::present::RetainedSurface::scroll`] and
//! repaint just the exposed strip. Square or token-radius shapes only: zero circles.

use std::hash::Hash;
use std::ops::Range;

use crate::dirty::DirtyTracker;
use crate::scene::{Canvas, Rect};

use super::with_clip;

/// Fixed-height virtualized list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VirtualList {
    pub count: usize,
    /// Row pitch in DIPs (apple-craft: 44, or 54 with a detail line).
    pub row_h: f32,
    /// Extra rows emitted above and below the viewport.
    pub overscan: usize,
}

impl VirtualList {
    pub fn new(count: usize, row_h: f32) -> Self {
        Self { count, row_h, overscan: 2 }
    }

    fn pitch(&self) -> f32 {
        if self.row_h.is_finite() && self.row_h > 0.0 {
            self.row_h
        } else {
            1.0
        }
    }

    pub fn content_height(&self) -> f32 {
        self.count as f32 * self.pitch()
    }

    /// Largest scroll offset for a `view_h` viewport.
    pub fn max_scroll(&self, view_h: f32) -> f32 {
        (self.content_height() - view_h.max(0.0)).max(0.0)
    }

    /// Rows intersecting `[scroll, scroll + view_h)`, widened by the overscan.
    pub fn visible_range(&self, scroll: f32, view_h: f32) -> Range<usize> {
        if self.count == 0 || view_h.is_nan() || view_h <= 0.0 {
            return 0..0;
        }
        let scroll = if scroll.is_finite() { scroll.max(0.0) } else { 0.0 };
        let p = self.pitch();
        let first = ((scroll / p).floor() as usize).min(self.count);
        let last = (((scroll + view_h) / p).ceil() as usize).min(self.count);
        first.saturating_sub(self.overscan)..(last + self.overscan).min(self.count)
    }

    /// Row `i` in surface DIPs for a list drawn in `viewport` scrolled by `scroll`.
    pub fn row_rect(&self, viewport: Rect, scroll: f32, i: usize) -> Rect {
        Rect::new(viewport.x, viewport.y + i as f32 * self.pitch() - scroll, viewport.w, self.pitch())
    }

    /// Row under `pt` (surface DIPs), if any.
    pub fn row_at(&self, viewport: Rect, scroll: f32, pt: (f32, f32)) -> Option<usize> {
        if !viewport.contains(pt) {
            return None;
        }
        let i = ((pt.1 - viewport.y + scroll) / self.pitch()).floor();
        (i >= 0.0 && (i as usize) < self.count).then_some(i as usize)
    }

    /// Scroll offset that brings row `i` fully into a `view_h` viewport (unchanged when visible).
    pub fn scroll_to_reveal(&self, i: usize, scroll: f32, view_h: f32) -> f32 {
        let top = i.min(self.count.saturating_sub(1)) as f32 * self.pitch();
        let bottom = top + self.pitch();
        let s = if top < scroll {
            top
        } else if bottom > scroll + view_h {
            bottom - view_h
        } else {
            scroll
        };
        s.clamp(0.0, self.max_scroll(view_h))
    }

    /// Draws the visible rows clipped to `viewport`; `row(c, i, rect)` paints one row. Returns
    /// the emitted range.
    pub fn draw<A>(
        &self,
        c: &mut Canvas<A>,
        viewport: Rect,
        scroll: f32,
        mut row: impl FnMut(&mut Canvas<A>, usize, Rect),
    ) -> Range<usize> {
        let range = self.visible_range(scroll, viewport.h);
        with_clip(c, viewport, |c| {
            for i in range.clone() {
                row(c, i, self.row_rect(viewport, scroll, i));
            }
        });
        range
    }

    /// Reports the visible rows to `t` as `(key(i), sig(i), row rect clipped to viewport)`.
    pub fn track<K: Eq + Hash + Copy>(
        &self,
        t: &mut DirtyTracker<K>,
        viewport: Rect,
        scroll: f32,
        key: impl Fn(usize) -> K,
        sig: impl Fn(usize) -> u64,
    ) {
        for i in self.visible_range(scroll, viewport.h) {
            if let Some(r) = self.row_rect(viewport, scroll, i).intersect(&viewport) {
                t.item(key(i), sig(i), r);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::dirty::Dirty;
    use crate::scene::Cmd;

    #[test]
    fn list_emits_only_visible_rows_and_maps_points() {
        let l = VirtualList::new(100_000, 44.0);
        assert_eq!(l.visible_range(0.0, 440.0), 0..12);
        assert_eq!(l.visible_range(44.0 * 500.0 + 10.0, 440.0), 498..513);
        assert_eq!(l.visible_range(f32::NAN, 440.0), 0..12);
        assert!(l.visible_range(1e12, 440.0).len() <= l.overscan, "past the end: overscan only");
        assert_eq!(VirtualList::new(0, 44.0).visible_range(0.0, 440.0), 0..0);
        let vp = Rect::new(10.0, 50.0, 300.0, 440.0);
        assert_eq!(l.row_at(vp, 88.0, (20.0, 60.0)), Some(2));
        assert_eq!(l.row_at(vp, 0.0, (5.0, 60.0)), None);
        assert_eq!(l.row_rect(vp, 88.0, 2), Rect::new(10.0, 50.0, 300.0, 44.0));
        assert_eq!(l.max_scroll(440.0), 100_000.0 * 44.0 - 440.0);
        assert_eq!(l.scroll_to_reveal(20, 0.0, 440.0), 21.0 * 44.0 - 440.0);
        assert_eq!(l.scroll_to_reveal(1, 400.0, 440.0), 44.0);
        assert_eq!(l.scroll_to_reveal(5, 100.0, 440.0), 100.0, "already visible");

        let mut c = canvas::<u32>(None);
        let range = l.draw(&mut c, vp, 44.0 * 1000.0, |c, i, r| c.fill(r, 8.0, i as u32));
        assert_eq!(range, 998..1012);
        assert_clips_balanced(&c.cmds);
        assert_no_circles(&c.cmds);
        let fills = c.cmds.iter().filter(|k| matches!(k, Cmd::FillRect { .. })).count();
        assert!(fills <= 12, "only visible rows are emitted, culled by the clip: {fills}");
    }

    #[test]
    fn tracked_scroll_dirties_only_changed_rows() {
        let l = VirtualList::new(1000, 44.0);
        let vp = Rect::new(0.0, 0.0, 400.0, 440.0);
        let mut t: DirtyTracker<usize> = DirtyTracker::new();
        t.set_surface(400.0, 440.0);
        let frame = |t: &mut DirtyTracker<usize>, hover: usize| {
            t.begin();
            l.track(t, vp, 0.0, |i| i, |i| u64::from(i == hover));
            t.finish(1.0)
        };
        assert_eq!(frame(&mut t, 3), Dirty::Full, "first frame");
        assert_eq!(frame(&mut t, 3), Dirty::None, "idle frame repaints nothing");
        match frame(&mut t, 4) {
            Dirty::Rect(r) => assert!(r.t >= 3 * 44 - 1 && r.b <= 5 * 44 + 1, "{r:?}"),
            other => panic!("{other:?}"),
        }
    }
}
