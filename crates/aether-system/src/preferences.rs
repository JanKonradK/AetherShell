//! Key/value backend for Windows mouse, keyboard, accessibility and personalization settings.
//!
//! Every key maps to a documented API (`SystemParametersInfoW`, `GetSystemMetrics`,
//! `IDesktopWallpaper`). Reads never write anything. Writes validate first, then persist the
//! value per user (`SPIF_UPDATEINIFILE | SPIF_SENDCHANGE`); invalid input never reaches Windows.

use std::ffi::c_void;

use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SystemParametersInfoW, SM_SWAPBUTTON, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
    SPI_GETCLIENTAREAANIMATION, SPI_GETKEYBOARDDELAY, SPI_GETKEYBOARDSPEED, SPI_GETMOUSETRAILS,
    SPI_SETCLIENTAREAANIMATION, SPI_SETKEYBOARDDELAY, SPI_SETKEYBOARDSPEED,
    SPI_SETMOUSEBUTTONSWAP, SPI_SETMOUSETRAILS, SYSTEM_PARAMETERS_INFO_ACTION,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::input_spi;
use crate::wallpaper::{self, WallpaperFit};

/// Supported keys with their inclusive valid range.
pub const KEYS: [(&str, i32, i32); 10] = [
    ("mouse_precision", 0, 1),
    ("dark_mode", 0, 1),
    ("mouse_speed", 1, 20),
    ("mouse_swap", 0, 1),
    ("wheel_lines", 1, 20),
    ("keyboard_speed", 0, 31),
    ("keyboard_delay", 0, 3),
    ("animations", 0, 1),
    // 0 = off; Windows treats 1 as off too, 2..=7 is the trail length.
    ("pointer_trails", 0, 7),
    // Index into `WallpaperFit::ALL`: Fill, Fit, Stretch, Tile, Center, Span.
    ("wallpaper_style", 0, (WallpaperFit::ALL.len() - 1) as i32),
];

/// Inclusive range for `key`, or `None` when the key is unknown.
pub fn range(key: &str) -> Option<(i32, i32)> {
    KEYS.iter().find(|(k, _, _)| *k == key).map(|&(_, lo, hi)| (lo, hi))
}

/// Returns `value` when `key` is known and `value` lies in its range.
fn validate(key: &str, value: i32) -> Option<i32> {
    let (lo, hi) = range(key)?;
    (lo..=hi).contains(&value).then_some(value)
}

fn spi_get_u32(action: SYSTEM_PARAMETERS_INFO_ACTION) -> Option<u32> {
    let mut out = 0u32;
    // SAFETY: every caller's action documents a UINT/BOOL (4-byte) output in pvParam.
    unsafe {
        SystemParametersInfoW(
            action,
            0,
            Some(&mut out as *mut u32 as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()?;
    Some(out)
}

fn spi_set(action: SYSTEM_PARAMETERS_INFO_ACTION, param: u32, pv: Option<*mut c_void>) -> bool {
    // SAFETY: callers pass the uiParam/pvParam encoding documented for `action`.
    unsafe { SystemParametersInfoW(action, param, pv, SPIF_UPDATEINIFILE | SPIF_SENDCHANGE) }.is_ok()
}

/// Maps a raw `SPI_GETMOUSETRAILS` value to the `0..=7` scale (`0`/`1` mean off).
fn trails_from_raw(raw: u32) -> i32 {
    if raw <= 1 { 0 } else { raw.min(7) as i32 }
}

fn style_from_fit(fit: WallpaperFit) -> i32 {
    WallpaperFit::ALL.iter().position(|f| *f == fit).unwrap_or(0) as i32
}

/// Current value of `key`, or `None` for an unknown key, a failed query or a value outside
/// the key's range (for example wheel "one screen per notch"). Never writes.
pub fn read(key: &str) -> Option<i32> {
    let value = match key {
        "mouse_precision" => i32::from(input_spi::get_enhance_pointer_precision()),
        "dark_mode" => i32::from(input_spi::is_windows_dark_mode()),
        "mouse_speed" => input_spi::get_mouse_speed() as i32,
        // SAFETY: GetSystemMetrics has no preconditions.
        "mouse_swap" => i32::from(unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0),
        "wheel_lines" => i32::try_from(input_spi::get_wheel_scroll_lines()).ok()?,
        "keyboard_speed" => spi_get_u32(SPI_GETKEYBOARDSPEED)? as i32,
        "keyboard_delay" => spi_get_u32(SPI_GETKEYBOARDDELAY)? as i32,
        "animations" => i32::from(spi_get_u32(SPI_GETCLIENTAREAANIMATION)? != 0),
        "pointer_trails" => trails_from_raw(spi_get_u32(SPI_GETMOUSETRAILS)?),
        "wallpaper_style" => style_from_fit(wallpaper::get().ok()?.fit),
        _ => return None,
    };
    validate(key, value)
}

/// Validates and persists `value` for `key`. Returns `false` for an unknown key, an
/// out-of-range value (nothing is written) or an API failure.
pub fn write(key: &str, value: i32) -> bool {
    let Some(value) = validate(key, value) else { return false };
    let v = value as u32;
    match key {
        "mouse_precision" => input_spi::set_enhance_pointer_precision(v != 0).is_ok(),
        "dark_mode" => input_spi::set_windows_dark_mode(v != 0).is_ok(),
        "mouse_speed" => input_spi::set_mouse_speed(v).is_ok(),
        "mouse_swap" => spi_set(SPI_SETMOUSEBUTTONSWAP, v, None),
        "wheel_lines" => input_spi::set_wheel_scroll_lines(v).is_ok(),
        "keyboard_speed" => spi_set(SPI_SETKEYBOARDSPEED, v, None),
        "keyboard_delay" => spi_set(SPI_SETKEYBOARDDELAY, v, None),
        // SPI_SETCLIENTAREAANIMATION takes the BOOL itself in pvParam.
        "animations" => spi_set(SPI_SETCLIENTAREAANIMATION, 0, Some(v as usize as *mut c_void)),
        "pointer_trails" => spi_set(SPI_SETMOUSETRAILS, v, None),
        "wallpaper_style" => wallpaper::set_fit(WallpaperFit::ALL[value as usize]).is_ok(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_match_spec() {
        assert_eq!(range("mouse_speed"), Some((1, 20)));
        assert_eq!(range("mouse_swap"), Some((0, 1)));
        assert_eq!(range("wheel_lines"), Some((1, 20)));
        assert_eq!(range("keyboard_speed"), Some((0, 31)));
        assert_eq!(range("keyboard_delay"), Some((0, 3)));
        assert_eq!(range("animations"), Some((0, 1)));
        assert_eq!(range("pointer_trails"), Some((0, 7)));
        assert_eq!(range("wallpaper_style"), Some((0, 5)));
        assert_eq!(range("nope"), None);
    }

    #[test]
    fn validate_rejects_out_of_range_and_unknown() {
        for &(key, lo, hi) in &KEYS {
            assert_eq!(validate(key, lo), Some(lo));
            assert_eq!(validate(key, hi), Some(hi));
            assert_eq!(validate(key, lo - 1), None, "{key} below range");
            assert_eq!(validate(key, hi + 1), None, "{key} above range");
        }
        assert_eq!(validate("unknown", 1), None);
    }

    #[test]
    fn invalid_writes_never_reach_windows() {
        // All rejected by validation before any API call, so no live setting changes.
        assert!(!write("mouse_speed", 0));
        assert!(!write("mouse_speed", 21));
        assert!(!write("mouse_swap", 2));
        assert!(!write("wheel_lines", -1));
        assert!(!write("keyboard_speed", 32));
        assert!(!write("keyboard_delay", 4));
        assert!(!write("animations", -1));
        assert!(!write("pointer_trails", 8));
        assert!(!write("wallpaper_style", 6));
        assert!(!write("unknown", 0));
    }

    #[test]
    fn trails_and_style_mapping() {
        assert_eq!(trails_from_raw(0), 0);
        assert_eq!(trails_from_raw(1), 0);
        assert_eq!(trails_from_raw(5), 5);
        assert_eq!(trails_from_raw(16), 7);
        for (i, f) in WallpaperFit::ALL.iter().enumerate() {
            assert_eq!(style_from_fit(*f), i as i32);
        }
    }

    #[test]
    fn live_reads_are_in_range() {
        assert_eq!(read("unknown"), None);
        for &(key, lo, hi) in &KEYS {
            if let Some(v) = read(key) {
                assert!((lo..=hi).contains(&v), "{key}={v}");
            }
        }
    }
}
