//! Pixel geometry on premultiplied BGRA: quarter turns, flips, EXIF orientation, crop, ±45°
//! straighten (bilinear), 2× box downsample and resize.

use crate::{par, ImageBuf};

/// Integer pixel rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PxRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// `(quarter turns clockwise, mirror horizontally afterwards)` for EXIF orientation `1..=8`.
pub fn exif_to_turns(orientation: u8) -> (u8, bool) {
    match orientation {
        2 => (0, true),
        3 => (2, false),
        4 => (2, true),
        5 => (1, true),
        6 => (1, false),
        7 => (3, true),
        8 => (3, false),
        _ => (0, false),
    }
}

/// Applies EXIF orientation `1..=8` (anything else is identity).
pub fn orient(src: ImageBuf, orientation: u8) -> ImageBuf {
    let (turns, mirror) = exif_to_turns(orientation);
    let mut out = rotate90(src, turns);
    if mirror {
        flip(&mut out, true, false);
    }
    out
}

/// Rotates by `turns` quarter turns clockwise (`turns` taken mod 4).
pub fn rotate90(src: ImageBuf, turns: u8) -> ImageBuf {
    let k = turns % 4;
    if k == 0 || src.is_empty() {
        return src;
    }
    if k == 2 {
        let mut out = src;
        rotate180_in_place(&mut out);
        return out;
    }
    let (w, h) = (src.width as usize, src.height as usize);
    let (dw, dh) = (h, w);
    let mut dst = vec![0u8; w * h * 4];
    let s = &src.bgra;
    const B: usize = 64;
    par::for_rows_mut(&mut dst, dw * 4, dh, |y0, rows| {
        let rows_n = rows.len() / (dw * 4);
        for by in (0..rows_n).step_by(B) {
            for bx in (0..dw).step_by(B) {
                for yy in by..(by + B).min(rows_n) {
                    let dy = y0 + yy;
                    let drow = &mut rows[yy * dw * 4..(yy + 1) * dw * 4];
                    for dx in bx..(bx + B).min(dw) {
                        // Clockwise: dst(X, Y) = src(Y, H-1-X); counter-clockwise: src(W-1-Y, X).
                        let (sx, sy) = if k == 1 { (dy, h - 1 - dx) } else { (w - 1 - dy, dx) };
                        let si = (sy * w + sx) * 4;
                        drow[dx * 4..dx * 4 + 4].copy_from_slice(&s[si..si + 4]);
                    }
                }
            }
        }
    });
    ImageBuf { width: dw as u32, height: dh as u32, bgra: dst }
}

fn rotate180_in_place(img: &mut ImageBuf) {
    let px: &mut [[u8; 4]] = as_px_mut(&mut img.bgra);
    px.reverse();
}

fn as_px_mut(b: &mut [u8]) -> &mut [[u8; 4]] {
    let n = b.len() / 4;
    // SAFETY: `[u8; 4]` has alignment 1 and the length is a whole number of pixels.
    unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr().cast::<[u8; 4]>(), n) }
}

/// Mirrors horizontally (`h`) and/or vertically (`v`) in place.
pub fn flip(img: &mut ImageBuf, h: bool, v: bool) {
    let (w, ht) = (img.width as usize, img.height as usize);
    if img.is_empty() {
        return;
    }
    if h {
        par::for_rows_mut(&mut img.bgra, w * 4, ht, |_, rows| {
            for row in rows.chunks_exact_mut(w * 4) {
                as_px_mut(row).reverse();
            }
        });
    }
    if v {
        let stride = w * 4;
        for y in 0..ht / 2 {
            let (top, bottom) = img.bgra.split_at_mut((ht - 1 - y) * stride);
            top[y * stride..(y + 1) * stride].swap_with_slice(&mut bottom[..stride]);
        }
    }
}

/// Copies `r` (clamped to the image) into a new buffer.
pub fn crop(src: &ImageBuf, r: PxRect) -> ImageBuf {
    let x0 = r.x.min(src.width.saturating_sub(1));
    let y0 = r.y.min(src.height.saturating_sub(1));
    let w = r.w.clamp(1, src.width - x0);
    let h = r.h.clamp(1, src.height - y0);
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for y in y0..y0 + h {
        let i = (y as usize * src.width as usize + x0 as usize) * 4;
        out.extend_from_slice(&src.bgra[i..i + w as usize * 4]);
    }
    ImageBuf { width: w, height: h, bgra: out }
}

/// Scale that makes an image rotated by `degrees` cover its own unrotated frame (no empty
/// corners).
pub fn straighten_cover_scale(w: f32, h: f32, degrees: f32) -> f32 {
    let t = degrees.to_radians().abs();
    let (s, c) = (t.sin(), t.cos());
    ((w * c + h * s) / w).max((w * s + h * c) / h).max(1.0)
}

/// Rotates by `degrees` (clamped to ±45°) about the centre, scaled to cover the frame, with
/// bilinear resampling. Same output size.
pub fn straighten(src: &ImageBuf, degrees: f32) -> ImageBuf {
    let deg = if degrees.is_finite() { degrees.clamp(-45.0, 45.0) } else { 0.0 };
    if deg.abs() < 0.01 || src.is_empty() {
        return src.clone();
    }
    let (w, h) = (src.width as f32, src.height as f32);
    let k = straighten_cover_scale(w, h, deg);
    let (sn, cs) = (-deg.to_radians()).sin_cos();
    // Inverse map: src = R(-θ) · (dst - c) / k + c.
    let (a, b) = (cs / k, -sn / k);
    let (c2, d) = (sn / k, cs / k);
    let (cx, cy) = (w * 0.5, h * 0.5);
    resample_affine(src, src.width, src.height, |x, y| {
        let (dx, dy) = (x - cx, y - cy);
        (a * dx + b * dy + cx, c2 * dx + d * dy + cy)
    })
}

/// Fills a `dw × dh` image by sampling `src` bilinearly (edge-clamped) at `map(x + 0.5, y + 0.5)`
/// (pixel centres, returned in source pixel space). `map` must be affine.
pub fn resample_affine(src: &ImageBuf, dw: u32, dh: u32, map: impl Fn(f32, f32) -> (f32, f32) + Sync) -> ImageBuf {
    let (dwu, dhu) = (dw as usize, dh as usize);
    let mut out = vec![0u8; dwu * dhu * 4];
    let o = map(0.5, 0.5);
    let ex = map(1.5, 0.5);
    let ey = map(0.5, 1.5);
    let (ix, iy) = ((ex.0 - o.0, ex.1 - o.1), (ey.0 - o.0, ey.1 - o.1));
    par::for_rows_mut(&mut out, dwu * 4, dhu, |y0, rows| {
        for (r, row) in rows.chunks_exact_mut(dwu * 4).enumerate() {
            let y = (y0 + r) as f32;
            let (mut sx, mut sy) = (o.0 + iy.0 * y, o.1 + iy.1 * y);
            for px in row.chunks_exact_mut(4) {
                px.copy_from_slice(&sample_bilinear(src, sx - 0.5, sy - 0.5));
                sx += ix.0;
                sy += ix.1;
            }
        }
    });
    ImageBuf { width: dw, height: dh, bgra: out }
}

/// Bilinear sample at continuous pixel coordinates (`(0, 0)` = first pixel centre), edge-clamped.
#[inline]
pub fn sample_bilinear(src: &ImageBuf, x: f32, y: f32) -> [u8; 4] {
    let (w, h) = (src.width as i32, src.height as i32);
    let xf = x.clamp(0.0, (w - 1) as f32);
    let yf = y.clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (xf as i32, yf as i32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (((xf - x0 as f32) * 256.0) as u32, ((yf - y0 as f32) * 256.0) as u32);
    let s = &src.bgra;
    let at = |xx: i32, yy: i32| (yy as usize * w as usize + xx as usize) * 4;
    let (i00, i10, i01, i11) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    let mut out = [0u8; 4];
    for c in 0..4 {
        let top = u32::from(s[i00 + c]) * (256 - fx) + u32::from(s[i10 + c]) * fx;
        let bot = u32::from(s[i01 + c]) * (256 - fx) + u32::from(s[i11 + c]) * fx;
        out[c] = ((top * (256 - fy) + bot * fy + 32768) >> 16) as u8;
    }
    out
}

/// 2× box downsample (`max(1, w / 2) × max(1, h / 2)`).
pub fn downsample2x(src: &ImageBuf) -> ImageBuf {
    let (w, h) = (src.width as usize, src.height as usize);
    let (dw, dh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; dw * dh * 4];
    let s = &src.bgra;
    par::for_rows_mut(&mut out, dw * 4, dh, |y0, rows| {
        for (r, row) in rows.chunks_exact_mut(dw * 4).enumerate() {
            let y = y0 + r;
            let (ya, yb) = ((2 * y).min(h - 1), (2 * y + 1).min(h - 1));
            let (ra, rb) = (&s[ya * w * 4..(ya + 1) * w * 4], &s[yb * w * 4..(yb + 1) * w * 4]);
            for (x, px) in row.chunks_exact_mut(4).enumerate() {
                let (xa, xb) = ((2 * x).min(w - 1) * 4, (2 * x + 1).min(w - 1) * 4);
                for c in 0..4 {
                    let sum = u32::from(ra[xa + c]) + u32::from(ra[xb + c]) + u32::from(rb[xa + c]) + u32::from(rb[xb + c]);
                    px[c] = ((sum + 2) >> 2) as u8;
                }
            }
        }
    });
    ImageBuf { width: dw as u32, height: dh as u32, bgra: out }
}

/// Resizes to `w × h`: repeated 2× box halving while both axes allow it, then bilinear.
pub fn resize(src: &ImageBuf, w: u32, h: u32) -> ImageBuf {
    let (w, h) = (w.max(1), h.max(1));
    if src.width == w && src.height == h {
        return src.clone();
    }
    let mut cur: Option<ImageBuf> = None;
    loop {
        let c = cur.as_ref().unwrap_or(src);
        if c.width >= w * 2 && c.height >= h * 2 {
            cur = Some(downsample2x(c));
        } else {
            break;
        }
    }
    let c = cur.as_ref().unwrap_or(src);
    if c.width == w && c.height == h {
        return cur.unwrap_or_else(|| src.clone());
    }
    let (sx, sy) = (c.width as f32 / w as f32, c.height as f32 / h as f32);
    resample_affine(c, w, h, |x, y| (x * sx, y * sy))
}

/// Size that fits `w × h` inside a `max_edge` square, keeping the aspect (never upscales).
pub fn fit_within(w: u32, h: u32, max_edge: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= max_edge || long == 0 {
        return (w.max(1), h.max(1));
    }
    let k = max_edge as f64 / long as f64;
    (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3×2 image where pixel `(x, y)` = `[x, y, 0, 255]`.
    fn coords(w: u32, h: u32) -> ImageBuf {
        let mut b = Vec::new();
        for y in 0..h {
            for x in 0..w {
                b.extend_from_slice(&[x as u8, y as u8, 0, 255]);
            }
        }
        ImageBuf { width: w, height: h, bgra: b }
    }

    #[test]
    fn quarter_turns_map_pixels() {
        let src = coords(3, 2);
        let cw = rotate90(src.clone(), 1);
        assert_eq!((cw.width, cw.height), (2, 3));
        // Clockwise: the bottom-left source pixel lands top-left.
        assert_eq!(cw.pixel(0, 0), [0, 1, 0, 255]);
        assert_eq!(cw.pixel(1, 0), [0, 0, 0, 255]);
        assert_eq!(cw.pixel(1, 2), [2, 0, 0, 255]);
        let ccw = rotate90(src.clone(), 3);
        assert_eq!(ccw.pixel(0, 0), [2, 0, 0, 255]);
        let r180 = rotate90(src.clone(), 2);
        assert_eq!(r180.pixel(0, 0), [2, 1, 0, 255]);
        assert_eq!(rotate90(rotate90(src.clone(), 1), 3), src);
        assert_eq!(rotate90(src.clone(), 4), src);
    }

    #[test]
    fn exif_orientations_match_reference_mappings() {
        let src = coords(3, 2);
        // Transpose (5): (x, y) -> (y, x).
        let t = orient(src.clone(), 5);
        assert_eq!((t.width, t.height), (2, 3));
        for y in 0..2 {
            for x in 0..3 {
                assert_eq!(t.pixel(y, x), src.pixel(x, y));
            }
        }
        // Transverse (7): (x, y) -> (H-1-y, W-1-x).
        let tv = orient(src.clone(), 7);
        for y in 0..2 {
            for x in 0..3 {
                assert_eq!(tv.pixel(1 - y, 2 - x), src.pixel(x, y));
            }
        }
        let fh = orient(src.clone(), 2);
        assert_eq!(fh.pixel(0, 0), src.pixel(2, 0));
        let fv = orient(src.clone(), 4);
        assert_eq!(fv.pixel(0, 0), src.pixel(0, 1));
        assert_eq!(orient(src.clone(), 1), src);
        assert_eq!(orient(src.clone(), 0), src);
        assert_eq!(orient(src.clone(), 6), rotate90(src.clone(), 1));
        assert_eq!(orient(src.clone(), 8), rotate90(src, 3));
    }

    #[test]
    fn flips_and_crop() {
        let mut b = coords(4, 3);
        flip(&mut b, true, true);
        assert_eq!(b.pixel(0, 0), [3, 2, 0, 255]);
        let c = crop(&coords(4, 3), PxRect { x: 1, y: 1, w: 2, h: 5 });
        assert_eq!((c.width, c.height), (2, 2));
        assert_eq!(c.pixel(0, 0), [1, 1, 0, 255]);
    }

    #[test]
    fn straighten_keeps_size_and_centre() {
        let src = ImageBuf::filled(101, 61, [10, 20, 30, 255]);
        let out = straighten(&src, 12.0);
        assert_eq!((out.width, out.height), (101, 61));
        // Cover scale: no transparent corners.
        assert!(out.bgra.chunks_exact(4).all(|p| p == [10, 20, 30, 255]));
        let mut g = coords(9, 9);
        g.bgra.iter_mut().skip(2).step_by(4).for_each(|v| *v = 0);
        let same = straighten(&g, 0.0);
        assert_eq!(same, g);
        assert!(straighten_cover_scale(100.0, 50.0, 45.0) > 1.4);
        assert_eq!(straighten_cover_scale(100.0, 50.0, 0.0), 1.0);
    }

    #[test]
    fn downsample_and_resize() {
        let src = ImageBuf::filled(9, 5, [100, 50, 25, 255]);
        let d = downsample2x(&src);
        assert_eq!((d.width, d.height), (4, 2));
        assert!(d.bgra.chunks_exact(4).all(|p| p == [100, 50, 25, 255]));
        let r = resize(&ImageBuf::filled(1000, 600, [9, 9, 9, 255]), 123, 77);
        assert_eq!((r.width, r.height), (123, 77));
        assert!(r.bgra.chunks_exact(4).all(|p| p == [9, 9, 9, 255]));
        assert_eq!(fit_within(6000, 4000, 2048), (2048, 1365));
        assert_eq!(fit_within(100, 50, 2048), (100, 50));
    }
}
