//! Pointer-capture drag-to-reorder (pure state machine; `input` drives it).
//!
//! A press on an app tile becomes a drag after `SM_CXDRAG`. The dragged tile follows the cursor
//! 1:1 along the main axis, lifted 4 DIP at 0.92 opacity, while its neighbours glide (slot
//! springs) to open a gap at the insertion point. Dropping an unpinned app among the pinned ones
//! keeps it in the Dock at that index; pulling a pinned tile more than `0.75 × icon` inwards fades
//! it to 0.5 with a "Remove" label and removes it on release. Esc, `WM_CAPTURECHANGED` and
//! `WM_CANCELMODE` cancel: everything glides back.

use super::layout::{beyond_unpin, DockGeom, SEP_ZONE};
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
    /// Pinned insertion index while over the pinned span.
    pub insert: Option<usize>,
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
        let (a, b) = g.pinned_span();
        let center = self.main + g.slot() * 0.5;
        self.insert = (!self.removing && self.spec.is_some() && center >= a && center <= b).then(|| g.insert_index(center, self.key));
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
    /// and, over the pinned span, opens a gap at [`Self::insert`].
    pub fn preview(&self, g: &DockGeom) -> Vec<(TileKey, f32)> {
        let slot = g.slot();
        let mut lead: Vec<TileKey> = Vec::new();
        let mut pinned: Vec<Option<TileKey>> = Vec::new();
        let mut rest: Vec<(Section, TileKey)> = Vec::new();
        for (t, _) in &g.tiles {
            if t.key == self.key {
                continue;
            }
            match (t.section, t.key) {
                (Section::Pinned, TileKey::Apps) => lead.push(t.key),
                (Section::Pinned, k) => pinned.push(Some(k)),
                (s, k) => rest.push((s, k)),
            }
        }
        if let Some(i) = self.insert {
            pinned.insert(i.min(pinned.len()), None);
        }
        let mut out = Vec::with_capacity(g.tiles.len());
        let Some(&(_, start)) = g.tiles.first() else { return out };
        let mut m = start;
        for k in lead {
            out.push((k, m));
            m += slot;
        }
        for k in pinned {
            if let Some(k) = k {
                out.push((k, m));
            }
            m += slot;
        }
        let mut prev = Section::Pinned;
        for (s, k) in rest {
            if s != prev {
                m += SEP_ZONE;
                prev = s;
            }
            out.push((k, m));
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
                let next = pins_with(pins, spec, i);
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
        let tiles = vec![
            Tile { key: TileKey::Apps, section: Section::Pinned, group: None, running: false },
            Tile { key: TileKey::App(1), section: Section::Pinned, group: Some(0), running: false },
            Tile { key: TileKey::App(2), section: Section::Pinned, group: Some(1), running: false },
            Tile { key: TileKey::App(3), section: Section::Pinned, group: Some(2), running: false },
            Tile { key: TileKey::App(4), section: Section::Running, group: Some(3), running: true },
            Tile { key: TileKey::Stack(StackKind::Downloads), section: Section::Utility, group: None, running: false },
            Tile { key: TileKey::Trash, section: Section::Utility, group: None, running: false },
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
            assert_eq!(d.insert, Some(0), "{pos:?}");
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
            // A running app dragged into the pinned span is kept in the Dock at that index.
            let mut r = DragState::new(TileKey::App(4), Some(r"C:\x\run.exe".into()), false, start(TileKey::App(4)), start(TileKey::App(4)) + slot * 0.5);
            r.update(&g, point(&g, start(TileKey::App(2)) + slot * 0.5 + 1.0, 0.0), rest_c);
            assert_eq!(r.insert, Some(2));
            assert_eq!(r.outcome(&pins), DragOutcome::Pins(vec!["a.exe".into(), "b.exe".into(), r"C:\x\run.exe".into(), "c.exe".into()]));
            // Running apps are never "removed" by pulling.
            r.update(&g, point(&g, start(TileKey::App(4)) + slot * 0.5, g.icon), rest_c);
            assert!(!r.removing);
            // Dropped back in the running section: nothing changes.
            r.update(&g, point(&g, start(TileKey::Trash), 0.0), rest_c);
            assert_eq!((r.insert, r.outcome(&pins)), (None, DragOutcome::None));
        }
        assert!(!exceeds_drag((0, 0), (4, 4), (4, 4)));
        assert!(exceeds_drag((0, 0), (5, 0), (4, 4)));
        let none = DragState::new(TileKey::App(9), None, false, 0.0, 0.0);
        assert_eq!(none.outcome(&pins), DragOutcome::None);
    }
}
