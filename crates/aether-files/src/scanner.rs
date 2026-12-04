//! Files hub scanner: recent downloads, Windows Recent items, and installed apps.
//!
//! Installed apps come from the three `Uninstall` hives Windows' own "Installed apps" page reads:
//! HKLM 64-bit, HKLM `WOW6432Node` (32-bit) and HKCU. System components and patches
//! (`SystemComponent = 1`, `ParentKeyName`) are hidden; duplicates across hives are merged.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use aether_types::{Config, FavoriteFolder, FileEntry, FilesHubSnapshot, InstalledAppEntry};
use windows::core::{Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    KEY_WOW64_64KEY, REG_SAM_FLAGS, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

const MAX_DOWNLOADS: usize = 20;
const MAX_RECENT: usize = 20;
const MAX_RECENT_LNK_SCAN: usize = 80;
const MAX_INSTALLS: usize = 15;
const MEDIA_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "avif", "heic", "tif", "tiff", "jxl", "mp4", "mkv", "mov", "webm", "avi",
    "m4v", "flv",
];

const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_KEY_WOW: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// Default favorite folders (shared with `aether-types`).
pub fn default_favorites() -> Vec<FavoriteFolder> {
    aether_types::default_favorite_folders()
}

/// `true` for transient/partial download artifacts and shell metadata that should be hidden.
pub fn is_ignored_download(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "desktop.ini"
        || lower.ends_with(".tmp")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".part")
}

fn epoch_secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn file_entry(path: &Path, modified_override: Option<u64>) -> Option<FileEntry> {
    let meta = fs::metadata(path).ok()?;
    let modified = modified_override.unwrap_or_else(|| meta.modified().map(epoch_secs).unwrap_or(0));
    Some(FileEntry {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned()),
        path: path.to_string_lossy().into_owned(),
        dir: path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        is_dir: meta.is_dir(),
        size_bytes: if meta.is_dir() { 0 } else { meta.len() },
        modified_epoch: modified,
    })
}

/// Top `limit` non-temporary entries of `dir`, newest first.
pub fn scan_recent_dir(dir: &Path, limit: usize) -> Vec<FileEntry> {
    scan_dir_where(dir, limit, |_| true)
}

fn scan_dir_where(dir: &Path, limit: usize, keep: impl Fn(&FileEntry) -> bool) -> Vec<FileEntry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<FileEntry> = read
        .flatten()
        .filter(|e| !is_ignored_download(&e.file_name().to_string_lossy()))
        .filter_map(|e| file_entry(&e.path(), None))
        .filter(keep)
        .collect();
    entries.sort_by(|a, b| b.modified_epoch.cmp(&a.modified_epoch).then_with(|| a.name.cmp(&b.name)));
    entries.truncate(limit);
    entries
}

/// Recent downloads (top 20 by modification time).
pub fn scan_downloads() -> Vec<FileEntry> {
    list_downloads(None, MAX_DOWNLOADS)
}

/// Newest `limit` entries of `dir`, or of the user's Downloads folder when `None`.
pub fn list_downloads(dir: Option<&Path>, limit: usize) -> Vec<FileEntry> {
    in_downloads(dir, |d| scan_recent_dir(d, limit))
}

/// Newest `limit` image and video files of `dir`, or of the user's Downloads folder when `None`.
pub fn list_recent_media(dir: Option<&Path>, limit: usize) -> Vec<FileEntry> {
    in_downloads(dir, |d| scan_dir_where(d, limit, |e| !e.is_dir && is_media_file(&e.name)))
}

fn in_downloads(dir: Option<&Path>, scan: impl Fn(&Path) -> Vec<FileEntry>) -> Vec<FileEntry> {
    match dir {
        Some(d) => scan(d),
        None => dirs::download_dir().map(|d| scan(&d)).unwrap_or_default(),
    }
}

/// `true` for image and video files, by extension.
pub fn is_media_file(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|x| MEDIA_EXTENSIONS.iter().any(|m| x.eq_ignore_ascii_case(m)))
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        // SAFETY: balanced with CoUninitialize in Drop only when init succeeded (S_OK / S_FALSE).
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches a successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn resolve_shortcut(lnk: &Path) -> Option<PathBuf> {
    // SAFETY: COM is initialised by the caller; interfaces are released on drop.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

/// Windows Recent items (`%APPDATA%\Microsoft\Windows\Recent\*.lnk`) resolved to existing targets.
pub fn scan_recent_files() -> Vec<FileEntry> {
    let Some(recent_dir) = dirs::data_dir().map(|d| d.join(r"Microsoft\Windows\Recent")) else {
        return Vec::new();
    };
    let Ok(read) = fs::read_dir(&recent_dir) else {
        return Vec::new();
    };
    let mut links: Vec<(u64, PathBuf)> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .filter_map(|p| {
            let m = fs::metadata(&p).ok()?.modified().ok()?;
            Some((epoch_secs(m), p))
        })
        .collect();
    links.sort_by_key(|l| std::cmp::Reverse(l.0));
    links.truncate(MAX_RECENT_LNK_SCAN);

    let _com = ComGuard::init();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (mtime, lnk) in links {
        let Some(target) = resolve_shortcut(&lnk) else {
            continue;
        };
        if !seen.insert(target.to_string_lossy().to_lowercase()) {
            continue;
        }
        if let Some(entry) = file_entry(&target, Some(mtime)) {
            out.push(entry);
            if out.len() >= MAX_RECENT {
                break;
            }
        }
    }
    out
}

/// Parse a registry `InstallDate` (`YYYYMMDD`) into a sortable `u32`.
pub fn parse_install_date(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u32 = s.parse().ok()?;
    let (y, m, d) = (v / 10_000, (v / 100) % 100, v % 100);
    ((1980..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)).then_some(v)
}

/// Format a parsed `YYYYMMDD` value as `YYYY-MM-DD`.
pub fn format_install_date(v: u32) -> String {
    format!("{:04}-{:02}-{:02}", v / 10_000, (v / 100) % 100, v % 100)
}

fn reg_string(key: HKEY, subkey: &HSTRING, value: PCWSTR) -> Option<String> {
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut size = 0u32;
    // SAFETY: size query followed by a correctly sized buffer read.
    unsafe {
        if RegGetValueW(key, subkey, value, flags, None, None, Some(&mut size)) != ERROR_SUCCESS || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
        let mut cb = (buf.len() * 2) as u32;
        if RegGetValueW(key, subkey, value, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut cb)) != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

fn reg_dword(key: HKEY, subkey: &HSTRING, value: PCWSTR) -> Option<u32> {
    let mut data = 0u32;
    let mut cb = 4u32;
    // SAFETY: DWORD-sized output buffer.
    let rc = unsafe {
        RegGetValueW(key, subkey, value, RRF_RT_REG_DWORD, None, Some((&mut data as *mut u32).cast()), Some(&mut cb))
    };
    (rc == ERROR_SUCCESS).then_some(data)
}

/// Which `Uninstall` hive an app was found in (precedence order for merging duplicates).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UninstallSource {
    /// `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall` (64-bit view).
    #[default]
    Machine64,
    /// `HKLM\SOFTWARE\WOW6432Node\…\Uninstall` (32-bit installers).
    Machine32,
    /// `HKCU\…\Uninstall` (per-user installs).
    User,
}

/// One installed program from an `Uninstall` key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstalledApp {
    /// Registry subkey name (often a product code); stable id for the row.
    pub key: String,
    pub source: UninstallSource,
    pub name: String,
    pub publisher: String,
    pub version: String,
    /// `EstimatedSize` (KB in the registry) in bytes.
    pub size_bytes: Option<u64>,
    /// Parsed `InstallDate` (`YYYYMMDD`).
    pub install_date: Option<u32>,
    pub install_location: String,
    pub uninstall_string: String,
    pub quiet_uninstall_string: String,
}

impl InstalledApp {
    /// Whether Windows would offer an Uninstall button for this row.
    pub fn can_uninstall(&self) -> bool {
        !self.uninstall_string.is_empty() || !self.quiet_uninstall_string.is_empty()
    }

    fn dedup_key(&self) -> (String, String) {
        (self.name.trim().to_lowercase(), self.version.trim().to_lowercase())
    }

    /// Fills empty fields from a duplicate row of lower precedence.
    fn merge_from(&mut self, other: &Self) {
        let fill = |a: &mut String, b: &String| {
            if a.is_empty() {
                a.clone_from(b);
            }
        };
        fill(&mut self.publisher, &other.publisher);
        fill(&mut self.install_location, &other.install_location);
        fill(&mut self.uninstall_string, &other.uninstall_string);
        fill(&mut self.quiet_uninstall_string, &other.quiet_uninstall_string);
        self.size_bytes = self.size_bytes.or(other.size_bytes);
        self.install_date = self.install_date.or(other.install_date);
    }
}

/// Merges rows with the same name + version (case-insensitive), keeping the highest-precedence
/// source and filling its gaps from the others; sorted by name.
pub fn dedup_apps(mut apps: Vec<InstalledApp>) -> Vec<InstalledApp> {
    apps.sort_by_key(|a| a.source);
    let mut out: Vec<InstalledApp> = Vec::with_capacity(apps.len());
    let mut index: std::collections::HashMap<(String, String), usize> = std::collections::HashMap::new();
    for a in apps {
        match index.get(&a.dedup_key()) {
            Some(&i) => out[i].merge_from(&a),
            None => {
                index.insert(a.dedup_key(), out.len());
                out.push(a);
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.version.cmp(&b.version)));
    out
}

/// Every visible app under one `Uninstall` key (system components and patches skipped).
fn read_uninstall_root(root: HKEY, path: &str, view: REG_SAM_FLAGS, source: UninstallSource) -> Vec<InstalledApp> {
    let mut out = Vec::new();
    let mut key = HKEY::default();
    // SAFETY: key handle closed below.
    if unsafe { RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ | view, &mut key) } != ERROR_SUCCESS {
        return out;
    }
    let mut index = 0u32;
    loop {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: buffer and length describe `name`.
        let rc = unsafe { RegEnumKeyExW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
        index += 1;
        if rc == ERROR_NO_MORE_ITEMS {
            break;
        }
        if rc != ERROR_SUCCESS || index > 10_000 {
            if index > 10_000 {
                break;
            }
            continue;
        }
        let sub_name = &name[..(len as usize).min(name.len())];
        let sub = HSTRING::from_wide(sub_name);
        if reg_dword(key, &sub, windows::core::w!("SystemComponent")) == Some(1)
            || reg_string(key, &sub, windows::core::w!("ParentKeyName")).is_some()
        {
            continue;
        }
        let Some(display) = reg_string(key, &sub, windows::core::w!("DisplayName")) else {
            continue;
        };
        let s = |v: PCWSTR| reg_string(key, &sub, v).unwrap_or_default();
        out.push(InstalledApp {
            key: String::from_utf16_lossy(sub_name),
            source,
            name: display,
            publisher: s(windows::core::w!("Publisher")),
            version: s(windows::core::w!("DisplayVersion")),
            size_bytes: reg_dword(key, &sub, windows::core::w!("EstimatedSize")).filter(|&kb| kb > 0).map(|kb| u64::from(kb) * 1024),
            install_date: reg_string(key, &sub, windows::core::w!("InstallDate")).and_then(|d| parse_install_date(&d)),
            install_location: s(windows::core::w!("InstallLocation")),
            uninstall_string: s(windows::core::w!("UninstallString")),
            quiet_uninstall_string: s(windows::core::w!("QuietUninstallString")),
        });
    }
    // SAFETY: closing the key opened above.
    unsafe {
        let _ = RegCloseKey(key);
    }
    out
}

/// Raw rows from HKLM 64-bit, HKLM WOW6432Node and HKCU (not deduplicated).
fn read_all_uninstall() -> Vec<InstalledApp> {
    let mut all = read_uninstall_root(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, KEY_WOW64_64KEY, UninstallSource::Machine64);
    all.extend(read_uninstall_root(HKEY_LOCAL_MACHINE, UNINSTALL_KEY_WOW, KEY_WOW64_64KEY, UninstallSource::Machine32));
    all.extend(read_uninstall_root(HKEY_CURRENT_USER, UNINSTALL_KEY, REG_SAM_FLAGS(0), UninstallSource::User));
    all
}

/// Every installed app Windows would list (has an uninstall command), merged and sorted by name.
pub fn scan_installed_apps() -> Vec<InstalledApp> {
    dedup_apps(read_all_uninstall().into_iter().filter(InstalledApp::can_uninstall).collect())
}

fn recent_rows(apps: Vec<InstalledApp>) -> Vec<(u32, InstalledAppEntry)> {
    apps.into_iter()
        .filter_map(|a| {
            let date = a.install_date?;
            Some((
                date,
                InstalledAppEntry {
                    name: a.name,
                    version: a.version,
                    install_date: format_install_date(date),
                    install_location: a.install_location,
                },
            ))
        })
        .collect()
}

/// Sort by install date desc, dedupe by name+version, keep `limit`.
pub fn rank_installs(mut items: Vec<(u32, InstalledAppEntry)>, limit: usize) -> Vec<InstalledAppEntry> {
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|(_, e)| seen.insert((e.name.to_lowercase(), e.version.clone())))
        .map(|(_, e)| e)
        .take(limit)
        .collect()
}

/// Recently installed apps from HKLM (64/32-bit) and HKCU Uninstall keys.
pub fn scan_recent_installs() -> Vec<InstalledAppEntry> {
    rank_installs(recent_rows(read_all_uninstall()), MAX_INSTALLS)
}

/// Build the full Files hub snapshot.
pub fn scan_files_hub(cfg: &Config) -> FilesHubSnapshot {
    let everything_running = crate::everything::is_everything_running();
    let everything_installed = everything_running
        || crate::everything::resolve_everything_exe(&cfg.everything_exe).is_some()
        || crate::everything::resolve_everything_exe("").is_some();
    FilesHubSnapshot {
        everything_running,
        everything_installed,
        favorites: if cfg.favorite_folders.is_empty() { default_favorites() } else { cfg.favorite_folders.clone() },
        recent_downloads: scan_downloads(),
        recent_files: scan_recent_files(),
        recent_installs: scan_recent_installs(),
        available_terminals: crate::launchers::detect_terminals(),
        available_file_managers: crate::launchers::detect_file_managers(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_filtering() {
        for n in ["a.tmp", "Setup.EXE.crdownload", "movie.mkv.part", "desktop.ini", "Desktop.INI", "X.TMP"] {
            assert!(is_ignored_download(n), "{n} should be ignored");
        }
        for n in ["report.pdf", "partner.zip", "tmp", "part.txt", "folder"] {
            assert!(!is_ignored_download(n), "{n} should be kept");
        }
    }

    #[test]
    fn scan_recent_dir_sorts_and_filters() {
        let dir = std::env::temp_dir().join(format!("aether-files-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        for n in ["keep.txt", "skip.tmp", "skip.crdownload", "desktop.ini"] {
            fs::write(dir.join(n), b"x").unwrap();
        }
        let entries = scan_recent_dir(&dir, 20);
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"keep.txt"));
        assert!(names.contains(&"sub"));
        assert_eq!(names.len(), 2);
        assert!(entries.windows(2).all(|w| w[0].modified_epoch >= w[1].modified_epoch));
        assert_eq!(scan_recent_dir(&dir, 1).len(), 1);
        let _ = fs::remove_dir_all(&dir);
        assert!(scan_recent_dir(&dir, 5).is_empty());
    }

    #[test]
    fn downloads_and_recent_media() {
        let dir = std::env::temp_dir().join(format!("aether-files-media-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("folder.png")).unwrap();
        for (age, n) in ["new.zip", "new.PNG", "clip.mkv", "half.mp4.crdownload", "old.jpg"].iter().enumerate() {
            let file = fs::File::create(dir.join(n)).unwrap();
            let secs = 1_000_000 - age as u64 * 100;
            file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
        }
        let names = |v: Vec<FileEntry>| v.into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names(list_downloads(Some(&dir), 3)), ["folder.png", "new.zip", "new.PNG"]);
        // The limit applies after filtering, so non-media never crowds media out.
        assert_eq!(names(list_recent_media(Some(&dir), 2)), ["new.PNG", "clip.mkv"]);
        assert_eq!(names(list_recent_media(Some(&dir), 10)), ["new.PNG", "clip.mkv", "old.jpg"]);
        assert!(list_downloads(Some(&dir), 0).is_empty());
        let _ = fs::remove_dir_all(&dir);
        assert!(list_downloads(Some(&dir), 5).is_empty());
    }

    #[test]
    fn install_date_parsing() {
        assert_eq!(parse_install_date("20251128"), Some(20251128));
        assert_eq!(parse_install_date(" 20240101 "), Some(20240101));
        assert_eq!(parse_install_date("2025-11-28"), None);
        assert_eq!(parse_install_date("20251328"), None);
        assert_eq!(parse_install_date("20250100"), None);
        assert_eq!(parse_install_date("19000101"), None);
        assert_eq!(parse_install_date("2025112"), None);
        assert_eq!(parse_install_date(""), None);
        assert_eq!(format_install_date(20250105), "2025-01-05");
    }

    #[test]
    fn installs_ranked_and_deduped() {
        let mk = |n: &str, v: &str| InstalledAppEntry { name: n.into(), version: v.into(), ..Default::default() };
        let ranked = rank_installs(
            vec![(20240101, mk("Old", "1")), (20251101, mk("New", "2")), (20251101, mk("new", "2")), (20250601, mk("Mid", "1"))],
            2,
        );
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].name.to_lowercase(), "new");
        assert_eq!(ranked[1].name, "Mid");
    }

    fn app(name: &str, version: &str, source: UninstallSource) -> InstalledApp {
        InstalledApp { name: name.into(), version: version.into(), source, ..Default::default() }
    }

    #[test]
    fn installed_apps_merge_across_hives() {
        let mut a64 = app("Tool", "1.0", UninstallSource::Machine64);
        a64.uninstall_string = "u64".into();
        let mut a32 = app("tool ", "1.0", UninstallSource::Machine32);
        a32.uninstall_string = "u32".into();
        a32.quiet_uninstall_string = "q32".into();
        a32.size_bytes = Some(2048);
        a32.publisher = "Pub".into();
        let mut user = app("TOOL", "1.0", UninstallSource::User);
        user.install_date = Some(20250101);
        let other_ver = app("Tool", "2.0", UninstallSource::User);
        let zed = app("Zed", "1", UninstallSource::Machine32);
        let merged = dedup_apps(vec![zed, user, other_ver, a32, a64]);
        assert_eq!(merged.len(), 3, "{merged:?}");
        let t = &merged[0];
        assert_eq!((t.source, t.uninstall_string.as_str()), (UninstallSource::Machine64, "u64"), "highest precedence wins");
        assert_eq!(t.quiet_uninstall_string, "q32");
        assert_eq!((t.size_bytes, t.install_date, t.publisher.as_str()), (Some(2048), Some(20250101), "Pub"));
        assert_eq!(merged[1].version, "2.0");
        assert_eq!(merged[2].name, "Zed");
        assert!(t.can_uninstall() && !merged[2].can_uninstall());
        let rows = recent_rows(merged);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.install_date, "2025-01-01");
    }

    #[test]
    fn uninstall_key_reader_in_test_hive() {
        use windows::Win32::System::Registry::{RegDeleteKeyW, RegDeleteTreeW, RegSetKeyValueW, REG_DWORD, REG_SZ};
        let base = format!(r"Software\AetherShellTest\files-uninstall-{}", std::process::id());
        let set_sz = |sub: &str, name: &str, v: &str| {
            let w: Vec<u16> = v.encode_utf16().chain(Some(0)).collect();
            // SAFETY: data pointer/length describe `w`.
            let rc = unsafe {
                RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(format!(r"{base}\{sub}")), &HSTRING::from(name), REG_SZ.0, Some(w.as_ptr().cast()), (w.len() * 2) as u32)
            };
            assert_eq!(rc, ERROR_SUCCESS);
        };
        let set_dw = |sub: &str, name: &str, v: u32| {
            // SAFETY: DWORD data.
            let rc = unsafe {
                RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(format!(r"{base}\{sub}")), &HSTRING::from(name), REG_DWORD.0, Some((&v as *const u32).cast()), 4)
            };
            assert_eq!(rc, ERROR_SUCCESS);
        };
        set_sz("{GOOD}", "DisplayName", "Good App");
        set_sz("{GOOD}", "Publisher", "Good Co");
        set_sz("{GOOD}", "DisplayVersion", "3.1");
        set_dw("{GOOD}", "EstimatedSize", 1500);
        set_sz("{GOOD}", "InstallDate", "20251128");
        set_sz("{GOOD}", "UninstallString", r#""C:\Apps\good\uninst.exe""#);
        set_sz("{GOOD}", "QuietUninstallString", r#""C:\Apps\good\uninst.exe" /S"#);
        set_sz("{SYS}", "DisplayName", "Hidden Component");
        set_dw("{SYS}", "SystemComponent", 1);
        set_sz("{PATCH}", "DisplayName", "Update for Good App");
        set_sz("{PATCH}", "ParentKeyName", "{GOOD}");
        set_sz("{NONAME}", "UninstallString", "x");
        let rows = read_uninstall_root(HKEY_CURRENT_USER, &base, REG_SAM_FLAGS(0), UninstallSource::User);
        // SAFETY: deletes only the throw-away test subtree, then its now-empty key and parent.
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(base.as_str()));
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(base.as_str()));
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, windows::core::w!(r"Software\AetherShellTest"));
        }
        assert_eq!(rows.len(), 1, "{rows:?}");
        let g = &rows[0];
        assert_eq!((g.key.as_str(), g.name.as_str(), g.publisher.as_str(), g.version.as_str()), ("{GOOD}", "Good App", "Good Co", "3.1"));
        assert_eq!((g.size_bytes, g.install_date), (Some(1500 * 1024), Some(20251128)));
        assert_eq!(g.quiet_uninstall_string, r#""C:\Apps\good\uninst.exe" /S"#);
        assert!(g.can_uninstall());
    }

    #[test]
    #[ignore = "reads this machine's registry and shell folders; run with --ignored --nocapture"]
    fn live_scan() {
        let s = scan_files_hub(&Config::default());
        println!(
            "running={} installed={} favorites={} downloads={} recent={} installs={} terminals={:?} managers={:?}",
            s.everything_running,
            s.everything_installed,
            s.favorites.len(),
            s.recent_downloads.len(),
            s.recent_files.len(),
            s.recent_installs.len(),
            s.available_terminals,
            s.available_file_managers
        );
        let apps = scan_installed_apps();
        println!("installed apps: {}", apps.len());
        assert!(apps.iter().all(InstalledApp::can_uninstall));
        assert!(!s.available_terminals.is_empty());
    }

    #[test]
    fn shortcut_resolution_roundtrip() {
        let dir = std::env::temp_dir().join(format!("aether-files-lnk-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target file.txt");
        let lnk = dir.join("t.lnk");
        fs::write(&target, b"x").unwrap();
        let _com = ComGuard::init();
        // SAFETY: COM is initialised above; all strings outlive the calls.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(&HSTRING::from(target.as_os_str())).unwrap();
            let persist: IPersistFile = link.cast().unwrap();
            persist.Save(&HSTRING::from(lnk.as_os_str()), true).unwrap();
        }
        let resolved = resolve_shortcut(&lnk).expect("shortcut resolves");
        assert_eq!(fs::canonicalize(&resolved).unwrap(), fs::canonicalize(&target).unwrap());
        assert!(resolve_shortcut(&dir.join("missing.lnk")).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_favorites_non_empty() {
        assert!(!default_favorites().is_empty());
    }
}
