//! Foreground application identity (pid + creation time, exe, display name, AUMID, game flag).
//!
//! Anti-cheat safety: the exe name is read handle-free (`NtQuerySystemInformation` class
//! `SystemProcessIdInformation`), so a game is recognised *before* anything could open it. Games
//! are never passed to `OpenProcess`; their name comes from the configured / discovered game name,
//! else [`clean_stem_name`].
//!
//! Everything else: `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `GetProcessTimes` +
//! `QueryFullProcessImageNameW`, `SHGetPropertyStoreForWindow(PKEY_AppUserModel_ID)`, then the
//! display-name chain: known names -> packaged app name -> Start Menu `.lnk` name ->
//! [`file_description`] -> [`shell_display_name`] -> [`clean_stem_name`]. Dock and bar share it.
//!
//! Results live in an LRU(128) keyed by `(pid, create_time)`; display names in an LRU(128) keyed
//! by lower-case exe path (+ AUMID).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use aether_types::ForegroundApp;
use parking_lot::Mutex;
use windows::core::{GUID, HSTRING, PWSTR};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, PROPERTYKEY, UNICODE_STRING};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, QueryDosDeviceW, VerQueryValueW};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{IShellItem, IShellLinkW, SHCreateItemFromParsingName, ShellLink, SIGDN_NORMALDISPLAY};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, IsWindow};

use crate::web_app;
use crate::windows_ctl::resolve_app_pid;

/// LRU capacity for both caches.
const CACHE_CAP: usize = 128;

/// `PKEY_AppUserModel_ID` = `{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5`.
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = app_user_model(5);

/// `PKEY_AppUserModel_*` property `pid`: 2 relaunch command, 3 relaunch icon, 4 relaunch name.
const fn app_user_model(pid: u32) -> PROPERTYKEY {
    PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid }
}

/// Desktop / shell surfaces that are never "an app".
const SHELL_CLASSES: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

/// Tiny LRU: `HashMap` + access tick; evicts the stalest entry past [`CACHE_CAP`].
struct Lru<K, V> {
    map: HashMap<K, (V, u64)>,
    tick: u64,
}

impl<K: std::hash::Hash + Eq + Clone, V: Clone> Lru<K, V> {
    fn new() -> Self {
        Self { map: HashMap::with_capacity(CACHE_CAP + 1), tick: 0 }
    }

    fn get(&mut self, k: &K) -> Option<V> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(k).map(|(v, at)| {
            *at = t;
            v.clone()
        })
    }

    fn put(&mut self, k: K, v: V) {
        self.tick += 1;
        self.map.insert(k, (v, self.tick));
        if self.map.len() > CACHE_CAP {
            if let Some(old) = self.map.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone()) {
                self.map.remove(&old);
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

type IdKey = (u32, u64);

fn id_cache() -> &'static Mutex<Lru<IdKey, ForegroundApp>> {
    static C: OnceLock<Mutex<Lru<IdKey, ForegroundApp>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Lru::new()))
}

fn name_cache() -> &'static Mutex<Lru<String, Arc<str>>> {
    static C: OnceLock<Mutex<Lru<String, Arc<str>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Lru::new()))
}

/// Configured / discovered game names, keyed by lower-case exe file name.
fn game_names() -> &'static Mutex<HashMap<String, Arc<str>>> {
    static G: OnceLock<Mutex<HashMap<String, Arc<str>>>> = OnceLock::new();
    G.get_or_init(Default::default)
}

/// Registers display names for game executables (`("eldenring.exe", "Elden Ring")`), so a game in
/// focus is named without touching its process.
pub fn set_game_names<I, A, B>(pairs: I)
where
    I: IntoIterator<Item = (A, B)>,
    A: AsRef<str>,
    B: AsRef<str>,
{
    let mut g = game_names().lock();
    g.clear();
    for (exe, name) in pairs {
        let (exe, name) = (exe_file_lower(exe.as_ref()), name.as_ref().trim());
        if !exe.is_empty() && !name.is_empty() {
            g.insert(exe, Arc::from(name));
        }
    }
}

/// Identity of the app owning top-level window `hwnd` (raw `HWND` value); `None` for the desktop,
/// our own windows, or when the process cannot be queried.
pub fn foreground_app(hwnd: isize, game_exes: &[String]) -> Option<ForegroundApp> {
    if hwnd == 0 {
        return None;
    }
    let h = HWND(hwnd as *mut _);
    // SAFETY: read-only window queries.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(h, &mut cls);
        let cls = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
        if SHELL_CLASSES.contains(&cls.as_str()) {
            return None;
        }
    }
    let pid = resolve_app_pid(h);
    if pid == 0 || pid == 4 || pid == std::process::id() {
        return None;
    }
    // Handle-free name first: decides whether this is a game before any OpenProcess.
    let exe = exe_file_lower(&image_name_no_handle(pid)?);
    if exe.is_empty() {
        return None;
    }
    if is_game_exe(&exe, game_exes) {
        return Some(game_identity(pid, exe));
    }
    let (create_time, path) = query_process(pid)?;
    let cached = id_cache().lock().get(&(pid, create_time));
    // One browser process owns ordinary windows and web apps, told apart by their AUMID.
    if let Some(hit) = &cached {
        if hit.aumid.is_none() || hit.aumid == window_aumid(h) {
            return cached;
        }
    }
    let aumid = window_aumid(h);
    let installed_site = aumid.as_deref().and_then(web_app::id_of).filter(|id| web_app::site_name(id).is_none());
    let display_name = installed_site
        .and_then(|_| window_relaunch(h).name)
        .map_or_else(|| resolve_display_name(&path, aumid.as_deref()), Arc::from);
    let app = ForegroundApp {
        pid,
        create_time,
        exe: exe_file_lower(&path).into_boxed_str(),
        display_name,
        aumid,
        is_game: false,
    };
    id_cache().lock().put((pid, create_time), app.clone());
    Some(app)
}

fn is_game_exe(exe: &str, game_exes: &[String]) -> bool {
    game_exes.iter().any(|g| exe_file_lower(g) == exe)
}

/// Game identity without any process handle (`create_time` stays 0).
fn game_identity(pid: u32, exe: String) -> ForegroundApp {
    if let Some(hit) = id_cache().lock().get(&(pid, 0)).filter(|a| *a.exe == *exe) {
        return hit;
    }
    let display_name = game_names().lock().get(&exe).cloned().unwrap_or_else(|| Arc::from(clean_stem_name(&exe)));
    let app = ForegroundApp {
        pid,
        create_time: 0,
        exe: exe.into_boxed_str(),
        display_name,
        aumid: None,
        is_game: true,
    };
    id_cache().lock().put((pid, 0), app.clone());
    app
}

/// Lower-case file name of an exe name or path (`C:\X\Foo.EXE` -> `foo.exe`).
fn exe_file_lower(s: &str) -> String {
    let t = s.trim().trim_matches('"');
    t.rsplit(['\\', '/']).next().unwrap_or(t).to_lowercase()
}

/// `SystemProcessIdInformation` (class 88): the NT image path of `pid` without opening it.
pub fn image_name_no_handle(pid: u32) -> Option<String> {
    #[repr(C)]
    struct SystemProcessIdInformation {
        process_id: usize,
        image_name: UNICODE_STRING,
    }
    let mut buf = vec![0u16; 1024];
    let mut info = SystemProcessIdInformation {
        process_id: pid as usize,
        image_name: UNICODE_STRING { Length: 0, MaximumLength: (buf.len() * 2) as u16, Buffer: PWSTR(buf.as_mut_ptr()) },
    };
    // SAFETY: `info` and `buf` outlive the call; the kernel writes at most MaximumLength bytes.
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_INFORMATION_CLASS(88),
            (&raw mut info).cast(),
            std::mem::size_of::<SystemProcessIdInformation>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status.0 < 0 {
        return None;
    }
    let chars = (info.image_name.Length as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..chars]);
    (!s.is_empty()).then_some(s)
}

/// Converts an NT device path (`\Device\HarddiskVolume3\...`) to a Win32 drive path (`C:\...`).
/// Safe to call without process handles; returns the input unchanged when no drive matches.
pub fn nt_to_dos_path(nt: &str) -> String {
    fn drive_map() -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut buf = [0u16; 512];
        for letter in b'A'..=b'Z' {
            let dev = [u16::from(letter), u16::from(b':'), 0];
            // SAFETY: NUL-terminated drive name and fixed output buffer.
            let n = unsafe { QueryDosDeviceW(windows::core::PCWSTR(dev.as_ptr()), Some(&mut buf)) } as usize;
            if n > 0 {
                let end = buf[..n.min(buf.len())].iter().position(|&c| c == 0).unwrap_or(n.min(buf.len()));
                let prefix = String::from_utf16_lossy(&buf[..end]);
                if !prefix.is_empty() {
                    out.push((prefix, format!("{}:", letter as char)));
                }
            }
        }
        out.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        out
    }
    static MAP: OnceLock<Vec<(String, String)>> = OnceLock::new();
    let nt_lower = nt.to_ascii_lowercase();
    for (prefix, drive) in MAP.get_or_init(drive_map) {
        let pl = prefix.to_ascii_lowercase();
        if nt_lower.starts_with(&pl)
            && (nt.len() == prefix.len() || nt.as_bytes().get(prefix.len()) == Some(&b'\\'))
        {
            return format!("{drive}{}", &nt[prefix.len()..]);
        }
    }
    nt.to_string()
}

/// Handle-free Win32 image path for `pid` (safe for anti-cheat / elevated / PPL processes).
pub fn image_path_no_handle(pid: u32) -> Option<String> {
    image_name_no_handle(pid).map(|nt| nt_to_dos_path(&nt))
}

/// `(create_time, win32 image path)` through a limited-information handle. Never for games.
fn query_process(pid: u32) -> Option<(u64, String)> {
    // SAFETY: handle closed before returning; buffers sized explicitly.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let created = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u)
            .ok()
            .map(|_| (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime));
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let path = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..len as usize]));
        let _ = CloseHandle(h);
        Some((created.unwrap_or(0), path?))
    }
}

/// `PKEY_AppUserModel_ID` of the window's property store (packaged and AUMID-tagged apps).
pub fn window_aumid(hwnd: HWND) -> Option<Arc<str>> {
    // SAFETY: a property store query of any window; a stale handle just fails.
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd).ok()? };
    store_string(&store, &PKEY_APP_USER_MODEL_ID).map(Arc::from)
}

fn store_string(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: PROPVARIANT is cleared after reading; the string is copied out first.
    unsafe {
        let mut pv: PROPVARIANT = store.GetValue(key).ok()?;
        let inner = &pv.Anonymous.Anonymous;
        let s = (inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null())
            .then(|| inner.Anonymous.pwszVal.to_string().ok())
            .flatten();
        let _ = PropVariantClear(&mut pv);
        s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
}

/// How a window asks the taskbar to show and reopen it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relaunch {
    pub command: Option<String>,
    /// Icon file, without its index.
    pub icon: Option<String>,
    pub name: Option<String>,
}

/// `PKEY_AppUserModel_Relaunch*` of a window; empty when it sets none.
pub fn window_relaunch(hwnd: HWND) -> Relaunch {
    // SAFETY: a property store query of any window; a stale handle just fails.
    let Ok(store) = (unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) }) else {
        return Relaunch::default();
    };
    let get = |pid| store_string(&store, &app_user_model(pid));
    let file = |s: String| s.rsplit_once(',').filter(|(_, i)| i.trim().parse::<i32>().is_ok()).map_or(s.clone(), |(f, _)| f.to_string());
    Relaunch {
        command: get(2),
        icon: get(3).map(file).filter(|f| Path::new(f).is_file()),
        // An indirect string (`@file,-id`) is a resource, not a name.
        name: get(4).filter(|n| !n.starts_with('@')),
    }
}

/// Fixed names for system executables whose metadata reads poorly.
fn known_name(stem_lower: &str) -> Option<&'static str> {
    Some(match stem_lower {
        "explorer" => "File Explorer",
        "fpilot" => "File Pilot",
        "wt" | "windowsterminal" => "Terminal",
        "msedge" => "Microsoft Edge",
        "systemsettings" => "Settings",
        "taskmgr" => "Task Manager",
        "applicationframehost" | "" => "App",
        _ => return None,
    })
}

/// Display-name chain for a non-game app; cached by lower-case exe path (+ AUMID).
pub fn resolve_display_name(path: &str, aumid: Option<&str>) -> Arc<str> {
    let key = format!("{}|{}", path.to_lowercase(), aumid.unwrap_or(""));
    if let Some(hit) = name_cache().lock().get(&key) {
        return hit;
    }
    let name: Arc<str> = Arc::from(compute_display_name(path, aumid));
    name_cache().lock().put(key, name.clone());
    name
}

fn compute_display_name(path: &str, aumid: Option<&str>) -> String {
    if let Some(site) = aumid.and_then(web_app::id_of).and_then(web_app::site_name) {
        return site;
    }
    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    if let Some(k) = known_name(&stem) {
        return k.to_string();
    }
    let _com = ComGuard::init();
    if let Some(name) = aumid.and_then(|a| shell_display_name(&format!(r"shell:AppsFolder\{a}"))) {
        if !looks_like_id(&name) {
            return name;
        }
    }
    if let Some(name) = lnk_display_name(path) {
        return name;
    }
    if let Some(desc) = file_description(path).filter(|d| useful_description(d, &stem)) {
        return desc;
    }
    if let Some(name) = shell_display_name(path).filter(|n| useful_description(n, &stem)) {
        return name;
    }
    clean_stem_name(path)
}

/// Rejects empty, generic or overlong descriptions and bare file names.
fn useful_description(d: &str, stem_lower: &str) -> bool {
    let l = d.trim().to_lowercase();
    const GENERIC: &[&str] = &["electron", "application", "app", "launcher", "main", "game", "unity", "java(tm) platform se binary"];
    !l.is_empty()
        && l.chars().count() <= 40
        && !GENERIC.contains(&l.as_str())
        && l != stem_lower
        && l.strip_suffix(".exe") != Some(stem_lower)
}

/// AUMIDs / package ids echoed back as names (`Foo_8wekyb3d8bbwe!App`).
fn looks_like_id(s: &str) -> bool {
    s.contains('!') || s.contains('_') && !s.contains(' ')
}

/// Human name derived from an executable name or path: `File Explorer` for `explorer.exe`,
/// otherwise the file stem with `_`/`-` as spaces and the first letter capitalised.
pub fn display_name_for_exe(exe: &str) -> Arc<str> {
    let path = std::path::Path::new(exe.trim().trim_matches('"'));
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(name) = known_name(&stem.to_ascii_lowercase()) {
        return Arc::from(name);
    }
    let clean = stem.replace(['_', '-'], " ");
    let mut chars = clean.trim().chars();
    match chars.next() {
        Some(first) => Arc::from(first.to_uppercase().chain(chars).collect::<String>()),
        None => Arc::from("App"),
    }
}

/// Exe stem -> readable name: `obs64.exe` -> `Obs`, `localsend_app.exe` -> `Localsend`,
/// `FPilot.exe` -> `FPilot`. Shared by dock and bar.
pub fn clean_stem_name(spec: &str) -> String {
    let base = spec.trim().trim_matches('"');
    let base = base.rsplit(['\\', '/']).next().unwrap_or(base);
    let base = base.strip_prefix("aumid:").unwrap_or(base);
    let base = base.split('!').next_back().unwrap_or(base);
    let stem = match base.rfind('.') {
        Some(i) if i > 0 && base[i..].len() <= 5 => &base[..i],
        _ => base,
    };
    let words: Vec<String> = stem
        .split(['_', '-', ' ', '.'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let lw = w.to_ascii_lowercase();
            let lw = lw.trim_end_matches("64").trim_end_matches("32");
            let w = if lw.is_empty() { w } else { &w[..lw.len()] };
            w.to_string()
        })
        .filter(|w| {
            let l = w.to_ascii_lowercase();
            !w.is_empty() && !matches!(l.as_str(), "app" | "x" | "win" | "x86" | "bin")
        })
        .collect();
    let words = if words.is_empty() { vec![stem.to_string()] } else { words };
    words
        .iter()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `\StringFileInfo\<lang><cp>\FileDescription` of an executable.
pub fn file_description(path: &str) -> Option<String> {
    let wide = HSTRING::from(path);
    // SAFETY: version block sized by `GetFileVersionInfoSizeW`; `VerQueryValueW` returns pointers
    // into that block, which outlives every read below.
    unsafe {
        let size = GetFileVersionInfoSizeW(&wide, None);
        if size == 0 || size > 4 * 1024 * 1024 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(&wide, None, size, block.as_mut_ptr().cast()).ok()?;
        let mut langs: Vec<(u16, u16)> = Vec::new();
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(block.as_ptr().cast(), &HSTRING::from(r"\VarFileInfo\Translation"), &mut ptr, &mut len)
            .as_bool()
            && !ptr.is_null()
        {
            let pairs = std::slice::from_raw_parts(ptr as *const u16, (len / 2) as usize);
            langs.extend(pairs.chunks_exact(2).map(|p| (p[0], p[1])));
        }
        langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
        for (lang, cp) in langs {
            let q = HSTRING::from(format!(r"\StringFileInfo\{lang:04x}{cp:04x}\FileDescription"));
            let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut n = 0u32;
            if VerQueryValueW(block.as_ptr().cast(), &q, &mut p, &mut n).as_bool() && !p.is_null() && n > 1 {
                let s = std::slice::from_raw_parts(p as *const u16, n as usize);
                let end = s.iter().position(|&u| u == 0).unwrap_or(s.len());
                let text = String::from_utf16_lossy(&s[..end]).trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }
}

/// Shell normal display name (`SIGDN_NORMALDISPLAY`); needs COM on the calling thread.
pub fn shell_display_name(parsing_name: &str) -> Option<String> {
    let wide = HSTRING::from(parsing_name);
    // SAFETY: COM calls; the returned PWSTR is freed with `CoTaskMemFree`.
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&wide, None::<&IBindCtx>).ok()?;
        let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
}

/// Start Menu shortcut name whose target is `exe_path`; `None` until the background index is built.
pub fn lnk_display_name(exe_path: &str) -> Option<String> {
    let path = lnk_for_exe(exe_path)?;
    Path::new(&path).file_stem().map(|s| s.to_string_lossy().into_owned())
}

/// Start Menu shortcut whose target is `exe_path`; `None` until the background index is built.
pub fn lnk_for_exe(exe_path: &str) -> Option<String> {
    let idx = lnk_index();
    let guard = idx.lock();
    match &*guard {
        LnkIndex::Ready(map) => map.get(&exe_path.to_lowercase()).cloned(),
        LnkIndex::Building => None,
        LnkIndex::Idle => {
            drop(guard);
            *idx.lock() = LnkIndex::Building;
            let _ = std::thread::Builder::new().name("aether-lnk-index".into()).spawn(|| {
                let map = build_lnk_index();
                *lnk_index().lock() = LnkIndex::Ready(map);
            });
            None
        }
    }
}

enum LnkIndex {
    Idle,
    Building,
    Ready(HashMap<String, String>),
}

fn lnk_index() -> &'static Mutex<LnkIndex> {
    static I: OnceLock<Mutex<LnkIndex>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(LnkIndex::Idle))
}

fn start_menu_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(pd) = std::env::var_os("ProgramData") {
        roots.push(PathBuf::from(pd).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    roots
}

/// Lower-case target path -> shortcut; the shallowest, shortest name wins.
fn build_lnk_index() -> HashMap<String, String> {
    let _com = ComGuard::init();
    let mut out: HashMap<String, String> = HashMap::new();
    let mut stack: Vec<(PathBuf, u8)> = start_menu_roots().into_iter().map(|r| (r, 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                if depth < 3 {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                continue;
            }
            let Some(name) = p.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
            let lower = name.to_lowercase();
            if ["uninstall", "readme", "help", "website", "release notes"].iter().any(|w| lower.contains(w)) {
                continue;
            }
            let Some(target) = lnk_target(&p) else { continue };
            let key = target.to_lowercase();
            if !key.ends_with(".exe") {
                continue;
            }
            let stem_len = |s: &str| Path::new(s).file_stem().map_or(0, |s| s.len());
            match out.get(&key) {
                Some(cur) if stem_len(cur) <= name.len() => {}
                _ => {
                    out.insert(key, p.to_string_lossy().into_owned());
                }
            }
        }
    }
    out
}

fn lnk_target(path: &Path) -> Option<String> {
    read_shortcut(path).map(|s| s.target)
}

/// Contents of a `.lnk` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shortcut {
    pub target: String,
    pub args: String,
    /// Icon file it names; empty when it uses its target's icon.
    pub icon: String,
}

/// Reads a `.lnk`; `None` when it cannot be read or points at no file.
pub fn read_shortcut(path: &Path) -> Option<Shortcut> {
    let _com = ComGuard::init();
    let text = |buf: &[u16]| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
    // SAFETY: COM objects used on this thread only and released before `_com`; sized buffers.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        windows::core::Interface::cast::<IPersistFile>(&link)
            .ok()?
            .Load(&HSTRING::from(path.as_os_str()), STGM_READ)
            .ok()?;
        let (mut target, mut args, mut icon) = ([0u16; 1024], [0u16; 2048], [0u16; 1024]);
        link.GetPath(&mut target, std::ptr::null_mut(), 0).ok()?;
        let _ = link.GetArguments(&mut args);
        let _ = link.GetIconLocation(&mut icon, &mut 0);
        let target = text(&target);
        (!target.is_empty()).then(|| Shortcut { target, args: text(&args), icon: text(&icon) })
    }
}

/// Writes a `.lnk`, replacing the file at `path`.
pub fn write_shortcut(path: &Path, to: &Shortcut) -> windows::core::Result<()> {
    let _com = ComGuard::init();
    // SAFETY: COM objects used on this thread only and released before `_com`.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(to.target.as_str()))?;
        link.SetArguments(&HSTRING::from(to.args.as_str()))?;
        if !to.icon.is_empty() {
            link.SetIconLocation(&HSTRING::from(to.icon.as_str()), 0)?;
        }
        windows::core::Interface::cast::<IPersistFile>(&link)?.Save(&HSTRING::from(path.as_os_str()), true)
    }
}

/// Balances a successful `CoInitializeEx` with `CoUninitialize`; an existing MTA is fine as-is.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        // SAFETY: balanced in Drop when it succeeded (S_OK or S_FALSE).
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the successful init.
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_never_show_raw_exe() {
        assert_eq!(&*display_name_for_exe(r"C:\Windows\explorer.exe"), "File Explorer");
        assert_eq!(&*display_name_for_exe("FPilot.exe"), "File Pilot");
        assert_eq!(&*display_name_for_exe("WT.EXE"), "Terminal");
        assert_eq!(&*display_name_for_exe("obs64.exe"), "Obs64");
        assert_eq!(&*display_name_for_exe("my_cool-app.exe"), "My cool app");
        assert_eq!(&*display_name_for_exe(""), "App");
        assert!(foreground_app(0, &[]).is_none());
    }

    #[test]
    fn clean_stem_names_match_the_dock() {
        assert_eq!(clean_stem_name("obs64.exe"), "Obs");
        assert_eq!(clean_stem_name("localsend_app.exe"), "Localsend");
        assert_eq!(clean_stem_name(r"C:\Tools\FPilot.exe"), "FPilot");
        assert_eq!(clean_stem_name("wt.exe"), "Wt");
        assert_eq!(clean_stem_name("my-cool_tool.exe"), "My Cool Tool");
        assert_eq!(clean_stem_name("aumid:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), "App");
    }

    #[test]
    fn game_names_resolve_without_a_handle() {
        set_game_names([("EldenRing.exe", "Elden Ring")]);
        let games = vec![r"D:\Games\ER\eldenring.exe".to_string()];
        assert!(is_game_exe("eldenring.exe", &games));
        assert!(!is_game_exe("explorer.exe", &games));
        let a = game_identity(4242, "eldenring.exe".into());
        assert_eq!((&*a.display_name, a.is_game, a.create_time, a.aumid.is_none()), ("Elden Ring", true, 0, true));
        let b = game_identity(4243, "cs2.exe".into());
        assert_eq!(&*b.display_name, "Cs2");
        set_game_names(std::iter::empty::<(&str, &str)>());
    }

    #[test]
    fn handle_free_name_reads_this_process() {
        let me = image_name_no_handle(std::process::id()).unwrap();
        let exe = std::env::current_exe().unwrap();
        assert_eq!(exe_file_lower(&me), exe_file_lower(&exe.to_string_lossy()));
        assert!(image_name_no_handle(0xFFFF_FFF0).is_none());
    }

    #[test]
    fn description_filter_and_lru() {
        assert!(useful_description("Google Chrome", "chrome"));
        assert!(!useful_description("Electron", "slack"));
        assert!(!useful_description("chrome.exe", "chrome"));
        assert!(!useful_description("", "x"));
        assert!(looks_like_id("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(!looks_like_id("Calculator"));
        let mut l: Lru<u32, u32> = Lru::new();
        for i in 0..200 {
            l.put(i, i);
            let _ = l.get(&0);
        }
        assert_eq!(l.len(), CACHE_CAP);
        assert_eq!(l.get(&0), Some(0));
        assert_eq!(l.get(&1), None);
    }
}
