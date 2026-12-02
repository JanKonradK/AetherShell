//! Timestamp normalization and countdown formatting.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;

/// Human countdown until `iso`, e.g. `3d 4h`, `2h 14m`, `12m`, `<1m` or `now`.
/// Returns an empty string when `iso` is not a valid RFC 3339 timestamp.
pub fn format_countdown(iso: &str, now_utc: DateTime<Utc>) -> String {
    let Some(target) = parse_iso(iso) else {
        return String::new();
    };
    let secs = (target - now_utc).num_seconds();
    if secs <= 0 {
        return "now".to_string();
    }
    let (days, hours, mins) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m")
    } else {
        "<1m".to_string()
    }
}

pub(crate) fn parse_iso(iso: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(iso.trim())
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

pub(crate) fn to_iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Normalize an ISO string or epoch (seconds or milliseconds) to a UTC ISO string.
pub(crate) fn value_to_iso(value: &Value) -> Option<String> {
    let epoch = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => match parse_iso(s) {
            Some(at) => return Some(to_iso(at)),
            None => s.trim().parse::<f64>().ok()?,
        },
        _ => return None,
    };
    if !epoch.is_finite() || epoch <= 0.0 {
        return None;
    }
    let secs = if epoch >= 1e11 { epoch / 1000.0 } else { epoch };
    DateTime::from_timestamp(secs as i64, 0).map(to_iso)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn countdown_formats() {
        let now = parse_iso("2026-11-29T00:00:00Z").unwrap();
        let f = |s| format_countdown(s, now);
        assert_eq!(f("2026-12-02T04:30:00Z"), "3d 4h");
        assert_eq!(f("2026-11-29T02:14:59.050Z"), "2h 14m");
        assert_eq!(f("2026-11-29T01:12:00+01:00"), "12m");
        assert_eq!(f("2026-11-29T00:00:30Z"), "<1m");
        assert_eq!(f("2026-11-29T00:00:00Z"), "now");
        assert_eq!(f("2026-11-28T00:00:00Z"), "now");
        assert_eq!(f("garbage"), "");
        assert_eq!(f(""), "");
    }

    #[test]
    fn epoch_and_iso_normalize_identically() {
        let want = Some("2023-11-14T22:13:20Z".to_string());
        assert_eq!(value_to_iso(&json!(1_700_000_000)), want);
        assert_eq!(value_to_iso(&json!(1_700_000_000_000u64)), want);
        assert_eq!(value_to_iso(&json!("1700000000")), want);
        assert_eq!(value_to_iso(&json!("2023-11-14T23:13:20+01:00")), want);
        assert_eq!(value_to_iso(&json!(null)), None);
        assert_eq!(value_to_iso(&json!(1e300)), None);
    }
}
