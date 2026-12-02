//! Lock / sleep / hibernate / sign-out / restart / shutdown and battery state.
//!
//! Every action is explicit: nothing here runs on a timer, and callers confirm destructive actions
//! first ([`PowerAction::needs_confirm`]). Restart / shut down use `InitiateShutdownW` with a planned
//! reason so apps get the normal close sequence (never forced).

use aether_types::{BatteryState, PowerAction, PowerCaps};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Power::{GetPwrCapabilities, SetSuspendState, SYSTEM_POWER_CAPABILITIES};
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, InitiateShutdownW, LockWorkStation, EWX_LOGOFF, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_OTHER, SHUTDOWN_POWEROFF, SHUTDOWN_RESTART,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Optional actions this machine supports (`GetPwrCapabilities`).
pub fn caps() -> PowerCaps {
    capabilities()
}

/// `GetPwrCapabilities`: sleep needs any of S1-S3, hibernate needs S4 plus a hiberfile.
pub fn capabilities() -> PowerCaps {
    let mut c = SYSTEM_POWER_CAPABILITIES::default();
    // SAFETY: out-pointer to a properly sized struct.
    if !unsafe { GetPwrCapabilities(&mut c) } {
        return PowerCaps::default();
    }
    PowerCaps {
        sleep: c.SystemS1 || c.SystemS2 || c.SystemS3 || c.AoAc,
        hibernate: c.SystemS4 && c.HiberFilePresent,
    }
}

/// Runs `action`. Callers confirm destructive actions first ([`PowerAction::needs_confirm`]).
pub fn execute(action: PowerAction) -> Result<(), String> {
    match action {
        PowerAction::Lock => lock(),
        PowerAction::Sleep => sleep(),
        PowerAction::Hibernate => hibernate(),
        PowerAction::SignOut => sign_out(),
        PowerAction::Restart => restart(),
        PowerAction::Shutdown => shut_down(),
    }
}

pub fn lock() -> Result<(), String> {
    // SAFETY: no arguments; asynchronous request to the session manager.
    unsafe { LockWorkStation() }.map_err(|_| "Couldn't lock this PC".to_string())
}

pub fn sleep() -> Result<(), String> {
    if !capabilities().sleep {
        return Err("Sleep isn't supported on this PC".into());
    }
    enable_shutdown_privilege();
    // SAFETY: plain call; FALSE/FALSE/FALSE = sleep, wake events allowed.
    unsafe { SetSuspendState(false, false, false) }
        .then_some(())
        .ok_or_else(|| "Windows refused to sleep".to_string())
}

pub fn hibernate() -> Result<(), String> {
    if !capabilities().hibernate {
        return Err("Hibernate is turned off on this PC".into());
    }
    enable_shutdown_privilege();
    // SAFETY: plain call; TRUE = hibernate.
    unsafe { SetSuspendState(true, false, false) }
        .then_some(())
        .ok_or_else(|| "Windows refused to hibernate".to_string())
}

pub fn sign_out() -> Result<(), String> {
    // SAFETY: plain call; apps get the normal close sequence (no EWX_FORCE).
    unsafe { ExitWindowsEx(EWX_LOGOFF, SHTDN_REASON_FLAG_PLANNED | SHTDN_REASON_MAJOR_OTHER) }
        .map_err(|_| "Couldn't sign out".to_string())
}

pub fn restart() -> Result<(), String> {
    initiate(SHUTDOWN_RESTART, "restart")
}

pub fn shut_down() -> Result<(), String> {
    initiate(SHUTDOWN_POWEROFF, "shut down")
}

fn initiate(flags: windows::Win32::System::Shutdown::SHUTDOWN_FLAGS, verb: &str) -> Result<(), String> {
    enable_shutdown_privilege();
    // SAFETY: local machine (null name), no message, zero grace period, planned reason.
    let rc = unsafe {
        InitiateShutdownW(None, None, 0, flags, SHTDN_REASON_FLAG_PLANNED | SHTDN_REASON_MAJOR_OTHER)
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("Windows refused to {verb} (error {rc})"))
    }
}

/// Enables `SeShutdownPrivilege` on our token (present but disabled for standard users).
fn enable_shutdown_privilege() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: token handle is closed below; TOKEN_PRIVILEGES has exactly one entry.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut luid = LUID::default();
        let ok = LookupPrivilegeValueW(None, w!("SeShutdownPrivilege"), &mut luid).is_ok() && {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None).is_ok()
        };
        let _ = CloseHandle(token);
        ok
    }
}

/// Battery charge, `None` on desktops without a system battery.
pub fn battery() -> Option<BatteryState> {
    crate::notify_state::battery()
}

/// Sentence-case menu label.
pub const fn label(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => "Lock",
        PowerAction::Sleep => "Sleep",
        PowerAction::Hibernate => "Hibernate",
        PowerAction::SignOut => "Sign out",
        PowerAction::Restart => "Restart",
        PowerAction::Shutdown => "Shut down",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Never call `execute` here: every action is real.
    #[test]
    fn labels_and_caps_are_side_effect_free() {
        assert_eq!(label(PowerAction::Shutdown), "Shut down");
        assert_eq!(label(PowerAction::SignOut), "Sign out");
        let c = caps();
        assert_eq!(c, capabilities());
        assert!(PowerAction::Restart.needs_confirm() && !PowerAction::Lock.needs_confirm());
    }
}
