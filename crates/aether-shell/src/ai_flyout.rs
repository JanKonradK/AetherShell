//! Dedicated AI Usage popover anchored below the top bar's AI pill.
//!
//! Displays honest per-account rate-limit windows (every reported window, tabular percentages,
//! circle-free progress bars, actual freshness age, and real errors — never fabricating "100% left").

use std::cell::RefCell;

use aether_types::{AiAccountUsage, AiUsageSnapshot, AiWindowLimit, DesignTokens, ThemePalette};
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{focus_ring, ListRow, ListRowStyle, SectionHeader};

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 368.0;
const PAD: f32 = 16.0;
const IW: f32 = WIDTH - 2.0 * PAD;
const GROUP_GAP: f32 = 16.0;
const GROUP_R: f32 = 12.0;
const ROW_H: f32 = 44.0;
const WIN_H: f32 = 38.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiAction {
    Refresh,
    EditAccounts,
}

pub struct AiView<'a> {
    pub ai: &'a AiUsageSnapshot,
    pub busy: bool,
    pub now: i64,
    pub focused: Option<usize>,
    pub scroll: f32,
}

fn bar_color(pal: &ThemePalette, left_pct: f32) -> u32 {
    if left_pct <= 10.0 {
        pal.crit
    } else if left_pct <= 25.0 {
        pal.warn
    } else {
        pal.ok
    }
}

fn parse_epoch(iso: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(iso).ok().map(|dt| dt.timestamp())
}

/// Honest relative age label for an account's `checked_at_iso`.
pub fn checked_age_label(checked_at_iso: &str, now: i64) -> (String, bool) {
    let Some(ts) = parse_epoch(checked_at_iso) else {
        return ("Not checked".into(), true);
    };
    let age = now.saturating_sub(ts);
    if age < 60 {
        ("Just now".into(), false)
    } else if age < 3600 {
        let mins = age / 60;
        let stale = age > 1800;
        (if stale { format!("Stale · {mins}m ago") } else { format!("{mins}m ago") }, stale)
    } else if age < 86_400 {
        (format!("Stale · {}h ago", age / 3600), true)
    } else {
        (format!("Stale · {}d ago", age / 86_400), true)
    }
}

/// Honest reset label and whether the window has already passed its reset timestamp without a fresh poll.
pub fn window_status(w: &AiWindowLimit, now: i64) -> (String, Option<f32>) {
    if let Some(reset_ts) = w.resets_at_iso.as_deref().and_then(parse_epoch) {
        if reset_ts <= now {
            return ("Reset — refresh to check".into(), None);
        }
        let rem = reset_ts - now;
        let text = if rem < 60 {
            "Resets <1m".into()
        } else if rem < 3600 {
            format!("Resets in {}m", (rem + 59) / 60)
        } else if rem < 86_400 {
            let h = rem / 3600;
            let m = (rem % 3600) / 60;
            if m > 0 { format!("Resets in {h}h {m}m") } else { format!("Resets in {h}h") }
        } else {
            let d = rem / 86_400;
            let h = (rem % 86_400) / 3600;
            if h > 0 { format!("Resets in {d}d {h}h") } else { format!("Resets in {d}d") }
        };
        return (text, Some(w.left_percent()));
    }
    let text = if w.resets_in_text.is_empty() { String::new() } else { format!("Resets {}", w.resets_in_text) };
    (text, Some(w.left_percent()))
}

fn account_card_height(acc: &AiAccountUsage) -> f32 {
    let header_h = 36.0;
    let err_h = if acc.error.is_some() { 26.0 } else { 0.0 };
    let wins_h = if acc.windows.is_empty() {
        if acc.error.is_some() { 0.0 } else { 26.0 }
    } else {
        acc.windows.len() as f32 * WIN_H
    };
    header_h + err_h + wins_h + 10.0
}

/// Builds the AI Usage flyout canvas in card-local DIPs.
pub fn build(v: &AiView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<AiAction>, f32) {
    let mut c: Canvas<AiAction> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let muted = p.readable_muted(p.pill_bg);
    let hh = SectionHeader::height(tokens);
    let mut y = PAD - v.scroll;

    let refresh_lbl = if v.busy { "Refreshing…" } else { "Refresh" };
    let sh_r = Rect::new(PAD, y, IW, hh);
    SectionHeader { title: "AI usage", action: Some(refresh_lbl) }.draw(
        &mut c,
        sh_r,
        (!v.busy).then_some(AiAction::Refresh),
    );
    if v.focused == Some(0) {
        focus_ring(&mut c, Rect::new(PAD + IW - 84.0, y, 84.0, hh), 6.0, p.accent);
    }
    y += hh;

    if v.ai.accounts.is_empty() {
        let g = Rect::new(PAD, y, IW, 74.0);
        c.fill(g, GROUP_R, p.pill_bg);
        c.text(Rect::new(PAD + 12.0, y + 12.0, IW - 24.0, 20.0), "No AI accounts configured", FontRole::Body, p.text, Align::Left);
        c.text_wrap(
            Rect::new(PAD + 12.0, y + 34.0, IW - 24.0, 32.0),
            "Connect Claude or Codex credentials to track real-time quota windows.",
            FontRole::Small,
            muted,
            Align::Left,
        );
        y = g.bottom();
    } else {
        for (idx, acc) in v.ai.accounts.iter().enumerate() {
            if idx > 0 {
                y += 10.0;
            }
            let h = account_card_height(acc);
            let g = Rect::new(PAD, y, IW, h);
            c.fill(g, GROUP_R, p.pill_bg);

            // Title + plan + honest checked age.
            let title = if acc.plan_label.is_empty() {
                acc.label.clone()
            } else {
                format!("{} · {}", acc.label, acc.plan_label)
            };
            let (age_txt, stale) = checked_age_label(&acc.checked_at_iso, v.now);
            let age_w = 112.0;
            c.text(Rect::new(PAD + 12.0, y + 10.0, IW - 24.0 - age_w, 20.0), title, FontRole::BodyBold, p.text, Align::Left);
            c.text(
                Rect::new(PAD + IW - 12.0 - age_w, y + 11.0, age_w, 18.0),
                age_txt,
                FontRole::Small,
                if stale { p.warn } else { muted },
                Align::Right,
            );

            let mut wy = y + 36.0;
            if let Some(err) = acc.error.as_deref() {
                c.text(Rect::new(PAD + 12.0, wy, IW - 24.0, 20.0), err, FontRole::Small, p.warn, Align::Left);
                wy += 26.0;
            }
            if acc.windows.is_empty() && acc.error.is_none() {
                let status = if acc.status.is_empty() { "No quota data reported" } else { acc.status.as_str() };
                c.text(Rect::new(PAD + 12.0, wy, IW - 24.0, 20.0), status, FontRole::Small, muted, Align::Left);
            } else {
                for w in &acc.windows {
                    let (reset_txt, left_opt) = window_status(w, v.now);
                    let lbl = if w.label.is_empty() { w.id.as_str() } else { w.label.as_str() };
                    c.text(Rect::new(PAD + 12.0, wy, IW * 0.48, 18.0), lbl, FontRole::Small, p.text, Align::Left);
                    let (pct_txt, pct_ink, bar_frac, fill_col) = match left_opt {
                        Some(left) => (format!("{left:.0}% left"), bar_color(&p, left), (left / 100.0).clamp(0.0, 1.0), bar_color(&p, left)),
                        None => ("Needs refresh".into(), p.warn, 0.0, p.warn),
                    };
                    c.text(Rect::new(PAD + IW - 12.0 - 110.0, wy, 110.0, 18.0), pct_txt, FontRole::Small, pct_ink, Align::Right);

                    // Crisp 4 DIP progress bar (circle-free r=1.5).
                    let track = Rect::new(PAD + 12.0, wy + 20.0, IW - 24.0, 4.0);
                    c.fill(track, 1.5, ThemePalette::with_alpha(p.border, 0x70));
                    if bar_frac > 0.005 {
                        let fw = (track.w * bar_frac).max(4.0).min(track.w);
                        c.fill(Rect::new(track.x, track.y, fw, track.h), 1.5, fill_col);
                    }
                    if !reset_txt.is_empty() {
                        c.text(Rect::new(PAD + 12.0, wy + 25.0, IW - 24.0, 13.0), reset_txt, FontRole::Small, muted, Align::Left);
                    }
                    wy += WIN_H;
                }
            }
            y = g.bottom();
        }
    }

    y += GROUP_GAP;
    let foot = Rect::new(PAD, y, IW, ROW_H);
    c.fill(foot, GROUP_R, p.pill_bg);
    ListRow { label: "Edit AI accounts", ..Default::default() }.draw(
        &mut c,
        foot,
        ListRowStyle { value: Some("›"), ..Default::default() },
        Some(AiAction::EditAccounts),
    );
    if v.focused == Some(1) {
        focus_ring(&mut c, foot.inset(1.0, 1.0), GROUP_R, p.accent);
    }
    y = foot.bottom();

    (c, (y + v.scroll + PAD).ceil())
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<AiAction>>,
    focused: Option<usize>,
    scroll: f32,
    content_h: f32,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

pub fn is_open() -> bool {
    with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false)
}

pub fn toggle() {
    if is_open() {
        hide();
        return;
    }
    let anchor = pop::bar_anchor(|a| *a == crate::bar_ui::HitAction::Hub(aether_types::HubTab::AiUsage));
    open_at(anchor);
}

pub fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        hide();
        return;
    }
    open_at(anchor.popover());
}

fn open_at(anchor: aether_ui::Anchor) {
    let shared = crate::app::shared();
    if shared.game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::control_center::hide();
    crate::sound_flyout::hide();
    crate::keyboard_flyout::hide();
    crate::today::hide();
    crate::quick_captures::hide();
    crate::background_apps::hide();
    crate::gaming_flyout::hide();

    with_state(|s| {
        s.focused = None;
        s.scroll = 0.0;
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_AI)).show(anchor);
    });
    render();
}

pub fn hide() {
    with_state(|s| {
        s.focused = None;
        s.scroll = 0.0;
        if let Some(p) = s.pop.as_mut() {
            p.hide();
        }
    });
}

/// Drops popover UI state before OLE / COM teardown on process exit.
pub fn teardown() {
    with_state(|s| *s = State::default());
}

pub fn refresh() {
    if is_open() {
        render();
    }
}

fn render() {
    let shared = crate::app::shared();
    let ai = shared.ai.lock().clone();
    let busy = shared.ai_busy.load(std::sync::atomic::Ordering::Acquire);
    let now = chrono::Utc::now().timestamp();
    let tokens = pop::tokens();

    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        let max_h = p.max_height_dip().unwrap_or(620.0).max(240.0);
        let view = AiView { ai: &ai, busy, now, focused: s.focused, scroll: s.scroll };
        let (canvas, total_h) = build(&view, &tokens, p.mouse);
        s.content_h = total_h;
        let max_scroll = (total_h - max_h).max(0.0);
        if s.scroll > max_scroll {
            s.scroll = max_scroll;
            let view = AiView { scroll: s.scroll, ..view };
            let (canvas, _) = build(&view, &tokens, p.mouse);
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        } else {
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        }
    });
}

pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let mut redraw = false;
    let mut run = None;
    for ev in inputs {
        match ev {
            Input::Dismissed => {
                with_state(|s| {
                    s.focused = None;
                    s.scroll = 0.0;
                });
                return;
            }
            Input::Move(x, y) => {
                redraw |= with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    before != p.hit_at_mouse().map(|(r, _)| r)
                })
                .unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some())).unwrap_or(false);
            }
            Input::Up(x, y) => {
                run = with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten();
            }
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(620.0);
                    let max_scroll = (s.content_h - max_h).max(0.0);
                    if max_scroll <= 0.0 {
                        return false;
                    }
                    let next = (s.scroll - (delta as f32 / 120.0) * ROW_H).clamp(0.0, max_scroll);
                    let changed = (next - s.scroll).abs() > 0.5;
                    s.scroll = next;
                    changed
                })
                .unwrap_or(false);
            }
            Input::Key(vk) => {
                const VK_UP: u16 = 0x26;
                const VK_DOWN: u16 = 0x28;
                const VK_RETURN: u16 = 0x0D;
                const VK_SPACE: u16 = 0x20;
                match vk {
                    VK_UP | VK_DOWN => {
                        redraw |= with_state(|s| {
                            s.focused = Some(match s.focused {
                                Some(0) => 1,
                                _ => 0,
                            });
                            true
                        })
                        .unwrap_or(false);
                    }
                    VK_RETURN | VK_SPACE => {
                        run = with_state(|s| match s.focused {
                            Some(0) => Some(AiAction::Refresh),
                            Some(1) => Some(AiAction::EditAccounts),
                            _ => None,
                        })
                        .flatten();
                    }
                    _ => {}
                }
            }
            Input::Down(..) | Input::RightUp(..) | Input::Frame(_) | Input::Back => {}
        }
    }
    if let Some(act) = run {
        match act {
            AiAction::Refresh => {
                crate::app::shared().refresh_ai();
                redraw = true;
            }
            AiAction::EditAccounts => {
                hide();
                crate::app::edit_ai_accounts();
                return;
            }
        }
    }
    if redraw && is_open() {
        render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_center::pop::test_util::assert_clamped;
    use aether_types::{AiProviderKind, Config};
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn texts(c: &Canvas<AiAction>) -> Vec<String> {
        c.cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Text { text, .. } | Cmd::TextWrap { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn renders_all_windows_and_never_fabricates_100_pct_on_expired_window() {
        let now = 1_800_000_000i64;
        let ai = AiUsageSnapshot {
            accounts: vec![AiAccountUsage {
                id: "c1".into(),
                label: "Claude".into(),
                provider: AiProviderKind::Claude,
                plan_label: "Max".into(),
                status: "ok".into(),
                checked_at_iso: chrono::DateTime::from_timestamp(now - 120, 0).unwrap().to_rfc3339(),
                windows: vec![
                    AiWindowLimit {
                        id: "five_hour".into(),
                        label: "5-hour".into(),
                        kind: "five_hour".into(),
                        used_percent: 32.0,
                        window_mins: 300,
                        resets_at_iso: Some(chrono::DateTime::from_timestamp(now + 3600, 0).unwrap().to_rfc3339()),
                        resets_in_text: String::new(),
                    },
                    AiWindowLimit {
                        id: "seven_day_sonnet".into(),
                        label: "Sonnet".into(),
                        kind: "seven_day".into(),
                        used_percent: 85.0,
                        window_mins: 10080,
                        resets_at_iso: Some(chrono::DateTime::from_timestamp(now - 60, 0).unwrap().to_rfc3339()),
                        resets_in_text: String::new(),
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let v = AiView { ai: &ai, busy: false, now, focused: None, scroll: 0.0 };
        let (c, h) = build(&v, &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "68% left"));
        assert!(t.iter().any(|x| x == "Needs refresh"), "expired window does not fake 100% left: {t:?}");
        assert!(!t.iter().any(|x| x == "100% left"));
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }
}
