//! AetherShell launcher engine: calculator, apps, commands, hubs, files and clipboard history.

pub mod apps_folder;
pub mod calc;
pub mod clipboard;
pub mod commands;
pub mod extras;
pub mod fuzzy;
pub mod fx;
pub mod indexer;
pub mod media;
pub mod system_settings;
pub mod translate;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub use aether_types::{AnswerKind, LauncherAction, LauncherAnswer, LauncherCategory, LauncherItem};
pub use calc::evaluate;
pub use clipboard::{copy_text, ClipboardStore};
pub use extras::{actions_for, parse_mode, web_mode, QueryMode};
pub use fuzzy::score_match;
pub use indexer::AppEntry;

use aether_types::{Config, DiscoveredGame, EverythingResult, GameLauncherKind, MediaItem, PowerAction, PowerCaps};

/// Maximum results returned by [`LauncherEngine::search`].
pub const MAX_RESULTS: usize = 12;

/// `EVERYTHING_IPC_SORT_DATE_MODIFIED_DESCENDING`: most recently modified first.
const EVERYTHING_SORT: u32 = 14;
/// Result cap for the dedicated `f ` / `/` file search.
const FILE_SEARCH_RESULTS: u32 = 12;
/// Result cap for file hits blended into a regular search.
const BLENDED_RESULTS: u32 = 5;
/// Minimum query length before paths and Everything are consulted.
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

/// Everything query function: `(query, max_results)`.
type FileQuery<'a> = &'a dyn Fn(&str, u32) -> Vec<EverythingResult>;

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
    /// Newest first.
    media: Vec<MediaItem>,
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
            media: Vec::new(),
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

    /// Installed apps (Start Menu shortcuts + `shell:AppsFolder`, including Store / MSIX apps)
    /// for the App Menu: A–Z plus launch history.
    pub fn catalog(&self) -> AppsCatalog {
        catalog_from(&self.apps, &self.last_used, self.generation)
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

    /// Replaces the recent media offered by search.
    pub fn set_media(&mut self, mut media: Vec<MediaItem>) {
        media.sort_by_key(|m| std::cmp::Reverse(m.modified_epoch));
        self.media = media;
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
        self.clipboard.push_checked(text, meta, std::time::Instant::now())
    }

    pub fn on_clipboard_cleared(&mut self) -> bool {
        self.clipboard.on_clipboard_cleared(std::time::Instant::now())
    }

    pub fn clipboard_entries(&self) -> &[String] {
        self.clipboard.entries()
    }

    /// Ranked results for `query` with live config context (Everything/favorites), capped at [`MAX_RESULTS`].
    ///
    /// `f <query>` or `/<query>` searches files only, through Everything.
    pub fn search_with_config(&self, query: &str, cfg: &Config) -> Vec<LauncherItem> {
        self.search_full(query, cfg).0
    }

    /// [`Self::search_with_config`] plus the inline answer card (calculation, currency, or a
    /// pending translation the host completes) that mirrors `items[0]`.
    pub fn search_full(&self, query: &str, cfg: &Config) -> (Vec<LauncherItem>, Option<LauncherAnswer>) {
        let query_everything =
            |q: &str, max: u32| aether_files::query_everything_sorted(q, max, EVERYTHING_SORT).unwrap_or_default();
        let files: Option<FileQuery> =
            if aether_files::is_everything_running() { Some(&query_everything) } else { None };
        self.search_full_deep(query, cfg, files)
    }

    fn search_full_deep(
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

    /// [`Self::search_with_config`] with an injectable file backend; `None` means Everything is not running.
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
            let Some(find) = files else { return vec![start_everything_item()] };
            return truncate(find(rest, FILE_SEARCH_RESULTS).into_iter().map(|r| file_item(r, 1000)).collect());
        }

        let home = commands::home_for(cfg);
        if query.starts_with('>') {
            return self.search_base(query, &home);
        }

        let mut items = self.collect(query, &home);
        items.extend(self.answer_items(query, cfg).0);
        items.extend(favorite_items(query, cfg));
        if query.len() >= MIN_DEEP_QUERY {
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
        rank(items)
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

    /// Unranked calculator, command, setting, app, game and media hits.
    fn collect(&self, query: &str, home: &str) -> Vec<LauncherItem> {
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
        items.extend(self.app_items(query));
        items.extend(self.game_items(query));
        items.extend(media::search(query, &self.media));
        items
    }

    fn game_items(&self, query: &str) -> Vec<LauncherItem> {
        if query.is_empty() {
            return Vec::new();
        }
        self.games
            .iter()
            .filter_map(|game| {
                let score = score_match(query, &game.name)?;
                let launcher = match game.launcher {
                    GameLauncherKind::Steam => "Steam",
                    GameLauncherKind::Epic => "Epic Games",
                    GameLauncherKind::HoYoPlay => "HoYoPlay",
                    GameLauncherKind::Custom => "Game",
                };
                Some(LauncherItem {
                    title: game.name.clone(),
                    subtitle: format!("{launcher}  ·  Enter to play"),
                    category: LauncherCategory::Game,
                    score,
                    action: LauncherAction::LaunchGame(game_target(game)?),
                })
            })
            .collect()
    }

    fn app_items(&self, query: &str) -> Vec<LauncherItem> {
        self.apps
            .iter()
            .filter_map(|app| {
                let fuzzy = score_match(query, &app.name)?;
                Some(LauncherItem {
                    title: app.name.clone(),
                    subtitle: app.subtitle.clone(),
                    category: LauncherCategory::App,
                    score: fuzzy + frecency_bonus(app.uses),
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
                aether_files::start_everything(&cfg.everything_exe).map(|_| "Started Everything".into())
            }
            LauncherAction::LaunchLocalSend => {
                shell_open(&cfg.localsend_exe, None).map(|_| "Launched LocalSend".into())
            }
            LauncherAction::ObsToggleReplay => Ok("Toggling OBS replay buffer".into()),
            LauncherAction::ObsSaveReplay => Ok("Saving OBS replay".into()),
            LauncherAction::ObsToggleRecord => Ok("Toggling OBS recording".into()),
            LauncherAction::ObsToggleOverlay => Ok("Toggling input overlay".into()),
            LauncherAction::ObsLaunch(_) => Ok("Launching OBS".into()),
            LauncherAction::VpnToggle(name) => Ok(format!("Toggling VPN {name}")),
            LauncherAction::RefreshAiUsage => Ok("Refreshing AI usage".into()),
            LauncherAction::RefreshCalendars => Ok("Refreshing calendars".into()),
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

/// What `LaunchGame` opens: the storefront URI, or the game's own executable.
fn game_target(game: &DiscoveredGame) -> Option<String> {
    if !game.launch_uri.trim().is_empty() {
        return Some(game.launch_uri.clone());
    }
    if game.install_dir.is_empty() || game.exe_name.is_empty() {
        return None;
    }
    let exe = std::path::Path::new(&game.install_dir).join(&game.exe_name);
    Some(exe.to_string_lossy().into_owned())
}

/// Logarithmic-ish bonus so heavy use helps without drowning fuzzy relevance.
fn frecency_bonus(uses: u32) -> i32 {
    (uses.min(50) as i32) * 8
}

fn truncate(mut items: Vec<LauncherItem>) -> Vec<LauncherItem> {
    items.truncate(MAX_RESULTS);
    items
}

fn rank(mut items: Vec<LauncherItem>) -> Vec<LauncherItem> {
    items.sort_by_key(|i| std::cmp::Reverse(i.score));
    truncate(items)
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

fn start_everything_item() -> LauncherItem {
    LauncherItem {
        title: "Start Everything Search".into(),
        subtitle: "Everything is not running  ·  Enter to start".into(),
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
    shell_verb("open", target, args)
}

fn shell_verb(verb: &str, target: &str, args: Option<&str>) -> Result<(), String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb_w = HSTRING::from(verb);
    let file = HSTRING::from(target);
    let params = args.map(HSTRING::from);
    let params_ptr = params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
    let result = unsafe { ShellExecuteW(None, &verb_w, &file, params_ptr, PCWSTR::null(), SW_SHOWNORMAL) };
    // Per Win32 docs, values <= 32 indicate failure.
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("Failed to {verb} {target} (code {})", result.0 as isize))
    }
}

pub fn lens_exe_path() -> Option<std::path::PathBuf> {
    let cur = std::env::current_exe().ok()?;
    if cur
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("aether-shell.exe"))
    {
        return Some(cur);
    }
    let shell = cur.with_file_name("aether-shell.exe");
    if shell.is_file() {
        return Some(shell);
    }
    let fallback = cur.with_file_name("aether-lens.exe");
    fallback.is_file().then_some(fallback)
}

fn launch_lens(args: &[&str]) -> Result<String, String> {
    let exe = lens_exe_path().ok_or_else(|| "aether-lens.exe not found".to_string())?;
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
    let backend = POWER.get().ok_or_else(|| "Power actions need AetherShell".to_string())?;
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
    let mut out: Vec<CatalogApp> = apps
        .iter()
        .filter(|a| !indexer::is_setup_noise(&a.name, &a.subtitle) && !indexer::is_setup_noise(&a.name, &a.path))
        .map(|a| CatalogApp {
            name: a.name.clone(),
            target: a.path.clone(),
            packaged: is_packaged_target(&a.path),
            last_used: last_used.get(&indexer::normalize(&a.name)).copied(),
        })
        .collect();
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
    fn mtime(p: &std::path::Path) -> u64 {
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
    std::path::Path::new(path).file_stem().map_or_else(|| path.to_string(), |s| s.to_string_lossy().into_owned())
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
            media: Vec::new(),
            fx: fx::FxTable::baseline(),
        }
    }

    #[test]
    fn answers_mirror_calc_currency_and_translation() {
        let e = engine();
        let c = cfg();
        let (items, answer) = e.search_full_deep("2+2", &c, None);
        assert_eq!(items[0].category, LauncherCategory::Calculator);
        let a = answer.unwrap();
        assert_eq!((a.kind, a.result.as_str()), (AnswerKind::Calculation, "4"));

        let (items, answer) = e.search_full_deep("100 usd to eur", &c, None);
        assert_eq!(items[0].category, LauncherCategory::Currency);
        assert_eq!(items[0].score, i32::MAX);
        assert_eq!(answer.unwrap().kind, AnswerKind::Currency);
        assert_eq!(e.search_full_deep("5 in to cm", &c, None).1.unwrap().kind, AnswerKind::Calculation);

        let (items, answer) = e.search_full_deep("tr hello to ja", &c, None);
        assert_eq!(items[0].category, LauncherCategory::Translation);
        assert_eq!(items[0].action, LauncherAction::CopyText(String::new()));
        assert!(matches!(items[1].action, LauncherAction::OpenUrl(_)));
        assert!(answer.unwrap().pending);

        assert!(e.search_full_deep(":fire", &c, None).1.is_none());
        assert!(e.search_full_deep("hello world", &c, None).1.is_none());
    }

    #[test]
    fn web_answers_respect_toggles() {
        let e = engine();
        let mut c = cfg();
        c.launcher_web.fx_enabled = false;
        c.launcher_web.translate_enabled = false;
        for q in ["100 usd to eur", "tr hello to ja"] {
            let (items, answer) = e.search_full_deep(q, &c, None);
            assert!(answer.is_none(), "{q}");
            assert!(items.iter().all(|i| !matches!(i.category, LauncherCategory::Currency | LauncherCategory::Translation)));
        }
        let mut e2 = engine();
        let mut t = fx::FxTable::baseline();
        t.rates.insert("EUR".into(), 0.5);
        e2.set_fx(t);
        assert_eq!(e2.fx().rates["EUR"], 0.5);
        assert_eq!(e2.search_full_deep("10 usd to eur", &cfg(), None).0[0].title, "= 5.00 EUR");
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
            e.apps.push(AppEntry { name: name.into(), path: name.into(), subtitle: String::new(), uses });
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
    fn file_prefix_offers_to_start_everything() {
        for q in ["f report", "/report"] {
            let items = engine().search_deep(q, &cfg(), None);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].title, "Start Everything Search");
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
        e.apps.push(AppEntry { name: "Metrics Viewer".into(), path: "m".into(), subtitle: String::new(), uses: 0 });
        let find = |_: &str, max: u32| {
            assert_eq!(max, 5);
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
    fn short_and_command_queries_skip_everything() {
        let find = |_: &str, _: u32| -> Vec<EverythingResult> { panic!("Everything must not be queried") };
        engine().search_deep("me", &cfg(), Some(&find));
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
            A::ObsToggleReplay,
            A::ObsSaveReplay,
            A::ObsToggleRecord,
            A::ObsToggleOverlay,
            A::ObsLaunch(None),
            A::VpnToggle("home".into()),
            A::RefreshAiUsage,
            A::RefreshCalendars,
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
        e.apps.push(AppEntry { name: "Scroll 6 Pro".into(), path: "s".into(), subtitle: String::new(), uses: 50 });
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
            launcher: GameLauncherKind::Steam,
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
    fn media_is_searchable_newest_first() {
        let mut e = engine();
        let item = |name: &str, epoch: u64| MediaItem {
            name: name.into(),
            path: format!(r"D:\Shots\{name}"),
            modified_epoch: epoch,
            ..MediaItem::default()
        };
        e.set_media(vec![item("boss-old.png", 1), item("boss-new.png", 2)]);
        let items = e.search_deep("boss", &cfg(), None);
        assert_eq!(items[0].category, LauncherCategory::Media);
        assert_eq!(items[0].action, LauncherAction::CopyMediaFile(r"D:\Shots\boss-new.png".into()));
        assert_eq!(items[1].action, LauncherAction::CopyMediaFile(r"D:\Shots\boss-old.png".into()));
        assert_eq!(
            e.search_deep("convert boss-old to webp", &cfg(), None)[0].action,
            LauncherAction::ConvertMedia { path: r"D:\Shots\boss-old.png".into(), format: "webp".into() }
        );
        let actions = actions_for(&items[0], &cfg());
        assert!(actions.iter().any(|(_, a)| matches!(a, LauncherAction::ConvertMedia { .. })));
        assert!(actions.iter().any(|(_, a)| matches!(a, LauncherAction::RevealPath(_))));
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
        let app = |name: &str, path: &str| AppEntry { name: name.into(), path: path.into(), subtitle: String::new(), uses: 0 };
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
        assert!(e.search_full_deep("#display", &cfg(), None).1.is_none());
    }

    #[test]
    fn admin_launch_refuses_packaged_targets() {
        assert!(run_as_admin(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App").is_err());
        assert!(run_as_admin("  ").is_err());
        assert_eq!(display_name(r"C:\Users\me\Tools\Zed.lnk"), "Zed");
        assert_eq!(display_name(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), "Microsoft.WindowsCalculator");
    }
}
