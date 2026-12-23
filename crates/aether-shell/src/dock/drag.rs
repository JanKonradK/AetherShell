//! Pointer-capture drag-to-reorder (pure state machine; `input` drives it).
//!
//! A press on an app tile becomes a drag after `SM_CXDRAG`. The dragged tile follows the cursor
//! 1:1 along the main axis, lifted 4 DIP at 0.92 opacity, while its neighbours glide (slot
//! springs) to open a gap at the insertion point. Pinned apps move within their own group, open or
//! not. Dropping an open app into the pinned group keeps it in the Dock at that place; pulling a pinned tile more than `0.75 × icon` inwards fades
//! it to 0.5 with a "Remove" label and removes it on release. Esc, `WM_CAPTURECHANGED` and
//! `WM_CANCELMODE` cancel: everything glides back.

use super::layout::{beyond_unpin, DockGeom, Insertion, SEP_ZONE};
use super::state::{pins_with, pins_without, Section, TileKey};

/// A tile being dragged.
#[derive(Debug, Clone, PartialEq)]
pub struct DragState {
    pub key: TileKey,
    /// Spec to write into `dock.pin_apps` (`None`: the app cannot be kept in the Dock).
    pub spec: Option<String>,
    pub was_pinned: bool,
    /// Cursor main offset from the tile's slot start at grab time.
    pub grab: f32,
    /// Current slot start of the dragged tile (follows the cursor 1:1).
    pub main: f32,
    /// Inward pull (DIP) from the resting cross position.
    pub pull: f32,
    /// Place it would take while over its group.
    pub insert: Option<Insertion>,
    pub removing: bool,
}

/// What a finished drag changes.
#[derive(Debug, Clone, PartialEq)]
pub enum DragOutcome {
    None,
    Pins(Vec<String>),
}

/// Whether the pointer moved past the system drag threshold.
pub fn exceeds_drag((x0, y0): (i32, i32), (x1, y1): (i32, i32), drag_px: (i32, i32)) -> bool {
    (x1 - x0).abs() > drag_px.0.max(1) || (y1 - y0).abs() > drag_px.1.max(1)
}

impl DragState {
    pub fn new(key: TileKey, spec: Option<String>, was_pinned: bool, slot_start: f32, cursor_main: f32) -> Self {
        Self { key, spec, was_pinned, grab: cursor_main - slot_start, main: slot_start, pull: 0.0, insert: None, removing: false }
    }

    /// Follows the pointer at canvas point `pt`. `rest_cross` = cross offset of the resting icon
    /// centre from the canvas' screen-edge side.
    pub fn update(&mut self, g: &DockGeom, pt: (f32, f32), rest_cross: f32) {
        let m = g.main_of(pt);
        self.main = m - self.grab;
        self.pull = (g.cross_of(pt) - rest_cross).max(0.0);
        self.removing = self.was_pinned && beyond_unpin(self.pull, g.icon);
        let center = self.main + g.slot() * 0.5;
        self.insert = if self.removing || self.spec.is_none() { None } else { g.insertion(self.key, center) };
    }

    /// Lift (DIP) and opacity of the dragged tile.
    pub fn look(&self) -> (f32, f32) {
        if self.removing {
            (super::layout::LIFT + self.pull.min(24.0), super::render::REMOVE_ALPHA)
        } else {
            (super::layout::LIFT + self.pull.min(24.0), super::render::DRAG_ALPHA)
        }
    }

    /// Target slot starts of every other tile while dragging: the dragged tile leaves its slot
    /// and, over its group, opens a gap at [`Self::insert`].
    pub fn preview(&self, g: &DockGeom) -> Vec<(TileKey, f32)> {
        let slot = g.slot();
        let mut order: Vec<(Section, Option<TileKey>)> = Vec::with_capacity(g.tiles.len() + 1);
        // Where the gap goes when no tile follows it in its group.
        let (mut end, mut open_end) = (None, 0);
        let mut pins = 0;
        let mut gap = self.insert;
        for (t, _) in g.tiles.iter().filter(|(t, _)| t.key != self.key) {
            if let Some(i) = gap.filter(|i| t.section == i.section && t.pinned) {
                if pins == i.at {
                    order.push((i.section, None));
                    gap = None;
                }
                pins += 1;
                end = Some(order.len() + 1);
            }
            order.push((t.section, Some(t.key)));
            if t.section == Section::Running {
                open_end = order.len();
            }
        }
        if let Some(i) = gap {
            let at = end.unwrap_or(if i.section == Section::Running { 1 } else { open_end });
            order.insert(at.min(order.len()), (i.section, None));
        }
        let mut out = Vec::with_capacity(g.tiles.len());
        let Some(&(first, mut m)) = g.tiles.first() else { return out };
        let mut prev = first.section;
        for (section, key) in order {
            if g.anchored && section == Section::Utility {
                out.extend(key.and_then(|k| g.tile(k)).map(|(t, rest)| (t.key, rest)));
                continue;
            }
            if section != prev {
                m += SEP_ZONE;
                prev = section;
            }
            out.extend(key.map(|k| (k, m)));
            m += slot;
        }
        out
    }

    /// Config change on release.
    pub fn outcome(&self, pins: &[String]) -> DragOutcome {
        let Some(spec) = self.spec.as_deref() else { return DragOutcome::None };
        if self.removing {
            return DragOutcome::Pins(pins_without(pins, spec));
        }
        match self.insert {
            Some(i) => {
                let next = pins_with(pins, spec, i.pin);
                if next.iter().map(|p| p.to_ascii_lowercase()).eq(pins.iter().map(|p| p.to_ascii_lowercase())) {
                    DragOutcome::None
                } else {
                    DragOutcome::Pins(next)
                }
            }
            None => DragOutcome::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::layout::{compute, Screen, MARGIN, OUTER_PAD};
    use crate::dock::state::{StackKind, Tile};
    use aether_types::DockPosition;
    use windows::Win32::Foundation::RECT;

    fn geom(pos: DockPosition) -> DockGeom {
        let app = |i: u64, section, pinned| Tile { key: TileKey::App(i), section, group: Some(i as usize - 1), pinned };
        let other = |key, section| Tile { key, section, group: None, pinned: false };
        let tiles = vec![
            other(TileKey::Apps, Section::Running),
            app(4, Section::Running, false),
            app(1, Section::Pinned, true),
            app(2, Section::Pinned, true),
            app(3, Section::Pinned, true),
            other(TileKey::Stack(StackKind::Downloads), Section::Utility),
            other(TileKey::Trash, Section::Utility),
        ];
        compute(&tiles, Screen { work: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, dpi: 96, seam: false }, pos, 48.0, 0)
    }

    /// Canvas point at main `m`, `inward` DIP inside the resting icon centre.
    fn point(g: &DockGeom, m: f32, inward: f32) -> (f32, f32) {
        let c = MARGIN + OUTER_PAD + g.icon * 0.5 + inward;
        let r = g.place(c, m, 0.0, 0.0);
        (r.x, r.y)
    }

    #[test]
    fn reorder_pin_and_unpin_on_every_edge() {
        let pins: Vec<String> = ["a.exe", "b.exe", "c.exe"].map(String::from).to_vec();
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            let g = geom(pos);
            let rest_c = MARGIN + OUTER_PAD + g.icon * 0.5;
            let slot = g.slot();
            let start = |k: TileKey| g.tile(k).unwrap().1;
            // Drag pinned "c" (App 3) before "a" (App 1).
            let mut d = DragState::new(TileKey::App(3), Some("c.exe".into()), true, start(TileKey::App(3)), start(TileKey::App(3)) + slot * 0.5);
            d.update(&g, point(&g, start(TileKey::App(1)) + 4.0, 2.0), rest_c);
            assert_eq!(d.insert.map(|i| i.pin), Some(0), "{pos:?}");
            assert!(!d.removing);
            assert_eq!(d.outcome(&pins), DragOutcome::Pins(["c.exe", "a.exe", "b.exe"].map(String::from).to_vec()));
            let pv = d.preview(&g);
            let at = |k: TileKey| pv.iter().find(|(x, _)| *x == k).unwrap().1;
            assert_eq!(at(TileKey::App(1)), start(TileKey::App(1)) + slot, "{pos:?}: neighbours open a gap");
            assert!(pv.iter().all(|(k, _)| *k != TileKey::App(3)));
            // The dragged tile follows the cursor 1:1.
            assert!((d.main - (start(TileKey::App(1)) + 4.0 - slot * 0.5)).abs() < 0.01);
            // Pull it inwards past 0.75 × icon: removing, faded, unpinned on release.
            d.update(&g, point(&g, start(TileKey::App(3)) + slot * 0.5, g.icon * 0.8), rest_c);
            assert!(d.removing && d.insert.is_none());
            assert_eq!(d.look().1, crate::dock::render::REMOVE_ALPHA);
            assert_eq!(d.outcome(&pins), DragOutcome::Pins(["a.exe", "b.exe"].map(String::from).to_vec()));
            // Back near the Dock: no longer removing.
            d.update(&g, point(&g, start(TileKey::App(3)) + slot * 0.5, 4.0), rest_c);
            assert!(!d.removing);
            assert_eq!(d.look().1, crate::dock::render::DRAG_ALPHA);
            assert_eq!(d.outcome(&pins), DragOutcome::None, "{pos:?}: dropped in place changes nothing");
            // The preview of a tile held over its own slot is the layout itself.
            for (k, m) in d.preview(&g) {
                assert!((m - start(k)).abs() < 0.01, "{pos:?}: {k:?} stays");
            }
            // A running app dragged into the pinned group is kept in the Dock at that index.
            let mut r = DragState::new(TileKey::App(4), Some(r"C:\x\run.exe".into()), false, start(TileKey::App(4)), start(TileKey::App(4)) + slot * 0.5);
            r.update(&g, point(&g, start(TileKey::App(2)) + slot * 0.5 + 1.0, 0.0), rest_c);
            assert_eq!(r.insert.map(|i| i.pin), Some(2));
            assert_eq!(r.outcome(&pins), DragOutcome::Pins(vec!["a.exe".into(), "b.exe".into(), r"C:\x\run.exe".into(), "c.exe".into()]));
            // Running apps are never "removed" by pulling.
            r.update(&g, point(&g, start(TileKey::App(4)) + slot * 0.5, g.icon), rest_c);
            assert!(!r.removing);
            // Dropped back among the open apps: nothing changes.
            r.update(&g, point(&g, start(TileKey::App(4)) + slot * 0.5, 0.0), rest_c);
            assert_eq!((r.insert, r.outcome(&pins)), (None, DragOutcome::None));
        }
        assert!(!exceeds_drag((0, 0), (4, 4), (4, 4)));
        assert!(exceeds_drag((0, 0), (5, 0), (4, 4)));
        let none = DragState::new(TileKey::App(9), None, false, 0.0, 0.0);
        assert_eq!(none.outcome(&pins), DragOutcome::None);
    }
}
