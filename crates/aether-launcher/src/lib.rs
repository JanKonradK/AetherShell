//! AetherShell launcher engine: calculator, apps, commands, hubs, files and clipboard history.

pub mod apps_folder;
pub mod calc;
pub mod clipboard;
pub mod commands;
pub mod extras;
pub mod fuzzy;
pub mod fx;
pub mod indexer;
pub mod system_settings;
pub mod translate;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub use aether_types::{AnswerKind, LauncherAction, LauncherAnswer, LauncherCategory, LauncherItem};
pub use calc::evaluate;
pub use clipboard::{copy_text, ClipboardStore};
pub use extras::{actions_for, parse_mode, web_mode, QueryMode};
pub use fuzzy::score_match;
pub use indexer::AppEntry;

use aether_types::{Config, DiscoveredGame, EverythingResult, GameLauncher, GamingConfig, PowerAction, PowerCaps};

/// Maximum results returned by [`LauncherEngine::search`].
pub const MAX_RESULTS: usize = 12;

/// Result cap for the dedicated `f ` / `/` file search.
const FILE_SEARCH_RESULTS: u32 = 12;
/// Result cap for file hits blended into a regular search.
const BLENDED_RESULTS: u32 = 8;
/// Rows always left to file / folder hits when apps, games, commands and settings would fill
/// the list (they still rank below those rows).
const FILE_SHARE: usize = 4;
/// Minimum query length before the native file index is blended into general search.
const MIN_FILE_QUERY: usize = 2;
/// Minimum query length before paths and the native file index are blended into general search.
const MIN_DEEP_QUERY: usize = 3;
/// Top score of blended file hits: below implicit commands (>= 100) and substring app hits (>= 200),
/// above scattered fuzzy app matches.
const BLENDED_SCORE: i32 = 90;
/// Score of a favorite matched only through its path.
const FAVORITE_PATH_SCORE: i32 = 95;

/// An app list older than this is rescanned when the App Menu opens.
pub const RESCAN_AFTER: Duration = Duration::from_secs(60);
/// A Start Menu change is picked up once the last scan is at least this old (debounce).
const RESCAN_DEBOUNCE: Duration = Duration::from_secs(2);
/// `#<query>` searches Windows settings pages only.
pub const SETTINGS_PREFIX: char = '#';

/// Native file-index query function: `(query, max_results)`.
pub type FileQuery<'a> = &'a dyn Fn(&str, u32) -> Vec<EverythingResult>;

/// Stateful launcher backend owned by the UI thread.
pub struct LauncherEngine {
    apps: Vec<AppEntry>,
    frecency: HashMap<String, u32>,
    /// Unix seconds of each app's last launch (normalized name key).
    last_used: HashMap<String, u64>,
    /// When `apps` was scanned and the Start Menu stamp it saw.
    scanned_at: Instant,
    menu_stamp: u64,
    /// Bumped by every rescan, so hosts can tell a new catalog from an old one.
    generation: u64,
    clipboard: ClipboardStore,
    games: Vec<DiscoveredGame>,
    /// Currency rates; the keystroke path never performs I/O.
    fx: fx::FxTable,
}

impl Default for LauncherEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl LauncherEngine {
    /// Loads frecency and performs an initial app scan.
    pub fn new() -> Self {
        let records = indexer::load_frecency_records();
        let mut engine = Self {
            apps: Vec::new(),
            frecency: records.iter().map(|(k, r)| (k.clone(), r.uses)).collect(),
            last_used: records.iter().filter_map(|(k, r)| Some((k.clone(), r.last_used?))).collect(),
            scanned_at: Instant::now(),
            menu_stamp: 0,
            generation: 0,
            clipboard: ClipboardStore::new(),
            games: Vec::new(),
            fx: fx::FxTable::load_cached_or_baseline(),
        };
        engine.refresh_apps();
        engine
    }

    /// Rescans app locations.
    pub fn refresh_apps(&mut self) {
        let stamp = start_menu_stamp();
        self.apps = indexer::scan_apps(&self.frecency);
        self.scanned_at = Instant::now();
        self.menu_stamp = stamp;
        self.generation += 1;
    }

    /// The app list is stale: older than [`RESCAN_AFTER`], or the Start Menu changed since.
    pub fn needs_rescan(&self, now: Instant) -> bool {
        rescan_due(now.saturating_duration_since(self.scanned_at), self.menu_stamp, start_menu_stamp())
    }

    /// Installed apps (Start Menu shortcuts, Registry App Paths / Uninstall, Program dirs,
    /// `shell:AppsFolder`, plus discovered games) for the App Menu: A–Z plus launch history.
    pub fn catalog(&self) -> AppsCatalog {
        catalog_from_with_games(&self.apps, &self.games, &self.frecency, &self.last_used, self.generation)
    }

    /// Top apps sorted by genuine frecency (`uses` + recency), uncapped by `MAX_RESULTS` so
    /// Start Deck can filter out pinned apps and setup noise without running out of Most Used apps.
    pub fn top_apps(&self, limit: usize) -> Vec<LauncherItem> {
        let mut items = self.app_items("");
        items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())));
        items.truncate(limit);
        items
    }

    /// Records usage of an app by path, exe filename, display name, or alias (used for Dock
    /// launches, game launches, and throttled foreground activations so Most Used Apps is accurate).
    pub fn record_use(&mut self, ident: &str, weight: u32) -> bool {
        let raw = ident.trim().trim_matches('"');
        if raw.is_empty() || weight == 0 {
            return false;
        }
        let lower = raw.to_ascii_lowercase();
        let base = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
        let stem = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".lnk")).unwrap_or(base);
        let found = self.apps.iter_mut().find(|a| {
            a.path.eq_ignore_ascii_case(raw)
                || a.subtitle.eq_ignore_ascii_case(raw)
                || (!a.exe_name.is_empty() && a.exe_name == base)
                || indexer::normalize(&a.name) == lower
                || (!stem.is_empty() && indexer::normalize(&a.name) == stem)
                || a.aliases.iter().any(|al| al == base || al == &lower)
        });
        let key = match found {
            Some(app) => {
                app.uses = app.uses.saturating_add(weight);
                let key = indexer::normalize(&app.name);
                self.frecency.insert(key.clone(), app.uses);
                key
            }
            None => {
                // Also track discovered games by name/exe so Most Used includes games.
                let game_name = self.games.iter().find(|g| {
                    g.name.eq_ignore_ascii_case(raw)
                        || (!g.exe_name.is_empty() && g.exe_name.eq_ignore_ascii_case(base))
                        || g.launch_uri.eq_ignore_ascii_case(raw)
                }).map(|g| indexer::normalize(&g.name));
                let Some(key) = game_name else { return false };
                let next = self.frecency.get(&key).copied().unwrap_or(0).saturating_add(weight);
                self.frecency.insert(key.clone(), next);
                key
            }
        };
        self.last_used.insert(key, unix_now());
        let _ = indexer::save_frecency(&self.frecency);
        true
    }

    /// Every installed app, A–Z (installers and uninstallers left out).
    pub fn all_apps_az(&self) -> Vec<CatalogApp> {
        self.catalog().apps
    }

    /// Most recently launched apps first, at most `limit`.
    pub fn recent_apps(&self, limit: usize) -> Vec<CatalogApp> {
        self.catalog().recent_apps(limit).into_iter().cloned().collect()
    }

    /// Replaces the games offered by search.
    pub fn set_games(&mut self, games: Vec<DiscoveredGame>) {
        self.games = games;
    }

    /// Replaces the currency rate table (host-fetched, already validated).
    pub fn set_fx(&mut self, table: fx::FxTable) {
        self.fx = table;
    }

    /// Current currency rate table (for refresh-age checks).
    pub fn fx(&self) -> &fx::FxTable {
        &self.fx
    }

    /// Clipboard history, for unified (rich) entries.
    pub fn clipboard(&self) -> &ClipboardStore {
        &self.clipboard
    }

    /// Mutable clipboard history, for image/file capture and limits.
    pub fn clipboard_mut(&mut self) -> &mut ClipboardStore {
        &mut self.clipboard
    }

    pub fn poll_clipboard(&mut self) -> bool {
        self.clipboard.poll()
    }

    pub fn push_clipboard_checked(
        &mut self,
        text: String,
        meta: &clipboard::ClipboardPrivacyMeta,
    ) -> bool {
        self.clipboard.push_checked(text, meta, Instant::now())
    }

    pub fn on_clipboard_cleared(&mut self) -> bool {
        self.clipboard.on_clipboard_cleared(Instant::now())
    }

    pub fn clipboard_entries(&self) -> &[String] {
        self.clipboard.entries()
    }

    /// Ranked results for `query` with live config context (native file index / favorites), capped at [`MAX_RESULTS`].
    ///
    /// `f <query>` or `/<query>` searches files only, through AetherShell's native file index.
    pub fn search_with_config(&self, query: &str, cfg: &Config) -> Vec<LauncherItem> {
        self.search_full(query, cfg).0
    }

    /// [`Self::search_with_config`] plus the inline answer card (calculation, currency, or a
    /// pending translation the host completes) that mirrors `items[0]`.
    pub fn search_full(&self, query: &str, cfg: &Config) -> (Vec<LauncherItem>, Option<LauncherAnswer>) {
        // The handle answers from a bounded direct scan of the user folders until the index is up.
        let index = aether_files::global_index();
        let query_native = |q: &str, max: u32| -> Vec<EverythingResult> {
            index.query(q, max as usize).into_iter().map(Into::into).collect()
        };
        self.search_full_with_files(query, cfg, Some(&query_native as FileQuery))
    }

    /// [`Self::search_full`] with a caller-supplied lock-free file backend (`None` while warming up).
    pub fn search_full_with_files(
        &self,
        query: &str,
        cfg: &Config,
        files: Option<FileQuery>,
    ) -> (Vec<LauncherItem>, Option<LauncherAnswer>) {
        let items = self.search_deep(query, cfg, files);
        let query = query.trim();
        let answer = if is_prefixed(query) { None } else { self.answer_items(query, cfg).1 };
        (items, answer)
    }

    /// Answer card + extra rows: calculator (row comes from [`Self::collect`]), else currency,
    /// else explicit-prefix translation. Each web kind honours its `launcher_web` toggle.
    fn answer_items(&self, query: &str, cfg: &Config) -> (Vec<LauncherItem>, Option<LauncherAnswer>) {
        if let Some(c) = calc::evaluate(query) {
            let answer = LauncherAnswer {
                kind: AnswerKind::Calculation,
                source: c.expression,
                source_label: String::new(),
                result: c.display,
                result_label: String::new(),
                note: String::new(),
                pending: false,
                stale: false,
            };
            return (Vec::new(), Some(answer));
        }
        let web = &cfg.launcher_web;
        if web.fx_enabled {
            let now = chrono::Utc::now().timestamp();
            if let Some((item, answer)) = fx::answer(query, &self.fx, &web.fx_default_target, now) {
                return (vec![item], Some(answer));
            }
        }
        if web.translate_enabled {
            if let Some(req) = translate::parse(query, &web.translate_default_target) {
                let rows = vec![translate::pending_item(&req), translate::open_item(&req)];
                return (rows, Some(translate::answer(&req, None)));
            }
        }
        (Vec::new(), None)
    }

    /// [`Self::search_with_config`] with an injectable file backend; `None` means the native index is warming up.
    fn search_deep(&self, query: &str, cfg: &Config, files: Option<FileQuery>) -> Vec<LauncherItem> {
        let query = query.trim();
        if let Some(rest) = query.strip_prefix(':') {
            return truncate(extras::emoji_items(rest));
        }
        if let Some(rest) = query.strip_prefix('@') {
            return truncate(extras::quicklink_items(rest, cfg));
        }
        if let Some(rest) = query.strip_prefix(';') {
            return truncate(extras::snippet_items(rest, cfg));
        }
        if let Some(rest) = query.strip_prefix(SETTINGS_PREFIX) {
            return truncate(system_settings::search_or_quick(rest));
        }
        if let Some(rest) = file_query(query) {
            let Some(find) = files else { return vec![indexing_files_item()] };
            return truncate(find(rest, FILE_SEARCH_RESULTS).into_iter().map(|r| file_item(r, 1000)).collect());
        }

        let home = commands::home_for(cfg);
        if query.starts_with('>') {
            return self.search_base(query, &home);
        }

        let mut items = self.collect_with_cfg(query, &home, Some(cfg));
        items.extend(self.answer_items(query, cfg).0);
        items.extend(favorite_items(query, cfg));
        // Direct `.exe` / executable path resolver: typing `foo.exe` or `C:\path\to\app.exe`
        // ALWAYS surfaces the executable if it exists on disk, in App Paths, or on PATH.
        if let Some(direct) = indexer::resolve_direct_exe(query) {
            let dup = items.iter().any(|i| match &i.action {
                LauncherAction::LaunchApp { path, .. } => {
                    same_path(path, &direct.path)
                        || (!direct.exe_name.is_empty()
                            && path.to_ascii_lowercase().ends_with(&direct.exe_name))
                }
                _ => false,
            });
            if !dup {
                items.push(LauncherItem {
                    title: direct.name,
                    subtitle: direct.subtitle,
                    category: LauncherCategory::App,
                    score: class_score(3, false) + 1250,
                    action: LauncherAction::LaunchApp { path: direct.path, args: None },
                });
            }
        }
        if query.chars().count() >= MIN_FILE_QUERY {
            if let Some(find) = files {
                let hits: Vec<_> = find(query, BLENDED_RESULTS)
                    .into_iter()
                    .filter(|r| !cfg.favorite_folders.iter().any(|f| same_path(&f.path, &r.full_path)))
                    .enumerate()
                    .map(|(i, r)| file_item(r, BLENDED_SCORE - i as i32))
                    .collect();
                items.extend(hits);
            }
        }
        with_file_share(items)
    }

    /// Ranked results for `query` without file or favorite lookups, capped at [`MAX_RESULTS`].
    pub fn search(&self, query: &str) -> Vec<LauncherItem> {
        self.search_base(query.trim(), &commands::default_home())
    }

    fn search_base(&self, query: &str, home: &str) -> Vec<LauncherItem> {
        if let Some(rest) = query.strip_prefix('>') {
            let rest = rest.trim();
            if let Some(filter) = rest.strip_prefix("clip").filter(|r| r.is_empty() || r.starts_with(' ')) {
                return self.clipboard_items(filter.trim());
            }
            return truncate(commands::search_with_home(rest, true, home));
        }
        rank(self.collect(query, home))
    }

    /// Unranked calculator, command, setting, app and game hits.
    fn collect(&self, query: &str, home: &str) -> Vec<LauncherItem> {
        self.collect_with_cfg(query, home, None)
    }

    fn collect_with_cfg(&self, query: &str, home: &str, cfg: Option<&Config>) -> Vec<LauncherItem> {
        let mut items = Vec::new();
        if let Some(calc) = calc::evaluate(query) {
            items.push(LauncherItem {
                title: format!("= {}", calc.display),
                subtitle: format!("{}  ·  Enter to copy", calc.expression),
                category: LauncherCategory::Calculator,
                score: i32::MAX,
                action: LauncherAction::CopyText(calc.copy_value),
            });
        }
        let settings = system_settings::search(query);
        // `sound` / `display` exist both as built-in commands and as catalog pages; keep the page.
        items.extend(commands::search_with_home(query, false, home).into_iter().filter(|c| {
            let LauncherAction::RunCommand(target) = &c.action else { return true };
            !settings.iter().any(|s| matches!(&s.action, LauncherAction::OpenSystemSetting(uri) if uri == target))
        }));
        items.extend(settings);
        let default_gaming = aether_types::GamingConfig::default();
        let gaming = cfg.map_or(&default_gaming, |c| &c.gaming);
        let mut games = self.game_items(query, gaming);
        // "wuwa launcher" and "wuwa update" ask for the launcher of a game.
        let asked = if games.is_empty() { launcher_query(query) } else { None };
        if let Some(name) = asked {
            games = self.game_items(name, gaming);
        }
        items.extend(games.iter().max_by_key(|(i, _)| i.score).and_then(|(i, g)| other_start_item(i, g, gaming, asked.is_some())));
        // A Start Menu / App Paths / Uninstall row for a matched game (its launcher, its exe, or a
        // shortcut into its folder) collapses into the game's direct-launch row.
        items.extend(self.app_items(query).into_iter().filter(|a| !games.iter().any(|(_, g)| app_duplicates_game(a, g))));
        items.extend(games.into_iter().map(|(item, _)| item));
        items
    }

    /// Matched games with their direct-launch rows. A game outranks every app of the same match
    /// class (see [`match_class`]), and its frecency orders it among other games.
    fn game_items<'g>(&'g self, query: &str, gaming: &aether_types::GamingConfig) -> Vec<(LauncherItem, &'g DiscoveredGame)> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let q_lower = q.to_ascii_lowercase();
        let q_no_exe = q_lower.strip_suffix(".exe").map(str::trim).filter(|s| !s.is_empty());
        let now = unix_now();
        self.games
            .iter()
            .filter_map(|game| {
                let mut best = score_match(q, &game.name);
                if let Some(q2) = q_no_exe {
                    best = best.max(score_match(q2, &game.name).map(|s| s + 50));
                }
                let exe_l = game.exe_name.to_ascii_lowercase();
                let stem = exe_l.strip_suffix(".exe").unwrap_or(&exe_l);
                if !exe_l.is_empty() {
                    if exe_l == q_lower {
                        best = best.max(Some(1200));
                    } else if let Some(s) = score_match(q, &exe_l) {
                        best = best.max(Some(s));
                    }
                    best = best.max(score_match(q, stem));
                }
                let aliases = game_aliases(&game.name);
                if aliases.iter().any(|a| *a == alnum(q)) {
                    best = best.max(Some(1100));
                }
                let fuzzy = best?;
                let class = match_class(q, &game.name).max(match_class(q, stem)).max(
                    if aliases.iter().any(|a| *a == alnum(q)) { 3 } else { 0 },
                );
                let (target, direct) = game_target(game, Some(&gaming.direct_launch_overrides))?;
                let key = indexer::normalize(&game.name);
                let uses = self.frecency.get(&key).copied().unwrap_or(0);
                let recency = self.last_used.get(&key).map_or(0, |&t| recency_bonus(now, t));
                Some((
                    LauncherItem {
                        title: game.name.clone(),
                        subtitle: game_subtitle(game, direct, gaming),
                        category: LauncherCategory::Game,
                        score: class_score(class, true) + fuzzy + frecency_bonus(uses) + recency / 2,
                        action: LauncherAction::LaunchGame(target),
                    },
                    game,
                ))
            })
            .collect()
    }

    fn app_items(&self, query: &str) -> Vec<LauncherItem> {
        let q_trim = query.trim();
        let q_lower = q_trim.to_ascii_lowercase();
        let q_no_exe = q_lower.strip_suffix(".exe").map(str::trim).filter(|s| !s.is_empty());
        let now = unix_now();
        self.apps
            .iter()
            .filter_map(|app| {
                let key = indexer::normalize(&app.name);
                let recency = self.last_used.get(&key).copied().map_or(0, |t| recency_bonus(now, t));
                if q_trim.is_empty() {
                    return Some(LauncherItem {
                        title: app.name.clone(),
                        subtitle: app.subtitle.clone(),
                        category: LauncherCategory::App,
                        score: frecency_bonus(app.uses) + recency,
                        action: LauncherAction::LaunchApp { path: app.path.clone(), args: None },
                    });
                }
                let mut best = score_match(q_trim, &app.name);
                // Match against exact / fuzzy `.exe` filename and its stem.
                if !app.exe_name.is_empty() {
                    if app.exe_name == q_lower {
                        best = best.max(Some(1200));
                    } else if let Some(s) = score_match(q_trim, &app.exe_name) {
                        best = best.max(Some(s));
                    }
                    if let Some(stem) = app.exe_name.strip_suffix(".exe") {
                        if stem == q_lower {
                            best = best.max(Some(1100));
                        } else if let Some(s) = score_match(q_trim, stem) {
                            best = best.max(Some(s));
                        }
                    }
                }
                // Match `.exe`-stripped query against app name (e.g. `discord.exe` -> `Discord`).
                if let Some(q2) = q_no_exe {
                    if indexer::normalize(&app.name) == q2 {
                        best = best.max(Some(1150));
                    } else if let Some(s) = score_match(q2, &app.name) {
                        best = best.max(Some(s));
                    }
                }
                // Match against registered aliases (`wt.exe`, `vscode`, `chrome.exe`, etc.).
                for alias in &app.aliases {
                    if alias == &q_lower {
                        best = best.max(Some(1180));
                    } else if let Some(s) = score_match(q_trim, alias) {
                        best = best.max(Some(s));
                    } else if let Some(q2) = q_no_exe {
                        if alias == q2 {
                            best = best.max(Some(1120));
                        }
                    }
                }
                let fuzzy = best?;
                let q_class = q_no_exe.unwrap_or(q_trim);
                let stem = app.exe_name.strip_suffix(".exe").unwrap_or(&app.exe_name);
                let class = match_class(q_class, &app.name)
                    .max(if stem.is_empty() { 0 } else { match_class(q_class, stem) })
                    .max(app.aliases.iter().map(|a| match_class(q_class, a)).max().unwrap_or(0));
                Some(LauncherItem {
                    title: app.name.clone(),
                    subtitle: app.subtitle.clone(),
                    category: LauncherCategory::App,
                    score: class_score(class, false) + fuzzy + frecency_bonus(app.uses) + (recency / 2),
                    action: LauncherAction::LaunchApp { path: app.path.clone(), args: None },
                })
            })
            .collect()
    }

    fn clipboard_items(&self, filter: &str) -> Vec<LauncherItem> {
        let mut items: Vec<_> = self
            .clipboard
            .entries()
            .iter()
            .enumerate()
            .filter_map(|(i, text)| {
                let score = score_match(filter, text)? - i as i32;
                let preview: String = text.lines().next().unwrap_or("").chars().take(80).collect();
                Some(LauncherItem {
                    title: preview,
                    subtitle: format!("{} chars  ·  Enter to copy", text.chars().count()),
                    category: LauncherCategory::Clipboard,
                    score,
                    action: LauncherAction::CopyText(text.clone()),
                })
            })
            .collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.score));
        truncate(items)
    }

    /// Performs `action` with default settings. Prefer [`Self::execute_with_config`].
    pub fn execute(&mut self, action: &LauncherAction) -> Result<String, String> {
        self.execute_with_config(action, &Config::default())
    }

    /// Performs `action` using the configured terminal, file manager and tool paths,
    /// returning a status message for the UI.
    ///
    /// Host- and worker-owned actions (hubs, config reload, debloat, theme, OBS, VPN, refreshes,
    /// audio routing) are only acknowledged here; the host performs them.
    pub fn execute_with_config(&mut self, action: &LauncherAction, cfg: &Config) -> Result<String, String> {
        match action {
            LauncherAction::CopyText(text) => copy_text(text).map(|_| "Copied to clipboard".into()),
            LauncherAction::LaunchApp { path, args } => {
                shell_open(path, args.as_deref())?;
                self.record_launch(path);
                Ok(format!("Opened {}", display_name(path)))
            }
            LauncherAction::RunCommand(cmd) => run_builtin(cmd),
            LauncherAction::KillProcess(pid) => {
                spawn("taskkill", &["/F", "/PID", &pid.to_string()]).map(|_| format!("Killed PID {pid}"))
            }
            LauncherAction::OpenHub(tab) => Ok(format!("Opening {} hub", tab.label())),
            LauncherAction::ReloadConfig => Ok("Reloading config".into()),
            LauncherAction::OpenConfig => {
                let dir = Config::app_dir();
                let file = aether_config::active_config_path();
                let target = if file.exists() { file } else { dir };
                shell_open(&target.display().to_string(), None).map(|_| "Opened config".into())
            }
            LauncherAction::RunDebloat => Ok("Starting debloat".into()),
            LauncherAction::OpenPath(path) => shell_open(path, None).map(|_| format!("Opened {path}")),
            LauncherAction::RevealPath(path) => {
                aether_files::open_in_file_manager(&cfg.preferred_file_manager, path, true)
                    .map(|_| format!("Revealed {path}"))
            }
            LauncherAction::OpenTerminal { terminal, cwd, admin } => {
                let terminal = terminal.as_deref().unwrap_or(&cfg.preferred_terminal);
                aether_files::open_terminal(terminal, cwd.as_deref(), *admin)
                    .map(|_| if *admin { "Opened admin terminal".into() } else { "Opened terminal".into() })
            }
            LauncherAction::OpenFileManager { manager, path } => {
                let manager = manager.as_deref().unwrap_or(&cfg.preferred_file_manager);
                aether_files::open_in_file_manager(manager, path, false).map(|_| format!("Opened {path}"))
            }
            LauncherAction::StartEverything => {
                aether_files::global_index().request_rescan();
                Ok("Rebuilding native file index".into())
            }
            LauncherAction::LaunchLocalSend => {
                shell_open(&cfg.localsend_exe, None).map(|_| "Launched LocalSend".into())
            }
            LauncherAction::VpnToggle(name) => Ok(format!("Toggling VPN {name}")),
            LauncherAction::RefreshAiUsage => Ok("Refreshing AI usage".into()),
            LauncherAction::SwitchAudioOutput(_) => Ok("Switching audio output".into()),
            LauncherAction::OpenUrl(url) => shell_open(url, None).map(|_| format!("Opened {url}")),
            LauncherAction::LaunchAppAdmin { path } => {
                run_as_admin(path)?;
                self.record_launch(path);
                Ok(format!("Launched {} as administrator", display_name(path)))
            }
            LauncherAction::LensCapture => launch_lens(&["--lens"]),
            LauncherAction::LensColorPick => launch_lens(&["--pick"]),
            LauncherAction::OpenSystemSetting(uri) => {
                let (target, args) = system_settings::resolve_target(uri)
                    .ok_or_else(|| format!("Not a Windows settings target: {uri}"))?;
                shell_open(&target, args.as_deref()).map(|_| format!("Opened {uri}"))
            }
            LauncherAction::LaunchGame(target) => shell_open(target, None).map(|_| format!("Launching {target}")),
            LauncherAction::ToggleWinKey => Ok("Toggling Windows-key Start Deck".into()),
            _ => Ok("Handled by host".into()),
        }
    }

    /// Bumps frecency for the app at `path` and persists it.
    fn record_launch(&mut self, path: &str) {
        let Some(app) = self.apps.iter_mut().find(|a| a.path.eq_ignore_ascii_case(path)) else { return };
        app.uses += 1;
        let key = indexer::normalize(&app.name);
        self.frecency.insert(key.clone(), app.uses);
        self.last_used.insert(key, unix_now());
        let _ = indexer::save_frecency(&self.frecency);
    }
}

/// What `LaunchGame` opens: `(target, is_direct_exe)` honoring `prefer_direct_exe` and per-game
/// user overrides so games skip their storefront launcher whenever supported.
fn game_target(game: &DiscoveredGame, overrides: Option<&HashMap<String, bool>>) -> Option<(String, bool)> {
    let want_direct = overrides.and_then(|m| m.get(&game.id).copied()).unwrap_or(game.prefer_direct_exe);
    if want_direct && !game.exe_path.trim().is_empty() {
        return Some((game.exe_path.clone(), true));
    }
    if !game.launch_uri.trim().is_empty() {
        let is_uri = game.launch_uri.contains("://") || game.launch_uri.to_ascii_lowercase().starts_with("shell:");
        // A game with a launcher of its own opens that one instead.
        return Some((game.launch_uri.clone(), !is_uri && game.launcher_exe.is_empty()));
    }
    if !game.exe_path.trim().is_empty() {
        return Some((game.exe_path.clone(), game.launcher_exe.is_empty()));
    }
    if game.install_dir.is_empty() || game.exe_name.is_empty() {
        return None;
    }
    let exe = Path::new(&game.install_dir).join(&game.exe_name);
    Some((exe.to_string_lossy().into_owned(), true))
}

/// Logarithmic-ish bonus so heavy use helps without drowning fuzzy relevance.
fn frecency_bonus(uses: u32) -> i32 {
    (uses.min(50) as i32) * 8
}

/// Mild recency decay bonus for empty-query Most Used ordering.
fn recency_bonus(now: u64, last_used: u64) -> i32 {
    let age = now.saturating_sub(last_used);
    match age {
        0..3_600 => 48,        // last hour
        3_600..86_400 => 32,   // last day
        86_400..604_800 => 18, // last week
        604_800..2_592_000 => 8,
        _ => 2,
    }
}

fn truncate(mut items: Vec<LauncherItem>) -> Vec<LauncherItem> {
    items.truncate(MAX_RESULTS);
    items
}

/// Score band per match class for apps and games ([`match_class`]); a game sits half a band above
/// apps of the same class, so the game's direct-launch row beats its launcher and look-alike apps,
/// while an app that matches strictly better (e.g. exactly) still wins.
const CLASS_BAND: i32 = 100_000;
/// Commands / settings scoring at least this matched the query exactly (name or alias).
const EXACT_INTENT: i32 = 1000;

fn class_score(class: u8, game: bool) -> i32 {
    i32::from(class) * CLASS_BAND + if game { CLASS_BAND / 2 } else { 0 }
}

/// Lowercase letters and digits only.
fn alnum(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Initials of the words of `name` (`Neverness to Everness` -> `nte`).
fn initials(name: &str) -> String {
    name.split(|c: char| !c.is_alphanumeric()).filter_map(|w| w.chars().next()).flat_map(char::to_lowercase).collect()
}

/// How well `query` names `candidate`: 3 exact, 2 prefix / word initials, 1 contained, 0 fuzzy.
/// Punctuation, case and spacing are ignored.
pub fn match_class(query: &str, candidate: &str) -> u8 {
    let (q, c) = (alnum(query), alnum(candidate));
    if q.is_empty() || c.is_empty() {
        return 0;
    }
    if c == q {
        3
    } else if c.starts_with(&q) || (q.len() >= 2 && initials(candidate).starts_with(&q)) {
        2
    } else if q.len() >= 2 && c.contains(&q) {
        1
    } else {
        0
    }
}

/// Community short names of games (`wuwa`, `nte`, `hsr`, `zzz`), plus the title's initials.
fn game_aliases(name: &str) -> Vec<String> {
    const KNOWN: &[(&str, &str)] = &[
        ("wutheringwaves", "wuwa"),
        ("punishinggrayraven", "pgr"),
        ("genshinimpact", "gi"),
        ("arknightsendfield", "endfield"),
        ("leagueoflegends", "lol"),
    ];
    let key = alnum(name);
    let mut out: Vec<String> = KNOWN.iter().filter(|(k, _)| *k == key).map(|(_, a)| a.to_string()).collect();
    let init = initials(name);
    if init.len() >= 2 {
        out.push(init);
    }
    out
}

/// Status of a game row: store, whether it starts directly, and whether Windows will ask for admin.
fn game_subtitle(game: &DiscoveredGame, direct: bool, gaming: &aether_types::GamingConfig) -> String {
    use aether_types::GameElevation as E;
    let store = game.launcher.label();
    if !direct {
        let hint = if matches!(game.launcher_route(), Some(GameLauncher::Program(_))) { "Opens the launcher" } else { "Enter to play" };
        return format!("{store}  ·  {hint}");
    }
    match game.elevation(gaming) {
        E::Prompt => format!("{store}  ·  Direct launch  ·  {GAME_ADMIN_MARK}"),
        E::Task | E::RunAsInvoker => format!("{store}  ·  Direct launch  ·  No prompt"),
        E::Invoker => format!("{store}  ·  Direct launch"),
    }
}

/// The game named by a query that ends in "launcher" or "update".
fn launcher_query(query: &str) -> Option<&str> {
    let (name, last) = query.trim().rsplit_once(char::is_whitespace)?;
    let last = last.to_ascii_lowercase();
    (last.len() >= 3 && ["launcher", "updates"].iter().any(|w| w.starts_with(&last))).then(|| name.trim())
}

/// Second row of the best matching game: its launcher, or the game itself when Enter already
/// opens the launcher. `asked` puts it first. Steam games update through Steam, so they need none.
fn other_start_item(row: &LauncherItem, game: &DiscoveredGame, gaming: &GamingConfig, asked: bool) -> Option<LauncherItem> {
    let Some(GameLauncher::Program(_)) = game.launcher_route() else { return None };
    if !asked && row.score < class_score(2, true) {
        return None;
    }
    let store = game.launcher.label();
    let (title, subtitle, kind) = if game.starts_direct(gaming) {
        (format!("{} launcher", game.name), format!("{store}  ·  Updates the game"), GameCommand::Launcher)
    } else if game.can_start_direct() {
        (format!("{} without launcher", game.name), format!("{store}  ·  Starts the game directly"), GameCommand::Direct)
    } else {
        return None;
    };
    Some(LauncherItem {
        title,
        subtitle,
        category: LauncherCategory::Game,
        score: if asked { row.score + 1 } else { row.score - 1 },
        action: kind.action(game),
    })
}

/// Game commands carried by a [`LauncherAction::RunCommand`] and performed by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameCommand {
    /// Opens the launcher or store page once.
    Launcher,
    /// Starts the game itself once.
    Direct,
    /// Opening the game means its launcher from now on.
    AlwaysLauncher,
    /// Opening the game means the game itself from now on.
    AlwaysDirect,
}

/// Prefix of every game command, [`GAME_PROMPT_FREE_PREFIX`] included.
const GAME_PREFIX: &str = "aether:game-";

impl GameCommand {
    const ALL: [Self; 4] = [Self::Launcher, Self::Direct, Self::AlwaysLauncher, Self::AlwaysDirect];

    fn key(self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::Direct => "direct",
            Self::AlwaysLauncher => "always-launcher",
            Self::AlwaysDirect => "always-direct",
        }
    }

    /// `aether:game-<command>:<game id>|<file whose icon stands for it>`.
    pub fn action(self, game: &DiscoveredGame) -> LauncherAction {
        let icon = if self == Self::Launcher { &game.launcher_exe } else { &game.exe_path };
        LauncherAction::RunCommand(format!("{GAME_PREFIX}{}:{}|{icon}", self.key(), game.id))
    }

    /// Reads an [`Self::action`] command as `(command, game id, icon file)`.
    pub fn parse(cmd: &str) -> Option<(Self, &str, &str)> {
        let (key, rest) = cmd.strip_prefix(GAME_PREFIX)?.split_once(':')?;
        let (id, icon) = rest.split_once('|')?;
        Self::ALL.into_iter().find(|c| c.key() == key).map(|c| (c, id, icon))
    }
}

/// Menu row that starts `game` itself once.
pub fn direct_choice(game: &DiscoveredGame) -> (String, LauncherAction) {
    ("Start without launcher".into(), GameCommand::Direct.action(game))
}

/// Menu rows of a game besides its default start: the other way to open it, then the switch that
/// makes that way the default. The same in Spotlight, the App Menu and the Dock.
pub fn game_choices(game: &DiscoveredGame, gaming: &GamingConfig) -> Vec<(String, LauncherAction)> {
    let mut out = Vec::new();
    let add = |out: &mut Vec<_>, label: String, c: GameCommand| out.push((label, c.action(game)));
    let route = game.launcher_route();
    if game.starts_direct(gaming) {
        let store = game.launcher.label();
        let (once, always) = match route {
            Some(GameLauncher::Program(_)) => ("Open launcher".into(), "Always open launcher".into()),
            Some(GameLauncher::SteamPage(_)) => ("Open in Steam".into(), "Always start with Steam".into()),
            Some(GameLauncher::Store(_)) => (format!("Start with {store}"), format!("Always start with {store}")),
            None => return out,
        };
        add(&mut out, once, GameCommand::Launcher);
        add(&mut out, always, GameCommand::AlwaysLauncher);
        return out;
    }
    if let Some(GameLauncher::SteamPage(_)) = route {
        add(&mut out, "Open in Steam".into(), GameCommand::Launcher);
    }
    if game.can_start_direct() {
        out.push(direct_choice(game));
        add(&mut out, "Always start without launcher".into(), GameCommand::AlwaysDirect);
    }
    out
}

/// Subtitle marker of game rows whose direct launch needs a UAC prompt ([`actions_for`] offers
/// the opt-in prompt-free setup for them).
pub const GAME_ADMIN_MARK: &str = "Asks for admin";
/// `RunCommand` prefix handled by the shell: register the prompt-free task for the game at the
/// rest of the id (its `LaunchGame` target).
pub const GAME_PROMPT_FREE_PREFIX: &str = "aether:game-prompt-free:";

/// `item` (an app row) is a duplicate of `game`: same title, the game's exe or launcher, or a
/// shortcut into the game's install folder.
fn app_duplicates_game(item: &LauncherItem, game: &DiscoveredGame) -> bool {
    let LauncherAction::LaunchApp { path, .. } = &item.action else { return false };
    let (name, title) = (alnum(&game.name), alnum(&item.title));
    if !name.is_empty() && name == title {
        return true;
    }
    let related = !title.is_empty() && (name.contains(&title) || title.contains(&name));
    let inside = |p: &str| {
        let p = p.replace('/', "\\").to_lowercase();
        let dir = game.install_dir.replace('/', "\\").trim_end_matches('\\').to_lowercase();
        !dir.is_empty() && p.starts_with(&format!("{dir}\\"))
    };
    [path.as_str(), item.subtitle.as_str()].into_iter().filter(|p| !p.is_empty()).any(|p| {
        same_path(p, &game.exe_path) || inside(p) || (related && !game.launcher_exe.is_empty() && same_path(p, &game.launcher_exe))
    })
}

/// Ranking tier: answers (calculator / currency / explicit translation) > exact command or
/// setting names > apps and games > other commands, settings, folders > files and web rows.
fn tier(item: &LauncherItem) -> u8 {
    use LauncherCategory as C;
    if item.score >= i32::MAX - 1 {
        return 5;
    }
    match item.category {
        C::App | C::Game => 3,
        C::File => 0,
        _ if matches!(item.action, LauncherAction::OpenUrl(_)) => 0,
        C::Folder => 1,
        _ if item.score >= EXACT_INTENT => 4,
        _ => 1,
    }
}

fn rank(mut items: Vec<LauncherItem>) -> Vec<LauncherItem> {
    items.sort_by_key(|i| (std::cmp::Reverse(tier(i)), std::cmp::Reverse(i.score)));
    truncate(items)
}

/// [`rank`], but files never starve: when higher tiers fill the list, the lowest of them make
/// room for up to [`FILE_SHARE`] file / folder rows (which keep their place below).
fn with_file_share(items: Vec<LauncherItem>) -> Vec<LauncherItem> {
    let is_file = |i: &LauncherItem| matches!(i.category, LauncherCategory::File | LauncherCategory::Folder);
    let files = rank(items.iter().filter(|i| is_file(i)).cloned().collect());
    let mut top = rank(items);
    let have = top.iter().filter(|i| is_file(i)).count();
    let want = FILE_SHARE.min(files.len());
    if have >= want {
        return top;
    }
    let missing: Vec<LauncherItem> =
        files.into_iter().filter(|f| !top.iter().any(|t| t.action == f.action)).take(want - have).collect();
    let mut excess = (top.len() + missing.len()).saturating_sub(MAX_RESULTS);
    while excess > 0 {
        let Some(pos) = top.iter().rposition(|i| !is_file(i)) else { break };
        top.remove(pos);
        excess -= 1;
    }
    top.extend(missing);
    rank(top)
}

/// Extracts the search text of a dedicated file query: `f <query>` or `/<query>`.
/// `//server` style input is a path, not a file query.
fn file_query(query: &str) -> Option<&str> {
    let rest = match query.strip_prefix('/') {
        Some(rest) if rest.starts_with('/') => return None,
        Some(rest) => rest,
        None => query.strip_prefix("f ").or_else(|| query.strip_prefix("F "))?,
    };
    Some(rest.trim()).filter(|r| !r.is_empty())
}

/// Prefix modes that never produce an answer card.
fn is_prefixed(query: &str) -> bool {
    query.starts_with([':', '@', ';', '>', SETTINGS_PREFIX]) || file_query(query).is_some()
}

fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| p.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

fn folder_action(path: String) -> LauncherAction {
    LauncherAction::OpenFileManager { manager: None, path }
}

fn file_item(result: EverythingResult, score: i32) -> LauncherItem {
    let EverythingResult { name, path, full_path, is_dir, .. } = result;
    LauncherItem {
        // Drive roots have no name of their own.
        title: if name.is_empty() { full_path.clone() } else { name },
        subtitle: path,
        category: if is_dir { LauncherCategory::Folder } else { LauncherCategory::File },
        score,
        action: if is_dir { folder_action(full_path) } else { LauncherAction::OpenPath(full_path) },
    }
}

fn indexing_files_item() -> LauncherItem {
    LauncherItem {
        title: "Indexing files…".into(),
        subtitle: "Native file index is warming up  ·  Enter to refresh".into(),
        category: LauncherCategory::Command,
        score: 1000,
        action: LauncherAction::StartEverything,
    }
}

/// Favorites matching by name, or by path substring for longer queries.
fn favorite_items(query: &str, cfg: &Config) -> Vec<LauncherItem> {
    if query.is_empty() {
        return Vec::new();
    }
    let lower = query.to_lowercase();
    cfg.favorite_folders
        .iter()
        .filter_map(|f| {
            let by_path = (query.len() >= MIN_DEEP_QUERY && f.path.to_lowercase().contains(&lower))
                .then_some(FAVORITE_PATH_SCORE);
            let score = score_match(query, &f.name).max(by_path)?;
            Some(LauncherItem {
                title: f.name.clone(),
                subtitle: f.path.clone(),
                category: LauncherCategory::Folder,
                score,
                action: folder_action(f.path.clone()),
            })
        })
        .collect()
}

/// Opens a file, shortcut or URI through `ShellExecuteW`.
fn shell_open(target: &str, args: Option<&str>) -> Result<(), String> {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file = HSTRING::from(target);
    let params = args.map(HSTRING::from);
    let params_ptr = params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
    let verb = if aether_types::opens_without_verb(target) { PCWSTR::null() } else { w!("open") };
    // SAFETY: NUL-terminated strings that outlive the call.
    let result = unsafe { ShellExecuteW(None, verb, &file, params_ptr, PCWSTR::null(), SW_SHOWNORMAL) };
    // Per Win32 docs, values <= 32 indicate failure.
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("Failed to open {target} (code {})", result.0 as isize))
    }
}

pub fn lens_exe_path() -> Option<PathBuf> {
    let cur = std::env::current_exe().ok()?;
    if cur
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("aether-shell.exe"))
    {
        return Some(cur);
    }
    let shell = cur.with_file_name("aether-shell.exe");
    shell.is_file().then_some(shell)
}

fn launch_lens(args: &[&str]) -> Result<String, String> {
    let exe = lens_exe_path().ok_or_else(|| "aether-shell.exe not found".to_string())?;
    Command::new(&exe)
        .args(args)
        .spawn()
        .map(|_| "Launched AetherLens".into())
        .map_err(|e| format!("aether-lens: {e}"))
}

fn spawn(program: &str, args: &[&str]) -> Result<(), String> {
    Command::new(program).args(args).spawn().map(|_| ()).map_err(|e| format!("{program}: {e}"))
}

/// Executes a `RunCommand` identifier produced by [`commands`].
fn run_builtin(cmd: &str) -> Result<String, String> {
    if let Some(name) = cmd.strip_prefix("kill:") {
        let image = if name.to_ascii_lowercase().ends_with(".exe") { name.to_string() } else { format!("{name}.exe") };
        return spawn("taskkill", &["/F", "/IM", &image]).map(|_| format!("Killing {image}"));
    }
    if let Some(action) = power_action_of(cmd) {
        return run_power(action);
    }
    // Mode discovery only edits the host's query.
    if cmd.starts_with(commands::QUERY_PREFIX) {
        return Ok(String::new());
    }
    // Owned by the host (one UAC prompt to register a game task); never shell-opened here.
    if cmd.starts_with(GAME_PREFIX) {
        return Err("Starting games needs Snow".into());
    }
    match cmd {
        // Owned by the host.
        "cycle_theme" => return Ok("Cycling theme".into()),
        "empty_bin" => empty_recycle_bin(),
        "taskmgr" => spawn("taskmgr", &[]),
        uri if uri.starts_with("ms-settings:") => shell_open(uri, None),
        other => shell_open(other, None),
    }
    .map(|_| format!("Ran {cmd}"))
}

// ---------- Power ----------

/// Native power implementation, injected by the host so this crate stays free of system
/// dependencies (`aether_system::power`). Nothing here ever shells out to `rundll32`.
#[derive(Debug, Clone, Copy)]
pub struct PowerBackend {
    pub execute: fn(PowerAction) -> Result<(), String>,
    pub caps: fn() -> PowerCaps,
}

static POWER: OnceLock<PowerBackend> = OnceLock::new();

/// Installs the power backend once; later calls are ignored.
pub fn set_power_backend(backend: PowerBackend) {
    let _ = POWER.set(backend);
}

/// What the machine supports, `None` until a backend is installed.
pub fn power_caps() -> Option<PowerCaps> {
    POWER.get().map(|b| (b.caps)())
}

/// `RunCommand` id of `action`; [`power_action_of`] is its inverse.
pub const fn power_command(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => "lock",
        PowerAction::Sleep => "sleep",
        PowerAction::Hibernate => "hibernate",
        PowerAction::SignOut => "sign_out",
        PowerAction::Restart => "restart",
        PowerAction::Shutdown => "shutdown",
    }
}

pub fn power_action_of(cmd: &str) -> Option<PowerAction> {
    use PowerAction::*;
    [Lock, Sleep, Hibernate, SignOut, Restart, Shutdown].into_iter().find(|a| power_command(*a) == cmd)
}

/// Sleep / hibernate rows are hidden on machines that cannot do them (unknown: shown).
pub fn power_available(action: PowerAction) -> bool {
    match (action, power_caps()) {
        (PowerAction::Sleep, Some(c)) => c.sleep,
        (PowerAction::Hibernate, Some(c)) => c.hibernate,
        _ => true,
    }
}

fn run_power(action: PowerAction) -> Result<String, String> {
    let backend = POWER.get().ok_or_else(|| "Power actions need Snow".to_string())?;
    (backend.execute)(action).map(|_| String::new())
}

// ---------- App catalog ----------

/// One installed app of the App Menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogApp {
    pub name: String,
    /// What `LaunchApp` opens: a shortcut / exe path or `shell:AppsFolder\<id>`.
    pub target: String,
    /// Store / MSIX app (no file location, no "Run as administrator").
    pub packaged: bool,
    /// Unix seconds of the last launch through AetherShell.
    pub last_used: Option<u64>,
    /// Accumulated launch / foreground-use count for Most Used ranking.
    pub uses: u32,
}

/// Installed apps A–Z with launch history; cheap to clone into the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppsCatalog {
    pub apps: Vec<CatalogApp>,
    /// Engine scan generation this was built from.
    pub generation: u64,
}

impl AppsCatalog {
    pub fn all_apps_az(&self) -> &[CatalogApp] {
        &self.apps
    }

    /// Launched apps, most recent first, at most `limit`.
    pub fn recent_apps(&self, limit: usize) -> Vec<&CatalogApp> {
        let mut recent: Vec<&CatalogApp> = self.apps.iter().filter(|a| a.last_used.is_some()).collect();
        recent.sort_by(|a, b| b.last_used.cmp(&a.last_used).then_with(|| a.name.cmp(&b.name)));
        recent.truncate(limit);
        recent
    }

    /// Most used apps ranked by frecency (uses + recency), at most `limit`.
    pub fn most_used_apps(&self, limit: usize, now: u64) -> Vec<&CatalogApp> {
        let mut used: Vec<&CatalogApp> = self.apps.iter().filter(|a| a.uses > 0 || a.last_used.is_some()).collect();
        used.sort_by(|a, b| {
            let score = |x: &CatalogApp| {
                (x.uses.min(500) as i32) * 10 + x.last_used.map_or(0, |t| recency_bonus(now, t))
            };
            score(b)
                .cmp(&score(a))
                .then_with(|| b.last_used.cmp(&a.last_used))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        used.truncate(limit);
        used
    }

    /// The app launched by `target` (case-insensitive).
    pub fn find(&self, target: &str) -> Option<&CatalogApp> {
        self.apps.iter().find(|a| a.target.eq_ignore_ascii_case(target))
    }
}

/// `shell:AppsFolder\Family!App`: a packaged app.
pub fn is_packaged_target(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower
        .strip_prefix(r"shell:appsfolder\")
        .is_some_and(|id| id.contains('!') && !id.contains(['\\', '/']))
}

/// A–Z catalog of `apps` (installers and uninstallers left out) with `last_used` history.
pub fn catalog_from(apps: &[AppEntry], last_used: &HashMap<String, u64>, generation: u64) -> AppsCatalog {
    catalog_from_with_games(apps, &[], &HashMap::new(), last_used, generation)
}

/// A–Z catalog of `apps` plus discovered `games` (for the App Drawer).
pub fn catalog_from_with_games(
    apps: &[AppEntry],
    games: &[DiscoveredGame],
    frecency: &HashMap<String, u32>,
    last_used: &HashMap<String, u64>,
    generation: u64,
) -> AppsCatalog {
    let mut out: Vec<CatalogApp> = apps
        .iter()
        .filter(|a| !indexer::is_setup_noise(&a.name, &a.subtitle) && !indexer::is_setup_noise(&a.name, &a.path))
        .map(|a| {
            let key = indexer::normalize(&a.name);
            CatalogApp {
                name: a.name.clone(),
                target: a.path.clone(),
                packaged: is_packaged_target(&a.path),
                last_used: last_used.get(&key).copied(),
                uses: a.uses.max(frecency.get(&key).copied().unwrap_or(0)),
            }
        })
        .collect();
    for game in games {
        let Some((target, direct)) = game_target(game, None) else { continue };
        let key = indexer::normalize(&game.name);
        if key.is_empty() {
            continue;
        }
        // Prefer our direct-launch executable over a Start Menu / Desktop launcher shortcut of the
        // same game (same name, or a shortcut into the game's folder / to its launcher).
        let dup = |a: &CatalogApp| {
            let row = LauncherItem {
                title: a.name.clone(),
                subtitle: String::new(),
                category: LauncherCategory::App,
                score: 0,
                action: LauncherAction::LaunchApp { path: a.target.clone(), args: None },
            };
            app_duplicates_game(&row, game)
        };
        if let Some(pos) = out.iter().position(&dup) {
            let mut keep = out.remove(pos);
            out.retain(|a| !dup(a));
            if direct {
                keep.target = target;
                keep.packaged = false;
                keep.name = game.name.clone();
            }
            out.push(keep);
            continue;
        }
        out.push(CatalogApp {
            name: game.name.clone(),
            target,
            packaged: false,
            last_used: last_used.get(&key).copied(),
            uses: frecency.get(&key).copied().unwrap_or(0),
        });
    }
    out.sort_by_cached_key(|a| (a.name.to_lowercase(), a.target.to_lowercase()));
    out.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    AppsCatalog { apps: out, generation }
}

/// Stale-on-open rule: rescan after [`RESCAN_AFTER`], or sooner when the Start Menu changed.
pub fn rescan_due(age: Duration, stamp_then: u64, stamp_now: u64) -> bool {
    age > RESCAN_AFTER || (stamp_now != stamp_then && age > RESCAN_DEBOUNCE)
}

/// Start Menu folders watched for installs / uninstalls.
fn start_menu_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(appdata) = dirs::config_dir() {
        roots.push(appdata.join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    let program_data = std::env::var_os("ProgramData").map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    roots.push(program_data.join(r"Microsoft\Windows\Start Menu\Programs"));
    roots
}

/// Change stamp of the Start Menu: newest modification time of its folders (two levels deep,
/// which covers every installer's shortcut folder). A few `stat`s, no file reads.
pub fn start_menu_stamp() -> u64 {
    fn mtime(p: &Path) -> u64 {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs())
    }
    let mut stamp = 0;
    for root in start_menu_roots() {
        stamp = stamp.max(mtime(&root));
        let Ok(dir) = std::fs::read_dir(&root) else { continue };
        for entry in dir.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
            stamp = stamp.max(mtime(&entry.path()));
        }
    }
    stamp
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Readable name of a launch target for status messages, never a full path.
fn display_name(path: &str) -> String {
    if let Some(id) = path.get(..16).filter(|p| p.eq_ignore_ascii_case(r"shell:AppsFolder")).and(path.get(17..)) {
        return id.split('!').next().unwrap_or(id).split('_').next().unwrap_or(id).to_string();
    }
    Path::new(path).file_stem().map_or_else(|| path.to_string(), |s| s.to_string_lossy().into_owned())
}

/// `ShellExecuteExW` with the `runas` verb (UAC prompt); Win32 targets only.
fn run_as_admin(path: &str) -> Result<(), String> {
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    if path.trim().is_empty() || path.to_ascii_lowercase().starts_with("shell:") {
        return Err("This app can't run as administrator".into());
    }
    let file = HSTRING::from(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|_| "Windows didn't start the app as administrator".to_string())
}

fn empty_recycle_bin() -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND};
    let flags = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
    // SAFETY: no owner and no root (all drives); no other pointers.
    unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), flags) }.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> LauncherEngine {
        LauncherEngine {
            apps: Vec::new(),
            frecency: HashMap::new(),
            last_used: HashMap::new(),
            scanned_at: Instant::now(),
            menu_stamp: 0,
            generation: 0,
            clipboard: ClipboardStore::new(),
            games: Vec::new(),
            fx: fx::FxTable::baseline(),
        }
    }

    #[test]
    fn answers_mirror_calc_currency_and_translation() {
        let e = engine();
        let c = cfg();
        let (items, answer) = e.search_full_with_files("2+2", &c, None);
        assert_eq!(items[0].category, LauncherCategory::Calculator);
        let a = answer.unwrap();
        assert_eq!((a.kind, a.result.as_str()), (AnswerKind::Calculation, "4"));

        let (items, answer) = e.search_full_with_files("100 usd to eur", &c, None);
        assert_eq!(items[0].category, LauncherCategory::Currency);
        assert_eq!(items[0].score, i32::MAX);
        assert_eq!(answer.unwrap().kind, AnswerKind::Currency);
        assert_eq!(e.search_full_with_files("5 in to cm", &c, None).1.unwrap().kind, AnswerKind::Calculation);

        let (items, answer) = e.search_full_with_files("tr hello to ja", &c, None);
        assert_eq!(items[0].category, LauncherCategory::Translation);
        assert_eq!(items[0].action, LauncherAction::CopyText(String::new()));
        assert!(matches!(items[1].action, LauncherAction::OpenUrl(_)));
        assert!(answer.unwrap().pending);

        assert!(e.search_full_with_files(":fire", &c, None).1.is_none());
        assert!(e.search_full_with_files("hello world", &c, None).1.is_none());
    }

    #[test]
    fn web_answers_respect_toggles() {
        let e = engine();
        let mut c = cfg();
        c.launcher_web.fx_enabled = false;
        c.launcher_web.translate_enabled = false;
        for q in ["100 usd to eur", "tr hello to ja"] {
            let (items, answer) = e.search_full_with_files(q, &c, None);
            assert!(answer.is_none(), "{q}");
            assert!(items.iter().all(|i| !matches!(i.category, LauncherCategory::Currency | LauncherCategory::Translation)));
        }
        let mut e2 = engine();
        let mut t = fx::FxTable::baseline();
        t.rates.insert("EUR".into(), 0.5);
        e2.set_fx(t);
        assert_eq!(e2.fx().rates["EUR"], 0.5);
        assert_eq!(e2.search_full_with_files("10 usd to eur", &cfg(), None).0[0].title, "= 5.00 EUR");
    }

    #[test]
    fn calculator_ranks_first() {
        let items = engine().search("2+2");
        assert_eq!(items[0].category, LauncherCategory::Calculator);
        assert_eq!(items[0].action, LauncherAction::CopyText("4".into()));
    }

    #[test]
    fn clip_mode_lists_history() {
        let mut e = engine();
        e.clipboard.push("hello".into());
        e.clipboard.push("world".into());
        let items = e.search("> clip");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].action, LauncherAction::CopyText("world".into()));
        assert_eq!(e.search("> clip hel").len(), 1);
    }

    #[test]
    fn apps_weighted_by_frecency() {
        let mut e = engine();
        for (name, uses) in [("Steam Tools", 0), ("Steam", 0), ("Stellarium", 40)] {
            e.apps.push(AppEntry::new(name.into(), name.into(), String::new(), uses));
        }
        let items = e.search("ste");
        assert_eq!(items[0].title, "Stellarium");
        assert!(items.len() <= MAX_RESULTS);
    }

    fn cfg() -> Config {
        let favorite = |name: &str, path: &str| aether_types::FavoriteFolder { name: name.into(), path: path.into() };
        Config {
            favorite_folders: vec![favorite("Projects", r"D:\Work\Code"), favorite("Zeta", r"D:\Archive")],
            ..Config::default()
        }
    }

    fn hit(name: &str, is_dir: bool) -> EverythingResult {
        EverythingResult {
            name: name.into(),
            path: r"D:\Data".into(),
            full_path: format!(r"D:\Data\{name}"),
            is_dir,
            size_bytes: 0,
        }
    }

    #[test]
    fn file_prefix_parsing() {
        assert_eq!(file_query("f report"), Some("report"));
        assert_eq!(file_query("F  report"), Some("report"));
        assert_eq!(file_query("/report"), Some("report"));
        for q in ["f", "/", "f ", "//server/share", "firefox", "C:/x", "https://a.b"] {
            assert_eq!(file_query(q), None, "{q}");
        }
    }

    #[test]
    fn file_prefix_shows_indexing_state_when_index_is_warming() {
        for q in ["f report", "/report"] {
            let items = engine().search_deep(q, &cfg(), None);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].title, "Indexing files…");
            assert_eq!(items[0].action, LauncherAction::StartEverything);
        }
        let regular = engine().search_deep("report", &cfg(), None);
        assert!(regular.iter().all(|i| i.action != LauncherAction::StartEverything));
    }

    #[test]
    fn file_prefix_maps_files_and_folders() {
        let find = |q: &str, max: u32| {
            assert_eq!((q, max), ("report", 12));
            vec![hit("report.txt", false), hit("reports", true)]
        };
        for q in ["f report", "/report"] {
            let items = engine().search_deep(q, &cfg(), Some(&find));
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].category, LauncherCategory::File);
            assert_eq!(items[0].action, LauncherAction::OpenPath(r"D:\Data\report.txt".into()));
            assert_eq!(items[1].category, LauncherCategory::Folder);
            assert_eq!(items[1].action, folder_action(r"D:\Data\reports".into()));
        }
    }

    #[test]
    fn blended_files_rank_below_apps_and_commands() {
        let mut e = engine();
        e.apps.push(AppEntry::new("Metrics Viewer".into(), "m".into(), String::new(), 0));
        let find = |_: &str, max: u32| {
            assert_eq!(max, 8);
            (0..5).map(|i| hit(&format!("metrics{i}.csv"), false)).collect()
        };
        let items = e.search_deep("metrics", &cfg(), Some(&find));
        assert_eq!(items[0].category, LauncherCategory::Hub);
        assert_eq!(items[1].category, LauncherCategory::App);
        assert!(items[2..].iter().all(|i| i.category == LauncherCategory::File));
        assert_eq!(items[2].title, "metrics0.csv");
        assert_eq!(items.len(), 7);
    }

    #[test]
    fn files_keep_their_share_when_apps_fill_the_list() {
        let mut e = engine();
        for i in 0..20 {
            e.apps.push(AppEntry::new(format!("Notes {i}"), format!("n{i}"), String::new(), 0));
        }
        let find = |q: &str, _: u32| {
            assert_eq!(q, "notes");
            (0..6).map(|i| hit(&format!("notes{i}.md"), false)).collect()
        };
        let items = e.search_deep("notes", &cfg(), Some(&find));
        assert_eq!(items.len(), MAX_RESULTS);
        let files: Vec<_> = items.iter().filter(|i| i.category == LauncherCategory::File).collect();
        assert_eq!(files.len(), FILE_SHARE);
        assert_eq!(files[0].title, "notes0.md", "index order kept");
        let first_file = items.iter().position(|i| i.category == LauncherCategory::File).unwrap();
        assert!(items[..first_file].iter().all(|i| i.category != LauncherCategory::File));
        // Two-letter queries reach the file index too.
        let two = |q: &str, _: u32| {
            assert_eq!(q, "zq");
            vec![hit("zq.txt", false)]
        };
        assert!(engine().search_deep("zq", &cfg(), Some(&two)).iter().any(|i| i.title == "zq.txt"));
    }

    #[test]
    fn short_and_command_queries_skip_everything() {
        let find = |_: &str, _: u32| -> Vec<EverythingResult> { panic!("Everything must not be queried") };
        engine().search_deep("m", &cfg(), Some(&find));
        engine().search_deep("> metrics", &cfg(), Some(&find));
    }

    #[test]
    fn favorites_match_any_length_and_path() {
        for q in ["p", "pr", "projects", r"work\code"] {
            let items = engine().search_deep(q, &cfg(), None);
            let item = items.iter().find(|i| i.category == LauncherCategory::Folder).expect(q);
            assert_eq!(item.title, "Projects");
            assert_eq!(item.action, folder_action(r"D:\Work\Code".into()));
        }
        let none = engine().search_deep("", &cfg(), None);
        assert!(none.iter().all(|i| i.category != LauncherCategory::Folder));
    }

    #[test]
    fn favorites_are_not_duplicated_by_everything() {
        let find = |_: &str, _: u32| {
            vec![EverythingResult {
                name: "Code".into(),
                path: r"D:\Work".into(),
                full_path: r"d:\work\code\".into(),
                is_dir: true,
                size_bytes: 0,
            }]
        };
        let items = engine().search_deep("code", &cfg(), Some(&find));
        assert_eq!(items.iter().filter(|i| i.category == LauncherCategory::Folder).count(), 1);
    }

    #[test]
    fn host_actions_are_acknowledged() {
        use LauncherAction as A;
        let mut e = engine();
        for action in [
            A::OpenHub(aether_types::HubTab::Network),
            A::ReloadConfig,
            A::RunDebloat,
            A::VpnToggle("home".into()),
            A::RefreshAiUsage,
            A::SwitchAudioOutput("id".into()),
            A::RunCommand("cycle_theme".into()),
        ] {
            assert!(!e.execute_with_config(&action, &cfg()).unwrap().is_empty());
            assert!(e.execute(&action).is_ok());
        }
    }

    #[test]
    fn missing_paths_fail_without_spawning() {
        let mut e = engine();
        let missing = r"Z:\aether-launcher\does-not-exist".to_string();
        for action in [
            LauncherAction::RevealPath(missing.clone()),
            folder_action(missing.clone()),
            LauncherAction::OpenTerminal { terminal: None, cwd: Some(missing), admin: false },
        ] {
            assert!(e.execute_with_config(&action, &cfg()).is_err());
        }
    }

    #[test]
    fn settings_are_searchable_without_command_prefix() {
        let e = engine();
        assert!(system_settings::CATALOG.len() >= 50);
        for entry in system_settings::CATALOG {
            for items in [e.search(entry.title), e.search_deep(entry.title, &cfg(), None)] {
                let found = items.iter().find(|i| i.action == LauncherAction::OpenSystemSetting(entry.uri.into()));
                assert_eq!(found.expect(entry.title).category, LauncherCategory::Settings);
            }
        }
    }

    #[test]
    fn direct_controls_rank_first() {
        use LauncherAction as A;
        let mut e = engine();
        e.apps.push(AppEntry::new("Scroll 6 Pro".into(), "s".into(), String::new(), 50));
        let cases = [
            ("scroll page", A::AdjustMouseScroll(u32::MAX)),
            ("scroll 6", A::AdjustMouseScroll(6)),
            ("mouse speed 12", A::AdjustMouseSpeed(12)),
            ("pointer precision", A::ToggleEnhancePointerPrecision),
            ("mouse accel", A::ToggleEnhancePointerPrecision),
            ("dark mode", A::ToggleWindowsTheme),
            ("toggle theme", A::ToggleWindowsTheme),
            ("dock", A::ToggleDock),
            ("toggle dock", A::ToggleDock),
            ("settings", A::OpenSettings),
            ("aether settings", A::OpenSettings),
            ("refresh ai", A::RefreshAiUsage),
            ("theme", A::RunCommand("cycle_theme".into())),
        ];
        for (query, action) in cases {
            assert_eq!(e.search(query)[0].action, action, "{query}");
            assert_eq!(e.search_deep(query, &cfg(), None)[0].action, action, "{query}");
        }
        assert!(matches!(e.search("refresh 144")[0].action, A::SetDisplayRefresh { hz: 144, .. }));
    }

    #[test]
    fn settings_replace_duplicate_builtin_commands() {
        for (query, uri) in [("sound", "ms-settings:sound"), ("display", "ms-settings:display")] {
            let items = engine().search(query);
            assert_eq!(items[0].action, LauncherAction::OpenSystemSetting(uri.into()));
            assert!(items.iter().all(|i| i.action != LauncherAction::RunCommand(uri.into())));
        }
    }

    #[test]
    fn invalid_settings_targets_are_refused() {
        let action = LauncherAction::OpenSystemSetting(r"C:\evil\calc.exe".into());
        assert!(engine().execute(&action).is_err());
    }

    #[test]
    fn games_are_searchable() {
        let mut e = engine();
        let game = |name: &str, uri: &str, dir: &str| DiscoveredGame {
            name: name.into(),
            launch_uri: uri.into(),
            install_dir: dir.into(),
            exe_name: "game.exe".into(),
            launcher: aether_types::GameLauncherKind::Steam,
            ..DiscoveredGame::default()
        };
        e.set_games(vec![
            game("Hollow Cavern", "steam://rungameid/1", ""),
            game("Custom Quest", "", r"D:\CQ"),
            game("Unlaunchable", "", ""),
        ]);
        let items = e.search_deep("hollow", &cfg(), None);
        assert_eq!(items[0].category, LauncherCategory::Game);
        assert_eq!(items[0].action, LauncherAction::LaunchGame("steam://rungameid/1".into()));
        assert_eq!(e.search("custom quest")[0].action, LauncherAction::LaunchGame(r"D:\CQ\game.exe".into()));
        for q in ["unlaunchable", ""] {
            assert!(e.search(q).iter().all(|i| i.category != LauncherCategory::Game), "{q}");
        }
    }

    #[test]
    fn power_commands_route_to_the_native_backend_only() {
        use PowerAction::*;
        for a in [Lock, Sleep, Hibernate, SignOut, Restart, Shutdown] {
            assert_eq!(power_action_of(power_command(a)), Some(a));
        }
        assert_eq!(power_action_of("rundll32"), None);
        // Without a backend nothing is spawned: the call fails cleanly.
        if POWER.get().is_none() {
            assert!(run_builtin("lock").is_err());
        }
        assert!(run_builtin(&format!("{}f ", commands::QUERY_PREFIX)).unwrap().is_empty());
        let src = include_str!("lib.rs");
        assert!(!src.contains(&["rundll32", ".exe"].concat()) && !src.contains(&["powr", "prof"].concat()));
    }

    #[test]
    fn catalog_is_a_to_z_with_recents_and_packaged_flags() {
        let app = |name: &str, path: &str| AppEntry::new(name.into(), path.into(), String::new(), 0);
        let apps = vec![
            app("zed", r"C:\Users\me\zed.lnk"),
            app("Calculator", r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            app("Uninstall Foo", r"C:\Foo\unins000.exe"),
            app("alpha", r"C:\Users\me\alpha.lnk"),
        ];
        let mut last = HashMap::new();
        last.insert("zed".to_string(), 50);
        last.insert("calculator".to_string(), 90);
        let c = catalog_from(&apps, &last, 3);
        let names: Vec<&str> = c.all_apps_az().iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Calculator", "zed"]);
        assert!(c.apps[1].packaged && !c.apps[0].packaged);
        let recent: Vec<&str> = c.recent_apps(4).iter().map(|a| a.name.as_str()).collect();
        assert_eq!(recent, ["Calculator", "zed"]);
        assert_eq!(c.recent_apps(1).len(), 1);
        assert_eq!(c.find(r"C:\USERS\me\zed.lnk").map(|a| a.name.as_str()), Some("zed"));
        assert_eq!(c.generation, 3);
    }

    #[test]
    fn rescan_is_due_after_a_minute_or_a_start_menu_change() {
        let s = Duration::from_secs;
        assert!(!rescan_due(s(10), 5, 5));
        assert!(rescan_due(s(61), 5, 5));
        assert!(rescan_due(s(3), 5, 6));
        assert!(!rescan_due(s(1), 5, 6));
        assert!(engine().needs_rescan(Instant::now() + s(120)));
    }

    #[test]
    fn settings_prefix_lists_windows_pages() {
        let e = engine();
        let quick = e.search_deep("#", &cfg(), None);
        assert!(!quick.is_empty() && quick.iter().all(|i| i.category == LauncherCategory::Settings));
        assert!(e.search_full_with_files("#display", &cfg(), None).1.is_none());
    }

    #[test]
    fn admin_launch_refuses_packaged_targets() {
        assert!(run_as_admin(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App").is_err());
        assert!(run_as_admin("  ").is_err());
        assert_eq!(display_name(r"C:\Users\me\Tools\Zed.lnk"), "Zed");
        assert_eq!(display_name(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), "Microsoft.WindowsCalculator");
    }

    fn wuwa() -> DiscoveredGame {
        DiscoveredGame {
            id: "kuro:wuwa".into(),
            name: "Wuthering Waves".into(),
            exe_name: "Client-Win64-Shipping.exe".into(),
            exe_path: r"C:\Program Files\Wuthering Waves\Wuthering Waves Game\Client\Binaries\Win64\Client-Win64-Shipping.exe".into(),
            install_dir: r"C:\Program Files\Wuthering Waves".into(),
            launcher_exe: r"C:\Program Files\Wuthering Waves\launcher.exe".into(),
            launcher: aether_types::GameLauncherKind::Kuro,
            prefer_direct_exe: true,
            requires_admin: true,
            kernel_anticheat: true,
            ..DiscoveredGame::default()
        }
    }

    #[test]
    fn game_direct_row_is_first_and_launcher_rows_collapse() {
        let mut e = engine();
        let app = |name: &str, path: &str, target: &str, uses| AppEntry::new(name.into(), path.into(), target.into(), uses);
        // Start Menu launcher shortcut, an App Paths entry for the launcher, a look-alike app, and
        // an unrelated heavily used app.
        e.apps.push(app("Wuthering Waves", r"C:\Start\Wuthering Waves.lnk", r"C:\Program Files\Wuthering Waves\launcher.exe", 50));
        e.apps.push(app("launcher", r"C:\Program Files\Wuthering Waves\launcher.exe", r"C:\Program Files\Wuthering Waves\launcher.exe", 50));
        e.apps.push(app("Wuthering Wiki Reader", r"C:\Start\Wiki.lnk", r"C:\Wiki\wiki.exe", 50));
        e.apps.push(app("HoYoPlay", r"C:\Start\HoYoPlay.lnk", r"C:\Program Files\HoYoPlay\launcher.exe", 50));
        e.set_games(vec![wuwa()]);
        for q in ["wuthering", "Wuthering Waves", "wuwa", "wu", "Client-Win64-Shipping.exe"] {
            let items = e.search_deep(q, &cfg(), None);
            assert_eq!(items[0].category, LauncherCategory::Game, "{q}");
            assert_eq!(items[0].action, LauncherAction::LaunchGame(wuwa().exe_path), "{q}");
            assert!(items[0].subtitle.contains(GAME_ADMIN_MARK), "{q}");
            let launcher_rows = items.iter().filter(|i| matches!(&i.action, LauncherAction::LaunchApp { path, .. } if path.contains("Wuthering Waves"))).count();
            assert_eq!(launcher_rows, 0, "{q}: launcher rows must collapse into the game row");
        }
        // An unrelated launcher stays findable by its own name.
        assert_eq!(e.search_deep("hoyoplay", &cfg(), None)[0].title, "HoYoPlay");
        // The opt-in prompt-free action is offered only on rows that would prompt.
        let row = &e.search_deep("wuwa", &cfg(), None)[0];
        let acts = actions_for(row, &cfg());
        assert!(acts.iter().any(|(_, a)| matches!(a, LauncherAction::RunCommand(c) if c == &format!("{GAME_PROMPT_FREE_PREFIX}{}", wuwa().exe_path))));
        let mut c = cfg();
        c.gaming.elevated_game_tasks.push(aether_types::ElevatedGameTask {
            game_id: "kuro:wuwa".into(),
            name: "Wuthering Waves".into(),
            task: "kuro-wuwa".into(),
            exe_path: wuwa().exe_path,
        });
        let row = &e.search_deep("wuwa", &c, None)[0];
        assert!(row.subtitle.ends_with("No prompt"));
        assert!(actions_for(row, &c).iter().all(|(_, a)| !matches!(a, LauncherAction::RunCommand(_))));
        assert_eq!(e.search_deep("wuwa", &cfg(), None)[1].title, "Wuthering Waves launcher");
        // The App Drawer shows one Wuthering Waves entry, launching the game directly.
        let cat = e.catalog();
        let rows: Vec<_> = cat.apps.iter().filter(|a| a.name.contains("Wuthering Waves") || a.name == "launcher").collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target, wuwa().exe_path);
    }

    #[test]
    fn a_game_can_open_its_launcher_or_start_directly() {
        use GameCommand as G;
        let mut e = engine();
        e.set_games(vec![wuwa()]);
        let rows = |q: &str, c: &Config| {
            let items = e.search_deep(q, c, None);
            items.into_iter().filter(|i| i.category == LauncherCategory::Game).map(|i| (i.title, i.action)).collect::<Vec<_>>()
        };
        let play = ("Wuthering Waves".to_string(), LauncherAction::LaunchGame(wuwa().exe_path));
        let open = ("Wuthering Waves launcher".to_string(), G::Launcher.action(&wuwa()));
        for q in ["wuwa", "wuthering", "ww"] {
            assert_eq!(rows(q, &cfg()), [play.clone(), open.clone()], "{q}");
        }
        for q in ["wuwa launcher", "wuthering waves launch", "wuwa update"] {
            assert_eq!(rows(q, &cfg()), [open.clone(), play.clone()], "{q}");
        }
        assert_eq!(rows("aves", &cfg()).len(), 1, "a loose match stays one row");

        // Made the default, Enter opens the launcher and the second row skips it.
        let mut c = cfg();
        c.gaming.direct_launch_overrides.insert("kuro:wuwa".into(), false);
        let items = e.search_deep("wuwa", &c, None);
        assert!(items[0].subtitle.ends_with("Opens the launcher"), "{}", items[0].subtitle);
        assert_eq!((items[1].title.as_str(), &items[1].action), ("Wuthering Waves without launcher", &G::Direct.action(&wuwa())));

        let labels = |g: &DiscoveredGame, c: &Config| game_choices(g, &c.gaming).into_iter().map(|(l, _)| l).collect::<Vec<_>>();
        assert_eq!(labels(&wuwa(), &cfg()), ["Open launcher", "Always open launcher"]);
        assert_eq!(labels(&wuwa(), &c), ["Start without launcher", "Always start without launcher"]);
        let mut steam = wuwa();
        (steam.id, steam.launcher) = ("steam:7".into(), aether_types::GameLauncherKind::Steam);
        assert_eq!(labels(&steam, &cfg()), ["Open in Steam", "Always start with Steam"]);
        (steam.prefer_direct_exe, steam.needs_store_client) = (false, true);
        assert_eq!(labels(&steam, &cfg()), ["Open in Steam"], "Steam has to start it");
        let bare = DiscoveredGame { exe_path: "g.exe".into(), prefer_direct_exe: true, ..DiscoveredGame::default() };
        assert!(labels(&bare, &cfg()).is_empty());

        for c in G::ALL {
            let LauncherAction::RunCommand(cmd) = c.action(&wuwa()) else { panic!() };
            let (back, id, icon) = G::parse(&cmd).unwrap();
            assert_eq!((back, id), (c, "kuro:wuwa"));
            assert_eq!(icon, if c == G::Launcher { wuwa().launcher_exe } else { wuwa().exe_path });
        }
        assert_eq!(G::parse(&format!("{GAME_PROMPT_FREE_PREFIX}x|y")), None);
    }

    #[test]
    fn apps_and_games_rank_above_commands_settings_and_files() {
        let mut e = engine();
        e.apps.push(AppEntry::new("Sound Forge".into(), "sf".into(), String::new(), 0));
        e.apps.push(AppEntry::new("Display Fusion".into(), "df".into(), String::new(), 0));
        e.set_games(vec![DiscoveredGame {
            id: "steam:9".into(),
            name: "Theme Park World".into(),
            exe_path: r"D:\TPW\tpw.exe".into(),
            exe_name: "tpw.exe".into(),
            launcher: aether_types::GameLauncherKind::Steam,
            prefer_direct_exe: true,
            ..DiscoveredGame::default()
        }]);
        let find = |_: &str, _: u32| vec![hit("sound.wav", false), hit("display.txt", false)];
        // Partial command / setting matches sit below apps.
        for (q, title) in [("soun", "Sound Forge"), ("displ", "Display Fusion"), ("theme p", "Theme Park World")] {
            let items = e.search_deep(q, &cfg(), Some(&find));
            assert_eq!(items[0].title, title, "{q}");
            let first_other = items.iter().position(|i| !matches!(i.category, LauncherCategory::App | LauncherCategory::Game)).unwrap_or(items.len());
            assert!(items[..first_other].iter().all(|i| matches!(i.category, LauncherCategory::App | LauncherCategory::Game)), "{q}");
            assert!(items.iter().skip_while(|i| i.category != LauncherCategory::File).all(|i| i.category == LauncherCategory::File), "{q}: files last");
        }
        // Deliberate exceptions: calculator answers and exact command / setting names.
        assert_eq!(e.search_deep("2+2", &cfg(), None)[0].category, LauncherCategory::Calculator);
        assert_eq!(e.search_deep("sound", &cfg(), None)[0].action, LauncherAction::OpenSystemSetting("ms-settings:sound".into()));
        assert_eq!(e.search_deep("theme", &cfg(), None)[0].action, LauncherAction::RunCommand("cycle_theme".into()));
    }

    #[test]
    fn frecency_orders_within_a_tier_and_exact_apps_beat_partial_games() {
        let mut e = engine();
        let g = |id: &str, name: &str| DiscoveredGame {
            id: id.into(),
            name: name.into(),
            exe_path: format!(r"D:\G\{id}.exe"),
            exe_name: format!("{id}.exe"),
            prefer_direct_exe: true,
            ..DiscoveredGame::default()
        };
        e.set_games(vec![g("a", "Star Alpha"), g("b", "Star Beta")]);
        e.frecency.insert("star beta".into(), 30);
        let items = e.search("star");
        assert_eq!((items[0].title.as_str(), items[1].title.as_str()), ("Star Beta", "Star Alpha"));
        // An app named exactly like the query beats a game that only starts with it.
        e.apps.push(AppEntry::new("Steam".into(), r"C:\Start\Steam.lnk".into(), String::new(), 0));
        e.set_games(vec![g("sw", "SteamWorld Dig")]);
        assert_eq!(e.search("steam")[0].title, "Steam");
        assert_eq!(e.search("steamw")[0].title, "SteamWorld Dig");
        assert_eq!(match_class("nte", "Neverness to Everness"), 2);
        assert_eq!(match_class("hsr", "Honkai: Star Rail"), 2);
        assert_eq!(match_class("star rail", "Honkai: Star Rail"), 1);
        assert_eq!(match_class("xyz", "Honkai: Star Rail"), 0);
    }

    #[test]
    fn exe_suffix_and_aliases_find_apps_and_games() {
        let mut e = engine();
        e.apps.push(AppEntry::new(
            "Visual Studio Code".into(),
            r"C:\Start\Visual Studio Code.lnk".into(),
            r"C:\Users\u\AppData\Local\Programs\Microsoft VS Code\Code.exe".into(),
            0,
        ));
        e.apps.push(AppEntry::new(
            "Discord".into(),
            r"C:\Start\Discord.lnk".into(),
            r"C:\Users\u\AppData\Local\Discord\Update.exe".into(),
            0,
        ));
        assert_eq!(e.search("code.exe")[0].title, "Visual Studio Code");
        assert_eq!(e.search("vscode")[0].title, "Visual Studio Code");
        assert_eq!(e.search("discord.exe")[0].title, "Discord");

        e.set_games(vec![DiscoveredGame {
            name: "Genshin Impact".into(),
            install_dir: r"D:\Games\Genshin Impact".into(),
            exe_name: "GenshinImpact.exe".into(),
            launcher: aether_types::GameLauncherKind::HoYoPlay,
            ..DiscoveredGame::default()
        }]);
        assert_eq!(e.search("GenshinImpact.exe")[0].title, "Genshin Impact");
        // Discovered games also appear in the App Drawer catalog.
        assert!(e.catalog().apps.iter().any(|a| a.name == "Genshin Impact"));
    }
}
