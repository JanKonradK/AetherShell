//! Snapshot calculation and top-bar summary text.

use aether_types::{CalendarEvent, CalendarKind, ScheduleSnapshot};
use chrono::Days;

use crate::{ics, tz};

const DAY: i64 = 86_400;
const MAX_UPCOMING: usize = 64;
const MAX_TITLE_CHARS: usize = 32;

fn is_shift(e: &CalendarEvent) -> bool {
    e.kind == CalendarKind::Dayforce
        || e.title.split(|c: char| !c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case("shift"))
}

/// Compact duration rounded up to whole minutes: `42m`, `2h`, `3h 12m`, `1d 4h`.
fn format_duration(secs: i64) -> String {
    let mins = (secs.max(0) + 59) / 60;
    let (d, h, m) = (mins / 1440, mins / 60 % 24, mins % 60);
    match (d, h, m) {
        (0, 0, m) => format!("{m}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, 0, _) => format!("{d}d"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

fn short_title(title: &str) -> String {
    let flat = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= MAX_TITLE_CHARS {
        return flat;
    }
    let cut: String = flat.chars().take(MAX_TITLE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

fn bar_summary(current: Option<&CalendarEvent>, next: Option<&CalendarEvent>, now: i64) -> String {
    if let Some(e) = current {
        let left = format_duration(e.end_epoch - now);
        return if is_shift(e) { format!("On Shift · {left}") } else { format!("{} · {left}", short_title(&e.title)) };
    }
    match next {
        Some(e) if e.start_epoch - now <= DAY => {
            let wait = format_duration(e.start_epoch - now);
            if is_shift(e) {
                format!("Shift in {wait}")
            } else {
                format!("{} in {wait}", short_title(&e.title))
            }
        }
        _ => "Schedule".to_string(),
    }
}

/// Build a snapshot from `events`, which must be sorted by `start_epoch`.
pub fn build(events: &[CalendarEvent], now: i64) -> ScheduleSnapshot {
    let current = events
        .iter()
        .filter(|e| e.start_epoch <= now && now < e.end_epoch)
        .min_by_key(|e| (e.all_day, !is_shift(e), e.start_epoch));
    let next = events
        .iter()
        .filter(|e| e.start_epoch > now)
        .min_by_key(|e| (e.start_epoch, e.all_day, !is_shift(e)));

    let date = tz::local_date(now);
    let day_start = tz::local_midnight(date);
    let day_end = date.checked_add_days(Days::new(1)).map_or(day_start + DAY, tz::local_midnight);
    let today = events
        .iter()
        .filter(|e| ics::overlaps(e.start_epoch, e.end_epoch, day_start, day_end - 1))
        .cloned()
        .collect();
    let upcoming_7d = events
        .iter()
        .filter(|e| e.start_epoch > now && e.start_epoch <= now + 7 * DAY)
        .take(MAX_UPCOMING)
        .cloned()
        .collect();

    ScheduleSnapshot {
        bar_summary: bar_summary(current, next, now),
        current_event: current.cloned(),
        next_event: next.cloned(),
        today,
        upcoming_7d,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(title: &str, start: i64, end: i64) -> CalendarEvent {
        CalendarEvent { id: title.into(), title: title.into(), start_epoch: start, end_epoch: end, ..Default::default() }
    }

    fn bar(events: &[CalendarEvent], now: i64) -> String {
        build(events, now).bar_summary
    }

    #[test]
    fn bar_summary_formatting() {
        let now = 1_796_000_000;
        assert_eq!(bar(&[], now), "Schedule");
        assert_eq!(bar(&[ev("Opening shift", now - 60, now + 3 * 3600 + 12 * 60)], now), "On Shift · 3h 12m");
        assert_eq!(bar(&[ev("Standup", now - 60, now + 42 * 60)], now), "Standup · 42m");
        assert_eq!(bar(&[ev("Dentist", now + 80 * 60, now + 9000)], now), "Dentist in 1h 20m");
        assert_eq!(bar(&[ev("Shift", now + 7200, now + 9000)], now), "Shift in 2h");
        assert_eq!(bar(&[ev("Far", now + DAY + 1, now + 2 * DAY)], now), "Schedule");
        assert_eq!(bar(&[ev("Edge", now + DAY, now + 2 * DAY)], now), "Edge in 1d");

        let mut df = ev("Front End", now + 1, now + 100);
        df.kind = CalendarKind::Dayforce;
        assert_eq!(bar(&[df], now), "Shift in 1m");
        assert_eq!(bar(&[ev("Shifting gears", now, now + 60)], now), "Shifting gears · 1m");
        assert!(bar(&[ev(&"é".repeat(90), now, now + 60)], now).starts_with(&format!("{}…", "é".repeat(31))));
    }

    #[test]
    fn selection_and_boundaries() {
        let now = 1_796_000_000;
        let mut holiday = ev("Holiday", now - 1000, now + 1000);
        holiday.all_day = true;
        let events = vec![
            holiday.clone(),
            ev("Meeting", now - 500, now + 500),
            ev("Late shift", now - 100, now + 900),
            ev("Next", now + 10, now + 20),
        ];
        let s = build(&events, now);
        assert_eq!(s.current_event.unwrap().title, "Late shift");
        assert_eq!(s.next_event.unwrap().title, "Next");
        assert_eq!(s.upcoming_7d.len(), 1);
        assert_eq!(build(&[holiday], now).current_event.unwrap().title, "Holiday");
        // Half-open interval: start inclusive, end exclusive.
        assert!(build(&[ev("A", now, now + 1)], now).current_event.is_some());
        assert!(build(&[ev("A", now - 1, now)], now).current_event.is_none());
    }

    #[test]
    fn today_and_upcoming_windows() {
        let date = tz::local_date(1_796_000_000);
        let mid = tz::local_midnight(date);
        let next_mid = tz::local_midnight(date.checked_add_days(Days::new(1)).unwrap());
        let now = mid + 12 * 3600;
        let mut events = vec![
            ev("ended at midnight", mid - 3600, mid),
            ev("overnight", mid - 3600, mid + 3600),
            ev("tonight", next_mid - 1, next_mid + 3600),
            ev("tomorrow", next_mid, next_mid + 3600),
        ];
        let today: Vec<String> = build(&events, now).today.into_iter().map(|e| e.title).collect();
        assert_eq!(today, ["overnight", "tonight"]);
        events.extend((0..100).map(|i| ev("x", next_mid + 1 + i, next_mid + 500)));
        events.push(ev("too far", now + 8 * DAY, now + 9 * DAY));
        let up = build(&events, now).upcoming_7d;
        assert_eq!(up.len(), MAX_UPCOMING);
        assert!(up.windows(2).all(|w| w[0].start_epoch <= w[1].start_epoch));
    }
}
