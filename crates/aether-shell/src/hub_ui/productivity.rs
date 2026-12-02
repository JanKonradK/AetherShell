//! Legacy Productivity layout (the bar's clock now opens the Today popover): focus timer and
//! quick notes. The theme lives in Settings › Appearance only.

use super::*;
use crate::scene::fmt_mmss;
use aether_types::PomodoroPhase;

pub fn build(c: &mut C, v: &HubView, y: f32) -> f32 {
    let y = chronometer(c, v, y);
    notes(c, v, y)
}

fn chronometer(c: &mut C, v: &HubView, y: f32) -> f32 {
    let pal = c.pal;
    let p = v.pomodoro;
    let idle = p.phase == PomodoroPhase::Idle;
    let (focus, brk) = (v.cfg.pomodoro_focus_mins.max(1), v.cfg.pomodoro_break_mins.max(1));
    c.card(Rect::new(L, y, IW, 144.0));
    let (phase, color) = match p.phase {
        PomodoroPhase::Idle => ("Ready", pal.muted),
        PomodoroPhase::Focus => ("Focus", pal.accent),
        PomodoroPhase::Break => ("Break", pal.ok),
    };
    let left = if idle { 100.0 } else { percent(p.remaining_secs as u64, p.total_secs as u64) };
    let secs = if idle { focus * 60 } else { p.remaining_secs };
    c.text(Rect::new(L + M, y + 12.0, 176.0, 20.0), phase, Font::Small, color, Align::Left);
    c.text(Rect::new(L + M, y + 36.0, 176.0, 52.0), fmt_mmss(secs), Font::MonoHuge, pal.text, Align::Left);
    let sub = if idle { format!("{focus} min focus · {brk} min break") } else { format!("{left:.0}% left") };
    c.text(Rect::new(L + M, y + 90.0, 176.0, 18.0), sub, Font::Small, pal.muted, Align::Left);
    c.progress(Rect::new(L + M, y + 120.0, 176.0, 6.0), left, color);

    let bx = L + 212.0;
    let bw = (IW - 212.0 - M - GAP) / 2.0;
    let pause = match (p.running, idle) {
        (true, _) => "Pause",
        (false, true) => "Start",
        (false, false) => "Resume",
    };
    let (focus_label, break_label) = (format!("Focus {focus} min"), format!("Break {brk} min"));
    // 2 × 2 grid; one primary (focus) only.
    for (i, (label, tint, action)) in [
        (focus_label.as_str(), pal.accent, HubAction::Focus(focus)),
        (break_label.as_str(), pal.text, HubAction::Break(brk)),
        (pause, pal.text, HubAction::PauseResume),
        ("Reset", pal.muted, HubAction::ResetTimer),
    ]
    .into_iter()
    .enumerate()
    {
        let r = Rect::new(bx + (bw + GAP) * (i % 2) as f32, y + M + 40.0 * (i / 2) as f32, bw, 32.0);
        c.button(r, label, Font::Small, tint, false, action);
    }
    let layout = format!("Keyboard · {}", v.snapshot.keyboard_layout);
    let r = Rect::new(bx, y + M + 80.0, bw * 2.0 + GAP, 32.0);
    c.button(r, &layout, Font::Small, pal.text, false, HubAction::CycleLayout);
    y + 144.0 + GROUP_GAP
}

/// Newest first.
fn notes(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let pal = c.pal;
    y = section(c, y, "Quick notes", "");
    let input = Rect::new(L, y, IW - 64.0, 36.0);
    c.fill(input, 8.0, if v.input_focused { pal.pill_hover } else { pal.pill_bg });
    let (text, color) = match (v.input, v.input_focused) {
        ("", false) => ("New note".to_string(), pal.muted),
        (t, true) => (format!("{}▏", tail(t, 70)), pal.text),
        (t, false) => (tail(t, 70), pal.text),
    };
    c.text(input.inset(12.0, 0.0), text, Font::Ui, color, Align::Left);
    c.hit(input, HubAction::FocusNoteInput);
    c.button(Rect::new(R - 56.0, y, 56.0, 36.0), "Add", Font::Ui, pal.text, false, HubAction::AddNote);
    y += 36.0 + GAP;
    for n in v.notes.iter().rev() {
        let row = Rect::new(L, y, IW, 44.0);
        if c.hovered(&row) {
            c.fill(row, 8.0, pal.pill_bg);
        }
        let check = Rect::new(L + 12.0, y + 13.0, 18.0, 18.0);
        c.fill(check, 4.0, if n.done { pal.ok } else { pal.pill_hover });
        c.hit(Rect::new(L, y, 40.0, 44.0), HubAction::ToggleNote(n.id));
        let color = if n.done { pal.muted } else { pal.text };
        c.text(Rect::new(L + 40.0, y, IW - 80.0, 44.0), &*n.text, Font::Ui, color, Align::Left);
        let del = Rect::new(R - 36.0, y + 8.0, 28.0, 28.0);
        c.icon_button(del, icon::CLOSE, pal.muted, false, HubAction::DeleteNote(n.id));
        y += 44.0;
    }
    y
}
