//! Installed-game discovery. Read-only: local manifests, HKCU registry values and folder listings.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use aether_types::{DiscoveredGame, GameLauncherKind, GamingConfig};
use serde::Deserialize;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_SAM_FLAGS, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};

const DRIVE_FIXED_TYPE: u32 = 3;

/// Discover installed games across supported launchers and custom paths.
///
/// Sorted by name. A folder claimed by several sources is reported once, preferring
/// direct-launch native stores (HoYoPlay, Kuro, Perfect World, Hypergryph), then Steam, Epic,
/// GOG, Xbox, Riot, Battle.net, Ubisoft, EA, custom directories, and last the engine /
/// publisher heuristics ([`discover_heuristic`]). Every game is then [`enrich`]ed from its
/// executable's manifest and folder (admin rights, kernel anti-cheat, store DRM).
///
/// Read-only and bounded (no full-disk walks); the shell runs it off the UI thread, lazily.
pub fn discover_games(cfg: &GamingConfig) -> Vec<DiscoveredGame> {
    let uninstall = read_uninstall_entries();
    let mut games = discover_hoyoplay();
    games.extend(discover_kuro(&uninstall));
    games.extend(discover_perfect_world(&uninstall));
    games.extend(discover_hypergryph(&uninstall));
    games.extend(discover_steam());
    games.extend(discover_epic());
    games.extend(discover_gog());
    games.extend(discover_xbox());
    games.extend(discover_riot(&uninstall));
    games.extend(discover_battlenet(&uninstall));
    games.extend(discover_ubisoft());
    games.extend(discover_ea(&uninstall));
    games.extend(discover_custom(&cfg.extra_game_dirs));
    let claimed: Vec<String> = games.iter().map(|g| normalize(&g.install_dir)).filter(|d| !d.is_empty()).collect();
    games.extend(discover_heuristic(&uninstall, &claimed));
    let mut games = dedupe_and_sort(games);
    games.iter_mut().for_each(enrich);
    games
}

/// Fills the launch facts discovery can't get from a store manifest: the manifest's requested
/// execution level, kernel anti-cheat next to the game, and store DRM (SteamStub).
pub fn enrich(game: &mut DiscoveredGame) {
    let exe = Path::new(&game.exe_path);
    let pe = (!game.exe_path.is_empty()).then(|| crate::pe::inspect(exe)).flatten().unwrap_or_default();
    game.requires_admin |= pe.requires_admin;
    let root = Path::new(&game.install_dir);
    if !game.kernel_anticheat && !game.install_dir.is_empty() {
        game.kernel_anticheat = has_kernel_anticheat(root);
    }
    match game.launcher {
        // Steam titles run directly unless SteamStub DRM or anti-cheat needs Steam's own launch.
        GameLauncherKind::Steam if pe.steam_stub || game.kernel_anticheat || !game.prefer_direct_exe => {
            game.prefer_direct_exe = false;
            game.needs_store_client = true;
        }
        _ => {}
    }
    if game.launcher_exe.is_empty() && !game.install_dir.is_empty() {
        game.launcher_exe = root_launcher(root).as_deref().map(path_string).unwrap_or_default();
    }
}

/// A developer launcher sitting in the install root (`launcher.exe`, `<Name>Launcher.exe`).
fn root_launcher(root: &Path) -> Option<PathBuf> {
    files_in(root).find(|p| {
        let n = file_name(p).to_ascii_lowercase();
        n.ends_with("launcher.exe") && !n.contains("unins") && p.is_file()
    })
}

/// Resolves the effective `(target, working_dir, launch_args)` for launching `game`, respecting
/// user per-game `direct_launch_overrides` and `game.prefer_direct_exe`.
pub fn resolve_launch_target(
    game: &DiscoveredGame,
    overrides: &HashMap<String, bool>,
) -> (String, Option<String>, Option<String>) {
    let want_direct = overrides.get(&game.id).copied().unwrap_or(game.prefer_direct_exe);
    let direct_ready = want_direct && !game.exe_path.trim().is_empty();
    let args = (!game.launch_args.trim().is_empty()).then(|| game.launch_args.clone());
    if direct_ready {
        let cwd = if !game.working_dir.trim().is_empty() {
            Some(game.working_dir.clone())
        } else {
            Path::new(&game.exe_path).parent().map(path_string)
        };
        return (game.exe_path.clone(), cwd, args);
    }
    if !game.launch_uri.trim().is_empty() {
        let is_uri = game.launch_uri.contains("://")
            || game.launch_uri.to_ascii_lowercase().starts_with("shell:");
        if is_uri {
            return (game.launch_uri.clone(), None, None);
        }
        let cwd = if !game.working_dir.trim().is_empty() {
            Some(game.working_dir.clone())
        } else {
            Path::new(&game.launch_uri).parent().map(path_string)
        };
        return (game.launch_uri.clone(), cwd, args);
    }
    let cwd = if !game.working_dir.trim().is_empty() {
        Some(game.working_dir.clone())
    } else {
        Path::new(&game.exe_path).parent().map(path_string)
    };
    (game.exe_path.clone(), cwd, args)
}

fn dedupe_and_sort(mut games: Vec<DiscoveredGame>) -> Vec<DiscoveredGame> {
    let mut ids = HashSet::new();
    let mut dirs = HashSet::new();
    games.retain(|g| {
        let dir_is_new = g.install_dir.is_empty() || dirs.insert(normalize(&g.install_dir));
        dir_is_new && ids.insert(g.id.clone())
    });
    // A heuristic hit for a title a store already reported is a second copy (old drive, backup).
    let known: HashSet<String> =
        games.iter().filter(|g| !g.id.starts_with("heuristic:")).map(|g| alnum(&g.name)).collect();
    games.retain(|g| !g.id.starts_with("heuristic:") || !known.contains(&alnum(&g.name)));
    games.sort_by_cached_key(|g| g.name.to_lowercase());
    games
}

/// Case- and separator-insensitive form of a Windows path, for comparisons only.
fn normalize(path: &str) -> String {
    path.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn path_string(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\")
}

fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn files_in(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

// ---- Steam ---------------------------------------------------------------------------------

/// Nesting limit for VDF text; Steam's own files use fewer than ten levels.
const VDF_MAX_DEPTH: usize = 64;

/// Fields of interest from a Steam `appmanifest_<appid>.acf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamManifest {
    pub app_id: String,
    pub name: String,
    /// Folder name under `steamapps\common`.
    pub install_dir: String,
}

type VdfMap = Vec<(String, Vdf)>;

#[derive(Debug)]
enum Vdf {
    Str(String),
    Map(VdfMap),
}

impl Vdf {
    fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Map(m) => m.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            Vdf::Str(_) => None,
        }
    }

    fn str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Vdf::Str(s) => Some(s),
            Vdf::Map(_) => None,
        }
    }
}

enum Token {
    Str(String),
    Open,
    Close,
}

fn vdf_tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => out.push(Token::Open),
            '}' => out.push(Token::Close),
            '/' if chars.peek() == Some(&'/') => {
                chars.by_ref().find(|&c| c == '\n');
            }
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(c @ ('\\' | '"')) => s.push(c),
                            Some(c) => s.extend(['\\', c]),
                            None => s.push('\\'),
                        },
                        c => s.push(c),
                    }
                }
                out.push(Token::Str(s));
            }
            c if c.is_whitespace() => {}
            c => {
                let mut s = String::from(c);
                while let Some(c) = chars.next_if(|c| !c.is_whitespace() && !"{}\"".contains(*c)) {
                    s.push(c);
                }
                out.push(Token::Str(s));
            }
        }
    }
    out
}

/// Parses text into its root map. Truncated input yields whatever was read; `None` means the
/// text is malformed or nested too deeply.
fn parse_vdf(text: &str) -> Option<Vdf> {
    let mut root = VdfMap::new();
    // Maps still being read, outermost first, each with its key.
    let mut open: Vec<(String, VdfMap)> = Vec::new();
    let mut key: Option<String> = None;
    for token in vdf_tokens(text) {
        match (token, key.take()) {
            (Token::Str(s), None) => key = Some(s),
            (Token::Str(s), Some(k)) => {
                open.last_mut().map_or(&mut root, |o| &mut o.1).push((k, Vdf::Str(s)));
            }
            (Token::Open, Some(k)) if open.len() < VDF_MAX_DEPTH => open.push((k, VdfMap::new())),
            (Token::Close, None) => {
                let (k, map) = open.pop()?;
                open.last_mut().map_or(&mut root, |o| &mut o.1).push((k, Vdf::Map(map)));
            }
            _ => return None,
        }
    }
    while let Some((k, map)) = open.pop() {
        open.last_mut().map_or(&mut root, |o| &mut o.1).push((k, Vdf::Map(map)));
    }
    Some(Vdf::Map(root))
}

/// Library roots listed in `libraryfolders.vdf` (both the current and the pre-2021 layout).
pub fn parse_steam_library_vdf(text: &str) -> Vec<PathBuf> {
    let Some(root) = parse_vdf(text) else {
        return Vec::new();
    };
    let Some(Vdf::Map(entries)) = root.get("libraryfolders") else {
        return Vec::new();
    };
    entries
        .iter()
        .filter(|(k, _)| k.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|(_, v)| match v {
            Vdf::Str(path) => Some(path.as_str()),
            Vdf::Map(_) => v.str("path"),
        })
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Parses an `appmanifest_<appid>.acf`; `None` if required fields are missing or unsafe.
pub fn parse_steam_manifest_acf(text: &str) -> Option<SteamManifest> {
    let root = parse_vdf(text)?;
    let app = root.get("AppState")?;
    let app_id = app.str("appid")?;
    let install_dir = app.str("installdir")?;
    // The id goes into a launch URI and the folder name into a path.
    let id_ok = !app_id.is_empty() && app_id.bytes().all(|b| b.is_ascii_digit());
    let dir_ok = !matches!(install_dir, "" | "." | "..") && !install_dir.contains(['/', '\\', ':']);
    (id_ok && dir_ok).then(|| SteamManifest {
        app_id: app_id.into(),
        name: app.str("name").filter(|n| !n.is_empty()).unwrap_or(install_dir).into(),
        install_dir: install_dir.into(),
    })
}

/// Runtimes and tools Steam installs alongside games.
fn is_steam_tool(m: &SteamManifest) -> bool {
    m.app_id == "228980"
        || m.name.starts_with("Steamworks Common")
        || m.name.starts_with("Steam Linux Runtime")
        || m.name.starts_with("Proton ")
}

fn discover_steam() -> Vec<DiscoveredGame> {
    let Some(steam) = reg_string(r"Software\Valve\Steam", "SteamPath").map(PathBuf::from) else {
        return Vec::new();
    };
    let mut libraries = [r"steamapps\libraryfolders.vdf", r"config\libraryfolders.vdf"]
        .iter()
        .find_map(|p| read_text(&steam.join(p)))
        .map(|t| parse_steam_library_vdf(&t))
        .unwrap_or_default();
    libraries.push(steam);
    let mut seen = HashSet::new();
    libraries.retain(|l| seen.insert(normalize(&l.to_string_lossy())));
    libraries.iter().flat_map(|l| steam_library_games(l)).collect()
}

fn steam_library_games(library: &Path) -> Vec<DiscoveredGame> {
    let apps = library.join("steamapps");
    files_in(&apps)
        .filter(|p| {
            let n = file_name(p).to_ascii_lowercase();
            n.starts_with("appmanifest_") && n.ends_with(".acf")
        })
        .filter_map(|p| parse_steam_manifest_acf(&read_text(&p)?))
        .filter(|m| !is_steam_tool(m))
        .filter_map(|m| {
            let dir = apps.join("common").join(&m.install_dir);
            if !dir.is_dir() {
                return None;
            }
            let exe = find_game_exe(&dir, &m.name);
            let exe_path = exe.as_deref().map(path_string).unwrap_or_default();
            let working_dir = exe.as_deref().and_then(Path::parent).map(path_string).unwrap_or_else(|| path_string(&dir));
            let direct = !exe_path.is_empty() && !has_anticheat_bootstrap(&dir);
            Some(DiscoveredGame {
                id: format!("steam:{}", m.app_id),
                launch_uri: format!("steam://rungameid/{}", m.app_id),
                exe_name: exe.as_deref().map(file_name).unwrap_or_default(),
                exe_path: exe_path.clone(),
                working_dir,
                launch_args: String::new(),
                icon_path: (!exe_path.is_empty()).then_some(exe_path),
                install_dir: path_string(&dir),
                name: m.name,
                launcher: GameLauncherKind::Steam,
                prefer_direct_exe: direct,
                detected_via: "Steam library".into(),
                ..Default::default()
            })
        })
        .collect()
}

// ---- Epic Games ----------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct EpicItem {
    app_name: String,
    display_name: String,
    install_location: String,
    launch_executable: String,
    main_game_app_name: String,
    app_categories: Vec<String>,
    #[serde(rename = "bIsApplication")]
    is_application: bool,
    #[serde(rename = "bIsIncompleteInstall")]
    is_incomplete: bool,
    /// `"true"` when the title needs an Epic ownership token (Epic DRM) at start.
    ownership_token: serde_json::Value,
}

impl Default for EpicItem {
    fn default() -> Self {
        Self {
            app_name: String::new(),
            display_name: String::new(),
            install_location: String::new(),
            launch_executable: String::new(),
            main_game_app_name: String::new(),
            app_categories: Vec::new(),
            is_application: true,
            is_incomplete: false,
            ownership_token: serde_json::Value::Null,
        }
    }
}

/// Parses an Epic `.item` manifest; `None` for DLC, non-games, partial installs or bad data.
pub fn parse_epic_manifest(json: &str) -> Option<DiscoveredGame> {
    let item: EpicItem = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
    let is_addon = !item.main_game_app_name.is_empty() && item.main_game_app_name != item.app_name;
    let is_other = !item.app_categories.is_empty()
        && !item.app_categories.iter().any(|c| c.eq_ignore_ascii_case("games"));
    if item.app_name.is_empty()
        || item.install_location.is_empty()
        || !item.is_application
        || item.is_incomplete
        || is_addon
        || is_other
    {
        return None;
    }
    let exe = (!item.launch_executable.is_empty())
        .then(|| Path::new(&item.install_location).join(&item.launch_executable));
    let exe_path = exe.as_deref().map(path_string).unwrap_or_default();
    let working_dir = exe
        .as_deref()
        .and_then(Path::parent)
        .map(path_string)
        .unwrap_or_else(|| path_string(Path::new(&item.install_location)));
    let install_path = Path::new(&item.install_location);
    // Epic DRM titles only start with an ownership token the launcher hands over.
    let drm = match &item.ownership_token {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::String(t) => t.eq_ignore_ascii_case("true"),
        _ => false,
    };
    let direct = !exe_path.is_empty()
        && !drm
        && (!install_path.is_dir() || !has_anticheat_bootstrap(install_path));
    Some(DiscoveredGame {
        id: format!("epic:{}", item.app_name),
        launch_uri: format!(
            "com.epicgames.launcher://apps/{}?action=launch&silent=true",
            percent_encode(&item.app_name)
        ),
        exe_name: exe.as_deref().map(file_name).unwrap_or_default(),
        exe_path: exe_path.clone(),
        working_dir,
        launch_args: String::new(),
        icon_path: (!exe_path.is_empty()).then_some(exe_path),
        install_dir: path_string(install_path),
        name: if item.display_name.is_empty() { item.app_name } else { item.display_name },
        launcher: GameLauncherKind::Epic,
        prefer_direct_exe: direct,
        detected_via: "Epic manifest".into(),
        needs_store_client: !direct,
        ..Default::default()
    })
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn discover_epic() -> Vec<DiscoveredGame> {
    let Some(data) = env_dir("ProgramData") else {
        return Vec::new();
    };
    files_in(&data.join(r"Epic\EpicGamesLauncher\Data\Manifests"))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("item")))
        .filter_map(|p| parse_epic_manifest(&read_text(&p)?))
        .filter(|g| Path::new(&g.install_dir).is_dir())
        .collect()
}

// ---- HoYoPlay ------------------------------------------------------------------------------

/// `(game_biz prefix, display name, executables)`.
const HOYO_GAMES: &[(&str, &str, &[&str])] = &[
    ("hk4e", "Genshin Impact", &["GenshinImpact.exe", "YuanShen.exe"]),
    ("hkrpg", "Honkai: Star Rail", &["StarRail.exe"]),
    ("nap", "Zenless Zone Zero", &["ZenlessZoneZero.exe"]),
    ("bh3", "Honkai Impact 3rd", &["BH3.exe"]),
    ("hyg", "Petit Planet", &["PetitPlanet.exe"]),
];
const HOYO_KEYS: [&str; 2] = [r"Software\Cognosphere\HYP", r"Software\miHoYo\HYP"];
/// Registry nesting below the HYP root (`standalone\1_3\<biz>\<channel>\<biz>` is the deepest).
const HOYO_REG_DEPTH: u32 = 6;

/// Title owning `exe`, as `(biz prefix, display name)`.
fn hoyo_title_by_exe(exe: &str) -> Option<(&'static str, &'static str)> {
    HOYO_GAMES
        .iter()
        .find(|(_, _, exes)| exes.iter().any(|e| e.eq_ignore_ascii_case(exe)))
        .map(|&(biz, name, _)| (biz, name))
}

/// Recognises a HoYoPlay game folder by the known executable inside it.
///
/// HoYoverse titles embed their kernel protector (`mhyprot`), so they always need administrator
/// rights; `launcher` is the HoYoPlay launcher used only as a fallback.
fn hoyo_game(dir: &Path, biz: Option<String>, icon: Option<String>, launcher: Option<&Path>) -> Option<DiscoveredGame> {
    let exe = files_in(dir).find(|p| hoyo_title_by_exe(&file_name(p)).is_some() && p.is_file())?;
    let exe_name = file_name(&exe);
    let (prefix, name) = hoyo_title_by_exe(&exe_name)?;
    let exe_path = path_string(&exe);
    let working_dir = exe.parent().map(path_string).unwrap_or_else(|| path_string(dir));
    Some(DiscoveredGame {
        id: format!("hoyoplay:{}", biz.unwrap_or_else(|| prefix.into())),
        name: name.into(),
        exe_name,
        exe_path: exe_path.clone(),
        working_dir,
        launch_args: String::new(),
        install_dir: path_string(dir),
        launch_uri: exe_path.clone(),
        icon_path: icon.filter(|i| Path::new(i).is_file()).or(Some(exe_path)),
        launcher: GameLauncherKind::HoYoPlay,
        prefer_direct_exe: true,
        detected_via: "HoYoPlay".into(),
        kernel_anticheat: true,
        launcher_exe: launcher.filter(|l| l.is_file()).map(path_string).unwrap_or_default(),
        ..Default::default()
    })
}

fn discover_hoyoplay() -> Vec<DiscoveredGame> {
    let mut found = Vec::new();
    let mut roots: Vec<PathBuf> = env_dir("ProgramFiles").map(|p| p.join("HoYoPlay")).into_iter().collect();
    for base in HOYO_KEYS {
        visit_keys(base, HOYO_REG_DEPTH, &mut |key| {
            let value = |name| reg_string(key, name).filter(|v| !v.is_empty());
            if let Some(dir) = value("GameInstallPath") {
                found.push((PathBuf::from(dir), value("GameBiz"), value("GameIconPath")));
            }
            roots.extend(value("InstallPath").map(PathBuf::from));
        });
    }
    let launcher = roots.iter().map(|r| r.join("launcher.exe")).find(|l| l.is_file());
    // Registry entries first: they carry the exact biz id and win de-duplication.
    let mut games: Vec<_> = found
        .into_iter()
        .filter_map(|(dir, biz, icon)| hoyo_game(&dir, biz, icon, launcher.as_deref()))
        .collect();
    for root in &roots {
        games.extend(files_in(&root.join("games")).filter_map(|d| hoyo_game(&d, None, None, launcher.as_deref())));
    }
    games
}

// ---- Kuro Games (Wuthering Waves, Punishing: Gray Raven) -----------------------------------

/// `(slug, title, executables relative to the install root, best first)`.
///
/// Wuthering Waves: `launcher.exe` (root, Kuro launcher) starts `Wuthering Waves Game\Wuthering
/// Waves.exe` (Unreal bootstrapper), which only starts `Client\Binaries\Win64\
/// Client-Win64-Shipping.exe` (the game, with ACE anti-cheat). AetherShell starts the shipping
/// executable itself; the bootstrapper is the fallback for older layouts.
const KURO_GAMES: &[(&str, &str, &[&str])] = &[
    (
        "wuwa",
        "Wuthering Waves",
        &[
            r"Wuthering Waves Game\Client\Binaries\Win64\Client-Win64-Shipping.exe",
            r"Client\Binaries\Win64\Client-Win64-Shipping.exe",
            r"Wuthering Waves Game\Wuthering Waves.exe",
            "Wuthering Waves.exe",
        ],
    ),
    (
        "pgr",
        "Punishing: Gray Raven",
        &[r"Punishing Gray Raven Game\PGR.exe", "PGR.exe"],
    ),
];

/// Arguments the Kuro launcher passes by default (`kr_game_cache\Extend_command_cache.json`:
/// entries with `"default": 1`, e.g. `-krqlv=hd`). Only plain `-flag[=value]` tokens are kept.
pub fn parse_kuro_command_cache(json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    if v.get("commandSwitch").and_then(serde_json::Value::as_i64) == Some(0) {
        return Vec::new();
    }
    let Some(list) = v.get("commandList").and_then(serde_json::Value::as_array) else { return Vec::new() };
    list.iter()
        .filter(|c| c.get("default").and_then(serde_json::Value::as_i64) == Some(1))
        .filter_map(|c| c.get("cmd")?.as_str())
        .flat_map(str::split_whitespace)
        .filter(|t| is_plain_flag(t))
        .map(str::to_string)
        .collect()
}

/// `-name` or `-name=value` with conservative characters only (no quotes, paths or shell syntax).
fn is_plain_flag(t: &str) -> bool {
    t.len() > 1
        && t.len() <= 64
        && t.starts_with('-')
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=.".contains(&b))
}

fn kuro_game_from_dir(dir: &Path) -> Option<DiscoveredGame> {
    for &(slug, title, rels) in KURO_GAMES {
        for rel in rels {
            let exe = dir.join(rel);
            if !exe.is_file() {
                continue;
            }
            let args = read_text(&dir.join(r"kr_game_cache\Extend_command_cache.json"))
                .map(|t| parse_kuro_command_cache(&t))
                .unwrap_or_default();
            let exe_path = path_string(&exe);
            let working_dir = exe.parent().map(path_string).unwrap_or_else(|| path_string(dir));
            let launcher = dir.join("launcher.exe");
            return Some(DiscoveredGame {
                id: format!("kuro:{slug}"),
                name: title.into(),
                exe_name: file_name(&exe),
                exe_path: exe_path.clone(),
                working_dir,
                launch_args: args.join(" "),
                install_dir: path_string(dir),
                launch_uri: exe_path.clone(),
                icon_path: Some(exe_path),
                launcher: GameLauncherKind::Kuro,
                prefer_direct_exe: true,
                detected_via: "Kuro uninstall entry".into(),
                launcher_exe: if launcher.is_file() { path_string(&launcher) } else { String::new() },
                ..Default::default()
            });
        }
    }
    None
}

fn discover_kuro(uninstall: &[UninstallEntry]) -> Vec<DiscoveredGame> {
    let mut dirs_to_check: Vec<PathBuf> = Vec::new();
    for entry in uninstall {
        let lower_name = entry.display_name.to_ascii_lowercase();
        let lower_pub = entry.publisher.to_ascii_lowercase();
        if lower_name.contains("wuthering waves") || lower_name.contains("punishing") || lower_pub.contains("kuro") {
            dirs_to_check.extend(entry.dirs());
        }
    }
    let program_files = env_dir("ProgramFiles");
    for base in fixed_drives().into_iter().chain(program_files) {
        for sub in ["Wuthering Waves", r"Games\Wuthering Waves", r"Kuro Games\Wuthering Waves"] {
            let p = base.join(sub);
            if p.is_dir() {
                dirs_to_check.push(p);
            }
        }
    }
    dirs_to_check.iter().filter(|d| !in_steam_library(d)).filter_map(|d| kuro_game_from_dir(d)).collect()
}

/// Steam copies of publisher-launcher games belong to the Steam source (Steam account / DRM).
fn in_steam_library(dir: &Path) -> bool {
    normalize(&dir.to_string_lossy()).contains(r"\steamapps\common\")
}

// ---- Perfect World / Hotta Studio (Neverness to Everness) ----------------------------------

/// Neverness to Everness installs as `<root>\NTEGlobalLauncher.exe` (launcher, asInvoker) plus a
/// region folder (`NTEGlobal`, `NTETW`, ...) whose `Config\Config.ini` names the client
/// (`Client=NTEGlobalGame.exe`, which logs in and starts `Client\WindowsNoEditor\HT\Binaries\
/// Win64\HTGame.exe` under ACE anti-cheat). AetherShell starts the region client directly.
pub fn nte_game_from_dir(dir: &Path) -> Option<DiscoveredGame> {
    let mut regions: Vec<PathBuf> = files_in(dir).filter(|p| p.join(r"Config\Config.ini").is_file()).collect();
    // `NTEGlobal` first, then any other region folder, deterministically.
    regions.sort_by_key(|p| (!file_name(p).eq_ignore_ascii_case("NTEGlobal"), file_name(p).to_ascii_lowercase()));
    for region in regions {
        let Some(ini) = read_text(&region.join(r"Config\Config.ini")) else { continue };
        let client = ini_value(&ini, "General", "Client").filter(|c| is_bare_exe(c));
        let launcher = ini_value(&ini, "General", "Launcher").filter(|c| is_bare_exe(c));
        let Some(client) = client else { continue };
        let exe = region.join(&client);
        if !exe.is_file() {
            continue;
        }
        let exe_path = path_string(&exe);
        let region_name = file_name(&region);
        let launcher_exe = launcher
            .iter()
            .flat_map(|l| [dir.join(l), region.join(l)])
            .find(|p| p.is_file())
            .map(|p| path_string(&p))
            .unwrap_or_default();
        return Some(DiscoveredGame {
            id: format!("perfectworld:{}", alnum(&region_name)),
            name: "Neverness to Everness".into(),
            exe_name: file_name(&exe),
            exe_path: exe_path.clone(),
            working_dir: path_string(&region),
            launch_args: String::new(),
            install_dir: path_string(dir),
            launch_uri: exe_path.clone(),
            icon_path: Some(exe_path),
            launcher: GameLauncherKind::PerfectWorld,
            prefer_direct_exe: true,
            detected_via: format!("Perfect World {region_name}\\Config.ini"),
            launcher_exe,
            ..Default::default()
        });
    }
    None
}

/// `key=value` in `[section]` of a small INI file (case-insensitive names).
fn ini_value(ini: &str, section: &str, key: &str) -> Option<String> {
    let mut in_section = false;
    for line in ini.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = name.trim().eq_ignore_ascii_case(section);
        } else if in_section {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    return Some(v.trim().to_string()).filter(|v| !v.is_empty());
                }
            }
        }
    }
    None
}

/// A plain `name.exe` (no folders, drive or parent references).
fn is_bare_exe(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".exe") && !name.contains(['\\', '/', ':']) && !name.starts_with('.')
}

fn discover_perfect_world(uninstall: &[UninstallEntry]) -> Vec<DiscoveredGame> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in uninstall {
        let name = entry.display_name.to_ascii_lowercase();
        let publisher = entry.publisher.to_ascii_lowercase();
        let nte = name.contains("neverness") || entry.key.to_ascii_lowercase().starts_with("nte");
        if nte || publisher.contains("n2e entertainment") || publisher.contains("hotta") {
            dirs.extend(entry.dirs());
        }
    }
    let program_files = env_dir("ProgramFiles");
    for base in fixed_drives().into_iter().chain(program_files) {
        for sub in ["Neverness To Everness", r"Games\Neverness To Everness"] {
            let p = base.join(sub);
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    dirs.iter().filter(|d| !in_steam_library(d)).filter_map(|d| nte_game_from_dir(d)).collect()
}

// ---- Hypergryph / Gryphline (Arknights: Endfield) ------------------------------------------

const HYPERGRYPH_GAMES: &[(&str, &str, &[&str])] = &[
    ("endfield", "Arknights: Endfield", &[r"Endfield Game\Endfield.exe", "Endfield.exe"]),
    ("exastris", "Ex Astris", &["ExAstris.exe"]),
];

fn hypergryph_game_from_dir(dir: &Path) -> Option<DiscoveredGame> {
    for &(slug, title, rels) in HYPERGRYPH_GAMES {
        for rel in rels {
            let exe = dir.join(rel);
            if exe.is_file() {
                let exe_path = path_string(&exe);
                let working_dir = exe.parent().map(path_string).unwrap_or_else(|| path_string(dir));
                return Some(DiscoveredGame {
                    id: format!("hypergryph:{slug}"),
                    name: title.into(),
                    exe_name: file_name(&exe),
                    exe_path: exe_path.clone(),
                    working_dir,
                    launch_args: String::new(),
                    install_dir: path_string(dir),
                    launch_uri: exe_path.clone(),
                    icon_path: Some(exe_path),
                    launcher: GameLauncherKind::Hypergryph,
                    prefer_direct_exe: true,
                    detected_via: "Gryphline".into(),
                    ..Default::default()
                });
            }
        }
    }
    None
}

fn discover_hypergryph(uninstall: &[UninstallEntry]) -> Vec<DiscoveredGame> {
    let mut dirs_to_check: Vec<PathBuf> = Vec::new();
    for entry in uninstall {
        let lower_name = entry.display_name.to_ascii_lowercase();
        let lower_pub = entry.publisher.to_ascii_lowercase();
        if lower_name.contains("endfield") || lower_pub.contains("gryphline") || lower_pub.contains("hypergryph") {
            dirs_to_check.extend(entry.dirs());
        }
    }
    for key_base in [r"Software\GRYPHLINE", r"Software\Hypergryph"] {
        visit_keys(key_base, 4, &mut |key| {
            for val in ["InstallPath", "GameInstallPath", "Path"] {
                if let Some(p) = reg_string(key, val).filter(|s| !s.is_empty()) {
                    dirs_to_check.push(PathBuf::from(p));
                }
            }
        });
    }
    dirs_to_check.iter().filter(|d| !in_steam_library(d)).filter_map(|d| hypergryph_game_from_dir(d)).collect()
}

// ---- GOG Galaxy ----------------------------------------------------------------------------

fn discover_gog() -> Vec<DiscoveredGame> {
    let mut games = Vec::new();
    let base = r"SOFTWARE\WOW6432Node\GOG.com\Games";
    for sub in subkeys_in(HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY, base) {
        let key = format!(r"{base}\{sub}");
        let read = |v| reg_string_in(HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY, &key, v);
        let Some(name) = read("gameName").filter(|s| !s.is_empty()) else { continue };
        let install_dir = read("path").unwrap_or_default();
        let exe_raw = read("exe").unwrap_or_default();
        let exe_path = if !exe_raw.is_empty() && Path::new(&exe_raw).is_file() {
            exe_raw
        } else if !install_dir.is_empty() {
            find_game_exe(Path::new(&install_dir), &name).as_deref().map(path_string).unwrap_or_default()
        } else {
            String::new()
        };
        if exe_path.is_empty() {
            continue;
        }
        let working_dir = read("workingDir")
            .filter(|s| !s.is_empty())
            .or_else(|| Path::new(&exe_path).parent().map(path_string))
            .unwrap_or_else(|| install_dir.clone());
        let launch_args = read("launchParam").unwrap_or_default();
        games.push(DiscoveredGame {
            id: format!("gog:{sub}"),
            name,
            exe_name: file_name(Path::new(&exe_path)),
            exe_path: exe_path.clone(),
            working_dir,
            launch_args,
            install_dir,
            launch_uri: exe_path.clone(),
            icon_path: Some(exe_path),
            launcher: GameLauncherKind::Gog,
            prefer_direct_exe: true,
            detected_via: "GOG Galaxy".into(),
            ..Default::default()
        });
    }
    games
}

// ---- Xbox / Game Pass (`<Drive>:\XboxGames\*\Content\MicrosoftGame.config`) ----------------

/// Parses `<DisplayName>` / `DefaultDisplayName` and `<Executable Name="..."/>` from a GDK
/// `MicrosoftGame.config` XML file without pulling in an XML crate.
pub fn parse_xbox_game_config(xml: &str) -> Option<(String, String)> {
    let attr = |tag_hint: &str, name: &str| -> Option<String> {
        let pos = xml.find(tag_hint)?;
        let tail = &xml[pos..xml.len().min(pos + 2048)];
        let pat = format!("{name}=\"");
        let start = tail.find(&pat)? + pat.len();
        let end = tail[start..].find('"')?;
        let val = tail[start..start + end].trim();
        (!val.is_empty()).then(|| val.to_string())
    };
    let exe = attr("<Executable", "Name")?;
    let title = attr("<ShellVisuals", "DefaultDisplayName")
        .or_else(|| attr("<Identity", "Name"))
        .unwrap_or_else(|| {
            Path::new(&exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| exe.clone())
        });
    Some((title, exe))
}

/// `(identity name, publisher, executable id)` of a GDK `MicrosoftGame.config`.
pub fn parse_xbox_identity(xml: &str) -> Option<(String, String, String)> {
    let attr = |tag: &str, name: &str| -> Option<String> {
        let pos = xml.find(tag)?;
        let tail = &xml[pos..xml.len().min(pos + 2048)];
        let end = tail.find('>').unwrap_or(tail.len());
        let tag_text = &tail[..end];
        let pat = format!(" {name}=\"");
        let start = tag_text.find(&pat)? + pat.len();
        let len = tag_text[start..].find('"')?;
        Some(tag_text[start..start + len].trim().to_string()).filter(|v| !v.is_empty())
    };
    let id = attr("<Executable", "Id").unwrap_or_else(|| "Game".into());
    let ok = |v: &str| v.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c));
    let name = attr("<Identity", "Name").filter(|n| ok(n))?;
    (ok(&id)).then_some(())?;
    Some((name, attr("<Identity", "Publisher")?, id))
}

/// Package family name `Name_<publisherId>`: the publisher id is the first 8 bytes of SHA-256
/// over the UTF-16LE publisher, as 13 base-32 digits (`0-9a-z` without `i l o u`).
pub fn package_family_name(name: &str, publisher: &str) -> Option<String> {
    use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let utf16: Vec<u8> = publisher.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut digest = [0u8; 32];
    // SAFETY: pseudo-handle algorithm, valid input and output slices.
    if unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, &utf16, &mut digest) }.is_err() {
        return None;
    }
    let bits = u64::from_be_bytes(digest[..8].try_into().ok()?);
    const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
    // 64 bits plus one zero bit = 13 groups of 5.
    let wide = u128::from(bits) << 1;
    let id: String = (0..13).rev().map(|i| ALPHABET[((wide >> (i * 5)) & 31) as usize] as char).collect();
    Some(format!("{name}_{id}"))
}

fn discover_xbox() -> Vec<DiscoveredGame> {
    let mut games = Vec::new();
    for drive in fixed_drives() {
        let root = drive.join("XboxGames");
        if !root.is_dir() {
            continue;
        }
        for folder in files_in(&root).filter(|p| p.is_dir()) {
            let content = folder.join("Content");
            let cfg_path = content.join("MicrosoftGame.config");
            let Some(xml) = read_text(&cfg_path) else { continue };
            let Some((name, exe_rel)) = parse_xbox_game_config(&xml) else { continue };
            let exe = content.join(&exe_rel);
            let exe_path = if exe.is_file() {
                path_string(&exe)
            } else {
                find_game_exe(&content, &name).as_deref().map(path_string).unwrap_or_default()
            };
            if exe_path.is_empty() {
                continue;
            }
            let working_dir = Path::new(&exe_path).parent().map(path_string).unwrap_or_else(|| path_string(&content));
            // Store packages need their license: start them through their AppsFolder entry.
            let aumid = parse_xbox_identity(&xml)
                .and_then(|(n, p, id)| Some(format!(r"shell:AppsFolder\{}!{id}", package_family_name(&n, &p)?)));
            let store = aumid.is_some();
            games.push(DiscoveredGame {
                id: format!("xbox:{}", alnum(&name)),
                name,
                exe_name: file_name(Path::new(&exe_path)),
                exe_path: exe_path.clone(),
                working_dir,
                launch_args: String::new(),
                install_dir: path_string(&folder),
                launch_uri: aumid.unwrap_or_else(|| exe_path.clone()),
                icon_path: Some(exe_path),
                launcher: GameLauncherKind::Xbox,
                prefer_direct_exe: !store,
                needs_store_client: store,
                detected_via: "Xbox MicrosoftGame.config".into(),
                ..Default::default()
            });
        }
    }
    games
}

// ---- Riot Games ----------------------------------------------------------------------------

fn discover_riot(uninstall: &[UninstallEntry]) -> Vec<DiscoveredGame> {
    let Some(data) = env_dir("ProgramData") else { return Vec::new() };
    let installs_path = data.join(r"Riot Games\RiotClientInstalls.json");
    let client_exe = read_text(&installs_path)
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            ["rc_live", "rc_default", "rc_beta"]
                .iter()
                .find_map(|k| v.get(k)?.as_str().map(str::to_string))
        })
        .filter(|p| Path::new(p).is_file());

    let mut games = Vec::new();
    let known = [
        ("valorant", "VALORANT", "valorant", "VALORANT-Win64-Shipping.exe"),
        ("league_of_legends", "League of Legends", "league_of_legends", "LeagueClient.exe"),
        ("2xko", "2XKO", "lion", "2XKO.exe"),
    ];
    for entry in uninstall {
        let lower = entry.display_name.to_ascii_lowercase();
        let pub_l = entry.publisher.to_ascii_lowercase();
        if !pub_l.contains("riot") && !lower.contains("valorant") && !lower.contains("league of legends") {
            continue;
        }
        let matched = known.iter().find(|(_, title, _, _)| lower.contains(&title.to_ascii_lowercase()));
        let Some(&(slug, title, product_id, default_exe)) = matched else { continue };
        let install_dir = entry.dirs().first().map(|d| path_string(d)).unwrap_or_default();
        let found_exe = (!install_dir.is_empty())
            .then(|| find_game_exe(Path::new(&install_dir), title))
            .flatten();
        let exe_path = found_exe.as_deref().map(path_string).unwrap_or_default();
        let (launch_uri, launch_args) = match &client_exe {
            Some(rc) => (rc.clone(), format!("--launch-product={product_id} --launch-patchline=live")),
            None => (exe_path.clone(), String::new()),
        };
        if launch_uri.is_empty() {
            continue;
        }
        games.push(DiscoveredGame {
            id: format!("riot:{slug}"),
            name: title.into(),
            exe_name: found_exe.as_deref().map(file_name).unwrap_or_else(|| default_exe.into()),
            exe_path: exe_path.clone(),
            working_dir: if !install_dir.is_empty() { install_dir.clone() } else { String::new() },
            launch_args,
            install_dir,
            launch_uri,
            icon_path: (!exe_path.is_empty()).then_some(exe_path).or_else(|| client_exe.clone()),
            launcher: GameLauncherKind::Riot,
            // Riot Vanguard / Riot Client handles auth & anti-cheat.
            prefer_direct_exe: false,
            needs_store_client: true,
            kernel_anticheat: true,
            detected_via: "Riot Client".into(),
            ..Default::default()
        });
    }
    games
}

// ---- Battle.net, Ubisoft Connect, EA App ---------------------------------------------------

fn discover_battlenet(uninstall: &[UninstallEntry]) -> Vec<DiscoveredGame> {
    discover_uninstall_publisher(uninstall, GameLauncherKind::BattleNet, "battlenet", &["blizzard entertainment"], &["battle.net"])
}

fn discover_ea(uninstall: &[UninstallEntry]) -> Vec<DiscoveredGame> {
    discover_uninstall_publisher(uninstall, GameLauncherKind::Ea, "ea", &["electronic arts"], &["ea app", "origin"])
}

fn discover_ubisoft() -> Vec<DiscoveredGame> {
    let mut games = Vec::new();
    let base = r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs";
    for sub in subkeys_in(HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY, base) {
        let key = format!(r"{base}\{sub}");
        let Some(dir_s) = reg_string_in(HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY, &key, "InstallDir")
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let dir = Path::new(&dir_s);
        if !dir.is_dir() {
            continue;
        }
        let name = file_name(dir);
        let exe = find_game_exe(dir, &name);
        let exe_path = exe.as_deref().map(path_string).unwrap_or_default();
        let working_dir = exe.as_deref().and_then(Path::parent).map(path_string).unwrap_or_else(|| path_string(dir));
        let direct = !exe_path.is_empty() && !has_anticheat_bootstrap(dir);
        games.push(DiscoveredGame {
            id: format!("ubisoft:{sub}"),
            name,
            exe_name: exe.as_deref().map(file_name).unwrap_or_default(),
            exe_path: exe_path.clone(),
            working_dir,
            launch_args: String::new(),
            install_dir: path_string(dir),
            launch_uri: format!("uplay://launch/{sub}/0"),
            icon_path: (!exe_path.is_empty()).then_some(exe_path),
            launcher: GameLauncherKind::Ubisoft,
            prefer_direct_exe: direct,
            detected_via: "Ubisoft Connect".into(),
            ..Default::default()
        });
    }
    games
}

fn discover_uninstall_publisher(
    uninstall: &[UninstallEntry],
    launcher: GameLauncherKind,
    prefix: &str,
    publishers: &[&str],
    skip_titles: &[&str],
) -> Vec<DiscoveredGame> {
    let mut games = Vec::new();
    for entry in uninstall {
        let pub_l = entry.publisher.to_ascii_lowercase();
        let name_l = entry.display_name.to_ascii_lowercase();
        if !publishers.iter().any(|p| pub_l.contains(p)) {
            continue;
        }
        if skip_titles.iter().any(|s| name_l == *s || name_l.starts_with(&format!("{s} "))) {
            continue;
        }
        let Some(dir) = entry.dirs().into_iter().next() else { continue };
        let dir = dir.as_path();
        let Some(exe) = find_game_exe(dir, &entry.display_name) else { continue };
        let exe_path = path_string(&exe);
        let working_dir = exe.parent().map(path_string).unwrap_or_else(|| path_string(dir));
        let direct = !has_anticheat_bootstrap(dir);
        games.push(DiscoveredGame {
            id: format!("{prefix}:{}", alnum(&entry.display_name)),
            name: entry.display_name.clone(),
            exe_name: file_name(&exe),
            exe_path: exe_path.clone(),
            working_dir,
            launch_args: String::new(),
            install_dir: path_string(dir),
            launch_uri: exe_path.clone(),
            icon_path: Some(exe_path),
            launcher,
            prefer_direct_exe: direct,
            detected_via: format!("Uninstall entry ({})", entry.publisher.trim()),
            ..Default::default()
        });
    }
    games
}

// ---- Custom directories --------------------------------------------------------------------

/// Each configured directory is a game if it directly contains a game executable (excluding
/// launchers/installers); otherwise each of its subdirectories is checked.
fn discover_custom(dirs: &[String]) -> Vec<DiscoveredGame> {
    let mut games = Vec::new();
    for dir in dirs.iter().map(|d| Path::new(d.trim())).filter(|d| d.is_absolute()) {
        let has_exe = files_in(dir).any(|p| is_game_exe(&file_name(&p)) && p.is_file());
        if has_exe {
            games.extend(custom_game(dir));
        } else {
            games.extend(files_in(dir).filter(|p| p.is_dir()).filter_map(|p| custom_game(&p)));
        }
    }
    games
}

fn custom_game(dir: &Path) -> Option<DiscoveredGame> {
    let name = file_name(dir);
    let exe = find_game_exe(dir, &name)?;
    let exe_path = path_string(&exe);
    let working_dir = exe.parent().map(path_string).unwrap_or_else(|| path_string(dir));
    Some(DiscoveredGame {
        id: format!("custom:{}", normalize(&exe_path)),
        name: if name.is_empty() { exe.file_stem()?.to_string_lossy().into_owned() } else { name },
        exe_name: file_name(&exe),
        exe_path: exe_path.clone(),
        working_dir,
        launch_args: String::new(),
        install_dir: path_string(dir),
        launch_uri: exe_path.clone(),
        icon_path: Some(exe_path),
        launcher: GameLauncherKind::Custom,
        prefer_direct_exe: true,
        detected_via: "Custom folder".into(),
        ..Default::default()
    })
}

// ---- Heuristics: engine layouts and game publishers ----------------------------------------

/// Publishers (lowercase substrings) whose Uninstall entries are games or game launchers.
const GAME_PUBLISHERS: &[&str] = &[
    "kuro", "hotta", "perfect world", "n2e entertainment", "hypergryph", "gryphline", "netease",
    "tencent", "level infinite", "garena", "cognosphere", "mihoyo", "hoyoverse", "nexon",
    "smilegate", "pearl abyss", "kakao games", "krafton", "ncsoft", "square enix", "bandai namco",
    "capcom", "sega", "cd projekt", "fromsoftware", "bethesda", "rockstar games", "2k",
    "wargaming", "gaijin", "digital extremes", "grinding gear", "papergames", "infold",
    "yostar", "nikke", "shift up", "seasun", "kingsoft", "iqiyi games", "lilith", "moonton",
];

/// Uninstall display-name fragments that are never games even from a game publisher.
const NOT_GAMES: &[&str] = &[
    "launcher", "redistributable", "runtime", "sdk", "driver", "anti-cheat", "anticheat",
    "updater", "toolkit", "editor", "benchmark",
];
/// Store / launcher products matched by their whole display name.
const NOT_GAMES_EXACT: &[&str] = &["hoyoplay", "steam", "epic games", "ea app", "ubisoft connect", "battle.net", "gog galaxy"];

/// What marks `dir` as a game install, looking at its own entries and those one level down.
/// Cheap: one `read_dir` of `dir` plus a few `stat`s per child folder.
pub fn engine_marker(dir: &Path) -> Option<&'static str> {
    let entries: Vec<(String, bool)> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .take(512)
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().is_ok_and(|t| t.is_dir())))
        .collect();
    let lower: Vec<(String, bool)> = entries.iter().map(|(n, d)| (n.to_ascii_lowercase(), *d)).collect();
    let has_file = |name: &str| lower.iter().any(|(n, d)| !d && n == name);
    if has_file("unityplayer.dll") {
        return Some("Unity layout");
    }
    // `<Game>.exe` next to `<Game>_Data`.
    if lower.iter().any(|(n, d)| *d && n.strip_suffix("_data").is_some_and(|stem| has_file(&format!("{stem}.exe")))) {
        return Some("Unity layout");
    }
    if lower.iter().any(|(n, d)| !d && n.ends_with("-win64-shipping.exe")) {
        return Some("Unreal layout");
    }
    if has_file("microsoftgame.config") || dir.join(r"Content\MicrosoftGame.config").is_file() {
        return Some("GDK MicrosoftGame.config");
    }
    let unreal_at = |p: &Path| p.join(r"Engine\Binaries").is_dir() || p.join(r"Engine\Config").is_dir();
    if unreal_at(dir) {
        return Some("Unreal layout");
    }
    for (name, is_dir) in entries.iter().filter(|e| e.1).take(48) {
        if !*is_dir {
            continue;
        }
        let n = name.to_ascii_lowercase();
        if ANTICHEAT_DIRS.contains(&n.as_str()) {
            return Some("Anti-cheat folder");
        }
        let child = dir.join(name);
        // `<Root>\<Game> Game\Engine` (Kuro) or `<Root>\Client\WindowsNoEditor\Engine` (Hotta).
        if unreal_at(&child) || unreal_at(&child.join("WindowsNoEditor")) {
            return Some("Unreal layout");
        }
        if child.join("Content").join("MicrosoftGame.config").is_file() {
            return Some("GDK MicrosoftGame.config");
        }
    }
    None
}

/// `true` when `dir` (or a parent/child of it) is already claimed by an earlier source.
fn overlaps(claimed: &[String], dir: &str) -> bool {
    let d = normalize(dir);
    claimed.iter().any(|c| {
        c == &d || c.starts_with(&format!("{d}\\")) || d.starts_with(&format!("{c}\\"))
    })
}

fn heuristic_game(dir: &Path, name: &str, via: String) -> Option<DiscoveredGame> {
    let exe = find_game_exe(dir, name)?;
    let exe_path = path_string(&exe);
    let title = if name.trim().is_empty() { file_name(dir) } else { name.trim().to_string() };
    Some(DiscoveredGame {
        id: format!("heuristic:{}", alnum(&title)),
        name: title,
        exe_name: file_name(&exe),
        working_dir: exe.parent().map(path_string).unwrap_or_else(|| path_string(dir)),
        launch_uri: exe_path.clone(),
        icon_path: Some(exe_path.clone()),
        exe_path,
        install_dir: path_string(dir),
        launcher: GameLauncherKind::Custom,
        prefer_direct_exe: true,
        detected_via: via,
        ..Default::default()
    })
}

/// Games no store manifest knows about: Uninstall entries from game publishers or pointing at an
/// engine layout, and top-level folders of `<drive>\Games` / `Program Files` with an engine
/// layout. Folders already `claimed` by a store source (or nested in one) are skipped.
fn discover_heuristic(uninstall: &[UninstallEntry], claimed: &[String]) -> Vec<DiscoveredGame> {
    let mut claimed = claimed.to_vec();
    let mut games = Vec::new();
    for entry in uninstall {
        let name_l = entry.display_name.to_ascii_lowercase();
        if NOT_GAMES.iter().any(|n| name_l.contains(n)) || NOT_GAMES_EXACT.contains(&name_l.trim()) {
            continue;
        }
        let publisher = entry.publisher.to_ascii_lowercase();
        let by_publisher = GAME_PUBLISHERS.iter().any(|p| publisher.contains(p));
        for dir in entry.dirs() {
            let dir_s = path_string(&dir);
            if overlaps(&claimed, &dir_s) {
                continue;
            }
            let via = match engine_marker(&dir) {
                Some(marker) => format!("{marker} (Uninstall entry)"),
                None if by_publisher => format!("Uninstall entry ({})", entry.publisher.trim()),
                None => continue,
            };
            if let Some(g) = heuristic_game(&dir, &entry.display_name, via) {
                claimed.push(normalize(&dir_s));
                games.push(g);
                break;
            }
        }
    }
    for root in library_roots() {
        for dir in files_in(&root).filter(|p| p.is_dir()).take(400) {
            let dir_s = path_string(&dir);
            if overlaps(&claimed, &dir_s) || is_noise(&file_name(&dir)) {
                continue;
            }
            let Some(marker) = engine_marker(&dir) else { continue };
            if let Some(g) = heuristic_game(&dir, &file_name(&dir), marker.into()) {
                claimed.push(normalize(&dir_s));
                games.push(g);
            }
        }
    }
    games
}

/// Folders whose direct children are commonly whole games.
fn library_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for drive in fixed_drives() {
        for sub in ["Games", "Program Files", "Program Files (x86)", r"Program Files\Games"] {
            let p = drive.join(sub);
            if p.is_dir() {
                roots.push(p);
            }
        }
    }
    roots
}

/// Folder names of kernel-level anti-cheat / protection components (lowercase).
const ANTICHEAT_DIRS: &[&str] =
    &["anticheatexpert", "easyanticheat", "easyanticheat_eos", "battleye", "xigncode", "xigncode3", "gameguard", "nprotect", "wellbia"];

/// Directories never worth descending into while looking for anti-cheat (big asset trees).
const ASSET_DIRS: &[&str] = &["content", "paks", "streamingassets", "persistent", "movies", "audio", "videos", "webcaches"];

/// `true` when a kernel anti-cheat or protection driver ships with the game: an anti-cheat
/// folder, a `*.sys` driver, `start_protected_game.exe` or Vanguard's `vgc.exe`. Bounded walk.
pub fn has_kernel_anticheat(root: &Path) -> bool {
    let mut queue = VecDeque::from([(root.to_path_buf(), 0u32)]);
    let mut budget = 3000usize;
    while let Some((cur, depth)) = queue.pop_front() {
        for entry in fs::read_dir(&cur).into_iter().flatten().flatten() {
            if budget == 0 {
                return false;
            }
            budget -= 1;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if ANTICHEAT_DIRS.contains(&name.as_str()) {
                    return true;
                }
                if depth < 6 && !ASSET_DIRS.contains(&name.as_str()) && !name.ends_with("_data") {
                    queue.push_back((entry.path(), depth + 1));
                }
            } else if name.ends_with(".sys") || name == "start_protected_game.exe" || name == "vgc.exe" {
                return true;
            }
        }
    }
    false
}

// ---- Executable selection ------------------------------------------------------------------

/// Deep enough for Unreal's `<Root>\<Game>\Binaries\Win64\<Game>-Win64-Shipping.exe` and
/// nested Kuro / Hypergryph / Steam folder layouts.
const EXE_MAX_DEPTH: u32 = 5;
/// Directory entries examined per game, bounding time on huge installs.
const EXE_MAX_ENTRIES: usize = 5000;

/// Substrings marking helper executables, bootstrappers, and folders that never hold the game itself.
const NOISE: &[&str] = &[
    "unins", "crash", "setup", "install", "redist", "dxweb", "dxsetup", "vcredist", "helper",
    "anticheat", "easyanticheat", "eac_", "battleye", "beservice", "start_protected_game",
    "report", "updater", "patcher", "bootstrap", "launcher", "dotnet", "cefview", "webengine",
    "webview", "subprocess", "benchmark", "prereq", "ueprereq", "overlay",
];

/// True when `dir` contains a kernel anti-cheat bootstrapper (EAC / BattlEye / `start_protected_game`)
/// that typically requires launching through the storefront URI rather than invoking the game `.exe` directly.
fn has_anticheat_bootstrap(dir: &Path) -> bool {
    let mut queue = VecDeque::from([(dir.to_path_buf(), 0u32)]);
    let mut budget = 600usize;
    while let Some((cur, depth)) = queue.pop_front() {
        for entry in fs::read_dir(&cur).into_iter().flatten().flatten() {
            if budget == 0 {
                return false;
            }
            budget -= 1;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name == "start_protected_game.exe"
                || name.contains("easyanticheat")
                || name.contains("battleye")
                || name.ends_with("_be.exe")
                || name == "beservice.exe"
            {
                return true;
            }
            if depth < 2 && entry.file_type().is_ok_and(|t| t.is_dir()) {
                queue.push_back((entry.path(), depth + 1));
            }
        }
    }
    false
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn is_noise(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    NOISE.iter().any(|x| n.contains(x))
}

fn is_game_exe(name: &str) -> bool {
    name.len() > 4 && name.to_ascii_lowercase().ends_with(".exe") && !is_noise(name)
}

fn alnum(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Ranks candidate executables; higher is better, with file size as the tie-breaker.
fn exe_rank(exe: &str, game: &str, size: u64) -> (i32, u64) {
    let stem = alnum(exe.get(..exe.len().saturating_sub(4)).unwrap_or(exe));
    let game = alnum(game);
    let mut score = 0;
    if stem.len() >= 3 && !game.is_empty() && (game.contains(&stem) || stem.contains(&game)) {
        score += 4;
    }
    if stem.ends_with("shipping") {
        // Unreal's real game process, as opposed to its root bootstrapper.
        score += 5;
    }
    if stem.contains("launcher") || stem.starts_with("start") {
        score -= 3;
    }
    (score, size)
}

/// Best guess at the main game executable under `dir` (bounded breadth-first search).
fn find_game_exe(dir: &Path, game: &str) -> Option<PathBuf> {
    let mut queue = VecDeque::from([(dir.to_path_buf(), 0u32)]);
    let mut budget = EXE_MAX_ENTRIES;
    let mut best: Option<((i32, u64), PathBuf)> = None;
    while let Some((current, depth)) = queue.pop_front() {
        for entry in fs::read_dir(&current).into_iter().flatten().flatten() {
            if budget == 0 {
                return best.map(|b| b.1);
            }
            budget -= 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            // Links and junctions report neither dir nor file, so they are never followed.
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if depth < EXE_MAX_DEPTH && !is_noise(&name) {
                    queue.push_back((entry.path(), depth + 1));
                }
            } else if kind.is_file() && is_game_exe(&name) {
                let rank = exe_rank(&name, game, entry.metadata().map_or(0, |m| m.len()));
                if best.as_ref().is_none_or(|(b, _)| rank > *b) {
                    best = Some((rank, entry.path()));
                }
            }
        }
    }
    best.map(|b| b.1)
}

fn fixed_drives() -> Vec<PathBuf> {
    let mut out = Vec::new();
    // SAFETY: stateless bitmask query.
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let w = HSTRING::from(&root);
        // SAFETY: NUL-terminated root path.
        if unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } == DRIVE_FIXED_TYPE {
            out.push(PathBuf::from(root));
        }
    }
    out
}

#[derive(Debug, Clone, Default)]
struct UninstallEntry {
    /// Subkey name (`NTEGlobal`, `KRInstall Wuthering Waves Overseas`, `Steam App 4732690`).
    key: String,
    display_name: String,
    publisher: String,
    install_location: String,
    /// Non-standard `InstallPath` (Kuro's installer writes this instead of `InstallLocation`).
    install_path: String,
    display_icon: String,
    uninstall_string: String,
}

impl UninstallEntry {
    /// Existing folders this entry points at: `InstallLocation`, `InstallPath`, then the folders
    /// of `DisplayIcon` and `UninstallString` executables (first occurrence only).
    fn dirs(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let from_exe = |v: &str| exe_of_command(v).and_then(|e| e.parent().map(Path::to_path_buf));
        let candidates = [
            (!self.install_location.trim().is_empty()).then(|| PathBuf::from(self.install_location.trim().trim_matches('"'))),
            (!self.install_path.trim().is_empty()).then(|| PathBuf::from(self.install_path.trim().trim_matches('"'))),
            from_exe(&self.display_icon),
            from_exe(&self.uninstall_string),
        ];
        for dir in candidates.into_iter().flatten() {
            let norm = normalize(&dir.to_string_lossy());
            if dir.is_absolute() && dir.is_dir() && !out.iter().any(|d| normalize(&d.to_string_lossy()) == norm) {
                out.push(dir);
            }
        }
        out
    }
}

/// The executable of a registry command / icon value: `"C:\a b\x.exe" /S`, `C:\x.exe,0`.
fn exe_of_command(value: &str) -> Option<PathBuf> {
    let v = value.trim();
    let path = if let Some(rest) = v.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        let lower = v.to_ascii_lowercase();
        let end = lower.find(".exe").map(|i| i + 4)?;
        &v[..end]
    };
    let p = PathBuf::from(path.trim());
    (p.is_absolute() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))).then_some(p)
}

fn read_uninstall_entries() -> Vec<UninstallEntry> {
    let hives = [
        (HKEY_CURRENT_USER, KEY_READ, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_64KEY, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];
    let mut out = Vec::new();
    for (root, sam, base) in hives {
        for sub in subkeys_in(root, sam, base) {
            let key = format!(r"{base}\{sub}");
            let Some(display_name) = reg_string_in(root, sam, &key, "DisplayName").filter(|s| !s.is_empty()) else {
                continue;
            };
            let read = |v| reg_string_in(root, sam, &key, v).unwrap_or_default();
            out.push(UninstallEntry {
                display_name,
                publisher: read("Publisher"),
                install_location: read("InstallLocation"),
                install_path: read("InstallPath"),
                display_icon: read("DisplayIcon"),
                uninstall_string: read("UninstallString"),
                key: sub,
            });
        }
    }
    out
}

// ---- Registry (HKCU / HKLM, read-only) -----------------------------------------------------

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: opened by RegOpenKeyExW and closed exactly once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn reg_string(key: &str, value: &str) -> Option<String> {
    reg_string_in(HKEY_CURRENT_USER, KEY_READ, key, value)
}

fn reg_string_in(root: HKEY, sam: REG_SAM_FLAGS, key: &str, value: &str) -> Option<String> {
    let mut raw = HKEY::default();
    // SAFETY: `raw` is closed by `RegKey` on drop.
    if unsafe { RegOpenKeyExW(root, &HSTRING::from(key), None, sam, &mut raw) } != ERROR_SUCCESS {
        return None;
    }
    let opened = RegKey(raw);
    let value = HSTRING::from(value);
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut bytes = 0u32;
    // SAFETY: size query only; no data buffer is passed.
    let r = unsafe { RegGetValueW(opened.0, None, &value, flags, None, None, Some(&mut bytes)) };
    if r != ERROR_SUCCESS || bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    bytes = (buf.len() * 2) as u32;
    // SAFETY: `bytes` is the buffer's size in bytes; RegGetValueW NUL-terminates REG_SZ data.
    let r = unsafe {
        RegGetValueW(opened.0, None, &value, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn subkeys(key: &str) -> Vec<String> {
    subkeys_in(HKEY_CURRENT_USER, KEY_READ, key)
}

fn subkeys_in(root: HKEY, sam: REG_SAM_FLAGS, key: &str) -> Vec<String> {
    let mut raw = HKEY::default();
    // SAFETY: `raw` is only used, via the guard, after success.
    let r = unsafe { RegOpenKeyExW(root, &HSTRING::from(key), None, sam, &mut raw) };
    if r != ERROR_SUCCESS {
        return Vec::new();
    }
    let opened = RegKey(raw);
    let mut out = Vec::new();
    // Registry key names are at most 255 characters.
    let mut buf = [0u16; 256];
    for i in 0.. {
        let mut len = buf.len() as u32;
        // SAFETY: `len` is the buffer capacity in characters and is updated to the length written.
        let r = unsafe {
            RegEnumKeyExW(opened.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None)
        };
        if r != ERROR_SUCCESS {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

/// Calls `f` for `key` and its descendants down to `depth` levels.
fn visit_keys(key: &str, depth: u32, f: &mut dyn FnMut(&str)) {
    f(key);
    if depth > 0 {
        for sub in subkeys(key) {
            visit_keys(&format!("{key}\\{sub}"), depth - 1, f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Temporary directory removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("aether-games-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn file(&self, rel: &str, contents: impl AsRef<[u8]>) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, contents).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const LIBRARIES: &str = r#"
"libraryfolders"
{
	"contentstatsid"		"-123"
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"apps"
		{
			"228980"		"159585466"
		}
	}
	// second drive
	"1"
	{
		"path"		"D:\\Steam \"Library\""
	}
}
"#;

    const ACF: &str = r#"
"AppState"
{
	"appid"		"1245620"
	"LauncherPath"		"C:\\Program Files (x86)\\Steam\\steam.exe"
	"name"		"ELDEN RING"
	"StateFlags"		"4"
	"installdir"		"ELDEN RING"
	"InstalledDepots"
	{
		"1245621"
		{
			"manifest"		"1925130620768035844"
		}
	}
	"UserConfig"
	{
		"name"		"nested"
	}
}
"#;

    #[test]
    fn library_vdf_current_layout() {
        assert_eq!(
            parse_steam_library_vdf(LIBRARIES),
            [PathBuf::from(r"C:\Program Files (x86)\Steam"), PathBuf::from(r#"D:\Steam "Library""#)]
        );
    }

    #[test]
    fn library_vdf_legacy_layout() {
        let text = r#""LibraryFolders" { "TimeNextStatsReport" "157" "1" "E:\\Games" "2" "F:\\Steam" }"#;
        assert_eq!(parse_steam_library_vdf(text), [PathBuf::from(r"E:\Games"), PathBuf::from(r"F:\Steam")]);
    }

    #[test]
    fn library_vdf_tolerates_bad_input() {
        for bad in ["", "garbage", "}", "{", r#""libraryfolders" "x""#, r#""a" { "b" }"#] {
            assert!(parse_steam_library_vdf(bad).is_empty(), "{bad}");
        }
        let truncated = r#""libraryfolders" { "0" { "path" "C:\\Steam" "apps" { "1"#;
        assert_eq!(parse_steam_library_vdf(truncated), [PathBuf::from(r"C:\Steam")]);
        assert!(parse_vdf(&"\"a\" { ".repeat(50_000)).is_none());
    }

    #[test]
    fn acf_reads_top_level_fields() {
        let m = parse_steam_manifest_acf(ACF).unwrap();
        assert_eq!(m.app_id, "1245620");
        assert_eq!(m.name, "ELDEN RING");
        assert_eq!(m.install_dir, "ELDEN RING");
        let unnamed = parse_steam_manifest_acf(r#""AppState"{"appid" "5" "installdir" "Foo"}"#).unwrap();
        assert_eq!(unnamed.name, "Foo");
    }

    #[test]
    fn acf_rejects_missing_or_unsafe_fields() {
        for bad in [
            "",
            r#""AppState" { "appid" "5" }"#,
            r#""AppState" { "installdir" "x" }"#,
            r#""AppState" { "appid" "5/../6" "installdir" "x" }"#,
            r#""AppState" { "appid" "" "installdir" "x" }"#,
            r#""AppState" { "appid" "5" "installdir" ".." }"#,
            r#""AppState" { "appid" "5" "installdir" "..\\..\\Windows" }"#,
            r#""AppState" { "appid" "5" "installdir" "C:\\Windows" }"#,
        ] {
            assert_eq!(parse_steam_manifest_acf(bad), None, "{bad}");
        }
    }

    #[test]
    fn steam_library_scan() {
        let t = TempDir::new("steam");
        t.file(r"steamapps\appmanifest_1245620.acf", ACF);
        t.file(
            r"steamapps\appmanifest_228980.acf",
            r#""AppState"{"appid" "228980" "name" "Steamworks Common Redistributables" "installdir" "Shared"}"#,
        );
        t.file(r"steamapps\appmanifest_9.acf", r#""AppState"{"appid" "9" "name" "Gone" "installdir" "Gone"}"#);
        t.file(r"steamapps\common\Shared\a.exe", "x");
        t.file(r"steamapps\common\ELDEN RING\Game\eldenring.exe", "x");
        t.file(r"steamapps\common\ELDEN RING\Game\start_protected_game.exe", "bigger");
        let games = steam_library_games(&t.0);
        assert_eq!(games.len(), 1);
        let g = &games[0];
        assert_eq!(g.id, "steam:1245620");
        assert_eq!(g.launch_uri, "steam://rungameid/1245620");
        assert_eq!(g.exe_name, "eldenring.exe");
        assert_eq!(g.launcher, GameLauncherKind::Steam);
        assert!(g.install_dir.ends_with(r"steamapps\common\ELDEN RING"));
    }

    const EPIC: &str = r#"{
        "FormatVersion": 0,
        "bIsIncompleteInstall": false,
        "LaunchExecutable": "Binaries/Win64/Game.exe",
        "bIsApplication": true,
        "DisplayName": "Some Game",
        "InstallLocation": "C:\\Program Files\\Epic Games\\SomeGame",
        "AppCategories": ["public", "games", "applications"],
        "AppName": "Fortnite",
        "MainGameAppName": "Fortnite"
    }"#;

    #[test]
    fn epic_manifest_maps_fields() {
        let g = parse_epic_manifest(EPIC).unwrap();
        assert_eq!(g.id, "epic:Fortnite");
        assert_eq!(g.name, "Some Game");
        assert_eq!(g.exe_name, "Game.exe");
        assert_eq!(g.install_dir, r"C:\Program Files\Epic Games\SomeGame");
        assert_eq!(g.launch_uri, "com.epicgames.launcher://apps/Fortnite?action=launch&silent=true");
        assert_eq!(
            g.icon_path.as_deref(),
            Some(r"C:\Program Files\Epic Games\SomeGame\Binaries\Win64\Game.exe")
        );
        assert_eq!(g.launcher, GameLauncherKind::Epic);
        assert_eq!(parse_epic_manifest(&format!("\u{feff}{EPIC}")), Some(g));
    }

    #[test]
    fn epic_manifest_minimal_and_encoded() {
        let g = parse_epic_manifest(r#"{"AppName":"a b&c","InstallLocation":"D:\\G"}"#).unwrap();
        assert_eq!(g.name, "a b&c");
        assert_eq!(g.launch_uri, "com.epicgames.launcher://apps/a%20b%26c?action=launch&silent=true");
        assert_eq!((g.exe_name.as_str(), g.icon_path), ("", None));
    }

    #[test]
    fn epic_manifest_skips_non_games() {
        for (from, to) in [
            (r#""bIsApplication": true"#, r#""bIsApplication": false"#),
            (r#""bIsIncompleteInstall": false"#, r#""bIsIncompleteInstall": true"#),
            (r#""MainGameAppName": "Fortnite""#, r#""MainGameAppName": "Parent""#),
            (r#""games", "#, r#""engines", "#),
            (r#""AppName": "Fortnite","#, r#""AppName": "","#),
        ] {
            assert!(EPIC.contains(from));
            assert_eq!(parse_epic_manifest(&EPIC.replace(from, to)), None, "{to}");
        }
        assert_eq!(parse_epic_manifest("not json"), None);
        assert_eq!(parse_epic_manifest("{}"), None);
    }

    #[test]
    fn hoyo_folder_is_recognised_by_exe() {
        let t = TempDir::new("hoyo");
        t.file(r"Star Rail Games\UnityCrashHandler64.exe", "x");
        t.file(r"Star Rail Games\StarRail.exe", "x");
        t.file(r"Other\foo.exe", "x");
        let dir = t.0.join("Star Rail Games");
        let g = hoyo_game(&dir, Some("hkrpg_global".into()), Some(r"Z:\missing.ico".into()), None).unwrap();
        assert_eq!(g.id, "hoyoplay:hkrpg_global");
        assert_eq!(g.name, "Honkai: Star Rail");
        assert_eq!(g.exe_name, "StarRail.exe");
        assert!(g.launch_uri.ends_with(r"Star Rail Games\StarRail.exe"));
        assert_eq!(g.icon_path.as_deref(), Some(g.launch_uri.as_str()));
        assert!(g.kernel_anticheat);
        assert_eq!(hoyo_game(&dir, None, None, None).unwrap().id, "hoyoplay:hkrpg");
        assert!(hoyo_game(&t.0.join("Other"), None, None, None).is_none());
        assert!(hoyo_game(&t.0.join("Missing"), None, None, None).is_none());
    }

    #[test]
    fn custom_dirs_scan_children_or_self() {
        let t = TempDir::new("custom");
        t.file(r"Alpha\alpha.exe", "x");
        t.file(r"Alpha\unins000.exe", "larger uninstaller");
        t.file(r"Beta\readme.txt", "x");
        let root = t.0.to_string_lossy().into_owned();
        let games = discover_custom(&[root.clone(), "relative".into(), String::new()]);
        assert_eq!(games.len(), 1);
        assert_eq!((games[0].name.as_str(), games[0].exe_name.as_str()), ("Alpha", "alpha.exe"));
        assert_eq!(games[0].launcher, GameLauncherKind::Custom);

        let direct = discover_custom(&[format!(r"{root}\Alpha")]);
        assert_eq!(direct, games);

        // A root directory holding `launcher.exe` must NOT block scanning game subdirectories.
        let t2 = TempDir::new("custom-launcher-root");
        t2.file(r"launcher.exe", "launcher stub");
        t2.file(r"CyberGame\Binaries\Win64\CyberGame-Win64-Shipping.exe", "game binary");
        let found = discover_custom(&[t2.0.to_string_lossy().into_owned()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].exe_name, "CyberGame-Win64-Shipping.exe");
        assert!(found[0].prefer_direct_exe);
    }

    #[test]
    fn kuro_xbox_and_direct_launch_resolution_work() {
        // Kuro / Wuthering Waves direct launch skips the Kuro launcher.
        let t = TempDir::new("kuro");
        t.file(r"Wuthering Waves Game\Client\Binaries\Win64\Client-Win64-Shipping.exe", "game");
        let wuwa = kuro_game_from_dir(&t.0).expect("detect Wuthering Waves");
        assert_eq!(wuwa.name, "Wuthering Waves");
        assert_eq!(wuwa.launcher, GameLauncherKind::Kuro);
        assert!(wuwa.prefer_direct_exe);
        assert!(wuwa.exe_path.ends_with("Client-Win64-Shipping.exe"));

        // Xbox MicrosoftGame.config parsing.
        let xml = r#"<Game><Identity Name="Studio.MyGame"/><ExecutableList><Executable Name="Binaries\Win64\MyGame.exe"/></ExecutableList><ShellVisuals DefaultDisplayName="My Xbox Game"/></Game>"#;
        assert_eq!(parse_xbox_game_config(xml), Some(("My Xbox Game".into(), r"Binaries\Win64\MyGame.exe".into())));

        // Steam game without anti-cheat prefers direct exe; Elden Ring with start_protected_game.exe uses Steam URI.
        let s = TempDir::new("steam-direct");
        s.file(r"steamapps\appmanifest_1145360.acf", r#""AppState"{"appid" "1145360" "name" "Hades" "installdir" "Hades"}"#);
        s.file(r"steamapps\common\Hades\x64\Hades.exe", "game");
        let hades = steam_library_games(&s.0).pop().unwrap();
        assert!(hades.prefer_direct_exe);
        let (tgt, cwd, _) = resolve_launch_target(&hades, &HashMap::new());
        assert!(tgt.ends_with("Hades.exe"));
        assert!(cwd.unwrap().ends_with("x64"));
        // Override forces storefront URI.
        let mut overrides = HashMap::new();
        overrides.insert(hades.id.clone(), false);
        let (tgt2, _, _) = resolve_launch_target(&hades, &overrides);
        assert_eq!(tgt2, "steam://rungameid/1145360");
    }

    #[test]
    fn exe_ranking_prefers_the_real_game() {
        let best = |game: &str, exes: &[(&str, u64)]| {
            exes.iter().max_by_key(|(n, s)| exe_rank(n, game, *s)).unwrap().0.to_string()
        };
        assert_eq!(
            best("The Witcher 3: Wild Hunt", &[("REDprelauncher.exe", 900), ("witcher3.exe", 10)]),
            "witcher3.exe"
        );
        assert_eq!(best("Hades", &[("Hades.exe", 1), ("Hades-Win64-Shipping.exe", 9)]), "Hades-Win64-Shipping.exe");
        assert_eq!(best("Foo", &[("a1b.exe", 1), ("c2d.exe", 9)]), "c2d.exe");
        assert!(!is_game_exe("UnityCrashHandler64.exe"));
        assert!(!is_game_exe("readme.txt"));
        assert!(!is_game_exe(".exe"));
        assert!(is_game_exe("GAME.EXE"));
    }

    #[test]
    fn dedupe_prefers_earlier_sources_and_sorts() {
        let game = |id: &str, name: &str, dir: &str| DiscoveredGame {
            id: id.into(),
            name: name.into(),
            install_dir: dir.into(),
            ..Default::default()
        };
        let out = dedupe_and_sort(vec![
            game("steam:1", "zeta", r"C:\Games\Zeta"),
            game("custom:z", "Zeta copy", "c:/games/zeta/"),
            game("epic:a", "Alpha", r"C:\Games\Alpha"),
            game("epic:a", "Alpha again", r"D:\Alpha"),
        ]);
        let ids: Vec<_> = out.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, ["epic:a", "steam:1"]);
        let out = dedupe_and_sort(vec![
            game("kuro:wuwa", "Wuthering Waves", r"C:\Program Files\Wuthering Waves"),
            game("heuristic:wutheringwaves", "Wuthering  Waves", r"D:\Program Files\Wuthering Waves"),
            game("heuristic:other", "Other", r"D:\Other"),
        ]);
        assert_eq!(out.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(), ["heuristic:other", "kuro:wuwa"]);
        assert!(in_steam_library(Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\Arknights Endfield")));
    }

    #[test]
    fn registry_helpers_handle_missing_keys() {
        assert_eq!(reg_string(r"Software\AetherShell-Does-Not-Exist", "x"), None);
        assert!(subkeys(r"Software\AetherShell-Does-Not-Exist").is_empty());
        assert!(!subkeys("Software").is_empty());
    }

    #[test]
    fn wuthering_waves_layout_uses_shipping_exe_launcher_args_and_launcher_fallback() {
        let t = TempDir::new("wuwa-full");
        t.file("launcher.exe", "kuro launcher");
        t.file(r"Wuthering Waves Game\Wuthering Waves.exe", "ue bootstrap");
        t.file(r"Wuthering Waves Game\Client\Binaries\Win64\Client-Win64-Shipping.exe", "game");
        t.file(r"Wuthering Waves Game\Client\Binaries\Win64\AntiCheatExpert\ACE-BASE.sys", "driver");
        t.file(
            r"kr_game_cache\Extend_command_cache.json",
            r#"{"commandSwitch":1,"commandList":[{"cmd":"-krqlv=hd","default":1},{"cmd":"-slno","default":0},{"cmd":"& calc.exe","default":1}]}"#,
        );
        let mut g = kuro_game_from_dir(&t.0).unwrap();
        assert_eq!(g.exe_name, "Client-Win64-Shipping.exe");
        assert_eq!(g.launch_args, "-krqlv=hd");
        assert!(g.working_dir.ends_with(r"Client\Binaries\Win64"));
        assert!(g.launcher_exe.ends_with("launcher.exe"));
        enrich(&mut g);
        assert!(g.kernel_anticheat);
        // Uninstall entry with only InstallPath / DisplayIcon (Kuro's installer) still finds it.
        let entry = UninstallEntry {
            key: "KRInstall Wuthering Waves Overseas".into(),
            display_name: "Wuthering Waves".into(),
            publisher: "Kuro Games".into(),
            install_path: t.0.to_string_lossy().into_owned(),
            display_icon: format!("{}\\launcher.exe", t.0.display()),
            ..Default::default()
        };
        assert_eq!(entry.dirs(), std::slice::from_ref(&t.0));
        assert_eq!(discover_kuro(&[entry]).first().map(|g| g.id.as_str()), Some("kuro:wuwa"));
        assert_eq!(parse_kuro_command_cache(r#"{"commandSwitch":0,"commandList":[{"cmd":"-a","default":1}]}"#), Vec::<String>::new());
        assert_eq!(parse_kuro_command_cache("junk"), Vec::<String>::new());
    }

    #[test]
    fn neverness_to_everness_layout_starts_the_region_client() {
        let t = TempDir::new("nte");
        t.file("NTEGlobalLauncher.exe", "launcher");
        t.file(r"NTEGlobal\NTEGlobalLauncher.exe", "launcher");
        t.file(r"NTEGlobal\NTEGlobalGame.exe", "client");
        t.file(r"NTEGlobal\driver\PGameProtectDriver_X64.sys", "driver");
        t.file(
            r"NTEGlobal\Config\Config.ini",
            "[General]\r\nLauncher=NTEGlobalLauncher.exe\r\nClient=NTEGlobalGame.exe\r\n[Game]\r\nClient=..\\evil.exe\r\n",
        );
        t.file(r"Client\WindowsNoEditor\HT\Binaries\Win64\HTGame.exe", "ue game");
        t.file(r"Client\WindowsNoEditor\Engine\Binaries\ThirdParty\x.dll", "x");
        let mut g = nte_game_from_dir(&t.0).unwrap();
        assert_eq!(g.id, "perfectworld:nteglobal");
        assert_eq!(g.name, "Neverness to Everness");
        assert_eq!(g.exe_name, "NTEGlobalGame.exe");
        assert!(g.working_dir.ends_with("NTEGlobal"));
        assert!(g.launcher_exe.ends_with(r"NTEGlobalLauncher.exe") && !g.launcher_exe.contains(r"NTEGlobal\NTEGlobalLauncher"));
        assert_eq!(g.launcher, GameLauncherKind::PerfectWorld);
        enrich(&mut g);
        assert!(g.kernel_anticheat);
        assert_eq!(engine_marker(&t.0), Some("Unreal layout"));
        // A bad Client value never escapes the region folder.
        let bad = TempDir::new("nte-bad");
        bad.file(r"NTEGlobal\Config\Config.ini", "[General]\nClient=..\\..\\x.exe\n");
        assert!(nte_game_from_dir(&bad.0).is_none());
        assert_eq!(ini_value("[A]\nk = v\n[B]\nk=w", "b", "K").as_deref(), Some("w"));
    }

    #[test]
    fn engine_and_publisher_heuristics() {
        let t = TempDir::new("heur");
        t.file(r"Unity Game\UnityPlayer.dll", "x");
        t.file(r"Unity Game\Unity Game.exe", "game");
        t.file(r"Unity Game\UnityCrashHandler64.exe", "bigger crash handler");
        t.file(r"Data Game\DataGame.exe", "game");
        t.file(r"Data Game\DataGame_Data\globalgamemanagers", "x");
        t.file(r"Unreal Game\UnrealGame.exe", "bootstrap");
        t.file(r"Unreal Game\Engine\Binaries\ThirdParty\a.dll", "x");
        t.file(r"Unreal Game\UnrealGame\Binaries\Win64\UnrealGame-Win64-Shipping.exe", "the game, larger");
        t.file(r"Gdk Game\Content\MicrosoftGame.config", "<Game/>");
        t.file(r"Tool\tool.exe", "x");
        assert_eq!(engine_marker(&t.0.join("Unity Game")), Some("Unity layout"));
        assert_eq!(engine_marker(&t.0.join("Data Game")), Some("Unity layout"));
        assert_eq!(engine_marker(&t.0.join("Unreal Game")), Some("Unreal layout"));
        assert_eq!(engine_marker(&t.0.join("Gdk Game")), Some("GDK MicrosoftGame.config"));
        assert_eq!(engine_marker(&t.0.join("Tool")), None);

        let entry = |name: &str, publisher: &str, dir: &str| UninstallEntry {
            display_name: name.into(),
            publisher: publisher.into(),
            install_location: t.0.join(dir).to_string_lossy().into_owned(),
            ..Default::default()
        };
        let claimed = vec![normalize(&t.0.join("Data Game").to_string_lossy())];
        let games = discover_heuristic(
            &[
                entry("Unreal Game", "Indie Studio", "Unreal Game"),
                entry("Unity Game", "Someone", "Unity Game"),
                entry("Data Game", "Someone", "Data Game"),
                entry("Tool", "Some Vendor", "Tool"),
                entry("Tool Game", "NetEase Games", "Tool"),
                entry("Some Launcher", "Kuro", "Tool"),
            ],
            &claimed,
        );
        let found: Vec<(&str, &str, &str)> =
            games.iter().map(|g| (g.name.as_str(), g.exe_name.as_str(), g.detected_via.as_str())).collect();
        assert_eq!(&found[..3], [
            ("Unreal Game", "UnrealGame-Win64-Shipping.exe", "Unreal layout (Uninstall entry)"),
            ("Unity Game", "Unity Game.exe", "Unity layout (Uninstall entry)"),
            ("Tool Game", "tool.exe", "Uninstall entry (NetEase Games)"),
        ]);
        assert!(games.iter().all(|g| g.launcher == GameLauncherKind::Custom && g.prefer_direct_exe));
        assert!(overlaps(&["c:\\a\\b".into()], r"C:\A") && overlaps(&["c:\\a".into()], r"C:\A\B\") && !overlaps(&["c:\\ab".into()], r"C:\A"));
    }

    #[test]
    fn kernel_anticheat_and_command_parsing() {
        let t = TempDir::new("ac");
        t.file(r"Game\Content\Paks\deep\x.sys", "asset dirs are skipped");
        assert!(!has_kernel_anticheat(&t.0));
        t.file(r"Game\Binaries\Win64\EasyAntiCheat\Settings.json", "{}");
        assert!(has_kernel_anticheat(&t.0));
        assert_eq!(exe_of_command(r#""C:\Program Files\X\uninst.exe" /S"#), Some(PathBuf::from(r"C:\Program Files\X\uninst.exe")));
        assert_eq!(exe_of_command(r"C:\X Y\launcher.exe,0"), Some(PathBuf::from(r"C:\X Y\launcher.exe")));
        assert_eq!(exe_of_command("MsiExec.exe /X{GUID}"), None);
        assert_eq!(exe_of_command(""), None);
    }

    #[test]
    fn xbox_identity_maps_to_apps_folder_id() {
        let xml = r#"<Game configVersion="1"><Identity Name="Studio.MyGame" Publisher="CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US" Version="1.0.0.0"/><ExecutableList><Executable Name="MyGame.exe" Id="Game"/></ExecutableList></Game>"#;
        let (name, publisher, id) = parse_xbox_identity(xml).unwrap();
        assert_eq!((name.as_str(), id.as_str()), ("Studio.MyGame", "Game"));
        // Well-known publisher id of Microsoft-signed packages.
        assert_eq!(package_family_name(&name, &publisher).unwrap(), "Studio.MyGame_8wekyb3d8bbwe");
        assert!(parse_xbox_identity(r#"<Identity Name="a\..\b" Publisher="CN=x"/>"#).is_none());
    }

    #[test]
    fn epic_ownership_token_routes_through_the_launcher() {
        let drm = EPIC.replace(r#""FormatVersion": 0,"#, r#""FormatVersion": 0, "OwnershipToken": "true","#);
        let g = parse_epic_manifest(&drm).unwrap();
        assert!(!g.prefer_direct_exe && g.needs_store_client);
        let free = EPIC.replace(r#""FormatVersion": 0,"#, r#""FormatVersion": 0, "OwnershipToken": false,"#);
        assert!(parse_epic_manifest(&free).unwrap().prefer_direct_exe);
    }

    #[test]
    fn steam_stub_or_anticheat_needs_steam() {
        let s = TempDir::new("steam-stub");
        s.file(r"steamapps\appmanifest_10.acf", r#""AppState"{"appid" "10" "name" "Stubbed" "installdir" "Stubbed"}"#);
        fs::create_dir_all(s.0.join(r"steamapps\common\Stubbed")).unwrap();
        fs::write(s.0.join(r"steamapps\common\Stubbed\Stubbed.exe"), crate::pe::tests::fake_pe("asInvoker", true)).unwrap();
        let mut g = steam_library_games(&s.0).pop().unwrap();
        assert!(g.prefer_direct_exe);
        enrich(&mut g);
        assert!(!g.prefer_direct_exe && g.needs_store_client && !g.requires_admin);
        let (target, _, _) = resolve_launch_target(&g, &HashMap::new());
        assert_eq!(target, "steam://rungameid/10");
    }

    /// Dry run for this machine: what each installed game resolves to. Launches nothing.
    #[test]
    #[ignore = "lists games installed on this machine; run with --nocapture"]
    fn print_live_discovery() {
        let cfg = GamingConfig::default();
        let started = std::time::Instant::now();
        let games = discover_games(&cfg);
        println!("discovered {} games in {:?}", games.len(), started.elapsed());
        for g in &games {
            let plan = crate::launch::plan_launch(g, &cfg);
            println!(
                "| {} | {} | {} | {} | admin={} anticheat={} store={} |",
                g.name,
                g.detected_via,
                plan.describe(),
                plan.fallback.as_ref().map_or_else(|| "-".to_string(), |f| match f {
                    crate::launch::LaunchRoute::Exe { program, .. } => program.clone(),
                    crate::launch::LaunchRoute::Uri(u) => u.clone(),
                }),
                g.requires_admin,
                g.kernel_anticheat,
                g.needs_store_client,
            );
            println!("    launcher: {:?}", crate::launch::launcher_route(g));
        }
    }
}
