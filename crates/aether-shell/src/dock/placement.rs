//! Pure display placement for the Dock: follow, explicit displays and the position lock.

use aether_types::DockConfig;

use crate::appbar::{all_indices, MonitorInfo};

/// Whether the visible Dock moves to the display of the app the user switches to. An auto-hide
/// Dock opens where the pointer asks for it, so focus changes never move it.
pub fn follows_focus(dock: &DockConfig) -> bool {
    dock.multi_monitor && !dock.auto_hide && !dock.lock_position && dock.displays.is_empty()
}

/// Snow's always-shown side Dock is a solid strip along the whole edge. Auto-hide and bottom keep the floating Dock.
pub fn flush_side(dock: &DockConfig) -> bool {
    !dock.auto_hide && super::layout::is_vertical(dock.position)
}

/// Display of a locked Dock; `None` when the position is not locked or no display is attached.
///
/// While the saved display is disconnected the Dock borrows another selected display, else the
/// primary one. The saved id stays untouched, so the Dock returns when the display does.
/// `home` is the display it was last shown on, used until the lock has a saved id.
pub fn lock_index(dock: &DockConfig, screens: &[MonitorInfo], home: &str) -> Option<usize> {
    if !dock.lock_position {
        return None;
    }
    let usable = all_indices(screens);
    let want = if dock.lock_display.is_empty() { home } else { &dock.lock_display };
    let find = |f: &dyn Fn(&MonitorInfo) -> bool| usable.iter().copied().find(|&i| f(&screens[i]));
    find(&|m| !want.is_empty() && m.matches(want))
        .or_else(|| find(&|m| m.listed(&dock.displays)))
        .or_else(|| usable.first().copied())
}

/// Whether the edge of display `i` may reveal the auto-hide Dock.
pub fn reveals_on(dock: &DockConfig, screens: &[MonitorInfo], i: usize) -> bool {
    if dock.lock_position {
        lock_index(dock, screens, "") == Some(i)
    } else {
        dock.displays.is_empty() || screens[i].listed(&dock.displays)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::RECT;

    fn screen(n: i32, primary: bool) -> MonitorInfo {
        let mut m = MonitorInfo { device_path: Some(format!("panel-{n}")), ..Default::default() };
        m.monitor.name = format!(r"\\.\DISPLAY{}", n + 1);
        m.monitor.primary = primary;
        m.monitor.rect = RECT { left: n * 1920, top: 0, right: (n + 1) * 1920, bottom: 1080 };
        m
    }

    #[test]
    fn lock_survives_disconnect_and_renumbering() {
        let mut dock = DockConfig { enabled: true, ..Default::default() };
        let all = [screen(0, true), screen(1, false), screen(2, false)];
        assert_eq!(lock_index(&dock, &all, "panel-1"), None);
        dock.set_locked(true);
        assert_eq!(lock_index(&dock, &all, "panel-1"), Some(1), "locks where the Dock is");
        assert_eq!(lock_index(&dock, &all, ""), Some(0), "never shown: primary");
        dock.lock_display = "panel-2".into();
        for auto_hide in [true, false] {
            dock.auto_hide = auto_hide;
            assert_eq!(lock_index(&dock, &all, "panel-1"), Some(2), "the saved display wins");
            assert_eq!((0..3).filter(|&i| reveals_on(&dock, &all, i)).collect::<Vec<_>>(), [2]);
        }
        // Unplugged: borrow a selected display, else the primary; the saved id is kept.
        assert_eq!(lock_index(&dock, &all[..2], "panel-1"), Some(0));
        dock.displays = vec!["panel-1".into()];
        assert_eq!(lock_index(&dock, &all[..2], ""), Some(1));
        assert_eq!(dock.lock_display, "panel-2");
        // Back on another port, with another GDI name.
        let mut back = all.to_vec();
        (back[2].monitor.name, back[1].monitor.name) = (back[1].monitor.name.clone(), back[2].monitor.name.clone());
        assert_eq!(lock_index(&dock, &back, ""), Some(2));
        assert_eq!(lock_index(&dock, &[], "panel-1"), None);
        dock.set_locked(false);
        assert!(dock.lock_display.is_empty() && lock_index(&dock, &all, "").is_none());
    }

    #[test]
    fn only_always_shown_side_dock_is_flush() {
        use aether_types::DockPosition::{Bottom, Left, Right};
        for (position, side) in [(Bottom, false), (Left, true), (Right, true)] {
            for (auto_hide, lock_position) in [(false, false), (false, true), (true, false), (true, true)] {
                let dock = DockConfig { position, auto_hide, lock_position, ..Default::default() };
                assert_eq!(flush_side(&dock), side && !auto_hide, "{position:?}");
            }
        }
    }

    #[test]
    fn only_an_unlocked_always_shown_automatic_dock_follows_focus() {
        let base = DockConfig { enabled: true, multi_monitor: true, auto_hide: false, ..Default::default() };
        assert!(follows_focus(&base));
        assert!(!follows_focus(&DockConfig { auto_hide: true, ..base.clone() }));
        assert!(!follows_focus(&DockConfig { lock_position: true, ..base.clone() }));
        assert!(!follows_focus(&DockConfig { displays: vec!["panel-0".into()], ..base.clone() }));
        assert!(!follows_focus(&DockConfig { multi_monitor: false, ..base }));
    }
}
