//! Current / next shift hero and the seven-day agenda.

use super::*;
use crate::scene::fmt_countdown;
use aether_types::{CalendarEvent, CalendarKind};
use chrono::{DateTime, Local, TimeZone};

fn local(epoch: i64) -> Option<DateTime<Local>> {
    Local.timestamp_opt(epoch, 0).single()
}

fn span(e: &CalendarEvent) -> String {
    match (e.all_day, local(e.start_epoch), local(e.end_epoch)) {
        (true, ..) => "All day".into(),
        (_, Some(a), Some(b)) => format!("{} – {}", a.format("%H:%M"), b.format("%H:%M")),
        _ => String::new(),
    }
}

/// `Today`, `Tomorrow` or `Mon 30 Nov`.
fn day_label(epoch: i64, now: i64) -> String {
    let (Some(day), Some(today)) = (local(epoch), local(now)) else { return String::new() };
    match (day.date_naive() - today.date_naive()).num_days() {
        ..=0 => "Today".into(),
        1 => "Tomorrow".into(),
        _ => day.format("%a %d %b").to_string(),
    }
}

fn kind_tag(kind: CalendarKind) -> &'static str {
    match kind {
        CalendarKind::Dayforce => "Dayforce",
        CalendarKind::Proton => "Proton",
        CalendarKind::Custom => "Calendar",
    }
}

/// Today's and upcoming events in order, without duplicates.
fn agenda<'a>(v: &HubView<'a>) -> Vec<&'a CalendarEvent> {
    let mut list: Vec<&CalendarEvent> = Vec::new();
    for e in v.schedule.today.iter().chain(&v.schedule.upcoming_7d) {
        if !list.iter().any(|x| (&x.id, x.start_epoch, &x.title) == (&e.id, e.start_epoch, &e.title)) {
            list.push(e);
        }
    }
    list.sort_by_key(|e| e.start_epoch);
    list
}

pub fn build(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let pal = c.pal;
    y = hero(c, v, y);
    let sync = if v.schedule_busy { "Syncing…" } else { "Refresh Calendars" };
    let row = [
        btn(sync, c.lux, v.schedule_busy, HubAction::CalendarRefresh),
        btn("Calendars Folder", pal.text, false, HubAction::CalendarFolder),
        btn("Config", pal.text, false, HubAction::OpenConfig),
    ];
    y = buttons(c, y, 30.0, row);

    let list = agenda(v);
    if list.is_empty() {
        y = section(c, y, "Agenda", "next 7 days");
        y = empty(c, y, "Nothing scheduled. Drop .ics files into the calendars folder or add feeds in the config.");
    }
    let mut day = String::new();
    for e in &list {
        let label = day_label(e.start_epoch, v.now);
        if label != day {
            let count = list.iter().filter(|x| day_label(x.start_epoch, v.now) == label).count();
            y = section(c, y, &label, &format!("{count} event{}", if count == 1 { "" } else { "s" }));
            day = label;
        }
        c.card(Rect::new(L, y, IW, 40.0));
        let color = if e.end_epoch <= v.now { pal.muted } else { pal.text };
        c.text(Rect::new(L + 14.0, y, 104.0, 40.0), span(e), Font::Mono, pal.muted, Align::Left);
        c.text(Rect::new(L + 122.0, y + 3.0, IW - 240.0, 18.0), &*e.title, Font::UiBold, color, Align::Left);
        c.text(Rect::new(L + 122.0, y + 21.0, IW - 240.0, 16.0), &*e.location, Font::Small, pal.muted, Align::Left);
        let r = Rect::new(R - 112.0, y, 102.0, 40.0);
        c.text(r, &*e.calendar_name, Font::Small, pal.muted, Align::Right);
        y += 44.0;
    }
    for e in &v.schedule.feed_errors {
        c.text(Rect::new(L, y, IW, 18.0), &**e, Font::Small, pal.warn, Align::Left);
        y += 20.0;
    }
    y
}

fn hero(c: &mut C, v: &HubView, y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    let s = v.schedule;
    let r = Rect::new(L, y, IW, 104.0);
    c.card(r);
    let shown = s.current_event.as_ref().or(s.next_event.as_ref());
    let active = s.current_event.is_some();
    let Some(e) = shown else {
        c.text(r, "No upcoming shift", Font::Title, pal.muted, Align::Center);
        return y + 112.0;
    };
    let accent = e.color_hex | 0xFF;

    let (label, left) = if active { ("Now", e.end_epoch - v.now) } else { ("Next", e.start_epoch - v.now) };
    c.badge(Rect::new(L + 16.0, y + 12.0, 46.0, 18.0), label, if active { pal.ok } else { lux });
    let kind = kind_tag(e.kind);
    let kw = (v.measure)(kind, Font::Tiny).ceil() + 18.0;
    c.badge(Rect::new(L + 68.0, y + 12.0, kw, 18.0), kind, accent);
    c.text(Rect::new(L + 16.0, y + 34.0, IW - 230.0, 24.0), &*e.title, Font::Title, pal.text, Align::Left);
    let mut detail = format!("{} · {}", day_label(e.start_epoch, v.now), span(e));
    if !e.location.is_empty() {
        detail = format!("{detail} · {}", e.location);
    }
    c.text(Rect::new(L + 16.0, y + 58.0, IW - 230.0, 18.0), detail, Font::Small, pal.muted, Align::Left);
    let right = Rect::new(R - 212.0, y + 20.0, 198.0, 34.0);
    c.text(right, fmt_countdown(left), Font::MonoBig, lux, Align::Right);
    let hint = if active { "until it ends" } else { "until it starts" };
    c.text(Rect::new(right.x, y + 54.0, right.w, 18.0), hint, Font::Small, pal.muted, Align::Right);
    if active {
        let total = (e.end_epoch - e.start_epoch).max(1) as f32;
        let w = if s.next_event.is_some() { 240.0 } else { IW - 32.0 };
        let done = (v.now - e.start_epoch) as f32 / total * 100.0;
        c.progress(Rect::new(L + 16.0, y + 86.0, w, 5.0), done, accent);
        if let Some(n) = &s.next_event {
            let text = format!("Then {} in {}", n.title, fmt_countdown(n.start_epoch - v.now));
            c.text(Rect::new(L + 266.0, y + 79.0, IW - 280.0, 18.0), text, Font::Small, pal.muted, Align::Right);
        }
    }
    y + 112.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_named_relative_to_now() {
        let now = Local.with_ymd_and_hms(2026, 11, 29, 12, 0, 0).unwrap().timestamp();
        assert_eq!(day_label(now + 3600, now), "Today");
        assert_eq!(day_label(now - 86_400, now), "Today");
        assert_eq!(day_label(now + 86_400, now), "Tomorrow");
        assert_eq!(day_label(now + 3 * 86_400, now), "Wed 02 Dec");
    }

    #[test]
    fn spans() {
        let at = |h| Local.with_ymd_and_hms(2026, 11, 29, h, 30, 0).unwrap().timestamp();
        let mut e = CalendarEvent { start_epoch: at(9), end_epoch: at(17), ..Default::default() };
        assert_eq!(span(&e), "09:30 – 17:30");
        e.all_day = true;
        assert_eq!(span(&e), "All day");
    }
}
