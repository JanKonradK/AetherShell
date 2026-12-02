//! Wi-Fi / Bluetooth radio switches via `Windows.Devices.Radios`.
//!
//! WinRT calls block on their async results, so each runs on a short-lived MTA thread and never on
//! the UI thread. When radio access isn't `Allowed`, tiles report `can_toggle = false` and the UI
//! opens `ms-settings:` instead.

use std::sync::OnceLock;

use aether_types::{RadioKind, RadioState, RadioTile};
use windows::Devices::Radios::{
    Radio, RadioAccessStatus, RadioKind as WinRadioKind, RadioState as WinRadioState,
};

/// Runs `f` on a fresh thread (implicit MTA for WinRT) and waits for it.
fn off_thread<R: Send>(f: impl FnOnce() -> R + Send) -> Option<R> {
    std::thread::scope(|s| s.spawn(f).join().ok())
}

/// `Radio::RequestAccessAsync` once per process; `true` only for `Allowed`.
pub fn can_toggle() -> bool {
    static ACCESS: OnceLock<bool> = OnceLock::new();
    *ACCESS.get_or_init(|| {
        off_thread(|| {
            Radio::RequestAccessAsync()
                .and_then(|op| op.get())
                .is_ok_and(|s| s == RadioAccessStatus::Allowed)
        })
        .unwrap_or(false)
    })
}

const fn win_kind(kind: RadioKind) -> WinRadioKind {
    match kind {
        RadioKind::WiFi => WinRadioKind::WiFi,
        RadioKind::Bluetooth => WinRadioKind::Bluetooth,
    }
}

fn map_state(s: WinRadioState) -> RadioState {
    match s {
        WinRadioState::On => RadioState::On,
        WinRadioState::Off | WinRadioState::Disabled => RadioState::Off,
        _ => RadioState::Unavailable,
    }
}

/// First radio of `kind` (runs on the calling, non-UI thread).
fn find(kind: RadioKind) -> Option<Radio> {
    let radios = Radio::GetRadiosAsync().ok()?.get().ok()?;
    let want = win_kind(kind);
    radios.into_iter().find(|r| r.Kind().is_ok_and(|k| k == want))
}

/// Current state of one radio, `None` when the hardware is absent.
pub fn radio_tile(kind: RadioKind) -> Option<RadioTile> {
    let state = off_thread(move || find(kind).and_then(|r| r.State().ok()))??;
    let state = map_state(state);
    let can = state != RadioState::Unavailable && can_toggle();
    Some(RadioTile { kind, state, can_toggle: can, detail: None, signal: None })
}

/// Turns a radio on or off. Errors are user-facing sentences.
pub fn set_radio(kind: RadioKind, on: bool) -> Result<(), String> {
    if !can_toggle() {
        return Err(format!("Turn {} {} in Settings", label(kind), if on { "on" } else { "off" }));
    }
    let target = if on { WinRadioState::On } else { WinRadioState::Off };
    let status = off_thread(move || {
        let radio = find(kind).ok_or_else(|| format!("No {} radio found", label(kind)))?;
        radio
            .SetStateAsync(target)
            .and_then(|op| op.get())
            .map_err(|_| format!("Couldn't switch {}", label(kind)))
    })
    .ok_or_else(|| format!("Couldn't switch {}", label(kind)))??;
    if status == RadioAccessStatus::Allowed {
        Ok(())
    } else {
        Err(format!("Windows didn't allow switching {}", label(kind)))
    }
}

/// Sentence-case radio name for toasts and tiles.
pub const fn label(kind: RadioKind) -> &'static str {
    match kind {
        RadioKind::WiFi => "Wi-Fi",
        RadioKind::Bluetooth => "Bluetooth",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Never call `set_radio` here: it switches real hardware.
    #[test]
    fn reads_are_side_effect_free() {
        assert_eq!(label(RadioKind::WiFi), "Wi-Fi");
        assert_eq!(map_state(WinRadioState::Disabled), RadioState::Off);
        assert_eq!(map_state(WinRadioState::Unknown), RadioState::Unavailable);
        if let Some(t) = radio_tile(RadioKind::Bluetooth) {
            assert_eq!(t.kind, RadioKind::Bluetooth);
            assert!(!t.can_toggle || t.state != RadioState::Unavailable);
        }
    }
}
