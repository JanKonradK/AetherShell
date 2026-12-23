//! Lock / sleep / hibernate / sign-out / restart / shutdown and battery state.
//!
//! Every action is explicit: nothing here runs on a timer, and callers confirm destructive actions
//! first ([`PowerAction::needs_confirm`]). Restart / shut down use `InitiateShutdownW` with a planned
//! reason so apps get the normal close sequence (never forced).

use aether_types::{BatteryState, Guid128, PowerAction, PowerCaps, PowerMode, PowerPlan};
use windows::core::{s, w, GUID};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL, HMODULE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Power::{
    GetPwrCapabilities, PowerEnumerate, PowerGetActiveScheme, PowerReadFriendlyName, PowerSetActiveScheme,
    SetSuspendState, ACCESS_SCHEME, SYSTEM_POWER_CAPABILITIES,
};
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

// ---------------------------------------------------------------------------------------------
// Power plans (schemes) and the Windows 11 power mode overlay

/// Per-plan inactivity timeouts, in seconds. Zero means never.
#[derive(Clone, Copy, Debug)]
pub struct IdleTimer {
    pub sleep: bool,
    pub battery: bool,
}

impl IdleTimer {
    fn keys(self) -> (GUID, GUID) {
        use windows::Win32::System::SystemServices::*;
        if self.sleep {
            (GUID_SLEEP_SUBGROUP, GUID_STANDBY_TIMEOUT)
        } else {
            (GUID_VIDEO_SUBGROUP, GUID_VIDEO_POWERDOWN_TIMEOUT)
        }
    }

    pub fn seconds(self, plan: Guid128) -> Option<u32> {
        use windows::Win32::System::Power::{PowerReadACValueIndex, PowerReadDCValueIndex};
        let scheme = GUID::from_u128(plan.0);
        let (group, key) = self.keys();
        let mut seconds = 0;
        // SAFETY: all GUIDs and the output live through the synchronous query.
        let rc = unsafe {
            if self.battery {
                PowerReadDCValueIndex(None, Some(&scheme), Some(&group), Some(&key), &mut seconds)
            } else {
                PowerReadACValueIndex(None, Some(&scheme), Some(&group), Some(&key), &mut seconds).0
            }
        };
        (rc == ERROR_SUCCESS.0).then_some(seconds)
    }

    fn write(self, plan: Guid128, seconds: u32) -> bool {
        use windows::Win32::System::Power::{PowerWriteACValueIndex, PowerWriteDCValueIndex};
        let scheme = GUID::from_u128(plan.0);
        let (group, key) = self.keys();
        // SAFETY: typed power setting GUIDs and the caller's plan stay live through the call.
        unsafe {
            if self.battery {
                PowerWriteDCValueIndex(None, &scheme, Some(&group), Some(&key), seconds) == ERROR_SUCCESS.0
            } else {
                PowerWriteACValueIndex(None, &scheme, Some(&group), Some(&key), seconds) == ERROR_SUCCESS
            }
        }
    }

    pub fn set(self, plan: Guid128, minutes: u32) -> Result<(), String> {
        let old = self.seconds(plan).ok_or("Power timer unavailable")?;
        if minutes > 1440 || active_scheme() != Some(plan) {
            return Err("Power plan changed. Reopen Power & sleep.".into());
        }
        let seconds = minutes * 60;
        if old == seconds { return Ok(()); }
        if !self.write(plan, seconds) { return Err("Windows refused the timer change".into()); }
        if active_scheme() != Some(plan) || set_plan(plan).is_err() || self.seconds(plan) != Some(seconds) {
            if self.write(plan, old) && active_scheme() == Some(plan) { let _ = set_plan(plan); }
            return Err("Could not apply the timer. Check your power plan.".into());
        }
        Ok(())
    }
}

/// Every power scheme (`PowerEnumerate(ACCESS_SCHEME)`) with its friendly name; the active one is
/// flagged. Empty when powrprof refuses.
pub fn plans() -> Vec<PowerPlan> {
    let active = active_scheme();
    let mut out = Vec::new();
    for index in 0..64u32 {
        let mut guid = GUID::zeroed();
        let mut size = std::mem::size_of::<GUID>() as u32;
        // SAFETY: `guid` provides `size` writable bytes.
        let rc = unsafe {
            PowerEnumerate(None, None, None, ACCESS_SCHEME, index, Some(std::ptr::from_mut(&mut guid).cast()), &mut size)
        };
        if rc != ERROR_SUCCESS {
            break;
        }
        let g = Guid128(guid.to_u128());
        let name = scheme_name(&guid).unwrap_or_else(|| g.to_string());
        out.push(PowerPlan { guid: g, name: name.into(), active: active == Some(g) });
    }
    sort_plans(&mut out);
    out
}

/// Built-in schemes first in their Windows order, then custom ones by name.
fn sort_plans(plans: &mut [PowerPlan]) {
    const ORDER: [u128; 4] = [
        0x381b4222_f694_41f0_9685_ff5bb260df2e, // Balanced
        0xa1841308_3541_4fab_bc81_f71556f20b4a, // Power saver
        0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c, // High performance
        0xe9a42b02_d5df_448d_aa00_03f14749eb61, // Ultimate performance
    ];
    let rank = |p: &PowerPlan| ORDER.iter().position(|g| *g == p.guid.0).unwrap_or(ORDER.len());
    plans.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
}

/// Makes `guid` the active power scheme.
pub fn set_plan(guid: Guid128) -> Result<(), String> {
    let g = GUID::from_u128(guid.0);
    // SAFETY: plain call with a valid GUID pointer.
    let rc = unsafe { PowerSetActiveScheme(None, Some(&g)) };
    crate::gaming::invalidate_power_plan_cache();
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("Windows refused to switch the power plan (error {})", rc.0))
    }
}

pub fn active_scheme() -> Option<Guid128> {
    // SAFETY: the GUID is LocalAlloc'd by the API and freed here.
    unsafe {
        let mut p: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut p) != ERROR_SUCCESS || p.is_null() {
            return None;
        }
        let g = Guid128((*p).to_u128());
        let _ = LocalFree(Some(HLOCAL(p.cast())));
        Some(g)
    }
}

fn scheme_name(guid: &GUID) -> Option<String> {
    // SAFETY: size query, then a buffer of that size.
    unsafe {
        let mut size = 0u32;
        if PowerReadFriendlyName(None, Some(guid), None, None, None, &mut size) != ERROR_SUCCESS || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        if PowerReadFriendlyName(None, Some(guid), None, None, Some(buf.as_mut_ptr().cast()), &mut size) != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Power mode overlay GUIDs (Settings ▸ Power ▸ Power mode).
const OVERLAY_BEST_EFFICIENCY: u128 = 0x961cc777_2547_4f9d_8174_7d86181b8a7a;
const OVERLAY_BALANCED: u128 = 0;
/// "Better performance" on older builds; shown as Balanced.
const OVERLAY_BETTER_PERFORMANCE: u128 = 0x3af9b8d9_7c97_431d_ad78_34a8bfea439f;
const OVERLAY_BEST_PERFORMANCE: u128 = 0xded574b5_45a0_4f42_8737_46345c09c238;

/// Overlay GUID -> mode. Unknown overlays read as `None`.
pub fn mode_from_overlay(g: u128) -> Option<PowerMode> {
    match g {
        OVERLAY_BEST_EFFICIENCY => Some(PowerMode::BestEfficiency),
        OVERLAY_BALANCED | OVERLAY_BETTER_PERFORMANCE => Some(PowerMode::Balanced),
        OVERLAY_BEST_PERFORMANCE => Some(PowerMode::BestPerformance),
        _ => None,
    }
}

/// Mode -> overlay GUID written by [`set_power_mode`].
pub const fn overlay_for(mode: PowerMode) -> u128 {
    match mode {
        PowerMode::BestEfficiency => OVERLAY_BEST_EFFICIENCY,
        PowerMode::Balanced => OVERLAY_BALANCED,
        PowerMode::BestPerformance => OVERLAY_BEST_PERFORMANCE,
    }
}

type GetOverlayFn = unsafe extern "system" fn(*mut GUID) -> u32;
type SetOverlayFn = unsafe extern "system" fn(GUID) -> u32;

/// The undocumented powrprof overlay exports, resolved once with `GetProcAddress`.
struct Overlay {
    get: Option<GetOverlayFn>,
    set: Option<SetOverlayFn>,
}

fn overlay() -> &'static Overlay {
    static O: std::sync::OnceLock<Overlay> = std::sync::OnceLock::new();
    O.get_or_init(|| {
        // SAFETY: System32-only load; the module stays loaded for the process lifetime (powrprof is
        // already a static import). Transmutes match the documented-by-observation signatures.
        unsafe {
            let Ok(module): Result<HMODULE, _> = LoadLibraryExW(w!("powrprof.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            else {
                return Overlay { get: None, set: None };
            };
            let get = GetProcAddress(module, s!("PowerGetEffectiveOverlayScheme"))
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, GetOverlayFn>(f));
            let set = GetProcAddress(module, s!("PowerSetActiveOverlayScheme"))
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, SetOverlayFn>(f));
            Overlay { get, set }
        }
    })
}

/// The current power mode, or `None` when this build has no overlay API (hide the row).
pub fn power_mode() -> Option<PowerMode> {
    let get = overlay().get?;
    let mut g = GUID::zeroed();
    // SAFETY: out-pointer to a GUID.
    let rc = unsafe { get(&mut g) };
    if rc != 0 {
        return None;
    }
    mode_from_overlay(g.to_u128())
}

/// Sets the power mode overlay. Errors (without side effects) when the API is missing.
pub fn set_power_mode(mode: PowerMode) -> Result<(), String> {
    let set = overlay().set.ok_or_else(|| "Power mode isn't supported on this PC".to_string())?;
    // SAFETY: the GUID is passed by value as the export expects.
    let rc = unsafe { set(GUID::from_u128(overlay_for(mode))) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("Windows refused to change the power mode (error {rc})"))
    }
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

    #[test]
    fn overlay_mapping_round_trips() {
        for m in [PowerMode::BestEfficiency, PowerMode::Balanced, PowerMode::BestPerformance] {
            assert_eq!(mode_from_overlay(overlay_for(m)), Some(m));
        }
        assert_eq!(mode_from_overlay(OVERLAY_BETTER_PERFORMANCE), Some(PowerMode::Balanced));
        assert_eq!(mode_from_overlay(0x1234), None);
    }

    #[test]
    fn plans_sort_builtins_first() {
        let p = |g: u128, n: &str| PowerPlan { guid: Guid128(g), name: n.into(), active: false };
        let mut v = vec![
            p(0x1, "zeta custom"),
            p(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c, "High performance"),
            p(0x2, "Alpha custom"),
            p(0x381b4222_f694_41f0_9685_ff5bb260df2e, "Balanced"),
        ];
        sort_plans(&mut v);
        let names: Vec<&str> = v.iter().map(|p| &*p.name).collect();
        assert_eq!(names, ["Balanced", "High performance", "Alpha custom", "zeta custom"]);
    }

    // Read-only: never switches plans or modes.
    #[test]
    fn live_plan_reads_are_side_effect_free() {
        let plans = plans();
        assert!(plans.iter().filter(|p| p.active).count() <= 1);
        let _ = power_mode();
    }
}
