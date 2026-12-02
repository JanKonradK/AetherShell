//! Square-to-Search marquee geometry: drag anchor + cursor → clamped screen rectangle.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl SelRect {
    pub const EMPTY: SelRect = SelRect { x: 0, y: 0, w: 0, h: 0 };

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn right(self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(self) -> i32 {
        self.y + self.h
    }

    fn from_edges(l: i32, t: i32, r: i32, b: i32) -> SelRect {
        SelRect { x: l, y: t, w: (r - l).max(0), h: (b - t).max(0) }
    }

    /// Grow by `d` on every side (shrink when negative).
    pub fn inflate(self, d: i32) -> SelRect {
        SelRect::from_edges(self.x - d, self.y - d, self.right() + d, self.bottom() + d)
    }

    /// Overlap of two rectangles, `None` when they do not intersect.
    pub fn intersect(self, o: SelRect) -> Option<SelRect> {
        let r = SelRect::from_edges(self.x.max(o.x), self.y.max(o.y), self.right().min(o.right()), self.bottom().min(o.bottom()));
        (!r.is_empty()).then_some(r)
    }

    /// Bounding box of two rectangles; an empty side is ignored.
    pub fn union(self, o: SelRect) -> SelRect {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        SelRect::from_edges(self.x.min(o.x), self.y.min(o.y), self.right().max(o.right()), self.bottom().max(o.bottom()))
    }
}

/// Everything the selection chrome may touch: the selection grown by `pad` (frame, glow,
/// corner brackets) plus the size pill, clamped to `screen`.
pub fn chrome_bounds(sel: SelRect, pad: i32, pill: SelRect, screen: SelRect) -> SelRect {
    sel.inflate(pad.max(0)).union(pill).intersect(screen).unwrap_or(SelRect::EMPTY)
}

/// Repaint strips for a marquee moving from `prev` to `next`: for each edge, the band between
/// its old and new position grown by `pad`, spanning both rectangles. Together they cover the
/// symmetric difference of the two cut-outs and the chrome (±`pad`) along both rectangles'
/// edges; the interior that stays clear is never repainted. Unchanged edges produce no strip
/// unless the rectangle changed size (corner brackets scale with it).
pub fn dirty_strips(prev: SelRect, next: SelRect, pad: i32) -> Vec<SelRect> {
    if prev == next {
        return Vec::new();
    }
    let pad = pad.max(1);
    let top = prev.y.min(next.y) - pad;
    let bottom = prev.bottom().max(next.bottom()) + pad;
    let left = prev.x.min(next.x) - pad;
    let right = prev.right().max(next.right()) + pad;
    let resized = (prev.w, prev.h) != (next.w, next.h);
    let band = |a: i32, b: i32| (a.min(b) - pad, a.max(b) + pad);
    let mut out = Vec::with_capacity(4);
    let mut push = |moved: bool, r: SelRect| {
        if (moved || resized) && !r.is_empty() {
            out.push(r);
        }
    };
    let (l0, l1) = band(prev.x, next.x);
    push(prev.x != next.x, SelRect::from_edges(l0, top, l1, bottom));
    let (r0, r1) = band(prev.right(), next.right());
    push(prev.right() != next.right(), SelRect::from_edges(r0, top, r1, bottom));
    let (t0, t1) = band(prev.y, next.y);
    push(prev.y != next.y, SelRect::from_edges(left, t0, right, t1));
    let (b0, b1) = band(prev.bottom(), next.bottom());
    push(prev.bottom() != next.bottom(), SelRect::from_edges(left, b0, right, b1));
    out
}

/// Smallest accepted marquee side; movement below this on both axes is a tap.
pub const MIN_SIDE: i32 = 6;
const TAP_W: i32 = 260;
const TAP_H: i32 = 140;

/// Live marquee while dragging: any drag direction, clamped to the screen, no minimum size.
pub fn drag_rect(a: Pt, b: Pt, screen_w: i32, screen_h: i32) -> Option<SelRect> {
    if screen_w <= 0 || screen_h <= 0 {
        return None;
    }
    let x0 = (a.x.min(b.x).floor() as i32).clamp(0, screen_w - 1);
    let y0 = (a.y.min(b.y).floor() as i32).clamp(0, screen_h - 1);
    let x1 = (a.x.max(b.x).ceil() as i32).clamp(x0, screen_w);
    let y1 = (a.y.max(b.y).ceil() as i32).clamp(y0, screen_h);
    Some(SelRect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

/// Final selection on release. A tap (< 6 px on both axes) becomes a 260×140 box centred on the
/// click; otherwise the normalised, clamped drag rectangle when both sides are >= 6 px.
pub fn resolve_rect(a: Pt, b: Pt, screen_w: i32, screen_h: i32) -> Option<SelRect> {
    if screen_w <= 8 || screen_h <= 8 {
        return None;
    }
    let (dx, dy) = ((b.x - a.x).abs(), (b.y - a.y).abs());
    if dx < MIN_SIDE as f32 && dy < MIN_SIDE as f32 {
        let (w, h) = (TAP_W.min(screen_w), TAP_H.min(screen_h));
        let cx = ((a.x + b.x) * 0.5).round() as i32;
        let cy = ((a.y + b.y) * 0.5).round() as i32;
        let x = (cx - w / 2).clamp(0, screen_w - w);
        let y = (cy - h / 2).clamp(0, screen_h - h);
        return Some(SelRect { x, y, w, h });
    }
    drag_rect(a, b, screen_w, screen_h).filter(|r| r.w >= MIN_SIDE && r.h >= MIN_SIDE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, y: f32) -> Pt {
        Pt { x, y }
    }

    #[test]
    fn all_four_drag_directions_normalise() {
        let want = SelRect { x: 100, y: 200, w: 300, h: 150 };
        for (a, b) in [
            (pt(100.0, 200.0), pt(400.0, 350.0)),
            (pt(400.0, 350.0), pt(100.0, 200.0)),
            (pt(400.0, 200.0), pt(100.0, 350.0)),
            (pt(100.0, 350.0), pt(400.0, 200.0)),
        ] {
            assert_eq!(resolve_rect(a, b, 1920, 1080), Some(want));
        }
    }

    #[test]
    fn clamps_to_screen_and_enforces_minimum() {
        assert_eq!(resolve_rect(pt(-50.0, -20.0), pt(30.0, 40.0), 1920, 1080), Some(SelRect { x: 0, y: 0, w: 30, h: 40 }));
        assert_eq!(
            resolve_rect(pt(1900.0, 1000.0), pt(2500.0, 1300.0), 1920, 1080),
            Some(SelRect { x: 1900, y: 1000, w: 20, h: 80 })
        );
        assert_eq!(resolve_rect(pt(10.0, 10.0), pt(200.0, 13.0), 1920, 1080), None);
        assert_eq!(resolve_rect(pt(10.0, 10.0), pt(16.0, 16.0), 1920, 1080), Some(SelRect { x: 10, y: 10, w: 6, h: 6 }));
        assert_eq!(resolve_rect(pt(0.0, 0.0), pt(100.0, 100.0), 8, 8), None);
    }

    #[test]
    fn tap_expands_and_clamps_to_screen() {
        assert_eq!(resolve_rect(pt(10.0, 12.0), pt(12.0, 14.0), 1920, 1080), Some(SelRect { x: 0, y: 0, w: 260, h: 140 }));
        assert_eq!(resolve_rect(pt(960.0, 540.0), pt(960.0, 540.0), 1920, 1080), Some(SelRect { x: 830, y: 470, w: 260, h: 140 }));
        assert_eq!(resolve_rect(pt(5.0, 5.0), pt(5.0, 5.0), 200, 100), Some(SelRect { x: 0, y: 0, w: 200, h: 100 }));
    }

    fn covered(strips: &[SelRect], x: i32, y: i32) -> bool {
        strips.iter().any(|r| r.contains(x, y))
    }

    #[test]
    fn dirty_strips_cover_symmetric_difference() {
        let mut seed = 0x9E37_79B9u32;
        let mut rnd = |n: i32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % n as u32) as i32
        };
        let pad = 3;
        for _ in 0..400 {
            let a = SelRect { x: rnd(40), y: rnd(30), w: rnd(30), h: rnd(20) };
            let b = if rnd(2) == 0 {
                SelRect { x: rnd(40), y: rnd(30), w: rnd(30), h: rnd(20) }
            } else {
                SelRect { x: a.x + rnd(5) - 2, y: a.y, w: a.w, h: a.h + rnd(5) - 2 }
            };
            let strips = dirty_strips(a, b, pad);
            assert!(strips.len() <= 4);
            for y in -pad..60 + pad {
                for x in -pad..80 + pad {
                    if a.contains(x, y) != b.contains(x, y) {
                        assert!(covered(&strips, x, y), "{a:?} -> {b:?} misses ({x},{y})");
                    }
                    // Chrome band of either rectangle whenever the size changed.
                    for r in [a, b] {
                        let near = r.inflate(pad).contains(x, y) && !r.inflate(-pad).contains(x, y);
                        if (a.w, a.h) != (b.w, b.h) && near && !r.is_empty() {
                            assert!(covered(&strips, x, y), "{a:?} -> {b:?} chrome ({x},{y})");
                        }
                    }
                }
            }
        }
        let r = SelRect { x: 10, y: 10, w: 50, h: 40 };
        assert!(dirty_strips(r, r, 8).is_empty());
        // Dragging only the right edge by 1 px repaints a single thin strip.
        let s = dirty_strips(r, SelRect { w: 51, ..r }, 8);
        assert!(s.len() == 4 && s[0].w == 16 && s[1].w == 17);
        let moved = dirty_strips(r, SelRect { x: 11, ..r }, 8);
        assert_eq!(moved.len(), 2);
    }

    #[test]
    fn chrome_bounds_clamps() {
        let screen = SelRect { x: 0, y: 0, w: 1920, h: 1080 };
        let sel = SelRect { x: 5, y: 1000, w: 100, h: 70 };
        let pill = SelRect { x: 60, y: 1074, w: 80, h: 24 };
        assert_eq!(chrome_bounds(sel, 12, pill, screen), SelRect { x: 0, y: 988, w: 140, h: 92 });
        let mid = SelRect { x: 500, y: 400, w: 10, h: 10 };
        assert_eq!(chrome_bounds(mid, 4, SelRect::EMPTY, screen), SelRect { x: 496, y: 396, w: 18, h: 18 });
        assert_eq!(chrome_bounds(SelRect { x: 3000, y: 0, w: 5, h: 5 }, 2, SelRect::EMPTY, screen), SelRect::EMPTY);
    }

    #[test]
    fn live_drag_rect_has_no_minimum() {
        assert_eq!(drag_rect(pt(50.0, 50.0), pt(48.0, 52.0), 100, 100), Some(SelRect { x: 48, y: 50, w: 2, h: 2 }));
        assert_eq!(drag_rect(pt(0.0, 0.0), pt(1.0, 1.0), 0, 10), None);
    }
}
