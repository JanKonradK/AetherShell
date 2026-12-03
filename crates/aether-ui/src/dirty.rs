//! Per-frame dirty-rect tracking by keyed signatures (generalises the Dock's signature cache and
//! the Hub's hover dirty rect).
//!
//! Each frame the owner reports every drawn item as `(key, signature, bounds)`. An item whose
//! signature or bounds changed, appeared or disappeared dirties its old and new bounds. The union
//! is padded by [`TEXT_PAD_DIP`] horizontally (text is culled by vertical extent only, so glyph
//! overhang must stay inside the rect) and converted to physical pixels. More than half the
//! surface, the first frame and an explicit [`DirtyTracker::invalidate`] give [`Dirty::Full`].

use std::collections::HashMap;
use std::hash::Hash;

use crate::present::RectPx;
use crate::scene::Rect;

/// Horizontal safety pad around dirty bounds, in DIPs.
pub const TEXT_PAD_DIP: f32 = 2.0;

/// What the next frame has to redraw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dirty {
    /// Nothing changed.
    None,
    /// Only this physical-pixel rect.
    Rect(RectPx),
    /// The whole surface.
    Full,
}

impl Dirty {
    /// The `dirty` argument of a present / render call: `None` = full frame, `Some(empty)` =
    /// nothing to redraw.
    pub fn as_present(self) -> Option<RectPx> {
        match self {
            Dirty::None => Some(RectPx::default()),
            Dirty::Rect(r) => Some(r),
            Dirty::Full => None,
        }
    }

    pub fn is_none(self) -> bool {
        self == Dirty::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Item {
    sig: u64,
    bounds: Rect,
}

/// Keyed signature tracker; reuse one per surface so its maps keep their capacity (no per-frame
/// allocation once warm).
#[derive(Debug, Clone)]
pub struct DirtyTracker<K: Eq + Hash + Copy> {
    prev: HashMap<K, Item>,
    cur: HashMap<K, Item>,
    /// Union of dirty bounds in DIPs.
    acc: Option<Rect>,
    /// Surface size in DIPs (for the half-surface rule and clamping).
    surface: (f32, f32),
    full: bool,
}

impl<K: Eq + Hash + Copy> Default for DirtyTracker<K> {
    fn default() -> Self {
        Self { prev: HashMap::new(), cur: HashMap::new(), acc: None, surface: (0.0, 0.0), full: true }
    }
}

fn union(a: Option<Rect>, b: Rect) -> Option<Rect> {
    if !(b.w > 0.0 && b.h > 0.0 && b.x.is_finite() && b.y.is_finite() && b.w.is_finite() && b.h.is_finite()) {
        return a;
    }
    Some(match a {
        None => b,
        Some(a) => {
            let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
            Rect::new(x0, y0, a.right().max(b.right()) - x0, a.bottom().max(b.bottom()) - y0)
        }
    })
}

impl<K: Eq + Hash + Copy> DirtyTracker<K> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Surface size in DIPs; a change forces a full frame.
    pub fn set_surface(&mut self, w: f32, h: f32) {
        if self.surface != (w, h) {
            self.surface = (w, h);
            self.full = true;
        }
    }

    /// The next [`Self::finish`] returns [`Dirty::Full`] (size, theme or DPI change).
    pub fn invalidate(&mut self) {
        self.full = true;
    }

    /// Marks `r` dirty this frame regardless of signatures (e.g. a caret blink).
    pub fn touch(&mut self, r: Rect) {
        self.acc = union(self.acc, r);
    }

    /// Starts a frame.
    pub fn begin(&mut self) {
        std::mem::swap(&mut self.prev, &mut self.cur);
        self.cur.clear();
    }

    /// Reports item `k` drawn this frame with signature `sig` inside `bounds` (DIPs).
    pub fn item(&mut self, k: K, sig: u64, bounds: Rect) {
        let now = Item { sig, bounds };
        match self.prev.get(&k) {
            Some(old) if *old == now => {}
            Some(old) => {
                self.acc = union(union(self.acc, old.bounds), bounds);
            }
            None => self.acc = union(self.acc, bounds),
        }
        self.cur.insert(k, now);
    }

    /// Ends the frame: dirties items that disappeared and returns what to redraw at `scale`
    /// (device pixels per DIP).
    pub fn finish(&mut self, scale: f32) -> Dirty {
        for (k, old) in &self.prev {
            if !self.cur.contains_key(k) {
                self.acc = union(self.acc, old.bounds);
            }
        }
        let acc = self.acc.take();
        if std::mem::take(&mut self.full) {
            return Dirty::Full;
        }
        let Some(r) = acc else { return Dirty::None };
        let s = if scale.is_finite() { scale.max(1.0) } else { 1.0 };
        let padded = Rect::new(r.x - TEXT_PAD_DIP, r.y, r.w + 2.0 * TEXT_PAD_DIP, r.h);
        let (sw, sh) = self.surface;
        let clipped = if sw > 0.0 && sh > 0.0 { padded.intersect(&Rect::new(0.0, 0.0, sw, sh)) } else { Some(padded) };
        let Some(c) = clipped else { return Dirty::None };
        let px = RectPx::from_dip(c, (s * 96.0).round() as u32);
        if px.is_empty() {
            return Dirty::None;
        }
        if sw > 0.0 && sh > 0.0 {
            let total = f64::from(sw * s) * f64::from(sh * s);
            if px.area() as f64 * 2.0 > total {
                return Dirty::Full;
            }
        }
        Dirty::Rect(px)
    }

    /// Items tracked by the last frame.
    pub fn len(&self) -> usize {
        self.cur.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cur.is_empty()
    }
}

/// Order-sensitive 64-bit signature of anything hashable (FNV-free: std SipHash, fixed keys).
pub fn signature<T: Hash + ?Sized>(v: &T) -> u64 {
    use std::hash::Hasher;
    let mut h = std::hash::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(t: &mut DirtyTracker<u8>, items: &[(u8, u64, Rect)]) -> Dirty {
        t.begin();
        for &(k, sig, r) in items {
            t.item(k, sig, r);
        }
        t.finish(1.5)
    }

    #[test]
    fn unchanged_frames_are_clean_and_changes_union_old_and_new() {
        let mut t: DirtyTracker<u8> = DirtyTracker::new();
        t.set_surface(2560.0, 42.0);
        let a = Rect::new(100.0, 5.0, 80.0, 32.0);
        let b = Rect::new(200.0, 5.0, 60.0, 32.0);
        assert_eq!(frame(&mut t, &[(1, 1, a), (2, 1, b)]), Dirty::Full, "first frame");
        assert_eq!(frame(&mut t, &[(1, 1, a), (2, 1, b)]), Dirty::None);
        // Signature change: that item only, padded 2 DIP horizontally.
        let d = frame(&mut t, &[(1, 2, a), (2, 1, b)]);
        assert_eq!(d, Dirty::Rect(RectPx::from_dip(Rect::new(98.0, 5.0, 84.0, 32.0), 144)));
        // Hover moving from item 1 to item 2: both.
        let d = frame(&mut t, &[(1, 1, a), (2, 2, b)]);
        assert_eq!(d, Dirty::Rect(RectPx::from_dip(Rect::new(98.0, 5.0, 164.0, 32.0), 144)));
        // A moved item dirties where it was and where it is; a removed one where it was.
        let moved = Rect::new(300.0, 5.0, 60.0, 32.0);
        let d = frame(&mut t, &[(1, 1, a), (2, 2, moved)]);
        assert_eq!(d, Dirty::Rect(RectPx::from_dip(Rect::new(198.0, 5.0, 164.0, 32.0), 144)));
        let d = frame(&mut t, &[(1, 1, a)]);
        assert_eq!(d, Dirty::Rect(RectPx::from_dip(Rect::new(298.0, 5.0, 64.0, 32.0), 144)));
        assert_eq!(t.len(), 1);
        // A new item appears.
        assert!(matches!(frame(&mut t, &[(1, 1, a), (3, 1, b)]), Dirty::Rect(_)));
    }

    #[test]
    fn large_areas_resizes_and_invalidation_go_full() {
        let mut t: DirtyTracker<u8> = DirtyTracker::new();
        t.set_surface(400.0, 300.0);
        let small = Rect::new(10.0, 10.0, 20.0, 20.0);
        frame(&mut t, &[(1, 1, small)]);
        assert_eq!(frame(&mut t, &[(1, 1, small)]), Dirty::None);
        let big = Rect::new(0.0, 0.0, 400.0, 200.0);
        assert_eq!(frame(&mut t, &[(1, 2, big)]), Dirty::Full, "> 50 %");
        t.invalidate();
        assert_eq!(frame(&mut t, &[(1, 2, big)]), Dirty::Full);
        t.set_surface(500.0, 300.0);
        assert_eq!(frame(&mut t, &[(1, 2, big)]), Dirty::Full);
        assert_eq!(frame(&mut t, &[(1, 2, big)]), Dirty::None);
        // Clamped to the surface; NaN bounds are ignored; touch() always dirties.
        t.begin();
        t.item(1, 2, big);
        t.item(9, 1, Rect::new(f32::NAN, 0.0, 5.0, 5.0));
        t.touch(Rect::new(-50.0, 290.0, 60.0, 40.0));
        assert_eq!(t.finish(1.0), Dirty::Rect(RectPx::new(0, 290, 12, 300)));
        assert_eq!(Dirty::None.as_present(), Some(RectPx::default()));
        assert_eq!(Dirty::Full.as_present(), None);
        assert_ne!(signature(&(1u8, "a")), signature(&(1u8, "b")));
    }
}
