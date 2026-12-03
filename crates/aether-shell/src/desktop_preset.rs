//! One-click desktop presets (`PresetId`) with crash-safe rollback through `preset_pending.toml`.
//!
//! Apply order: probe the real OS state, write the pending plan atomically, then flip one switch at
//! a time in the plan's safe order (hooks before taskbar), syncing and verifying each surface. Any
//! failure rolls everything back to `before`. The plan stays on disk during the 10 s Keep/Revert
//! window, so a crash before "Keep" is undone by [`startup_recover`] on the next start.
//!
//! Call only on the UI thread while `APP` is not borrowed (every step syncs through `app::`).

use std::cell::RefCell;
use std::time::{Duration, Instant};

use aether_types::{MonitorTarget, OsChange, PresetId, PresetPlan, TaskbarMode};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::app;

/// Keep/Revert window after a preset is applied.
pub const CONFIRM_SECS: u64 = 10;

/// An applied preset waiting for Keep.
struct Pending {
    plan: PresetPlan,
    deadline: Instant,
    timer: usize,
}

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

/// Startup: rolls back an interrupted (or never confirmed) preset apply. Runs before any OS
/// surface is synced, so the first sync already uses `before`.
pub fn startup_recover() {
    let Some(plan) = aether_config::read_pending() else { return };
    app::edit_config(|c| plan.before.apply_to(c));
    let _ = aether_config::clear_pending();
}

/// What applying `id` would change right now (for the Settings preview). The taskbar part comes
/// from what the controller actually enforces, not only from config.
pub fn plan(id: PresetId) -> PresetPlan {
    let mut cfg = (*app::config()).clone();
    if let Some(mode) = app::with_app(|a| a.taskbar.current_mode()) {
        cfg.desktop.taskbar_mode = mode;
    }
    aether_config::preset_plan(id, &cfg)
}

/// Live OS facts that a plan must agree with before anything is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsProbe {
    /// `ABM_GETSTATE` auto-hide bit; `None` when Explorer's tray is unavailable.
    pub taskbar_autohide: Option<bool>,
    /// Whether `Shell_TrayWnd` is visible.
    pub tray_visible: Option<bool>,
}

/// Reads the taskbar state Explorer actually has.
pub fn probe() -> OsProbe {
    match crate::taskbar_ctl::probe_os_state() {
        Some((autohide, visible)) => OsProbe { taskbar_autohide: Some(autohide), tray_visible: Some(visible) },
        None => OsProbe { taskbar_autohide: None, tray_visible: None },
    }
}

/// Refuses plans that need the taskbar while Explorer's tray is missing.
fn check_probe(plan: &PresetPlan, probe: OsProbe) -> Result<(), String> {
    let touches_taskbar = plan.changes.iter().any(|c| matches!(c, OsChange::TaskbarMode(_)));
    if touches_taskbar && probe.taskbar_autohide.is_none() {
        return Err("The Windows taskbar isn't available right now".into());
    }
    Ok(())
}

/// Applies `id`: verified step-by-step apply with full rollback, then a 10 s Keep/Revert window
/// ([`keep`] / [`revert`]); unconfirmed presets revert on their own.
pub fn apply(id: PresetId) -> Result<(), String> {
    if PENDING.with(|p| p.borrow().is_some()) {
        revert();
    }
    let plan = plan(id);
    if plan.is_noop() {
        return Ok(());
    }
    check_probe(&plan, probe())?;
    aether_config::write_pending(&plan)?;
    for &change in &plan.changes {
        if let Err(e) = apply_change(change) {
            rollback(&plan);
            return Err(format!("Preset not applied: {e}"));
        }
    }
    arm_confirm(plan);
    Ok(())
}

/// Flips one switch, syncs its surface and verifies it.
fn apply_change(change: OsChange) -> Result<(), String> {
    app::edit_config(|c| set_change(c, change));
    match change {
        OsChange::ReplaceWinKey(_) | OsChange::ReplaceWinS(_) => app::sync_win_key(),
        OsChange::HotCorners(_) => app::sync_hot_corners(),
        OsChange::Dock(_) => app::sync_dock(),
        OsChange::TaskbarMode(mode) => {
            app::sync_taskbar();
            verify_taskbar(mode)?;
        }
        // Read live from config by their owners.
        OsChange::WinNButton(_) | OsChange::ClipboardDiskCache(_) => {}
        // TODO(seam): W1C syncs chords/OSD/icons/multi-monitor bars; Full Shell is not offered yet.
        OsChange::ShellChords(_) | OsChange::ReplaceOsd(_) | OsChange::HideDesktopIcons(_) | OsChange::BarAllMonitors(_) => {}
    }
    Ok(())
}

fn verify_taskbar(mode: TaskbarMode) -> Result<(), String> {
    let actual = app::with_app(|a| a.taskbar.current_mode()).ok_or("Taskbar state unavailable")?;
    if actual != mode {
        return Err("Windows didn't accept the taskbar change".into());
    }
    let p = probe();
    match (mode, p.taskbar_autohide) {
        (TaskbarMode::Untouched, _) => Ok(()),
        (_, Some(true)) => Ok(()),
        _ => Err("Taskbar auto-hide didn't stick".into()),
    }
}

/// Writes one change into `cfg`.
fn set_change(cfg: &mut aether_types::Config, change: OsChange) {
    match change {
        OsChange::ReplaceWinKey(v) => cfg.replace_win_key = v,
        OsChange::ReplaceWinS(v) => cfg.desktop.replace_win_s = v,
        OsChange::TaskbarMode(m) => cfg.desktop.taskbar_mode = m,
        OsChange::Dock(v) => cfg.dock.enabled = v,
        OsChange::HotCorners(v) => cfg.hot_corners.enabled = v,
        OsChange::WinNButton(v) => cfg.desktop.win_n_button = v,
        OsChange::ClipboardDiskCache(v) => cfg.media.clipboard_disk_cache = v,
        OsChange::ShellChords(v) => cfg.desktop.shell_chords = v,
        OsChange::ReplaceOsd(v) => cfg.desktop.replace_osd = v,
        OsChange::HideDesktopIcons(v) => cfg.desktop.hide_desktop_icons = v,
        // Same monitor memory as `OsSurfaceState::apply_to` (T4).
        OsChange::BarAllMonitors(true) => {
            if cfg.monitor != MonitorTarget::All {
                cfg.desktop.restore_monitor = Some(std::mem::replace(&mut cfg.monitor, MonitorTarget::All));
            }
        }
        OsChange::BarAllMonitors(false) => {
            if cfg.monitor == MonitorTarget::All {
                cfg.monitor = cfg.desktop.restore_monitor.take().filter(|m| *m != MonitorTarget::All).unwrap_or_default();
            }
        }
    }
}

/// Restores `before` everywhere and clears the plan.
fn rollback(plan: &PresetPlan) {
    app::edit_config(|c| plan.before.apply_to(c));
    app::sync_win_key();
    app::sync_hot_corners();
    app::sync_dock();
    app::sync_taskbar();
    let _ = aether_config::clear_pending();
}

fn arm_confirm(plan: PresetPlan) {
    // SAFETY: thread timer owned by the UI thread; killed on keep/revert.
    let timer = unsafe { SetTimer(None, 0, (CONFIRM_SECS * 1000) as u32, Some(on_confirm_timer)) };
    PENDING.with(|p| {
        *p.borrow_mut() = Some(Pending { plan, deadline: Instant::now() + Duration::from_secs(CONFIRM_SECS), timer });
    });
}

unsafe extern "system" fn on_confirm_timer(_: HWND, _: u32, id: usize, _: u32) {
    let _ = KillTimer(None, id);
    if revert_if_expired(Instant::now()) {
        app::set_bar_toast("Desktop preset reverted".into(), true);
    }
}

fn take_pending() -> Option<Pending> {
    let p = PENDING.with(|p| p.borrow_mut().take())?;
    if p.timer != 0 {
        // SAFETY: id came from SetTimer on this thread.
        unsafe {
            let _ = KillTimer(None, p.timer);
        }
    }
    Some(p)
}

/// "Keep changes": the preset becomes permanent and the plan is cleared.
pub fn keep() -> bool {
    let kept = take_pending().is_some();
    if kept {
        let _ = aether_config::clear_pending();
    }
    kept
}

/// "Revert": restores the state before the last preset.
pub fn revert() -> bool {
    match take_pending() {
        Some(p) => {
            rollback(&p.plan);
            true
        }
        None => false,
    }
}

/// Reverts once the Keep window has passed.
pub fn revert_if_expired(now: Instant) -> bool {
    let expired = PENDING.with(|p| p.borrow().as_ref().is_some_and(|p| now >= p.deadline));
    expired && revert()
}

/// Seconds left to confirm, `None` when nothing is pending.
pub fn remaining_secs(now: Instant) -> Option<u64> {
    PENDING.with(|p| p.borrow().as_ref().map(|p| p.deadline.saturating_duration_since(now).as_secs_f32().ceil() as u64))
}

/// The preset waiting for Keep, if any.
pub fn pending_preset() -> Option<PresetId> {
    PENDING.with(|p| p.borrow().as_ref().map(|p| p.plan.preset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{Config, OsSurfaceState};

    #[test]
    fn set_change_covers_every_switch() {
        let mut cfg = Config::default();
        let on = OsSurfaceState {
            replace_win_key: true,
            replace_win_s: true,
            taskbar_mode: TaskbarMode::Replace,
            dock_enabled: true,
            hot_corners_enabled: true,
            win_n_button: true,
            clipboard_disk_cache: true,
            shell_chords: true,
            replace_osd: true,
            hide_desktop_icons: true,
            bar_monitor: MonitorTarget::All,
        };
        cfg.monitor = MonitorTarget::Secondary;
        let off = OsSurfaceState::from_config(&cfg);
        for change in off.diff(&on) {
            set_change(&mut cfg, change);
        }
        assert_eq!(OsSurfaceState::from_config(&cfg), on);
        assert_eq!(cfg.desktop.restore_monitor, Some(MonitorTarget::Secondary));
        for change in on.diff(&off) {
            set_change(&mut cfg, change);
        }
        assert_eq!(OsSurfaceState::from_config(&cfg), off);
        assert_eq!(cfg.desktop.restore_monitor, None);
    }

    #[test]
    fn probe_gate_blocks_taskbar_plans_without_explorer() {
        let cfg = Config::default();
        let clean = aether_config::preset_plan(PresetId::CleanDesktop, &cfg);
        let none = OsProbe { taskbar_autohide: None, tray_visible: None };
        let live = OsProbe { taskbar_autohide: Some(false), tray_visible: Some(true) };
        assert!(check_probe(&clean, none).is_err());
        assert!(check_probe(&clean, live).is_ok());
        let companion = aether_config::preset_plan(PresetId::Companion, &cfg);
        assert!(companion.is_noop() && check_probe(&companion, none).is_ok());
    }

    #[test]
    fn nothing_pending_by_default() {
        assert!(!revert_if_expired(Instant::now() + Duration::from_secs(60)));
        assert!(remaining_secs(Instant::now()).is_none() && pending_preset().is_none());
        assert!(!keep());
    }
}
