//! Start Menu / Desktop / WinGet / `shell:AppsFolder` app discovery with `.lnk` resolution and
//! frecency.
//!
//! Disk shortcuts win over AppsFolder entries of the same name (they keep their target as the
//! subtitle); AppsFolder adds Store/MSIX apps and anything installed without a shortcut. The
//! Desktop is scanned one level deep only, so project folders never leak into search.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use aether_types::Config;
use walkdir::WalkDir;

/// A launchable application discovered on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    pub name: String,
    pub path: String,
    pub subtitle: String,
    pub uses: u32,
}

/// Name fragments that mark links not worth showing.
const IGNORED: &[&str] = &["uninstall", "readme", "read me", "release notes", "help", "license", "website"];

/// Scans all known app locations, deduplicated by lowercase name and sorted by name.
pub fn scan_apps(frecency: &HashMap<String, u32>) -> Vec<AppEntry> {
    let disk = scan_disk(frecency);
    merge_apps(disk, crate::apps_folder::enumerate_items(), frecency)
}

/// Shortcuts and executables under [`scan_roots`], first hit per normalized name.
fn scan_disk(frecency: &HashMap<String, u32>) -> Vec<AppEntry> {
    let _com = ComGuard::init();
    let mut out = Vec::new();
    for (root, depth) in scan_roots() {
        for entry in WalkDir::new(&root).max_depth(depth).into_iter().filter_map(Result::ok) {
            if let Some(app) = to_entry(entry.path(), frecency) {
                out.push(app);
            }
        }
    }
    out
}

/// Disk entries first (deduped by normalized name), then AppsFolder items not already present.
pub fn merge_apps(
    disk: Vec<AppEntry>,
    folder: Vec<crate::apps_folder::AppsFolderItem>,
    frecency: &HashMap<String, u32>,
) -> Vec<AppEntry> {
    let mut seen: HashMap<String, AppEntry> = HashMap::new();
    for app in disk {
        seen.entry(normalize(&app.name)).or_insert(app);
    }
    for item in folder {
        let key = normalize(&item.name);
        if key.is_empty() || seen.contains_key(&key) {
            continue;
        }
        let subtitle = if item.is_packaged() { "App" } else { "Desktop app" };
        let entry = AppEntry {
            uses: frecency.get(&key).copied().unwrap_or(0),
            path: item.shell_target(),
            subtitle: subtitle.into(),
            name: item.name,
        };
        seen.insert(key, entry);
    }
    let mut apps: Vec<_> = seen.into_values().collect();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// Directories scanned for shortcuts and executables, with their walk depth.
fn scan_roots() -> Vec<(PathBuf, usize)> {
    let mut roots = Vec::new();
    if let Some(appdata) = dirs::config_dir() {
        roots.push((appdata.join(r"Microsoft\Windows\Start Menu\Programs"), 4));
    }
    roots.push((PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs"), 4));
    if let Some(local) = dirs::data_local_dir() {
        roots.push((local.join(r"Microsoft\WinGet\Links"), 1));
    }
    if let Some(desktop) = dirs::desktop_dir() {
        // Depth 1: shortcuts lying on the Desktop, never the project folders next to them.
        roots.push((desktop, 1));
    }
    roots.into_iter().filter(|(p, _)| p.is_dir()).collect()
}

/// Builds an entry for a supported file, or `None` for ignored/unsupported files.
fn to_entry(path: &Path, frecency: &HashMap<String, u32>) -> Option<AppEntry> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "lnk" | "exe" | "url") {
        return None;
    }
    let name = path.file_stem()?.to_string_lossy().to_string();
    let lower = name.to_lowercase();
    if IGNORED.iter().any(|w| lower.contains(w)) {
        return None;
    }
    let subtitle = if ext == "lnk" {
        resolve_lnk(path).map(|(target, _)| target).unwrap_or_else(|| path.display().to_string())
    } else {
        path.display().to_string()
    };
    Some(AppEntry {
        uses: frecency.get(&normalize(&name)).copied().unwrap_or(0),
        name,
        path: path.display().to_string(),
        subtitle,
    })
}

/// Installers, uninstallers and setup/repair tools (`Install AMD Software`, `unins000.exe`).
/// They stay searchable but are kept out of Start Deck suggestions. `Visual Studio Installer`
/// is a real app and is exempt.
pub fn is_setup_noise(name: &str, target: &str) -> bool {
    let name = name.trim().to_lowercase();
    if name == "visual studio installer" {
        return false;
    }
    const NAME_HINTS: [&str; 6] = ["install", "uninstall", "setup", "repair", "unins0", "remove "];
    if NAME_HINTS.iter().any(|h| name.contains(h)) {
        return true;
    }
    let file = Path::new(target.trim())
        .file_name()
        .map(|f| f.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let stem = file.strip_suffix(".exe").unwrap_or(&file);
    file == "msiexec.exe"
        || (stem.starts_with("unins") && stem[5..].chars().all(|c| c.is_ascii_digit()))
        || stem.starts_with("setup")
        || stem.contains("installer")
        || stem.contains("uninstall")
}

/// Normalized dedupe / frecency key.
pub fn normalize(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Resolves a shortcut's target path and arguments via `IShellLinkW`; `None` on any failure.
pub fn resolve_lnk(path: &Path) -> Option<(String, Option<String>)> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, SHGetPathFromIDListW, ShellLink};

    let _com = ComGuard::init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;

        let pidl = link.GetIDList().ok()?;
        let mut buf = [0u16; 260];
        let ok = SHGetPathFromIDListW(pidl, &mut buf).as_bool();
        CoTaskMemFree(Some(pidl as *const _));
        let target = ok.then(|| wide_to_string(&buf)).filter(|s| !s.is_empty())?;

        let mut args = [0u16; 1024];
        let args = link.GetArguments(&mut args).ok().map(|_| wide_to_string(&args)).filter(|s| !s.is_empty());
        Some((target, args))
    }
}

fn wide_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Balances a successful `CoInitializeEx` with `CoUninitialize` on drop.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        // S_FALSE (already initialized) still requires a matching uninit; RPC_E_CHANGED_MODE does not.
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

fn frecency_path() -> PathBuf {
    Config::app_dir().join("frecency.json")
}

/// Launch history of one app (normalized name key).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrecencyRecord {
    pub uses: u32,
    /// Unix seconds of the last launch, unknown for counts migrated from the v4 format.
    pub last_used: Option<u64>,
}

/// Parses `frecency.json`: v5 `{ name: { uses, last_used } }` or v4 `{ name: count }` (mixed is
/// fine). Malformed entries are skipped, never fatal.
pub fn parse_frecency(text: &str) -> HashMap<String, FrecencyRecord> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) else {
        return HashMap::new();
    };
    map.into_iter()
        .filter_map(|(k, v)| {
            let rec = match v {
                serde_json::Value::Number(n) => FrecencyRecord { uses: n.as_u64()?.min(u32::MAX as u64) as u32, last_used: None },
                serde_json::Value::Object(o) => FrecencyRecord {
                    uses: o.get("uses").and_then(serde_json::Value::as_u64)?.min(u32::MAX as u64) as u32,
                    last_used: o.get("last_used").and_then(serde_json::Value::as_u64),
                },
                _ => return None,
            };
            Some((k, rec))
        })
        .collect()
}

/// v5 JSON for `records`, keys sorted for stable diffs.
pub fn format_frecency(records: &HashMap<String, FrecencyRecord>) -> String {
    let mut keys: Vec<&String> = records.keys().collect();
    keys.sort();
    let mut obj = serde_json::Map::new();
    for k in keys {
        let r = records[k];
        let mut e = serde_json::Map::new();
        e.insert("uses".into(), r.uses.into());
        e.insert("last_used".into(), r.last_used.map_or(serde_json::Value::Null, Into::into));
        obj.insert(k.clone(), serde_json::Value::Object(e));
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(obj)).unwrap_or_else(|_| "{}".into())
}

/// Folds launch counts into `records`; any count that grew is stamped with `now`.
pub fn merge_counts(records: &mut HashMap<String, FrecencyRecord>, counts: &HashMap<String, u32>, now: u64) {
    for (k, &uses) in counts {
        let r = records.entry(k.clone()).or_default();
        if uses > r.uses {
            r.last_used = Some(now);
        }
        r.uses = uses;
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Loads launch records keyed by normalized app name (empty on any error).
pub fn load_frecency_records() -> HashMap<String, FrecencyRecord> {
    load_frecency_records_at(&frecency_path())
}

pub fn load_frecency_records_at(path: &Path) -> HashMap<String, FrecencyRecord> {
    std::fs::read_to_string(path).map(|s| parse_frecency(&s)).unwrap_or_default()
}

/// Loads launch counts keyed by normalized app name (empty on any error). Reads v4 and v5 files.
pub fn load_frecency() -> HashMap<String, u32> {
    load_frecency_records().into_iter().map(|(k, r)| (k, r.uses)).collect()
}

/// Persists launch counts in the v5 format, keeping and refreshing `last_used`.
pub fn save_frecency(map: &HashMap<String, u32>) -> Result<(), String> {
    save_frecency_at(&frecency_path(), map, now_secs())
}

pub fn save_frecency_at(path: &Path, map: &HashMap<String, u32>, now: u64) -> Result<(), String> {
    let mut records = load_frecency_records_at(path);
    merge_counts(&mut records, map, now);
    write_records_at(path, &records)
}

/// Atomic write (temp file + rename).
fn write_records_at(path: &Path, records: &HashMap<String, FrecencyRecord>) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format_frecency(records)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_noise_hides_installers_but_not_apps() {
        assert!(is_setup_noise("Install AMD Software", r"C:\AMD\Setup.exe"));
        assert!(is_setup_noise("Uninstall Foo", r"C:\Foo\unins000.exe"));
        assert!(is_setup_noise("Foo Maintenance", r"C:\Foo\unins001.exe"));
        assert!(is_setup_noise("Repair Office", r"C:\Office\x.exe"));
        assert!(is_setup_noise("Foo", r"C:\Windows\System32\msiexec.exe"));
        assert!(is_setup_noise("Bar Tool", r"C:\Bar\BarInstaller.exe"));
        assert!(!is_setup_noise("Visual Studio Installer", r"C:\VS\Installer\setup.exe"));
        assert!(!is_setup_noise("Steam", r"C:\Program Files (x86)\Steam\steam.exe"));
        assert!(!is_setup_noise("Unity", r"C:\Unity\Unity.exe"));
        assert!(!is_setup_noise("Code", ""));
    }

    #[test]
    fn frecency_reads_v4_and_v5_and_writes_v5() {
        let v4 = parse_frecency(r#"{"code": 4, "obs": 1, "bad": "x"}"#);
        assert_eq!(v4["code"], FrecencyRecord { uses: 4, last_used: None });
        assert!(!v4.contains_key("bad"));
        let mixed = parse_frecency(r#"{"code": {"uses": 2, "last_used": 99}, "obs": 3, "x": {"last_used": 1}}"#);
        assert_eq!(mixed["code"], FrecencyRecord { uses: 2, last_used: Some(99) });
        assert_eq!(mixed["obs"].uses, 3);
        assert!(!mixed.contains_key("x"));
        assert!(parse_frecency("not json").is_empty());
        assert!(parse_frecency("[1,2]").is_empty());
        let text = format_frecency(&mixed);
        assert_eq!(parse_frecency(&text), mixed);
    }

    #[test]
    fn save_stamps_only_grown_counts() {
        let dir = std::env::temp_dir().join(format!("aether-frecency-{}", std::process::id()));
        let path = dir.join("frecency.json");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, r#"{"code": 4, "obs": 1}"#).unwrap();
        let mut counts: HashMap<String, u32> = load_frecency_records_at(&path).into_iter().map(|(k, r)| (k, r.uses)).collect();
        *counts.get_mut("code").unwrap() += 1;
        save_frecency_at(&path, &counts, 1_000).unwrap();
        let back = load_frecency_records_at(&path);
        assert_eq!(back["code"], FrecencyRecord { uses: 5, last_used: Some(1_000) });
        assert_eq!(back["obs"], FrecencyRecord { uses: 1, last_used: None });
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_prefers_disk_and_adds_folder_apps() {
        use crate::apps_folder::AppsFolderItem;
        let disk = vec![AppEntry { name: "Calculator".into(), path: r"C:\x\Calculator.lnk".into(), subtitle: "t".into(), uses: 0 }];
        let folder = vec![
            AppsFolderItem { name: "calculator".into(), parsing_name: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into() },
            AppsFolderItem { name: "Photos".into(), parsing_name: "Microsoft.Windows.Photos_8wekyb3d8bbwe!App".into() },
        ];
        let mut f = HashMap::new();
        f.insert("photos".to_string(), 7);
        let apps = merge_apps(disk, folder, &f);
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].path, r"C:\x\Calculator.lnk");
        assert_eq!(apps[1].path, r"shell:AppsFolder\Microsoft.Windows.Photos_8wekyb3d8bbwe!App");
        assert_eq!((apps[1].uses, apps[1].subtitle.as_str()), (7, "App"));
    }
}
