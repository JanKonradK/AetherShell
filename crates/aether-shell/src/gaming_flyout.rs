//! Dedicated Gaming popover anchored below the Gaming top bar pill.
//!
//! - Shows live FPS / 1% low / frametime and quick RTSS cap controls when a game is running.
//! - Shows the game library. A click starts a game its default way, the button on its row opens it
//!   the other way (launcher or direct), and a right-click lists both and what the default is.

use std::cell::RefCell;

use aether_launcher::GameCommand;
use aether_types::{ActionId, DesignTokens, DiscoveredGame, GameState, GameStatus, GamingConfig, LauncherAction, ThemePalette};
use aether_ui::overlay::menu::{ContextMenuHost, MenuEntry, MenuOutcome, MenuState};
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
/// Button that opens a game the other way.
const OTHER_W: f32 = 84.0;
const OTHER_H: f32 = 28.0;

const GLYPH_GAME: &str = "\u{E7FC}";
const GLYPH_BOOST: &str = "\u{E945}";

#[derive(Debug, Clone, PartialEq)]
pub enum GamingAction {
    LaunchGame(String),
    /// Runs an `aether:game-*` command.
    Command(String),
    RescanGames,
    ToggleGameMode,
    SetCap(Option<u32>),
    OpenGamingSettings,
}

pub struct GamingView<'a> {
    pub game: &'a GameStatus,
    pub state: &'a GameState,
    pub gaming: &'a GamingConfig,
    pub focused: Option<usize>,
    pub scroll: f32,
}

/// The other way to open `g` as `(button label, command)`.
fn other_way(g: &DiscoveredGame, gaming: &GamingConfig) -> Option<(&'static str, String)> {
    let steam = matches!(g.launcher_route(), Some(aether_types::GameLauncher::SteamPage(_)));
    aether_launcher::game_choices(g, gaming).into_iter().find_map(|(_, action)| {
        let LauncherAction::RunCommand(cmd) = action else { return None };
        let label = match GameCommand::parse(&cmd)?.0 {
            GameCommand::Launcher if steam => "Steam",
            GameCommand::Launcher => "Launcher",
            GameCommand::Direct => "Direct",
            GameCommand::AlwaysLauncher | GameCommand::AlwaysDirect => return None,
        };
        Some((label, cmd))
    })
}

/// Right-click menu of `g`: Open (its default way), then the other ways. `id` = index of the action.
fn game_menu(g: &DiscoveredGame, gaming: &GamingConfig) -> (Vec<MenuEntry>, Vec<GamingAction>) {
    let mut entries = Vec::new();
    let mut actions = Vec::new();
    let mut add = |label: String, glyph: &str, action: GamingAction| {
        let (id, icon) = (ActionId(actions.len() as u32), glyph.chars().next());
        entries.push(MenuEntry::Action { id, label, shortcut: None, icon, danger: false, disabled: false });
        actions.push(action);
    };
    add("Open".into(), GLYPH_GAME, GamingAction::LaunchGame(g.id.clone()));
    for (label, action) in aether_launcher::game_choices(g, gaming) {
        let glyph = crate::start_deck::action_glyph(&action);
        if let LauncherAction::RunCommand(cmd) = action {
            add(label, glyph, GamingAction::Command(cmd));
        }
    }
    (entries, actions)
}

/// Builds the Gaming flyout canvas in card-local DIPs.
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
            let other = other_way(game, v.gaming);
            let row = ListRow { label: &game.name, icon: Some(GLYPH_GAME), ..Default::default() };
            let style = ListRowStyle {
                trailing_w: if other.is_some() { OTHER_W } else { 0.0 },
                separator: i + 1 < shown.len(),
                ..Default::default()
            };
            let slot = row.draw(&mut c, r, style, Some(GamingAction::LaunchGame(game.id.clone()))).trailing;
            draw_focus(&mut c, r, 8.0);
            if let Some((label, cmd)) = other {
                let b = Rect::new(slot.x, r.y + (ROW_H - OTHER_H) * 0.5, OTHER_W, OTHER_H);
                c.fill(b, 8.0, p.pill_hover);
                Button::new(label, ButtonStyle::Ghost).draw(&mut c, b, Some(GamingAction::Command(cmd)));
                draw_focus(&mut c, b, 8.0);
            }
        }
        y = g.bottom();
    }

    // 3. Quick footer: Game Mode + Settings.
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
    ListRow { label: "Gaming settings", ..Default::default() }.draw(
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
            "Right-click a game for more ways to open it",
            FontRole::Small,
            hint_muted,
            Align::Left,
        );
        y += 22.0;
    }

    (c, (y + v.scroll + PAD).ceil())
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<GamingAction>>,
    menu: Option<ContextMenuHost>,
    menu_actions: Vec<GamingAction>,
    focused: Option<usize>,
    scroll: f32,
    content_h: f32,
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
        matches!(a, crate::bar_ui::HitAction::Hub(aether_types::HubTab::Gaming))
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
    if crate::app::game_on_panel_monitor(anchor) {
        return;
    }
    pop::hide_all_except("gaming_flyout");

    with_state(|s| {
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
        if let Some(m) = s.menu.as_mut() {
            m.dismiss();
        }
        s.pop.as_mut().is_some_and(|p| {
            let v = p.is_visible();
            p.set_locked(false);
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
    let cfg = crate::app::config();
    let tokens = pop::tokens();

    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        let max_h = p.max_height_dip().unwrap_or(620.0).max(240.0);
        let view = GamingView {
            game: &game,
            state: &state,
            gaming: &cfg.gaming,
            focused: s.focused,
            scroll: s.scroll,
        };
        let (mut canvas, total_h) = build(&view, &tokens, p.mouse);
        s.content_h = total_h;
        let max_scroll = (total_h - max_h).max(0.0);
        if s.scroll > max_scroll {
            s.scroll = max_scroll;
            canvas = build(&GamingView { scroll: s.scroll, ..view }, &tokens, p.mouse).0;
        }
        p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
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
        GamingAction::Command(cmd) => {
            let opens = matches!(GameCommand::parse(&cmd), Some((GameCommand::Launcher | GameCommand::Direct, ..)));
            let run = move || crate::worker::run_game_command(crate::app::shared(), &cmd).unwrap_or_else(|| Ok(String::new()));
            if opens {
                hide();
                shared.run_shell(run);
                return false;
            }
            // Swapping the default only edits the config; this panel then shows the result.
            match run() {
                Ok(done) => crate::app::set_bar_toast(done, true),
                Err(e) => crate::app::set_bar_toast(e, false),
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
        GamingAction::OpenGamingSettings => {
            hide();
            crate::settings_window::open_section("gaming");
            return false;
        }
    }
    true
}

/// Right-click menu of game `id` at card point `at`.
fn open_menu(id: &str, at: (f32, f32)) {
    let shared = crate::app::shared();
    let Some(game) = shared.game_state.lock().discovered.iter().find(|g| g.id == id).cloned() else { return };
    let (Some(owner), Ok(gfx)) = (pop::owner(), aether_ui::overlay::thread_gfx()) else { return };
    let tokens = pop::tokens();
    let (entries, actions) = game_menu(&game, &crate::app::config().gaming);
    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        let Some(pt) = p.to_screen(Rect::new(at.0, at.1, 0.0, 0.0)) else { return };
        let (work, dpi) = crate::quick_captures::monitor_work((pt.left, pt.top));
        // The panel stays while its own menu has the focus.
        p.set_locked(true);
        s.menu_actions = actions;
        let m = s.menu.get_or_insert_with(ContextMenuHost::default);
        m.set_notify(owner, pop::MSG_GAMING_MENU);
        let state = MenuState::new(entries, (pt.left as f32, pt.top as f32), work, dpi);
        if m.show(&gfx, &tokens, state).is_err() || !m.is_open() {
            p.set_locked(false);
        }
    });
}

/// Context menu input.
pub fn pump_menu() {
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
    let tokens = pop::tokens();
    let Some(outcome) = with_state(|s| s.menu.as_mut().and_then(|m| m.pump(&gfx, &tokens))).flatten() else { return };
    let actions = with_state(|s| {
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(false);
        }
        std::mem::take(&mut s.menu_actions)
    })
    .unwrap_or_default();
    match outcome {
        MenuOutcome::Activated(ActionId(i)) => {
            if actions.get(i as usize).cloned().is_some_and(activate) && is_open() {
                render();
            }
        }
        MenuOutcome::Dismissed => {
            // SAFETY: plain query.
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            let ours = with_state(|s| s.pop.as_ref().and_then(Pop::hwnd)).flatten();
            if ours != Some(fg) {
                hide();
            }
        }
    }
}

pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let mut redraw = false;
    let mut run = Vec::new();
    let mut menu = None;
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
                    menu = Some((id, (x, y)));
                }
            }
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(620.0);
                    pop::wheel_scroll(&mut s.scroll, delta, ROW_H, s.content_h, max_h)
                })
                .unwrap_or(false);
            }
            Input::Key(vk) => match vk {
                pop::VK_UP | pop::VK_DOWN => {
                    redraw |= with_state(|s| {
                        let count = s.pop.as_ref().map_or(0, Pop::hit_count);
                        let next = pop::step_focus(s.focused, count, vk == pop::VK_UP);
                        next.is_some_and(|i| {
                            s.focused = Some(i);
                            true
                        })
                    })
                    .unwrap_or(false);
                }
                pop::VK_RETURN | pop::VK_SPACE => {
                    if let Some(a) = with_state(|s| s.pop.as_ref()?.hit_action_at_index(s.focused?)).flatten() {
                        run.push(a);
                    }
                }
                pop::VK_APPS | pop::VK_F10 | pop::VK_RIGHT => {
                    let row = with_state(|s| s.pop.as_ref()?.hit_rect_at_index(s.focused?)).flatten();
                    if let Some((r, GamingAction::LaunchGame(id))) = row {
                        menu = Some((id, (r.x + PAD, r.bottom())));
                    }
                }
                _ => {}
            },
            Input::Down(..) | Input::Frame(_) | Input::Back => {}
        }
    }
    for a in run {
        redraw |= activate(a);
    }
    if redraw && is_open() {
        render();
    }
    if let Some((id, at)) = menu {
        open_menu(&id, at);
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
    fn a_game_row_opens_it_both_ways() {
        let mut state = GameState::default();
        state.discovered.push(DiscoveredGame {
            id: "kuro:wuwa".into(), name: "Wuthering Waves".into(), exe_path: r"C:\W\w.exe".into(), launcher_exe: r"C:\W\launcher.exe".into(),
            launcher: GameLauncherKind::Kuro, prefer_direct_exe: true, ..DiscoveredGame::default()
        });
        state.discovered.push(DiscoveredGame { id: "x".into(), name: "Bare".into(), exe_path: r"C:\X\x.exe".into(), prefer_direct_exe: true, ..DiscoveredGame::default() });
        let mut gaming = GamingConfig::default();
        let game = GameStatus::default();
        for (label, command) in [("Launcher", GameCommand::Launcher), ("Direct", GameCommand::Direct)] {
            let (c, _) = build(&GamingView { game: &game, state: &state, gaming: &gaming, focused: None, scroll: 0.0 }, &tokens(), None);
            assert!(texts(&c).iter().any(|t| t == label), "{label}");
            assert_clamped(&c.cmds);
            let commands: Vec<_> = c.hits.iter().filter_map(|(r, a)| if let GamingAction::Command(cmd) = a { Some((*r, cmd)) } else { None }).collect();
            assert_eq!(commands.len(), 1, "a game without a launcher gets no button");
            assert_eq!(GameCommand::parse(commands[0].1).unwrap().0, command);
            // The button lies on its row and wins the click there.
            let row = c.hits.iter().find(|(_, a)| *a == GamingAction::LaunchGame("kuro:wuwa".into())).unwrap().0;
            let b = commands[0].0;
            assert!(b.x > row.x && b.right() <= row.right() && b.y >= row.y && b.bottom() <= row.bottom());
            let (first, second) = (c.hits.iter().position(|(r, _)| *r == row), c.hits.iter().position(|(r, _)| *r == b));
            assert!(first < second);
            if std::env::var_os("AETHER_DISPLAY_PROOFS").is_some() {
                let gfx = aether_ui::gfx::Gfx::new().unwrap();
                for theme in [aether_types::ThemeName::Hearth, aether_types::ThemeName::Snow] {
                    let t = DesignTokens::from_config(&Config { theme, ..Config::default() });
                    let (c, h) = build(&GamingView { game: &game, state: &state, gaming: &gaming, focused: None, scroll: 0.0 }, &t, None);
                    crate::d2d::review_scene(&gfx, &t, &c.cmds, (WIDTH, h), 144, &format!("gaming-{}-{label}", t.theme.label().to_lowercase()));
                }
            }
            let (entries, actions) = game_menu(&state.discovered[0], &gaming);
            assert_eq!((entries.len(), actions.len()), (3, 3), "open, the other way, make it the default");
            assert_eq!(actions[0], GamingAction::LaunchGame("kuro:wuwa".into()));
            assert_eq!(actions[1], GamingAction::Command(commands[0].1.clone()));
            assert_eq!(game_menu(&state.discovered[1], &gaming).1.len(), 1);
            gaming.direct_launch_overrides.insert("kuro:wuwa".into(), false);
        }
    }

    #[test]
    fn lists_direct_games() {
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
            ..DiscoveredGame::default()
        });
        let gaming = GamingConfig::default();
        let v = GamingView {
            game: &game,
            state: &state,
            gaming: &gaming,
            focused: None,
            scroll: 0.0,
        };
        let (c, h) = build(&v, &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "Genshin Impact"));
        assert!(c.hits.iter().any(|(_, a)| *a == GamingAction::LaunchGame("hoyo:genshin".into())));
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }
}
