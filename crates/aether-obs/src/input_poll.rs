//! Hook-free keyboard/mouse state sampling for the input HUD.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use aether_types::InputOverlayState;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// Tracked keys as `(virtual key, label)`; index is the bit position.
const KEYS: [(i32, &str); 19] = [
    (0x57, "W"),
    (0x41, "A"),
    (0x53, "S"),
    (0x44, "D"),
    (0x20, "Space"),
    (0x10, "Shift"),
    (0x11, "Ctrl"),
    (0x12, "Alt"),
    (0x45, "E"),
    (0x51, "Q"),
    (0x52, "R"),
    (0x46, "F"),
    (0x31, "1"),
    (0x32, "2"),
    (0x33, "3"),
    (0x34, "4"),
    (0x35, "5"),
    (0x09, "Tab"),
    (0x1B, "Esc"),
];
/// LMB, RMB, MMB, X1, X2.
const BUTTONS: [i32; 5] = [0x01, 0x02, 0x04, 0x05, 0x06];
const WINDOW_MS: u64 = 1000;

/// Down-state of the previous sample; the API only lets callers carry position and timestamps.
static PREV_DOWN: AtomicU32 = AtomicU32::new(0);
/// Marks that a sample exists.
const SAMPLED: u32 = 1 << 31;

fn sample() -> u32 {
    let codes = KEYS.iter().map(|k| k.0).chain(BUTTONS);
    codes.enumerate().fold(SAMPLED, |bits, (i, vk)| {
        // SAFETY: GetAsyncKeyState has no preconditions. The high bit means "down now".
        let down = unsafe { GetAsyncKeyState(vk) } < 0;
        bits | (u32::from(down) << i)
    })
}

fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: `p` is a valid out-pointer.
    unsafe { GetCursorPos(&mut p) }.ok().map(|()| (p.x, p.y))
}

fn build_state(
    prev: u32,
    now: u32,
    cursor: Option<(i32, i32)>,
    prev_pos: &mut Option<(i32, i32)>,
    stamps: &mut Vec<u64>,
    now_ms: u64,
) -> InputOverlayState {
    // Keys already held at the very first sample are not presses.
    let rising = if prev & SAMPLED == 0 { 0 } else { now & !prev };
    stamps.retain(|t| *t <= now_ms && now_ms - t < WINDOW_MS);
    stamps.extend((0..rising.count_ones()).map(|_| now_ms));

    let (mouse_dx, mouse_dy) = match (cursor, *prev_pos) {
        (Some((x, y)), Some((px, py))) => (x.saturating_sub(px), y.saturating_sub(py)),
        _ => (0, 0),
    };
    *prev_pos = cursor;

    let bit = |i: usize| now & (1 << i) != 0;
    let button = |i: usize| bit(KEYS.len() + i);
    InputOverlayState {
        pressed_keys: KEYS
            .iter()
            .enumerate()
            .filter(|(i, _)| bit(*i))
            .map(|(_, k)| k.1.to_string())
            .collect(),
        lmb: button(0),
        rmb: button(1),
        mmb: button(2),
        x1: button(3),
        x2: button(4),
        mouse_dx,
        mouse_dy,
        actions_per_sec: stamps.len() as u32,
    }
}

/// Sample the tracked keys, mouse buttons and cursor without blocking or installing hooks.
///
/// Rising edges are relative to the previous call in this process, so use one polling site.
pub fn poll_input_overlay(
    prev_pos: &mut Option<(i32, i32)>,
    click_timestamps_ms: &mut Vec<u64>,
) -> InputOverlayState {
    let now = sample();
    let prev = PREV_DOWN.swap(now, Ordering::Relaxed);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    build_state(
        prev,
        now,
        cursor_pos(),
        prev_pos,
        click_timestamps_ms,
        now_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_window_and_delta() {
        let mut pos = None;
        let mut ts = Vec::new();
        let w = SAMPLED | 1;
        let w_lmb = w | (1 << KEYS.len());

        let s = build_state(0, w, Some((10, 10)), &mut pos, &mut ts, 5000);
        assert_eq!((s.actions_per_sec, s.mouse_dx), (0, 0)); // first sample
        assert_eq!(s.pressed_keys, ["W"]);

        let s = build_state(w, w_lmb, Some((13, 6)), &mut pos, &mut ts, 5100);
        assert!(s.lmb && !s.rmb);
        assert_eq!((s.actions_per_sec, s.mouse_dx, s.mouse_dy), (1, 3, -4));

        let s = build_state(w_lmb, w_lmb, None, &mut pos, &mut ts, 5200); // held
        assert_eq!((s.actions_per_sec, s.mouse_dx), (1, 0));
        let s = build_state(w_lmb, w_lmb, Some((99, 99)), &mut pos, &mut ts, 6100); // expired
        assert_eq!((s.actions_per_sec, s.mouse_dx), (0, 0));

        ts.push(u64::MAX); // clock stepped back
        build_state(w, w, None, &mut pos, &mut ts, 6200);
        assert!(ts.is_empty());
    }

    #[test]
    fn live_poll_does_not_panic() {
        poll_input_overlay(&mut None, &mut Vec::new());
    }
}
