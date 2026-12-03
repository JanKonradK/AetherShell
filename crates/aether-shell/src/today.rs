//! Today popover: date, upcoming events, quick focus timer controls, compact notes and a link to
//! Windows notifications, opened from the bar clock.
//!
//! A level-2 [`aether_ui::PopoverHost`] (344 DIP wide) built from borderless level-1 groups.
//! The focus timer row ticks once per second while it runs and the popover is open.

use std::cell::RefCell;

use aether_types::{CalendarEvent, DesignTokens, PomodoroPhase, PomodoroSnapshot, QuickNote, ScheduleSnapshot};
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, ListRow, ListRowStyle, SectionHeader};
use chrono::{Local, TimeZone};

use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 344.0;
const PAD: f32 = 16.0;
const GROUP_GAP: f32 = 12.0;
const ROW_H: f32 = 44.0;
const IW: f32 = WIDTH - 2.0 * PAD;
/// Events and notes shown at most.
const MAX_EVENTS: usize = 4;
const MAX_NOTES: usize = 5;
/// Longest note text accepted from the inline input.
const MAX_NOTE_CHARS: usize = 200;
/// 1 Hz focus-timer tick on the popover owner window (a clock, never an animation).
pub const TICK_TIMER: usize = 0x7D;

const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_RESET: &str = "\u{E72C}";
const GLYPH_ADD: &str = "\u{E710}";
const GLYPH_REMOVE: &str = "\u{E711}";

#[derive(Debug, Clone, PartialEq)]
pub enum TodayAction {
    StartFocus,
    PauseResume,
    Reset,
    FocusInput,
    AddNote,
    DeleteNote(u64),
    ToggleNote(u64),
    Schedule,
    Notifications,
}

/// Inputs of one Today frame.
pub struct TodayView<'a> {
    pub now: i64,
    pub schedule: &'a ScheduleSnapshot,
    pub pomo: &'a PomodoroSnapshot,
    pub focus_mins: u32,
    pub notes: &'a [QuickNote],
    pub input: &'a str,
    pub input_focused: bool,
}

/// Upcoming (or running) timed and all-day events, soonest first, without duplicates.
pub fn upcoming(s: &ScheduleSnapshot, now: i64) -> Vec<&CalendarEvent> {
    let mut out: Vec<&CalendarEvent> = Vec::new();
    let candidates = s.current_event.iter().chain(s.next_event.iter()).chain(s.today.iter()).chain(s.upcoming_7d.iter());
    for ev in candidates {
        let live = ev.end_epoch > now || ev.all_day;
        if live && !out.iter().any(|e| e.id == ev.id && e.start_epoch == ev.start_epoch && e.title == ev.title) {
            out.push(ev);
        }
    }
    out.sort_by_key(|e| e.start_epoch);
    out.truncate(MAX_EVENTS);
    out
}

/// `"Now"`, `"14:30"` or `"Thu 09:00"` for an event start.
fn when(ev: &CalendarEvent, now: i64) -> String {
    let Some(start) = Local.timestamp_opt(ev.start_epoch, 0).single() else { return String::new() };
    let today = Local.timestamp_opt(now, 0).single().map(|d| d.date_naive());
    if ev.all_day {
        return if Some(start.date_naive()) == today { "All day".into() } else { start.format("%a").to_string() };
    }
    if ev.start_epoch <= now && now < ev.end_epoch {
        "Now".into()
    } else if Some(start.date_naive()) == today {
        start.format("%H:%M").to_string()
    } else {
        start.format("%a %H:%M").to_string()
    }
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

/// Builds the Today content in card-local DIPs; returns the canvas and its height.
pub fn build(v: &TodayView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<TodayAction>, f32) {
    let mut c: Canvas<TodayAction> = Canvas::new(tokens.clone(), mouse);
    let (text, muted) = (c.pal.text, c.pal.muted);
    let dt = Local.timestamp_opt(v.now, 0).single().unwrap_or_else(Local::now);
    let title_h = (tokens.body_size * 1.38 * 1.4).ceil();
    c.text(Rect::new(PAD, PAD, IW, title_h), dt.format("%A, %-d %B").to_string(), FontRole::Title, text, Align::Left);
    let mut y = PAD + title_h;

    // Schedule.
    y = header(&mut c, y + GROUP_GAP, "Schedule", Some(("Open", TodayAction::Schedule)));
    let events = upcoming(v.schedule, v.now);
    let rows = events.len().max(1) as f32;
    let g = Rect::new(PAD, y, IW, ROW_H * rows);
    group(&mut c, g);
    if events.is_empty() {
        c.text(Rect::new(PAD + 12.0, y, IW - 24.0, ROW_H), "Nothing scheduled", FontRole::Body, muted, Align::Left);
    }
    for (i, ev) in events.iter().enumerate() {
        let r = Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H);
        let label = when(ev, v.now);
        let row = ListRow { label: &ev.title, ..Default::default() };
        let style = ListRowStyle { value: Some(&label), separator: i + 1 < events.len(), ..Default::default() };
        row.draw(&mut c, r, style, Some(TodayAction::Schedule));
    }
    y = g.bottom();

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
    Button::new("", ButtonStyle::Ghost).icon(glyph).draw(&mut c, play, Some(action));
    if !idle {
        Button::new("", ButtonStyle::Ghost).icon(GLYPH_RESET).draw(&mut c, reset, Some(TodayAction::Reset));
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
        (t, true) => (format!("{}\u{258F}", crate::hub_ui::tail(t, 38)), text),
        (t, false) => (crate::hub_ui::tail(t, 38), text),
    };
    if v.input_focused {
        let wash = aether_types::ThemePalette::with_alpha(c.pal.pill_hover, 0xC0);
        c.fill(input, 12.0, wash);
    }
    c.text(Rect::new(PAD + 12.0, y, IW - 64.0, ROW_H), label, FontRole::Body, ink, Align::Left);
    c.hit(Rect::new(PAD, y, IW - 48.0, ROW_H), TodayAction::FocusInput);
    let add = Rect::new(PAD + IW - 12.0 - 32.0, y + 6.0, 32.0, 32.0);
    let can_add = !v.input.trim().is_empty();
    Button::new("", ButtonStyle::Ghost).icon(GLYPH_ADD).draw(&mut c, add, can_add.then_some(TodayAction::AddNote));
    for (i, n) in shown.iter().enumerate() {
        let r = Rect::new(PAD, y + ROW_H * (i as f32 + 1.0), IW, ROW_H);
        let sep = aether_types::ThemePalette::with_alpha(c.pal.border, 0x80);
        c.line((PAD + 12.0, r.y - 0.5), (PAD + IW, r.y - 0.5), sep, 1.0);
        let ink = if n.done { muted } else { text };
        c.text(Rect::new(PAD + 12.0, r.y, IW - 64.0, ROW_H), &*n.text, FontRole::Body, ink, Align::Left);
        c.hit(Rect::new(PAD, r.y, IW - 48.0, ROW_H), TodayAction::ToggleNote(n.id));
        let del = Rect::new(PAD + IW - 12.0 - 32.0, r.y + 6.0, 32.0, 32.0);
        Button::new("", ButtonStyle::Ghost).icon(GLYPH_REMOVE).draw(&mut c, del, Some(TodayAction::DeleteNote(n.id)));
    }
    y = g.bottom();

    // Windows owns its notification list; this only opens it.
    y += GROUP_GAP;
    let r = Rect::new(PAD, y, IW, ROW_H);
    group(&mut c, r);
    let row = ListRow { label: "Windows notifications", ..Default::default() };
    row.draw(&mut c, r, ListRowStyle { value: Some("›"), ..Default::default() }, Some(TodayAction::Notifications));
    (c, (r.bottom() + PAD).ceil())
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<TodayAction>>,
    input: String,
    input_focused: bool,
    ticking: bool,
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

/// v5.1 seam: toggles Today under `anchor`; `focus_note` opens it with the note input focused.
#[allow(dead_code)] // TODO(seam): W2B anchors to `anchor.popover()` and focuses the note; W2A callers.
pub fn toggle_at(anchor: &crate::anchor::BarAnchor, focus_note: bool) {
    let _ = (anchor, focus_note);
    toggle();
}

/// `WM_APP_TODAY`: toggles the panel.
pub fn toggle() {
    if is_open() {
        hide();
        return;
    }
    if crate::app::shared().game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::control_center::hide();
    let anchor = pop::bar_anchor(|a| *a == crate::bar_ui::CLOCK_ACTION);
    with_state(|s| {
        s.input_focused = false;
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

/// 1 Hz tick from the owner window while the focus timer runs.
pub fn tick() {
    if is_open() {
        render();
    } else {
        sync_tick(false);
    }
}

fn sync_tick(want: bool) {
    let changed = with_state(|s| std::mem::replace(&mut s.ticking, want) != want).unwrap_or(false);
    if !changed {
        return;
    }
    let Some(owner) = pop::owner() else { return };
    use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
    // SAFETY: timer on our own message-only window.
    unsafe {
        if want {
            SetTimer(Some(owner), TICK_TIMER, 1000, None);
        } else {
            let _ = KillTimer(Some(owner), TICK_TIMER);
        }
    }
}

fn render() {
    let shared = crate::app::shared();
    let schedule = shared.schedule.lock().clone();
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
        let view = TodayView {
            now,
            schedule: &schedule,
            pomo: &pomo,
            focus_mins: cfg.pomodoro_focus_mins,
            notes: &notes,
            input: &s.input,
            input_focused: s.input_focused,
        };
        let (canvas, h) = build(&view, &tokens, p.mouse);
        p.present(&tokens, canvas, (WIDTH, h));
        true
    })
    .unwrap_or(false);
    sync_tick(open && pomo.running);
}

/// Text typed for virtual key `vk` with the current keyboard state, if any.
fn typed_char(vk: u16) -> Option<char> {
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
    const VK_BACK: u16 = 0x08;
    const VK_RETURN: u16 = 0x0D;
    match vk {
        VK_RETURN => (false, !input.trim().is_empty()),
        VK_BACK => (input.pop().is_some(), false),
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
                with_state(|s| s.input_focused = false);
                sync_tick(false);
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
                } else {
                    with_state(|s| s.input_focused = false);
                    redraw = true;
                }
            }
            Input::Key(vk) => {
                let focused = with_state(|s| s.input_focused).unwrap_or(false);
                if focused {
                    let ch = typed_char(vk);
                    let (changed, add) = with_state(|s| edit_input(&mut s.input, vk, ch)).unwrap_or((false, false));
                    redraw |= changed;
                    if add {
                        run.push(TodayAction::AddNote);
                    }
                }
            }
            Input::Down(..) | Input::Wheel(_) => {}
        }
    }
    for a in run {
        redraw |= activate(a);
    }
    if redraw && is_open() {
        render();
    }
}

fn timer(f: impl FnOnce(&mut aether_system::PomodoroTimer)) {
    f(&mut crate::app::shared().pomodoro.lock());
    crate::app::arm_clock();
    crate::app::invalidate(crate::app::windows().bar);
}

fn activate(a: TodayAction) -> bool {
    match a {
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
        }
        TodayAction::DeleteNote(id) => {
            crate::app::with_app(|a| a.notes.delete(id));
        }
        TodayAction::ToggleNote(id) => {
            crate::app::with_app(|a| a.notes.toggle_done(id));
        }
        TodayAction::Schedule => {
            hide();
            crate::hub_window::show(aether_types::HubTab::Schedule);
            return false;
        }
        TodayAction::Notifications => {
            hide();
            crate::app::open_target("ms-actioncenter:".into());
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::Config;
    use aether_ui::scene::Cmd;

    fn ev(id: &str, title: &str, start: i64, end: i64) -> CalendarEvent {
        CalendarEvent { id: id.into(), title: title.into(), start_epoch: start, end_epoch: end, ..Default::default() }
    }

    fn texts(c: &Canvas<TodayAction>) -> Vec<String> {
        c.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(text.to_string()) } else { None }).collect()
    }

    fn view<'a>(s: &'a ScheduleSnapshot, p: &'a PomodoroSnapshot, notes: &'a [QuickNote], input: &'a str) -> TodayView<'a> {
        TodayView { now: 1_796_000_000, schedule: s, pomo: p, focus_mins: 25, notes, input, input_focused: !input.is_empty() }
    }

    #[test]
    fn upcoming_dedupes_sorts_and_drops_finished_events() {
        let now = 1_796_000_000;
        let s = ScheduleSnapshot {
            current_event: Some(ev("a", "Standup", now - 60, now + 600)),
            next_event: Some(ev("b", "Review", now + 3600, now + 7200)),
            today: vec![ev("a", "Standup", now - 60, now + 600), ev("z", "Done", now - 7200, now - 3600)],
            upcoming_7d: vec![ev("b", "Review", now + 3600, now + 7200), ev("c", "Lunch", now + 1800, now + 3000)],
            ..Default::default()
        };
        let titles: Vec<_> = upcoming(&s, now).iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Standup", "Lunch", "Review"]);
        assert_eq!(when(&s.current_event.clone().unwrap(), now), "Now");
    }

    #[test]
    fn builds_date_schedule_focus_notes_and_windows_link() {
        let tokens = DesignTokens::from_config(&Config::default());
        let s = ScheduleSnapshot::default();
        let idle = PomodoroSnapshot::default();
        let notes = vec![QuickNote { id: 7, text: "Buy milk".into(), done: false, created_epoch: 0 }];
        let (c, h) = build(&view(&s, &idle, &notes, ""), &tokens, None);
        let t = texts(&c);
        for want in ["Schedule", "Nothing scheduled", "Focus", "25:00", "Ready", "Notes", "New note", "Buy milk", "Windows notifications"] {
            assert!(t.iter().any(|x| x == want), "{want}: {t:?}");
        }
        let has = |a: &TodayAction| c.hits.iter().any(|(_, h)| h == a);
        assert!(has(&TodayAction::StartFocus) && has(&TodayAction::DeleteNote(7)) && has(&TodayAction::Notifications));
        assert!(!has(&TodayAction::Reset), "nothing to reset while idle");
        assert!(!has(&TodayAction::AddNote), "empty input cannot add");
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. })), "borderless");
        for cmd in &c.cmds {
            if let Cmd::FillRect { rect, radius, .. } = cmd {
                assert!(*radius <= 0.4 * rect.w.min(rect.h) + 1e-3);
            }
        }
        for (r, a) in &c.hits {
            assert!(r.right() <= WIDTH + 0.01 && r.bottom() <= h, "{a:?}");
        }

        let running = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 61, total_secs: 1500, running: true };
        let (c, _) = build(&view(&s, &running, &[], "Call mom"), &tokens, None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "01:01") && t.iter().any(|x| x == "Focus"));
        assert!(t.iter().any(|x| x.starts_with("Call mom")), "{t:?}");
        assert!(c.hits.iter().any(|(_, a)| *a == TodayAction::Reset) && c.hits.iter().any(|(_, a)| *a == TodayAction::AddNote));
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
