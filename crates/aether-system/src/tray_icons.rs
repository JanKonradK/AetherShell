//! Notification-area ("tray") icons through UI Automation, safe on isolated desktops.
//!
//! Two layers:
//! - **Pure**: the [`TRAY_SELECTORS`] data table, the `HKCU\Control Panel\NotifyIconSettings`
//!   parser ([`parse_notify_icon_settings`]) and the [`join`] of live UIA buttons with registry
//!   records. Fully unit-tested, no I/O.
//! - **Win32**: one lazily spawned MTA thread ([`TrayWorker`]) owns `CUIAutomation8` with
//!   `ConnectionTimeout = TransactionTimeout = 500 ms`. Callers wait at most 500 ms
//!   (`recv_timeout`); a busy worker, a timeout, a missing `Shell_TrayWnd` (for example on an
//!   isolated `WinSta0\exebox-*` desktop without Explorer) or an empty result all read as
//!   [`TrayState::Unavailable`], and surfaces fall back to TrayPeek.
//!
//! Privacy: tooltips and names are never logged or persisted. The registry is only read.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aether_types::{TrayItem, TrayState};
use parking_lot::Mutex;
use windows::core::{w, BSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_BINARY,
    RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationInvokePattern, TreeScope_Descendants, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
    UIA_InvokePatternId, UIA_NamePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetWindowRect, IsWindowVisible,
};
use windows_core::BOOL;

/// Caller-side wait for fast operations (invoke, bounds) and UIA timeouts.
pub const TIMEOUT: Duration = Duration::from_millis(500);
/// Snapshot wait budget (allows cold COM/UIA start without wedging `busy`).
pub const SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long a user action (invoke, bounds) waits for an in-flight snapshot to release the worker.
pub const ACTION_WAIT: Duration = SNAPSHOT_TIMEOUT;
/// Largest `IconSnapshot` accepted (bytes).
pub const MAX_ICON_BYTES: usize = 64 * 1024;
/// Largest icon edge accepted (pixels).
const MAX_ICON_EDGE: u32 = 256;
/// Hard cap on UIA elements walked per root.
const MAX_ELEMENTS: i32 = 512;
/// Hard cap on registry records read.
const MAX_RECORDS: u32 = 512;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

// =============================================================================================
// Pure layer
// =============================================================================================

/// Where a selector looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayRoot {
    /// `Shell_TrayWnd` (promoted icons).
    Taskbar,
    /// Top-level `TopLevelWindowForOverflowXamlIsland` (the "Show hidden icons" flyout).
    Overflow,
}

/// One candidate rule for tray icon buttons. An empty list means "any"; at least one list is
/// non-empty. Automation ids match by prefix, class names exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraySelector {
    pub root: TrayRoot,
    pub class_names: &'static [&'static str],
    pub automation_id_prefixes: &'static [&'static str],
    /// Confirmed by Probe T (`aether-shell.exe --probe-tray`) on a live desktop.
    pub verified: bool,
}

impl TraySelector {
    pub fn matches(&self, root: TrayRoot, class_name: &str, automation_id: &str) -> bool {
        if root != self.root || (self.class_names.is_empty() && self.automation_id_prefixes.is_empty()) {
            return false;
        }
        let class_ok = self.class_names.is_empty() || self.class_names.contains(&class_name);
        let id_ok = self.automation_id_prefixes.is_empty()
            || self.automation_id_prefixes.iter().any(|p| !automation_id.is_empty() && automation_id.starts_with(p));
        class_ok && id_ok
    }
}

/// Windows 11 22H2+ XAML tray candidates.
///
/// UNVERIFIED: every entry stays `verified: false` until Probe T output from a live desktop fills
/// this table (Wave 3). The system icons (network, volume, battery: `SystemTray.OmniButton*`) and
/// the clock are deliberately not matched.
pub const TRAY_SELECTORS: &[TraySelector] = &[
    TraySelector {
        root: TrayRoot::Taskbar,
        class_names: &["SystemTray.NormalButton", "SystemTray.AccentButton", "Button"],
        automation_id_prefixes: &["NotifyItemIcon", "SystemTray.NotifyIcon"],
        verified: false,
    },
    TraySelector {
        root: TrayRoot::Overflow,
        class_names: &["SystemTray.NormalButton", "SystemTray.AccentButton"],
        automation_id_prefixes: &["NotifyItemIcon", "SystemTray.NotifyIcon"],
        verified: false,
    },
    // Builds that report the generic XAML button class.
    TraySelector {
        root: TrayRoot::Overflow,
        class_names: &["SystemTray.NormalButton", "SystemTray.AccentButton", "Button"],
        automation_id_prefixes: &["NotifyItemIcon", "SystemTray.NotifyIcon"],
        verified: false,
    },
];

/// One button read from UIA (pure data; built by the worker, synthesised in tests).
#[derive(Debug, Clone, PartialEq)]
pub struct UiaButton {
    pub root: TrayRoot,
    pub name: Box<str>,
    pub class_name: Box<str>,
    pub automation_id: Box<str>,
    pub rect: RECT,
    /// `InvokePattern` is available.
    pub invokable: bool,
}

/// Whether any selector accepts `b`.
pub fn is_tray_button(b: &UiaButton) -> bool {
    TRAY_SELECTORS.iter().any(|s| s.matches(b.root, &b.class_name, &b.automation_id))
}

fn rect_empty(r: &RECT) -> bool {
    r.right <= r.left || r.bottom <= r.top
}

/// A taskbar button must sit inside the notification region when both rects are known. Hidden
/// trays report empty rects, which are accepted (geometry can't be checked there).
pub fn rect_in_region(btn: &RECT, region: Option<&RECT>) -> bool {
    match region {
        Some(reg) if !rect_empty(reg) && !rect_empty(btn) => {
            btn.left >= reg.left && btn.top >= reg.top && btn.right <= reg.right && btn.bottom <= reg.bottom
        }
        _ => true,
    }
}

/// The buttons that are tray icons: a selector matches, the name is non-empty and taskbar buttons
/// sit inside `region`. Order is preserved.
pub fn select_buttons<'a>(buttons: &'a [UiaButton], region: Option<&RECT>) -> Vec<&'a UiaButton> {
    buttons
        .iter()
        .filter(|b| !b.name.trim().is_empty() && is_tray_button(b))
        .filter(|b| b.root == TrayRoot::Overflow || rect_in_region(&b.rect, region))
        .collect()
}

/// A registry value under a `NotifyIconSettings\<id>` key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegValue {
    Str(Box<str>),
    Dword(u32),
    Binary(Arc<[u8]>),
}

/// One `NotifyIconSettings\<id>` key: its name and the values read from it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RegEntry {
    pub key: Box<str>,
    pub values: Vec<(Box<str>, RegValue)>,
}

impl RegEntry {
    fn get(&self, name: &str) -> Option<&RegValue> {
        self.values.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v)
    }

    fn string(&self, name: &str) -> Option<&str> {
        match self.get(name)? {
            RegValue::Str(s) => Some(s.trim_matches(char::from(0)).trim()).filter(|s| !s.is_empty()),
            _ => None,
        }
    }

    fn dword(&self, name: &str) -> Option<u32> {
        match self.get(name)? {
            RegValue::Dword(d) => Some(*d),
            _ => None,
        }
    }
}

/// One parsed `NotifyIconSettings` record (history, not live state).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyIconRecord {
    pub key: Box<str>,
    pub exe_path: Box<str>,
    pub tooltip: Option<Box<str>>,
    /// Structurally valid PNG (signature + IHDR, <= 64 KB, <= 256 px).
    pub icon_png: Option<Arc<[u8]>>,
    pub promoted: bool,
    pub uid: Option<u32>,
}

/// Parses registry entries; entries without an `ExecutablePath` are dropped, malformed or
/// oversize icons read as `None`.
pub fn parse_notify_icon_settings(entries: &[RegEntry]) -> Vec<NotifyIconRecord> {
    entries
        .iter()
        .filter_map(|e| {
            let exe_path = e.string("ExecutablePath")?;
            let icon_png = match e.get("IconSnapshot") {
                Some(RegValue::Binary(b)) if png_header_ok(b) => Some(b.clone()),
                _ => None,
            };
            Some(NotifyIconRecord {
                key: e.key.clone(),
                exe_path: exe_path.into(),
                tooltip: e.string("InitialTooltip").map(|t| t.chars().take(512).collect::<String>().into_boxed_str()),
                icon_png,
                promoted: e.dword("IsPromoted").is_some_and(|v| v != 0),
                uid: e.dword("UID"),
            })
        })
        .collect()
}

/// PNG signature + IHDR first chunk with sane dimensions, within [`MAX_ICON_BYTES`].
pub fn png_header_ok(b: &[u8]) -> bool {
    if b.len() > MAX_ICON_BYTES || b.len() < 33 || b[..8] != PNG_SIGNATURE || &b[12..16] != b"IHDR" {
        return false;
    }
    let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
    let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
    (1..=MAX_ICON_EDGE).contains(&w) && (1..=MAX_ICON_EDGE).contains(&h)
}

/// File name of an `ExecutablePath`, with any `{known-folder GUID}` prefix removed.
pub fn exe_basename(path: &str) -> &str {
    let tail = path.rsplit(['\\', '/']).next().unwrap_or(path);
    if tail.starts_with('{') {
        tail.split_once('}').map_or(tail, |(_, rest)| rest)
    } else {
        tail
    }
}

/// Lowercase alphanumerics only.
fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn exe_stem(path: &str) -> String {
    let base = exe_basename(path);
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    norm(stem)
}

/// FNV-1a 64-bit.
fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for &b in p.iter().chain(&[0xFF]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// Session key: hash of exe + UID when the join matched, else of the UIA identity.
fn item_key(b: &UiaButton, rec: Option<&NotifyIconRecord>) -> u64 {
    match rec {
        Some(r) => fnv(&[b"rec", exe_basename(&r.exe_path).to_lowercase().as_bytes(), &r.uid.unwrap_or(u32::MAX).to_le_bytes()]),
        None => fnv(&[b"uia", b.automation_id.as_bytes(), b.name.as_bytes()]),
    }
}

/// Joins live buttons with registry records: exact tooltip first, then exe name
/// (case-insensitive). Each record is used once; unmatched live items keep their name without an
/// icon; registry-only records are dropped. Keys are unique within the result.
pub fn join(buttons: &[UiaButton], records: &[NotifyIconRecord]) -> Vec<TrayItem> {
    let mut used = vec![false; records.len()];
    let mut picks: Vec<Option<usize>> = vec![None; buttons.len()];
    for (i, b) in buttons.iter().enumerate() {
        let name = b.name.trim();
        if let Some(j) = (0..records.len()).find(|&j| !used[j] && records[j].tooltip.as_deref() == Some(name)) {
            used[j] = true;
            picks[i] = Some(j);
        }
    }
    for (i, b) in buttons.iter().enumerate() {
        if picks[i].is_some() {
            continue;
        }
        let name = norm(&b.name);
        let found = (0..records.len()).find(|&j| {
            if used[j] {
                return false;
            }
            let stem = exe_stem(&records[j].exe_path);
            stem.len() >= 3 && (name.contains(&stem) || (name.len() >= 3 && stem.starts_with(&name)))
        });
        if let Some(j) = found {
            used[j] = true;
            picks[i] = Some(j);
        }
    }
    let mut seen = std::collections::HashSet::new();
    buttons
        .iter()
        .zip(picks)
        .map(|(b, pick)| {
            let rec = pick.map(|j| &records[j]);
            let mut key = item_key(b, rec);
            let mut salt = 0u32;
            while !seen.insert(key) {
                salt += 1;
                key = fnv(&[&key.to_le_bytes(), &salt.to_le_bytes()]);
            }
            TrayItem {
                key,
                name: b.name.trim().into(),
                exe: rec.map(|r| exe_basename(&r.exe_path).into()),
                icon_png: rec.and_then(|r| r.icon_png.clone()),
                promoted: rec.map_or(b.root == TrayRoot::Taskbar, |r| r.promoted),
                invokable: b.invokable,
            }
        })
        .collect()
}

/// Shell host executables that register `NotifyIconSettings` keys but are not user background apps.
const TRAY_NOISE_EXES: &[&str] = &[
    "explorer.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "textinputhost.exe",
    "lockapp.exe",
    "aether-shell.exe",
    "securityhealthsystray.exe",
];

/// Appends running background apps from `NotifyIconSettings` that were not already visible via
/// live UIA (for example, icons sitting inside Windows' closed overflow chevron).
pub fn append_running_overflow(
    items: &mut Vec<TrayItem>,
    records: &[NotifyIconRecord],
    running_exes: &HashSet<String>,
) {
    let mut seen_keys: HashSet<u64> = items.iter().map(|i| i.key).collect();
    let mut seen_exes: HashSet<String> =
        items.iter().filter_map(|i| i.exe.as_deref()).map(str::to_lowercase).collect();
    for rec in records {
        let base = exe_basename(&rec.exe_path);
        let lower = base.to_lowercase();
        if lower.is_empty()
            || !running_exes.contains(&lower)
            || seen_exes.contains(&lower)
            || items.iter().any(|it| matches_app(&it.name, rec.tooltip.as_deref().unwrap_or(""), Some(base)))
            || TRAY_NOISE_EXES.iter().any(|n| *n == lower)
        {
            continue;
        }
        seen_exes.insert(lower.clone());
        let name: Box<str> = match rec.tooltip.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => t.lines().next().unwrap_or(t).trim().into(),
            None => {
                let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
                stem.into()
            }
        };
        let mut key = fnv(&[b"ovf", lower.as_bytes(), &rec.uid.unwrap_or(u32::MAX).to_le_bytes()]);
        let mut salt = 0u32;
        while !seen_keys.insert(key) {
            salt += 1;
            key = fnv(&[&key.to_le_bytes(), &salt.to_le_bytes()]);
        }
        items.push(TrayItem {
            key,
            name,
            exe: Some(base.into()),
            icon_png: rec.icon_png.clone(),
            promoted: rec.promoted,
            invokable: false,
        });
    }
}

/// Restores a visible, minimized or tray-hidden top-level window belonging to `exe_name` to the foreground.
/// Used as a safe direct-activation fallback for overflow tray apps whose UIA button isn't live.
pub fn focus_tray_app(exe_name: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let census = crate::census::Census::capture();
    let pids: HashSet<u32> = census.pids_named(exe_name).collect();
    if pids.is_empty() || matches!(exe_stem(exe_name).as_str(), "powershell" | "pwsh" | "cmd" | "conhost") {
        return false;
    }
    struct Search {
        pids: HashSet<u32>,
        found: Option<(u8,HWND,u32)>,
    }
    unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> BOOL {
        let st = &mut *(lp.0 as *mut Search);
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if !st.pids.contains(&pid) || GetWindowTextLengthW(h)==0
            || GetWindow(h,GW_OWNER).is_ok_and(|owner| !owner.is_invalid()) { return BOOL(1); }
        let style = GetWindowLongW(h,GWL_STYLE) as u32;
        let ex = GetWindowLongW(h,GWL_EXSTYLE) as u32;
        let mut r = RECT::default();
        if style & WS_CHILD.0 != 0 || ex & (WS_EX_TOOLWINDOW.0|WS_EX_NOACTIVATE.0)!=0
            || GetWindowRect(h,&mut r).is_err() || r.right-r.left < 100 || r.bottom-r.top < 80
            || crate::windows_ctl::is_cloaked(h) { return BOOL(1); }
        let visible = IsWindowVisible(h).as_bool();
        let app = ex & WS_EX_APPWINDOW.0 != 0;
        if !visible && !app && (style & WS_CAPTION.0 != WS_CAPTION.0 || style & WS_SYSMENU.0 == 0) {
            return BOOL(1);
        }
        let score = 2*u8::from(visible)+u8::from(app);
        if st.found.is_none_or(|(best,_,_)| score>best) { st.found=Some((score,h,pid)); }
        BOOL(1)
    }
    let mut st = Search { pids, found: None };
    // SAFETY: EnumWindows runs synchronously. Check the owning PID again before showing.
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut st as *mut Search as isize));
        let Some((_,h,pid))=st.found else {return false};
        let mut now=0;
        GetWindowThreadProcessId(h,Some(&mut now));
        if now!=pid {return false;}
        if IsIconic(h).as_bool() || !IsWindowVisible(h).as_bool() {
            let _ = ShowWindowAsync(h,if IsIconic(h).as_bool(){SW_RESTORE}else{SW_SHOW});
            for _ in 0..15 {
                if IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool(){break;}
                std::thread::sleep(Duration::from_millis(16));
            }
        }
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool(){return false;}
        let popup = GetLastActivePopup(h);
        let target = if IsWindowVisible(popup).as_bool(){popup}else{h};
        SetForegroundWindow(target).as_bool() || GetForegroundWindow()==target
    }
}

/// One Probe T row: no names or tooltips, only structure.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeRow {
    pub root: TrayRoot,
    pub control_type: i32,
    pub class_name: Box<str>,
    pub automation_id: Box<str>,
    pub rect: RECT,
    pub matched: bool,
}

enum Req {
    Snapshot(SyncSender<TrayState>),
    Invoke(u64, SyncSender<Result<(), String>>),
    Bounds(u64, SyncSender<Option<RECT>>),
    Probe(SyncSender<Vec<ProbeRow>>),
}

/// Handle to the single lazy, idle-exiting tray worker thread. At most one request is in flight:
/// a call made while the worker is still busy returns "unavailable" at once instead of queueing.
/// After [`IDLE_EXIT`] without requests the thread exits cleanly, dropping `IUIAutomation` and
/// calling `CoUninitialize`.
#[derive(Clone)]
pub struct TrayWorker {
    tx: Arc<Mutex<Option<SyncSender<Req>>>>,
    auto_spawn: bool,
    busy: Arc<AtomicBool>,
    /// Last bounding rects by key (served when the worker is busy).
    rects: Arc<Mutex<HashMap<u64, RECT>>>,
}

const IDLE_EXIT: Duration = Duration::from_secs(30);

struct Mta(bool);

impl Mta {
    fn enter() -> Self {
        // SAFETY: per-thread COM MTA init, balanced in Drop when this call succeeded.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

impl TrayWorker {
    /// Creates a lazy MTA tray worker (0 threads until the first request).
    pub fn spawn() -> Option<Self> {
        Some(Self {
            tx: Arc::new(Mutex::new(None)),
            auto_spawn: true,
            busy: Arc::new(AtomicBool::new(false)),
            rects: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn send_req(&self, req: Req) -> bool {
        let mut slot = self.tx.lock();
        let req = match slot.as_ref() {
            Some(tx) => match tx.try_send(req) {
                Ok(()) => return true,
                Err(mpsc::TrySendError::Full(_)) => return false,
                Err(mpsc::TrySendError::Disconnected(r)) => {
                    *slot = None;
                    if !self.auto_spawn {
                        return false;
                    }
                    r
                }
            },
            None => {
                if !self.auto_spawn {
                    return false;
                }
                req
            }
        };
        let (tx, rx) = mpsc::sync_channel(4);
        if tx.try_send(req).is_err() {
            return false;
        }
        let (slot_arc, b, r) = (self.tx.clone(), self.busy.clone(), self.rects.clone());
        let ok = std::thread::Builder::new()
            .name("aether-tray-uia".into())
            .stack_size(512 * 1024)
            .spawn(move || run(rx, slot_arc, b, r))
            .is_ok();
        if ok {
            *slot = Some(tx);
        }
        ok
    }

    fn request<T>(&self, make: impl FnOnce(SyncSender<T>) -> Req, timeout: Duration) -> Option<T> {
        if self.busy.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        if !self.send_req(make(tx)) {
            self.busy.store(false, Ordering::Release);
            return None;
        }
        rx.recv_timeout(timeout).ok()
    }

    /// Live tray items, or `Unavailable` (no tray window, busy, timeout, nothing matched).
    pub fn snapshot(&self, timeout: Duration) -> TrayState {
        snapshot_inner(find_tray, self, timeout)
    }

    /// Like [`Self::request`], but a user action waits up to [`ACTION_WAIT`] for an in-flight
    /// snapshot to finish instead of failing at once (a click right after the popover opens
    /// otherwise races the first read). Call only off the UI thread.
    fn request_patient<T>(&self, make: impl FnOnce(SyncSender<T>) -> Req, timeout: Duration) -> Option<T> {
        let deadline = std::time::Instant::now() + ACTION_WAIT;
        while self.busy.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.request(make, timeout)
    }

    /// Clicks the item through UIA `InvokePattern` (waits briefly for a busy worker).
    pub fn invoke(&self, key: u64) -> Result<(), String> {
        self.request_patient(|tx| Req::Invoke(key, tx), TIMEOUT)
            .unwrap_or_else(|| Err("The tray didn't respond".into()))
    }

    /// Current screen rect of the item (last known rect when the worker stays busy).
    pub fn bounds(&self, key: u64) -> Option<RECT> {
        self.request_patient(|tx| Req::Bounds(key, tx), TIMEOUT)
            .flatten()
            .or_else(|| self.rects.lock().get(&key).copied())
    }

    /// Probe T: structure of every button under both roots (no names, no tooltips).
    pub fn probe(&self, timeout: Duration) -> Vec<ProbeRow> {
        if find_tray().is_none() {
            return Vec::new();
        }
        self.request(Req::Probe, timeout).unwrap_or_default()
    }
}

fn snapshot_inner(find: impl Fn() -> Option<HWND>, worker: &TrayWorker, timeout: Duration) -> TrayState {
    if find().is_none() {
        return TrayState::Unavailable;
    }
    worker.request(Req::Snapshot, timeout).unwrap_or(TrayState::Unavailable)
}

/// The process-wide worker, spawned on first use.
pub fn worker() -> Option<&'static TrayWorker> {
    static W: OnceLock<Option<TrayWorker>> = OnceLock::new();
    W.get_or_init(TrayWorker::spawn).as_ref()
}

/// [`TrayWorker::snapshot`] on the shared worker with the snapshot budget. On a desktop without
/// `Shell_TrayWnd` this returns `Unavailable` without spawning anything.
pub fn snapshot() -> TrayState {
    if find_tray().is_none() {
        return TrayState::Unavailable;
    }
    worker().map_or(TrayState::Unavailable, |w| w.snapshot(SNAPSHOT_TIMEOUT))
}

/// [`TrayWorker::invoke`] on the shared worker.
pub fn invoke(key: u64) -> Result<(), String> {
    worker().ok_or_else(|| "The tray isn't available".to_string())?.invoke(key)
}

/// [`TrayWorker::bounds`] on the shared worker.
pub fn bounds(key: u64) -> Option<RECT> {
    worker()?.bounds(key)
}

fn find_tray() -> Option<HWND> {
    // SAFETY: plain window lookup.
    unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.ok().filter(|h| !h.is_invalid())
}

fn find_overflow() -> Option<HWND> {
    // SAFETY: plain window lookup.
    unsafe { FindWindowW(w!("TopLevelWindowForOverflowXamlIsland"), None) }.ok().filter(|h| !h.is_invalid())
}

/// Notification region: `TrayNotifyWnd` when present, else the whole taskbar.
fn notify_region(tray: HWND) -> Option<RECT> {
    // SAFETY: plain lookups and a rect read into a local.
    unsafe {
        let target = FindWindowExW(Some(tray), None, w!("TrayNotifyWnd"), None).unwrap_or(tray);
        let mut r = RECT::default();
        GetWindowRect(target, &mut r).ok().map(|_| r)
    }
}

struct Uia {
    auto: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    cond: IUIAutomationCondition,
}

impl Uia {
    fn create() -> Option<Self> {
        // SAFETY: COM is initialised (MTA) on the worker thread.
        unsafe {
            let auto: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            if let Ok(a2) = windows::core::Interface::cast::<IUIAutomation2>(&auto) {
                let _ = a2.SetConnectionTimeout(SNAPSHOT_TIMEOUT.as_millis() as u32);
                let _ = a2.SetTransactionTimeout(SNAPSHOT_TIMEOUT.as_millis() as u32);
            }
            let cache = auto.CreateCacheRequest().ok()?;
            for id in [
                UIA_NamePropertyId,
                UIA_ClassNamePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_ControlTypePropertyId,
            ] {
                cache.AddProperty(id).ok()?;
            }
            cache.AddPattern(UIA_InvokePatternId).ok()?;
            // Filter strictly to Button control types so Win11 XAML taskbar containers never
            // exhaust `MAX_ELEMENTS` before reaching the right-side notification area.
            let btn_val = VARIANT::from(UIA_ButtonControlTypeId.0);
            let cond = auto
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &btn_val)
                .or_else(|_| auto.CreateTrueCondition())
                .ok()?;
            Some(Self { auto, cache, cond })
        }
    }

    /// Every element under `hwnd` with its cached control type.
    fn walk(&self, hwnd: HWND, root: TrayRoot, mut f: impl FnMut(i32, UiaButton, IUIAutomationElement)) {
        let s = |b: windows::core::Result<BSTR>| b.map(|b| b.to_string().into_boxed_str()).unwrap_or_default();
        // SAFETY: COM on the owning thread; every call is bounded by the UIA timeouts.
        unsafe {
            let Ok(el) = self.auto.ElementFromHandle(hwnd) else { return };
            let Ok(arr) = el.FindAllBuildCache(TreeScope_Descendants, &self.cond, &self.cache) else { return };
            for i in 0..arr.Length().unwrap_or(0).min(MAX_ELEMENTS) {
                let Ok(e) = arr.GetElement(i) else { continue };
                let ct = e.CachedControlType().map(|c| c.0).unwrap_or(0);
                let b = UiaButton {
                    root,
                    name: s(e.CachedName()),
                    class_name: s(e.CachedClassName()),
                    automation_id: s(e.CachedAutomationId()),
                    rect: e.CachedBoundingRectangle().unwrap_or_default(),
                    invokable: e.GetCachedPattern(UIA_InvokePatternId).is_ok(),
                };
                f(ct, b, e);
            }
        }
    }

    /// Buttons under the taskbar and the overflow island, with their elements.
    fn buttons(&self, tray: HWND) -> Vec<(UiaButton, IUIAutomationElement)> {
        let mut out = Vec::new();
        // A collapsed taskbar omits the XAML tree from its accessible descendants.
        // Query the content bridge directly when that happens.
        let mut roots = vec![(tray, TrayRoot::Taskbar)];
        roots.extend(find_overflow().map(|h| (h, TrayRoot::Overflow)));
        for (hwnd, root) in roots {
            self.walk(hwnd, root, |ct, b, e| {
                if ct == UIA_ButtonControlTypeId.0 {
                    out.push((b, e));
                }
            });
        }
        if !out.iter().any(|(b,_)| b.root==TrayRoot::Taskbar && b.class_name.starts_with("SystemTray.")) {
            // SAFETY: direct child lookup on Explorer's taskbar.
            if let Ok(bridge) = unsafe { FindWindowExW(Some(tray),None,w!("Windows.UI.Composition.DesktopWindowContentBridge"),None) } {
                self.walk(bridge,TrayRoot::Taskbar,|ct,b,e| {
                    if ct==UIA_ButtonControlTypeId.0 && !out.iter().any(|(old,_)|old==&b) { out.push((b,e)); }
                });
            }
        }
        out
    }
}

/// Resolve against live buttons, never an old screen position or list index.
fn matches_app(label: &str, name: &str, exe: Option<&str>) -> bool {
    let candidate = norm(label);
    let name = norm(name);
    if candidate.is_empty() {return false;}
    if candidate == name {return true;}
    let stem = exe.map(exe_stem).unwrap_or_default();
    let alias = match stem.as_str() {
        "taskmgr" => "taskmanager",
        "localsendapp" => "localsend",
        "lghubsystemtray" => "ghub",
        _ => &stem,
    };
    (alias.len()>=3 && candidate.starts_with(alias)) ||
        (name.len()>=4 && label.lines().next().is_some_and(|line| norm(line)==name))
}

/// Called on a COM-initialized worker. None on success, or a fresh point for a context click.
pub fn live_action(name:&str, exe:Option<&str>, menu:bool) -> Result<Option<(i32,i32)>,String> {
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor,WindowFromPoint,GA_ROOT};
    let missing = || "No live tray button found. Check the Windows tray.".to_string();
    let uia = Uia::create().ok_or_else(missing)?;
    let tray = find_tray().ok_or_else(missing)?;
    let mut expanded=false;
    for attempt in 0..8 {
        if attempt>0 {std::thread::sleep(Duration::from_millis(85));}
        let buttons = uia.buttons(tray);
        let mut found = buttons.iter().filter(|(b,_)|is_tray_button(b) && matches_app(&b.name,name,exe));
        if let Some((b,e)) = found.next() {
            if found.next().is_some(){return Err("Several icons match. Choose one in the Windows tray.".into());}
            if !menu {
                // SAFETY: fresh element on the owning COM thread. Invoke only once.
                unsafe { e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .and_then(|p|p.Invoke()) }.map_err(|_|missing())?;
                return Ok(None);
            }
            // SAFETY: never redirect a menu click to a window covering Explorer.
            let r = b.rect;
            let pt=windows::Win32::Foundation::POINT{x:r.left+(r.right-r.left)/2,y:r.top+(r.bottom-r.top)/2};
            let root=unsafe{GetAncestor(WindowFromPoint(pt),GA_ROOT)};
            let expected=if b.root==TrayRoot::Overflow {find_overflow()}else{Some(tray)};
            if !rect_empty(&r) && !root.is_invalid() && Some(root)==expected {return Ok(Some((pt.x,pt.y)));}
            if b.root == TrayRoot::Taskbar {
                // AppBar auto-hide may leave this button outside the desktop. Use
                // the provider directly instead of clamping a click to a screen edge.
                if let Ok(provider) = windows::core::Interface::cast::<windows::Win32::UI::Accessibility::IUIAutomationElement3>(e) {
                    // SAFETY: the live target was resolved on this COM thread.
                    if unsafe {provider.ShowContextMenu()}.is_ok() {return Ok(None);}
                }
            }
        }
        // SAFETY: read-only window visibility query on Explorer's overflow HWND.
        if !expanded && !find_overflow().is_some_and(|h| unsafe { IsWindowVisible(h).as_bool() }) {
            if let Some((_,e))=buttons.iter().find(|(b,_)|b.root==TrayRoot::Taskbar &&
                b.automation_id.as_ref()=="SystemTrayIcon" && b.class_name.as_ref()=="SystemTray.NormalButton"
                && b.name.trim().eq_ignore_ascii_case("Show hidden icons")) {
                expanded=true;
                // SAFETY: the live Explorer overflow disclosure, not a notification icon.
                unsafe{e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .and_then(|p|p.Invoke())}.map_err(|_|missing())?;
            }
        }
    }
    Err(missing())
}

#[cfg(test)]
mod live_tests {
    use super::*;
    #[test]
    fn resolves_dynamic_tooltips_without_matching_an_unrelated_icon() {
        assert!(matches_app("Task Manager\nCPU 3%", "Task Manager",Some("Taskmgr.exe")));
        assert!(matches_app(" LocalSend","LocalSend",Some("localsend_app.exe")));
        assert!(matches_app("G HUB Logitech G HUB","G HUB",Some("lghub_system_tray.exe")));
        assert!(!matches_app("Other app","ShareX", Some("ShareX.exe")));
        assert!(!matches_app("","", None));
    }
}

struct WorkerState {
    uia: Option<Uia>,
    elements: HashMap<u64, IUIAutomationElement>,
    /// `IconSnapshot` bytes by (registry key, size).
    icon_bytes: HashMap<(Box<str>, u32), Arc<[u8]>>,
    /// Full `image` decode result by content hash.
    decoded: HashMap<u64, bool>,
}

fn run(
    rx: Receiver<Req>,
    slot: Arc<Mutex<Option<SyncSender<Req>>>>,
    busy: Arc<AtomicBool>,
    rects: Arc<Mutex<HashMap<u64, RECT>>>,
) {
    let _mta = Mta::enter();
    let mut st = WorkerState { uia: None, elements: HashMap::new(), icon_bytes: HashMap::new(), decoded: HashMap::new() };
    loop {
        let req = match rx.recv_timeout(IDLE_EXIT) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                let mut g = slot.lock();
                if let Ok(r) = rx.try_recv() {
                    drop(g);
                    r
                } else {
                    *g = None;
                    return;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if st.uia.is_none() {
            st.uia = Uia::create();
        }
        match req {
            Req::Snapshot(reply) => {
                let state = take_snapshot(&mut st, &rects);
                let _ = reply.send(state);
            }
            Req::Invoke(key, reply) => {
                let r = match st.elements.get(&key) {
                    // SAFETY: COM on the owning thread; bounded by the UIA timeouts.
                    Some(e) => unsafe {
                        e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                            .and_then(|p| p.Invoke())
                            .map_err(|_| "This icon can't be opened from here".to_string())
                    },
                    None => Err("This icon is no longer in the tray".into()),
                };
                let _ = reply.send(r);
            }
            Req::Bounds(key, reply) => {
                // SAFETY: COM on the owning thread.
                let r = st.elements.get(&key).and_then(|e| unsafe { e.CurrentBoundingRectangle() }.ok());
                if let Some(r) = r {
                    rects.lock().insert(key, r);
                }
                let _ = reply.send(r);
            }
            Req::Probe(reply) => {
                let mut rows = Vec::new();
                if let (Some(uia), Some(tray)) = (&st.uia, find_tray()) {
                    for (b, _) in uia.buttons(tray) {
                        rows.push(ProbeRow {
                            root: b.root,
                            control_type: UIA_ButtonControlTypeId.0,
                            matched: is_tray_button(&b),
                            class_name: b.class_name,
                            automation_id: b.automation_id,
                            rect: b.rect,
                        });
                    }
                }
                let _ = reply.send(rows);
            }
        }
        busy.store(false, Ordering::Release);
    }
}

fn take_snapshot(st: &mut WorkerState, rects: &Mutex<HashMap<u64, RECT>>) -> TrayState {
    let Some(tray) = find_tray() else {
        return TrayState::Unavailable;
    };
    let live = st.uia.as_ref().map(|u| u.buttons(tray)).unwrap_or_default();
    let region = notify_region(tray);
    let buttons: Vec<UiaButton> = live.iter().map(|(b, _)| b.clone()).collect();
    let selected = select_buttons(&buttons, region.as_ref());
    let chosen: Vec<UiaButton> = selected.into_iter()
        .filter(|b| !b.name.trim().eq_ignore_ascii_case("Snow"))
        .cloned().collect();
    let records = parse_notify_icon_settings(&read_notify_icon_settings(&mut st.icon_bytes));
    let mut items = join(&chosen, &records);
    let uia_count = items.len();

    // Supplement with live-running overflow apps from `NotifyIconSettings` (visible even while
    // Windows' overflow chevron flyout is closed).
    // When the overflow island is populated, its live list supersedes cached
    // notification records. Mixing the two creates duplicate and retired icons.
    if !chosen.iter().any(|b| b.root == TrayRoot::Overflow) {
        let census = crate::census::Census::capture();
        let running: HashSet<String> = census.procs().iter().map(|p| p.name.to_lowercase()).collect();
        append_running_overflow(&mut items, &records, &running);
    }

    if items.is_empty() {
        st.elements.clear();
        return TrayState::Unavailable;
    }
    // Full decode with the `image` crate (cached per content); undecodable icons are dropped.
    for it in &mut items {
        if let Some(png) = it.icon_png.take() {
            let h = fnv(&[&png]);
            let ok = *st.decoded.entry(h).or_insert_with(|| decodes(&png));
            it.icon_png = ok.then_some(png);
        }
    }
    st.elements.clear();
    let mut r = rects.lock();
    r.clear();
    for (item, b) in items[..uia_count].iter().zip(&chosen) {
        if let Some((_, e)) = live.iter().find(|(lb, _)| lb == b) {
            st.elements.insert(item.key, e.clone());
        }
        r.insert(item.key, b.rect);
    }
    TrayState::Live(items)
}

fn decodes(png: &[u8]) -> bool {
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .is_ok_and(|img| (1..=MAX_ICON_EDGE).contains(&img.width()) && (1..=MAX_ICON_EDGE).contains(&img.height()))
}

/// Owned registry key, closed on drop.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by RegOpenKeyExW and closed once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open_key(parent: HKEY, sub: PCWSTR) -> Option<Key> {
    let mut h = HKEY::default();
    // SAFETY: read-only open; the handle is closed by `Key`.
    (unsafe { RegOpenKeyExW(parent, sub, None, KEY_READ, &mut h) } == ERROR_SUCCESS).then_some(Key(h))
}

/// Reads `HKCU\Control Panel\NotifyIconSettings\*` (read-only).
fn read_notify_icon_settings(icon_bytes: &mut HashMap<(Box<str>, u32), Arc<[u8]>>) -> Vec<RegEntry> {
    let Some(root) = open_key(HKEY_CURRENT_USER, w!(r"Control Panel\NotifyIconSettings")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut live_icons = HashMap::new();
    for index in 0..MAX_RECORDS {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: `name` holds `len` UTF-16 units.
        let rc = unsafe { RegEnumKeyExW(root.0, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
        if rc != ERROR_SUCCESS {
            break;
        }
        let key_name: Box<str> = String::from_utf16_lossy(&name[..len as usize]).into();
        let mut z = name[..len as usize].to_vec();
        z.push(0);
        let Some(sub) = open_key(root.0, PCWSTR(z.as_ptr())) else { continue };
        let mut values = Vec::new();
        for v in ["ExecutablePath", "InitialTooltip"] {
            if let Some(s) = reg_string(&sub, v) {
                values.push((v.into(), RegValue::Str(s.into())));
            }
        }
        for v in ["IsPromoted", "UID"] {
            if let Some(d) = reg_dword(&sub, v) {
                values.push((v.into(), RegValue::Dword(d)));
            }
        }
        if let Some(size) = reg_size(&sub, w!("IconSnapshot"), RRF_RT_REG_BINARY).filter(|&s| s as usize <= MAX_ICON_BYTES) {
            let ck = (key_name.clone(), size);
            let bytes = icon_bytes.get(&ck).cloned().or_else(|| reg_binary(&sub, size).map(Arc::from));
            if let Some(b) = bytes {
                live_icons.insert(ck, b.clone());
                values.push(("IconSnapshot".into(), RegValue::Binary(b)));
            }
        }
        out.push(RegEntry { key: key_name, values });
    }
    // Keep only icons still present.
    *icon_bytes = live_icons;
    out
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn reg_size(key: &Key, value: PCWSTR, flags: windows::Win32::System::Registry::REG_ROUTINE_FLAGS) -> Option<u32> {
    let mut size = 0u32;
    // SAFETY: size-only query.
    (unsafe { RegGetValueW(key.0, PCWSTR::null(), value, flags, None, None, Some(&mut size)) } == ERROR_SUCCESS)
        .then_some(size)
}

fn reg_string(key: &Key, value: &str) -> Option<String> {
    let v = wide_z(value);
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let size = reg_size(key, PCWSTR(v.as_ptr()), flags).filter(|&s| s >= 2 && s <= 8192)?;
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` provides `bytes` writable bytes.
    let rc = unsafe {
        RegGetValueW(key.0, PCWSTR::null(), PCWSTR(v.as_ptr()), flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let units = &buf[..(bytes as usize / 2).min(buf.len())];
    let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    Some(String::from_utf16_lossy(&units[..end]))
}

fn reg_dword(key: &Key, value: &str) -> Option<u32> {
    let v = wide_z(value);
    let mut d = 0u32;
    let mut size = 4u32;
    // SAFETY: 4-byte out-buffer.
    let rc = unsafe {
        RegGetValueW(key.0, PCWSTR::null(), PCWSTR(v.as_ptr()), RRF_RT_REG_DWORD, None, Some(std::ptr::from_mut(&mut d).cast()), Some(&mut size))
    };
    (rc == ERROR_SUCCESS).then_some(d)
}

fn reg_binary(key: &Key, size: u32) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; size as usize];
    let mut bytes = size;
    // SAFETY: `buf` provides `bytes` writable bytes.
    let rc = unsafe {
        RegGetValueW(key.0, PCWSTR::null(), w!("IconSnapshot"), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    (rc == ERROR_SUCCESS && bytes as usize <= buf.len()).then(|| {
        buf.truncate(bytes as usize);
        buf
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: r, bottom: b }
    }

    fn btn(root: TrayRoot, name: &str, class: &str, aid: &str, r: RECT) -> UiaButton {
        UiaButton { root, name: name.into(), class_name: class.into(), automation_id: aid.into(), rect: r, invokable: true }
    }

    fn tray_btn(name: &str) -> UiaButton {
        btn(TrayRoot::Taskbar, name, "SystemTray.NormalButton", "NotifyItemIcon", rect(1700, 1040, 1730, 1070))
    }

    /// Minimal valid 1x1 RGBA PNG.
    fn png_1x1() -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn entry(key: &str, values: Vec<(&str, RegValue)>) -> RegEntry {
        RegEntry { key: key.into(), values: values.into_iter().map(|(n, v)| (n.into(), v)).collect() }
    }

    #[test]
    fn selectors_are_data_unverified_and_non_empty() {
        assert!(!TRAY_SELECTORS.is_empty());
        for s in TRAY_SELECTORS {
            assert!(!s.verified, "TRAY_SELECTORS stay UNVERIFIED until Probe T");
            assert!(!s.class_names.is_empty() || !s.automation_id_prefixes.is_empty());
        }
        assert!(TRAY_SELECTORS.iter().any(|s| s.root == TrayRoot::Taskbar));
        assert!(TRAY_SELECTORS.iter().any(|s| s.root == TrayRoot::Overflow));
        let empty = TraySelector { root: TrayRoot::Taskbar, class_names: &[], automation_id_prefixes: &[], verified: false };
        assert!(!empty.matches(TrayRoot::Taskbar, "x", "y"));
    }

    #[test]
    fn selector_matching_on_synthetic_tree() {
        let region = rect(1600, 1032, 1900, 1080);
        let tree = vec![
            btn(TrayRoot::Taskbar, "Start", "ToggleButton", "StartButton", rect(0, 1032, 48, 1080)),
            tray_btn("Sync client"),
            btn(TrayRoot::Taskbar, "Network", "SystemTray.OmniButtonLeft", "", rect(1750, 1040, 1800, 1070)),
            btn(TrayRoot::Taskbar, "", "SystemTray.NormalButton", "NotifyItemIcon", rect(1740, 1040, 1750, 1070)),
            // Matches the selector but sits outside the notification region.
            btn(TrayRoot::Taskbar, "Stray", "SystemTray.NormalButton", "NotifyItemIcon", rect(10, 10, 40, 40)),
            btn(TrayRoot::Overflow, "Chat app", "SystemTray.NormalButton", "NotifyItemIcon2", rect(0, 0, 0, 0)),
            btn(TrayRoot::Overflow, "Other", "Button", "SomethingElse", rect(0, 0, 10, 10)),
        ];
        let names: Vec<&str> = select_buttons(&tree, Some(&region)).iter().map(|b| &*b.name).collect();
        assert_eq!(names, ["Sync client", "Chat app"]);
        // Hidden tray: empty region rect, geometry is not checked.
        let hidden: Vec<&str> = select_buttons(&tree, Some(&RECT::default())).iter().map(|b| &*b.name).collect();
        assert_eq!(hidden, ["Sync client", "Stray", "Chat app"]);
        assert!(rect_in_region(&RECT::default(), Some(&region)));
        assert!(rect_in_region(&rect(1, 1, 2, 2), None));
    }

    #[test]
    fn parser_handles_malformed_oversize_and_missing_values() {
        let png: Arc<[u8]> = png_1x1().into();
        let mut huge = png_1x1();
        huge.resize(MAX_ICON_BYTES + 1, 0);
        let mut wide = png_1x1();
        wide[16..20].copy_from_slice(&4096u32.to_be_bytes());
        let entries = vec![
            entry(
                "1",
                vec![
                    ("ExecutablePath", RegValue::Str(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Vendor\App\App.exe".into())),
                    ("InitialTooltip", RegValue::Str(" App \0".into())),
                    ("IconSnapshot", RegValue::Binary(png.clone())),
                    ("IsPromoted", RegValue::Dword(1)),
                    ("UID", RegValue::Dword(7)),
                ],
            ),
            entry("2", vec![("InitialTooltip", RegValue::Str("No exe".into()))]),
            entry("3", vec![("ExecutablePath", RegValue::Str("   ".into()))]),
            entry(
                "4",
                vec![
                    ("ExecutablePath", RegValue::Str(r"C:\Tools\tool.exe".into())),
                    ("IconSnapshot", RegValue::Binary(huge.into())),
                    ("IsPromoted", RegValue::Str("1".into())),
                    ("UID", RegValue::Str("x".into())),
                ],
            ),
            entry("5", vec![("ExecutablePath", RegValue::Str("a.exe".into())), ("IconSnapshot", RegValue::Binary(Arc::from(&b"not a png"[..])))]),
            entry("6", vec![("ExecutablePath", RegValue::Str("b.exe".into())), ("IconSnapshot", RegValue::Binary(wide.into()))]),
            entry("7", vec![("ExecutablePath", RegValue::Dword(3))]),
        ];
        let recs = parse_notify_icon_settings(&entries);
        assert_eq!(recs.len(), 4);
        let a = &recs[0];
        assert_eq!((&*a.key, a.tooltip.as_deref(), a.promoted, a.uid), ("1", Some("App"), true, Some(7)));
        assert_eq!(a.icon_png.as_deref(), Some(&*png));
        let t = &recs[1];
        assert_eq!((t.tooltip.as_deref(), t.icon_png.is_none(), t.promoted, t.uid), (None, true, false, None));
        assert!(recs[2].icon_png.is_none() && recs[3].icon_png.is_none());
        assert!(decodes(&png) && !decodes(b"\x89PNG\r\n\x1a\nbroken"));
        assert!(parse_notify_icon_settings(&[]).is_empty());
    }

    #[test]
    fn exe_names() {
        assert_eq!(exe_basename(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Vendor\App.exe"), "App.exe");
        assert_eq!(exe_basename("{F38BF404-1D43-42F2-9305-67DE0B28FC23}explorer.exe"), "explorer.exe");
        assert_eq!(exe_basename("C:/x/y.exe"), "y.exe");
        assert_eq!(exe_stem(r"C:\Program Files\Some App\SomeApp.EXE"), "someapp");
    }

    fn rec(key: &str, exe: &str, tooltip: Option<&str>, uid: u32) -> NotifyIconRecord {
        NotifyIconRecord {
            key: key.into(),
            exe_path: exe.into(),
            tooltip: tooltip.map(Into::into),
            icon_png: Some(Arc::from(&[key.as_bytes()[0]][..])),
            promoted: false,
            uid: Some(uid),
        }
    }

    #[test]
    fn join_by_tooltip_then_exe_then_none() {
        let buttons = vec![tray_btn("Backup - up to date"), tray_btn("Mediaplayer"), tray_btn("Mystery")];
        let records = vec![
            rec("a", r"C:\x\mediaplayer.exe", Some("Player"), 1),
            rec("b", r"C:\y\backup.exe", Some("Backup - up to date"), 2),
            rec("c", r"C:\z\registryonly.exe", Some("Gone"), 3),
        ];
        let items = join(&buttons, &records);
        assert_eq!(items.len(), 3);
        assert_eq!((&*items[0].name, items[0].exe.as_deref()), ("Backup - up to date", Some("backup.exe")));
        assert_eq!(items[0].icon_png.as_deref(), Some(&b"b"[..]));
        assert_eq!(items[1].exe.as_deref(), Some("mediaplayer.exe"));
        assert!(!items[1].promoted, "registry promoted flag wins when matched");
        assert_eq!((&*items[2].name, items[2].exe.is_none(), items[2].icon_png.is_none()), ("Mystery", true, true));
        assert!(items[2].promoted, "unmatched taskbar items count as promoted");
        let keys: std::collections::HashSet<u64> = items.iter().map(|i| i.key).collect();
        assert_eq!(keys.len(), 3);
        // Stable across calls.
        assert_eq!(join(&buttons, &records), items);
        assert!(join(&[], &records).is_empty());
    }

    #[test]
    fn join_uses_each_record_once_and_keys_stay_unique() {
        let buttons = vec![tray_btn("Same"), tray_btn("Same")];
        let records = vec![rec("a", "same.exe", Some("Same"), 1)];
        let items = join(&buttons, &records);
        assert_eq!(items[0].exe.as_deref(), Some("same.exe"));
        assert!(items[1].exe.is_none());
        assert_ne!(items[0].key, items[1].key);
        let twins = join(&[tray_btn("Twin"), tray_btn("Twin")], &[]);
        assert_ne!(twins[0].key, twins[1].key);
    }

    /// A worker whose thread never answers.
    fn silent_worker() -> (TrayWorker, Receiver<Req>) {
        let (tx, rx) = mpsc::sync_channel(4);
        (
            TrayWorker {
                tx: Arc::new(Mutex::new(Some(tx))),
                auto_spawn: false,
                busy: Arc::new(AtomicBool::new(false)),
                rects: Arc::default(),
            },
            rx,
        )
    }

    #[test]
    fn timeout_and_busy_read_unavailable() {
        let (w, rx) = silent_worker();
        let fake_tray = || Some(HWND(1 as *mut _));
        let t0 = std::time::Instant::now();
        assert_eq!(snapshot_inner(fake_tray, &w, Duration::from_millis(50)), TrayState::Unavailable);
        assert!(t0.elapsed() >= Duration::from_millis(50) && t0.elapsed() < Duration::from_secs(2));
        assert!(matches!(rx.try_recv(), Ok(Req::Snapshot(_))));
        // Still busy: answers at once, nothing queued.
        let t1 = std::time::Instant::now();
        assert_eq!(snapshot_inner(fake_tray, &w, Duration::from_secs(5)), TrayState::Unavailable);
        assert!(t1.elapsed() < Duration::from_secs(1));
        assert!(rx.try_recv().is_err());
        assert!(w.invoke(1).is_err());
        w.rects.lock().insert(9, rect(1, 2, 3, 4));
        assert_eq!(w.bounds(9), Some(rect(1, 2, 3, 4)));
    }

    #[test]
    fn null_tray_window_reads_unavailable_without_contacting_the_worker() {
        let (w, rx) = silent_worker();
        assert_eq!(snapshot_inner(|| None, &w, TIMEOUT), TrayState::Unavailable);
        assert!(rx.try_recv().is_err());
        assert!(!w.busy.load(Ordering::Acquire));
    }

    #[test]
    fn dead_worker_reads_unavailable() {
        let (w, rx) = silent_worker();
        drop(rx);
        assert_eq!(snapshot_inner(|| Some(HWND(1 as *mut _)), &w, TIMEOUT), TrayState::Unavailable);
        assert!(!w.busy.load(Ordering::Acquire), "a failed send clears busy");
    }

    #[test]
    fn append_running_overflow_adds_live_unmatched_and_skips_noise() {
        let mut items = vec![TrayItem {
            key: 1,
            name: "Discord".into(),
            exe: Some("Discord.exe".into()),
            icon_png: None,
            promoted: true,
            invokable: true,
        }];
        let records = vec![
            rec("a", r"C:\Apps\Discord.exe", Some("Discord"), 1),
            rec("b", r"C:\Apps\Steam.exe", Some("Steam\nLogged in"), 2),
            rec("c", r"C:\Apps\Closed.exe", Some("Closed"), 3),
            rec("d", r"C:\Windows\explorer.exe", Some("Explorer"), 4),
        ];
        let running: HashSet<String> = ["discord.exe", "steam.exe", "explorer.exe"].into_iter().map(str::to_string).collect();
        append_running_overflow(&mut items, &records, &running);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].exe.as_deref(), Some("Steam.exe"));
        items[1].exe = None;
        append_running_overflow(&mut items,&records,&running);
        assert_eq!(items.len(),2,"a live tooltip without a registry match must not be duplicated");
        assert_eq!(&*items[1].name, "Steam");
        assert!(!items[1].invokable);
    }

    #[test]
    fn real_worker_answers_within_budget() {
        // On a desktop without Explorer this is `Unavailable`; with one, `Live` or `Unavailable`.
        let t0 = std::time::Instant::now();
        let _ = snapshot();
        assert!(t0.elapsed() < Duration::from_secs(3));
    }

    #[test]
    #[ignore = "live tray: set AETHER_LIVE_TRAY=1 and run with --ignored on a desktop with Explorer"]
    fn live_tray_snapshot() {
        if std::env::var("AETHER_LIVE_TRAY").as_deref() != Ok("1") {
            return;
        }
        let w = TrayWorker::spawn().unwrap();
        // First call creates UIA; allow a cold start.
        let state = w.snapshot(Duration::from_secs(5));
        let rows = w.probe(Duration::from_secs(5));
        assert!(!rows.is_empty(), "Probe T saw no buttons");
        if let TrayState::Live(items) = state {
            assert!(!items.is_empty());
            for it in &items {
                assert!(!it.name.is_empty());
                let _ = w.bounds(it.key);
            }
        }
    }
}
