//! Keyboard layout switcher popover anchored below the top bar's Keyboard (`PL` / `US`) pill.
//!
//! Captures the foreground window before opening so selecting a layout switches the app the user
//! was actually typing in (rather than AetherShell itself), then updates the top bar immediately.

use std::cell::RefCell;

use aether_system::KeyboardLayoutInfo;
use aether_types::{ControlCommand, DesignTokens, ThemePalette};
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{focus_ring, ListRow, ListRowStyle, SectionHeader};

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 304.0;
const PAD: f32 = 16.0;
const IW: f32 = WIDTH - 2.0 * PAD;
const GROUP_GAP: f32 = 16.0;
const GROUP_R: f32 = 12.0;
const ROW_H: f32 = 44.0;
const GLYPH_CHECK: &str = "\u{E73E}";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KbAction {
    Select(isize),
    LanguageSettings,
}

pub struct KbView<'a> {
    pub layouts: &'a [KeyboardLayoutInfo],
    pub focused: Option<usize>,
    pub scroll: f32,
}

/// Builds the keyboard layout switcher canvas in card-local DIPs; returns `(canvas, content_height)`.
pub fn build(v: &KbView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<KbAction>, f32) {
    let mut c: Canvas<KbAction> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let muted = p.readable_muted(p.pill_bg);
    let hh = SectionHeader::height(tokens);
    let mut y = PAD - v.scroll;

    SectionHeader::new("Keyboard layout").draw(&mut c, Rect::new(PAD, y, IW, hh), None::<KbAction>);
    y += hh;

    if v.layouts.is_empty() {
        let g = Rect::new(PAD, y, IW, ROW_H);
        c.fill(g, GROUP_R, p.pill_bg);
        c.text(Rect::new(PAD + 12.0, y, IW - 24.0, ROW_H), "No keyboard layouts found", FontRole::Body, muted, Align::Left);
        y = g.bottom();
    } else {
        let g = Rect::new(PAD, y, IW, ROW_H * v.layouts.len() as f32);
        c.fill(g, GROUP_R, p.pill_bg);
        for (i, lay) in v.layouts.iter().enumerate() {
            let r = Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H);
            let hovered = c.hovered(&r);
            if lay.active {
                c.fill(r, 8.0, tokens.selected_bg);
            } else if hovered {
                c.fill(r, 8.0, p.pill_hover);
            }
            // Compact layout code pill (`US`, `PL`, ...).
            let badge = Rect::new(r.x + 12.0, r.y + (ROW_H - 24.0) * 0.5, 36.0, 24.0);
            let (badge_bg, badge_ink) = if lay.active {
                (p.accent, tokens.on_accent)
            } else {
                (p.pill_hover, p.text)
            };
            c.fill(badge, 6.0, badge_bg);
            c.text(badge, &*lay.short_label, FontRole::Small, badge_ink, Align::Center);

            let check_w = if lay.active { 24.0 } else { 0.0 };
            let name_x = badge.right() + 10.0;
            let name_w = (r.right() - 12.0 - check_w - name_x).max(0.0);
            c.text(
                Rect::new(name_x, r.y, name_w, ROW_H),
                &*lay.display_name,
                if lay.active { FontRole::BodyBold } else { FontRole::Body },
                p.text,
                Align::Left,
            );
            if lay.active {
                c.text(Rect::new(r.right() - 32.0, r.y, 20.0, ROW_H), GLYPH_CHECK, FontRole::Icon, p.accent, Align::Center);
            }
            if v.focused == Some(i) {
                focus_ring(&mut c, r.inset(1.0, 1.0), 8.0, p.accent);
            }
            if i + 1 < v.layouts.len() {
                let sep = ThemePalette::with_alpha(p.border, 0x80);
                c.line((name_x, r.bottom() - 0.5), (PAD + IW, r.bottom() - 0.5), sep, 1.0);
            }
            c.hit(r, KbAction::Select(lay.hkl));
        }
        y = g.bottom();
    }

    // Tertiary Windows language settings link.
    y += GROUP_GAP;
    let footer = Rect::new(PAD, y, IW, ROW_H);
    c.fill(footer, GROUP_R, p.pill_bg);
    let row = ListRow { label: "Language settings", ..Default::default() };
    row.draw(&mut c, footer, ListRowStyle { value: Some("›"), ..Default::default() }, Some(KbAction::LanguageSettings));
    if v.focused == Some(v.layouts.len()) {
        focus_ring(&mut c, footer.inset(1.0, 1.0), GROUP_R, p.accent);
    }
    y = footer.bottom();

    (c, (y + v.scroll + PAD).ceil())
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<KbAction>>,
    layouts: Vec<KeyboardLayoutInfo>,
    target_hwnd: Option<isize>,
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

pub fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        hide();
        return;
    }
    if crate::app::shared().game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    // Capture the foreground window BEFORE showing our popover so switching applies to it.
    // SAFETY: plain foreground window query.
    let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    let target = (!fg.is_invalid()).then_some(fg.0 as isize);

    crate::control_center::hide();
    crate::sound_flyout::hide();
    crate::today::hide();
    crate::quick_captures::hide();
    crate::background_apps::hide();
    crate::gaming_flyout::hide();
    crate::ai_flyout::hide();

    let layouts = aether_system::list_keyboard_layouts(target);
    let initial_focus = layouts.iter().position(|l| l.active);
    with_state(|s| {
        s.layouts = layouts;
        s.target_hwnd = target;
        s.focused = initial_focus;
        s.scroll = 0.0;
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_KB)).show(anchor.popover());
    });
    render();
}

pub fn hide() {
    with_state(|s| {
        if let Some(p) = s.pop.as_mut() {
            p.hide();
        }
        s.focused = None;
        s.scroll = 0.0;
    });
}

/// Drops popover UI state before OLE / COM teardown on process exit.
pub fn teardown() {
    with_state(|s| *s = State::default());
}

fn render() {
    let tokens = pop::tokens();
    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        let max_h = p.max_height_dip().unwrap_or(560.0).max(200.0);
        let view = KbView { layouts: &s.layouts, focused: s.focused, scroll: s.scroll };
        let (canvas, total_h) = build(&view, &tokens, p.mouse);
        s.content_h = total_h;
        let clamped_scroll = s.scroll.clamp(0.0, (total_h - max_h).max(0.0));
        if (clamped_scroll - s.scroll).abs() > 0.5 {
            s.scroll = clamped_scroll;
            let view = KbView { layouts: &s.layouts, focused: s.focused, scroll: s.scroll };
            let (canvas, _) = build(&view, &tokens, p.mouse);
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        } else {
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        }
    });
}

pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let mut redraw = false;
    let mut run: Option<KbAction> = None;
    for ev in inputs {
        match ev {
            Input::Dismissed => {
                with_state(|s| {
                    s.focused = None;
                    s.scroll = 0.0;
                });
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
                run = with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten();
            }
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(560.0);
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
                const VK_TAB: u16 = 0x09;
                match vk {
                    VK_UP | VK_DOWN | VK_TAB => {
                        redraw |= with_state(|s| {
                            let count = s.layouts.len() + 1;
                            if count == 0 {
                                return false;
                            }
                            let next = match (s.focused, vk == VK_UP) {
                                (None, false) => 0,
                                (None, true) => count - 1,
                                (Some(i), false) => (i + 1) % count,
                                (Some(i), true) => (i + count - 1) % count,
                            };
                            s.focused = Some(next);
                            true
                        })
                        .unwrap_or(false);
                    }
                    VK_RETURN | VK_SPACE => {
                        run = with_state(|s| {
                            let idx = s.focused?;
                            if idx < s.layouts.len() {
                                Some(KbAction::Select(s.layouts[idx].hkl))
                            } else {
                                Some(KbAction::LanguageSettings)
                            }
                        })
                        .flatten();
                    }
                    _ => {}
                }
            }
            Input::Down(..) | Input::RightUp(..) | Input::Frame(_) | Input::Back => {}
        }
    }
    if let Some(action) = run {
        let target = with_state(|s| s.target_hwnd).flatten();
        hide();
        match action {
            KbAction::Select(hkl) => {
                let label = with_state(|s| {
                    s.layouts.iter().find(|l| l.hkl == hkl).map(|l| l.short_label.clone())
                })
                .flatten();
                aether_system::set_keyboard_layout(hkl, target);
                crate::app::shared().set_keyboard_layout_hint(label, target);
                crate::app::invalidate_bars();
            }
            KbAction::LanguageSettings => {
                crate::app::shared().control_command(ControlCommand::OpenUri("ms-settings:regionlanguage"));
            }
        }
        return;
    }
    if redraw && is_open() {
        render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_center::pop::test_util::assert_clamped;
    use aether_types::Config;
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn texts(c: &Canvas<KbAction>) -> Vec<String> {
        c.cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Text { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn renders_installed_layouts_with_active_state_and_settings_link() {
        let layouts = vec![
            KeyboardLayoutInfo { hkl: 0x0409, short_label: "US".into(), display_name: "English (United States)".into(), active: false },
            KeyboardLayoutInfo { hkl: 0x0415, short_label: "PL".into(), display_name: "Polish (Poland)".into(), active: true },
        ];
        let v = KbView { layouts: &layouts, focused: Some(1), scroll: 0.0 };
        let (c, h) = build(&v, &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "Keyboard layout"));
        assert!(t.iter().any(|x| x == "US") && t.iter().any(|x| x == "PL"));
        assert!(t.iter().any(|x| x == "Polish (Poland)"));
        assert!(t.iter().any(|x| x == "Language settings"));
        assert!(c.hits.iter().any(|(_, a)| *a == KbAction::Select(0x0409)));
        assert!(c.hits.iter().any(|(_, a)| *a == KbAction::Select(0x0415)));
        assert!(c.hits.iter().any(|(_, a)| *a == KbAction::LanguageSettings));
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }
}
