//! Full Shell guard thread: taskbar hard lock, frozen Start/Search/Widgets hosts and a hang watchdog.
//!
//! v6.0-M1-W0 stub: W2A implements the thread. Prerequisites are enforced at runtime, never by
//! rewriting config: the guard locks or freezes only while `taskbar_mode == Replace &&
//! replace_win_key`, and resumes hosts the moment that stops being true.
#![allow(dead_code)] // Wired by M1-W2.

pub mod host_freeze;
pub mod tray_lock;
pub mod watchdog;

use aether_system::host_freeze::HostKind;
use aether_types::{Config, TaskbarMode};

/// What the guard should enforce for a config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardWants {
    pub hard_lock: bool,
    pub freeze: Vec<HostKind>,
}

impl GuardWants {
    pub fn is_idle(&self) -> bool {
        !self.hard_lock && self.freeze.is_empty()
    }
}

/// The guard's target for `cfg`: nothing unless the taskbar is replaced and the Win key is ours.
pub fn wants(cfg: &Config) -> GuardWants {
    if cfg.desktop.taskbar_mode != TaskbarMode::Replace || !cfg.replace_win_key {
        return GuardWants::default();
    }
    let s = &cfg.shell;
    let freeze = [(s.freeze_start, HostKind::Start), (s.freeze_search, HostKind::Search), (s.freeze_widgets, HostKind::Widgets)]
        .into_iter()
        .filter_map(|(on, kind)| on.then_some(kind))
        .collect();
    GuardWants { hard_lock: s.hard_lock, freeze }
}

/// Brings the guard in line with `cfg` (start, update or stop). Stub: nothing is enforced yet.
pub fn sync(cfg: &Config) {
    let _ = wants(cfg);
}

/// Stops the guard: resumes every frozen host and releases the lock (exit, end session).
pub fn stop_and_resume() {
    host_freeze::resume_all();
    tray_lock::release();
    watchdog::stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_needs_replace_and_win_key() {
        let mut cfg = Config::default();
        assert!(wants(&cfg).is_idle());
        cfg.shell.hard_lock = true;
        cfg.shell.freeze_search = true;
        cfg.shell.freeze_widgets = true;
        assert!(wants(&cfg).is_idle(), "flags alone never lock or freeze");
        cfg.desktop.taskbar_mode = TaskbarMode::Replace;
        assert!(wants(&cfg).is_idle(), "the Win key must be ours too");
        cfg.replace_win_key = true;
        assert_eq!(wants(&cfg), GuardWants { hard_lock: true, freeze: vec![HostKind::Search, HostKind::Widgets] });
        cfg.desktop.taskbar_mode = TaskbarMode::AutoHide;
        assert!(wants(&cfg).is_idle());
        sync(&cfg);
        stop_and_resume();
    }
}
