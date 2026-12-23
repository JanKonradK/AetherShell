//! The Win+X power-user menu on the shared context-menu host.
//!
//! Restart, Shut down and Sign out never run from one click: they open a second, confirm-only
//! menu ("Restart now" / "Cancel").

use aether_types::{ActionId, PowerAction};
use aether_ui::overlay::menu::MenuEntry;

use crate::anchor::BarAnchor;

/// Menu ids (above the tray's and the bar menus').
const BASE: u32 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    AppsFeatures,
    Terminal,
    TaskManager,
    DeviceManager,
    Network,
    DiskManagement,
    Settings,
    Power(PowerAction),
    /// Second step of a destructive power action.
    Confirm(PowerAction),
    Cancel,
}

const ALL: [Cmd; 20] = [
    Cmd::AppsFeatures,
    Cmd::Terminal,
    Cmd::TaskManager,
    Cmd::DeviceManager,
    Cmd::Network,
    Cmd::DiskManagement,
    Cmd::Settings,
    Cmd::Power(PowerAction::Lock),
    Cmd::Power(PowerAction::Sleep),
    Cmd::Power(PowerAction::Hibernate),
    Cmd::Power(PowerAction::SignOut),
    Cmd::Power(PowerAction::Restart),
    Cmd::Power(PowerAction::Shutdown),
    Cmd::Confirm(PowerAction::Lock),
    Cmd::Confirm(PowerAction::Sleep),
    Cmd::Confirm(PowerAction::Hibernate),
    Cmd::Confirm(PowerAction::SignOut),
    Cmd::Confirm(PowerAction::Restart),
    Cmd::Confirm(PowerAction::Shutdown),
    Cmd::Cancel,
];

fn id(cmd: Cmd) -> ActionId {
    ActionId(BASE + ALL.iter().position(|c| *c == cmd).unwrap_or(0) as u32)
}

/// The command behind a menu id.
pub fn command(id: ActionId) -> Option<Cmd> {
    ALL.get(id.0.checked_sub(BASE)? as usize).copied()
}

fn entry(cmd: Cmd, label: &str, icon: char, danger: bool) -> MenuEntry {
    MenuEntry::Action { id: id(cmd), label: label.into(), shortcut: None, icon: Some(icon), danger, disabled: false }
}

/// Power actions offered here (Hibernate stays in the App Menu footer).
fn power_rows(sleep: bool) -> Vec<PowerAction> {
    let mut v = vec![PowerAction::Lock];
    if sleep {
        v.push(PowerAction::Sleep);
    }
    v.extend([PowerAction::Restart, PowerAction::Shutdown]);
    v
}

fn power_label(a: PowerAction) -> &'static str {
    match a {
        PowerAction::Lock => "Lock",
        PowerAction::Sleep => "Sleep",
        PowerAction::Hibernate => "Hibernate",
        PowerAction::SignOut => "Sign out",
        PowerAction::Restart => "Restart",
        PowerAction::Shutdown => "Shut down",
    }
}

fn power_glyph(a: PowerAction) -> char {
    match a {
        PowerAction::Lock => '\u{E72E}',
        PowerAction::Sleep | PowerAction::Hibernate => '\u{E708}',
        PowerAction::SignOut => '\u{F3B1}',
        PowerAction::Restart => '\u{E777}',
        PowerAction::Shutdown => '\u{E7E8}',
    }
}

/// The menu rows (hidden, never disabled, when the machine cannot sleep).
pub fn entries(sleep: bool) -> Vec<MenuEntry> {
    let mut v = vec![
        entry(Cmd::AppsFeatures, "Apps & Features", '\u{E71D}', false),
        entry(Cmd::Terminal, "Terminal", '\u{E756}', false),
        entry(Cmd::TaskManager, "Task Manager", '\u{E9D9}', false),
        entry(Cmd::DeviceManager, "Device Manager", '\u{E772}', false),
        entry(Cmd::Network, "Network", '\u{E968}', false),
        entry(Cmd::DiskManagement, "Disk Management", '\u{EDA2}', false),
        entry(Cmd::Settings, "Settings", '\u{E713}', false),
        MenuEntry::Separator,
    ];
    v.extend(power_rows(sleep).into_iter().map(|a| entry(Cmd::Power(a), power_label(a), power_glyph(a), false)));
    v
}

/// The confirm-only menu of a destructive action.
pub fn confirm_entries(a: PowerAction) -> Vec<MenuEntry> {
    let now = format!("{} now", power_label(a));
    vec![entry(Cmd::Confirm(a), &now, power_glyph(a), true), entry(Cmd::Cancel, "Cancel", '\u{E711}', false)]
}

fn show(entries: Vec<MenuEntry>, anchor: &BarAnchor) {
    // Below a bar pill (above on a bottom bar); a point anchor opens at the cursor.
    let p = anchor.pill;
    let y = if anchor.edge == aether_types::BarEdge::Bottom { p.top } else { p.bottom };
    crate::app::show_menu_at(entries, (p.left, y), Some((anchor.work, anchor.dpi)));
}

/// Opens the menu at `anchor`.
pub fn show_at(anchor: &BarAnchor) {
    show(entries(crate::power_ui::caps().sleep), anchor);
}

/// Runs a menu row.
pub fn run(cmd: Cmd) {
    use crate::app::open_target;
    match cmd {
        Cmd::AppsFeatures => open_target("ms-settings:appsfeatures".into()),
        Cmd::Terminal => crate::app::open_terminal(false),
        Cmd::TaskManager => open_target("taskmgr.exe".into()),
        Cmd::DeviceManager => open_target("devmgmt.msc".into()),
        Cmd::Network => crate::control_center::toggle_at(&crate::app::cursor_anchor(), aether_types::CcPage::Main),
        Cmd::DiskManagement => open_target("diskmgmt.msc".into()),
        Cmd::Settings => crate::settings_window::open_system(),
        Cmd::Power(a) if a.needs_confirm() => show(confirm_entries(a), &crate::app::cursor_anchor()),
        Cmd::Power(a) | Cmd::Confirm(a) => crate::power_ui::run(a),
        Cmd::Cancel => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(v: &[MenuEntry]) -> Vec<&str> {
        v.iter()
            .filter_map(|e| match e {
                MenuEntry::Action { label, .. } => Some(label.as_str()),
                MenuEntry::Separator => None,
            })
            .collect()
    }

    #[test]
    fn menu_lists_the_power_user_rows_and_hides_sleep_when_unsupported() {
        let v = entries(true);
        assert_eq!(
            labels(&v),
            [
                "Apps & Features",
                "Terminal",
                "Task Manager",
                "Device Manager",
                "Network",
                "Disk Management",
                "Settings",
                "Lock",
                "Sleep",
                "Restart",
                "Shut down"
            ]
        );
        assert!(!labels(&entries(false)).contains(&"Sleep"));
        for e in &v {
            if let MenuEntry::Action { id, .. } = e {
                assert!(command(*id).is_some());
            }
        }
    }

    #[test]
    fn destructive_rows_confirm_first() {
        for a in [PowerAction::Restart, PowerAction::Shutdown] {
            assert!(a.needs_confirm());
            let v = confirm_entries(a);
            assert!(matches!(&v[0], MenuEntry::Action { danger: true, id, .. } if command(*id) == Some(Cmd::Confirm(a))));
            assert!(matches!(&v[1], MenuEntry::Action { id, .. } if command(*id) == Some(Cmd::Cancel)));
        }
        assert_eq!(command(ActionId(BASE - 1)), None);
        assert_eq!(command(ActionId(BASE + ALL.len() as u32)), None);
        assert_eq!(command(ActionId(500)), None, "bar menu ids stay with the bar");
    }
}
