//! Today popover: date, quick focus timer controls, compact notes and a link to Windows
//! notifications, opened from the bar clock.
//!
//! A level-2 [`aether_ui::PopoverHost`] (344 DIP wide) built from borderless level-1 groups,
//! with press feedback on buttons (fills / icons only). The focus timer row
//! ticks once per second through [`crate::frame::arm_timer`] (stops while the session is locked)
//! while it runs and the popover is open; content frames run only while a press settles.

mod calendar;

use std::cell::RefCell;
use calendar::Calendar;

use aether_types::{DesignTokens, PomodoroPhase, PomodoroSnapshot, QuickNote};
use aether_ui::motion::PressFeedback;
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, ListRow, ListRowStyle, SectionHeader};
use chrono::{Local, TimeZone};

use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 344.0;
const PAD: f32 = 16.0;
const GROUP_GAP: f32 = 16.0;
const ROW_H: f32 = 44.0;
const IW: f32 = WIDTH - 2.0 * PAD;
/// Notes shown at most.
const MAX_NOTES: usize = 6;
/// Longest note text accepted from the inline input.
const MAX_NOTE_CHARS: usize = 200;
/// 1 Hz focus-timer tick on the popover owner window (a clock, never an animation).
pub const TICK_TIMER: usize = 0x7D;

const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_RESET: &str = "\u{E72C}";
const GLYPH_ADD: &str = "\u{E710}";
const GLYPH_REMOVE: &str = "\u{E711}";

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
pub enum TodayAction {
    Month(bool),
    Date(chrono::NaiveDate),
    CopyDate(chrono::NaiveDate),
    Fold,
    StartFocus,
    PauseResume,
    Reset,
    FocusInput,
    AddNote,
    DeleteNote(u64),
    ToggleNote(u64),
    Notifications,
}

impl TodayAction {
    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}

/// Inputs of one Today frame.
pub struct TodayView<'a> {
    pub now: i64,
    calendar: Calendar,
    pub pomo: &'a PomodoroSnapshot,
    pub focus_mins: u32,
    pub notes: &'a [QuickNote],
    pub input: &'a str,
    pub input_focused: bool,
    pub scroll: f32,
    pub press: &'a PressFeedback<u64>,
}

/// Trailing `max` characters with a leading ellipsis when longer.
fn tail(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        s.to_string()
    } else {
        let skip = n.saturating_sub(max.saturating_sub(1));
        format!("…{}", s.chars().skip(skip).collect::<String>())
    }
}

/// Ghost icon button whose fill / icon (never text) follows press feedback.
fn icon_button(c: &mut Canvas<TodayAction>, press: &PressFeedback<u64>, r: Rect, glyph: &str, action: Option<TodayAction>) {
    let s = action.as_ref().map_or(1.0, |a| press.scale(a.key()));
    c.with_transform(r, s, (0.0, 0.0), |c| {
        Button::new("", ButtonStyle::Ghost).icon(glyph).draw(c, r, action);
    });
}

fn mmss(secs: u32) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn header(c: &mut Canvas<TodayAction>, y: f32, title: &str, action: Option<(&str, TodayAction)>) -> f32 {
    let h = SectionHeader::height(&c.tokens);
    let r = Rect::new(PAD, y, IW, h);
    match action {
        Some((label, a)) => {
            SectionHeader { title, action: Some(label) }.draw(c, r, Some(a));
        }
        None => {
            SectionHeader::new(title).draw(c, r, None::<TodayAction>);
        }
    }
    y + h
}

fn group(c: &mut Canvas<TodayAction>, r: Rect) {
    let fill = c.pal.pill_bg;
    c.fill(r, 12.0, fill);
}

/// Builds the Today content in card-local DIPs; returns the canvas and its total content height.
pub fn build(v: &TodayView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<TodayAction>, f32) {
    let mut c: Canvas<TodayAction> = Canvas::new(tokens.clone(), mouse);
    let text = c.pal.text;
    let muted = c.pal.readable_muted(c.pal.pill_bg);
    let dt = Local.timestamp_opt(v.now, 0).single().unwrap_or_else(Local::now);
    let top = PAD - v.scroll;
    let mut y = v.calendar.draw(&mut c, top, dt.date_naive(), v.press);

    // Focus timer.
    y = header(&mut c, y + GROUP_GAP, "Focus", None);
    let g = Rect::new(PAD, y, IW, 56.0);
    group(&mut c, g);
    let p = v.pomo;
    let idle = p.phase == PomodoroPhase::Idle;
    let secs = if idle { v.focus_mins.max(1) * 60 } else { p.remaining_secs };
    c.text(Rect::new(PAD + 12.0, y, 96.0, g.h), mmss(secs), FontRole::MonoBig, text, Align::Left);
    let state = match (p.phase, p.running) {
        (PomodoroPhase::Idle, _) => "Ready",
        (_, false) => "Paused",
        (PomodoroPhase::Break, true) => "Break",
        (PomodoroPhase::Focus, true) => "Focus",
    };
    c.text(Rect::new(PAD + 112.0, y, 80.0, g.h), state, FontRole::Small, muted, Align::Left);
    let reset = Rect::new(PAD + IW - 12.0 - 32.0, y + 12.0, 32.0, 32.0);
    let play = Rect::new(reset.x - 4.0 - 32.0, y + 12.0, 32.0, 32.0);
    let (glyph, action) = if idle {
        (GLYPH_PLAY, TodayAction::StartFocus)
    } else {
        (if p.running { GLYPH_PAUSE } else { GLYPH_PLAY }, TodayAction::PauseResume)
    };
    icon_button(&mut c, v.press, play, glyph, Some(action));
    if !idle {
        icon_button(&mut c, v.press, reset, GLYPH_RESET, Some(TodayAction::Reset));
    }
    y = g.bottom();

    // Notes: newest first, inline input on top.
    y = header(&mut c, y + GROUP_GAP, "Notes", None);
    let shown: Vec<&QuickNote> = v.notes.iter().rev().take(MAX_NOTES).collect();
    let g = Rect::new(PAD, y, IW, ROW_H * (shown.len() as f32 + 1.0));
    group(&mut c, g);
    let input = Rect::new(PAD, y, IW, ROW_H);
    let (label, ink) = match (v.input, v.input_focused) {
        ("", false) => ("New note".to_string(), muted),
        (t, true) => (format!("{}\u{258F}", tail(t, 38)), text),
        (t, false) => (tail(t, 38), text),
    };
    if v.input_focused {
        let wash = aether_types::ThemePalette::with_alpha(c.pal.pill_hover, 0xC0);
        c.fill(input, 12.0, wash);
    }
    c.text(Rect::new(PAD + 12.0, y, IW - 64.0, ROW_H), label, FontRole::Body, ink, Align::Left);
    c.hit(Rect::new(PAD, y, IW - 48.0, ROW_H), TodayAction::FocusInput);
    let add = Rect::new(PAD + IW - 12.0 - 32.0, y + 6.0, 32.0, 32.0);
    let can_add = !v.input.trim().is_empty();
    icon_button(&mut c, v.press, add, GLYPH_ADD, can_add.then_some(TodayAction::AddNote));
    for (i, n) in shown.iter().enumerate() {
        let r = Rect::new(PAD, y + ROW_H * (i as f32 + 1.0), IW, ROW_H);
        let sep = aether_types::ThemePalette::with_alpha(c.pal.border, 0x80);
        c.line((PAD + 12.0, r.y - 0.5), (PAD + IW, r.y - 0.5), sep, 1.0);
        let ink = if n.done { muted } else { text };
        c.text(Rect::new(PAD + 12.0, r.y, IW - 64.0, ROW_H), &*n.text, FontRole::Body, ink, Align::Left);
        c.hit(Rect::new(PAD, r.y, IW - 48.0, ROW_H), TodayAction::ToggleNote(n.id));
        let del = Rect::new(PAD + IW - 12.0 - 32.0, r.y + 6.0, 32.0, 32.0);
        icon_button(&mut c, v.press, del, GLYPH_REMOVE, Some(TodayAction::DeleteNote(n.id)));
    }
    y = g.bottom();

    // Windows owns its notification list; this only opens it.
    y += GROUP_GAP;
    let r = Rect::new(PAD, y, IW, ROW_H);
    group(&mut c, r);
    let row = ListRow { label: "Windows notifications", ..Default::default() };
    row.draw(&mut c, r, ListRowStyle { value: Some("›"), ..Default::default() }, Some(TodayAction::Notifications));
    (c, (r.bottom() + v.scroll + PAD).ceil())
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    calendar: Calendar,
    pressed: Option<TodayAction>,
    pop: Option<Pop<TodayAction>>,
    input: String,
    input_focused: bool,
    scroll: f32,
    content_h: f32,
    ticking: bool,
    press: PressFeedback<u64>,
    /// Pending dirty rect for a hover-only frame (`None` = whole card).
    dirty: Option<Rect>,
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

/// Repaints after a data change (no-op while closed).
pub fn refresh() {
    if is_open() {
        render();
    }
}

/// v5.1: toggles Today under `anchor` (its bar / monitor); `focus_note` opens it with the note
/// input focused (or focuses it when already open).
pub fn toggle_at(anchor: &crate::anchor::BarAnchor, focus_note: bool) {
    if is_open() {
        if focus_note {
            with_state(|s| {
                s.input_focused = true;
                s.calendar.collapsed = true;
                s.dirty = None;
                s.scroll = 0.0;
            });
            render();
        } else {
            hide();
        }
        return;
    }
    open_at(anchor.popover(), focus_note);
}

/// `WM_APP_TODAY`: toggles the panel.
pub fn toggle() {
    if is_open() {
        hide();
        return;
    }
    open_at(pop::bar_anchor(|a| *a == crate::bar_ui::CLOCK_ACTION), false);
}

fn open_at(anchor: aether_ui::Anchor, focus_note: bool) {
    if crate::app::game_on_panel_monitor(anchor) {
        return;
    }
    pop::hide_all_except("today");
    let animate = crate::app::animations();
    with_state(|s| {
        s.calendar = Calendar { collapsed: focus_note, ..Default::default() };
        s.pressed = None;
        s.input_focused = focus_note;
        s.scroll = 0.0;
        s.dirty = None;
        s.press = PressFeedback::default();
        s.press.set_animate(animate);
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_TODAY)).show(anchor);
    });
    render();
}

/// Closes it (display change, game focus, Esc).
pub fn hide() {
    with_state(|s| {
        s.input_focused = false;
        if let Some(p) = s.pop.as_mut() {
            p.hide();
        }
    });
    sync_tick(false);
}

/// Drops Today popover UI state before OLE / COM teardown on process exit.
pub fn teardown() {
    sync_tick(false);
    with_state(|s| *s = State::default());
}

/// 1 Hz tick from the owner window while the focus timer runs.
pub fn tick() {
    if is_open() {
        render();
    } else {
        sync_tick(false);
    }
}

/// Arms / disarms the 1 Hz tick (a pausable timer: it stops while the session is locked).
fn sync_tick(want: bool) {
    let changed = with_state(|s| std::mem::replace(&mut s.ticking, want) != want).unwrap_or(false);
    if !changed {
        return;
    }
    let Some(owner) = pop::owner() else { return };
    if want {
        crate::frame::arm_timer(owner, TICK_TIMER, 1000, None);
    } else {
        crate::frame::disarm_timer(owner, TICK_TIMER);
    }
}

fn render() {
    let shared = crate::app::shared();
    let pomo = shared.pomodoro_snapshot();
    let cfg = crate::app::config();
    let notes = crate::app::with_app(|a| a.notes.items().to_vec()).unwrap_or_default();
    let tokens = pop::tokens();
    let now = chrono::Utc::now().timestamp();
    let open = with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return false };
        if !p.is_visible() {
            return false;
        }
        let max_h = p.max_height_dip().unwrap_or(640.0).max(240.0);
        let view = TodayView {
            now,
            calendar: s.calendar,
            pomo: &pomo,
            focus_mins: cfg.pomodoro_focus_mins,
            notes: &notes,
            input: &s.input,
            input_focused: s.input_focused,
            scroll: s.scroll,
            press: &s.press,
        };
        let (canvas, total_h) = build(&view, &tokens, p.mouse);
        s.content_h = total_h;
        let max_scroll = (total_h - max_h).max(0.0);
        let dirty = s.dirty.take();
        if s.scroll > max_scroll {
            s.scroll = max_scroll;
            let view = TodayView { scroll: s.scroll, ..view };
            let (canvas, _) = build(&view, &tokens, p.mouse);
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        } else {
            p.present_dirty(&tokens, canvas, (WIDTH, total_h.min(max_h)), dirty);
        }
        p.set_frames(s.press.is_moving());
        true
    })
    .unwrap_or(false);
    sync_tick(open && pomo.running);
}

/// Text typed for virtual key `vk` with the current keyboard state, if any.
pub(crate) fn typed_char(vk: u16) -> Option<char> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, MapVirtualKeyW, ToUnicode, MAPVK_VK_TO_VSC};
    let mut state = [0u8; 256];
    let mut buf = [0u16; 4];
    // SAFETY: sized buffers; flag 4 keeps the keyboard's dead-key state untouched.
    let n = unsafe {
        if GetKeyboardState(&mut state).is_err() {
            return None;
        }
        let scan = MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC);
        ToUnicode(u32::from(vk), scan, Some(&state), &mut buf, 4)
    };
    if n <= 0 {
        return None;
    }
    char::decode_utf16(buf[..n as usize].iter().copied()).next()?.ok().filter(|c| !c.is_control())
}

/// Applies a key to the note input; returns whether it changed or should add the note.
fn edit_input(input: &mut String, vk: u16, ch: Option<char>) -> (bool, bool) {
    match vk {
        pop::VK_RETURN => (false, !input.trim().is_empty()),
        pop::VK_BACK => (input.pop().is_some(), false),
        _ => match ch {
            Some(c) if input.chars().count() < MAX_NOTE_CHARS => {
                input.push(c);
                (true, false)
            }
            _ => (false, false),
        },
    }
}

/// Drains popover input (posted to the owner window).
pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let mut redraw = false;
    let mut run: Vec<TodayAction> = Vec::new();
    for ev in inputs {
        match ev {
            Input::Dismissed => {
                with_state(|s| {
                    s.input_focused = false;
                    s.press.release_all();
                    if let Some(p) = s.pop.as_mut() {
                        p.set_frames(false);
                    }
                });
                sync_tick(false);
                return;
            }
            Input::Frame(dt) => {
                let moving = with_state(|s| s.press.step(dt)).unwrap_or(false);
                redraw = true;
                if !moving {
                    with_state(|s| s.pop.as_mut().map(|p| p.set_frames(false)));
                }
            }
            Input::Move(x, y) => {
                redraw |= with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    let after = p.hit_at_mouse().map(|(r, _)| r);
                    if before == after {
                        return false;
                    }
                    s.dirty = pop::pad_union(before, after, 2.0);
                    true
                })
                .unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    if p.mouse.take().is_none() {
                        return false;
                    }
                    s.dirty = pop::pad_union(before, None, 2.0);
                    true
                })
                .unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    s.pressed = s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a);
                    if let Some(a) = &s.pressed {
                        s.press.press(a.key());
                    }
                    s.dirty = None;
                });
                redraw = true;
            }
            Input::Up(x, y) => {
                let pressed = with_state(|s| {
                    s.press.release_all();
                    s.dirty = None;
                    s.pressed.take()
                }).flatten();
                redraw = true;
                let released = with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten();
                if let Some(a) = released.filter(|a| pressed.as_ref() == Some(a)) {
                    run.push(a);
                } else {
                    with_state(|s| s.input_focused = false);
                    redraw = true;
                }
            }
            Input::Key(vk) => {
                let focused = with_state(|s| s.input_focused).unwrap_or(false);
                if vk == 0x09 {
                    with_state(|s| {
                        s.input_focused = !focused;
                        s.calendar.collapsed = !focused;
                        s.scroll = 0.;
                        s.dirty = None;
                    });
                    redraw = true;
                } else if focused {
                    let ch = typed_char(vk);
                    let (changed, add) = with_state(|s| edit_input(&mut s.input, vk, ch)).unwrap_or((false, false));
                    redraw |= changed;
                    if add {
                        run.push(TodayAction::AddNote);
                    }
                } else if let Some(action) = with_state(|s| s.calendar.key(vk, Local::now().date_naive())).flatten() {
                    redraw |= activate(action);
                }
            }
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(640.0);
                    let changed = pop::wheel_scroll(&mut s.scroll, delta, ROW_H, s.content_h, max_h);
                    if changed {
                        s.dirty = None;
                    }
                    changed
                })
                .unwrap_or(false);
            }
            Input::RightUp(..) | Input::Back => {}
        }
    }
    for a in run {
        redraw |= activate(a);
    }
    if redraw && is_open() {
        render();
    }
}

/// The list on screen already shows the change, so a note that did not reach the disk must say so.
fn check_notes() {
    if crate::app::with_app(|a| a.notes.take_failed()).unwrap_or(false) {
        crate::app::set_bar_toast("Your notes couldn't be saved. They are gone when Snow closes".into(), false);
    }
}

fn timer(f: impl FnOnce(&mut aether_system::PomodoroTimer)) {
    f(&mut crate::app::shared().pomodoro.lock());
    crate::app::arm_clock();
    crate::app::invalidate(crate::app::windows().bar);
}

fn activate(a: TodayAction) -> bool {
    with_state(|s| s.dirty = None);
    match a {
        TodayAction::Month(_) | TodayAction::Date(_) | TodayAction::Fold => {
            with_state(|s| {
                s.input_focused = false;
                s.scroll = 0.;
                s.calendar.apply(a, Local::now().date_naive());
            });
        }
        TodayAction::CopyDate(date) => {
            crate::app::shared().run_shell(move || {
                aether_launcher::copy_text(&date.to_string())?;
                Ok(format!("Copied {date}"))
            });
        }
        TodayAction::StartFocus => {
            let mins = crate::app::config().pomodoro_focus_mins.max(1);
            timer(|p| p.start_focus(mins));
        }
        TodayAction::PauseResume => timer(|p| p.toggle_pause()),
        TodayAction::Reset => timer(|p| p.reset()),
        TodayAction::FocusInput => {
            with_state(|s| s.input_focused = true);
        }
        TodayAction::AddNote => {
            let text = with_state(|s| std::mem::take(&mut s.input)).unwrap_or_default();
            crate::app::with_app(|a| a.notes.add(&text));
            check_notes();
        }
        TodayAction::DeleteNote(id) => {
            crate::app::with_app(|a| a.notes.delete(id));
            check_notes();
        }
        TodayAction::ToggleNote(id) => {
            crate::app::with_app(|a| a.notes.toggle_done(id));
            check_notes();
        }
        TodayAction::Notifications => {
            hide();
            // `ms-actioncenter:` only under the NoWinKeys policy, else a tagged Win+N.
            crate::app::shared().run_quiet(crate::taskbar_ctl::trigger_notification_center);
            return false;
        }
    }
    true
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use aether_types::Config;
    use aether_ui::scene::Cmd;

    /// Today with sample notes, for render proofs.
    pub(crate) fn sample(tokens: &DesignTokens) -> (Vec<Cmd>, f32) {
        let notes = [QuickNote { id: 1, text: "Book the train for Friday".into(), done: false, created_epoch: 0 }];
        let (c, h) = build(&view(&PomodoroSnapshot::default(), &notes, ""), tokens, None);
        (c.cmds, h)
    }

    fn texts(c: &Canvas<TodayAction>) -> Vec<String> {
        c.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(text.to_string()) } else { None }).collect()
    }

    thread_local! {
        static PRESS: &'static PressFeedback<u64> = Box::leak(Box::default());
    }

    fn view<'a>(p: &'a PomodoroSnapshot, notes: &'a [QuickNote], input: &'a str) -> TodayView<'a> {
        let press = PRESS.with(|p| *p);
        TodayView {
            now: 1_796_000_000,
            calendar: Calendar::default(),
            pomo: p,
            focus_mins: 25,
            notes,
            input,
            input_focused: !input.is_empty(),
            scroll: 0.0,
            press,
        }
    }

    fn assert_clean(c: &Canvas<TodayAction>) {
        crate::control_center::pop::test_util::assert_clamped(&c.cmds);
    }

    #[test]
    fn native_calendar_pointer_keyboard_and_quick_note() {
        use aether_types::ThemeName;
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let idle = PomodoroSnapshot::default();
        let notes = [QuickNote { id: 1, text: "Book the train for Friday".into(), done: false, created_epoch: 0 }];
        let date = Local.with_ymd_and_hms(2026, 12, 18, 14, 30, 0).single().unwrap();
        for (theme, name, scale, dpi, compact) in [
            (ThemeName::Hearth, "hearth", 1., 96, false),
            (ThemeName::Snow, "snow", 1., 96, false),
            (ThemeName::Glacier, "glacier", 1., 96, false),
            (ThemeName::Snow, "compact", 0.85, 144, true),
            (ThemeName::Glacier, "large", 1.35, 192, false),
        ] {
            let mut cfg = Config { theme, ..Default::default() };
            cfg.typography.ui_scale = scale;
            let tokens = DesignTokens::from_config(&cfg);
            let mut v = view(&idle, &notes, if compact { "Check departure time" } else { "" });
            v.now = date.timestamp();
            v.calendar.collapsed = compact;
            if theme == ThemeName::Glacier {
                let key = windows::Win32::UI::Input::KeyboardAndMouse::VK_RIGHT;
                v.calendar.apply(v.calendar.key(key.0, date.date_naive()).unwrap(), date.date_naive());
            }
            let (c, h) = build(&v, &tokens, None);
            assert_clean(&c);
            assert_eq!(c.hits.iter().any(|(_, a)| matches!(a, TodayAction::CopyDate(_))), !compact);
            if !compact {
                let first = chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
                assert!(c.hits.iter().any(|(_, a)| *a == TodayAction::Date(first)));
            }
            for (r, a) in &c.hits {
                assert!(r.right() <= WIDTH + 0.01 && r.bottom() <= h, "{a:?}");
                if matches!(a, TodayAction::Date(_) | TodayAction::Month(_) | TodayAction::Fold) {
                    assert_eq!(aether_ui::scene::hit_test(&c.hits, (r.x + 0.5 * r.w, r.y + 0.5 * r.h)).as_ref(), Some(a));
                }
            }
            crate::d2d::review_scene(&gfx, &tokens, &c.cmds, (WIDTH, h), dpi, &format!("today-{name}"));
        }
    }

    #[test]
    fn builds_date_focus_notes_and_windows_link() {
        let tokens = DesignTokens::from_config(&Config::default());
        let idle = PomodoroSnapshot::default();
        let notes = vec![QuickNote { id: 7, text: "Buy milk".into(), done: false, created_epoch: 0 }];
        let (c, h) = build(&view(&idle, &notes, ""), &tokens, None);
        let t = texts(&c);
        for want in ["Focus", "25:00", "Ready", "Notes", "New note", "Buy milk", "Windows notifications"] {
            assert!(t.iter().any(|x| x == want), "{want}: {t:?}");
        }
        let has = |a: &TodayAction| c.hits.iter().any(|(_, h)| h == a);
        assert!(has(&TodayAction::StartFocus) && has(&TodayAction::DeleteNote(7)) && has(&TodayAction::Notifications));
        assert!(!has(&TodayAction::Reset), "nothing to reset while idle");
        assert!(!has(&TodayAction::AddNote), "empty input cannot add");
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. })), "borderless");
        assert_clean(&c);
        for (r, a) in &c.hits {
            assert!(r.right() <= WIDTH + 0.01 && r.bottom() <= h, "{a:?}");
        }

        let running = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 61, total_secs: 1500, running: true };
        let (c, _) = build(&view(&running, &[], "Call mom"), &tokens, None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "01:01") && t.iter().any(|x| x == "Focus"));
        assert!(t.iter().any(|x| x.starts_with("Call mom")), "{t:?}");
        assert!(c.hits.iter().any(|(_, a)| *a == TodayAction::Reset) && c.hits.iter().any(|(_, a)| *a == TodayAction::AddNote));
    }

    #[test]
    fn press_settles_and_releases_frames() {
        let mut p = PressFeedback::<u64>::default();
        p.press(TodayAction::StartFocus.key());
        p.release_all();
        crate::control_center::pop::test_util::settle(|dt| p.step(dt));
        assert!(!p.is_moving());
        let tokens = std::sync::Arc::new(DesignTokens::from_config(&Config::default()));
        let mut pop: Pop<TodayAction> = Pop::new(pop::MSG_TODAY);
        pop.show(aether_ui::Anchor::Point(100, 100));
        let idle = PomodoroSnapshot::default();
        let (c, h) = build(&view(&idle, &[], ""), &tokens, None);
        pop.present(&tokens, c, (WIDTH, h));
        pop.set_frames(true);
        pop.set_frames(p.is_moving());
        assert!(!pop.frames_on());
        pop.hide();
        drop(pop);
        crate::control_center::pop::test_util::assert_zero_subscribers();
    }

    #[test]
    fn note_input_edits_and_submits() {
        let mut s = String::new();
        assert_eq!(edit_input(&mut s, 0x41, Some('a')), (true, false));
        assert_eq!(edit_input(&mut s, 0x0D, None), (false, true));
        assert_eq!(edit_input(&mut s, 0x08, None), (true, false));
        assert_eq!(edit_input(&mut s, 0x0D, None), (false, false), "empty input never adds");
        assert_eq!(edit_input(&mut s, 0x08, None), (false, false));
    }
}
