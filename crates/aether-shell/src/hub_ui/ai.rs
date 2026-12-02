//! One card per AI account with a gauge for every limit window.

use super::*;
use crate::scene::{fmt_countdown, left_color};
use aether_types::{AiAccountUsage, AiProviderKind, AiWindowLimit, WindowSpan};

const CELL: f32 = 56.0;

/// Sentence-case provider badge.
fn provider(kind: AiProviderKind) -> &'static str {
    match kind {
        AiProviderKind::Claude => "Claude",
        AiProviderKind::ChatGpt => "Codex",
        AiProviderKind::Gemini => "Gemini",
        AiProviderKind::Antigravity => "Antigravity",
        AiProviderKind::OpenCode => "OpenCode",
        AiProviderKind::Custom => "Custom",
    }
}

/// Exact time left until the window resets; falls back to the collector's text.
fn resets_in(w: &AiWindowLimit, now: i64) -> String {
    let at = w.resets_at_iso.as_deref().and_then(|iso| chrono::DateTime::parse_from_rfc3339(iso.trim()).ok());
    match at.map(|t| t.timestamp() - now) {
        Some(left) if left > 0 => format!("resets in {}", fmt_countdown(left)),
        Some(_) => "resetting now".into(),
        None if w.resets_in_text.is_empty() => String::new(),
        None => format!("resets in {}", w.resets_in_text.trim_start_matches("in ")),
    }
}

/// 5-hour first, then Weekly, then everything else in reported order.
fn ordered(a: &AiAccountUsage) -> Vec<&AiWindowLimit> {
    let rank = |w: &AiWindowLimit| match w.span() {
        WindowSpan::FiveHour => 0,
        WindowSpan::Weekly => 1,
        WindowSpan::Other => 2,
    };
    let mut list: Vec<&AiWindowLimit> = a.windows.iter().collect();
    list.sort_by_key(|w| rank(w));
    list
}

fn window_label(w: &AiWindowLimit) -> &str {
    match w.span() {
        WindowSpan::FiveHour => "5-hour",
        WindowSpan::Weekly => "Weekly",
        WindowSpan::Other => &w.label,
    }
}

/// Remaining-capacity line of one window: `(value, sub-line)`.
fn window_text(w: &AiWindowLimit, now: i64) -> (String, String) {
    let left = w.left_at(now);
    let expired = w
        .resets_at_iso
        .as_deref()
        .and_then(|iso| chrono::DateTime::parse_from_rfc3339(iso.trim()).ok())
        .is_some_and(|t| t.timestamp() <= now);
    if expired {
        return ("100% left".into(), "resetting now".into());
    }
    (format!("{left:.0}% left"), resets_in(w, now))
}

pub fn build(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let pal = c.pal;
    let refresh = if v.ai_busy { "Refreshing…" } else { "Refresh All" };
    let row = [
        btn(refresh, c.lux, v.ai_busy, HubAction::AiRefresh),
        btn("Edit Accounts", pal.text, false, HubAction::AiEdit),
    ];
    y = buttons(c, y, 30.0, row);
    if v.ai.accounts.is_empty() {
        return empty(c, y, "No AI accounts found. Use Edit Accounts to add one.");
    }
    // Fleet readiness instead of the hottest single limit: one maxed account is not an alarm.
    let (ready, total, _) = crate::bar_ui::ai_ready_counts(v.ai);
    if total > 1 {
        let pct = (ready as f32 / total as f32) * 100.0;
        let col = if ready == 0 { pal.crit } else if ready < total { pal.warn } else { pal.ok };
        y = section(c, y, "AI Fleet", &format!("{ready}/{total} accounts ready"));
        c.progress(Rect::new(L, y - 2.0, IW, 5.0), pct, col);
        y += 14.0;
    } else if total == 1 {
        let left = v.ai.accounts[0].min_left(v.now).unwrap_or(v.ai.min_left_pct).clamp(0.0, 100.0);
        y = section(c, y, "Left now", &format!("{left:.0}% left"));
        c.progress(Rect::new(L, y - 2.0, IW, 5.0), left, left_color(&pal, left));
        y += 14.0;
    }
    for a in &v.ai.accounts {
        y = card(c, v, a, y);
    }
    y
}

fn card(c: &mut C, v: &HubView, a: &AiAccountUsage, y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    let windows = ordered(a);
    let rows = windows.len().div_ceil(2);
    let notes = usize::from(a.error.is_some()) + usize::from(a.reset_credits > 0);
    let h = 44.0 + rows as f32 * CELL + notes as f32 * 20.0 + if rows + notes > 0 { 8.0 } else { 0.0 };
    c.card(Rect::new(L, y, IW, h));

    let tag = provider(a.provider);
    let tw = (v.measure)(tag, Font::Tiny).ceil() + 18.0;
    c.badge(Rect::new(L + 12.0, y + 13.0, tw, 18.0), tag, lux);
    let status = if a.status.is_empty() { "unknown" } else { &a.status };
    let sw = ((v.measure)(status, Font::Tiny).ceil() + 20.0).min(140.0);
    let color = status_color(a, &pal, v.now);
    c.badge(Rect::new(R - 12.0 - sw, y + 13.0, sw, 18.0), status, color);
    let lx = L + 20.0 + tw;
    let avail = R - 20.0 - sw - lx;
    let lw = (v.measure)(&a.label, Font::UiBold).ceil().min(avail);
    c.text(Rect::new(lx, y + 10.0, lw + 2.0, 24.0), &*a.label, Font::UiBold, pal.text, Align::Left);
    if avail - lw > 30.0 {
        let r = Rect::new(lx + lw + 10.0, y + 10.0, avail - lw - 14.0, 24.0);
        c.text(r, &*a.plan_label, Font::Small, pal.muted, Align::Left);
    }

    let cw = (IW - 24.0) / 2.0;
    const VALUE_W: f32 = 96.0;
    for (i, w) in windows.into_iter().enumerate() {
        let (x, cy) = (L + 12.0 + cw * (i % 2) as f32, y + 44.0 + CELL * (i / 2) as f32);
        let left = w.left_at(v.now);
        let color = left_color(&pal, left);
        let (value, sub) = window_text(w, v.now);
        let label = window_label(w);
        c.text(Rect::new(x + 2.0, cy + 3.0, cw - VALUE_W - 14.0, 18.0), label, Font::Small, pal.text, Align::Left);
        c.text(Rect::new(x + cw - VALUE_W - 10.0, cy + 3.0, VALUE_W, 18.0), value, Font::UiBold, color, Align::Right);
        c.progress(Rect::new(x + 2.0, cy + 23.0, cw - 12.0, 6.0), left, color);
        c.text(Rect::new(x + 2.0, cy + 33.0, cw - 12.0, 18.0), sub, Font::Small, pal.muted, Align::Left);
    }
    let mut ny = y + 44.0 + rows as f32 * CELL;
    if a.reset_credits > 0 {
        let plural = if a.reset_credits == 1 { "" } else { "s" };
        let label = format!("◆ {} reset credit{plural}", a.reset_credits);
        c.text(Rect::new(L + 14.0, ny, IW - 28.0, 18.0), label, Font::Small, lux, Align::Left);
        ny += 20.0;
    }
    if let Some(e) = &a.error {
        c.text(Rect::new(L + 14.0, ny, IW - 28.0, 18.0), &**e, Font::Small, pal.crit, Align::Left);
    }
    y + h + GAP
}

fn status_color(a: &AiAccountUsage, pal: &ThemePalette, now: i64) -> u32 {
    if a.error.is_some() {
        return pal.crit;
    }
    left_color(pal, a.min_left(now).unwrap_or(100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_prefers_the_exact_timestamp() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-29T12:00:00Z").unwrap().timestamp();
        let mut w = AiWindowLimit {
            resets_at_iso: Some("2026-11-29T14:14:05Z".into()),
            resets_in_text: "2h".into(),
            ..Default::default()
        };
        assert_eq!(resets_in(&w, now), "resets in 2:14:05");
        w.resets_at_iso = Some("2026-11-29T11:00:00Z".into());
        assert_eq!(resets_in(&w, now), "resetting now");
        w.resets_at_iso = Some("garbage".into());
        assert_eq!(resets_in(&w, now), "resets in 2h");
        w.resets_in_text.clear();
        assert_eq!(resets_in(&w, now), "");
    }

    fn win(id: &str, label: &str, used: f32, reset: Option<&str>) -> AiWindowLimit {
        AiWindowLimit {
            id: id.into(),
            label: label.into(),
            used_percent: used,
            resets_at_iso: reset.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn windows_show_percent_left_in_span_order() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-29T12:00:00Z").unwrap().timestamp();
        let a = AiAccountUsage {
            windows: vec![
                win("opus", "Opus weekly", 10.0, None),
                win("seven_day", "7-day", 60.0, Some("2026-12-01T12:00:00Z")),
                win("five_hour", "Session", 92.0, Some("2026-11-29T13:30:00Z")),
            ],
            ..Default::default()
        };
        let labels: Vec<&str> = ordered(&a).into_iter().map(window_label).collect();
        assert_eq!(labels, ["5-hour", "Weekly", "Opus weekly"]);
        let w = ordered(&a);
        assert_eq!(window_text(w[0], now), ("8% left".to_string(), "resets in 1:30:00".to_string()));
        assert_eq!(window_text(w[1], now), ("40% left".to_string(), "resets in 2d 0h 00m".to_string()));
        assert_eq!(window_text(w[2], now).0, "90% left");
        // Expired: full again.
        let gone = win("five_hour", "", 100.0, Some("2026-11-29T11:59:00Z"));
        assert_eq!(window_text(&gone, now), ("100% left".to_string(), "resetting now".to_string()));
        assert_eq!(provider(AiProviderKind::ChatGpt), "Codex");
        assert_eq!(provider(AiProviderKind::OpenCode), "OpenCode");
        let pal = Config::default().theme.palette();
        assert_eq!(status_color(&a, &pal, now), pal.crit, "8% left is critical");
    }
}
