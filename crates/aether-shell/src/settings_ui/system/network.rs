//! System ▸ Network & Bluetooth: Wi-Fi scan / connect (key as `SecretString`) / disconnect /
//! forget (menu + confirm), the wired adapter, VPNs and paired Bluetooth audio devices
//! (`aether_connectivity`, the Control Center backends).

use aether_connectivity::EthernetInfo;
use aether_types::{BtDevice, VpnConfig, VpnSnapshot, WifiListState, WifiNetwork, WifiSecurity};
use aether_ui::scene::FontRole;
use aether_ui::widgets::{Button, ButtonStyle, Tone};

use super::jobs::Job;
use super::{card, confirm_card, note, Confirm, Link, MenuItem, Pick, Row, SysAct, SysState, Trail};
use crate::settings_ui::{Act, Field, Ui};

/// Rows of the Wi-Fi list at rest.
const MAX_NETWORKS: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Data {
    pub wifi_state: WifiListState,
    /// Connected first, then saved, then by signal.
    pub networks: Vec<WifiNetwork>,
    pub ethernet: Option<EthernetInfo>,
    pub vpn: VpnSnapshot,
    pub bt: Vec<BtDevice>,
}

pub fn probe(vpn: &VpnConfig) -> Data {
    let (wifi_state, mut networks) = aether_connectivity::wifi::networks();
    sort(&mut networks);
    Data {
        wifi_state,
        networks,
        ethernet: aether_connectivity::ethernet::details(),
        vpn: aether_connectivity::scan_vpns(vpn),
        bt: aether_connectivity::bluetooth::paired(),
    }
}

fn sort(n: &mut [WifiNetwork]) {
    n.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.known.cmp(&a.known)).then(b.signal.cmp(&a.signal)));
}

pub(super) fn ssid(sys: &SysState, i: usize) -> Option<Box<str>> {
    Some(sys.network.as_ref()?.networks.get(i)?.ssid.clone())
}

pub(super) enum Connect {
    Job(Job),
    NeedsKey(Box<str>),
    /// 802.1X: Windows Settings handles the sign-in.
    Settings,
    Nothing,
}

pub(super) fn connect(sys: &SysState, i: usize) -> Connect {
    let Some(n) = sys.network.as_ref().and_then(|d| d.networks.get(i)) else { return Connect::Nothing };
    match n.security {
        _ if n.connected => Connect::Nothing,
        WifiSecurity::Enterprise => Connect::Settings,
        s if s.needs_key() && !n.known => Connect::NeedsKey(n.ssid.clone()),
        _ => Connect::Job(Job::WifiConnect(n.ssid.clone(), None)),
    }
}

pub(super) fn vpn_job(sys: &SysState, i: u16) -> Option<Job> {
    let e = sys.network.as_ref()?.vpn.entries.get(usize::from(i))?;
    Some(Job::Vpn(Box::new(e.clone())))
}

pub(super) fn bt_job(sys: &SysState, i: u16) -> Option<Job> {
    let d = sys.network.as_ref()?.bt.get(usize::from(i))?;
    d.can_connect.then(|| Job::Bt(d.id.clone(), !d.connected))
}

pub(super) fn menu(sys: &SysState, i: usize) -> Vec<MenuItem> {
    let Some(n) = sys.network.as_ref().and_then(|d| d.networks.get(i)) else { return Vec::new() };
    let mut out = vec![MenuItem::info(n.ssid.to_string())];
    let i = i as u16;
    if n.connected {
        out.push(MenuItem::choice("Disconnect", Pick::WifiDisconnect, false));
    } else if n.security == WifiSecurity::Enterprise {
        out.push(MenuItem::choice("Connect in Windows Settings", Pick::WifiConnect(i), false));
    } else {
        out.push(MenuItem::choice("Connect", Pick::WifiConnect(i), false));
    }
    if n.known {
        out.push(MenuItem::danger("Forget\u{2026}", Pick::WifiForget(i)));
    }
    out
}

fn security_label(s: WifiSecurity) -> &'static str {
    match s {
        WifiSecurity::Open => "Open",
        WifiSecurity::Enterprise => "Work or school",
        _ => "Secured",
    }
}

fn wifi_summary(d: &Data) -> String {
    match d.wifi_state {
        WifiListState::RadioOff => "Wi-Fi is off".into(),
        WifiListState::LocationDenied => "Windows needs location access to list networks".into(),
        WifiListState::Unavailable => "No Wi-Fi adapter".into(),
        WifiListState::Ok => match d.networks.iter().find(|n| n.connected) {
            Some(n) => format!("Connected to {}", n.ssid),
            None => "Not connected".into(),
        },
    }
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    let st = ui.st;
    let Some(d) = st.sys.network.as_deref() else {
        note(ui, "Reading your networks\u{2026}");
        return;
    };
    let scan_label = if st.sys.scanning { "Scanning\u{2026}" } else { "Scan" };
    let mut rows = vec![Row::new("Wi-Fi", Trail::Button(scan_label, ButtonStyle::Secondary, Act::Sys(SysAct::WifiScan)))
        .detail(wifi_summary(d))
        .spec("system.network.wifi")];
    for (i, n) in d.networks.iter().enumerate().take(MAX_NETWORKS) {
        let mut detail = vec![security_label(n.security)];
        if n.connected {
            detail.insert(0, "Connected");
        } else if n.known {
            detail.insert(0, "Saved");
        }
        rows.push(
            Row::new(n.ssid.to_string(), Trail::More(super::MenuKind::Wifi(i as u16)))
                .detail(format!("{} \u{B7} {}%", detail.join(" \u{B7} "), n.signal))
                .icon("\u{E701}"),
        );
    }
    card(ui, "Wi-Fi", &rows);
    if let Some(ssid) = st.sys.key_for.as_deref() {
        key_entry(ui, ssid);
    }
    if let Some(Confirm::Forget(ssid)) = &st.sys.confirm {
        confirm_card(ui, &format!("Forget {ssid}?"), "You'll need its key to connect again.", "Forget");
    }

    let eth = match &d.ethernet {
        Some(e) => {
            let mut parts = Vec::new();
            parts.extend(e.speed_label());
            parts.extend(e.ipv4.map(|ip| ip.to_string()));
            Row::new(e.adapter.to_string(), Trail::Badge("Connected", Tone::Neutral)).detail(parts.join(" \u{B7} "))
        }
        None => Row::new("Ethernet", Trail::None).detail("Not connected"),
    };
    card(ui, "Ethernet", &[eth.spec("system.network.ethernet")]);

    let rows: Vec<Row<'_>> = d
        .vpn
        .entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let label = if e.connected { "Disconnect" } else { "Connect" };
            let row = Row::new(e.name.clone(), Trail::Button(label, ButtonStyle::Secondary, Act::Sys(SysAct::Vpn(i as u16))));
            let row = if e.connected { row.detail("Connected") } else { row };
            if i == 0 { row.spec("system.network.vpn") } else { row }
        })
        .collect();
    match rows.is_empty() {
        true => card(ui, "VPN", &[Row::new("No VPN set up", Trail::None).spec("system.network.vpn")]),
        false => card(ui, "VPN", &rows),
    }

    let mut rows: Vec<Row<'_>> = d
        .bt
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let mut detail = vec![if b.connected { "Connected".to_string() } else { "Paired".to_string() }];
            detail.extend(b.battery.map(|p| format!("{p}% battery")));
            let trail = match b.can_connect {
                true => {
                    let label = if b.connected { "Disconnect" } else { "Connect" };
                    Trail::Button(label, ButtonStyle::Secondary, Act::Sys(SysAct::Bt(i as u16)))
                }
                false => Trail::None,
            };
            let row = Row::new(b.name.to_string(), trail).detail(detail.join(" \u{B7} "));
            if i == 0 { row.spec("system.network.bluetooth") } else { row }
        })
        .collect();
    if rows.is_empty() {
        rows.push(Row::new("No paired devices", Trail::None).spec("system.network.bluetooth"));
    }
    rows.push(Row::new(
        "Pair a new device",
        Trail::Button("Bluetooth in Windows \u{203A}", ButtonStyle::Ghost, Act::Sys(SysAct::Link(Link::Bluetooth))),
    ));
    card(ui, "Bluetooth", &rows);
}

/// Key field for a secured network: masked text, Connect and Cancel.
fn key_entry(ui: &mut Ui<'_>, ssid: &str) {
    let s = ui.s();
    ui.y += 12.0 * s;
    ui.note(&format!("Network key for {ssid}"));
    let h = ui.control_h();
    let r = ui.take(h, 0.0);
    let connect_w = (ui.measure)("Connect", FontRole::Body) + 28.0 * s;
    let cancel_w = (ui.measure)("Cancel", FontRole::Body) + 28.0 * s;
    let connect = aether_ui::scene::Rect::new(r.right() - connect_w, r.y, connect_w, h);
    let cancel = aether_ui::scene::Rect::new(connect.x - 8.0 * s - cancel_w, r.y, cancel_w, h);
    let field = aether_ui::scene::Rect::new(r.x, r.y, (cancel.x - r.x - 8.0 * s).max(0.0), h);
    ui.input(Field::WifiKey, field, "", "Network key");
    Button::new("Cancel", ButtonStyle::Secondary).draw(&mut ui.c, cancel, Some(Act::Sys(SysAct::WifiCancel)));
    Button::new("Connect", ButtonStyle::Secondary).draw(&mut ui.c, connect, Some(Act::Sys(SysAct::WifiSubmit)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_ui::system::tests::sample;

    #[test]
    fn wifi_menus_offer_only_what_applies() {
        let sys = sample();
        let labels = |i| menu(&sys, i).into_iter().map(|m| m.label).collect::<Vec<_>>();
        assert_eq!(labels(0), ["Home", "Disconnect", "Forget\u{2026}"]);
        assert_eq!(labels(1), ["Cafe", "Connect"], "unknown networks cannot be forgotten");
        assert!(menu(&sys, 0).iter().any(|m| m.danger), "forget is destructive");
        assert!(menu(&sys, 9).is_empty());
        assert!(matches!(connect(&sys, 0), Connect::Nothing), "already connected");
        let mut d = (**sys.network.as_ref().unwrap()).clone();
        d.networks[1].security = WifiSecurity::Enterprise;
        let sys = SysState { network: Some(Box::new(d)), ..SysState::default() };
        assert!(matches!(connect(&sys, 1), Connect::Settings));
    }

    #[test]
    fn networks_sort_connected_then_saved_then_signal() {
        let mut n = (**sample().network.as_ref().unwrap()).networks.clone();
        n.reverse();
        sort(&mut n);
        let order: Vec<&str> = n.iter().map(|x| &*x.ssid).collect();
        assert_eq!(order, ["Home", "Cafe", "Neighbour"]);
    }

    #[test]
    fn bluetooth_and_vpn_rows_toggle_by_state() {
        let sys = sample();
        assert!(matches!(bt_job(&sys, 0), Some(Job::Bt(id, true)) if &*id == "bt1"));
        assert!(bt_job(&sys, 3).is_none());
        assert!(matches!(vpn_job(&sys, 0), Some(Job::Vpn(e)) if e.name == "Work"));
    }
}
