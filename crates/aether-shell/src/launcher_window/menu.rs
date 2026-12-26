//! Launcher context menu model (apps, results, answers, shell).

use super::*;

// ---------- Context menu model ----------

/// What a menu row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MenuCmd {
    Run { title: String, action: LauncherAction },
    Pin(String),
    Unpin(LauncherAction),
    DockAdd(String),
    DockRemove(String),
    /// Replaces the query.
    Query(String),
    Tray(TrayCommand),
    TrayExtra(TrayExtra),
    /// Native power action; destructive ones go through the confirm scrim.
    Power(PowerAction),
    LockPc,
    /// Forgets the dragged position and returns to the default spot.
    ResetPosition,
    /// "Windows Start…" escape hatch: Windows Start for one visit.
    WindowsStart,
    /// Window Picker: a per-window action on the `aether-wm` thread.
    Window(isize, aether_wm::WinAction),
    /// Command of the selected widget.
    Widget(WidgetMenuCmd),
    /// Restores the layout from before the last "Remove widget".
    WidgetUndo,
}

/// Menu rows plus the command behind each [`ActionId`].
#[derive(Debug, Default)]
pub(super) struct MenuModel {
    pub(super) entries: Vec<MenuEntry>,
    pub(super) cmds: Vec<MenuCmd>,
}

impl MenuModel {
    pub(super) fn push(&mut self, label: impl Into<String>, shortcut: Option<&str>, glyph: &str, danger: bool, cmd: MenuCmd) {
        self.entries.push(MenuEntry::Action {
            id: ActionId(self.cmds.len() as u32),
            label: label.into(),
            shortcut: shortcut.map(str::to_string),
            icon: glyph.chars().next(),
            danger,
            disabled: false,
        });
        self.cmds.push(cmd);
    }

    pub(super) fn separator(&mut self) {
        if !matches!(self.entries.last(), None | Some(MenuEntry::Separator)) {
            self.entries.push(MenuEntry::Separator);
        }
    }

    pub(super) fn run(&mut self, label: impl Into<String>, shortcut: Option<&str>, title: &str, action: LauncherAction) {
        let danger = needs_confirmation(&action);
        let glyph = action_glyph(&action);
        self.push(label, shortcut, glyph, danger, MenuCmd::Run { title: title.into(), action });
    }

    pub(super) fn game_rows(&mut self, title: &str, rows: &[(String, LauncherAction)]) {
        for (label, action) in rows {
            self.run(label.as_str(), None, title, action.clone());
        }
    }

    /// Pin or Unpin `action` (hidden when the grid is full or the item cannot be pinned).
    pub(super) fn pin_row(&mut self, action: &LauncherAction, cfg: &Config) {
        if start_deck::is_pinned(cfg, action) {
            self.push("Unpin", None, "\u{E77A}", false, MenuCmd::Unpin(action.clone()));
        } else if let Some(key) = start_deck::pin_key(action).filter(|_| start_deck::pin_keys(cfg).len() < apps::MAX_PINS) {
            self.push("Pin", None, "\u{E718}", false, MenuCmd::Pin(key));
        }
    }

    pub(super) fn trim(mut self) -> Self {
        if matches!(self.entries.last(), Some(MenuEntry::Separator)) {
            self.entries.pop();
        }
        self
    }

    /// Appends "Reset position" when the window has been moved (a row with no effect is hidden).
    pub(super) fn with_reset_position(mut self, moved: bool) -> Self {
        if moved {
            self.separator();
            self.push("Reset position", None, "\u{E72C}", false, MenuCmd::ResetPosition);
        }
        self
    }

    /// Appends "Undo remove widget" while the removal can still be undone.
    pub(super) fn with_widget_undo(mut self, available: bool) -> Self {
        if available {
            self.separator();
            self.push("Undo remove widget", Some("Ctrl+Z"), "\u{E7A7}", false, MenuCmd::WidgetUndo);
        }
        self
    }
}

/// Other ways to start the game `item` stands for; empty for everything else.
pub(super) fn game_rows(item: &LauncherItem) -> Vec<(String, LauncherAction)> {
    let target = match &item.action {
        LauncherAction::LaunchGame(target) => {
            // Spotlight names a game by its executable or store link.
            return crate::worker::game_choices_of_target(app::shared(), target);
        }
        LauncherAction::LaunchApp { path, args: None } => path,
        _ => return Vec::new(),
    };
    crate::worker::game_choices(app::shared(), Some(target), &[])
}

/// App context menu: Open · Run as administrator · Pin · Dock · Open file location · Uninstall.
/// Rows with no effect on packaged (Store / MSIX) apps are hidden.
pub(super) fn app_menu(title: &str, path: &str, cfg: &Config, game: &[(String, LauncherAction)]) -> MenuModel {
    let mut m = MenuModel::default();
    let win32 = !aether_launcher::is_packaged_target(path);
    let launch = LauncherAction::LaunchApp { path: path.into(), args: None };
    m.run("Open", Some("Enter"), title, launch.clone());
    m.game_rows(title, game);
    if win32 {
        let admin = LauncherAction::LaunchAppAdmin { path: path.into() };
        m.run("Run as administrator", Some("Ctrl+Shift+Enter"), title, admin);
    }
    m.pin_row(&launch, cfg);
    if win32 {
        if cfg.dock.pin_apps.iter().any(|p| p.eq_ignore_ascii_case(path)) {
            m.push("Remove from Dock", None, "\u{E737}", false, MenuCmd::DockRemove(path.into()));
        } else {
            m.push("Add to Dock", None, "\u{E737}", false, MenuCmd::DockAdd(path.into()));
        }
        let manager = app::folder_opener_name(cfg);
        let label = if manager == "File Explorer" { "Open file location".to_string() } else { format!("Open in {manager}") };
        m.run(label, None, title, LauncherAction::RevealPath(path.into()));
    }
    m.separator();
    let uninstall = LauncherAction::OpenSystemSetting("ms-settings:appsfeatures".into());
    m.push("Uninstall", None, "\u{E74D}", false, MenuCmd::Run { title: title.into(), action: uninstall });
    m
}

/// Apps get [`app_menu`]; everything else: primary and secondary actions, pinning, then anything
/// destructive.
/// `game`: rows of [`game_rows`], placed right below Open.
pub(super) fn row_menu(item: &LauncherItem, cfg: &Config, game: &[(String, LauncherAction)]) -> MenuModel {
    if let LauncherAction::LaunchApp { path, args: None } = &item.action {
        return app_menu(&item.title, path, cfg, game);
    }
    let mut m = MenuModel::default();
    let mut danger = Vec::new();
    for (i, (label, action)) in actions_for(item, cfg).into_iter().enumerate() {
        if matches!(&action, LauncherAction::CopyText(t) if t.is_empty()) {
            continue;
        }
        let (label, shortcut) =
            if i == 0 { (primary_verb(&action).to_string(), Some("Enter")) } else { (label, None) };
        if needs_confirmation(&action) {
            danger.push((label, shortcut, action));
        } else {
            m.run(label, shortcut, &item.title, action);
        }
        if i == 0 {
            m.game_rows(&item.title, game);
        }
    }
    m.separator();
    m.pin_row(&item.action, cfg);
    if !danger.is_empty() {
        m.separator();
        for (label, shortcut, action) in danger {
            m.run(label, shortcut, &item.title, action);
        }
    }
    if let LauncherAction::FocusWindow(raw) = item.action {
        m.separator();
        for (label, glyph, a) in window_actions(app::is_game_window(raw)) {
            m.push(label, None, glyph, false, MenuCmd::Window(raw, a));
        }
    }
    m.trim()
}

/// Window Picker per-window actions. The experimental ones (opacity, borderless) are never
/// offered for a game window.
pub(crate) fn window_actions(game: bool) -> Vec<(&'static str, &'static str, aether_wm::WinAction)> {
    use aether_wm::WinAction as W;
    let mut v = vec![("Keep on top", "\u{E718}", W::ToggleTopmost), ("Center", "\u{E799}", W::Center)];
    if !game {
        v.push(("Translucent (experimental)", "\u{E790}", W::Opacity(217)));
        v.push(("Opaque", "\u{E790}", W::Opacity(255)));
        v.push(("Toggle borderless (experimental)", "\u{E740}", W::ToggleBorderless));
    }
    v
}

/// Two-letter code whose native label is `label`.
pub(super) fn lang_code_of(label: &str) -> Option<String> {
    ('a'..='z')
        .flat_map(|a| ('a'..='z').map(move |b| [a, b].iter().collect::<String>()))
        .find(|alias| translate::lang_code(alias).is_some_and(|code| translate::lang_label(code) == label))
}

/// Query for the opposite direction, when both sides are known.
pub(super) fn swapped_query(a: &LauncherAnswer) -> Option<String> {
    if a.pending {
        return None;
    }
    match a.kind {
        AnswerKind::Calculation => None,
        AnswerKind::Currency => Some(format!("{} {} to {}", a.source, a.result_label, a.source_label)),
        AnswerKind::Translation if a.result.is_empty() => None,
        AnswerKind::Translation => Some(format!("tr:{} {}", lang_code_of(&a.source_label)?, a.result)),
    }
}

pub(super) fn answer_menu(item: &LauncherItem, a: &LauncherAnswer) -> MenuModel {
    let mut m = MenuModel::default();
    if let LauncherAction::CopyText(text) = &item.action {
        if !text.is_empty() && !a.pending {
            m.run("Copy result", Some("Enter"), &item.title, item.action.clone());
            let side = |value: &str, label: &str| match a.kind {
                AnswerKind::Currency => format!("{value} {label}"),
                _ => value.to_string(),
            };
            let pair = format!("{} = {}", side(&a.source, &a.source_label), side(&a.result, &a.result_label));
            m.run("Copy \"source = result\"", None, &item.title, LauncherAction::CopyText(pair));
        }
    }
    if let Some(query) = swapped_query(a) {
        m.separator();
        m.push("Swap", None, "\u{E8AB}", false, MenuCmd::Query(query));
    }
    m
}

/// The tray menu plus "Lock PC", for empty space.
pub(super) fn shell_menu(cfg: &Config) -> MenuModel {
    let mut m = MenuModel::default();
    let entries = tray::build_menu_entries_for(cfg);
    let exit_group = entries.iter().rposition(|e| matches!(e, MenuEntry::Separator));
    for (i, entry) in entries.into_iter().enumerate() {
        if Some(i) == exit_group {
            m.push("Lock PC", Some("Win+L"), power_ui::glyph(PowerAction::Lock), false, MenuCmd::LockPc);
        }
        match entry {
            MenuEntry::Separator => m.separator(),
            MenuEntry::Action { id, label, shortcut, icon, danger, .. } => {
                let glyph = icon.map(String::from).unwrap_or_default();
                let id = id.0 as usize;
                // Opening the launcher (or App Menu) from itself would do nothing.
                let cmd = match (tray::command(id), tray::extra_command(id)) {
                    (Some(TrayCommand::Launcher), _) | (_, Some(TrayExtra::AppMenu)) => continue,
                    (Some(c), _) => MenuCmd::Tray(c),
                    (None, Some(x)) => MenuCmd::TrayExtra(x),
                    (None, None) => continue,
                };
                m.push(label, shortcut.as_deref(), &glyph, danger, cmd);
            }
        }
    }
    m
}

