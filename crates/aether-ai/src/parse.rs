//! Pure parsers for credentials and provider quota payloads.
//!
//! Errors are fixed strings so no input content (and therefore no secret) can leak into them.

use crate::timefmt::{parse_iso, value_to_iso};
use aether_types::{AiAccountUsage, AiWindowLimit};
use chrono::{DateTime, Utc};
use serde_json::Value;

pub(crate) const READY: &str = "Ready";
pub(crate) const NO_QUOTA: &str = "Ready (no quota API)";

/// Parse JSON bytes, tolerating a UTF-8 BOM.
pub(crate) fn json_bytes(bytes: &[u8]) -> Result<Value, String> {
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    serde_json::from_slice(body).map_err(|_| "Invalid JSON".to_string())
}

/// First non-null value among `keys`.
pub(crate) fn pick<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| v.get(k).filter(|x| !x.is_null()))
}

/// First non-blank string among `keys`.
pub(crate) fn pick_str(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| v.get(k)?.as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().trim_end_matches('%').trim().parse().ok())
        .filter(|n| n.is_finite())
}

const PERCENT_KEYS: &[&str] = &["used_percent", "usedPercent", "used_pct", "utilization"];
const RESET_KEYS: &[&str] = &["resets_at", "resetsAt", "reset_at", "resetAt"];

/// `(kind, label)` conventions for a window duration.
fn describe_window(mins: u32) -> (&'static str, &'static str) {
    match mins {
        0 => ("quota", "Quota"),
        1..=720 => ("session", "Session"),
        721..=2_880 => ("daily", "Daily"),
        2_881..=20_160 => ("weekly", "Weekly"),
        _ => ("monthly", "Monthly"),
    }
}

/// Parse one window in any supported spelling; `None` without a usable percentage.
fn window(v: &Value, fallback_id: &str, fallback_mins: u32) -> Option<AiWindowLimit> {
    let used = number(pick(v, PERCENT_KEYS)?)?.clamp(0.0, 100.0) as f32;
    let mins = pick(v, &["window_mins", "windowDurationMins", "window_minutes"])
        .and_then(number)
        .or_else(|| {
            pick(v, &["limit_window_seconds"])
                .and_then(number)
                .map(|s| s / 60.0)
        })
        .filter(|m| *m > 0.0)
        .map_or(fallback_mins, |m| m as u32);
    let (kind, label) = describe_window(mins);
    Some(AiWindowLimit {
        id: pick_str(v, &["id"]).unwrap_or_else(|| fallback_id.to_string()),
        label: pick_str(v, &["label"]).unwrap_or_else(|| label.to_string()),
        kind: pick_str(v, &["kind"]).unwrap_or_else(|| kind.to_string()),
        used_percent: used,
        window_mins: mins,
        resets_at_iso: pick(v, RESET_KEYS).and_then(value_to_iso),
        resets_in_text: String::new(),
    })
}

/// Parse an array of windows, ignoring unusable entries.
pub(crate) fn window_list(v: Option<&Value>) -> Vec<AiWindowLimit> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, w)| window(w, &format!("window{}", i + 1), 0))
        .collect()
}

fn named_windows(parent: &Value, names: &[(&str, &str, u32)]) -> Vec<AiWindowLimit> {
    names
        .iter()
        .filter_map(|(key, id, mins)| window(parent.get(key)?, id, *mins))
        .collect()
}

pub(crate) fn ready_status(windows: &[AiWindowLimit]) -> String {
    if windows.is_empty() { NO_QUOTA } else { READY }.to_string()
}

fn usage(plan_label: String, windows: Vec<AiWindowLimit>) -> AiAccountUsage {
    AiAccountUsage {
        plan_label,
        status: ready_status(&windows),
        windows,
        ..Default::default()
    }
}

/// `https://api.anthropic.com/api/oauth/usage`.
pub(crate) fn claude_usage(v: &Value) -> Result<AiAccountUsage, String> {
    if v.get("five_hour").is_none() && v.get("seven_day").is_none() {
        return Err("Unexpected Claude usage response".to_string());
    }
    let windows = named_windows(
        v,
        &[("five_hour", "five_hour", 300), ("seven_day", "seven_day", 10_080)],
    );
    Ok(usage(String::new(), windows))
}

/// `https://chatgpt.com/backend-api/wham/usage`.
pub(crate) fn codex_usage(v: &Value) -> Result<AiAccountUsage, String> {
    let limits = v
        .get("rate_limit")
        .ok_or_else(|| "Unexpected Codex usage response".to_string())?;
    let windows = named_windows(
        limits,
        &[
            ("primary_window", "primary", 300),
            ("secondary_window", "secondary", 10_080),
        ],
    );
    let plan = pick_str(v, &["plan_type"])
        .map(|p| format!("ChatGPT {}", title_case(&p)))
        .unwrap_or_default();
    Ok(usage(plan, windows))
}

/// Flexible Gemini/custom payload: `{ windows: [..] }` or a single flat window.
pub(crate) fn flexible_usage(v: &Value) -> Result<AiAccountUsage, String> {
    let windows = match v.get("windows") {
        Some(list) if list.is_array() => window_list(Some(list)),
        _ => {
            // A flat payload's `label`/`id` describe the account, not its window.
            let mut w = window(v, "quota", 0).ok_or("No usage windows in JSON")?;
            w.id = "quota".to_string();
            w.label = describe_window(w.window_mins).1.to_string();
            vec![w]
        }
    };
    let mut out = usage(
        pick_str(v, &["plan_label", "planLabel", "plan"]).unwrap_or_default(),
        windows,
    );
    out.label = pick_str(v, &["label"]).unwrap_or_default();
    out.checked_at_iso = pick(v, &["checked_at", "checkedAt"])
        .and_then(value_to_iso)
        .unwrap_or_default();
    Ok(out)
}

/// Secrets read from a credentials file. Deliberately neither `Debug` nor `Serialize`.
pub(crate) struct Credentials {
    pub token: String,
    pub account_id: Option<String>,
    pub plan_label: String,
}

/// Claude Code credentials: `claudeAiOauth.accessToken` or flat `access_token`.
pub(crate) fn claude_credentials(v: &Value, now: DateTime<Utc>) -> Result<Credentials, String> {
    let oauth = pick(v, &["claudeAiOauth"]).unwrap_or(v);
    let token = header_safe(pick_str(oauth, &["accessToken", "access_token"]))
        .or_else(|| header_safe(pick_str(v, &["access_token"])))
        .ok_or("No access token in credentials file")?;
    let expired = pick(oauth, &["expiresAt", "expires_at"])
        .and_then(value_to_iso)
        .and_then(|iso| parse_iso(&iso))
        .is_some_and(|at| at <= now);
    if expired {
        return Err("Access token expired; sign in again".to_string());
    }
    Ok(Credentials {
        token,
        account_id: None,
        plan_label: pick_str(oauth, &["subscriptionType"])
            .map(|p| format!("Claude {}", title_case(&p)))
            .unwrap_or_default(),
    })
}

/// Codex auth: `tokens.access_token` or flat `access_token`.
pub(crate) fn codex_credentials(v: &Value) -> Result<Credentials, String> {
    let tokens = pick(v, &["tokens"]).unwrap_or(v);
    let token = header_safe(pick_str(tokens, &["access_token"]))
        .or_else(|| header_safe(pick_str(v, &["access_token"])))
        .ok_or("No access token in auth file")?;
    Ok(Credentials {
        token,
        account_id: header_safe(pick_str(tokens, &["account_id"])),
        plan_label: String::new(),
    })
}

/// Reject values that could inject additional HTTP headers.
fn header_safe(s: Option<String>) -> Option<String> {
    s.filter(|s| s.bytes().all(|b| b.is_ascii_graphic()))
}

pub(crate) fn title_case(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        parse_iso("2026-11-29T00:00:00Z").unwrap()
    }

    #[test]
    fn claude_oauth_usage() {
        let u = claude_usage(&json!({
            "five_hour": {"utilization": 18.5, "resets_at": "2026-11-29T08:50:00.232+00:00"},
            "seven_day": {"utilization": 6, "resets_at": null},
            "seven_day_opus": null
        }))
        .unwrap();
        assert_eq!(u.status, READY);
        assert_eq!(u.windows.len(), 2);
        let w = &u.windows[0];
        assert_eq!(
            (w.id.as_str(), w.label.as_str(), w.kind.as_str()),
            ("five_hour", "Session", "session")
        );
        assert_eq!((w.used_percent, w.window_mins), (18.5, 300));
        assert_eq!(w.resets_at_iso.as_deref(), Some("2026-11-29T08:50:00Z"));
        assert_eq!(u.windows[1].label, "Weekly");
        assert_eq!(u.windows[1].resets_at_iso, None);
    }

    #[test]
    fn claude_usage_null_windows_and_bad_shape() {
        let u = claude_usage(&json!({"five_hour": null, "seven_day": null})).unwrap();
        assert!(u.windows.is_empty());
        assert_eq!(u.status, NO_QUOTA);
        assert!(claude_usage(&json!({"error": "x"})).is_err());
        assert!(claude_usage(&json!([])).is_err());
    }

    #[test]
    fn codex_wham_usage() {
        let u = codex_usage(&json!({
            "plan_type": "plus",
            "rate_limit": {
                "primary_window": {"used_percent": 27, "limit_window_seconds": 18000, "reset_at": 1_700_000_000},
                "secondary_window": {"used_percent": 120, "reset_at": "2026-12-01T00:00:00Z"}
            }
        }))
        .unwrap();
        assert_eq!(u.plan_label, "ChatGPT Plus");
        assert_eq!(u.windows[0].window_mins, 300);
        assert_eq!(u.windows[0].resets_at_iso.as_deref(), Some("2023-11-14T22:13:20Z"));
        assert_eq!(u.windows[1].used_percent, 100.0);
        assert_eq!(u.windows[1].label, "Weekly");
    }

    #[test]
    fn codex_free_plan_is_monthly() {
        let u = codex_usage(&json!({"rate_limit": {
            "primary_window": {"used_percent": 1, "limit_window_seconds": 2_592_000},
            "secondary_window": null
        }}))
        .unwrap();
        assert_eq!(u.windows.len(), 1);
        assert_eq!(u.windows[0].label, "Monthly");
        assert!(codex_usage(&json!({})).is_err());
        assert_eq!(codex_usage(&json!({"rate_limit": null})).unwrap().status, NO_QUOTA);
    }

    #[test]
    fn flexible_windows_and_flat() {
        let u = flexible_usage(&json!({
            "label": "Gemini Pro", "plan_label": "Pro",
            "windows": [
                {"id": "d", "label": "Daily", "kind": "daily", "used_percent": "42%", "resets_at": "2026-11-30T00:00:00Z"},
                {"id": "broken"}
            ]
        }))
        .unwrap();
        assert_eq!((u.label.as_str(), u.plan_label.as_str()), ("Gemini Pro", "Pro"));
        assert_eq!(u.windows.len(), 1);
        assert_eq!(u.windows[0].used_percent, 42.0);

        let flat = flexible_usage(&json!({"label": "Acct", "used_percent": 12.5, "resets_at": 1_700_000_000})).unwrap();
        assert_eq!(flat.windows[0].label, "Quota");
        assert_eq!(flat.windows[0].used_percent, 12.5);
        assert!(flat.windows[0].resets_at_iso.is_some());
        assert!(flexible_usage(&json!({"hello": 1})).is_err());
    }

    #[test]
    fn credentials_variants_and_safety() {
        let c = claude_credentials(
            &json!({"claudeAiOauth": {"accessToken": "a", "subscriptionType": "pro", "expiresAt": 4_000_000_000_000u64}}),
            now(),
        )
        .ok()
        .unwrap();
        assert_eq!((c.token.as_str(), c.plan_label.as_str()), ("a", "Claude Pro"));
        assert!(claude_credentials(&json!({"access_token": "b"}), now()).is_ok());
        let expired = claude_credentials(
            &json!({"claudeAiOauth": {"accessToken": "SECRET", "expiresAt": 1000}}),
            now(),
        );
        assert!(!expired.err().unwrap().contains("SECRET"));
        assert!(claude_credentials(&json!({"access_token": "a\r\nX: y"}), now()).is_err());

        let c = codex_credentials(&json!({"tokens": {"access_token": "t", "account_id": "id"}}))
            .ok()
            .unwrap();
        assert_eq!((c.token.as_str(), c.account_id.as_deref()), ("t", Some("id")));
        assert!(codex_credentials(&json!({"access_token": "t"})).is_ok());
        assert!(codex_credentials(&json!({"OPENAI_API_KEY": null})).is_err());
    }

    #[test]
    fn json_tolerates_bom() {
        assert!(json_bytes(b"\xEF\xBB\xBF{}").is_ok());
        assert_eq!(json_bytes(b"{SECRET").unwrap_err(), "Invalid JSON");
    }
}
