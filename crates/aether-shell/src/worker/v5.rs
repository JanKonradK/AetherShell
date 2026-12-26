//! Control Center sampler, commands, tray UIA watch, and foreground tracking.

use super::*;

// ---- v5: Control Center sampler, commands and foreground identity ---------------------------

/// Mixer refresh while the Control Center is open (no meters there).
pub(super) const CC_AUDIO_EVERY: Duration = Duration::from_millis(500);
/// Control Center refresh while it is open.
pub(super) const CC_OPEN_EVERY: Duration = Duration::from_secs(2);
/// Battery / quiet / link refresh for the bar's status cluster while the Control Center is closed.
pub(super) const CC_IDLE_EVERY: Duration = Duration::from_secs(30);

/// `aether-v5` lane state: live listeners and sampling deadlines.
pub struct V5 {
    /// WLAN notification subscription (connect, disconnect, signal, scan done); `None` without
    /// WLAN service.
    _wifi: Option<aether_connectivity::wifi::WifiWatcher>,
    /// Radios, link, battery and Windows quiet are re-read at this deadline.
    pub(super) status_at: Instant,
    /// Brightness is listed once per Control Center opening (and after a write fails).
    pub(super) brightness_due: bool,
    /// v5.1 (`desktop.replace_osd`): external volume / mute changes post `WM_APP_VOLUME_EXT`.
    volume: Option<aether_audio::VolumeWatcher>,
    /// v5.1 (`desktop.replace_osd`): WMI panel brightness events post `WM_APP_OSD`.
    brightness: Option<aether_system::brightness::WatchHandle>,
    /// The OSD watchers were attempted for the current `replace_osd` state (no retry storm).
    pub(super) osd_tried: bool,
}

pub(super) fn new_v5(_s: &Arc<Shared>) -> V5 {
    // Lazy: do not spawn WinRT SMTC or WLAN watcher threads at idle boot; started on Control Center / Sound open.
    V5 { _wifi: None, status_at: Instant::now(), brightness_due: false, volume: None, brightness: None, osd_tried: false }
}

/// Publishes `f(detail)` and wakes the open Control Center on change.
pub(super) fn update_detail(s: &Shared, f: impl FnOnce(&mut CcDetail)) {
    let mut d = s.cc_detail.lock().as_ref().clone();
    f(&mut d);
    if publish(&s.cc_detail, d) {
        s.notify_cc();
    }
}

/// Re-reads the visible networks; `scan_done` ends the "Searching…" state.
pub(super) fn load_wifi(s: &Shared, scan_done: bool) {
    let (state, networks) = aether_connectivity::wifi::networks();
    update_detail(s, |d| {
        d.wifi_state = state;
        d.networks = networks;
        d.wifi_loaded = true;
        if scan_done {
            d.wifi_scanning = false;
        }
    });
}

/// Starts a Wi-Fi scan; the result arrives through the watcher's scan callback.
pub(super) fn start_wifi_scan(s: &Shared) -> Result<(), String> {
    let r = aether_connectivity::wifi::scan();
    update_detail(s, |d| d.wifi_scanning = r.is_ok());
    r
}

/// Re-lists paired Bluetooth devices off the lane (WinRT may take up to 4 s).
pub(super) fn load_bt(s: &Arc<Shared>) {
    spawn("aether-bt", s, |s| {
        let _com = Com::new(COINIT_MULTITHREADED);
        let devices = aether_connectivity::bluetooth::paired();
        update_detail(&s, |d| {
            d.bt = devices;
            d.bt_loaded = true;
        });
    });
}

pub(super) fn load_power(s: &Shared) {
    let (plans, mode) = (aether_system::power::plans(), aether_system::power::power_mode());
    update_detail(s, |d| {
        d.plans = plans;
        d.power_mode = mode;
    });
}

/// Loads what `page` shows (only while the Control Center is open).
pub(super) fn load_page(s: &Arc<Shared>, page: CcPage) {
    match page {
        CcPage::WiFi => {
            load_wifi(s, false);
            let _ = start_wifi_scan(s);
        }
        CcPage::Bluetooth => load_bt(s),
        CcPage::Display => update_detail(s, |d| d.ethernet = aether_connectivity::ethernet::details()),
        CcPage::Power => load_power(s),
        CcPage::Sound => {
            s.audio_lane.send(|_, _| None);
        }
        CcPage::Main => {}
    }
}

/// Starts or drops the external volume / brightness watchers to follow `desktop.replace_osd`.
/// Both are event-driven (0 CPU between changes) and only post to the bar window.
pub(super) fn sync_osd_watchers(v: &mut V5, s: &Shared) {
    let raw = s.bar_hwnd.load(Ordering::Acquire);
    let want = raw != 0 && s.config.lock().desktop.replace_osd;
    if !want {
        if v.osd_tried {
            v.volume = None;
            v.brightness = None;
            v.osd_tried = false;
        }
        return;
    }
    if v.osd_tried {
        return;
    }
    v.osd_tried = true;
    let bar = HWND(raw as *mut _);
    v.volume = aether_audio::VolumeWatcher::start(bar, WM_APP_VOLUME_EXT);
    v.brightness = aether_system::brightness::watch(bar, WM_APP_OSD);
}

/// Publishes `f(snapshot)` (plus the network summaries) and wakes the bar / Control Center on change.
pub(super) fn refresh_control(s: &Shared, f: impl FnOnce(&mut ControlCenterSnapshot)) {
    let mut cc = s.control.lock().as_ref().clone();
    f(&mut cc);
    let (vpn, ls) = (s.vpn.lock().clone(), s.localsend.lock().clone());
    cc = cc.with_network(&vpn, &ls);
    cc.aether_quiet = s.aether_quiet();
    if publish(&s.control, cc) {
        s.post(WM_APP_NET);
        s.notify_cc();
        if s.sound_is_open() {
            s.notify_pop(POP_DATA_SOUND);
        }
    }
}

pub(super) fn ensure_v5_watchers(v: &mut V5, s: &Arc<Shared>) {
    static SMTC_WIRED: AtomicBool = AtomicBool::new(false);
    if !SMTC_WIRED.swap(true, Ordering::AcqRel) {
        let weak = Arc::downgrade(s);
        aether_audio::smtc::set_listener(move || {
            if let Some(s) = weak.upgrade() {
                s.v5_lane.send(|_, s| {
                    refresh_control(s, |cc| cc.now_playing = aether_audio::smtc::now_playing());
                    None
                });
            }
        });
    }
    if v._wifi.is_none() {
        let (weak, weak_scan) = (Arc::downgrade(s), Arc::downgrade(s));
        v._wifi = aether_connectivity::wifi::WifiWatcher::start_with_scans(
            move || {
                if let Some(s) = weak.upgrade() {
                    s.v5_lane.send(|v, s| {
                        v.status_at = Instant::now();
                        if s.cc_is_open() && s.cc_page() == CcPage::WiFi {
                            load_wifi(s, false);
                        }
                        None
                    });
                }
            },
            move || {
                if let Some(s) = weak_scan.upgrade() {
                    s.v5_lane.send(|_, s| {
                        load_wifi(s, true);
                        s.post(WM_APP_NET);
                        None
                    });
                }
            },
        );
    }
}

/// Event-driven sampler: idle it re-reads cheap state every 30 s; open it refreshes every 2 s and
/// lists brightness once. Only an open Control Center may request DDC/WMI during gameplay.
pub(super) fn v5_tick(v: &mut V5, s: &Arc<Shared>) -> Option<Duration> {
    sync_osd_watchers(v, s);
    let open = s.cc_is_open();
    if open || s.sound_is_open() {
        ensure_v5_watchers(v, s);
    }
    let now = Instant::now();
    let status = now >= v.status_at;
    let brightness = open && std::mem::take(&mut v.brightness_due);
    if status {
        v.status_at = now + if open { CC_OPEN_EVERY } else { CC_IDLE_EVERY };
    }
    if status || brightness {
        refresh_control(s, |cc| {
            if status {
                cc.windows_quiet = aether_system::notify_state::windows_quiet();
                cc.battery = aether_system::notify_state::battery();
                cc.ethernet_connected = aether_connectivity::wifi::ethernet_connected();
                cc.wifi = aether_connectivity::wifi::wifi_tile();
                // The Bluetooth radio query goes through WinRT: only while Control Center is open.
                if open {
                    cc.bluetooth = aether_connectivity::radios::radio_tile(RadioKind::Bluetooth);
                    cc.now_playing = aether_audio::smtc::now_playing();
                }
            }
            if brightness {
                cc.displays = aether_system::brightness::list_for_controls();
            }
        });
    }
    let until = v.status_at.saturating_duration_since(Instant::now());
    if open || v.osd_tried || bar_needs_v5(&s.config.lock()) {
        Some(until.max(Duration::from_millis(50)))
    } else {
        None
    }
}

pub(super) fn run_control(v: &mut V5, s: &Arc<Shared>, cmd: ControlCommand) -> Option<Outcome> {
    let result = match cmd {
        ControlCommand::SetRadio(kind, on) => {
            let r = aether_connectivity::radios::set_radio(kind, on);
            v.status_at = Instant::now();
            r
        }
        ControlCommand::SetBrightness { monitor_key, pct } => {
            let r = aether_system::brightness::set_from_controls(&monitor_key, pct);
            if r.is_ok() { refresh_control(s, |cc| {
                if let Some(d) = cc.displays.iter_mut().find(|d| d.monitor_key == monitor_key) {
                    d.pct = pct.min(100);
                }
            }); }
            if r.is_err() {
                v.brightness_due = true;
            }
            r
        }
        ControlCommand::Media(cmd) => aether_audio::smtc::send(cmd),
        ControlCommand::SetAetherQuiet(on) => {
            s.set_aether_quiet(on);
            Ok(())
        }
        ControlCommand::ToggleVpn(id) => {
            crate::app::toggle_vpn(id, false);
            Ok(())
        }
        ControlCommand::OpenUri(uri) => {
            crate::app::open_target(uri.to_string());
            Ok(())
        }
        ControlCommand::WifiScan => start_wifi_scan(s),
        ControlCommand::WifiConnect { ssid, key } => {
            update_detail(s, |d| d.wifi_connecting = Some(ssid.clone()));
            // The key lives only in this `SecretString` (wiped on drop below); errors never echo it.
            let r = aether_connectivity::wifi::connect(&ssid, key.as_ref());
            drop(key);
            update_detail(s, |d| d.wifi_connecting = None);
            load_wifi(s, false);
            v.status_at = Instant::now();
            r
        }
        ControlCommand::WifiDisconnect => {
            let r = aether_connectivity::wifi::disconnect();
            load_wifi(s, false);
            v.status_at = Instant::now();
            r
        }
        ControlCommand::WifiForget(ssid) => {
            let r = aether_connectivity::wifi::forget(&ssid);
            load_wifi(s, false);
            r
        }
        ControlCommand::BtConnect(id) | ControlCommand::BtDisconnect(id) if s.cc_detail.lock().bt_busy.is_some() => {
            let _ = id;
            Err("Bluetooth is busy".to_string())
        }
        ControlCommand::BtConnect(id) => {
            run_bt(s, id, true);
            Ok(())
        }
        ControlCommand::BtDisconnect(id) => {
            run_bt(s, id, false);
            Ok(())
        }
        ControlCommand::SetPowerPlan(guid) => {
            let r = aether_system::power::set_plan(guid);
            load_power(s);
            r
        }
        ControlCommand::SetPowerMode(mode) => {
            let r = aether_system::power::set_power_mode(mode);
            load_power(s);
            r
        }
        // Routed to the audio lane by `Shared::control_command`; kept for direct lane callers.
        ControlCommand::SetDefaultInput(id) => AudioMixer::new().set_default_input(&id),
        ControlCommand::InputVolume(pct) => AudioMixer::new().set_device_volume("", aether_types::AudioFlow::Capture, pct),
        ControlCommand::InputMute(want) => {
            let muted = s.mixer.lock().inputs.iter().find(|d| d.is_default).map(|d| d.muted);
            if muted == Some(want) {
                Ok(())
            } else {
                AudioMixer::new().toggle_device_mute("", aether_types::AudioFlow::Capture).map(drop)
            }
        }
    };
    result.err().map(|e| Outcome { result: Err(e), loud: false })
}

/// Bluetooth audio connect / disconnect on its own thread (KS IOCTL + WinRT re-list).
fn run_bt(s: &Arc<Shared>, id: Box<str>, connect: bool) {
    update_detail(s, |d| d.bt_busy = Some(id.clone()));
    spawn("aether-bt", s, move |s| {
        let _com = Com::new(COINIT_MULTITHREADED);
        let r = if connect {
            aether_connectivity::bluetooth::connect_audio(&id)
        } else {
            aether_connectivity::bluetooth::disconnect_audio(&id)
        };
        let devices = aether_connectivity::bluetooth::paired();
        update_detail(&s, |d| {
            d.bt_busy = None;
            d.bt = devices;
            d.bt_loaded = true;
        });
        // Audio endpoints appear / vanish with the connection.
        s.audio_lane.send(|_, _| None);
        if let Err(e) = r {
            s.finish(Outcome { result: Err(e), loud: false });
        }
    });
}

// ---- v5.1: tray UIA watch (Background apps) -----------------------------------------------

/// Debounce between an Explorer tray event and the UIA re-read.
const TRAY_DEBOUNCE_MS: u32 = 500;
const EVENT_OBJECT_REORDER: u32 = 0x8004;
const EVENT_OBJECT_NAMECHANGE: u32 = 0x800C;

thread_local! {
    /// `aether-tray` state: shared handle and the armed debounce timer id (0 = none).
    static TRAY_CTX: std::cell::RefCell<Option<(Arc<Shared>, usize)>> = const { std::cell::RefCell::new(None) };
}

/// Reads the tray through UIA (<= 500 ms) and publishes it on change. Names and tooltips stay in
/// memory only: never logged, never persisted.
pub(super) fn publish_tray(s: &Shared) {
    let state = aether_system::tray_icons::snapshot();
    let changed = {
        let mut slot = s.tray.lock();
        let same = slot.as_deref() == Some(&state);
        if !same {
            *slot = Some(Arc::new(state));
        }
        !same
    };
    if changed {
        s.notify_pop(POP_DATA_TRAY);
        s.post(WM_APP_TRAY_STATE);
    }
}

/// `aether-tray`: out-of-context `EVENT_OBJECT_NAMECHANGE` / `REORDER` hooks on Explorer's
/// process, debounced into one UIA snapshot. Runs only while [`Shared::set_tray_wanted`] holds.
pub(super) fn start_tray_watch(shared: &Arc<Shared>) {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, FindWindowW, GetMessageW, GetWindowThreadProcessId, KillTimer, MSG, WM_TIMER,
    };
    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    spawn("aether-tray", shared, |s| {
        // SAFETY: plain thread id query.
        let tid = unsafe { GetCurrentThreadId() };
        s.tray_tid.store(tid, Ordering::SeqCst);
        // Paired with `set_tray_wanted`: either it sees our id or we see `wanted == false`.
        if !s.tray_wanted.load(Ordering::SeqCst) {
            let _ = s.tray_tid.compare_exchange(tid, 0, Ordering::SeqCst, Ordering::SeqCst);
            return;
        }
        publish_tray(&s);
        let mut pid = 0u32;
        // SAFETY: read-only window lookups.
        unsafe {
            if let Ok(tray) = FindWindowW(windows::core::w!("Shell_TrayWnd"), None) {
                GetWindowThreadProcessId(tray, Some(&mut pid));
            }
        }
        TRAY_CTX.with(|c| *c.borrow_mut() = Some((s.clone(), 0)));
        // No Explorer (isolated desktop): nothing to hook; the snapshot above said Unavailable.
        let hooks: Vec<_> = if pid == 0 {
            Vec::new()
        } else {
            [EVENT_OBJECT_REORDER, EVENT_OBJECT_NAMECHANGE]
                .into_iter()
                // SAFETY: out-of-context hooks serviced by this thread's message loop.
                .map(|ev| unsafe { SetWinEventHook(ev, ev, None, Some(tray_event), pid, 0, WINEVENT_OUTOFCONTEXT) })
                .filter(|h| !h.is_invalid())
                .collect()
        };
        let mut msg = MSG::default();
        // SAFETY: standard message loop; WM_QUIT from `set_tray_wanted(false)` ends it.
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
                    let armed = TRAY_CTX.with(|c| c.borrow_mut().as_mut().map(|(_, t)| std::mem::take(t))).unwrap_or(0);
                    if armed != 0 && msg.wParam.0 == armed {
                        let _ = KillTimer(None, armed);
                        if s.tray_wanted.load(Ordering::SeqCst) {
                            publish_tray(&s);
                        }
                    }
                    continue;
                }
                DispatchMessageW(&msg);
            }
            for h in hooks {
                let _ = UnhookWinEvent(h);
            }
            let armed = TRAY_CTX.with(|c| c.borrow_mut().take().map_or(0, |(_, t)| t));
            if armed != 0 {
                let _ = KillTimer(None, armed);
            }
        }
        let _ = s.tray_tid.compare_exchange(tid, 0, Ordering::SeqCst, Ordering::SeqCst);
        // Re-wanted while we were shutting down: start over.
        if s.tray_wanted.load(Ordering::SeqCst) && s.tray_tid.load(Ordering::SeqCst) == 0 {
            start_tray_watch(&s);
        }
    });
}

unsafe extern "system" fn tray_event(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    use windows::Win32::UI::WindowsAndMessaging::SetTimer;
    TRAY_CTX.with(|c| {
        if let Some((_, armed)) = c.borrow_mut().as_mut() {
            if *armed == 0 {
                // SAFETY: thread timer on this hook thread (delivered to its message loop).
                *armed = unsafe { SetTimer(None, 0, TRAY_DEBOUNCE_MS, None) };
            }
        }
    });
}

thread_local! {
    /// Shared state seen by the foreground hook on the `aether-fg` thread.
    static FG_SHARED: std::cell::RefCell<Option<Arc<Shared>>> = const { std::cell::RefCell::new(None) };
}

/// `aether-fg`: an out-of-context `EVENT_SYSTEM_FOREGROUND` hook (0 CPU between switches) that
/// resolves the foreground app's display name. Games are named without opening their process.
pub(super) fn start_foreground_watch(shared: &Arc<Shared>) {
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetForegroundWindow, GetMessageW, MSG};
    const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
    spawn("aether-fg", shared, |s| {
        let _com = Com::new(COINIT_APARTMENTTHREADED);
        FG_SHARED.with(|f| *f.borrow_mut() = Some(s.clone()));
        // SAFETY: out-of-context hook serviced by this thread's message loop below.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(fg_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        // SAFETY: simple query.
        resolve_foreground(&s, unsafe { GetForegroundWindow() }.0 as isize);
        let mut msg = MSG::default();
        // SAFETY: standard message loop for the hook; ends with the process.
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            if !hook.is_invalid() {
                let _ = UnhookWinEvent(hook);
            }
        }
    });
}

unsafe extern "system" fn fg_event(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // OBJID_WINDOW only.
    if id_object != 0 {
        return;
    }
    let s = FG_SHARED.with(|f| f.borrow().clone());
    if let Some(s) = s {
        resolve_foreground(&s, hwnd.0 as isize);
    }
}

/// Game executables known to the shell: configured plus discovered.
fn game_exes(s: &Shared) -> Vec<String> {
    let mut exes = s.config.lock().game_executables.clone();
    exes.extend(s.game_state.lock().discovered.iter().map(|g| g.exe_name.clone()));
    exes
}

thread_local! {
    /// Per-app throttle for foreground-activation Most Used tracking (once per 120 s per app).
    static FG_USE_LAST: std::cell::RefCell<std::collections::HashMap<String, Instant>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn resolve_foreground(s: &Shared, hwnd: isize) {
    let app = aether_system::app_identity::foreground_app(hwnd, &game_exes(s)).map(Arc::new);
    // Our own windows and the desktop keep the last app.
    let Some(app) = app else { return };
    let mut slot = s.foreground.lock();
    let same = slot.as_ref().is_some_and(|old| old.pid == app.pid && old.display_name == app.display_name);
    if !same {
        let ident = if !app.exe.trim().is_empty() {
            app.exe.to_string()
        } else {
            app.display_name.to_string()
        };
        *slot = Some(app);
        drop(slot);
        // Throttled usage tracking so everyday app usage feeds Most Used Apps.
        let key = ident.to_ascii_lowercase();
        if !key.is_empty() {
            let now = Instant::now();
            let should_record = FG_USE_LAST.with(|m| {
                let mut map = m.borrow_mut();
                if map.len() > 256 {
                    map.retain(|_, t| now.saturating_duration_since(*t) < Duration::from_secs(300));
                }
                match map.get(&key) {
                    Some(last) if now.saturating_duration_since(*last) < Duration::from_secs(120) => false,
                    _ => {
                        map.insert(key, now);
                        true
                    }
                }
            });
            if should_record {
                s.record_app_use(ident, 1);
            }
        }
        s.post(WM_APP_METRICS);
        // A newly focused game is detected now rather than at the idle census deadline.
        s.census_now.store(true, Ordering::Release);
        s.kick_fast();
    }
}
