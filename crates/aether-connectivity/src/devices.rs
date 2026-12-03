//! Bluetooth and WPD/MTP device telemetry via SetupAPI.

use std::collections::{HashMap, HashSet};

use aether_types::{AudioDeviceItem, AudioFlow, ConnectedDevice, DeviceKind, DevicesSnapshot};
use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW, DIGCF_ALLCLASSES, DIGCF_PRESENT,
    GUID_DEVCLASS_BLUETOOTH, GUID_DEVCLASS_WPD, HDEVINFO, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_FriendlyName, DEVPROPTYPE, DEVPROP_TYPE_BOOLEAN,
    DEVPROP_TYPE_BYTE, DEVPROP_TYPE_STRING, DEVPROP_TYPE_UINT32,
};
use windows::Win32::Foundation::DEVPROPKEY;

use crate::win;

const DEVPKEY_BLUETOOTH_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};
const DEVPKEY_AEP_IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29),
    pid: 15,
};
const DEVPKEY_BLUETOOTH_CLASS_OF_DEVICE: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a),
    pid: 10,
};

/// Interface class of WPD devices, used to build an Explorer path.
const WPD_INTERFACE: &str = "{6ac27878-a6fa-4155-ba85-f98f491d4f33}";
const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Bluetooth,
    Wpd,
}

/// One PnP node as reported by SetupAPI.
#[derive(Debug, Clone)]
struct Node {
    source: Source,
    instance_id: String,
    name: String,
    battery: Option<u8>,
    connected: Option<bool>,
    class_of_device: Option<u32>,
}

/// Lowercase alphanumeric words joined by single spaces.
fn normalize(s: &str) -> String {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whole-word phrase containment over normalized text.
fn has_phrase(normalized: &str, phrase: &str) -> bool {
    !phrase.is_empty() && format!(" {normalized} ").contains(&format!(" {phrase} "))
}

/// Protocol, driver, and radio nodes which are not user-facing devices.
fn is_protocol_noise(name: &str) -> bool {
    const NOISE: &[&str] = &[
        "service",
        "transport",
        "enumerator",
        "generic attribute profile",
        "generic access profile",
        "avrcp",
        "sim access",
        "rfcomm",
        "adapter",
        "radio",
    ];
    let n = normalize(name);
    n.is_empty() || n.ends_with("rfcomm") || NOISE.iter().any(|p| has_phrase(&n, p))
}

/// Bluetooth MAC embedded in an instance id (GUID groups excluded).
pub(crate) fn bluetooth_address(instance_id: &str) -> Option<String> {
    let mut in_guid = false;
    let stripped: String = instance_id
        .chars()
        .map(|c| {
            match c {
                '{' => in_guid = true,
                '}' => in_guid = false,
                _ if !in_guid => return c.to_ascii_uppercase(),
                _ => {}
            }
            '_'
        })
        .collect();
    stripped
        .split(|c: char| !c.is_ascii_alphanumeric())
        .rfind(|t| {
            t.len() == 12 && t.chars().all(|c| c.is_ascii_hexdigit()) && t.chars().any(|c| c != '0')
        })
        .map(str::to_string)
}

/// A paired remote device (`BTHENUM\DEV_*` / `BTHLE\DEV_*`), as opposed to one of its services.
fn is_bluetooth_root(instance_id: &str) -> bool {
    let id = instance_id.to_ascii_uppercase();
    id.starts_with(r"BTHENUM\DEV_") || id.starts_with(r"BTHLE\DEV_")
}

/// Phones, tablets, and cameras. `WPDBUSENUM` nodes are ordinary removable drives.
fn is_portable_device(instance_id: &str, name: &str) -> bool {
    !instance_id.to_ascii_uppercase().contains("WPDBUSENUM") && !is_protocol_noise(name)
}

/// Best playback endpoint for a device name, e.g. `WH-1000XM4` / `Headphones (WH-1000XM4)`.
fn match_audio<'a>(name: &str, outputs: &'a [AudioDeviceItem]) -> Option<&'a AudioDeviceItem> {
    let device = normalize(name);
    if device.len() < 3 {
        return None;
    }
    outputs
        .iter()
        .filter(|o| o.flow == AudioFlow::Render)
        .filter_map(|o| {
            let full = normalize(&o.name);
            let inner = o
                .name
                .find('(')
                .zip(o.name.rfind(')'))
                .and_then(|(a, b)| o.name.get(a + 1..b))
                .map(normalize)
                .unwrap_or_default();
            let mut score = if full == device || inner == device {
                6
            } else if has_phrase(&full, &device) {
                4
            } else if inner.len() >= 5 && has_phrase(&device, &inner) {
                2
            } else {
                return None;
            };
            // Prefer the stereo endpoint to the low-quality call endpoint.
            if has_phrase(&full, "hands free") || has_phrase(&full, "headset") {
                score -= 1;
            }
            Some((score, o.is_default, o))
        })
        .max_by_key(|&(score, is_default, _)| (score, is_default))
        .map(|(_, _, o)| o)
}

fn classify(name: &str, class_of_device: Option<u32>, audio_match: bool) -> DeviceKind {
    let n = normalize(name);
    let word = |list: &[&str]| list.iter().any(|w| has_phrase(&n, w));
    let part = |list: &[&str]| list.iter().any(|w| n.contains(w));

    if part(&[
        "headphone",
        "headset",
        "earphone",
        "earbud",
        "airpods",
        "buds",
    ]) || word(&["executive", "wh", "wf"])
    {
        return DeviceKind::Headphones;
    }
    if part(&["speaker", "soundbar", "soundcore", "boombox"]) {
        return DeviceKind::Audio;
    }
    if part(&["keyboard", "mouse", "controller", "gamepad", "trackpad"])
        || word(&["pen", "watch", "joy con"])
    {
        return DeviceKind::Peripheral;
    }
    if part(&["ipad", "tablet"]) || word(&["tab", "surface"]) {
        return DeviceKind::Tablet;
    }
    if part(&["phone", "android"]) || word(&["s23", "pixel", "galaxy"]) {
        return DeviceKind::Phone;
    }
    if let Some(cod) = class_of_device {
        let minor = (cod >> 2) & 0x3f;
        match (cod >> 8) & 0x1f {
            2 => return DeviceKind::Phone,
            4 if matches!(minor, 5 | 7 | 8 | 10) => return DeviceKind::Audio,
            4 if matches!(minor, 1 | 2 | 6) => return DeviceKind::Headphones,
            4 if !audio_match => return DeviceKind::Audio,
            5 => return DeviceKind::Peripheral,
            _ => {}
        }
    }
    if audio_match {
        DeviceKind::Headphones
    } else {
        DeviceKind::Other
    }
}

fn describe(connected: bool, battery: Option<u8>, via: &str) -> String {
    let state = if connected { "Connected" } else { "Paired" };
    match battery {
        Some(b) => format!("{state} · {b}% · {via}"),
        None => format!("{state} · {via}"),
    }
}

/// Explorer parsing name for an MTP device under "This PC".
fn wpd_storage_path(instance_id: &str) -> String {
    let link = instance_id.to_lowercase().replace('\\', "#");
    format!(r"{THIS_PC}\\\?\{link}#{WPD_INTERFACE}")
}

#[derive(Default)]
struct Merged {
    addr: String,
    name: String,
    battery: Option<u8>,
    connected: Option<bool>,
    cod: Option<u32>,
}

fn merge_bluetooth(nodes: &[Node]) -> Vec<Merged> {
    // Battery is usually published on a service node, so collect it per address.
    let mut batteries: HashMap<String, u8> = HashMap::new();
    let mut roots: Vec<Merged> = Vec::new();
    for node in nodes.iter().filter(|n| n.source == Source::Bluetooth) {
        let Some(addr) = bluetooth_address(&node.instance_id) else {
            continue;
        };
        if let Some(b) = node.battery {
            batteries.entry(addr.clone()).or_insert(b);
        }
        let name = node.name.trim();
        // Root nodes are identified structurally, so a real device called "Radio" survives.
        if !is_bluetooth_root(&node.instance_id) || name.is_empty() {
            continue;
        }
        // Dual-mode devices expose both a classic and an LE root.
        let index = roots
            .iter()
            .position(|m| m.addr == addr)
            .unwrap_or_else(|| {
                roots.push(Merged {
                    addr,
                    name: name.to_string(),
                    ..Default::default()
                });
                roots.len() - 1
            });
        let m = &mut roots[index];
        m.cod = m.cod.or(node.class_of_device);
        m.connected = match (m.connected, node.connected) {
            (Some(a), Some(b)) => Some(a || b),
            (a, b) => a.or(b),
        };
    }
    for m in &mut roots {
        m.battery = batteries.get(&m.addr).copied();
    }
    roots
}

fn build_devices(nodes: &[Node], outputs: &[AudioDeviceItem]) -> DevicesSnapshot {
    let mut devices: Vec<ConnectedDevice> = Vec::new();
    for m in merge_bluetooth(nodes) {
        let audio = match_audio(&m.name, outputs);
        let connected = m.connected.unwrap_or(audio.is_some());
        // Windows keeps the last battery value after disconnect; don't show stale data.
        let battery = m.battery.filter(|_| connected);
        devices.push(ConnectedDevice {
            id: format!("bt:{}", m.addr),
            kind: classify(&m.name, m.cod, audio.is_some()),
            name: m.name,
            connected,
            battery_pct: battery,
            detail: describe(connected, battery, "Bluetooth"),
            audio_device_id: audio.map(|a| a.id.clone()),
            storage_path: None,
        });
    }

    for node in nodes.iter().filter(|n| n.source == Source::Wpd) {
        if !is_portable_device(&node.instance_id, &node.name) {
            continue;
        }
        let path = wpd_storage_path(&node.instance_id);
        let key = normalize(&node.name);
        // The same phone paired over Bluetooth and plugged in over USB.
        if let Some(d) = devices
            .iter_mut()
            .find(|d| d.storage_path.is_none() && normalize(&d.name) == key)
        {
            let via = if d.connected {
                "Bluetooth + USB"
            } else {
                "USB"
            };
            d.connected = true;
            d.storage_path = Some(path);
            d.detail = describe(true, d.battery_pct, via);
            continue;
        }
        let kind = match classify(&node.name, None, false) {
            // Samsung model numbers.
            DeviceKind::Other if key.starts_with("sm t") || key.starts_with("sm x") => {
                DeviceKind::Tablet
            }
            DeviceKind::Other if key.starts_with("sm ") => DeviceKind::Phone,
            k => k,
        };
        devices.push(ConnectedDevice {
            id: format!("wpd:{}", node.instance_id),
            name: node.name.trim().to_string(),
            kind,
            connected: true,
            battery_pct: None,
            detail: describe(true, None, "USB"),
            audio_device_id: None,
            storage_path: Some(path),
        });
    }

    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    DevicesSnapshot { devices }
}

/// Destroys the device information set on drop.
struct DevInfo(HDEVINFO);

impl Drop for DevInfo {
    fn drop(&mut self) {
        // SAFETY: the set was created by SetupDiGetClassDevsW and is freed exactly once.
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

/// Read a property of the expected type as raw bytes.
fn property(
    set: &DevInfo,
    data: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
    want: DEVPROPTYPE,
) -> Option<Vec<u8>> {
    let mut ty = DEVPROPTYPE::default();
    let mut buf = vec![0u8; 1024];
    let mut needed = 0u32;
    // SAFETY: the set and element are live; `buf` length is passed by the slice.
    unsafe {
        SetupDiGetDevicePropertyW(
            set.0,
            data,
            key,
            &mut ty,
            Some(&mut buf),
            Some(&mut needed),
            0,
        )
        .ok()?;
    }
    buf.truncate(needed as usize);
    (ty == want).then_some(buf)
}

fn prop_string(set: &DevInfo, data: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> Option<String> {
    let bytes = property(set, data, key, DEVPROP_TYPE_STRING)?;
    let wide: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Some(win::from_wide(&wide)).filter(|s| !s.trim().is_empty())
}

fn read_node(set: &DevInfo, data: &SP_DEVINFO_DATA, source: Source) -> Option<Node> {
    let mut id = [0u16; 512];
    // SAFETY: the set and element are live; the buffer length is passed by the slice.
    unsafe { SetupDiGetDeviceInstanceIdW(set.0, data, Some(&mut id), None).ok()? };
    let byte = |key, want| property(set, data, key, want).and_then(|b| b.first().copied());
    Some(Node {
        source,
        instance_id: win::from_wide(&id),
        name: prop_string(set, data, &DEVPKEY_Device_FriendlyName)
            .or_else(|| prop_string(set, data, &DEVPKEY_Device_DeviceDesc))
            .unwrap_or_default(),
        battery: byte(&DEVPKEY_BLUETOOTH_BATTERY, DEVPROP_TYPE_BYTE).filter(|b| *b <= 100),
        connected: byte(&DEVPKEY_AEP_IS_CONNECTED, DEVPROP_TYPE_BOOLEAN).map(|b| b != 0),
        class_of_device: property(
            set,
            data,
            &DEVPKEY_BLUETOOTH_CLASS_OF_DEVICE,
            DEVPROP_TYPE_UINT32,
        )
        .and_then(|b| b.get(..4)?.try_into().ok())
        .map(u32::from_le_bytes),
    })
}

fn enumerate(class: Option<&GUID>, enumerator: Option<&str>, source: Source, out: &mut Vec<Node>) {
    let enumerator = enumerator.map(HSTRING::from);
    let enum_ptr = enumerator
        .as_ref()
        .map_or(PCWSTR::null(), |e| PCWSTR(e.as_ptr()));
    let mut flags = DIGCF_PRESENT;
    if class.is_none() {
        flags |= DIGCF_ALLCLASSES;
    }
    // SAFETY: the strings and GUID outlive the call; the set is owned by `DevInfo`.
    let set =
        match unsafe { SetupDiGetClassDevsW(class.map(std::ptr::from_ref), enum_ptr, None, flags) }
        {
            Ok(h) => DevInfo(h),
            Err(_) => return,
        };
    for index in 0.. {
        let mut data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: cbSize is initialised and the set is live.
        if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) }.is_err() {
            break;
        }
        out.extend(read_node(&set, &data, source));
    }
}

/// Enumerate paired Bluetooth and attached portable devices.
pub fn scan_devices(audio_outputs: &[AudioDeviceItem]) -> DevicesSnapshot {
    let mut nodes = Vec::new();
    enumerate(
        Some(&GUID_DEVCLASS_BLUETOOTH),
        None,
        Source::Bluetooth,
        &mut nodes,
    );
    // Battery-bearing hands-free nodes live outside the Bluetooth class.
    enumerate(None, Some("BTHENUM"), Source::Bluetooth, &mut nodes);
    enumerate(None, Some("BTHLE"), Source::Bluetooth, &mut nodes);
    enumerate(Some(&GUID_DEVCLASS_WPD), None, Source::Wpd, &mut nodes);
    let mut seen = HashSet::new();
    nodes.retain(|n| seen.insert(n.instance_id.to_ascii_uppercase()));
    build_devices(&nodes, audio_outputs)
}

/// Battery levels of paired Bluetooth devices, by 12-hex-digit upper-case address
/// (`DEVPKEY_BLUETOOTH_BATTERY` on the device or one of its service nodes).
pub(crate) fn bluetooth_batteries() -> HashMap<String, u8> {
    let mut nodes = Vec::new();
    enumerate(Some(&GUID_DEVCLASS_BLUETOOTH), None, Source::Bluetooth, &mut nodes);
    enumerate(None, Some("BTHENUM"), Source::Bluetooth, &mut nodes);
    enumerate(None, Some("BTHLE"), Source::Bluetooth, &mut nodes);
    let mut out = HashMap::new();
    for n in &nodes {
        if let (Some(addr), Some(b)) = (bluetooth_address(&n.instance_id), n.battery) {
            out.entry(addr).or_insert(b);
        }
    }
    out
}

/// Open the Windows Bluetooth settings page.
pub fn open_bluetooth_settings() {
    let _ = win::shell_open("ms-settings:bluetooth");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bt(id: &str, name: &str) -> Node {
        Node {
            source: Source::Bluetooth,
            instance_id: id.into(),
            name: name.into(),
            battery: None,
            connected: None,
            class_of_device: None,
        }
    }

    fn out(id: &str, name: &str) -> AudioDeviceItem {
        AudioDeviceItem {
            id: id.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    const ROOT: &str = r"BTHENUM\DEV_AABBCC112233\B&AD0DE7E&0&BLUETOOTHDEVICE_AABBCC112233";
    const HFP: &str = r"BTHENUM\{0000111E-0000-1000-8000-00805F9B34FB}_VID&0001009E_PID&4024\B&AD0DE7E&0&AABBCC112233_C00000000";
    const PHONE: &str = r"BTHENUM\DEV_AABBCC445566\B&AD0DE7E&0&BLUETOOTHDEVICE_AABBCC445566";
    const PHONE_LE: &str = r"BTHLE\DEV_AABBCC445566\B&218627E6&0&AABBCC445566";

    #[test]
    fn filters_protocol_nodes() {
        for n in [
            "Sim Access Service",
            "The Executive Avrcp Transport",
            "Microsoft Bluetooth Enumerator",
            "Generic Attribute Profile",
            "Bluetooth Device (RFCOMM Protocol TDI)",
            "ARfcomm",
            "MediaTek Bluetooth Adapter",
            "Intel Wireless Radio",
            "",
        ] {
            assert!(is_protocol_noise(n), "{n}");
        }
        for n in ["The Executive", "S23 Ultra", "WH-1000XM4"] {
            assert!(!is_protocol_noise(n), "{n}");
        }
        assert!(is_bluetooth_root(ROOT) && is_bluetooth_root(PHONE_LE));
        assert!(!is_bluetooth_root(HFP));
        assert!(!is_bluetooth_root(
            r"USB\VID_0489&PID_E14F&MI_00\9&9278AFE&0&0000"
        ));
    }

    #[test]
    fn extracts_addresses() {
        assert_eq!(bluetooth_address(ROOT).as_deref(), Some("AABBCC112233"));
        assert_eq!(bluetooth_address(HFP).as_deref(), Some("AABBCC112233"));
        assert_eq!(
            bluetooth_address(
                r"BTHLEDEVICE\{00001849-0000-1000-8000-00805F9B34FB}_AABBCC445566\C&1AB61A14&0&0028"
            )
            .as_deref(),
            Some("AABBCC445566")
        );
        assert_eq!(bluetooth_address(r"BTH\MS_BTHLE\A&2103EDA8&0&3"), None);
    }

    #[test]
    fn matches_audio_outputs() {
        let outs = [
            out("spk", "1 - VG27A (2- AMD High Definition Audio Device)"),
            out("hf", "Headset (The Executive Hands-Free)"),
            out("st", "Headphones (The Executive)"),
        ];
        assert_eq!(match_audio("The Executive", &outs).unwrap().id, "st");
        assert!(match_audio("S23 Ultra", &outs).is_none());
        let le = [out("x", "Headphones (WH-1000XM4)")];
        assert_eq!(match_audio("LE_WH-1000XM4", &le).unwrap().id, "x");
        let mut mic = out("m", "Headset (The Executive)");
        mic.flow = AudioFlow::Capture;
        assert!(match_audio("The Executive", &[mic]).is_none());
        assert!(match_audio("Odd", &[out("o", ") weird (")]).is_none());
    }

    #[test]
    fn classifies_kinds() {
        use DeviceKind::*;
        for (name, cod, audio, want) in [
            ("The Executive", None, false, Headphones),
            ("WH-1000XM4", None, false, Headphones),
            ("Galaxy Buds2 Pro", None, false, Headphones),
            ("Galaxy Tab S9", None, false, Tablet),
            ("iPad", None, false, Tablet),
            ("S23 Ultra", None, false, Phone),
            ("S23 Ultra", None, true, Phone),
            ("My iPhone", None, false, Phone),
            ("MX Master", Some(0x2580), false, Peripheral),
            ("Mystery", Some(2360344), false, Headphones),
            ("Mystery", Some(5898764), false, Phone),
            ("Mystery", None, true, Headphones),
            ("Mystery", None, false, Other),
            ("Xbox Wireless Controller", None, false, Peripheral),
        ] {
            assert_eq!(classify(name, cod, audio), want, "{name}");
        }
    }

    #[test]
    fn merges_nodes_by_address() {
        let mut root = bt(ROOT, "The Executive");
        root.connected = Some(true);
        let mut hfp = bt(HFP, "The Executive Hands-Free AG");
        hfp.battery = Some(70);
        let mut phone = bt(PHONE, "S23 Ultra");
        phone.connected = Some(false);
        phone.battery = Some(40);
        let mut phone_le = bt(PHONE_LE, "S23 Ultra");
        phone_le.connected = Some(false);
        let snap = build_devices(
            &[hfp, phone, phone_le, root],
            &[out("st", "Headphones (The Executive)")],
        );
        assert_eq!(snap.devices.len(), 2);
        let d = &snap.devices[0];
        assert_eq!(d.name, "The Executive");
        assert_eq!(d.battery_pct, Some(70));
        assert!(d.connected);
        assert_eq!(d.audio_device_id.as_deref(), Some("st"));
        let p = &snap.devices[1];
        assert!(!p.connected);
        assert_eq!(p.battery_pct, None, "stale battery hidden");
        assert_eq!(p.kind, DeviceKind::Phone);
    }

    #[test]
    fn portable_devices_merge_and_exclude_drives() {
        let wpd = |id: &str, name: &str| Node {
            source: Source::Wpd,
            ..bt(id, name)
        };
        let mut phone = bt(PHONE, "S23 Ultra");
        phone.connected = Some(false);
        let snap = build_devices(
            &[
                phone,
                wpd(r"USB\VID_04E8&PID_6860&MI_00\7&1", "S23 Ultra"),
                wpd(r"USB\VID_18D1&PID_4EE1\ABC", "Pixel 9"),
                wpd(r"SWD\WPDBUSENUM\_??_USBSTOR#DISK", "KINGSTON"),
            ],
            &[],
        );
        assert_eq!(snap.devices.len(), 2);
        assert!(snap.devices.iter().all(|d| d.connected));
        assert_eq!(
            snap.devices[0].storage_path.as_deref(),
            Some(
                r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_18d1&pid_4ee1#abc#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"
            )
        );
        assert_eq!(snap.devices[1].detail, "Connected · USB");
    }

    #[test]
    fn live_scan_does_not_panic() {
        eprintln!("{:#?}", scan_devices(&[]));
    }
}
