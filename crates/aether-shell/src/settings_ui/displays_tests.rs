use super::*;
use aether_types::{CornerAction, DisplayCorners};
use aether_ui::{gfx::Gfx, present::RetainedSurface, scene::hit_test};
use windows::Win32::Foundation::RECT;

fn setup() -> (SettingsState, Config) {
    let mut cfg = Config::default();
    let mut st = SettingsState::default();
    st.go(schema::section_index("displays").unwrap());
    st.motion.set_animate(false);
    for (i, (name, left, w, h, dpi)) in [("Studio", 0, 3840, 2160, 144), ("Portrait", -1440, 1440, 2560, 120)].into_iter().enumerate() {
        let rect = RECT { left, top: 0, right: left + w, bottom: h };
        st.screens.push(MonitorInfo {
            monitor: appbar::Monitor { name: format!(r"\\.\DISPLAY{}", i + 1), rect, work: rect, primary: i == 0, dpi },
            device_path: Some(format!("Panel-{i}")),
            friendly: name.into(),
            ..Default::default()
        });
    }
    cfg.hot_corners.enabled = true;
    cfg.hot_corners.top_left = CornerAction::WindowPicker;
    cfg.hot_corners.top_right = CornerAction::ControlCenter;
    cfg.hot_corners.bottom_right = CornerAction::ShowDesktop;
    cfg.dock.auto_hide = false;
    edit(&st, &mut cfg, Act::DockOn(0));
    edit(&st, &mut cfg, Act::DockOn(1));
    (st, cfg)
}

#[test]
fn a_locked_dock_has_one_display_and_an_explicit_choice_moves_it() {
    let (st, mut cfg) = setup();
    cfg.dock.set_locked(true);
    cfg.dock.lock_display = "Panel-1".into();
    let on = |cfg: &Config| [0, 1].map(|i| checked(&st, cfg, Act::DockOn(i)) == Some(true));
    assert_eq!(on(&cfg), [false, true]);
    assert!(edit(&st, &mut cfg, Act::DockOn(0)));
    assert_eq!((on(&cfg), cfg.dock.lock_display.as_str()), ([true, false], "Panel-0"));
    assert!(edit(&st, &mut cfg, Act::DockOn(0)));
    assert!(!cfg.dock.enabled && cfg.dock.lock_position);
    // Unlocking brings the earlier selection back.
    cfg.dock.enabled = true;
    cfg.dock.set_locked(false);
    assert_eq!(on(&cfg), [true, true]);
}

#[test]
fn independent_selections_survive_unplug_and_renumbering() {
    let (mut st, mut cfg) = setup();
    assert_eq!(cfg.dock.displays, ["Panel-0", "Panel-1"]);
    assert!(edit(&st, &mut cfg, Act::BarOn(1)));
    assert!(edit(&st, &mut cfg, Act::BarOn(0)));
    assert!(edit(&st, &mut cfg, Act::DockOn(1)));
    assert_eq!(cfg.monitor, MonitorTarget::Selected(vec!["Panel-1".into()]));
    assert_eq!(cfg.dock.displays, ["Panel-0"]);
    let mut unplugged = st.screens.remove(1);
    assert_eq!(checked(&st, &cfg, Act::BarOn(0)), Some(false));
    std::mem::swap(&mut unplugged.monitor.name, &mut st.screens[0].monitor.name);
    st.screens.insert(0, unplugged);
    assert_eq!(checked(&st, &cfg, Act::BarOn(0)), Some(true));
    assert_eq!(checked(&st, &cfg, Act::DockOn(1)), Some(true));
    assert!(edit(&st, &mut cfg, Act::BarOn(0)));
    assert_eq!(cfg.monitor, MonitorTarget::Selected(Vec::new()));
    assert!(edit(&st, &mut cfg, Act::DockOn(1)));
    assert!(!cfg.dock.enabled);
    assert!(edit(&st, &mut cfg, Act::DockOn(0)));
    assert_eq!(cfg.dock.displays, ["Panel-1"]);
    assert!(cfg.dock.enabled);
}

#[test]
fn corner_edits_stay_on_the_selected_screen_and_can_rejoin_shared_actions() {
    let (mut st, mut cfg) = setup();
    let shared = st.screens[0].actions(&cfg.hot_corners);
    st.selected_display = Some("Panel-1".into());
    for (slot, id) in CORNERS.iter().enumerate() {
        let i = schema::index_of(id).unwrap();
        assert!(edit(&st, &mut cfg, Act::Pick(i, 0)));
        assert_eq!(st.screens[1].actions(&cfg.hot_corners)[slot], CornerAction::None);
        assert_eq!(st.screens[0].actions(&cfg.hot_corners), shared);
    }
    assert_eq!(cfg.hot_corners.overrides.len(), 1);
    assert!(edit(&st, &mut cfg, Act::UseShared));
    assert_eq!(st.screens[1].actions(&cfg.hot_corners), shared);
}

#[test]
fn native_display_setup_reset_and_disconnection_at_minimum_size() {
    let gfx = Gfx::new().unwrap();
    let (mut st, _) = setup();
    let mut cfg = Config::default();
    cfg.typography.ui_scale = 1.35;
    cfg.theme = ThemeName::Slate;
    st.screens[0].friendly = "Studio display with a long model and connector name".into();
    let tokens = DesignTokens::from_config(&cfg);
    let measure = |t: &str, role| gfx.measure(&tokens, t, role);
    let size = (720., 480.);
    let render = |st: &SettingsState, cfg: &Config| build(st, cfg, tokens.clone(), size, None, &measure, Instant::now());
    assert_eq!(checked(&st, &cfg, Act::BarOn(0)), Some(true));
    assert_eq!(checked(&st, &cfg, Act::DockOn(0)), Some(false));
    let i = schema::index_of(CORNERS[0]).unwrap();
    // Corners are chosen directly on the screen picture, even while they are all off.
    assert!(render(&st, &cfg).canvas.hits.iter().any(|h| h.1 == Act::Open(i)));
    assert!(edit(&st, &mut cfg, Act::Pick(i, 1)));
    assert!(cfg.hot_corners.enabled);
    let top = render(&st, &cfg);
    st.set_scroll(top.area.max_scroll());
    let bottom = render(&st, &cfg);
    assert!(!bottom.canvas.hits.iter().any(|h| h.1 == Act::UseShared), "nothing shared to return to");
    for a in [Act::BarOn(1), Act::DockOn(1), Act::Display(0), Act::CornersOff, Act::EditCorners, Act::Open(i)] {
        let found = [&top, &bottom].into_iter().find_map(|f| f.canvas.hits.iter().find(|h| h.1 == a).map(|h| (f, h.0)));
        let (frame, r) = found.unwrap_or_else(|| panic!("{a:?}"));
        assert_eq!(hit_test(&frame.canvas.hits, (r.x + r.w * 0.5, r.y + r.h * 0.5)), Some(a));
    }
    if let Some(dir) = std::env::var_os("AETHER_DISPLAY_PROOFS") {
        for (frame, name) in [(&top, "narrow.png"), (&bottom, "narrow-corners.png")] {
            let mut surf = RetainedSurface::default();
            let px = (720, 480);
            surf.render(&gfx, px, 96, &tokens, tokens.palette.panel_bg, &frame.canvas.cmds, None).unwrap();
            crate::d2d::save_review_image(&surf, px, std::path::Path::new(&dir).join(name));
        }
    }
    st.set_scroll(0.0);
    st.screens.clear();
    assert!(!edit(&st, &mut cfg, Act::Pick(i, 2)));
    assert!(!edit(&st, &mut cfg, Act::BarOn(0)));
    assert!(!render(&st, &cfg).canvas.hits.iter().any(|h| matches!(h.1, Act::Display(_) | Act::DockOn(_) | Act::BarOn(_))));
}

#[test]
fn display_highlight_reverses_and_respects_reduced_motion_on_the_first_frame() {
    let (mut st, cfg) = setup();
    let pill = |st: &SettingsState| {
        let measure = |t: &str, _: FontRole| t.len() as f32 * 7.;
        build(st, &cfg, DesignTokens::from_config(&cfg), (880., 640.), None, &measure, Instant::now()).display_pill.unwrap()
    };
    st.motion.display = pill(&st);
    let first = st.motion.display.rect().unwrap();
    st.selected_display = Some("Panel-1".into());
    st.motion.display = pill(&st);
    assert!(!st.motion.display.is_moving());
    let second = st.motion.display.rect().unwrap();
    assert!(second.y > first.y);
    st.motion.set_animate(true);
    st.selected_display = Some("Panel-0".into());
    st.motion.display = pill(&st);
    assert!(st.motion.display.step(1. / 60.));
    st.selected_display = Some("Panel-1".into());
    st.motion.display = pill(&st);
    for _ in 0..120 {
        st.motion.display.step(1. / 60.);
    }
    assert!(!st.motion.display.is_moving());
    assert_eq!(st.motion.display.rect(), Some(second));
}

#[test]
fn native_display_layout_and_hit_targets() {
    let gfx = Gfx::new().unwrap();
    let (mut st, mut cfg) = setup();
    for theme in ThemeName::all() {
        cfg.theme = *theme;
        for (size, dpi, scale, mode) in [
            ((720., 640.), 96, 1., "laptop"),
            ((880., 640.), 96, 1., "pointer"),
            ((820., 1180.), 96, 1., "portrait"),
            ((1180., 820.), 96, 1., "landscape"),
            ((720., 480.), 144, 0.85, "compact"),
            ((1280., 720.), 144, 1., "keyboard"),
            ((1440., 900.), 192, 1.35, "large"),
        ] {
            cfg.typography.ui_scale = scale;
            let tokens = DesignTokens::from_config(&cfg);
            let measure = |t: &str, role| gfx.measure(&tokens, t, role);
            let i = schema::index_of(CORNERS[0]).unwrap();
            let keyboard = mode == "keyboard";
            st.kbd_focus = keyboard.then_some(Act::Pick(i, 12));
            st.popup = keyboard.then_some((i, 0.0));
            let f = build(&st, &cfg, tokens.clone(), size, Some((460., 165.)), &measure, Instant::now());
            for act in [Act::Display(0), Act::BarOn(0), Act::DockOn(0), Act::Display(1), Act::BarOn(1), Act::DockOn(1), Act::Open(i)] {
                let r = f.canvas.hits.iter().find(|h| h.1 == act).unwrap().0;
                let pt = (r.x + r.w * 0.5, r.y + r.h * 0.5);
                assert!(r.x >= 0. && r.right() <= size.0 && r.w >= 32. && r.h >= 28., "{act:?} {r:?}");
                if !keyboard {
                    assert_eq!(hit_test(&f.canvas.hits, pt), Some(act));
                }
            }
            if keyboard {
                assert!(f.canvas.hits.iter().any(|h| h.1 == Act::Pick(i, 12)));
            }
            let scale = dpi as f32 / 96.;
            let px = ((size.0 * scale) as i32, (size.1 * scale) as i32);
            let mut surf = RetainedSurface::default();
            surf.render(&gfx, px, dpi, &tokens, tokens.palette.panel_bg, &f.canvas.cmds, None).unwrap();
            if let Some(dir) = std::env::var_os("AETHER_DISPLAY_PROOFS") {
                if matches!(*theme, ThemeName::Snow | ThemeName::Glacier | ThemeName::Hearth) {
                    let tag = theme.label().to_lowercase();
                    crate::d2d::save_review_image(&surf, px, std::path::Path::new(&dir).join(format!("{tag}-{mode}.png")));
                }
                if *theme == ThemeName::Slate {
                    crate::d2d::save_review_image(&surf, px, std::path::Path::new(&dir).join(format!("{mode}.png")));
                }
            }
        }
    }
}

fn has(st: &SettingsState, cfg: &Config, act: Act) -> bool {
    let measure = |t: &str, _: FontRole| t.len() as f32 * 7.;
    build(st, cfg, DesignTokens::from_config(cfg), (880., 900.), None, &measure, Instant::now()).canvas.hits.iter().any(|h| h.1 == act)
}

#[test]
fn first_corner_with_corners_off_wakes_only_that_corner_on_that_screen() {
    let (st, _) = setup();
    let mut cfg = Config::default();
    // Dormant shared defaults and a dormant per-display set from an earlier session.
    cfg.hot_corners.overrides.push(DisplayCorners { display: "Panel-1".into(), actions: [CornerAction::Gaming; 4] });
    assert_ne!(cfg.hot_corners.bottom_left, CornerAction::None);
    assert_eq!(effective(&cfg, &st.screens[0]), OFF);
    assert_eq!(effective(&cfg, &st.screens[1]), OFF, "the runtime gate is closed");
    assert!(!edit(&st, &mut cfg, Act::Pick(schema::index_of(CORNERS[1]).unwrap(), 0)), "choosing Off while off is no change");
    let files = schema::corner_choices().0.iter().position(|&a| a == CornerAction::Files).unwrap();
    assert!(edit(&st, &mut cfg, Act::Pick(schema::index_of(CORNERS[1]).unwrap(), files)));
    let hc = &cfg.hot_corners;
    assert!(hc.enabled);
    assert_eq!([hc.top_left, hc.top_right, hc.bottom_left, hc.bottom_right], OFF, "shared actions stay asleep");
    assert_eq!(effective(&cfg, &st.screens[0]), [CornerAction::None, CornerAction::Files, CornerAction::None, CornerAction::None]);
    assert_eq!(effective(&cfg, &st.screens[1]), OFF, "the other screen stays off");
    assert_eq!(hc.overrides.len(), 1);
    // A second corner on the other screen stays local too.
    assert!(assign(&mut cfg, &st.screens[1], 3, CornerAction::ShowDesktop));
    assert_eq!(effective(&cfg, &st.screens[1])[3], CornerAction::ShowDesktop);
    assert_eq!(effective(&cfg, &st.screens[0])[3], CornerAction::None);
    // Turning each screen off closes the runtime gate again.
    assert!(edit(&st, &mut cfg, Act::CornersOff));
    assert!(cfg.hot_corners.enabled);
    assert!(turn_off(&mut cfg, &st.screens[1]));
    assert!(!cfg.hot_corners.enabled && cfg.hot_corners.overrides.is_empty());
    assert!(!turn_off(&mut cfg, &st.screens[1]));
}

#[test]
fn disabled_bindings_survive_local_edits_and_restore_only_on_request() {
    let (mut st, mut cfg) = setup();
    cfg.hot_corners.enabled = false;
    let previous = shared(&cfg.hot_corners);
    let other = st.screens.pop().unwrap();
    cfg.hot_corners.overrides.push(DisplayCorners { display: other.id().into(), actions: [CornerAction::Today; 4] });
    assert!(assign(&mut cfg, &st.screens[0], 1, CornerAction::QuickNote));
    assert_eq!(missing(&cfg, &st.screens), 1);
    assert_eq!(effective(&cfg, &other), OFF);
    st.selected_display = Some(other.id().into());
    st.screens.push(other);
    assert_eq!(missing(&cfg, &st.screens), 0);
    assert!(edit(&st, &mut cfg, Act::RestoreCorners));
    assert_eq!(effective(&cfg, &st.screens[1]), [CornerAction::Today; 4]);
    assert_eq!(effective(&cfg, &st.screens[0]), [CornerAction::None, CornerAction::QuickNote, CornerAction::None, CornerAction::None]);
    assert!(!edit(&st, &mut cfg, Act::RestoreCorners));
    assert!(turn_off(&mut cfg, &st.screens[0]));
    assert!(restore(&mut cfg, &st.screens[0]));
    assert_eq!(effective(&cfg, &st.screens[0]), previous);
}

#[test]
fn enabled_shared_config_keeps_working_and_per_display_ways_back() {
    let (mut st, mut cfg) = setup();
    let shared = [CornerAction::WindowPicker, CornerAction::ControlCenter, CornerAction::Launcher, CornerAction::ShowDesktop];
    assert_eq!(effective(&cfg, &st.screens[0]), shared);
    assert_eq!(effective(&cfg, &st.screens[1]), shared);
    assert!(!has(&st, &cfg, Act::UseShared) && has(&st, &cfg, Act::CornersOff) && has(&st, &cfg, Act::EditCorners));
    // Off on one display keeps the other on the shared set.
    st.selected_display = Some("Panel-1".into());
    assert!(edit(&st, &mut cfg, Act::CornersOff));
    assert_eq!(effective(&cfg, &st.screens[1]), OFF);
    assert_eq!(effective(&cfg, &st.screens[0]), shared);
    assert!(cfg.hot_corners.enabled);
    assert!(has(&st, &cfg, Act::UseShared) && !has(&st, &cfg, Act::CornersOff));
    assert!(edit(&st, &mut cfg, Act::UseShared));
    assert!(cfg.hot_corners.overrides.is_empty());
    // Matching the shared set again stores no override.
    assert!(assign(&mut cfg, &st.screens[1], 0, CornerAction::Files));
    assert!(assign(&mut cfg, &st.screens[1], 0, CornerAction::WindowPicker));
    assert!(cfg.hot_corners.overrides.is_empty());
    // Disconnected displays keep their corners until forgotten.
    cfg.hot_corners.overrides.push(DisplayCorners { display: "Panel-9".into(), actions: [CornerAction::Today; 4] });
    assert_eq!(missing(&cfg, &st.screens), 1);
    assert!(has(&st, &cfg, Act::ForgetCorners));
    assert!(edit(&st, &mut cfg, Act::ForgetCorners));
    assert!(cfg.hot_corners.overrides.is_empty() && cfg.hot_corners.enabled);
    assert!(!has(&st, &cfg, Act::ForgetCorners));
    // A stale disconnected set is all that runs: forgetting it turns corners off.
    cfg.hot_corners.top_left = CornerAction::None;
    cfg.hot_corners.top_right = CornerAction::None;
    cfg.hot_corners.bottom_left = CornerAction::None;
    cfg.hot_corners.bottom_right = CornerAction::None;
    cfg.hot_corners.overrides.push(DisplayCorners { display: "Panel-9".into(), actions: [CornerAction::Today; 4] });
    assert!(forget_missing(&mut cfg, &st.screens));
    assert!(!cfg.hot_corners.enabled);
    // The disconnected screen is never picked as the selected one.
    st.selected_display = Some("Panel-9".into());
    assert_eq!(selected_monitor(&st).map(|m| m.id()), Some("Panel-0"));
}

#[test]
fn native_compact_corner_editor_dock_recovery_and_pointer() {
    use super::corner_editor::{build as editor, Editor, Hit, Outcome};
    let (st, mut cfg) = setup();
    let m = &st.screens[1];
    let gfx = Gfx::new().unwrap();
    cfg.theme = ThemeName::Hearth;
    cfg.typography.ui_scale = 0.85;
    let tokens = DesignTokens::from_config(&cfg);
    let measure = |t: &str, role| gfx.measure(&tokens, t, role);
    let size = (720., 480.);
    let mut ed = Editor::new(size);
    assert!(edit(&st, &mut cfg, Act::DockOn(1)));
    assert!(assign(&mut cfg, m, 3, CornerAction::Dock));
    let v = editor_view(&cfg, m, 1);
    let c = editor(&tokens, &ed, &v, None, &measure);
    assert!(c.hits.iter().any(|h| h.1 == Hit::EnableDock));
    assert_eq!(ed.click(Some(Hit::EnableDock), &v), Outcome::EnableDock);
    assert!(enable_dock(&mut cfg, m, &st.screens));
    assert_eq!(cfg.dock.displays, ["Panel-0", "Panel-1"]);
    assert!(!enable_dock(&mut cfg, m, &st.screens));
    let v = editor_view(&cfg, m, 1);
    for mode in ["overview", "choose"] {
        let c = editor(&tokens, &ed, &v, Some((719., 479.)), &measure);
        assert!(!c.hits.iter().any(|h| h.1 == Hit::EnableDock));
        crate::d2d::review_scene(&gfx, &tokens, &c.cmds, size, 96, &format!("corners-{mode}"));
        if mode == "overview" {
            assert_eq!(ed.click(hit_test(&c.hits, (719., 479.)), &v), Outcome::Redraw);
        } else {
            assert_eq!(c.hits.iter().filter(|h| matches!(h.1, Hit::Choice(_))).count(), schema::corner_choices().0.len());
        }
    }
}

#[test]
fn native_full_screen_corner_editor_renders_on_the_chosen_monitor() {
    use super::corner_editor::{build as editor, Editor, Hit};
    let gfx = Gfx::new().unwrap();
    let (st, mut cfg) = setup();
    for theme in ThemeName::all() {
        cfg.theme = *theme;
        for (n, (m, dpi, scale)) in [(&st.screens[0], 144u32, 1.0f32), (&st.screens[1], 120, 1.35)].into_iter().enumerate() {
            cfg.typography.ui_scale = scale;
            let tokens = DesignTokens::from_config(&cfg);
            let measure = |t: &str, role| gfx.measure(&tokens, t, role);
            let k = dpi as f32 / 96.;
            let px = (m.rect.right - m.rect.left, m.rect.bottom - m.rect.top);
            let mut ed = Editor::new((px.0 as f32 / k, px.1 as f32 / k));
            let v = editor_view(&cfg, m, n);
            let initial = editor(&tokens, &ed, &v, None, &measure);
            assert!(initial.hits.iter().any(|h| h.1 == Hit::Done) && initial.hits.iter().any(|h| h.1 == Hit::Off));
            ed.focus = 3;
            ed.click(Some(Hit::Corner(3)), &v);
            let c = editor(&tokens, &ed, &v, None, &measure);
            assert_eq!(c.hits.iter().filter(|h| matches!(h.1, Hit::Choice(_))).count(), schema::corner_choices().0.len());
            let mut surf = RetainedSurface::default();
            surf.render(&gfx, px, dpi, &tokens, tokens.palette.panel_bg, &c.cmds, None).unwrap();
            if let Some(dir) = std::env::var_os("AETHER_DISPLAY_PROOFS") {
                if matches!(*theme, ThemeName::Slate | ThemeName::Hearth) {
                    let prefix = if *theme == ThemeName::Hearth { "hearth-" } else { "" };
                    crate::d2d::save_review_image(&surf, px, std::path::Path::new(&dir).join(format!("{prefix}corner-editor-{n}.png")));
                }
            }
        }
    }
}
