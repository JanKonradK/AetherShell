//! Dirty rects from two consecutive display lists, for retained / layered surfaces whose builders
//! always emit a complete frame (Settings, the launcher).
//!
//! Every command gets a stable key (its kind, geometry and occurrence, never its list index, so a
//! hover fill inserted before a row does not shift every later key) and a signature (its full
//! content plus its predecessor's key, so pure reorders are caught too). A [`DirtyTracker`] turns
//! changed, new and vanished commands into the union of their old and new bounds. Bounds follow
//! the active clip and transform stacks, so a moved transform dirties its children where they were
//! and where they are. Hashing is manual (bitmaps by key, floats by bits): zero allocation once the
//! maps are warm.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher, Hash, Hasher};

use aether_ui::dirty::{Dirty, DirtyTracker};
use aether_ui::scene::{Cmd, Rect};

type Fixed = BuildHasherDefault<DefaultHasher>;

/// Per-surface diff state; keep one per window so its maps keep their capacity.
#[derive(Default)]
pub struct CmdDirty {
    tracker: DirtyTracker<u64>,
    seen: HashMap<u64, u32, Fixed>,
    clips: Vec<Option<Rect>>,
    xforms: Vec<(f32, f32, f32, f32, f32)>,
}

fn h_f(h: &mut DefaultHasher, v: f32) {
    h.write_u32(v.to_bits());
}

fn h_rect(h: &mut DefaultHasher, r: &Rect) {
    for v in [r.x, r.y, r.w, r.h] {
        h_f(h, v);
    }
}

/// `(kind, geometry)` hash: what identifies a command across frames.
fn base_key(cmd: &Cmd) -> u64 {
    let mut h = DefaultHasher::new();
    std::mem::discriminant(cmd).hash(&mut h);
    match cmd {
        Cmd::FillRect { rect, .. }
        | Cmd::StrokeRect { rect, .. }
        | Cmd::GradRect { rect, .. }
        | Cmd::FillRectLive { rect, .. }
        | Cmd::StrokeRectLive { rect, .. }
        | Cmd::GradRectLive { rect, .. }
        | Cmd::GradStrokeRect { rect, .. }
        | Cmd::Bitmap { rect, .. }
        | Cmd::BitmapRounded { rect, .. }
        | Cmd::BitmapCover { rect, .. }
        | Cmd::Frost { rect, .. }
        | Cmd::PushClip(rect) => h_rect(&mut h, rect),
        Cmd::BitmapLive { rect, slot, .. } => {
            h_rect(&mut h, rect);
            h.write_u64(*slot);
        }
        Cmd::Text { rect, text, .. } | Cmd::TextWrap { rect, text, .. } => {
            h_rect(&mut h, rect);
            text.hash(&mut h);
        }
        Cmd::Line { a, b, .. } => {
            for v in [a.0, a.1, b.0, b.1] {
                h_f(&mut h, v);
            }
        }
        Cmd::Spark { base_y, points, .. } => {
            h_f(&mut h, *base_y);
            h.write_usize(points.len());
        }
        Cmd::PushTransform { cx, cy, .. } => {
            h_f(&mut h, *cx);
            h_f(&mut h, *cy);
        }
        Cmd::PopClip | Cmd::PopTransform => {}
    }
    h.finish()
}

/// Full-content hash (colors, radii, text, transform parameters, bitmap identity).
fn content(cmd: &Cmd, h: &mut DefaultHasher) {
    match cmd {
        Cmd::FillRect { radius, color, .. } | Cmd::FillRectLive { radius, color, .. } => {
            h_f(h, *radius);
            h.write_u32(*color);
        }
        Cmd::StrokeRect { radius, color, width, .. } | Cmd::StrokeRectLive { radius, color, width, .. } => {
            h_f(h, *radius);
            h.write_u32(*color);
            h_f(h, *width);
        }
        Cmd::GradRect { radius, c0, c1, vertical, .. } | Cmd::GradRectLive { radius, c0, c1, vertical, .. } => {
            h_f(h, *radius);
            h.write_u32(*c0);
            h.write_u32(*c1);
            vertical.hash(h);
        }
        Cmd::GradStrokeRect { radius, width, angle_deg, stops, live, .. } => {
            h_f(h, *radius);
            h_f(h, *width);
            h_f(h, *angle_deg);
            for (pos, col) in stops {
                h_f(h, *pos);
                h.write_u32(*col);
            }
            live.hash(h);
        }
        Cmd::Line { color, width, .. } => {
            h.write_u32(*color);
            h_f(h, *width);
        }
        Cmd::Text { role, color, align, .. } | Cmd::TextWrap { role, color, align, .. } => {
            role.hash(h);
            h.write_u32(*color);
            align.hash(h);
        }
        Cmd::Spark { points, color, fill, .. } => {
            for (x, y) in points {
                h_f(h, *x);
                h_f(h, *y);
            }
            h.write_u32(*color);
            h.write_u32(*fill);
        }
        Cmd::Bitmap { bitmap, .. } => {
            h.write_u64(bitmap.key);
            h.write_usize(bitmap.bgra.as_ptr() as usize);
        }
        Cmd::BitmapRounded { radius, bitmap, .. } | Cmd::BitmapCover { radius, bitmap, .. } => {
            h_f(h, *radius);
            h.write_u64(bitmap.key);
            h.write_usize(bitmap.bgra.as_ptr() as usize);
        }
        Cmd::BitmapLive { src, gen, bitmap, .. } => {
            h.write_u64(*gen);
            match src {
                Some(r) => h_rect(h, r),
                None => h.write_u8(0),
            }
            h.write_u64(bitmap.key);
            h.write_usize(bitmap.bgra.as_ptr() as usize);
        }
        Cmd::Frost { radius, fallback, fillet, .. } => {
            h_f(h, *radius);
            h.write_u32(*fallback);
            fillet.hash(h);
            h.write_u64(aether_ui::frost::generation());
        }
        Cmd::PushTransform { scale, dx, dy, .. } => {
            h_f(h, *scale);
            h_f(h, *dx);
            h_f(h, *dy);
        }
        Cmd::PushClip(_) | Cmd::PopClip | Cmd::PopTransform => {}
    }
}

/// Untransformed bounds; `None` for stack commands.
fn raw_bounds(cmd: &Cmd) -> Option<Rect> {
    match cmd {
        Cmd::FillRect { rect, .. }
        | Cmd::GradRect { rect, .. }
        | Cmd::FillRectLive { rect, .. }
        | Cmd::GradRectLive { rect, .. }
        | Cmd::Text { rect, .. }
        | Cmd::TextWrap { rect, .. }
        | Cmd::Bitmap { rect, .. }
        | Cmd::BitmapRounded { rect, .. }
        | Cmd::BitmapCover { rect, .. }
        | Cmd::BitmapLive { rect, .. }
        | Cmd::Frost { rect, .. } => Some(*rect),
        Cmd::StrokeRect { rect, width, .. }
        | Cmd::StrokeRectLive { rect, width, .. }
        | Cmd::GradStrokeRect { rect, width, .. } => {
            let w = width.max(0.0);
            Some(Rect::new(rect.x - w, rect.y - w, rect.w + 2.0 * w, rect.h + 2.0 * w))
        }
        Cmd::Line { a, b, width, .. } => {
            let w = width.max(1.0);
            let (x0, y0) = (a.0.min(b.0) - w, a.1.min(b.1) - w);
            Some(Rect::new(x0, y0, (a.0 - b.0).abs() + 2.0 * w, (a.1 - b.1).abs() + 2.0 * w))
        }
        Cmd::Spark { points, base_y, .. } => {
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, *base_y, f32::MIN, *base_y);
            for (x, y) in points {
                (x0, x1, y0, y1) = (x0.min(*x), x1.max(*x), y0.min(*y), y1.max(*y));
            }
            (x1 >= x0).then(|| Rect::new(x0 - 2.0, y0 - 2.0, x1 - x0 + 4.0, y1 - y0 + 4.0))
        }
        Cmd::PushClip(_) | Cmd::PopClip | Cmd::PushTransform { .. } | Cmd::PopTransform => None,
    }
}

fn map(r: Rect, (cx, cy, s, dx, dy): (f32, f32, f32, f32, f32)) -> Rect {
    Rect::new(cx + (r.x - cx) * s + dx, cy + (r.y - cy) * s + dy, r.w * s, r.h * s)
}

impl CmdDirty {
    /// Forces the next frame to be full (size, DPI, theme or surface reset).
    pub fn invalidate(&mut self) {
        self.tracker.invalidate();
    }

    /// Diffs `cmds` (surface DIPs, `w x h`) against the previous frame; `scale` is device px / DIP.
    pub fn diff(&mut self, cmds: &[Cmd], (w, h): (f32, f32), scale: f32) -> Dirty {
        self.tracker.set_surface(w, h);
        self.tracker.begin();
        self.seen.clear();
        self.clips.clear();
        self.xforms.clear();
        let mut prev_key = 0u64;
        for cmd in cmds {
            let base = base_key(cmd);
            let n = self.seen.entry(base).or_insert(0);
            *n += 1;
            let mut kh = DefaultHasher::new();
            kh.write_u64(base);
            kh.write_u32(*n);
            let key = kh.finish();
            let mut sh = DefaultHasher::new();
            content(cmd, &mut sh);
            sh.write_u64(prev_key);
            let sig = sh.finish();
            prev_key = key;
            let xf = |r: Rect, xs: &[(f32, f32, f32, f32, f32)]| xs.iter().rev().fold(r, |r, t| map(r, *t));
            let bounds = match cmd {
                Cmd::PushClip(r) => {
                    let mapped = xf(*r, &self.xforms);
                    let cur = self.clips.last().copied().flatten();
                    let clip = match cur {
                        Some(c) => mapped.intersect(&c).or(Some(Rect::new(mapped.x, mapped.y, 0.0, 0.0))),
                        None => Some(mapped),
                    };
                    self.clips.push(clip);
                    Rect::default()
                }
                Cmd::PopClip => {
                    self.clips.pop();
                    Rect::default()
                }
                Cmd::PushTransform { cx, cy, scale, dx, dy } => {
                    self.xforms.push((*cx, *cy, *scale, *dx, *dy));
                    Rect::default()
                }
                Cmd::PopTransform => {
                    self.xforms.pop();
                    Rect::default()
                }
                _ => {
                    let r = raw_bounds(cmd).map(|r| xf(r, &self.xforms)).unwrap_or_default();
                    match self.clips.last().copied().flatten() {
                        Some(c) => r.intersect(&c).unwrap_or_default(),
                        None => r,
                    }
                }
            };
            self.tracker.item(key, sig, bounds);
        }
        self.tracker.finish(scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_ui::scene::{Align, FontRole};

    fn text(y: f32, s: &str) -> Cmd {
        Cmd::Text { rect: Rect::new(10.0, y, 200.0, 20.0), text: s.into(), role: FontRole::Body, color: 0xFFFF_FFFF, align: Align::Left }
    }

    fn fill(r: Rect, color: u32) -> Cmd {
        Cmd::FillRect { rect: r, radius: 4.0, color }
    }

    fn frame() -> Vec<Cmd> {
        let mut v = vec![fill(Rect::new(0.0, 0.0, 800.0, 600.0), 0x1111_11FF)];
        for i in 0..20 {
            v.push(text(i as f32 * 28.0, &format!("Row {i}")));
        }
        v
    }

    #[test]
    fn first_frame_is_full_then_unchanged_frames_are_empty() {
        let mut d = CmdDirty::default();
        assert_eq!(d.diff(&frame(), (800.0, 600.0), 2.0), Dirty::Full);
        assert_eq!(d.diff(&frame(), (800.0, 600.0), 2.0), Dirty::None);
    }

    #[test]
    fn an_inserted_hover_fill_dirties_only_its_row() {
        let mut d = CmdDirty::default();
        d.diff(&frame(), (800.0, 600.0), 1.0);
        let mut f = frame();
        f.insert(6, fill(Rect::new(4.0, 140.0, 300.0, 28.0), 0x2222_22FF));
        let Dirty::Rect(r) = d.diff(&f, (800.0, 600.0), 1.0) else { panic!("dirty rect expected") };
        assert!(r.t >= 139 && r.b <= 169 && r.r <= 320, "{r:?}");
    }

    #[test]
    fn reorders_and_moved_transforms_are_caught() {
        let mut d = CmdDirty::default();
        let a = fill(Rect::new(0.0, 0.0, 40.0, 40.0), 0xFF00_00FF);
        let b = fill(Rect::new(20.0, 20.0, 40.0, 40.0), 0x00FF_00FF);
        let bg = fill(Rect::new(0.0, 0.0, 800.0, 600.0), 0x1111_11FF);
        d.diff(&[bg.clone(), a.clone(), b.clone()], (800.0, 600.0), 1.0);
        assert!(matches!(d.diff(&[bg.clone(), b.clone(), a.clone()], (800.0, 600.0), 1.0), Dirty::Rect(_)));
        let t = |dy| Cmd::PushTransform { cx: 0.0, cy: 0.0, scale: 1.0, dx: 0.0, dy };
        d.diff(&[bg.clone(), t(0.0), a.clone(), Cmd::PopTransform], (800.0, 600.0), 1.0);
        let Dirty::Rect(r) = d.diff(&[bg, t(30.0), a, Cmd::PopTransform], (800.0, 600.0), 1.0) else { panic!() };
        assert!(r.t <= 0 && r.b >= 70, "old and new place: {r:?}");
    }

    #[test]
    fn bitmap_live_dirties_only_its_rect_when_gen_or_src_changes() {
        use std::sync::Arc;
        let bmp = Arc::new(aether_ui::scene::BitmapData { key: 9, width: 2, height: 2, bgra: Arc::from(vec![0u8; 16]) });
        let live = |gen, src| Cmd::BitmapLive { rect: Rect::new(100.0, 200.0, 64.0, 36.0), src, slot: 1, gen, bitmap: bmp.clone() };
        let mut d = CmdDirty::default();
        let mut f = frame();
        f.push(live(1, None));
        d.diff(&f, (800.0, 600.0), 1.0);
        assert_eq!(d.diff(&f, (800.0, 600.0), 1.0), Dirty::None);
        *f.last_mut().unwrap() = live(2, None);
        let Dirty::Rect(r) = d.diff(&f, (800.0, 600.0), 1.0) else { panic!("dirty rect expected") };
        // Bounds plus the tracker's anti-alias pad; nothing else on the surface.
        assert!(r.l >= 96 && r.t >= 198 && r.r <= 168 && r.b <= 238, "{r:?}");
        *f.last_mut().unwrap() = live(2, Some(Rect::new(0.0, 0.0, 1.0, 1.0)));
        assert!(matches!(d.diff(&f, (800.0, 600.0), 1.0), Dirty::Rect(_)));
    }
}
