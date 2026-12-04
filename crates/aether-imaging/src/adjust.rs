//! Light and color adjustments on premultiplied BGRA.
//!
//! - Exposure, contrast, temperature and tint: per-channel 256-entry LUTs.
//! - Saturation: mix with luma. Highlights and shadows: a luma-weighted tone curve (LUT of gains).
//! - Blur: 3-pass separable box blur, O(1) per pixel (vertical passes run on a transposed copy).
//! - Pixelate: block averages.
//!
//! Work is striped across `std::thread::scope` × `available_parallelism()`. Previews run on a
//! proxy of at most [`crate::PROXY_EDGE`] px and are abandoned when their [`CancelToken`]
//! generation moves on; export runs the same code at full resolution.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{geom, par, ImageBuf};

/// Slider values. Ranges: `exposure` −2..2 EV; `contrast`, `temperature`, `tint`, `saturation`,
/// `highlights`, `shadows` −1..1; `blur`, `pixelate` 0..100 (scaled by the image's long edge).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdjustParams {
    pub exposure: f32,
    pub contrast: f32,
    pub temperature: f32,
    pub tint: f32,
    pub saturation: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub blur: f32,
    pub pixelate: f32,
}

/// Slider metadata: `(label, min, max, step)`, in [`AdjustParams::get`] index order.
pub const SLIDERS: [(&str, f32, f32, f32); 9] = [
    ("Exposure", -2.0, 2.0, 0.05),
    ("Contrast", -1.0, 1.0, 0.01),
    ("Temperature", -1.0, 1.0, 0.01),
    ("Tint", -1.0, 1.0, 0.01),
    ("Saturation", -1.0, 1.0, 0.01),
    ("Highlights", -1.0, 1.0, 0.01),
    ("Shadows", -1.0, 1.0, 0.01),
    ("Blur", 0.0, 100.0, 1.0),
    ("Pixelate", 0.0, 100.0, 1.0),
];

impl AdjustParams {
    pub fn get(&self, i: usize) -> f32 {
        [
            self.exposure,
            self.contrast,
            self.temperature,
            self.tint,
            self.saturation,
            self.highlights,
            self.shadows,
            self.blur,
            self.pixelate,
        ]
        .get(i)
        .copied()
        .unwrap_or(0.0)
    }

    /// Sets slider `i`, clamped to its range.
    pub fn set(&mut self, i: usize, v: f32) {
        let Some((_, lo, hi, _)) = SLIDERS.get(i) else { return };
        let v = if v.is_finite() { v.clamp(*lo, *hi) } else { 0.0 };
        let slot = match i {
            0 => &mut self.exposure,
            1 => &mut self.contrast,
            2 => &mut self.temperature,
            3 => &mut self.tint,
            4 => &mut self.saturation,
            5 => &mut self.highlights,
            6 => &mut self.shadows,
            7 => &mut self.blur,
            _ => &mut self.pixelate,
        };
        *slot = v;
    }

    /// Every value finite and inside its range.
    pub fn sanitized(mut self) -> Self {
        for i in 0..SLIDERS.len() {
            let v = self.get(i);
            self.set(i, v);
        }
        self
    }

    pub fn is_identity(&self) -> bool {
        (0..SLIDERS.len()).all(|i| self.get(i).abs() < 1e-4)
    }

    fn tone_is_identity(&self) -> bool {
        [self.exposure, self.contrast, self.temperature, self.tint].iter().all(|v| v.abs() < 1e-4)
    }

    fn curve_is_identity(&self) -> bool {
        [self.saturation, self.highlights, self.shadows].iter().all(|v| v.abs() < 1e-4)
    }

    /// Blur radius in px for an image with long edge `long`.
    pub fn blur_radius(&self, long: u32) -> u32 {
        if self.blur <= 0.0 {
            return 0;
        }
        ((self.blur / 100.0) * 0.02 * long as f32).round().max(1.0) as u32
    }

    /// Pixelate block size in px for an image with long edge `long`.
    pub fn pixel_block(&self, long: u32) -> u32 {
        if self.pixelate <= 0.0 {
            return 0;
        }
        ((self.pixelate / 100.0) * 0.05 * long as f32).round().max(2.0) as u32
    }
}

/// Latest-wins generation counter shared between the UI and a preview worker.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicU64>);

impl CancelToken {
    /// Starts a new generation (cancelling every older job) and returns it.
    pub fn bump(&self) -> u64 {
        self.0.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn current(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    /// Whether a job of generation `gen` should stop.
    pub fn is_stale(&self, gen: u64) -> bool {
        self.current() != gen
    }
}

/// Per-channel LUTs `[b, g, r]` for exposure, temperature, tint and contrast.
pub fn build_luts(p: &AdjustParams) -> [[u8; 256]; 3] {
    let ev = 2f32.powf(p.exposure);
    // Gains per channel in BGR order.
    let gains = [
        ev * (1.0 - 0.25 * p.temperature) * (1.0 + 0.12 * p.tint),
        ev * (1.0 - 0.25 * p.tint),
        ev * (1.0 + 0.25 * p.temperature) * (1.0 + 0.12 * p.tint),
    ];
    let k = 1.0 + p.contrast;
    let mut luts = [[0u8; 256]; 3];
    for (c, lut) in luts.iter_mut().enumerate() {
        for (v, out) in lut.iter_mut().enumerate() {
            let x = v as f32 / 255.0 * gains[c];
            let x = (x - 0.5) * k + 0.5;
            *out = (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    luts
}

/// Gain per luma value for highlights / shadows.
pub fn build_tone_curve(p: &AdjustParams) -> [f32; 256] {
    let mut g = [1.0f32; 256];
    for (v, out) in g.iter_mut().enumerate().skip(1) {
        let y = v as f32 / 255.0;
        let w_s = (1.0 - y).powi(3);
        let w_h = y.powi(3);
        let y2 = (y + 0.3 * p.shadows * w_s + 0.3 * p.highlights * w_h).clamp(0.0, 1.0);
        *out = y2 / y;
    }
    g
}

/// Applies every adjustment in place. Returns `false` (leaving `img` partially processed) when
/// `cancelled()` turns true between stages.
pub fn apply(img: &mut ImageBuf, p: &AdjustParams, cancelled: &(dyn Fn() -> bool + Sync)) -> bool {
    let p = p.sanitized();
    if img.is_empty() || p.is_identity() {
        return true;
    }
    if !(p.tone_is_identity() && p.curve_is_identity()) {
        apply_color(img, &p);
        if cancelled() {
            return false;
        }
    }
    let r = p.blur_radius(img.long_edge());
    if r > 0 {
        if !box_blur(img, r, cancelled) {
            return false;
        }
        if cancelled() {
            return false;
        }
    }
    let b = p.pixel_block(img.long_edge());
    if b > 1 {
        pixelate(img, b);
    }
    !cancelled()
}

fn apply_color(img: &mut ImageBuf, p: &AdjustParams) {
    let luts = build_luts(p);
    let tone = (!p.tone_is_identity()).then_some(&luts);
    let curve = (!p.curve_is_identity()).then(|| build_tone_curve(p));
    let sat = 1.0 + p.saturation;
    let stride = img.stride();
    par::for_rows_mut(&mut img.bgra, stride, img.height as usize, |_, rows| {
        for px in rows.chunks_exact_mut(4) {
            let a = px[3];
            if a == 0 {
                continue;
            }
            let (mut b, mut g, mut r) = if a == 255 {
                (px[0], px[1], px[2])
            } else {
                let u = |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                (u(px[0]), u(px[1]), u(px[2]))
            };
            if let Some(l) = tone {
                b = l[0][b as usize];
                g = l[1][g as usize];
                r = l[2][r as usize];
            }
            if let Some(curve) = &curve {
                let y = 0.114 * f32::from(b) + 0.587 * f32::from(g) + 0.299 * f32::from(r);
                let gain = curve[(y.round() as usize).min(255)];
                let yy = y * gain;
                let mix = |c: u8| ((yy + (f32::from(c) * gain - yy) * sat).round().clamp(0.0, 255.0)) as u8;
                b = mix(b);
                g = mix(g);
                r = mix(r);
            }
            if a == 255 {
                px[0] = b;
                px[1] = g;
                px[2] = r;
            } else {
                let m = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
                px[0] = m(b);
                px[1] = m(g);
                px[2] = m(r);
            }
        }
    });
}

/// One horizontal box pass of radius `r` over every row (edge-clamped running sums).
fn box_rows(img: &mut ImageBuf, r: u32) {
    let (w, h) = (img.width as usize, img.height as usize);
    let r = r as usize;
    let win = (2 * r + 1) as u32;
    let inv = (1u32 << 16) / win;
    par::for_rows_mut(&mut img.bgra, w * 4, h, |_, rows| {
        let mut tmp = vec![0u8; w * 4];
        for row in rows.chunks_exact_mut(w * 4) {
            let at = |i: isize| (i.clamp(0, w as isize - 1) as usize) * 4;
            let mut acc = [0u32; 4];
            for i in -(r as isize)..=(r as isize) {
                let j = at(i);
                for c in 0..4 {
                    acc[c] += u32::from(row[j + c]);
                }
            }
            for x in 0..w {
                for c in 0..4 {
                    tmp[x * 4 + c] = ((acc[c] * inv + 32768) >> 16).min(255) as u8;
                }
                let (add, sub) = (at(x as isize + r as isize + 1), at(x as isize - r as isize));
                for c in 0..4 {
                    acc[c] = acc[c] + u32::from(row[add + c]) - u32::from(row[sub + c]);
                }
            }
            row.copy_from_slice(&tmp);
        }
    });
}

/// 3-pass separable box blur approximating a Gaussian of radius `radius`. Returns `false` when
/// cancelled (the image is then left in an intermediate state).
pub fn box_blur(img: &mut ImageBuf, radius: u32, cancelled: &(dyn Fn() -> bool + Sync)) -> bool {
    if radius == 0 || img.is_empty() {
        return true;
    }
    let pass_r = (radius / 2).max(1);
    for _ in 0..3 {
        box_rows(img, pass_r);
    }
    if cancelled() {
        return false;
    }
    // Box blur is symmetric, so vertical passes are horizontal passes on a quarter-turned copy.
    let mut t = geom::rotate90(std::mem::replace(img, ImageBuf { width: 0, height: 0, bgra: Vec::new() }), 1);
    for _ in 0..3 {
        box_rows(&mut t, pass_r);
    }
    *img = geom::rotate90(t, 3);
    true
}

/// Replaces every `block × block` cell with its average.
pub fn pixelate(img: &mut ImageBuf, block: u32) {
    let (w, h) = (img.width, img.height);
    pixelate_rect(img, geom::PxRect { x: 0, y: 0, w, h }, block);
}

/// [`pixelate`] restricted to `r` (cells aligned to `r`'s origin, clamped to the image).
pub fn pixelate_rect(img: &mut ImageBuf, r: geom::PxRect, block: u32) {
    let b = block.max(1) as usize;
    let (iw, ih) = (img.width as usize, img.height as usize);
    let x0 = (r.x as usize).min(iw);
    let y0 = (r.y as usize).min(ih);
    let x1 = (r.x as usize + r.w as usize).min(iw);
    let y1 = (r.y as usize + r.h as usize).min(ih);
    if b <= 1 || x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = iw * 4;
    let region = &mut img.bgra[y0 * stride..y1 * stride];
    let bands: Vec<&mut [u8]> = region.chunks_mut(b * stride).collect();
    let n = bands.len();
    let t = par::threads_for((x1 - x0) * (y1 - y0)).min(n).max(1);
    let per = n.div_ceil(t);
    let mut bands = bands;
    std::thread::scope(|s| {
        for group in bands.chunks_mut(per) {
            s.spawn(move || {
                for band in group.iter_mut() {
                    let rows = band.len() / stride;
                    let mut x = x0;
                    while x < x1 {
                        let cw = b.min(x1 - x);
                        let mut acc = [0u32; 4];
                        for y in 0..rows {
                            for xx in x..x + cw {
                                let i = y * stride + xx * 4;
                                for c in 0..4 {
                                    acc[c] += u32::from(band[i + c]);
                                }
                            }
                        }
                        let cnt = (cw * rows) as u32;
                        let avg = acc.map(|v| ((v + cnt / 2) / cnt) as u8);
                        for y in 0..rows {
                            for xx in x..x + cw {
                                let i = y * stride + xx * 4;
                                band[i..i + 4].copy_from_slice(&avg);
                            }
                        }
                        x += cw;
                    }
                }
            });
        }
    });
}

/// Preview proxy: `src` scaled so its long edge is at most `max_edge`.
pub fn make_proxy(src: &ImageBuf, max_edge: u32) -> ImageBuf {
    let (w, h) = geom::fit_within(src.width, src.height, max_edge);
    geom::resize(src, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> impl Fn() -> bool + Sync {
        || false
    }

    #[test]
    fn identity_is_a_no_op() {
        let mut img = ImageBuf::filled(10, 10, [10, 20, 30, 255]);
        let before = img.clone();
        assert!(apply(&mut img, &AdjustParams::default(), &never()));
        assert_eq!(img, before);
        let l = build_luts(&AdjustParams::default());
        assert!((0..256).all(|v| l.iter().all(|c| c[v] == v as u8)));
    }

    #[test]
    fn luts_follow_exposure_contrast_and_temperature() {
        let p = AdjustParams { exposure: 1.0, ..Default::default() };
        let l = build_luts(&p);
        assert_eq!(l[0][64], 128);
        assert_eq!(l[2][200], 255);
        let c = build_luts(&AdjustParams { contrast: 1.0, ..Default::default() });
        assert!(c[1][64] < 64 && c[1][192] > 192 && c[1][128].abs_diff(128) <= 1);
        let warm = build_luts(&AdjustParams { temperature: 1.0, ..Default::default() });
        assert!(warm[2][128] > 128 && warm[0][128] < 128, "warm raises red, lowers blue");
        let mut img = ImageBuf::filled(4, 4, [100, 100, 100, 255]);
        assert!(apply(&mut img, &AdjustParams { temperature: 1.0, ..Default::default() }, &never()));
        let px = img.pixel(0, 0);
        assert!(px[2] > px[0]);
    }

    #[test]
    fn saturation_and_tone_curve() {
        let mut img = ImageBuf::filled(2, 2, [40, 80, 200, 255]);
        assert!(apply(&mut img, &AdjustParams { saturation: -1.0, ..Default::default() }, &never()));
        let px = img.pixel(0, 0);
        assert!(px[0].abs_diff(px[1]) <= 1 && px[1].abs_diff(px[2]) <= 1, "fully desaturated: {px:?}");
        let curve = build_tone_curve(&AdjustParams { shadows: 1.0, ..Default::default() });
        assert!(curve[30] > 1.2 && (curve[250] - 1.0).abs() < 0.01);
        let hi = build_tone_curve(&AdjustParams { highlights: -1.0, ..Default::default() });
        assert!(hi[240] < 0.9 && (hi[10] - 1.0).abs() < 0.01);
    }

    #[test]
    fn premultiplied_pixels_keep_alpha() {
        let mut img = ImageBuf::filled(3, 3, [50, 50, 50, 128]);
        assert!(apply(&mut img, &AdjustParams { exposure: 1.0, ..Default::default() }, &never()));
        let px = img.pixel(1, 1);
        assert_eq!(px[3], 128);
        assert!(px[0] <= 128 && px[0] > 90, "{px:?}");
    }

    #[test]
    fn box_blur_spreads_and_conserves() {
        let mut img = ImageBuf::filled(41, 31, [0, 0, 0, 255]);
        let i = (15 * 41 + 20) * 4;
        img.bgra[i..i + 3].copy_from_slice(&[255, 255, 255]);
        let before: u64 = img.bgra.iter().map(|v| u64::from(*v)).sum();
        assert!(box_blur(&mut img, 4, &never()));
        assert_eq!((img.width, img.height), (41, 31));
        let c = img.pixel(20, 15);
        assert!(c[0] < 255 && c[0] > 0);
        assert!(img.pixel(22, 17)[0] > 0, "spread diagonally");
        assert_eq!(img.pixel(0, 0), [0, 0, 0, 255]);
        let after: u64 = img.bgra.iter().map(|v| u64::from(*v)).sum();
        assert!((after as i64 - before as i64).abs() < 400, "{before} vs {after}");
        let mut flat = ImageBuf::filled(20, 20, [9, 9, 9, 255]);
        assert!(box_blur(&mut flat, 6, &never()));
        assert!(flat.bgra.chunks_exact(4).all(|p| p == [9, 9, 9, 255]));
        assert!(!box_blur(&mut flat, 3, &|| true));
    }

    #[test]
    fn pixelate_averages_blocks() {
        let mut img = ImageBuf::filled(4, 2, [0, 0, 0, 255]);
        img.bgra[0..4].copy_from_slice(&[200, 100, 40, 255]);
        pixelate(&mut img, 2);
        assert_eq!(img.pixel(0, 0), [50, 25, 10, 255]);
        assert_eq!(img.pixel(1, 1), [50, 25, 10, 255]);
        assert_eq!(img.pixel(2, 0), [0, 0, 0, 255]);
    }

    #[test]
    fn cancel_token_generations() {
        let t = CancelToken::default();
        let g1 = t.bump();
        assert!(!t.is_stale(g1));
        let g2 = t.bump();
        assert!(t.is_stale(g1) && !t.is_stale(g2));
        let mut img = ImageBuf::filled(64, 64, [1, 2, 3, 255]);
        let p = AdjustParams { exposure: 0.5, blur: 50.0, ..Default::default() };
        assert!(!apply(&mut img, &p, &|| t.is_stale(g1)));
        assert_eq!(make_proxy(&ImageBuf::filled(4000, 3000, [0, 0, 0, 255]), 2048).long_edge(), 2048);
        let mut s = AdjustParams::default();
        s.set(0, 9.0);
        s.set(8, f32::NAN);
        assert_eq!((s.exposure, s.pixelate), (2.0, 0.0));
    }

    /// Release-mode budget: a full adjust frame on a 2048 px proxy within 33 ms.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "timing budget is checked in --release")]
    fn proxy_adjust_frame_within_33ms() {
        let mut src = ImageBuf::filled(2048, 1365, [0, 0, 0, 255]);
        for (i, px) in src.bgra.chunks_exact_mut(4).enumerate() {
            let v = (i % 251) as u8;
            px.copy_from_slice(&[v, v.wrapping_mul(3), v.wrapping_mul(7), 255]);
        }
        let p = AdjustParams {
            exposure: 0.3,
            contrast: 0.2,
            temperature: 0.1,
            tint: -0.1,
            saturation: 0.25,
            highlights: -0.3,
            shadows: 0.3,
            blur: 10.0,
            pixelate: 0.0,
        };
        // Warm the thread pool path once.
        let mut warm = src.clone();
        apply(&mut warm, &p, &never());
        let mut best = std::time::Duration::MAX;
        for _ in 0..5 {
            let mut img = src.clone();
            let t = std::time::Instant::now();
            assert!(apply(&mut img, &p, &never()));
            best = best.min(t.elapsed());
        }
        eprintln!("proxy adjust 2048x1365: {:.2} ms", best.as_secs_f64() * 1e3);
        assert!(best.as_secs_f64() * 1e3 <= 33.0, "{best:?}");
    }
}
