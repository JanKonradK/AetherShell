//! Pure Dock geometry for every edge and DPI on a 4-point grid.
//!
//! Cross axis: `c` runs from the canvas edge that touches the screen edge (`0`) inwards. The body
//! (the visible surface) starts [`MARGIN`] from that edge and is [`thickness`] thick; past it the
//! canvas keeps inner headroom for the 4 DIP lift, bounces and the gliding label pill.
//!
//! Main axis: the ULW canvas has a fixed capacity (grown in [`CAP_STEP`]-slot steps, never shrunk
//! while visible) plus a one-slot overhang at each end, so tiles appearing / leaving and the
//! label pill never resize the layered window. The body is centred in it.

use aether_types::DockPosition;
use aether_ui::scene::Rect;
use aether_ui::shadow::BAKED_MARGIN_DIP;
use windows::Win32::Foundation::RECT;

use super::state::{Section, Tile, TileKey};

/// Configurable icon edges (DIP); other values snap to the nearest (ties go up).
pub const ICON_SIZES: [f32; 3] = [40.0, 48.0, 56.0];
pub const DEFAULT_ICON: f32 = 48.0;
/// Slot = icon + 8 along the main axis.
pub const SLOT_PAD: f32 = 8.0;
/// Body padding at both main-axis ends.
pub const END_PAD: f32 = 8.0;
/// Body padding between the screen-edge side and the icon (holds the running indicator).
pub const OUTER_PAD: f32 = 12.0;
/// Body padding between the icon and the inner side.
pub const INNER_PAD: f32 = 8.0;
/// Gap between the work-area edge and the body.
pub const MARGIN: f32 = 8.0;
/// Main-axis zone of a section separator (the line is 1 device px, centred).
pub const SEP_ZONE: f32 = 12.0;
/// Inner headroom of a bottom Dock: lift, bounce and the label pill.
pub const HEADROOM: f32 = 44.0;
/// Hover / keyboard lift towards the inner side.
pub const LIFT: f32 = 4.0;
/// Label pill.
pub const LABEL_H: f32 = 28.0;
pub const LABEL_R: f32 = 8.0;
pub const LABEL_GAP: f32 = 8.0;
pub const LABEL_PAD_X: f32 = 12.0;
pub const LABEL_MAX_W: f32 = 240.0;
/// Running indicator: 3 DIP bar, 4 DIP from the body's screen-edge side.
pub const IND_H: f32 = 3.0;
pub const IND_R: f32 = 1.2;
pub const IND_OFF: f32 = 4.0;
pub const IND_INACTIVE: f32 = 8.0;
pub const IND_ACTIVE: f32 = 16.0;
/// Capacity grows in steps of this many slots.
pub const CAP_STEP: usize = 4;
/// Pulling a pinned tile this far inwards (× icon) removes it on release.
pub const UNPIN_PULL: f32 = 0.75;
/// Extra cross-axis height for optional inline app labels (`dock.show_labels && !pure_macos`).
pub const LABEL_STRIP_H: f32 = 14.0;
/// Extra main-axis width per slot when inline app labels are shown on a horizontal Dock.
pub const LABEL_SLOT_EXTRA: f32 = 18.0;
/// Gap drop zones reach this far into the neighbouring tiles (DIP).
pub const GAP_REACH: f32 = 10.0;

pub fn snap_icon(size: f32) -> f32 {
    if !size.is_finite() {
        return DEFAULT_ICON;
    }
    let mut best = DEFAULT_ICON;
    let mut dist = f32::MAX;
    for s in ICON_SIZES {
        let d = (s - size).abs();
        if d <= dist {
            best = s;
            dist = d;
        }
    }
    best
}

/// Body thickness: 68 DIP at a 48 DIP icon (82 DIP when inline labels are shown).
pub fn thickness_with_labels(icon: f32, show_labels: bool) -> f32 {
    OUTER_PAD + icon + INNER_PAD + if show_labels { LABEL_STRIP_H } else { 0.0 }
}

/// Body thickness: 68 DIP at a 48 DIP icon.
#[cfg(test)]
pub fn thickness(icon: f32) -> f32 {
    thickness_with_labels(icon, false)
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
    pub thick: f32,
    /// Inline app labels enabled on this horizontal Dock.
    pub show_labels: bool,
    /// Extra main-axis slot padding when `show_labels` is on.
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
    /// Cross travel (DIP) of the reveal slide: the full canvas on an outer edge, a short slide
    /// when another monitor continues past that edge.
    pub travel: f32,
}

impl DockGeom {
    pub fn scale(&self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }

    pub fn slot(&self) -> f32 {
        self.icon + SLOT_PAD + self.slot_extra
    }

    /// Rect at cross offset `c` (from the screen-edge side) and main offset `m`.
    pub fn place(&self, c: f32, m: f32, len_c: f32, len_m: f32) -> Rect {
        let (w, h) = self.canvas;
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

    /// Icon rect at main start `m`, lifted `lift` DIP inwards.
    pub fn icon_rect(&self, m: f32, lift: f32) -> Rect {
        let label_off = if self.show_labels { LABEL_STRIP_H } else { 0.0 };
        let main_off = (self.slot() - self.icon) * 0.5;
        self.place(MARGIN + OUTER_PAD + label_off + lift, m + main_off, self.icon, self.icon)
    }

    /// Compact inline label strip under the icon (above the running indicator) when `show_labels` is on.
    pub fn inline_label_rect(&self, m: f32) -> Rect {
        self.place(MARGIN + OUTER_PAD - 2.0, m + 2.0, LABEL_STRIP_H, (self.slot() - 4.0).max(8.0))
    }

    /// Running indicator centred on main `center`, `w` long.
    pub fn indicator_rect(&self, center: f32, w: f32) -> Rect {
        self.place(MARGIN + IND_OFF, center - w * 0.5, IND_H, w)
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
        self.place(MARGIN + OUTER_PAD + (self.icon - len) * 0.5, m - px * 0.5, len, px)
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
        match self.pos {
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

    /// Pinned insertion index for a dragged tile whose centre is at main `m` (the dragged tile
    /// itself is skipped). Index 0 = right after the Apps tile.
    pub fn insert_index(&self, m: f32, dragged: TileKey) -> usize {
        let centers: Vec<f32> = self
            .tiles
            .iter()
            .filter(|(t, _)| t.section == Section::Pinned && t.key.is_app() && t.key != dragged)
            .map(|(_, s)| s + self.slot() * 0.5)
            .collect();
        insert_index(m, &centers)
    }

    /// Main-axis span `(start, end)` that accepts pinned insertions: from the Apps tile to one
    /// slot past the last pinned tile.
    pub fn pinned_span(&self) -> (f32, f32) {
        let mut start = self.body.x;
        let mut end = start;
        let first = self.tiles.first().map(|(_, m)| *m);
        for (t, m) in &self.tiles {
            if t.section == Section::Pinned {
                end = m + self.slot();
            }
        }
        if let Some(f) = first {
            start = f;
        }
        (start, end + self.slot() * 0.5)
    }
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

/// Lays out `tiles` (in order) on `screen`. Shrinks icons down to 40 DIP, then overflows inactive
/// pinned apps before running apps into a More tile placed after the running section.
#[cfg(test)]
pub fn compute(tiles: &[Tile], screen: Screen, pos: DockPosition, icon_size: f32, prev_cap: usize) -> DockGeom {
    compute_with_labels(tiles, screen, pos, icon_size, prev_cap, false)
}

/// Like [`compute`], with optional compact inline labels beneath horizontal Bottom Dock icons.
pub fn compute_with_labels(
    tiles: &[Tile],
    screen: Screen,
    pos: DockPosition,
    icon_size: f32,
    prev_cap: usize,
    show_labels: bool,
) -> DockGeom {
    let scale = screen.dpi.max(96) as f32 / 96.0;
    let work = screen.work;
    let vertical = is_vertical(pos);
    let inline_labels = show_labels && !vertical;
    let slot_extra = if inline_labels { LABEL_SLOT_EXTRA } else { 0.0 };
    let extent_px = if vertical { work.bottom - work.top } else { work.right - work.left };
    let extent = (extent_px as f32 / scale).max(200.0);
    let max_body = extent - 2.0 * MARGIN;

    let mut icon = snap_icon(icon_size);
    let fits = |icon: f32, t: &[Tile]| body_len_with_slot(icon + SLOT_PAD + slot_extra, t.len(), separator_count(t)) <= max_body;
    while !fits(icon, tiles) && icon > ICON_SIZES[0] {
        icon = ICON_SIZES.iter().rev().copied().find(|s| *s < icon).unwrap_or(ICON_SIZES[0]);
    }
    let mut shown: Vec<Tile> = tiles.to_vec();
    let mut hidden: Vec<usize> = Vec::new();
    if !fits(icon, &shown) {
        let more = Tile { key: TileKey::More, section: Section::Running, group: None, running: false };
        loop {
            // Keep open/running apps visible longer: evict inactive pinned shortcuts first, then
            // oldest/trailing unpinned running apps, then any remaining app tile.
            let victim = shown
                .iter()
                .rposition(|t| t.section == Section::Pinned && t.key.is_app() && !t.running)
                .or_else(|| shown.iter().rposition(|t| t.section == Section::Running && t.key.is_app()))
                .or_else(|| shown.iter().rposition(|t| t.key.is_app()));
            let Some(i) = victim else { break };
            if let Some(g) = shown[i].group {
                hidden.insert(0, g);
            }
            shown.remove(i);
            let mut with_more = shown.clone();
            let at = with_more.iter().rposition(|t| t.section != Section::Utility).map_or(0, |i| i + 1);
            with_more.insert(at, more);
            if fits(icon, &with_more) {
                shown = with_more;
                break;
            }
        }
        if !shown.iter().any(|t| t.key == TileKey::More) && !hidden.is_empty() {
            let at = shown.iter().rposition(|t| t.section != Section::Utility).map_or(0, |i| i + 1);
            shown.insert(at, more);
        }
        hidden.sort_unstable();
    }

    let thick = thickness_with_labels(icon, inline_labels);
    let slot = icon + SLOT_PAD + slot_extra;
    let seps_n = separator_count(&shown);
    let cap = capacity(shown.len(), prev_cap);
    let cap_len = body_len_with_slot(slot, cap, 2) + 2.0 * slot;
    let main_len = cap_len.min(extent);
    let cross_len = MARGIN + thick + headroom(pos);
    let canvas = if vertical { (cross_len, main_len) } else { (main_len, cross_len) };
    let blen = body_len_with_slot(slot, shown.len(), seps_n);
    let body_m = ((main_len - blen) * 0.5).max(0.0);

    let mut geom = DockGeom {
        pos,
        dpi: screen.dpi.max(96),
        icon,
        thick,
        show_labels: inline_labels,
        slot_extra,
        canvas,
        phys: ((canvas.0 * scale).round().max(1.0) as i32, (canvas.1 * scale).round().max(1.0) as i32),
        origin: (0, 0),
        body: Rect::new(0.0, 0.0, 0.0, 0.0),
        tiles: Vec::with_capacity(shown.len()),
        seps: Vec::new(),
        hidden,
        cap,
        travel: if screen.seam { BAKED_MARGIN_DIP } else { cross_len },
    };
    geom.body = geom.place(MARGIN, body_m, thick, blen);
    let mut m = body_m + END_PAD;
    for (i, t) in shown.iter().enumerate() {
        if i > 0 && shown[i - 1].section != t.section {
            geom.seps.push(m + SEP_ZONE * 0.5);
            m += SEP_ZONE;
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
pub fn reserve_thickness_with_labels(icon: f32, dpi: u32, show_labels: bool) -> i32 {
    ((thickness_with_labels(snap_icon(icon), show_labels) + 2.0 * MARGIN) * dpi.max(96) as f32 / 96.0).round() as i32
}

/// Reserved AppBar strip (physical px) for a locked Dock: margin + body + margin.
#[cfg(test)]
pub fn reserve_thickness(icon: f32, dpi: u32) -> i32 {
    reserve_thickness_with_labels(icon, dpi, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::state::{Section, Tile};

    const ALL: [DockPosition; 3] = [DockPosition::Bottom, DockPosition::Left, DockPosition::Right];

    fn tiles(pinned: usize, running: usize, utility: usize) -> Vec<Tile> {
        let mut v = vec![Tile { key: TileKey::Apps, section: Section::Pinned, group: None, running: false }];
        for i in 0..pinned {
            v.push(Tile { key: TileKey::App(100 + i as u64), section: Section::Pinned, group: Some(i), running: false });
        }
        for i in 0..running {
            v.push(Tile { key: TileKey::App(500 + i as u64), section: Section::Running, group: Some(pinned + i), running: true });
        }
        for k in [TileKey::Stack(crate::dock::state::StackKind::Downloads), TileKey::Trash].into_iter().take(utility) {
            v.push(Tile { key: k, section: Section::Utility, group: None, running: false });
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
        assert_eq!(snap_icon(44.0), 48.0, "legacy 44 default snaps to 48");
        assert_eq!(snap_icon(36.0), 40.0);
        assert_eq!(snap_icon(60.0), 56.0);
        assert_eq!(snap_icon(f32::NAN), 48.0);
        assert_eq!(thickness(48.0), 68.0);
        assert_eq!(capacity(5, 0), 8);
        assert_eq!(capacity(9, 0), 12);
        assert_eq!(capacity(5, 12), 12, "never shrinks");
        assert_eq!(reserve_thickness(48.0, 96), 84);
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
                        // The indicator sits on the screen-edge side, inside the body.
                        let ind = g.indicator_rect(m + g.slot() * 0.5, IND_ACTIVE);
                        assert!(inside(ind, g.canvas) && g.body.contains((ind.x + ind.w * 0.5, ind.y + ind.h * 0.5)));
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
                    let seps = usize::from(p + 1 > 0 && r > 0) + usize::from(u > 0);
                    assert_eq!(g.seps.len(), seps, "{pos:?} {p}/{r}/{u}");
                    for s in &g.seps {
                        assert!(g.body.contains((g.separator_rect(*s).x, g.separator_rect(*s).y)));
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
        assert!((r.cross_of((c.right(), c.y)) - (MARGIN + OUTER_PAD)).abs() < 0.01);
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
    fn drag_insert_index_and_unpin_threshold() {
        for pos in ALL {
            let g = compute(&tiles(3, 2, 2), screen(96), pos, 48.0, 0);
            let pinned: Vec<f32> = g.tiles[1..4].iter().map(|(_, m)| m + g.slot() * 0.5).collect();
            let dragged = g.tiles[3].0.key;
            assert_eq!(g.insert_index(pinned[0] - 30.0, dragged), 0);
            assert_eq!(g.insert_index(pinned[0] + 1.0, dragged), 1);
            assert_eq!(g.insert_index(pinned[1] + 1.0, dragged), 2);
            assert_eq!(g.insert_index(pinned[2] + 200.0, dragged), 2, "{pos:?}: the dragged tile is skipped");
            let other = g.tiles[5].0.key;
            assert_eq!(g.insert_index(pinned[2] + 1.0, other), 3);
            let (a, b) = g.pinned_span();
            assert!(a <= g.tiles[0].1 && b > pinned[2]);
            assert!(b < g.tiles[5].1 + g.slot(), "{pos:?}: the running section is outside the pinned span");
        }
        assert_eq!(insert_index(5.0, &[]), 0);
        assert!(!beyond_unpin(36.0, 48.0));
        assert!(beyond_unpin(36.5, 48.0));
    }
}
