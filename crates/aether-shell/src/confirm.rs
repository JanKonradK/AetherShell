//! The single Keep/Revert session for every OS-surface change (presets, taskbar mode), UI thread only.
//!
//! v6.0-M1-W0 seam: these signatures are frozen. Until M1-W2 (W2A) moves `desktop_preset`'s
//! `PENDING`, `TaskbarConfirmGuard` and `TIMER_TASKBAR_CONFIRM` here, the stub forwards to
//! `desktop_preset`, so Settings (`quick.rs`) can already read [`view`].
#![allow(dead_code)] // Wired by M1-W2 (banner, tray, Settings mirror bar).

use std::time::Instant;

use aether_types::{PresetId, PresetPlan};

use crate::desktop_preset;

/// What the Keep/Revert banner and the Settings mirror bar show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmView {
    pub title: &'static str,
    pub secs_left: u64,
}

/// Starts the [`aether_types::CONFIRM_SECS`] window for an applied `plan` (replacing any older one).
/// Stub: `desktop_preset::apply` still arms its own window.
pub fn arm(plan: PresetPlan) {
    let _ = plan;
}

/// "Keep": the pending change becomes permanent. `false` when nothing is pending.
pub fn keep() -> bool {
    desktop_preset::keep()
}

/// "Revert": restores the state before the pending change. `false` when nothing is pending.
pub fn revert() -> bool {
    desktop_preset::revert()
}

/// The pending session, if any.
pub fn view() -> Option<ConfirmView> {
    let (preset, secs_left) = desktop_preset::pending_preset().zip(desktop_preset::remaining_secs(Instant::now()))?;
    Some(ConfirmView { title: title(preset), secs_left })
}

fn title(preset: PresetId) -> &'static str {
    match preset {
        PresetId::FullShell => "Hide Windows",
        PresetId::Companion => "Restore Windows",
        PresetId::Gamer => "Gamer",
        PresetId::CleanDesktop => "Clean desktop",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_pending_by_default() {
        assert_eq!(view(), None);
        assert!(!keep() && !revert());
        arm(PresetPlan::default());
        assert_eq!(view(), None);
        assert_eq!(title(PresetId::FullShell), "Hide Windows");
    }
}
