//! Mouse, theme and display-refresh controls backed by documented Win32 settings APIs.

use std::ffi::c_void;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_GLOBAL, CDS_TEST,
    CDS_TYPE, CDS_UPDATEREGISTRY, DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_PRIMARY_DEVICE,
    DISP_CHANGE, DISP_CHANGE_BADDUALVIEW, DISP_CHANGE_BADFLAGS, DISP_CHANGE_BADMODE,
    DISP_CHANGE_BADPARAM, DISP_CHANGE_FAILED, DISP_CHANGE_NOTUPDATED, DISP_CHANGE_RESTART,
    DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
    ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
};
use windows::Win32::System::Registry::{
    RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, SystemParametersInfoW, HWND_BROADCAST, SMTO_ABORTIFHUNG, SPIF_SENDCHANGE,
    SPIF_UPDATEINIFILE, SPI_GETMOUSE, SPI_GETMOUSESPEED, SPI_GETWHEELSCROLLLINES, SPI_SETMOUSE,
    SPI_SETMOUSESPEED, SPI_SETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_ACTION,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_SETTINGCHANGE,
};

/// Wheel setting meaning "scroll one page per notch".
pub const WHEEL_PAGESCROLL: u32 = u32::MAX;

const DEFAULT_WHEEL_LINES: u32 = 3;
const DEFAULT_MOUSE_SPEED: u32 = 10;
/// Per-window limit for the theme broadcast.
const BROADCAST_TIMEOUT_MS: u32 = 100;
const PERSONALIZE: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");

// ---- Mouse ---------------------------------------------------------------------------------

/// Reads an SPI value into `out`; leaves it untouched on failure.
fn spi_get<T>(action: SYSTEM_PARAMETERS_INFO_ACTION, out: &mut T) -> bool {
    // SAFETY: callers pass the exact type documented for `action`.
    unsafe {
        SystemParametersInfoW(
            action,
            0,
            Some(out as *mut T as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    }
}

fn spi_set(
    action: SYSTEM_PARAMETERS_INFO_ACTION,
    param: u32,
    pv: Option<*mut c_void>,
    what: &str,
) -> Result<(), String> {
    // SAFETY: callers pass the `param`/`pv` encoding documented for `action`.
    unsafe { SystemParametersInfoW(action, param, pv, SPIF_UPDATEINIFILE | SPIF_SENDCHANGE) }
        .map_err(|e| format!("set {what}: {e}"))
}

fn validate_wheel_lines(lines: u32) -> Result<u32, String> {
    if lines == WHEEL_PAGESCROLL || (1..=100).contains(&lines) {
        Ok(lines)
    } else {
        Err(format!("wheel scroll lines must be 1..=100 or page scroll, got {lines}"))
    }
}

fn validate_mouse_speed(speed: u32) -> Result<u32, String> {
    if (1..=20).contains(&speed) {
        Ok(speed)
    } else {
        Err(format!("mouse speed must be 1..=20, got {speed}"))
    }
}

/// `[threshold1, threshold2, acceleration]` as written by the Windows mouse control panel.
fn mouse_params(enhance: bool) -> [i32; 3] {
    if enhance { [6, 10, 1] } else { [0, 0, 0] }
}

/// Lines scrolled per wheel notch, or [`WHEEL_PAGESCROLL`].
pub fn get_wheel_scroll_lines() -> u32 {
    let mut lines = DEFAULT_WHEEL_LINES;
    spi_get(SPI_GETWHEELSCROLLLINES, &mut lines);
    lines
}

/// Sets lines per wheel notch (`1..=100`, or [`WHEEL_PAGESCROLL`]).
pub fn set_wheel_scroll_lines(lines: u32) -> Result<(), String> {
    let lines = validate_wheel_lines(lines)?;
    spi_set(SPI_SETWHEELSCROLLLINES, lines, None, "wheel scroll lines")
}

/// Pointer speed, `1..=20` (Windows default 10).
pub fn get_mouse_speed() -> u32 {
    let mut speed = DEFAULT_MOUSE_SPEED;
    spi_get(SPI_GETMOUSESPEED, &mut speed);
    speed.clamp(1, 20)
}

/// Sets pointer speed; rejects values outside `1..=20`.
pub fn set_mouse_speed(speed: u32) -> Result<(), String> {
    let speed = validate_mouse_speed(speed)?;
    // SPI_SETMOUSESPEED takes the value itself in pvParam, not a pointer to it.
    spi_set(SPI_SETMOUSESPEED, 0, Some(speed as usize as *mut c_void), "mouse speed")
}

/// Whether "Enhance pointer precision" (mouse acceleration) is on.
pub fn get_enhance_pointer_precision() -> bool {
    let mut params = [0i32; 3];
    spi_get(SPI_GETMOUSE, &mut params) && params[2] != 0
}

/// Turns "Enhance pointer precision" on or off.
pub fn set_enhance_pointer_precision(enabled: bool) -> Result<(), String> {
    let mut params = mouse_params(enabled);
    spi_set(SPI_SETMOUSE, 0, Some(params.as_mut_ptr().cast()), "pointer precision")
}

// ---- Theme ---------------------------------------------------------------------------------

/// Whether Windows apps use dark mode. A missing value means light, the Windows default.
pub fn is_windows_dark_mode() -> bool {
    let mut light = 1u32;
    let mut size = 4u32;
    // SAFETY: the buffer is a u32 with a matching size, and the type is restricted to DWORD.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PERSONALIZE,
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut light as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    r == ERROR_SUCCESS && light == 0
}

/// Sets app and system theme, then notifies running windows.
///
/// The broadcast can block for up to [`BROADCAST_TIMEOUT_MS`] per window; call off the UI thread.
pub fn set_windows_dark_mode(dark: bool) -> Result<(), String> {
    let light = u32::from(!dark);
    let write = |value: PCWSTR, name: &str| {
        // SAFETY: writes a 4-byte DWORD from a live local.
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PERSONALIZE,
                value,
                REG_DWORD.0,
                Some(&light as *const u32 as *const c_void),
                4,
            )
        };
        if r == ERROR_SUCCESS { Ok(()) } else { Err(format!("set {name}: {r:?}")) }
    };
    let apps = write(w!("AppsUseLightTheme"), "AppsUseLightTheme");
    let system = write(w!("SystemUsesLightTheme"), "SystemUsesLightTheme");
    // Notify even after a partial failure so windows match whatever was written.
    // SAFETY: the string is static and outlives the synchronous call.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("ImmersiveColorSet").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            BROADCAST_TIMEOUT_MS,
            None,
        );
    }
    apps.and(system)
}

// ---- Display refresh -----------------------------------------------------------------------

/// One display mode of one adapter output (`\\.\DISPLAYn`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayModeInfo {
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

/// NUL-terminated device name; `None` selects the primary display (NULL).
struct DeviceName(Option<Vec<u16>>);

impl DeviceName {
    fn new(device: Option<&str>) -> Self {
        Self(device.map(|d| d.encode_utf16().chain(std::iter::once(0)).collect()))
    }

    fn pcwstr(&self) -> PCWSTR {
        self.0.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()))
    }
}

fn enum_mode(device: &DeviceName, index: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: `device` is NULL or NUL-terminated and `dm` has dmSize set with no driver extra.
    unsafe { EnumDisplaySettingsW(device.pcwstr(), index, &mut dm) }.as_bool().then_some(dm)
}

/// Every mode the driver reports for the display.
fn all_modes(device: &DeviceName) -> Vec<DEVMODEW> {
    (0u32..).map_while(|i| enum_mode(device, ENUM_DISPLAY_SETTINGS_MODE(i))).collect()
}

/// `\\.\DISPLAYn` name of the primary display.
fn primary_device_name() -> Option<String> {
    (0u32..)
        .map_while(|i| {
            let mut dd =
                DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            // SAFETY: `dd.cb` is set and the struct outlives the call.
            unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool().then_some(dd)
        })
        .find(|dd| dd.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE))
        .map(|dd| {
            let len = dd.DeviceName.iter().position(|&c| c == 0).unwrap_or(dd.DeviceName.len());
            String::from_utf16_lossy(&dd.DeviceName[..len])
        })
}

/// Sorted unique rates available at `current`'s resolution and colour depth. Rates 0 and 1 are
/// the driver's "hardware default" placeholders, not real frequencies.
fn rates_matching(current: &DEVMODEW, modes: &[DEVMODEW]) -> Vec<u32> {
    let mut rates: Vec<u32> = modes
        .iter()
        .filter(|m| {
            m.dmPelsWidth == current.dmPelsWidth
                && m.dmPelsHeight == current.dmPelsHeight
                && m.dmBitsPerPel == current.dmBitsPerPel
                && m.dmDisplayFrequency > 1
        })
        .map(|m| m.dmDisplayFrequency)
        .collect();
    rates.sort_unstable();
    rates.dedup();
    rates
}

/// Active mode of `device` (`None` = primary display).
pub fn current_display_mode(device: Option<&str>) -> Option<DisplayModeInfo> {
    let dm = enum_mode(&DeviceName::new(device), ENUM_CURRENT_SETTINGS)?;
    Some(DisplayModeInfo {
        device_name: device.map(str::to_string).or_else(primary_device_name).unwrap_or_default(),
        width: dm.dmPelsWidth,
        height: dm.dmPelsHeight,
        refresh_hz: dm.dmDisplayFrequency,
    })
}

/// Refresh rates available at the current resolution, ascending (`None` = primary display).
pub fn list_refresh_rates(device: Option<&str>) -> Vec<u32> {
    let device = DeviceName::new(device);
    enum_mode(&device, ENUM_CURRENT_SETTINGS)
        .map(|current| rates_matching(&current, &all_modes(&device)))
        .unwrap_or_default()
}

/// Active refresh rate, or 0 when the display is unknown (`None` = primary display).
pub fn current_refresh_hz(device: Option<&str>) -> u32 {
    enum_mode(&DeviceName::new(device), ENUM_CURRENT_SETTINGS).map_or(0, |m| m.dmDisplayFrequency)
}

fn disp_change_result(code: DISP_CHANGE) -> Result<(), String> {
    let reason = match code {
        DISP_CHANGE_SUCCESSFUL => return Ok(()),
        DISP_CHANGE_RESTART => "a restart is required",
        DISP_CHANGE_BADMODE => "mode not supported",
        DISP_CHANGE_BADPARAM => "invalid parameter",
        DISP_CHANGE_BADFLAGS => "invalid flags",
        DISP_CHANGE_BADDUALVIEW => "system is DualView capable",
        DISP_CHANGE_FAILED => "display driver rejected the mode",
        DISP_CHANGE_NOTUPDATED => "could not write the registry",
        other => return Err(format!("display change failed ({})", other.0)),
    };
    Err(format!("display change failed: {reason}"))
}

fn change_mode(device: &DeviceName, dm: &DEVMODEW, flags: CDS_TYPE) -> Result<(), String> {
    // SAFETY: `device` is NULL or NUL-terminated and `dm` is a fully initialised DEVMODEW.
    disp_change_result(unsafe {
        ChangeDisplaySettingsExW(device.pcwstr(), Some(dm), None, flags, None)
    })
}

/// Switches to `hz` at the current resolution and returns the resulting rate.
///
/// The rate must be one the driver lists and must pass `CDS_TEST` before anything is committed,
/// so unsupported requests leave the display untouched.
pub fn set_display_refresh(device: Option<&str>, hz: u32) -> Result<u32, String> {
    let name = DeviceName::new(device);
    let mut dm = enum_mode(&name, ENUM_CURRENT_SETTINGS).ok_or("display not found")?;
    if dm.dmDisplayFrequency == hz {
        return Ok(hz);
    }
    let rates = rates_matching(&dm, &all_modes(&name));
    if !rates.contains(&hz) {
        return Err(format!("{hz} Hz is not supported at this resolution (available: {rates:?})"));
    }
    dm.dmDisplayFrequency = hz;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
    change_mode(&name, &dm, CDS_TEST)?;
    change_mode(&name, &dm, CDS_UPDATEREGISTRY | CDS_GLOBAL)?;
    Ok(current_refresh_hz(device))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: u32, h: u32, bpp: u32, hz: u32) -> DEVMODEW {
        DEVMODEW {
            dmPelsWidth: w,
            dmPelsHeight: h,
            dmBitsPerPel: bpp,
            dmDisplayFrequency: hz,
            ..Default::default()
        }
    }

    #[test]
    fn wheel_lines_accept_range_and_page_scroll() {
        for ok in [1, 3, 100, WHEEL_PAGESCROLL] {
            assert_eq!(validate_wheel_lines(ok), Ok(ok));
        }
        for bad in [0, 101, u32::MAX - 1] {
            assert!(validate_wheel_lines(bad).is_err());
        }
    }

    #[test]
    fn mouse_speed_is_range_checked() {
        assert_eq!(validate_mouse_speed(1), Ok(1));
        assert_eq!(validate_mouse_speed(20), Ok(20));
        assert!(validate_mouse_speed(0).is_err());
        assert!(validate_mouse_speed(21).is_err());
    }

    #[test]
    fn pointer_precision_params() {
        assert_eq!(mouse_params(true), [6, 10, 1]);
        assert_eq!(mouse_params(false), [0, 0, 0]);
    }

    #[test]
    fn rates_filter_sort_and_dedup() {
        let modes = [
            mode(2560, 1440, 32, 144),
            mode(2560, 1440, 32, 60),
            mode(2560, 1440, 32, 144),
            mode(2560, 1440, 32, 1),
            mode(2560, 1440, 16, 75),
            mode(1920, 1080, 32, 240),
        ];
        assert_eq!(rates_matching(&modes[0], &modes), vec![60, 144]);
        assert!(rates_matching(&mode(800, 600, 32, 60), &modes).is_empty());
    }

    #[test]
    fn disp_change_codes_map_to_results() {
        assert!(disp_change_result(DISP_CHANGE_SUCCESSFUL).is_ok());
        assert!(disp_change_result(DISP_CHANGE_BADMODE).unwrap_err().contains("not supported"));
        assert!(disp_change_result(DISP_CHANGE_RESTART).unwrap_err().contains("restart"));
        assert!(disp_change_result(DISP_CHANGE(-99)).unwrap_err().contains("-99"));
    }

    #[test]
    fn read_only_queries_are_sane() {
        assert!((1..=20).contains(&get_mouse_speed()));
        let _ = get_wheel_scroll_lines();
        let _ = get_enhance_pointer_precision();
        let _ = is_windows_dark_mode();
        if let Some(m) = current_display_mode(None) {
            assert!(m.width > 0 && m.height > 0);
            assert_eq!(m.refresh_hz, current_refresh_hz(None));
        }
        let rates = list_refresh_rates(None);
        assert!(rates.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn unknown_display_reads_as_empty() {
        let bogus = Some(r"\\.\DISPLAY_DOES_NOT_EXIST");
        assert!(list_refresh_rates(bogus).is_empty());
        assert_eq!(current_refresh_hz(bogus), 0);
        assert!(current_display_mode(bogus).is_none());
    }

    #[test]
    #[ignore = "rewrites live mouse settings (with their current values)"]
    fn mouse_settings_round_trip() {
        let (lines, speed, epp) =
            (get_wheel_scroll_lines(), get_mouse_speed(), get_enhance_pointer_precision());
        set_wheel_scroll_lines(lines).unwrap();
        set_mouse_speed(speed).unwrap();
        set_enhance_pointer_precision(epp).unwrap();
        assert_eq!(get_wheel_scroll_lines(), lines);
        assert_eq!(get_mouse_speed(), speed);
        assert_eq!(get_enhance_pointer_precision(), epp);
    }

    #[test]
    #[ignore = "rewrites the live Windows theme (with its current value)"]
    fn dark_mode_round_trip() {
        let dark = is_windows_dark_mode();
        set_windows_dark_mode(dark).unwrap();
        assert_eq!(is_windows_dark_mode(), dark);
    }

    #[test]
    #[ignore = "calls the live display setter (expected to be rejected)"]
    fn unsupported_refresh_leaves_display_alone() {
        let before = current_refresh_hz(None);
        assert!(set_display_refresh(None, 9999).is_err());
        assert_eq!(current_refresh_hz(None), before);
    }
}
