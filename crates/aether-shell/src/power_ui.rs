//! Power menu (Lock, Sleep, Hibernate, Sign out, Restart, Shut down) for the App Menu footer and
//! the launcher's power commands.
//!
//! - Entries the machine cannot do are hidden, never disabled ([`entries`]).
//! - Destructive entries (`Sign out`, `Restart`, `Shut down`) always go through the launcher's
//!   confirmation scrim first ([`gate`]); `Enter` confirms, `Esc` cancels.
//! - Everything runs natively through `aether_system::power` on a shell worker, never `rundll32`.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use aether_types::{LauncherAction, PowerAction, PowerCaps};

/// How long [`caps`] trusts its last `GetPwrCapabilities` answer.
const CAPS_TTL: Duration = Duration::from_secs(30);

/// Menu entries in display order, hiding actions the machine cannot do.
pub fn entries(caps: PowerCaps) -> Vec<PowerAction> {
    use PowerAction::*;
    [Lock, Sleep, Hibernate, SignOut, Restart, Shutdown]
        .into_iter()
        .filter(|a| match a {
            Sleep => caps.sleep,
            Hibernate => caps.hibernate,
            _ => true,
        })
        .collect()
}

/// Menu label; destructive entries end in an ellipsis because they ask first.
pub const fn label(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => "Lock",
        PowerAction::Sleep => "Sleep",
        PowerAction::Hibernate => "Hibernate",
        PowerAction::SignOut => "Sign out…",
        PowerAction::Restart => "Restart…",
        PowerAction::Shutdown => "Shut down…",
    }
}

/// Title of the confirmation scrim.
pub const fn confirm_title(action: PowerAction) -> &'static str {
    match action {
        PowerAction::SignOut => "Sign out",
        PowerAction::Restart => "Restart",
        PowerAction::Shutdown => "Shut down",
        PowerAction::Lock => "Lock",
        PowerAction::Sleep => "Sleep",
        PowerAction::Hibernate => "Hibernate",
    }
}

/// Body line of the confirmation scrim.
pub const fn confirm_body(action: PowerAction) -> &'static str {
    match action {
        PowerAction::SignOut => "Open apps will be asked to close, then you'll be signed out.",
        PowerAction::Restart => "Open apps will be asked to close, then this PC restarts.",
        PowerAction::Shutdown => "Open apps will be asked to close, then this PC turns off.",
        _ => "",
    }
}

pub const fn glyph(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => "\u{E72E}",
        PowerAction::Sleep | PowerAction::Hibernate => "\u{E708}",
        PowerAction::SignOut => "\u{F3B1}",
        PowerAction::Restart => "\u{E777}",
        PowerAction::Shutdown => "\u{E7E8}",
    }
}

/// What choosing an entry does first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Runs right away (Lock, Sleep, Hibernate).
    Run,
    /// Shows the confirmation scrim; nothing happens until `Enter` / Confirm.
    Confirm,
}

pub const fn gate(action: PowerAction) -> Gate {
    if action.needs_confirm() {
        Gate::Confirm
    } else {
        Gate::Run
    }
}

/// The launcher action behind `action` (`RunCommand("restart")`, ...).
pub fn launcher_action(action: PowerAction) -> LauncherAction {
    LauncherAction::RunCommand(aether_launcher::power_command(action).into())
}

/// The power action a launcher action stands for.
pub fn of_launcher_action(action: &LauncherAction) -> Option<PowerAction> {
    match action {
        LauncherAction::RunCommand(id) => aether_launcher::power_action_of(id),
        _ => None,
    }
}

/// `GetPwrCapabilities`, cached for [`CAPS_TTL`] so menus and per-keystroke searches stay cheap.
pub fn caps() -> PowerCaps {
    static CACHE: Mutex<Option<(Instant, PowerCaps)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match *cache {
        Some((at, caps)) if at.elapsed() < CAPS_TTL => caps,
        _ => {
            let caps = aether_system::power::capabilities();
            *cache = Some((Instant::now(), caps));
            caps
        }
    }
}

/// Hands the native backend to the launcher engine (power commands route through it).
pub fn install_backend() {
    aether_launcher::set_power_backend(aether_launcher::PowerBackend { execute: aether_system::power::execute, caps });
}

/// Runs `action` natively on a shell worker. Callers have already confirmed destructive ones.
pub fn run(action: PowerAction) {
    crate::app::shared().run_shell(move || aether_system::power::execute(action).map(|()| String::new()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_actions_are_hidden() {
        assert_eq!(entries(PowerCaps::default()).len(), 4);
        assert_eq!(entries(PowerCaps { sleep: true, hibernate: true }).len(), 6);
        assert!(!entries(PowerCaps { sleep: false, hibernate: true }).contains(&PowerAction::Sleep));
    }

    #[test]
    fn destructive_actions_require_confirmation() {
        use PowerAction::*;
        for a in [SignOut, Restart, Shutdown] {
            assert_eq!(gate(a), Gate::Confirm, "{a:?}");
            assert!(label(a).ends_with('…') && !confirm_body(a).is_empty());
        }
        for a in [Lock, Sleep, Hibernate] {
            assert_eq!(gate(a), Gate::Run, "{a:?}");
            assert!(!label(a).ends_with('…'));
        }
    }

    #[test]
    fn launcher_actions_round_trip() {
        use PowerAction::*;
        for a in [Lock, Sleep, Hibernate, SignOut, Restart, Shutdown] {
            assert_eq!(of_launcher_action(&launcher_action(a)), Some(a));
        }
        assert_eq!(of_launcher_action(&LauncherAction::RunCommand("taskmgr".into())), None);
    }
}
