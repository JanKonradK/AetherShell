//! Rings around open apps: they trace the icon's own outline, with no gap between the two.
//!
//! [`RingMask`] is computed once per icon and size from the icon's transparency: small gaps are
//! closed and holes filled, so a thin or split logo gets one calm shape, then that shape grows by
//! [`RING`]. An open app shows it in a light ink. The active app shows it in a colour loop
//! ([`Wheel`]) that sits at an angle around the icon and turns once in [`TURN`]; a frame only looks
//! up an offset, so nothing is traced or blended again while it turns.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use aether_types::RingColors;
use aether_ui::icons::CachedIcon;
use aether_ui::scene::BitmapData;

/// Ring width (DIP), the same for every app.
pub const RING: f32 = 2.0;
/// The ring reaches this far under the icon's soft edge, so no background shows between them.
const UNDER: f32 = 1.0;
/// How far the glow of the active app reaches past its ring (DIP), and its peak strength.
pub const GLOW: f32 = 7.0;
const GLOW_PEAK: f32 = 0.50;
/// One full turn of the colours, and the pause between two steps.
pub const TURN: Duration = Duration::from_secs(14);
pub const STEP: Duration = Duration::from_millis(83);
/// Entries of a colour wheel: finer than the longest outline has pixels.
pub const WHEEL: usize = 1024;
/// First bitmap key of the still rings and first live slot of the turning ones.
const KEY_BASE: u64 = 0x0A17_0000_0000;
const CACHED: usize = 96;

/// The shape a ring follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shape {
    /// The icon's own transparency.
    Outline(u64),
    /// A rounded square of the tile's size (letters, plates, icons that fill their whole square).
    Square,
}

/// A traced ring: coverage and colour angle per pixel of a square `size` px wide, `pad` px larger
/// than the icon on each side.
#[derive(Debug, PartialEq)]
pub struct RingMask {
    pub size: u32,
    pub pad: u32,
    /// `(ring coverage, glow coverage)`.
    cover: Vec<(u8, u8)>,
    angle: Vec<u16>,
}

/// Whether the artwork covers its whole square: such icons are shown as rounded squares.
pub fn fills_square(icon: &CachedIcon) -> bool {
    let (w, h) = (icon.width as usize, icon.height as usize);
    if w < 4 || h < 4 || icon.bgra.len() < w * h * 4 {
        return true;
    }
    let solid = |x: usize, y: usize| icon.bgra[(y * w + x) * 4 + 3] > 200;
    solid(1, 1) && solid(w - 2, 1) && solid(1, h - 2) && solid(w - 2, h - 2)
}

/// Icon alpha resampled to `px` square (`0..=1`), with faint shadows left out.
fn outline(icon: &CachedIcon, px: usize) -> Vec<f32> {
    let (w, h) = (icon.width as usize, icon.height as usize);
    let at = |x: usize, y: usize| f32::from(icon.bgra[(y.min(h - 1) * w + x.min(w - 1)) * 4 + 3]) / 255.0;
    let (sx, sy) = (w as f32 / px as f32, h as f32 / px as f32);
    let mut out = Vec::with_capacity(px * px);
    // Four samples per pixel are enough: icons are at most twice the size they are shown at.
    let sample = |fx: f32, fy: f32| {
        let (fx, fy) = ((fx - 0.5).max(0.0), (fy - 0.5).max(0.0));
        let (x, y, tx, ty) = (fx as usize, fy as usize, fx.fract(), fy.fract());
        let top = at(x, y) * (1.0 - tx) + at(x + 1, y) * tx;
        let low = at(x, y + 1) * (1.0 - tx) + at(x + 1, y + 1) * tx;
        top * (1.0 - ty) + low * ty
    };
    for y in 0..px {
        for x in 0..px {
            let mut a = 0.0;
            for (ox, oy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                a += sample((x as f32 + ox) * sx, (y as f32 + oy) * sy);
            }
            out.push(((a * 0.25 - 0.3) / 0.4).clamp(0.0, 1.0));
        }
    }
    out
}

/// Coverage of a rounded square of `px` with corner `radius`, on the same grid.
fn square(px: usize, radius: f32) -> Vec<f32> {
    let half = px as f32 * 0.5;
    let mut out = Vec::with_capacity(px * px);
    for y in 0..px {
        for x in 0..px {
            let q = |v: usize| (v as f32 + 0.5 - half).abs() - (half - radius);
            let (qx, qy) = (q(x), q(y));
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            out.push((0.5 - d).clamp(0.0, 1.0));
        }
    }
    out
}

/// Distance (px) from every pixel to the shape `a` (`0` inside), up to `reach`. A partly covered
/// pixel counts as lying that much closer or further, which keeps edges smooth.
fn distance(a: &[f32], n: usize, reach: f32) -> Vec<f32> {
    let r = reach.ceil() as isize + 1;
    let edge: Vec<(isize, isize, f32)> = (0..n * n)
        .filter(|&i| {
            let (x, y) = (i % n, i / n);
            let open = |xx: usize, yy: usize| a[yy * n + xx] < 1.0;
            a[i] > 0.0
                && (a[i] < 1.0 || x == 0 || y == 0 || x + 1 == n || y + 1 == n || open(x - 1, y) || open(x + 1, y) || open(x, y - 1) || open(x, y + 1))
        })
        .map(|i| ((i % n) as isize, (i / n) as isize, a[i]))
        .collect();
    let mut out: Vec<f32> = a.iter().map(|v| if *v >= 1.0 { 0.0 } else { f32::MAX }).collect();
    for (ex, ey, cover) in edge {
        for y in (ey - r).max(0)..=(ey + r).min(n as isize - 1) {
            for x in (ex - r).max(0)..=(ex + r).min(n as isize - 1) {
                let i = y as usize * n + x as usize;
                let d = ((x - ex) as f32).hypot((y - ey) as f32) + 1.0 - cover;
                if d < out[i] {
                    out[i] = d;
                }
            }
        }
    }
    out
}

/// Grows the shape by `by` px.
fn grow(a: &[f32], n: usize, by: f32) -> Vec<f32> {
    distance(a, n, by + 1.0).into_iter().map(|d| (by + 1.0 - d).clamp(0.0, 1.0)).collect()
}

/// Shrinks the shape by `by` px.
fn shrink(a: &[f32], n: usize, by: f32) -> Vec<f32> {
    let gap: Vec<f32> = a.iter().map(|v| 1.0 - v).collect();
    grow(&gap, n, by).into_iter().map(|v| 1.0 - v).collect()
}

/// Fills everything the outside cannot reach.
fn fill_holes(a: &mut [f32], n: usize) {
    let mut outside = vec![false; n * n];
    let mut stack: Vec<usize> = (0..n).flat_map(|i| [i, (n - 1) * n + i, i * n, i * n + n - 1]).collect();
    while let Some(i) = stack.pop() {
        if outside[i] || a[i] >= 0.5 {
            continue;
        }
        outside[i] = true;
        let (x, y) = (i % n, i / n);
        if x > 0 {
            stack.push(i - 1);
        }
        if x + 1 < n {
            stack.push(i + 1);
        }
        if y > 0 {
            stack.push(i - n);
        }
        if y + 1 < n {
            stack.push(i + n);
        }
    }
    // An edge pixel next to the outside keeps its soft coverage.
    let near = |i: usize| {
        let (x, y) = (i % n, i / n);
        (x > 0 && outside[i - 1]) || (x + 1 < n && outside[i + 1]) || (y > 0 && outside[i - n]) || (y + 1 < n && outside[i + n])
    };
    for i in 0..n * n {
        if !outside[i] && !near(i) {
            a[i] = 1.0;
        }
    }
}

/// Box blur along both axes.
fn blur(a: &[f32], n: usize, r: usize) -> Vec<f32> {
    let pass = |src: &[f32], stride: usize, line: usize| {
        let mut out = vec![0.0; n * n];
        for l in 0..n {
            let at = |i: isize| if i < 0 || i >= n as isize { 0.0 } else { src[l * line + i as usize * stride] };
            let mut sum: f32 = (0..=r as isize).map(at).sum();
            for i in 0..n {
                out[l * line + i * stride] = sum / (2 * r + 1) as f32;
                sum += at(i as isize + r as isize + 1) - at(i as isize - r as isize);
            }
        }
        out
    };
    pass(&pass(a, 1, n), n, 1)
}

impl RingMask {
    /// Traces `shape` for an icon shown `px` wide at `scale` device px per DIP.
    pub fn trace(icon: Option<&CachedIcon>, px: u32, radius: f32, scale: f32) -> Self {
        let px = px.max(4) as usize;
        let pad = ((RING + GLOW) * scale).ceil() as usize;
        let n = px + 2 * pad;
        let art = match icon {
            Some(i) => outline(i, px),
            None => square(px, radius * scale),
        };
        let mut a = vec![0.0; n * n];
        for y in 0..px {
            a[(y + pad) * n + pad..][..px].copy_from_slice(&art[y * px..][..px]);
        }
        if icon.is_some() {
            let close = 3.0 * scale;
            let closed = shrink(&grow(&a, n, close), n, close);
            // Closing never takes anything away from the art itself.
            a.iter_mut().zip(closed).for_each(|(v, c)| *v = v.max(c));
            fill_holes(&mut a, n);
        }
        let outer = grow(&a, n, RING * scale);
        let inner = shrink(&a, n, UNDER * scale);
        let ring: Vec<f32> = outer.iter().zip(&inner).map(|(o, i)| (o - i).clamp(0.0, 1.0)).collect();
        let reach = ((GLOW * scale / 3.0).round() as usize).max(1);
        let glow = blur(&blur(&blur(&outer, n, reach), n, reach), n, reach);
        let mid = n as f32 * 0.5;
        let mut cover = Vec::with_capacity(n * n);
        let mut angle = Vec::with_capacity(n * n);
        for (i, (r, g)) in ring.iter().zip(&glow).enumerate() {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            // Light only falls outwards: under the icon it would tint its see-through parts.
            let g = g * GLOW_PEAK * (1.0 - inner[i]);
            cover.push((q(*r), q(g * (1.0 - r))));
            let (dx, dy) = ((i % n) as f32 + 0.5 - mid, (i / n) as f32 + 0.5 - mid);
            // Clockwise from the top.
            let turn = (dx.atan2(-dy) / std::f32::consts::TAU).rem_euclid(1.0);
            angle.push((turn * WHEEL as f32) as u16 % WHEEL as u16);
        }
        Self { size: n as u32, pad: pad as u32, cover, angle }
    }

    /// The ring in one ink (`RRGGBBAA`), without a glow.
    pub fn plain(&self, ink: u32) -> Vec<u8> {
        let [r, g, b, a] = ink.to_be_bytes();
        let mut out = Vec::with_capacity(self.cover.len() * 4);
        for (c, _) in &self.cover {
            let k = u32::from(*c) * u32::from(a) / 255;
            let m = |v: u8| (u32::from(v) * k / 255) as u8;
            out.extend_from_slice(&[m(b), m(g), m(r), k as u8]);
        }
        out
    }

    /// The ring and its glow in `wheel`'s colours, turned by `offset` entries. Below `active` 1
    /// it is still part way from the plain ring in `ink`.
    pub fn turned(&self, wheel: &Wheel, offset: usize, ink: u32, active: f32) -> Vec<u8> {
        let on = (active.clamp(0.0, 1.0) * 256.0) as u32;
        let ink = ink.to_be_bytes().map(u32::from);
        let mut out = Vec::with_capacity(self.cover.len() * 4);
        for ((ring, glow), angle) in self.cover.iter().zip(&self.angle) {
            let (ring, glow) = (u32::from(*ring), u32::from(*glow));
            if ring + glow == 0 {
                out.extend_from_slice(&[0; 4]);
                continue;
            }
            let rgb = wheel.0[(*angle as usize + WHEEL - offset % WHEEL) % WHEEL];
            let lit = (ring + glow).min(255) * on;
            let still = ring * ink[3] / 255 * (256 - on);
            let m = |c: usize| ((u32::from(rgb[c]) * lit + ink[c] * still) / (255 * 256)) as u8;
            out.extend_from_slice(&[m(2), m(1), m(0), ((lit + still) / 256) as u8]);
        }
        out
    }
}

/// A ring just inside the edge of a rounded rectangle: the selected card of the window switcher.
#[derive(Debug, PartialEq)]
pub struct Border {
    pub width: u32,
    pub height: u32,
    /// `(pixel, coverage, colour angle)` of the covered pixels only.
    px: Vec<(u32, u8, u16)>,
}

impl Border {
    /// All sizes in physical pixels.
    pub fn new(width: u32, height: u32, radius: f32, thick: f32) -> Self {
        let (hw, hh) = (width as f32 * 0.5, height as f32 * 0.5);
        let mut px = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let (dx, dy) = (x as f32 + 0.5 - hw, y as f32 + 0.5 - hh);
                let (qx, qy) = (dx.abs() - (hw - radius), dy.abs() - (hh - radius));
                // Distance to the outline, negative inside.
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
                let cover = (0.5 - d).clamp(0.0, 1.0) - (0.5 - d - thick).clamp(0.0, 1.0);
                if cover > 0.0 {
                    let turn = (dx.atan2(-dy) / std::f32::consts::TAU).rem_euclid(1.0);
                    px.push((y * width + x, (cover * 255.0).round() as u8, (turn * WHEEL as f32) as u16 % WHEEL as u16));
                }
            }
        }
        Self { width, height, px }
    }

    /// Premultiplied BGRA in `wheel`'s colours, turned by `offset` entries.
    pub fn turned(&self, wheel: &Wheel, offset: usize) -> Vec<u8> {
        let mut out = vec![0; self.width as usize * self.height as usize * 4];
        for (i, cover, angle) in &self.px {
            let rgb = wheel.0[(*angle as usize + WHEEL - offset % WHEEL) % WHEEL];
            let m = |c: usize| (u32::from(rgb[c]) * u32::from(*cover) / 255) as u8;
            out[*i as usize * 4..][..4].copy_from_slice(&[m(2), m(1), m(0), *cover]);
        }
        out
    }
}

/// A closed loop of colours, mixed in OKLab so no stretch between two of them turns grey.
#[derive(Debug, Clone, PartialEq)]
pub struct Wheel(Vec<[u8; 3]>);

/// `(position on the loop, 0xRRGGBB)`; the first colour closes the loop.
fn stops(colors: RingColors) -> &'static [(f32, u32)] {
    match colors {
        RingColors::Google => &[
            (0.0, 0x2F82FF), (0.14, 0x12C9D6), (0.27, 0x1FD676), (0.38, 0xC9DC3A), (0.47, 0xFFCB2E),
            (0.58, 0xFF7A35), (0.69, 0xFF3F55), (0.85, 0xC44BFF),
        ],
        RingColors::Gemini => &[
            (0.0, 0x1F7DFF), (0.09, 0x25C4FF), (0.20, 0x1F7DFF), (0.36, 0x8257FF), (0.52, 0xFF4FA3),
            (0.62, 0xFF8A4C), (0.68, 0xFFC46B), (0.77, 0xFF6A7F), (0.89, 0xA855FF),
        ],
        RingColors::Ice => &[
            (0.0, 0x2A6BFF), (0.16, 0x22C8FF), (0.25, 0xD8F8FF), (0.34, 0x22C8FF), (0.52, 0x2A6BFF),
            (0.70, 0x8A5BFF), (0.80, 0xC79BFF),
        ],
    }
}

fn to_lab(rgb: u32) -> [f32; 3] {
    let lin = |v: u32| {
        let v = (v & 0xFF) as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (lin(rgb >> 16), lin(rgb >> 8), lin(rgb));
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn from_lab([l, a, b]: [f32; 3]) -> [u8; 3] {
    let cube = |v: f32| v * v * v;
    let lc = cube(l + 0.396_337_78 * a + 0.215_803_76 * b);
    let m = cube(l - 0.105_561_346 * a - 0.063_854_17 * b);
    let s = cube(l - 0.089_484_18 * a - 1.291_485_5 * b);
    let enc = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        let v = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        (v * 255.0).round() as u8
    };
    [
        enc(4.076_741_7 * lc - 3.307_711_6 * m + 0.230_969_94 * s),
        enc(-1.268_438 * lc + 2.609_757_4 * m - 0.341_319_4 * s),
        enc(-0.004_196_086_3 * lc - 0.703_418_6 * m + 1.707_614_7 * s),
    ]
}

impl Wheel {
    pub fn new(colors: RingColors) -> Self {
        let list = stops(colors);
        let labs: Vec<(f32, [f32; 3])> = list.iter().map(|(at, c)| (*at, to_lab(*c))).collect();
        let mut out = Vec::with_capacity(WHEEL);
        let mut i = 0;
        for k in 0..WHEEL {
            let at = k as f32 / WHEEL as f32;
            while i + 1 < labs.len() && labs[i + 1].0 <= at {
                i += 1;
            }
            let (from, a) = labs[i];
            let (to, b) = labs.get(i + 1).copied().unwrap_or((1.0, labs[0].1));
            let t = ((at - from) / (to - from)).clamp(0.0, 1.0);
            // Ease between stops, so a colour has no hard crease where it peaks.
            let t = t * t * (3.0 - 2.0 * t) * 0.5 + t * 0.5;
            out.push(from_lab([0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * t)));
        }
        Self(out)
    }

    /// Colour at `turn` (`0..1`) as `RRGGBBAA`.
    #[cfg(test)]
    fn at(&self, turn: f32) -> u32 {
        let [r, g, b] = self.0[(turn.rem_euclid(1.0) * WHEEL as f32) as usize % WHEEL];
        u32::from_be_bytes([r, g, b, 0xFF])
    }
}

/// Wheel offset after `run` of turning.
pub fn offset_at(run: Duration) -> usize {
    let t = run.as_secs_f64() / TURN.as_secs_f64();
    (t.fract() * WHEEL as f64) as usize % WHEEL
}

/// A ring as one frame draws it: `pad` DIP larger than the icon rect on each side.
#[derive(Debug, Clone)]
pub enum RingView {
    Still { pad: f32, bitmap: BitmapData },
    /// Pixels change while it turns, so they go through a live slot.
    Turning { pad: f32, slot: u64, gen: u64, bitmap: Arc<BitmapData> },
}

impl RingView {
    pub fn sig(&self) -> (u64, u64) {
        match self {
            Self::Still { bitmap, .. } => (bitmap.key, 0),
            Self::Turning { slot, gen, .. } => (*slot, *gen),
        }
    }
}

/// How the ring of one tile looks right now.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    /// Colour of the still ring (`RRGGBBAA`).
    pub ink: u32,
    /// `0..=1` from the still ring to the turning one.
    pub active: f32,
    pub colors: RingColors,
    /// Wheel offset, see [`offset_at`].
    pub offset: usize,
}

type MaskKey = (Shape, u32, u32);

/// `(mask id, look, generation, pixels)`.
type Live = (u64, (u32, u32, RingColors, usize), u64, Arc<BitmapData>);

/// Traced rings of one Dock window, kept per icon and size.
#[derive(Default)]
pub struct Rings {
    masks: HashMap<MaskKey, (u64, Arc<RingMask>)>,
    plain: HashMap<(MaskKey, u32), BitmapData>,
    wheel: Option<(RingColors, Arc<Wheel>)>,
    /// Pixels of the turning rings by mask, the last few used.
    live: Vec<Live>,
    next: u64,
}

impl Rings {
    fn mask(&mut self, key: MaskKey, icon: Option<&CachedIcon>, radius: f32, scale: f32) -> (u64, Arc<RingMask>) {
        if self.masks.len() > CACHED {
            self.masks.clear();
            self.plain.clear();
        }
        if let Some(m) = self.masks.get(&key) {
            return m.clone();
        }
        self.next += 1;
        let m = (self.next, Arc::new(RingMask::trace(icon, key.1, radius, scale)));
        self.masks.insert(key, m.clone());
        m
    }

    fn wheel(&mut self, colors: RingColors) -> Arc<Wheel> {
        match &self.wheel {
            Some((c, w)) if *c == colors => w.clone(),
            _ => {
                let w = Arc::new(Wheel::new(colors));
                self.wheel = Some((colors, w.clone()));
                w
            }
        }
    }

    /// The ring of one tile shown `px` wide: around `icon`, or `None` for a rounded square of
    /// `radius` DIP.
    pub fn view(&mut self, icon: Option<&CachedIcon>, px: u32, radius: f32, scale: f32, look: Look) -> RingView {
        let shape = icon.map_or(Shape::Square, |i| Shape::Outline(i.id));
        let key = (shape, px, (scale * 96.0).round() as u32);
        let (id, mask) = self.mask(key, icon, radius, scale);
        let pad = mask.pad as f32 / scale;
        let pixels = |key: u64, bgra: Vec<u8>| BitmapData { key, width: mask.size, height: mask.size, bgra: bgra.into() };
        // 64 steps are plenty for a fade, and a finished one has a single value.
        let on = (look.active.clamp(0.0, 1.0) * 64.0).round() as u32;
        if on == 0 {
            // Its turning pixels stay: another app with the same outline may be the active one.
            let next = &mut self.next;
            let bitmap = self.plain.entry((key, look.ink)).or_insert_with(|| {
                *next += 1;
                pixels(KEY_BASE + *next, mask.plain(look.ink))
            });
            return RingView::Still { pad, bitmap: bitmap.clone() };
        }
        let want = (on, look.ink, look.colors, look.offset);
        let known = self.live.iter().position(|l| l.0 == id);
        if known.is_none_or(|i| self.live[i].1 != want) {
            let wheel = self.wheel(look.colors);
            self.next += 1;
            let new = (id, want, self.next, Arc::new(pixels(0, mask.turned(&wheel, look.offset, look.ink, on as f32 / 64.0))));
            match known {
                Some(i) => self.live[i] = new,
                None => {
                    if self.live.len() >= 4 {
                        self.live.remove(0);
                    }
                    self.live.push(new);
                }
            }
        }
        let l = &self.live[known.unwrap_or(self.live.len() - 1)];
        RingView::Turning { pad, slot: KEY_BASE + id, gen: l.2, bitmap: l.3.clone() }
    }
}

impl Rings {
    /// New pixels for the one fully lit ring in `slot`; `None` while a ring still fades.
    pub fn turn(&mut self, slot: u64, offset: usize) -> Option<Arc<BitmapData>> {
        let id = slot.checked_sub(KEY_BASE)?;
        let i = self.live.iter().position(|l| l.0 == id && l.1 .0 == 64)?;
        let (_, (on, ink, colors, was), _, px) = self.live[i].clone();
        if was == offset {
            return Some(px);
        }
        let mask = self.masks.values().find(|m| m.0 == id)?.1.clone();
        let wheel = self.wheel(colors);
        self.next += 1;
        let px = Arc::new(BitmapData { key: 0, width: mask.size, height: mask.size, bgra: mask.turned(&wheel, offset, ink, 1.0).into() });
        self.live[i] = (id, (on, ink, colors, offset), self.next, px.clone());
        Some(px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icon(id: u64, n: usize, inside: impl Fn(f32, f32) -> bool) -> CachedIcon {
        let mut px = vec![0u8; n * n * 4];
        for y in 0..n {
            for x in 0..n {
                if inside((x as f32 + 0.5) / n as f32 - 0.5, (y as f32 + 0.5) / n as f32 - 0.5) {
                    px[(y * n + x) * 4..][..4].copy_from_slice(&[255; 4]);
                }
            }
        }
        CachedIcon { id, width: n as u32, height: n as u32, bgra: px.into() }
    }

    fn cover(m: &RingMask, x: usize, y: usize) -> u8 {
        m.cover[y * m.size as usize + x].0
    }

    #[test]
    fn ring_touches_the_outline_and_is_two_wide() {
        for (scale, px) in [(1.0, 32u32), (1.5, 48), (2.0, 64)] {
            let round = icon(1, px as usize * 2, |x, y| x.hypot(y) < 0.4);
            let m = RingMask::trace(Some(&round), px, 9.0, scale);
            let (n, mid) = (m.size as usize, m.size as usize / 2);
            let edge = m.pad as usize + (px as f32 * 0.1).round() as usize;
            // Straight out from the icon's left edge: covered at once, for two units, then nothing.
            let w = RING * scale;
            let sum: f32 = (0..edge).map(|x| f32::from(cover(&m, x, mid)) / 255.0).sum();
            assert!((sum - w).abs() < 0.75, "{scale}: ring {sum}, want {w}");
            assert!(cover(&m, edge - 1, mid) > 200 && cover(&m, edge, mid) > 60, "{scale}: gap next to the icon");
            assert_eq!(cover(&m, mid, mid), 0, "nothing under the middle of the icon");
            assert_eq!(cover(&m, edge - w as usize - 2, mid), 0);
            assert!((0..n).all(|i| cover(&m, i, 0) == 0 && cover(&m, 0, i) == 0));
        }
    }

    #[test]
    fn holes_and_thin_gaps_get_one_outer_ring() {
        // A frame with a hole, cut by a thin slit.
        let split = icon(2, 64, |x, y| x.abs().max(y.abs()) < 0.45 && x.abs().max(y.abs()) > 0.25 && x.abs() > 0.02);
        let m = RingMask::trace(Some(&split), 32, 9.0, 1.0);
        let mid = m.size as usize / 2;
        for d in 0..10 {
            assert_eq!(cover(&m, mid, mid - d), 0, "no ring inside the logo ({d})");
        }
    }

    #[test]
    fn a_border_is_two_wide_and_stays_inside_its_rectangle() {
        for k in [1.0f32, 1.5, 2.0] {
            let (w, h) = ((232.0 * k) as u32, (162.0 * k) as u32);
            let b = Border::new(w, h, 12.0 * k, RING * k);
            let row: u32 = b.px.iter().filter(|p| p.0 / w == h / 2 && p.0 % w < w / 2).map(|p| u32::from(p.1)).sum();
            assert!((row as f32 / 255.0 - RING * k).abs() < 0.05, "{k}: {row}");
            let bgra = b.turned(&Wheel::new(RingColors::Google), 100);
            assert_eq!(bgra.len(), (w * h * 4) as usize);
            assert_eq!(bgra[..4], [0; 4], "the corner is cut");
            assert!(bgra.chunks(4).all(|p| p[..3].iter().all(|c| *c <= p[3])), "premultiplied");
        }
    }

    #[test]
    fn letters_and_full_squares_share_the_rounded_square() {
        assert!(fills_square(&icon(3, 32, |_, _| true)));
        assert!(!fills_square(&icon(4, 32, |x, y| x.hypot(y) < 0.5)));
        let m = RingMask::trace(None, 32, 10.0, 1.0);
        let pad = m.pad as usize;
        assert!(cover(&m, pad - 1, m.size as usize / 2) > 200);
        assert_eq!(cover(&m, pad, pad), 0, "the corner is cut");
    }

    #[test]
    fn wheels_loop_without_a_seam_and_stay_colourful() {
        for c in RingColors::ALL {
            let w = Wheel::new(c);
            assert_eq!(w.0.len(), WHEEL);
            for i in 0..WHEEL {
                let (a, b) = (w.0[i], w.0[(i + 1) % WHEEL]);
                let step = (0..3).map(|k| a[k].abs_diff(b[k])).max().unwrap();
                assert!(step <= 8, "{c:?} jumps by {step} at {i}");
                let (hi, lo) = (a.iter().max().unwrap(), a.iter().min().unwrap());
                assert!(c == RingColors::Ice || hi - lo > 90, "{c:?} turns grey at {i}: {a:?}");
            }
        }
        assert_eq!(Wheel::new(RingColors::Google).at(0.0) >> 8, 0x2F82FF);
    }

    #[test]
    fn one_turn_takes_fourteen_seconds() {
        assert_eq!(offset_at(Duration::ZERO), 0);
        assert_eq!(offset_at(Duration::from_secs(7)), WHEEL / 2);
        assert_eq!(offset_at(TURN), 0);
        let step = offset_at(STEP);
        assert!((1..=WHEEL / 100).contains(&step), "a step of {step} would be visible");
    }

    #[test]
    fn a_step_only_recolours_and_a_still_ring_is_kept() {
        let mut r = Rings::default();
        let i = icon(5, 48, |x, y| x.abs().max(y.abs()) < 0.4);
        let mut at = |active: f32, offset: usize| r.view(Some(&i), 48, 14.0, 1.5, Look { ink: 0xFFFF_FFFF, active, colors: RingColors::Google, offset });
        let still = at(0.0, 0);
        assert!(matches!(still, RingView::Still { .. }));
        assert_eq!(still.sig(), at(0.0, 9).sig(), "a still ring does not turn");
        let (a, same, b) = (at(1.0, 0), at(1.0, 0), at(1.0, 6));
        assert_eq!(a.sig(), same.sig());
        assert!(a.sig().0 == b.sig().0 && a.sig().1 != b.sig().1);
        assert_eq!(r.masks.len(), 1, "traced once");
        // The shortcut gives the same pixels as a full view, and the next view knows about them.
        let turned = r.turn(b.sig().0, 40).unwrap();
        let look = Look { ink: 0xFFFF_FFFF, active: 1.0, colors: RingColors::Google, offset: 40 };
        let RingView::Turning { bitmap, .. } = r.view(Some(&i), 48, 14.0, 1.5, look) else { panic!("turning") };
        assert!(Arc::ptr_eq(&turned, &bitmap));
        assert!(r.turn(KEY_BASE + 999, 0).is_none());

        // An open app with the same outline leaves the active one's ring turning.
        let RingView::Turning { slot, .. } = r.view(None, 32, 9.0, 1.0, look) else { panic!("still") };
        assert!(matches!(r.view(None, 32, 9.0, 1.0, Look { active: 0.0, ..look }), RingView::Still { .. }));
        assert!(r.turn(slot, 6).is_some());
    }

    #[test]
    fn the_fade_starts_at_the_plain_ring_and_ends_in_full_colour() {
        let m = RingMask::trace(None, 32, 10.0, 1.0);
        let w = Wheel::new(RingColors::Google);
        let ink = 0xD9DB_E2FF;
        let near = |a: &[u8], b: &[u8]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1);
        assert!(near(&m.turned(&w, 0, ink, 0.0), &m.plain(ink)));
        let full = m.turned(&w, 0, ink, 1.0);
        assert!(full.chunks(4).all(|p| p[..3].iter().all(|c| *c <= p[3])), "premultiplied");
        assert_ne!(full, m.turned(&w, WHEEL / 4, ink, 1.0));
    }

    /// Cost of one trace and one colour step at 200 %.
    #[test]
    #[ignore = "timing"]
    fn ring_cost() {
        let i = icon(6, 128, |x, y| x.hypot(y) < 0.45);
        let t = std::time::Instant::now();
        let m = RingMask::trace(Some(&i), 96, 14.0, 2.0);
        let traced = t.elapsed();
        let w = Wheel::new(RingColors::Google);
        let t = std::time::Instant::now();
        for k in 0..100 {
            std::hint::black_box(m.turned(&w, k, 0xFFFF_FFFF, 1.0));
        }
        eprintln!("trace {traced:?}, step {:?}", t.elapsed() / 100);
    }
}
