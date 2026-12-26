//! Display brightness over WMI (internal panels) and DDC/CI (external monitors).
//!
//! All I/O runs on one private MTA worker: WMI `root\WMI` `WmiMonitorBrightness` /
//! `WmiMonitorBrightnessMethods` for panels, dxva2 `GetPhysicalMonitorsFromHMONITOR` +
//! `Get/SetMonitorBrightness` for external monitors. `GetMonitorCapabilities` is never called
//! (it blocks for 1-2 s). Writes are coalesced to <= 5 Hz per display, and nothing touches a
//! display while a game has focus ([`set_game_focus`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use aether_types::{BrightnessBackend, DisplayBrightness, OsdKind, OsdMsg};
use parking_lot::Mutex;
use windows::core::{w, Interface, BOOL, BSTR, HRESULT, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Devices::Display::{
    GetVCPFeatureAndVCPFeatureReply, SetVCPFeature, DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR,
};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE,
};

/// Minimum spacing between two writes to the same display (5 Hz).
const WRITE_INTERVAL: Duration = Duration::from_millis(200);
/// How long a caller waits for the worker to list displays.
const LIST_TIMEOUT: Duration = Duration::from_secs(4);
/// Idle duration after which the brightness worker exits and releases its WMI/COM resources.
const WORKER_IDLE_EXIT: Duration = Duration::from_secs(30);
/// Maximum queued brightness requests (coalesced inside the worker).
const WORKER_QUEUE_CAP: usize = 64;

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

static GAME_FOCUS: AtomicBool = AtomicBool::new(false);

/// While `true`, [`list`] serves the last result and [`set`] refuses: no DDC/WMI traffic in games.
pub fn set_game_focus(active: bool) {
    GAME_FOCUS.store(active, Ordering::Relaxed);
}

enum Req {
    List(Sender<Vec<DisplayBrightness>>),
    Set(Box<str>, u8),
}

fn worker_slot() -> &'static Mutex<Option<SyncSender<Req>>> {
    static W: OnceLock<Mutex<Option<SyncSender<Req>>>> = OnceLock::new();
    W.get_or_init(|| Mutex::new(None))
}

fn send_req(req: Req) -> bool {
    let mut slot = worker_slot().lock();
    let req = match slot.as_ref() {
        Some(tx) => match tx.try_send(req) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Full(_)) => return false,
            Err(mpsc::TrySendError::Disconnected(r)) => {
                *slot = None;
                r
            }
        },
        None => req,
    };
    let (tx, rx) = mpsc::sync_channel(WORKER_QUEUE_CAP);
    if tx.try_send(req).is_err() {
        return false;
    }
    let ok = std::thread::Builder::new()
        .name("aether-brightness".into())
        .stack_size(512 * 1024)
        .spawn(move || run(rx))
        .is_ok();
    if ok {
        *slot = Some(tx);
    }
    ok
}

/// Last successful listing (served during games and used to validate keys).
fn last() -> &'static Mutex<Vec<DisplayBrightness>> {
    static L: OnceLock<Mutex<Vec<DisplayBrightness>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

/// Every display whose brightness can be read and set.
pub fn list() -> Vec<DisplayBrightness> {
    if GAME_FOCUS.load(Ordering::Relaxed) {
        return last().lock().clone();
    }
    list_for_controls()
}

/// An explicit Control Center visit may query monitors even with a game in front.
pub fn list_for_controls() -> Vec<DisplayBrightness> {
    let (tx, rx) = mpsc::channel();
    if !send_req(Req::List(tx)) {
        return Vec::new();
    }
    match rx.recv_timeout(LIST_TIMEOUT) {
        Ok(v) => {
            *last().lock() = v.clone();
            v
        }
        Err(_) => last().lock().clone(),
    }
}

/// Sets `monitor_key` (from [`list`]) to `pct` (`0..=100`, clamped). Writes are coalesced, so
/// `Ok` means "queued"; a slider drag ends at its final value.
pub fn set(monitor_key: &str, pct: u8) -> Result<(), String> {
    if GAME_FOCUS.load(Ordering::Relaxed) {
        return Err("Brightness is paused while a game is in focus".into());
    }
    set_from_controls(monitor_key, pct)
}

/// Apply a deliberate slider release even if focus returned to a game.
pub fn set_from_controls(monitor_key: &str, pct: u8) -> Result<(), String> {
    if last().lock().is_empty() {
        let _ = list_for_controls();
    }
    if !last().lock().iter().any(|d| &*d.monitor_key == monitor_key) {
        return Err("This display doesn't support brightness control".into());
    }
    let pct = pct.min(100);
    if let Some(d) = last().lock().iter_mut().find(|d| &*d.monitor_key == monitor_key) {
        d.pct = pct;
    }
    let sent = send_req(Req::Set(monitor_key.into(), pct));
    sent.then_some(()).ok_or_else(|| "Brightness control isn't available".into())
}

/// Per-display write coalescing: the newest target wins, at most one write per interval.
#[derive(Default)]
struct Coalescer {
    pending: HashMap<Box<str>, u8>,
    last_write: HashMap<Box<str>, Instant>,
}

impl Coalescer {
    fn queue(&mut self, key: Box<str>, pct: u8) {
        self.pending.insert(key, pct);
    }

    /// Writes due at `now`, and the soonest time the next pending write becomes due.
    fn due(&mut self, now: Instant) -> (Vec<(Box<str>, u8)>, Option<Instant>) {
        let mut out = Vec::new();
        let mut next: Option<Instant> = None;
        let keys: Vec<Box<str>> = self.pending.keys().cloned().collect();
        for k in keys {
            let at = self.last_write.get(&k).map_or(now, |t| *t + WRITE_INTERVAL);
            if at <= now {
                if let Some(v) = self.pending.remove(&k) {
                    self.last_write.insert(k.clone(), now);
                    out.push((k, v));
                }
            } else {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        }
        (out, next)
    }
}

fn run(rx: Receiver<Req>) {
    let _mta = Mta::enter();
    let mut wmi: Option<Wmi> = None;
    let mut ddc_range: HashMap<Box<str>, (u32, u32)> = HashMap::new();
    let mut co = Coalescer::default();
    let mut deadline: Option<Instant> = None;
    loop {
        let msg = match deadline {
            Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())),
            None => match rx.recv_timeout(WORKER_IDLE_EXIT) {
                Ok(m) => Ok(m),
                Err(RecvTimeoutError::Timeout) => {
                    let mut slot = worker_slot().lock();
                    if let Ok(m) = rx.try_recv() {
                        drop(slot);
                        Ok(m)
                    } else {
                        *slot = None;
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            },
        };
        match msg {
            Ok(Req::List(reply)) => {
                if wmi.is_none() {
                    wmi = Wmi::connect();
                }
                let mut v = wmi.as_ref().map(Wmi::list).unwrap_or_default();
                ddc_range.clear();
                for (d, range) in ddc_list() {
                    ddc_range.insert(d.monitor_key.clone(), range);
                    v.push(d);
                }
                let _ = reply.send(v);
            }
            Ok(Req::Set(key, pct)) => co.queue(key, pct),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let (writes, next) = co.due(Instant::now());
        for (key, pct) in writes {
            if let Some(name) = key.strip_prefix("wmi:") {
                if wmi.is_none() {
                    wmi = Wmi::connect();
                }
                if let Some(w) = &wmi {
                    note_own_write();
                    w.set(name, pct);
                }
            } else if let Some(&(lo, hi)) = ddc_range.get(&key) {
                ddc_set(&key, lo, hi, pct);
            }
        }
        deadline = next;
    }
}

// ---------------------------------------------------------------------------------------------
// Brightness events (internal panels; DDC/CI has no events)

/// Events this soon after one of our own WMI writes are reported as not external.
const OWN_WRITE_WINDOW_MS: u64 = 1500;
/// `Next` wait per loop turn, so a dropped [`WatchHandle`] ends the thread within this time.
const WATCH_POLL_MS: i32 = 500;

/// Milliseconds since `epoch()` of our last WMI brightness write (0 = never).
static LAST_OWN_WRITE: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    *E.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64 + 1
}

fn note_own_write() {
    LAST_OWN_WRITE.store(now_ms(), Ordering::Relaxed);
}

/// Whether an event at `now` follows our own write at `last` (`0` = never wrote).
fn is_external(last: u64, now: u64) -> bool {
    last == 0 || now.saturating_sub(last) > OWN_WRITE_WINDOW_MS
}

/// The `wparam` posted for a brightness event: a packed [`OsdMsg`] of kind `Brightness`.
pub fn event_wparam(pct: u8, external: bool) -> usize {
    OsdMsg { kind: OsdKind::Brightness, pct: pct.min(100), muted: false, external }.pack()
}

/// Live `WmiMonitorBrightnessEvent` subscription; the thread stops within 0.5 s after drop.
pub struct WatchHandle {
    stop: Arc<AtomicBool>,
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        // Never joins: the UI thread must not wait on WMI.
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Subscribes to panel brightness changes on a background MTA thread and posts
/// `msg(wparam = event_wparam(pct, external), lparam = 0)` to `hwnd` for each one (post-only).
/// `None` when this PC has no WMI-controllable panel (desktops) or WMI refuses.
pub fn watch(hwnd: HWND, msg: u32) -> Option<WatchHandle> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel::<bool>();
    let flag = stop.clone();
    let target = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("aether-brightness-watch".into())
        .spawn(move || watch_thread(target, msg, flag, ready_tx))
        .ok()?;
    match ready_rx.recv_timeout(LIST_TIMEOUT) {
        Ok(true) => Some(WatchHandle { stop }),
        _ => {
            stop.store(true, Ordering::Relaxed);
            None
        }
    }
}

fn watch_thread(hwnd: isize, msg: u32, stop: Arc<AtomicBool>, ready: Sender<bool>) {
    let _mta = Mta::enter();
    let Some(wmi) = Wmi::connect() else {
        let _ = ready.send(false);
        return;
    };
    // Desktops with no internal WMI backlight still accept the WQL subscription and would spin
    // every 500 ms holding WMI/COM handles forever. Bail out cleanly when no panel exists.
    if wmi.list().is_empty() {
        let _ = ready.send(false);
        return;
    }
    // SAFETY: COM on the owning thread.
    let events = unsafe {
        let flags = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
        wmi.svc.ExecNotificationQuery(
            &BSTR::from("WQL"),
            &BSTR::from("SELECT Brightness FROM WmiMonitorBrightnessEvent"),
            flags,
            None,
        )
    };
    let Ok(events) = events else {
        let _ = ready.send(false);
        return;
    };
    let _ = ready.send(true);
    while !stop.load(Ordering::Relaxed) {
        let mut row = [None];
        let mut n = 0u32;
        // SAFETY: COM on the owning thread; WBEM_S_TIMEDOUT is a success code with n == 0.
        let hr = unsafe { events.Next(WATCH_POLL_MS, &mut row, &mut n) };
        if hr.is_err() {
            return;
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Some(obj) = row[0].take().filter(|_| n == 1) else { continue };
        if GAME_FOCUS.load(Ordering::Relaxed) {
            continue;
        }
        let Some(pct) = get_prop(&obj, w!("Brightness")).and_then(Prop::as_u32) else { continue };
        let pct = pct.min(100) as u8;
        let external = is_external(LAST_OWN_WRITE.load(Ordering::Relaxed), now_ms());
        // SAFETY: posting to a window handle; a destroyed window only makes the post fail.
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(event_wparam(pct, external)), LPARAM(0));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// WMI (internal panels)

struct Wmi {
    svc: IWbemServices,
}

impl Wmi {
    fn connect() -> Option<Self> {
        // SAFETY: COM on this MTA worker.
        unsafe {
            let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
            let empty = BSTR::new();
            let svc =
                loc.ConnectServer(&BSTR::from(r"root\WMI"), &empty, &empty, &empty, 0, &empty, None).ok()?;
            let _ = CoSetProxyBlanket(
                &svc,
                10, // RPC_C_AUTHN_WINNT
                0,  // RPC_C_AUTHZ_NONE
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            );
            Some(Self { svc })
        }
    }

    fn query(&self, wql: &str) -> Vec<IWbemClassObject> {
        let mut out = Vec::new();
        // SAFETY: COM on the owning thread.
        unsafe {
            let flags = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
            let Ok(en): Result<IEnumWbemClassObject, _> =
                self.svc.ExecQuery(&BSTR::from("WQL"), &BSTR::from(wql), flags, None)
            else {
                return out;
            };
            loop {
                let mut row = [None];
                let mut n = 0u32;
                if en.Next(WBEM_INFINITE, &mut row, &mut n).is_err() || n == 0 {
                    break;
                }
                if let Some(obj) = row[0].take() {
                    out.push(obj);
                }
            }
        }
        out
    }

    fn list(&self) -> Vec<DisplayBrightness> {
        let rows = self.query("SELECT InstanceName, CurrentBrightness, Active FROM WmiMonitorBrightness");
        let multi = rows.len() > 1;
        rows.iter()
            .enumerate()
            .filter_map(|(i, o)| {
                if get_prop(o, w!("Active")).and_then(|p| p.as_u32()) == Some(0) {
                    return None;
                }
                let name = get_prop(o, w!("InstanceName"))?.into_string()?;
                let pct = get_prop(o, w!("CurrentBrightness"))?.as_u32()?.min(100) as u8;
                let label = if multi { format!("Built-in display {}", i + 1) } else { "Built-in display".into() };
                Some(DisplayBrightness {
                    monitor_key: format!("wmi:{name}").into(),
                    name: label.into(),
                    pct,
                    backend: BrightnessBackend::Wmi,
                })
            })
            .collect()
    }

    fn set(&self, instance: &str, pct: u8) -> bool {
        let Some(path) = self
            .query("SELECT InstanceName, __PATH FROM WmiMonitorBrightnessMethods")
            .iter()
            .find(|o| get_prop(o, w!("InstanceName")).and_then(Prop::into_string).as_deref() == Some(instance))
            .and_then(|o| get_prop(o, w!("__PATH")).and_then(Prop::into_string))
        else {
            return false;
        };
        // SAFETY: COM on the owning thread; VARIANTs are cleared after Put.
        unsafe {
            let mut class: Option<IWbemClassObject> = None;
            if self
                .svc
                .GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None)
                .is_err()
            {
                return false;
            }
            let Some(class) = class else { return false };
            let mut sig: Option<IWbemClassObject> = None;
            if class.GetMethod(w!("WmiSetBrightness"), 0, &mut sig, std::ptr::null_mut()).is_err() {
                return false;
            }
            let Some(inst) = sig.and_then(|s| s.SpawnInstance(0).ok()) else { return false };
            let ok = class_put(&inst, w!("Timeout"), &RawVariant::num(VT_I4, 0))
                && class_put(&inst, w!("Brightness"), &RawVariant::num(VT_UI1, u32::from(pct)));
            ok && self
                .svc
                .ExecMethod(&BSTR::from(path), &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &inst, None, None)
                .is_ok()
        }
    }
}

/// A read WMI property.
enum Prop {
    Str(String),
    Num(u32),
}

impl Prop {
    fn into_string(self) -> Option<String> {
        match self {
            Prop::Str(s) => Some(s),
            Prop::Num(_) => None,
        }
    }

    fn as_u32(self) -> Option<u32> {
        match self {
            Prop::Num(n) => Some(n),
            Prop::Str(_) => None,
        }
    }
}

// `IWbemClassObject::Get` / `Put` take a `VARIANT`, which the `windows` crate only exposes with
// `Win32_System_Ole`; this crate's feature set is frozen, so both are called through the stable COM
// vtable with a layout-identical 24-byte VARIANT.

const VT_I4: u16 = 3;
const VT_BOOL: u16 = 11;
const VT_BSTR: u16 = 8;
const VT_UI1: u16 = 17;
const VT_UI4: u16 = 19;

/// ABI-identical `VARIANT` (x64: 8-byte header + 16-byte union).
#[repr(C)]
#[derive(Default)]
struct RawVariant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    val: u64,
    extra: u64,
}

const _: () = assert!(std::mem::size_of::<RawVariant>() == 2 * std::mem::size_of::<usize>() + 8);

impl RawVariant {
    fn num(vt: u16, n: u32) -> Self {
        let val = if vt == VT_UI1 { u64::from(n.min(255)) } else { u64::from(n) };
        Self { vt, val, ..Default::default() }
    }
}

#[link(name = "oleaut32")]
unsafe extern "system" {
    fn VariantClear(v: *mut RawVariant) -> HRESULT;
}

/// Leading slots of `IWbemClassObject`'s vtable (IUnknown, GetQualifierSet, Get, Put).
#[repr(C)]
struct WbemObjectVtbl {
    _unknown: [usize; 3],
    _get_qualifier_set: usize,
    get: unsafe extern "system" fn(*mut core::ffi::c_void, PCWSTR, i32, *mut RawVariant, *mut i32, *mut i32) -> HRESULT,
    put: unsafe extern "system" fn(*mut core::ffi::c_void, PCWSTR, i32, *const RawVariant, i32) -> HRESULT,
}

fn vtbl(o: &IWbemClassObject) -> &WbemObjectVtbl {
    // SAFETY: every COM object starts with its vtable pointer; IWbemClassObject's first six slots
    // are fixed by the published ABI.
    unsafe { &**(o.as_raw() as *const *const WbemObjectVtbl) }
}

fn class_put(o: &IWbemClassObject, name: PCWSTR, v: &RawVariant) -> bool {
    // SAFETY: valid object, name and VARIANT; Put copies the value.
    unsafe { (vtbl(o).put)(o.as_raw(), name, 0, v, 0) }.is_ok()
}

fn get_prop(o: &IWbemClassObject, name: PCWSTR) -> Option<Prop> {
    let mut v = RawVariant::default();
    // SAFETY: VARIANT read by its tag, then cleared.
    unsafe {
        if (vtbl(o).get)(o.as_raw(), name, 0, &mut v, std::ptr::null_mut(), std::ptr::null_mut()).is_err() {
            return None;
        }
        let out = match v.vt {
            VT_BSTR if v.val != 0 => {
                let p = v.val as *const u16;
                let bytes = *(p as *const u32).sub(1) as usize;
                Some(Prop::Str(String::from_utf16_lossy(std::slice::from_raw_parts(p, bytes / 2))))
            }
            VT_UI1 => Some(Prop::Num((v.val & 0xFF) as u32)),
            VT_I4 => Some(Prop::Num((v.val as u32 as i32).max(0) as u32)),
            VT_UI4 => Some(Prop::Num(v.val as u32)),
            VT_BOOL => Some(Prop::Num(u32::from(v.val as u16 != 0))),
            _ => None,
        };
        let _ = VariantClear(&mut v);
        out
    }
}

// ---------------------------------------------------------------------------------------------
// DDC/CI (external monitors)

fn monitors() -> Vec<(HMONITOR, String)> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<HMONITOR>);
        v.push(m);
        BOOL(1)
    }
    let mut hs: Vec<HMONITOR> = Vec::new();
    // SAFETY: callback only pushes into `hs`, which outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&raw mut hs as isize));
    }
    hs.into_iter()
        .filter_map(|m| {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: cbSize set for the EX struct.
            unsafe { GetMonitorInfoW(m, &mut mi.monitorInfo).as_bool() }.then(|| {
                let end = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
                (m, String::from_utf16_lossy(&mi.szDevice[..end]))
            })
        })
        .collect()
}

/// Physical monitors of `m`, destroyed by the guard.
struct Physical(Vec<PHYSICAL_MONITOR>);

impl Physical {
    fn of(m: HMONITOR) -> Option<Self> {
        let mut n = 0u32;
        // SAFETY: count then fill a buffer of exactly that size.
        unsafe {
            GetNumberOfPhysicalMonitorsFromHMONITOR(m, &mut n).ok()?;
            if n == 0 || n > 16 {
                return None;
            }
            let mut v = vec![PHYSICAL_MONITOR::default(); n as usize];
            GetPhysicalMonitorsFromHMONITOR(m, &mut v).ok()?;
            Some(Self(v))
        }
    }
}

impl Drop for Physical {
    fn drop(&mut self) {
        // SAFETY: handles came from GetPhysicalMonitorsFromHMONITOR.
        unsafe {
            let _ = DestroyPhysicalMonitors(&self.0);
        }
    }
}

/// `\\.\DISPLAY2` -> `Display 2`.
fn display_label(device: &str) -> String {
    let n: String = device.chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
    if n.is_empty() {
        "Display".into()
    } else {
        format!("Display {n}")
    }
}

fn ddc_key(device: &str, index: usize) -> String {
    format!("ddc:{device}#{index}")
}

/// Converts a raw DDC value in `lo..=hi` to a percentage and back.
fn to_pct(raw: u32, lo: u32, hi: u32) -> u8 {
    if hi <= lo {
        return 0;
    }
    (((raw.clamp(lo, hi) - lo) * 100 + (hi - lo) / 2) / (hi - lo)) as u8
}

fn from_pct(pct: u8, lo: u32, hi: u32) -> u32 {
    lo + (u32::from(pct.min(100)) * hi.saturating_sub(lo) + 50) / 100
}

fn ddc_list() -> Vec<(DisplayBrightness, (u32, u32))> {
    let mut out = Vec::new();
    for (m, device) in monitors() {
        let Some(phys) = Physical::of(m) else { continue };
        let many = phys.0.len() > 1;
        for (i, p) in phys.0.iter().enumerate() {
            let (mut lo, mut cur, mut hi) = (0u32, 0u32, 0u32);
            // SAFETY: valid physical monitor handle; one DDC read, no capabilities query.
            let fallback = unsafe { GetMonitorBrightness(p.hPhysicalMonitor, &mut lo, &mut cur, &mut hi) } == 0 || hi <= lo;
            let mut key = ddc_key(&device, i);
            if fallback {
                // Some panels expose luminance only through the MCCS 0x10 control.
                lo = 0;
                // SAFETY: same live physical monitor, bounded output parameters.
                if unsafe { GetVCPFeatureAndVCPFeatureReply(p.hPhysicalMonitor, 0x10, None, &mut cur, Some(&mut hi)) } == 0
                    || hi == 0 || hi > 65535 || cur > hi { continue; }
                key.insert_str(0, "vcp:");
            }
            let base = display_label(&device);
            let name = if many { format!("{base} ({})", i + 1) } else { base };
            out.push((
                DisplayBrightness {
                    monitor_key: key.into(),
                    name: name.into(),
                    pct: to_pct(cur, lo, hi),
                    backend: BrightnessBackend::DdcCi,
                },
                (lo, hi),
            ));
        }
    }
    out
}

fn ddc_set(key: &str, lo: u32, hi: u32, pct: u8) -> bool {
    let fallback = key.starts_with("vcp:");
    let key = key.strip_prefix("vcp:").unwrap_or(key);
    let Some((device, idx)) = key.strip_prefix("ddc:").and_then(|k| k.rsplit_once('#')) else { return false };
    let Ok(idx) = idx.parse::<usize>() else { return false };
    let Some((m, _)) = monitors().into_iter().find(|(_, d)| d == device) else { return false };
    let Some(phys) = Physical::of(m) else { return false };
    let Some(p) = phys.0.get(idx) else { return false };
    // SAFETY: valid physical monitor handle.
    unsafe {
        let value = from_pct(pct, lo, hi);
        if fallback { SetVCPFeature(p.hPhysicalMonitor, 0x10, value) != 0 }
        else { SetMonitorBrightness(p.hPhysicalMonitor, value) != 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pct_mapping_round_trips() {
        assert_eq!(to_pct(50, 0, 100), 50);
        assert_eq!(to_pct(0, 10, 10), 0);
        assert_eq!(to_pct(255, 0, 255), 100);
        assert_eq!(from_pct(100, 0, 255), 255);
        assert_eq!(from_pct(0, 20, 80), 20);
        assert_eq!(from_pct(150, 0, 100), 100);
        assert_eq!(display_label(r"\\.\DISPLAY12"), "Display 12");
        assert_eq!(ddc_key(r"\\.\DISPLAY1", 0), r"ddc:\\.\DISPLAY1#0");
    }

    #[test]
    fn coalescer_keeps_latest_and_limits_rate() {
        let t0 = Instant::now();
        let mut c = Coalescer::default();
        c.queue("a".into(), 10);
        c.queue("a".into(), 30);
        let (w, next) = c.due(t0);
        assert_eq!(w, vec![("a".into(), 30)]);
        assert!(next.is_none());
        c.queue("a".into(), 40);
        c.queue("a".into(), 45);
        let (w, next) = c.due(t0 + Duration::from_millis(50));
        assert!(w.is_empty());
        assert_eq!(next, Some(t0 + WRITE_INTERVAL));
        let (w, _) = c.due(t0 + WRITE_INTERVAL);
        assert_eq!(w, vec![("a".into(), 45)]);
    }

    #[test]
    fn brightness_events_pack_and_classify() {
        let m = OsdMsg::unpack(event_wparam(150, true)).unwrap();
        assert_eq!((m.kind, m.pct, m.muted, m.external), (OsdKind::Brightness, 100, false, true));
        assert!(is_external(0, 10));
        assert!(!is_external(1000, 1000 + OWN_WRITE_WINDOW_MS));
        assert!(is_external(1000, 1001 + OWN_WRITE_WINDOW_MS));
    }

    #[test]
    fn watch_without_panel_or_window_is_clean() {
        // Desktops (and the CI harness) have no panel event class: `None`. With a panel, the
        // handle drops without blocking.
        if let Some(h) = watch(HWND::default(), 0x8000 + 77) {
            drop(h);
        }
    }

    #[test]
    fn unknown_keys_and_games_refuse() {
        assert!(set("nope", 150).is_err());
        set_game_focus(true);
        assert!(set("nope", 10).unwrap_err().contains("game"));
        set_game_focus(false);
    }
}
