//! Sorting, countdown refresh and tightest-window aggregation.

use crate::parse::READY;
use crate::timefmt::{format_countdown, parse_iso};
use aether_types::{AiAccountUsage, AiProviderKind, AiUsageSnapshot, AiWindowLimit, WindowSpan};
use chrono::{DateTime, Duration, Utc};

/// 5-hour session quota data older than this is flagged `Stale`.
const STALE_SESSION_MINS: i64 = 30;
/// Longer-window (weekly/monthly) quota data older than this is flagged `Stale`.
const STALE_LONG_HOURS: i64 = 6;

fn rank(p: AiProviderKind) -> u8 {
    match p {
        AiProviderKind::Claude => 0,
        AiProviderKind::ChatGpt => 1,
        AiProviderKind::OpenCode => 2,
        _ => 3,
    }
}

/// Descriptive window name: preserves specialized labels (`"Sonnet"`, `"Opus"`, `"Code review"`,
/// `"Monthly"`, `"Extra usage"`), normalising generic `"Session"` / `"Weekly"` to `"5-hour"` / `"Weekly"`.
fn span_label(w: &AiWindowLimit) -> &str {
    let lbl = w.label.trim();
    if !lbl.is_empty()
        && !lbl.eq_ignore_ascii_case("session")
        && !lbl.eq_ignore_ascii_case("weekly")
        && !lbl.eq_ignore_ascii_case("5-hour")
    {
        return lbl;
    }
    match w.span() {
        WindowSpan::FiveHour => "5-hour",
        WindowSpan::Weekly => "Weekly",
        WindowSpan::Other => lbl,
    }
}

/// Build the final snapshot. Windows whose reset time already passed stay listed but do not
/// count towards the tightest window or best remaining %, since their percentage predates the reset.
pub(crate) fn build_snapshot(mut accounts: Vec<AiAccountUsage>, now: DateTime<Utc>) -> AiUsageSnapshot {
    accounts.sort_by_cached_key(|a| (rank(a.provider), a.label.to_lowercase(), a.id.clone()));
    let mut tightest: Option<(f32, String)> = None;
    let mut newest_check: Option<i64> = None;
    for account in &mut accounts {
        let checked_at = parse_iso(&account.checked_at_iso);
        if let Some(ts) = checked_at.map(|dt| dt.timestamp()) {
            newest_check = Some(newest_check.map_or(ts, |cur| cur.max(ts)));
        }
        let has_session = account.windows.iter().any(|w| w.span() == WindowSpan::FiveHour);
        let stale_limit = if has_session {
            Duration::minutes(STALE_SESSION_MINS)
        } else {
            Duration::hours(STALE_LONG_HOURS)
        };
        let stale = checked_at.is_some_and(|at| now - at > stale_limit);
        let mut live_windows = 0usize;
        for w in &mut account.windows {
            let resets = w.resets_at_iso.as_deref();
            let expired = resets.and_then(parse_iso).is_some_and(|at| at <= now);
            w.resets_in_text = resets.map(|iso| format_countdown(iso, now)).unwrap_or_default();
            if !expired {
                live_windows += 1;
                let left = w.left_percent();
                if tightest.as_ref().is_none_or(|(min, _)| left < *min) {
                    tightest = Some((left, format!("{} · {}", account.label, span_label(w))));
                }
            }
        }
        if !account.windows.is_empty() && account.status == READY {
            if live_windows == 0 {
                account.status = "Needs refresh".to_string();
            } else if stale {
                account.status = "Stale".to_string();
            }
        }
    }
    let (min_left_pct, tightest_label) = tightest.unwrap_or_default();
    let best_left_pct = accounts
        .iter()
        .filter(|a| a.error.is_none())
        .filter_map(|a| a.min_left(now.timestamp()))
        .reduce(f32::max);
    let last_updated_epoch = newest_check
        .and_then(|ts| u64::try_from(ts).ok())
        .unwrap_or(0);
    AiUsageSnapshot {
        accounts,
        min_left_pct,
        tightest_label,
        best_left_pct,
        last_updated_epoch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::AiWindowLimit;

    fn now() -> DateTime<Utc> {
        parse_iso("2026-11-29T00:00:00Z").unwrap()
    }

    fn account(provider: AiProviderKind, label: &str, windows: &[(f32, Option<&str>)]) -> AiAccountUsage {
        AiAccountUsage {
            id: label.into(),
            label: label.into(),
            provider,
            status: READY.into(),
            windows: windows
                .iter()
                .map(|(pct, reset)| AiWindowLimit {
                    label: "Weekly".into(),
                    used_percent: *pct,
                    resets_at_iso: reset.map(str::to_string),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn sorts_by_provider_then_label() {
        use AiProviderKind::*;
        let s = build_snapshot(
            [
                (Custom, "c"),
                (OpenCode, "o"),
                (ChatGpt, "x"),
                (Claude, "b"),
                (Claude, "A"),
            ]
            .map(|(p, l)| account(p, l, &[]))
            .to_vec(),
            now(),
        );
        let labels: Vec<_> = s.accounts.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(labels, ["A", "b", "x", "o", "c"]);
        assert_eq!((s.min_left_pct, s.tightest_label.as_str(), s.best_left_pct), (0.0, "", None));
    }

    #[test]
    fn tightest_skips_expired_and_breaks_ties_by_order() {
        let s = build_snapshot(
            vec![
                account(AiProviderKind::ChatGpt, "Codex", &[(80.0, None)]),
                account(
                    AiProviderKind::Claude,
                    "C1",
                    &[
                        (100.0, Some("2026-11-28T00:00:00Z")),
                        (80.0, Some("2026-11-29T02:00:00Z")),
                    ],
                ),
                account(AiProviderKind::OpenCode, "OC", &[]),
            ],
            now(),
        );
        assert_eq!((s.min_left_pct, s.tightest_label.as_str()), (20.0, "C1 · Weekly"));
        assert_eq!(s.best_left_pct, Some(20.0));
        assert_eq!(s.accounts[0].windows[0].resets_in_text, "now");
        assert_eq!(s.accounts[0].windows[1].resets_in_text, "2h 0m");
        assert_eq!(s.accounts[1].windows[0].resets_in_text, "");
        assert_eq!(s.last_updated_epoch, 0, "unchecked synthetic accounts must not fabricate current timestamp");
    }

    #[test]
    fn last_updated_reflects_actual_checked_at_and_expired_accounts_need_refresh() {
        let mut a = account(AiProviderKind::Claude, "C", &[(80.0, Some("2026-11-28T23:00:00Z"))]);
        a.checked_at_iso = "2026-11-28T22:00:00Z".into();
        let s = build_snapshot(vec![a], now());
        assert_eq!(s.accounts[0].status, "Needs refresh");
        assert_eq!(s.best_left_pct, None);
        assert_eq!(s.last_updated_epoch, parse_iso("2026-11-28T22:00:00Z").unwrap().timestamp() as u64);
    }

    #[test]
    fn tightest_label_uses_span_names_and_best_left_skips_errors() {
        let win = |id: &str, used: f32| AiWindowLimit { id: id.into(), label: "Session".into(), used_percent: used, ..Default::default() };
        let mut c1 = account(AiProviderKind::Claude, "C1", &[]);
        c1.windows = vec![win("five_hour", 30.0), win("seven_day", 55.0)];
        let mut c2 = account(AiProviderKind::Claude, "C2", &[]);
        c2.windows = vec![win("five_hour", 90.0)];
        let mut broken = account(AiProviderKind::Claude, "C3", &[]);
        broken.windows = vec![win("five_hour", 0.0)];
        broken.error = Some("HTTP 500".into());
        let s = build_snapshot(vec![c2, c1, broken], now());
        assert_eq!((s.min_left_pct, s.tightest_label.as_str()), (10.0, "C2 · 5-hour"));
        assert_eq!(s.best_left_pct, Some(45.0));
    }

    #[test]
    fn old_data_is_stale() {
        // 5-hour session window turns stale after 30 minutes.
        let mut s_acc = account(AiProviderKind::Claude, "s", &[]);
        s_acc.windows = vec![AiWindowLimit { id: "five_hour".into(), used_percent: 10.0, window_mins: 300, ..Default::default() }];
        s_acc.checked_at_iso = "2026-11-28T23:20:00Z".into();
        assert_eq!(build_snapshot(vec![s_acc], now()).accounts[0].status, "Stale");

        // Weekly window stays fresh at 2h, stale after 6h.
        let mut w_acc = account(AiProviderKind::Claude, "w", &[(1.0, None)]);
        w_acc.checked_at_iso = "2026-11-28T22:00:00Z".into();
        assert_eq!(build_snapshot(vec![w_acc.clone()], now()).accounts[0].status, READY);
        w_acc.checked_at_iso = "2026-11-28T17:00:00Z".into();
        assert_eq!(build_snapshot(vec![w_acc], now()).accounts[0].status, "Stale");
    }
}
