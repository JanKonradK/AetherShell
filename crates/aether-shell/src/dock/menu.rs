//! Context menus for tiles, the Dock surface, Trash, stacks and stack items, plus the actions
//! behind them. Destructive rows (Force quit, Empty Bin) never act at once: they re-open the menu
//! as an inline confirmation. Force quit is offered only when Shift is held while opening the menu.

use aether_types::{ActionId, DockAppItem, DockConfig, DockPosition};
use aether_ui::overlay::menu::MenuEntry;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::PWSTR;

use super::state::{DockGroup, StackKind};

/// Context menu action ids start here; `id - base` indexes `DockMenu::actions`.
pub const MENU_BASE: u32 = 0x4D00;
const CHECK: char = '\u{E73E}';

/// Every action a Dock menu row can run.
#[derive(Debug, Clone, PartialEq)]
pub enum DockMenuAction {
    Activate(isize),
    Launch(String),
    Pin(String),
    Unpin(String),
    Reveal(String),
    CloseWindows(Vec<isize>),
    /// Opens the inline Force quit confirmation.
    ForceQuitAsk(DockAppItem, String),
    ForceQuit(DockAppItem),
    SetAutoHide(bool),
    SetShowLabels(bool),
    SetPureMacOs(bool),
    SetMultiMonitor(bool),
    Position(DockPosition),
    Settings,
    Group(usize),
    OpenFolder(String),
    OpenHub,
    ClearUnseen(StackKind),
    OpenPath(String),
    RevealPath(String),
    CopyPath(StackKind, String),
    OpenTrash,
    /// Opens the inline Empty Bin confirmation.
    EmptyTrashAsk(u64),
    EmptyTrash,
    Cancel,
}

/// Menu rows plus the action behind every enabled row.
#[derive(Debug, Default, Clone)]
pub struct DockMenu {
    pub entries: Vec<MenuEntry>,
    pub actions: Vec<DockMenuAction>,
}

impl DockMenu {
    pub fn push(&mut self, label: impl Into<String>, icon: Option<char>, action: DockMenuAction, danger: bool, disabled: bool) {
        let id = ActionId(MENU_BASE + self.actions.len() as u32);
        self.actions.push(action);
        self.entries.push(MenuEntry::Action { id, label: label.into(), shortcut: None, icon, danger, disabled });
    }

    pub fn sep(&mut self) {
        if self.entries.last().is_some_and(|e| *e != MenuEntry::Separator) {
            self.entries.push(MenuEntry::Separator);
        }
    }

    pub fn action(&self, id: ActionId) -> Option<DockMenuAction> {
        id.0.checked_sub(MENU_BASE).and_then(|i| self.actions.get(i as usize)).cloned()
    }

    #[cfg(test)]
    pub fn labels(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Action { label, .. } => Some(label.clone()),
                MenuEntry::Separator => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub fn row(&self, label: &str) -> Option<(&MenuEntry, Option<&DockMenuAction>)> {
        self.entries.iter().find_map(|e| match e {
            MenuEntry::Action { id, label: l, .. } if l == label => {
                Some((e, id.0.checked_sub(MENU_BASE).and_then(|i| self.actions.get(i as usize))))
            }
            _ => None,
        })
    }
}

/// `"Show in {file manager}"` for the configured manager.
pub fn show_in_label(file_manager: &str) -> String {
    format!("Show in {}", aether_files::launchers::file_manager_display_name(file_manager))
}

fn short(title: &str, max: usize) -> String {
    let t = title.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    let mut s: String = t.chars().take(max.saturating_sub(1)).collect();
    s.push('\u{2026}');
    s
}

/// App tile menu. `shift` (held while opening) adds Force quit; `fm` = preferred file manager.
pub fn group_menu(g: &DockGroup, own_pid: u32, shift: bool, fm: &str) -> DockMenu {
    let mut m = DockMenu::default();
    if g.windows.len() > 1 {
        for w in &g.windows {
            m.push(short(&w.title, 48), Some('\u{E8A7}'), DockMenuAction::Activate(w.hwnd), false, false);
        }
        m.sep();
    }
    if let Some(t) = g.launch_target() {
        let label = if g.is_running() { "New window" } else { "Open" };
        m.push(label, Some(if g.is_running() { '\u{E710}' } else { '\u{E8A7}' }), DockMenuAction::Launch(t), false, false);
    }
    m.sep();
    if let Some(p) = g.reveal_path() {
        m.push(show_in_label(fm), Some('\u{E838}'), DockMenuAction::Reveal(p), false, false);
    }
    match (&g.spec, g.pin_spec()) {
        (Some(s), _) => m.push("Remove from Dock", Some('\u{E77A}'), DockMenuAction::Unpin(s.clone()), false, false),
        (None, Some(s)) => m.push("Keep in Dock", Some('\u{E718}'), DockMenuAction::Pin(s), false, false),
        (None, None) => {}
    }
    if g.is_running() {
        m.sep();
        let hwnds: Vec<isize> = g.windows.iter().map(|w| w.hwnd).collect();
        let close = if hwnds.len() > 1 { format!("Close {} windows", hwnds.len()) } else { "Close window".into() };
        m.push(close, Some('\u{E711}'), DockMenuAction::CloseWindows(hwnds), false, false);
        if shift {
            let w = &g.windows[0];
            let blocked = is_protected_dock_exe(&w.exe_path) || w.pid <= 4 || w.pid == own_pid;
            m.push("Force quit\u{2026}", Some('\u{E7BA}'), DockMenuAction::ForceQuitAsk(w.clone(), g.display_name.clone()), true, blocked);
        }
    }
    m
}

/// Inline Force quit confirmation.
pub fn force_quit_confirm(item: &DockAppItem, name: &str) -> DockMenu {
    let mut m = DockMenu::default();
    m.push(format!("Force quit {name}"), Some('\u{E7BA}'), DockMenuAction::ForceQuit(item.clone()), true, false);
    m.push("Cancel", None, DockMenuAction::Cancel, false, false);
    m
}

/// Dock surface (and Apps tile) menu: visibility, mode, edge, settings.
pub fn surface_menu(cfg: &DockConfig) -> DockMenu {
    let mut m = DockMenu::default();
    let on = |b: bool| b.then_some(CHECK);
    m.push("Always show", on(!cfg.auto_hide), DockMenuAction::SetAutoHide(false), false, false);
    m.push("Auto-hide", on(cfg.auto_hide), DockMenuAction::SetAutoHide(true), false, false);
    m.sep();
    m.push("Show app labels", on(cfg.show_labels && !cfg.pure_macos), DockMenuAction::SetShowLabels(!cfg.show_labels), false, cfg.pure_macos);
    m.push("Pure macOS style", on(cfg.pure_macos), DockMenuAction::SetPureMacOs(!cfg.pure_macos), false, false);
    m.push("Follow active monitor", on(cfg.multi_monitor), DockMenuAction::SetMultiMonitor(!cfg.multi_monitor), false, false);
    m.sep();
    for (name, p) in [("Bottom", DockPosition::Bottom), ("Left", DockPosition::Left), ("Right", DockPosition::Right)] {
        m.push(name, on(cfg.position == p), DockMenuAction::Position(p), false, false);
    }
    m.sep();
    m.push("Dock settings\u{2026}", Some('\u{E713}'), DockMenuAction::Settings, false, false);
    m
}

/// Trash tile menu; Empty Bin appears only when there is something to empty.
pub fn trash_menu(items: u64) -> DockMenu {
    let mut m = DockMenu::default();
    m.push("Open", Some('\u{E8A7}'), DockMenuAction::OpenTrash, false, false);
    if items > 0 {
        m.sep();
        m.push("Empty Bin\u{2026}", Some('\u{E74D}'), DockMenuAction::EmptyTrashAsk(items), true, false);
    }
    m
}

/// Inline Empty Bin confirmation.
pub fn empty_trash_confirm(items: u64) -> DockMenu {
    let mut m = DockMenu::default();
    let what = if items == 1 { "1 item".to_string() } else { format!("{items} items") };
    m.push(format!("Empty Recycle Bin ({what})"), Some('\u{E74D}'), DockMenuAction::EmptyTrash, true, false);
    m.push("Cancel", None, DockMenuAction::Cancel, false, false);
    m
}

/// Stack tile menu; rows that would do nothing are left out.
pub fn stack_menu(kind: StackKind, folder: Option<String>, unseen: u32) -> DockMenu {
    let mut m = DockMenu::default();
    if let Some(dir) = folder {
        m.push("Open folder", Some('\u{E838}'), DockMenuAction::OpenFolder(dir), false, false);
    }
    m.push("Open Captures", Some('\u{E8A7}'), DockMenuAction::OpenHub, false, false);
    if unseen > 0 {
        m.sep();
        m.push("Clear unseen", Some(CHECK), DockMenuAction::ClearUnseen(kind), false, false);
    }
    m
}

/// Right-click on a stack popover item (B8: a real menu, never a silent copy).
pub fn stack_item_menu(kind: StackKind, path: &str, fm: &str) -> DockMenu {
    let mut m = DockMenu::default();
    m.push("Open", Some('\u{E8A7}'), DockMenuAction::OpenPath(path.to_string()), false, false);
    m.push(show_in_label(fm), Some('\u{E838}'), DockMenuAction::RevealPath(path.to_string()), false, false);
    m.sep();
    m.push("Copy", Some('\u{E8C8}'), DockMenuAction::CopyPath(kind, path.to_string()), false, false);
    m
}

/// More tile: the groups that did not fit.
pub fn more_menu(groups: &[DockGroup], hidden: &[usize]) -> DockMenu {
    let mut m = DockMenu::default();
    for &i in hidden {
        if let Some(g) = groups.get(i) {
            m.push(g.label(), Some('\u{E8A7}'), DockMenuAction::Group(i), false, false);
        }
    }
    m
}

/// Shared host processes (`ApplicationFrameHost.exe`, `explorer.exe`, system processes) are never
/// force-quit from the Dock.
pub fn is_protected_dock_exe(exe_path: &str) -> bool {
    let base = exe_path.trim().rsplit(['\\', '/']).next().unwrap_or(exe_path);
    ["ApplicationFrameHost.exe", "explorer.exe", "csrss.exe", "dwm.exe"].iter().any(|p| base.eq_ignore_ascii_case(p))
}

fn query_exe(pid: u32) -> Option<String> {
    // SAFETY: transient handle closed before returning.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// The only kill path (confirmed Force quit): re-validates the live HWND → app PID and refuses
/// protected host processes, system PIDs and our own process.
pub fn guarded_terminate(item: &DockAppItem, expected_pid: u32) -> bool {
    let own = std::process::id();
    if item.hwnd == 0 || is_protected_dock_exe(&item.exe_path) || expected_pid <= 4 || expected_pid == own {
        return false;
    }
    let hwnd = HWND(item.hwnd as *mut _);
    // SAFETY: stateless validity query.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return false;
    }
    let live_pid = aether_system::windows_ctl::resolve_app_pid(hwnd);
    if live_pid != expected_pid || query_exe(live_pid).is_none_or(|e| is_protected_dock_exe(&e)) {
        return false;
    }
    // SAFETY: live HWND → PID verified, not a host process.
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, live_pid) {
            let ok = TerminateProcess(h, 1).is_ok();
            let _ = CloseHandle(h);
            return ok;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::state::{build_groups, win};

    #[test]
    fn force_quit_only_with_shift_and_confirmed() {
        let own = 777;
        let g = &build_groups(&[], vec![win(1, 900, r"C:\x\app.exe", "a", None), win(2, 900, r"C:\x\app.exe", "b", None)])[0];
        let plain = group_menu(g, own, false, "explorer.exe");
        assert!(plain.labels().iter().all(|l| !l.starts_with("Force quit")), "hidden without Shift");
        let shifted = group_menu(g, own, true, "explorer.exe");
        let (row, act) = shifted.row("Force quit\u{2026}").expect("shown with Shift");
        assert!(matches!(row, MenuEntry::Action { danger: true, disabled: false, .. }));
        let Some(DockMenuAction::ForceQuitAsk(item, name)) = act else { panic!("asks first") };
        let confirm = force_quit_confirm(item, name);
        assert!(matches!(confirm.actions[0], DockMenuAction::ForceQuit(ref i) if i.hwnd == 1));
        assert_eq!(confirm.actions[1], DockMenuAction::Cancel);
        for (exe, pid) in [(r"C:\Windows\explorer.exe", 50), (r"C:\me\aether.exe", own), (r"C:\x\sys.exe", 4)] {
            let g = &build_groups(&[], vec![win(1, pid, exe, "w", None)])[0];
            let m = group_menu(g, own, true, "explorer.exe");
            assert!(matches!(m.row("Force quit\u{2026}").unwrap().0, MenuEntry::Action { disabled: true, .. }), "{exe}");
        }
        assert!(!guarded_terminate(&win(0, 555, r"C:\x\a.exe", "", None), 555));
        assert!(!guarded_terminate(&win(1, 555, r"C:\Windows\explorer.exe", "", None), 555));
        assert!(!guarded_terminate(&win(1, std::process::id(), r"C:\x\a.exe", "", None), std::process::id()));
    }

    #[test]
    fn app_menu_rows_and_dynamic_file_manager() {
        let g = &build_groups(&[], vec![win(1, 900, r"C:\x\app.exe", "a", None), win(2, 900, r"C:\x\app.exe", "b", None)])[0];
        let m = group_menu(g, 1, false, r"C:\Tools\FPilot.exe");
        let labels = m.labels();
        assert!(labels.contains(&"a".to_string()) && labels.contains(&"b".to_string()), "window list");
        assert!(labels.contains(&"New window".to_string()) && labels.contains(&"Keep in Dock".to_string()));
        assert!(labels.contains(&"Close 2 windows".to_string()));
        let show = labels.iter().find(|l| l.starts_with("Show in ")).unwrap();
        assert_eq!(*show, show_in_label(r"C:\Tools\FPilot.exe"));
        assert_eq!(show_in_label("explorer.exe"), format!("Show in {}", aether_files::launchers::file_manager_display_name("explorer.exe")));
        let pinned = &build_groups(&["wt.exe".into()], vec![])[0];
        let p = group_menu(pinned, 1, true, "explorer.exe");
        assert_eq!(p.labels(), ["Open", "Remove from Dock"]);
        assert_eq!(m.action(ActionId(MENU_BASE)), Some(DockMenuAction::Activate(1)));
        assert_eq!(m.action(ActionId(1)), None);
    }

    #[test]
    fn surface_trash_stack_and_more_menus() {
        let mut cfg = DockConfig { position: DockPosition::Left, ..DockConfig::default() };
        let m = surface_menu(&cfg);
        assert_eq!(
            m.labels(),
            [
                "Always show",
                "Auto-hide",
                "Show app labels",
                "Pure macOS style",
                "Follow active monitor",
                "Bottom",
                "Left",
                "Right",
                "Dock settings\u{2026}",
            ]
        );
        assert!(matches!(m.row("Auto-hide").unwrap().0, MenuEntry::Action { icon: Some(CHECK), .. }));
        assert!(matches!(m.row("Left").unwrap().0, MenuEntry::Action { icon: Some(CHECK), .. }));
        assert!(matches!(m.row("Bottom").unwrap().0, MenuEntry::Action { icon: None, .. }));
        cfg.auto_hide = false;
        assert!(matches!(surface_menu(&cfg).row("Always show").unwrap().0, MenuEntry::Action { icon: Some(CHECK), .. }));
        assert!(!m.labels().iter().any(|l| l.contains("Lock") || l.contains("desktop")), "no Lock / Show desktop");

        assert_eq!(trash_menu(0).labels(), ["Open"]);
        let t = trash_menu(3);
        assert_eq!(t.labels(), ["Open", "Empty Bin\u{2026}"]);
        assert_eq!(t.row("Empty Bin\u{2026}").unwrap().1, Some(&DockMenuAction::EmptyTrashAsk(3)));
        let c = empty_trash_confirm(3);
        assert_eq!(c.actions, vec![DockMenuAction::EmptyTrash, DockMenuAction::Cancel]);
        assert_eq!(c.labels()[0], "Empty Recycle Bin (3 items)");

        assert_eq!(stack_menu(StackKind::Downloads, None, 0).labels(), ["Open Captures"]);
        assert_eq!(stack_menu(StackKind::Screenshots, Some("C:\\S".into()), 2).labels(), ["Open folder", "Open Captures", "Clear unseen"]);
        let item = stack_item_menu(StackKind::Downloads, r"C:\d\a.zip", "explorer.exe");
        assert_eq!(item.labels()[0], "Open");
        assert!(item.labels()[1].starts_with("Show in "));
        assert_eq!(item.actions[2], DockMenuAction::CopyPath(StackKind::Downloads, r"C:\d\a.zip".into()));

        let groups = build_groups(&["a.exe".into(), "b.exe".into()], vec![]);
        assert_eq!(more_menu(&groups, &[1]).actions, vec![DockMenuAction::Group(1)]);
        assert!(is_protected_dock_exe(r"C:\Windows\System32\ApplicationFrameHost.exe"));
        assert!(!is_protected_dock_exe(r"C:\Windows\System32\notepad.exe"));
    }
}
