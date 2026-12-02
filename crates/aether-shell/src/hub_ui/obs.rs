//! OBS Studio control room: outputs, profiles, scenes, overlay and companion scripts.

use super::*;
use crate::bar_ui::game_label;

pub fn build(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    let o = v.obs;
    y = hero(c, v, y);

    let live = |on: bool, color: u32| if on { color } else { pal.text };
    let controls = [
        btn(if o.recording { "Stop Rec" } else { "Record" }, live(o.recording, pal.crit), o.recording, HubAction::ObsRecord),
        btn(if o.streaming { "End Stream" } else { "Stream" }, live(o.streaming, pal.crit), o.streaming, HubAction::ObsStream),
        btn("Replay Buffer", live(o.replay_active, pal.ok), o.replay_active, HubAction::ObsReplay),
        btn("Save Replay", lux, false, HubAction::ObsSaveReplay),
        btn("Input Overlay", live(v.overlay_on, lux), v.overlay_on, HubAction::Overlay),
    ];
    y = buttons(c, y, 30.0, controls);

    // Without a connection the chips choose what the next launch starts with.
    let connected = o.ws_connected;
    let current = Some(o.current_profile.as_str());
    let profile = if connected { current } else { v.obs_pick.0.or(current) };
    y = section(c, y, "Profiles", if connected { "click to switch" } else { "used on next launch" });
    y = if o.profiles.is_empty() {
        empty(c, y, "No OBS profile found")
    } else {
        let list = o.profiles.iter().map(|p| (p.as_str(), profile == Some(p.as_str())));
        chips(c, v, y, list, HubAction::ObsProfile)
    };
    if !v.obs_collections.is_empty() {
        y = section(c, y, "Scene collections", "used on next launch");
        let list = v.obs_collections.iter().map(|p| (p.as_str(), v.obs_pick.1 == Some(p.as_str())));
        y = chips(c, v, y, list, HubAction::ObsCollection);
    }
    if !o.scenes.is_empty() {
        y = section(c, y, "Scenes", "click to cut");
        let list = o.scenes.iter().map(|p| (p.as_str(), o.current_scene == *p));
        y = chips(c, v, y, list, HubAction::ObsScene);
    }
    automation(c, v, y)
}

fn hero(c: &mut C, v: &HubView, y: f32) -> f32 {
    let pal = c.pal;
    let o = v.obs;
    c.card(Rect::new(L, y, IW, 60.0));
    let (title, color) = match (o.running, o.ws_connected) {
        (_, true) if o.recording => ("Recording", pal.crit),
        (_, true) if o.streaming => ("Streaming", pal.crit),
        (_, true) if o.replay_active => ("Replay buffer armed", pal.ok),
        (_, true) => ("Connected", pal.ok),
        (true, false) => ("Running · not connected", pal.warn),
        (false, false) => ("OBS is not running", pal.muted),
    };
    c.dot(L + 19.0, y + 20.0, 5.0, color);
    c.text(Rect::new(L + 34.0, y + 9.0, 220.0, 22.0), title, Font::UiBold, pal.text, Align::Left);
    let (sub, sub_color) = match (&o.ws_error, &o.last_replay_saved) {
        (Some(e), _) => (e.clone(), pal.warn),
        (None, _) if !o.current_scene.is_empty() => (format!("Scene · {}", o.current_scene), pal.muted),
        (None, Some(p)) => (format!("Last replay · {p}"), pal.muted),
        (None, None) => ("OBS WebSocket v5".into(), pal.muted),
    };
    c.text(Rect::new(L + 34.0, y + 32.0, IW - 220.0, 18.0), sub, Font::Small, sub_color, Align::Left);
    if o.recording {
        let time = o.record_timecode.split('.').next().unwrap_or("");
        c.text(Rect::new(R - 280.0, y + 9.0, 100.0, 22.0), time, Font::Mono, pal.crit, Align::Right);
    }
    let x = R - 172.0;
    let dim = |on: bool| if on { pal.text } else { pal.muted };
    let (start, stop) = (Rect::new(x, y + 16.0, 78.0, 28.0), Rect::new(x + 84.0, y + 16.0, 78.0, 28.0));
    c.button(start, "Launch OBS", Font::Small, dim(!o.running), false, HubAction::ObsLaunch);
    c.button(stop, "Stop OBS", Font::Small, dim(o.running), false, HubAction::ObsStop);
    y + 68.0
}

fn automation(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let pal = c.pal;
    y = section(c, y, "Companion scripts & automation", v.game.active_game.as_deref().map_or("no game running", game_label));
    for p in &v.cfg.obs.game_profiles {
        let matched = v.obs.active_game_profile.as_deref() == Some(p.name.as_str());
        let r = Rect::new(L, y, IW, 48.0);
        c.card(r);
        c.text(Rect::new(L + 12.0, y + 5.0, 220.0, 20.0), &*p.name, Font::UiBold, pal.text, Align::Left);
        let exe = if p.process_name.is_empty() { "manual" } else { game_label(&p.process_name) };
        let parts = [exe, p.obs_profile.as_str(), p.obs_collection.as_str(), p.obs_scene.as_str()];
        let setup = parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        c.text(Rect::new(L + 12.0, y + 25.0, IW - 120.0, 17.0), setup, Font::Small, pal.muted, Align::Left);
        let mut x = R - 12.0;
        if let Some(s) = p.pre_script.as_ref().filter(|s| !s.trim().is_empty()) {
            x -= 84.0;
            let run = Rect::new(x, y + 11.0, 84.0, 26.0);
            c.button(run, "Run script", Font::Small, pal.text, false, HubAction::RunScript(s.clone()));
            x -= 6.0;
        }
        for (on, label, color) in [
            (matched, "Active", pal.ok),
            (p.auto_replay_buffer, "Auto replay", pal.muted),
            (p.enable_input_overlay, "Overlay", pal.muted),
        ] {
            let w = (v.measure)(label, Font::Tiny).ceil() + 16.0;
            if on && x - w > L + 236.0 {
                x -= w;
                c.badge(Rect::new(x, y + 6.0, w, 17.0), label, color);
                x -= 6.0;
            }
        }
        y += 54.0;
    }
    y
}
