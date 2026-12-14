//! Pure parsers for credentials and provider quota payloads.
//!
//! Errors are fixed strings so no input content (and therefore no secret) can leak into them.

use crate::timefmt::{parse_iso, to_iso, value_to_iso};
use aether_types::{AiAccountUsage, AiWindowLimit};
use chrono::{DateTime, Duration, Utc};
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
const REMAINING_KEYS: &[&str] = &["remaining_percent", "remainingPercent", "left_percent", "leftPercent"];
const RESET_KEYS: &[&str] = &["resets_at", "resetsAt", "reset_at", "resetAt"];
const RESET_AFTER_KEYS: &[&str] = &["reset_after_seconds", "resetAfterSeconds", "resets_in_seconds"];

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
fn window(v: &Value, fallback_id: &str, fallback_mins: u32, now: Option<DateTime<Utc>>) -> Option<AiWindowLimit> {
    let used = pick(v, PERCENT_KEYS)
        .and_then(number)
        .or_else(|| pick(v, REMAINING_KEYS).and_then(number).map(|rem| 100.0 - rem))?
        .clamp(0.0, 100.0) as f32;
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
    let resets_at_iso = pick(v, RESET_KEYS).and_then(value_to_iso).or_else(|| {
        let base = now?;
        let secs = pick(v, RESET_AFTER_KEYS).and_then(number).filter(|s| *s >= 0.0)?;
        Some(to_iso(base + Duration::seconds(secs.round() as i64)))
    });
    Some(AiWindowLimit {
        id: pick_str(v, &["id"]).unwrap_or_else(|| fallback_id.to_string()),
        label: pick_str(v, &["label"]).unwrap_or_else(|| label.to_string()),
        kind: pick_str(v, &["kind"]).unwrap_or_else(|| kind.to_string()),
        used_percent: used,
        window_mins: mins,
        resets_at_iso,
        resets_in_text: String::new(),
    })
}

/// Parse an array of windows, ignoring unusable entries.
pub(crate) fn window_list(v: Option<&Value>) -> Vec<AiWindowLimit> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, w)| window(w, &format!("window{}", i + 1), 0, None))
        .collect()
}

fn named_windows(
    parent: &Value,
    names: &[(&str, &str, Option<&str>, Option<&str>, u32)],
    now: DateTime<Utc>,
) -> Vec<AiWindowLimit> {
    names
        .iter()
        .filter_map(|(key, id, label_override, kind_override, mins)| {
            let mut w = window(parent.get(key)?, id, *mins, Some(now))?;
            if let Some(lbl) = label_override {
                w.label = (*lbl).to_string();
            }
            if let Some(knd) = kind_override {
                w.kind = (*knd).to_string();
            }
            Some(w)
        })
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
pub(crate) fn claude_usage(v: &Value, now: DateTime<Utc>) -> Result<AiAccountUsage, String> {
    const KNOWN_KEYS: &[&str] = &[
        "five_hour",
        "seven_day",
        "seven_day_sonnet",
        "seven_day_opus",
        "seven_day_oauth_apps",
        "seven_day_cowork",
        "extra_usage",
    ];
    if !KNOWN_KEYS.iter().any(|k| v.get(k).is_some()) {
        return Err("Unexpected Claude usage response".to_string());
    }
    let mut windows = named_windows(
        v,
        &[
            ("five_hour", "five_hour", Some("Session"), Some("session"), 300),
            ("seven_day", "seven_day", Some("Weekly"), Some("weekly"), 10_080),
            ("seven_day_sonnet", "seven_day_sonnet", Some("Sonnet"), Some("model"), 10_080),
            ("seven_day_opus", "seven_day_opus", Some("Opus"), Some("model"), 10_080),
            ("seven_day_oauth_apps", "seven_day_oauth_apps", Some("OAuth apps"), Some("model"), 10_080),
            ("seven_day_cowork", "seven_day_cowork", Some("Cowork"), Some("model"), 10_080),
        ],
        now,
    );
    if let Some(extra) = v.get("extra_usage").filter(|x| x.is_object()) {
        if extra.get("is_enabled").and_then(Value::as_bool) == Some(true) {
            let pct = pick(extra, PERCENT_KEYS).and_then(number).or_else(|| {
                let used = extra.get("used_credits").and_then(number)?;
                let lim = extra.get("monthly_limit").and_then(number).filter(|l| *l > 0.0)?;
                Some((used / lim) * 100.0)
            });
            if let Some(p) = pct {
                windows.push(AiWindowLimit {
                    id: "extra_usage".into(),
                    label: "Extra usage".into(),
                    kind: "extra_usage".into(),
                    used_percent: p.clamp(0.0, 100.0) as f32,
                    window_mins: 43_200,
                    resets_at_iso: pick(extra, RESET_KEYS).and_then(value_to_iso),
                    resets_in_text: String::new(),
                });
            }
        }
    }
    Ok(usage(String::new(), windows))
}

/// `https://chatgpt.com/backend-api/wham/usage`.
pub(crate) fn codex_usage(v: &Value, now: DateTime<Utc>) -> Result<AiAccountUsage, String> {
    if v.get("rate_limit").is_none() && v.get("code_review_rate_limit").is_none() {
        return Err("Unexpected Codex usage response".to_string());
    }
    let mut windows = Vec::new();
    if let Some(limits) = v.get("rate_limit").filter(|x| !x.is_null()) {
        windows.extend(named_windows(
            limits,
            &[
                ("primary_window", "primary", None, None, 300),
                ("secondary_window", "secondary", None, None, 10_080),
            ],
            now,
        ));
    }
    if let Some(cr) = v.get("code_review_rate_limit").filter(|x| !x.is_null()) {
        let mut cr_wins = named_windows(
            cr,
            &[
                ("primary_window", "code_review_primary", Some("Code review"), Some("code_review"), 10_080),
                ("secondary_window", "code_review_secondary", Some("Code review (weekly)"), Some("code_review"), 10_080),
            ],
            now,
        );
        windows.append(&mut cr_wins);
    }
    if let Some(extra) = v.get("additional_rate_limits").and_then(Value::as_array) {
        for (idx, item) in extra.iter().enumerate() {
            let name = pick_str(item, &["limit_name", "metered_feature"])
                .unwrap_or_else(|| format!("Limit {}", idx + 1));
            let Some(rl) = item.get("rate_limit").filter(|x| !x.is_null()) else { continue };
            for (key, suffix, default_mins) in [("primary_window", "primary", 300), ("secondary_window", "secondary", 10_080)] {
                if let Some(mut w) = rl.get(key).and_then(|x| window(x, &format!("extra_{idx}_{suffix}"), default_mins, Some(now))) {
                    w.id = format!("extra_{idx}_{suffix}");
                    w.label = name.clone();
                    w.kind = "model".into();
                    windows.push(w);
                }
            }
        }
    }
    let plan = pick_str(v, &["plan_type"])
        .map(|p| format!("ChatGPT {}", title_case(&p)))
        .unwrap_or_default();
    Ok(usage(plan, windows))
}

/// Flexible Gemini/custom payload: `{ windows: [..] }` or a single flat window.
pub(crate) fn flexible_usage(v: &Value, now: DateTime<Utc>) -> Result<AiAccountUsage, String> {
    let windows = match v.get("windows") {
        Some(list) if list.is_array() => list
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(i, w)| window(w, &format!("window{}", i + 1), 0, Some(now)))
            .collect(),
        _ => {
            // A flat payload's `label`/`id` describe the account, not its window.
            let mut w = window(v, "quota", 0, Some(now)).ok_or("No usage windows in JSON")?;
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
    pub refresh_token: Option<String>,
    pub expired: bool,
    pub account_id: Option<String>,
    pub plan_label: String,
}

/// Refreshed OAuth tokens returned by a token endpoint. Neither `Debug` nor `Serialize`.
pub(crate) struct RefreshedToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in_secs: Option<i64>,
}

/// Parse an OAuth token refresh response (`access_token`, optional rotated `refresh_token` and `expires_in`).
pub(crate) fn oauth_token_response(v: &Value) -> Result<RefreshedToken, String> {
    let access_token = header_safe(pick_str(v, &["access_token", "accessToken"]))
        .ok_or("Token refresh response missing access token")?;
    let refresh_token = header_safe(pick_str(v, &["refresh_token", "refreshToken"]));
    let expires_in_secs = pick(v, &["expires_in", "expiresIn"])
        .and_then(number)
        .filter(|s| *s > 0.0)
        .map(|s| s.round() as i64);
    Ok(RefreshedToken { access_token, refresh_token, expires_in_secs })
}

/// Claude Code credentials: `claudeAiOauth.accessToken` or flat `access_token`.
pub(crate) fn claude_credentials(v: &Value, now: DateTime<Utc>) -> Result<Credentials, String> {
    let oauth = pick(v, &["claudeAiOauth"]).unwrap_or(v);
    let token = header_safe(pick_str(oauth, &["accessToken", "access_token"]))
        .or_else(|| header_safe(pick_str(v, &["access_token"])))
        .ok_or("No access token in credentials file")?;
    let refresh_token = header_safe(pick_str(oauth, &["refreshToken", "refresh_token"]))
        .or_else(|| header_safe(pick_str(v, &["refresh_token"])));
    let expired = pick(oauth, &["expiresAt", "expires_at"])
        .and_then(value_to_iso)
        .and_then(|iso| parse_iso(&iso))
        .is_some_and(|at| at <= now);
    if expired && refresh_token.is_none() {
        return Err("Access token expired; sign in again".to_string());
    }
    Ok(Credentials {
        token,
        refresh_token,
        expired,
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
    let refresh_token = header_safe(pick_str(tokens, &["refresh_token"]))
        .or_else(|| header_safe(pick_str(v, &["refresh_token"])));
    Ok(Credentials {
        token,
        refresh_token,
        expired: false,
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
        let u = claude_usage(
            &json!({
                "five_hour": {"utilization": 18.5, "resets_at": "2026-11-29T08:50:00.232+00:00"},
                "seven_day": {"utilization": 6, "resets_at": null},
                "seven_day_sonnet": {"utilization": 42, "resets_at": "2026-12-03T00:00:00Z"},
                "seven_day_opus": null,
                "extra_usage": {"is_enabled": true, "used_credits": 15.0, "monthly_limit": 50.0}
            }),
            now(),
        )
        .unwrap();
        assert_eq!(u.status, READY);
        assert_eq!(u.windows.len(), 4);
        let w = &u.windows[0];
        assert_eq!(
            (w.id.as_str(), w.label.as_str(), w.kind.as_str()),
            ("five_hour", "Session", "session")
        );
        assert_eq!((w.used_percent, w.window_mins), (18.5, 300));
        assert_eq!(w.resets_at_iso.as_deref(), Some("2026-11-29T08:50:00Z"));
        assert_eq!(u.windows[1].label, "Weekly");
        assert_eq!(u.windows[1].resets_at_iso, None);
        assert_eq!((u.windows[2].label.as_str(), u.windows[2].used_percent), ("Sonnet", 42.0));
        assert_eq!((u.windows[3].label.as_str(), u.windows[3].used_percent), ("Extra usage", 30.0));
    }

    #[test]
    fn claude_usage_null_windows_and_bad_shape() {
        let u = claude_usage(&json!({"five_hour": null, "seven_day": null}), now()).unwrap();
        assert!(u.windows.is_empty());
        assert_eq!(u.status, NO_QUOTA);
        assert!(claude_usage(&json!({"error": "x"}), now()).is_err());
        assert!(claude_usage(&json!([]), now()).is_err());
    }

    #[test]
    fn codex_wham_usage() {
        let u = codex_usage(
            &json!({
                "plan_type": "plus",
                "rate_limit": {
                    "primary_window": {"used_percent": 27, "limit_window_seconds": 18000, "reset_at": 1_700_000_000},
                    "secondary_window": {"used_percent": 120, "reset_after_seconds": 3600}
                },
                "code_review_rate_limit": {
                    "primary_window": {"remaining_percent": 75, "limit_window_seconds": 604800}
                }
            }),
            now(),
        )
        .unwrap();
        assert_eq!(u.plan_label, "ChatGPT Plus");
        assert_eq!(u.windows.len(), 3);
        assert_eq!(u.windows[0].window_mins, 300);
        assert_eq!(u.windows[0].resets_at_iso.as_deref(), Some("2023-11-14T22:13:20Z"));
        assert_eq!(u.windows[1].used_percent, 100.0);
        assert_eq!(u.windows[1].label, "Weekly");
        assert_eq!(u.windows[1].resets_at_iso.as_deref(), Some("2026-11-29T01:00:00Z"));
        assert_eq!((u.windows[2].label.as_str(), u.windows[2].used_percent), ("Code review", 25.0));
    }

    #[test]
    fn codex_free_plan_is_monthly() {
        let u = codex_usage(
            &json!({"rate_limit": {
                "primary_window": {"used_percent": 1, "limit_window_seconds": 2_592_000},
                "secondary_window": null
            }}),
            now(),
        )
        .unwrap();
        assert_eq!(u.windows.len(), 1);
        assert_eq!(u.windows[0].label, "Monthly");
        assert_eq!(u.windows[0].span(), aether_types::WindowSpan::Other);
        assert!(codex_usage(&json!({}), now()).is_err());
        assert_eq!(codex_usage(&json!({"rate_limit": null}), now()).unwrap().status, NO_QUOTA);
    }

    #[test]
    fn flexible_windows_and_flat() {
        let u = flexible_usage(
            &json!({
                "label": "Gemini Pro", "plan_label": "Pro",
                "windows": [
                    {"id": "d", "label": "Daily", "kind": "daily", "used_percent": "42%", "resets_at": "2026-11-30T00:00:00Z"},
                    {"id": "broken"}
                ]
            }),
            now(),
        )
        .unwrap();
        assert_eq!((u.label.as_str(), u.plan_label.as_str()), ("Gemini Pro", "Pro"));
        assert_eq!(u.windows.len(), 1);
        assert_eq!(u.windows[0].used_percent, 42.0);

        let flat = flexible_usage(&json!({"label": "Acct", "used_percent": 12.5, "resets_at": 1_700_000_000}), now()).unwrap();
        assert_eq!(flat.windows[0].label, "Quota");
        assert_eq!(flat.windows[0].used_percent, 12.5);
        assert!(flat.windows[0].resets_at_iso.is_some());
        assert!(flexible_usage(&json!({"hello": 1}), now()).is_err());
    }

    #[test]
    fn credentials_variants_and_safety() {
        let c = claude_credentials(
            &json!({"claudeAiOauth": {"accessToken": "a", "subscriptionType": "pro", "expiresAt": 4_000_000_000_000u64}}),
            now(),
        )
        .ok()
        .unwrap();
        assert_eq!((c.token.as_str(), c.plan_label.as_str(), c.expired), ("a", "Claude Pro", false));
        assert!(claude_credentials(&json!({"access_token": "b"}), now()).is_ok());
        // Expired without refresh token is an immediate error; never leaks token.
        let expired = claude_credentials(
            &json!({"claudeAiOauth": {"accessToken": "SECRET", "expiresAt": 1000}}),
            now(),
        );
        assert!(!expired.err().unwrap().contains("SECRET"));
        // Expired WITH refresh token succeeds and flags `expired: true` so caller can refresh.
        let refreshable = claude_credentials(
            &json!({"claudeAiOauth": {"accessToken": "old", "refreshToken": "ref", "expiresAt": 1000}}),
            now(),
        )
        .ok()
        .unwrap();
        assert!(refreshable.expired && refreshable.refresh_token.as_deref() == Some("ref"));
        assert!(claude_credentials(&json!({"access_token": "a\r\nX: y"}), now()).is_err());

        let c = codex_credentials(&json!({"tokens": {"access_token": "t", "refresh_token": "r", "account_id": "id"}}))
            .ok()
            .unwrap();
        assert_eq!((c.token.as_str(), c.refresh_token.as_deref(), c.account_id.as_deref()), ("t", Some("r"), Some("id")));
        assert!(codex_credentials(&json!({"access_token": "t"})).is_ok());
        assert!(codex_credentials(&json!({"OPENAI_API_KEY": null})).is_err());
    }

    #[test]
    fn json_tolerates_bom() {
        assert!(json_bytes(b"\xEF\xBB\xBF{}").is_ok());
        assert_eq!(json_bytes(b"{SECRET").unwrap_err(), "Invalid JSON");
    }
}
