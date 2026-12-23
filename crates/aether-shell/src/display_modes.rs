//! Display controls for System. Keep the menu tied to the device the user
//! selected, even if Windows reorders the outputs during a mode switch.
use super::{app, show_menu, with_win, ActionId, MenuEntry, MenuOutcome, HWND};
use aether_system::display::{self, DisplayInfo, DisplayMode};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

pub(super) const MENU: usize = usize::MAX - 2;
pub(super) const TIMER: usize = 3;

#[derive(Default)]
pub(super) struct Picker {
    devices: Vec<DisplayInfo>,
    selected: Option<usize>,
    undo: Option<(String, DisplayMode)>,
}

fn label(m: DisplayMode) -> String {
    format!("{} × {} · {} Hz", m.width, m.height, m.refresh_hz)
}

fn entries(p: &Picker) -> Vec<MenuEntry> {
    let row = |id, name: String| MenuEntry::action(ActionId(id), name);
    if p.undo.is_some() {
        return vec![row(0, "Revert now".into()), row(1, "Keep changes within 15 seconds".into())];
    }
    let mut list = Vec::new();
    if let Some(d) = p.selected.and_then(|i| p.devices.get(i)) {
        list.push(row(0, "Back to displays".into()));
        list.push(MenuEntry::Separator);
        for (i, &m) in d.modes.iter().enumerate() {
            let suffix = if d.current == m { " · Current" } else { "" };
            list.push(row(i as u32 + 1, format!("{}{suffix}", label(m))));
        }
    } else {
        for (i, d) in p.devices.iter().enumerate() {
            let main = if d.primary { " · Primary" } else { "" };
            list.push(row(i as u32 + 1, format!("Display {}{main} · {}", i+1, label(d.current))));
        }
        if !list.is_empty() { list.push(MenuEntry::Separator); }
        list.push(row(0, "Advanced display settings in Windows".into()));
    }
    list
}

fn show(h: HWND) {
    if let Some(items) = with_win(|w| entries(&w.modes)) {
        show_menu(h, items, MENU, (224., 76.));
    }
}

pub(super) fn open(h: HWND) {
    if with_win(|w| w.modes.undo.is_none()) == Some(true) {
        let mut devices = display::list();
        devices.sort_by_key(|d| d.position);
        with_win(|w| w.modes = Picker { devices, ..Default::default() });
    }
    show(h);
}

pub(super) fn finish(h: HWND, keep: bool) {
    let Some((device, old)) = with_win(|w| w.modes.undo.take()).flatten() else { return };
    // SAFETY: timer belongs to this Settings window.
    unsafe { let _ = KillTimer(Some(h), TIMER); }
    if !keep {
        if let Err(e) = display::apply_mode(&device, old) {
            app::set_bar_toast(format!("Couldn't restore display · {e}"), false);
        }
    }
}

pub(super) fn handle(h: HWND, outcome: MenuOutcome) {
    if with_win(|w| w.modes.undo.is_some()) == Some(true) {
        finish(h, matches!(outcome, MenuOutcome::Activated(ActionId(1))));
        return;
    }
    let MenuOutcome::Activated(ActionId(id)) = outcome else { return };
    let Some(selected) = with_win(|w| w.modes.selected) else { return };
    if id == 0 {
        if selected.is_none() { app::open_target("ms-settings:display".into()); }
        else { open(h); }
        return;
    }
    let index = (id - 1) as usize;
    let Some(i) = selected else {
        with_win(|w| w.modes.selected = Some(index));
        return show(h);
    };
    let Some((device, mode)) = with_win(|w| {
        let d = w.modes.devices.get(i)?;
        Some((d.device.clone(), *d.modes.get(index)?))
    }).flatten() else { return };
    let before = match display::apply_mode(&device, mode) {
        Ok(snap) => snap,
        Err(e) => return app::set_bar_toast(e, false),
    };
    let Some(old) = before.devices.iter().find(|d| d.device == device).map(|d| d.current) else { return };
    if old == mode { return; }
    // SAFETY: a dedicated, unpaused rollback timer on our own window.
    if with_win(|w| w.modes.undo = Some((device.clone(), old))).is_none() {
        let _ = display::apply_mode(&device, old);
    } else if unsafe { SetTimer(Some(h), TIMER, 15_000, None) } == 0 {
        finish(h, false);
    } else {
        show(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screen_mode_menu_keeps_device_indices_and_defaults_to_revert() {
        let m = DisplayMode { width: 2560, height: 1440, refresh_hz: 144 };
        let mut p = Picker { devices: vec![DisplayInfo { primary: true, current: m, modes: vec![m], ..Default::default() }], ..Default::default() };
        assert!(matches!(&entries(&p)[0], MenuEntry::Action { id: ActionId(1), label, .. } if label.contains("Primary")));
        p.selected = Some(0);
        assert!(matches!(&entries(&p)[2], MenuEntry::Action { id: ActionId(1), label, .. } if label.contains("144 Hz · Current")));
        p.undo = Some(("test".into(), m));
        assert!(matches!(&entries(&p)[0], MenuEntry::Action { id: ActionId(0), label, .. } if label.contains("Revert")));
    }
}
