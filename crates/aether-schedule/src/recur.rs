//! RFC 5545 `RRULE` expansion (DAILY / WEEKLY / MONTHLY / YEARLY subset).
//!
//! Expansion is bounded: it stops at `UNTIL`, `COUNT`, the end of the requested
//! range, [`MAX_PERIODS`] iterations or [`MAX_OCCURRENCES`] emitted instances,
//! so malformed rules can never loop forever.

use chrono::{Datelike, Days, NaiveDate, NaiveDateTime, Weekday};

use crate::tz::{self, Zone};

const MAX_PERIODS: u64 = 100_000;
const MAX_OCCURRENCES: usize = 4_096;
const MAX_INTERVAL: u32 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    Epoch(i64),
    Date(NaiveDate),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RRule {
    pub freq: Freq,
    pub interval: u32,
    pub count: Option<u32>,
    pub until: Option<Until>,
    /// `(ordinal, weekday)`; ordinal `0` means "every".
    pub byday: Vec<(i32, Weekday)>,
    pub bymonthday: Vec<i32>,
}

/// Parse an `RRULE` value. Returns `None` for missing/unsupported `FREQ`.
pub fn parse_rrule(value: &str, zone: Zone) -> Option<RRule> {
    let mut freq = None;
    let mut interval = 1;
    let mut count = None;
    let mut until = None;
    let mut byday = Vec::new();
    let mut bymonthday = Vec::new();
    for part in value.trim().split(';') {
        let Some((k, v)) = part.split_once('=') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_uppercase().as_str() {
            "FREQ" => {
                freq = match v.to_ascii_uppercase().as_str() {
                    "DAILY" => Some(Freq::Daily),
                    "WEEKLY" => Some(Freq::Weekly),
                    "MONTHLY" => Some(Freq::Monthly),
                    "YEARLY" => Some(Freq::Yearly),
                    _ => return None,
                }
            }
            "INTERVAL" => interval = v.parse::<u32>().ok().filter(|n| *n > 0).unwrap_or(1).min(MAX_INTERVAL),
            "COUNT" => count = v.parse::<u32>().ok(),
            "UNTIL" => until = parse_until(v, zone),
            "BYDAY" => byday = v.split(',').filter_map(parse_byday).collect(),
            "BYMONTHDAY" => {
                bymonthday = v
                    .split(',')
                    .filter_map(|d| d.trim().parse::<i32>().ok())
                    .filter(|d| *d != 0 && d.abs() <= 31)
                    .collect()
            }
            _ => {}
        }
    }
    Some(RRule { freq: freq?, interval, count, until, byday, bymonthday })
}

fn parse_until(v: &str, zone: Zone) -> Option<Until> {
    let v = v.trim();
    if v.len() == 8 && v.bytes().all(|b| b.is_ascii_digit()) {
        return NaiveDate::parse_from_str(v, "%Y%m%d").ok().map(Until::Date);
    }
    let (body, is_utc) = match v.strip_suffix(['Z', 'z']) {
        Some(b) => (b, true),
        None => (v, false),
    };
    let naive = NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M%S")
        .or_else(|_| NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M"))
        .ok()?;
    Some(Until::Epoch(tz::to_epoch(if is_utc { Zone::Utc } else { zone }, naive)))
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

fn parse_byday(s: &str) -> Option<(i32, Weekday)> {
    let s = s.trim().to_ascii_uppercase();
    if s.len() < 2 || !s.is_char_boundary(s.len() - 2) {
        return None;
    }
    let (ord, wd) = s.split_at(s.len() - 2);
    let wd = parse_weekday(wd)?;
    let ord = if ord.is_empty() { 0 } else { ord.trim_start_matches('+').parse::<i32>().ok()? };
    (-53..=53).contains(&ord).then_some((ord, wd))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    next.and_then(|n| n.pred_opt()).map(|d| d.day()).unwrap_or(28)
}

fn monthday_matches(date: NaiveDate, bymonthday: &[i32]) -> bool {
    if bymonthday.is_empty() {
        return true;
    }
    let dim = days_in_month(date.year(), date.month()) as i32;
    let day = date.day() as i32;
    bymonthday.iter().any(|&d| if d > 0 { d == day } else { dim + d + 1 == day })
}

/// Candidate dates for the `n`-th interval step. Returns `(period_base, candidates)`.
fn period(rule: &RRule, start: NaiveDate, n: u64, weekdays: &[Weekday]) -> Option<(NaiveDate, Vec<NaiveDate>)> {
    match rule.freq {
        Freq::Daily => {
            let d = start.checked_add_days(Days::new(n))?;
            let ok = (weekdays.is_empty() || weekdays.contains(&d.weekday())) && monthday_matches(d, &rule.bymonthday);
            Some((d, if ok { vec![d] } else { Vec::new() }))
        }
        Freq::Weekly => {
            let week_start = start.checked_sub_days(Days::new(u64::from(start.weekday().num_days_from_monday())))?;
            let base = week_start.checked_add_days(Days::new(n.checked_mul(7)?))?;
            let cands = if weekdays.is_empty() {
                vec![base.checked_add_days(Days::new(u64::from(start.weekday().num_days_from_monday())))?]
            } else {
                weekdays
                    .iter()
                    .filter_map(|wd| base.checked_add_days(Days::new(u64::from(wd.num_days_from_monday()))))
                    .collect()
            };
            Some((base, cands))
        }
        Freq::Monthly => {
            let total = i64::from(start.year()) * 12 + i64::from(start.month0()) + i64::try_from(n).ok()?;
            let year = i32::try_from(total / 12).ok()?;
            let month = u32::try_from(total % 12).ok()? + 1;
            let base = NaiveDate::from_ymd_opt(year, month, 1)?;
            let dim = days_in_month(year, month);
            let mut cands: Vec<NaiveDate> = Vec::new();
            if !rule.byday.is_empty() {
                for &(ord, wd) in &rule.byday {
                    let all: Vec<NaiveDate> = (1..=dim)
                        .filter_map(|d| NaiveDate::from_ymd_opt(year, month, d))
                        .filter(|d| d.weekday() == wd)
                        .collect();
                    match ord {
                        0 => cands.extend(all),
                        o if o > 0 => cands.extend(all.get(o as usize - 1).copied()),
                        o => {
                            let back = o.unsigned_abs() as usize;
                            if back <= all.len() {
                                cands.push(all[all.len() - back]);
                            }
                        }
                    }
                }
                cands.retain(|d| monthday_matches(*d, &rule.bymonthday));
            } else if !rule.bymonthday.is_empty() {
                for &d in &rule.bymonthday {
                    let day = if d > 0 { d } else { dim as i32 + d + 1 };
                    if day >= 1 {
                        cands.extend(NaiveDate::from_ymd_opt(year, month, day as u32));
                    }
                }
            } else {
                cands.extend(NaiveDate::from_ymd_opt(year, month, start.day()));
            }
            cands.sort();
            cands.dedup();
            Some((base, cands))
        }
        Freq::Yearly => {
            let year = start.year().checked_add(i32::try_from(n).ok()?)?;
            let base = NaiveDate::from_ymd_opt(year, 1, 1)?;
            Some((base, NaiveDate::from_ymd_opt(year, start.month(), start.day()).into_iter().collect()))
        }
    }
}

/// Expand `rule` from `dtstart`, returning `(wall_clock, epoch)` pairs whose
/// start epoch lies within `[lo, hi]` and that are not `excluded`.
pub fn expand(
    rule: &RRule,
    dtstart: NaiveDateTime,
    zone: Zone,
    lo: i64,
    hi: i64,
    mut excluded: impl FnMut(&NaiveDateTime, i64) -> bool,
) -> Vec<(NaiveDateTime, i64)> {
    let mut out = Vec::new();
    let mut produced: u32 = 0;
    let time = dtstart.time();
    let start_date = dtstart.date();
    let mut weekdays: Vec<Weekday> = rule.byday.iter().map(|(_, wd)| *wd).collect();
    weekdays.sort_by_key(|wd| wd.num_days_from_monday());
    weekdays.dedup();
    let step = u64::from(rule.interval.max(1));

    for k in 0..MAX_PERIODS {
        let Some((base, cands)) = period(rule, start_date, k * step, &weekdays) else { break };
        if tz::to_epoch(zone, base.and_time(time)) > hi {
            break;
        }
        for d in cands {
            let naive = d.and_time(time);
            if naive < dtstart {
                continue;
            }
            let epoch = tz::to_epoch(zone, naive);
            match rule.until {
                Some(Until::Epoch(u)) if epoch > u => return out,
                Some(Until::Date(u)) if d > u => return out,
                _ => {}
            }
            if rule.count.is_some_and(|c| produced >= c) {
                return out;
            }
            produced = produced.saturating_add(1);
            if epoch > hi {
                return out;
            }
            if epoch >= lo && !excluded(&naive, epoch) {
                out.push((naive, epoch));
                if out.len() >= MAX_OCCURRENCES {
                    return out;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(y: i32, m: u32, d: u32, h: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, 0, 0).unwrap()
    }

    #[test]
    fn count_and_interval() {
        let r = parse_rrule("FREQ=DAILY;INTERVAL=2;COUNT=3", Zone::Utc).unwrap();
        let out = expand(&r, dt(2026, 11, 1, 9), Zone::Utc, i64::MIN, i64::MAX, |_, _| false);
        let days: Vec<u32> = out.iter().map(|(n, _)| n.day()).collect();
        assert_eq!(days, vec![1, 3, 5]);
    }

    #[test]
    fn monthly_last_friday_and_negative_monthday() {
        let r = parse_rrule("FREQ=MONTHLY;BYDAY=-1FR;COUNT=2", Zone::Utc).unwrap();
        let out = expand(&r, dt(2026, 11, 1, 9), Zone::Utc, i64::MIN, i64::MAX, |_, _| false);
        assert_eq!(out[0].0.date(), NaiveDate::from_ymd_opt(2026, 11, 27).unwrap());
        assert_eq!(out[1].0.date(), NaiveDate::from_ymd_opt(2026, 12, 25).unwrap());
        let r = parse_rrule("FREQ=MONTHLY;BYMONTHDAY=-1;COUNT=2", Zone::Utc).unwrap();
        let out = expand(&r, dt(2027, 1, 31, 9), Zone::Utc, i64::MIN, i64::MAX, |_, _| false);
        assert_eq!(out[1].0.date(), NaiveDate::from_ymd_opt(2027, 2, 28).unwrap());
    }

    #[test]
    fn malformed_rules_terminate() {
        let hi = dt(2027, 1, 1, 0).and_utc().timestamp();
        for rule in [
            "FREQ=DAILY;INTERVAL=0;BYDAY=XX,9ZZ",
            "FREQ=MONTHLY;BYMONTHDAY=31",
            "FREQ=YEARLY;INTERVAL=-4",
            "FREQ=MONTHLY;BYDAY=5MO",
            "FREQ=WEEKLY;UNTIL=garbage",
        ] {
            let r = parse_rrule(rule, Zone::Utc).unwrap();
            let out = expand(&r, dt(1990, 2, 28, 9), Zone::Utc, i64::MIN, hi, |_, _| false);
            assert!(out.len() <= MAX_OCCURRENCES, "{rule}");
        }
        assert!(parse_rrule("FREQ=SECONDLY", Zone::Utc).is_none());
        assert!(parse_rrule("INTERVAL=2", Zone::Utc).is_none());
    }
}
