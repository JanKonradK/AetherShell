//! Hardware endpoints and the per-app mixer.

use super::*;
use crate::scene::Cmd;
use aether_types::{AudioDeviceItem, AudioFlow};

const ROW: f32 = 58.0;

pub fn build(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let pal = c.pal;
    let media = [
        btn("Previous", pal.text, false, HubAction::MediaPrev),
        btn("Play / Pause", c.lux, false, HubAction::MediaPlayPause),
        btn("Next", pal.text, false, HubAction::MediaNext),
    ];
    y = buttons(c, y, 26.0, media);

    y = section(c, y, "Playback devices", "click a name to make it the default");
    y = devices(c, v, &v.mixer.outputs, y);
    y = section(c, y + 4.0, "Microphones", "");
    y = devices(c, v, &v.mixer.inputs, y);

    let count = format!("{} sessions", v.mixer.sessions.len());
    y = section(c, y + 4.0, "Per-app volume mixer", &count);
    if v.mixer.sessions.is_empty() {
        return empty(c, y, "No app is using the default output");
    }
    for s in &v.mixer.sessions {
        c.card(Rect::new(L, y, IW, ROW));
        let name = if s.display_name.is_empty() { &s.process_name } else { &s.display_name };
        c.text(Rect::new(L + 12.0, y + 5.0, 250.0, 20.0), &**name, Font::UiBold, pal.text, Align::Left);
        if s.process_name != *name {
            let r = Rect::new(L + 270.0, y + 5.0, IW - 340.0, 20.0);
            c.text(r, &*s.process_name, Font::Small, pal.muted, Align::Right);
        }
        controls(c, v, y, VolTarget::Session(s.id.clone()), s.volume_pct, s.muted, &s.id);
        y += ROW + 6.0;
    }
    y
}

fn devices(c: &mut C, v: &HubView, list: &[AudioDeviceItem], mut y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    if list.is_empty() {
        return empty(c, y, "No active device");
    }
    for d in list {
        let r = Rect::new(L, y, IW, ROW);
        c.card(r);
        let name = Rect::new(L, y, IW - 64.0, 28.0);
        if d.is_default {
            c.fill(r, 12.0, ThemePalette::with_alpha(lux, 0x1C));
        } else if c.hovered(&name) {
            c.fill(name.inset(2.0, 2.0), 4.0, pal.pill_hover);
        }
        c.dot(L + 17.0, y + 15.0, 4.0, if d.is_default { lux } else { pal.pill_hover });
        let color = if d.is_default { lux } else { pal.text };
        c.text(Rect::new(L + 28.0, y + 5.0, IW - 170.0, 20.0), &*d.name, Font::UiBold, color, Align::Left);
        if d.is_default {
            c.badge(Rect::new(R - 140.0, y + 6.0, 70.0, 17.0), "Default", lux);
        } else {
            c.hit(name, HubAction::SetDefault(d.id.clone()));
        }
        let target = VolTarget::Device { id: d.id.clone(), flow: d.flow };
        controls(c, v, y, target, d.volume_pct, d.muted, &d.id);
        y += ROW + 6.0;
    }
    y
}

/// Mute button, clickable slider with its meter underneath, and the percentage.
fn controls(c: &mut C, v: &HubView, y: f32, target: VolTarget, pct: u8, muted: bool, id: &str) {
    let pal = c.pal;
    let right = R;
    let pct = v.drag.filter(|(t, _)| **t == target).map_or(pct, |(_, p)| p);
    let capture = matches!(&target, VolTarget::Device { flow: AudioFlow::Capture, .. });
    let glyph = match (muted, capture) {
        (true, _) => icon::MUTED,
        (false, true) => icon::MIC,
        (false, false) => icon::SPEAKER,
    };
    let tint = if muted { pal.warn } else { pal.text };
    let mute = Rect::new(right - 56.0, y + 5.0, 46.0, 21.0);
    c.button(mute, glyph, Font::Icon, tint, muted, HubAction::Mute(target.clone()));

    let track = Rect::new(L + 12.0, y + 35.0, IW - 80.0, 6.0);
    c.progress(track, pct as f32, if muted { pal.muted } else { c.lux });
    let knob = track.x + track.w * pct.min(100) as f32 / 100.0;
    let hit = Rect::new(track.x, y + 29.0, track.w, 18.0);
    c.dot(knob, track.y + 3.0, if c.hovered(&hit) { 6.0 } else { 5.0 }, pal.text);
    c.text(Rect::new(right - 56.0, y + 28.0, 46.0, 20.0), format!("{pct}%"), Font::Mono, tint, Align::Right);
    let level = if muted { 0.0 } else { (v.vu)(id) };
    c.push(Cmd::VuMeter { rect: Rect::new(track.x, y + 49.0, track.w, 3.0), level, radius: 1.5 });
    c.hit(hit, HubAction::Volume(target));
}
