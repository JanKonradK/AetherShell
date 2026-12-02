//! VPN toggles, connected devices and LocalSend.

use super::*;
use aether_types::{DeviceKind, VpnKind};

fn vpn_tag(kind: VpnKind) -> &'static str {
    match kind {
        VpnKind::Proton => "Proton",
        VpnKind::WindowsRas => "Windows",
        VpnKind::WireGuard => "WireGuard",
        VpnKind::Tailscale => "Tailscale",
        VpnKind::Custom => "Custom",
    }
}

fn device_tag(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Headphones => "Headphones",
        DeviceKind::Phone => "Phone",
        DeviceKind::Tablet => "Tablet",
        DeviceKind::Audio => "Audio",
        DeviceKind::Peripheral => "Peripheral",
        DeviceKind::Other => "Device",
    }
}

pub fn build(c: &mut C, v: &HubView, y: f32) -> f32 {
    let y = vpn(c, v, y);
    let y = devices(c, v, y + 4.0);
    localsend(c, v, y + 2.0)
}

fn vpn(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    y = section(c, y, "VPN", if v.vpn.any_connected { "protected" } else { "not connected" });
    if v.vpn.entries.is_empty() {
        return empty(c, y, "No VPN client or profile found");
    }
    for e in &v.vpn.entries {
        c.card(Rect::new(L, y, IW, 40.0));
        c.dot(L + 17.0, y + 20.0, 4.5, if e.connected { pal.ok } else { pal.muted });
        c.text(Rect::new(L + 32.0, y + 3.0, 222.0, 18.0), &*e.name, Font::UiBold, pal.text, Align::Left);
        c.text(Rect::new(L + 32.0, y + 20.0, 222.0, 16.0), &*e.status_text, Font::Small, pal.muted, Align::Left);
        c.badge(Rect::new(L + 262.0, y + 11.0, 82.0, 18.0), vpn_tag(e.kind), lux);
        let label = match (e.kind, e.connected) {
            (VpnKind::Proton, _) => "Open Proton",
            (_, true) => "Disconnect",
            (_, false) => "Connect",
        };
        let tint = if e.connected { pal.ok } else { pal.text };
        let r = Rect::new(R - 108.0, y + 7.0, 98.0, 26.0);
        c.button(r, label, Font::Small, tint, e.connected, HubAction::VpnToggle(e.id.clone()));
        y += 46.0;
    }
    y
}

fn devices(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    let on = v.devices.devices.iter().filter(|d| d.connected).count();
    y = section(c, y, "Connected devices", &format!("{on} connected"));
    if v.devices.devices.is_empty() {
        y = empty(c, y, "No Bluetooth or portable device");
    }
    for d in &v.devices.devices {
        c.card(Rect::new(L, y, IW, 48.0));
        let color = if d.connected { pal.ok } else { pal.muted };
        match d.battery_pct {
            Some(b) => {
                let tint = match b {
                    0..=15 => pal.crit,
                    16..=35 => pal.warn,
                    _ => pal.ok,
                };
                c.text(Rect::new(L + 8.0, y + 10.0, 36.0, 18.0), format!("{b}%"), Font::UiBold, tint, Align::Center);
                c.progress(Rect::new(L + 10.0, y + 32.0, 32.0, 4.0), b as f32, tint);
            }
            None => c.fill(Rect::new(L + 23.0, y + 22.0, 4.0, 4.0), 1.0, color),
        }
        let name_color = if d.connected { pal.text } else { pal.muted };
        c.text(Rect::new(L + 50.0, y + 5.0, 182.0, 20.0), &*d.name, Font::UiBold, name_color, Align::Left);
        c.text(Rect::new(L + 50.0, y + 25.0, 182.0, 16.0), &*d.detail, Font::Small, pal.muted, Align::Left);
        c.badge(Rect::new(L + 238.0, y + 15.0, 82.0, 18.0), device_tag(d.kind), color);
        let mut x = R - 10.0;
        if let Some(id) = &d.audio_device_id {
            x -= 94.0;
            let active = v.mixer.outputs.iter().any(|o| o.is_default && o.id == *id);
            let (label, tint) = if active { ("In use", lux) } else { ("Use audio", pal.text) };
            let r = Rect::new(x, y + 11.0, 94.0, 26.0);
            c.button(r, label, Font::Small, tint, active, HubAction::UseAudio(id.clone()));
            x -= 6.0;
        }
        if let Some(p) = &d.storage_path {
            let r = Rect::new(x - 94.0, y + 11.0, 94.0, 26.0);
            c.button(r, "Open Storage", Font::Small, pal.text, false, HubAction::OpenStorage(p.clone()));
        }
        y += 54.0;
    }
    let row = [
        btn("Bluetooth Settings", pal.text, false, HubAction::BluetoothSettings),
        btn("Rescan", pal.text, false, HubAction::NetRefresh),
    ];
    buttons(c, y, 28.0, row)
}

fn localsend(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    let l = v.localsend;
    let state = match (l.installed, l.running, l.listening) {
        (false, ..) => "not installed",
        (_, true, _) => "running",
        (_, false, true) => "listening",
        _ => "stopped",
    };
    y = section(c, y, "LocalSend", state);
    if l.peers.is_empty() {
        y = empty(c, y, "No peers announced on this network yet");
    }
    for p in &l.peers {
        c.card(Rect::new(L, y, IW, 32.0));
        c.dot(L + 17.0, y + 16.0, 4.0, pal.ok);
        c.text(Rect::new(L + 32.0, y, 180.0, 32.0), &*p.alias, Font::UiBold, pal.text, Align::Left);
        c.text(Rect::new(L + 218.0, y, 150.0, 32.0), &*p.device_model, Font::Small, pal.muted, Align::Left);
        let addr = format!("{}:{}", p.ip, p.port);
        c.text(Rect::new(R - 172.0, y, 160.0, 32.0), addr, Font::Mono, pal.muted, Align::Right);
        y += 38.0;
    }
    let row = [
        btn("Open LocalSend", if l.installed { lux } else { pal.muted }, false, HubAction::OpenLocalSend),
        btn("Receive Folder", pal.text, false, HubAction::ReceiveFolder),
    ];
    buttons(c, y, 30.0, row)
}
