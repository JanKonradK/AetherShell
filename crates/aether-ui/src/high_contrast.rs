//! Windows High Contrast detection (`SPI_GETHIGHCONTRAST` + `GetSysColor`).
//!
//! Pure `user32.dll` calls (zero new DLL imports). Returns `None` whenever Windows High Contrast
//! mode is off so user themes and frozen palettes stay byte-identical.

use aether_types::{Config, DesignTokens, SystemHighContrast};
use windows::Win32::Graphics::Gdi::{
    GetSysColor, COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT,
    COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, SYS_COLOR_INDEX,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

/// Converts a Win32 `COLORREF` (`0x00BBGGRR`) into an opaque `0xRRGGBBFF` palette value.
pub const fn colorref_to_rgba(cr: u32) -> u32 {
    let r = cr & 0xFF;
    let g = (cr >> 8) & 0xFF;
    let b = (cr >> 16) & 0xFF;
    (r << 24) | (g << 16) | (b << 8) | 0xFF
}

fn sys_rgba(idx: SYS_COLOR_INDEX) -> u32 {
    // SAFETY: plain user32 color query, no pointers or handles.
    colorref_to_rgba(unsafe { GetSysColor(idx) })
}

/// Returns the active Windows High Contrast system colors, or `None` when High Contrast is off.
pub fn current() -> Option<SystemHighContrast> {
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `hc` is a local out-struct with `cbSize` set to its exact byte size.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&raw mut hc).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_err() || (hc.dwFlags & HCF_HIGHCONTRASTON) == Default::default() {
        return None;
    }
    Some(SystemHighContrast {
        window: sys_rgba(COLOR_WINDOW),
        window_text: sys_rgba(COLOR_WINDOWTEXT),
        highlight: sys_rgba(COLOR_HIGHLIGHT),
        highlight_text: sys_rgba(COLOR_HIGHLIGHTTEXT),
        btn_face: sys_rgba(COLOR_BTNFACE),
        btn_text: sys_rgba(COLOR_BTNTEXT),
        gray_text: sys_rgba(COLOR_GRAYTEXT),
        hotlight: sys_rgba(COLOR_HOTLIGHT),
    })
}

/// Builds runtime [`DesignTokens`] from `cfg`, honouring Windows High Contrast when active.
pub fn tokens_from_config(cfg: &Config) -> DesignTokens {
    DesignTokens::from_config_with_high_contrast(cfg, current())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorref_converts_bgr_to_opaque_rgba() {
        assert_eq!(colorref_to_rgba(0x0011_2233), 0x3322_11FF);
        assert_eq!(colorref_to_rgba(0x00FF_0000), 0x0000_FFFF);
        assert_eq!(colorref_to_rgba(0x0000_00FF), 0xFF00_00FF);
        assert_eq!(colorref_to_rgba(0x0000_0000), 0x0000_00FF);
        assert_eq!(colorref_to_rgba(0x00FF_FFFF), 0xFFFF_FFFF);
    }

    #[test]
    fn current_query_does_not_panic_and_resolves_cleanly() {
        let cfg = Config::default();
        let tokens = tokens_from_config(&cfg);
        assert_eq!(tokens.high_contrast, current().is_some());
    }
}
