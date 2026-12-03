//! Dedicated gaming hub: session status, system switches, frame pacing, the RTSS frame cap and the
//! game library. Calm by default: one primary action at most, semantic ink only where it asks for
//! action (a per-game RTSS override, app detection off), never raw exe names or paths.

use std::cell::RefCell;

use super::*;
use crate::bar_ui::game_label;
use aether_types::{DiscoveredGame, FpsSource, FramePacingStats, GameLauncherKind, HelperState, RtssLive, RtssOverride};

/// Group (level 1) radius.
const CARD_R: f32 = 12.0;
/// Library row with a detail line.
const ROW_H: f32 = 54.0;
const PAD: f32 = 16.0;
const CONTROL_H: f32 = 30.0;
/// A running game that RTSS has not hooked for this long gets the Stealth hint.
const UNHOOKED_HINT_SECS: i64 = 20;
/// Frame-time strip: bar width, height and the frame time that fills it.
const STRIP_BAR_W: f32 = 2.0;
const STRIP_H: f32 = 40.0;
const STRIP_MAX_MS: f32 = 50.0;
/// A frame this slow is a hitch (matches `aether_games::pacing::HITCH_US`).
const HITCH_MS: f32 = 100.0;

pub fn build(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    y = hero(c, v, y);
    y = system(c, v, y);
    y = pacing(c, v, y);
    y = caps(c, v, y);
    library(c, v, y)
}

/// Level-1 group: one fill step, no stroke.
fn group(c: &mut C, r: Rect) {
    let bg = c.pal.pill_bg;
    c.fill(r, CARD_R, bg);
}

/// 1 device px separator at 50% border, inset to the text column.
fn separator(c: &mut C, x: f32, y: f32, w: f32) {
    let color = ThemePalette::with_alpha(c.pal.border, 0x80);
    c.fill(Rect::new(x, y, w, 1.0), 0.0, color);
}

fn hero(c: &mut C, v: &HubView, y: f32) -> f32 {
    let pal = c.pal;
    let r = Rect::new(L, y, IW, 60.0);
    group(c, r);
    let active = v.game.active_game.as_deref();
    let tint = if active.is_some() { pal.ok } else { pal.muted };
    c.text(Rect::new(L + 12.0, y, 30.0, 60.0), tab_icon(HubTab::Gaming), Font::Icon, tint, Align::Center);
    let name = match active {
        Some(exe) => running_game(v).map_or_else(|| game_label(exe).to_string(), |g| g.name.clone()),
        None => "No game running".into(),
    };
    // Live numbers live in Frame pacing; the hero only says what is running.
    let detail = match active {
        Some(_) => running_game(v).map_or("Playing now", |g| store(g.launcher)).to_string(),
        None => "Start a game and its stats show up here".to_string(),
    };
    let status = if active.is_some() { "Playing" } else { "Standby" };
    let text_w = IW - 54.0 - 260.0;
    c.text(Rect::new(L + 54.0, y + 9.0, text_w, 22.0), name, Font::UiBold, pal.text, Align::Left);
    c.text(Rect::new(L + 54.0, y + 32.0, text_w, 18.0), detail, Font::Small, pal.muted, Align::Left);
    c.text(Rect::new(R - 252.0, y + 9.0, 240.0, 22.0), status, Font::Small, tint, Align::Right);
    let bar = match v.bar_off_primary {
        Some(dev) => format!("OLED clean · bar on {dev}"),
        None => "Bar is on the primary display".to_string(),
    };
    c.text(Rect::new(R - 252.0, y + 32.0, 240.0, 18.0), bar, Font::Small, pal.muted, Align::Right);
    y + 60.0 + GAP
}

fn system(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    let g = v.game;
    y = section(c, y, "System", &g.power_plan_name);
    let plan = g.power_plan_name.to_ascii_lowercase();
    let (bal, high) = (plan.contains("balanced"), plan.contains("high"));
    let tint = |on: bool, color: u32| if on { color } else { pal.text };
    let mode = if g.game_mode_enabled { "Game Mode: On" } else { "Game Mode: Off" };
    let row = [
        btn(mode, tint(g.game_mode_enabled, pal.ok), g.game_mode_enabled, HubAction::GameMode),
        btn("Balanced", tint(bal, lux), bal, HubAction::PlanBalanced),
        btn("High performance", tint(high, lux), high, HubAction::PlanHighPerf),
        btn("Trim idle RAM", pal.text, false, HubAction::TrimRam),
    ];
    buttons(c, y, CONTROL_H, row)
}

/// FPS number, or a dash while nothing was sampled.
fn fps(v: f32) -> String {
    if v > 0.0 && v.is_finite() {
        format!("{v:.0}")
    } else {
        "–".into()
    }
}

/// Cap / rate text: whole numbers plain, fractional caps (59.94) with two decimals.
fn fps_text(v: f32) -> String {
    if (v - v.round()).abs() < 0.005 {
        format!("{v:.0}")
    } else {
        format!("{v:.2}")
    }
}

/// Right label of the pacing section: where the numbers come from and over what window.
fn pacing_source(p: &FramePacingStats) -> String {
    let window = p.window_secs.round().clamp(1.0, 30.0);
    match p.source {
        FpsSource::RtssNative => "RTSS benchmark".into(),
        _ if p.sample_count == 0 => "Waiting for frames".into(),
        FpsSource::PresentMon => format!("PresentMon · last {window:.0} s"),
        _ => format!("RTSS · last {window:.0} s"),
    }
}

/// Average frame time in ms (from the stats, else from the average FPS).
fn avg_frame_ms(p: &FramePacingStats) -> f32 {
    if p.frame_time_ms > 0.0 && p.frame_time_ms.is_finite() {
        p.frame_time_ms
    } else if p.avg_fps > 0.0 && p.avg_fps.is_finite() {
        1000.0 / p.avg_fps
    } else {
        0.0
    }
}

/// `avg / p99 ms`, or a dash before the first frames.
fn frame_time_text(p: &FramePacingStats) -> String {
    let avg = avg_frame_ms(p);
    if p.sample_count == 0 || avg <= 0.0 {
        return "–".into();
    }
    format!("{avg:.1} / {:.1} ms", p.p99_frame_ms)
}

/// `Worst 512 ms · 3 hitches in 30 s`.
fn worst_line(p: &FramePacingStats) -> String {
    let window = p.window_secs.round().clamp(1.0, 30.0);
    let noun = if p.hitch_count == 1 { "hitch" } else { "hitches" };
    format!("Worst {:.0} ms · {} {noun} in {window:.0} s", p.max_frame_ms, p.hitch_count)
}

/// Ink of one strip bar: crit at a hitch, warn above twice the average, else quiet.
fn strip_ink(pal: &ThemePalette, ms: f32, avg_ms: f32) -> u32 {
    if ms >= HITCH_MS {
        pal.crit
    } else if avg_ms > 0.0 && ms > 2.0 * avg_ms {
        pal.warn
    } else {
        ThemePalette::with_alpha(pal.muted, 0xA0)
    }
}

/// Last 120 frame times as flat 2 px bars, bottom-aligned, height clamped at 50 ms.
fn strip(c: &mut C, p: &FramePacingStats, r: Rect) {
    let pal = c.pal;
    let n = p.strip.len().min(aether_games::pacing::STRIP_LEN);
    if n == 0 {
        return;
    }
    let pitch = r.w / aether_games::pacing::STRIP_LEN as f32;
    let avg = avg_frame_ms(p);
    // Newest frame on the right.
    let first = aether_games::pacing::STRIP_LEN - n;
    for (i, &tenths) in p.strip[p.strip.len() - n..].iter().enumerate() {
        let ms = f32::from(tenths) / 10.0;
        let h = (ms.min(STRIP_MAX_MS) / STRIP_MAX_MS * r.h).max(1.0);
        let x = r.x + pitch * (first + i) as f32;
        c.fill(Rect::new(x, r.bottom() - h, STRIP_BAR_W, h), 0.0, strip_ink(&pal, ms, avg));
    }
}

fn pacing(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    let p = &v.game_state.pacing;
    let sampled = p.sample_count > 0;
    y = section(c, y, "Frame pacing", &pacing_source(p));
    let strip_rows = if sampled { STRIP_H + 8.0 + 26.0 } else { 0.0 };
    let h = 68.0 + strip_rows + 44.0;
    let r = Rect::new(L, y, IW, h);
    group(c, r);

    // A weak 1% low is the one number that asks for attention.
    let low_tint = if sampled && p.one_percent_low_fps < 0.6 * p.avg_fps { pal.warn } else { lux };
    let stats = [
        ("Live", fps(p.live_fps), pal.text, 1.0),
        ("Average", fps(p.avg_fps), pal.accent, 1.0),
        ("1% low", fps(p.one_percent_low_fps), low_tint, 1.0),
        ("0.1% low", fps(p.point_one_percent_low_fps), pal.text, 1.0),
        ("Frame time", frame_time_text(p), pal.text, 1.6),
    ];
    let unit = (IW - 2.0 * PAD) / stats.iter().map(|s| s.3).sum::<f32>();
    let mut x = L + PAD;
    for (label, value, color, span) in stats {
        let w = unit * span;
        c.text(Rect::new(x, y + 10.0, w - 8.0, 16.0), label, Font::Small, pal.muted, Align::Left);
        c.text(Rect::new(x, y + 28.0, w - 4.0, 30.0), value, Font::MonoBig, color, Align::Left);
        x += w;
    }
    let mut ry = y + 68.0;
    if sampled {
        strip(c, p, Rect::new(L + PAD, ry, IW - 2.0 * PAD, STRIP_H));
        ry += STRIP_H + 8.0;
        c.text(Rect::new(L + PAD, ry, IW - 2.0 * PAD, 18.0), worst_line(p), Font::Small, pal.muted, Align::Left);
        ry += 26.0;
    }

    let hold = if p.cap_holding_pct.is_finite() { p.cap_holding_pct.clamp(0.0, 100.0) } else { 0.0 };
    let (label, value, tint) = match p.target_cap_fps.filter(|f| *f > 0) {
        Some(cap) => {
            let tint = match hold {
                h if h >= 95.0 => pal.ok,
                h if h >= 80.0 => pal.warn,
                _ => pal.crit,
            };
            (format!("Holding the {cap} FPS cap"), format!("{hold:.0}%"), tint)
        }
        None => ("No FPS cap set".to_string(), "–".to_string(), pal.muted),
    };
    c.text(Rect::new(L + PAD, ry, IW - 110.0, 18.0), label, Font::Small, pal.text, Align::Left);
    c.text(Rect::new(R - PAD - 70.0, ry, 70.0, 18.0), value, Font::Mono, tint, Align::Right);
    let pct = if p.target_cap_fps.is_some() { hold } else { 0.0 };
    c.progress(Rect::new(L + PAD, ry + 24.0, IW - 2.0 * PAD, 6.0), pct, tint);
    y + h + GAP
}

/// Refresh-derived cap: the published one, else the configured margin below the refresh rate.
fn recommended_cap(v: &HubView) -> Option<u32> {
    let s = v.game_state;
    match (s.recommended_cap_fps, s.display_refresh_hz) {
        (0, 0) => None,
        (0, hz) => Some(hz.saturating_sub(v.cfg.gaming.auto_cap_margin_hz).max(30)),
        (cap, _) => Some(cap),
    }
}

fn rtss_running(v: &HubView) -> bool {
    v.game.rtss_running || v.game_state.rtss.running
}

fn rtss_installed(v: &HubView) -> bool {
    v.game_state.rtss.installed || rtss_running(v)
}

/// Cap RTSS actually enforces when it is installed (Global profile), else the configured intent.
fn current_cap(v: &HubView) -> u32 {
    let rtss = &v.game_state.rtss;
    if rtss_installed(v) {
        rtss.global_limit.filter(|l| l.is_finite() && *l > 0.0).map_or(0, |l| l.round() as u32)
    } else {
        v.game_state.pacing.target_cap_fps.or(v.cfg.gaming.default_fps_cap).unwrap_or(0)
    }
}

/// One muted line describing the Global profile, `None` without RTSS.
fn global_line(rtss: &RtssLive) -> Option<String> {
    if !rtss.installed && !rtss.running {
        return None;
    }
    let cap = rtss.global_limit.filter(|l| l.is_finite() && *l > 0.0);
    Some(match (cap, rtss.global_from_template) {
        (Some(l), false) => format!("Global cap: {} FPS (RTSS)", fps_text(l)),
        (Some(l), true) => format!("Global cap: {} FPS (RTSS default)", fps_text(l)),
        (None, true) => "Uncapped · no Global profile yet".into(),
        (None, false) => "Uncapped · RTSS Global profile".into(),
    })
}

/// The single primary action of the cap section, if any.
fn primary(v: &HubView) -> Option<(&'static str, HubAction)> {
    if !rtss_installed(v) {
        None
    } else if !rtss_running(v) {
        Some(("Launch RTSS", HubAction::LaunchRtss))
    } else if v.game_state.rtss.helper == HelperState::Missing {
        Some(("Set up helper", HubAction::RtssSetupHelper))
    } else {
        None
    }
}

/// Configured cap that RTSS does not enforce (no Global profile limit), if any.
fn unapplied_cap(v: &HubView) -> Option<u32> {
    let want = v.cfg.gaming.default_fps_cap.filter(|c| *c > 0)?;
    let enforced = v.game_state.rtss.global_limit.is_some_and(|l| l.is_finite() && l > 0.0);
    (rtss_installed(v) && !enforced).then_some(want)
}

/// Cap presets: the refresh-derived one first, a preset equal to it is never listed twice.
fn presets(v: &HubView) -> Vec<(String, u32)> {
    let auto = recommended_cap(v);
    let mut list: Vec<(String, u32)> = auto.map(|cap| (format!("{cap} · VRR"), cap)).into_iter().collect();
    list.extend([60, 120, 144].into_iter().filter(|f| Some(*f) != auto).map(|f| (f.to_string(), f)));
    list.push(("Off".into(), 0));
    list
}

fn caps(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let pal = c.pal;
    let rtss = &v.game_state.rtss;
    let status = match (rtss_installed(v), rtss_running(v)) {
        (false, _) => "RTSS isn't installed",
        (true, true) => "RTSS running",
        (true, false) => "RTSS not running",
    };
    y = section(c, y, "Frame cap", status);
    if let Some(line) = global_line(rtss) {
        c.text(Rect::new(L, y, IW, 18.0), line, Font::Small, pal.muted, Align::Left);
        y += 18.0 + GAP;
    }

    let current = current_cap(v);
    let list = presets(v);
    let seg_w = list.iter().map(|(l, _)| (v.measure)(l, Font::UiBold).ceil() + 24.0).fold(56.0, f32::max);
    let primary = primary(v);
    let has_primary = primary.is_some();
    let primary_w = primary.as_ref().map_or(0.0, |(l, _)| (v.measure)(l, Font::Small).ceil() + 28.0);
    let room = IW - if primary.is_some() { primary_w + 12.0 } else { 0.0 };
    let seg = Rect::new(L, y, (seg_w * list.len() as f32 + 4.0).min(room), CONTROL_H);
    let items: Vec<(&str, bool, HubAction)> =
        list.iter().map(|(l, cap)| (l.as_str(), *cap == current, HubAction::SetRtssCap(*cap))).collect();
    c.segmented(seg, &items);
    if let Some((label, action)) = primary {
        let r = Rect::new(R - primary_w, y, primary_w, CONTROL_H);
        c.button(r, label, Font::Small, pal.accent, false, action);
    }
    y += CONTROL_H + GAP;

    if let Some(cap) = unapplied_cap(v) {
        let apply = "Apply";
        let w = (v.measure)(apply, Font::Small).ceil() + 28.0;
        let msg = format!("{cap} FPS cap isn't applied");
        c.text(Rect::new(L, y, IW - w - 12.0, CONTROL_H), msg, Font::Ui, pal.text, Align::Left);
        // The window's one primary action, unless RTSS itself still needs launching or a helper.
        let tint = if !has_primary { pal.accent } else { pal.text };
        c.button(Rect::new(R - w, y, w, CONTROL_H), apply, Font::Small, tint, false, HubAction::SetRtssCap(cap));
        y += CONTROL_H + 4.0;
        let game = running_game(v).map(|g| g.name.clone()).or_else(|| v.game.active_game.as_deref().map(|g| game_label(g).to_string()));
        let note = match game {
            Some(name) => format!("Use one limiter: set {name}'s in-game cap to its max."),
            None => "Use one limiter: set the game's in-game cap to its max.".to_string(),
        };
        c.text(Rect::new(L, y, IW, 18.0), note, Font::Small, pal.muted, Align::Left);
        y += 18.0 + GAP;
    }

    if rtss_installed(v) && rtss.detection_level == Some(0) {
        let fix = "Turn on";
        let w = (v.measure)(fix, Font::Small).ceil() + 24.0;
        let msg = "App detection is off, so games are never capped";
        c.text(Rect::new(L, y, IW - w - 12.0, 26.0), msg, Font::Small, pal.warn, Align::Left);
        c.button(Rect::new(R - w, y, w, 26.0), fix, Font::Small, pal.text, false, HubAction::RtssFixDetection);
        y += 26.0 + GAP;
    }
    y
}

fn store(kind: GameLauncherKind) -> &'static str {
    match kind {
        GameLauncherKind::Steam => "Steam",
        GameLauncherKind::Epic => "Epic Games",
        GameLauncherKind::HoYoPlay => "HoYoPlay",
        GameLauncherKind::Custom => "Custom",
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Library entry of the running executable.
fn running_game<'a>(v: &HubView<'a>) -> Option<&'a DiscoveredGame> {
    let exe = file_name(v.game.active_game.as_deref()?);
    v.game_state.discovered.iter().find(|g| file_name(&g.exe_name).eq_ignore_ascii_case(exe))
}

/// Live FPS of `exe` while RTSS hooks it.
fn hooked_fps(rtss: &RtssLive, exe: &str) -> Option<f32> {
    rtss.hooked.iter().find(|h| file_name(&h.exe).eq_ignore_ascii_case(exe)).map(|h| h.fps)
}

/// Per-game profile whose own `Limit` overrides Global (e.g. `Limit=0` in `<exe>.cfg`).
fn override_for<'a>(rtss: &'a RtssLive, exe: &str) -> Option<&'a RtssOverride> {
    let global = rtss.global_limit.filter(|l| l.is_finite()).unwrap_or(0.0);
    rtss.overrides
        .iter()
        .find(|o| o.exe.eq_ignore_ascii_case(exe))
        .filter(|o| o.limit.is_some_and(|l| (l - global).abs() >= 0.5))
}

thread_local! {
    /// `(exe, first seen running but unhooked)`; UI-thread state for the Stealth hint delay.
    static UNHOOKED_SINCE: RefCell<Option<(String, i64)>> = const { RefCell::new(None) };
}

/// `true` once the active `exe` has run unhooked under a running RTSS for 20 s.
fn unhooked_long(v: &HubView, exe: &str) -> bool {
    let active = v.game.active_game.as_deref().map(file_name);
    let waiting = rtss_running(v)
        && active.is_some_and(|a| a.eq_ignore_ascii_case(exe))
        && hooked_fps(&v.game_state.rtss, exe).is_none();
    UNHOOKED_SINCE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if !waiting {
            if slot.as_ref().is_some_and(|(e, _)| e.eq_ignore_ascii_case(exe)) {
                *slot = None;
            }
            return false;
        }
        match slot.as_ref() {
            Some((e, since)) if e.eq_ignore_ascii_case(exe) => v.now - since >= UNHOOKED_HINT_SECS,
            _ => {
                *slot = Some((exe.to_string(), v.now));
                false
            }
        }
    })
}

/// Cap state of a hooked game: the Global cap RTSS applies to it.
fn cap_state(rtss: &RtssLive) -> String {
    match rtss.global_limit.filter(|l| l.is_finite() && *l > 0.0) {
        Some(l) => format!("RTSS · capped at {} FPS", fps_text(l)),
        None => "RTSS · uncapped".into(),
    }
}

/// Detail line of a library row and its ink. A per-game override also yields a "Use Global cap"
/// control (third element).
fn row_detail(
    v: &HubView,
    pal: &ThemePalette,
    g: &DiscoveredGame,
    running: bool,
) -> (String, u32, Option<HubAction>) {
    let rtss = &v.game_state.rtss;
    let exe = file_name(&g.exe_name);
    if let Some(o) = override_for(rtss, exe) {
        let own = o.limit.filter(|l| *l > 0.0).map_or("uncapped".to_string(), |l| format!("at {} FPS", fps_text(l)));
        let msg = format!("Its RTSS profile keeps it {own}");
        return (msg, pal.warn, Some(HubAction::UseGlobalCap(exe.to_string())));
    }
    if running {
        return match hooked_fps(rtss, exe) {
            Some(_) => (cap_state(rtss), pal.muted, None),
            None => ("Playing".to_string(), pal.muted, None),
        };
    }
    (store(g.launcher).to_string(), pal.muted, None)
}

fn library(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let pal = c.pal;
    let games = &v.game_state.discovered;
    y = section(c, y, "Library", &format!("{} installed", games.len()));
    if games.is_empty() {
        return empty(c, y, "No Steam, Epic or HoYoPlay games found. Add folders in Settings.");
    }
    let running = running_game(v).map(|g| g.id.as_str());
    let r = Rect::new(L, y, IW, ROW_H * games.len() as f32);
    group(c, r);
    for (i, g) in games.iter().enumerate() {
        let row = Rect::new(L, y + ROW_H * i as f32, IW, ROW_H);
        if i > 0 {
            separator(c, row.x + PAD, row.y, row.w - PAD);
        }
        let on = running == Some(g.id.as_str());
        let exe = file_name(&g.exe_name).to_string();
        let (detail, ink, fix) = row_detail(v, &pal, g, on);
        // Right side: secondary controls only, right to left.
        let mut controls: Vec<(&str, HubAction)> = Vec::new();
        if on {
            if unhooked_long(v, &exe) {
                controls.push(("Not hooked — try Stealth", HubAction::RtssToggleStealth(exe.clone())));
            }
        } else if !g.launch_uri.is_empty() {
            controls.push(("Launch", HubAction::LaunchGame(g.launch_uri.clone())));
        }
        if let Some(a) = fix {
            controls.push(("Use Global cap", a));
        }
        let mut right = row.right() - PAD;
        for (label, action) in controls {
            let w = (v.measure)(label, Font::Small).ceil() + 24.0;
            let b = Rect::new(right - w, row.y + (ROW_H - 28.0) / 2.0, w, 28.0);
            c.button(b, label, Font::Small, pal.text, false, action);
            right = b.x - 8.0;
        }
        let text_w = (right - 4.0 - (row.x + PAD)).max(0.0);
        let title_font = if on { Font::UiBold } else { Font::Ui };
        c.text(Rect::new(row.x + PAD, row.y + 8.0, text_w, 20.0), &*g.name, title_font, pal.text, Align::Left);
        c.text(Rect::new(row.x + PAD, row.y + 29.0, text_w, 18.0), detail, Font::Small, ink, Align::Left);
    }
    y + r.h + GAP
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Cmd;
    use aether_types::*;

    struct Data {
        cfg: Config,
        snap: SystemSnapshot,
        game: GameStatus,
        state: GameState,
        pomo: PomodoroSnapshot,
        ai: AiUsageSnapshot,
        schedule: ScheduleSnapshot,
        obs: ObsSnapshot,
        vpn: VpnSnapshot,
        devices: DevicesSnapshot,
        localsend: LocalSendSnapshot,
        files: FilesHubSnapshot,
        mixer: AudioMixerSnapshot,
        now: i64,
    }

    fn measure(s: &str, _: Font) -> f32 {
        s.chars().count() as f32 * 6.0
    }

    fn vu(_: &str) -> f32 {
        0.0
    }

    fn game(id: &str, name: &str, exe: &str, uri: &str, launcher: GameLauncherKind) -> DiscoveredGame {
        DiscoveredGame {
            id: id.into(),
            name: name.into(),
            exe_name: exe.into(),
            launch_uri: uri.into(),
            launcher,
            ..Default::default()
        }
    }

    impl Data {
        fn new() -> Self {
            let state = GameState {
                discovered: vec![
                    game("1", "Zenless Zone Zero", "ZenlessZoneZero.exe", "hyp://zzz", GameLauncherKind::HoYoPlay),
                    game("2", "Wuthering Waves", "Client-Win64-Shipping.exe", "", GameLauncherKind::Custom),
                    game("3", "Hades II", "Hades2.exe", "steam://rungameid/1145350", GameLauncherKind::Steam),
                    game("4", "Alan Wake 2", "AlanWake2.exe", "com.epicgames.launcher://x", GameLauncherKind::Epic),
                ],
                pacing: FramePacingStats {
                    avg_fps: 140.6,
                    one_percent_low_fps: 117.2,
                    p99_frame_ms: 8.53,
                    stutter_count: 3,
                    sample_count: 600,
                    target_cap_fps: Some(141),
                    cap_holding_pct: 97.0,
                    ..Default::default()
                },
                display_refresh_hz: 144,
                recommended_cap_fps: 141,
                rtss: RtssLive {
                    installed: true,
                    running: true,
                    helper: HelperState::Ready,
                    global_limit: Some(141.0),
                    ..Default::default()
                },
                ..Default::default()
            };
            Self {
                cfg: Config::default(),
                snap: SystemSnapshot::default(),
                game: GameStatus { rtss_running: true, power_plan_name: "Balanced".into(), ..Default::default() },
                state,
                pomo: PomodoroSnapshot::default(),
                ai: AiUsageSnapshot::default(),
                schedule: ScheduleSnapshot::default(),
                obs: ObsSnapshot::default(),
                vpn: VpnSnapshot::default(),
                devices: DevicesSnapshot::default(),
                localsend: LocalSendSnapshot::default(),
                files: FilesHubSnapshot::default(),
                mixer: AudioMixerSnapshot::default(),
                now: 1_796_000_000,
            }
        }

        fn playing_zzz(mut self, hooked_fps: Option<f32>) -> Self {
            self.game.active_game = Some("C:\\Games\\ZZZ\\ZenlessZoneZero.exe".into());
            self.state.rtss.hooked = hooked_fps
                .map(|fps| RtssHookedApp { pid: 42, exe: "ZenlessZoneZero.exe".into(), fps, api: 1, x64: true })
                .into_iter()
                .collect();
            self
        }

        fn view(&self) -> HubView<'_> {
            HubView {
                tab: HubTab::Gaming,
                cfg: &self.cfg,
                snapshot: &self.snap,
                shots: &[],
                media: &[],
                clipboard: &[],
                game: &self.game,
                game_state: &self.state,
                media_tab: MediaFilter::default(),
                media_preview: None,
                locked: false,
                pomodoro: &self.pomo,
                ai: &self.ai,
                ai_busy: false,
                schedule: &self.schedule,
                schedule_busy: false,
                obs: &self.obs,
                obs_collections: &[],
                obs_pick: (None, None),
                overlay_on: false,
                vpn: &self.vpn,
                devices: &self.devices,
                localsend: &self.localsend,
                files: &self.files,
                files_filter: FilesFilter::default(),
                browse_dir: None,
                browse_entries: &[],
                selected_paths: &[],
                mixer: &self.mixer,
                drag: None,
                vu: &vu,
                notes: &[],
                input: "",
                input_focused: false,
                armed_kill: None,
                toast: None,
                bar_off_primary: Some("DISPLAY2"),
                now: self.now,
                measure: &measure,
            }
        }

        fn canvas(&self) -> C {
            super::super::build(&self.view(), 6000.0, 0.0, None).0
        }
    }

    fn actions(c: &C) -> Vec<HubAction> {
        c.hits.iter().map(|(_, a)| a.clone()).collect()
    }

    fn texts(c: &C) -> Vec<String> {
        c.cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Text { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    fn text_cmd(c: &C, want: &str) -> Option<(Font, u32)> {
        c.cmds.iter().find_map(|cmd| match cmd {
            Cmd::Text { text, font, color, .. } if &**text == want => Some((*font, *color)),
            _ => None,
        })
    }

    fn caps(a: &[HubAction]) -> Vec<u32> {
        a.iter()
            .filter_map(|a| match a {
                HubAction::SetRtssCap(f) => Some(*f),
                _ => None,
            })
            .collect()
    }

    fn reset_hint() {
        UNHOOKED_SINCE.with(|s| *s.borrow_mut() = None);
    }

    #[test]
    fn copy_is_sentence_case_without_kickers_or_tiny_type() {
        let d = Data::new().playing_zzz(Some(140.8));
        let c = d.canvas();
        let t = texts(&c);
        for gone in ["PLAYING", "IDLE", "STEAM", "EPIC", "HOYO", "CUSTOM"] {
            assert!(!t.iter().any(|x| x == gone), "{gone} is an all-caps kicker");
        }
        for want in ["Playing", "Steam", "Epic Games", "Frame cap", "Library", "Average", "1% low", "0.1% low", "Frame time"] {
            assert!(t.iter().any(|x| x == want), "missing {want}");
        }
        assert_eq!(text_cmd(&c, "Average").unwrap().0, Font::Small, "stat labels are Small");
        let start = c.cmds.iter().position(|c| matches!(c, Cmd::PushClip(_))).unwrap();
        assert!(
            !c.cmds[start..].iter().any(|c| matches!(c, Cmd::Text { font: Font::Tiny, .. })),
            "Tiny is for keycaps only"
        );
        let idle = Data::new().canvas();
        assert!(texts(&idle).iter().any(|x| x == "Standby"));
    }

    #[test]
    fn never_shows_exe_names_or_paths() {
        let d = Data::new().playing_zzz(None);
        for t in texts(&d.canvas()) {
            assert!(!t.to_ascii_lowercase().contains(".exe"), "raw exe name: {t}");
            assert!(!t.contains('\\'), "raw path: {t}");
        }
    }

    #[test]
    fn groups_are_unstroked_and_radii_follow_the_scale() {
        let c = Data::new().canvas();
        let start = c.cmds.iter().position(|c| matches!(c, Cmd::PushClip(_))).unwrap();
        for cmd in &c.cmds[start..] {
            if let Cmd::Fill { rect, radius, .. } | Cmd::Stroke { rect, radius, .. } = cmd {
                assert!(*radius <= rect.w.min(rect.h) * 0.4 + 0.001, "{rect:?} r={radius}");
            }
        }
        let card_strokes = c.cmds[start..]
            .iter()
            .filter(|c| matches!(c, Cmd::Stroke { radius, .. } if *radius >= CARD_R))
            .count();
        assert_eq!(card_strokes, 0, "groups are a fill step, not a border");
    }

    #[test]
    fn global_cap_line_reads_the_live_profile() {
        let mut r = RtssLive { installed: true, global_limit: Some(141.0), ..Default::default() };
        assert_eq!(global_line(&r).unwrap(), "Global cap: 141 FPS (RTSS)");
        r.global_limit = Some(59.94);
        assert_eq!(global_line(&r).unwrap(), "Global cap: 59.94 FPS (RTSS)");
        r.global_limit = Some(0.0);
        r.global_from_template = true;
        assert_eq!(global_line(&r).unwrap(), "Uncapped · no Global profile yet");
        r.global_from_template = false;
        assert_eq!(global_line(&r).unwrap(), "Uncapped · RTSS Global profile");
        assert_eq!(global_line(&RtssLive::default()), None);

        let mut d = Data::new();
        let t = texts(&d.canvas());
        assert!(t.iter().any(|x| x == "Global cap: 141 FPS (RTSS)"));
        let (font, color) = text_cmd(&d.canvas(), "Global cap: 141 FPS (RTSS)").unwrap();
        assert_eq!((font, color), (Font::Small, d.cfg.theme.palette().muted));
        d.state.rtss = RtssLive::default();
        d.game.rtss_running = false;
        assert!(!texts(&d.canvas()).iter().any(|x| x.starts_with("Global cap")));
    }

    #[test]
    fn presets_are_one_segmented_control_selected_by_the_live_cap() {
        let mut d = Data::new();
        let c = d.canvas();
        assert_eq!(caps(&actions(&c)), vec![141, 60, 120, 144, 0]);
        // Selection is the thumb and ink alone: no weight shift.
        let pal = d.cfg.theme.palette();
        assert_eq!(text_cmd(&c, "141 · VRR").unwrap(), (Font::Small, pal.text), "live cap is the selected segment");
        assert_eq!(text_cmd(&c, "60").unwrap(), (Font::Small, pal.muted));
        // Segments share one row and take intrinsic width.
        let rects: Vec<Rect> =
            c.hits.iter().filter(|(_, a)| matches!(a, HubAction::SetRtssCap(_))).map(|(r, _)| *r).collect();
        assert!(rects.windows(2).all(|w| (w[0].y - w[1].y).abs() < 0.01 && w[0].right() <= w[1].x + 0.01));
        assert!(rects.last().unwrap().right() - rects[0].x < IW, "not stretched across the row");

        // RTSS reports uncapped: "Off" is selected even if config wants 141.
        d.state.rtss.global_limit = Some(0.0);
        d.cfg.gaming.default_fps_cap = Some(141);
        assert_eq!(text_cmd(&d.canvas(), "Off").unwrap(), (Font::Small, pal.text));

        // A preset equal to the recommendation is never listed twice; refresh derives it.
        // (The trailing 141 is the "cap isn't applied" Apply button: config wants 141, RTSS is off.)
        d.state.recommended_cap_fps = 120;
        assert_eq!(caps(&actions(&d.canvas())), vec![120, 60, 144, 0, 141]);
        d.state.recommended_cap_fps = 0;
        assert_eq!(caps(&actions(&d.canvas()))[0], 144 - d.cfg.gaming.auto_cap_margin_hz);
        d.state.display_refresh_hz = 0;
        assert_eq!(caps(&actions(&d.canvas())), vec![60, 120, 144, 0, 141]);
    }

    #[test]
    fn at_most_one_primary_button() {
        let primaries = |d: &Data| {
            actions(&d.canvas())
                .into_iter()
                .filter(|a| matches!(a, HubAction::LaunchRtss | HubAction::RtssSetupHelper))
                .collect::<Vec<_>>()
        };
        let mut d = Data::new();
        assert!(primaries(&d).is_empty(), "running + helper ready: nothing to do");

        d.state.rtss.helper = HelperState::Missing;
        assert_eq!(primaries(&d), vec![HubAction::RtssSetupHelper]);
        d.state.rtss.helper = HelperState::TaskInstalled;
        assert!(primaries(&d).is_empty(), "the task starts on demand");

        d.state.rtss.helper = HelperState::Missing;
        d.state.rtss.running = false;
        d.game.rtss_running = false;
        assert_eq!(primaries(&d), vec![HubAction::LaunchRtss], "RTSS first, then the helper");

        d.state.rtss.installed = false;
        assert!(primaries(&d).is_empty(), "nothing to launch without RTSS");
        assert!(texts(&d.canvas()).iter().any(|x| x == "RTSS isn't installed"));
    }

    #[test]
    fn hooked_game_shows_cap_state_and_a_calm_hero() {
        let d = Data::new().playing_zzz(Some(140.8));
        let c = d.canvas();
        let pal = d.cfg.theme.palette();
        let (_, color) = text_cmd(&c, "RTSS · capped at 141 FPS").expect("hooked row shows cap state");
        assert_eq!(color, pal.muted);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "HoYoPlay"), "hero detail is the store");
        assert!(!t.iter().any(|x| x.contains("fps · RTSS")), "no duplicate FPS in the hero");
        let a = actions(&c);
        assert!(!a.contains(&HubAction::LaunchGame("hyp://zzz".into())), "already running");
        assert!(!a.iter().any(|a| matches!(a, HubAction::RtssToggleStealth(_))));
        assert!(a.contains(&HubAction::LaunchGame("steam://rungameid/1145350".into())));
        assert_eq!(a.iter().filter(|a| matches!(a, HubAction::LaunchGame(_))).count(), 2, "no URI, no button");
    }

    #[test]
    fn warn_ink_only_for_a_real_per_game_override() {
        let mut d = Data::new();
        let pal = d.cfg.theme.palette();
        let warn_texts = |d: &Data| {
            d.canvas()
                .cmds
                .iter()
                .filter_map(|c| match c {
                    Cmd::Text { text, color, .. } if *color == pal.warn => Some(text.to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // A healthy 1% low is not a warning; nothing else may use warn either.
        assert!(warn_texts(&d).is_empty());

        // Same limit as Global is not an override.
        d.state.rtss.overrides =
            vec![RtssOverride { exe: "ZenlessZoneZero.exe".into(), limit: Some(141.0), stealth: None }];
        assert!(warn_texts(&d).is_empty());

        d.state.rtss.overrides[0].limit = Some(0.0);
        let w = warn_texts(&d);
        assert_eq!(w, vec!["Its RTSS profile keeps it uncapped".to_string()]);
        let c = d.canvas();
        let fix = HubAction::UseGlobalCap("ZenlessZoneZero.exe".into());
        assert_eq!(c.hits.iter().filter(|(_, a)| *a == fix).count(), 1, "the row hands the game back to Global");
        assert!(texts(&c).iter().any(|x| x == "Use Global cap"));

        d.state.rtss.overrides[0].limit = Some(60.0);
        assert_eq!(warn_texts(&d), vec!["Its RTSS profile keeps it at 60 FPS".to_string()]);
    }

    #[test]
    fn detection_off_is_actionable() {
        let mut d = Data::new();
        assert!(!actions(&d.canvas()).contains(&HubAction::RtssFixDetection));
        d.state.rtss.detection_level = Some(0);
        let c = d.canvas();
        assert!(actions(&c).contains(&HubAction::RtssFixDetection));
        let (_, color) = text_cmd(&c, "App detection is off, so games are never capped").unwrap();
        assert_eq!(color, d.cfg.theme.palette().warn);
        d.state.rtss.detection_level = Some(1);
        assert!(!actions(&d.canvas()).contains(&HubAction::RtssFixDetection));
    }

    #[test]
    fn stealth_hint_waits_twenty_seconds_unhooked() {
        reset_hint();
        let stealth = HubAction::RtssToggleStealth("ZenlessZoneZero.exe".into());
        let mut d = Data::new().playing_zzz(None);
        assert!(!actions(&d.canvas()).contains(&stealth), "first sighting");
        d.now += 19;
        assert!(!actions(&d.canvas()).contains(&stealth));
        d.now += 1;
        let c = d.canvas();
        assert!(actions(&c).contains(&stealth));
        assert!(texts(&c).iter().any(|x| x == "Not hooked — try Stealth"));

        // Hooking resets the timer.
        d = d.playing_zzz(Some(141.0));
        assert!(!actions(&d.canvas()).contains(&stealth));
        d = d.playing_zzz(None);
        d.now += 5;
        assert!(!actions(&d.canvas()).contains(&stealth), "timer restarted");

        // RTSS not running: no hint at all.
        reset_hint();
        d.game.rtss_running = false;
        d.state.rtss.running = false;
        d.now += 60;
        assert!(!actions(&d.canvas()).contains(&stealth));
        d.now += 60;
        assert!(!actions(&d.canvas()).contains(&stealth));
        reset_hint();
    }

    #[test]
    fn hits_are_disjoint_and_inside_the_content_column() {
        reset_hint();
        let mut variants = vec![Data::new(), Data::new().playing_zzz(Some(140.8)), Data::new().playing_zzz(None)];
        let mut d = Data::new().playing_zzz(None);
        d.state.rtss.overrides = vec![RtssOverride { exe: "Hades2.exe".into(), limit: Some(0.0), stealth: None }];
        d.state.rtss.detection_level = Some(0);
        d.state.rtss.helper = HelperState::Missing;
        variants.push(d);
        let mut empty = Data::new();
        empty.state = GameState::default();
        empty.game = GameStatus::default();
        variants.push(empty);
        for (n, d) in variants.iter().enumerate() {
            for h in [240.0, HEIGHT, 6000.0] {
                let (c, _) = super::super::build(&d.view(), h, 0.0, Some((300.0, 300.0)));
                for (i, (a, act)) in c.hits.iter().enumerate() {
                    if !matches!(act, HubAction::Tab(_)) {
                        assert!(a.x >= L - 0.01 && a.right() <= R + 0.01, "case {n}: {act:?} {a:?}");
                    }
                    for (b, other) in &c.hits[i + 1..] {
                        let overlap = a.intersect(b).filter(|r| r.w > 0.01 && r.h > 0.01);
                        assert!(overlap.is_none(), "case {n}: {act:?} overlaps {other:?}");
                    }
                }
            }
        }
        reset_hint();
    }

    #[test]
    fn empty_library_has_a_calm_placeholder() {
        let mut d = Data::new();
        d.state.discovered.clear();
        let t = texts(&d.canvas());
        assert!(t.iter().any(|x| x == "No Steam, Epic or HoYoPlay games found. Add folders in Settings."));
        assert!(t.iter().any(|x| x == "0 installed"));
    }

    #[test]
    fn pacing_row_has_five_cells_and_a_source_label() {
        let mut d = Data::new();
        d.state.pacing.window_secs = 30.0;
        d.state.pacing.frame_time_ms = 7.11;
        d.state.pacing.point_one_percent_low_fps = 96.4;
        d.state.pacing.live_fps = 140.2;
        let t = texts(&d.canvas());
        for want in ["Live", "Average", "1% low", "0.1% low", "Frame time", "140", "141", "117", "96", "7.1 / 8.5 ms"] {
            assert!(t.iter().any(|x| x == want), "missing {want}");
        }
        assert!(t.iter().any(|x| x == "RTSS · last 30 s"));
        for gone in ["Refresh", "Stutters", "144 Hz"] {
            assert!(!t.iter().any(|x| x == gone), "{gone} cell is gone");
        }
        d.state.pacing.source = FpsSource::RtssNative;
        assert!(texts(&d.canvas()).iter().any(|x| x == "RTSS benchmark"));
        d.state.pacing = FramePacingStats::default();
        let t = texts(&d.canvas());
        assert!(t.iter().any(|x| x == "Waiting for frames"));
        assert!(!t.iter().any(|x| x.starts_with("Worst")), "no strip or summary without frames");
    }

    #[test]
    fn strip_is_flat_bars_with_warn_and_crit_ink() {
        let mut d = Data::new();
        let pal = d.cfg.theme.palette();
        let mut ms10: Vec<u16> = vec![70; aether_games::pacing::STRIP_LEN];
        ms10[10] = 200; // 20 ms > 2 × 7 ms avg → warn
        ms10[20] = 1500; // 150 ms → crit, clamped at 50 ms tall
        d.state.pacing.frame_time_ms = 7.0;
        d.state.pacing.max_frame_ms = 150.0;
        d.state.pacing.hitch_count = 1;
        d.state.pacing.window_secs = 30.0;
        d.state.pacing.strip = ms10.into();
        let c = d.canvas();
        let bars: Vec<(Rect, u32)> = c
            .cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Fill { rect, radius, color } if (rect.w - STRIP_BAR_W).abs() < 0.01 && *radius == 0.0 => {
                    Some((*rect, *color))
                }
                _ => None,
            })
            .collect();
        assert_eq!(bars.len(), aether_games::pacing::STRIP_LEN);
        assert_eq!(bars[10].1, pal.warn);
        assert_eq!(bars[20].1, pal.crit);
        assert_eq!(bars.iter().filter(|b| b.1 == pal.warn || b.1 == pal.crit).count(), 2);
        assert!((bars[20].0.h - STRIP_H).abs() < 0.01, "clamped at 50 ms");
        assert!(bars.iter().all(|b| b.0.x >= L && b.0.right() <= R));
        assert!(bars.windows(2).all(|w| w[0].0.x < w[1].0.x), "oldest left, newest right");
        assert!(texts(&c).iter().any(|x| x == "Worst 150 ms · 1 hitch in 30 s"));
    }

    #[test]
    fn unapplied_cap_offers_apply_and_one_limiter_note() {
        let mut d = Data::new().playing_zzz(Some(90.0));
        d.cfg.gaming.default_fps_cap = Some(120);
        assert!(!texts(&d.canvas()).iter().any(|x| x.ends_with("isn't applied")), "Global holds a cap");
        d.state.rtss.global_limit = None;
        let c = d.canvas();
        let pal = d.cfg.theme.palette();
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "120 FPS cap isn't applied"));
        assert!(t.iter().any(|x| x == "Use one limiter: set Zenless Zone Zero's in-game cap to its max."));
        let apply = c.hits.iter().filter(|(_, a)| *a == HubAction::SetRtssCap(120)).count();
        assert!(apply >= 1);
        assert_eq!(text_cmd(&c, "Apply").unwrap().1, pal.accent, "primary when nothing else is");
        d.cfg.gaming.default_fps_cap = Some(0);
        assert!(!texts(&d.canvas()).iter().any(|x| x.ends_with("isn't applied")));
    }

    #[test]
    fn number_formatting() {
        assert_eq!(fps_text(141.0), "141");
        assert_eq!(fps_text(140.8), "140.80");
        assert_eq!(fps_text(59.94), "59.94");
        assert_eq!(fps(0.0), "–");
        assert_eq!(fps(f32::NAN), "–");
        assert_eq!(fps(140.6), "141");
    }
}
