//! Launch layouts: saved groups of apps that open together, each on a chosen screen and
//! placement, plus per-pin placement rules for single Dock apps.
//!
//! - Editor and launcher are one native popup menu ([`menu`]); every edit saves and re-opens it
//!   so the group stays in view for review.
//! - Persistence is its own file, `%LOCALAPPDATA%\AetherShell\launch-layouts.json` (never the
//!   config). An unparseable file is never overwritten: the menu shows it as unreadable and
//!   offers no edits.
//! - Placement is zero-injection: launch with `ShellExecuteExW`, find the new top-level window
//!   by process id or exe name within a bounded wait, then `ShowWindow` / `SetWindowPos` only.
//! - Screens are numbered 1.. left to right (then top to bottom); a missing screen falls back to
//!   the primary one.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use windows::core::{w, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow, EnumWindows, GetCursorPos,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindow, IsWindowVisible, IsZoomed, PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindow,
    TrackPopupMenu, GWL_EXSTYLE, GW_OWNER, HMENU, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE, SW_RESTORE, SW_SHOWNORMAL, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_NULL, WS_EX_TOOLWINDOW, WS_POPUP,
};

pub const FILE_NAME: &str = "launch-layouts.json";
pub const MAX_GROUPS: usize = 16;
pub const MAX_APPS: usize = 8;
pub const MAX_PINS: usize = 64;
const MAX_CANDIDATES: usize = 24;
const MAX_PLACED: usize = 4;
const DEFAULT_TIMEOUT_S: u32 = 20;
const MAX_TIMEOUT_S: u32 = 120;
/// A pre-existing window of a single-instance app is used after this long without a new one.
const EXISTING_GRACE: Duration = Duration::from_secs(3);
/// A main-sized placed window alive this long ends the watch (splash screens never do).
const SETTLE: Duration = Duration::from_secs(4);
const POLL: Duration = Duration::from_millis(150);
const MAX_MENU_ROUNDS: usize = 64;

// ---------------------------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------------------------

/// Where a window lands on its screen's work area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    #[default]
    Maximize,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Center,
    /// Moves to the screen, keeping the window's size (clamped), centered.
    Keep,
}

impl Placement {
    pub const ALL: [Placement; 11] = [
        Placement::Maximize,
        Placement::Left,
        Placement::Right,
        Placement::Top,
        Placement::Bottom,
        Placement::TopLeft,
        Placement::TopRight,
        Placement::BottomLeft,
        Placement::BottomRight,
        Placement::Center,
        Placement::Keep,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Placement::Maximize => "Maximize",
            Placement::Left => "Left half",
            Placement::Right => "Right half",
            Placement::Top => "Top half",
            Placement::Bottom => "Bottom half",
            Placement::TopLeft => "Top left",
            Placement::TopRight => "Top right",
            Placement::BottomLeft => "Bottom left",
            Placement::BottomRight => "Bottom right",
            Placement::Center => "Center",
            Placement::Keep => "Keep size",
        }
    }
}

fn one() -> u8 {
    1
}

fn version_one() -> u32 {
    1
}

/// One app and where it goes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppPlacement {
    /// What is launched: exe, `.lnk`, `shell:AppsFolder\{AUMID}`, `aumid:{AUMID}` or a URL.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// Exe file name to match windows by when `path` is not an exe (Store apps, launcher URLs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_exe: Option<String>,
    /// 1-based screen, left to right.
    #[serde(default = "one")]
    pub screen: u8,
    #[serde(default)]
    pub placement: Placement,
    /// Seconds to wait for the window (default 20, capped at 120; games may need more).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u32>,
}

impl AppPlacement {
    pub fn new(path: impl Into<String>, screen: u8, placement: Placement) -> Self {
        Self { path: path.into(), args: None, match_exe: None, screen: screen.max(1), placement, timeout_s: None }
    }

    pub fn label(&self) -> String {
        app_label(&self.path, self.match_exe.as_deref())
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(u64::from(self.timeout_s.unwrap_or(DEFAULT_TIMEOUT_S).clamp(1, MAX_TIMEOUT_S)))
    }

    /// The exe windows are matched by: `match_exe` (explicit, beats the launched pid because
    /// launchers hand off), else an `.exe` `path` (full path, so two `chrome.exe` builds differ).
    pub fn exe_match(&self) -> Option<ExeMatch> {
        if let Some(m) = self.match_exe.as_deref().and_then(ExeMatch::parse) {
            return Some(ExeMatch { explicit: true, ..m });
        }
        let p = self.path.trim().trim_matches('"');
        if p.to_ascii_lowercase().ends_with(".exe") { ExeMatch::parse(p) } else { None }
    }

    fn summary(&self) -> String {
        format!("{}  \u{2192}  Screen {} \u{B7} {}", self.label(), self.screen, self.placement.label())
    }
}

/// An exe to match window owners against: a full path (exact) or a bare file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExeMatch {
    /// Lower case, `\` separators.
    pub exe: String,
    pub full: bool,
    pub explicit: bool,
}

impl ExeMatch {
    pub fn parse(s: &str) -> Option<Self> {
        let e = s.trim().trim_matches('"').trim().replace('/', "\\").to_ascii_lowercase();
        if e.is_empty() {
            return None;
        }
        let full = e.contains('\\');
        Some(Self { exe: e, full, explicit: false })
    }

    pub fn matches(&self, exe_path: &str) -> bool {
        if exe_path.is_empty() {
            return false;
        }
        let p = exe_path.replace('/', "\\");
        if self.full { p.eq_ignore_ascii_case(&self.exe) } else { file_name(&p).eq_ignore_ascii_case(&self.exe) }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Group {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub apps: Vec<AppPlacement>,
}

impl Group {
    pub fn display_name(&self) -> String {
        let n = self.name.trim();
        if !n.is_empty() {
            return n.to_string();
        }
        if self.apps.is_empty() {
            return "Empty group".into();
        }
        self.apps.iter().map(AppPlacement::label).collect::<Vec<_>>().join(" + ")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutFile {
    #[serde(default = "version_one")]
    pub version: u32,
    #[serde(default)]
    pub groups: Vec<Group>,
    /// Placement rules for single Dock pins, matched by [`pin_key`].
    #[serde(default)]
    pub pins: Vec<AppPlacement>,
}

impl Default for LayoutFile {
    fn default() -> Self {
        Self { version: 1, groups: Vec::new(), pins: Vec::new() }
    }
}

impl LayoutFile {
    /// Parses and clamps to the documented limits; screens below 1 become 1.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut f: LayoutFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
        f.groups.truncate(MAX_GROUPS);
        for g in &mut f.groups {
            g.apps.truncate(MAX_APPS);
            g.apps.iter_mut().for_each(|a| a.screen = a.screen.max(1));
        }
        f.pins.truncate(MAX_PINS);
        f.pins.iter_mut().for_each(|a| a.screen = a.screen.max(1));
        Ok(f)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    pub fn pin(&self, path: &str) -> Option<&AppPlacement> {
        let key = pin_key(path);
        (!key.is_empty()).then(|| self.pins.iter().find(|p| pin_key(&p.path) == key)).flatten()
    }

    fn pin_index(&self, path: &str) -> Option<usize> {
        let key = pin_key(path);
        self.pins.iter().position(|p| pin_key(&p.path) == key)
    }
}

/// Comparable form of a launch target: trimmed, unquoted, lower case, `/` → `\`,
/// `aumid:X` ≡ `shell:AppsFolder\X`.
pub fn pin_key(path: &str) -> String {
    let p = path.trim().trim_matches('"').trim().replace('/', "\\").to_ascii_lowercase();
    match p.strip_prefix("aumid:") {
        Some(a) => format!(r"shell:appsfolder\{}", a.trim()),
        None => p,
    }
}

fn file_name(p: &str) -> &str {
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

/// Short human label: exe/shortcut stem, or the package name of an AUMID.
pub fn app_label(path: &str, match_exe: Option<&str>) -> String {
    let p = path.trim().trim_matches('"');
    let lower = p.to_ascii_lowercase();
    let aumid = lower
        .strip_prefix("aumid:")
        .or_else(|| lower.strip_prefix(r"shell:appsfolder\"))
        .map(|_| p.split_once(':').map_or(p, |(_, r)| r).rsplit('\\').next().unwrap_or(p));
    if let Some(a) = aumid {
        let pkg = a.split(['_', '!']).next().unwrap_or(a);
        let name = pkg.rsplit('.').next().unwrap_or(pkg);
        if !name.is_empty() {
            return name.to_string();
        }
    }
    if p.contains("://") {
        if let Some(m) = match_exe.filter(|m| !m.trim().is_empty()) {
            return stem(file_name(m.trim())).to_string();
        }
        return p.split("://").next().unwrap_or(p).to_string();
    }
    let s = stem(file_name(p));
    if s.is_empty() { p.to_string() } else { s.to_string() }
}

fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

// ---------------------------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------------------------

/// `%LOCALAPPDATA%\AetherShell\launch-layouts.json`.
pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("AetherShell").join(FILE_NAME))
}

/// Missing file → empty layouts; unreadable or unparseable → `Err` (never overwritten).
pub fn load_from(path: &std::path::Path) -> Result<LayoutFile, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => LayoutFile::parse(&t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LayoutFile::default()),
        Err(e) => Err(e.to_string()),
    }
}

pub fn load() -> Result<LayoutFile, String> {
    load_from(&path().ok_or("LOCALAPPDATA is not set")?)
}

/// Atomic replace (temp + rename); refuses when the file on disk exists but does not parse.
pub fn save_to(path: &std::path::Path, f: &LayoutFile) -> std::io::Result<()> {
    if path.file_name().and_then(|n| n.to_str()) != Some(FILE_NAME) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not the launch layouts file"));
    }
    if let Err(e) = load_from(path) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("existing file kept: {e}")));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, f.to_json())?;
    std::fs::rename(&tmp, path)
}

fn save(f: &LayoutFile) -> std::io::Result<()> {
    let p = path().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "LOCALAPPDATA"))?;
    save_to(&p, f)
}

// ---------------------------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------------------------

/// Screens ordered left to right, then top to bottom.
pub fn order_screens(mut rects: Vec<(RECT, RECT, bool)>) -> Vec<(RECT, RECT, bool)> {
    rects.sort_by_key(|(r, _, _)| (r.left, r.top));
    rects
}

/// Index of 1-based `screen`, else the primary, else the first.
pub fn resolve_screen(screens: &[(RECT, RECT, bool)], screen: u8) -> Option<usize> {
    let i = usize::from(screen.max(1)) - 1;
    if i < screens.len() {
        return Some(i);
    }
    screens.iter().position(|s| s.2).or((!screens.is_empty()).then_some(0))
}

/// Target rect on `work` for a window currently `cur_w`×`cur_h`.
pub fn target_rect(work: RECT, p: Placement, cur_w: i32, cur_h: i32) -> RECT {
    let (w, h) = ((work.right - work.left).max(1), (work.bottom - work.top).max(1));
    let rect = |x: i32, y: i32, rw: i32, rh: i32| RECT { left: x, top: y, right: x + rw, bottom: y + rh };
    let centered = |rw: i32, rh: i32| {
        let (rw, rh) = (rw.clamp(1, w), rh.clamp(1, h));
        rect(work.left + (w - rw) / 2, work.top + (h - rh) / 2, rw, rh)
    };
    match p {
        Placement::Maximize => work,
        Placement::Left => rect(work.left, work.top, w / 2, h),
        Placement::Right => rect(work.left + w / 2, work.top, w - w / 2, h),
        Placement::Top => rect(work.left, work.top, w, h / 2),
        Placement::Bottom => rect(work.left, work.top + h / 2, w, h - h / 2),
        Placement::TopLeft => rect(work.left, work.top, w / 2, h / 2),
        Placement::TopRight => rect(work.left + w / 2, work.top, w - w / 2, h / 2),
        Placement::BottomLeft => rect(work.left, work.top + h / 2, w / 2, h - h / 2),
        Placement::BottomRight => rect(work.left + w / 2, work.top + h / 2, w - w / 2, h - h / 2),
        Placement::Center => centered(w * 3 / 5, h * 7 / 10),
        Placement::Keep => centered(cur_w, cur_h),
    }
}

fn screens() -> Vec<(RECT, RECT, bool)> {
    order_screens(crate::appbar::enumerate().into_iter().map(|m| (m.rect, m.work, m.primary)).collect())
}

// ---------------------------------------------------------------------------------------------
// Windows: enumeration and placement (no injection)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct TopWindow {
    hwnd: isize,
    pid: u32,
    exe: String,
    title: String,
}

fn exe_of(pid: u32) -> String {
    // SAFETY: limited-query handle closed before return; buffer outlives the call.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if ok { String::from_utf16_lossy(&buf[..len as usize]) } else { String::new() }
    }
}

/// Visible, unowned, titled, uncloaked, non-tool top-level windows of other processes.
fn top_windows(with_exe: bool) -> Vec<TopWindow> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<isize>);
        if v.len() < 4096 {
            v.push(h.0 as isize);
        }
        BOOL(1)
    }
    let mut hs: Vec<isize> = Vec::new();
    // SAFETY: the callback only pushes into the local Vec passed by pointer.
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&raw mut hs as isize));
    }
    let me = unsafe { GetCurrentProcessId() };
    hs.into_iter()
        .filter_map(|raw| {
            let h = HWND(raw as *mut _);
            // SAFETY: read-only queries on a window handle; stale handles just fail.
            unsafe {
                if !IsWindowVisible(h).as_bool() || GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                    return None;
                }
                let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
                if ex.contains(WS_EX_TOOLWINDOW) {
                    return None;
                }
                let mut cloaked = 0u32;
                if DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4).is_ok() && cloaked != 0 {
                    return None;
                }
                let n = GetWindowTextLengthW(h);
                if n <= 0 {
                    return None;
                }
                let mut buf = vec![0u16; n as usize + 1];
                let got = GetWindowTextW(h, &mut buf);
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                if pid == 0 || pid == me {
                    return None;
                }
                Some(TopWindow {
                    hwnd: raw,
                    pid,
                    exe: if with_exe { exe_of(pid) } else { String::new() },
                    title: String::from_utf16_lossy(&buf[..got.max(0) as usize]),
                })
            }
        })
        .collect()
}

/// An explicit exe mapping decides alone (launcher pids are ignored); otherwise the launched
/// pid or the target exe.
fn window_matches(w: &TopWindow, pid: Option<u32>, exe: Option<&ExeMatch>) -> bool {
    match exe {
        Some(e) if e.explicit => e.matches(&w.exe),
        _ => pid.is_some_and(|p| p == w.pid) || exe.is_some_and(|e| e.matches(&w.exe)),
    }
}

/// A window that was already open is only taken over on an exact full-path match, so a
/// bare `chrome.exe` name never moves some other Chromium build's window.
fn may_adopt_existing(w: &TopWindow, exe: Option<&ExeMatch>) -> bool {
    exe.is_some_and(|e| e.full && e.matches(&w.exe))
}

/// `match_exe` from the Dock's `window_exes` map (keyed by exact pin spec) when the entry has
/// none of its own.
pub fn with_window_exe(mut a: AppPlacement, map: &std::collections::BTreeMap<String, String>) -> AppPlacement {
    if a.match_exe.as_deref().is_some_and(|m| !m.trim().is_empty()) {
        return a;
    }
    let found = map.get(&a.path).or_else(|| {
        let key = pin_key(&a.path);
        map.iter().find(|(k, _)| pin_key(k) == key).map(|(_, v)| v)
    });
    if let Some(v) = found.filter(|v| !v.trim().is_empty()) {
        a.match_exe = Some(v.clone());
    }
    a
}

fn win_size(h: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    // SAFETY: out-pointer to a local.
    let _ = unsafe { GetWindowRect(h, &mut r) };
    (r.right - r.left, r.bottom - r.top)
}

/// Restores, moves onto the screen (twice, so a DPI change between screens settles), then
/// maximizes when asked. Only `ShowWindow` / `SetWindowPos`.
fn place(hwnd: isize, a: &AppPlacement) -> bool {
    let all = screens();
    let Some(i) = resolve_screen(&all, a.screen) else { return false };
    let work = all[i].1;
    let h = HWND(hwnd as *mut _);
    // SAFETY: plain window-management calls on another process's top-level window.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return false;
        }
        if IsZoomed(h).as_bool() || IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let (cw, ch) = win_size(h);
        let pre = if a.placement == Placement::Maximize { target_rect(work, Placement::Center, cw, ch) } else { target_rect(work, a.placement, cw, ch) };
        for _ in 0..2 {
            if SetWindowPos(h, None, pre.left, pre.top, pre.right - pre.left, pre.bottom - pre.top,
                SWP_NOZORDER | SWP_NOACTIVATE).is_err() { return false; }
        }
        if a.placement == Placement::Maximize {
            let _ = ShowWindow(h, SW_MAXIMIZE);
        }
    }
    true
}

fn shell_launch(a: &AppPlacement) -> Result<Option<u32>, String> {
    let target = match pin_key(&a.path).strip_prefix(r"shell:appsfolder\") {
        Some(_) if a.path.trim().to_ascii_lowercase().starts_with("aumid:") => {
            format!(r"shell:AppsFolder\{}", a.path.trim()[6..].trim())
        }
        _ => a.path.trim().trim_matches('"').to_string(),
    };
    let file = HSTRING::from(target.as_str());
    let params = a.args.as_deref().map(HSTRING::from);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        lpVerb: if aether_types::opens_without_verb(&target) { PCWSTR::null() } else { w!("open") },
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: strings outlive the call; the returned process handle is closed here.
    unsafe {
        ShellExecuteExW(&mut info).map_err(|_| format!("Couldn't open {target}"))?;
        if info.hProcess.is_invalid() {
            return Ok(None);
        }
        let pid = GetProcessId(info.hProcess);
        let _ = CloseHandle(info.hProcess);
        Ok((pid != 0).then_some(pid))
    }
}

/// Launches `a` and places its window(s). Bounded by `a.timeout()` and [`MAX_PLACED`];
/// `claimed` keeps two members of one group from taking the same window.
fn launch_and_place(a: &AppPlacement, claimed: &Mutex<HashSet<isize>>) -> Result<String, String> {
    let before: HashSet<isize> = top_windows(false).into_iter().map(|w| w.hwnd).collect();
    let plan = if a.args.is_none() {
        crate::worker::approved_game_plan(crate::app::shared(), &a.path)
    } else {
        None
    };
    let (pid, hint) = if let Some(plan) = plan {
        let hint = match &plan.route {
            aether_games::LaunchRoute::Exe { program, .. } => ExeMatch::parse(program),
            _ => None,
        };
        aether_games::execute(&plan)?;
        (None, hint)
    } else {
        (shell_launch(a)?, a.exe_match())
    };
    if pid.is_none() && hint.is_none() {
        return Err(format!("{} opened without a window to place", a.label()));
    }
    let start = Instant::now();
    let mut placed: Vec<(isize, Instant, bool)> = Vec::new();
    while start.elapsed() < a.timeout() && placed.len() < MAX_PLACED {
        std::thread::sleep(POLL);
        let windows = top_windows(true);
        for w in &windows {
            if before.contains(&w.hwnd) || !window_matches(w, pid, hint.as_ref()) || !claimed.lock().insert(w.hwnd) {
                continue;
            }
            let (cw, ch) = win_size(HWND(w.hwnd as *mut _));
            if place(w.hwnd, a) {
                placed.push((w.hwnd, Instant::now(), cw >= 480 && ch >= 360));
            }
        }
        // A main-sized window that survived SETTLE ends the watch.
        let settled = placed.iter().any(|(h, t, main)| {
            // SAFETY: takes any handle value; a stale one only answers no.
            *main && t.elapsed() >= SETTLE && unsafe { IsWindow(Some(HWND(*h as *mut _))).as_bool() }
        });
        if settled {
            break;
        }
        // Single-instance apps re-activate an existing window instead of opening one.
        if placed.is_empty() && start.elapsed() >= EXISTING_GRACE {
            if let Some(w) = windows.iter()
                .find(|w| before.contains(&w.hwnd) && may_adopt_existing(w, hint.as_ref()))
            {
                if claimed.lock().insert(w.hwnd) && place(w.hwnd, a) {
                    return Ok(String::new());
                }
            }
        }
    }
    if placed.is_empty() {
        return Err(format!("Couldn't place {}. Check the launcher or try windowed mode.", a.label()));
    }
    Ok(String::new())
}

fn spawn_launch(a: AppPlacement, claimed: Arc<Mutex<HashSet<isize>>>) {
    let a = with_window_exe(a, &crate::app::config().dock.window_exes);
    crate::app::shared().run_shell(move || launch_and_place(&a, &claimed));
}

pub fn launch_group(g: &Group) {
    let claimed = Arc::new(Mutex::new(HashSet::new()));
    for a in g.apps.iter().take(MAX_APPS) {
        spawn_launch(a.clone(), claimed.clone());
    }
}

/// Dock click hook: launches `path` with its saved placement and returns `true` when a pin
/// rule exists; `false` means the caller launches normally.
pub fn launch_pin(path: &str) -> bool {
    let Ok(f) = load() else { return false };
    let Some(rule) = f.pin(path).cloned() else { return false };
    // Launch the exact target the Dock asked for; the rule supplies the placement.
    let a = AppPlacement { path: path.to_string(), ..rule };
    spawn_launch(a, Arc::new(Mutex::new(HashSet::new())));
    true
}

// ---------------------------------------------------------------------------------------------
// Menu model (pure) and native rendering
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    App(usize, usize),
    Pin(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub path: String,
    pub label: String,
    pub screen: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    LaunchGroup(usize),
    SetScreen(Target, u8),
    SetPlacement(Target, Placement),
    Remove(Target),
    MoveUp(usize, usize),
    AddToGroup(usize, Candidate),
    NewGroup(Candidate),
    DeleteGroup(usize),
    AddPin(Candidate),
    TestPin(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Do { label: String, action: Action, checked: bool },
    Info(String),
    Sub(String, Vec<Item>),
    Sep,
}

fn act(label: impl Into<String>, action: Action) -> Item {
    Item::Do { label: label.into(), action, checked: false }
}

fn placement_items(t: &Target, a: &AppPlacement, screen_count: usize) -> Vec<Item> {
    let mut v = Vec::new();
    for s in 1..=screen_count.clamp(1, 9) as u8 {
        v.push(Item::Do { label: format!("Screen {s}"), action: Action::SetScreen(t.clone(), s), checked: a.screen == s });
    }
    if usize::from(a.screen) > screen_count {
        v.push(Item::Info(format!("Screen {} not connected: opens on the primary", a.screen)));
    }
    v.push(Item::Sep);
    for p in Placement::ALL {
        v.push(Item::Do { label: p.label().into(), action: Action::SetPlacement(t.clone(), p), checked: a.placement == p });
    }
    v.push(Item::Sep);
    v
}

fn add_items(cands: &[Candidate], make: impl Fn(Candidate) -> Action) -> Vec<Item> {
    if cands.is_empty() {
        return vec![Item::Info("No apps found".into())];
    }
    cands.iter().map(|c| act(c.label.clone(), make(c.clone()))).collect()
}

/// The whole editor as a tree. `pins` are Dock pin specs, `running` open windows.
pub fn build_menu(f: &LayoutFile, screen_count: usize, pins: &[Candidate], running: &[Candidate]) -> Vec<Item> {
    let mut root = Vec::new();
    for (gi, g) in f.groups.iter().enumerate() {
        let mut sub = vec![act("Launch group", Action::LaunchGroup(gi)), Item::Sep];
        for (ai, a) in g.apps.iter().enumerate() {
            let t = Target::App(gi, ai);
            let mut items = placement_items(&t, a, screen_count);
            if ai > 0 {
                items.push(act("Move up", Action::MoveUp(gi, ai)));
            }
            items.push(act("Remove from group", Action::Remove(t)));
            sub.push(Item::Sub(a.summary(), items));
        }
        if g.apps.len() < MAX_APPS {
            sub.push(Item::Sep);
            sub.push(Item::Sub("Add Dock app".into(), add_items(pins, |c| Action::AddToGroup(gi, c))));
            sub.push(Item::Sub("Add open window".into(), add_items(running, |c| Action::AddToGroup(gi, c))));
        }
        sub.push(Item::Sep);
        sub.push(Item::Sub("Delete group…".into(), vec![
            act("Confirm deletion", Action::DeleteGroup(gi)),
        ]));
        root.push(Item::Sub(format!("{}  ({})", g.display_name(), g.apps.len()), sub));
    }
    if f.groups.is_empty() {
        root.push(Item::Info("No launch groups yet".into()));
    }
    if f.groups.len() < MAX_GROUPS {
        let mut new = vec![Item::Info("From Dock".into())];
        new.extend(add_items(pins, Action::NewGroup));
        new.push(Item::Sep);
        new.push(Item::Info("From open windows".into()));
        new.extend(add_items(running, Action::NewGroup));
        root.push(Item::Sub("New group".into(), new));
    }
    root.push(Item::Sep);
    let mut pin_menu = Vec::new();
    for (pi, p) in f.pins.iter().enumerate() {
        let t = Target::Pin(pi);
        let mut items = placement_items(&t, p, screen_count);
        items.push(act("Open now", Action::TestPin(pi)));
        items.push(act("Remove rule", Action::Remove(t)));
        pin_menu.push(Item::Sub(p.summary(), items));
    }
    if !f.pins.is_empty() {
        pin_menu.push(Item::Sep);
    }
    if f.pins.len() < MAX_PINS {
        let unruled: Vec<Candidate> = pins.iter().filter(|c| f.pin(&c.path).is_none()).cloned().collect();
        pin_menu.push(Item::Sub("Add rule for Dock app".into(), add_items(&unruled, Action::AddPin)));
    }
    root.push(Item::Sub("Dock app screens".into(), pin_menu));
    root
}

fn slot<'a>(f: &'a mut LayoutFile, t: &Target) -> Option<&'a mut AppPlacement> {
    match *t {
        Target::App(g, a) => f.groups.get_mut(g)?.apps.get_mut(a),
        Target::Pin(p) => f.pins.get_mut(p),
    }
}

/// Applies an edit; `false` when nothing changed (bad index or limit).
pub fn apply(f: &mut LayoutFile, action: &Action) -> bool {
    match action {
        Action::SetScreen(t, s) => slot(f, t).map(|a| a.screen = (*s).max(1)).is_some(),
        Action::SetPlacement(t, p) => slot(f, t).map(|a| a.placement = *p).is_some(),
        Action::Remove(Target::App(g, a)) => match f.groups.get_mut(*g) {
            Some(gr) if *a < gr.apps.len() => {
                gr.apps.remove(*a);
                true
            }
            _ => false,
        },
        Action::Remove(Target::Pin(p)) if *p < f.pins.len() => {
            f.pins.remove(*p);
            true
        }
        Action::MoveUp(g, a) => match f.groups.get_mut(*g) {
            Some(gr) if *a > 0 && *a < gr.apps.len() => {
                gr.apps.swap(*a - 1, *a);
                true
            }
            _ => false,
        },
        Action::AddToGroup(g, c) => match f.groups.get_mut(*g) {
            Some(gr) if gr.apps.len() < MAX_APPS => {
                gr.apps.push(AppPlacement::new(c.path.clone(), c.screen, Placement::Maximize));
                true
            }
            _ => false,
        },
        Action::NewGroup(c) if f.groups.len() < MAX_GROUPS => {
            f.groups.push(Group { name: String::new(), apps: vec![AppPlacement::new(c.path.clone(), c.screen, Placement::Maximize)] });
            true
        }
        Action::DeleteGroup(g) if *g < f.groups.len() => {
            f.groups.remove(*g);
            true
        }
        Action::AddPin(c) if f.pins.len() < MAX_PINS && f.pin_index(&c.path).is_none() => {
            f.pins.push(AppPlacement::new(c.path.clone(), c.screen, Placement::Maximize));
            true
        }
        _ => false,
    }
}

/// Flattens the tree into native menus; command id = index into the returned actions + 1.
unsafe fn render(items: &[Item], actions: &mut Vec<Action>) -> Option<HMENU> {
    let m = CreatePopupMenu().ok()?;
    for it in items {
        match it {
            Item::Do { label, action, checked } => {
                actions.push(action.clone());
                let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                let _ = AppendMenuW(m, flags, actions.len(), &HSTRING::from(menu_text(label)));
            }
            Item::Info(t) => {
                let _ = AppendMenuW(m, MF_STRING | MF_GRAYED, 0, &HSTRING::from(menu_text(t)));
            }
            Item::Sub(label, kids) => {
                if let Some(sub) = render(kids, actions) {
                    let _ = AppendMenuW(m, MF_STRING | MF_POPUP, sub.0 as usize, &HSTRING::from(menu_text(label)));
                }
            }
            Item::Sep => {
                let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            }
        }
    }
    Some(m)
}

/// `&` would become a mnemonic.
fn menu_text(s: &str) -> String {
    s.replace('&', "&&")
}

fn screen_of(rect: RECT, screens: &[(RECT, RECT, bool)]) -> u8 {
    let (cx, cy) = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
    screens
        .iter()
        .position(|(r, _, _)| cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom)
        .map_or(1, |i| (i + 1) as u8)
}

fn dock_candidates() -> Vec<Candidate> {
    crate::app::config()
        .dock
        .pin_apps
        .iter()
        .filter(|p| !p.trim().is_empty())
        .take(MAX_CANDIDATES)
        .map(|p| Candidate { path: p.clone(), label: app_label(p, None), screen: 1 })
        .collect()
}

fn running_candidates(screens: &[(RECT, RECT, bool)]) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    top_windows(true)
        .into_iter()
        .filter(|w| !w.exe.is_empty() && seen.insert(w.exe.to_ascii_lowercase()))
        .take(MAX_CANDIDATES)
        .map(|w| {
            let mut r = RECT::default();
            // SAFETY: out-pointer to a local.
            let _ = unsafe { GetWindowRect(HWND(w.hwnd as *mut _), &mut r) };
            let title: String = w.title.chars().take(40).collect();
            Candidate { label: format!("{} \u{2014} {title}", stem(file_name(&w.exe))), screen: screen_of(r, screens), path: w.exe }
        })
        .collect()
}

/// Shows the native menu at the cursor; returns the chosen action.
fn track(items: &[Item], at: POINT) -> Option<Action> {
    let mut actions = Vec::new();
    // SAFETY: a hidden owner window and menus created and destroyed on this thread.
    unsafe {
        let owner = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, None, None).ok()?;
        let menu = render(items, &mut actions);
        let mut picked = 0;
        if let Some(m) = menu {
            let _ = SetForegroundWindow(owner);
            picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, None, owner, None).0;
            let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(m);
        }
        let _ = DestroyWindow(owner);
        usize::try_from(picked).ok().filter(|&i| i > 0).and_then(|i| actions.get(i - 1).cloned())
    }
}

/// Launch-layouts menu (launcher + editor). Call on a UI thread; blocks while the menu is open.
pub fn menu() {
    show_editor(None);
}

/// A pin can be inspected without creating a rule. The provisional entry
/// becomes persistent only after the user picks a screen or placement.
pub fn pin_menu(path: &str) {
    show_editor(Some(path));
}

fn pin_items(f: &mut LayoutFile, path: &str, all: &[(RECT, RECT, bool)]) -> Vec<Item> {
    let existing = f.pin_index(path);
    let i = existing.unwrap_or(f.pins.len());
    if existing.is_none() {
        if i >= MAX_PINS { return vec![Item::Info("Remove a screen rule to add another".into())]; }
        let primary = all.iter().position(|s| s.2).unwrap_or(0) as u8 + 1;
        f.pins.push(AppPlacement::new(path, primary, Placement::Keep));
    }
    let a = &f.pins[i];
    let mut items = vec![Item::Info(if existing.is_some() { a.summary() }
        else { format!("{} · App default", a.label()) })];
    for (n, (bounds, _, primary)) in all.iter().enumerate() {
        let s = n as u8 + 1;
        let main = if *primary { " · Primary" } else { "" };
        let label = format!("Screen {s} · {} × {}{main}", bounds.right - bounds.left, bounds.bottom - bounds.top);
        items.push(Item::Do { label, checked: existing.is_some() && a.screen == s,
            action: Action::SetScreen(Target::Pin(i), s) });
    }
    if existing.is_some() {
        if usize::from(a.screen) > all.len() {
            items.push(Item::Info("Disconnected · Uses the primary screen".into()));
        }
        items.push(Item::Sub("Position".into(), Placement::ALL.into_iter().map(|p| Item::Do {
            label: p.label().into(), checked: p == a.placement,
            action: Action::SetPlacement(Target::Pin(i), p),
        }).collect()));
        items.push(Item::Sep);
        items.push(act("Use app default", Action::Remove(Target::Pin(i))));
    }
    items
}

fn show_editor(pin: Option<&str>) {
    let mut at = POINT::default();
    // SAFETY: out-pointer to a local.
    let _ = unsafe { GetCursorPos(&mut at) };
    for _ in 0..MAX_MENU_ROUNDS {
        let all = screens();
        let mut f = match load() {
            Ok(f) => f,
            Err(e) => {
                track(&[Item::Info(format!("Cannot read {FILE_NAME} · {}", e.chars().take(80).collect::<String>()))], at);
                return;
            }
        };
        let items = match pin {
            Some(path) => pin_items(&mut f, path, &all),
            None => build_menu(&f, all.len(), &dock_candidates(), &running_candidates(&all)),
        };
        let Some(action) = track(&items, at) else { return };
        match action {
            Action::LaunchGroup(g) => {
                if let Some(g) = f.groups.get(g) {
                    launch_group(g);
                }
                return;
            }
            Action::TestPin(p) => {
                if let Some(rule) = f.pins.get(p).cloned() {
                    spawn_launch(rule, Arc::new(Mutex::new(HashSet::new())));
                }
                return;
            }
            edit => {
                if !apply(&mut f, &edit) { return; }
                if save(&f).is_err() {
                    track(&[Item::Info("Could not save launch layouts".into())], at);
                    return;
                }
                if pin.is_some() && matches!(edit, Action::Remove(_)) {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, rt: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: rt, bottom: b }
    }

    fn cand(p: &str) -> Candidate {
        Candidate { path: p.into(), label: app_label(p, None), screen: 2 }
    }

    fn sample() -> LayoutFile {
        LayoutFile::parse(
            r#"{"version":1,"groups":[{"name":"Work","apps":[
                {"path":"C:\\Apps\\chrome.exe","screen":1,"placement":"left"},
                {"path":"aumid:Pkg.T3Code_abc!App","match_exe":"T3 Code.exe","screen":1,"placement":"right"},
                {"path":"C:\\Apps\\Discord.lnk","match_exe":"Discord.exe","screen":1},
                {"path":"steam://rungameid/1","match_exe":"game.exe","screen":2,"timeout_s":999}]}],
              "pins":[{"path":"C:\\Games\\Game.exe","screen":2}]}"#,
        )
        .unwrap()
    }

    #[test]
    #[ignore = "requires two extended displays"]
    fn native_layout_placement() {
        let all = screens();
        assert!(all.len() >= 2);
        // SAFETY: this test owns the hidden popup and uses only its own HWND.
        unsafe {
            let h = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), w!(""), WS_POPUP,
                0, 0, 320, 240, None, None, None, None).unwrap();
            for (i, (_, work, _)) in all.iter().enumerate() {
                for p in [Placement::Left, Placement::TopRight, Placement::BottomRight] {
                    let rule = AppPlacement::new("test.exe", i as u8 + 1, p);
                    assert!(place(h.0 as isize, &rule));
                    let mut actual = RECT::default();
                    GetWindowRect(h, &mut actual).unwrap();
                    assert_eq!(actual, target_rect(*work, p, 320, 240));
                    assert!(!IsWindowVisible(h).as_bool());
                }
            }
            DestroyWindow(h).unwrap();
        }
    }

    #[test]
    fn single_pin_screen_choice_is_reviewable_and_reversible() {
        let mut f = LayoutFile::default();
        let all = [(r(-1280,0,0,720), RECT::default(), false), (r(0,0,1920,1080), RECT::default(), true)];
        let items = pin_items(&mut f, "story.exe", &all);
        assert!(matches!(&items[1], Item::Do { checked: false, .. }));
        let Item::Do { action, .. } = &items[1] else { panic!() };
        assert!(apply(&mut f, action));
        assert!(matches!(&pin_items(&mut f, "story.exe", &all)[1], Item::Do { checked: true, .. }));
        assert_eq!(f.pins.len(), 1);
        assert!(apply(&mut f, &Action::Remove(Target::Pin(0))));
        assert!(f.pins.is_empty());
    }

    #[test]
    fn schema_defaults_and_clamps() {
        let f = LayoutFile::parse(r#"{"groups":[{"apps":[{"path":"a.exe","screen":0}]}]}"#).unwrap();
        let a = &f.groups[0].apps[0];
        assert_eq!((f.version, a.screen, a.placement, a.timeout()), (1, 1, Placement::Maximize, Duration::from_secs(20)));
        assert_eq!(sample().groups[0].apps[3].timeout(), Duration::from_secs(120));
        let many = format!(r#"{{"groups":[{}]}}"#, vec![r#"{"apps":[]}"#; 40].join(","));
        assert_eq!(LayoutFile::parse(&many).unwrap().groups.len(), MAX_GROUPS);
        assert!(LayoutFile::parse("{not json").is_err());
        let f = sample();
        assert_eq!(LayoutFile::parse(&f.to_json()).unwrap(), f);
    }

    #[test]
    fn pin_keys_match_aumid_forms_case_and_quotes() {
        assert_eq!(pin_key("aumid:Pkg_x!App"), pin_key(r"shell:AppsFolder\Pkg_x!App"));
        assert_eq!(pin_key("\"C:/Games/Game.EXE\""), pin_key(r"c:\games\game.exe"));
        let f = sample();
        assert!(f.pin(r"c:\GAMES\game.exe").is_some());
        assert!(f.pin(r"C:\Apps\chrome.exe").is_none());
        assert!(f.pin("").is_none());
    }

    #[test]
    fn labels_and_exe_hints() {
        let f = sample();
        let apps = &f.groups[0].apps;
        assert_eq!(apps.iter().map(AppPlacement::label).collect::<Vec<_>>(), ["chrome", "T3Code", "Discord", "game"]);
        assert_eq!(apps[0].exe_match().map(|e| (e.exe, e.full, e.explicit)), Some((r"c:\apps\chrome.exe".into(), true, false)));
        assert_eq!(apps[1].exe_match().map(|e| (e.exe, e.full, e.explicit)), Some(("t3 code.exe".into(), false, true)));
        assert_eq!(AppPlacement::new(r"C:\x\Foo.lnk", 1, Placement::Left).exe_match(), None);
        // A shortcut keeps its friendly name even with an exe mapping.
        let mut lnk = AppPlacement::new(r"C:\Start\Helium Browser.lnk", 1, Placement::Left);
        lnk.match_exe = Some(r"C:\Helium\chrome.exe".into());
        assert_eq!(lnk.label(), "Helium Browser");
        assert_eq!(Group::default().display_name(), "Empty group");
        assert_eq!(Group { name: String::new(), apps: apps[..2].to_vec() }.display_name(), "chrome + T3Code");
    }

    #[test]
    fn screens_order_left_to_right_and_fall_back_to_primary() {
        let s = order_screens(vec![(r(1920, 0, 3840, 1080), r(1920, 0, 3840, 1040), false), (r(0, 0, 1920, 1080), r(0, 0, 1920, 1040), true)]);
        assert_eq!(s[0].0.left, 0);
        assert_eq!(resolve_screen(&s, 2), Some(1));
        assert_eq!(resolve_screen(&s, 0), Some(0));
        assert_eq!(resolve_screen(&s, 5), Some(0));
        assert_eq!(resolve_screen(&[], 1), None);
        assert_eq!(screen_of(r(2000, 10, 2400, 500), &s), 2);
    }

    #[test]
    fn placement_rects_stay_inside_work_area() {
        let work = r(1920, 0, 3840, 1041);
        assert_eq!(target_rect(work, Placement::Maximize, 10, 10), work);
        let (l, rt) = (target_rect(work, Placement::Left, 0, 0), target_rect(work, Placement::Right, 0, 0));
        assert_eq!((l.left, l.right, rt.left, rt.right), (1920, 2880, 2880, 3840));
        let (t, b) = (target_rect(work, Placement::Top, 0, 0), target_rect(work, Placement::Bottom, 0, 0));
        assert_eq!((t.bottom, b.top, b.bottom), (520, 520, 1041));
        let tr = target_rect(work, Placement::TopRight, 0, 0);
        let br = target_rect(work, Placement::BottomRight, 0, 0);
        assert_eq!((tr.left, tr.top, tr.bottom, br.left, br.bottom, br.right),
                   (l.right, work.top, br.top, l.right, work.bottom, work.right));
        let k = target_rect(work, Placement::Keep, 5000, 300);
        assert_eq!((k.left, k.right, k.bottom - k.top), (1920, 3840, 300));
        for p in Placement::ALL {
            let x = target_rect(work, p, 800, 600);
            assert!(x.left >= work.left && x.top >= work.top && x.right <= work.right && x.bottom <= work.bottom, "{p:?}");
        }
    }

    fn actions(items: &[Item], out: &mut Vec<Action>) {
        for it in items {
            match it {
                Item::Do { action, .. } => out.push(action.clone()),
                Item::Sub(_, k) => actions(k, out),
                _ => {}
            }
        }
    }

    #[test]
    fn menu_reviews_each_app_and_marks_current_choice() {
        let f = sample();
        let items = build_menu(&f, 2, &[cand(r"C:\Games\Game.exe"), cand(r"C:\Apps\Other.exe")], &[]);
        let Item::Sub(title, group) = &items[0] else { panic!() };
        assert_eq!(title, "Work  (4)");
        let Item::Sub(row, opts) = &group[2] else { panic!() };
        assert_eq!(row, "chrome  \u{2192}  Screen 1 \u{B7} Left half");
        let checked: Vec<_> = opts.iter().filter_map(|i| match i { Item::Do { label, checked: true, .. } => Some(label.as_str()), _ => None }).collect();
        assert_eq!(checked, ["Screen 1", "Left half"]);
        let mut all = Vec::new();
        actions(&items, &mut all);
        assert!(all.contains(&Action::LaunchGroup(0)));
        // A Dock app that already has a rule is not offered again.
        assert!(all.contains(&Action::AddPin(cand(r"C:\Apps\Other.exe"))));
        assert!(!all.iter().any(|a| matches!(a, Action::AddPin(c) if c.path.ends_with("Game.exe"))));
    }

    #[test]
    fn menu_flags_missing_screen() {
        let f = sample();
        let items = build_menu(&f, 1, &[], &[]);
        let Item::Sub(_, group) = &items[0] else { panic!() };
        let Item::Sub(_, opts) = &group[5] else { panic!() };
        assert!(opts.iter().any(|i| matches!(i, Item::Info(t) if t.contains("Screen 2 not connected"))));
    }

    #[test]
    fn edits_apply_within_limits() {
        let mut f = sample();
        assert!(apply(&mut f, &Action::SetScreen(Target::App(0, 0), 2)));
        assert!(apply(&mut f, &Action::SetPlacement(Target::Pin(0), Placement::Center)));
        assert_eq!((f.groups[0].apps[0].screen, f.pins[0].placement), (2, Placement::Center));
        assert!(apply(&mut f, &Action::MoveUp(0, 1)));
        assert_eq!(f.groups[0].apps[0].label(), "T3Code");
        assert!(!apply(&mut f, &Action::MoveUp(0, 0)));
        assert!(!apply(&mut f, &Action::SetScreen(Target::App(9, 0), 1)));
        for i in 0..10 {
            apply(&mut f, &Action::AddToGroup(0, cand(&format!("x{i}.exe"))));
        }
        assert_eq!(f.groups[0].apps.len(), MAX_APPS);
        assert!(apply(&mut f, &Action::NewGroup(cand("a.exe"))));
        assert_eq!((f.groups[1].apps[0].screen, f.groups[1].apps[0].placement), (2, Placement::Maximize));
        assert!(!apply(&mut f, &Action::AddPin(cand(r"c:\games\GAME.exe"))));
        assert!(apply(&mut f, &Action::Remove(Target::Pin(0))));
        assert!(apply(&mut f, &Action::DeleteGroup(1)));
        assert!(!apply(&mut f, &Action::LaunchGroup(0)));
    }

    #[test]
    fn save_is_atomic_and_never_overwrites_unparseable() {
        let dir = std::env::temp_dir().join(format!("aether-ll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join(FILE_NAME);
        assert_eq!(load_from(&p).unwrap(), LayoutFile::default());
        save_to(&p, &sample()).unwrap();
        assert_eq!(load_from(&p).unwrap(), sample());
        std::fs::write(&p, "{broken").unwrap();
        assert!(load_from(&p).is_err());
        assert!(save_to(&p, &LayoutFile::default()).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{broken");
        assert!(save_to(&dir.join("config.toml"), &LayoutFile::default()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_matching_prefers_explicit_exe_and_full_paths() {
        let w = TopWindow { hwnd: 1, pid: 7, exe: r"C:\Apps\Discord\app-1\Discord.exe".into(), title: "x".into() };
        let name = ExeMatch::parse("discord.exe").unwrap();
        assert!(window_matches(&w, Some(7), None));
        assert!(window_matches(&w, None, Some(&name)));
        assert!(!window_matches(&w, Some(8), ExeMatch::parse("chrome.exe").as_ref()));
        assert!(!window_matches(&w, None, None));
        // Explicit mapping beats the (launcher) pid.
        let explicit = ExeMatch { explicit: true, ..ExeMatch::parse("Update.exe").unwrap() };
        assert!(!window_matches(&w, Some(7), Some(&explicit)));
        // Full paths keep two chrome.exe builds apart.
        let chrome = TopWindow { hwnd: 2, pid: 9, exe: r"C:\Google\Chrome\chrome.exe".into(), title: "c".into() };
        let helium = ExeMatch::parse(r"C:/Helium/chrome.exe").unwrap();
        assert!(!window_matches(&chrome, None, Some(&helium)));
        assert!(helium.matches(r"c:\helium\CHROME.exe"));
        // Existing windows are adopted only on a full-path match.
        assert!(!may_adopt_existing(&chrome, ExeMatch::parse("chrome.exe").as_ref()));
        assert!(may_adopt_existing(&chrome, ExeMatch::parse(r"C:\Google\Chrome\chrome.exe").as_ref()));
    }

    #[test]
    fn dock_window_exes_fill_missing_match_exe() {
        let mut map = std::collections::BTreeMap::new();
        map.insert("aumid:Pkg_x!App".to_string(), r"C:\P\app.exe".to_string());
        map.insert(r"C:\L\Game.lnk".to_string(), "game.exe".to_string());
        let a = with_window_exe(AppPlacement::new(r"shell:AppsFolder\Pkg_x!App", 1, Placement::Left), &map);
        assert_eq!(a.match_exe.as_deref(), Some(r"C:\P\app.exe"));
        let b = with_window_exe(AppPlacement::new(r"C:\L\Game.lnk", 1, Placement::Left), &map);
        assert_eq!(b.exe_match().map(|e| e.explicit), Some(true));
        let mut own = AppPlacement::new(r"C:\L\Game.lnk", 1, Placement::Left);
        own.match_exe = Some("mine.exe".into());
        assert_eq!(with_window_exe(own, &map).match_exe.as_deref(), Some("mine.exe"));
    }

    #[test]
    fn menu_text_escapes_mnemonics() {
        assert_eq!(menu_text("A & B"), "A && B");
    }
}
