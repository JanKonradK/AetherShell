//! Dedicated Gaming (+ conditional OBS) popover anchored below the Gaming / OBS top bar pill.
//!
//! - Shows live FPS / 1% low / frametime and quick RTSS cap controls when a game is running.
//! - Shows direct-launch Game Library (click launches immediately; right-click toggles direct
//!   `.exe` vs storefront launcher for that game).
//! - Folds OBS controls here ONLY when OBS is running or installed (hidden completely otherwise).

use std::cell::RefCell;

use aether_types::{
    DesignTokens, DiscoveredGame, GameState, GameStatus, ObsSnapshot, ThemePalette,
};
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{focus_ring, Button, ButtonStyle, ListRow, ListRowStyle, SectionHeader};

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 368.0;
const PAD: f32 = 16.0;
const IW: f32 = WIDTH - 2.0 * PAD;
const GAP: f32 = 8.0;
const GROUP_GAP: f32 = 16.0;
const GROUP_R: f32 = 12.0;
const ROW_H: f32 = 44.0;

const GLYPH_GAME: &str = "\u{E7FC}";
const GLYPH_OBS: &str = "\u{E714}";
const GLYPH_REC: &str = "\u{E7C8}";
const GLYPH_REPLAY: &str = "\u{E72C}";
const GLYPH_OVERLAY: &str = "\u{E765}";
const GLYPH_BOOST: &str = "\u{E945}";

#[derive(Debug, Clone, PartialEq)]
pub enum GamingAction {
    LaunchGame(String),
    ToggleDirect(String),
    RescanGames,
    ToggleGameMode,
    SetCap(Option<u32>),
    ObsRecord,
    ObsReplayToggle,
    ObsSaveReplay,
    ObsLaunch,
    ToggleOverlay,
    ObsScene(String),
    OpenGamingSettings,
}

pub struct GamingView<'a> {
    pub game: &'a GameStatus,
    pub state: &'a GameState,
    pub obs: &'a ObsSnapshot,
    pub obs_available: bool,
    pub overlay_on: bool,
    pub direct_overrides: &'a std::collections::HashMap<String, bool>,
    pub focused: Option<usize>,
    pub scroll: f32,
}

/// Effective direct-exe preference for `g`, honoring user overrides.
pub fn wants_direct_exe(g: &DiscoveredGame, overrides: &std::collections::HashMap<String, bool>) -> bool {
    if let Some(&forced) = overrides.get(&g.id) {
        return forced && !g.exe_path.is_empty();
    }
    g.prefer_direct_exe && !g.exe_path.is_empty()
}

/// Builds the Gaming (+ conditional OBS) flyout canvas in card-local DIPs.
pub fn build(v: &GamingView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<GamingAction>, f32) {
    let mut c: Canvas<GamingAction> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let muted = p.readable_muted(p.pill_bg);
    let hh = SectionHeader::height(tokens);
    let mut y = PAD - v.scroll;
    let mut focus_idx = 0usize;

    let mut draw_focus = |c: &mut Canvas<GamingAction>, r: Rect, radius: f32| {
        let idx = focus_idx;
        focus_idx += 1;
        if v.focused == Some(idx) {
            focus_ring(c, r.inset(1.0, 1.0), radius, p.accent);
        }
    };

    // 1. Live active game telemetry (when a game is running).
    if let Some(active) = v.game.active_game.as_deref().filter(|s| !s.is_empty()) {
        SectionHeader::new("Active game").draw(&mut c, Rect::new(PAD, y, IW, hh), None::<GamingAction>);
        y += hh;

        let pacing = &v.state.pacing;
        let fps = if pacing.live_fps > 0.5 { pacing.live_fps } else { pacing.avg_fps };
        let card_h = if v.game.rtss_running { 116.0 } else { 76.0 };
        let g = Rect::new(PAD, y, IW, card_h);
        c.fill(g, GROUP_R, p.pill_bg);

        let name = crate::bar_ui::game_label(active);
        c.text(Rect::new(PAD + 12.0, y + 10.0, IW - 110.0, 22.0), name, FontRole::BodyBold, p.text, Align::Left);
        if fps > 0.5 {
            let fps_txt = format!("{fps:.0} FPS");
            c.text(Rect::new(PAD + IW - 102.0, y + 8.0, 90.0, 26.0), fps_txt, FontRole::MonoBig, p.ok, Align::Right);
        }
        let mut meta = Vec::new();
        if pacing.one_percent_low_fps > 0.5 {
            meta.push(format!("1% low {:.0}", pacing.one_percent_low_fps));
        }
        if pacing.frame_time_ms > 0.1 {
            meta.push(format!("{:.1} ms", pacing.frame_time_ms));
        }
        if !v.game.power_plan_name.is_empty() {
            meta.push(v.game.power_plan_name.clone());
        }
        let meta_txt = if meta.is_empty() { "Running".to_string() } else { meta.join(" · ") };
        c.text(Rect::new(PAD + 12.0, y + 38.0, IW - 24.0, 18.0), meta_txt, FontRole::Small, muted, Align::Left);

        if v.game.rtss_running {
            let rec = v.state.recommended_cap_fps.max(60);
            let caps: [(Option<u32>, String); 4] = [
                (None, "Uncapped".into()),
                (Some(60), "60".into()),
                (Some(120), "120".into()),
                (Some(rec), format!("{rec} Hz")),
            ];
            let bw = (IW - 24.0 - GAP * 3.0) / 4.0;
            let by = y + card_h - 40.0;
            let cur_cap = pacing.target_cap_fps;
            for (i, (cap, lbl)) in caps.iter().enumerate() {
                let r = Rect::new(PAD + 12.0 + (bw + GAP) * i as f32, by, bw, 30.0);
                let style = if cur_cap == *cap { ButtonStyle::Primary } else { ButtonStyle::Secondary };
                Button::new(lbl.as_str(), style).draw(&mut c, r, Some(GamingAction::SetCap(*cap)));
                draw_focus(&mut c, r, 8.0);
            }
        }
        y = g.bottom() + GROUP_GAP;
    }

    // 2. Direct-launch Game Library.
    SectionHeader { title: "Games", action: Some("Scan") }.draw(
        &mut c,
        Rect::new(PAD, y, IW, hh),
        Some(GamingAction::RescanGames),
    );
    y += hh;

    if v.state.discovered.is_empty() {
        let g = Rect::new(PAD, y, IW, ROW_H);
        c.fill(g, GROUP_R, p.pill_bg);
        c.text(Rect::new(PAD + 12.0, y, IW - 24.0, ROW_H), "No games discovered yet", FontRole::Body, muted, Align::Left);
        y = g.bottom();
    } else {
        let shown = &v.state.discovered[..v.state.discovered.len().min(20)];
        let g = Rect::new(PAD, y, IW, ROW_H * shown.len() as f32);
        c.fill(g, GROUP_R, p.pill_bg);
        for (i, game) in shown.iter().enumerate() {
            let r = Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H);
            let direct = wants_direct_exe(game, v.direct_overrides);
            let badge = if direct {
                format!("Direct · {}", game.launcher.label())
            } else {
                game.launcher.label().to_string()
            };
            let row = ListRow { label: &game.name, icon: Some(GLYPH_GAME), ..Default::default() };
            let style = ListRowStyle {
                value: Some(&badge),
                separator: i + 1 < shown.len(),
                ..Default::default()
            };
            row.draw(&mut c, r, style, Some(GamingAction::LaunchGame(game.id.clone())));
            draw_focus(&mut c, r, 8.0);
        }
        y = g.bottom();
    }

    // 3. Conditional OBS Studio section (hidden completely when OBS is absent per A1).
    if v.obs_available {
        y += GROUP_GAP;
        SectionHeader::new("OBS Studio").draw(&mut c, Rect::new(PAD, y, IW, hh), None::<GamingAction>);
        y += hh;

        if v.obs.running {
            let has_scenes = v.obs.scenes.len() > 1;
            let btn_h = 34.0;
            let card_h = if has_scenes { 100.0 + ROW_H * v.obs.scenes.len().min(4) as f32 } else { 100.0 };
            let g = Rect::new(PAD, y, IW, card_h);
            c.fill(g, GROUP_R, p.pill_bg);

            let half = (IW - 24.0 - GAP) * 0.5;
            let rec_r = Rect::new(PAD + 12.0, y + 12.0, half, btn_h);
            let rec_lbl = if v.obs.recording {
                if v.obs.record_timecode.is_empty() { "Stop rec".to_string() } else { format!("Stop · {}", v.obs.record_timecode) }
            } else {
                "Record".to_string()
            };
            let rec_style = if v.obs.recording { ButtonStyle::Danger } else { ButtonStyle::Secondary };
            Button::new(&rec_lbl, rec_style).icon(GLYPH_REC).draw(&mut c, rec_r, Some(GamingAction::ObsRecord));
            draw_focus(&mut c, rec_r, 8.0);

            let rep_r = Rect::new(rec_r.right() + GAP, y + 12.0, half, btn_h);
            let (rep_lbl, rep_act) = if v.obs.replay_active {
                ("Save replay", GamingAction::ObsSaveReplay)
            } else {
                ("Start replay", GamingAction::ObsReplayToggle)
            };
            Button::new(rep_lbl, if v.obs.replay_active { ButtonStyle::Primary } else { ButtonStyle::Secondary })
                .icon(GLYPH_REPLAY)
                .draw(&mut c, rep_r, Some(rep_act));
            draw_focus(&mut c, rep_r, 8.0);

            let ovl_r = Rect::new(PAD + 12.0, y + 54.0, IW - 24.0, btn_h);
            let ovl_lbl = if v.overlay_on { "Input overlay · On" } else { "Input overlay · Off" };
            Button::new(ovl_lbl, ButtonStyle::Secondary)
                .icon(GLYPH_OVERLAY)
                .draw(&mut c, ovl_r, Some(GamingAction::ToggleOverlay));
            draw_focus(&mut c, ovl_r, 8.0);

            if has_scenes {
                let mut sy = y + 100.0;
                for (i, sc) in v.obs.scenes.iter().take(4).enumerate() {
                    let sr = Rect::new(PAD, sy, IW, ROW_H);
                    let row = ListRow { label: sc, icon: Some(GLYPH_OBS), ..Default::default() };
                    let style = ListRowStyle {
                        selected: *sc == v.obs.current_scene,
                        separator: i + 1 < v.obs.scenes.len().min(4),
                        ..Default::default()
                    };
                    row.draw(&mut c, sr, style, Some(GamingAction::ObsScene(sc.clone())));
                    draw_focus(&mut c, sr, 8.0);
                    sy += ROW_H;
                }
            }
            y = g.bottom();
        } else {
            let g = Rect::new(PAD, y, IW, ROW_H * 2.0);
            c.fill(g, GROUP_R, p.pill_bg);
            let r1 = Rect::new(PAD, y, IW, ROW_H);
            ListRow { label: "Launch OBS Studio", icon: Some(GLYPH_OBS), ..Default::default() }.draw(
                &mut c,
                r1,
                ListRowStyle { value: Some("›"), separator: true, ..Default::default() },
                Some(GamingAction::ObsLaunch),
            );
            draw_focus(&mut c, r1, 8.0);
            let r2 = Rect::new(PAD, y + ROW_H, IW, ROW_H);
            let ovl_val = if v.overlay_on { "On" } else { "Off" };
            ListRow { label: "Input overlay", icon: Some(GLYPH_OVERLAY), ..Default::default() }.draw(
                &mut c,
                r2,
                ListRowStyle { value: Some(ovl_val), ..Default::default() },
                Some(GamingAction::ToggleOverlay),
            );
            draw_focus(&mut c, r2, 8.0);
            y = g.bottom();
        }
    }

    // 4. Quick footer: Game Mode + Settings.
    y += GROUP_GAP;
    let g_foot = Rect::new(PAD, y, IW, ROW_H * 2.0);
    c.fill(g_foot, GROUP_R, p.pill_bg);
    let gm_r = Rect::new(PAD, y, IW, ROW_H);
    let gm_val = if v.game.game_mode_enabled { "On" } else { "Off" };
    ListRow { label: "Windows Game Mode", icon: Some(GLYPH_BOOST), ..Default::default() }.draw(
        &mut c,
        gm_r,
        ListRowStyle { value: Some(gm_val), separator: true, ..Default::default() },
        Some(GamingAction::ToggleGameMode),
    );
    draw_focus(&mut c, gm_r, 8.0);
    let set_r = Rect::new(PAD, y + ROW_H, IW, ROW_H);
    ListRow { label: "Gaming & OBS settings", ..Default::default() }.draw(
        &mut c,
        set_r,
        ListRowStyle { value: Some("›"), ..Default::default() },
        Some(GamingAction::OpenGamingSettings),
    );
    draw_focus(&mut c, set_r, 8.0);
    y = g_foot.bottom();

    // Subtle right-click hint when games exist.
    if !v.state.discovered.is_empty() {
        let hint_muted = ThemePalette::with_alpha(muted, 0xCC);
        c.text(
            Rect::new(PAD + 4.0, y + 6.0, IW - 8.0, 16.0),
            "Right-click a game to toggle Direct .exe vs Launcher",
            FontRole::Small,
            hint_muted,
            Align::Left,
        );
        y += 22.0;
    }

    (c, (y + v.scroll + PAD).ceil())
}

fn obs_is_installed() -> bool {
    let cfg = crate::app::config();
    if !cfg.obs.exe_path.trim().is_empty() && std::path::Path::new(cfg.obs.exe_path.trim()).exists() {
        return true;
    }
    let candidates = [
        r"C:\Program Files\obs-studio\bin\64bit\obs64.exe",
        r"C:\Program Files (x86)\Steam\steamapps\common\OBS Studio\bin\64bit\obs64.exe",
    ];
    candidates.iter().any(|p| std::path::Path::new(p).exists())
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<GamingAction>>,
    focused: Option<usize>,
    scroll: f32,
    content_h: f32,
    obs_installed: Option<bool>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

pub fn is_open() -> bool {
    with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false)
}

pub fn toggle() {
    if is_open() {
        hide();
        return;
    }
    let anchor = pop::bar_anchor(|a| {
        matches!(a, crate::bar_ui::HitAction::Hub(aether_types::HubTab::Gaming | aether_types::HubTab::Obs))
    });
    open_at(anchor);
}

pub fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        hide();
        return;
    }
    open_at(anchor.popover());
}

fn open_at(anchor: aether_ui::Anchor) {
    let shared = crate::app::shared();
    if shared.game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::control_center::hide();
    crate::sound_flyout::hide();
    crate::keyboard_flyout::hide();
    crate::today::hide();
    crate::quick_captures::hide();
    crate::background_apps::hide();
    crate::ai_flyout::hide();

    with_state(|s| {
        if s.obs_installed.is_none() {
            s.obs_installed = Some(obs_is_installed());
        }
        s.focused = None;
        s.scroll = 0.0;
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_GAMING)).show(anchor);
    });
    shared.set_open_hub(Some(aether_types::HubTab::Gaming));
    shared.kick_slow();
    render();
}

pub fn hide() {
    let was = with_state(|s| {
        s.focused = None;
        s.scroll = 0.0;
        s.pop.as_mut().is_some_and(|p| {
            let v = p.is_visible();
            p.hide();
            v
        })
    });
    if was == Some(true) {
        crate::app::shared().set_open_hub(None);
    }
}

/// Drops popover UI state before OLE / COM teardown on process exit.
pub fn teardown() {
    with_state(|s| *s = State::default());
}

pub fn refresh() {
    if is_open() {
        render();
    }
}

fn render() {
    let shared = crate::app::shared();
    let game = shared.game.lock().clone();
    let state = shared.game_state.lock().clone();
    let obs = shared.obs.lock().clone();
    let cfg = crate::app::config();
    let overlay_on = cfg.obs.overlay_enabled || obs.input_overlay_visible;
    let tokens = pop::tokens();

    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        let obs_available = obs.running || obs.ws_connected || s.obs_installed.unwrap_or(false);
        let max_h = p.max_height_dip().unwrap_or(620.0).max(240.0);
        let view = GamingView {
            game: &game,
            state: &state,
            obs: &obs,
            obs_available,
            overlay_on,
            direct_overrides: &cfg.gaming.direct_launch_overrides,
            focused: s.focused,
            scroll: s.scroll,
        };
        let (canvas, total_h) = build(&view, &tokens, p.mouse);
        s.content_h = total_h;
        let max_scroll = (total_h - max_h).max(0.0);
        if s.scroll > max_scroll {
            s.scroll = max_scroll;
            let view = GamingView { scroll: s.scroll, ..view };
            let (canvas, _) = build(&view, &tokens, p.mouse);
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        } else {
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        }
    });
}

fn activate(a: GamingAction) -> bool {
    let shared = crate::app::shared();
    match a {
        GamingAction::LaunchGame(id) => {
            let game = shared.game_state.lock().discovered.iter().find(|g| g.id == id).cloned();
            if let Some(g) = game {
                hide();
                crate::app::launch_discovered_game(&g);
                return false;
            }
        }
        GamingAction::ToggleDirect(id) => {
            let game = shared.game_state.lock().discovered.iter().find(|g| g.id == id).cloned();
            if let Some(g) = game {
                if g.exe_path.is_empty() {
                    crate::app::set_bar_toast(format!("No direct .exe detected for {}", g.name), false);
                } else {
                    let cur = wants_direct_exe(&g, &crate::app::config().gaming.direct_launch_overrides);
                    let next = !cur;
                    crate::app::edit_config(|c| {
                        c.gaming.direct_launch_overrides.insert(g.id.clone(), next);
                    });
                    crate::app::set_bar_toast(
                        format!("{}: {}", g.name, if next { "Direct .exe launch" } else { "Storefront launcher" }),
                        true,
                    );
                }
            }
        }
        GamingAction::RescanGames => {
            shared.kick_slow();
            crate::app::set_bar_toast("Scanning game libraries…".into(), true);
        }
        GamingAction::ToggleGameMode => {
            shared.run(|| {
                let on = aether_system::toggle_game_mode()?;
                Ok(format!("Game Mode {}", if on { "on" } else { "off" }))
            });
        }
        GamingAction::SetCap(cap) => {
            let limit = cap.unwrap_or(0);
            shared.run(move || {
                let r = crate::worker::request_elevated_rtss_cap(limit);
                crate::app::shared().helper_changed();
                r
            });
        }
        GamingAction::ObsRecord => crate::app::obs_toggle_record(true),
        GamingAction::ObsReplayToggle => crate::app::obs_toggle_replay(true),
        GamingAction::ObsSaveReplay => crate::app::obs_save_replay(true),
        GamingAction::ObsLaunch => crate::app::obs_launch(None, None, true),
        GamingAction::ToggleOverlay => crate::overlay_window::toggle(),
        GamingAction::ObsScene(scene) => {
            shared.obs_lane.run(false, move |o, _| o.switch_scene(&scene).map(|_| format!("Scene: {scene}")));
        }
        GamingAction::OpenGamingSettings => {
            hide();
            crate::settings_window::open_section("gaming");
            return false;
        }
    }
    true
}

pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let mut redraw = false;
    let mut run = Vec::new();
    for ev in inputs {
        match ev {
            Input::Dismissed => {
                with_state(|s| {
                    s.focused = None;
                    s.scroll = 0.0;
                });
                crate::app::shared().set_open_hub(None);
                return;
            }
            Input::Move(x, y) => {
                redraw |= with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    before != p.hit_at_mouse().map(|(r, _)| r)
                })
                .unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some())).unwrap_or(false);
            }
            Input::Up(x, y) => {
                if let Some(a) = with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten() {
                    run.push(a);
                }
            }
            Input::RightUp(x, y) => {
                if let Some(GamingAction::LaunchGame(id)) =
                    with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten()
                {
                    run.push(GamingAction::ToggleDirect(id));
                }
            }
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(620.0);
                    let max_scroll = (s.content_h - max_h).max(0.0);
                    if max_scroll <= 0.0 {
                        return false;
                    }
                    let next = (s.scroll - (delta as f32 / 120.0) * ROW_H).clamp(0.0, max_scroll);
                    let changed = (next - s.scroll).abs() > 0.5;
                    s.scroll = next;
                    changed
                })
                .unwrap_or(false);
            }
            Input::Key(vk) => {
                const VK_UP: u16 = 0x26;
                const VK_DOWN: u16 = 0x28;
                const VK_RETURN: u16 = 0x0D;
                const VK_SPACE: u16 = 0x20;
                match vk {
                    VK_UP | VK_DOWN => {
                        redraw |= with_state(|s| {
                            let count = s.pop.as_ref().map_or(0, Pop::hit_count);
                            if count == 0 {
                                return false;
                            }
                            s.focused = Some(match (s.focused, vk == VK_UP) {
                                (None, false) => 0,
                                (None, true) => count - 1,
                                (Some(i), false) => (i + 1) % count,
                                (Some(i), true) => (i + count - 1) % count,
                            });
                            true
                        })
                        .unwrap_or(false);
                    }
                    VK_RETURN | VK_SPACE => {
                        if let Some(a) = with_state(|s| {
                            let i = s.focused?;
                            s.pop.as_ref()?.hit_action_at_index(i)
                        })
                        .flatten()
                        {
                            run.push(a);
                        }
                    }
                    _ => {}
                }
            }
            Input::Down(..) | Input::Frame(_) | Input::Back => {}
        }
    }
    for a in run {
        redraw |= activate(a);
    }
    if redraw && is_open() {
        render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_center::pop::test_util::assert_clamped;
    use aether_types::{Config, GameLauncherKind};
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn texts(c: &Canvas<GamingAction>) -> Vec<String> {
        c.cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Text { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn hides_obs_when_absent_and_lists_direct_games() {
        let game = GameStatus::default();
        let mut state = GameState::default();
        state.discovered.push(DiscoveredGame {
            id: "hoyo:genshin".into(),
            name: "Genshin Impact".into(),
            exe_name: "GenshinImpact.exe".into(),
            exe_path: r"C:\Games\GenshinImpact.exe".into(),
            working_dir: r"C:\Games".into(),
            launch_args: String::new(),
            install_dir: r"C:\Games".into(),
            launch_uri: r"C:\Games\GenshinImpact.exe".into(),
            icon_path: None,
            launcher: GameLauncherKind::HoYoPlay,
            prefer_direct_exe: true,
        });
        let obs = ObsSnapshot::default();
        let overrides = std::collections::HashMap::new();
        let v = GamingView {
            game: &game,
            state: &state,
            obs: &obs,
            obs_available: false,
            overlay_on: false,
            direct_overrides: &overrides,
            focused: None,
            scroll: 0.0,
        };
        let (c, h) = build(&v, &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "Genshin Impact"));
        assert!(!t.iter().any(|x| x == "OBS Studio"), "OBS section hidden when absent");
        assert!(c.hits.iter().any(|(_, a)| *a == GamingAction::LaunchGame("hoyo:genshin".into())));
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }
}
