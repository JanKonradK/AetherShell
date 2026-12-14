//! Built-in theme palettes (moved verbatim from `lib.rs`; `TokyoNight` and `PureOled` are frozen).

use serde::{Deserialize, Serialize};

/// Built-in color themes led by the flat architectural Carbon Slate palette.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeName {
    #[default]
    Slate,
    Tourbillon,
    Obsidian,
    Catppuccin,
    Nord,
    TokyoNight,
    PureOled,
    CarbonGlass,
}

/// Palette colors packed as `0xRRGGBBAA` for clean Direct2D and Win32 conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePalette {
    pub bar_bg: u32,
    pub panel_bg: u32,
    pub pill_bg: u32,
    pub pill_hover: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub ok: u32,
    pub warn: u32,
    pub crit: u32,
}

impl ThemePalette {
    /// Convert a `0xRRGGBBAA` color into normalized `(r, g, b, a)` floats in `[0.0, 1.0]`.
    pub const fn to_rgba_f32(rgba: u32) -> (f32, f32, f32, f32) {
        let r = ((rgba >> 24) & 0xFF) as f32 / 255.0;
        let g = ((rgba >> 16) & 0xFF) as f32 / 255.0;
        let b = ((rgba >> 8) & 0xFF) as f32 / 255.0;
        let a = (rgba & 0xFF) as f32 / 255.0;
        (r, g, b, a)
    }

    /// Override the alpha byte (`0..=255`) of a `0xRRGGBBAA` color.
    pub const fn with_alpha(rgba: u32, alpha: u8) -> u32 {
        (rgba & 0xFFFF_FF00) | (alpha as u32)
    }

    /// Composite straight-alpha `fg` over opaque sRGB `bg` (`[r, g, b]` in `0..=1`).
    pub fn composite_over(fg: u32, bg: [f32; 3]) -> [f32; 3] {
        let (r, g, b, a) = Self::to_rgba_f32(fg);
        [r * a + bg[0] * (1.0 - a), g * a + bg[1] * (1.0 - a), b * a + bg[2] * (1.0 - a)]
    }

    /// Relative luminance (WCAG 2.x) of an opaque sRGB color.
    pub fn luminance([r, g, b]: [f32; 3]) -> f32 {
        let lin = |v: f32| if v <= 0.039_28 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    /// WCAG 2.x contrast ratio between `fg` composited over `bg` (resolved on a dark backdrop).
    pub fn contrast_ratio(fg: u32, bg: u32) -> f32 {
        let bg_rgb = Self::composite_over(bg, [0.0; 3]);
        let fg_rgb = Self::composite_over(fg, bg_rgb);
        let (la, lb) = (Self::luminance(fg_rgb), Self::luminance(bg_rgb));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// Secondary ink guaranteed to meet WCAG 4.5:1 on `bg` (falls back to `text` on frozen palettes
    /// such as Tokyo Night where `muted` cannot meet 4.5:1 over hover surfaces).
    pub fn readable_muted(&self, bg: u32) -> u32 {
        if Self::contrast_ratio(self.muted, bg) >= 4.5 {
            self.muted
        } else {
            self.text
        }
    }
}

impl ThemeName {
    /// Return all available built-in theme names in display order.
    pub const fn all() -> &'static [ThemeName] {
        &[
            Self::Slate,
            Self::Tourbillon,
            Self::Obsidian,
            Self::Catppuccin,
            Self::Nord,
            Self::TokyoNight,
            Self::PureOled,
            Self::CarbonGlass,
        ]
    }

    /// Cycle to the next built-in theme.
    pub const fn next(self) -> Self {
        match self {
            Self::Slate => Self::Tourbillon,
            Self::Tourbillon => Self::Obsidian,
            Self::Obsidian => Self::Catppuccin,
            Self::Catppuccin => Self::Nord,
            Self::Nord => Self::TokyoNight,
            Self::TokyoNight => Self::PureOled,
            Self::PureOled => Self::CarbonGlass,
            Self::CarbonGlass => Self::Slate,
        }
    }

    /// Human-readable theme name.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Slate => "Carbon Slate",
            Self::Tourbillon => "Bugatti Tourbillon",
            Self::Obsidian => "Obsidian",
            Self::Catppuccin => "Catppuccin Mocha",
            Self::Nord => "Nord",
            Self::TokyoNight => "Tokyo Night",
            Self::PureOled => "Pure OLED",
            Self::CarbonGlass => "Carbon Glass",
        }
    }

    /// Secondary highlight color (`0xRRGGBBAA`).
    pub const fn accent2(self) -> u32 {
        match self {
            Self::Slate => 0x60A5FAFF,
            Self::Tourbillon => 0xE2C275FF,
            Self::Obsidian => 0xA78BFAFF,
            Self::Catppuccin => 0xF5C2E7FF,
            Self::Nord => 0xEBCB8BFF,
            Self::TokyoNight => 0xBB9AF7FF,
            Self::PureOled => 0xE2C275FF,
            Self::CarbonGlass => 0x7DD3FCFF,
        }
    }

    /// Elevated surface color (`0xRRGGBBAA`).
    pub const fn surface_hi(self) -> u32 {
        match self {
            Self::Slate => 0x242833F5,
            Self::Tourbillon => 0x161E2EE8,
            Self::Obsidian => 0x1E2536E8,
            Self::Catppuccin => 0x26263AE8,
            Self::Nord => 0x363E4EE8,
            Self::TokyoNight => 0x22263AE8,
            Self::PureOled => 0x101014EE,
            Self::CarbonGlass => 0x161922EA,
        }
    }

    /// Raised control fill for active segmented thumbs and hover-on-overlay states, always visibly
    /// elevated above both `pill_bg` and `surface_hi`.
    pub const fn control_hi(self) -> u32 {
        match self {
            Self::Slate => 0x323948FF,
            Self::Tourbillon => 0x293652FF,
            Self::Obsidian => 0x343E57FF,
            Self::Catppuccin => 0x4F526BFF,
            Self::Nord => 0x566278FF,
            Self::TokyoNight => 0x3E4668FF,
            Self::PureOled => 0x2A2A34FF,
            Self::CarbonGlass => 0x313A4FFF,
        }
    }

    /// Selected item fill (`DESIGN.md` §5 `selected`), distinct from hover and paired with a mark.
    pub const fn selected_bg(self) -> u32 {
        match self {
            Self::Slate => 0x233A58FF,
            Self::Tourbillon => 0x1A3650FF,
            Self::Obsidian => 0x1F3752FF,
            Self::Catppuccin => 0x2B3B5EFF,
            Self::Nord => 0x324B64FF,
            Self::TokyoNight => 0x283558FF,
            Self::PureOled => 0x10283DFF,
            Self::CarbonGlass => 0x19344FFF,
        }
    }

    /// High-contrast label/glyph ink on top of `accent` (`>= 4.5:1` across every theme).
    pub const fn on_accent(self) -> u32 {
        match self {
            Self::Slate => 0x0F1B2BFF,
            Self::Tourbillon => 0x0A1622FF,
            Self::Obsidian => 0x0A1826FF,
            Self::Catppuccin => 0x111524FF,
            Self::Nord => 0x141B24FF,
            Self::TokyoNight => 0x101424FF,
            Self::PureOled => 0x061522FF,
            Self::CarbonGlass => 0x081624FF,
        }
    }

    /// Resolve palette colors for the theme.
    pub const fn palette(self) -> ThemePalette {
        match self {
            Self::Slate => ThemePalette {
                bar_bg: 0x101114F5,
                panel_bg: 0x14161AFA,
                pill_bg: 0x1A1D24F0,
                pill_hover: 0x252A34F5,
                border: 0x2D3340A0,
                text: 0xFAFAFAFF,
                muted: 0xADB6C5FF,
                accent: 0x60A5FAFF,
                ok: 0x4ADE80FF,
                warn: 0xFBBF24FF,
                crit: 0xF87171FF,
            },
            Self::Tourbillon => ThemePalette {
                bar_bg: 0x090B11F0,
                panel_bg: 0x0C1018F8,
                pill_bg: 0x151B28D9,
                pill_hover: 0x1F293EEB,
                border: 0xC8B27C4D,
                text: 0xF1F5F9FF,
                muted: 0xA6B5C9FF,
                accent: 0x56CCF2FF,
                ok: 0x34D399FF,
                warn: 0xE2C275FF,
                crit: 0xF43F5EFF,
            },
            Self::Obsidian => ThemePalette {
                bar_bg: 0x0F1117EB,
                panel_bg: 0x131620F5,
                pill_bg: 0x1D2230CC,
                pill_hover: 0x2A3246E6,
                border: 0x33415599,
                text: 0xE5E9F0FF,
                muted: 0xAAB7CAFF,
                accent: 0x7DD3FCFF,
                ok: 0x34D399FF,
                warn: 0xF59E0BFF,
                crit: 0xEF4444FF,
            },
            Self::Catppuccin => ThemePalette {
                bar_bg: 0x1E1E2EEB,
                panel_bg: 0x181825F5,
                pill_bg: 0x313244CC,
                pill_hover: 0x45475AE6,
                border: 0x585B7099,
                text: 0xCDD6F4FF,
                muted: 0xBAC2DEFF,
                accent: 0x89B4FAFF,
                ok: 0xA6E3A1FF,
                warn: 0xF9E2AFFF,
                crit: 0xF38BA8FF,
            },
            Self::Nord => ThemePalette {
                bar_bg: 0x2E3440EB,
                panel_bg: 0x242933F5,
                pill_bg: 0x3B4252CC,
                pill_hover: 0x4C566AE6,
                border: 0x4C566A99,
                text: 0xECEFF4FF,
                muted: 0xD8DEE9FF,
                accent: 0x88C0D0FF,
                ok: 0xA3BE8CFF,
                warn: 0xEBCB8BFF,
                crit: 0xBF616AFF,
            },
            Self::TokyoNight => ThemePalette {
                bar_bg: 0x1A1B26EB,
                panel_bg: 0x16161EF5,
                pill_bg: 0x24283BCC,
                pill_hover: 0x343B58E6,
                border: 0x41486899,
                text: 0xC0CAF5FF,
                muted: 0x7AA2F7AA,
                accent: 0x7AA2F7FF,
                ok: 0x9ECE6AFF,
                warn: 0xE0AF68FF,
                crit: 0xF7768EFF,
            },
            Self::PureOled => ThemePalette {
                bar_bg: 0x000000F2,
                panel_bg: 0x070709FA,
                pill_bg: 0x141418D9,
                pill_hover: 0x222229EB,
                border: 0x2C2C36AA,
                text: 0xF8FAFCFF,
                muted: 0x94A3B8FF,
                accent: 0x38BDF8FF,
                ok: 0x22C55EFF,
                warn: 0xF59E0BFF,
                crit: 0xEF4444FF,
            },
            Self::CarbonGlass => ThemePalette {
                bar_bg: 0x0C0E13EB,
                panel_bg: 0x10131AF5,
                pill_bg: 0x1B202CE0,
                pill_hover: 0x262D3DF0,
                border: 0x94A3B83D,
                text: 0xF8FAFCFF,
                muted: 0xAAB6C8FF,
                accent: 0x38BDF8FF,
                ok: 0x4ADE80FF,
                warn: 0xFBBF24FF,
                crit: 0xF87171FF,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Straight-alpha `fg` over an opaque sRGB `bg` (`[r, g, b]` in `0..=1`).
    fn over(fg: u32, bg: [f32; 3]) -> [f32; 3] {
        let (r, g, b, a) = ThemePalette::to_rgba_f32(fg);
        [r * a + bg[0] * (1.0 - a), g * a + bg[1] * (1.0 - a), b * a + bg[2] * (1.0 - a)]
    }

    fn luminance([r, g, b]: [f32; 3]) -> f32 {
        let lin = |v: f32| if v <= 0.039_28 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    /// WCAG 2.x contrast ratio between two opaque colors.
    fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// Mirrors `aether_ui::widgets::ink_on`: near-black or white ink on a filled control.
    fn ink_on(bg: u32) -> u32 {
        let (r, g, b, _) = ThemePalette::to_rgba_f32(bg);
        if 0.299 * r + 0.587 * g + 0.114 * b > 0.55 {
            0x1012_16FF
        } else {
            0xFFFF_FFFF
        }
    }

    /// Frozen palettes that miss 4.5:1 on muted ink; reported, never retuned here (`readable_muted`
    /// upgrades them to `text` at runtime). `(theme, surface, ink)`.
    const KNOWN_FROZEN_MISSES: &[(ThemeName, &str, &str)] = &[
        (ThemeName::TokyoNight, "panel_bg", "muted"),
        (ThemeName::TokyoNight, "pill_bg", "muted"),
        (ThemeName::TokyoNight, "pill_hover", "muted"),
        (ThemeName::TokyoNight, "surface_hi", "muted"),
    ];

    #[test]
    fn every_theme_meets_text_and_glyph_contrast() {
        let mut failures = Vec::new();
        for &theme in ThemeName::all() {
            let p = theme.palette();
            // Windows composite over whatever is behind them; black is the dark-theme baseline.
            let panel = over(p.panel_bg, [0.0; 3]);
            let surfaces = [
                ("panel_bg", panel),
                ("pill_bg", over(p.pill_bg, panel)),
                ("pill_hover", over(p.pill_hover, panel)),
                ("surface_hi", over(theme.surface_hi(), panel)),
            ];
            for (name, bg) in surfaces {
                for (ink, color, min) in [("text", p.text, 4.5), ("muted", p.muted, 4.5)] {
                    let ratio = contrast(over(color, bg), bg);
                    if ratio < min {
                        let known = KNOWN_FROZEN_MISSES.contains(&(theme, name, ink));
                        assert!(known, "{theme:?}: {ink} on {name} = {ratio:.2} < {min}");
                        failures.push((theme, name, ink));
                    }
                }
            }
            // `readable_muted` always achieves >= 4.5 on every surface, even on frozen TokyoNight.
            for bg in [p.panel_bg, p.pill_bg, p.pill_hover, theme.surface_hi(), theme.selected_bg(), theme.control_hi()] {
                let r = ThemePalette::contrast_ratio(p.readable_muted(bg), bg);
                assert!(r >= 4.5, "{theme:?}: readable_muted on {bg:#010x} = {r:.2}");
            }
            // `on_accent` and `ink_on(accent)` meet >= 4.5:1 on every theme's accent.
            let accent = over(p.accent, panel);
            let r_on = contrast(over(theme.on_accent(), accent), accent);
            assert!(r_on >= 4.5, "{theme:?}: on_accent = {r_on:.2}");
            let r_ink = contrast(over(ink_on(p.accent), accent), accent);
            assert!(r_ink >= 4.5, "{theme:?}: ink_on(accent) = {r_ink:.2}");
            // `control_hi` is distinctly brighter than both `pill_bg` and `surface_hi` (fixes Segmented).
            let y_pill = luminance(over(p.pill_bg, panel));
            let y_hi = luminance(over(theme.surface_hi(), panel));
            let y_ctrl = luminance(over(theme.control_hi(), panel));
            assert!(y_ctrl > y_pill && y_ctrl > y_hi, "{theme:?}: control_hi must brighten above pill_bg & surface_hi");
        }
        assert_eq!(failures, KNOWN_FROZEN_MISSES, "stale exemption list");
    }

    #[test]
    fn slate_elevation_levels_are_distinct_fill_steps() {
        let t = ThemeName::Slate;
        let p = t.palette();
        let panel = over(p.panel_bg, [0.0; 3]);
        let l1 = over(p.pill_bg, panel);
        let l2 = over(t.surface_hi(), panel);
        let (y0, y1, y2) = (luminance(panel), luminance(l1), luminance(l2));
        assert!(y0 < y1 && y1 < y2, "levels must brighten 0 -> 1 -> 2: {y0} {y1} {y2}");
        assert!(contrast(l1, panel) >= 1.05 && contrast(l2, l1) >= 1.10);
        assert_eq!(t.accent2(), p.accent, "no stray secondary decoration in Slate");
        assert_eq!((p.pill_bg, t.surface_hi(), p.border), (0x1A1D_24F0, 0x2428_33F5, 0x2D33_40A0));
    }

    #[test]
    fn frozen_palettes_stay_untouched() {
        let tn = ThemeName::TokyoNight.palette();
        assert_eq!((tn.panel_bg, tn.pill_bg, tn.pill_hover, tn.muted), (0x1616_1EF5, 0x2428_3BCC, 0x343B_58E6, 0x7AA2_F7AA));
        assert_eq!((ThemeName::TokyoNight.surface_hi(), ThemeName::TokyoNight.accent2()), (0x2226_3AE8, 0xBB9A_F7FF));
        let po = ThemeName::PureOled.palette();
        assert_eq!((po.panel_bg, po.pill_bg, po.pill_hover, po.border), (0x0707_09FA, 0x1414_18D9, 0x2222_29EB, 0x2C2C_36AA));
        assert_eq!((ThemeName::PureOled.surface_hi(), ThemeName::PureOled.accent2()), (0x1010_14EE, 0xE2C2_75FF));
    }
}
