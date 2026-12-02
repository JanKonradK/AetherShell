//! RFC 5545 iCalendar (`.ics`) parser producing normalized [`CalendarEvent`]s.

use std::collections::HashSet;

use aether_types::{CalendarEvent, CalendarKind};
use chrono::{Days, NaiveDate, NaiveDateTime};

use crate::recur;
use crate::tz::{self, Zone};

/// Longest accepted event (10 years); bounds arithmetic on malformed input.
const MAX_EVENT_SECS: i64 = 3_660 * 86_400;

/// A single content line: `NAME;PARAM=VALUE:value`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Prop {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Prop {
    fn param(&self, key: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// A parsed `DATE` / `DATE-TIME` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DateVal {
    naive: NaiveDateTime,
    zone: Zone,
    date_only: bool,
}

impl DateVal {
    fn epoch(&self) -> i64 {
        tz::to_epoch(self.zone, self.naive)
    }
}

#[derive(Debug, Default)]
struct RawEvent {
    uid: String,
    summary: String,
    location: String,
    description: String,
    status: String,
    dtstart: Option<DateVal>,
    dtend: Option<DateVal>,
    duration: Option<i64>,
    rrule: Option<String>,
    exdates: Vec<DateVal>,
    recurrence_id: Option<DateVal>,
}

impl RawEvent {
    fn apply(&mut self, p: &Prop) {
        match p.name.as_str() {
            "UID" => self.uid = p.value.trim().to_string(),
            "SUMMARY" => self.summary = unescape(p.value.trim()),
            "LOCATION" => self.location = unescape(p.value.trim()),
            "DESCRIPTION" => self.description = unescape(p.value.trim()),
            "STATUS" => self.status = p.value.trim().to_ascii_uppercase(),
            "DTSTART" => self.dtstart = parse_date_value(&p.value, p),
            "DTEND" => self.dtend = parse_date_value(&p.value, p),
            "DURATION" => self.duration = parse_duration(&p.value),
            "RRULE" => {
                if self.rrule.is_none() {
                    self.rrule = Some(p.value.trim().to_string());
                }
            }
            "EXDATE" => self.exdates.extend(p.value.split(',').filter_map(|v| parse_date_value(v, p))),
            "RECURRENCE-ID" => self.recurrence_id = parse_date_value(&p.value, p),
            _ => {}
        }
    }
}

/// Unfold RFC 5545 content lines (CRLF or LF; continuation lines start with a space or tab).
fn unfold(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        if !line.trim().is_empty() {
            out.push(line.to_string());
        }
    }
    out
}

fn split_unquoted(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if c == '"' {
            in_quotes = !in_quotes;
        } else if c == sep && !in_quotes {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&s[start..]);
    parts
}

fn parse_line(line: &str) -> Option<Prop> {
    let mut in_quotes = false;
    let mut colon = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let mut parts = split_unquoted(head, ';').into_iter();
    let name = parts.next()?.trim().to_ascii_uppercase();
    if name.is_empty() {
        return None;
    }
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_string()))
        .collect();
    Some(Prop { name, params, value: value.to_string() })
}

/// Unescape RFC 5545 TEXT values: `\,` `\;` `\\` `\n`/`\N`.
pub(crate) fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn parse_date_value(value: &str, p: &Prop) -> Option<DateVal> {
    let v = value.trim();
    let is_date = p.param("VALUE").is_some_and(|t| t.eq_ignore_ascii_case("DATE"))
        || (v.len() == 8 && v.bytes().all(|b| b.is_ascii_digit()));
    if is_date {
        let d = NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok()?;
        return Some(DateVal { naive: d.and_hms_opt(0, 0, 0)?, zone: Zone::Local, date_only: true });
    }
    let (body, is_utc) = match v.strip_suffix(['Z', 'z']) {
        Some(b) => (b, true),
        None => (v, false),
    };
    let naive = NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M%S")
        .or_else(|_| NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M"))
        .ok()?;
    let zone = if is_utc {
        Zone::Utc
    } else {
        p.param("TZID").map(tz::zone_from_tzid).unwrap_or(Zone::Local)
    };
    Some(DateVal { naive, zone, date_only: false })
}

/// Parse an RFC 5545 `DURATION` (`PT8H`, `P1D`, `P1W`, `-PT15M`, `P1DT2H30M`) in seconds.
pub(crate) fn parse_duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, s) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let s = s.strip_prefix(['P', 'p'])?;
    let mut total: i64 = 0;
    let mut num = String::new();
    let mut in_time = false;
    let mut any = false;
    for c in s.chars() {
        match c.to_ascii_uppercase() {
            d @ '0'..='9' => num.push(d),
            'T' => in_time = true,
            unit @ ('W' | 'D' | 'H' | 'M' | 'S') => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                let mult = match unit {
                    'W' => 604_800,
                    'D' => 86_400,
                    'H' => 3_600,
                    'M' if in_time => 60,
                    'S' => 1,
                    _ => return None,
                };
                total = total.checked_add(n.checked_mul(mult)?)?;
                any = true;
            }
            _ => return None,
        }
    }
    if !num.is_empty() || !any {
        return None;
    }
    Some(if neg { -total } else { total })
}

pub(crate) fn overlaps(start: i64, end: i64, range_start: i64, range_end: i64) -> bool {
    if end > start {
        end > range_start && start <= range_end
    } else {
        start >= range_start && start <= range_end
    }
}

pub(crate) fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// Parse an iCalendar document into events overlapping `[range_start, range_end]`.
///
/// Recurring events (`RRULE`) are expanded inside the range, honoring `EXDATE`,
/// `RECURRENCE-ID` overrides, `COUNT` and `UNTIL`. `STATUS:CANCELLED` events are skipped.
pub fn parse_ics(
    raw: &str,
    cal_name: &str,
    kind: CalendarKind,
    color_hex: u32,
    range_start: i64,
    range_end: i64,
) -> Vec<CalendarEvent> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut raws: Vec<RawEvent> = Vec::new();
    let mut current: Option<RawEvent> = None;
    let mut sub_depth = 0usize;

    for line in unfold(raw) {
        let Some(p) = parse_line(&line) else { continue };
        match p.name.as_str() {
            "BEGIN" => {
                if current.is_some() {
                    sub_depth += 1;
                } else if p.value.trim().eq_ignore_ascii_case("VEVENT") {
                    current = Some(RawEvent::default());
                    sub_depth = 0;
                }
            }
            "END" => {
                if current.is_some() {
                    if sub_depth > 0 {
                        sub_depth -= 1;
                    } else if p.value.trim().eq_ignore_ascii_case("VEVENT") {
                        raws.extend(current.take());
                    }
                }
            }
            _ => {
                if let Some(ev) = current.as_mut() {
                    if sub_depth == 0 {
                        ev.apply(&p);
                    }
                }
            }
        }
    }

    // Occurrences replaced (or cancelled) by RECURRENCE-ID overrides.
    let overrides: HashSet<(String, i64)> = raws
        .iter()
        .filter_map(|r| Some((r.uid.clone(), r.recurrence_id.as_ref()?.epoch())))
        .collect();

    let mut out = Vec::new();
    for r in &raws {
        if r.status == "CANCELLED" {
            continue;
        }
        let Some(start) = r.dtstart else { continue };
        let start_epoch = start.epoch();
        let all_day = start.date_only;
        let dur = match (r.dtend, r.duration) {
            (Some(end), _) => end.epoch() - start_epoch,
            (None, Some(d)) => d,
            (None, None) if all_day => 86_400,
            _ => 0,
        }
        .clamp(0, MAX_EVENT_SECS);
        let all_day_days = u64::try_from(((dur + 43_200) / 86_400).max(1)).unwrap_or(1);
        let end_for = |naive: NaiveDateTime, epoch: i64| -> i64 {
            if all_day {
                naive
                    .date()
                    .checked_add_days(Days::new(all_day_days))
                    .map(tz::local_midnight)
                    .unwrap_or(epoch + dur)
            } else {
                epoch + dur
            }
        };
        let title = if r.summary.trim().is_empty() { "Busy".to_string() } else { r.summary.trim().to_string() };
        let base_id = if r.uid.is_empty() {
            format!("{:016x}", fnv1a(&format!("{cal_name}|{title}|{start_epoch}")))
        } else {
            r.uid.clone()
        };
        let make = |id: String, s: i64, e: i64| CalendarEvent {
            id,
            title: title.clone(),
            calendar_name: cal_name.to_string(),
            kind,
            color_hex,
            start_epoch: s,
            end_epoch: e,
            all_day,
            location: r.location.clone(),
            notes: r.description.clone(),
        };

        if let (Some(rule_str), None) = (&r.rrule, &r.recurrence_id) {
            if let Some(rule) = recur::parse_rrule(rule_str, start.zone) {
                let ex_epochs: HashSet<i64> = r.exdates.iter().filter(|x| !x.date_only).map(DateVal::epoch).collect();
                let ex_dates: HashSet<NaiveDate> =
                    r.exdates.iter().filter(|x| x.date_only).map(|x| x.naive.date()).collect();
                let lo = range_start.saturating_sub(dur.max(86_400 * i64::from(all_day)) + 1);
                let occurrences = recur::expand(&rule, start.naive, start.zone, lo, range_end, |naive, epoch| {
                    ex_epochs.contains(&epoch)
                        || ex_dates.contains(&naive.date())
                        || overrides.contains(&(r.uid.clone(), epoch))
                });
                for (naive, epoch) in occurrences {
                    let end = end_for(naive, epoch);
                    if overlaps(epoch, end, range_start, range_end) {
                        out.push(make(format!("{base_id}@{epoch}"), epoch, end));
                    }
                }
                continue;
            }
        }

        let end = end_for(start.naive, start_epoch);
        if overlaps(start_epoch, end, range_start, range_end) {
            let id = match r.recurrence_id {
                Some(rid) => format!("{base_id}@{}", rid.epoch()),
                None => base_id,
            };
            out.push(make(id, start_epoch, end));
        }
    }
    out.sort_by(|a, b| a.start_epoch.cmp(&b.start_epoch).then_with(|| a.title.cmp(&b.title)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, TimeZone, Utc};

    fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> i64 {
        Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap().timestamp()
    }

    fn cal(body: &[&str]) -> String {
        let mut lines = vec!["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//Test//EN"];
        lines.extend_from_slice(body);
        lines.push("END:VCALENDAR");
        lines.join("\r\n")
    }

    const WIDE: (i64, i64) = (0, 4_102_444_800); // 1970 .. 2100

    #[test]
    fn unfolding_and_escaping() {
        let raw = cal(&[
            "BEGIN:VEVENT",
            "UID:fold-1",
            "SUMMARY:Team\\, Sync\\; Weekly",
            "  \\\\ Notes",
            "DESCRIPTION:Line1\\nLine2\\NLine3",
            "LOCATION;LANGUAGE=en:Room \"A:1\"",
            "DTSTART:20261129T140000Z",
            "DTEND:20261129T150000Z",
            "END:VEVENT",
        ]);
        let ev = parse_ics(&raw, "Test", CalendarKind::Custom, 1, WIDE.0, WIDE.1);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].title, "Team, Sync; Weekly \\ Notes");
        assert_eq!(ev[0].notes, "Line1\nLine2\nLine3");
        assert_eq!(ev[0].location, "Room \"A:1\"");

        // LF-only with tab folding.
        let lf = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:x\nSUMMARY:Hello\n\tWorld\nDTSTART:20261129T140000Z\nEND:VEVENT\nEND:VCALENDAR\n";
        let ev = parse_ics(lf, "Test", CalendarKind::Custom, 1, WIDE.0, WIDE.1);
        assert_eq!(ev[0].title, "HelloWorld");
        assert_eq!(ev[0].end_epoch, ev[0].start_epoch);

        let p = parse_line("DTSTART;TZID=\"America/Toronto\";X-A=\"b;c:d\":20261129T090000").unwrap();
        assert_eq!(p.param("TZID"), Some("America/Toronto"));
        assert_eq!(p.param("X-A"), Some("b;c:d"));
        assert_eq!(p.value, "20261129T090000");
    }

    #[test]
    fn proton_utc_event_ignores_alarm_fields() {
        let raw = cal(&[
            "BEGIN:VEVENT",
            "UID:proton-abc@proton.me",
            "DTSTAMP:20261120T000000Z",
            "SUMMARY:Dinner with Sam",
            "LOCATION:Bistro\\, King St",
            "DTSTART:20261130T233000Z",
            "DTEND:20261201T010000Z",
            "BEGIN:VALARM",
            "ACTION:DISPLAY",
            "DESCRIPTION:Alarm text",
            "TRIGGER:-PT15M",
            "END:VALARM",
            "END:VEVENT",
        ]);
        let ev = parse_ics(&raw, "Proton", CalendarKind::Proton, 0xAABBCCFF, WIDE.0, WIDE.1);
        assert_eq!(ev.len(), 1);
        let e = &ev[0];
        assert_eq!(e.id, "proton-abc@proton.me");
        assert_eq!(e.start_epoch, utc(2026, 11, 30, 23, 30));
        assert_eq!(e.end_epoch, utc(2026, 12, 1, 1, 0));
        assert_eq!(e.location, "Bistro, King St");
        assert!(e.notes.is_empty());
        assert!(!e.all_day);
        assert_eq!(e.kind, CalendarKind::Proton);
        assert_eq!(e.color_hex, 0xAABBCCFF);
    }

    #[test]
    fn dayforce_weekly_byday_exdate() {
        let raw = cal(&[
            "BEGIN:VEVENT",
            "UID:shift-1@dayforce",
            "SUMMARY:Shift - Front End",
            "DTSTART;TZID=America/Toronto:20261102T090000",
            "DTEND;TZID=America/Toronto:20261102T170000",
            "RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR;UNTIL=20261130T235959Z",
            "EXDATE;TZID=America/Toronto:20261104T090000,20261111T090000",
            "END:VEVENT",
            "BEGIN:VEVENT",
            "UID:cancelled",
            "STATUS:CANCELLED",
            "SUMMARY:Gone",
            "DTSTART:20261103T140000Z",
            "END:VEVENT",
        ]);
        let ev = parse_ics(&raw, "Work", CalendarKind::Dayforce, 1, utc(2026, 11, 1, 0, 0), utc(2026, 12, 31, 0, 0));
        // Nov: 2,4,6,9,11,13,16,18,20,23,25,27,30 = 13, minus 2 EXDATEs.
        assert_eq!(ev.len(), 11);
        assert_eq!(ev[0].start_epoch, utc(2026, 11, 2, 14, 0));
        assert!(ev.iter().all(|e| e.end_epoch - e.start_epoch == 8 * 3600));
        assert!(ev.iter().all(|e| e.title == "Shift - Front End"));
        assert!(!ev.iter().any(|e| e.start_epoch == utc(2026, 11, 4, 14, 0)));
        assert!(!ev.iter().any(|e| e.start_epoch == utc(2026, 11, 11, 14, 0)));
        assert_eq!(ev.last().unwrap().start_epoch, utc(2026, 11, 30, 14, 0));
        let ids: HashSet<_> = ev.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids.len(), ev.len());
    }

    #[test]
    fn rrule_respects_dst_wall_clock_and_overrides() {
        let raw = cal(&[
            "BEGIN:VEVENT",
            "UID:wk",
            "SUMMARY:Shift",
            "DTSTART;TZID=Eastern Standard Time:20261026T090000",
            "DURATION:PT8H",
            "RRULE:FREQ=WEEKLY;COUNT=3",
            "END:VEVENT",
            "BEGIN:VEVENT",
            "UID:wk",
            "RECURRENCE-ID;TZID=Eastern Standard Time:20261102T090000",
            "SUMMARY:Shift (moved)",
            "DTSTART;TZID=Eastern Standard Time:20261102T120000",
            "DURATION:PT4H",
            "END:VEVENT",
        ]);
        let ev = parse_ics(&raw, "Work", CalendarKind::Dayforce, 1, WIDE.0, WIDE.1);
        let starts: Vec<i64> = ev.iter().map(|e| e.start_epoch).collect();
        assert_eq!(starts, vec![utc(2026, 10, 26, 13, 0), utc(2026, 11, 2, 17, 0), utc(2026, 11, 9, 14, 0)]);
        assert_eq!(ev[1].title, "Shift (moved)");
    }

    #[test]
    fn value_date_all_day() {
        let raw = cal(&[
            "BEGIN:VEVENT",
            "UID:allday",
            "SUMMARY:Vacation",
            "DTSTART;VALUE=DATE:20261201",
            "DTEND;VALUE=DATE:20261203",
            "END:VEVENT",
            "BEGIN:VEVENT",
            "UID:allday2",
            "SUMMARY:Holiday",
            "DTSTART:20261225",
            "END:VEVENT",
        ]);
        let ev = parse_ics(&raw, "Cal", CalendarKind::Custom, 1, WIDE.0, WIDE.1);
        assert_eq!(ev.len(), 2);
        let d = |m, day| tz::local_midnight(NaiveDate::from_ymd_opt(2026, m, day).unwrap());
        assert!(ev[0].all_day && ev[1].all_day);
        assert_eq!((ev[0].start_epoch, ev[0].end_epoch), (d(12, 1), d(12, 3)));
        assert_eq!((ev[1].start_epoch, ev[1].end_epoch), (d(12, 25), d(12, 26)));
        assert_eq!(tz::local_date(ev[1].start_epoch).day(), 25);
    }

    #[test]
    fn duration_fallback() {
        let raw = cal(&[
            "BEGIN:VEVENT",
            "UID:d1",
            "SUMMARY:Night shift",
            "DTSTART:20261201T220000Z",
            "DURATION:PT8H",
            "END:VEVENT",
            "BEGIN:VEVENT",
            "UID:d2",
            "SUMMARY:Conference",
            "DTSTART:20261205T090000Z",
            "DURATION:P1D",
            "END:VEVENT",
        ]);
        let ev = parse_ics(&raw, "Cal", CalendarKind::Custom, 1, WIDE.0, WIDE.1);
        assert_eq!(ev[0].end_epoch, utc(2026, 12, 2, 6, 0));
        assert_eq!(ev[1].end_epoch, utc(2026, 12, 6, 9, 0));
        assert_eq!(parse_duration("P1DT2H30M15S"), Some(95_415));
        assert_eq!(parse_duration("-PT15M"), Some(-900));
        assert_eq!(parse_duration("P1W"), Some(604_800));
        assert_eq!(parse_duration("P"), None);
        let huge =
            cal(&["BEGIN:VEVENT", "UID:h", "DTSTART;VALUE=DATE:20261201", "DURATION:PT9223372036854775807S", "END:VEVENT"]);
        assert_eq!(parse_ics(&huge, "Cal", CalendarKind::Custom, 1, WIDE.0, WIDE.1).len(), 1);
        assert_eq!(parse_duration("PT5X"), None);
    }

    #[test]
    fn range_filtering() {
        let raw = cal(&[
            "BEGIN:VEVENT",
            "UID:daily",
            "SUMMARY:Standup",
            "DTSTART:20200101T150000Z",
            "DTEND:20200101T151500Z",
            "RRULE:FREQ=DAILY",
            "END:VEVENT",
        ]);
        let ev = parse_ics(&raw, "Cal", CalendarKind::Custom, 1, utc(2026, 11, 29, 0, 0), utc(2026, 12, 5, 23, 59));
        assert_eq!(ev.len(), 7);
        assert_eq!(ev[0].start_epoch, utc(2026, 11, 29, 15, 0));
    }
}
