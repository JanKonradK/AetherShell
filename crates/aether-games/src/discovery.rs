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
/// direct-launch native stores (HoYoPlay, Kuro, Hypergryph), then Steam, Epic, GOG, Xbox,
/// Riot, Battle.net, Ubisoft, EA, and custom directories.
pub fn discover_games(cfg: &GamingConfig) -> Vec<DiscoveredGame> {
    let mut games = discover_hoyoplay();
    games.extend(discover_kuro());
    games.extend(discover_hypergryph());
    games.extend(discover_steam());
    games.extend(discover_epic());
    games.extend(discover_gog());
    games.extend(discover_xbox());
    games.extend(discover_riot());
    games.extend(discover_battlenet());
    games.extend(discover_ubisoft());
    games.extend(discover_ea());
    games.extend(discover_custom(&cfg.extra_game_dirs));
    dedupe_and_sort(games)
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
    let direct = !exe_path.is_empty()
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
fn hoyo_game(dir: &Path, biz: Option<String>, icon: Option<String>) -> Option<DiscoveredGame> {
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
    })
}

fn discover_hoyoplay() -> Vec<DiscoveredGame> {
    let mut games = Vec::new();
    let mut roots: Vec<PathBuf> = env_dir("ProgramFiles").map(|p| p.join("HoYoPlay")).into_iter().collect();
    for base in HOYO_KEYS {
        visit_keys(base, HOYO_REG_DEPTH, &mut |key| {
            let value = |name| reg_string(key, name).filter(|v| !v.is_empty());
            if let Some(dir) = value("GameInstallPath") {
                games.extend(hoyo_game(Path::new(&dir), value("GameBiz"), value("GameIconPath")));
            }
            roots.extend(value("InstallPath").map(PathBuf::from));
        });
    }
    // Registry entries first: they carry the exact biz id and win de-duplication.
    for root in roots {
        games.extend(files_in(&root.join("games")).filter_map(|d| hoyo_game(&d, None, None)));
    }
    games
}

// ---- Kuro Games (Wuthering Waves, Punishing: Gray Raven) -----------------------------------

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

fn kuro_game_from_dir(dir: &Path) -> Option<DiscoveredGame> {
    for &(slug, title, rels) in KURO_GAMES {
        for rel in rels {
            let exe = dir.join(rel);
            if exe.is_file() {
                let exe_path = path_string(&exe);
                let working_dir = exe.parent().map(path_string).unwrap_or_else(|| path_string(dir));
                return Some(DiscoveredGame {
                    id: format!("kuro:{slug}"),
                    name: title.into(),
                    exe_name: file_name(&exe),
                    exe_path: exe_path.clone(),
                    working_dir,
                    launch_args: String::new(),
                    install_dir: path_string(dir),
                    launch_uri: exe_path.clone(),
                    icon_path: Some(exe_path),
                    launcher: GameLauncherKind::Kuro,
                    prefer_direct_exe: true,
                });
            }
        }
    }
    None
}

fn discover_kuro() -> Vec<DiscoveredGame> {
    let mut dirs_to_check: Vec<PathBuf> = Vec::new();
    for entry in read_uninstall_entries() {
        let lower_name = entry.display_name.to_ascii_lowercase();
        let lower_pub = entry.publisher.to_ascii_lowercase();
        if lower_name.contains("wuthering waves")
            || lower_name.contains("punishing")
            || lower_pub.contains("kuro")
        {
            if !entry.install_location.is_empty() {
                dirs_to_check.push(PathBuf::from(&entry.install_location));
            }
        }
    }
    for drive in fixed_drives() {
        for sub in ["Wuthering Waves", r"Games\Wuthering Waves", r"Kuro Games\Wuthering Waves"] {
            let p = drive.join(sub);
            if p.is_dir() {
                dirs_to_check.push(p);
            }
        }
    }
    dirs_to_check.iter().filter_map(|d| kuro_game_from_dir(d)).collect()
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
                });
            }
        }
    }
    None
}

fn discover_hypergryph() -> Vec<DiscoveredGame> {
    let mut dirs_to_check: Vec<PathBuf> = Vec::new();
    for entry in read_uninstall_entries() {
        let lower_name = entry.display_name.to_ascii_lowercase();
        let lower_pub = entry.publisher.to_ascii_lowercase();
        if lower_name.contains("endfield") || lower_pub.contains("gryphline") || lower_pub.contains("hypergryph") {
            if !entry.install_location.is_empty() {
                dirs_to_check.push(PathBuf::from(&entry.install_location));
            }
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
    dirs_to_check.iter().filter_map(|d| hypergryph_game_from_dir(d)).collect()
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
            games.push(DiscoveredGame {
                id: format!("xbox:{}", alnum(&name)),
                name,
                exe_name: file_name(Path::new(&exe_path)),
                exe_path: exe_path.clone(),
                working_dir,
                launch_args: String::new(),
                install_dir: path_string(&folder),
                launch_uri: exe_path.clone(),
                icon_path: Some(exe_path),
                launcher: GameLauncherKind::Xbox,
                prefer_direct_exe: true,
            });
        }
    }
    games
}

// ---- Riot Games ----------------------------------------------------------------------------

fn discover_riot() -> Vec<DiscoveredGame> {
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
    for entry in read_uninstall_entries() {
        let lower = entry.display_name.to_ascii_lowercase();
        let pub_l = entry.publisher.to_ascii_lowercase();
        if !pub_l.contains("riot") && !lower.contains("valorant") && !lower.contains("league of legends") {
            continue;
        }
        let matched = known.iter().find(|(_, title, _, _)| lower.contains(&title.to_ascii_lowercase()));
        let Some(&(slug, title, product_id, default_exe)) = matched else { continue };
        let install_dir = entry.install_location.clone();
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
        });
    }
    games
}

// ---- Battle.net, Ubisoft Connect, EA App ---------------------------------------------------

fn discover_battlenet() -> Vec<DiscoveredGame> {
    discover_uninstall_publisher(GameLauncherKind::BattleNet, "battlenet", &["blizzard entertainment"], &["battle.net"])
}

fn discover_ea() -> Vec<DiscoveredGame> {
    discover_uninstall_publisher(GameLauncherKind::Ea, "ea", &["electronic arts"], &["ea app", "origin"])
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
        });
    }
    games
}

fn discover_uninstall_publisher(
    launcher: GameLauncherKind,
    prefix: &str,
    publishers: &[&str],
    skip_titles: &[&str],
) -> Vec<DiscoveredGame> {
    let mut games = Vec::new();
    for entry in read_uninstall_entries() {
        let pub_l = entry.publisher.to_ascii_lowercase();
        let name_l = entry.display_name.to_ascii_lowercase();
        if !publishers.iter().any(|p| pub_l.contains(p)) {
            continue;
        }
        if skip_titles.iter().any(|s| name_l == *s || name_l.starts_with(&format!("{s} "))) {
            continue;
        }
        let dir = Path::new(&entry.install_location);
        if entry.install_location.is_empty() || !dir.is_dir() {
            continue;
        }
        let Some(exe) = find_game_exe(dir, &entry.display_name) else { continue };
        let exe_path = path_string(&exe);
        let working_dir = exe.parent().map(path_string).unwrap_or_else(|| path_string(dir));
        let direct = !has_anticheat_bootstrap(dir);
        games.push(DiscoveredGame {
            id: format!("{prefix}:{}", alnum(&entry.display_name)),
            name: entry.display_name,
            exe_name: file_name(&exe),
            exe_path: exe_path.clone(),
            working_dir,
            launch_args: String::new(),
            install_dir: path_string(dir),
            launch_uri: exe_path.clone(),
            icon_path: Some(exe_path),
            launcher,
            prefer_direct_exe: direct,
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
    })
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

#[derive(Debug, Clone)]
struct UninstallEntry {
    display_name: String,
    publisher: String,
    install_location: String,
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
            let publisher = reg_string_in(root, sam, &key, "Publisher").unwrap_or_default();
            let install_location = reg_string_in(root, sam, &key, "InstallLocation").unwrap_or_default();
            out.push(UninstallEntry { display_name, publisher, install_location });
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
        let g = hoyo_game(&dir, Some("hkrpg_global".into()), Some(r"Z:\missing.ico".into())).unwrap();
        assert_eq!(g.id, "hoyoplay:hkrpg_global");
        assert_eq!(g.name, "Honkai: Star Rail");
        assert_eq!(g.exe_name, "StarRail.exe");
        assert!(g.launch_uri.ends_with(r"Star Rail Games\StarRail.exe"));
        assert_eq!(g.icon_path.as_deref(), Some(g.launch_uri.as_str()));
        assert_eq!(hoyo_game(&dir, None, None).unwrap().id, "hoyoplay:hkrpg");
        assert!(hoyo_game(&t.0.join("Other"), None, None).is_none());
        assert!(hoyo_game(&t.0.join("Missing"), None, None).is_none());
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
    }

    #[test]
    fn registry_helpers_handle_missing_keys() {
        assert_eq!(reg_string(r"Software\AetherShell-Does-Not-Exist", "x"), None);
        assert!(subkeys(r"Software\AetherShell-Does-Not-Exist").is_empty());
        assert!(!subkeys("Software").is_empty());
    }

    #[test]
    #[ignore = "lists games installed on this machine; run with --nocapture"]
    fn print_live_discovery() {
        for g in discover_games(&GamingConfig::default()) {
            println!("{g:#?}");
        }
    }
}
