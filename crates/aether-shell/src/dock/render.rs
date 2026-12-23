//! Scene building for the Dock canvas (pure: no window, no DirectWrite), so every edge can be
//! rendered and checked in tests.
//!
//! Paint order: baked shadow · body (`panel_bg@0xF0`, 1 px `border@0x60`) · separators · tiles
//! (dragged tile last) · label pill. Rounded rects only; every radius is clamped to
//! `0.4 * min(w, h)` by the canvas. A flush side Dock is one opaque square strip instead: no
//! shadow, frame or corners.

use std::hash::{Hash, Hasher};

use aether_types::{DesignTokens, ThemePalette};
use aether_ui::icons::CachedIcon;
use aether_ui::scene::{mix, Align, BitmapData, Canvas, Cmd, FontRole, Rect};
use aether_ui::AuraFrame;

use super::activity::Sound;
use super::layout::{DockGeom, IND_R, LABEL_R, MARGIN};
use super::state::TileKey;

/// Extra room around a tile for its luminous aura (rim + softened bloom), in DIP.
pub const AURA_PAD: f32 = 6.0;
/// The Dock aura blooms at this share of a full surface bloom, so it stays inside [`AURA_PAD`].
pub const AURA_BLOOM_SCALE: f32 = 0.3;

/// Unseen badge: a rounded rect (never a circle).
pub const BADGE_H: f32 = 16.0;
pub const BADGE_R: f32 = 6.0;
/// Length of a further window's indicator pip, and the gap between pips.
pub const PIP: f32 = 4.0;
pub const PIP_GAP: f32 = 3.0;
/// Width of the rim that separates a badge or mark from the icon under it.
pub const MARK_RIM: f32 = 1.5;
/// Scale lost at a full press.
pub const PRESS_SQUISH: f32 = 0.08;
/// Hover magnification: scale of the hovered tile's fill and icon, and of its ±1 neighbours
/// (cosine falloff). Both stay inside the slot padding and the inner headroom, so neighbours never
/// spread and the layout never animates; text is never scaled.
pub const MAG_PEAK: f32 = 1.15;
pub const MAG_NEIGHBOR: f32 = 1.06;
/// Strength of the plate behind the active app, and behind one asking for attention.
pub const ACTIVE_FILL: u8 = 0x1C;
pub const ATTENTION_FILL: u8 = 0x38;
/// Opacity of a tile being dragged, and of a pinned tile pulled out far enough to be removed.
pub const DRAG_ALPHA: f32 = 0.92;
pub const REMOVE_ALPHA: f32 = 0.5;

/// Sound mark at the tile's lower corner: a rounded chip with a speaker.
pub const CHIP: f32 = 18.0;
pub const CHIP_R: f32 = 6.0;
pub const GLYPH_SOUND: &str = "\u{E767}";
pub const GLYPH_MUTED: &str = "\u{E74F}";
pub const GLYPH_APPS: &str = "\u{E71D}";
pub const GLYPH_TRASH: &str = "\u{E74D}";
pub const GLYPH_MORE: &str = "\u{E712}";

/// Cosine falloff of the hover magnification at `d` slots from the hovered tile: `1` at the tile,
/// `(MAG_NEIGHBOR - 1) / (MAG_PEAK - 1)` at ±1, `0` from ±2 on.
pub fn mag_falloff(d: usize) -> f32 {
    match d {
        0 => 1.0,
        1 => {
            // 0.5 · (1 + cos(π·d / R)) with R chosen so the ±1 neighbour lands on MAG_NEIGHBOR.
            let k = (MAG_NEIGHBOR - 1.0) / (MAG_PEAK - 1.0);
            let r = std::f32::consts::PI / (2.0 * k - 1.0).acos();
            0.5 * (1.0 + (std::f32::consts::PI / r).cos())
        }
        _ => 0.0,
    }
}

/// Magnification of tile `i` from every tile's hover amount (`0..=1`, spring driven): the
/// strongest contribution wins, so a glide between tiles never sums past [`MAG_PEAK`].
pub fn magnification(hover: &[f32], i: usize) -> f32 {
    let lo = i.saturating_sub(1);
    let hi = (i + 1).min(hover.len().saturating_sub(1));
    let mut m: f32 = 0.0;
    for (j, h) in hover.iter().enumerate().take(hi + 1).skip(lo) {
        m = m.max(h.clamp(0.0, 1.0) * mag_falloff(i.abs_diff(j)));
    }
    1.0 + (MAG_PEAK - 1.0) * m
}

/// Where a `with_transform(rect, scale, off)` puts `r` (scale about `rect`'s centre, then shift).
pub fn transformed(rect: Rect, r: Rect, scale: f32, (dx, dy): (f32, f32)) -> Rect {
    let (cx, cy) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    Rect::new(cx + (r.x - cx) * scale + dx, cy + (r.y - cy) * scale + dy, r.w * scale, r.h * scale)
}

/// What a tile shows inside its icon rect.
#[derive(Debug, Clone)]
pub enum TileArt {
    Icon(CachedIcon),
    /// Icon still loading (first 250 ms).
    Placeholder,
    Monogram { initial: char, color: u32 },
    Glyph { glyph: &'static str, ink: u32 },
    /// Screenshots: a pile topped by the newest capture.
    Pile(Option<CachedIcon>),
    /// A folder with an arrow into it.
    Downloads,
}

impl TileArt {
    fn sig(&self, h: &mut impl Hasher) {
        match self {
            Self::Icon(i) => (1u8, i.id).hash(h),
            Self::Placeholder => 2u8.hash(h),
            Self::Monogram { initial, color } => (3u8, initial, color).hash(h),
            Self::Glyph { glyph, ink } => (4u8, glyph, ink).hash(h),
            Self::Pile(i) => (5u8, i.as_ref().map(|i| i.id)).hash(h),
            Self::Downloads => 6u8.hash(h),
        }
    }
}

/// One tile as it should look this frame.
#[derive(Debug, Clone)]
pub struct TileView {
    pub key: TileKey,
    /// Current (spring) slot start along the main axis.
    pub main: f32,
    /// Resting slot start (hit region).
    pub rest: f32,
    pub lift: f32,
    /// Press squish (`<= 1`).
    pub scale: f32,
    /// Hover magnification (`1..=MAG_PEAK`) of the fill and icon only.
    pub magnify: f32,
    /// Hover feedback stays visible even when the user turns off zoom.
    pub wash: f32,
    pub alpha: f32,
    pub art: TileArt,
    /// Dark icon on a dark theme: a subtle `pill_bg` squircle behind it.
    pub plate: bool,
    /// Plate behind the active app, or one asking for attention (`0` = none).
    pub fill: u32,
    /// Running indicator `(width, color)`.
    pub indicator: Option<(f32, u32)>,
    /// Open window count (`0` = not running, `1` = single bar, `2+` = stacked multi-window pips).
    pub window_count: u8,
    /// Optional compact inline label drawn beneath the icon when `dock.show_labels` is enabled.
    pub inline_label: Option<std::sync::Arc<str>>,
    pub badge: u32,
    pub sound: Option<Sound>,
    /// Digit of the Win+1..9 shortcut, while Win is held.
    pub digit: Option<u8>,
    /// Keyboard focus ring.
    pub selected: bool,
    /// Luminous aura on launch / activation (`intensity == 0` draws nothing).
    pub aura: AuraFrame,
}

impl TileView {
    /// Visual signature: equal signatures paint identical pixels.
    pub fn sig(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.key.hash(&mut h);
        for v in [self.main, self.lift, self.scale, self.magnify, self.wash, self.alpha] {
            ((v * 64.0).round() as i32).hash(&mut h);
        }
        self.art.sig(&mut h);
        (self.plate, self.fill, self.badge, self.sound, self.digit, self.selected, self.window_count).hash(&mut h);
        self.inline_label.hash(&mut h);
        self.indicator.map(|(w, c)| (((w * 64.0).round()) as i32, c)).hash(&mut h);
        for v in [self.aura.intensity, self.aura.angle_deg, self.aura.bloom] {
            ((v * 256.0).round() as i32).hash(&mut h);
        }
        h.finish()
    }

    /// Everything this tile may paint this frame: its slot column from the screen edge to past
    /// the lifted icon, badge and aura.
    pub fn bounds(&self, g: &DockGeom) -> Rect {
        let pad = 4.0 + AURA_PAD;
        g.place(0.0, self.main - pad, MARGIN + g.thick + self.lift.max(0.0) + 8.0 + AURA_PAD, g.slot() + 2.0 * pad)
    }
}

/// The gliding label pill.
#[derive(Debug, Clone, PartialEq)]
pub struct LabelView {
    pub rect: Rect,
    pub text: std::sync::Arc<str>,
    pub alpha: f32,
}

impl LabelView {
    pub fn sig(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for v in [self.rect.x, self.rect.y, self.rect.w, self.rect.h, self.alpha] {
            ((v * 64.0).round() as i32).hash(&mut h);
        }
        self.text.hash(&mut h);
        h.finish()
    }
}

/// Body corner radius: the window radius, at most 22 and `0.4 * thickness`; square when flush.
pub fn surface_radius(tokens: &DesignTokens, g: &DockGeom) -> f32 {
    if g.flush {
        return 0.0;
    }
    tokens.window_radius.min(22.0).min(0.4 * g.body.w.min(g.body.h))
}

/// Builds the whole canvas. `shadow` = the baked 9-slice commands for `g.body`.
pub fn build(
    tokens: &DesignTokens,
    g: &DockGeom,
    tiles: &[TileView],
    dragged: Option<TileKey>,
    label: Option<&LabelView>,
    shadow: &[Cmd],
) -> Canvas<TileKey> {
    let mut c: Canvas<TileKey> = Canvas::new(tokens.clone(), None);
    let pal = c.pal;
    for cmd in shadow.iter().filter(|_| !g.flush) {
        c.push(cmd.clone());
    }
    let r = surface_radius(tokens, g);
    let hearth = tokens.theme == aether_types::ThemeName::Hearth;
    if g.flush {
        c.fill(g.body, 0.0, pal.bar_bg | 0xFF);
    } else if hearth {
        c.fill(g.body, r, pal.panel_bg);
        let rim = |a| ThemePalette::with_alpha(pal.text, a);
        c.grad_stroke(g.body, r, 1., 90., [(0., rim(128)), (0.32, rim(48)), (0.82, rim(26)), (1., pal.border)], false);
    } else {
        c.fill(g.body, r, ThemePalette::with_alpha(pal.panel_bg, 0xF0));
        c.stroke(g.body, r, ThemePalette::with_alpha(pal.border, 0x60), 1.0);
    }
    for s in &g.seps {
        c.fill(g.separator_rect(*s), 0.0, ThemePalette::with_alpha(pal.border, 0x80));
    }
    for t in tiles.iter().filter(|t| Some(t.key) != dragged) {
        draw_tile(&mut c, tokens, g, t);
    }
    for t in tiles.iter().filter(|t| Some(t.key) == dragged) {
        draw_tile(&mut c, tokens, g, t);
    }
    if let Some(l) = label.filter(|l| l.alpha > 0.01) {
        c.with_opacity(l.alpha, |c| {
            let ink = if hearth {
                c.fill(l.rect, LABEL_R, aether_types::HEARTH_PAPER.panel_bg);
                aether_types::HEARTH_PAPER.text
            } else {
                c.fill(l.rect, LABEL_R, tokens.surface_hi);
                c.stroke(l.rect, LABEL_R, pal.border, 1.0);
                pal.text
            };
            c.text(l.rect, l.text.clone(), FontRole::Body, ink, Align::Center);
        });
    }
    // Hit slots at rest geometry (motion never moves a click target).
    for t in tiles {
        c.hit(g.slot_rect(t.rest), t.key);
    }
    c
}

fn draw_tile(c: &mut Canvas<TileKey>, tokens: &DesignTokens, g: &DockGeom, t: &TileView) {
    let pal = c.pal;
    let ir = g.icon_rect(t.main, 0.0);
    let icon_r = (g.icon * 0.30).round();
    // A restrained wash follows the existing magnification spring. The slot,
    // indicator and hit region remain at rest as the artwork lifts.
    let hover = t.wash.clamp(0.0, 1.0);
    let pad = super::layout::plate_pad(g.icon);
    let plate = ir.inset(-pad, -pad);
    if t.fill & 0xFF > 0 {
        c.fill(plate, icon_r + pad, t.fill);
    }
    if hover > 0.01 && !t.selected {
        if tokens.theme == aether_types::ThemeName::Hearth {
            let glow = |a: f32| ThemePalette::with_alpha(pal.text, (hover * a) as u8);
            c.grad(plate, icon_r + pad, glow(10.), glow(36.), true);
        } else {
            c.fill(plate, icon_r + pad, ThemePalette::with_alpha(pal.text, (hover * 22.0) as u8));
        }
    }
    if t.selected {
        aether_ui::widgets::focus_ring(c, ir, icon_r, pal.accent);
    }
    let scale = (t.scale * t.magnify).clamp(0.5, MAG_PEAK);
    let off = g.inward(t.lift);
    c.with_opacity(t.alpha, |c| {
        c.with_transform(ir, scale, off, |c| {
            if t.plate {
                c.fill(ir, icon_r, pal.pill_bg);
            }
            draw_art(c, tokens, &t.art, ir, icon_r);
        });
        // Text never scales: the monogram letter, inline label and badge draw at 1:1.
        let moved = transformed(ir, ir, scale, off);
        // Only while it blooms: at rest the plate and the indicator already mark the active app.
        if t.aura.intensity > 0.0 && t.aura.bloom > 0.0 {
            // Rim on the icon edge; the bloom is softened so it stays inside the tile bounds.
            let aura = AuraFrame { bloom: t.aura.bloom * AURA_BLOOM_SCALE, ..t.aura };
            let rect = moved.inset(1.0, 1.0);
            let r = (icon_r * scale).min(0.4 * rect.w.min(rect.h));
            aether_ui::widgets::draw_luminous_aura(c, rect, r, aura, true);
        }
        if let TileArt::Monogram { initial, color } = &t.art {
            c.text(moved, initial.to_string(), FontRole::Title, *color, Align::Center);
        }
        // Marks stand clear of the artwork: a rim in the Dock's own color separates them.
        let rim = if g.flush { pal.bar_bg | 0xFF } else { ThemePalette::with_alpha(pal.panel_bg, 0xFF) };
        // While Win is held the digit is the only mark: next to an unread count it would read as one number.
        let (badge, sound) = if t.digit.is_some() { (0, None) } else { (t.badge, t.sound) };
        if let Some(sound) = sound {
            let r = sound_rect(moved);
            c.fill(r.inset(-MARK_RIM, -MARK_RIM), CHIP_R + MARK_RIM, rim);
            c.fill(r, CHIP_R, tokens.surface_hi);
            let (glyph, ink) = match sound {
                Sound::Playing => (GLYPH_SOUND, pal.text),
                Sound::Muted => (GLYPH_MUTED, pal.muted),
            };
            c.text(r, glyph, FontRole::Icon, ink, Align::Center);
        }
        if let Some(d) = t.digit {
            let r = digit_rect(moved);
            c.fill(r.inset(-MARK_RIM, -MARK_RIM), CHIP_R + MARK_RIM, rim);
            c.fill(r, CHIP_R, tokens.surface_hi);
            c.text(r, d.to_string(), FontRole::BodyBold, pal.text, Align::Center);
        }
        if let Some((b, text)) = badge_rect(moved, badge) {
            c.fill(b.inset(-MARK_RIM, -MARK_RIM), BADGE_R + MARK_RIM, rim);
            c.fill(b, BADGE_R, pal.accent);
            c.text(b, text, FontRole::Small, tokens.on_accent, Align::Center);
        }
        if g.show_labels() {
            if let Some(lbl) = &t.inline_label {
                let ink = if t.indicator.is_some() { pal.text } else { pal.muted };
                c.text(g.inline_label_rect(t.main), lbl.clone(), FontRole::Small, ink, Align::Center);
            }
        }
    });
    if let Some((w, color)) = t.indicator.filter(|(w, _)| *w > 0.5) {
        let start = t.main + g.slot() * 0.5;
        for (at, len, first) in indicator_bars(w, t.window_count) {
            c.fill(g.indicator_rect(start + at, len), IND_R, if first { color } else { ThemePalette::with_alpha(color, 0xA0) });
        }
    }
}

/// Indicator bars `(centre offset, length, main)` for a running app: one bar for one window, equal
/// pips for up to three. The active app's first bar grows with `w` (8 at rest, 16 active).
pub fn indicator_bars(w: f32, windows: u8) -> Vec<(f32, f32, bool)> {
    use super::layout::{IND_ACTIVE, IND_INACTIVE};
    let pips = windows.clamp(1, 3) as usize - 1;
    if pips == 0 {
        return vec![(0.0, w, true)];
    }
    let grow = ((w - IND_INACTIVE) / (IND_ACTIVE - IND_INACTIVE)).clamp(0.0, 1.0);
    let lead = PIP + PIP * grow;
    let total = lead + pips as f32 * (PIP + PIP_GAP);
    let mut at = -total * 0.5;
    let mut out = Vec::with_capacity(pips + 1);
    for i in 0..=pips {
        let len = if i == 0 { lead } else { PIP };
        out.push((at + len * 0.5, len, i == 0 || grow == 0.0));
        at += len + PIP_GAP;
    }
    out
}

fn draw_art(c: &mut Canvas<TileKey>, tokens: &DesignTokens, art: &TileArt, ir: Rect, icon_r: f32) {
    let pal = c.pal;
    match art {
        TileArt::Icon(ic) => c.bitmap_rounded(ir, icon_r, BitmapData { key: ic.id, width: ic.width, height: ic.height, bgra: ic.bgra.clone() }),
        TileArt::Placeholder => c.fill(ir, icon_r, pal.pill_bg),
        // The letter is drawn unscaled by `draw_tile`.
        TileArt::Monogram { color, .. } => c.fill(ir, icon_r, if tokens.theme == aether_types::ThemeName::Hearth {
            tokens.surface_hi
        } else { ThemePalette::with_alpha(*color, 0x38) }),
        TileArt::Glyph { glyph, ink } => {
            c.fill(ir, icon_r, pal.pill_bg);
            if *glyph == GLYPH_APPS {
                crate::hearth::crystal(ir.x + ir.w*0.5, ir.y + ir.h*0.5, ir.w*0.34, |a,b| {
                    c.line(a,b,pal.accent,(ir.w*0.065).max(1.4));
                });
            } else {
                c.text(ir, *glyph, FontRole::Icon, *ink, Align::Center);
            }
        }
        TileArt::Pile(front) => {
            let [back, mid, card] = pile_rects(ir);
            let r = (ir.w * 0.09).round();
            c.fill(back, r, ThemePalette::with_alpha(pal.text, 0x14));
            c.fill(mid, r, ThemePalette::with_alpha(pal.text, 0x26));
            match front {
                Some(ic) => {
                    let f = fit_rect(card, ic.width, ic.height);
                    c.bitmap_rounded(f, r, BitmapData { key: ic.id, width: ic.width, height: ic.height, bgra: ic.bgra.clone() });
                }
                None => {
                    c.fill(card, r, pal.pill_bg);
                    c.text(card, super::state::StackKind::Screenshots.glyph(), FontRole::Icon, pal.muted, Align::Center);
                }
            }
        }
        TileArt::Downloads => draw_downloads(c, tokens, ir),
    }
}

/// Downloads folder in the theme's accent: a solid shape, so it holds its own next to app icons.
fn draw_downloads(c: &mut Canvas<TileKey>, tokens: &DesignTokens, ir: Rect) {
    let s = ir.w;
    let at = |x: f32, y: f32, w: f32, h: f32| Rect::new(ir.x + s * x, ir.y + s * y, s * w, s * h);
    let accent = c.pal.accent | 0xFF;
    let back = mix(accent, tokens.on_accent | 0xFF, 0.28);
    c.fill(at(0.04, 0.12, 0.46, 0.30), s * 0.09, back);
    c.fill(at(0.04, 0.21, 0.92, 0.50), s * 0.10, back);
    c.fill(at(0.04, 0.30, 0.92, 0.58), s * 0.12, accent);
    let ink = tokens.on_accent | 0xFF;
    let w = (s * 0.075).max(2.0);
    let (cx, tip) = (ir.x + s * 0.5, ir.y + s * 0.70);
    let head = s * 0.115;
    c.fill(Rect::new(cx - w * 0.5, ir.y + s * 0.42, w, tip - ir.y - s * 0.42), w * 0.4, ink);
    for side in [-1.0, 1.0] {
        c.line((cx + side * head, tip - head), (cx - side * w * 0.35, tip + w * 0.35), ink, w);
    }
}

/// Unseen badge at the tile's top-right corner on the inner side: rect and label (`9+` caps it).
pub fn badge_rect(tile: Rect, count: u32) -> Option<(Rect, String)> {
    if count == 0 {
        return None;
    }
    let text = if count > 9 { "9+".to_string() } else { count.to_string() };
    let w = BADGE_H + (text.chars().count() as f32 - 1.0) * 6.0;
    Some((Rect::new(tile.right() - w + 4.0, tile.y - 2.0, w, BADGE_H), text))
}

/// Shortcut digit at the tile's top-left corner.
pub fn digit_rect(tile: Rect) -> Rect {
    Rect::new(tile.x - 5.0, tile.y - 3.0, CHIP, CHIP)
}

/// Sound mark at the tile's bottom-right corner, opposite the badge.
pub fn sound_rect(tile: Rect) -> Rect {
    Rect::new(tile.right() - CHIP + 5.0, tile.bottom() - CHIP + 3.0, CHIP, CHIP)
}

/// Screenshots pile inside a tile: back layer, middle layer, front card (offset up and right).
pub fn pile_rects(tile: Rect) -> [Rect; 3] {
    let card = Rect::new(tile.x + tile.w * 0.06, tile.y + tile.h * 0.26, tile.w * 0.80, tile.h * 0.54);
    let shifted = |k: f32| Rect::new(card.x + tile.w * 0.05 * k, card.y - tile.h * 0.08 * k, card.w, card.h);
    [shifted(2.0), shifted(1.0), card]
}

/// `w`×`h` fitted inside `r`, anchored bottom-left so the pile layers peek out top-right.
pub fn fit_rect(r: Rect, w: u32, h: u32) -> Rect {
    if w == 0 || h == 0 || r.h <= 0.0 {
        return r;
    }
    let a = w as f32 / h as f32;
    let (fw, fh) = if r.w / r.h > a { (r.h * a, r.h) } else { (r.w, r.w / a) };
    Rect::new(r.x, r.bottom() - fh, fw, fh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::layout::{compute, Screen, IND_ACTIVE, LIFT};
    use crate::dock::state::{Section, StackKind, Tile};
    use aether_types::DockPosition;
    use std::sync::Arc;
    use windows::Win32::Foundation::RECT;

    fn icon(id: u64) -> CachedIcon {
        CachedIcon { id, width: 2, height: 2, bgra: Arc::from(vec![255u8; 16]) }
    }

    fn scene(pos: DockPosition) -> (DockGeom, Canvas<TileKey>) {
        let tiles = vec![
            Tile { key: TileKey::Apps, section: Section::Running, group: None, pinned: false },
            Tile { key: TileKey::App(1), section: Section::Running, group: Some(0), pinned: true },
            Tile { key: TileKey::App(2), section: Section::Running, group: Some(1), pinned: false },
            Tile { key: TileKey::Stack(StackKind::Downloads), section: Section::Utility, group: None, pinned: false },
            Tile { key: TileKey::Stack(StackKind::Screenshots), section: Section::Utility, group: None, pinned: false },
            Tile { key: TileKey::Trash, section: Section::Utility, group: None, pinned: false },
        ];
        let screen = Screen { work: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, dpi: 144, seam: false };
        let g = compute(&tiles, screen, pos, 48.0, 0);
        let tokens = DesignTokens::from_config(&aether_types::Config::default());
        let arts = [
            TileArt::Glyph { glyph: GLYPH_APPS, ink: 1 },
            TileArt::Icon(icon(7)),
            TileArt::Monogram { initial: 'A', color: 3 },
            TileArt::Downloads,
            TileArt::Pile(Some(icon(11))),
            TileArt::Glyph { glyph: GLYPH_TRASH, ink: 2 },
        ];
        let views: Vec<TileView> = g
            .tiles
            .iter()
            .zip(arts)
            .enumerate()
            .map(|(i, ((t, m), art))| TileView {
                key: t.key,
                main: *m,
                rest: *m,
                lift: if i == 1 { LIFT } else { 0.0 },
                scale: 1.0 - PRESS_SQUISH * f32::from(u8::from(i == 2)),
                wash: if i == 1 { 1.0 } else { 0.0 },
                magnify: if i == 1 { MAG_PEAK } else { 1.0 },
                alpha: if i == 2 { DRAG_ALPHA } else { 1.0 },
                art,
                plate: i == 1,
                fill: if i == 2 { 0xFFFF_FF1C } else { 0 },
                indicator: (i == 1 || i == 2).then_some((IND_ACTIVE, 5)),
                window_count: if i == 2 { 3 } else if i == 1 { 2 } else { 0 },
                inline_label: None,
                badge: if i == 4 { 3 } else { 0 },
                sound: (i == 1).then_some(Sound::Playing),
                digit: (i == 2).then_some(9),
                selected: i == 0,
                // The lifted, magnified tile is mid-bloom (worst case for its bounds).
                aura: if i == 1 { AuraFrame { intensity: 1.0, angle_deg: 40.0, bloom: 1.0 } } else { AuraFrame::default() },
            })
            .collect();
        let label = LabelView { rect: g.label_rect(g.tiles[1].1 + g.slot() * 0.5, 120.0), text: "Terminal".into(), alpha: 1.0 };
        let shadow = aether_ui::shadow::BakedShadow::new(30, 144, 1.0).cmds(g.body);
        let c = build(&tokens, &g, &views, Some(TileKey::App(2)), Some(&label), &shadow);
        (g, c)
    }

    #[test]
    fn native_dock_pinned_hover_and_keyboard_focus() {
        use aether_types::{Config, ThemeName};
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        for (theme, name, position, dpi, zoom, labels) in [
            (ThemeName::Hearth, "hearth", DockPosition::Bottom, 96, 7, true),
            (ThemeName::Hearth, "hearth-keyboard", DockPosition::Bottom, 96, 0, false),
            (ThemeName::Snow, "pointer", DockPosition::Bottom, 96, 7, true),
            (ThemeName::Glacier, "keyboard", DockPosition::Bottom, 96, 0, false),
            (ThemeName::Glacier, "vertical", DockPosition::Left, 144, 15, false),
            (ThemeName::Hearth, "flush-hearth", DockPosition::Right, 96, 0, false),
            (ThemeName::Snow, "flush-left", DockPosition::Left, 96, 15, false),
            (ThemeName::Snow, "flush-right", DockPosition::Right, 144, 0, false),
            (ThemeName::Snow, "large-text", DockPosition::Bottom, 192, 0, true),
            (ThemeName::Hearth, "large-text-numbers", DockPosition::Bottom, 192, 0, false),
        ] {
            let mut cfg = Config { theme, ..Default::default() };
            if name.starts_with("large-text") {
                cfg.typography.ui_scale = 1.35;
            }
            let tokens = DesignTokens::from_config(&cfg);
            let p = tokens.palette;
            let apps = [("Files", p.accent), ("Notes", p.ok), ("Mail", p.warn), ("Terminal", tokens.accent2)];
            let mut tiles = vec![Tile { key: TileKey::Apps, section: Section::Running, group: None, pinned: false }];
            for (i, section) in [(0, Section::Running), (2, Section::Running), (3, Section::Running), (1, Section::Pinned)] {
                tiles.push(Tile { key: TileKey::App((i + 1) as _), section, group: Some(i), pinned: true });
            }
            tiles.push(Tile { key: TileKey::Stack(StackKind::Downloads), section: Section::Utility, group: None, pinned: false });
            if theme != ThemeName::Hearth {
                tiles.push(Tile { key: TileKey::Trash, section: Section::Utility, group: None, pinned: false });
            }
            let screen = Screen { work: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, dpi, seam: false };
            let g = super::super::layout::compute_with_labels(&tiles, screen, position, match name {
                "keyboard" => 60.,
                "vertical" => 20.,
                _ => 48.,
            }, 0, if labels { super::super::layout::label_strip(tokens.small_size) } else { 0. }, name.starts_with("flush"));
            let views: Vec<_> = g.tiles.iter().enumerate().map(|(i, (t, m))| {
                let (art, label) = match t.group {
                    Some(idx) => {
                        let (name, color) = apps[idx];
                        (TileArt::Monogram { initial: name.chars().next().unwrap(), color }, name)
                    }
                    None if i == 0 => (TileArt::Glyph { glyph: GLYPH_APPS, ink: p.text }, "Apps"),
                    None if t.key == TileKey::Trash => (TileArt::Glyph { glyph: GLYPH_TRASH, ink: p.muted }, "Trash"),
                    None => (TileArt::Downloads, "Downloads"),
                };
                let wash = if zoom > 0 { mag_falloff(i.abs_diff(3)) } else { 0. };
                let open = t.group.is_some() && t.section == Section::Running;
                TileView {
                    key: t.key, main: *m, rest: *m, lift: if i == 3 && zoom > 0 { LIFT } else { 0. }, scale: 1.,
                    wash, magnify: 1. + wash * zoom as f32 * 0.01, alpha: 1., art, plate: false, fill: if open && i == 3 { ThemePalette::with_alpha(p.text, ACTIVE_FILL) } else { 0 },
                    indicator: open.then_some((if i == 3 { IND_ACTIVE } else { 8. }, if i == 3 { p.accent } else { p.muted })),
                    window_count: if i == 3 { 2 } else { u8::from(open) }, inline_label: labels.then(|| Arc::from(label)),
                    badge: if i == 1 { 3 } else { 0 }, sound: match i { 2 => Some(Sound::Playing), 4 => Some(Sound::Muted), _ => None },
                    digit: name.ends_with("numbers").then(|| crate::dock::state::digit_of(&tiles, t.key)).flatten(),
                    selected: zoom == 0 && i == 2, aura: AuraFrame::default(),
                }
            }).collect();
            let shadow = if g.flush { aether_ui::shadow::BakedShadow::new(30, dpi, 1.0).cmds(g.body) } else { Vec::new() };
            let c = build(&tokens, &g, &views, None, None, &shadow);
            if g.flush {
                // One opaque square strip is the whole surface: no shadow below it, no frame on it.
                assert!(matches!(&c.cmds[0], Cmd::FillRect { rect, radius, .. } if *rect == g.body && *radius == 0.0), "{name}");
                assert!(!c.cmds.iter().any(|c| matches!(c, Cmd::StrokeRect { rect, .. } | Cmd::GradStrokeRect { rect, .. } if *rect == g.body)), "{name}");
            }
            for (r, key) in &c.hits {
                assert_eq!(aether_ui::scene::hit_test(&c.hits, (r.x + r.w * 0.5, r.y + r.h * 0.5)), Some(*key));
            }
            crate::d2d::review_scene(&gfx, &tokens, &c.cmds, g.canvas, dpi, &format!("dock-{name}"));
        }
    }

    #[test]
    fn marks_read_clearly_in_every_theme() {
        use crate::launcher_widgets::contrast_ratio;
        for theme in aether_types::ThemeName::all() {
            let t = DesignTokens::from_config(&aether_types::Config { theme: *theme, ..Default::default() });
            let chip = t.surface_hi | 0xFF;
            for (what, ratio, least) in [
                ("digit", contrast_ratio(t.palette.text, chip), 4.5),
                ("unread", contrast_ratio(t.on_accent, t.palette.accent), 4.5),
                ("muted", contrast_ratio(t.palette.muted, chip), 3.0),
            ] {
                assert!(ratio >= least, "{theme:?} {what}: {ratio:.2}");
            }
        }
    }

    #[test]
    fn scenes_clamp_every_radius_and_stay_in_the_canvas() {
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            let (g, c) = scene(pos);
            assert_eq!(c.hits.len(), g.tiles.len());
            let mut rects = 0;
            for cmd in &c.cmds {
                let (rect, radius) = match cmd {
                    Cmd::FillRect { rect, radius, .. } | Cmd::StrokeRect { rect, radius, .. } | Cmd::GradRect { rect, radius, .. } => (*rect, *radius),
                    Cmd::BitmapRounded { rect, radius, .. } | Cmd::GradStrokeRect { rect, radius, .. } => (*rect, *radius),
                    _ => continue,
                };
                rects += 1;
                assert!(radius <= 0.4 * rect.w.min(rect.h) + 1e-3, "{pos:?}: radius {radius} on {rect:?}");
            }
            assert!(rects > 10);
        }
    }

    #[test]
    fn zero_circles_in_dock_sources() {
        // Split literals so this test never matches itself.
        let banned = [
            concat!("Arc", "Segment"),
            concat!("Create", "Ellipse", "Geometry"),
            concat!("Draw", "Ellipse"),
            concat!("Fill", "Ellipse"),
            concat!("D2D1_", "ELLIPSE"),
            concat!("Arc", "Gauge"),
            concat!("arc_", "geometry"),
            concat!("SetLayered", "WindowAttributes"),
            concat!("Shadow", "Host"),
            concat!("File ", "Pilot\""),
        ];
        let sources = [
            include_str!("mod.rs"),
            include_str!("window.rs"),
            include_str!("icons.rs"),
            include_str!("state.rs"),
            include_str!("layout.rs"),
            include_str!("render.rs"),
            include_str!("input.rs"),
            include_str!("drag.rs"),
            include_str!("drop.rs"),
            include_str!("stacks.rs"),
            include_str!("activity.rs"),
            include_str!("thumbs.rs"),
            include_str!("menu.rs"),
            include_str!("placement.rs"),
            include_str!("../autohide.rs"),
            include_str!("../hot_corners.rs"),
        ];
        for src in sources {
            for b in banned {
                assert!(!src.contains(b), "dock source contains {b}");
            }
        }
        assert!(BADGE_R <= 0.4 * BADGE_H && IND_R <= 0.4 * crate::dock::layout::IND_H + 1e-6);
    }

    #[test]
    fn a_blooming_aura_stays_inside_its_tile_bounds() {
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            let (g, c) = scene(pos);
            let main = g.tiles[1].1;
            let view = TileView {
                key: g.tiles[1].0.key,
                main,
                rest: main,
                lift: LIFT,
                scale: 1.0,
                magnify: MAG_PEAK,
                wash: 1.0,
                alpha: 1.0,
                art: TileArt::Placeholder,
                plate: false,
                fill: 0,
                indicator: None,
                window_count: 0,
                inline_label: None,
                badge: 0,
                sound: None,
                digit: None,
                selected: false,
                aura: AuraFrame { intensity: 1.0, angle_deg: 0.0, bloom: 1.0 },
            };
            let b = view.bounds(&g);
            let strokes: Vec<(Rect, f32)> = c
                .cmds
                .iter()
                .filter_map(|cmd| match cmd {
                    // The static Dock rim follows the whole body. Only tile
                    // strokes participate in the per-app bloom.
                    Cmd::GradStrokeRect { rect, width, .. } if *rect != g.body => Some((*rect, *width)),
                    _ => None,
                })
                .collect();
            assert_eq!(strokes.len(), 3, "{pos:?}: bloom, glow and rim");
            for (r, w) in strokes {
                let outer = r.inset(-w * 0.5, -w * 0.5);
                assert!(outer.x >= b.x - 0.5 && outer.y >= b.y - 0.5, "{pos:?}: {outer:?} outside {b:?}");
                assert!(outer.right() <= b.right() + 0.5 && outer.bottom() <= b.bottom() + 0.5, "{pos:?}: {outer:?} outside {b:?}");
            }
            // At rest (no bloom) the rim is static (squircle path, not live).
            let rest = TileView { aura: AuraFrame { intensity: 0.35, angle_deg: 0.0, bloom: 0.0 }, ..view.clone() };
            assert_ne!(rest.sig(), view.sig());
            assert_eq!(TileView { aura: AuraFrame::default(), ..view.clone() }.sig(), TileView { aura: AuraFrame::default(), ..view }.sig());
        }
    }

    #[test]
    fn signatures_track_visual_changes() {
        let (g, _) = scene(DockPosition::Left);
        let base = TileView {
            key: TileKey::App(1),
            main: 10.0,
            rest: 10.0,
            lift: 0.0,
            scale: 1.0,
            magnify: 1.0,
            wash: 0.0,
            alpha: 1.0,
            art: TileArt::Placeholder,
            plate: false,
            fill: 0,
            indicator: None,
            window_count: 0,
            inline_label: None,
            badge: 0,
            sound: None,
            digit: None,
            selected: false,
            aura: AuraFrame::default(),
        };
        let lifted = TileView { lift: 2.0, ..base.clone() };
        assert_ne!(base.sig(), lifted.sig());
        assert_eq!(base.sig(), TileView { rest: 99.0, ..base.clone() }.sig(), "hit geometry is not a visual change");
        let b = lifted.bounds(&g);
        assert!(b.contains((g.icon_rect(10.0, 2.0).x + 1.0, g.icon_rect(10.0, 2.0).y + 1.0)));
    }

    #[test]
    fn magnification_is_capped_and_falls_off_by_cosine() {
        assert!((magnification(&[0.0, 1.0, 0.0], 1) - MAG_PEAK).abs() < 1e-5);
        assert!((magnification(&[0.0, 1.0, 0.0], 0) - MAG_NEIGHBOR).abs() < 1e-4);
        assert!((magnification(&[0.0, 1.0, 0.0], 2) - MAG_NEIGHBOR).abs() < 1e-4);
        assert_eq!(magnification(&[1.0, 0.0, 0.0, 0.0], 3), 1.0, "±2 and beyond never scale");
        // A glide between two tiles never sums past the peak.
        for h in [0.0, 0.3, 0.5, 0.7, 1.0] {
            let hover = [h, 1.0 - h];
            for i in 0..2 {
                assert!(magnification(&hover, i) <= MAG_PEAK + 1e-6);
            }
        }
        assert!(magnification(&[], 0) == 1.0);
    }

    #[test]
    fn magnified_tiles_never_spread_neighbours_or_scale_text() {
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            for icon in (20..=60).map(|i| i as f32) {
                let tiles: Vec<Tile> = (0..5).map(|i| Tile { key: TileKey::App(i), section: Section::Running, group: Some(i as usize), pinned: false }).collect();
                let screen = Screen { work: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, dpi: 96, seam: false };
                let g = compute(&tiles, screen, pos, icon, 0);
                let hover = [0.0, 0.0, 1.0, 0.0, 0.0];
                let views: Vec<TileView> = g
                    .tiles
                    .iter()
                    .enumerate()
                    .map(|(i, (t, m))| TileView {
                        key: t.key,
                        main: *m,
                        rest: *m,
                        lift: if i == 2 { LIFT } else { 0.0 },
                        scale: 1.0,
                        magnify: magnification(&hover, i),
                        wash: hover[i],
                        alpha: 1.0,
                        art: TileArt::Monogram { initial: 'M', color: 3 },
                        plate: false,
                        fill: 0,
                        indicator: Some((IND_ACTIVE, 5)),
                        window_count: 1,
                        inline_label: None,
                        badge: 0,
                        sound: None,
                        digit: None,
                        selected: false,
                        aura: AuraFrame::default(),
                    })
                    .collect();
                let tokens = DesignTokens::from_config(&aether_types::Config::default());
                let c = build(&tokens, &g, &views, None, None, &[]);
                // Layout is untouched: hit slots sit at rest.
                for (i, (_, m)) in g.tiles.iter().enumerate() {
                    assert_eq!(c.hits[i].0, g.slot_rect(*m));
                }
                // Scaled icons stay inside their own slot (no overlap) and inside the canvas.
                let rects: Vec<Rect> = views.iter().map(|v| transformed(g.icon_rect(v.main, 0.0), g.icon_rect(v.main, 0.0), v.magnify, g.inward(v.lift))).collect();
                for w in rects.windows(2) {
                    let (a, b) = (w[0], w[1]);
                    let apart = if crate::dock::layout::is_vertical(pos) { a.bottom() <= b.y } else { a.right() <= b.x };
                    assert!(apart, "{pos:?} {icon}: {a:?} overlaps {b:?}");
                }
                for (v, r) in views.iter().zip(&rects) {
                    assert!(v.bounds(&g).contains((r.x + 0.01, r.y + 0.01)) && v.bounds(&g).contains((r.right() - 0.01, r.bottom() - 0.01)), "{pos:?}: {r:?}");
                    assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= g.canvas.0 && r.bottom() <= g.canvas.1);
                }
                // Every text command sits outside a transform.
                let mut depth = 0;
                for cmd in &c.cmds {
                    match cmd {
                        Cmd::PushTransform { scale, .. } => {
                            assert!(*scale <= MAG_PEAK + 1e-6);
                            depth += 1;
                        }
                        Cmd::PopTransform => depth -= 1,
                        Cmd::Text { .. } => assert_eq!(depth, 0, "text inside a scale transform"),
                        _ => {}
                    }
                }
            }
        }
    }

    #[test]
    fn indicators_stay_centred_and_even() {
        assert_eq!(indicator_bars(IND_ACTIVE, 1), [(0.0, 16.0, true)]);
        for (w, n) in [(8.0, 2), (8.0, 3), (12.0, 2), (16.0, 2), (16.0, 9)] {
            let bars = indicator_bars(w, n);
            assert_eq!(bars.len(), usize::from(n.min(3)), "at most three");
            let (a, b) = (bars[0], bars[bars.len() - 1]);
            assert!((a.0 - a.1 * 0.5 + b.0 + b.1 * 0.5).abs() < 1e-4, "{w} {n}: centred");
            assert!(bars.windows(2).all(|p| (p[1].0 - p[1].1 * 0.5 - p[0].0 - p[0].1 * 0.5 - PIP_GAP).abs() < 1e-4));
            if w == 8.0 {
                assert!(bars.iter().all(|p| p.1 == PIP && p.2), "inactive windows look alike");
            }
        }
    }

    #[test]
    fn stack_art_geometry() {
        let tile = Rect::new(20.0, 12.0, 48.0, 48.0);
        let (b, t) = badge_rect(tile, 3).unwrap();
        assert_eq!((t.as_str(), b.h), ("3", BADGE_H));
        assert_eq!(badge_rect(tile, 42).unwrap().1, "9+");
        assert!(badge_rect(tile, 0).is_none());
        let pile = pile_rects(tile);
        assert!(pile[0].y < pile[1].y && pile[1].y < pile[2].y);
        let f = fit_rect(pile[2], 160, 90);
        assert!((f.w / f.h - 160.0 / 90.0).abs() < 0.01 && f.bottom() == pile[2].bottom());
        for size in [20.0, 32.0, 48.0, 60.0] {
            let tile = Rect::new(20.0, 12.0, size, size);
            let tokens = DesignTokens::from_config(&aether_types::Config::default());
            let mut c: Canvas<TileKey> = Canvas::new(tokens.clone(), None);
            draw_downloads(&mut c, &tokens, tile);
            for cmd in &c.cmds {
                let r = cmd.bounds().unwrap();
                assert!(r.x >= tile.x && r.y >= tile.y && r.right() <= tile.right() && r.bottom() <= tile.bottom(), "{size}: {cmd:?}");
            }
        }
    }
}
