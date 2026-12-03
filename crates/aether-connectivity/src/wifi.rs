//! Wi-Fi and Ethernet link state for the Control Center (Native Wifi `WlanQueryInterface`), plus
//! the network list, connect / disconnect / forget for the Wi-Fi drill-down page.
//!
//! Every read degrades silently: a stopped WLAN service or a PC without a Wi-Fi adapter reads
//! as "no Wi-Fi tile" (`None`), never as an error.
//!
//! Keys: a Wi-Fi key only ever lives in a [`SecretString`] and in the profile XML buffer built by
//! [`profile_xml`], which is wiped (volatile writes) when dropped. Neither is logged or printed.

use std::sync::atomic::{compiler_fence, Ordering};
use std::sync::Arc;

use aether_types::{RadioKind, RadioState, RadioTile, SecretString, WifiListState, WifiNetwork, WifiSecurity};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
use windows::Win32::NetworkManagement::WiFi::{
    dot11_BSS_type_infrastructure, wlan_connection_mode_profile, wlan_intf_opcode_current_connection,
    wlan_intf_opcode_radio_state, wlan_interface_state_connected, wlan_notification_acm_connection_complete,
    wlan_notification_acm_disconnected, wlan_notification_acm_interface_arrival,
    wlan_notification_acm_interface_removal, wlan_notification_acm_scan_complete, wlan_notification_acm_scan_fail,
    wlan_notification_msm_radio_state_change, wlan_notification_msm_signal_quality_change, WlanCloseHandle,
    WlanConnect, WlanDeleteProfile, WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory, WlanGetAvailableNetworkList,
    WlanOpenHandle, WlanQueryInterface, WlanRegisterNotification, WlanScan, WlanSetProfile, L2_NOTIFICATION_DATA,
    WLAN_AVAILABLE_NETWORK_CONNECTED, WLAN_AVAILABLE_NETWORK_HAS_PROFILE, WLAN_AVAILABLE_NETWORK_LIST,
    WLAN_CONNECTION_ATTRIBUTES, WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST, WLAN_NOTIFICATION_SOURCE_ACM,
    WLAN_NOTIFICATION_SOURCE_MSM, WLAN_NOTIFICATION_SOURCE_NONE, WLAN_RADIO_STATE,
};

/// `WlanOpenHandle` client version for Vista+.
const WLAN_CLIENT_V2: u32 = 2;
/// `dot11_radio_state_on`.
const DOT11_RADIO_ON: i32 = 1;

/// Owned WLAN client handle.
struct Client(HANDLE);

impl Client {
    fn open() -> Option<Self> {
        let (mut ver, mut h) = (0u32, HANDLE::default());
        // SAFETY: out-pointers; closed in Drop.
        let rc = unsafe { WlanOpenHandle(WLAN_CLIENT_V2, None, &mut ver, &mut h) };
        (rc == 0 && !h.is_invalid()).then_some(Self(h))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: handle from WlanOpenHandle.
        unsafe {
            let _ = WlanCloseHandle(self.0, None);
        }
    }
}

/// WLAN-allocated memory, freed on drop.
struct WlanMem<T>(*mut T);

impl<T> Drop for WlanMem<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer came from a Wlan* allocation.
            unsafe { WlanFreeMemory(self.0 as *const _) };
        }
    }
}

/// What one Wi-Fi interface reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WlanStatus {
    radio_on: bool,
    ssid: Option<String>,
    signal: Option<u8>,
}

fn query_first_interface() -> Option<WlanStatus> {
    let client = Client::open()?;
    // SAFETY: list and query buffers are WLAN allocations freed by `WlanMem`; reads stay inside
    // `dwNumberOfItems` and the returned data sizes.
    unsafe {
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(client.0, None, &mut list) != 0 || list.is_null() {
            return None;
        }
        let list = WlanMem(list);
        let n = (*list.0).dwNumberOfItems as usize;
        if n == 0 {
            return None;
        }
        let items = std::slice::from_raw_parts((*list.0).InterfaceInfo.as_ptr(), n);
        // Prefer a connected interface, else the first one.
        let info = items.iter().find(|i| i.isState == wlan_interface_state_connected).unwrap_or(&items[0]);
        let guid = info.InterfaceGuid;

        let mut status = WlanStatus { radio_on: true, ..Default::default() };
        let (mut size, mut data) = (0u32, std::ptr::null_mut());
        if WlanQueryInterface(client.0, &guid, wlan_intf_opcode_radio_state, None, &mut size, &mut data, None) == 0
            && !data.is_null()
        {
            let rs = WlanMem(data.cast::<WLAN_RADIO_STATE>());
            let radio = &*rs.0;
            let phys = (radio.dwNumberOfPhys as usize).min(radio.PhyRadioState.len());
            if phys > 0 {
                status.radio_on = radio.PhyRadioState[..phys].iter().any(|p| {
                    p.dot11SoftwareRadioState.0 == DOT11_RADIO_ON && p.dot11HardwareRadioState.0 == DOT11_RADIO_ON
                });
            }
        }
        if info.isState == wlan_interface_state_connected {
            let (mut size, mut data) = (0u32, std::ptr::null_mut());
            if WlanQueryInterface(client.0, &guid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None)
                == 0
                && !data.is_null()
            {
                let conn = WlanMem(data.cast::<WLAN_CONNECTION_ATTRIBUTES>());
                let assoc = &(*conn.0).wlanAssociationAttributes;
                let len = (assoc.dot11Ssid.uSSIDLength as usize).min(assoc.dot11Ssid.ucSSID.len());
                status.ssid = decode_ssid(&assoc.dot11Ssid.ucSSID[..len]);
                status.signal = Some(assoc.wlanSignalQuality.min(100) as u8);
            }
        }
        Some(status)
    }
}

/// SSID bytes are usually UTF-8; hidden networks report zero length.
fn decode_ssid(raw: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(raw).trim_matches(char::from(0)).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn tile_from(status: &WlanStatus, can_toggle: bool) -> RadioTile {
    let connected = status.radio_on && status.ssid.is_some();
    RadioTile {
        kind: RadioKind::WiFi,
        state: if status.radio_on { RadioState::On } else { RadioState::Off },
        can_toggle,
        detail: if connected { status.ssid.clone().map(String::into_boxed_str) } else { None },
        signal: if connected { status.signal } else { None },
    }
}

/// Current Wi-Fi tile (state, SSID, signal), or `None` when the machine has no Wi-Fi adapter.
pub fn wifi_tile() -> Option<RadioTile> {
    let status = query_first_interface()?;
    Some(tile_from(&status, crate::radios::can_toggle()))
}

/// Whether any wired adapter is up with a gateway.
pub fn ethernet_connected() -> bool {
    crate::win::wired_link_up()
}

/// Tile shown while the first query is still running.
pub fn placeholder() -> RadioTile {
    RadioTile::unavailable(RadioKind::WiFi)
}

/// Callbacks behind a [`WifiWatcher`].
struct Callbacks {
    change: Arc<dyn Fn() + Send + Sync>,
    scan_done: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Live `WlanRegisterNotification` subscription: calls `on_change` (from a WLAN worker thread)
/// on connect, disconnect, adapter arrival/removal, radio switch and signal change, and the
/// optional scan callback when a [`scan`] completes or fails. Unregisters on drop.
pub struct WifiWatcher {
    client: Client,
    ctx: *mut Callbacks,
}

// SAFETY: the handle is thread-agnostic and the context is only freed after unregistering.
unsafe impl Send for WifiWatcher {}

impl WifiWatcher {
    /// `None` when the WLAN service is stopped or refuses the subscription.
    pub fn start(on_change: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        Self::register(Callbacks { change: Arc::new(on_change), scan_done: None })
    }

    /// Like [`WifiWatcher::start`], plus `on_scan_done` after each scan (success or failure).
    pub fn start_with_scans(
        on_change: impl Fn() + Send + Sync + 'static,
        on_scan_done: impl Fn() + Send + Sync + 'static,
    ) -> Option<Self> {
        Self::register(Callbacks { change: Arc::new(on_change), scan_done: Some(Arc::new(on_scan_done)) })
    }

    fn register(cbs: Callbacks) -> Option<Self> {
        let client = Client::open()?;
        let ctx: *mut Callbacks = Box::into_raw(Box::new(cbs));
        // SAFETY: `ctx` stays valid until Drop unregisters (which waits for in-flight callbacks).
        let rc = unsafe {
            WlanRegisterNotification(
                client.0,
                WLAN_NOTIFICATION_SOURCE_ACM | WLAN_NOTIFICATION_SOURCE_MSM,
                true,
                Some(on_wlan_notification),
                Some(ctx as *const _),
                None,
                None,
            )
        };
        if rc != 0 {
            // SAFETY: never handed to WLAN.
            drop(unsafe { Box::from_raw(ctx) });
            return None;
        }
        Some(Self { client, ctx })
    }
}

impl Drop for WifiWatcher {
    fn drop(&mut self) {
        // SAFETY: unregistering blocks until running callbacks return; only then is `ctx` freed.
        unsafe {
            let _ = WlanRegisterNotification(self.client.0, WLAN_NOTIFICATION_SOURCE_NONE, true, None, None, None, None);
            drop(Box::from_raw(self.ctx));
        }
    }
}

/// Scan completion / failure codes.
fn is_scan_event(source: u32, code: u32) -> bool {
    source == WLAN_NOTIFICATION_SOURCE_ACM.0
        && [wlan_notification_acm_scan_complete.0, wlan_notification_acm_scan_fail.0].contains(&(code as i32))
}

/// Notification codes that change the tile.
fn is_relevant(source: u32, code: u32) -> bool {
    let code = code as i32;
    if source == WLAN_NOTIFICATION_SOURCE_ACM.0 {
        [
            wlan_notification_acm_connection_complete.0,
            wlan_notification_acm_disconnected.0,
            wlan_notification_acm_interface_arrival.0,
            wlan_notification_acm_interface_removal.0,
        ]
        .contains(&code)
    } else if source == WLAN_NOTIFICATION_SOURCE_MSM.0 {
        [wlan_notification_msm_radio_state_change.0, wlan_notification_msm_signal_quality_change.0].contains(&code)
    } else {
        false
    }
}

unsafe extern "system" fn on_wlan_notification(data: *mut L2_NOTIFICATION_DATA, ctx: *mut core::ffi::c_void) {
    if data.is_null() || ctx.is_null() {
        return;
    }
    let d = &*data;
    let cbs = &*(ctx as *const Callbacks);
    if is_relevant(d.NotificationSource.0, d.NotificationCode) {
        (cbs.change)();
    } else if is_scan_event(d.NotificationSource.0, d.NotificationCode) {
        if let Some(cb) = &cbs.scan_done {
            cb();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Network list, connect, disconnect, forget

/// One interface: its GUID and radio state.
#[derive(Debug, Clone, Copy)]
struct Iface {
    guid: GUID,
    radio_on: bool,
}

/// Interfaces, the connected one first.
fn interfaces(client: &Client) -> Vec<Iface> {
    let mut out = Vec::new();
    // SAFETY: WLAN allocations freed by `WlanMem`; reads stay inside `dwNumberOfItems`.
    unsafe {
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(client.0, None, &mut list) != 0 || list.is_null() {
            return out;
        }
        let list = WlanMem(list);
        let n = (*list.0).dwNumberOfItems as usize;
        let items = std::slice::from_raw_parts((*list.0).InterfaceInfo.as_ptr(), n);
        for info in items {
            let mut radio_on = true;
            let (mut size, mut data) = (0u32, std::ptr::null_mut());
            if WlanQueryInterface(client.0, &info.InterfaceGuid, wlan_intf_opcode_radio_state, None, &mut size, &mut data, None)
                == 0
                && !data.is_null()
            {
                let rs = WlanMem(data.cast::<WLAN_RADIO_STATE>());
                let radio = &*rs.0;
                let phys = (radio.dwNumberOfPhys as usize).min(radio.PhyRadioState.len());
                if phys > 0 {
                    radio_on = radio.PhyRadioState[..phys].iter().any(|p| {
                        p.dot11SoftwareRadioState.0 == DOT11_RADIO_ON && p.dot11HardwareRadioState.0 == DOT11_RADIO_ON
                    });
                }
            }
            let iface = Iface { guid: info.InterfaceGuid, radio_on };
            if info.isState == wlan_interface_state_connected {
                out.insert(0, iface);
            } else {
                out.push(iface);
            }
        }
    }
    out
}

/// One `WLAN_AVAILABLE_NETWORK` entry, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawNet {
    ssid: String,
    signal: u8,
    auth: i32,
    cipher: i32,
    flags: u32,
    profile: String,
}

/// `WlanGetAvailableNetworkList(0)`; `Err(code)` on failure (5 = location gate on 24H2+).
fn available(client: &Client, guid: &GUID) -> Result<Vec<RawNet>, u32> {
    // SAFETY: WLAN allocation freed by `WlanMem`; reads stay inside `dwNumberOfItems`.
    unsafe {
        let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
        let rc = WlanGetAvailableNetworkList(client.0, guid, 0, None, &mut list);
        if rc != 0 {
            return Err(rc);
        }
        if list.is_null() {
            return Ok(Vec::new());
        }
        let list = WlanMem(list);
        let n = (*list.0).dwNumberOfItems as usize;
        let items = std::slice::from_raw_parts((*list.0).Network.as_ptr(), n);
        Ok(items
            .iter()
            .filter(|n| n.dot11BssType == dot11_BSS_type_infrastructure)
            .filter_map(|n| {
                let len = (n.dot11Ssid.uSSIDLength as usize).min(n.dot11Ssid.ucSSID.len());
                Some(RawNet {
                    ssid: decode_ssid(&n.dot11Ssid.ucSSID[..len])?,
                    signal: n.wlanSignalQuality.min(100) as u8,
                    auth: n.dot11DefaultAuthAlgorithm.0,
                    cipher: n.dot11DefaultCipherAlgorithm.0,
                    flags: n.dwFlags,
                    profile: crate::win::from_wide(&n.strProfileName),
                })
            })
            .collect())
    }
}

/// `DOT11_AUTH_ALGORITHM` / `DOT11_CIPHER_ALGORITHM` -> what the Control Center can do.
fn security_of(auth: i32, cipher: i32) -> WifiSecurity {
    match auth {
        1 if cipher == 0 => WifiSecurity::Open,
        7 => WifiSecurity::Wpa2Psk,
        9 => WifiSecurity::Wpa3Sae,
        3 | 6 | 8 | 11 => WifiSecurity::Enterprise,
        // WEP, shared key, WPA1-PSK, OWE and unknown values.
        _ => WifiSecurity::Other,
    }
}

/// Dedupes by SSID (max signal, known/connected OR-ed, the first specific security wins) and
/// sorts connected first, then by signal, then known, then name.
fn merge_networks(raw: &[RawNet]) -> Vec<WifiNetwork> {
    let mut out: Vec<WifiNetwork> = Vec::new();
    for n in raw {
        let security = security_of(n.auth, n.cipher);
        let known = n.flags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0;
        let connected = n.flags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0;
        match out.iter_mut().find(|w| *w.ssid == *n.ssid) {
            Some(w) => {
                w.signal = w.signal.max(n.signal);
                w.known |= known;
                w.connected |= connected;
                if w.security == WifiSecurity::Other {
                    w.security = security;
                }
            }
            None => out.push(WifiNetwork { ssid: n.ssid.as_str().into(), signal: n.signal, security, known, connected }),
        }
    }
    out.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(b.signal.cmp(&a.signal))
            .then(b.known.cmp(&a.known))
            .then_with(|| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()))
    });
    out
}

/// List state from the query result: the 24H2+ location gate reports `ERROR_ACCESS_DENIED` or an
/// empty list while the radio is on.
fn classify_list(radio_on: bool, result: &Result<Vec<RawNet>, u32>) -> WifiListState {
    match result {
        _ if !radio_on => WifiListState::RadioOff,
        Err(code) if *code == ERROR_ACCESS_DENIED.0 => WifiListState::LocationDenied,
        Err(_) => WifiListState::Unavailable,
        Ok(v) if v.is_empty() => WifiListState::LocationDenied,
        Ok(_) => WifiListState::Ok,
    }
}

/// Asks every Wi-Fi interface to scan. Results arrive through
/// [`WifiWatcher::start_with_scans`]; call [`networks`] then.
pub fn scan() -> Result<(), String> {
    let client = Client::open().ok_or_else(|| "Wi-Fi isn't available".to_string())?;
    let ifaces = interfaces(&client);
    if ifaces.is_empty() {
        return Err("No Wi-Fi adapter".into());
    }
    let mut ok = false;
    for i in ifaces.iter().filter(|i| i.radio_on) {
        // SAFETY: valid client handle and interface GUID.
        ok |= unsafe { WlanScan(client.0, &i.guid, None, None, None) } == 0;
    }
    ok.then_some(()).ok_or_else(|| "Wi-Fi is off".into())
}

/// Visible networks and why the list may be empty.
pub fn networks() -> (WifiListState, Vec<WifiNetwork>) {
    let Some(client) = Client::open() else {
        return (WifiListState::Unavailable, Vec::new());
    };
    let Some(iface) = interfaces(&client).first().copied() else {
        return (WifiListState::Unavailable, Vec::new());
    };
    let result = if iface.radio_on { available(&client, &iface.guid) } else { Ok(Vec::new()) };
    let state = classify_list(iface.radio_on, &result);
    (state, result.map(|r| merge_networks(&r)).unwrap_or_default())
}

/// Connects to `ssid`: a saved profile when there is one and no key is given, else a new profile
/// (open, WPA2-Personal or WPA3-Personal) built by [`profile_xml`]. Enterprise networks are refused
/// (they are set up in Windows). The key is never logged; the XML buffer is wiped after use.
pub fn connect(ssid: &str, key: Option<&SecretString>) -> Result<(), String> {
    let client = Client::open().ok_or_else(|| "Wi-Fi isn't available".to_string())?;
    let iface = interfaces(&client).first().copied().ok_or_else(|| "No Wi-Fi adapter".to_string())?;
    if !iface.radio_on {
        return Err("Wi-Fi is off".into());
    }
    let raw = available(&client, &iface.guid).unwrap_or_default();
    let found = raw
        .iter()
        .filter(|n| n.ssid == ssid)
        .max_by_key(|n| (n.flags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0, n.signal));
    let security = found.map(|n| security_of(n.auth, n.cipher));
    let saved = found.map(|n| n.profile.as_str()).filter(|p| !p.is_empty());
    match (key, saved, security) {
        (None, Some(profile), _) => connect_profile(&client, &iface.guid, profile),
        (None, None, Some(WifiSecurity::Open)) => {
            let xml = profile_xml(ssid, WifiSecurity::Open, None)?;
            set_profile(&client, &iface.guid, &xml)?;
            drop(xml);
            connect_profile(&client, &iface.guid, ssid)
        }
        // Not listed (location gate or out of range): a saved profile is usually named after the SSID.
        (None, None, None) => connect_profile(&client, &iface.guid, ssid),
        (None, None, Some(_)) => Err("This network needs a password".into()),
        (Some(_), _, Some(WifiSecurity::Enterprise)) => Err("Set up this network in Windows Settings".into()),
        (Some(k), _, sec) => {
            let sec = sec.unwrap_or(WifiSecurity::Wpa2Psk);
            if !sec.needs_key() {
                return Err("AetherShell can't connect to this kind of network".into());
            }
            let xml = profile_xml(ssid, sec, Some(k))?;
            let set = set_profile(&client, &iface.guid, &xml);
            drop(xml); // wiped before connecting
            set?;
            connect_profile(&client, &iface.guid, ssid)
        }
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn connect_profile(client: &Client, guid: &GUID, profile: &str) -> Result<(), String> {
    let name = wide_z(profile);
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(name.as_ptr()),
        pDot11Ssid: std::ptr::null_mut(),
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_infrastructure,
        dwFlags: 0,
    };
    // SAFETY: `name` outlives the call; the parameters are fully initialised.
    let rc = unsafe { WlanConnect(client.0, guid, &params, None) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("Couldn't connect (error {rc})"))
    }
}

fn set_profile(client: &Client, guid: &GUID, xml: &ProfileXml) -> Result<(), String> {
    let mut reason = 0u32;
    // SAFETY: the XML buffer is NUL-terminated and outlives the call. Flags 0 = all-user profile
    // (the Windows UI default).
    let rc = unsafe { WlanSetProfile(client.0, guid, 0, xml.as_pcwstr(), PCWSTR::null(), true, None, &mut reason) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("Windows rejected the network settings (error {rc}, reason {reason})"))
    }
}

/// Disconnects the connected Wi-Fi interface.
pub fn disconnect() -> Result<(), String> {
    let client = Client::open().ok_or_else(|| "Wi-Fi isn't available".to_string())?;
    let iface = interfaces(&client).first().copied().ok_or_else(|| "No Wi-Fi adapter".to_string())?;
    // SAFETY: valid client handle and interface GUID.
    let rc = unsafe { WlanDisconnect(client.0, &iface.guid, None) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("Couldn't disconnect (error {rc})"))
    }
}

/// Deletes the saved profile for `ssid` (callers confirm first).
pub fn forget(ssid: &str) -> Result<(), String> {
    let client = Client::open().ok_or_else(|| "Wi-Fi isn't available".to_string())?;
    let iface = interfaces(&client).first().copied().ok_or_else(|| "No Wi-Fi adapter".to_string())?;
    let profile = available(&client, &iface.guid)
        .ok()
        .and_then(|v| v.into_iter().find(|n| n.ssid == ssid && !n.profile.is_empty()).map(|n| n.profile))
        .unwrap_or_else(|| ssid.to_string());
    let name = wide_z(&profile);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let rc = unsafe { WlanDeleteProfile(client.0, &iface.guid, PCWSTR(name.as_ptr()), None) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("Couldn't forget this network (error {rc})"))
    }
}

// ---------------------------------------------------------------------------------------------
// Profile XML (pure)

/// A NUL-terminated UTF-16 WLAN profile, wiped with volatile writes on drop. `Debug` redacts it.
pub struct ProfileXml(WipeBuf);

impl ProfileXml {
    /// The XML without its NUL terminator.
    pub fn as_utf16(&self) -> &[u16] {
        let v = &self.0 .0;
        &v[..v.len().saturating_sub(1)]
    }

    fn as_pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0 .0.as_ptr())
    }
}

impl std::fmt::Debug for ProfileXml {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProfileXml(<redacted>)")
    }
}

/// UTF-16 buffer that never leaves an unwiped copy behind: growth copies into a new allocation
/// and wipes the old one; drop wipes the whole capacity.
struct WipeBuf(Vec<u16>);

impl WipeBuf {
    fn with_capacity(n: usize) -> Self {
        Self(Vec::with_capacity(n))
    }

    fn reserve(&mut self, extra: usize) {
        let need = self.0.len() + extra;
        if need <= self.0.capacity() {
            return;
        }
        let mut next = Vec::with_capacity(need.max(self.0.capacity() * 2));
        next.extend_from_slice(&self.0);
        wipe_vec(&mut self.0);
        self.0 = next;
    }

    fn push(&mut self, u: u16) {
        self.reserve(1);
        self.0.push(u);
    }

    fn push_str(&mut self, s: &str) {
        for u in s.encode_utf16() {
            self.push(u);
        }
    }

    /// XML-escapes UTF-16 units (`& < > " '`).
    fn push_escaped(&mut self, units: impl IntoIterator<Item = u16>) {
        for u in units {
            match u {
                0x26 => self.push_str("&amp;"),
                0x3C => self.push_str("&lt;"),
                0x3E => self.push_str("&gt;"),
                0x22 => self.push_str("&quot;"),
                0x27 => self.push_str("&apos;"),
                _ => self.push(u),
            }
        }
    }
}

fn wipe_vec(v: &mut Vec<u16>) {
    let cap = v.capacity();
    let p = v.as_mut_ptr();
    for i in 0..cap {
        // SAFETY: `i < capacity`; writes zeros into owned (possibly uninitialised) capacity.
        unsafe { std::ptr::write_volatile(p.add(i), 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

impl Drop for WipeBuf {
    fn drop(&mut self) {
        wipe_vec(&mut self.0);
    }
}

/// Characters XML 1.0 can't carry (C0 controls except tab, LF, CR).
fn xml_safe(u: u16) -> bool {
    u >= 0x20 || u == 0x09 || u == 0x0A || u == 0x0D
}

/// `Ok(true)` = 64 hex digits (raw `networkKey`, WPA2 only), `Ok(false)` = ASCII passphrase.
fn check_key(sec: WifiSecurity, key: &[u16]) -> Result<bool, String> {
    let hex = key.len() == 64 && key.iter().all(|&u| u < 0x80 && (u as u8).is_ascii_hexdigit());
    if hex && sec == WifiSecurity::Wpa2Psk {
        return Ok(true);
    }
    if !(8..=63).contains(&key.len()) {
        return Err("The password must be 8 to 63 characters".into());
    }
    if !key.iter().all(|&u| (0x20..0x7F).contains(&u)) {
        return Err("The password can only use standard keyboard characters".into());
    }
    Ok(false)
}

/// Builds a WLAN profile for `ssid`. The SSID goes in `<hex>` (UTF-8 bytes) and in `<name>`
/// (escaped); the key (escaped) only for WPA2/WPA3-Personal. Open networks take no key;
/// enterprise and other networks are refused.
pub fn profile_xml(ssid: &str, sec: WifiSecurity, key: Option<&SecretString>) -> Result<ProfileXml, String> {
    if ssid.is_empty() || ssid.len() > 32 {
        return Err("The network name must be 1 to 32 bytes".into());
    }
    if !ssid.encode_utf16().all(xml_safe) {
        return Err("The network name has unsupported characters".into());
    }
    let (auth, enc) = match sec {
        WifiSecurity::Open => ("open", "none"),
        WifiSecurity::Wpa2Psk => ("WPA2PSK", "AES"),
        WifiSecurity::Wpa3Sae => ("WPA3SAE", "AES"),
        WifiSecurity::Enterprise | WifiSecurity::Other => {
            return Err("AetherShell can't set up this kind of network".into());
        }
    };
    let key_hex = match (sec.needs_key(), key) {
        (true, Some(k)) => Some(check_key(sec, k.as_utf16())?),
        (true, None) => return Err("This network needs a password".into()),
        (false, Some(_)) => return Err("Open networks don't take a password".into()),
        (false, None) => None,
    };
    let key_units = key.map_or(0, |k| k.len());
    let mut x = WipeBuf::with_capacity(720 + ssid.len() * 14 + key_units * 6);
    x.push_str("<?xml version=\"1.0\"?>\n<WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\n<name>");
    x.push_escaped(ssid.encode_utf16());
    x.push_str("</name>\n<SSIDConfig>\n<SSID>\n<hex>");
    for b in ssid.as_bytes() {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        x.push(u16::from(HEX[usize::from(b >> 4)]));
        x.push(u16::from(HEX[usize::from(b & 0xF)]));
    }
    x.push_str("</hex>\n<name>");
    x.push_escaped(ssid.encode_utf16());
    x.push_str("</name>\n</SSID>\n</SSIDConfig>\n<connectionType>ESS</connectionType>\n<connectionMode>auto</connectionMode>\n<MSM>\n<security>\n<authEncryption>\n<authentication>");
    x.push_str(auth);
    x.push_str("</authentication>\n<encryption>");
    x.push_str(enc);
    x.push_str("</encryption>\n<useOneX>false</useOneX>\n</authEncryption>\n");
    if let (Some(hex), Some(k)) = (key_hex, key) {
        x.push_str("<sharedKey>\n<keyType>");
        x.push_str(if hex { "networkKey" } else { "passPhrase" });
        x.push_str("</keyType>\n<protected>false</protected>\n<keyMaterial>");
        x.push_escaped(k.as_utf16().iter().copied());
        x.push_str("</keyMaterial>\n</sharedKey>\n");
    }
    x.push_str("</security>\n</MSM>\n</WLANProfile>");
    x.push(0);
    Ok(ProfileXml(x))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_is_not_toggleable() {
        let t = placeholder();
        assert_eq!((t.kind, t.state, t.can_toggle), (RadioKind::WiFi, RadioState::Unavailable, false));
    }

    #[test]
    fn tiles_show_ssid_only_when_connected() {
        let on = WlanStatus { radio_on: true, ssid: Some("Home".into()), signal: Some(77) };
        let t = tile_from(&on, true);
        assert_eq!((t.state, t.detail.as_deref(), t.signal, t.can_toggle), (RadioState::On, Some("Home"), Some(77), true));
        let off = WlanStatus { radio_on: false, ssid: Some("Home".into()), signal: Some(77) };
        let t = tile_from(&off, false);
        assert_eq!((t.state, t.detail, t.signal), (RadioState::Off, None, None));
        let idle = WlanStatus { radio_on: true, ssid: None, signal: None };
        assert_eq!(tile_from(&idle, true).state, RadioState::On);
        assert_eq!(decode_ssid(b"Cafe\0\0"), Some("Cafe".into()));
        assert_eq!(decode_ssid(b""), None);
    }

    #[test]
    fn notification_filter_and_live_reads_are_quiet() {
        assert!(is_relevant(WLAN_NOTIFICATION_SOURCE_ACM.0, 21));
        assert!(is_relevant(WLAN_NOTIFICATION_SOURCE_MSM.0, 8));
        assert!(!is_relevant(WLAN_NOTIFICATION_SOURCE_ACM.0, 7));
        assert!(!is_relevant(0, 21));
        assert!(is_scan_event(WLAN_NOTIFICATION_SOURCE_ACM.0, 7) && is_scan_event(WLAN_NOTIFICATION_SOURCE_ACM.0, 8));
        assert!(!is_scan_event(WLAN_NOTIFICATION_SOURCE_MSM.0, 7) && !is_scan_event(WLAN_NOTIFICATION_SOURCE_ACM.0, 21));
        let _ = wifi_tile();
        let _ = ethernet_connected();
        drop(WifiWatcher::start(|| {}));
        drop(WifiWatcher::start_with_scans(|| {}, || {}));
        // Read-only: never scans, connects, disconnects or forgets on the test machine.
        let (state, list) = networks();
        assert!(state == WifiListState::Ok || list.is_empty());
    }

    fn xml(ssid: &str, sec: WifiSecurity, key: Option<&str>) -> Result<String, String> {
        let k = key.map(SecretString::from_str);
        profile_xml(ssid, sec, k.as_ref()).map(|x| String::from_utf16(x.as_utf16()).unwrap())
    }

    #[test]
    fn profile_xml_escapes_and_hex_encodes() {
        let x = xml("Caf\u{e9} <&\"'>", WifiSecurity::Wpa2Psk, Some("p&ss<word>\"'")).unwrap();
        assert!(x.contains("<name>Caf\u{e9} &lt;&amp;&quot;&apos;&gt;</name>"));
        assert!(x.contains("<hex>436166C3A9203C2622273E</hex>"));
        assert!(x.contains("<keyMaterial>p&amp;ss&lt;word&gt;&quot;&apos;</keyMaterial>"));
        assert!(x.contains("<authentication>WPA2PSK</authentication>") && x.contains("<keyType>passPhrase</keyType>"));
        assert!(!x.contains("<&") && !x.contains("word>"));
        assert_eq!(x.matches("<name>").count(), 2);
        assert!(x.starts_with("<?xml version=\"1.0\"?>") && x.ends_with("</WLANProfile>"));
    }

    #[test]
    fn profile_xml_variants() {
        let open = xml("Lobby", WifiSecurity::Open, None).unwrap();
        assert!(open.contains("<authentication>open</authentication>") && open.contains("<encryption>none</encryption>"));
        assert!(!open.contains("sharedKey"));
        let sae = xml("Home", WifiSecurity::Wpa3Sae, Some("correct horse")).unwrap();
        assert!(sae.contains("<authentication>WPA3SAE</authentication>") && sae.contains("<encryption>AES</encryption>"));
        let hex = "0123456789abcdef".repeat(4);
        let raw = xml("Home", WifiSecurity::Wpa2Psk, Some(&hex)).unwrap();
        assert!(raw.contains("<keyType>networkKey</keyType>"));
        // A 64-hex WPA3 key is not a raw key and is too long as a passphrase.
        assert!(xml("Home", WifiSecurity::Wpa3Sae, Some(&hex)).is_err());
    }

    #[test]
    fn profile_xml_rejects_bad_input() {
        assert!(xml("", WifiSecurity::Open, None).is_err());
        assert!(xml(&"x".repeat(33), WifiSecurity::Open, None).is_err());
        assert!(xml("bad\u{1}name", WifiSecurity::Open, None).is_err());
        assert!(xml("Corp", WifiSecurity::Enterprise, Some("whatever1")).is_err());
        assert!(xml("Old", WifiSecurity::Other, None).is_err());
        assert!(xml("Home", WifiSecurity::Wpa2Psk, None).is_err());
        assert!(xml("Lobby", WifiSecurity::Open, Some("password1")).is_err());
        assert!(xml("Home", WifiSecurity::Wpa2Psk, Some("short")).is_err());
        assert!(xml("Home", WifiSecurity::Wpa2Psk, Some(&"y".repeat(64))).is_err());
        assert!(xml("Home", WifiSecurity::Wpa2Psk, Some("p\u{e4}ssw\u{f6}rd")).is_err());
        assert!(xml("Home", WifiSecurity::Wpa2Psk, Some("tab\there!")).is_err());
    }

    #[test]
    fn profile_xml_is_redacted_and_wiped() {
        let k = SecretString::from_str("hunter2-secret");
        let x = profile_xml("Home", WifiSecurity::Wpa2Psk, Some(&k)).unwrap();
        assert_eq!(format!("{x:?}"), "ProfileXml(<redacted>)");
        assert_eq!(x.0 .0.last(), Some(&0));
        let mut b = WipeBuf::with_capacity(2);
        b.push_str("abcdef");
        assert_eq!(String::from_utf16(&b.0).unwrap(), "abcdef");
        let mut v = vec![7u16; 4];
        wipe_vec(&mut v);
        assert!(v.iter().all(|&u| u == 0));
    }

    fn raw(ssid: &str, signal: u8, auth: i32, flags: u32) -> RawNet {
        RawNet { ssid: ssid.into(), signal, auth, cipher: if auth == 1 { 0 } else { 4 }, flags, profile: String::new() }
    }

    #[test]
    fn networks_dedupe_and_sort() {
        let list = vec![
            raw("Cafe", 40, 1, 0),
            raw("Home", 60, 7, WLAN_AVAILABLE_NETWORK_HAS_PROFILE),
            raw("Home", 80, 7, 0),
            raw("Office", 90, 6, 0),
            raw("Neighbour", 90, 9, 0),
            raw("Phone", 20, 7, WLAN_AVAILABLE_NETWORK_HAS_PROFILE | WLAN_AVAILABLE_NETWORK_CONNECTED),
        ];
        let nets = merge_networks(&list);
        let names: Vec<&str> = nets.iter().map(|n| &*n.ssid).collect();
        assert_eq!(names, ["Phone", "Neighbour", "Office", "Home", "Cafe"]);
        let home = nets.iter().find(|n| &*n.ssid == "Home").unwrap();
        assert_eq!((home.signal, home.known, home.connected, home.security), (80, true, false, WifiSecurity::Wpa2Psk));
        assert!(nets[0].connected);
        assert_eq!(nets.iter().find(|n| &*n.ssid == "Office").unwrap().security, WifiSecurity::Enterprise);
        assert_eq!(nets.iter().find(|n| &*n.ssid == "Neighbour").unwrap().security, WifiSecurity::Wpa3Sae);
        assert_eq!(nets.iter().find(|n| &*n.ssid == "Cafe").unwrap().security, WifiSecurity::Open);
    }

    #[test]
    fn security_and_list_state_mapping() {
        assert_eq!(security_of(1, 0), WifiSecurity::Open);
        assert_eq!(security_of(1, 1), WifiSecurity::Other); // WEP
        assert_eq!(security_of(4, 2), WifiSecurity::Other); // WPA1-PSK
        assert_eq!(security_of(10, 4), WifiSecurity::Other); // OWE
        assert_eq!(security_of(11, 4), WifiSecurity::Enterprise);
        assert_eq!(classify_list(false, &Ok(vec![raw("a", 1, 1, 0)])), WifiListState::RadioOff);
        assert_eq!(classify_list(true, &Err(5)), WifiListState::LocationDenied);
        assert_eq!(classify_list(true, &Err(1062)), WifiListState::Unavailable);
        assert_eq!(classify_list(true, &Ok(Vec::new())), WifiListState::LocationDenied);
        assert_eq!(classify_list(true, &Ok(vec![raw("a", 1, 1, 0)])), WifiListState::Ok);
    }
}
