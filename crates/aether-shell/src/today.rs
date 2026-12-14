//! Today popover: date, upcoming events, quick focus timer controls, compact notes and a link to
//! Windows notifications, opened from the bar clock.
//!
//! A level-2 [`aether_ui::PopoverHost`] (344 DIP wide) built from borderless level-1 groups.
//! v5.1: a 7-day week strip (r8 day cells, accent fill for today, a 12×3 DIP event marker),
//! honest empty states, and press feedback on buttons (fills / icons only). The focus timer row
//! ticks once per second through [`crate::frame::arm_timer`] (stops while the session is locked)
//! while it runs and the popover is open; content frames run only while a press settles.

use std::cell::RefCell;

use aether_types::{CalendarEvent, DesignTokens, PomodoroPhase, PomodoroSnapshot, QuickNote, ScheduleSnapshot};
use aether_ui::motion::PressFeedback;
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, ListRow, ListRowStyle, SectionHeader};
use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone};

use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 344.0;
const PAD: f32 = 16.0;
const GROUP_GAP: f32 = 16.0;
const ROW_H: f32 = 44.0;
const IW: f32 = WIDTH - 2.0 * PAD;
/// Events and notes shown at most.
const MAX_EVENTS: usize = 8;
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

#[derive(Debug, Clone, PartialEq)]
pub enum TodayAction {
    StartFocus,
    PauseResume,
    Reset,
    FocusInput,
    AddNote,
    DeleteNote(u64),
    ToggleNote(u64),
    /// Select a day cell `0..7` in the week strip (0 = today / upcoming).
    SelectDay(usize),
    /// Refresh calendar feeds immediately.
    SyncCalendars,
    /// Connect a calendar (opens the calendars folder / settings).
    AddCalendar,
    Notifications,
}

impl TodayAction {
    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{self:?}").hash(&mut h);
        h.finish()
    }
}

/// Week strip geometry: day cell height and the event marker (a bar, never a dot).
const DAY_H: f32 = 52.0;
pub const MARKER_W: f32 = 12.0;
pub const MARKER_H: f32 = 3.0;

/// Inputs of one Today frame.
pub struct TodayView<'a> {
    pub now: i64,
    pub schedule: &'a ScheduleSnapshot,
    pub pomo: &'a PomodoroSnapshot,
    pub focus_mins: u32,
    pub notes: &'a [QuickNote],
    pub input: &'a str,
    pub input_focused: bool,
    /// At least one calendar feed is configured.
    pub has_calendars: bool,
    /// Selected day offset (`0..7`); `0` shows today + upcoming.
    pub selected_day: usize,
    pub scroll: f32,
    pub press: &'a PressFeedback<u64>,
}

/// Local dates (today first) of the 7-day strip and whether each has an event.
pub fn week(s: &ScheduleSnapshot, now: i64) -> Vec<(NaiveDate, bool)> {
    let today = Local.timestamp_opt(now, 0).single().map_or_else(|| Local::now().date_naive(), |d| d.date_naive());
    let mut days: Vec<(NaiveDate, bool)> = (0..7).map(|i| (today + Duration::days(i), false)).collect();
    let evs = s.current_event.iter().chain(s.next_event.iter()).chain(s.today.iter()).chain(s.upcoming_7d.iter());
    for ev in evs {
        let (Some(a), Some(b)) = (Local.timestamp_opt(ev.start_epoch, 0).single(), Local.timestamp_opt(ev.end_epoch.max(ev.start_epoch), 0).single()) else {
            continue;
        };
        // An event ending exactly at midnight does not mark the next day.
        let end = if ev.end_epoch > ev.start_epoch { (b - Duration::seconds(1)).date_naive() } else { b.date_naive() };
        for (d, has) in &mut days {
            if *d >= a.date_naive() && *d <= end {
                *has = true;
            }
        }
    }
    days
}

fn week_strip(c: &mut Canvas<TodayAction>, v: &TodayView<'_>, y: f32) -> f32 {
    let days = week(v.schedule, v.now);
    let gap = 4.0;
    let w = (IW - gap * 6.0) / 7.0;
    let p = c.pal;
    let on_accent = c.tokens.on_accent;
    let muted = p.readable_muted(p.pill_bg);
    for (i, (d, has)) in days.iter().enumerate() {
        let r = Rect::new(PAD + (w + gap) * i as f32, y, w, DAY_H);
        let today = i == 0;
        let selected = i == v.selected_day;
        let (fill, ink, sub) = if today {
            (p.accent, on_accent, on_accent)
        } else if selected {
            (c.tokens.selected_bg, p.text, p.text)
        } else {
            (p.pill_bg, p.text, muted)
        };
        c.fill(r, 8.0, fill);
        let wd = d.format("%a").to_string();
        let wd: String = wd.chars().take(2).collect();
        c.text(Rect::new(r.x, r.y + 6.0, r.w, 14.0), wd, FontRole::Small, sub, Align::Center);
        c.text(Rect::new(r.x, r.y + 20.0, r.w, 20.0), d.day().to_string(), FontRole::Body, ink, Align::Center);
        if *has {
            let m = Rect::new(r.x + (r.w - MARKER_W) * 0.5, r.bottom() - 8.0, MARKER_W, MARKER_H);
            let bar_ink = if today { on_accent } else { p.accent };
            c.fill(m, 0.4 * MARKER_H, bar_ink);
        }
        c.hit(r, TodayAction::SelectDay(i));
    }
    y + DAY_H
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

/// Events for a specific day offset (`0..7`), or upcoming events when `day_offset == 0`.
fn events_for_day(s: &ScheduleSnapshot, now: i64, day_offset: usize) -> Vec<&CalendarEvent> {
    if day_offset == 0 {
        return upcoming(s, now);
    }
    let today = Local.timestamp_opt(now, 0).single().map_or_else(|| Local::now().date_naive(), |d| d.date_naive());
    let target = today + Duration::days(day_offset as i64);
    let mut out: Vec<&CalendarEvent> = Vec::new();
    let candidates = s.current_event.iter().chain(s.next_event.iter()).chain(s.today.iter()).chain(s.upcoming_7d.iter());
    for ev in candidates {
        let (Some(a), Some(b)) = (
            Local.timestamp_opt(ev.start_epoch, 0).single(),
            Local.timestamp_opt(ev.end_epoch.max(ev.start_epoch), 0).single(),
        ) else {
            continue;
        };
        let end = if ev.end_epoch > ev.start_epoch { (b - Duration::seconds(1)).date_naive() } else { b.date_naive() };
        if target >= a.date_naive() && target <= end
            && !out.iter().any(|e| e.id == ev.id && e.start_epoch == ev.start_epoch && e.title == ev.title)
        {
            out.push(ev);
        }
    }
    out.sort_by_key(|e| e.start_epoch);
    out.truncate(MAX_EVENTS);
    out
}

/// Ghost icon button whose fill / icon (never text) follows press feedback.
fn icon_button(c: &mut Canvas<TodayAction>, press: &PressFeedback<u64>, r: Rect, glyph: &str, action: Option<TodayAction>) {
    let s = action.as_ref().map_or(1.0, |a| press.scale(a.key()));
    c.with_transform(r, s, (0.0, 0.0), |c| {
        Button::new("", ButtonStyle::Ghost).icon(glyph).draw(c, r, action);
    });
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

/// Builds the Today content in card-local DIPs; returns the canvas and its total content height.
pub fn build(v: &TodayView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<TodayAction>, f32) {
    let mut c: Canvas<TodayAction> = Canvas::new(tokens.clone(), mouse);
    let text = c.pal.text;
    let muted = c.pal.readable_muted(c.pal.pill_bg);
    let dt = Local.timestamp_opt(v.now, 0).single().unwrap_or_else(Local::now);
    let title_h = (tokens.body_size * 1.38 * 1.4).ceil();
    let mut y = PAD - v.scroll;
    c.text(Rect::new(PAD, y, IW, title_h), dt.format("%A, %-d %B").to_string(), FontRole::Title, text, Align::Left);
    y += title_h;

    // Week strip + folded Schedule agenda.
    y = week_strip(&mut c, v, y + GROUP_GAP);
    let action = if v.has_calendars { ("Sync", TodayAction::SyncCalendars) } else { ("Add", TodayAction::AddCalendar) };
    y = header(&mut c, y + GROUP_GAP, "Schedule", Some(action));
    let events = if v.has_calendars { events_for_day(v.schedule, v.now, v.selected_day) } else { Vec::new() };
    let rows = events.len().max(1) as f32;
    let g = Rect::new(PAD, y, IW, ROW_H * rows);
    group(&mut c, g);
    if events.is_empty() {
        let empty = if !v.has_calendars {
            "No calendars connected"
        } else if v.selected_day == 0 {
            "Nothing scheduled today"
        } else {
            "Nothing scheduled for this day"
        };
        c.text(Rect::new(PAD + 12.0, y, IW - 24.0, ROW_H), empty, FontRole::Body, muted, Align::Left);
    }
    for (i, ev) in events.iter().enumerate() {
        let r = Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H);
        let label = when(ev, v.now);
        let row = ListRow { label: &ev.title, ..Default::default() };
        let style = ListRowStyle { value: Some(&label), separator: i + 1 < events.len(), ..Default::default() };
        row.draw(&mut c, r, style, Some(TodayAction::SyncCalendars));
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
    pop: Option<Pop<TodayAction>>,
    input: String,
    input_focused: bool,
    selected_day: usize,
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
            with_state(|s| s.input_focused = true);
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
    if crate::app::shared().game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::control_center::hide();
    crate::sound_flyout::hide();
    crate::keyboard_flyout::hide();
    crate::quick_captures::hide();
    crate::background_apps::hide();
    crate::gaming_flyout::hide();
    crate::ai_flyout::hide();
    let animate = crate::app::animations();
    with_state(|s| {
        s.input_focused = focus_note;
        s.selected_day = 0;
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
    let schedule = shared.schedule.lock().clone();
    let pomo = shared.pomodoro_snapshot();
    let cfg = crate::app::config();
    let notes = crate::app::with_app(|a| a.notes.items().to_vec()).unwrap_or_default();
    let tokens = pop::tokens();
    let now = chrono::Utc::now().timestamp();
    let has_calendars = !cfg.calendar_feeds.is_empty();
    let open = with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return false };
        if !p.is_visible() {
            return false;
        }
        let max_h = p.max_height_dip().unwrap_or(640.0).max(240.0);
        let view = TodayView {
            now,
            schedule: &schedule,
            pomo: &pomo,
            focus_mins: cfg.pomodoro_focus_mins,
            notes: &notes,
            input: &s.input,
            input_focused: s.input_focused,
            has_calendars,
            selected_day: s.selected_day,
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
                    s.dirty = pad_union(before, after);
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
                    s.dirty = pad_union(before, None);
                    true
                })
                .unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    if let Some((_, a)) = s.pop.as_ref().and_then(|p| p.hit_at((x, y))) {
                        s.press.press(a.key());
                    }
                });
                redraw = true;
            }
            Input::Up(x, y) => {
                with_state(|s| s.press.release_all());
                redraw = true;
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
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(640.0);
                    let max_scroll = (s.content_h - max_h).max(0.0);
                    if max_scroll <= 0.0 {
                        return false;
                    }
                    let next = (s.scroll - (delta as f32 / 120.0) * ROW_H).clamp(0.0, max_scroll);
                    let changed = (next - s.scroll).abs() > 0.5;
                    s.scroll = next;
                    s.dirty = None;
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

/// Union of two optional hover rects, padded 2 DIP (`None` when both are absent = whole card).
fn pad_union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    let pad = |r: Rect| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0);
    match (a.map(pad), b.map(pad)) {
        (Some(a), Some(b)) => {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Some(Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y))
        }
        (a, b) => a.or(b),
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
        TodayAction::SelectDay(day) => {
            with_state(|s| {
                s.selected_day = day.min(6);
                s.dirty = None;
            });
        }
        TodayAction::SyncCalendars => {
            crate::app::shared().sync_calendars(true);
            crate::app::set_bar_toast("Syncing calendars…".into(), true);
        }
        TodayAction::AddCalendar => {
            hide();
            crate::app::open_calendars_folder();
            return false;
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

    thread_local! {
        static PRESS: &'static PressFeedback<u64> = Box::leak(Box::default());
    }

    fn view<'a>(s: &'a ScheduleSnapshot, p: &'a PomodoroSnapshot, notes: &'a [QuickNote], input: &'a str) -> TodayView<'a> {
        let press = PRESS.with(|p| *p);
        TodayView {
            now: 1_796_000_000,
            schedule: s,
            pomo: p,
            focus_mins: 25,
            notes,
            input,
            input_focused: !input.is_empty(),
            has_calendars: true,
            selected_day: 0,
            scroll: 0.0,
            press,
        }
    }

    fn assert_clean(c: &Canvas<TodayAction>) {
        crate::control_center::pop::test_util::assert_clamped(&c.cmds);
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
        for want in ["Schedule", "Nothing scheduled today", "Focus", "25:00", "Ready", "Notes", "New note", "Buy milk", "Windows notifications"] {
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
        let (c, _) = build(&view(&s, &running, &[], "Call mom"), &tokens, None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "01:01") && t.iter().any(|x| x == "Focus"));
        assert!(t.iter().any(|x| x.starts_with("Call mom")), "{t:?}");
        assert!(c.hits.iter().any(|(_, a)| *a == TodayAction::Reset) && c.hits.iter().any(|(_, a)| *a == TodayAction::AddNote));
    }

    #[test]
    fn week_strip_marks_event_days_with_clamped_bars() {
        let tokens = DesignTokens::from_config(&Config::default());
        let now = 1_796_000_000;
        let s = ScheduleSnapshot {
            upcoming_7d: vec![ev("x", "Trip", now + 2 * 86_400, now + 2 * 86_400 + 3600)],
            today: vec![ev("y", "Gym", now + 60, now + 120)],
            ..Default::default()
        };
        let days = week(&s, now);
        assert_eq!(days.len(), 7);
        assert!(days[0].1 && days[2].1 && !days[1].1 && !days[6].1, "{days:?}");
        let idle = PomodoroSnapshot::default();
        let (c, _) = build(&view(&s, &idle, &[], ""), &tokens, None);
        assert_clean(&c);
        let markers: Vec<_> = c
            .cmds
            .iter()
            .filter_map(|k| match k {
                Cmd::FillRect { rect, radius, .. } if rect.h < 4.0 => Some((*rect, *radius)),
                _ => None,
            })
            .collect();
        assert_eq!(markers.len(), 2, "one marker per event day: {markers:?}");
        for (r, radius) in markers {
            assert_eq!((r.w, r.h), (MARKER_W, MARKER_H), "12x3 bar, never a dot");
            assert!(radius <= 0.4 * MARKER_H + 1e-3);
        }
        let cells = c.cmds.iter().filter(|k| matches!(k, Cmd::FillRect { rect, radius, .. } if rect.h == DAY_H && *radius == 8.0)).count();
        assert_eq!(cells, 7, "r8 day cells");
        let today_fill = c.cmds.iter().find_map(|k| match k {
            Cmd::FillRect { rect, color, .. } if rect.h == DAY_H => Some(*color),
            _ => None,
        });
        assert_eq!(today_fill, Some(c.pal.accent), "today is accent-filled");
    }

    #[test]
    fn empty_states_tell_calendars_apart_from_a_free_day() {
        let tokens = DesignTokens::from_config(&Config::default());
        let s = ScheduleSnapshot::default();
        let idle = PomodoroSnapshot::default();
        let v = TodayView { has_calendars: false, ..view(&s, &idle, &[], "") };
        let (c, _) = build(&v, &tokens, None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "No calendars connected"), "{t:?}");
        assert!(c.hits.iter().any(|(_, a)| *a == TodayAction::AddCalendar));
        let (c, _) = build(&view(&s, &idle, &[], ""), &tokens, None);
        assert!(texts(&c).iter().any(|x| x == "Nothing scheduled today"));
        assert!(!c.hits.iter().any(|(_, a)| *a == TodayAction::AddCalendar));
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
        let s = ScheduleSnapshot::default();
        let idle = PomodoroSnapshot::default();
        let (c, h) = build(&view(&s, &idle, &[], ""), &tokens, None);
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
