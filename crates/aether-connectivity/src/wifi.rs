//! Wi-Fi and Ethernet link state for the Control Center (Native Wifi `WlanQueryInterface`).
//!
//! Every failure degrades silently: a stopped WLAN service or a PC without a Wi-Fi adapter reads
//! as "no Wi-Fi tile" (`None`), never as an error.

use std::sync::Arc;

use aether_types::{RadioKind, RadioState, RadioTile};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::{
    wlan_intf_opcode_current_connection, wlan_intf_opcode_radio_state, wlan_interface_state_connected,
    wlan_notification_acm_connection_complete, wlan_notification_acm_disconnected,
    wlan_notification_acm_interface_arrival, wlan_notification_acm_interface_removal,
    wlan_notification_msm_radio_state_change, wlan_notification_msm_signal_quality_change, WlanCloseHandle,
    WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface, WlanRegisterNotification,
    L2_NOTIFICATION_DATA, WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST, WLAN_NOTIFICATION_SOURCE_ACM,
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

/// Live `WlanRegisterNotification` subscription: calls `on_change` (from a WLAN worker thread)
/// on connect, disconnect, adapter arrival/removal, radio switch and signal change.
/// Unregisters on drop.
pub struct WifiWatcher {
    client: Client,
    ctx: *mut Arc<dyn Fn() + Send + Sync>,
}

// SAFETY: the handle is thread-agnostic and the context is only freed after unregistering.
unsafe impl Send for WifiWatcher {}

impl WifiWatcher {
    /// `None` when the WLAN service is stopped or refuses the subscription.
    pub fn start(on_change: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let client = Client::open()?;
        let ctx: *mut Arc<dyn Fn() + Send + Sync> = Box::into_raw(Box::new(Arc::new(on_change)));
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
    if is_relevant(d.NotificationSource.0, d.NotificationCode) {
        let cb = &*(ctx as *const Arc<dyn Fn() + Send + Sync>);
        cb();
    }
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
        let _ = wifi_tile();
        let _ = ethernet_connected();
        drop(WifiWatcher::start(|| {}));
    }
}
