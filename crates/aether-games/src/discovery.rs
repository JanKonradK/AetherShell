//! Installed-game discovery. Read-only: local manifests, HKCU registry values and folder listings.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use aether_types::{DiscoveredGame, GameLauncherKind, GamingConfig};
use serde::Deserialize;
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    RRF_RT_REG_SZ,
};

/// Discover installed games across supported launchers and custom paths.
///
/// Sorted by name. A folder claimed by several sources is reported once, preferring
/// Steam, then Epic, HoYoPlay and custom directories.
pub fn discover_games(cfg: &GamingConfig) -> Vec<DiscoveredGame> {
    let mut games = discover_steam();
    games.extend(discover_epic());
    games.extend(discover_hoyoplay());
    games.extend(discover_custom(&cfg.extra_game_dirs));
    dedupe_and_sort(games)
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
            Some(DiscoveredGame {
                id: format!("steam:{}", m.app_id),
                launch_uri: format!("steam://rungameid/{}", m.app_id),
                exe_name: exe.as_deref().map(file_name).unwrap_or_default(),
                icon_path: exe.as_deref().map(path_string),
                install_dir: path_string(&dir),
                name: m.name,
                launcher: GameLauncherKind::Steam,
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
    Some(DiscoveredGame {
        id: format!("epic:{}", item.app_name),
        launch_uri: format!(
            "com.epicgames.launcher://apps/{}?action=launch&silent=true",
            percent_encode(&item.app_name)
        ),
        exe_name: exe.as_deref().map(file_name).unwrap_or_default(),
        icon_path: exe.as_deref().map(path_string),
        install_dir: path_string(Path::new(&item.install_location)),
        name: if item.display_name.is_empty() { item.app_name } else { item.display_name },
        launcher: GameLauncherKind::Epic,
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
    Some(DiscoveredGame {
        id: format!("hoyoplay:{}", biz.unwrap_or_else(|| prefix.into())),
        name: name.into(),
        exe_name,
        install_dir: path_string(dir),
        launch_uri: path_string(&exe),
        icon_path: icon.filter(|i| Path::new(i).is_file()).or_else(|| Some(path_string(&exe))),
        launcher: GameLauncherKind::HoYoPlay,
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

// ---- Custom directories --------------------------------------------------------------------

/// Each configured directory is a game if it directly contains a game executable; otherwise each
/// of its subdirectories is checked.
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
    Some(DiscoveredGame {
        id: format!("custom:{}", normalize(&exe_path)),
        name: if name.is_empty() { exe.file_stem()?.to_string_lossy().into_owned() } else { name },
        exe_name: file_name(&exe),
        install_dir: path_string(dir),
        launch_uri: exe_path.clone(),
        icon_path: Some(exe_path),
        launcher: GameLauncherKind::Custom,
    })
}

// ---- Executable selection ------------------------------------------------------------------

/// Deep enough for Unreal's `<Game>\Binaries\Win64\<Game>-Win64-Shipping.exe`.
const EXE_MAX_DEPTH: u32 = 3;
/// Directory entries examined per game, bounding time on huge installs.
const EXE_MAX_ENTRIES: usize = 5000;

/// Substrings marking helper executables and folders that never hold the game itself.
const NOISE: &[&str] = &[
    "unins", "crash", "setup", "install", "redist", "dxweb", "helper", "anticheat", "battleye",
    "beservice", "report", "updater", "dotnet", "cefview", "webengine", "subprocess", "benchmark",
    "prereq",
];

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

// ---- Registry (HKCU, read-only) ------------------------------------------------------------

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
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut bytes = 0u32;
    // SAFETY: size query only; no data buffer is passed.
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, &key, &value, RRF_RT_REG_SZ, None, None, Some(&mut bytes))
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    bytes = (buf.len() * 2) as u32;
    // SAFETY: `bytes` is the buffer's size in bytes; RegGetValueW NUL-terminates REG_SZ data.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn subkeys(key: &str) -> Vec<String> {
    let mut raw = HKEY::default();
    // SAFETY: `raw` is only used, via the guard, after success.
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key), None, KEY_READ, &mut raw) };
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
