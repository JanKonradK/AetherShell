//! Curated Fluent icon presets, custom glyph validation and the grid picker.

use aether_types::DesignTokens;

use crate::scene::{Canvas, FontRole, Rect};

use super::{alpha, centered_text, interact, scaled, ScrollArea};

/// Named Segoe Fluent Icons glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IconPreset {
    pub name: &'static str,
    pub glyph: &'static str,
}

const fn icon(name: &'static str, glyph: &'static str) -> IconPreset {
    IconPreset { name, glyph }
}

/// Curated preset icons, verified against Segoe Fluent Icons.
pub const FLUENT_ICONS: &[IconPreset] = &[
    icon("Clock", "\u{E823}"),
    icon("Cpu", "\u{EEA1}"),
    icon("Memory", "\u{EEA0}"),
    icon("Network", "\u{E968}"),
    icon("Wifi", "\u{E701}"),
    icon("Volume", "\u{E767}"),
    icon("Microphone", "\u{E720}"),
    icon("Music", "\u{E8D6}"),
    icon("Game", "\u{E7FC}"),
    icon("Camera", "\u{E722}"),
    icon("Video", "\u{E714}"),
    icon("Image", "\u{EB9F}"),
    icon("Folder", "\u{E8B7}"),
    icon("Document", "\u{E8A5}"),
    icon("Settings", "\u{E713}"),
    icon("Bell", "\u{EA8F}"),
    icon("Search", "\u{E721}"),
    icon("Sparkle", "\u{E794}"),
    icon("Palette", "\u{E790}"),
    icon("Monitor", "\u{E7F4}"),
    icon("Shield", "\u{EA18}"),
    icon("Lock", "\u{E72E}"),
    icon("Home", "\u{E80F}"),
    icon("Star", "\u{E734}"),
    icon("Heart", "\u{EB51}"),
    icon("Lightning", "\u{E945}"),
    icon("Brightness", "\u{E706}"),
    icon("Moon", "\u{E708}"),
    icon("Globe", "\u{E774}"),
    icon("Cloud", "\u{E753}"),
    icon("Calendar", "\u{E787}"),
    icon("Mail", "\u{E715}"),
    icon("Person", "\u{E77B}"),
    icon("Terminal", "\u{E756}"),
    icon("Code", "\u{E943}"),
    icon("Robot", "\u{E99A}"),
    icon("Lightbulb", "\u{EA80}"),
    icon("Bluetooth", "\u{E702}"),
    icon("Keyboard", "\u{E765}"),
    icon("Mouse", "\u{E962}"),
    icon("Battery", "\u{E83F}"),
    icon("Power", "\u{E7E8}"),
    icon("Download", "\u{E896}"),
    icon("Calculator", "\u{E8EF}"),
    icon("Thermometer", "\u{E9CA}"),
    icon("Storage", "\u{EDA2}"),
    icon("Activity", "\u{E9D9}"),
    icon("Grid", "\u{E8A9}"),
];

const ZWJ: char = '\u{200D}';
/// Bounds combining-mark stacks while leaving room for the longest emoji sequences.
const MAX_GLYPH_CHARS: usize = 16;

fn is_private_use(c: char) -> bool {
    matches!(c as u32, 0xE000..=0xF8FF | 0xF_0000..=0xF_FFFD | 0x10_0000..=0x10_FFFD)
}

/// Whether std escapes `c` as `\u{..}`: unprintable, or a leading `Grapheme_Extend`.
fn is_unicode_escaped(c: char) -> bool {
    c.escape_debug().len() > 2
}

/// Visible combining marks that stay within the preceding grapheme.
fn is_extend(c: char) -> bool {
    matches!(c as u32, 0x300..=0x34E | 0x350..=0x36F | 0x483..=0x489 | 0x591..=0x5BD | 0x64B..=0x65F
        | 0x1AB0..=0x1ACE | 0x1DC0..=0x1DFF | 0x20D0..=0x20F0 | 0x3099..=0x309A | 0xFE20..=0xFE2F)
}

/// A character that renders visible ink on its own.
fn is_printable_base(c: char) -> bool {
    if is_private_use(c) {
        return true;
    }
    // Blank-rendering letters and symbols that Unicode nevertheless classes as printable.
    let blank = matches!(c, '\u{115F}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{FFA0}');
    !blank && !c.is_whitespace() && !c.is_control() && !is_unicode_escaped(c)
}

fn is_regional(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

fn is_pictograph(c: char) -> bool {
    let range = matches!(c as u32, 0xA9 | 0xAE | 0x203C | 0x2049 | 0x2122 | 0x2139 | 0x2190..=0x2BFF
        | 0x3030 | 0x303D | 0x3297 | 0x3299 | 0x1F000..=0x1FAFF);
    range && !is_regional(c)
}

/// Whether `s` is exactly one printable grapheme: a letter or symbol, a private-use icon glyph, or
/// an emoji including flag, skin-tone, keycap, tag and ZWJ sequences.
pub fn is_valid_custom_glyph(s: &str) -> bool {
    const BLACK_FLAG: char = '\u{1F3F4}';
    const TAG_END: char = '\u{E007F}';
    let is_tag = |c: &char| matches!(*c as u32, 0xE0020..=0xE007E);

    if s.chars().nth(MAX_GLYPH_CHARS).is_some() {
        return false;
    }
    let mut it = s.chars().peekable();
    let Some(base) = it.next() else {
        return false;
    };
    if !is_printable_base(base) {
        return false;
    }
    if is_regional(base) {
        it.next_if(|c| is_regional(*c));
    }
    if base == BLACK_FLAG && it.peek().is_some_and(is_tag) {
        while it.next_if(is_tag).is_some() {}
        return it.next() == Some(TAG_END) && it.next().is_none();
    }
    let emoji = is_pictograph(base);
    while let Some(c) = it.next() {
        match c {
            ZWJ => {
                if !emoji || !it.next().is_some_and(is_pictograph) {
                    return false;
                }
            }
            '\u{FE0E}' | '\u{FE0F}' => {}
            '\u{1F3FB}'..='\u{1F3FF}' if emoji => {}
            c if is_extend(c) => {}
            _ => return false,
        }
    }
    true
}

/// Six-column scrollable icon grid.
#[derive(Debug, Clone, Copy, Default)]
pub struct IconPicker<'a> {
    /// Currently selected glyph.
    pub selected: Option<&'a str>,
    /// Case-insensitive name filter.
    pub query: &'a str,
    pub scroll: f32,
}

impl IconPicker<'_> {
    pub const COLUMNS: usize = 6;

    /// Presets matching the filter, as `(index into FLUENT_ICONS, preset)`.
    pub fn matches(&self) -> Vec<(usize, IconPreset)> {
        let q = self.query.trim().to_lowercase();
        FLUENT_ICONS
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, p)| p.name.to_lowercase().contains(&q))
            .collect()
    }

    /// Cell width, cell height and gap for a grid `width`.
    fn metrics(tokens: &DesignTokens, width: f32) -> (f32, f32, f32) {
        let gap = scaled(tokens, 6.0);
        let n = Self::COLUMNS as f32;
        // The gutter after the last column leaves the scrollbar clear of the cells.
        let cell_w = ((width - gap * n) / n).max(0.0);
        (cell_w, cell_w.min(scaled(tokens, 44.0)), gap)
    }

    /// Cell rect for the `slot`-th visible icon, laid out from the top-left of `rect`.
    pub fn cell_rect(tokens: &DesignTokens, rect: Rect, slot: usize) -> Rect {
        let (w, h, gap) = Self::metrics(tokens, rect.w);
        let (row, col) = (slot / Self::COLUMNS, slot % Self::COLUMNS);
        Rect::new(
            rect.x + col as f32 * (w + gap),
            rect.y + row as f32 * (h + gap),
            w,
            h,
        )
    }

    /// Content height for `count` icons at `width`.
    pub fn content_height(tokens: &DesignTokens, width: f32, count: usize) -> f32 {
        let (_, h, gap) = Self::metrics(tokens, width);
        (count.div_ceil(Self::COLUMNS) as f32 * (h + gap) - gap).max(0.0)
    }

    /// Draw the grid; `action` receives the index into [`FLUENT_ICONS`]. Returns the hovered
    /// preset so the surface can show its name.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, action: impl Fn(usize) -> A) -> Option<IconPreset> {
        let icons = self.matches();
        let content_h = Self::content_height(&c.tokens, rect.w, icons.len());
        let mut hovered = None;
        ScrollArea::new(rect, content_h, self.scroll).draw(c, None, |c, content| {
            let p = c.pal;
            for (slot, (index, preset)) in icons.iter().enumerate() {
                let cell = Self::cell_rect(&c.tokens, content, slot);
                if rect.intersect(&cell).is_none() {
                    continue;
                }
                let hit = interact(c, cell, Some(action(*index)));
                let selected = self.selected == Some(preset.glyph);
                if hit.hovered {
                    hovered = Some(*preset);
                }
                let radius = c.tokens.pill_radius;
                // Borderless cells: selection is an accent wash, hover one fill step up.
                let fill = if selected {
                    alpha(p.accent, 0x30)
                } else if hit.hovered {
                    p.pill_hover
                } else {
                    p.pill_bg
                };
                c.fill(cell, radius, fill);
                let ink = if selected { p.accent } else { p.text };
                centered_text(c, cell, preset.glyph, FontRole::Icon, ink);
            }
        });
        hovered
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::hit_test;

    #[test]
    fn glyph_validator_accepts_single_graphemes() {
        for s in [
            "🎮",
            "\u{E713}",
            "A",
            "é",
            "e\u{301}",
            "字",
            "\\",
            "'",
            "\"",
            "#",
            "\u{26A0}\u{FE0F}",
            "\u{1F44D}\u{1F3FD}",
            "\u{1F1F5}\u{1F1F1}",
            "1\u{FE0F}\u{20E3}",
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}",
            "\u{1F3F3}\u{FE0F}\u{200D}\u{1F308}",
            "\u{1F9D1}\u{1F3FD}\u{200D}\u{1F4BB}",
            "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
            "\u{F0001}",
        ] {
            assert!(is_valid_custom_glyph(s), "{s} {}", s.escape_unicode());
        }
    }

    #[test]
    fn glyph_validator_rejects_everything_else() {
        for s in [
            "",
            " ",
            "\t",
            "\n",
            "\u{3000}",
            "\u{A0}",
            "abc",
            "two words",
            " A",
            "A ",
            "🎮🎮",
            "\u{1F1F5}\u{1F1F1}\u{1F1F5}",
            "\u{E713}\u{E714}",
            "\u{0}",
            "\u{7F}",
            "\u{AD}",
            "\u{200B}",
            "\u{200C}",
            "\u{200D}",
            "\u{202E}",
            "\u{FEFF}",
            "\u{FE0F}",
            "\u{301}",
            "\u{2800}",
            "\u{3164}",
            "\u{FFFF}",
            "a\u{200C}",
            "a\u{202E}",
            "a\u{FFFF}",
            "a\u{200D}b",
            "🎮\u{200D}",
            "🎮\u{200D}a",
            "A\u{1F3FD}",
            "\u{1F3F4}\u{E0067}\u{E0062}",
        ] {
            assert!(!is_valid_custom_glyph(s), "{}", s.escape_unicode());
        }
        assert!(!is_valid_custom_glyph(&format!("a{}", "\u{301}".repeat(64))));
    }

    #[test]
    fn presets_are_unique_valid_pua_glyphs() {
        for (i, p) in FLUENT_ICONS.iter().enumerate() {
            assert!(is_valid_custom_glyph(p.glyph));
            assert!(p.glyph.chars().all(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)));
            assert!(FLUENT_ICONS[..i].iter().all(|o| o.name != p.name && o.glyph != p.glyph));
        }
        for name in [
            "Clock", "Cpu", "Memory", "Network", "Volume", "Game", "Camera", "Folder", "Settings", "Bell", "Search",
            "Sparkle", "Palette", "Monitor", "Shield",
        ] {
            assert!(FLUENT_ICONS.iter().any(|p| p.name == name), "{name}");
        }
    }

    #[test]
    fn grid_has_six_columns_and_maps_filtered_hits() {
        let rect = Rect::new(0.0, 0.0, 320.0, 120.0);
        let mut c = canvas(Some((5.0, 5.0)));
        let picker = IconPicker { selected: Some("\u{E823}"), ..Default::default() };
        assert_eq!(picker.draw(&mut c, rect, |i| i).map(|p| p.name), Some("Clock"));
        let cell = |slot| IconPicker::cell_rect(&c.tokens, rect, slot);
        let (a, b, wrap) = (cell(0), cell(5), cell(6));
        assert_eq!(a.y, b.y);
        assert!(wrap.y > a.y && wrap.x == a.x && b.right() <= rect.right());
        assert_eq!(hit_test(&c.hits, (b.x + 2.0, b.y + 2.0)), Some(5));
        assert!(c.hits.iter().all(|(r, _)| r.bottom() <= rect.bottom()));
        assert_clips_balanced(&c.cmds);
        assert_no_circles(&c.cmds);

        let mut c = canvas(None);
        let filtered = IconPicker { query: " SHIELD ", ..Default::default() };
        filtered.draw(&mut c, rect, |i| i);
        assert_eq!(c.hits.len(), 1);
        assert_eq!(FLUENT_ICONS[c.hits[0].1].name, "Shield");
    }
}
