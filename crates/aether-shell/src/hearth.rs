//! Deterministic winter sky. Build once, then animate only the foreground snow.
use std::sync::OnceLock;

use aether_types::ThemePalette;
use aether_ui::scene::{BitmapData, Canvas, Rect};

pub const MAJOR: f32 = 0.618_034;
pub const MINOR: f32 = 1.0 - MAJOR;

// A sparse field of pinpoints with a few bright diffraction spikes. Most
// pixels stay completely off. Build BGRA directly to avoid image decoding.
fn sky() -> BitmapData {
    static SKY: OnceLock<BitmapData> = OnceLock::new();
    SKY.get_or_init(|| {
        let (width, height) = (1536, 576);
        let mut pixels = vec![0u8; width * height * 4];
        for alpha in pixels.iter_mut().skip(3).step_by(4) { *alpha = 255; }
        let mut seed = 0x79ab_84f1u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize
        };
        for i in 0..2100 {
            let x = 14 + random() % (width - 28);
            let y = 14 + random() % (height - 28);
            let bright = i % 81 == 0;
            let peak = if bright { 246. } else { (24 + random() % 147) as f32 };
            let radius = if bright { 12 } else { 2 };
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    let d = (dx * dx + dy * dy) as f32;
                    let mut light = peak * (-d * 0.84).exp();
                    if bright {
                        light += 36. * (-d / 49.).exp();
                        if dx == 0 || dy == 0 { light += 98. * (-d / 15.).exp(); }
                    }
                    let offset = ((y as i32 + dy) as usize * width + (x as i32 + dx) as usize) * 4;
                    for (ch, gain) in [1., 0.91, 0.82].into_iter().enumerate() {
                        pixels[offset + ch] = pixels[offset + ch].max((gain * light) as u8);
                    }
                }
            }
        }
        BitmapData { key: u64::from_be_bytes(*b"NIGHT001"), width: width as u32, height: height as u32, bgra: pixels.into() }
    }).clone()
}

pub fn wallpaper<A>(c: &mut Canvas<A>, r: Rect, radius: f32) {
    if r.w > 0.0 && r.h > 0.0 { c.bitmap_cover(r, radius, sky()); }
}

pub fn backdrop<A>(c: &mut Canvas<A>, r: Rect) {
    wallpaper(c, r, 0.);
    snow(c, r, 0.);
}

// Integrate a gust and a slower counter-current. Different depths move at
// different speeds. Ease out to the same still frame as reduced motion.
fn drift(depth: f32, phase: f32, remaining: f32) -> (f32, f32) {
    let t = remaining * (1.7 - 0.7 * remaining);
    let wave = |freq: f32| (phase + freq * t).sin() - phase.sin();
    let wind = 19. * phase.cos() * t + 6. * wave(5.) + 5. * (t * 6.).sin();
    let fall = (22. + depth * 65.) * (t + 0.058 * wave(8.));
    (wind * (0.45 + depth), fall)
}

pub fn snow<A>(c: &mut Canvas<A>, r: Rect, remaining: f32) {
    let s = c.tokens.ui_scale;
    let count = (r.w * r.h / (890. * s * s)).clamp(18., 320.) as u32;
    for i in 1..=count {
        let seed = i.wrapping_mul(0x9E37_79B9);
        let depth = ((seed >> 8) & 255) as f32 / 255.;
        let size = (0.85 + depth.powi(3) * 3.1) * s;
        let phase = ((seed >> 16) & 255) as f32 * std::f32::consts::TAU / 256.;
        let (dx, dy) = drift(depth, phase, remaining);
        let x = r.x + r.w * (seed >> 16) as f32 / 65535. + dx * s;
        let y = r.y + ((r.h * (seed & 255) as f32 / 255. - dy * s + size)
            .rem_euclid(r.h + 2. * size)) - size;
        if x < r.x + r.w * MINOR || x + size > r.right() || y < r.y || y + size > r.bottom() { continue; }
        let fade = ((r.bottom() - y) / (r.h * 0.22)).min(1.)
            * ((x - r.x - r.w * MINOR) / (r.w * 0.18)).min(1.);
        let ink = ThemePalette::with_alpha(c.pal.text, ((74. + depth * 173.) * fade) as u8);
        c.fill(Rect::new(x, y, size, size), size * 0.4, ink);
    }
}

#[test]
fn gusts_cross_and_settle_without_upward_jumps() {
    for phase in [0., 1., 2., 3., 4., 5.] {
        assert_eq!(drift(1., phase, 0.), (0., 0.));
        for step in 1..=100 {
            let t = step as f32 / 100.;
            assert!(drift(1., phase, t).1 > drift(1., phase, t - 0.01).1);
        }
    }
    assert!(drift(1., 0., 1.).0 * drift(1., 3., 1.).0 < 0.);
}

/// Six branched arms for the Settings masthead.
pub fn crystal(cx: f32, cy: f32, radius: f32, mut line: impl FnMut((f32, f32), (f32, f32))) {
    for (dx, dy) in [(0., 1.), (0.866, 0.5), (0.866, -0.5)] {
        for sign in [-1., 1.] {
            let at = |along: f32, across: f32| (
                cx + sign * radius * (along * dx - across * dy),
                cy + sign * radius * (along * dy + across * dx),
            );
            line((cx, cy), at(1., 0.));
            line(at(0.52, 0.), at(0.79, 0.27));
            line(at(0.52, 0.), at(0.79, -0.27));
        }
    }
}
