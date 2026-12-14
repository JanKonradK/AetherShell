//! Built-in `>` commands.

use aether_types::{Config, HubTab, LauncherAction, LauncherCategory, LauncherItem};

use crate::fuzzy::score_match;

/// A static built-in command definition.
pub struct BuiltinCommand {
    pub name: &'static str,
    /// Alternative names that resolve to the same command.
    pub aliases: &'static [&'static str],
    pub description: &'static str,
    /// Builds the action; receives the home folder for path-based commands.
    pub action: fn(home: &str) -> LauncherAction,
}

macro_rules! cmd {
    ($name:expr, $aliases:expr, $desc:expr, $action:expr) => {
        BuiltinCommand { name: $name, aliases: &$aliases, description: $desc, action: |_| $action }
    };
}

fn run(cmd: &str) -> LauncherAction {
    LauncherAction::RunCommand(cmd.to_string())
}

fn hub(tab: HubTab) -> LauncherAction {
    LauncherAction::OpenHub(tab)
}

fn terminal(admin: bool) -> LauncherAction {
    LauncherAction::OpenTerminal { terminal: None, cwd: None, admin }
}

/// All built-in commands (excluding the dynamic `kill`).
pub const COMMANDS: &[BuiltinCommand] = &[
    cmd!("lock", ["lock pc", "lock screen"], "Lock this PC", run("lock")),
    cmd!("sleep", [], "Put this PC to sleep", run("sleep")),
    cmd!("hibernate", [], "Hibernate this PC", run("hibernate")),
    cmd!("sign out", ["log off", "log out"], "Sign out of Windows", run("sign_out")),
    cmd!("restart", ["reboot"], "Restart this PC", run("restart")),
    cmd!("shutdown", ["shut down", "power off"], "Shut down this PC", run("shutdown")),
    cmd!("empty bin", [], "Empty the Recycle Bin", run("empty_bin")),
    cmd!("task manager", [], "Open Task Manager", run("taskmgr")),
    cmd!("sound", [], "Open sound settings", run("ms-settings:sound")),
    cmd!("display", [], "Open display settings", run("ms-settings:display")),
    cmd!("reload config", [], "Reload AetherShell config", LauncherAction::ReloadConfig),
    cmd!("open config", [], "Edit AetherShell config", LauncherAction::OpenConfig),
    cmd!("debloat", [], "Run the debloat routine", LauncherAction::RunDebloat),
    cmd!("theme", [], "Cycle the AetherShell theme", run("cycle_theme")),
    cmd!("metrics", [], "Open the Metrics hub", hub(HubTab::Metrics)),
    cmd!("ai", ["usage"], "Open the AI Usage hub", hub(HubTab::AiUsage)),
    cmd!("mixer", ["audio", "volume"], "Open the Audio hub", hub(HubTab::Audio)),
    cmd!("obs", ["capture"], "Open the OBS hub", hub(HubTab::Obs)),
    cmd!("gaming", ["games", "rtss", "fps"], "Open the Gaming hub", hub(HubTab::Gaming)),
    cmd!("settings", ["preferences", "customize", "bar", "aether settings", "open aethershell settings"], "Open AetherShell Settings", LauncherAction::OpenSettings),
    cmd!("manage widgets", ["widgets", "launcher widgets", "configure widgets"], "Configure Spotlight launcher widgets", LauncherAction::ManageWidgets),
    cmd!("schedule", ["dayforce", "calendar"], "Open the Schedule hub", hub(HubTab::Schedule)),
    cmd!("network", ["vpn", "devices", "localsend"], "Open the Network hub", hub(HubTab::Network)),
    cmd!("files", ["recent", "downloads"], "Open the Files hub", hub(HubTab::Files)),
    cmd!("captures", [], "Open the Captures hub", hub(HubTab::Captures)),
    cmd!("focus", [], "Open the Focus hub", hub(HubTab::Productivity)),
    cmd!("term", ["terminal"], "Open the preferred terminal", terminal(false)),
    cmd!("term admin", ["admin terminal"], "Open the preferred terminal as administrator", terminal(true)),
    BuiltinCommand {
        name: "file manager",
        aliases: &["explorer", "file explorer"],
        description: "Open the preferred file manager",
        action: |home| LauncherAction::OpenFileManager { manager: None, path: home.to_string() },
    },
    cmd!("save replay", [], "Save the OBS replay buffer", LauncherAction::ObsSaveReplay),
    cmd!("toggle replay", [], "Start or stop the OBS replay buffer", LauncherAction::ObsToggleReplay),
    cmd!("toggle record", [], "Start or stop OBS recording", LauncherAction::ObsToggleRecord),
    cmd!("input overlay", ["key overlay"], "Toggle the OBS input overlay", LauncherAction::ObsToggleOverlay),
    cmd!("launch obs", [], "Launch OBS Studio", LauncherAction::ObsLaunch(None)),
    cmd!("reindex files", ["rebuild file index", "refresh file index"], "Rebuild the native file index", LauncherAction::StartEverything),
    cmd!("open localsend", [], "Launch LocalSend", LauncherAction::LaunchLocalSend),
    cmd!("refresh ai", [], "Refresh AI usage", LauncherAction::RefreshAiUsage),
    cmd!("refresh calendar", [], "Refresh calendar feeds", LauncherAction::RefreshCalendars),
    cmd!("lens", ["circle", "ocr", "circle to search"], "Circle to Search & Screen OCR (Win+Alt+Q)", LauncherAction::LensCapture),
    cmd!("color", ["eyedropper", "pick color"], "Pick screen color (#RRGGBB)", LauncherAction::LensColorPick),
    cmd!("dock", ["toggle dock"], "Show or hide the App Dock", LauncherAction::ToggleDock),
    cmd!("win key", ["toggle win key", "start deck"], "Toggle bare Windows-key Start Deck replacement", LauncherAction::ToggleWinKey),
];

fn category(action: &LauncherAction) -> LauncherCategory {
    match action {
        LauncherAction::OpenHub(_) => LauncherCategory::Hub,
        LauncherAction::OpenTerminal { .. } => LauncherCategory::Terminal,
        LauncherAction::OpenSettings | LauncherAction::ManageWidgets => LauncherCategory::Settings,
        LauncherAction::LensCapture | LauncherAction::LensColorPick => LauncherCategory::Lens,
        LauncherAction::ObsSaveReplay
        | LauncherAction::ObsToggleReplay
        | LauncherAction::ObsToggleRecord
        | LauncherAction::ObsToggleOverlay
        | LauncherAction::ObsLaunch(_) => LauncherCategory::Obs,
        _ => LauncherCategory::Command,
    }
}

/// Fuzzy score that also rewards exact/prefix matches of multi-word names
/// (`score_match` drops the query's whitespace, so it never sees those).
pub(crate) fn name_score(query: &str, name: &str) -> Option<i32> {
    let score = score_match(query, name)?;
    if !query.contains(char::is_whitespace) {
        return Some(score);
    }
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    Some(if query == name {
        score + 1000
    } else if name.starts_with(&query) {
        score + 500
    } else {
        score
    })
}

/// Home folder: the user's profile, falling back to the system drive root.
pub fn default_home() -> String {
    dirs::home_dir().map_or_else(|| r"C:\".to_string(), |p| p.to_string_lossy().into_owned())
}

/// The configured `Home` favorite, or [`default_home`].
pub fn home_for(cfg: &Config) -> String {
    cfg.favorite_folders
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case("home") && !f.path.trim().is_empty())
        .map_or_else(default_home, |f| f.path.clone())
}

/// Returns command items matching `query`, using the default home folder.
///
/// With `explicit` (query began with `>`), an empty query lists everything and
/// `kill <name>` yields a dynamic kill item.
pub fn search(query: &str, explicit: bool) -> Vec<LauncherItem> {
    search_with_home(query, explicit, &default_home())
}

/// Same as [`search`] with an explicit folder for file-manager commands.
pub fn search_with_home(query: &str, explicit: bool, home: &str) -> Vec<LauncherItem> {
    let query = query.trim();
    let mut items = Vec::new();
    if let Some(target) = query.strip_prefix("kill ").map(str::trim).filter(|t| !t.is_empty()) {
        items.push(LauncherItem {
            title: format!("> kill {target}"),
            subtitle: format!("Terminate all '{target}' processes"),
            category: LauncherCategory::Command,
            score: 2000,
            action: run(&format!("kill:{target}")),
        });
    }
    if !explicit && query.len() < 2 {
        return items;
    }
    items.extend(COMMANDS.iter().filter_map(|c| {
        // Best-scoring name wins; ties keep the canonical name.
        let (score, name) = std::iter::once(c.name)
            .chain(c.aliases.iter().copied())
            .filter_map(|n| Some((name_score(query, n)?, n)))
            .reduce(|best, next| if next.0 > best.0 { next } else { best })?;
        // Implicit (no `>`) matches must be strong to avoid flooding app results.
        if !explicit && score < 100 {
            return None;
        }
        let action = (c.action)(home);
        // Rows with no effect on this machine are hidden (sleep / hibernate).
        if let LauncherAction::RunCommand(id) = &action {
            if crate::power_action_of(id).is_some_and(|a| !crate::power_available(a)) {
                return None;
            }
        }
        Some(LauncherItem {
            title: format!("> {name}"),
            subtitle: c.description.to_string(),
            category: category(&action),
            score: if explicit { score + 1000 } else { score },
            action,
        })
    }));
    items.extend(mode_items(query, explicit));
    items.sort_by_key(|i| std::cmp::Reverse(i.score));
    items
}

/// `RunCommand` ids starting with this replace the host's query with the rest (mode discovery).
pub const QUERY_PREFIX: &str = "aether:query:";

/// A launcher mode findable by name; choosing it types its prefix, which teaches the shortcut.
pub struct ModeCommand {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    /// Query prefix the mode is reached with (`>clip ` is the Tab clipboard view).
    pub prefix: &'static str,
    pub description: &'static str,
}

pub const MODES: &[ModeCommand] = &[
    ModeCommand {
        name: "Clipboard history",
        aliases: &["clipboard", "paste history", "copied"],
        prefix: ">clip ",
        description: "Everything you copied  ·  Tab",
    },
    ModeCommand { name: "Search files", aliases: &["find files", "file search"], prefix: "f ", description: "Files on this PC  ·  f" },
    ModeCommand { name: "Emoji", aliases: &["emoji picker", "emojis"], prefix: ":", description: "Pick an emoji  ·  :" },
    ModeCommand { name: "Snippets", aliases: &["snippet", "text snippets"], prefix: ";", description: "Saved text  ·  ;" },
    ModeCommand { name: "Calculator", aliases: &["calc", "math"], prefix: "=", description: "Calculate and convert  ·  =" },
    ModeCommand {
        name: "System settings",
        aliases: &["windows settings", "settings pages"],
        prefix: "#",
        description: "Windows settings pages  ·  #",
    },
];

/// Mode-discovery rows for `query` (all of them for an explicit empty query).
fn mode_items(query: &str, explicit: bool) -> Vec<LauncherItem> {
    if !explicit && query.len() < 2 {
        return Vec::new();
    }
    let lower = query.to_lowercase();
    MODES
        .iter()
        .filter_map(|m| {
            let score = std::iter::once(m.name)
                .chain(m.aliases.iter().copied())
                .filter_map(|n| name_score(&lower, &n.to_lowercase()))
                .max()?;
            if !explicit && score < 100 {
                return None;
            }
            Some(LauncherItem {
                title: m.name.to_string(),
                subtitle: m.description.to_string(),
                category: LauncherCategory::Command,
                // Below a command of equal strength, so `> settings` still opens Settings first.
                score: if explicit { score + 999 } else { score - 1 },
                action: run(&format!("{QUERY_PREFIX}{}", m.prefix)),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_empty_lists_all() {
        assert_eq!(search("", true).len(), COMMANDS.len() + MODES.len());
    }

    #[test]
    fn modes_are_searchable_and_insert_their_prefix() {
        for (query, prefix) in [
            ("clipboard history", ">clip "),
            ("search files", "f "),
            ("emoji", ":"),
            ("snippets", ";"),
            ("calculator", "="),
            ("system settings", "#"),
        ] {
            let items = search(query, false);
            let hit = items.iter().find(|i| i.title.eq_ignore_ascii_case(query)).unwrap_or_else(|| panic!("{query}"));
            assert_eq!(hit.action, LauncherAction::RunCommand(format!("{QUERY_PREFIX}{prefix}")));
            assert!(!hit.title.starts_with('>'));
        }
    }

    #[test]
    fn power_commands_cover_every_action_and_no_personal_names() {
        for id in ["lock", "sleep", "hibernate", "sign_out", "restart", "shutdown"] {
            assert!(COMMANDS.iter().any(|c| (c.action)("") == LauncherAction::RunCommand(id.into())), "{id}");
        }
        assert!(COMMANDS.iter().all(|c| !c.name.contains("pilot")));
    }

    #[test]
    fn finds_lock_first() {
        let items = search("lock", true);
        assert_eq!(items[0].action, LauncherAction::RunCommand("lock".into()));
    }

    #[test]
    fn hub_commands_map_to_hubs() {
        let items = search("focus", true);
        assert_eq!(items[0].action, LauncherAction::OpenHub(HubTab::Productivity));
        assert_eq!(items[0].category, LauncherCategory::Hub);
    }

    #[test]
    fn kill_is_dynamic() {
        let items = search("kill chrome", true);
        assert_eq!(items[0].action, LauncherAction::RunCommand("kill:chrome".into()));
    }

    #[test]
    fn implicit_requires_strong_match() {
        assert!(search("st", false).iter().all(|i| i.score >= 100));
        assert!(!search("shutdown", false).is_empty());
    }

    #[test]
    fn new_commands_map_to_actions() {
        use LauncherAction as A;
        use LauncherCategory as C;
        let cases: &[(&str, A, C)] = &[
            ("ai", A::OpenHub(HubTab::AiUsage), C::Hub),
            ("usage", A::OpenHub(HubTab::AiUsage), C::Hub),
            ("mixer", A::OpenHub(HubTab::Audio), C::Hub),
            ("audio", A::OpenHub(HubTab::Audio), C::Hub),
            ("volume", A::OpenHub(HubTab::Audio), C::Hub),
            ("obs", A::OpenHub(HubTab::Obs), C::Hub),
            ("gaming", A::OpenHub(HubTab::Gaming), C::Hub),
            ("schedule", A::OpenHub(HubTab::Schedule), C::Hub),
            ("dayforce", A::OpenHub(HubTab::Schedule), C::Hub),
            ("calendar", A::OpenHub(HubTab::Schedule), C::Hub),
            ("network", A::OpenHub(HubTab::Network), C::Hub),
            ("vpn", A::OpenHub(HubTab::Network), C::Hub),
            ("devices", A::OpenHub(HubTab::Network), C::Hub),
            ("localsend", A::OpenHub(HubTab::Network), C::Hub),
            ("files", A::OpenHub(HubTab::Files), C::Hub),
            ("recent", A::OpenHub(HubTab::Files), C::Hub),
            ("downloads", A::OpenHub(HubTab::Files), C::Hub),
            ("captures", A::OpenHub(HubTab::Captures), C::Hub),
            ("metrics", A::OpenHub(HubTab::Metrics), C::Hub),
            ("focus", A::OpenHub(HubTab::Productivity), C::Hub),
            ("term", terminal(false), C::Terminal),
            ("terminal", terminal(false), C::Terminal),
            ("term admin", terminal(true), C::Terminal),
            ("admin terminal", terminal(true), C::Terminal),
            ("save replay", A::ObsSaveReplay, C::Obs),
            ("toggle replay", A::ObsToggleReplay, C::Obs),
            ("toggle record", A::ObsToggleRecord, C::Obs),
            ("input overlay", A::ObsToggleOverlay, C::Obs),
            ("key overlay", A::ObsToggleOverlay, C::Obs),
            ("launch obs", A::ObsLaunch(None), C::Obs),
            ("reindex files", A::StartEverything, C::Command),
            ("open localsend", A::LaunchLocalSend, C::Command),
            ("refresh ai", A::RefreshAiUsage, C::Command),
            ("refresh calendar", A::RefreshCalendars, C::Command),
            ("theme", run("cycle_theme"), C::Command),
            ("dock", A::ToggleDock, C::Command),
            ("toggle dock", A::ToggleDock, C::Command),
            ("settings", A::OpenSettings, C::Settings),
            ("aether settings", A::OpenSettings, C::Settings),
        ];
        for (query, action, cat) in cases {
            for explicit in [true, false] {
                let items = search(query, explicit);
                assert_eq!(&items[0].action, action, "{query} explicit={explicit}");
                assert_eq!(items[0].category, *cat, "{query}");
                assert_eq!(items[0].title, format!("> {query}"));
            }
        }
    }

    #[test]
    fn file_manager_uses_home() {
        let mut cfg = Config::default();
        cfg.favorite_folders.retain(|f| f.name != "Home");
        assert_eq!(home_for(&cfg), default_home());
        cfg.favorite_folders.push(aether_types::FavoriteFolder { name: "home".into(), path: r"D:\Me".into() });
        for query in ["file manager", "explorer"] {
            let items = search_with_home(query, true, &home_for(&cfg));
            assert_eq!(items[0].action, LauncherAction::OpenFileManager { manager: None, path: r"D:\Me".into() });
        }
    }
}
