//! Built-in theme palettes (moved verbatim from `lib.rs`; `TokyoNight` and `PureOled` are frozen).

use serde::{Deserialize, Serialize};

/// Theme order also defines the next-theme shortcut and the Settings catalog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeName {
    Slate,
    Tourbillon,
    Obsidian,
    Catppuccin,
    Nord,
    TokyoNight,
    PureOled,
    CarbonGlass,
    /// Opt-in light theme: cool snow-white surfaces, ink-dark text and a glacier-blue accent.
    Snow,
    /// Opt-in cool dark theme that pairs with [`ThemeName::Snow`]: deep fjord blue with ice accents.
    Glacier,
    /// Ink-black winter sky, ivory snow and pools of apricot light.
    #[default]
    Hearth,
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

struct ThemeSpec {
    label: &'static str,
    accent2: u32,
    surface_hi: u32,
    control_hi: u32,
    selected_bg: u32,
    on_accent: u32,
    palette: ThemePalette,
}

const SPECS: [ThemeSpec; 11] = [
    ThemeSpec {
        label: "Carbon Slate", accent2: 0x60A5FAFF, surface_hi: 0x242833F5, control_hi: 0x323948FF,
        selected_bg: 0x233A58FF, on_accent: 0x0F1B2BFF,
        palette: ThemePalette {
            bar_bg: 0x101114F5, panel_bg: 0x14161AFA, pill_bg: 0x1A1D24F0, pill_hover: 0x252A34F5,
            border: 0x2D3340A0, text: 0xFAFAFAFF, muted: 0xADB6C5FF, accent: 0x60A5FAFF,
            ok: 0x4ADE80FF, warn: 0xFBBF24FF, crit: 0xF87171FF,
        },
    },
    ThemeSpec {
        label: "Bugatti Tourbillon", accent2: 0xE2C275FF, surface_hi: 0x161E2EE8, control_hi: 0x293652FF,
        selected_bg: 0x1A3650FF, on_accent: 0x0A1622FF,
        palette: ThemePalette {
            bar_bg: 0x090B11F0, panel_bg: 0x0C1018F8, pill_bg: 0x151B28D9, pill_hover: 0x1F293EEB,
            border: 0xC8B27C4D, text: 0xF1F5F9FF, muted: 0xA6B5C9FF, accent: 0x56CCF2FF,
            ok: 0x34D399FF, warn: 0xE2C275FF, crit: 0xF43F5EFF,
        },
    },
    ThemeSpec {
        label: "Obsidian", accent2: 0xA78BFAFF, surface_hi: 0x1E2536E8, control_hi: 0x343E57FF,
        selected_bg: 0x1F3752FF, on_accent: 0x0A1826FF,
        palette: ThemePalette {
            bar_bg: 0x0F1117EB, panel_bg: 0x131620F5, pill_bg: 0x1D2230CC, pill_hover: 0x2A3246E6,
            border: 0x33415599, text: 0xE5E9F0FF, muted: 0xAAB7CAFF, accent: 0x7DD3FCFF,
            ok: 0x34D399FF, warn: 0xF59E0BFF, crit: 0xEF4444FF,
        },
    },
    ThemeSpec {
        label: "Catppuccin Mocha", accent2: 0xF5C2E7FF, surface_hi: 0x26263AE8, control_hi: 0x4F526BFF,
        selected_bg: 0x2B3B5EFF, on_accent: 0x111524FF,
        palette: ThemePalette {
            bar_bg: 0x1E1E2EEB, panel_bg: 0x181825F5, pill_bg: 0x313244CC, pill_hover: 0x45475AE6,
            border: 0x585B7099, text: 0xCDD6F4FF, muted: 0xBAC2DEFF, accent: 0x89B4FAFF,
            ok: 0xA6E3A1FF, warn: 0xF9E2AFFF, crit: 0xF38BA8FF,
        },
    },
    ThemeSpec {
        label: "Nord", accent2: 0xEBCB8BFF, surface_hi: 0x363E4EE8, control_hi: 0x566278FF,
        selected_bg: 0x324B64FF, on_accent: 0x141B24FF,
        palette: ThemePalette {
            bar_bg: 0x2E3440EB, panel_bg: 0x242933F5, pill_bg: 0x3B4252CC, pill_hover: 0x4C566AE6,
            border: 0x4C566A99, text: 0xECEFF4FF, muted: 0xD8DEE9FF, accent: 0x88C0D0FF,
            ok: 0xA3BE8CFF, warn: 0xEBCB8BFF, crit: 0xBF616AFF,
        },
    },
    ThemeSpec {
        label: "Tokyo Night", accent2: 0xBB9AF7FF, surface_hi: 0x22263AE8, control_hi: 0x3E4668FF,
        selected_bg: 0x283558FF, on_accent: 0x101424FF,
        palette: ThemePalette {
            bar_bg: 0x1A1B26EB, panel_bg: 0x16161EF5, pill_bg: 0x24283BCC, pill_hover: 0x343B58E6,
            border: 0x41486899, text: 0xC0CAF5FF, muted: 0x7AA2F7AA, accent: 0x7AA2F7FF,
            ok: 0x9ECE6AFF, warn: 0xE0AF68FF, crit: 0xF7768EFF,
        },
    },
    ThemeSpec {
        label: "Pure OLED", accent2: 0xE2C275FF, surface_hi: 0x101014EE, control_hi: 0x2A2A34FF,
        selected_bg: 0x10283DFF, on_accent: 0x061522FF,
        palette: ThemePalette {
            bar_bg: 0x000000F2, panel_bg: 0x070709FA, pill_bg: 0x141418D9, pill_hover: 0x222229EB,
            border: 0x2C2C36AA, text: 0xF8FAFCFF, muted: 0x94A3B8FF, accent: 0x38BDF8FF,
            ok: 0x22C55EFF, warn: 0xF59E0BFF, crit: 0xEF4444FF,
        },
    },
    ThemeSpec {
        label: "Carbon Glass", accent2: 0x7DD3FCFF, surface_hi: 0x161922EA, control_hi: 0x313A4FFF,
        selected_bg: 0x19344FFF, on_accent: 0x081624FF,
        palette: ThemePalette {
            bar_bg: 0x0C0E13EB, panel_bg: 0x10131AF5, pill_bg: 0x1B202CE0, pill_hover: 0x262D3DF0,
            border: 0x94A3B83D, text: 0xF8FAFCFF, muted: 0xAAB6C8FF, accent: 0x38BDF8FF,
            ok: 0x4ADE80FF, warn: 0xFBBF24FF, crit: 0xF87171FF,
        },
    },
    // Light: canvas -> group is a darker fill step, overlays (`surface_hi`) and selected segments
    // (`control_hi`) are the whitest surfaces. Semantic colors are the deep variants for light UI.
    ThemeSpec {
        label: "Snow", accent2: 0x2F7A9EFF, surface_hi: 0xFBFCFEFA, control_hi: 0xFFFFFFFF,
        selected_bg: 0xD5E3F7FF, on_accent: 0xFFFFFFFF,
        palette: ThemePalette {
            bar_bg: 0xF1F4F8F5, panel_bg: 0xF7F9FCFC, pill_bg: 0xE9EEF4F5, pill_hover: 0xDFE6EFF8,
            border: 0x7A879A66, text: 0x151A23FF, muted: 0x4A5567FF, accent: 0x2560B0FF,
            ok: 0x17663FFF, warn: 0x7F4A00FF, crit: 0xA82C3AFF,
        },
    },
    ThemeSpec {
        label: "Glacier", accent2: 0xC6DCF0FF, surface_hi: 0x202937F5, control_hi: 0x334157FF,
        selected_bg: 0x1C3954FF, on_accent: 0x0A1826FF,
        palette: ThemePalette {
            bar_bg: 0x0D121AF5, panel_bg: 0x10161FFA, pill_bg: 0x17202BF0, pill_hover: 0x212B39F5,
            border: 0x9FB4CC38, text: 0xEEF3F8FF, muted: 0xA9B8CAFF, accent: 0x8CC6F0FF,
            ok: 0x6EE7B7FF, warn: 0xF4C477FF, crit: 0xFF8F99FF,
        },
    },
    ThemeSpec {
        label: "Hearth", accent2: 0xFFD59EFF, surface_hi: 0x111217FF, control_hi: 0x22242AFF,
        selected_bg: 0x232630FF, on_accent: 0x000000FF,
        palette: ThemePalette {
            bar_bg: 0x000000FF, panel_bg: 0x000000FF, pill_bg: 0x0B0B0DFF, pill_hover: 0x191A1EFF,
            border: 0xBEC9DE40, text: 0xFFF1D8FF, muted: 0xB9BCC5FF, accent: 0xFFAA70FF,
            ok: 0x9BD9B6FF, warn: 0xFFD580FF, crit: 0xFF927FFF,
        },
    },
];

/// A light reading surface inside Hearth. Its ink, focus and status colours
/// must remain legible on cream even if the user's accent is nearly white.
pub const HEARTH_PAPER: ThemePalette = ThemePalette {
    bar_bg: 0xF8EAD2FF, panel_bg: 0xFFF4DFFF, pill_bg: 0xF2E5CEFF, pill_hover: 0xEFDFC3FF,
    border: 0x30354270, text: 0x101116FF, muted: 0x454754FF, accent: 0x973E09FF,
    ok: 0x21593FFF, warn: 0x854700FF, crit: 0x9D2F28FF,
};

impl ThemeName {
    const ALL: [ThemeName; 11] = [
        Self::Slate, Self::Tourbillon, Self::Obsidian, Self::Catppuccin,
        Self::Nord, Self::TokyoNight, Self::PureOled, Self::CarbonGlass,
        Self::Snow, Self::Glacier, Self::Hearth,
    ];

    const fn spec(self) -> &'static ThemeSpec {
        &SPECS[self as usize]
    }

    pub const fn all() -> &'static [ThemeName] { &Self::ALL }
    pub const fn next(self) -> Self { Self::ALL[(self as usize + 1) % Self::ALL.len()] }
    pub const fn label(self) -> &'static str { self.spec().label }
    pub const fn accent2(self) -> u32 { self.spec().accent2 }
    pub const fn surface_hi(self) -> u32 { self.spec().surface_hi }
    pub const fn control_hi(self) -> u32 { self.spec().control_hi }
    pub const fn selected_bg(self) -> u32 { self.spec().selected_bg }
    pub const fn on_accent(self) -> u32 { self.spec().on_accent }
    pub const fn palette(self) -> ThemePalette { self.spec().palette }
    /// Light surfaces with dark ink (DWM caption buttons, OLED style and glass alpha adapt).
    pub const fn is_light(self) -> bool { matches!(self, Self::Snow) }

    /// Theme tokens with an optional user accent (`0xRRGGBB`, see [`AccentChoice`]). `None` returns
    /// the theme's own tokens unchanged, so frozen palettes stay byte-identical by default.
    pub fn resolve(self, accent_rgb: Option<u32>) -> ResolvedTheme {
        let base = ResolvedTheme {
            palette: self.palette(),
            accent2: self.accent2(),
            surface_hi: self.surface_hi(),
            control_hi: self.control_hi(),
            selected_bg: self.selected_bg(),
            on_accent: self.on_accent(),
        };
        let Some(rgb) = accent_rgb else { return base };
        let light = self.is_light();
        let panel = ThemePalette::with_alpha(base.palette.panel_bg, 0xFF);
        let accent = fit_accent((rgb << 8) | 0xFF, &base.palette, light);
        // White, else tinted ink, else pure black (white or black always reaches >= 4.58:1).
        let on_accent = [0xFFFF_FFFF, 0x0B14_1EFF, 0x0000_00FF]
            .into_iter()
            .find(|&c| ThemePalette::contrast_ratio(c, accent) >= 4.5)
            .unwrap_or(0x0000_00FF);
        // Selection: the accent mixed into the canvas, as strong as main text still allows.
        let mut t = if light { 0.20 } else { 0.30 };
        let mut selected_bg = mix_rgb(accent, panel, t);
        while t > 0.04 && ThemePalette::contrast_ratio(base.palette.text, selected_bg) < 7.0 {
            t -= 0.02;
            selected_bg = mix_rgb(accent, panel, t);
        }
        let accent2 = if base.accent2 == base.palette.accent { accent } else { base.accent2 };
        ResolvedTheme {
            palette: ThemePalette { accent, ..base.palette },
            accent2,
            selected_bg,
            on_accent,
            ..base
        }
    }
}

/// Theme tokens after the user's accent choice is applied (see [`ThemeName::resolve`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub palette: ThemePalette,
    pub accent2: u32,
    pub surface_hi: u32,
    pub control_hi: u32,
    pub selected_bg: u32,
    pub on_accent: u32,
}

/// Opaque system colors (`0xRRGGBBFF`) read from Windows when High Contrast mode is active.
///
/// Mirrors the Win32 `GetSysColor` roles (`COLOR_WINDOW`, `COLOR_WINDOWTEXT`, `COLOR_HIGHLIGHT`,
/// `COLOR_HIGHLIGHTTEXT`, `COLOR_BTNFACE`, `COLOR_BTNTEXT`, `COLOR_GRAYTEXT`, `COLOR_HOTLIGHT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemHighContrast {
    pub window: u32,
    pub window_text: u32,
    pub highlight: u32,
    pub highlight_text: u32,
    pub btn_face: u32,
    pub btn_text: u32,
    pub gray_text: u32,
    pub hotlight: u32,
}

impl SystemHighContrast {
    /// Resolves Windows High Contrast system colors into opaque, full-contrast theme tokens.
    /// Guarantees >= 4.5:1 text/muted/accent/semantic contrast on the system window surface and
    /// keeps all fills solid (zero translucency).
    pub fn resolve(self) -> ResolvedTheme {
        let solid = |c: u32| ThemePalette::with_alpha(c, 0xFF);
        let window = solid(self.window);
        let window_text = solid(self.window_text);
        let highlight = solid(self.highlight);
        let highlight_text = solid(self.highlight_text);
        let btn_face = solid(self.btn_face);
        let btn_text = solid(self.btn_text);
        let gray_text = solid(self.gray_text);
        let hotlight = solid(self.hotlight);

        let bg_rgb = ThemePalette::composite_over(window, [0.0; 3]);
        let is_light = ThemePalette::luminance(bg_rgb) > 0.5;
        let pick_text = |cand: u32, bg: u32| {
            if ThemePalette::contrast_ratio(cand, bg) >= 4.5 {
                cand
            } else if ThemePalette::contrast_ratio(window_text, bg) >= 4.5 {
                window_text
            } else if ThemePalette::contrast_ratio(0xFFFF_FFFF, bg) >= 4.5 {
                0xFFFF_FFFF
            } else {
                0x0000_00FF
            }
        };
        let text = pick_text(window_text, window);
        let muted = pick_text(gray_text, window);
        let accent = if ThemePalette::contrast_ratio(hotlight, window) >= 4.5 {
            hotlight
        } else if ThemePalette::contrast_ratio(highlight, window) >= 4.5 {
            highlight
        } else {
            text
        };
        let on_accent = [highlight_text, window, window_text, 0xFFFF_FFFF, 0x0000_00FF]
            .into_iter()
            .find(|&c| ThemePalette::contrast_ratio(c, accent) >= 4.5)
            .unwrap_or(0x0000_00FF);
        let pill_bg = if ThemePalette::contrast_ratio(text, btn_face) >= 4.5 { btn_face } else { window };
        // Every widget draws `pal.text` over `selected_bg` and `pill_hover` (not `on_accent`).
        // Keep `highlight` directly when `text` reads >= 4.5:1 over it; otherwise tint `window`
        // toward `highlight` so `text` always keeps >= 7.0:1 contrast on both hover and selection.
        let selected_bg = if ThemePalette::contrast_ratio(text, highlight) >= 4.5 {
            highlight
        } else {
            let mut t = 0.45f32;
            let mut mixed = mix_rgb(highlight, window, t);
            while t > 0.04 && ThemePalette::contrast_ratio(text, mixed) < 7.0 {
                t -= 0.03;
                mixed = mix_rgb(highlight, window, t);
            }
            mixed
        };
        let border = if ThemePalette::contrast_ratio(btn_text, window) >= 3.0 { btn_text } else { text };

        // High-contrast semantic hues: distinct from neutral ink when possible, always >= 4.5:1 on `window`.
        let semantic = |dark_c: u32, light_c: u32| {
            let cand = if is_light { light_c } else { dark_c };
            pick_text(cand, window)
        };
        let palette = ThemePalette {
            bar_bg: window,
            panel_bg: window,
            pill_bg,
            pill_hover: selected_bg,
            border,
            text,
            muted,
            accent,
            ok: semantic(0x3FF23FFF, 0x006000FF),
            warn: semantic(0xFFFF00FF, 0x7A4400FF),
            crit: semantic(0xFF6B6BFF, 0xA00000FF),
        };
        ResolvedTheme {
            palette,
            accent2: accent,
            surface_hi: window,
            control_hi: pill_bg,
            selected_bg,
            on_accent,
        }
    }
}

/// Opaque mix of `a` toward `b` by `t` (`0` = `b`, `1` = `a`); alpha forced to `0xFF`.
pub(crate) fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let (ar, ag, ab, _) = ThemePalette::to_rgba_f32(a);
    let (br, bg, bb, _) = ThemePalette::to_rgba_f32(b);
    let ch = |x: f32, y: f32| ((x * t + y * (1.0 - t)) * 255.0).round().clamp(0.0, 255.0) as u32;
    (ch(ar, br) << 24) | (ch(ag, bg) << 16) | (ch(ab, bb) << 8) | 0xFF
}

/// Moves a user accent toward white (dark themes) or ink (light themes) until it reads as text on
/// the canvas (4.5:1) and as a glyph on hovered controls (3:1). Hue is kept; only lightness moves.
fn fit_accent(accent: u32, pal: &ThemePalette, light: bool) -> u32 {
    let toward = if light { 0x0A0F_18FF } else { 0xFFFF_FFFF };
    let ok = |c: u32| {
        ThemePalette::contrast_ratio(c, ThemePalette::with_alpha(pal.panel_bg, 0xFF)) >= 4.5
            && ThemePalette::contrast_ratio(c, ThemePalette::with_alpha(pal.pill_hover, 0xFF)) >= 3.0
            && ThemePalette::contrast_ratio(c, ThemePalette::with_alpha(pal.pill_bg, 0xFF)) >= 3.0
    };
    let base = ThemePalette::with_alpha(accent, 0xFF);
    (0..=20).map(|i| mix_rgb(toward, base, i as f32 * 0.05)).find(|c| ok(*c)).unwrap_or(toward)
}

/// User accent: the theme's own accent, a curated preset, or a custom `#RRGGBB`.
///
/// Persisted as a snake_case string under `[appearance] accent`; unknown keys (a newer build) load
/// as [`AccentChoice::Theme`] so `config.v3.toml` always stays parseable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AccentChoice {
    #[default]
    Theme,
    Ice,
    Pine,
    Ember,
    Rose,
    Lilac,
    Frost,
    Custom,
}

impl AccentChoice {
    pub const ALL: [AccentChoice; 8] = [
        Self::Theme, Self::Ice, Self::Pine, Self::Ember, Self::Rose, Self::Lilac, Self::Frost, Self::Custom,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Ice => "ice",
            Self::Pine => "pine",
            Self::Ember => "ember",
            Self::Rose => "rose",
            Self::Lilac => "lilac",
            Self::Frost => "frost",
            Self::Custom => "custom",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL.into_iter().find(|a| a.key().eq_ignore_ascii_case(key.trim())).unwrap_or_default()
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::Ice => "Ice",
            Self::Pine => "Pine",
            Self::Ember => "Ember",
            Self::Rose => "Rose",
            Self::Lilac => "Lilac",
            Self::Frost => "Frost",
            Self::Custom => "Custom",
        }
    }

    /// Preset `0xRRGGBB` tuned for `(dark, light)` themes; `None` for `Theme` and `Custom`.
    pub const fn preset(self) -> Option<(u32, u32)> {
        Some(match self {
            // Hues spread around the wheel (blue comes from the themes); Frost is a snowy neutral.
            Self::Ice => (0x4FD1E8, 0x0A6C86),
            Self::Pine => (0x7BD69A, 0x22743E),
            Self::Ember => (0xF5B65E, 0x8E5300),
            Self::Rose => (0xF79BB5, 0xB42E5C),
            Self::Lilac => (0xB3A4FA, 0x5D49C0),
            Self::Frost => (0xD3DCE8, 0x3B4757),
            Self::Theme | Self::Custom => return None,
        })
    }

    /// `0xRRGGBB` to apply on `theme`; `None` keeps the theme's own accent (also for an invalid
    /// custom value).
    pub fn rgb(self, theme: ThemeName, custom: &str) -> Option<u32> {
        match self {
            Self::Theme => None,
            Self::Custom => parse_hex_rgb(custom),
            p => p.preset().map(|(dark, light)| if theme.is_light() { light } else { dark }),
        }
    }
}

impl Serialize for AccentChoice {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.key())
    }
}

impl<'de> Deserialize<'de> for AccentChoice {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Any non-string (hand edits) falls back to the theme accent instead of failing the file.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Key(String),
            Other(serde::de::IgnoredAny),
        }
        Ok(match Raw::deserialize(d)? {
            Raw::Key(k) => Self::from_key(&k),
            Raw::Other(_) => Self::Theme,
        })
    }
}

/// Parses `#RGB`, `#RRGGBB` (the `#` is optional) into `0xRRGGBB`.
pub fn parse_hex_rgb(text: &str) -> Option<u32> {
    let h = text.trim().trim_start_matches('#');
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match h.len() {
        6 => u32::from_str_radix(h, 16).ok(),
        3 => {
            let v = u32::from_str_radix(h, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 0xF, (v >> 4) & 0xF, v & 0xF);
            Some((r * 0x11) << 16 | (g * 0x11) << 8 | b * 0x11)
        }
        _ => None,
    }
}

/// Canonical `#RRGGBB` text of a parsed color.
pub fn format_hex_rgb(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0xFF_FFFF)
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
    fn snow_is_the_only_light_theme_and_its_levels_step_by_fill() {
        assert_eq!(ThemeName::all().iter().filter(|t| t.is_light()).collect::<Vec<_>>(), [&ThemeName::Snow]);
        let t = ThemeName::Snow;
        let p = t.palette();
        let panel = over(p.panel_bg, [1.0; 3]);
        let (y0, y1, y2) = (luminance(panel), luminance(over(p.pill_bg, panel)), luminance(over(t.surface_hi(), panel)));
        // Light: the group is a darker fill step; overlays are the whitest surface.
        assert!(y1 < y0 && y2 > y1, "{y0} {y1} {y2}");
        // On a white desktop too, ink and accent stay readable.
        for bg in [p.panel_bg, p.pill_bg, p.pill_hover, t.surface_hi(), t.selected_bg()] {
            let bg_rgb = over(bg, panel);
            for (name, ink, min) in [("text", p.text, 7.0), ("muted", p.muted, 4.5), ("accent", p.accent, 4.5)] {
                let r = contrast(over(ink, bg_rgb), bg_rgb);
                assert!(r >= min, "Snow {name} on {bg:#010x} = {r:.2}");
            }
            for (name, glyph) in [("ok", p.ok), ("warn", p.warn), ("crit", p.crit)] {
                let r = contrast(over(glyph, bg_rgb), bg_rgb);
                assert!(r >= 4.5, "Snow {name} on {bg:#010x} = {r:.2}");
            }
        }
        assert!(!ThemeName::Glacier.is_light());
    }

    #[test]
    fn hearth_has_black_foundations_and_contrasting_paper() {
        let night = ThemeName::Hearth.palette();
        assert_eq!((night.bar_bg, night.panel_bg), (0x000000FF, 0x000000FF));
        let p = HEARTH_PAPER;
        for bg in [p.panel_bg, p.bar_bg, p.pill_bg, p.pill_hover] {
            for color in [p.text, p.muted, p.accent, p.crit, p.ok] {
                assert!(ThemePalette::contrast_ratio(color, bg) >= 4.5, "{color:08x} on {bg:08x}");
            }
        }
        assert!(ThemePalette::contrast_ratio(ThemeName::Hearth.on_accent(), night.accent) >= 4.5);
    }

    #[test]
    fn every_accent_on_every_theme_meets_contrast() {
        let customs = ["#000000", "#FFFFFF", "#FFFF00", "#0000FF", "#6FA8DC", "#808080", "#E0457B"];
        for &theme in ThemeName::all() {
            let p = theme.palette();
            let mut rgbs: Vec<u32> = AccentChoice::ALL.iter().filter_map(|a| a.rgb(theme, "")).collect();
            rgbs.extend(customs.iter().map(|c| parse_hex_rgb(c).unwrap()));
            for rgb in rgbs {
                let r = theme.resolve(Some(rgb));
                let a = r.palette.accent;
                assert_eq!(a & 0xFF, 0xFF, "accents are opaque");
                for (bg, min) in [(p.panel_bg, 4.5), (p.pill_bg, 3.0), (p.pill_hover, 3.0)] {
                    let c = ThemePalette::contrast_ratio(a, ThemePalette::with_alpha(bg, 0xFF));
                    assert!(c >= min, "{theme:?} accent {rgb:06X} on {bg:#010x} = {c:.2}");
                }
                let on = ThemePalette::contrast_ratio(r.on_accent, a);
                assert!(on >= 4.5, "{theme:?} on_accent for {rgb:06X} = {on:.2}");
                let sel = ThemePalette::contrast_ratio(p.text, r.selected_bg);
                assert!(sel >= 4.5, "{theme:?} text on selected for {rgb:06X} = {sel:.2}");
                assert_eq!(p.readable_muted(r.selected_bg) == p.muted, ThemePalette::contrast_ratio(p.muted, r.selected_bg) >= 4.5);
                // Only accent-derived tokens move.
                assert_eq!(ThemePalette { accent: p.accent, ..r.palette }, p);
                assert_eq!((r.surface_hi, r.control_hi), (theme.surface_hi(), theme.control_hi()));
            }
            // A preset keeps its hue family when it already fits (no needless lightening).
            for a in AccentChoice::ALL {
                if let Some(rgb) = a.rgb(theme, "") {
                    assert_eq!(theme.resolve(Some(rgb)).palette.accent >> 8, rgb, "{theme:?} {a:?}");
                }
            }
        }
    }

    #[test]
    fn theme_accent_is_byte_identical_and_signature_accent2_survives() {
        for &theme in ThemeName::all() {
            let r = theme.resolve(None);
            assert_eq!(r.palette, theme.palette());
            assert_eq!(
                (r.accent2, r.surface_hi, r.control_hi, r.selected_bg, r.on_accent),
                (theme.accent2(), theme.surface_hi(), theme.control_hi(), theme.selected_bg(), theme.on_accent())
            );
        }
        // Slate's accent2 follows the accent; Tourbillon keeps its gold signature.
        let rose = AccentChoice::Rose.rgb(ThemeName::Slate, "").unwrap();
        let s = ThemeName::Slate.resolve(Some(rose));
        assert_eq!(s.accent2, s.palette.accent);
        assert_eq!(ThemeName::Tourbillon.resolve(Some(rose)).accent2, ThemeName::Tourbillon.accent2());
    }

    #[test]
    fn accent_keys_hex_parsing_and_tolerant_serde() {
        for a in AccentChoice::ALL {
            assert_eq!(AccentChoice::from_key(a.key()), a);
            assert_eq!(serde_json::to_string(&a).unwrap(), format!("\"{}\"", a.key()));
        }
        assert_eq!(AccentChoice::from_key(" ROSE "), AccentChoice::Rose);
        for raw in ["\"neon\"", "42", "{\"a\":1}", "null"] {
            assert_eq!(serde_json::from_str::<AccentChoice>(raw).unwrap(), AccentChoice::Theme, "{raw}");
        }
        assert_eq!(parse_hex_rgb("#6fa8dc"), Some(0x6FA8DC));
        assert_eq!(parse_hex_rgb(" 6FA8DC "), Some(0x6FA8DC));
        assert_eq!(parse_hex_rgb("#f0a"), Some(0xFF00AA));
        for bad in ["", "#", "#12345", "#1234567", "#GGHHII", "rgb(1,2,3)", "+12345"] {
            assert_eq!(parse_hex_rgb(bad), None, "{bad}");
        }
        assert_eq!(format_hex_rgb(0xFF00AA), "#FF00AA");
        assert_eq!(AccentChoice::Custom.rgb(ThemeName::Slate, "nope"), None, "invalid custom keeps the theme accent");
        assert_eq!(AccentChoice::Custom.rgb(ThemeName::Snow, "#123456"), Some(0x123456));
        let (dark, light) = AccentChoice::Pine.preset().unwrap();
        assert_eq!((AccentChoice::Pine.rgb(ThemeName::Glacier, ""), AccentChoice::Pine.rgb(ThemeName::Snow, "")), (Some(dark), Some(light)));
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

    #[test]
    fn high_contrast_palettes_are_opaque_and_meet_contrast() {
        // Windows 11 High Contrast themes: Aquatic, Desert, Dusk, Night Sky, plus classic Black & White.
        let cases = [
            ("Aquatic", SystemHighContrast {
                window: 0x2020_20FF, window_text: 0xFFFF_FFFF, highlight: 0x8EE3_F0FF, highlight_text: 0x263B_50FF,
                btn_face: 0x2020_20FF, btn_text: 0xFFFF_FFFF, gray_text: 0xA6A6_A6FF, hotlight: 0x75E9_FCFF,
            }),
            ("Desert", SystemHighContrast {
                window: 0xFFFA_EFFF, window_text: 0x3D3D_3DFF, highlight: 0x9039_09FF, highlight_text: 0xFFF5_E3FF,
                btn_face: 0xFFFA_EFFF, btn_text: 0x2020_20FF, gray_text: 0x6767_67FF, hotlight: 0x1C5E_75FF,
            }),
            ("NightSky", SystemHighContrast {
                window: 0x0000_00FF, window_text: 0xFFFF_FFFF, highlight: 0xD6B4_FDFF, highlight_text: 0x2B2B_2BFF,
                btn_face: 0x0000_00FF, btn_text: 0xFFFF_FFFF, gray_text: 0x3FF2_3FFF, hotlight: 0x8080_FFFF,
            }),
            ("ClassicWhite", SystemHighContrast {
                window: 0xFFFF_FFFF, window_text: 0x0000_00FF, highlight: 0x3700_6EFF, highlight_text: 0xFFFF_FFFF,
                btn_face: 0xFFFF_FFFF, btn_text: 0x0000_00FF, gray_text: 0x6000_00FF, hotlight: 0x0000_9FFF,
            }),
        ];
        for (name, hc) in cases {
            let r = hc.resolve();
            let p = r.palette;
            for c in [p.bar_bg, p.panel_bg, p.pill_bg, p.pill_hover, p.border, p.text, p.muted, p.accent, r.surface_hi, r.selected_bg, r.on_accent] {
                assert_eq!(c & 0xFF, 0xFF, "{name}: high contrast colors must be opaque");
            }
            for (surf, bg) in [
                ("panel_bg", p.panel_bg),
                ("pill_bg", p.pill_bg),
                ("pill_hover", p.pill_hover),
                ("surface_hi", r.surface_hi),
                ("selected_bg", r.selected_bg),
                ("control_hi", r.control_hi),
            ] {
                assert!(ThemePalette::contrast_ratio(p.text, bg) >= 4.5, "{name}: text on {surf}");
            }
            assert!(ThemePalette::contrast_ratio(p.muted, p.panel_bg) >= 4.5, "{name}: muted on panel");
            assert!(ThemePalette::contrast_ratio(p.accent, p.panel_bg) >= 4.5, "{name}: accent on panel");
            assert!(ThemePalette::contrast_ratio(r.on_accent, p.accent) >= 4.5, "{name}: on_accent");
            assert!(ThemePalette::contrast_ratio(p.border, p.panel_bg) >= 3.0, "{name}: border");
            for (k, c) in [("ok", p.ok), ("warn", p.warn), ("crit", p.crit)] {
                assert!(ThemePalette::contrast_ratio(c, p.panel_bg) >= 4.5, "{name}: {k}");
            }
        }
    }
}
