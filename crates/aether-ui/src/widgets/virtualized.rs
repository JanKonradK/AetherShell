//! Virtualized collections for large folders and libraries: [`VirtualList`] (fixed-height rows),
//! [`VirtualGrid`] (fixed-size cells that reflow to the width) and a [`Breadcrumb`] path bar.
//!
//! They emit commands only for what is visible (plus a small overscan), clipped to the viewport,
//! and report each visible item to a [`DirtyTracker`] under a caller key, so a scroll or a hover
//! repaints only what changed. Pair a scroll with [`crate::present::RetainedSurface::scroll`] and
//! repaint just the exposed strip. Square or token-radius shapes only: zero circles.

use std::hash::Hash;
use std::ops::Range;

use crate::dirty::DirtyTracker;
use crate::scene::{Align, Canvas, FontRole, Rect};

use super::{alpha, interact, scaled, with_clip, Hit};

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

/// Fixed-size cell grid that reflows to the viewport width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VirtualGrid {
    pub count: usize,
    pub cell_w: f32,
    pub cell_h: f32,
    /// Gap between cells (and around the edge) in DIPs.
    pub gap: f32,
    /// Extra rows emitted above and below the viewport.
    pub overscan_rows: usize,
}

impl VirtualGrid {
    pub fn new(count: usize, cell_w: f32, cell_h: f32, gap: f32) -> Self {
        Self { count, cell_w, cell_h, gap, overscan_rows: 1 }
    }

    fn dims(&self) -> (f32, f32, f32) {
        let pos = |v: f32| if v.is_finite() && v > 0.0 { v } else { 1.0 };
        let gap = if self.gap.is_finite() { self.gap.max(0.0) } else { 0.0 };
        (pos(self.cell_w), pos(self.cell_h), gap)
    }

    /// Columns that fit in `view_w` (at least 1).
    pub fn columns(&self, view_w: f32) -> usize {
        let (w, _, gap) = self.dims();
        (((view_w.max(0.0) - gap) / (w + gap)).floor() as usize).max(1)
    }

    pub fn rows(&self, view_w: f32) -> usize {
        self.count.div_ceil(self.columns(view_w))
    }

    fn row_pitch(&self) -> f32 {
        let (_, h, gap) = self.dims();
        h + gap
    }

    pub fn content_height(&self, view_w: f32) -> f32 {
        let (_, _, gap) = self.dims();
        self.rows(view_w) as f32 * self.row_pitch() + gap
    }

    pub fn max_scroll(&self, view_w: f32, view_h: f32) -> f32 {
        (self.content_height(view_w) - view_h.max(0.0)).max(0.0)
    }

    /// Cell indices of the rows intersecting the viewport, widened by the overscan.
    pub fn visible_range(&self, viewport: Rect, scroll: f32) -> Range<usize> {
        if self.count == 0 || viewport.h.is_nan() || viewport.h <= 0.0 {
            return 0..0;
        }
        let scroll = if scroll.is_finite() { scroll.max(0.0) } else { 0.0 };
        let (cols, rows, p) = (self.columns(viewport.w), self.rows(viewport.w), self.row_pitch());
        let first = ((scroll / p).floor() as usize).min(rows);
        let last = (((scroll + viewport.h) / p).ceil() as usize).min(rows);
        let r0 = first.saturating_sub(self.overscan_rows);
        let r1 = (last + self.overscan_rows).min(rows);
        (r0 * cols).min(self.count)..(r1 * cols).min(self.count)
    }

    /// Cell `i` in surface DIPs; the column block is centred in the viewport.
    pub fn cell_rect(&self, viewport: Rect, scroll: f32, i: usize) -> Rect {
        let (w, h, gap) = self.dims();
        let cols = self.columns(viewport.w);
        let used = cols as f32 * (w + gap) - gap;
        let x0 = viewport.x + ((viewport.w - used) * 0.5).max(gap.min(viewport.w * 0.5));
        let (row, col) = (i / cols, i % cols);
        Rect::new(x0 + col as f32 * (w + gap), viewport.y + gap + row as f32 * self.row_pitch() - scroll, w, h)
    }

    /// Cell under `pt`, if any (gaps hit nothing).
    pub fn cell_at(&self, viewport: Rect, scroll: f32, pt: (f32, f32)) -> Option<usize> {
        if !viewport.contains(pt) {
            return None;
        }
        self.visible_range(viewport, scroll).find(|&i| self.cell_rect(viewport, scroll, i).contains(pt))
    }

    /// Draws the visible cells clipped to `viewport`; returns the emitted range.
    pub fn draw<A>(
        &self,
        c: &mut Canvas<A>,
        viewport: Rect,
        scroll: f32,
        mut cell: impl FnMut(&mut Canvas<A>, usize, Rect),
    ) -> Range<usize> {
        let range = self.visible_range(viewport, scroll);
        with_clip(c, viewport, |c| {
            for i in range.clone() {
                cell(c, i, self.cell_rect(viewport, scroll, i));
            }
        });
        range
    }

    /// Reports the visible cells to `t` (see [`VirtualList::track`]).
    pub fn track<K: Eq + Hash + Copy>(
        &self,
        t: &mut DirtyTracker<K>,
        viewport: Rect,
        scroll: f32,
        key: impl Fn(usize) -> K,
        sig: impl Fn(usize) -> u64,
    ) {
        for i in self.visible_range(viewport, scroll) {
            if let Some(r) = self.cell_rect(viewport, scroll, i).intersect(&viewport) {
                t.item(key(i), sig(i), r);
            }
        }
    }
}

/// Separator glyph between breadcrumb segments (Fluent `ChevronRight`).
pub const BREADCRUMB_CHEVRON: &str = "\u{E76C}";
/// Label of the collapsed leading segments.
pub const BREADCRUMB_OVERFLOW: &str = "\u{2026}";

/// One placed breadcrumb element.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CrumbPart {
    /// Segment `index` of the path.
    Segment { index: usize, rect: Rect },
    /// The collapsed leading segments `0..hidden`.
    Overflow { hidden: usize, rect: Rect },
    Chevron { rect: Rect },
}

/// A path bar: `Root › Folder › Current`. Leading segments collapse into `…` when the path does
/// not fit; the last segment is always shown (truncated with an ellipsis if it alone is too wide).
#[derive(Debug, Clone, Copy)]
pub struct Breadcrumb<'a> {
    pub segments: &'a [&'a str],
}

impl<'a> Breadcrumb<'a> {
    pub fn new(segments: &'a [&'a str]) -> Self {
        Self { segments }
    }

    /// Lays out the bar in `rect` with `measure(text)` giving the label width in DIPs.
    pub fn layout(&self, rect: Rect, pad: f32, chevron_w: f32, measure: impl Fn(&str) -> f32) -> Vec<CrumbPart> {
        let n = self.segments.len();
        let mut out = Vec::with_capacity(n * 2 + 2);
        if n == 0 || rect.w <= 0.0 {
            return out;
        }
        let widths: Vec<f32> = self.segments.iter().map(|s| measure(s).max(0.0) + 2.0 * pad).collect();
        let over_w = measure(BREADCRUMB_OVERFLOW).max(0.0) + 2.0 * pad;
        // Hide leading segments until the rest (plus the overflow item) fits.
        let total = |hidden: usize| -> f32 {
            let shown: f32 = widths[hidden..].iter().sum::<f32>() + (n - hidden - 1) as f32 * chevron_w;
            if hidden > 0 {
                shown + over_w + chevron_w
            } else {
                shown
            }
        };
        let hidden = (0..n).find(|&h| total(h) <= rect.w).unwrap_or(n - 1);
        let mut x = rect.x;
        let mut place = |w: f32, part: &dyn Fn(Rect) -> CrumbPart, out: &mut Vec<CrumbPart>| {
            let w = w.min(rect.right() - x).max(0.0);
            out.push(part(Rect::new(x, rect.y, w, rect.h)));
            x += w;
        };
        if hidden > 0 {
            place(over_w, &|r| CrumbPart::Overflow { hidden, rect: r }, &mut out);
            place(chevron_w, &|r| CrumbPart::Chevron { rect: r }, &mut out);
        }
        for (index, w) in widths.iter().enumerate().skip(hidden) {
            if index > hidden {
                place(chevron_w, &|r| CrumbPart::Chevron { rect: r }, &mut out);
            }
            place(*w, &|r| CrumbPart::Segment { index, rect: r }, &mut out);
        }
        out
    }

    /// Draws the bar: segments as quiet hover-filled buttons (control radius), the current one in
    /// body ink, ancestors muted. `action(i)` is the click target of segment `i` (`usize::MAX` for
    /// the overflow menu). Returns each interactive part's hit.
    pub fn draw<A: Copy>(
        &self,
        c: &mut Canvas<A>,
        rect: Rect,
        measure: impl Fn(&str) -> f32,
        action: impl Fn(usize) -> A,
    ) -> Vec<(usize, Hit)> {
        let pad = scaled(&c.tokens, 8.0);
        let chevron_w = scaled(&c.tokens, 16.0);
        let radius = scaled(&c.tokens, 8.0);
        let parts = self.layout(rect, pad, chevron_w, measure);
        let last = self.segments.len().saturating_sub(1);
        let pal = c.pal;
        let mut hits = Vec::with_capacity(parts.len());
        for part in parts {
            match part {
                CrumbPart::Chevron { rect: r } => {
                    let g = Rect::new(r.x, r.y + (r.h - c.tokens.small_size) * 0.5, r.w, c.tokens.small_size);
                    c.text(g, BREADCRUMB_CHEVRON, FontRole::Icon, alpha(pal.muted, 0xC0), Align::Center);
                }
                CrumbPart::Overflow { rect: r, .. } | CrumbPart::Segment { rect: r, .. } => {
                    let (id, label) = match part {
                        CrumbPart::Segment { index, .. } => (index, self.segments[index]),
                        _ => (usize::MAX, BREADCRUMB_OVERFLOW),
                    };
                    let hit = interact(c, r, Some(action(id)));
                    if hit.hovered {
                        c.fill(r.inset(0.0, scaled(&c.tokens, 4.0)), radius, pal.pill_hover);
                    }
                    let (role, ink) = if id == last { (FontRole::BodyBold, pal.text) } else { (FontRole::Body, pal.muted) };
                    c.text(r.inset(pad.min(r.w * 0.5), 0.0), label, role, ink, Align::Left);
                    hits.push((id, hit));
                }
            }
        }
        hits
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
    fn grid_reflows_and_virtualizes() {
        let g = VirtualGrid::new(10_000, 120.0, 140.0, 8.0);
        assert_eq!(g.columns(800.0), 6);
        assert_eq!(g.columns(10.0), 1);
        assert_eq!(g.rows(800.0), 1667);
        let vp = Rect::new(0.0, 0.0, 800.0, 600.0);
        let r = g.visible_range(vp, 0.0);
        assert_eq!(r, 0..(6 * 6));
        let deep = g.visible_range(vp, 148.0 * 100.0);
        assert_eq!(deep.start, 99 * 6);
        assert!(deep.len() <= 7 * 6);
        let c0 = g.cell_rect(vp, 0.0, 0);
        let c1 = g.cell_rect(vp, 0.0, 1);
        assert_eq!((c1.x - c0.x, c0.w, c0.h), (128.0, 120.0, 140.0));
        assert!((c0.x - (800.0 - g.cell_rect(vp, 0.0, 5).right())).abs() < 0.01, "centred block");
        assert_eq!(g.cell_rect(vp, 0.0, 6).y, c0.y + 148.0);
        assert_eq!(g.cell_at(vp, 0.0, (c1.x + 5.0, c1.y + 5.0)), Some(1));
        assert_eq!(g.cell_at(vp, 0.0, (c0.right() + 2.0, c0.y + 5.0)), None, "gap");
        assert!(g.max_scroll(800.0, 600.0) > 0.0);
        let mut c = canvas::<u32>(None);
        let drawn = g.draw(&mut c, vp, 0.0, |c, i, r| c.fill(r, 12.0, i as u32));
        assert_eq!(drawn, r);
        assert_no_circles(&c.cmds);
        assert_clips_balanced(&c.cmds);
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
        let g = VirtualGrid::new(100, 100.0, 100.0, 4.0);
        let mut tg: DirtyTracker<usize> = DirtyTracker::new();
        tg.set_surface(400.0, 440.0);
        tg.begin();
        g.track(&mut tg, vp, 0.0, |i| i, |_| 0);
        assert!(!tg.is_empty() && tg.len() <= g.visible_range(vp, 0.0).len());
    }

    #[test]
    fn breadcrumb_collapses_leading_segments() {
        let segs = ["This PC", "Local Disk (C:)", "Users", "Documents", "Projects", "AetherShell"];
        let b = Breadcrumb::new(&segs);
        let measure = |s: &str| s.chars().count() as f32 * 7.0;
        let wide = b.layout(Rect::new(0.0, 0.0, 2000.0, 32.0), 8.0, 16.0, measure);
        assert_eq!(wide.iter().filter(|p| matches!(p, CrumbPart::Segment { .. })).count(), 6);
        assert_eq!(wide.iter().filter(|p| matches!(p, CrumbPart::Chevron { .. })).count(), 5);
        let narrow = b.layout(Rect::new(0.0, 0.0, 300.0, 32.0), 8.0, 16.0, measure);
        let Some(CrumbPart::Overflow { hidden, .. }) = narrow.first() else { panic!("{narrow:?}") };
        assert!(*hidden > 0);
        assert!(matches!(narrow.last(), Some(CrumbPart::Segment { index: 5, .. })), "current folder always shown");
        let right = narrow.iter().map(|p| match p {
            CrumbPart::Segment { rect, .. } | CrumbPart::Overflow { rect, .. } | CrumbPart::Chevron { rect } => rect.right(),
        });
        assert!(right.fold(0.0, f32::max) <= 300.0 + 0.01);
        // Only the current segment remains when nothing else fits; it is truncated to the bar.
        let tiny = b.layout(Rect::new(0.0, 0.0, 60.0, 32.0), 8.0, 16.0, measure);
        assert!(matches!(tiny.last(), Some(CrumbPart::Segment { index: 5, rect }) if rect.right() <= 60.0 + 0.01));
        assert!(Breadcrumb::new(&[]).layout(Rect::new(0.0, 0.0, 100.0, 32.0), 8.0, 16.0, measure).is_empty());

        let mut c = canvas::<usize>(Some((20.0, 16.0)));
        let hits = b.draw(&mut c, Rect::new(0.0, 0.0, 300.0, 32.0), measure, |i| i);
        assert!(hits.iter().any(|(id, h)| *id == usize::MAX && h.hovered), "overflow menu hovered");
        assert!(hits.iter().any(|(id, _)| *id == 5));
        assert_no_circles(&c.cmds);
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { role: FontRole::BodyBold, .. })), "current in body bold");
    }
}
