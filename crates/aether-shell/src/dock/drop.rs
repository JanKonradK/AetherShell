//! External OLE drops onto the Dock (`WM_APP_DOCK_DROP`).
//!
//! Zones published to `ole_drop` after every layout: gaps between the pinned apps that are not open
//! (drop an `.exe` / `.lnk` / `.url` there to keep it in the Dock at that place, or a folder to give
//! it a tile of its own), app tiles (files open
//! with that app; hovering a running app for 600 ms brings it forward — "spring-loading"), and
//! Trash (files move to the Recycle Bin on a worker). Gap zones are listed first, so their edges
//! win over the tiles they overlap.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LPARAM;

use super::layout::{DockGeom, GAP_REACH, MARGIN};
use super::state::{is_pinnable_path, Section, TileKey};
use crate::ole_drop::{DropPayload, DropZone};

/// Hovering a running app this long during a file drag brings its window forward.
pub const SPRING_LOAD: Duration = Duration::from_millis(600);

/// What a published zone stands for (`DropZone::slot` indexes the target list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneTarget {
    /// Index in `dock.pin_apps` (`usize::MAX` = last).
    Gap(usize),
    Tile(TileKey),
}

/// What a drop does.
#[derive(Debug, Clone, PartialEq)]
pub enum DropAction {
    None,
    Pin { paths: Vec<String>, index: usize },
    /// Folders that get a tile.
    AddFolders(Vec<PathBuf>),
    OpenWith { exe: String, paths: Vec<String> },
    Recycle(Vec<PathBuf>),
}

/// Takes ownership of a `WM_APP_DOCK_DROP` payload so it is always freed exactly once.
pub(super) fn take_payload(lp: LPARAM) -> Option<DropPayload> {
    crate::ole_drop::take_payload(lp)
}

/// Drop zones (screen px) for the Dock canvas at `origin`. `takes_files(key)`: the app tile can
/// open files or be spring-loaded.
pub fn zones(g: &DockGeom, origin: (i32, i32), takes_files: impl Fn(TileKey) -> bool) -> (Vec<DropZone>, Vec<ZoneTarget>) {
    let mut zones = Vec::new();
    let mut targets = Vec::new();
    let slot = g.slot();
    let mut bounds: Vec<(usize, f32)> =
        g.tiles.iter().filter(|(t, _)| t.section == Section::Pinned && t.key.is_app()).filter_map(|(t, m)| Some((t.group?, *m))).collect();
    // Behind the last pin, or behind the open apps while there is none.
    let end = bounds.last().map(|(i, m)| (i + 1, m + slot));
    let open = g.tiles.iter().rfind(|(t, _)| t.section != Section::Utility).map(|(_, m)| (usize::MAX, m + slot));
    bounds.extend(end.or(open));
    for (i, b) in bounds {
        let reach = GAP_REACH.min(slot * 0.2);
        let r = g.place(MARGIN, b - reach, g.thick, 2.0 * reach);
        push(&mut zones, &mut targets, g, origin, r, ZoneTarget::Gap(i), false);
    }
    for (t, m) in &g.tiles {
        match t.key {
            TileKey::Trash => push(&mut zones, &mut targets, g, origin, g.slot_rect(*m), ZoneTarget::Tile(t.key), true),
            k @ TileKey::App(_) if takes_files(k) => {
                push(&mut zones, &mut targets, g, origin, g.icon_rect(*m, 0.0), ZoneTarget::Tile(k), false);
            }
            _ => {}
        }
    }
    (zones, targets)
}

fn push(zones: &mut Vec<DropZone>, targets: &mut Vec<ZoneTarget>, g: &DockGeom, origin: (i32, i32), r: aether_ui::scene::Rect, t: ZoneTarget, prefers_move: bool) {
    let rc = g.to_screen(origin, r);
    zones.push(DropZone { left: rc.left, top: rc.top, right: rc.right, bottom: rc.bottom, slot: targets.len(), prefers_move });
    targets.push(t);
}

/// Decides a drop on `target`; `open_with` = the app tile's exe, if it takes files.
pub fn decide(paths: &[PathBuf], target: Option<ZoneTarget>, open_with: Option<String>) -> DropAction {
    let strs: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    match target {
        Some(ZoneTarget::Gap(index)) => {
            let pins: Vec<String> = strs.into_iter().filter(|p| is_pinnable_path(p)).collect();
            let folders: Vec<PathBuf> = paths.iter().filter(|p| p.is_dir()).cloned().collect();
            if pins.is_empty() && !folders.is_empty() {
                DropAction::AddFolders(folders)
            } else if pins.is_empty() {
                DropAction::None
            } else {
                DropAction::Pin { paths: pins, index }
            }
        }
        Some(ZoneTarget::Tile(TileKey::Trash)) if !paths.is_empty() => DropAction::Recycle(paths.to_vec()),
        Some(ZoneTarget::Tile(TileKey::App(_))) => match open_with {
            Some(exe) if !strs.is_empty() => DropAction::OpenWith { exe, paths: strs },
            _ => DropAction::None,
        },
        _ => DropAction::None,
    }
}

/// Command-line arguments for an open-with launch: every path quoted.
pub fn quoted_args(paths: &[String]) -> String {
    paths.iter().map(|p| format!("\"{}\"", p.trim_matches('"'))).collect::<Vec<_>>().join(" ")
}

/// Spring-load hover tracking during a file drag.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpringLoad {
    target: Option<(TileKey, Instant)>,
    fired: bool,
}

impl SpringLoad {
    /// Feeds the tile under the drag (`None` = none); returns the tile to bring forward once.
    pub fn hover(&mut self, key: Option<TileKey>, now: Instant) -> Option<TileKey> {
        match (key, self.target) {
            (Some(k), Some((t, since))) if k == t => {
                if !self.fired && now.saturating_duration_since(since) >= SPRING_LOAD {
                    self.fired = true;
                    return Some(k);
                }
                None
            }
            (Some(k), _) => {
                self.target = Some((k, now));
                self.fired = false;
                None
            }
            (None, _) => {
                *self = Self::default();
                None
            }
        }
    }

    #[cfg(test)]
    pub fn current(&self) -> Option<TileKey> {
        self.target.map(|(k, _)| k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::layout::{compute, Screen};
    use crate::dock::state::Tile;
    use aether_types::DockPosition;
    use windows::Win32::Foundation::RECT;

    fn geom(pos: DockPosition) -> DockGeom {
        let app = |i: u64, section, pinned| Tile { key: TileKey::App(i), section, group: Some(i as usize - 1), pinned };
        let other = |key, section| Tile { key, section, group: None, pinned: false };
        let tiles = vec![
            other(TileKey::Apps, Section::Running),
            app(3, Section::Running, false),
            app(1, Section::Pinned, true),
            app(2, Section::Pinned, true),
            other(TileKey::Folder(1), Section::Utility),
            other(TileKey::Trash, Section::Utility),
        ];
        compute(&tiles, Screen { work: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, dpi: 120, seam: false }, pos, 48.0, 0)
    }

    #[test]
    fn zones_cover_gaps_apps_and_trash_on_every_edge() {
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            let g = geom(pos);
            let (z, t) = zones(&g, g.origin, |k| k != TileKey::App(2));
            assert_eq!(z.len(), t.len());
            assert_eq!(&t[..3], &[ZoneTarget::Gap(0), ZoneTarget::Gap(1), ZoneTarget::Gap(2)], "{pos:?}");
            assert!(t.contains(&ZoneTarget::Tile(TileKey::Trash)));
            assert!(t.contains(&ZoneTarget::Tile(TileKey::App(1))) && t.contains(&ZoneTarget::Tile(TileKey::App(3))));
            assert!(!t.contains(&ZoneTarget::Tile(TileKey::App(2))) && !t.contains(&ZoneTarget::Tile(TileKey::Apps)));
            for (i, zone) in z.iter().enumerate() {
                assert_eq!(zone.slot, i);
                assert!(zone.left < zone.right && zone.top < zone.bottom);
                assert_eq!(zone.prefers_move, t[i] == ZoneTarget::Tile(TileKey::Trash));
                // Inside the Dock canvas on screen.
                assert!(zone.left >= g.origin.0 && zone.right <= g.origin.0 + g.phys.0 + 1);
                assert!(zone.top >= g.origin.1 && zone.bottom <= g.origin.1 + g.phys.1 + 1);
            }
        }
    }

    #[test]
    fn drop_decisions() {
        let p = |s: &str| PathBuf::from(s);
        let files = vec![p(r"C:\d\a.txt"), p(r"C:\d\b.txt")];
        assert_eq!(decide(&files, Some(ZoneTarget::Tile(TileKey::Trash)), None), DropAction::Recycle(files.clone()));
        assert_eq!(
            decide(&files, Some(ZoneTarget::Tile(TileKey::App(1))), Some(r"C:\x\ed.exe".into())),
            DropAction::OpenWith { exe: r"C:\x\ed.exe".into(), paths: vec![r"C:\d\a.txt".into(), r"C:\d\b.txt".into()] }
        );
        assert_eq!(decide(&files, Some(ZoneTarget::Tile(TileKey::App(1))), None), DropAction::None);
        assert_eq!(decide(&files, Some(ZoneTarget::Gap(1)), None), DropAction::None, "documents are not pinned");
        let apps = vec![p(r"C:\x\tool.exe"), p(r"C:\d\a.txt"), p(r"C:\s\App.lnk")];
        assert_eq!(decide(&apps, Some(ZoneTarget::Gap(2)), None), DropAction::Pin { paths: vec![r"C:\x\tool.exe".into(), r"C:\s\App.lnk".into()], index: 2 });
        let dir = std::env::temp_dir();
        assert_eq!(decide(&[dir.clone(), p(r"C:\d\a.txt")], Some(ZoneTarget::Gap(0)), None), DropAction::AddFolders(vec![dir]));
        assert_eq!(decide(&files, None, None), DropAction::None);
        assert_eq!(quoted_args(&[r"C:\a b\c.txt".into(), "d".into()]), r#""C:\a b\c.txt" "d""#);
    }

    #[test]
    fn spring_load_fires_once_after_600ms() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut s = SpringLoad::default();
        let k = TileKey::App(3);
        assert_eq!(s.hover(Some(k), t0), None);
        assert_eq!(s.hover(Some(k), ms(400)), None);
        assert_eq!(s.hover(Some(k), ms(610)), Some(k));
        assert_eq!(s.hover(Some(k), ms(900)), None, "once per hover");
        assert_eq!(s.hover(Some(TileKey::App(1)), ms(950)), None, "a new tile restarts the dwell");
        assert_eq!(s.current(), Some(TileKey::App(1)));
        assert_eq!(s.hover(None, ms(1000)), None);
        assert_eq!(s.current(), None);
    }
}
