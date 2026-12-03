//! Paired Bluetooth devices for the Control Center, plus audio connect / disconnect.
//!
//! - Listing: WinRT `DeviceInformation` + `BluetoothDevice` / `BluetoothLEDevice` on a short-lived
//!   MTA thread (never the UI thread), bounded by a caller timeout. Battery comes from the
//!   existing `DEVPKEY_BLUETOOTH_BATTERY` SetupAPI read.
//! - Audio connect / disconnect: the documented `KSPROPSETID_BtAudio`
//!   `KSPROPERTY_ONESHOT_RECONNECT` / `KSPROPERTY_ONESHOT_DISCONNECT` request, sent with
//!   `IOCTL_KS_PROPERTY` to the device's `KSCATEGORY_AUDIO` interfaces. Devices without such an
//!   interface report `can_connect = false`, so the row is shown as status only.
//!
//! Pairing new devices is out of scope ("Add device…" stays a Windows Settings link).

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use aether_types::{BtDevice, BtKind};
use windows::core::{GUID, PCWSTR};
use windows::Devices::Bluetooth::{
    BluetoothConnectionStatus, BluetoothDevice, BluetoothLEAppearanceCategories, BluetoothLEDevice, BluetoothMajorClass,
};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Media::KernelStreaming::{
    IOCTL_KS_PROPERTY, KSCATEGORY_AUDIO, KSPROPERTY_BTAUDIO, KSPROPERTY_ONESHOT_DISCONNECT,
    KSPROPERTY_ONESHOT_RECONNECT, KSPROPERTY_TYPE_GET, KSPROPSETID_BtAudio,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::IO::DeviceIoControl;

use crate::devices::{bluetooth_address, bluetooth_batteries};
use crate::win;

/// How long [`paired`] waits for the WinRT worker.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(4);

// ---------------------------------------------------------------------------------------------
// Pure helpers

/// The remote address in a WinRT Bluetooth device id
/// (`Bluetooth#Bluetooth<local>-<remote>` / `BluetoothLE#BluetoothLE<local>-<remote>`), as
/// 12 upper-case hex digits.
pub fn mac_from_id(id: &str) -> Option<String> {
    let tail = id.rsplit('-').next()?;
    let hex: String = tail.chars().filter(|c| *c != ':').map(|c| c.to_ascii_uppercase()).collect();
    (hex.len() == 12 && hex.chars().all(|c| c.is_ascii_hexdigit()) && hex.chars().any(|c| c != '0')).then_some(hex)
}

/// `BluetoothAddress()` (u64) -> 12 upper-case hex digits.
fn mac_from_u64(addr: u64) -> String {
    format!("{:012X}", addr & 0xFFFF_FFFF_FFFF)
}

/// Class-of-device major class -> row kind.
fn kind_from_major(major: i32) -> BtKind {
    if major == BluetoothMajorClass::AudioVideo.0 {
        BtKind::Audio
    } else if major == BluetoothMajorClass::Peripheral.0 {
        BtKind::Input
    } else {
        BtKind::Other
    }
}

/// One device as read from WinRT, before battery / capability enrichment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    id: String,
    mac: String,
    name: String,
    kind: BtKind,
    connected: bool,
    classic: bool,
}

/// Dedupes dual-mode devices by address (the classic entry wins, connected is OR-ed), adds
/// battery and connect capability, and sorts connected first, then by name.
fn finish(seen: Vec<Seen>, batteries: &HashMap<String, u8>, ks_macs: &[String]) -> Vec<BtDevice> {
    let mut merged: Vec<Seen> = Vec::new();
    for s in seen {
        match merged.iter_mut().find(|m| m.mac == s.mac) {
            Some(m) => {
                m.connected |= s.connected;
                if s.classic && !m.classic {
                    let connected = m.connected;
                    *m = s;
                    m.connected = connected;
                } else if m.kind == BtKind::Other {
                    m.kind = s.kind;
                }
            }
            None => merged.push(s),
        }
    }
    let mut out: Vec<BtDevice> = merged
        .into_iter()
        .filter(|s| !s.name.trim().is_empty())
        .map(|s| BtDevice {
            battery: batteries.get(&s.mac).copied().filter(|b| *b <= 100),
            can_connect: s.kind == BtKind::Audio && ks_macs.contains(&s.mac),
            id: s.id.into(),
            name: s.name.trim().into(),
            kind: s.kind,
            connected: s.connected,
        })
        .collect();
    out.sort_by(|a, b| b.connected.cmp(&a.connected).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

// ---------------------------------------------------------------------------------------------
// WinRT listing

/// Paired devices (classic + LE). Empty when Bluetooth is off, missing, or WinRT does not answer
/// within [`LIST_TIMEOUT`].
pub fn paired() -> Vec<BtDevice> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("aether-bt-list".into())
        .spawn(move || {
            // SAFETY: dedicated thread; balanced below.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let seen = list_winrt();
            // Released before COM is uninitialised.
            let _ = tx.send(seen);
            if com {
                // SAFETY: balances the successful init above.
                unsafe { CoUninitialize() };
            }
        })
        .is_ok();
    if !spawned {
        return Vec::new();
    }
    let Ok(seen) = rx.recv_timeout(LIST_TIMEOUT) else {
        return Vec::new();
    };
    let ks: Vec<String> = audio_interfaces().into_iter().map(|(mac, _)| mac).collect();
    finish(seen, &bluetooth_batteries(), &ks)
}

fn list_winrt() -> Vec<Seen> {
    let mut out = Vec::new();
    out.extend(list_classic().unwrap_or_default());
    out.extend(list_le().unwrap_or_default());
    out
}

fn list_classic() -> windows::core::Result<Vec<Seen>> {
    let selector = BluetoothDevice::GetDeviceSelectorFromPairingState(true)?;
    let infos = DeviceInformation::FindAllAsyncAqsFilter(&selector)?.get()?;
    let mut out = Vec::new();
    for i in 0..infos.Size()? {
        let Ok(info) = infos.GetAt(i) else { continue };
        let Ok(id) = info.Id() else { continue };
        let Ok(dev) = BluetoothDevice::FromIdAsync(&id).and_then(|op| op.get()) else { continue };
        let mac = dev.BluetoothAddress().map(mac_from_u64).ok().or_else(|| mac_from_id(&id.to_string()));
        let Some(mac) = mac else { continue };
        let name = dev.Name().or_else(|_| info.Name()).map(|n| n.to_string()).unwrap_or_default();
        let major = dev.ClassOfDevice().and_then(|c| c.MajorClass()).map(|m| m.0).unwrap_or(-1);
        out.push(Seen {
            id: id.to_string(),
            mac,
            name,
            kind: kind_from_major(major),
            connected: dev.ConnectionStatus().is_ok_and(|s| s == BluetoothConnectionStatus::Connected),
            classic: true,
        });
    }
    Ok(out)
}

fn list_le() -> windows::core::Result<Vec<Seen>> {
    let selector = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true)?;
    let infos = DeviceInformation::FindAllAsyncAqsFilter(&selector)?.get()?;
    let hid = BluetoothLEAppearanceCategories::HumanInterfaceDevice().ok();
    let mut out = Vec::new();
    for i in 0..infos.Size()? {
        let Ok(info) = infos.GetAt(i) else { continue };
        let Ok(id) = info.Id() else { continue };
        let Ok(dev) = BluetoothLEDevice::FromIdAsync(&id).and_then(|op| op.get()) else { continue };
        let mac = dev.BluetoothAddress().map(mac_from_u64).ok().or_else(|| mac_from_id(&id.to_string()));
        let Some(mac) = mac else { continue };
        let name = dev.Name().or_else(|_| info.Name()).map(|n| n.to_string()).unwrap_or_default();
        let category = dev.Appearance().and_then(|a| a.Category()).ok();
        out.push(Seen {
            id: id.to_string(),
            mac,
            name,
            kind: if category.is_some() && category == hid { BtKind::Input } else { BtKind::Other },
            connected: dev.ConnectionStatus().is_ok_and(|s| s == BluetoothConnectionStatus::Connected),
            classic: false,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// KS audio connect / disconnect

/// Device information set, destroyed on drop.
struct DevSet(HDEVINFO);

impl Drop for DevSet {
    fn drop(&mut self) {
        // SAFETY: created by SetupDiGetClassDevsW and destroyed once.
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

/// `KSCATEGORY_AUDIO` interfaces of Bluetooth audio devices: (remote address, NUL-terminated path).
fn audio_interfaces() -> Vec<(String, Vec<u16>)> {
    let mut out = Vec::new();
    // SAFETY: the set is owned by `DevSet`; every buffer is sized from the API's own report.
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(Some(&KSCATEGORY_AUDIO), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)
        else {
            return out;
        };
        let set = DevSet(set);
        for index in 0..256u32 {
            let mut ifd = SP_DEVICE_INTERFACE_DATA { cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(set.0, None, &KSCATEGORY_AUDIO, index, &mut ifd).is_err() {
                break;
            }
            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(set.0, &ifd, None, 0, Some(&mut required), None);
            if required < 8 || required > 32 * 1024 {
                continue;
            }
            let mut buf = vec![0u64; (required as usize).div_ceil(8)];
            let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let mut dev = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiGetDeviceInterfaceDetailW(set.0, &ifd, Some(detail), required, None, Some(&mut dev)).is_err() {
                continue;
            }
            let mut inst = [0u16; 512];
            if SetupDiGetDeviceInstanceIdW(set.0, &dev, Some(&mut inst), None).is_err() {
                continue;
            }
            let instance = win::from_wide(&inst);
            if !instance.to_ascii_uppercase().starts_with(r"BTHENUM\") {
                continue;
            }
            let Some(mac) = bluetooth_address(&instance) else { continue };
            let path_ptr = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
            let max = (required as usize).saturating_sub(4) / 2;
            let units = std::slice::from_raw_parts(path_ptr, max);
            let len = units.iter().position(|&c| c == 0).unwrap_or(units.len());
            let mut path = units[..len].to_vec();
            path.push(0);
            out.push((mac, path));
        }
    }
    out
}

// `CreateFileW` is gated behind `Win32_Security` in the `windows` crate, which this crate's frozen
// feature set does not enable; the plain kernel32 export is declared here (security attributes
// are always null).
#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "CreateFileW"]
    fn create_file_w(
        name: PCWSTR,
        access: u32,
        share: FILE_SHARE_MODE,
        security: *const core::ffi::c_void,
        disposition: u32,
        flags: FILE_FLAGS_AND_ATTRIBUTES,
        template: HANDLE,
    ) -> HANDLE;
}

/// `KSPROPERTY` header (`KSIDENTIFIER`): property set, id, flags.
#[repr(C)]
struct KsProperty {
    set: GUID,
    id: u32,
    flags: u32,
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: opened by CreateFileW and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn ks_oneshot(path: &[u16], id: KSPROPERTY_BTAUDIO) -> bool {
    let prop = KsProperty { set: KSPROPSETID_BtAudio, id: id.0 as u32, flags: KSPROPERTY_TYPE_GET };
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    // SAFETY: `path` is NUL-terminated; the handle is closed by `OwnedHandle`; `prop` outlives the
    // synchronous IOCTL (no output buffer).
    unsafe {
        let open = |access: u32| {
            let h = create_file_w(
                PCWSTR(path.as_ptr()),
                access,
                share,
                std::ptr::null(),
                OPEN_EXISTING.0,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                HANDLE::default(),
            );
            // INVALID_HANDLE_VALUE (-1) or null on failure.
            (!h.is_invalid() && !h.0.is_null()).then_some(h).ok_or(())
        };
        let Ok(h) = open(GENERIC_READ.0 | GENERIC_WRITE.0).or_else(|_| open(GENERIC_READ.0)) else {
            return false;
        };
        let h = OwnedHandle(h);
        let mut returned = 0u32;
        DeviceIoControl(
            h.0,
            IOCTL_KS_PROPERTY,
            Some(std::ptr::from_ref(&prop).cast()),
            std::mem::size_of::<KsProperty>() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
        .is_ok()
    }
}

fn oneshot(id: &str, prop: KSPROPERTY_BTAUDIO, verb: &str) -> Result<(), String> {
    let mac = mac_from_id(id).ok_or_else(|| "Unknown Bluetooth device".to_string())?;
    let paths: Vec<Vec<u16>> = audio_interfaces().into_iter().filter(|(m, _)| *m == mac).map(|(_, p)| p).collect();
    if paths.is_empty() {
        return Err(format!("This device can't be {verb} from here"));
    }
    // A headset exposes several endpoints (stereo + hands-free); any success counts.
    let mut ok = false;
    for p in &paths {
        ok |= ks_oneshot(p, prop);
    }
    ok.then_some(()).ok_or_else(|| format!("Windows couldn't get the device {verb}"))
}

/// Reconnects a paired audio device (`BtDevice::can_connect`).
pub fn connect_audio(id: &str) -> Result<(), String> {
    oneshot(id, KSPROPERTY_ONESHOT_RECONNECT, "connected")
}

/// Disconnects a paired audio device (`BtDevice::can_connect`).
pub fn disconnect_audio(id: &str) -> Result<(), String> {
    oneshot(id, KSPROPERTY_ONESHOT_DISCONNECT, "disconnected")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_from_ids() {
        assert_eq!(mac_from_id("Bluetooth#Bluetooth00:1a:7d:da:71:13-a4:c1:38:0b:2e:4f").as_deref(), Some("A4C1380B2E4F"));
        assert_eq!(mac_from_id("BluetoothLE#BluetoothLE00:1a:7d:da:71:13-ff:ee:dd:cc:bb:aa").as_deref(), Some("FFEEDDCCBBAA"));
        assert_eq!(mac_from_id("garbage"), None);
        assert_eq!(mac_from_id("x-00:00:00:00:00:00"), None);
        assert_eq!(mac_from_u64(0xA4C1_380B_2E4F), "A4C1380B2E4F");
        assert_eq!(mac_from_u64(0x1), "000000000001");
    }

    #[test]
    fn kinds_from_major_class() {
        assert_eq!(kind_from_major(4), BtKind::Audio);
        assert_eq!(kind_from_major(5), BtKind::Input);
        assert_eq!(kind_from_major(1), BtKind::Other);
        assert_eq!(kind_from_major(-1), BtKind::Other);
    }

    fn seen(mac: &str, name: &str, kind: BtKind, connected: bool, classic: bool) -> Seen {
        Seen { id: format!("id-{mac}-{classic}"), mac: mac.into(), name: name.into(), kind, connected, classic }
    }

    #[test]
    fn finish_dedupes_enriches_and_sorts() {
        let list = vec![
            seen("AAAAAAAAAAAA", "Mouse", BtKind::Other, false, false),
            seen("BBBBBBBBBBBB", "Headphones", BtKind::Audio, false, true),
            seen("BBBBBBBBBBBB", "Headphones LE", BtKind::Other, true, false),
            seen("CCCCCCCCCCCC", "Speaker", BtKind::Audio, false, true),
            seen("DDDDDDDDDDDD", "  ", BtKind::Other, false, true),
        ];
        let batteries = HashMap::from([("BBBBBBBBBBBB".to_string(), 80u8), ("AAAAAAAAAAAA".to_string(), 200u8)]);
        let ks = vec!["BBBBBBBBBBBB".to_string()];
        let out = finish(list, &batteries, &ks);
        let names: Vec<&str> = out.iter().map(|d| &*d.name).collect();
        assert_eq!(names, ["Headphones", "Mouse", "Speaker"]);
        let hp = &out[0];
        assert_eq!((hp.connected, hp.battery, hp.can_connect, hp.kind), (true, Some(80), true, BtKind::Audio));
        assert_eq!(&*hp.id, "id-BBBBBBBBBBBB-true", "the classic entry wins");
        assert_eq!(out[1].battery, None, "out-of-range battery dropped");
        assert!(!out[2].can_connect, "no KS audio interface: status only");
        assert!(!out[1].can_connect, "non-audio devices never offer connect");
    }

    #[test]
    fn unknown_ids_fail_cleanly() {
        assert!(connect_audio("not-a-device").is_err());
        assert!(disconnect_audio("Bluetooth#Bluetooth00:00:00:00:00:01-00:00:00:00:00:02").is_err());
    }

    #[test]
    fn live_listing_is_bounded() {
        let t0 = std::time::Instant::now();
        let list = paired();
        assert!(t0.elapsed() < LIST_TIMEOUT + Duration::from_secs(3));
        for d in &list {
            assert!(!d.id.is_empty() && !d.name.is_empty());
        }
    }
}
