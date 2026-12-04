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

use std::cell::RefCell;
use std::time::{Duration, Instant};

use aether_types::{MonitorTarget, OsChange, PresetId, PresetPlan, TaskbarMode};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::app;

/// Keep/Revert window after a preset is applied (single v6.0 window, shared with the taskbar).
pub const CONFIRM_SECS: u64 = aether_types::CONFIRM_SECS;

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
    if let Some(plan) = aether_config::read_pending() {
        app::edit_config(|c| plan.before.apply_to(c));
        let _ = aether_config::clear_pending();
    }
    // `main` already replayed any crash journal (icons shown): bring them back in line with config.
    if app::config().desktop.hide_desktop_icons {
        if let Err(e) = sync_desktop_icons() {
            app::set_bar_toast(e, false);
        }
    }
}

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
        | OsChange::FilesWinE(_)
        | OsChange::WmTilingChords(_) => 1,
        OsChange::WinNButton(_) | OsChange::HotCorners(_) | OsChange::Dock(_) => 2,
        OsChange::HideDesktopIcons(_) => 3,
        OsChange::BarAllMonitors(_) => 4,
        OsChange::TaskbarMode(_) => 5,
        OsChange::HardLock(true) | OsChange::FreezeStart(true) | OsChange::FreezeSearch(true) | OsChange::FreezeWidgets(true) => 6,
        OsChange::FilesInternal(_) | OsChange::WmEnabled(_) => 7,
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
    if PENDING.with(|p| p.borrow().is_some()) {
        revert();
    }
    let plan = plan(id);
    if plan.is_noop() {
        return Ok(());
    }
    check_probe(&plan, probe())?;
    aether_config::write_pending(&plan)?;
    for change in ordered(&plan.changes) {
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
        // `sync_win_key` routes chords / OSD keys from the live config (`WinKeyGuard::set_modes`).
        OsChange::ShellChords(on) | OsChange::ReplaceOsd(on) => {
            app::sync_win_key();
            verify_hook(on)?;
        }
        OsChange::HideDesktopIcons(_) => sync_desktop_icons()?,
        // One bar per monitor (W2A `reconcile_bars`) or back on `restore_monitor`.
        OsChange::BarAllMonitors(_) => app::reposition_bar(),
        // v6.0: the shell guard enforces lock/freeze only while the taskbar is replaced.
        OsChange::HardLock(_) | OsChange::FreezeStart(_) | OsChange::FreezeSearch(_) | OsChange::FreezeWidgets(_) => {
            app::sync_shell_guard()
        }
        OsChange::SettingsWinI(_) | OsChange::FilesWinE(_) | OsChange::WmTilingChords(_) => app::sync_win_key(),
        OsChange::WmEnabled(_) => app::sync_wm(),
        // Read live from config by Hub/Dock/Lens.
        OsChange::FilesInternal(_) => {}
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
        OsChange::FilesWinE(v) => cfg.apps.files_win_e = v,
        OsChange::FilesInternal(v) => cfg.apps.files_internal = v,
        OsChange::WmEnabled(v) => cfg.wm.enabled = v,
        OsChange::WmTilingChords(v) => cfg.wm.tiling_chords = v,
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

/// Restores `before` everywhere (shell guard first so frozen hosts resume before the taskbar
/// returns, then taskbar, bar, icons, hooks, styler) and clears the plan. `apply_to` also restores
/// `restore_monitor` (T4).
fn rollback(plan: &PresetPlan) {
    app::edit_config(|c| plan.before.apply_to(c));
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
            hard_lock: true,
            freeze_start: true,
            freeze_search: true,
            freeze_widgets: true,
            settings_win_i: true,
            files_win_e: true,
            files_internal: true,
            wm_enabled: true,
            wm_tiling_chords: true,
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
            (C::FilesWinE(true), 1),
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
            (C::FilesInternal(true), 7),
            (C::WmEnabled(true), 7),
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
            files_win_e: true,
            files_internal: true,
            wm_enabled: true,
            wm_tiling_chords: true,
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
        assert!(!revert_if_expired(Instant::now() + Duration::from_secs(60)));
        assert!(remaining_secs(Instant::now()).is_none() && pending_preset().is_none());
        assert!(!keep());
    }
}
