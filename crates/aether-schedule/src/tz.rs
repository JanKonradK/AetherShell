//! Minimal time-zone support for iCalendar `TZID` parameters.
//!
//! Instead of bundling the full IANA database, the most common North American,
//! European and UTC zones (both IANA and Windows names) are mapped to their
//! standard offset plus the regional DST rule. Unknown zones fall back to the
//! machine's local time zone.

use chrono::{Datelike, Days, Local, NaiveDate, NaiveDateTime, TimeZone, Weekday};

/// Resolved zone used to convert wall-clock times into Unix epochs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// Coordinated Universal Time.
    Utc,
    /// The machine's local time zone (floating times, date-only values, unknown TZIDs).
    Local,
    /// Fixed offset in minutes east of UTC (no DST).
    Fixed(i32),
    /// North American DST rule (2nd Sunday March → 1st Sunday November, 02:00 local).
    NorthAmerica(i32),
    /// European Union DST rule (last Sunday March → last Sunday October, 01:00 UTC).
    Europe(i32),
}

/// Map a `TZID` parameter value (IANA or Windows name) to a [`Zone`].
pub fn zone_from_tzid(tzid: &str) -> Zone {
    let cleaned = tzid.trim().trim_matches('"').trim();
    if let Some(z) = lookup(cleaned) {
        return z;
    }
    // Vendor-prefixed ids such as `/mozilla.org/20050126_1/America/Toronto`.
    let parts: Vec<&str> = cleaned.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2 {
        let tail = format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]);
        if let Some(z) = lookup(&tail) {
            return z;
        }
    }
    Zone::Local
}

fn lookup(name: &str) -> Option<Zone> {
    let key = name.to_ascii_lowercase();
    let zone = match key.as_str() {
        "utc" | "etc/utc" | "etc/gmt" | "gmt" | "z" | "zulu" | "universal" | "etc/universal"
        | "coordinated universal time" | "utc+00:00" | "greenwich standard time" => Zone::Utc,

        // North America
        "america/toronto" | "america/new_york" | "america/montreal" | "america/detroit"
        | "america/nipigon" | "america/thunder_bay" | "america/iqaluit" | "america/indiana/indianapolis"
        | "america/kentucky/louisville" | "us/eastern" | "canada/eastern" | "est5edt"
        | "eastern standard time" | "us eastern standard time" => Zone::NorthAmerica(-300),
        "america/chicago" | "america/winnipeg" | "us/central" | "canada/central" | "cst6cdt"
        | "central standard time" => Zone::NorthAmerica(-360),
        "america/denver" | "america/edmonton" | "america/boise" | "us/mountain" | "canada/mountain"
        | "mst7mdt" | "mountain standard time" => Zone::NorthAmerica(-420),
        "america/los_angeles" | "america/vancouver" | "us/pacific" | "canada/pacific" | "pst8pdt"
        | "pacific standard time" => Zone::NorthAmerica(-480),
        "america/halifax" | "america/moncton" | "america/glace_bay" | "canada/atlantic"
        | "atlantic standard time" => Zone::NorthAmerica(-240),
        "america/st_johns" | "canada/newfoundland" | "newfoundland standard time" => Zone::NorthAmerica(-210),
        "america/anchorage" | "us/alaska" | "alaskan standard time" => Zone::NorthAmerica(-540),
        "america/regina" | "america/swift_current" | "canada/saskatchewan"
        | "canada central standard time" => Zone::Fixed(-360),
        "america/phoenix" | "us/arizona" | "us mountain standard time" => Zone::Fixed(-420),
        "pacific/honolulu" | "us/hawaii" | "hawaiian standard time" => Zone::Fixed(-600),

        // Europe
        "europe/london" | "europe/dublin" | "europe/lisbon" | "atlantic/canary" | "atlantic/faroe"
        | "gb" | "gmt standard time" => Zone::Europe(0),
        "europe/warsaw" | "europe/berlin" | "europe/paris" | "europe/madrid" | "europe/rome"
        | "europe/amsterdam" | "europe/brussels" | "europe/vienna" | "europe/prague"
        | "europe/budapest" | "europe/stockholm" | "europe/oslo" | "europe/copenhagen"
        | "europe/zurich" | "europe/luxembourg" | "europe/bratislava" | "europe/ljubljana"
        | "europe/zagreb" | "europe/belgrade" | "europe/malta" | "europe/monaco" | "cet"
        | "central european standard time" | "central europe standard time"
        | "w. europe standard time" | "romance standard time" => Zone::Europe(60),
        "europe/helsinki" | "europe/athens" | "europe/kiev" | "europe/kyiv" | "europe/bucharest"
        | "europe/sofia" | "europe/riga" | "europe/tallinn" | "europe/vilnius" | "eet"
        | "fle standard time" | "gtb standard time" | "e. europe standard time" => Zone::Europe(120),
        _ => return None,
    };
    Some(zone)
}

/// Convert a wall-clock time in `zone` into a Unix epoch (seconds).
pub fn to_epoch(zone: Zone, naive: NaiveDateTime) -> i64 {
    let utc_naive_secs = naive.and_utc().timestamp();
    match zone {
        Zone::Utc => utc_naive_secs,
        Zone::Fixed(off) => utc_naive_secs - i64::from(off) * 60,
        Zone::NorthAmerica(std) => {
            let off = if na_dst(naive) { std + 60 } else { std };
            utc_naive_secs - i64::from(off) * 60
        }
        Zone::Europe(std) => {
            let utc_std = utc_naive_secs - i64::from(std) * 60;
            let off = if eu_dst(naive.year(), utc_std) { std + 60 } else { std };
            utc_naive_secs - i64::from(off) * 60
        }
        Zone::Local => local_to_epoch(naive),
    }
}

fn local_to_epoch(naive: NaiveDateTime) -> i64 {
    if let Some(dt) = Local.from_local_datetime(&naive).earliest() {
        return dt.timestamp();
    }
    // Inside a spring-forward gap: shift forward one hour.
    let shifted = naive + chrono::Duration::hours(1);
    Local
        .from_local_datetime(&shifted)
        .earliest()
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|| naive.and_utc().timestamp())
}

/// Local calendar date for an epoch in the machine's time zone.
pub fn local_date(epoch: i64) -> NaiveDate {
    Local
        .timestamp_opt(epoch, 0)
        .earliest()
        .map(|dt| dt.date_naive())
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(epoch, 0).unwrap_or_default().date_naive())
}

/// Local midnight epoch for a date.
pub fn local_midnight(date: NaiveDate) -> i64 {
    to_epoch(Zone::Local, date.and_hms_opt(0, 0, 0).unwrap_or_default())
}

fn na_dst(naive: NaiveDateTime) -> bool {
    let y = naive.year();
    let (Some(start), Some(end)) = (nth_weekday(y, 3, Weekday::Sun, 2), nth_weekday(y, 11, Weekday::Sun, 1)) else {
        return false;
    };
    // Times in the spring gap (02:00-03:00) use the offset before the transition.
    let start = start.and_hms_opt(3, 0, 0).unwrap_or_default();
    let end = end.and_hms_opt(2, 0, 0).unwrap_or_default();
    naive >= start && naive < end
}

// Compared one hour late: gap times keep standard time, repeated times resolve to the first (DST) one.
fn eu_dst(year: i32, utc_std_secs: i64) -> bool {
    let (Some(start), Some(end)) = (last_weekday(year, 3, Weekday::Sun), last_weekday(year, 10, Weekday::Sun)) else {
        return false;
    };
    let start = start.and_hms_opt(1, 0, 0).unwrap_or_default().and_utc().timestamp();
    let end = end.and_hms_opt(1, 0, 0).unwrap_or_default().and_utc().timestamp();
    utc_std_secs >= start + 3600 && utc_std_secs < end + 3600
}

/// `n`-th (1-based) occurrence of `wd` in the month.
pub fn nth_weekday(year: i32, month: u32, wd: Weekday, n: u32) -> Option<NaiveDate> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let offset = (7 + wd.num_days_from_monday() - first.weekday().num_days_from_monday()) % 7;
    let day = first.checked_add_days(Days::new(u64::from(offset + 7 * n.checked_sub(1)?)))?;
    (day.month() == month).then_some(day)
}

/// Last occurrence of `wd` in the month.
pub fn last_weekday(year: i32, month: u32, wd: Weekday) -> Option<NaiveDate> {
    let next_first = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)?
    };
    let last = next_first.pred_opt()?;
    let back = (7 + last.weekday().num_days_from_monday() - wd.num_days_from_monday()) % 7;
    last.checked_sub_days(Days::new(u64::from(back)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nd(y: i32, m: u32, d: u32, h: u32, mi: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, mi, 0).unwrap()
    }

    fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> i64 {
        nd(y, m, d, h, mi).and_utc().timestamp()
    }

    #[test]
    fn toronto_dst_and_standard() {
        let z = zone_from_tzid("America/Toronto");
        assert_eq!(to_epoch(z, nd(2026, 7, 1, 9, 0)), utc(2026, 7, 1, 13, 0));
        assert_eq!(to_epoch(z, nd(2026, 12, 1, 9, 0)), utc(2026, 12, 1, 14, 0));
        assert_eq!(zone_from_tzid("Eastern Standard Time"), z);
        assert_eq!(zone_from_tzid("\"America/New_York\""), z);
        assert_eq!(zone_from_tzid("/mozilla.org/20050126_1/America/Toronto"), z);
    }

    #[test]
    fn warsaw_and_utc() {
        let z = zone_from_tzid("Europe/Warsaw");
        assert_eq!(to_epoch(z, nd(2026, 7, 1, 9, 0)), utc(2026, 7, 1, 7, 0));
        assert_eq!(to_epoch(z, nd(2026, 1, 15, 9, 0)), utc(2026, 1, 15, 8, 0));
        assert_eq!(zone_from_tzid("UTC"), Zone::Utc);
        // Spring gap and autumn overlap.
        assert_eq!(to_epoch(z, nd(2026, 3, 29, 2, 30)), utc(2026, 3, 29, 1, 30));
        assert_eq!(to_epoch(z, nd(2026, 10, 25, 2, 30)), utc(2026, 10, 25, 0, 30));
        assert_eq!(to_epoch(z, nd(2026, 10, 25, 3, 0)), utc(2026, 10, 25, 2, 0));
        let t = zone_from_tzid("America/Toronto");
        assert_eq!(to_epoch(t, nd(2026, 3, 8, 2, 30)), utc(2026, 3, 8, 7, 30));
        assert_eq!(to_epoch(t, nd(2026, 3, 8, 3, 0)), utc(2026, 3, 8, 7, 0));
        assert_eq!(to_epoch(t, nd(2026, 11, 1, 1, 30)), utc(2026, 11, 1, 5, 30));
        assert_eq!(zone_from_tzid("Mars/Olympus"), Zone::Local);
    }
}
