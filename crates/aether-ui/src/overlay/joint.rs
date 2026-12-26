//! How a panel joins the frame (the bar and a side Dock are one sheet): square where it touches,
//! rounded where it is free, and a smooth inside curve wherever one of its sides runs into the
//! frame. The panel has the frame's own fill, so sheet and panel read as one piece.
//!
//! Pure geometry in window DIPs; [`super::popover`] owns placement, motion and the window.

use windows::Win32::Foundation::RECT;

use super::unfold::veil;
use crate::frost;
use crate::scene::{Canvas, Cmd, Corner, Rect};
use crate::shadow::BakedShadow;

/// Radius (DIP) of the inside curve, the same where the bar meets a side Dock.
pub const JOINT: f32 = 12.0;
/// A panel closer to the end of its edge than this moves up against it: no thin leftover strips.
const SNAP_DIP: f32 = 2.0 * JOINT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

impl Side {
    const ALL: [Self; 4] = [Self::Left, Self::Top, Self::Right, Self::Bottom];

    /// The side edge runs up and down: panels grow sideways out of it.
    pub fn vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Unit vector from a panel towards this side.
    pub fn towards(self) -> (f32, f32) {
        match self {
            Self::Left => (-1.0, 0.0),
            Self::Top => (0.0, -1.0),
            Self::Right => (1.0, 0.0),
            Self::Bottom => (0.0, 1.0),
        }
    }
}

/// Where a panel leaves the frame (physical screen pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Joint {
    /// What was pressed, flattened onto the frame's inner edge.
    pub from: RECT,
    /// Side of the panel that edge is on.
    pub side: Side,
    /// The other piece of the frame on this display (a side Dock for the bar's panels, the bar
    /// for the Dock's).
    pub beside: Option<Side>,
}

/// What one side of a panel rests against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Touch {
    Free,
    Frame,
    Screen,
}

impl Joint {
    /// The part of the display a panel of this joint may cover.
    pub(super) fn room(&self, work: RECT) -> RECT {
        match self.side {
            Side::Left => RECT { left: self.from.right, ..work },
            Side::Top => RECT { top: self.from.bottom, ..work },
            Side::Right => RECT { right: self.from.left, ..work },
            Side::Bottom => RECT { bottom: self.from.top, ..work },
        }
    }

    /// Placement of a `w × h` panel: on the edge, centred on what was pressed, inside the room.
    pub(super) fn place(&self, (w, h): (i32, i32), work: RECT, dpi: u32) -> RECT {
        let room = self.room(work);
        let (w, h) = (w.min(room.right - room.left).max(1), h.min(room.bottom - room.top).max(1));
        let snap = (SNAP_DIP * dpi.max(96) as f32 / 96.0).round() as i32;
        let along = |centre: i32, len: i32, lo: i32, hi: i32| {
            let at = (centre - len / 2).clamp(lo, hi - len);
            if at - lo < snap {
                lo
            } else if hi - len - at < snap {
                hi - len
            } else {
                at
            }
        };
        let (left, top) = if self.side.vertical() {
            let y = along((self.from.top + self.from.bottom) / 2, h, room.top, room.bottom);
            (if self.side == Side::Left { room.left } else { room.right - w }, y)
        } else {
            let x = along((self.from.left + self.from.right) / 2, w, room.left, room.right);
            (x, if self.side == Side::Top { room.top } else { room.bottom - h })
        };
        RECT { left, top, right: left + w, bottom: top + h }
    }

    /// What each side (left, top, right, bottom) of `outline` rests against inside `room`.
    pub(super) fn touches(&self, outline: Rect, room: Rect) -> [Touch; 4] {
        let gaps = [outline.x - room.x, outline.y - room.y, room.right() - outline.right(), room.bottom() - outline.bottom()];
        std::array::from_fn(|i| {
            let side = Side::ALL[i];
            if side == self.side {
                Touch::Frame
            } else if gaps[i] > 0.75 {
                Touch::Free
            } else if self.beside == Some(side) {
                Touch::Frame
            } else {
                Touch::Screen
            }
        })
    }
}

/// Look of the sheet a panel is cut from.
pub(super) struct Sheet {
    pub fill: u32,
    pub border: u32,
    pub radius: f32,
    /// `0` = still flat on the edge, `1` = open: rim and shadow arrive with the panel.
    pub open: f32,
    /// Changes size every frame.
    pub live: bool,
}

/// Draws the empty panel at `outline`; everything stays inside `room`.
pub(super) fn sheet<A>(c: &mut Canvas<A>, shadow: &BakedShadow, outline: Rect, room: Rect, touch: [Touch; 4], look: &Sheet) {
    c.begin_clip(room);
    c.cmds.extend(veil(&shadow.cmds(outline), look.open));
    // Rounded on its free corners only: the square ones are the cut-off part of a larger shape.
    let past = |t: Touch| if t == Touch::Free { 0.0 } else { JOINT + look.radius };
    let [l, t, r, b] = touch.map(past);
    let body = Rect::new(outline.x - l, outline.y - t, outline.w + l + r, outline.h + t + b);
    // The curve is never deeper than half of the panel, so it swells together with it.
    let deep = outline.w.min(outline.h) * 0.5;
    let joint = JOINT.min(deep);
    let radius = look.radius.min(deep);
    let rim = look.border & 0xFFFF_FF00 | ((look.border & 0xFF) as f32 * look.open).round() as u32;
    c.begin_clip(outline);
    if frost::wanted(&c.tokens) {
        c.push(Cmd::Frost { rect: body, radius: body.clamped_radius(radius), fallback: look.fill, fillet: None, live: look.live, pane: None });
    } else if look.live {
        c.push(Cmd::FillRectLive { rect: body, radius: body.clamped_radius(radius), color: look.fill });
    } else {
        c.fill(body, radius, look.fill);
    }
    c.end_clip();
    // The rim stops where a curve takes over.
    let cut = touch.map(|t| if t == Touch::Frame { joint } else { 0.0 });
    c.begin_clip(Rect::new(outline.x + cut[0], outline.y + cut[1], outline.w - cut[0] - cut[2], outline.h - cut[1] - cut[3]));
    if look.live {
        c.push(Cmd::StrokeRectLive { rect: body, radius: body.clamped_radius(radius), color: rim, width: 1.0 });
    } else {
        c.stroke(body, radius, rim, 1.0);
    }
    c.end_clip();
    for (corner, cell) in curves(outline, touch, joint) {
        curve(c, cell, corner, look.fill, rim);
    }
    c.end_clip();
}

/// One inside curve: the sheet, its rim, and the sheet again a hair further in.
fn curve<A>(c: &mut Canvas<A>, cell: Rect, corner: Corner, fill: u32, rim: u32) {
    c.fillet(cell, corner, fill);
    if rim & 0xFF > 0 {
        let glass = frost::wanted(&c.tokens);
        c.begin_clip(cell);
        // A plain fill also on glass: only the sheet samples the wallpaper.
        c.push(Cmd::Frost { rect: cell, radius: 0.0, fallback: rim, fillet: Some(corner), live: true, pane: None });
        if glass {
            if let Some(Cmd::Frost { pane, .. }) = c.cmds.last_mut() {
                *pane = Some(frost::plain(rim));
            }
        }
        let (dx, dy) = corner.out();
        c.fillet(Rect::new(cell.x + dx * 0.72, cell.y + dy * 0.72, cell.w, cell.h), corner, fill);
        c.end_clip();
    }
}

/// Inside curves of a panel: at each end of a side on the frame whose neighbour is free. Each is
/// the cell and the corner of it that is solid.
fn curves(o: Rect, [left, top, right, bottom]: [Touch; 4], r: f32) -> Vec<(Corner, Rect)> {
    let mut out = Vec::with_capacity(2);
    if r < 0.25 {
        return out;
    }
    let cell = |x: f32, y: f32| Rect::new(x, y, r, r);
    for (wall, is_top) in [(top, true), (bottom, false)] {
        if wall == Touch::Frame {
            let y = if is_top { o.y } else { o.bottom() - r };
            if left == Touch::Free {
                out.push((if is_top { Corner::TopRight } else { Corner::BottomRight }, cell(o.x - r, y)));
            }
            if right == Touch::Free {
                out.push((if is_top { Corner::TopLeft } else { Corner::BottomLeft }, cell(o.right(), y)));
            }
        }
    }
    for (wall, is_left) in [(left, true), (right, false)] {
        if wall == Touch::Frame {
            let x = if is_left { o.x } else { o.right() - r };
            if top == Touch::Free {
                out.push((if is_left { Corner::BottomLeft } else { Corner::BottomRight }, cell(x, o.y - r)));
            }
            if bottom == Touch::Free {
                out.push((if is_left { Corner::TopLeft } else { Corner::TopRight }, cell(x, o.bottom())));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use Touch::{Frame, Free, Screen};

    const WORK: RECT = RECT { left: 38, top: 32, right: 1920, bottom: 1080 };

    fn bar(l: i32, r: i32) -> Joint {
        Joint { from: RECT { left: l, top: 32, right: r, bottom: 32 }, side: Side::Top, beside: Some(Side::Left) }
    }

    fn dip(r: RECT) -> Rect {
        Rect::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
    }

    #[test]
    fn panels_sit_on_the_edge_and_close_small_gaps() {
        let j = bar(900, 1000);
        let mid = j.place((344, 300), WORK, 96);
        assert_eq!((mid.left, mid.top, mid.right, mid.bottom), (778, 32, 1122, 332));
        assert_eq!(j.touches(dip(mid), dip(j.room(WORK))), [Free, Frame, Free, Free]);
        // Near the Dock it joins the Dock, near the screen's side it goes all the way.
        let left = bar(100, 140).place((160, 300), WORK, 96);
        assert_eq!(left.left, 38);
        assert_eq!(j.touches(dip(left), dip(j.room(WORK))), [Frame, Frame, Free, Free]);
        let right = bar(1860, 1900).place((344, 5000), WORK, 96);
        assert_eq!((right.right, right.bottom), (1920, 1080));
        assert_eq!(j.touches(dip(right), dip(j.room(WORK))), [Free, Frame, Screen, Screen]);
        // Out of a side Dock, and up from a bottom bar.
        let dock = Joint { from: RECT { left: 38, top: 1030, right: 38, bottom: 1070 }, side: Side::Left, beside: Some(Side::Top) };
        let p = dock.place((344, 500), WORK, 96);
        assert_eq!((p.left, p.bottom), (38, 1080));
        assert_eq!(dock.touches(dip(p), dip(dock.room(WORK))), [Frame, Free, Free, Screen]);
        let low = Joint { from: RECT { left: 500, top: 1040, right: 600, bottom: 1040 }, side: Side::Bottom, beside: None };
        assert_eq!(low.place((300, 200), RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, 96).bottom, 1040);
    }

    #[test]
    fn a_curve_fills_every_corner_between_the_frame_and_a_free_side() {
        let o = Rect::new(100.0, 32.0, 300.0, 200.0);
        let at = |t| curves(o, t, 12.0).into_iter().map(|(c, r)| (c, r.x, r.y)).collect::<Vec<_>>();
        assert_eq!(at([Free, Frame, Free, Free]), [(Corner::TopRight, 88.0, 32.0), (Corner::TopLeft, 400.0, 32.0)]);
        assert_eq!(at([Frame, Frame, Free, Free]), [(Corner::TopLeft, 400.0, 32.0), (Corner::TopLeft, 100.0, 232.0)]);
        assert_eq!(at([Free, Frame, Screen, Free]), [(Corner::TopRight, 88.0, 32.0)]);
        assert_eq!(at([Frame, Free, Free, Screen]), [(Corner::BottomLeft, 100.0, 20.0)]);
        assert!(curves(o, [Free, Frame, Free, Free], 0.0).is_empty());
    }
}
