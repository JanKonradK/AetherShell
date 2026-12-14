//! Scene building for the Dock canvas (pure: no window, no DirectWrite), so every edge can be
//! rendered and checked in tests.
//!
//! Paint order: baked shadow · body (`panel_bg@0xF0`, 1 px `border@0x60`) · separators · tiles
//! (dragged tile last) · label pill. Rounded rects only; every radius is clamped to
//! `0.4 * min(w, h)` by the canvas.

use std::hash::{Hash, Hasher};

use aether_types::{DesignTokens, ThemePalette};
use aether_ui::icons::CachedIcon;
use aether_ui::scene::{Align, BitmapData, Canvas, Cmd, FontRole, Rect};
use aether_ui::AuraFrame;

use super::layout::{DockGeom, IND_R, LABEL_R, MARGIN};
use super::state::TileKey;

/// Extra room around a tile for its luminous aura (rim + softened bloom), in DIP.
pub const AURA_PAD: f32 = 6.0;
/// The Dock aura blooms at this share of a full surface bloom, so it stays inside [`AURA_PAD`].
pub const AURA_BLOOM_SCALE: f32 = 0.3;

/// Unseen badge: a rounded rect (never a circle).
pub const BADGE_H: f32 = 16.0;
pub const BADGE_R: f32 = 6.0;
/// Scale lost at a full press.
pub const PRESS_SQUISH: f32 = 0.08;
/// Hover magnification: scale of the hovered tile's fill and icon, and of its ±1 neighbours
/// (cosine falloff). Both stay inside the slot padding and the inner headroom, so neighbours never
/// spread and the layout never animates; text is never scaled.
pub const MAG_PEAK: f32 = 1.15;
pub const MAG_NEIGHBOR: f32 = 1.06;
/// Opacity of a tile being dragged, and of a pinned tile pulled out far enough to be removed.
pub const DRAG_ALPHA: f32 = 0.92;
pub const REMOVE_ALPHA: f32 = 0.5;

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
    /// Downloads: the newest (up to 3) file icons stacked, newest in front.
    Files(Vec<CachedIcon>),
}

impl TileArt {
    fn sig(&self, h: &mut impl Hasher) {
        match self {
            Self::Icon(i) => (1u8, i.id).hash(h),
            Self::Placeholder => 2u8.hash(h),
            Self::Monogram { initial, color } => (3u8, initial, color).hash(h),
            Self::Glyph { glyph, ink } => (4u8, glyph, ink).hash(h),
            Self::Pile(i) => (5u8, i.as_ref().map(|i| i.id)).hash(h),
            Self::Files(v) => (6u8, v.iter().map(|i| i.id).collect::<Vec<_>>()).hash(h),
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
    pub alpha: f32,
    pub art: TileArt,
    /// Dark icon on a dark theme: a subtle `pill_bg` squircle behind it.
    pub plate: bool,
    /// Running indicator `(width, color)`.
    pub indicator: Option<(f32, u32)>,
    /// Open window count (`0` = not running, `1` = single bar, `2+` = stacked multi-window pips).
    pub window_count: u8,
    /// Optional compact inline label drawn beneath the icon when `dock.show_labels` is enabled.
    pub inline_label: Option<std::sync::Arc<str>>,
    pub badge: u32,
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
        for v in [self.main, self.lift, self.scale, self.magnify, self.alpha] {
            ((v * 64.0).round() as i32).hash(&mut h);
        }
        self.art.sig(&mut h);
        (self.plate, self.badge, self.selected, self.window_count).hash(&mut h);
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

/// Body corner radius: the window radius, at most 22 and `0.4 * thickness`.
pub fn surface_radius(tokens: &DesignTokens, g: &DockGeom) -> f32 {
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
    for cmd in shadow {
        c.push(cmd.clone());
    }
    let r = surface_radius(tokens, g);
    c.fill(g.body, r, ThemePalette::with_alpha(pal.panel_bg, 0xF0));
    c.stroke(g.body, r, ThemePalette::with_alpha(pal.border, 0x60), 1.0);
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
            c.fill(l.rect, LABEL_R, tokens.surface_hi);
            c.stroke(l.rect, LABEL_R, pal.border, 1.0);
            c.text(l.rect, l.text.clone(), FontRole::Body, pal.text, Align::Center);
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
    let icon_r = (g.icon * 0.225).round();
    if t.selected {
        aether_ui::widgets::focus_ring(c, ir.inset(-2.0, -2.0), icon_r + 2.0, pal.accent);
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
        if t.aura.intensity > 0.0 {
            // Rim on the icon edge; the bloom is softened so it stays inside the tile bounds.
            let aura = AuraFrame { bloom: t.aura.bloom * AURA_BLOOM_SCALE, ..t.aura };
            let rect = moved.inset(1.0, 1.0);
            let r = (icon_r * scale).min(0.4 * rect.w.min(rect.h));
            aether_ui::widgets::draw_luminous_aura(c, rect, r, aura, t.aura.bloom > 0.0);
        }
        if let TileArt::Monogram { initial, color } = &t.art {
            c.text(moved, initial.to_string(), FontRole::Title, *color, Align::Center);
        }
        if let Some((b, text)) = badge_rect(moved, t.badge) {
            c.fill(b, BADGE_R, pal.accent);
            c.text(b, text, FontRole::Small, tokens.on_accent, Align::Center);
        }
        if g.show_labels {
            if let Some(lbl) = &t.inline_label {
                let ink = if t.indicator.is_some() { pal.text } else { pal.muted };
                c.text(g.inline_label_rect(t.main), lbl.clone(), FontRole::Small, ink, Align::Center);
            }
        }
    });
    if let Some((w, color)) = t.indicator.filter(|(w, _)| *w > 0.5) {
        let center = t.main + g.slot() * 0.5;
        if t.window_count >= 3 {
            let main_w = (w * 0.55).clamp(6.0, 11.0);
            let side_w = 3.5;
            let gap = 2.5;
            let total = side_w + gap + main_w + gap + side_w;
            let x0 = center - total * 0.5;
            let sec = ThemePalette::with_alpha(color, 0xA8);
            c.fill(g.place(MARGIN + super::layout::IND_OFF, x0, super::layout::IND_H, side_w), IND_R, sec);
            c.fill(g.place(MARGIN + super::layout::IND_OFF, x0 + side_w + gap, super::layout::IND_H, main_w), IND_R, color);
            c.fill(g.place(MARGIN + super::layout::IND_OFF, x0 + side_w + gap + main_w + gap, super::layout::IND_H, side_w), IND_R, sec);
        } else if t.window_count == 2 {
            let main_w = (w * 0.65).clamp(6.0, 12.0);
            let side_w = 4.0;
            let gap = 3.0;
            let total = main_w + gap + side_w;
            let x0 = center - total * 0.5;
            let sec = ThemePalette::with_alpha(color, 0xB4);
            c.fill(g.place(MARGIN + super::layout::IND_OFF, x0, super::layout::IND_H, main_w), IND_R, color);
            c.fill(g.place(MARGIN + super::layout::IND_OFF, x0 + main_w + gap, super::layout::IND_H, side_w), IND_R, sec);
        } else {
            c.fill(g.indicator_rect(center, w), IND_R, color);
        }
    }
}

fn draw_art(c: &mut Canvas<TileKey>, tokens: &DesignTokens, art: &TileArt, ir: Rect, icon_r: f32) {
    let pal = c.pal;
    match art {
        TileArt::Icon(ic) => c.bitmap(ir, ic.id, ic.width, ic.height, ic.bgra.clone()),
        TileArt::Placeholder => c.fill(ir, icon_r, pal.pill_bg),
        // The letter is drawn unscaled by `draw_tile`.
        TileArt::Monogram { color, .. } => c.fill(ir, icon_r, ThemePalette::with_alpha(*color, 0x38)),
        TileArt::Glyph { glyph, ink } => {
            c.fill(ir, icon_r, pal.pill_bg);
            c.text(ir, *glyph, FontRole::Icon, *ink, Align::Center);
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
        TileArt::Files(icons) if !icons.is_empty() => {
            let rects = file_stack_rects(ir, icons.len());
            for (ic, r) in icons.iter().zip(rects) {
                c.bitmap(r, ic.id, ic.width, ic.height, ic.bgra.clone());
            }
        }
        TileArt::Files(_) => {
            c.fill(ir, icon_r, pal.pill_bg);
            c.text(ir, super::state::StackKind::Downloads.glyph(), FontRole::Icon, pal.muted, Align::Center);
        }
    }
    let _ = tokens;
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

/// Screenshots pile inside a tile: back layer, middle layer, front card (offset up and right).
pub fn pile_rects(tile: Rect) -> [Rect; 3] {
    let card = Rect::new(tile.x + tile.w * 0.06, tile.y + tile.h * 0.26, tile.w * 0.80, tile.h * 0.54);
    let shifted = |k: f32| Rect::new(card.x + tile.w * 0.05 * k, card.y - tile.h * 0.08 * k, card.w, card.h);
    [shifted(2.0), shifted(1.0), card]
}

/// Downloads stack: `n` (≤ 3) file icons fanned up and right, the newest (last) in front.
pub fn file_stack_rects(tile: Rect, n: usize) -> Vec<Rect> {
    let n = n.clamp(1, 3);
    let side = tile.w * 0.72;
    let step = (tile.w - side) / 2.0;
    let spread = step * (n - 1) as f32;
    let (x0, y0) = (tile.x + (tile.w - side - spread) * 0.5, tile.y + (tile.h - side - spread) * 0.5);
    (0..n)
        .map(|i| {
            let k = (n - 1 - i) as f32;
            Rect::new(x0 + spread - step * k, y0 + step * k, side, side)
        })
        .collect()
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
            Tile { key: TileKey::Apps, section: Section::Pinned, group: None, running: false },
            Tile { key: TileKey::App(1), section: Section::Pinned, group: Some(0), running: true },
            Tile { key: TileKey::App(2), section: Section::Running, group: Some(1), running: true },
            Tile { key: TileKey::Stack(StackKind::Downloads), section: Section::Utility, group: None, running: false },
            Tile { key: TileKey::Stack(StackKind::Screenshots), section: Section::Utility, group: None, running: false },
            Tile { key: TileKey::Trash, section: Section::Utility, group: None, running: false },
        ];
        let screen = Screen { work: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, dpi: 144, seam: false };
        let g = compute(&tiles, screen, pos, 48.0, 0);
        let tokens = DesignTokens::from_config(&aether_types::Config::default());
        let arts = [
            TileArt::Glyph { glyph: GLYPH_APPS, ink: 1 },
            TileArt::Icon(icon(7)),
            TileArt::Monogram { initial: 'A', color: 3 },
            TileArt::Files(vec![icon(8), icon(9), icon(10)]),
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
                magnify: if i == 1 { MAG_PEAK } else { 1.0 },
                alpha: if i == 2 { DRAG_ALPHA } else { 1.0 },
                art,
                plate: i == 1,
                indicator: (i == 1 || i == 2).then_some((IND_ACTIVE, 5)),
                window_count: if i == 2 { 3 } else if i == 1 { 2 } else { 0 },
                inline_label: None,
                badge: if i == 4 { 3 } else { 0 },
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
            include_str!("menu.rs"),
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
                alpha: 1.0,
                art: TileArt::Placeholder,
                plate: false,
                indicator: None,
                window_count: 0,
                inline_label: None,
                badge: 0,
                selected: false,
                aura: AuraFrame { intensity: 1.0, angle_deg: 0.0, bloom: 1.0 },
            };
            let b = view.bounds(&g);
            let strokes: Vec<(Rect, f32)> = c
                .cmds
                .iter()
                .filter_map(|cmd| match cmd {
                    Cmd::GradStrokeRect { rect, width, .. } => Some((*rect, *width)),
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
            alpha: 1.0,
            art: TileArt::Placeholder,
            plate: false,
            indicator: None,
            window_count: 0,
            inline_label: None,
            badge: 0,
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
            for icon in crate::dock::layout::ICON_SIZES {
                let tiles: Vec<Tile> = (0..5).map(|i| Tile { key: TileKey::App(i), section: Section::Running, group: Some(i as usize), running: true }).collect();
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
                        alpha: 1.0,
                        art: TileArt::Monogram { initial: 'M', color: 3 },
                        plate: false,
                        indicator: Some((IND_ACTIVE, 5)),
                        window_count: 1,
                        inline_label: None,
                        badge: 0,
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
        let files = file_stack_rects(tile, 3);
        assert_eq!(files.len(), 3);
        for r in &files {
            assert!(r.x >= tile.x - 0.01 && r.y >= tile.y - 0.01 && r.right() <= tile.right() + 0.01 && r.bottom() <= tile.bottom() + 0.01);
        }
        assert!(files[2].x > files[0].x && files[2].y < files[0].y, "newest in front, fanned up-right");
        assert_eq!(file_stack_rects(tile, 1).len(), 1);
    }
}
