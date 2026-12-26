//! Panel morph: a panel pours out of the frame where it was pressed. The outline runs from that part
//! of the edge to the panel on springs (the sides along the edge lead, depth follows with a soft
//! landing), the content cascades in behind the growing edge at its final layout, and closing folds
//! the same shape back.
//!
//! All geometry is physical screen pixels. Pure: [`super::popover`] owns the window and drawing.

use windows::Win32::Foundation::RECT;

use super::joint::Side;
use crate::frost::Pane;
use crate::motion::{ease_out_cubic, Preset, Spring};
use crate::present::{translate_cmds, RectPx};
use crate::scene::{fade, Cmd, Rect};

/// Sides along the edge: quick, they have the least to travel.
const SIDE: Preset = Preset::new(26.0, 0.84);
/// Depth: slower and softer, so the panel pours out and lands with a slight overshoot.
const DEPTH: Preset = Preset::new(20.0, 0.78);
/// Folding back never overshoots the edge.
const FOLD: Preset = Preset::new(30.0, 1.0);
/// Furthest an edge may pass its rest position, in DIPs (the window keeps this much room).
pub(super) const SLACK_DIP: f32 = 8.0;
/// Content cascade: first row delay, spread over the panel depth, and one row's own duration.
const CASCADE: (f32, f32, f32) = (0.05, 0.16, 0.24);
/// Content leaves this fast when folding.
const LEAVE: f32 = 0.09;
/// Travel of a row settling into place, in DIPs.
const RISE_DIP: f32 = 10.0;
/// Clicks this soon after opening belong to the click that opened the panel (double click).
const GUARD: f32 = 0.22;

#[derive(Debug, Clone)]
pub(super) struct Morph {
    /// Left, top, right, bottom.
    edges: [Spring; 4],
    from: RECT,
    /// The panel grows sideways, out of a side Dock.
    sideways: bool,
    /// Rest rect of the open panel.
    card: RECT,
    /// Every rest position of this morph; an edge may pass it by [`SLACK_DIP`] only.
    range: RECT,
    /// Seconds since the content began to appear, or to leave when `folding`.
    age: f32,
    /// `age` when folding began: how far the content had come in.
    left_at: f32,
    folding: bool,
}

/// One frame of the outline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Shape {
    pub outline: (f32, f32, f32, f32),
    /// `0` = flat on the edge, `1` = the open panel.
    pub open: f32,
}

fn sides(r: RECT) -> [f32; 4] {
    [r.left as f32, r.top as f32, r.right as f32, r.bottom as f32]
}

impl Morph {
    /// Starts flat on the edge.
    pub fn open(from: RECT, card: RECT, sideways: bool) -> Self {
        let mut m = Self {
            edges: sides(from).map(|v| Spring::new(v, 0.0, 1.0).with_eps(0.3, 12.0)),
            from,
            sideways,
            card,
            range: union(from, card),
            age: 0.0,
            left_at: 0.0,
            folding: false,
        };
        m.aim(card, SIDE, DEPTH);
        m
    }

    /// A panel at rest on `now` that glides to `card` (its content changed size). Content stays.
    pub fn resize(from: RECT, now: RECT, card: RECT, sideways: bool) -> Self {
        let mut m = Self::open(from, card, sideways);
        for (e, v) in m.edges.iter_mut().zip(sides(now)) {
            e.x = v;
        }
        m.range = union(m.range, now);
        m.age = f32::MAX;
        m
    }

    fn aim(&mut self, to: RECT, side: Preset, depth: Preset) {
        for (i, (e, v)) in self.edges.iter_mut().zip(sides(to)).enumerate() {
            e.retune(if (i % 2 == 0) != self.sideways { side } else { depth });
            e.set(v);
        }
    }

    /// Continues towards `card` from wherever the shape is.
    pub fn retarget(&mut self, from: RECT, card: RECT) {
        if self.folding {
            (self.folding, self.age) = (false, 0.0);
        } else if self.card == card {
            return;
        }
        (self.from, self.card) = (from, card);
        self.range = union(self.range, union(from, card));
        self.aim(card, SIDE, DEPTH);
    }

    pub fn fold(&mut self) {
        if !self.folding {
            self.left_at = self.age;
            (self.folding, self.age) = (true, 0.0);
            self.aim(self.from, FOLD, FOLD);
        }
    }

    #[cfg(test)]
    pub fn folding(&self) -> bool {
        self.folding
    }

    /// Advances one frame; `false` once at rest.
    pub fn step(&mut self, dt: f32) -> bool {
        self.age += dt;
        let moving = self.edges.iter_mut().fold(false, |m, e| e.step(dt) | m);
        if self.folding {
            // The last pixel of a critically damped tail is invisible.
            return moving && self.edges.iter().any(|e| (e.target - e.x).abs() > 1.0);
        }
        moving || self.age < CASCADE.0 + CASCADE.1 + CASCADE.2
    }

    /// Whether a click should be ignored as the tail of the one that opened the panel.
    pub fn guarded(&self) -> bool {
        !self.folding && self.age < GUARD
    }

    pub fn shape(&self, scale: f32) -> Shape {
        let slack = SLACK_DIP * scale;
        let (start, card, r) = (sides(self.from), sides(self.card), sides(self.range));
        let e: [f32; 4] = std::array::from_fn(|i| self.edges[i].x.clamp(r[i % 2] - slack, r[2 + i % 2] + slack));
        let span = |s: [f32; 4]| (s[2] - s[0]) + (s[3] - s[1]);
        let (from, to) = (span(start), span(card));
        let open = if (to - from).abs() < 1.0 { 1.0 } else { ((span(e) - from) / (to - from)).clamp(0.0, 1.0) };
        Shape { outline: (e[0], e[1], (e[2] - e[0]).max(1.0), (e[3] - e[1]).max(1.0)), open }
    }

    /// The panel's content for this frame: rows appear one after another from the frame outwards,
    /// each settling out of `side`'s direction; folding fades them together.
    pub fn content(&self, cmds: &[Cmd], height: f32, side: Side) -> Vec<Cmd> {
        if self.folding {
            let left = (1.0 - self.age / LEAVE).clamp(0.0, 1.0);
            return if left > 0.0 { veil(&cascade(cmds, self.left_at, height, side), left) } else { Vec::new() };
        }
        cascade(cmds, self.age, height, side)
    }
}

fn cascade(cmds: &[Cmd], age: f32, height: f32, side: Side) -> Vec<Cmd> {
        let (first, spread, each) = CASCADE;
        if age >= first + spread + each {
            return cmds.to_vec();
        }
        let mut out = Vec::with_capacity(cmds.len());
        let mut i = 0;
        while i < cmds.len() {
            // A clip or transform moves with everything inside it.
            let end = group_end(cmds, i);
            let y = cmds[i..end].iter().find_map(|c| c.bounds().or(if let Cmd::PushClip(r) = c { Some(*r) } else { None })).map_or(0.0, |r| r.y);
            let depth = (y / height.max(1.0)).clamp(0.0, 1.0);
            let depth = if side == Side::Bottom { 1.0 - depth } else { depth };
            let p = ease_out_cubic((age - first - spread * depth) / each);
            if p > 0.0 {
                let ((dx, dy), rise) = (side.towards(), (1.0 - p) * RISE_DIP);
                out.extend(veil(&translate_cmds(&cmds[i..end], dx * rise, dy * rise), p));
            }
            i = end;
        }
        out
}

/// End of the command group starting at `i`: past the matching pop, or the next command.
fn group_end(cmds: &[Cmd], i: usize) -> usize {
    let mut depth = 0usize;
    for (k, c) in cmds.iter().enumerate().skip(i) {
        match c {
            Cmd::PushClip(_) | Cmd::PushTransform { .. } => depth += 1,
            Cmd::PopClip | Cmd::PopTransform => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 {
            return k + 1;
        }
    }
    cmds.len()
}

/// `cmds` at opacity `t`, pictures included ([`fade`] can only drop those).
pub(super) fn veil(cmds: &[Cmd], t: f32) -> Vec<Cmd> {
    if t <= 0.0 {
        // Keep the clip structure valid without drawing anything.
        return Vec::new();
    }
    let mut out = cmds.to_vec();
    if t >= 1.0 {
        return out;
    }
    for c in &mut out {
        if let Cmd::Frost { pane: Some(p), .. } = c {
            p.alpha *= t;
            continue;
        }
        let (rect, radius, bitmap, cover) = match c {
            Cmd::Bitmap { rect, bitmap } => (*rect, 0.0, bitmap, false),
            Cmd::BitmapRounded { rect, radius, bitmap } => (*rect, *radius, bitmap, false),
            Cmd::BitmapCover { rect, radius, bitmap } => (*rect, *radius, bitmap, true),
            _ => continue,
        };
        let (bw, bh) = (bitmap.width as f32, bitmap.height as f32);
        let src = if cover && rect.w > 0.0 && rect.h > 0.0 {
            let k = (rect.w / bw.max(1.0)).max(rect.h / bh.max(1.0));
            let (w, h) = (rect.w / k, rect.h / k);
            Rect::new((bw - w) * 0.5, (bh - h) * 0.5, w, h)
        } else {
            Rect::new(0.0, 0.0, bw, bh)
        };
        let pane = Pane { src, bitmap: std::sync::Arc::new(bitmap.clone()), alpha: t };
        *c = Cmd::Frost { rect, radius, fallback: 0, fillet: None, live: false, pane: Some(pane) };
    }
    fade(&mut out, t);
    out
}

/// Smallest rect covering both.
pub(super) fn union(a: RECT, b: RECT) -> RECT {
    RECT { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }
}

/// Window pixels that two consecutive outlines touch, shadow included.
pub(super) fn swept(a: Rect, b: Rect, margin: f32, dpi: u32) -> RectPx {
    let (x, y) = (a.x.min(b.x) - margin, a.y.min(b.y) - margin);
    let (r, d) = (a.right().max(b.right()) + margin, a.bottom().max(b.bottom()) + margin);
    RectPx::from_dip(Rect::new(x, y, r - x, d - y), dpi)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Align, BitmapData, FontRole};

    const PILL: RECT = RECT { left: 800, top: 32, right: 1100, bottom: 32 };
    const CARD: RECT = RECT { left: 780, top: 32, right: 1120, bottom: 452 };

    fn run(m: &mut Morph) -> (Vec<Shape>, f32) {
        let (mut out, mut t) = (vec![m.shape(1.0)], 0.0);
        while m.step(1.0 / 120.0) {
            t += 1.0 / 120.0;
            out.push(m.shape(1.0));
            assert!(t < 1.5, "never settles");
        }
        (out, t)
    }

    #[test]
    fn pours_out_of_the_edge_lands_softly_and_folds_back_into_it() {
        let mut m = Morph::open(PILL, CARD, false);
        assert_eq!(m.shape(1.0), Shape { outline: (800.0, 32.0, 300.0, 1.0), open: 0.0 });
        let (frames, t) = run(&mut m);
        assert!((0.3..0.75).contains(&t), "{t}");
        assert_eq!(m.shape(1.0).outline, (780.0, 32.0, 340.0, 420.0));
        let deepest = frames.iter().map(|s| s.outline.3).fold(0.0, f32::max);
        assert!(deepest > 421.0 && deepest <= 420.0 + SLACK_DIP, "soft landing: {deepest}");
        assert!(frames.iter().all(|s| s.outline.1 == 32.0), "stays attached to the bar");
        m.fold();
        let (frames, t) = run(&mut m);
        assert!(t < 0.45, "{t}");
        assert!(frames.windows(2).all(|w| w[1].outline.3 <= w[0].outline.3 + 0.01), "folds without bouncing");
        assert!(m.shape(1.0).outline.3 < 2.0);
    }

    #[test]
    fn interrupting_keeps_position_and_speed() {
        let mut m = Morph::open(PILL, CARD, false);
        (0..12).for_each(|_| { m.step(1.0 / 120.0); });
        let before = m.shape(1.0);
        m.fold();
        assert_eq!(m.shape(1.0).outline, before.outline);
        m.step(1.0 / 120.0);
        let half = m.shape(1.0);
        m.retarget(PILL, CARD);
        assert!(!m.folding());
        assert_eq!(m.shape(1.0).outline, half.outline);
        run(&mut m);
        assert_eq!(m.shape(1.0).open, 1.0);
        // New content height while open: only the outline moves.
        let tall = RECT { bottom: 552, ..CARD };
        let m = Morph::resize(PILL, CARD, tall, false);
        assert_eq!(m.shape(1.0).outline.3, 420.0);
        let c = [Cmd::FillRect { rect: Rect::new(0.0, 0.0, 10.0, 10.0), radius: 0.0, color: 0xFFFF_FFFF }];
        assert_eq!(m.content(&c, 520.0, Side::Top).len(), 1);
    }

    #[test]
    fn rows_cascade_from_the_frame_outwards_and_pictures_fade() {
        let row = |y: f32| Cmd::Text {
            rect: Rect::new(16.0, y, 200.0, 20.0), text: "Row".into(), role: FontRole::Body, color: 0xFFFF_FFFF, align: Align::Left,
        };
        let art = Cmd::BitmapCover { rect: Rect::new(0.0, 0.0, 40.0, 20.0), radius: 8.0, bitmap: BitmapData { key: 9, width: 8, height: 8, bgra: vec![255; 256].into() } };
        let cmds = [art, Cmd::PushClip(Rect::new(0.0, 100.0, 300.0, 40.0)), row(100.0), Cmd::PopClip, row(380.0)];
        let mut m = Morph::open(PILL, CARD, false);
        assert!(m.content(&cmds, 420.0, Side::Top).is_empty());
        (0..17).for_each(|_| { m.step(0.01); });
        let out = m.content(&cmds, 420.0, Side::Top);
        let Cmd::Frost { pane: Some(p), .. } = &out[0] else { panic!("{:?}", out[0]) };
        assert!(p.alpha > 0.5 && p.alpha < 1.0);
        assert_eq!((p.src.y, p.src.w, p.src.h), (2.0, 8.0, 4.0), "still cropped to cover");
        let inks: Vec<(u32, f32)> = out.iter().filter_map(|c| match c { Cmd::Text { color, rect, .. } => Some((color & 0xFF, rect.y)), _ => None }).collect();
        assert!(inks.len() == 1 || inks[0].0 > inks[1].0, "nearer rows lead: {inks:?}");
        assert!(inks[0].1 < 100.0, "settles out of the frame");
        assert_eq!(out.iter().filter(|c| matches!(c, Cmd::PushClip(_))).count(), out.iter().filter(|c| matches!(c, Cmd::PopClip)).count());
        run(&mut m);
        assert_eq!(m.content(&cmds, 420.0, Side::Top).len(), cmds.len());
    }

    #[test]
    fn a_double_click_does_not_press_what_appears_under_the_pointer() {
        let mut m = Morph::open(PILL, CARD, false);
        m.step(0.1);
        assert!(m.guarded());
        (0..4).for_each(|_| { m.step(0.05); });
        assert!(!m.guarded());
    }
}
