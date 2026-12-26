//! One-click desktop presets (`PresetId`) with crash-safe rollback through `preset_pending.toml`.
//!
//! Apply order: probe the real OS state, write the pending plan atomically, then flip one switch at
//! a time in the safe order unfreeze -> hooks -> desktop icons -> bar monitors -> taskbar ->
//! freeze ([`apply_rank`]), syncing and verifying each surface. Any failure rolls everything back to
//! `before` in the reverse order. The plan stays on disk during the [`CONFIRM_SECS`] Keep/Revert
//! window, so a crash before "Keep" is undone by [`startup_recover`] on the next start.
//!
//! The five facade functions used by Settings (`pending_preset`, `remaining_secs`, `keep`,
//! `revert`, `apply`) keep their signatures (v6.0 T10).
//!
//! Full Shell moves the bar to every monitor and remembers the previous target in
//! `desktop.restore_monitor` (T4); Companion / Gamer and every revert put it back.
//!
//! Call only on the UI thread while `APP` is not borrowed (every step syncs through `app::`).

use std::time::Instant;

use aether_config::FlushStatus;
use aether_types::{MonitorTarget, OsChange, OsSurfaceState, PlanPhase, PresetId, PresetPlan, TaskbarMode};

use crate::app;
use crate::confirm;

/// Keep/Revert window after a preset is applied (single v6.0 window owned by [`crate::confirm`]).
pub const CONFIRM_SECS: u64 = confirm::CONFIRM_SECS;

/// Startup: finishes a preset change that was cut short. One that was never confirmed goes back to
/// `before`, a kept one goes on to `after`. The record stays until the config with the result is on
/// disk, so another interruption here only repeats the same step. Runs before any OS surface is
/// synced.
pub fn startup_recover() {
    if let Some(plan) = aether_config::read_pending() {
        app::edit_config(|c| plan.settle(c));
        if let Err(e) = settle_on_disk() {
            app::set_bar_toast(e, false);
        }
    }
    // `main` already replayed any crash journal (icons shown): bring them back in line with config.
    if app::config().desktop.hide_desktop_icons {
        if let Err(e) = sync_desktop_icons() {
            app::set_bar_toast(e, false);
        }
    }
}

/// The change on record is over: saves the config, then drops the record. Without a saved config the
/// record stays, and the next successful save drops it.
pub(crate) fn settle_on_disk() -> Result<(), String> {
    let shared = app::shared();
    shared.set_plan_settled(true);
    save_result(shared.flush_config(false))
}

fn save_result(status: Result<FlushStatus, String>) -> Result<(), String> {
    match status {
        Ok(FlushStatus::Written | FlushStatus::Clean) => Ok(()),
        Ok(FlushStatus::ConflictExternalEdit) => Err(CONFLICT_TEXT.into()),
        Ok(FlushStatus::SkippedUnparseable) => Err("Not saved: the config file does not parse".into()),
        Err(e) => Err(format!("Could not save config: {e}")),
    }
}

/// The config changed on disk while Snow held its own edits.
pub const CONFLICT_TEXT: &str = "Not saved: config.v3.toml was changed by another program";

/// Hides or shows the desktop icons to match `config.desktop.hide_desktop_icons`.
pub fn sync_desktop_icons() -> Result<(), String> {
    let want = app::config().desktop.hide_desktop_icons;
    app::with_app(|a| a.taskbar.set_desktop_icons_hidden(want)).unwrap_or_else(|| Err("Desktop state unavailable".into()))
}

/// Safe apply order (v6.0 §1.5): resuming frozen hosts and releasing the hard lock first, then
/// keyboard hooks (Windows keys must never point at a hidden surface), desktop icons, the bar's
/// monitors and the taskbar; freezing and locking only after the taskbar is replaced; preferences last.
pub fn apply_rank(change: &OsChange) -> u8 {
    match change {
        OsChange::HardLock(false) | OsChange::FreezeStart(false) | OsChange::FreezeSearch(false) | OsChange::FreezeWidgets(false) => 0,
        OsChange::ReplaceWinKey(_)
        | OsChange::ReplaceWinS(_)
        | OsChange::ShellChords(_)
        | OsChange::ReplaceOsd(_)
        | OsChange::SettingsWinI(_)
        | OsChange::WmTilingChords(_)
        | OsChange::AltTab(_) => 1,
        OsChange::WinNButton(_) | OsChange::HotCorners(_) | OsChange::Dock(_) => 2,
        OsChange::HideDesktopIcons(_) => 3,
        OsChange::BarAllMonitors(_) => 4,
        OsChange::TaskbarMode(_) => 5,
        OsChange::HardLock(true) | OsChange::FreezeStart(true) | OsChange::FreezeSearch(true) | OsChange::FreezeWidgets(true) => 6,
        OsChange::WmEnabled(_) | OsChange::KeepInReach(_) => 7,
        OsChange::ClipboardDiskCache(_) => 8,
    }
}

/// `plan.changes` in [`apply_rank`] order (stable: the plan's own order breaks ties).
fn ordered(changes: &[OsChange]) -> Vec<OsChange> {
    let mut v = changes.to_vec();
    v.sort_by_key(apply_rank);
    v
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

/// Applies `id`: verified step-by-step apply with full rollback, then a [`CONFIRM_SECS`] Keep/Revert window
/// ([`keep`] / [`revert`]); unconfirmed presets revert on their own.
pub fn apply(id: PresetId) -> Result<(), String> {
    if confirm::is_pending() {
        confirm::revert();
    }
    let mut plan = plan(id);
    if plan.is_noop() {
        app::edit_config(|c| plan.after.apply_to(c));
        return Ok(());
    }
    check_probe(&plan, probe())?;
    let pin_dock = id == PresetId::FullShell && app::config().dock.auto_hide;
    plan.dock_auto_hide = pin_dock.then_some(true);
    app::shared().set_plan_settled(false);
    aether_config::write_pending(&plan)?;
    if pin_dock {
        app::edit_config(|c| c.dock.auto_hide = false);
    }
    for change in ordered(&plan.changes) {
        if let Err(e) = apply_change(change) {
            rollback(&plan);
            return Err(format!("Preset not applied: {e}"));
        }
    }
    // The plan starts from the taskbar mode Windows really has; the config may have asked for more.
    app::edit_config(|c| plan.after.apply_to(c));
    if pin_dock {
        app::sync_dock();
        app::sync_hot_corners();
    }
    confirm::arm(plan);
    Ok(())
}

/// `--restore-windows`: every replacement off and kept. Unlike [`apply`] it never goes back: a
/// switch that fails is reported and the others still go off. `Ok` only once Windows shows its own
/// desktop again and the config says so on disk.
pub fn restore_windows() -> Result<(), RestoreError> {
    confirm::discard();
    let plan = PresetPlan { phase: PlanPhase::Kept, ..plan(PresetId::Companion) };
    if plan.is_noop()
        && OsSurfaceState::from_config(&app::config()).windows_untouched()
        && aether_config::read_pending().is_none()
    {
        crate::shell_guard::resume_now();
        let errors = verify_restored();
        return if errors.is_empty() { Ok(()) } else { Err(RestoreError::Partial(errors.join("; "))) };
    }
    let mut errors = Vec::new();
    app::shared().set_plan_settled(false);
    // On record before the first change: a crash from here on still ends with Windows restored.
    errors.extend(aether_config::write_pending(&plan).err());
    crate::shell_guard::resume_now();
    for change in ordered(&plan.changes) {
        errors.extend(apply_change(change).err());
    }
    app::edit_config(|c| plan.after.apply_to(c));
    errors.extend(verify_restored());
    // Saving is the last step, so a conflict is only reported when the desktop itself is fine.
    match settle_on_disk() {
        Ok(()) if errors.is_empty() => Ok(()),
        Err(e) if errors.is_empty() && e == CONFLICT_TEXT => Err(RestoreError::Conflict),
        saved => {
            errors.extend(saved.err());
            Err(RestoreError::Partial(errors.join("; ")))
        }
    }
}

/// Why [`restore_windows`] did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreError {
    /// The desktop is back; the config on disk was edited by someone else and still differs.
    Conflict,
    /// Something is still not as Windows would have it.
    Partial(String),
}

/// What is still replaced after a restore, read from Windows where it can tell.
fn verify_restored() -> Vec<String> {
    let mut left = Vec::new();
    if !OsSurfaceState::from_config(&app::config()).windows_untouched() {
        left.push("some replacements are still on".to_string());
    }
    if app::with_app(|a| a.taskbar.current_mode()) != Some(TaskbarMode::Untouched) {
        left.push("the taskbar is still replaced".into());
    } else if !tray_shown() {
        left.push("the Windows taskbar is not visible".into());
    }
    if crate::shell_guard::host_freeze::frozen_count() > 0 {
        left.push("a Windows shell process is still paused".into());
    }
    left
}

/// Explorer shows its taskbar asynchronously: a hidden one is asked again, for up to a second.
fn tray_shown() -> bool {
    for _ in 0..10 {
        if probe().tray_visible == Some(true) {
            return true;
        }
        crate::taskbar_ctl::show_hidden_trays();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    probe().tray_visible == Some(true)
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
        // `sync_win_key` routes chords / OSD keys from the live config (`WinKeyGuard::set_modes`).
        OsChange::ShellChords(on) | OsChange::ReplaceOsd(on) => {
            app::sync_win_key();
            verify_hook(on)?;
        }
        OsChange::HideDesktopIcons(_) => sync_desktop_icons()?,
        // One bar per monitor or back on `restore_monitor`.
        OsChange::BarAllMonitors(_) => app::reposition_bar(),
        // v6.0: the shell guard enforces lock/freeze only while the taskbar is replaced.
        OsChange::HardLock(_) | OsChange::FreezeStart(_) | OsChange::FreezeSearch(_) | OsChange::FreezeWidgets(_) => {
            app::sync_shell_guard()
        }
        OsChange::SettingsWinI(_) | OsChange::WmTilingChords(_) => app::sync_win_key(),
        OsChange::AltTab(on) => {
            app::sync_win_key();
            verify_hook(on)?;
        }
        // Read live by `reach`.
        OsChange::KeepInReach(_) => {}
        OsChange::WmEnabled(_) => app::sync_wm(),
    }
    Ok(())
}

/// A chord / OSD switch turned on must leave the hook installed (unless a game holds the keys).
fn verify_hook(on: bool) -> Result<(), String> {
    let game = app::shared().game.lock().active_game.is_some();
    if on && !game && !crate::win_key::hook_installed() {
        return Err(crate::win_key::FAILURE_TEXT.into());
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
        OsChange::HardLock(v) => cfg.shell.hard_lock = v,
        OsChange::FreezeStart(v) => cfg.shell.freeze_start = v,
        OsChange::FreezeSearch(v) => cfg.shell.freeze_search = v,
        OsChange::FreezeWidgets(v) => cfg.shell.freeze_widgets = v,
        OsChange::SettingsWinI(v) => cfg.apps.settings_win_i = v,
        OsChange::WmEnabled(v) => cfg.wm.enabled = v,
        OsChange::WmTilingChords(v) => cfg.wm.tiling_chords = v,
        OsChange::AltTab(v) => cfg.desktop.alt_tab = v,
        OsChange::KeepInReach(v) => cfg.desktop.keep_in_reach = v,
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

/// Restores `before` everywhere (frozen hosts resumed and the hard lock released first, then the
/// shell guard re-synced, taskbar, bar, icons, hooks, styler) and clears the plan. `apply_to` also
/// restores `restore_monitor` (T4).
pub(crate) fn rollback(plan: &PresetPlan) {
    let undo = PresetPlan { phase: PlanPhase::Unconfirmed, ..plan.clone() };
    app::edit_config(|c| undo.settle(c));
    crate::shell_guard::resume_now();
    app::sync_shell_guard();
    app::sync_taskbar();
    app::reposition_bar();
    if let Err(e) = sync_desktop_icons() {
        app::set_bar_toast(e, false);
    }
    app::sync_dock();
    app::sync_hot_corners();
    app::sync_win_key();
    app::sync_wm();
    if let Err(e) = settle_on_disk() {
        app::set_bar_toast(e, false);
    }
}

/// "Keep changes": the pending change becomes permanent and the plan is cleared.
pub fn keep() -> bool {
    confirm::keep()
}

/// "Revert": restores the state before the pending change.
#[cfg(test)]
pub fn revert() -> bool {
    confirm::revert()
}

/// Reverts once the Keep window has passed.
#[cfg(test)]
pub fn revert_if_expired(now: Instant) -> bool {
    confirm::revert_if_expired(now)
}

/// Seconds left to confirm, `None` when nothing is pending.
pub fn remaining_secs(now: Instant) -> Option<u64> {
    confirm::remaining_secs(now)
}

/// The preset waiting for Keep, if any.
#[cfg(test)]
pub fn pending_preset() -> Option<PresetId> {
    confirm::pending_preset()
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
            hard_lock: true,
            freeze_start: true,
            freeze_search: true,
            freeze_widgets: true,
            settings_win_i: true,
            wm_enabled: true,
            wm_tiling_chords: true,
            alt_tab: true,
            keep_in_reach: true,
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
    fn full_shell_applies_hooks_then_icons_then_bar_then_taskbar() {
        let mut cfg = Config::default();
        cfg.monitor = MonitorTarget::Secondary;
        let plan = aether_config::preset_plan(PresetId::FullShell, &cfg);
        let order = ordered(&plan.changes);
        let ranks: Vec<u8> = order.iter().map(apply_rank).collect();
        assert!(ranks.windows(2).all(|w| w[0] <= w[1]), "{order:?}");
        for want in [
            OsChange::ShellChords(true),
            OsChange::ReplaceOsd(true),
            OsChange::HideDesktopIcons(true),
            OsChange::BarAllMonitors(true),
            OsChange::TaskbarMode(TaskbarMode::Replace),
        ] {
            assert!(order.contains(&want), "{want:?} in {order:?}");
        }
        let pos = |c: OsChange| order.iter().position(|x| *x == c).unwrap();
        assert!(pos(OsChange::ReplaceOsd(true)) < pos(OsChange::HideDesktopIcons(true)));
        assert!(pos(OsChange::HideDesktopIcons(true)) < pos(OsChange::BarAllMonitors(true)));
        assert!(pos(OsChange::BarAllMonitors(true)) < pos(OsChange::TaskbarMode(TaskbarMode::Replace)));

        // Apply in order, Keep, then Companion: the bar returns to `secondary` (T4).
        let mut live = cfg.clone();
        order.iter().for_each(|c| set_change(&mut live, *c));
        assert_eq!(OsSurfaceState::from_config(&live), plan.after);
        assert_eq!(live.desktop.restore_monitor, Some(MonitorTarget::Secondary));
        let companion = aether_config::preset_plan(PresetId::Companion, &live);
        ordered(&companion.changes).iter().for_each(|c| set_change(&mut live, *c));
        assert_eq!(live.monitor, MonitorTarget::Secondary);
        assert_eq!(live.desktop.restore_monitor, None);
        assert!(OsSurfaceState::from_config(&live).all_off());

        // Revert of that Companion (rollback = `before.apply_to`) remembers `secondary` again.
        companion.before.apply_to(&mut live);
        assert_eq!(live.monitor, MonitorTarget::All);
        assert_eq!(live.desktop.restore_monitor, Some(MonitorTarget::Secondary));
        // And reverting Full Shell itself lands exactly on the original state.
        plan.before.apply_to(&mut live);
        assert_eq!(OsSurfaceState::from_config(&live), plan.before);
        assert_eq!((live.monitor.clone(), live.desktop.restore_monitor.clone()), (MonitorTarget::Secondary, None));
    }

    #[test]
    fn apply_rank_matches_the_v60_table_and_diff_is_sorted() {
        use OsChange as C;
        let table: [(C, u8); 23] = [
            (C::HardLock(false), 0),
            (C::FreezeStart(false), 0),
            (C::FreezeSearch(false), 0),
            (C::FreezeWidgets(false), 0),
            (C::ReplaceWinKey(true), 1),
            (C::ReplaceWinS(false), 1),
            (C::ShellChords(true), 1),
            (C::ReplaceOsd(true), 1),
            (C::SettingsWinI(true), 1),
            (C::WmTilingChords(false), 1),
            (C::WinNButton(true), 2),
            (C::HotCorners(true), 2),
            (C::Dock(true), 2),
            (C::HideDesktopIcons(true), 3),
            (C::BarAllMonitors(true), 4),
            (C::TaskbarMode(TaskbarMode::Replace), 5),
            (C::HardLock(true), 6),
            (C::FreezeStart(true), 6),
            (C::FreezeSearch(true), 6),
            (C::FreezeWidgets(true), 6),
            (C::WmEnabled(true), 7),
            (C::AltTab(true), 1),
            (C::KeepInReach(false), 7),
        ];
        for (c, rank) in table {
            assert_eq!(apply_rank(&c), rank, "{c:?}");
        }
        assert_eq!(apply_rank(&C::ClipboardDiskCache(true)), 8);
        // `diff` already emits rank order, both directions and for every preset.
        let full = OsSurfaceState {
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
            hard_lock: true,
            freeze_start: true,
            freeze_search: true,
            freeze_widgets: true,
            settings_win_i: true,
            wm_enabled: true,
            wm_tiling_chords: true,
            alt_tab: true,
            keep_in_reach: true,
        };
        let off = OsSurfaceState::default();
        for changes in [off.diff(&full), full.diff(&off)] {
            assert_eq!(changes.len(), 20);
            let ranks: Vec<u8> = changes.iter().map(apply_rank).collect();
            assert!(ranks.windows(2).all(|w| w[0] <= w[1]), "{changes:?}");
            assert_eq!(ordered(&changes), changes);
        }
        let mut cfg = Config::default();
        for id in [PresetId::FullShell, PresetId::Companion, PresetId::Gamer, PresetId::CleanDesktop] {
            let plan = aether_config::preset_plan(id, &cfg);
            assert_eq!(ordered(&plan.changes), plan.changes, "{id:?}");
            plan.after.apply_to(&mut cfg);
        }
        assert_eq!(CONFIRM_SECS, 30);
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
        use std::time::Duration;
        assert!(!revert_if_expired(Instant::now() + Duration::from_secs(60)));
        assert!(remaining_secs(Instant::now()).is_none() && pending_preset().is_none());
        assert!(!keep() && !revert());
    }
}
