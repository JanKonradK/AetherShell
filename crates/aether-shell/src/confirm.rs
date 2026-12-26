//! The single Keep/Revert session for every OS-surface change (presets, taskbar mode), UI thread only.
//!
//! One [`Session`] owns the [`CONFIRM_SECS`] window: `desktop_preset::apply` and a taskbar mode
//! change from Settings both [`arm`] it, the floating [`crate::confirm_banner`], the tray row and
//! the Settings mirror bar ([`view`]) all read it, and a 1 s thread-timer tick posts
//! `WM_APP_CONFIRM` to the banner (dirty countdown only) and reverts once the deadline passes.
//!
//! Crash safety: the plan stays in `preset_pending.toml` until [`keep`]; `desktop_preset::
//! startup_recover` rolls an unconfirmed plan back on the next start. Closing Settings is neither
//! Keep nor Revert (the banner owns the decision).

use std::cell::RefCell;
use std::time::{Duration, Instant};

use aether_types::{PresetId, PresetPlan, TaskbarMode};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::desktop_preset;

/// The single Keep/Revert window (v6.0: 30 s).
pub const CONFIRM_SECS: u64 = aether_types::CONFIRM_SECS;
/// Countdown tick.
const TICK_MS: u32 = 1000;

/// What the Keep/Revert banner and the Settings mirror bar show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmView {
    pub title: &'static str,
    pub secs_left: u64,
}

/// What a session reverts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A whole preset: revert restores every switch in `plan.before`.
    Preset(PresetId),
    /// Only the taskbar mode (Settings ▸ Desktop): revert puts back `plan.before.taskbar_mode`.
    Taskbar,
}

/// The pending change.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub kind: Kind,
    pub plan: PresetPlan,
    pub armed: Instant,
    pub deadline: Instant,
}

impl Session {
    fn new(kind: Kind, plan: PresetPlan, now: Instant) -> Self {
        Self { kind, plan, armed: now, deadline: now + Duration::from_secs(CONFIRM_SECS) }
    }

    /// Whole seconds left (rounded up, so the banner never shows "0 s" while still pending).
    pub fn secs_left(&self, now: Instant) -> u64 {
        self.deadline.saturating_duration_since(now).as_secs_f32().ceil() as u64
    }

    /// Remaining share of the window, `1.0` at arm time and `0.0` at the deadline.
    pub fn fraction_left(&self, now: Instant) -> f32 {
        let total = self.deadline.saturating_duration_since(self.armed).as_secs_f32();
        if total <= 0.0 {
            return 0.0;
        }
        (self.deadline.saturating_duration_since(now).as_secs_f32() / total).clamp(0.0, 1.0)
    }

    pub fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    /// Re-arming while pending keeps the original `before` (so Revert lands where the user started),
    /// and a preset session stays a preset session.
    fn merged(old: Session, mut new: Session) -> Session {
        new.plan.before = old.plan.before;
        new.plan.changes = new.plan.before.diff(&new.plan.after);
        new.plan.dock_auto_hide = old.plan.dock_auto_hide.or(new.plan.dock_auto_hide);
        if let Kind::Preset(_) = old.kind {
            if new.kind == Kind::Taskbar {
                new.kind = old.kind;
                new.plan.preset = old.plan.preset;
            }
        }
        new
    }
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    /// The 1 s tick (thread timer, `hwnd = NULL`).
    static TIMER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Starts the [`CONFIRM_SECS`] window for an applied preset `plan` (replacing any older one).
pub fn arm(plan: PresetPlan) {
    let kind = Kind::Preset(plan.preset);
    start(Session::new(kind, plan, Instant::now()));
}

/// Starts (or extends) the window for a taskbar mode change from `prev` to `cfg`'s mode.
pub fn arm_taskbar(prev: TaskbarMode, cfg: &aether_types::Config) {
    let after = aether_types::OsSurfaceState::from_config(cfg);
    let before = aether_types::OsSurfaceState { taskbar_mode: prev, ..after.clone() };
    let changes = before.diff(&after);
    let plan = PresetPlan { preset: PresetId::FullShell, before, after, changes, ..PresetPlan::default() };
    start(Session::new(Kind::Taskbar, plan, Instant::now()));
}

fn start(session: Session) {
    let session = match SESSION.with(|s| s.borrow_mut().take()) {
        Some(old) => Session::merged(old, session),
        None => session,
    };
    if session.plan.is_noop() {
        stop_tick();
        settle();
        crate::confirm_banner::hide();
        return;
    }
    // Crash safety: the plan is on disk until Keep (taskbar sessions too).
    crate::app::shared().set_plan_settled(false);
    if let Err(e) = aether_config::write_pending(&session.plan) {
        crate::app::set_bar_toast(format!("A crash could not undo this change: {e}"), false);
    }
    SESSION.with(|s| *s.borrow_mut() = Some(session));
    start_tick();
    crate::confirm_banner::sync();
}

fn start_tick() {
    if TIMER.with(std::cell::Cell::get) != 0 {
        return;
    }
    // SAFETY: thread timer owned by the UI thread; killed when the session ends.
    let id = unsafe { SetTimer(None, 0, TICK_MS, Some(on_tick)) };
    TIMER.with(|t| t.set(id));
}

fn stop_tick() {
    let id = TIMER.with(|t| t.replace(0));
    if id != 0 {
        // SAFETY: id came from SetTimer on this thread.
        unsafe {
            let _ = KillTimer(None, id);
        }
    }
}

unsafe extern "system" fn on_tick(_: HWND, _: u32, _: usize, _: u32) {
    tick(Instant::now());
}

/// One countdown step: reverts at the deadline, else refreshes the banner's countdown.
pub fn tick(now: Instant) {
    let expired = SESSION.with(|s| s.borrow().as_ref().map(|s| s.expired(now)));
    match expired {
        None => stop_tick(),
        Some(true) => {
            if revert() {
                crate::app::set_bar_toast("Not kept \u{2014} your previous desktop is back".into(), true);
                crate::settings_window::refresh_config();
            }
        }
        Some(false) => crate::confirm_banner::tick(),
    }
}

fn take() -> Option<Session> {
    let s = SESSION.with(|s| s.borrow_mut().take());
    stop_tick();
    crate::confirm_banner::hide();
    s
}

/// "Keep": the pending change becomes permanent. `false` when nothing is pending.
pub fn keep() -> bool {
    let Some(s) = take() else { return false };
    // From here on an interruption finishes the change instead of undoing it. `after` is read again:
    // other switches may have moved while the banner was up.
    let after = aether_types::OsSurfaceState::from_config(&crate::app::config());
    let plan = PresetPlan { phase: aether_types::PlanPhase::Kept, after, ..s.plan };
    let _ = aether_config::write_pending(&plan);
    settle();
    true
}

/// Forgets the pending change without undoing it (an explicit restore replaces it).
pub fn discard() {
    let _ = take();
}

fn settle() {
    if let Err(e) = desktop_preset::settle_on_disk() {
        crate::app::set_bar_toast(e, false);
    }
}

/// "Revert": restores the state before the pending change. `false` when nothing is pending.
pub fn revert() -> bool {
    match take() {
        Some(s) => {
            match s.kind {
                Kind::Preset(_) => desktop_preset::rollback(&s.plan),
                Kind::Taskbar => {
                    crate::app::edit_config(|c| c.desktop.taskbar_mode = s.plan.before.taskbar_mode);
                    crate::app::sync_shell_guard();
                    crate::app::sync_taskbar();
                    settle();
                }
            }
            true
        }
        None => false,
    }
}

/// Reverts once the window has passed.
#[cfg(test)]
pub fn revert_if_expired(now: Instant) -> bool {
    let expired = SESSION.with(|s| s.borrow().as_ref().is_some_and(|s| s.expired(now)));
    expired && revert()
}

/// Seconds left to confirm, `None` when nothing is pending.
pub fn remaining_secs(now: Instant) -> Option<u64> {
    SESSION.with(|s| s.borrow().as_ref().map(|s| s.secs_left(now)))
}

/// The preset waiting for Keep (`None` for a taskbar-only session).
#[cfg(test)]
pub fn pending_preset() -> Option<PresetId> {
    SESSION.with(|s| match s.borrow().as_ref()?.kind {
        Kind::Preset(id) => Some(id),
        Kind::Taskbar => None,
    })
}

/// Whether anything waits for Keep.
pub fn is_pending() -> bool {
    SESSION.with(|s| s.borrow().is_some())
}

/// A copy of the pending session (banner paint).
pub fn session() -> Option<Session> {
    SESSION.with(|s| s.borrow().clone())
}

/// The pending session, if any.
pub fn view() -> Option<ConfirmView> {
    let now = Instant::now();
    SESSION.with(|s| {
        let s = s.borrow();
        let s = s.as_ref()?;
        Some(ConfirmView { title: kind_title(s.kind), secs_left: s.secs_left(now) })
    })
}

fn kind_title(kind: Kind) -> &'static str {
    match kind {
        Kind::Preset(id) => title(id),
        Kind::Taskbar => "Taskbar change",
    }
}

fn title(preset: PresetId) -> &'static str {
    match preset {
        PresetId::FullShell => "Hide Windows",
        PresetId::Companion => "Restore Windows",
        PresetId::Gamer => "Gamer",
        PresetId::CleanDesktop => "Clean desktop",
    }
}

/// Banner copy for `kind`: `(question, primary button)`.
pub fn banner_copy(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Preset(PresetId::FullShell) => ("Full Shell is on. Keep it?", "Keep Full Shell"),
        Kind::Preset(PresetId::Companion) => ("Windows desktop is back. Keep it?", "Keep"),
        Kind::Preset(PresetId::Gamer) => ("Gamer desktop is on. Keep it?", "Keep"),
        Kind::Preset(PresetId::CleanDesktop) => ("Clean desktop is on. Keep it?", "Keep"),
        Kind::Taskbar => ("Taskbar changed. Keep it?", "Keep"),
    }
}

/// "Reverting in 27 s".
pub fn countdown_text(secs: u64) -> String {
    format!("Reverting in {secs} s")
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{Config, OsSurfaceState};

    #[test]
    fn nothing_pending_by_default() {
        assert_eq!(view(), None);
        assert!(!keep() && !revert());
        assert!(!revert_if_expired(Instant::now() + Duration::from_secs(600)));
        assert_eq!((remaining_secs(Instant::now()), pending_preset(), is_pending()), (None, None, false));
        assert_eq!(title(PresetId::FullShell), "Hide Windows");
        assert_eq!(CONFIRM_SECS, 30);
    }

    #[test]
    fn session_counts_down_thirty_seconds_and_rounds_up() {
        let t0 = Instant::now();
        let s = Session::new(Kind::Preset(PresetId::FullShell), PresetPlan::default(), t0);
        assert_eq!(s.secs_left(t0), 30);
        assert_eq!(s.secs_left(t0 + Duration::from_millis(2_100)), 28);
        assert_eq!(s.secs_left(t0 + Duration::from_millis(29_900)), 1, "never 0 while pending");
        assert!(!s.expired(t0 + Duration::from_secs(29)) && s.expired(t0 + Duration::from_secs(30)));
        assert!((s.fraction_left(t0) - 1.0).abs() < 1e-6);
        assert!((s.fraction_left(t0 + Duration::from_secs(15)) - 0.5).abs() < 1e-3);
        assert_eq!(s.fraction_left(t0 + Duration::from_secs(99)), 0.0);
        assert_eq!(countdown_text(27), "Reverting in 27 s");
        assert!(!countdown_text(10).contains("10 s left"));
    }

    #[test]
    fn rearming_keeps_the_original_before_and_the_preset_kind() {
        let t0 = Instant::now();
        let mut cfg = Config::default();
        let full = aether_config::preset_plan(PresetId::FullShell, &cfg);
        let first = Session::new(Kind::Preset(PresetId::FullShell), full.clone(), t0);
        full.after.apply_to(&mut cfg);
        // Settings then flips the taskbar to auto-hide inside the window.
        let after = OsSurfaceState { taskbar_mode: TaskbarMode::AutoHide, ..full.after.clone() };
        let plan = PresetPlan { preset: PresetId::FullShell, before: full.after.clone(), after: after.clone(), changes: full.after.diff(&after), ..PresetPlan::default() };
        let second = Session::new(Kind::Taskbar, plan, t0 + Duration::from_secs(5));
        let merged = Session::merged(first, second);
        assert_eq!(merged.kind, Kind::Preset(PresetId::FullShell));
        assert_eq!(merged.plan.before, full.before, "Revert returns to where the user started");
        assert_eq!(merged.plan.after, after);
        assert_eq!(merged.plan.changes, full.before.diff(&after));
        assert_eq!(merged.secs_left(t0 + Duration::from_secs(5)), 30, "a new change restarts the window");
    }

    #[test]
    fn banner_copy_names_the_primary_action() {
        assert_eq!(banner_copy(Kind::Preset(PresetId::FullShell)), ("Full Shell is on. Keep it?", "Keep Full Shell"));
        for k in [Kind::Taskbar, Kind::Preset(PresetId::Gamer), Kind::Preset(PresetId::Companion), Kind::Preset(PresetId::CleanDesktop)] {
            let (q, b) = banner_copy(k);
            assert!(q.ends_with("Keep it?") && !b.is_empty());
        }
        assert_eq!(kind_title(Kind::Taskbar), "Taskbar change");
    }
}
