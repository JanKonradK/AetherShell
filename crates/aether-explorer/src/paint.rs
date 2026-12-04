//! Retained painting for one Files window: fixed chrome regions diffed in window space, rows
//! diffed in content space, and list scrolling as a `RetainedSurface::scroll` of the view plus
//! the exposed strip. Shared by the host and the perf test so the gate measures the real path.

use std::collections::HashMap;

use aether_types::DesignTokens;
use aether_ui::dirty::{Dirty, DirtyTracker};
use aether_ui::gfx::Gfx;
use aether_ui::present::{RectPx, RetainedSurface};
use aether_ui::scene::Rect;

use crate::ui::{Layer, Scene};

#[derive(Default)]
pub struct Painter {
    pub surface: RetainedSurface,
    fixed: DirtyTracker<u64>,
    /// Scrolled regions of the last frame: key -> (signature, content-space bounds). Diffed per
    /// row (not as one union) so rows leaving the top and entering at the bottom of a scroll
    /// don't dirty the whole view; the scroll strip already covers the entering ones.
    list: HashMap<u64, (u64, Rect)>,
    rendered_scroll_px: Option<i32>,
}

impl Painter {
    /// Forces the next [`Self::paint`] to redraw everything.
    pub fn invalidate(&mut self) {
        self.fixed.invalidate();
        self.list.clear();
        self.rendered_scroll_px = None;
    }

    /// Drops the retained frame (DPI or theme change).
    pub fn reset(&mut self) {
        self.surface.reset();
        self.invalidate();
    }

    /// Renders what changed since the last frame and returns the physical rect to present
    /// (empty when nothing changed). `scroll_px` is the list scroll in whole device pixels.
    pub fn paint(&mut self, gfx: &Gfx, tokens: &DesignTokens, size_px: (i32, i32), dpi: u32, scene: &Scene, scroll_px: i32) -> RectPx {
        let s = dpi as f32 / 96.0;
        self.fixed.set_surface(size_px.0 as f32 / s, size_px.1 as f32 / s);
        self.fixed.begin();
        let mut list = HashMap::with_capacity(self.list.len().max(64));
        let mut changed: Vec<Rect> = Vec::new();
        for r in &scene.regions {
            match r.layer {
                Layer::Fixed => self.fixed.item(r.key, r.sig, r.bounds),
                Layer::Scrolled => {
                    if self.list.remove(&r.key) != Some((r.sig, r.bounds)) {
                        changed.push(r.bounds);
                    }
                    list.insert(r.key, (r.sig, r.bounds));
                }
            }
        }
        // Rows that disappeared (scrolled out, removed, re-keyed).
        changed.extend(self.list.values().map(|(_, b)| *b));
        self.list = list;
        let fd = self.fixed.finish(s);
        let view_px = RectPx::from_dip(scene.layout.view, dpi);
        let bg = tokens.palette.panel_bg;
        let mut full = !self.surface.has_frame() || fd == Dirty::Full || self.rendered_scroll_px.is_none();
        let mut regions: Vec<RectPx> = Vec::new();
        let mut blit = RectPx::default();
        if !full {
            let mut strip = RectPx::default();
            if let Some(prev) = self.rendered_scroll_px {
                let dy = prev - scroll_px;
                if dy != 0 {
                    match self.surface.scroll(view_px, dy) {
                        Some(st) => {
                            strip = st;
                            regions.push(st);
                            blit = blit.union(&view_px);
                        }
                        None => full = true,
                    }
                }
            }
            if let Dirty::Rect(r) = fd {
                regions.push(r);
            }
            let mut rows = RectPx::default();
            for b in &changed {
                let px = RectPx::from_dip(*b, dpi);
                let r = trim_by_strip(RectPx::new(px.l.max(view_px.l), (px.t - scroll_px).max(view_px.t), px.r.min(view_px.r), (px.b - scroll_px).min(view_px.b)), strip);
                if !r.is_empty() {
                    rows = rows.union(&r);
                }
            }
            if !rows.is_empty() {
                regions.push(rows);
            }
        }
        if full {
            match self.surface.render(gfx, size_px, dpi, tokens, bg, &scene.cmds, None) {
                Ok(_) => blit = RectPx::new(0, 0, size_px.0, size_px.1),
                Err(_) => self.invalidate(),
            }
        } else {
            for r in regions.iter().filter(|r| !r.is_empty()) {
                if self.surface.render(gfx, size_px, dpi, tokens, bg, &scene.cmds, Some(*r)).is_err() {
                    self.invalidate();
                    return RectPx::new(0, 0, size_px.0, size_px.1);
                }
                blit = blit.union(r);
            }
        }
        self.rendered_scroll_px = self.surface.has_frame().then_some(scroll_px);
        blit
    }
}

/// The part of `r` the full-width scroll `strip` doesn't already repaint (the strip sits at the
/// top or bottom edge of the view, so the remainder is one rect).
fn trim_by_strip(r: RectPx, strip: RectPx) -> RectPx {
    if r.is_empty() || strip.is_empty() || r.l < strip.l || r.r > strip.r {
        return r;
    }
    if r.t >= strip.t && r.b <= strip.b {
        return RectPx::default();
    }
    if r.t >= strip.t && r.t < strip.b {
        return RectPx::new(r.l, strip.b, r.r, r.b);
    }
    if r.b > strip.t && r.b <= strip.b {
        return RectPx::new(r.l, r.t, r.r, strip.t);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_trimming() {
        let strip = RectPx::new(0, 900, 1000, 1000);
        assert!(trim_by_strip(RectPx::new(10, 920, 500, 980), strip).is_empty(), "inside the strip");
        assert_eq!(trim_by_strip(RectPx::new(10, 850, 500, 950), strip), RectPx::new(10, 850, 500, 900));
        assert_eq!(trim_by_strip(RectPx::new(10, 100, 500, 200), strip), RectPx::new(10, 100, 500, 200));
        let top = RectPx::new(0, 0, 1000, 88);
        assert_eq!(trim_by_strip(RectPx::new(0, 40, 1000, 130), top), RectPx::new(0, 88, 1000, 130));
        assert_eq!(trim_by_strip(RectPx::new(5, 5, 6, 6), RectPx::default()), RectPx::new(5, 5, 6, 6));
    }
}
