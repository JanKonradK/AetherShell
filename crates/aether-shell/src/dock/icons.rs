//! Dock icon + display-name resolution (runs on the `aether-icons` STA thread, never on UI).
//!
//! Pinned spec order: `aumid:` → absolute path (WindowsApps alias → AppExecLink) → App Paths
//! (HKCU, HKLM, WOW6432Node) → `SearchPathW` (+ alias) → app index (non-blocking closure) →
//! Uninstall `DisplayIcon` → monogram. Running items add an AppsFolder fast path for packaged
//! apps and a live-HWND icon before the monogram. Display names come from the app index,
//! `FileDescription`, the shell display name (`PKEY_ItemNameDisplay`) or a cleaned exe stem;
//! never the window title.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use parking_lot::Mutex;

pub use aether_system::app_identity::{clean_stem_name, file_description, shell_display_name};
use aether_types::DockAppItem;
use aether_ui::icons::{self as ui_icons, IconSource, RawIcon};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetFileAttributesW, SearchPathW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    RRF_RT_REG_SZ,
};
use windows::Win32::System::IO::DeviceIoControl;

/// `IO_REPARSE_TAG_APPEXECLINK`.
pub const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001B;
const MAX_REPARSE_BUF: usize = 16 * 1024;
const APP_PATHS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
const APP_PATHS_WOW: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths";
const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_WOW: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// Hit from the launcher app index (`.lnk` path + its user-facing name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIndexHit {
    pub path: String,
    pub name: String,
}

/// Deterministic monogram tile seed: hue from FNV-1a of the name + uppercase initial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonogramSeed {
    pub hue: u32,
    pub initial: char,
}

/// Where the icon comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconTarget {
    /// Packaged app by AUMID (`shell:AppsFolder\{aumid}`).
    AppsFolder(String),
    /// File / `.exe` / `.lnk` path.
    ShellPath(String),
    /// Live window icon.
    Hwnd(isize),
    Monogram(MonogramSeed),
}

impl IconTarget {
    /// Shell parsing name for `IShellItemImageFactory`.
    pub fn parsing_name(&self) -> Option<String> {
        match self {
            Self::AppsFolder(aumid) => Some(format!(r"shell:AppsFolder\{aumid}")),
            Self::ShellPath(p) => Some(p.clone()),
            Self::Hwnd(_) | Self::Monogram(_) => None,
        }
    }

    /// Async icon request source (`None` → draw the monogram tile).
    pub fn icon_source(&self) -> Option<IconSource> {
        match self {
            Self::AppsFolder(_) => self.parsing_name().map(IconSource::ShellItem),
            Self::ShellPath(p) => Some(IconSource::Path(p.clone())),
            Self::Hwnd(h) => Some(IconSource::Hwnd(*h)),
            Self::Monogram(_) => None,
        }
    }
}

/// Resolution result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub target: IconTarget,
    /// Grouping key: lowercase AUMID ‖ lowercase exe path ‖ lowercase spec.
    pub app_id: String,
    /// User-facing name.
    pub display_name: String,
}

/// System lookups used by the resolver (mocked in tests).
pub trait ResolveEnv {
    fn exists(&self, path: &str) -> bool;
    /// `[PFN, AUMID, target]` when `path` is an AppExecLink reparse point.
    fn appexeclink(&self, path: &str) -> Option<[String; 3]>;
    fn app_paths(&self, name: &str) -> Option<String>;
    fn search_path(&self, name: &str) -> Option<String>;
    /// Must never block (try-lock the index; `None` when busy).
    fn app_index(&self, name: &str) -> Option<AppIndexHit>;
    /// `(icon path, DisplayName)` from an Uninstall key whose `DisplayIcon` basename matches.
    fn uninstall_icon(&self, name: &str) -> Option<(String, String)>;
    fn file_description(&self, path: &str) -> Option<String>;
    fn shell_display_name(&self, parsing_name: &str) -> Option<String>;
}

// ---------------------------------------------------------------------------------------------
// Pure helpers

/// Parse a raw `REPARSE_DATA_BUFFER` of tag `IO_REPARSE_TAG_APPEXECLINK`:
/// `tag u32 · len u16 · reserved u16 · version u32 · PFN\0 · AUMID\0 · target\0 · …` (UTF-16LE).
pub fn parse_appexeclink_reparse(buf: &[u8]) -> Option<[String; 3]> {
    let rd = |o: usize| buf.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if rd(0)? != IO_REPARSE_TAG_APPEXECLINK {
        return None;
    }
    let data_len = u16::from_le_bytes([*buf.get(4)?, *buf.get(5)?]) as usize;
    let data = buf.get(8..8 + data_len.min(buf.len().saturating_sub(8)))?;
    if data.len() < 4 || u32::from_le_bytes([data[0], data[1], data[2], data[3]]) != 3 {
        return None;
    }
    let units: Vec<u16> = data[4..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let mut parts = units.split(|&u| u == 0);
    let mut out: [String; 3] = Default::default();
    for slot in &mut out {
        *slot = String::from_utf16(parts.next()?).ok()?;
    }
    // Every field must have been NUL-terminated inside the buffer.
    let consumed: usize = out.iter().map(|s| s.encode_utf16().count() + 1).sum();
    if consumed > units.len() || out[1].is_empty() {
        return None;
    }
    Some(out)
}

/// Lowercase basename of a path or bare name.
pub fn basename_lower(p: &str) -> String {
    let p = p.trim().trim_matches('"');
    p.rsplit(['\\', '/']).next().unwrap_or(p).to_ascii_lowercase()
}

/// A bare file name safe to use as a registry subkey / search name.
pub fn is_bare_name(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && !s.contains(['\\', '/', ':', '"', '*', '?', '<', '>', '|']) && s != "." && s != ".."
}

fn is_absolute(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || s.starts_with(r"\\")
}

/// Under a `\Microsoft\WindowsApps\` execution-alias folder.
pub fn is_windowsapps_alias(path: &str) -> bool {
    path.to_ascii_lowercase().replace('/', "\\").contains(r"\microsoft\windowsapps\")
}

/// Packaged-app host paths where the exe icon is wrong and the AUMID must win.
pub fn is_packaged_host(exe: &str) -> bool {
    let l = exe.to_ascii_lowercase().replace('/', "\\");
    l.contains(r"\windowsapps\") || basename_lower(&l) == "applicationframehost.exe"
}

/// A window whose AUMID names an installed package: UWP, desktop bridge and Edge web apps.
pub fn is_packaged(item: &DockAppItem) -> bool {
    is_packaged_host(&item.exe_path)
        || basename_lower(&item.exe_path) == "msedge.exe" && item.aumid.as_deref().is_some_and(|a| a.contains('!'))
}

/// Programs that run other people's apps: their own icon says nothing, the window's does.
fn is_shared_host(exe: &str) -> bool {
    matches!(basename_lower(exe).as_str(), "electron.exe" | "python.exe" | "pythonw.exe" | "java.exe" | "javaw.exe")
}

/// `"C:\x\app.exe",0` → `C:\x\app.exe`.
pub fn clean_icon_location(s: &str) -> String {
    let s = s.trim();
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
    path.trim().to_string()
}

/// FNV-1a 32-bit.
pub fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

pub fn monogram_seed(name: &str) -> MonogramSeed {
    let key = name.trim().to_lowercase();
    let initial = name
        .trim()
        .chars()
        .find(|c| c.is_alphanumeric())
        .and_then(|c| c.to_uppercase().next())
        .unwrap_or('?');
    MonogramSeed {
        hue: fnv1a(&key) % 360,
        initial,
    }
}

fn aumid_of_spec(spec: &str) -> Option<&str> {
    let s = spec.trim();
    if let Some(a) = s.strip_prefix("aumid:") {
        let a = a.trim();
        return (!a.is_empty()).then_some(a);
    }
    (s.contains('!') && !s.contains(['\\', '/', ':'])).then_some(s)
}

// ---------------------------------------------------------------------------------------------
// Resolution

/// A found file path → icon target; WindowsApps aliases resolve through the AppExecLink AUMID.
fn from_found_path(path: &str, env: &dyn ResolveEnv) -> Option<IconTarget> {
    if let Some([_, aumid, _]) = env.appexeclink(path) {
        return Some(IconTarget::AppsFolder(aumid));
    }
    if is_windowsapps_alias(path) {
        return None; // 0-byte alias without a parsable link: no icon there.
    }
    Some(IconTarget::ShellPath(path.to_string()))
}

const SETTINGS_AUMID: &str = "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";

/// Steps 1–6 of the pinned chain; `None` = monogram.
fn resolve_chain(spec: &str, env: &dyn ResolveEnv) -> Option<(IconTarget, Option<String>)> {
    let s = spec.trim().trim_matches('"');
    if s.is_empty() {
        return None;
    }
    if s.to_ascii_lowercase().starts_with("ms-settings:") {
        return Some((IconTarget::AppsFolder(SETTINGS_AUMID.to_string()), Some("Settings".to_string())));
    }
    if let Some(aumid) = aumid_of_spec(s) {
        return Some((IconTarget::AppsFolder(aumid.to_string()), None));
    }
    if is_absolute(s) && env.exists(s) {
        if let Some(t) = from_found_path(s, env) {
            return Some((t, None));
        }
    }
    let name = basename_lower(s);
    if is_bare_name(&name) {
        if let Some(p) = env.app_paths(&name).filter(|p| env.exists(p)) {
            if let Some(t) = from_found_path(&p, env) {
                return Some((t, None));
            }
        }
        if let Some(p) = env.search_path(&name) {
            if let Some(t) = from_found_path(&p, env) {
                return Some((t, None));
            }
        }
        if let Some(hit) = env.app_index(&name) {
            return Some((IconTarget::ShellPath(hit.path), Some(hit.name)));
        }
        if let Some((icon, dn)) = env.uninstall_icon(&name) {
            let dn = (!dn.trim().is_empty()).then(|| dn.trim().to_string());
            return Some((IconTarget::ShellPath(icon), dn));
        }
    }
    None
}

fn app_id_for(target: &IconTarget, fallback: &str) -> String {
    match target {
        IconTarget::AppsFolder(a) => a.to_ascii_lowercase(),
        _ => fallback.trim().trim_matches('"').to_ascii_lowercase(),
    }
}

/// Display name order: index/uninstall name → `FileDescription` → shell display name → stem.
fn display_name_for(target: &IconTarget, known: Option<String>, exe_hint: &str, env: &dyn ResolveEnv) -> String {
    if let Some(n) = known.filter(|n| !n.trim().is_empty()) {
        return n.trim().to_string();
    }
    let exe = match target {
        IconTarget::ShellPath(p) if p.to_ascii_lowercase().ends_with(".exe") => Some(p.as_str()),
        _ if is_absolute(exe_hint) && exe_hint.to_ascii_lowercase().ends_with(".exe") => Some(exe_hint),
        _ => None,
    };
    if let Some(d) = exe.and_then(|e| env.file_description(e)).filter(|d| !d.trim().is_empty()) {
        return d.trim().to_string();
    }
    if let Some(n) = target
        .parsing_name()
        .and_then(|p| env.shell_display_name(&p))
        .filter(|n| !n.trim().is_empty())
    {
        let n = n.trim();
        // A shell display name of a path is the file name; prefer the cleaned stem then.
        if !n.to_ascii_lowercase().ends_with(".exe") {
            return n.trim_end_matches(".lnk").to_string();
        }
    }
    clean_stem_name(exe_hint)
}

/// Resolve a pinned spec (`aumid:…`, absolute path or bare exe name).
pub fn resolve_pinned(spec: &str, env: &dyn ResolveEnv) -> Resolved {
    let fallback_name = clean_stem_name(spec);
    match resolve_chain(spec, env) {
        Some((target, known)) => {
            let known = known.or_else(|| env.app_index(&basename_lower(spec)).map(|h| h.name));
            let display_name = display_name_for(&target, known, spec, env);
            let id_src = match &target {
                IconTarget::ShellPath(p) if p.to_ascii_lowercase().ends_with(".exe") => p.clone(),
                _ => spec.to_string(),
            };
            Resolved {
                app_id: app_id_for(&target, &id_src),
                display_name,
                target,
            }
        }
        None => Resolved {
            target: IconTarget::Monogram(monogram_seed(&fallback_name)),
            app_id: spec.trim().to_ascii_lowercase(),
            display_name: fallback_name,
        },
    }
}

/// Resolve a running window item. Never uses `item.title`.
pub fn resolve_running(item: &DockAppItem, env: &dyn ResolveEnv) -> Resolved {
    let exe = item.exe_path.trim();
    let aumid = item.aumid.as_deref().map(str::trim).filter(|a| !a.is_empty());
    let named = || Some(item.display_name.trim().to_string()).filter(|n| !n.is_empty());
    let (target, known) = if !item.icon_path.is_empty() {
        (Some(IconTarget::ShellPath(item.icon_path.clone())), named())
    } else if let Some(a) = aumid.filter(|_| is_packaged(item)) {
        (Some(IconTarget::AppsFolder(a.to_string())), None)
    } else if is_shared_host(exe) && item.hwnd != 0 {
        (Some(IconTarget::Hwnd(item.hwnd)), None)
    } else if is_absolute(exe) && env.exists(exe) && !is_windowsapps_alias(exe) {
        (Some(IconTarget::ShellPath(exe.to_string())), None)
    } else if !exe.is_empty() {
        match resolve_chain(exe, env) {
            Some((t, k)) => (Some(t), k),
            None => (None, None),
        }
    } else {
        (None, None)
    };
    let target = target.unwrap_or_else(|| {
        if item.hwnd != 0 {
            IconTarget::Hwnd(item.hwnd)
        } else {
            IconTarget::Monogram(monogram_seed(&clean_stem_name(exe)))
        }
    });
    let known = known.or_else(|| (!exe.is_empty()).then(|| env.app_index(&basename_lower(exe)).map(|h| h.name)).flatten());
    let display_name = match &target {
        IconTarget::AppsFolder(_) => display_name_for(&target, known, "", env),
        _ => display_name_for(&target, known, exe, env),
    };
    let display_name = if display_name.trim().is_empty() {
        clean_stem_name(if exe.is_empty() { aumid.unwrap_or("App") } else { exe })
    } else {
        display_name
    };
    let app_id = match (&target, aumid) {
        (IconTarget::AppsFolder(a), _) => a.to_ascii_lowercase(),
        (_, _) if !exe.is_empty() => exe.to_ascii_lowercase(),
        (_, Some(a)) => a.to_ascii_lowercase(),
        _ => format!("hwnd:{:x}", item.hwnd),
    };
    Resolved {
        target,
        app_id,
        display_name,
    }
}

// ---------------------------------------------------------------------------------------------
// Win32 environment

/// Real system lookups. `app_index` must be non-blocking (e.g. `lock_engine(Duration::ZERO)`).
pub struct SystemEnv<F: Fn(&str) -> Option<AppIndexHit>> {
    pub app_index: F,
}

impl<F: Fn(&str) -> Option<AppIndexHit>> ResolveEnv for SystemEnv<F> {
    fn exists(&self, path: &str) -> bool {
        // `symlink_metadata`: AppExecLink aliases fail a following `metadata`.
        std::fs::symlink_metadata(Path::new(path)).is_ok()
    }

    fn appexeclink(&self, path: &str) -> Option<[String; 3]> {
        read_appexeclink(path)
    }

    fn app_paths(&self, name: &str) -> Option<String> {
        if !is_bare_name(name) {
            return None;
        }
        let roots = [
            (HKEY_CURRENT_USER, APP_PATHS),
            (HKEY_LOCAL_MACHINE, APP_PATHS),
            (HKEY_LOCAL_MACHINE, APP_PATHS_WOW),
        ];
        roots.iter().find_map(|(root, base)| {
            reg_string(*root, &format!(r"{base}\{name}"), None)
                .map(|v| clean_icon_location(&v))
                .filter(|v| !v.is_empty())
        })
    }

    fn search_path(&self, name: &str) -> Option<String> {
        if !is_bare_name(name) {
            return None;
        }
        let file = HSTRING::from(name);
        let ext = HSTRING::from(".exe");
        let mut buf = vec![0u16; 1024];
        // SAFETY: valid NUL-terminated inputs; buffer length passed via slice.
        let n = unsafe { SearchPathW(PCWSTR::null(), &file, &ext, Some(&mut buf), None) } as usize;
        (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
    }

    fn app_index(&self, name: &str) -> Option<AppIndexHit> {
        (self.app_index)(name)
    }

    fn uninstall_icon(&self, name: &str) -> Option<(String, String)> {
        let want = basename_lower(name);
        let roots = [
            (HKEY_CURRENT_USER, UNINSTALL),
            (HKEY_LOCAL_MACHINE, UNINSTALL),
            (HKEY_LOCAL_MACHINE, UNINSTALL_WOW),
        ];
        for (root, base) in roots {
            for sub in reg_subkeys(root, base) {
                let key = format!(r"{base}\{sub}");
                let Some(icon) = reg_string(root, &key, Some("DisplayIcon")) else {
                    continue;
                };
                let icon = clean_icon_location(&icon);
                if !icon.is_empty() && basename_lower(&icon) == want && self.exists(&icon) {
                    let dn = reg_string(root, &key, Some("DisplayName")).unwrap_or_default();
                    return Some((icon, dn));
                }
            }
        }
        None
    }

    fn file_description(&self, path: &str) -> Option<String> {
        file_description(path)
    }

    fn shell_display_name(&self, parsing_name: &str) -> Option<String> {
        shell_display_name(parsing_name)
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: handle opened by `CreateFileW`, closed exactly once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct RegKey(HKEY);
impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: opened by `RegOpenKeyExW`, closed exactly once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Read and parse an AppExecLink reparse point (`FSCTL_GET_REPARSE_POINT`).
pub fn read_appexeclink(path: &str) -> Option<[String; 3]> {
    let wide = HSTRING::from(path);
    // SAFETY: valid path; handle owned by `OwnedHandle`; output buffer sized explicitly.
    unsafe {
        let attrs = GetFileAttributesW(&wide);
        if attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
            return None;
        }
        let h = CreateFileW(
            &wide,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let h = OwnedHandle(h);
        let mut buf = vec![0u8; MAX_REPARSE_BUF];
        let mut got = 0u32;
        DeviceIoControl(
            h.0,
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(buf.as_mut_ptr().cast()),
            buf.len() as u32,
            Some(&mut got),
            None,
        )
        .ok()?;
        buf.truncate(got as usize);
        parse_appexeclink_reparse(&buf)
    }
}

fn reg_string(root: HKEY, subkey: &str, value: Option<&str>) -> Option<String> {
    let key = HSTRING::from(subkey);
    let val = value.map(HSTRING::from);
    let val_ptr = val.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    let mut bytes = 0u32;
    // SAFETY: size query with NULL data.
    let r = unsafe { RegGetValueW(root, &key, val_ptr, RRF_RT_REG_SZ, None, None, Some(&mut bytes)) };
    if r != ERROR_SUCCESS || bytes < 2 || bytes > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    bytes = (buf.len() * 2) as u32;
    // SAFETY: `bytes` is the buffer size; RegGetValueW NUL-terminates REG_SZ data.
    let r = unsafe {
        RegGetValueW(root, &key, val_ptr, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn reg_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let mut raw = HKEY::default();
    // SAFETY: out handle owned by `RegKey`.
    let r = unsafe { RegOpenKeyExW(root, &HSTRING::from(subkey), None, KEY_READ, &mut raw) };
    if r != ERROR_SUCCESS {
        return Vec::new();
    }
    let key = RegKey(raw);
    let mut out = Vec::new();
    for i in 0..4096u32 {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: buffer + length in characters.
        let r = unsafe { RegEnumKeyExW(key.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        if r != ERROR_SUCCESS {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Async jobs (run on the `aether-icons` STA thread)

/// Display names resolved on the icon thread, keyed by icon identity.
static NAMES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
/// Alpha-weighted luminance of each extracted app icon, keyed by icon identity.
static LUMA: OnceLock<Mutex<HashMap<String, f32>>> = OnceLock::new();

fn names() -> &'static Mutex<HashMap<String, String>> {
    NAMES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lumas() -> &'static Mutex<HashMap<String, f32>> {
    LUMA.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clean name the icon thread resolved for `identity`.
pub fn resolved_name(identity: &str) -> Option<String> {
    names().lock().get(identity).filter(|n| !n.trim().is_empty()).cloned()
}

/// Drops cached display names so groups re-resolve once the launcher app index finishes loading.
pub fn clear_resolved_names() {
    names().lock().clear();
}

/// Luminance computed once when `identity`'s icon was extracted.
pub fn icon_luma(identity: &str) -> Option<f32> {
    lumas().lock().get(identity).copied()
}

/// Alpha-weighted luminance (`0..=1`) of premultiplied BGRA pixels. Premultiplied channels already
/// carry the alpha weight, so `sum(lum(premultiplied)) / sum(alpha)` is the weighted mean.
pub fn alpha_weighted_luma(bgra: &[u8]) -> f32 {
    let (mut lum, mut alpha) = (0.0f64, 0.0f64);
    for px in bgra.chunks_exact(4) {
        let (b, g, r, a) = (f64::from(px[0]), f64::from(px[1]), f64::from(px[2]), f64::from(px[3]));
        lum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
        alpha += a;
    }
    if alpha <= 0.0 {
        return 1.0;
    }
    (lum / alpha).clamp(0.0, 1.0) as f32
}

/// Non-blocking app-index lookup for the resolver (try-lock; `None` when the index is busy).
fn app_index_lookup(name: &str) -> Option<AppIndexHit> {
    let want = basename_lower(name);
    let stem = clean_stem_name(name);
    if want.is_empty() || stem.trim().is_empty() {
        return None;
    }
    let guard = crate::app::lock_engine(std::time::Duration::ZERO)?;
    let engine = guard.as_ref()?;
    engine.search(&stem).into_iter().find_map(|item| {
        let aether_types::LauncherAction::LaunchApp { path, .. } = &item.action else {
            return None;
        };
        let target = basename_lower(&item.subtitle);
        (item.category == aether_types::LauncherCategory::App && (target == want || basename_lower(path) == want))
            .then(|| AppIndexHit { path: path.clone(), name: item.title.clone() })
    })
}

fn extract_target(target: &IconTarget, px: u32) -> Option<RawIcon> {
    match target.icon_source()? {
        IconSource::Path(p) => ui_icons::extract_shell_item(&p, px).or_else(|| ui_icons::extract_icon_bgra(&p)),
        IconSource::ShellItem(n) => ui_icons::extract_shell_item(&n, px),
        IconSource::Hwnd(h) => ui_icons::extract_hwnd_icon_bgra(h),
        _ => None,
    }
}

/// Resolve + extract an app icon; records the resolved display name and the icon's luminance.
pub fn app_icon_job(identity: String, spec: Option<String>, first: Option<DockAppItem>) -> IconSource {
    IconSource::Custom(Box::new(move |px| {
        let env = SystemEnv { app_index: app_index_lookup };
        let resolved = match (&spec, &first) {
            (Some(s), _) => resolve_pinned(s, &env),
            (None, Some(item)) => resolve_running(item, &env),
            (None, None) => return None,
        };
        // A pinned app that cannot be resolved still has a running window to borrow an icon from.
        let target = match (&resolved.target, &first) {
            (IconTarget::Monogram(_), Some(item)) if item.hwnd != 0 => IconTarget::Hwnd(item.hwnd),
            (t, _) => t.clone(),
        };
        names().lock().insert(identity.clone(), resolved.display_name.clone());
        let icon = extract_target(&target, px).or_else(|| {
            // A hosted window without an icon of its own.
            let exe = first.as_ref().filter(|_| matches!(target, IconTarget::Hwnd(_)))?.exe_path.clone();
            extract_target(&IconTarget::ShellPath(exe), px)
        })?;
        lumas().lock().insert(identity, alpha_weighted_luma(&icon.2));
        Some(icon)
    }))
}

/// Newest screenshot decoded at the Dock tile size.
pub fn thumb_job(path: String) -> IconSource {
    IconSource::Custom(Box::new(move |px| {
        let p = Path::new(&path);
        let mtime = std::fs::metadata(p).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        let size = aether_system::ThumbSize::Dock;
        let (w, h, bgra) = aether_system::ScreenshotStore::new().thumbnail(p, mtime, size, px as f32 / size.dip().0 as f32)?;
        Some((w, h, bgra.to_vec()))
    }))
}

/// Shell icon of a file (Downloads pile, stack popover).
pub fn file_icon_job(path: String) -> IconSource {
    IconSource::Custom(Box::new(move |px| ui_icons::extract_shell_item(&path, px).or_else(|| ui_icons::extract_icon_bgra(&path))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    /// Builds a real-layout AppExecLink `REPARSE_DATA_BUFFER` (what `wt.exe` returns).
    fn appexeclink_fixture(fields: &[&str], version: u32) -> Vec<u8> {
        let mut data = version.to_le_bytes().to_vec();
        for f in fields {
            for u in f.encode_utf16().chain(Some(0)) {
                data.extend_from_slice(&u.to_le_bytes());
            }
        }
        let mut buf = IO_REPARSE_TAG_APPEXECLINK.to_le_bytes().to_vec();
        buf.extend_from_slice(&(data.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&data);
        buf
    }

    const WT_PFN: &str = "Microsoft.WindowsTerminal_8wekyb3d8bbwe";
    const WT_AUMID: &str = "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App";
    const WT_TARGET: &str =
        r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.21.0.0_x64__8wekyb3d8bbwe\wt.exe";

    #[test]
    fn parses_wt_appexeclink_fixture() {
        let buf = appexeclink_fixture(&[WT_PFN, WT_AUMID, WT_TARGET, "0"], 3);
        let [pfn, aumid, target] = parse_appexeclink_reparse(&buf).expect("parse");
        assert_eq!(pfn, WT_PFN);
        assert_eq!(aumid, WT_AUMID);
        assert_eq!(target, WT_TARGET);
    }

    #[test]
    fn rejects_bad_appexeclink_buffers() {
        let good = appexeclink_fixture(&[WT_PFN, WT_AUMID, WT_TARGET], 3);
        assert!(parse_appexeclink_reparse(&appexeclink_fixture(&[WT_PFN, WT_AUMID, WT_TARGET], 2)).is_none());
        let mut wrong_tag = good.clone();
        wrong_tag[0] = 0x0C; // IO_REPARSE_TAG_SYMLINK low byte
        assert!(parse_appexeclink_reparse(&wrong_tag).is_none());
        assert!(parse_appexeclink_reparse(&good[..good.len() - 2]).is_none(), "unterminated target");
        assert!(parse_appexeclink_reparse(&good[..10]).is_none());
        assert!(parse_appexeclink_reparse(&[]).is_none());
        assert!(parse_appexeclink_reparse(&appexeclink_fixture(&[WT_PFN, "", WT_TARGET], 3)).is_none());
    }

    #[test]
    fn real_wt_alias_if_present() {
        let Some(local) = std::env::var_os("LOCALAPPDATA") else { return };
        let alias = Path::new(&local).join(r"Microsoft\WindowsApps\wt.exe");
        if std::fs::symlink_metadata(&alias).is_err() {
            return;
        }
        let parsed = read_appexeclink(&alias.to_string_lossy()).expect("wt.exe is an AppExecLink");
        assert!(parsed[1].contains('!'), "AUMID {:?}", parsed[1]);
    }

    #[test]
    fn helpers() {
        assert_eq!(clean_icon_location(r#""C:\A b\x.exe",0"#), r"C:\A b\x.exe");
        assert_eq!(clean_icon_location(r"C:\x\y.exe,-101"), r"C:\x\y.exe");
        assert_eq!(clean_icon_location(r"C:\x\y.ico"), r"C:\x\y.ico");
        assert_eq!(clean_icon_location(r"C:\a,b\y.exe"), r"C:\a,b\y.exe");
        assert!(is_bare_name("wt.exe"));
        assert!(!is_bare_name(r"..\evil.exe"));
        assert!(!is_bare_name("a/b"));
        assert!(is_windowsapps_alias(r"C:\Users\u\AppData\Local\Microsoft\WindowsApps\wt.exe"));
        assert!(is_packaged_host(r"C:\Windows\System32\ApplicationFrameHost.exe"));
        assert!(!is_packaged_host(r"C:\Windows\notepad.exe"));
        assert_eq!(basename_lower(r#""C:\X\OBS64.EXE""#), "obs64.exe");
    }

    #[test]
    fn stem_names() {
        assert_eq!(clean_stem_name("obs64.exe"), "Obs");
        assert_eq!(clean_stem_name("localsend_app.exe"), "Localsend");
        assert_eq!(clean_stem_name(r"C:\Tools\FPilot.exe"), "FPilot");
        assert_eq!(clean_stem_name("wt.exe"), "Wt");
        assert_eq!(clean_stem_name("my-cool_tool.exe"), "My Cool Tool");
        assert_eq!(clean_stem_name("aumid:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), "App");
    }

    #[test]
    fn luma_is_alpha_weighted() {
        // Premultiplied: a half-transparent white pixel is (128,128,128,128).
        let black = [0u8, 0, 0, 255].repeat(4);
        assert!(alpha_weighted_luma(&black) < 0.01);
        let white_half = [128u8, 128, 128, 128].repeat(4);
        assert!((alpha_weighted_luma(&white_half) - 1.0).abs() < 0.01, "transparency does not darken");
        let mut mixed = [0u8, 0, 0, 255].repeat(3);
        mixed.extend([0u8, 0, 0, 0].repeat(50)); // fully transparent pixels carry no weight
        mixed.extend([255u8, 255, 255, 255]);
        assert!((alpha_weighted_luma(&mixed) - 0.25).abs() < 0.01);
        assert_eq!(alpha_weighted_luma(&[]), 1.0);
    }

    #[test]
    fn monogram_is_deterministic() {
        let a = monogram_seed("localsend");
        assert_eq!(a, monogram_seed("LocalSend"));
        assert_eq!(a.initial, 'L');
        assert!(a.hue < 360);
        assert_eq!(monogram_seed("  ").initial, '?');
        assert_eq!(fnv1a(""), 0x811C_9DC5);
    }

    #[derive(Default)]
    struct Mock {
        files: HashSet<String>,
        links: HashMap<String, [String; 3]>,
        app_paths: HashMap<String, String>,
        search: HashMap<String, String>,
        index: HashMap<String, AppIndexHit>,
        uninstall: HashMap<String, (String, String)>,
        desc: HashMap<String, String>,
        shell: HashMap<String, String>,
    }

    impl ResolveEnv for Mock {
        fn exists(&self, p: &str) -> bool {
            self.files.contains(&p.to_ascii_lowercase())
        }
        fn appexeclink(&self, p: &str) -> Option<[String; 3]> {
            self.links.get(&p.to_ascii_lowercase()).cloned()
        }
        fn app_paths(&self, n: &str) -> Option<String> {
            self.app_paths.get(n).cloned()
        }
        fn search_path(&self, n: &str) -> Option<String> {
            self.search.get(n).cloned()
        }
        fn app_index(&self, n: &str) -> Option<AppIndexHit> {
            self.index.get(n).cloned()
        }
        fn uninstall_icon(&self, n: &str) -> Option<(String, String)> {
            self.uninstall.get(n).cloned()
        }
        fn file_description(&self, p: &str) -> Option<String> {
            self.desc.get(&p.to_ascii_lowercase()).cloned()
        }
        fn shell_display_name(&self, p: &str) -> Option<String> {
            self.shell.get(p).cloned()
        }
    }

    fn file(m: &mut Mock, p: &str) {
        m.files.insert(p.to_ascii_lowercase());
    }

    const WT_ALIAS: &str = r"C:\Users\u\AppData\Local\Microsoft\WindowsApps\wt.exe";

    #[test]
    fn aumid_spec_goes_to_apps_folder() {
        let m = Mock::default();
        let r = resolve_pinned("aumid:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", &m);
        assert_eq!(r.target, IconTarget::AppsFolder("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
        assert_eq!(r.app_id, "microsoft.windowscalculator_8wekyb3d8bbwe!app");
        assert_eq!(
            r.target.parsing_name().as_deref(),
            Some(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App")
        );
    }

    #[test]
    fn wt_alias_via_search_path_resolves_aumid_and_shell_name() {
        let mut m = Mock::default();
        file(&mut m, WT_ALIAS);
        m.search.insert("wt.exe".into(), WT_ALIAS.into());
        m.links.insert(WT_ALIAS.to_ascii_lowercase(), [WT_PFN.into(), WT_AUMID.into(), WT_TARGET.into()]);
        m.shell.insert(format!(r"shell:AppsFolder\{WT_AUMID}"), "Terminal".into());
        let r = resolve_pinned("wt.exe", &m);
        assert_eq!(r.target, IconTarget::AppsFolder(WT_AUMID.into()));
        assert_eq!(r.display_name, "Terminal");
        assert_eq!(r.app_id, WT_AUMID.to_ascii_lowercase());
    }

    #[test]
    fn absolute_alias_without_link_falls_through_to_index() {
        let mut m = Mock::default();
        file(&mut m, WT_ALIAS);
        m.index.insert(
            "wt.exe".into(),
            AppIndexHit { path: r"C:\Start\Terminal.lnk".into(), name: "Terminal".into() },
        );
        let r = resolve_pinned(WT_ALIAS, &m);
        assert_eq!(r.target, IconTarget::ShellPath(r"C:\Start\Terminal.lnk".into()));
        assert_eq!(r.display_name, "Terminal");
    }

    #[test]
    fn app_paths_beats_search_path() {
        let mut m = Mock::default();
        let ap = r"C:\Program Files\obs-studio\bin\64bit\obs64.exe";
        file(&mut m, ap);
        m.app_paths.insert("obs64.exe".into(), ap.into());
        m.search.insert("obs64.exe".into(), r"C:\Other\obs64.exe".into());
        m.desc.insert(ap.to_ascii_lowercase(), "OBS Studio".into());
        let r = resolve_pinned("obs64.exe", &m);
        assert_eq!(r.target, IconTarget::ShellPath(ap.into()));
        assert_eq!(r.display_name, "OBS Studio");
        assert_eq!(r.app_id, ap.to_ascii_lowercase());
    }

    #[test]
    fn stale_app_paths_entry_is_skipped() {
        let mut m = Mock::default();
        m.app_paths.insert("x.exe".into(), r"C:\Gone\x.exe".into());
        m.search.insert("x.exe".into(), r"C:\Bin\x.exe".into());
        let r = resolve_pinned("x.exe", &m);
        assert_eq!(r.target, IconTarget::ShellPath(r"C:\Bin\x.exe".into()));
    }

    #[test]
    fn index_then_uninstall_then_monogram() {
        let mut m = Mock::default();
        m.index.insert(
            "localsend_app.exe".into(),
            AppIndexHit { path: r"C:\Start\LocalSend.lnk".into(), name: "LocalSend".into() },
        );
        let r = resolve_pinned("localsend_app.exe", &m);
        assert_eq!(r.target, IconTarget::ShellPath(r"C:\Start\LocalSend.lnk".into()));
        assert_eq!(r.display_name, "LocalSend");

        let mut u = Mock::default();
        u.uninstall.insert("fpilot.exe".into(), (r"C:\FP\FPilot.exe".into(), "Files Pilot".into()));
        let r = resolve_pinned("FPilot.exe", &u);
        assert_eq!(r.target, IconTarget::ShellPath(r"C:\FP\FPilot.exe".into()));
        assert_eq!(r.display_name, "Files Pilot");

        let r = resolve_pinned("nothing_here.exe", &Mock::default());
        assert!(matches!(r.target, IconTarget::Monogram(MonogramSeed { initial: 'N', .. })));
        assert_eq!(r.display_name, "Nothing Here");
        assert_eq!(r.target.icon_source().map(|_| ()), None);
    }

    fn running(exe: &str, aumid: Option<&str>, hwnd: isize) -> DockAppItem {
        DockAppItem {
            hwnd,
            pid: 1,
            title: "Some Window Title — Document.txt".into(),
            exe_path: exe.into(),
            aumid: aumid.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn running_packaged_uses_aumid_and_never_title() {
        let mut m = Mock::default();
        m.shell.insert(r"shell:AppsFolder\Microsoft.WindowsCalculator!App".into(), "Calculator".into());
        let it = running(
            r"C:\Windows\System32\ApplicationFrameHost.exe",
            Some("Microsoft.WindowsCalculator!App"),
            0x10,
        );
        let r = resolve_running(&it, &m);
        assert_eq!(r.target, IconTarget::AppsFolder("Microsoft.WindowsCalculator!App".into()));
        assert_eq!(r.display_name, "Calculator");
        assert_eq!(r.app_id, "microsoft.windowscalculator!app");
    }

    #[test]
    fn running_exe_path_then_hwnd_then_monogram() {
        let mut m = Mock::default();
        let exe = r"C:\Apps\Tool\tool.exe";
        file(&mut m, exe);
        let r = resolve_running(&running(exe, None, 0x20), &m);
        assert_eq!(r.target, IconTarget::ShellPath(exe.into()));
        assert_eq!(r.display_name, "Tool");
        assert!(!r.display_name.contains("Window Title"));

        let r = resolve_running(&running(r"C:\Gone\ghost.exe", None, 0x30), &Mock::default());
        assert_eq!(r.target, IconTarget::Hwnd(0x30));
        assert_eq!(r.display_name, "Ghost");
        assert_eq!(r.app_id, r"c:\gone\ghost.exe");

        let r = resolve_running(&running("", None, 0), &Mock::default());
        assert!(matches!(r.target, IconTarget::Monogram(_)));
    }

    #[test]
    fn running_index_name_wins_over_description() {
        let mut m = Mock::default();
        let exe = r"C:\obs\obs64.exe";
        file(&mut m, exe);
        m.desc.insert(exe.to_ascii_lowercase(), "OBS Studio (64bit)".into());
        m.index.insert(
            "obs64.exe".into(),
            AppIndexHit { path: r"C:\Start\OBS Studio.lnk".into(), name: "OBS Studio".into() },
        );
        let r = resolve_running(&running(exe, None, 1), &m);
        assert_eq!(r.target, IconTarget::ShellPath(exe.into()));
        assert_eq!(r.display_name, "OBS Studio");
    }

    #[test]
    fn system_env_real_lookups() {
        let env = SystemEnv { app_index: |_: &str| None };
        let np = env.search_path("notepad.exe").expect("notepad on PATH");
        assert!(np.to_ascii_lowercase().ends_with("notepad.exe"));
        assert!(env.app_paths(r"..\x").is_none());
        let desc = file_description(r"C:\Windows\System32\notepad.exe");
        assert!(desc.is_some_and(|d| !d.is_empty()));
        assert!(read_appexeclink(r"C:\Windows\System32\notepad.exe").is_none());
    }
}
