//! Windows notification quiet state (`SHQueryUserNotificationState`) and battery
//! (`GetSystemPowerStatus`). Read-only: Focus Assist is never toggled from here.

use aether_types::{BatteryState, WindowsQuiet};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::Shell::SHQueryUserNotificationState;

/// Current Windows quiet state.
pub fn windows_quiet() -> WindowsQuiet {
    // SAFETY: plain query; failure reads as "not quiet".
    match unsafe { SHQueryUserNotificationState() } {
        Ok(q) => decode(q.0),
        Err(_) => WindowsQuiet::Off,
    }
}

/// Maps a `QUERY_USER_NOTIFICATION_STATE` value (`QUNS_*`).
pub const fn decode(quns: i32) -> WindowsQuiet {
    match quns {
        2 => WindowsQuiet::Busy,
        3 => WindowsQuiet::D3dFullscreen,
        4 => WindowsQuiet::Presentation,
        6 => WindowsQuiet::QuietTime,
        _ => WindowsQuiet::Off,
    }
}

/// `BatteryFlag` bits.
const BATTERY_CHARGING: u8 = 8;
const BATTERY_NONE: u8 = 128;
const BATTERY_UNKNOWN: u8 = 255;

/// Battery charge, `None` on desktops (no system battery) or when Windows can't tell.
pub fn battery() -> Option<BatteryState> {
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: out-pointer to a properly sized struct.
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    decode_battery(s.ACLineStatus, s.BatteryFlag, s.BatteryLifePercent)
}

/// Whether Windows' battery saver is on: decorative motion should rest.
pub fn battery_saver() -> bool {
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: out-pointer to a properly sized struct.
    unsafe { GetSystemPowerStatus(&mut s) }.is_ok() && s.SystemStatusFlag == 1
}

/// Pure mapping of `SYSTEM_POWER_STATUS` fields.
pub const fn decode_battery(ac_line: u8, flag: u8, pct: u8) -> Option<BatteryState> {
    if flag == BATTERY_UNKNOWN || flag & BATTERY_NONE != 0 || pct > 100 {
        return None;
    }
    Some(BatteryState { pct, charging: flag & BATTERY_CHARGING != 0, plugged: ac_line == 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_quns_values() {
        assert_eq!(decode(1), WindowsQuiet::Off);
        assert_eq!(decode(5), WindowsQuiet::Off);
        assert_eq!(decode(3), WindowsQuiet::D3dFullscreen);
        assert_eq!(decode(6), WindowsQuiet::QuietTime);
        let _ = windows_quiet();
    }

    #[test]
    fn desktops_report_no_battery() {
        assert_eq!(decode_battery(1, 128, 255), None);
        assert_eq!(decode_battery(1, 255, 50), None);
        assert_eq!(decode_battery(0, 1, 255), None);
        assert_eq!(decode_battery(1, 8 | 1, 80), Some(BatteryState { pct: 80, charging: true, plugged: true }));
        assert_eq!(decode_battery(0, 2, 12), Some(BatteryState { pct: 12, charging: false, plugged: false }));
        let _ = battery();
    }
}
