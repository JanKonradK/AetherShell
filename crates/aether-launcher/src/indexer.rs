//! Comprehensive Windows application discovery + `.lnk` resolution + direct `.exe` lookup +
//! frecency persistence.
//!
//! Sources (highest display-name priority first):
//! 1. Start Menu (user + `%ProgramData%`, depth 4)
//! 2. Desktop (user + Public, depth 1)
//! 3. `shell:AppsFolder` (Store / MSIX / packaged Win32 apps)
//! 4. Registry `App Paths` (`HKCU`, `HKLM`, `WOW6432Node`) — exact `.exe` registrations
//! 5. Registry `Uninstall` hives (`HKCU`, `HKLM`, `WOW6432Node`) — `DisplayIcon` / `InstallLocation`
//! 6. User & system install roots (`%LOCALAPPDATA%\Programs`, `WindowsApps` aliases, `WinGet\Links`,
//!    Scoop / Chocolatey shims, shallow `Program Files` / `Program Files (x86)` top-level app exes)
//! 7. Core Windows GUI tools in `%SystemRoot%\System32`
//!
//! Entries sharing the same normalized name OR canonical target executable merge cleanly so the
//! nicest display name wins while retaining the executable filename (`exe_name`) and all searchable
//! `aliases` (e.g., `"Windows Terminal"` keeps `exe_name = "wt.exe"` and `"windowsterminal.exe"`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use aether_types::Config;
use walkdir::WalkDir;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Storage::FileSystem::SearchPathW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};

/// A launchable application discovered on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    pub name: String,
    pub path: String,
    pub subtitle: String,
    /// Lowercase executable filename (`"code.exe"`, `"chrome.exe"`), empty for pure UWP without alias.
    pub exe_name: String,
    /// Additional searchable names / stems / execution aliases (all lowercase).
    pub aliases: Vec<String>,
    pub uses: u32,
}

impl AppEntry {
    pub fn new(name: String, path: String, subtitle: String, uses: u32) -> Self {
        let exe_name = infer_exe_name(&path, &subtitle);
        let aliases = default_aliases(&name, &exe_name);
        Self { name, path, subtitle, exe_name, aliases, uses }
    }
}

/// Name fragments that mark links not worth showing.
const IGNORED: &[&str] = &[
    "uninstall",
    "readme",
    "read me",
    "release notes",
    "help",
    "license",
    "website",
    "documentation",
    "manual",
    "changelog",
];

/// Helper / background executable name fragments skipped during shallow Program Files scans.
const EXE_NOISE: &[&str] = &[
    "unins",
    "uninstall",
    "setup",
    "install",
    "update",
    "updater",
    "crash",
    "reporter",
    "helper",
    "redist",
    "vcredist",
    "vc_redist",
    "dxsetup",
    "elevation",
    "service",
    "daemon",
    "agent",
    "webview",
    "cef",
    "subproc",
    "conhost",
    "maintenance",
    "repair",
    "register",
    "cleanup",
    "launcher_helper",
    "notification",
    "overlay",
    "createdump",
    "squirrel",
];

const APP_PATHS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
const APP_PATHS_WOW: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths";
const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_WOW: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// Well-known built-in Windows GUI tools guaranteed to be searchable by name and `.exe`.
const SYSTEM_TOOLS: &[(&str, &str)] = &[
    ("Notepad", "notepad.exe"),
    ("Paint", "mspaint.exe"),
    ("Calculator", "calc.exe"),
    ("Command Prompt", "cmd.exe"),
    ("Windows PowerShell", "powershell.exe"),
    ("Registry Editor", "regedit.exe"),
    ("Task Manager", "taskmgr.exe"),
    ("Remote Desktop Connection", "mstsc.exe"),
    ("File Explorer", "explorer.exe"),
    ("Control Panel", "control.exe"),
    ("DirectX Diagnostic Tool", "dxdiag.exe"),
    ("System Information", "msinfo32.exe"),
    ("Disk Cleanup", "cleanmgr.exe"),
    ("Character Map", "charmap.exe"),
    ("Resource Monitor", "resmon.exe"),
    ("Performance Monitor", "perfmon.exe"),
    ("Snipping Tool", "snippingtool.exe"),
    ("Volume Mixer", "sndvol.exe"),
    ("Services", "services.msc"),
    ("Device Manager", "devmgmt.msc"),
    ("Disk Management", "diskmgmt.msc"),
    ("Event Viewer", "eventvwr.msc"),
    ("Windows Defender Firewall", "wf.msc"),
];

/// Scans all known Windows app locations, deduplicated cleanly and sorted by name.
pub fn scan_apps(frecency: &HashMap<String, u32>) -> Vec<AppEntry> {
    let mut disk = scan_disk(frecency);
    let folder = crate::apps_folder::enumerate_items();
    let app_paths = scan_app_paths(frecency);
    let uninstall = scan_uninstall(frecency);
    let shallow = scan_program_dirs(frecency);
    let sys_tools = scan_system_tools(frecency);

    // Priority order: Start Menu / Desktop shortcuts -> AppsFolder -> Registry App Paths ->
    // Registry Uninstall -> shallow Program dirs -> built-in System32 tools.
    disk.extend(app_paths);
    disk.extend(uninstall);
    disk.extend(shallow);
    disk.extend(sys_tools);
    merge_apps(disk, folder, frecency)
}

/// Shortcuts and executables under primary user/system shortcut roots.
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

/// Directories scanned for shortcuts and execution shims, with their walk depth.
fn scan_roots() -> Vec<(PathBuf, usize)> {
    let mut roots = Vec::new();
    if let Some(appdata) = dirs::config_dir() {
        roots.push((appdata.join(r"Microsoft\Windows\Start Menu\Programs"), 4));
    }
    let program_data = std::env::var_os("ProgramData").map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    roots.push((program_data.join(r"Microsoft\Windows\Start Menu\Programs"), 4));
    if let Some(local) = dirs::data_local_dir() {
        roots.push((local.join(r"Microsoft\WinGet\Links"), 1));
        roots.push((local.join(r"Microsoft\WindowsApps"), 1));
    }
    if let Some(home) = dirs::home_dir() {
        roots.push((home.join(r"scoop\shims"), 1));
    }
    roots.push((program_data.join(r"chocolatey\bin"), 1));
    if let Some(desktop) = dirs::desktop_dir() {
        roots.push((desktop, 1));
    }
    let public_desktop = std::env::var_os("PUBLIC")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"))
        .join("Desktop");
    roots.push((public_desktop, 1));
    roots.into_iter().filter(|(p, _)| p.is_dir()).collect()
}

/// Registry `App Paths` (`chrome.exe`, `firefox.exe`, `code.exe`, `7zFM.exe`, etc.).
fn scan_app_paths(frecency: &HashMap<String, u32>) -> Vec<AppEntry> {
    let mut out = Vec::new();
    for (root, base) in [
        (HKEY_CURRENT_USER, APP_PATHS),
        (HKEY_LOCAL_MACHINE, APP_PATHS),
        (HKEY_LOCAL_MACHINE, APP_PATHS_WOW),
    ] {
        for sub in reg_subkeys(root, base) {
            let sub_l = sub.trim().to_ascii_lowercase();
            if !sub_l.ends_with(".exe") {
                continue;
            }
            let key = format!(r"{base}\{sub}");
            let Some(raw) = reg_string(root, &key, None) else { continue };
            let target = clean_reg_path(&raw);
            if target.is_empty() || !path_exists_fast(&target) {
                continue;
            }
            let name = pretty_exe_name(&sub);
            if is_setup_noise(&name, &target) {
                continue;
            }
            let mut app = AppEntry::new(
                name.clone(),
                target.clone(),
                target,
                frecency.get(&normalize(&name)).copied().unwrap_or(0),
            );
            add_alias(&mut app.aliases, &sub_l);
            if let Some(stem) = sub_l.strip_suffix(".exe") {
                add_alias(&mut app.aliases, stem);
            }
            out.push(app);
        }
    }
    out
}

/// Registry `Uninstall` hives (`DisplayName` + `DisplayIcon` exe or matching exe in `InstallLocation`).
fn scan_uninstall(frecency: &HashMap<String, u32>) -> Vec<AppEntry> {
    let mut out = Vec::new();
    for (root, base) in [
        (HKEY_CURRENT_USER, UNINSTALL),
        (HKEY_LOCAL_MACHINE, UNINSTALL),
        (HKEY_LOCAL_MACHINE, UNINSTALL_WOW),
    ] {
        for sub in reg_subkeys(root, base) {
            let key = format!(r"{base}\{sub}");
            let Some(display_name) = reg_string(root, &key, Some("DisplayName")) else { continue };
            let name = display_name.trim().to_string();
            if name.len() < 2 || IGNORED.iter().any(|w| name.to_lowercase().contains(w)) || is_setup_noise(&name, "") {
                continue;
            }
            // Prefer DisplayIcon when it points to a real non-setup `.exe`.
            let icon_exe = reg_string(root, &key, Some("DisplayIcon"))
                .map(|s| clean_reg_path(&s))
                .filter(|p| {
                    let l = p.to_ascii_lowercase();
                    l.ends_with(".exe") && !is_exe_noise_path(&l) && path_exists_fast(p)
                });
            let exe = icon_exe.or_else(|| {
                let loc = reg_string(root, &key, Some("InstallLocation"))
                    .map(|s| clean_reg_path(&s))
                    .filter(|p| !p.is_empty())?;
                find_main_exe_in_dir(Path::new(&loc), &name)
            });
            let Some(exe) = exe else { continue };
            if is_setup_noise(&name, &exe) {
                continue;
            }
            let uses = frecency.get(&normalize(&name)).copied().unwrap_or(0);
            out.push(AppEntry::new(name, exe.clone(), exe, uses));
        }
    }
    out
}

/// Shallow scan of `%LOCALAPPDATA%\Programs` (depth 3) and `Program Files` / `(x86)` (depth 2)
/// for top-level user-facing `.exe`s installed without Start Menu shortcuts.
fn scan_program_dirs(frecency: &HashMap<String, u32>) -> Vec<AppEntry> {
    let mut dirs_to_scan: Vec<(PathBuf, usize)> = Vec::new();
    if let Some(local) = dirs::data_local_dir() {
        dirs_to_scan.push((local.join("Programs"), 3));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        dirs_to_scan.push((PathBuf::from(pf), 2));
    }
    if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
        dirs_to_scan.push((PathBuf::from(pf86), 2));
    }

    let mut out = Vec::new();
    for (root, depth) in dirs_to_scan {
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&root)
            .max_depth(depth)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                if e.file_type().is_dir() {
                    let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                    !matches!(
                        n.as_str(),
                        "windowsapps"
                            | "common files"
                            | "reference assemblies"
                            | "msbuild"
                            | "windows kits"
                            | "internet explorer"
                            | "windows defender"
                            | "windows mail"
                            | "windows media player"
                            | "windows nt"
                            | "windows photo viewer"
                            | "windows portable devices"
                            | "windows security"
                            | "windowspowershell"
                            | "node_modules"
                            | "locales"
                            | "resources"
                    )
                } else {
                    true
                }
            })
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
            if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
                continue;
            }
            let p_str = p.to_string_lossy().into_owned();
            let lower = p_str.to_ascii_lowercase();
            if is_exe_noise_path(&lower) {
                continue;
            }
            let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
            let name = pretty_exe_name(&stem);
            if name.len() < 2 || is_setup_noise(&name, &p_str) {
                continue;
            }
            let uses = frecency.get(&normalize(&name)).copied().unwrap_or(0);
            out.push(AppEntry::new(name, p_str.clone(), p_str, uses));
        }
    }
    out
}

/// Core Windows System32 / Windows GUI utilities (`notepad.exe`, `mspaint.exe`, `cmd.exe`, ...).
fn scan_system_tools(frecency: &HashMap<String, u32>) -> Vec<AppEntry> {
    let win_dir = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let sys32 = win_dir.join("System32");
    let mut out = Vec::new();
    for &(label, exe) in SYSTEM_TOOLS {
        let candidate = if sys32.join(exe).is_file() {
            sys32.join(exe)
        } else if win_dir.join(exe).is_file() {
            win_dir.join(exe)
        } else {
            continue;
        };
        let path_str = candidate.to_string_lossy().into_owned();
        let uses = frecency.get(&normalize(label)).copied().unwrap_or(0);
        let mut entry = AppEntry::new(label.to_string(), path_str.clone(), path_str, uses);
        add_alias(&mut entry.aliases, &exe.to_ascii_lowercase());
        if let Some(stem) = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".msc")) {
            add_alias(&mut entry.aliases, &stem.to_ascii_lowercase());
        }
        out.push(entry);
    }
    out
}

/// Resolves a direct executable query (`foo.exe`, `cmd.exe`, `C:\Tools\my.exe`) on disk, in
/// Registry `App Paths`, or via `SearchPathW` (`PATH` / `System32` / `WindowsApps`).
pub fn resolve_direct_exe(query: &str) -> Option<AppEntry> {
    let raw = query.trim().trim_matches('"');
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let has_exec_ext = [".exe", ".lnk", ".msc", ".cpl", ".bat", ".cmd"].iter().any(|e| lower.ends_with(e));

    // 1. Direct existing path on disk (`C:\...\foo.exe` or `.lnk`).
    let p = Path::new(raw);
    if p.is_absolute() && has_exec_ext && path_exists_fast(raw) {
        let name = p.file_stem().map(|s| pretty_exe_name(&s.to_string_lossy())).unwrap_or_else(|| raw.to_string());
        return Some(AppEntry::new(name, raw.to_string(), raw.to_string(), 0));
    }

    // 2. Bare filename (`foo.exe`, `regedit.exe`, `services.msc`) — no path separators.
    if !has_exec_ext || raw.contains(['\\', '/', ':', '*', '?', '<', '>', '|']) {
        return None;
    }
    // Check Registry App Paths first (finds Chrome, Firefox, Code, 7zFM, etc. even if not on PATH).
    if lower.ends_with(".exe") {
        for (root, base) in [
            (HKEY_CURRENT_USER, APP_PATHS),
            (HKEY_LOCAL_MACHINE, APP_PATHS),
            (HKEY_LOCAL_MACHINE, APP_PATHS_WOW),
        ] {
            if let Some(val) = reg_string(root, &format!(r"{base}\{raw}"), None) {
                let target = clean_reg_path(&val);
                if !target.is_empty() && path_exists_fast(&target) {
                    let name = pretty_exe_name(raw);
                    let mut app = AppEntry::new(name, target.clone(), target, 0);
                    add_alias(&mut app.aliases, &lower);
                    return Some(app);
                }
            }
        }
    }
    // Check PATH / System32 / Windows / WindowsApps via Win32 SearchPathW.
    if let Some(found) = search_path_win32(raw) {
        let name = pretty_exe_name(raw);
        let mut app = AppEntry::new(name, found.clone(), found, 0);
        add_alias(&mut app.aliases, &lower);
        return Some(app);
    }
    None
}

fn search_path_win32(file: &str) -> Option<String> {
    let wfile = HSTRING::from(file);
    let mut buf = vec![0u16; 1024];
    // SAFETY: valid NUL-terminated string and explicit output slice.
    let n = unsafe { SearchPathW(PCWSTR::null(), &wfile, PCWSTR::null(), Some(&mut buf), None) } as usize;
    (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
}

/// Disk entries first (deduped by normalized name AND canonical executable target while merging
/// aliases), then AppsFolder items not already present.
pub fn merge_apps(
    disk: Vec<AppEntry>,
    folder: Vec<crate::apps_folder::AppsFolderItem>,
    frecency: &HashMap<String, u32>,
) -> Vec<AppEntry> {
    let mut by_name: HashMap<String, AppEntry> = HashMap::new();
    // Canonical target exe path -> normalized name key in `by_name`.
    let mut by_target: HashMap<String, String> = HashMap::new();

    for app in disk {
        let name_key = normalize(&app.name);
        if name_key.is_empty() {
            continue;
        }
        let target_key = canonical_exe_target(&app.path, &app.subtitle);
        if let Some(existing) = by_name.get_mut(&name_key) {
            merge_entry_meta(existing, &app);
            continue;
        }
        if let Some(ref tk) = target_key {
            if let Some(owner_name) = by_target.get(tk).cloned() {
                if let Some(existing) = by_name.get_mut(&owner_name) {
                    merge_entry_meta(existing, &app);
                    continue;
                }
            }
            by_target.insert(tk.clone(), name_key.clone());
        }
        by_name.insert(name_key, app);
    }

    for item in folder {
        let key = normalize(&item.name);
        if key.is_empty() {
            continue;
        }
        if let Some(existing) = by_name.get_mut(&key) {
            // Attach parsing name / known aliases if useful.
            if existing.exe_name.is_empty() && item.parsing_name.to_ascii_lowercase().ends_with(".exe") {
                existing.exe_name = basename_lower(&item.parsing_name);
            }
            continue;
        }
        let subtitle = if item.is_packaged() { "App" } else { "Desktop app" };
        let target = item.shell_target();
        let mut entry = AppEntry::new(
            item.name,
            target,
            subtitle.into(),
            frecency.get(&key).copied().unwrap_or(0),
        );
        // Well-known UWP execution aliases so `wt.exe` finds Windows Terminal, `calc.exe` Calculator, etc.
        if key == "windows terminal" || key == "terminal" {
            if entry.exe_name.is_empty() {
                entry.exe_name = "wt.exe".into();
            }
            add_alias(&mut entry.aliases, "wt.exe");
            add_alias(&mut entry.aliases, "wt");
            add_alias(&mut entry.aliases, "windowsterminal.exe");
        }
        by_name.insert(key, entry);
    }

    let mut apps: Vec<_> = by_name.into_values().collect();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

fn merge_entry_meta(dst: &mut AppEntry, src: &AppEntry) {
    dst.uses = dst.uses.max(src.uses);
    if dst.exe_name.is_empty() && !src.exe_name.is_empty() {
        dst.exe_name = src.exe_name.clone();
    }
    if !src.exe_name.is_empty() {
        add_alias(&mut dst.aliases, &src.exe_name);
    }
    let src_name = normalize(&src.name);
    if !src_name.is_empty() && src_name != normalize(&dst.name) {
        add_alias(&mut dst.aliases, &src_name);
    }
    for a in &src.aliases {
        add_alias(&mut dst.aliases, a);
    }
}

fn canonical_exe_target(path: &str, subtitle: &str) -> Option<String> {
    let pick = if subtitle.to_ascii_lowercase().ends_with(".exe") && Path::new(subtitle).is_absolute() {
        subtitle
    } else if path.to_ascii_lowercase().ends_with(".exe") && Path::new(path).is_absolute() {
        path
    } else {
        return None;
    };
    let lower = pick.replace('/', "\\").trim().to_ascii_lowercase();
    // Skip generic host / Electron Update.exe targets so unrelated apps never collide.
    let base = basename_lower(&lower);
    if matches!(base.as_str(), "update.exe" | "cmd.exe" | "powershell.exe" | "pwsh.exe" | "javaw.exe" | "java.exe" | "python.exe" | "pythonw.exe" | "rundll32.exe" | "mmc.exe" | "explorer.exe") {
        return None;
    }
    Some(lower)
}

fn infer_exe_name(path: &str, subtitle: &str) -> String {
    let sub_base = basename_lower(subtitle);
    if sub_base.ends_with(".exe") || sub_base.ends_with(".msc") || sub_base.ends_with(".cpl") {
        return sub_base;
    }
    let path_base = basename_lower(path);
    if path_base.ends_with(".exe") || path_base.ends_with(".msc") || path_base.ends_with(".cpl") {
        return path_base;
    }
    String::new()
}

fn default_aliases(name: &str, exe_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    if !exe_name.is_empty() {
        add_alias(&mut out, exe_name);
        if let Some(stem) = exe_name.strip_suffix(".exe").or_else(|| exe_name.strip_suffix(".msc")) {
            add_alias(&mut out, stem);
        }
    }
    let lower = normalize(name);
    if lower == "visual studio code" {
        add_alias(&mut out, "vscode");
        add_alias(&mut out, "code.exe");
    } else if lower == "windows terminal" || lower == "terminal" {
        add_alias(&mut out, "wt.exe");
        add_alias(&mut out, "wt");
        add_alias(&mut out, "windowsterminal.exe");
    } else if lower == "google chrome" {
        add_alias(&mut out, "chrome.exe");
    } else if lower == "microsoft edge" {
        add_alias(&mut out, "msedge.exe");
    } else if lower == "discord" {
        add_alias(&mut out, "discord.exe");
    }
    out
}

fn add_alias(aliases: &mut Vec<String>, raw: &str) {
    let a = raw.trim().to_ascii_lowercase();
    if !a.is_empty() && !aliases.iter().any(|x| x == &a) {
        aliases.push(a);
    }
}

fn basename_lower(p: &str) -> String {
    let p = p.trim().trim_matches('"');
    p.rsplit(['\\', '/']).next().unwrap_or(p).to_ascii_lowercase()
}

fn path_exists_fast(p: &str) -> bool {
    std::fs::symlink_metadata(Path::new(p)).is_ok()
}

fn clean_reg_path(raw: &str) -> String {
    let s = raw.trim();
    let (path, rest) = if let Some(stripped) = s.strip_prefix('"') {
        match stripped.find('"') {
            Some(end) => (&stripped[..end], &stripped[end + 1..]),
            None => (stripped, ""),
        }
    } else {
        (s, "")
    };
    let path = if rest.is_empty() {
        match path.rfind(',') {
            Some(i) if path[i + 1..].trim().trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) => &path[..i],
            _ => path,
        }
    } else {
        path
    };
    expand_env_vars(path.trim())
}

fn expand_env_vars(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var = &after[..end];
            if let Ok(val) = std::env::var(var) {
                out.push_str(&val);
            } else {
                out.push('%');
                out.push_str(var);
                out.push('%');
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn is_exe_noise_path(lower_path: &str) -> bool {
    let base = basename_lower(lower_path);
    let stem = base.strip_suffix(".exe").unwrap_or(&base);
    EXE_NOISE.iter().any(|n| stem.contains(n))
}

fn pretty_exe_name(file_or_stem: &str) -> String {
    let base = file_or_stem.rsplit(['\\', '/']).next().unwrap_or(file_or_stem);
    let stem = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .or_else(|| base.strip_suffix(".msc"))
        .or_else(|| base.strip_suffix(".cpl"))
        .unwrap_or(base);
    match stem.to_ascii_lowercase().as_str() {
        "wt" | "windowsterminal" => return "Windows Terminal".into(),
        "code" => return "Visual Studio Code".into(),
        "chrome" => return "Google Chrome".into(),
        "msedge" => return "Microsoft Edge".into(),
        "firefox" => return "Firefox".into(),
        "obs64" => return "OBS Studio".into(),
        "7zfm" => return "7-Zip File Manager".into(),
        "devenv" => return "Visual Studio".into(),
        "pwsh" => return "PowerShell 7".into(),
        "winword" => return "Microsoft Word".into(),
        "excel" => return "Microsoft Excel".into(),
        "powerpnt" => return "Microsoft PowerPoint".into(),
        "outlook" | "olk" => return "Microsoft Outlook".into(),
        "fpilot" => return "File Pilot".into(),
        _ => {}
    }
    let clean = stem.replace(['_', '-'], " ");
    let mut chars = clean.trim().chars();
    match chars.next() {
        Some(f) => f.to_uppercase().chain(chars).collect(),
        None => stem.to_string(),
    }
}

fn find_main_exe_in_dir(dir: &Path, display_name: &str) -> Option<String> {
    if !dir.is_dir() {
        return None;
    }
    let dn = display_name.to_ascii_lowercase();
    let dn_compact: String = dn.chars().filter(|c| c.is_alphanumeric()).collect();
    let mut best: Option<(i32, PathBuf)> = None;
    let Ok(rd) = std::fs::read_dir(dir) else { return None };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() || !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
            continue;
        }
        let lower = p.to_string_lossy().to_ascii_lowercase();
        if is_exe_noise_path(&lower) {
            continue;
        }
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let stem_compact: String = stem.chars().filter(|c| c.is_alphanumeric()).collect();
        let score = if stem_compact == dn_compact {
            100
        } else if !dn_compact.is_empty() && (dn_compact.contains(&stem_compact) || stem_compact.contains(&dn_compact)) {
            60
        } else {
            10
        };
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, p));
        }
    }
    best.map(|(_, p)| p.to_string_lossy().into_owned())
}

/// Builds an entry for a supported file, or `None` for ignored/unsupported files.
fn to_entry(path: &Path, frecency: &HashMap<String, u32>) -> Option<AppEntry> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "lnk" | "exe" | "url") {
        return None;
    }
    let raw_stem = path.file_stem()?.to_string_lossy().to_string();
    let name = if ext == "exe" { pretty_exe_name(&raw_stem) } else { raw_stem.clone() };
    let lower = name.to_lowercase();
    if IGNORED.iter().any(|w| lower.contains(w)) {
        return None;
    }
    if ext == "exe" && is_exe_noise_path(&path.to_string_lossy().to_ascii_lowercase()) {
        return None;
    }
    let subtitle = if ext == "lnk" {
        resolve_lnk(path).map(|(target, _)| target).unwrap_or_else(|| path.display().to_string())
    } else {
        path.display().to_string()
    };
    let mut entry = AppEntry::new(
        name.clone(),
        path.display().to_string(),
        subtitle,
        frecency.get(&normalize(&name)).copied().unwrap_or(0),
    );
    if ext == "exe" {
        add_alias(&mut entry.aliases, &format!("{}.exe", raw_stem.to_ascii_lowercase()));
        add_alias(&mut entry.aliases, &raw_stem.to_ascii_lowercase());
    }
    Some(entry)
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
    use windows::core::Interface;
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, SHGetPathFromIDListW, ShellLink};

    let _com = ComGuard::init();
    // SAFETY: COM is initialised on this thread; buffers are passed with their length and the ID list is freed once.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;

        let mut target = link.GetIDList().ok().and_then(|pidl| {
            let mut buf = [0u16; 260];
            let ok = SHGetPathFromIDListW(pidl, &mut buf).as_bool();
            CoTaskMemFree(Some(pidl as *const _));
            ok.then(|| wide_to_string(&buf)).filter(|s| !s.is_empty())
        });
        if target.is_none() {
            let mut buf = [0u16; 1024];
            if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_ok() {
                let s = wide_to_string(&buf);
                if !s.is_empty() {
                    target = Some(s);
                }
            }
        }
        let target = target?;
        let mut args = [0u16; 1024];
        let args = link.GetArguments(&mut args).ok().map(|_| wide_to_string(&args)).filter(|s| !s.is_empty());
        Some((target, args))
    }
}

fn wide_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

struct RegKey(HKEY);
impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: opened by RegOpenKeyExW.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn reg_string(root: HKEY, subkey: &str, value: Option<&str>) -> Option<String> {
    let key = HSTRING::from(subkey);
    let val = value.map(HSTRING::from);
    let val_ptr = val.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut bytes = 0u32;
    // SAFETY: size query with NULL data.
    let r = unsafe { RegGetValueW(root, &key, val_ptr, flags, None, None, Some(&mut bytes)) };
    if r != ERROR_SUCCESS || bytes < 2 || bytes > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    bytes = (buf.len() * 2) as u32;
    // SAFETY: `bytes` matches buffer size.
    let r = unsafe {
        RegGetValueW(root, &key, val_ptr, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn reg_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let mut raw = HKEY::default();
    // SAFETY: out handle owned by RegKey.
    let r = unsafe { RegOpenKeyExW(root, &HSTRING::from(subkey), None, KEY_READ, &mut raw) };
    if r != ERROR_SUCCESS {
        return Vec::new();
    }
    let key = RegKey(raw);
    let mut out = Vec::new();
    for i in 0..4096u32 {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: buffer + character length.
        let r = unsafe { RegEnumKeyExW(key.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        if r != ERROR_SUCCESS {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

/// Balances a successful `CoInitializeEx` with `CoUninitialize` on drop.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        // S_FALSE (already initialized) still requires a matching uninit; RPC_E_CHANGED_MODE does not.
        // SAFETY: initialises COM on this thread; the matching CoUninitialize runs only if this succeeded.
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this thread.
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
    fn merge_prefers_disk_and_adds_folder_apps_and_merges_exe_aliases() {
        use crate::apps_folder::AppsFolderItem;
        let disk = vec![
            AppEntry::new("Calculator".into(), r"C:\x\Calculator.lnk".into(), "t".into(), 0),
            AppEntry::new("Google Chrome".into(), r"C:\Start\Google Chrome.lnk".into(), r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(), 0),
            AppEntry::new("Chrome".into(), r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(), r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(), 2),
        ];
        let folder = vec![
            AppsFolderItem { name: "calculator".into(), parsing_name: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into() },
            AppsFolderItem { name: "Photos".into(), parsing_name: "Microsoft.Windows.Photos_8wekyb3d8bbwe!App".into() },
        ];
        let mut f = HashMap::new();
        f.insert("photos".to_string(), 7);
        let apps = merge_apps(disk, folder, &f);
        assert_eq!(apps.len(), 3, "same chrome.exe target merges into Google Chrome");
        let chrome = apps.iter().find(|a| a.name == "Google Chrome").unwrap();
        assert_eq!(chrome.exe_name, "chrome.exe");
        assert_eq!(chrome.uses, 2);
        assert!(chrome.aliases.contains(&"chrome.exe".to_string()));
        let calc = apps.iter().find(|a| a.name == "Calculator").unwrap();
        assert_eq!(calc.path, r"C:\x\Calculator.lnk");
        let photos = apps.iter().find(|a| a.name == "Photos").unwrap();
        assert_eq!(photos.path, r"shell:AppsFolder\Microsoft.Windows.Photos_8wekyb3d8bbwe!App");
        assert_eq!((photos.uses, photos.subtitle.as_str()), (7, "App"));
    }

    #[test]
    fn direct_exe_resolver_finds_system_notepad() {
        let hit = resolve_direct_exe("notepad.exe").expect("notepad.exe must resolve via SearchPathW");
        assert_eq!(hit.exe_name, "notepad.exe");
        assert!(hit.path.to_ascii_lowercase().ends_with("notepad.exe"));
        assert!(resolve_direct_exe("not_a_real_binary_xyz_999.exe").is_none());
    }
}
