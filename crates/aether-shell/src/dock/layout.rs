//! Pure Dock geometry for every edge and DPI on a 4-point grid.
//!
//! Cross axis: `c` runs from the canvas edge that touches the screen edge (`0`) inwards. The body
//! (the visible surface) starts [`MARGIN`] from that edge and is [`thickness`] thick; past it the
//! canvas keeps inner headroom for the 2 DIP lift, bounces and the gliding label pill.
//!
//! Main axis: the ULW canvas has a fixed capacity (grown in [`CAP_STEP`]-slot steps, never shrunk
//! while visible) plus a one-slot overhang at each end, so tiles appearing / leaving and the
//! label pill never resize the layered window. The body is centred in it.
//!
//! A flush side Dock ([`super::placement::flush_side`]) is a solid strip instead: the body fills
//! the work-area height and touches the screen edge. `c` stays relative to the body ([`MARGIN`] =
//! its outer side), so tiles, drags and drop zones share the same offsets in both styles. Apps start
//! at its top and folders and Trash sit at its bottom, so opening an app never moves another tile.

use aether_types::{BarEdge, DockConfig, DockPosition};
use aether_ui::overlay::joint::JOINT;
use aether_ui::scene::{Corner, Rect};
use aether_ui::shadow::BAKED_MARGIN_DIP;
use windows::Win32::Foundation::RECT;

use super::ring::RING;
use super::state::{Section, Tile, TileKey};

/// A crowded Dock shrinks larger icons to this edge in [`CROWD_STEP`]s before it overflows.
/// Smaller configured sizes are kept as they are.
pub const CROWD_ICON: f32 = 40.0;
/// Coarse on purpose: an always-shown Dock re-reserves its strip when the fitted icon changes.
pub const CROWD_STEP: f32 = 4.0;
/// Body padding at both main-axis ends: with half a slot's padding the end icons sit as far from
/// the end as they do from the sides of a floating Dock.
pub const END_PAD: f32 = 3.0;
/// Body padding on both sides of the icons of a floating Dock.
pub const PAD: f32 = 8.0;
/// The same for a flush strip, which is as thin as its icons allow: the ring and 1 DIP to spare.
pub const FLUSH_PAD: f32 = RING + 1.0;
/// Gap between the work-area edge and the body, and between the body and other windows.
pub const MARGIN: f32 = 4.0;
/// Main-axis zone of a section separator (the line is 1 device px, centred).
pub const SEP_ZONE: f32 = 12.0;
/// Inner headroom of a bottom Dock: lift, bounce and the label pill.
pub const HEADROOM: f32 = 44.0;
/// Hover / keyboard lift towards the inner side.
pub const LIFT: f32 = 2.0;
/// Label pill.
pub const LABEL_H: f32 = 28.0;
pub const LABEL_R: f32 = 8.0;
pub const LABEL_GAP: f32 = 8.0;
pub const LABEL_PAD_X: f32 = 12.0;
pub const LABEL_MAX_W: f32 = 240.0;
/// Capacity grows in steps of this many slots.
pub const CAP_STEP: usize = 4;
/// Pulling a pinned tile this far inwards (× icon) removes it on release.
pub const UNPIN_PULL: f32 = 0.75;
/// Least cross-axis height for optional inline app labels (`dock.show_labels && !pure_macos`).
pub const LABEL_STRIP_H: f32 = 14.0;
/// Extra main-axis width per slot when inline app labels are shown on a horizontal Dock.
pub const LABEL_SLOT_EXTRA: f32 = 18.0;
/// Gap drop zones reach this far into the neighbouring tiles (DIP).
pub const GAP_REACH: f32 = 10.0;

/// `v` DIP down to a whole device pixel: artwork between two pixels is soft.
fn floor_px(v: f32, scale: f32) -> f32 {
    (v * scale + 0.01).floor() / scale
}

/// [`FLUSH_PAD`] in whole device pixels: the ring and at least one pixel to spare.
fn flush_pad(scale: f32) -> f32 {
    (FLUSH_PAD * scale + 0.01).floor().max((RING * scale - 0.01).ceil() + 1.0) / scale
}

/// Space between neighbouring icons. Even, so icons land on whole pixels, and wide enough that two
/// rings stay apart while the hover zoom is at its peak.
pub fn slot_pad(icon: f32) -> f32 {
    if icon <= 48.0 { 10.0 } else { 12.0 }
}

/// Inline label line for `small` text: tall enough for descenders at every text size.
pub fn label_strip(small: f32) -> f32 {
    (small * 1.35).ceil().max(LABEL_STRIP_H)
}

/// Thickness of a floating body: 64 DIP at a 48 DIP icon, plus the inline label line `label_h`.
pub fn thickness_with_labels(icon: f32, label_h: f32) -> f32 {
    2.0 * PAD + icon + label_h
}

/// Thickness of a floating body: 64 DIP at a 48 DIP icon.
#[cfg(test)]
pub fn thickness(icon: f32) -> f32 {
    thickness_with_labels(icon, 0.0)
}

pub fn is_vertical(pos: DockPosition) -> bool {
    matches!(pos, DockPosition::Left | DockPosition::Right)
}

/// Inner headroom: side Docks show the label beside the tile, so they keep room for its width.
pub fn headroom(pos: DockPosition) -> f32 {
    if is_vertical(pos) {
        LABEL_GAP + LABEL_MAX_W + 4.0
    } else {
        HEADROOM
    }
}

/// Body main-axis length for `tiles` slots of width `slot_w` and `seps` separators.
pub fn body_len_with_slot(slot_w: f32, tiles: usize, seps: usize) -> f32 {
    2.0 * END_PAD + tiles as f32 * slot_w + seps as f32 * SEP_ZONE
}

/// Separators between non-empty neighbouring sections.
fn separator_count(tiles: &[Tile]) -> usize {
    tiles.windows(2).filter(|w| w[0].section != w[1].section).count()
}

/// Capacity for `needed` slots: next multiple of [`CAP_STEP`] (min 8), never below `prev`.
pub fn capacity(needed: usize, prev: usize) -> usize {
    let c = needed.div_ceil(CAP_STEP).max(2) * CAP_STEP;
    c.max(prev)
}

/// Resolved Dock geometry (canvas DIPs unless noted).
#[derive(Debug, Clone, PartialEq)]
pub struct DockGeom {
    pub pos: DockPosition,
    pub dpi: u32,
    pub icon: f32,
    /// Body padding on both sides of the icon.
    pub pad: f32,
    pub thick: f32,
    /// Height of the inline app labels on this horizontal Dock, `0` without them.
    pub label_h: f32,
    /// Extra main-axis slot padding with inline labels.
    pub slot_extra: f32,
    /// Canvas size in DIPs / physical px and its screen origin.
    pub canvas: (f32, f32),
    pub phys: (i32, i32),
    pub origin: (i32, i32),
    /// The visible surface.
    pub body: Rect,
    /// Visible tiles in order with their resting main-axis slot start.
    pub tiles: Vec<(Tile, f32)>,
    /// Main-axis centres of the separators.
    pub seps: Vec<f32>,
    /// Group indices that did not fit (listed by the More tile).
    pub hidden: Vec<usize>,
    pub cap: usize,
    /// Solid full-height side strip: no margin, frame, corners or shadow.
    pub flush: bool,
    /// A bar runs along this end of a flush strip: the two are one sheet with a curved inside corner.
    pub bar: Option<BarEdge>,
    /// Folders and Trash sit at the bottom of a flush strip, apart from the apps.
    pub anchored: bool,
    /// Cross travel (DIP) of the reveal slide: the full canvas on an outer edge, a short slide
    /// when another monitor continues past that edge.
    pub travel: f32,
}

impl DockGeom {
    pub fn scale(&self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }

    pub fn slot(&self) -> f32 {
        self.icon + slot_pad(self.icon) + self.slot_extra
    }

    /// Hover lift: a flush strip has no room for one.
    pub fn lift(&self) -> f32 {
        if self.flush { 0.0 } else { LIFT }
    }

    /// Largest hover zoom that keeps the ring inside the body.
    pub fn zoom_max(&self) -> f32 {
        (self.icon + 2.0 * self.pad) / (self.icon + 2.0 * RING)
    }

    /// How far the body moved out from [`MARGIN`]: all the way when flush.
    fn edge_shift(&self) -> f32 {
        if self.flush { MARGIN } else { 0.0 }
    }

    /// Reserved AppBar strip (physical px): the body, plus its margins unless flush.
    pub fn reserve_px(&self) -> i32 {
        reserve_thickness(self.thick - 2.0 * self.edge_shift(), self.dpi)
    }

    /// Rect at cross offset `c` (from the screen-edge side) and main offset `m`.
    pub fn place(&self, c: f32, m: f32, len_c: f32, len_m: f32) -> Rect {
        let (w, h) = self.canvas;
        let c = c - self.edge_shift();
        match self.pos {
            DockPosition::Bottom => Rect::new(m, h - c - len_c, len_m, len_c),
            DockPosition::Left => Rect::new(c, m, len_c, len_m),
            DockPosition::Right => Rect::new(w - c - len_c, m, len_c, len_m),
        }
    }

    /// Full-thickness hit slot at main start `m`.
    pub fn slot_rect(&self, m: f32) -> Rect {
        self.place(MARGIN, m, self.thick, self.slot())
    }

    /// Inside curve where the strip meets the bar: its cell, and the corner of it that is solid.
    pub fn joint(&self) -> Option<(Rect, Corner)> {
        let top = self.bar.filter(|_| self.flush)? == BarEdge::Top;
        let left = self.pos == DockPosition::Left;
        let x = if left { self.body.right() } else { self.body.x - JOINT };
        let y = if top { self.body.y } else { self.body.bottom() - JOINT };
        let corner = match (left, top) {
            (true, true) => Corner::TopLeft,
            (false, true) => Corner::TopRight,
            (true, false) => Corner::BottomLeft,
            (false, false) => Corner::BottomRight,
        };
        Some((Rect::new(x, y, JOINT, JOINT), corner))
    }

    pub fn show_labels(&self) -> bool {
        self.label_h > 0.0
    }

    /// Icon rect at main start `m`, lifted `lift` DIP inwards.
    pub fn icon_rect(&self, m: f32, lift: f32) -> Rect {
        let main_off = ((self.slot() - self.icon) * 0.5 * self.scale()).round() / self.scale();
        self.place(MARGIN + self.pad + self.label_h + lift, m + main_off, self.icon, self.icon)
    }

    /// Compact inline label strip under the icon.
    pub fn inline_label_rect(&self, m: f32) -> Rect {
        self.place(MARGIN + self.pad - 3.0, m + 2.0, self.label_h, (self.slot() - 4.0).max(8.0))
    }

    /// Label pill `w` wide centred on main `center`, kept inside the canvas.
    pub fn label_rect(&self, center: f32, w: f32) -> Rect {
        let w = w.clamp(LABEL_H, LABEL_MAX_W);
        let c = MARGIN + self.thick + LABEL_GAP;
        let main_len = if is_vertical(self.pos) { self.canvas.1 } else { self.canvas.0 };
        if is_vertical(self.pos) {
            let m = (center - LABEL_H * 0.5).clamp(4.0, (main_len - LABEL_H - 4.0).max(4.0));
            self.place(c, m, w, LABEL_H)
        } else {
            let m = (center - w * 0.5).clamp(4.0, (main_len - w - 4.0).max(4.0));
            self.place(c, m, LABEL_H, w)
        }
    }

    /// Separator line (1 device px) at main centre `m`.
    pub fn separator_rect(&self, m: f32) -> Rect {
        let len = (self.icon * 0.55).round();
        let px = 1.0 / self.scale();
        self.place(MARGIN + self.pad + self.label_h + (self.icon - len) * 0.5, m - px * 0.5, len, px)
    }

    /// Main-axis coordinate of a canvas point.
    pub fn main_of(&self, (x, y): (f32, f32)) -> f32 {
        if is_vertical(self.pos) {
            y
        } else {
            x
        }
    }

    /// Inward cross distance of a canvas point from the canvas' screen-edge side.
    pub fn cross_of(&self, (x, y): (f32, f32)) -> f32 {
        let (w, h) = self.canvas;
        self.edge_shift()
            + match self.pos {
                DockPosition::Bottom => h - y,
                DockPosition::Left => x,
                DockPosition::Right => w - x,
            }
    }

    /// Translation (DIP) for moving content `d` DIP inwards.
    pub fn inward(&self, d: f32) -> (f32, f32) {
        match self.pos {
            DockPosition::Bottom => (0.0, -d),
            DockPosition::Left => (d, 0.0),
            DockPosition::Right => (-d, 0.0),
        }
    }

    pub fn tile(&self, key: TileKey) -> Option<(Tile, f32)> {
        self.tiles.iter().find(|(t, _)| t.key == key).copied()
    }

    /// Screen rect (physical px) of a canvas DIP rect for a canvas at `origin`.
    pub fn to_screen(&self, origin: (i32, i32), r: Rect) -> RECT {
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        RECT { left: origin.0 + px(r.x), top: origin.1 + px(r.y), right: origin.0 + px(r.right()), bottom: origin.1 + px(r.bottom()) }
    }

    /// Canvas origin moved `off` DIP towards the screen edge (reveal slide).
    pub fn reveal_origin(&self, off: f32) -> (i32, i32) {
        let d = (off * self.scale()).round() as i32;
        let (x, y) = self.origin;
        match self.pos {
            DockPosition::Bottom => (x, y + d),
            DockPosition::Left => (x - d, y),
            DockPosition::Right => (x + d, y),
        }
    }

    /// Where app tile `key`, dragged so its centre is at main `m`, would go; `None` outside its
    /// group. A pinned app moves among the pins of its own group. An open app that is not pinned
    /// can only join the pinned group, which keeps it in the Dock.
    pub fn insertion(&self, key: TileKey, m: f32) -> Option<Insertion> {
        let (own, _) = self.tile(key)?;
        let section = if own.pinned { own.section } else { Section::Pinned };
        let slot = self.slot();
        let of = |s: Section| self.tiles.iter().filter(move |(t, _)| t.section == s && t.key != TileKey::More);
        // Pins of the group as `(tile, rank among all pins, slot start)`.
        let pins: Vec<(TileKey, usize, f32)> = of(section).filter(|(t, _)| t.pinned).filter_map(|(t, at)| Some((t.key, t.group?, *at))).collect();
        let (start, end) = match (pins.first(), pins.last()) {
            (Some(first), Some(last)) => (if section == Section::Running { self.tiles[0].1 } else { first.2 - SEP_ZONE }, last.2 + slot * 1.5),
            // No pinned group yet: it would start behind the open apps.
            _ => {
                let open = of(Section::Running).last()?.1 + slot;
                (open, open + slot * 1.5)
            }
        };
        if m < start || m > end {
            return None;
        }
        let rest: Vec<(usize, f32)> = pins.iter().filter(|(k, ..)| *k != key).map(|(_, rank, at)| (*rank, at + slot * 0.5)).collect();
        let at = insert_index(m, &rest.iter().map(|(_, c)| *c).collect::<Vec<_>>());
        // Ranks count the other pins only, as `pins_with` does.
        let among = |rank: usize| rank - usize::from(own.pinned && own.group.is_some_and(|g| g < rank));
        let pin = if pins.iter().position(|(k, ..)| *k == key) == Some(at) {
            own.group?
        } else if let Some((rank, _)) = rest.get(at) {
            among(*rank)
        } else {
            rest.last().map_or(usize::MAX, |(rank, _)| among(*rank) + 1)
        };
        Some(Insertion { section, at, pin })
    }
}

/// Place a dragged app tile would take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Insertion {
    pub section: Section,
    /// Position among the other pinned tiles of `section`.
    pub at: usize,
    /// Position among the other `dock.pin_apps` (`usize::MAX` = last).
    pub pin: usize,
}

/// Number of `centers` before `m`.
pub fn insert_index(m: f32, centers: &[f32]) -> usize {
    centers.iter().filter(|c| **c < m).count()
}

/// Whether a pinned tile pulled `inward` DIP from its resting cross position is removed.
pub fn beyond_unpin(inward: f32, icon: f32) -> bool {
    inward > UNPIN_PULL * icon
}

/// Monitor facts the layout needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    /// Work area (or the Dock's reserved strip merged into it), physical px.
    pub work: RECT,
    pub dpi: u32,
    /// Another monitor continues past the Dock edge.
    pub seam: bool,
}

/// Lays out `tiles` (in order) on `screen`. Shrinks icons to [`CROWD_ICON`], then moves pinned apps
/// that are not open, and after them open apps, into a More tile behind the last app.
#[cfg(test)]
pub fn compute(tiles: &[Tile], screen: Screen, pos: DockPosition, icon_size: f32, prev_cap: usize) -> DockGeom {
    compute_with_labels(tiles, screen, pos, icon_size, prev_cap, 0.0, false)
}

/// Like [`compute`], with inline labels `label_h` high beneath the icons of a bottom Dock, or
/// a `flush` full-height strip on a side edge (ignored at the bottom).
pub fn compute_with_labels(
    tiles: &[Tile],
    screen: Screen,
    pos: DockPosition,
    icon_size: f32,
    prev_cap: usize,
    label_h: f32,
    flush: bool,
) -> DockGeom {
    let scale = screen.dpi.max(96) as f32 / 96.0;
    let work = screen.work;
    let vertical = is_vertical(pos);
    let flush = flush && vertical;
    let label_h = if vertical { 0.0 } else { label_h };
    let slot_extra = if label_h > 0.0 { LABEL_SLOT_EXTRA } else { 0.0 };
    let extent_px = if vertical { work.bottom - work.top } else { work.right - work.left };
    let extent = (extent_px as f32 / scale).max(200.0);
    let max_body = extent - 2.0 * MARGIN;

    let mut icon = DockConfig::clamp_icon(icon_size);
    let fits = |icon: f32, t: &[Tile]| body_len_with_slot(icon + slot_pad(icon) + slot_extra, t.len(), separator_count(t)) <= max_body;
    while !fits(icon, tiles) && icon > CROWD_ICON {
        icon = (((icon / CROWD_STEP).ceil() - 1.0) * CROWD_STEP).max(CROWD_ICON);
    }
    let mut shown: Vec<Tile> = tiles.to_vec();
    let mut hidden: Vec<usize> = Vec::new();
    if !fits(icon, &shown) {
        let with_more = |shown: &[Tile]| {
            let mut v = shown.to_vec();
            let at = v.iter().rposition(|t| t.section != Section::Utility).map_or(0, |i| i + 1);
            let section = at.checked_sub(1).map_or(Section::Pinned, |i| v[i].section);
            v.insert(at, Tile { key: TileKey::More, section, group: None, pinned: false });
            v
        };
        loop {
            let last = |f: &dyn Fn(&Tile) -> bool| shown.iter().rposition(|t| t.key.is_app() && f(t));
            let victim = last(&|t| t.section == Section::Pinned).or_else(|| last(&|t| !t.pinned)).or_else(|| last(&|_| true));
            let Some(i) = victim else { break };
            hidden.extend(shown.remove(i).group);
            if fits(icon, &with_more(&shown)) {
                break;
            }
        }
        if !hidden.is_empty() {
            shown = with_more(&shown);
        }
        hidden.sort_unstable();
    }

    let snap = |v: f32| (v * scale).round() / scale;
    let floor_px = |v: f32| floor_px(v, scale);
    // Flush: a whole-pixel width meets the reserved strip, and whole-pixel sides keep icons sharp.
    let pad = if flush { flush_pad(scale) } else { PAD };
    let thick = if flush { snap(icon + 2.0 * pad) } else { thickness_with_labels(icon, label_h) };
    let slot = floor_px(icon + slot_pad(icon) + slot_extra);
    let slot_extra = slot - icon - slot_pad(icon);
    let seps_n = separator_count(&shown);
    let cap = capacity(shown.len(), prev_cap);
    let cap_len = body_len_with_slot(slot, cap, 2) + 2.0 * slot;
    let main_len = if flush { extent } else { cap_len.min(extent) };
    let cross_len = if flush { thick + snap(headroom(pos)) } else { MARGIN + thick + headroom(pos) };
    let canvas = if vertical { (cross_len, main_len) } else { (main_len, cross_len) };
    let blen = body_len_with_slot(slot, shown.len(), seps_n);
    let body_m = if flush { 0.0 } else { floor_px(((main_len - blen) * 0.5).max(0.0)) };
    // Folders and Trash at the bottom of the strip, once there is room to tell the groups apart.
    let utilities = shown.iter().filter(|t| t.section == Section::Utility).count();
    let anchor = floor_px(main_len - snap(END_PAD) - utilities as f32 * slot);
    let anchored = flush && utilities > 0 && main_len - blen >= slot;

    let mut geom = DockGeom {
        pos,
        dpi: screen.dpi.max(96),
        icon,
        pad,
        thick,
        label_h,
        slot_extra,
        canvas,
        phys: ((canvas.0 * scale).round().max(1.0) as i32, (canvas.1 * scale).round().max(1.0) as i32),
        origin: (0, 0),
        body: Rect::new(0.0, 0.0, 0.0, 0.0),
        tiles: Vec::with_capacity(shown.len()),
        seps: Vec::new(),
        hidden,
        cap,
        flush,
        bar: None,
        anchored,
        travel: if screen.seam { BAKED_MARGIN_DIP } else { cross_len },
    };
    geom.body = if flush { geom.place(MARGIN, 0.0, thick, main_len) } else { geom.place(MARGIN, body_m, thick, blen) };
    let mut m = snap(body_m + END_PAD);
    for (i, t) in shown.iter().enumerate() {
        let starts = i > 0 && shown[i - 1].section != t.section;
        if anchored && t.section == Section::Utility && (starts || i == 0) {
            m = anchor;
        } else if starts {
            geom.seps.push(m + SEP_ZONE * 0.5);
            m = floor_px(m + SEP_ZONE);
        }
        geom.tiles.push((*t, m));
        m += slot;
    }
    let (pw, ph) = geom.phys;
    geom.origin = match pos {
        DockPosition::Bottom => (work.left + ((work.right - work.left) - pw) / 2, work.bottom - ph),
        DockPosition::Left => (work.left, work.top + ((work.bottom - work.top) - ph) / 2),
        DockPosition::Right => (work.right - pw, work.top + ((work.bottom - work.top) - ph) / 2),
    };
    geom
}

/// Reserved AppBar strip (physical px) for a locked Dock: margin + body + margin.
pub fn reserve_thickness(body: f32, dpi: u32) -> i32 {
    ((body + 2.0 * MARGIN) * dpi.max(96) as f32 / 96.0).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::state::{Section, Tile};

    const ALL: [DockPosition; 3] = [DockPosition::Bottom, DockPosition::Left, DockPosition::Right];

    fn tiles(pinned: usize, running: usize, utility: usize) -> Vec<Tile> {
        let first = if running > 0 { Section::Running } else { Section::Pinned };
        let mut v = vec![Tile { key: TileKey::Apps, section: first, group: None, pinned: false }];
        for i in 0..running {
            v.push(Tile { key: TileKey::App(500 + i as u64), section: Section::Running, group: Some(pinned + i), pinned: false });
        }
        for i in 0..pinned {
            v.push(Tile { key: TileKey::App(100 + i as u64), section: Section::Pinned, group: Some(i), pinned: true });
        }
        for k in [TileKey::Folder(1), TileKey::Trash].into_iter().take(utility) {
            v.push(Tile { key: k, section: Section::Utility, group: None, pinned: false });
        }
        v
    }

    fn screen(dpi: u32) -> Screen {
        Screen { work: RECT { left: 0, top: 32, right: 1920, bottom: 1040 }, dpi, seam: false }
    }

    fn inside(r: Rect, (w, h): (f32, f32)) -> bool {
        r.x >= -0.01 && r.y >= -0.01 && r.right() <= w + 0.01 && r.bottom() <= h + 0.01
    }

    #[test]
    fn grid_numbers_at_48() {
        assert_eq!(thickness(48.0), 64.0);
        assert_eq!([20.0, 32.0, 48.0, 60.0].map(slot_pad), [10.0, 10.0, 10.0, 12.0]);
        assert_eq!(capacity(5, 0), 8);
        assert_eq!(capacity(9, 0), 12);
        assert_eq!(capacity(5, 12), 12, "never shrinks");
        assert_eq!(reserve_thickness(thickness(48.0), 96), 72);
        assert_eq!(reserve_thickness(thickness(20.0), 96), 44);
        assert_eq!(reserve_thickness(thickness(48.0), 192), 144);
    }

    #[test]
    fn every_icon_size_from_20_to_60_is_honoured_and_whole_pixel() {
        let t = tiles(3, 1, 2);
        for pos in ALL {
            let mut last = 0.0;
            for size in 20..=60 {
                let g = compute(&t, screen(96), pos, size as f32, 0);
                assert_eq!(g.icon, size as f32, "{pos:?}");
                assert!(g.hidden.is_empty());
                let len = if is_vertical(pos) { g.body.h } else { g.body.w };
                assert!(len > last && g.thick == g.icon + 16.0, "{pos:?} {size}");
                last = len;
                for (_, m) in &g.tiles {
                    let i = g.icon_rect(*m, 0.0);
                    assert_eq!((i.x.fract(), i.y.fract()), (0.0, 0.0), "{pos:?} {size}: sharp icon");
                }
            }
        }
        for (asked, got) in [(1.0, 20.0), (37.5, 37.5), (90.0, 60.0), (f32::NAN, 48.0)] {
            assert_eq!(compute(&t, screen(96), DockPosition::Bottom, asked, 0).icon, got);
        }
        // Crowded: larger icons shrink, a small choice is never enlarged.
        let small = Screen { work: RECT { left: 0, top: 0, right: 1280, bottom: 720 }, dpi: 96, seam: false };
        assert_eq!(compute(&tiles(20, 40, 2), small, DockPosition::Bottom, 24.0, 0).icon, 24.0);
        let g = compute(&tiles(18, 4, 2), small, DockPosition::Bottom, 59.0, 0);
        assert!(g.icon >= CROWD_ICON && g.icon < 59.0 && g.icon % CROWD_STEP == 0.0, "{}", g.icon);
    }

    #[test]
    fn all_edges_are_bounded_overlap_free_and_labelled_inside() {
        for pos in ALL {
            for dpi in [96, 144, 192] {
                for (p, r, u) in [(0, 0, 0), (4, 0, 2), (0, 3, 1), (5, 6, 2)] {
                    let t = tiles(p, r, u);
                    let g = compute(&t, screen(dpi), pos, 48.0, 0);
                    let s = screen(dpi);
                    assert!(g.origin.0 >= s.work.left && g.origin.0 + g.phys.0 <= s.work.right, "{pos:?}");
                    assert!(g.origin.1 >= s.work.top && g.origin.1 + g.phys.1 <= s.work.bottom, "{pos:?}");
                    // Overflowing apps move into the More tile (tall high-DPI side Docks).
                    assert_eq!(g.tiles.iter().filter(|(t, _)| t.key != TileKey::More).count() + g.hidden.len(), t.len(), "{pos:?} {dpi}");
                    assert!(inside(g.body, g.canvas), "{pos:?} body");
                    assert_eq!(if is_vertical(pos) { g.body.w } else { g.body.h }, thickness(g.icon));
                    assert!(g.icon == 48.0 || !g.hidden.is_empty() || p + r > 8, "{pos:?} {dpi}: shrinks only when crowded");
                    for (i, (_, m)) in g.tiles.iter().enumerate() {
                        let slot = g.slot_rect(*m);
                        let icon = g.icon_rect(*m, LIFT);
                        assert!(inside(slot, (g.body.right(), g.body.bottom())) && slot.x >= g.body.x - 0.01 && slot.y >= g.body.y - 0.01);
                        assert!(icon.x >= g.body.x && icon.y >= g.body.y && icon.right() <= g.body.right() && icon.bottom() <= g.body.bottom(), "{pos:?} lifted icon stays in the body");
                        for (_, m2) in &g.tiles[i + 1..] {
                            assert!(slot.intersect(&g.slot_rect(*m2)).filter(|o| o.w > 0.01 && o.h > 0.01).is_none(), "{pos:?} overlap");
                        }
                        // The label sits on the inner side, outside the body, inside the canvas.
                        let lab = g.label_rect(m + g.slot() * 0.5, 180.0);
                        assert!(inside(lab, g.canvas), "{pos:?} {dpi} label in canvas");
                        assert!(lab.intersect(&g.body).filter(|o| o.w > 0.01 && o.h > 0.01).is_none(), "{pos:?} label off the body");
                        match pos {
                            DockPosition::Bottom => assert!(lab.bottom() <= g.body.y - LABEL_GAP + 0.01),
                            DockPosition::Left => assert!(lab.x >= g.body.right() + LABEL_GAP - 0.01),
                            DockPosition::Right => assert!(lab.right() <= g.body.x - LABEL_GAP + 0.01),
                        }
                        assert!(LABEL_R <= 0.4 * lab.w.min(lab.h));
                    }
                    let seps = usize::from(p > 0 && r > 0) + usize::from(u > 0);
                    if g.hidden.is_empty() {
                        assert_eq!(g.seps.len(), seps, "{pos:?} {p}/{r}/{u}");
                    }
                    for s in &g.seps {
                        assert!(g.body.contains((g.separator_rect(*s).x, g.separator_rect(*s).y)));
                    }
                }
            }
        }
    }

    #[test]
    fn flush_side_fills_the_edge_and_reserves_only_the_body() {
        let t = tiles(4, 2, 2);
        for pos in [DockPosition::Left, DockPosition::Right] {
            for dpi in [96, 120, 144, 168, 192] {
                for work in [RECT { left: 0, top: 32, right: 1920, bottom: 1080 }, RECT { left: -2560, top: 41, right: 0, bottom: 1440 }] {
                    for size in [20.0, 37.0, 48.0, 60.0] {
                        let g = compute_with_labels(&t, Screen { work, dpi, seam: false }, pos, size, 0, LABEL_STRIP_H, true);
                        let at = format!("{pos:?} {dpi} {size}");
                        let b = g.to_screen(g.origin, g.body);
                        assert_eq!((b.top, b.bottom), (work.top, work.bottom), "{at}: under the bar to the bottom");
                        assert_eq!(b.right - b.left, g.reserve_px(), "{at}: reserves exactly the strip");
                        match pos {
                            DockPosition::Left => assert_eq!(b.left, work.left, "{at}"),
                            _ => assert_eq!(b.right, work.right, "{at}"),
                        }
                        assert!(g.reserve_px() < reserve_thickness(thickness(g.icon), dpi), "{at}: slimmer than the floating Dock");
                        // Apps from the top, folders and Trash from the bottom: one more pin moves
                        // nothing.
                        assert!(g.anchored || g.icon < size || dpi > 120, "{at}: anchored unless crowded");
                        let first = g.icon_rect(g.tiles[0].1, 0.0);
                        assert!((first.y - END_PAD - slot_pad(g.icon) * 0.5).abs() <= 1.0, "{at}: half a gap from the top");
                        let last = g.icon_rect(g.tiles.last().unwrap().1, 0.0);
                        assert!(!g.anchored || (g.canvas.1 - last.bottom() - first.y).abs() <= 2.0 / g.scale(), "{at}: same at the bottom");
                        let more = compute_with_labels(&tiles(5, 2, 2), Screen { work, dpi, seam: false }, pos, size, 0, LABEL_STRIP_H, true);
                        for (t, m) in g.tiles.iter().filter(|_| more.anchored && more.icon == g.icon && more.hidden.is_empty()) {
                            assert_eq!(more.tile(t.key).map(|(_, m)| m), Some(*m), "{at}: {:?} stays", t.key);
                        }
                        for (_, m) in &g.tiles {
                            let (i, s) = (g.icon_rect(*m, 0.0), g.slot_rect(*m));
                            assert!((i.x + i.w * 0.5 - g.body.x - g.body.w * 0.5).abs() <= 0.5, "{at}: centred icon");
                            assert!(s.x == g.body.x && (s.w - g.body.w).abs() < 0.01, "{at}: the slot reaches the screen edge");
                            assert!((g.cross_of((i.x + i.w * 0.5, i.y)) - (MARGIN + g.pad + g.icon * 0.5)).abs() < 0.01, "{at}: drag rest");
                            // The ring keeps clear of both sides, also under the pointer.
                            let ring = (g.icon + 2.0 * RING) * g.zoom_max();
                            assert!(g.zoom_max() > 1.0 && ring <= g.body.w + 0.51, "{at}: ring {ring}");
                            let lab = g.label_rect(m + g.slot() * 0.5, LABEL_MAX_W);
                            assert!(inside(lab, g.canvas) && lab.intersect(&g.body).is_none_or(|o| o.w <= 0.01), "{at}: label beside the strip");
                        }
                    }
                }
            }
        }
        // The bottom Dock ignores it.
        let flat = compute_with_labels(&t, screen(96), DockPosition::Bottom, 48.0, 0, 0.0, true);
        assert_eq!(flat, compute(&t, screen(96), DockPosition::Bottom, 48.0, 0));
        assert_eq!(flat.reserve_px(), 72);
        // The strip is the icon, its ring and 1 DIP to spare on each side.
        let thin = compute_with_labels(&t, screen(96), DockPosition::Left, 32.0, 0, 0.0, true);
        assert_eq!((thin.thick, thin.reserve_px(), thin.slot()), (38.0, 38, 42.0));
    }

    #[test]
    fn side_icons_lie_on_whole_pixels_at_every_scaling() {
        let t = tiles(3, 2, 2);
        for (dpi, wide) in [(96, 38), (120, 48), (144, 56), (168, 66), (192, 76)] {
            for icon in [32.0, 40.0, 48.0] {
                for pos in [DockPosition::Left, DockPosition::Right] {
                    let g = compute_with_labels(&t, screen(dpi), pos, icon, 0, 0.0, true);
                    assert!(icon > 32.0 || g.reserve_px() == wide, "{dpi} dpi: {} px wide", g.reserve_px());
                    for (_, m) in &g.tiles {
                        let r = g.icon_rect(*m, 0.0);
                        for v in [r.x, r.y, r.w, r.h].map(|v| v * g.scale()) {
                            assert!((v - v.round()).abs() < 0.02, "{dpi} dpi, {icon}, {pos:?}: {r:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn left_right_bottom_axes() {
        let t = tiles(2, 1, 2);
        let b = compute(&t, screen(96), DockPosition::Bottom, 48.0, 0);
        let l = compute(&t, screen(96), DockPosition::Left, 48.0, 0);
        let r = compute(&t, screen(96), DockPosition::Right, 48.0, 0);
        // Bottom runs along x, sides along y.
        assert!(b.canvas.0 > b.canvas.1 && l.canvas.1 > l.canvas.0 && r.canvas.1 > r.canvas.0);
        assert_eq!(b.origin.1 + b.phys.1, 1040, "bottom canvas touches the work-area bottom");
        assert_eq!(l.origin.0, 0, "left canvas touches the left edge");
        assert_eq!(r.origin.0 + r.phys.0, 1920);
        // Body sits MARGIN from the screen edge on every edge.
        assert_eq!(b.canvas.1 - b.body.bottom(), MARGIN);
        assert_eq!(l.body.x, MARGIN);
        assert_eq!(r.canvas.0 - r.body.right(), MARGIN);
        // Lift moves inwards.
        assert_eq!(b.inward(4.0), (0.0, -4.0));
        assert_eq!(l.inward(4.0), (4.0, 0.0));
        assert_eq!(r.inward(4.0), (-4.0, 0.0));
        let m = l.tiles[1].1;
        assert_eq!(l.icon_rect(m, LIFT).x, l.icon_rect(m, 0.0).x + LIFT);
        assert_eq!(r.icon_rect(m, LIFT).x, r.icon_rect(m, 0.0).x - LIFT);
        // Main / cross mapping round-trips.
        let c = r.icon_rect(m, 0.0);
        assert!((r.cross_of((c.right(), c.y)) - (MARGIN + PAD)).abs() < 0.01);
        assert_eq!(r.main_of((1.0, 2.0)), 2.0);
        assert_eq!(b.main_of((1.0, 2.0)), 1.0);
        // Reveal slides towards the screen edge.
        assert_eq!(b.reveal_origin(10.0).1, b.origin.1 + 10);
        assert_eq!(l.reveal_origin(10.0).0, l.origin.0 - 10);
        assert_eq!(r.reveal_origin(10.0).0, r.origin.0 + 10);
        // Full-thickness travel on an outer edge, a short one on a seam.
        assert_eq!(l.travel, l.canvas.0);
        let seam = compute(&t, Screen { seam: true, ..screen(96) }, DockPosition::Left, 48.0, 0);
        assert!(seam.travel <= BAKED_MARGIN_DIP);
    }

    #[test]
    fn canvas_capacity_is_fixed_and_grows_in_steps() {
        for pos in ALL {
            let a = compute(&tiles(2, 1, 2), screen(96), pos, 48.0, 0);
            let b = compute(&tiles(3, 1, 2), screen(96), pos, 48.0, a.cap);
            assert_eq!(a.canvas, b.canvas, "{pos:?}: a new tile inside capacity never resizes the window");
            assert_eq!(a.cap, 8);
            let c = compute(&tiles(8, 2, 2), screen(96), pos, 48.0, b.cap);
            assert_eq!(c.cap, 16);
            let d = compute(&tiles(1, 0, 2), screen(96), pos, 48.0, c.cap);
            assert_eq!(d.cap, 16, "{pos:?}: never shrinks while visible");
            // The one-slot overhang holds the end tiles' lift and label.
            let (first, last) = (d.tiles[0].1, d.tiles.last().unwrap().1);
            let main_len = if is_vertical(pos) { d.canvas.1 } else { d.canvas.0 };
            assert!(first >= d.slot() && last + 2.0 * d.slot() <= main_len + 0.01);
        }
    }

    #[test]
    fn overflow_shrinks_to_40_then_adds_more() {
        let small = Screen { work: RECT { left: 0, top: 0, right: 1280, bottom: 720 }, dpi: 96, seam: false };
        for pos in ALL {
            let g = compute(&tiles(20, 40, 2), small, pos, 56.0, 0);
            assert_eq!(g.icon, 40.0);
            assert!(g.tiles.iter().any(|(t, _)| t.key == TileKey::More));
            assert!(!g.hidden.is_empty());
            let shown_apps = g.tiles.iter().filter(|(t, _)| t.key.is_app()).count();
            assert_eq!(shown_apps + g.hidden.len(), 60);
            assert!(g.hidden.contains(&0), "inactive pinned shortcuts overflow before running apps");
            let extent = if is_vertical(pos) { 720.0 } else { 1280.0 };
            assert!(if is_vertical(pos) { g.body.h } else { g.body.w } <= extent - 2.0 * MARGIN);
            assert!(g.phys.0 <= 1280 && g.phys.1 <= 720);
            // Utility tiles always stay.
            assert_eq!(g.tiles.last().unwrap().0.key, TileKey::Trash);
        }
    }

    #[test]
    fn a_dragged_app_stays_in_its_group_and_keeps_the_other_pins_in_order() {
        // Pins 0..5; 1 and 3 are open, and so is one app that is not pinned.
        let open = |i: usize, pinned| Tile { key: TileKey::App(i as u64), section: Section::Running, group: Some(i), pinned };
        let closed = |i: usize| Tile { key: TileKey::App(i as u64), section: Section::Pinned, group: Some(i), pinned: true };
        let apps = Tile { key: TileKey::Apps, section: Section::Running, group: None, pinned: false };
        let all = [apps, open(1, true), open(3, true), open(5, false), closed(0), closed(2), closed(4)];
        for pos in ALL {
            let g = compute(&all, screen(96), pos, 48.0, 0);
            let mid = |i: u64| g.tile(TileKey::App(i)).unwrap().1 + g.slot() * 0.5;
            let at = |key: u64, m: f32| g.insertion(TileKey::App(key), m).map(|i| (i.section, i.at, i.pin));
            // Every tile dropped where it was changes nothing.
            for i in 0..5 {
                assert_eq!(at(i, mid(i)).map(|x| x.2), Some(i as usize), "{pos:?}: pin {i} in place");
            }
            assert_eq!(at(5, mid(5)), None, "{pos:?}: an open app is not pinned by accident");
            // Open pins swap places; the closed ones between them stay.
            assert_eq!(at(3, mid(1) - 4.0), Some((Section::Running, 0, 1)));
            assert_eq!(at(1, mid(3) + 4.0), Some((Section::Running, 1, 3)));
            assert_eq!(at(1, mid(2)), None, "{pos:?}: an open pin has no place among the closed ones");
            // Closed pins move among themselves.
            assert_eq!(at(4, mid(0) - 4.0), Some((Section::Pinned, 0, 0)));
            assert_eq!(at(0, mid(4) + 4.0), Some((Section::Pinned, 2, 4)));
            assert_eq!(at(0, mid(1)), None);
            // An open app dropped among them is kept there.
            assert_eq!(at(5, mid(2) - 4.0), Some((Section::Pinned, 1, 2)));
            assert_eq!(at(5, mid(4) + 4.0), Some((Section::Pinned, 3, 5)));
            // Without a pinned group the place behind the open apps starts one.
            let g = compute(&all[..4], screen(96), pos, 48.0, 0);
            let end = g.tiles.last().unwrap().1 + g.slot();
            assert_eq!(g.insertion(TileKey::App(5), end + 10.0), Some(Insertion { section: Section::Pinned, at: 0, pin: usize::MAX }));
        }
        assert_eq!(insert_index(5.0, &[]), 0);
        assert!(!beyond_unpin(36.0, 48.0));
        assert!(beyond_unpin(36.5, 48.0));
    }
}
