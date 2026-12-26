//! Wallpaper glass: a blurred, tone-mapped copy of each display's wallpaper that surfaces sample at
//! their own screen position, so separate windows of one sheet join without a seam.
//!
//! Everything is computed once per wallpaper on a worker ([`build`]) and toned once per theme
//! ([`publish`]). Drawing a pane is one bitmap-brush fill: no layer, no effect graph, no live
//! blur, no GPU. The tone map caps luminance, so ink keeps its contrast over any picture.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use aether_types::{DesignTokens, SurfaceStyle, ThemePalette};
use parking_lot::RwLock;

use crate::present::RectPx;
use crate::scene::{BitmapData, Cmd, Rect};

/// Blur grid: one cell per 16 px of the display.
const CELL: i32 = 16;
/// Published panes hold one texel per 4 px; the blur is far wider, so upsampling is invisible.
const TEXEL: i32 = 4;
/// Box radius in cells. Three passes approximate a Gaussian of about 55 px.
const BOX: usize = 3;
/// Brightest (dark themes) grey a pane may reach before the contrast cap applies.
const MAX_GREY: f32 = 0.34;

/// How the wallpaper is laid out on a display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    Fill,
    Fit,
    Stretch,
    Tile,
    Center,
}

/// Decoded opaque picture, tightly packed RGB.
pub struct Picture<'a> {
    pub width: u32,
    pub height: u32,
    pub rgb: &'a [u8],
}

/// Blurred wallpaper of one display before toning.
#[derive(Clone)]
pub struct Backdrop {
    rect: RectPx,
    cols: usize,
    rows: usize,
    /// Linear-light RGB per cell.
    cells: Arc<[[f32; 3]]>,
}

/// The part of a bitmap a resolved [`Cmd::Frost`] shows, in bitmap pixels.
/// (An unfolding panel also fades ordinary pictures through one, see `overlay::unfold`.)
#[derive(Debug, Clone)]
pub struct Pane {
    pub src: Rect,
    pub bitmap: Arc<BitmapData>,
    /// Opacity `0..=1`.
    pub alpha: f32,
}

struct Published {
    backdrop: Backdrop,
    glass: Arc<BitmapData>,
}

#[derive(Default)]
struct State {
    sources: Vec<Backdrop>,
    tone: Option<Tone>,
    panes: Vec<Published>,
}

static STATE: RwLock<State> = RwLock::new(State { sources: Vec::new(), tone: None, panes: Vec::new() });
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// Changes whenever published pixels change (dirty tracking).
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Whether `tokens` ask for wallpaper glass.
pub fn wanted(tokens: &DesignTokens) -> bool {
    tokens.surface_style == SurfaceStyle::Glass
}

fn to_linear(v: f32) -> f32 {
    if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn to_srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// Maps a display pixel to picture coordinates; `None` where the background colour shows.
struct Mapper {
    sx: f32,
    sy: f32,
    ox: f32,
    oy: f32,
    iw: f32,
    ih: f32,
    tile: bool,
}

impl Mapper {
    /// `origin` is the display's offset inside the `(w, h)` area the picture is fitted to.
    fn new(fit: Fit, (iw, ih): (u32, u32), (w, h): (i32, i32), origin: (i32, i32)) -> Self {
        let (iw, ih, w, h) = (iw.max(1) as f32, ih.max(1) as f32, w.max(1) as f32, h.max(1) as f32);
        let (kx, ky) = match fit {
            Fit::Fill => { let k = (w / iw).max(h / ih); (k, k) }
            Fit::Fit => { let k = (w / iw).min(h / ih); (k, k) }
            Fit::Stretch => (w / iw, h / ih),
            Fit::Tile | Fit::Center => (1.0, 1.0),
        };
        let tile = fit == Fit::Tile;
        let (left, top) = if tile { (0.0, 0.0) } else { ((w - iw * kx) * 0.5, (h - ih * ky) * 0.5) };
        Self { sx: 1.0 / kx, sy: 1.0 / ky, ox: origin.0 as f32 - left, oy: origin.1 as f32 - top, iw, ih, tile }
    }

    fn at(&self, x: f32, y: f32) -> Option<(f32, f32)> {
        let (mut u, mut v) = ((x + self.ox) * self.sx, (y + self.oy) * self.sy);
        if self.tile {
            (u, v) = (u.rem_euclid(self.iw), v.rem_euclid(self.ih));
        }
        (u >= 0.0 && v >= 0.0 && u < self.iw && v < self.ih).then_some((u, v))
    }
}

/// Samples, blurs and crops `pic` for the display at `rect`. `area` is what the picture is fitted
/// to: the display itself, or the virtual desktop when it spans. Runs on a worker.
pub fn build(pic: &Picture<'_>, fit: Fit, rect: RectPx, area: RectPx, background: [u8; 3]) -> Option<Backdrop> {
    let (w, h) = (rect.width(), rect.height());
    let (iw, ih) = (pic.width as usize, pic.height as usize);
    if w <= 0 || h <= 0 || iw == 0 || ih == 0 || pic.rgb.len() < iw * ih * 3 {
        return None;
    }
    let map = Mapper::new(fit, (pic.width, pic.height), (area.width(), area.height()), (rect.l - area.l, rect.t - area.t));
    let texel = |x: usize, y: usize| {
        let o = (y.min(ih - 1) * iw + x.min(iw - 1)) * 3;
        [pic.rgb[o], pic.rgb[o + 1], pic.rgb[o + 2]]
    };
    let mut lut = [0.0f32; 256];
    for (i, v) in lut.iter_mut().enumerate() {
        *v = to_linear(i as f32 / 255.0);
    }

    let (cols, rows) = (((w + CELL - 1) / CELL) as usize, ((h + CELL - 1) / CELL) as usize);
    let mut cells = vec![[0.0f32; 3]; cols * rows];
    // 8 x 8 samples per cell: the wide blur removes what is left of the aliasing.
    const N: i32 = 8;
    let step = CELL as f32 / N as f32;
    for (i, cell) in cells.iter_mut().enumerate() {
        let (cx, cy) = ((i % cols) as f32 * CELL as f32, (i / cols) as f32 * CELL as f32);
        for j in 0..N * N {
            let (x, y) = (cx + ((j % N) as f32 + 0.5) * step, cy + ((j / N) as f32 + 0.5) * step);
            let p = map.at(x, y).map_or(background, |(u, v)| texel(u as usize, v as usize));
            for (sum, c) in cell.iter_mut().zip(p) {
                *sum += lut[c as usize];
            }
        }
        cell.iter_mut().for_each(|c| *c /= (N * N) as f32);
    }
    for _ in 0..3 {
        cells = box_blur(&cells, cols, rows, true);
        cells = box_blur(&cells, cols, rows, false);
    }

    Some(Backdrop { rect, cols, rows, cells: cells.into() })
}

fn next_key() -> u64 {
    static KEY: AtomicU64 = AtomicU64::new(u64::from_be_bytes(*b"FROST\0\0\0"));
    KEY.fetch_add(1, Ordering::Relaxed)
}

/// One edge-clamped box pass along rows or columns.
fn box_blur(src: &[[f32; 3]], cols: usize, rows: usize, horizontal: bool) -> Vec<[f32; 3]> {
    let (len, lanes) = if horizontal { (cols, rows) } else { (rows, cols) };
    let idx = |lane: usize, i: usize| if horizontal { lane * cols + i } else { i * cols + lane };
    let mut out = vec![[0.0; 3]; src.len()];
    let k = 1.0 / (2 * BOX + 1) as f32;
    for lane in 0..lanes {
        for i in 0..len {
            let mut sum = [0.0f32; 3];
            for d in 0..=2 * BOX {
                let j = (i + d).saturating_sub(BOX).min(len - 1);
                let c = src[idx(lane, j)];
                (0..3).for_each(|n| sum[n] += c[n]);
            }
            out[idx(lane, i)] = sum.map(|v| v * k);
        }
    }
    out
}

/// Theme-dependent tone curve.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Tone {
    light: bool,
    /// Luminance limit: a ceiling under light ink, a floor under dark ink.
    limit: f32,
    /// Theme panel colour (sRGB) blended in for cohesion.
    base: [f32; 3],
}

/// Whether secondary ink stays readable on a grey pane of `grey`, plain and under a hover fill.
fn ink_holds(pal: &ThemePalette, ink: u32, grey: f32) -> bool {
    let bg = [grey; 3];
    [bg, ThemePalette::composite_over(pal.pill_bg, bg), ThemePalette::composite_over(pal.pill_hover, bg)].iter().all(|bg| {
        let fg = ThemePalette::composite_over(ink, *bg);
        let (a, b) = (ThemePalette::luminance(fg), ThemePalette::luminance(*bg));
        // A little over 4.5 leaves room for 8-bit rounding and dither.
        (a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.65
    })
}

impl Tone {
    fn of(tokens: &DesignTokens) -> Self {
        let pal = &tokens.palette;
        let light = tokens.theme.is_light();
        let (r, g, b, _) = ThemePalette::to_rgba_f32(pal.panel_bg);
        // Walk from the safest pane towards the most colourful one while the ink still holds.
        let greys = (0..=100).map(|i| if light { 1.0 - i as f32 * 0.004 } else { i as f32 * MAX_GREY / 100.0 });
        let find = |ink: u32| greys.clone().take_while(|g| ink_holds(pal, ink, *g)).last();
        // Frozen palettes whose muted ink never reaches 4.5:1 are limited by their primary ink.
        let grey = find(pal.muted).or_else(|| find(pal.text)).unwrap_or(if light { 1.0 } else { 0.0 });
        Self { light, limit: ThemePalette::luminance([grey; 3]), base: [r, g, b] }
    }

    /// Linear-light blurred colour to an sRGB pane colour.
    fn apply(&self, lin: [f32; 3]) -> [f32; 3] {
        let mut c = lin.map(|v| to_srgb(v.clamp(0.0, 1.0)));
        let y = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
        c = c.map(|v| (y + (v - y) * 1.45).clamp(0.0, 1.0));
        if self.light {
            c = std::array::from_fn(|i| 0.20 * c[i] + 0.80 * (0.35 * self.base[i] + 0.65));
            for _ in 0..24 {
                if ThemePalette::luminance(c) >= self.limit { break; }
                c = c.map(|v| v + (1.0 - v) * 0.15);
            }
        } else {
            // Bright pictures compress, dark ones stay dark: black wallpaper keeps black glass.
            let k = 0.46 / (0.55 + y);
            c = std::array::from_fn(|i| 0.88 * c[i] * k + 0.12 * self.base[i]);
            let l = ThemePalette::luminance(c);
            if l > self.limit {
                // Scale in linear light, which scales luminance exactly.
                c = c.map(|v| to_srgb(to_linear(v) * self.limit / l));
            }
        }
        c
    }
}

fn tone_bitmap(b: &Backdrop, tone: &Tone) -> Arc<BitmapData> {
    let toned: Vec<[f32; 3]> = b.cells.iter().map(|c| tone.apply(*c)).collect();
    let (w, h) = (((b.rect.width() + TEXEL - 1) / TEXEL) as usize, ((b.rect.height() + TEXEL - 1) / TEXEL) as usize);
    let k = TEXEL as f32 / CELL as f32;
    let mut bgra = Vec::with_capacity(w * h * 4);
    let mut seed = 0x9E37_79B9u32;
    for y in 0..h {
        let v = ((y as f32 + 0.5) * k - 0.5).max(0.0);
        let (y0, fv) = ((v as usize).min(b.rows - 1), v.fract());
        let y1 = (y0 + 1).min(b.rows - 1);
        for x in 0..w {
            let u = ((x as f32 + 0.5) * k - 0.5).max(0.0);
            let (x0, fu) = ((u as usize).min(b.cols - 1), u.fract());
            let x1 = (x0 + 1).min(b.cols - 1);
            let (p, q, r, s) = (toned[y0 * b.cols + x0], toned[y0 * b.cols + x1], toned[y1 * b.cols + x0], toned[y1 * b.cols + x1]);
            // Sub-level noise breaks up banding in dark gradients.
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = (seed >> 24) as f32 / 255.0;
            let px: [u8; 3] = std::array::from_fn(|i| {
                let c = (p[i] * (1.0 - fu) + q[i] * fu) * (1.0 - fv) + (r[i] * (1.0 - fu) + s[i] * fu) * fv;
                (c * 255.0 + noise) as u8
            });
            bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    Arc::new(BitmapData { key: next_key(), width: w as u32, height: h as u32, bgra: bgra.into() })
}

/// Replaces the display backdrops and tones them for `tokens`.
pub fn publish(sources: Vec<Backdrop>, tokens: &DesignTokens) {
    STATE.write().sources = sources;
    retone_inner(tokens, true);
}

/// Re-tones after a theme change; does nothing when the tone is unchanged.
pub fn retone(tokens: &DesignTokens) {
    retone_inner(tokens, false);
}

fn retone_inner(tokens: &DesignTokens, force: bool) {
    let tone = Tone::of(tokens);
    let sources = {
        let s = STATE.read();
        if !force && s.tone == Some(tone) {
            return;
        }
        s.sources.clone()
    };
    let panes = sources.into_iter().map(|b| Published { glass: tone_bitmap(&b, &tone), backdrop: b }).collect();
    let mut s = STATE.write();
    s.tone = Some(tone);
    s.panes = panes;
    drop(s);
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Drops every pane (another surface style was chosen).
pub fn clear() {
    let mut s = STATE.write();
    if s.sources.is_empty() && s.panes.is_empty() {
        return;
    }
    *s = State::default();
    drop(s);
    GENERATION.fetch_add(1, Ordering::Release);
}

pub fn is_ready() -> bool {
    !STATE.read().panes.is_empty()
}

/// A pane of one colour (`RRGGBBAA`): a tint that [`resolve`] leaves alone.
pub fn plain(color: u32) -> Pane {
    let [r, g, b, a] = color.to_be_bytes();
    let m = |v: u8| (u16::from(v) * u16::from(a) / 255) as u8;
    let bitmap = BitmapData { key: u64::from(color) | PLAIN_KEY, width: 1, height: 1, bgra: vec![m(b), m(g), m(r), a].into() };
    Pane { src: Rect::new(0.0, 0.0, 1.0, 1.0), bitmap: Arc::new(bitmap), alpha: 1.0 }
}

/// Bitmap keys of [`plain`] panes, by colour.
const PLAIN_KEY: u64 = u64::from_be_bytes(*b"FRST\0\0\0\0");

/// Pane behind the physical screen rect `r`.
fn pane(r: RectPx) -> Option<Pane> {
    let s = STATE.read();
    let (cx, cy) = ((r.l + r.r) / 2, (r.t + r.b) / 2);
    let p = s.panes.iter().find(|p| {
        let m = p.backdrop.rect;
        cx >= m.l && cx < m.r && cy >= m.t && cy < m.b
    })?;
    let m = p.backdrop.rect;
    let (l, t) = ((r.l - m.l) as f32, (r.t - m.t) as f32);
    let (w, h) = (r.width() as f32, r.height() as f32);
    let k = 1.0 / TEXEL as f32;
    Some(Pane { src: Rect::new(l * k, t * k, w * k, h * k), bitmap: p.glass.clone(), alpha: 1.0 })
}

/// Fills in the panes of unresolved [`Cmd::Frost`]s for a surface whose client origin is at
/// `origin` (physical screen pixels). `None` when there is nothing to do.
pub fn resolve(cmds: &[Cmd], origin: (i32, i32), dpi: u32) -> Option<Vec<Cmd>> {
    if !cmds.iter().any(|c| matches!(c, Cmd::Frost { pane: None, .. })) || !is_ready() {
        return None;
    }
    let k = dpi.max(96) as f32 / 96.0;
    let mut out = cmds.to_vec();
    // Open transforms, innermost last: glass shows what is behind where the shape lands.
    let mut stack = Vec::new();
    for c in &mut out {
        match c {
            Cmd::PushTransform { cx, cy, scale, dx, dy } => stack.push((*cx, *cy, *scale, *dx, *dy)),
            Cmd::PopTransform => drop(stack.pop()),
            Cmd::Frost { rect, pane: slot @ None, .. } => {
                let at = |x: f32, y: f32| {
                    let (x, y) = stack.iter().rev().fold((x, y), |p, t| crate::scene::transform_point(p, *t));
                    ((x * k).round() as i32 + origin.0, (y * k).round() as i32 + origin.1)
                };
                let ((l, t), (r, b)) = (at(rect.x, rect.y), at(rect.right(), rect.bottom()));
                *slot = pane(RectPx::new(l, t, r, b));
            }
            _ => {}
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{Config, ThemeName};

    fn tokens(theme: ThemeName) -> DesignTokens {
        let mut cfg = Config { theme, ..Config::default() };
        cfg.appearance.surface_style = SurfaceStyle::Glass;
        DesignTokens::from_config(&cfg)
    }

    fn flat(rgb: [u8; 3], w: u32, h: u32) -> Vec<u8> {
        rgb.repeat((w * h) as usize)
    }

    fn of(rgb: &[u8], (w, h): (u32, u32), fit: Fit, rect: RectPx) -> Backdrop {
        build(&Picture { width: w, height: h, rgb }, fit, rect, rect, [0, 0, 0]).unwrap()
    }

    #[test]
    fn ink_stays_readable_over_any_wallpaper_in_every_theme() {
        let rect = RectPx::new(0, 0, 320, 180);
        let pictures = [[255, 255, 255], [0, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [0, 255, 255], [255, 0, 255], [128, 128, 128]];
        for theme in ThemeName::all().iter().copied() {
            let t = tokens(theme);
            let tone = Tone::of(&t);
            let strict = ink_holds(&t.palette, t.palette.muted, if tone.light { 1.0 } else { 0.0 });
            for pic in pictures {
                let b = of(&flat(pic, 64, 36), (64, 36), Fit::Fill, rect);
                let bmp = tone_bitmap(&b, &tone);
                for px in bmp.bgra.chunks_exact(4).step_by(97) {
                    let base = [px[2], px[1], px[0]].map(|v| v as f32 / 255.0);
                    for over in [0, t.palette.pill_bg, t.palette.pill_hover] {
                        let bg = ThemePalette::composite_over(over, base);
                        let ratio = |ink: u32| {
                            let (a, b) = (ThemePalette::luminance(ThemePalette::composite_over(ink, bg)), ThemePalette::luminance(bg));
                            (a.max(b) + 0.05) / (a.min(b) + 0.05)
                        };
                        assert!(ratio(t.palette.text) >= 4.5, "{theme:?} {pic:?} text {}", ratio(t.palette.text));
                        if strict {
                            assert!(ratio(t.palette.muted) >= 4.4, "{theme:?} {pic:?} muted {}", ratio(t.palette.muted));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn glass_keeps_the_hue_and_the_place_of_the_wallpaper() {
        // Left half red, right half blue.
        let (w, h) = (640u32, 360u32);
        let rgb: Vec<u8> = (0..w * h).flat_map(|i| if i % w < w / 2 { [230, 40, 40] } else { [40, 60, 230] }).collect();
        let b = of(&rgb, (w, h), Fit::Fill, RectPx::new(0, 0, 1280, 720));
        let bmp = tone_bitmap(&b, &Tone::of(&tokens(ThemeName::Hearth)));
        let at = |x: u32| {
            let o = ((bmp.height / 2 * bmp.width + x) * 4) as usize;
            (bmp.bgra[o + 2] as i32, bmp.bgra[o] as i32)
        };
        let (left, right) = (at(8), at(bmp.width - 8));
        assert!(left.0 > left.1 + 30, "{left:?}");
        assert!(right.1 > right.0 + 30, "{right:?}");
        // Black stays off for OLED panels.
        let dark = of(&flat([0, 0, 0], 64, 36), (64, 36), Fit::Fill, RectPx::new(0, 0, 320, 180));
        let bmp = tone_bitmap(&dark, &Tone::of(&tokens(ThemeName::Hearth)));
        assert!(bmp.bgra.chunks_exact(4).all(|p| p[..3].iter().all(|c| *c <= 6)));
    }

    #[test]
    fn fits_place_the_picture_like_windows_does() {
        let m = |fit, origin| Mapper::new(fit, (100, 100), (200, 100), origin);
        // Fill crops top and bottom; Fit leaves the sides to the background colour.
        assert_eq!(m(Fit::Fill, (0, 0)).at(0.0, 0.0), Some((0.0, 25.0)));
        assert_eq!(m(Fit::Fit, (0, 0)).at(10.0, 10.0), None);
        assert_eq!(m(Fit::Fit, (0, 0)).at(50.0, 10.0), Some((0.0, 10.0)));
        assert_eq!(m(Fit::Stretch, (0, 0)).at(100.0, 50.0), Some((50.0, 50.0)));
        assert_eq!(m(Fit::Center, (0, 0)).at(50.0, 0.0), Some((0.0, 0.0)));
        assert_eq!(m(Fit::Tile, (0, 0)).at(130.0, 20.0), Some((30.0, 20.0)));
        // The second display of a spanned picture continues where the first ends.
        assert_eq!(m(Fit::Stretch, (100, 0)).at(0.0, 0.0), Some((50.0, 0.0)));
    }

    #[test]
    fn frost_resolves_to_the_display_under_it_and_degrades_to_a_fill() {
        let t = tokens(ThemeName::Hearth);
        let cmds = vec![Cmd::Frost { rect: Rect::new(8.0, 4.0, 200.0, 24.0), radius: 8.0, fallback: 0x1122_33FF, fillet: None, live: false, pane: None }];
        let pic = flat([200, 90, 90], 64, 36);
        let displays = [RectPx::new(-1280, 0, 0, 720), RectPx::new(0, 0, 1280, 720)];
        let before = generation();
        publish(displays.iter().map(|r| of(&pic, (64, 36), Fit::Fill, *r)).collect(), &t);
        assert_ne!(generation(), before);
        let out = resolve(&cmds, (-1280, 0), 96).unwrap();
        assert!(matches!(&out[0], Cmd::Frost { pane: Some(p), .. } if p.src.x == 2.0 && p.src.w == 50.0));
        // 150%: the same DIPs cover more of the wallpaper.
        let out = resolve(&cmds, (0, 0), 144).unwrap();
        assert!(matches!(&out[0], Cmd::Frost { pane: Some(p), .. } if p.src.x == 3.0 && p.src.w == 75.0));
        // Off every display: no pane, the renderer paints the fallback colour.
        let out = resolve(&cmds, (90_000, 0), 96).unwrap();
        assert!(matches!(&out[0], Cmd::Frost { pane: None, .. }));
        assert!(resolve(&[Cmd::PopClip], (0, 0), 96).is_none());
        clear();
        assert!(resolve(&cmds, (0, 0), 96).is_none());
    }
}
