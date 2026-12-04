//! Markup annotations: one model, one renderer for preview and export.
//!
//! Coordinates are normalised to the edited image (`0..1`), stroke widths, radii and text sizes
//! are fractions of its long edge, so an annotation survives proxy previews and full-resolution
//! export alike. Vector annotations (arrow, rounded rectangle, highlight, text) map to
//! `aether_ui::scene::Cmd` and rasterise through `aether_ui::gfx::render_cmds` into a CPU
//! `IWICBitmap` render target (`CreateWicBitmapRenderTarget`, `D2D1_RENDER_TARGET_TYPE_SOFTWARE`),
//! for the preview overlay and for export. Arrowheads are two `Line` chevrons: no arcs, ellipses
//! or polygons. Redaction is never an overlay: [`bake_redactions`] destroys the pixels first.

use std::sync::Arc;

use aether_types::DesignTokens;
use aether_ui::gfx::{render_cmds, Gfx, TargetResources};
use aether_ui::scene::{Align, Cmd, FontRole, Rect};
use serde::{Deserialize, Serialize};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_RENDER_TARGET_USAGE_NONE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::geom::PxRect;
use crate::{adjust, wic, ImageBuf};

/// Normalised rectangle (`0..1` of the image).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct NRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NRect {
    pub const FULL: NRect = NRect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };

    /// Rectangle spanning two normalised points (any order).
    pub fn from_points(a: (f32, f32), b: (f32, f32)) -> Self {
        let (x0, y0) = (a.0.min(b.0), a.1.min(b.1));
        Self { x: x0, y: y0, w: (a.0 - b.0).abs(), h: (a.1 - b.1).abs() }
    }

    /// Clamped into `0..1` (a non-finite field collapses the rect).
    pub fn clamped(self) -> Self {
        let f = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        let (x, y) = (f(self.x), f(self.y));
        Self { x, y, w: f(self.w).min(1.0 - x), h: f(self.h).min(1.0 - y) }
    }

    /// In a `place` rectangle (DIPs or px).
    pub fn place(self, place: Rect) -> Rect {
        Rect::new(place.x + self.x * place.w, place.y + self.y * place.h, self.w * place.w, self.h * place.h)
    }

    /// Integer pixels in a `w × h` image.
    pub fn px(self, w: u32, h: u32) -> PxRect {
        let c = self.clamped();
        let x0 = (c.x * w as f32).floor() as u32;
        let y0 = (c.y * h as f32).floor() as u32;
        let x1 = ((c.x + c.w) * w as f32).ceil() as u32;
        let y1 = ((c.y + c.h) * h as f32).ceil() as u32;
        PxRect { x: x0.min(w), y: y0.min(h), w: x1.min(w).saturating_sub(x0), h: y1.min(h).saturating_sub(y0) }
    }
}

/// One markup item. Colors are `0xRRGGBBAA` palette tokens chosen by the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Annotation {
    Arrow { a: (f32, f32), b: (f32, f32), width: f32, color: u32 },
    RoundRect { rect: NRect, radius: f32, width: f32, color: u32 },
    Highlight { rect: NRect, color: u32 },
    /// `block_size` (fraction of the long edge) `0` = solid fill, else pixelation blocks.
    Redact { rect: NRect, block_size: f32 },
    Text { rect: NRect, text: String, size: f32, color: u32 },
}

/// Redaction fill (opaque black, written into the pixels).
pub const REDACT_FILL: [u8; 4] = [0, 0, 0, 255];
/// Arrowhead half-angle.
const HEAD_DEG: f32 = 28.0;

impl Annotation {
    pub fn is_vector(&self) -> bool {
        !matches!(self, Annotation::Redact { .. })
    }

    /// Normalised bounds (strokes not included).
    pub fn bounds(&self) -> NRect {
        match self {
            Annotation::Arrow { a, b, .. } => NRect::from_points(*a, *b),
            Annotation::RoundRect { rect, .. }
            | Annotation::Highlight { rect, .. }
            | Annotation::Redact { rect, .. }
            | Annotation::Text { rect, .. } => *rect,
        }
    }

    /// Maps every point through `f` (geometry folding: rotate, flip, crop).
    pub fn map_points(&mut self, f: &dyn Fn((f32, f32)) -> (f32, f32)) {
        let map_rect = |r: &mut NRect| {
            let a = f((r.x, r.y));
            let b = f((r.x + r.w, r.y + r.h));
            *r = NRect::from_points(a, b);
        };
        match self {
            Annotation::Arrow { a, b, .. } => {
                *a = f(*a);
                *b = f(*b);
            }
            Annotation::RoundRect { rect, .. }
            | Annotation::Highlight { rect, .. }
            | Annotation::Redact { rect, .. }
            | Annotation::Text { rect, .. } => map_rect(rect),
        }
    }

    /// Scales long-edge-relative sizes (after a crop changes the long edge).
    pub fn scale_sizes(&mut self, k: f32) {
        match self {
            Annotation::Arrow { width, .. } => *width *= k,
            Annotation::RoundRect { radius, width, .. } => {
                *radius *= k;
                *width *= k;
            }
            Annotation::Redact { block_size, .. } => *block_size *= k,
            Annotation::Text { size, .. } => *size *= k,
            Annotation::Highlight { .. } => {}
        }
    }
}

/// Draw commands of the vector annotations placed over `place` (the image's rectangle in the
/// target's DIPs or pixels). Text uses [`FontRole::Body`]; [`rasterize`] sizes it per annotation.
/// Redactions emit nothing (they are baked into pixels).
pub fn to_cmds(anns: &[Annotation], place: Rect) -> Vec<Cmd> {
    let long = place.w.max(place.h);
    let pt = |p: (f32, f32)| (place.x + p.0 * place.w, place.y + p.1 * place.h);
    let mut out = Vec::new();
    for a in anns {
        match a {
            Annotation::Arrow { a, b, width, color } => {
                let (pa, pb) = (pt(*a), pt(*b));
                let w = (width * long).max(1.0);
                out.push(Cmd::Line { a: pa, b: pb, color: *color, width: w });
                let (dx, dy) = (pb.0 - pa.0, pb.1 - pa.1);
                let len = (dx * dx + dy * dy).sqrt();
                if len > 0.5 {
                    let head = (w * 4.0).max(long * 0.02).min(len * 0.6);
                    let (ux, uy) = (dx / len, dy / len);
                    for s in [-1.0f32, 1.0] {
                        let (sn, cs) = (s * HEAD_DEG).to_radians().sin_cos();
                        let (rx, ry) = (ux * cs - uy * sn, ux * sn + uy * cs);
                        out.push(Cmd::Line { a: pb, b: (pb.0 - rx * head, pb.1 - ry * head), color: *color, width: w });
                    }
                }
            }
            Annotation::RoundRect { rect, radius, width, color } => {
                let r = rect.place(place);
                if r.w > 0.0 && r.h > 0.0 {
                    out.push(Cmd::StrokeRect { rect: r, radius: clamp_radius(r, radius * long), color: *color, width: (width * long).max(1.0) });
                }
            }
            Annotation::Highlight { rect, color } => {
                let r = rect.place(place);
                if r.w > 0.0 && r.h > 0.0 {
                    out.push(Cmd::FillRect { rect: r, radius: 0.0, color: *color });
                }
            }
            Annotation::Text { rect, text, color, .. } => {
                let r = rect.place(place);
                if r.w > 0.0 && r.h > 0.0 && !text.is_empty() {
                    out.push(Cmd::Text { rect: r, text: Arc::from(text.as_str()), role: FontRole::Body, color: *color, align: Align::Left });
                }
            }
            Annotation::Redact { .. } => {}
        }
    }
    out
}

/// `radius` capped at `0.4 * min(w, h)` (zero circles), without the UI's 22 DIP surface cap so the
/// shape scales identically at every resolution.
pub fn clamp_radius(r: Rect, radius: f32) -> f32 {
    if !radius.is_finite() || radius <= 0.0 {
        return 0.0;
    }
    radius.min(0.4 * r.w.min(r.h).max(0.0))
}

/// Destroys the pixels under every redaction (solid fill or pixelation), in place.
pub fn bake_redactions(img: &mut ImageBuf, anns: &[Annotation]) {
    let long = img.long_edge() as f32;
    for a in anns {
        if let Annotation::Redact { rect, block_size } = a {
            let r = rect.px(img.width, img.height);
            if r.w == 0 || r.h == 0 {
                continue;
            }
            let block = (block_size * long).round();
            if block >= 2.0 {
                adjust::pixelate_rect(img, r, block as u32);
            } else {
                let stride = img.stride();
                for y in r.y..r.y + r.h {
                    let row = &mut img.bgra[y as usize * stride..(y as usize + 1) * stride];
                    for px in row[r.x as usize * 4..(r.x + r.w) as usize * 4].chunks_exact_mut(4) {
                        px.copy_from_slice(&REDACT_FILL);
                    }
                }
            }
        }
    }
}

/// A rasterised overlay placed at `(x, y)` of the image.
#[derive(Debug, Clone, PartialEq)]
pub struct Overlay {
    pub x: u32,
    pub y: u32,
    pub image: ImageBuf,
}

/// Pixel bounds of the vector annotations on a `w × h` image, padded for strokes and heads.
fn vector_bounds(anns: &[Annotation], w: u32, h: u32) -> Option<PxRect> {
    let long = w.max(h) as f32;
    let mut acc: Option<(f32, f32, f32, f32)> = None;
    for a in anns.iter().filter(|a| a.is_vector()) {
        let b = a.bounds();
        let pad = match a {
            Annotation::Arrow { width, .. } => (width * long * 4.0).max(long * 0.02) + width * long,
            Annotation::RoundRect { width, .. } => width * long + 2.0,
            _ => 2.0,
        };
        let (x0, y0) = (b.x * w as f32 - pad, b.y * h as f32 - pad);
        let (x1, y1) = ((b.x + b.w) * w as f32 + pad, (b.y + b.h) * h as f32 + pad);
        acc = Some(match acc {
            None => (x0, y0, x1, y1),
            Some(p) => (p.0.min(x0), p.1.min(y0), p.2.max(x1), p.3.max(y1)),
        });
    }
    let (x0, y0, x1, y1) = acc?;
    let (x0, y0) = (x0.floor().max(0.0) as u32, y0.floor().max(0.0) as u32);
    let (x1, y1) = (x1.ceil().min(w as f32) as u32, y1.ceil().min(h as f32) as u32);
    (x1 > x0 && y1 > y0).then_some(PxRect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

/// Renders `cmds` into a fresh `w × h` software WIC render target and reads the pixels back.
fn render_to_pixels(gfx: &Gfx, tokens: &DesignTokens, w: u32, h: u32, cmds: &[Cmd]) -> Result<ImageBuf, String> {
    let f = wic::factory()?;
    let bmp = wic::create_bitmap(&f, w, h)?;
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    // SAFETY: the WIC bitmap outlives the render target created over it; drawing is synchronous.
    let rt = unsafe { gfx.factory.CreateWicBitmapRenderTarget(&bmp, &props) }
        .map_err(|e| format!("CreateWicBitmapRenderTarget failed: {}", e.message()))?;
    let mut res = TargetResources::default();
    render_cmds(gfx, &rt, &mut res, tokens, 0, cmds).map_err(|e| format!("Annotation render failed: {}", e.message()))?;
    drop(res);
    drop(rt);
    wic::read_bitmap(&bmp)
}

/// Rasterises the vector annotations of a `w × h` image through software D2D (the one renderer
/// used by the preview overlay and by export). `None` when there is nothing to draw.
/// COM must be initialised on this thread; `gfx` must belong to it.
pub fn rasterize(gfx: &Gfx, tokens: &DesignTokens, anns: &[Annotation], w: u32, h: u32) -> Result<Option<Overlay>, String> {
    let Some(b) = vector_bounds(anns, w, h) else { return Ok(None) };
    let place = Rect::new(-(b.x as f32), -(b.y as f32), w as f32, h as f32);
    let shapes: Vec<Annotation> = anns.iter().filter(|a| a.is_vector() && !matches!(a, Annotation::Text { .. })).cloned().collect();
    let cmds = to_cmds(&shapes, place);
    let mut image = if cmds.is_empty() {
        ImageBuf { width: b.w, height: b.h, bgra: vec![0; b.w as usize * b.h as usize * 4] }
    } else {
        render_to_pixels(gfx, tokens, b.w, b.h, &cmds)?
    };
    let long = w.max(h) as f32;
    for a in anns {
        if let Annotation::Text { rect, text, size, color } = a {
            let r = rect.px(w, h);
            if r.w == 0 || r.h == 0 || text.is_empty() {
                continue;
            }
            let mut t = tokens.clone();
            t.body_size = (size * long).clamp(8.0, 2000.0);
            let cmd = Cmd::Text {
                rect: Rect::new(0.0, 0.0, r.w as f32, r.h as f32),
                text: Arc::from(text.as_str()),
                role: FontRole::Body,
                color: *color,
                align: Align::Left,
            };
            let glyphs = render_to_pixels(gfx, &t, r.w, r.h, &[cmd])?;
            composite_over(&mut image, &glyphs, r.x as i64 - b.x as i64, r.y as i64 - b.y as i64);
        }
    }
    Ok(Some(Overlay { x: b.x, y: b.y, image }))
}

/// Premultiplied source-over of `src` onto `dst` at `(x, y)` (clipped).
pub fn composite_over(dst: &mut ImageBuf, src: &ImageBuf, x: i64, y: i64) {
    let (dw, dh) = (dst.width as i64, dst.height as i64);
    for sy in 0..src.height as i64 {
        let ty = y + sy;
        if ty < 0 || ty >= dh {
            continue;
        }
        for sx in 0..src.width as i64 {
            let tx = x + sx;
            if tx < 0 || tx >= dw {
                continue;
            }
            let si = ((sy * src.width as i64 + sx) * 4) as usize;
            let sa = u32::from(src.bgra[si + 3]);
            if sa == 0 {
                continue;
            }
            let di = ((ty * dw + tx) * 4) as usize;
            for c in 0..4 {
                let d = u32::from(dst.bgra[di + c]);
                dst.bgra[di + c] = (u32::from(src.bgra[si + c]) + (d * (255 - sa) + 127) / 255).min(255) as u8;
            }
        }
    }
}

/// Final pixels: redactions baked, then the vector overlay composited (export path).
pub fn render_final(gfx: &Gfx, tokens: &DesignTokens, img: &mut ImageBuf, anns: &[Annotation]) -> Result<(), String> {
    bake_redactions(img, anns);
    if let Some(o) = rasterize(gfx, tokens, anns, img.width, img.height)? {
        composite_over(img, &o.image, i64::from(o.x), i64::from(o.y));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wic::ComScope;
    use aether_types::Config;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn sample() -> Vec<Annotation> {
        vec![
            Annotation::Arrow { a: (0.1, 0.1), b: (0.6, 0.5), width: 0.01, color: 0xE0AF_68FF },
            Annotation::RoundRect { rect: NRect { x: 0.5, y: 0.1, w: 0.4, h: 0.3 }, radius: 0.5, width: 0.008, color: 0x7AA2_F7FF },
            Annotation::Highlight { rect: NRect { x: 0.05, y: 0.7, w: 0.5, h: 0.1 }, color: 0xE0AF_6866 },
            Annotation::Redact { rect: NRect { x: 0.7, y: 0.6, w: 0.2, h: 0.3 }, block_size: 0.0 },
        ]
    }

    #[test]
    fn arrows_are_lines_only_and_radii_are_clamped() {
        let cmds = to_cmds(&sample(), Rect::new(0.0, 0.0, 400.0, 300.0));
        let lines = cmds.iter().filter(|c| matches!(c, Cmd::Line { .. })).count();
        assert_eq!(lines, 3, "shaft + two chevron strokes");
        for c in &cmds {
            assert!(matches!(c, Cmd::Line { .. } | Cmd::StrokeRect { .. } | Cmd::FillRect { .. }));
            if let Some((r, rad)) = c.rounded_shape() {
                assert!(rad <= 0.4 * r.w.min(r.h) + 1e-3, "{rad} for {r:?}");
            }
        }
        assert!(to_cmds(&[Annotation::Redact { rect: NRect::FULL, block_size: 0.0 }], Rect::new(0.0, 0.0, 9.0, 9.0)).is_empty());
        assert_eq!(clamp_radius(Rect::new(0.0, 0.0, 10.0, 100.0), 50.0), 4.0);
    }

    #[test]
    fn redaction_is_baked_into_pixels() {
        let mut img = ImageBuf::filled(100, 50, [200, 150, 100, 255]);
        bake_redactions(&mut img, &[Annotation::Redact { rect: NRect { x: 0.1, y: 0.2, w: 0.3, h: 0.4 }, block_size: 0.0 }]);
        assert_eq!(img.pixel(15, 15), REDACT_FILL);
        assert_eq!(img.pixel(5, 5), [200, 150, 100, 255]);
        // Pixelated redaction: a unique pixel inside the block can no longer be recovered.
        let mut img = ImageBuf::filled(100, 100, [0, 0, 0, 255]);
        let i = (20 * 100 + 20) * 4;
        img.bgra[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
        bake_redactions(&mut img, &[Annotation::Redact { rect: NRect { x: 0.0, y: 0.0, w: 0.5, h: 0.5 }, block_size: 0.1 }]);
        assert!(img.pixel(20, 20)[0] < 10, "{:?}", img.pixel(20, 20));
        assert_eq!(img.pixel(20, 20), img.pixel(25, 25));
    }

    #[test]
    fn folding_maps_points() {
        let mut a = Annotation::Arrow { a: (0.1, 0.2), b: (0.3, 0.4), width: 0.01, color: 1 };
        a.map_points(&|(x, y)| (1.0 - y, x));
        assert_eq!(a, Annotation::Arrow { a: (0.8, 0.1), b: (0.6, 0.3), width: 0.01, color: 1 });
        let mut r = Annotation::Highlight { rect: NRect { x: 0.1, y: 0.2, w: 0.3, h: 0.1 }, color: 1 };
        r.map_points(&|(x, y)| (1.0 - x, y));
        let b = r.bounds();
        assert!((b.x - 0.6).abs() < 1e-6 && (b.w - 0.3).abs() < 1e-6);
        let mut t = Annotation::Text { rect: NRect::FULL, text: "x".into(), size: 0.05, color: 1 };
        t.scale_sizes(2.0);
        assert!(matches!(t, Annotation::Text { size, .. } if (size - 0.1).abs() < 1e-6));
    }

    #[test]
    fn preview_and_export_share_one_renderer() {
        let _com = ComScope::mta();
        let gfx = Gfx::new().expect("d2d");
        let anns = sample();
        let a = rasterize(&gfx, &tokens(), &anns, 400, 300).unwrap().expect("overlay");
        let b = rasterize(&gfx, &tokens(), &anns, 400, 300).unwrap().expect("overlay");
        assert_eq!(a, b, "deterministic");
        assert!(a.image.bgra.chunks_exact(4).any(|p| p[3] > 0));
        // The overlay crops to the annotation bounds.
        assert!(a.image.width <= 400 && a.image.height <= 300);
        // Export at 2× renders the same geometry: the arrow shaft midpoint is inked at both sizes.
        let big = rasterize(&gfx, &tokens(), &anns, 800, 600).unwrap().unwrap();
        let ink = |o: &Overlay, x: f32, y: f32, w: u32, h: u32| {
            let (px, py) = ((x * w as f32) as u32 - o.x, (y * h as f32) as u32 - o.y);
            o.image.pixel(px, py)[3]
        };
        assert!(ink(&a, 0.35, 0.3, 400, 300) > 128);
        assert!(ink(&big, 0.35, 0.3, 800, 600) > 128);
        // Text annotation pixels land inside their rect.
        let t = vec![Annotation::Text { rect: NRect { x: 0.1, y: 0.1, w: 0.8, h: 0.5 }, text: "Aether".into(), size: 0.1, color: 0xFFFF_FFFF }];
        let o = rasterize(&gfx, &tokens(), &t, 400, 300).unwrap().unwrap();
        assert!(o.image.bgra.chunks_exact(4).any(|p| p[3] > 128), "glyphs drawn");
        let mut base = ImageBuf::filled(400, 300, [10, 10, 10, 255]);
        render_final(&gfx, &tokens(), &mut base, &anns).unwrap();
        assert_eq!(base.pixel(320, 250), REDACT_FILL);
        assert!(rasterize(&gfx, &tokens(), &[], 10, 10).unwrap().is_none());
    }

    #[test]
    fn composite_is_source_over() {
        let mut d = ImageBuf::filled(2, 1, [100, 100, 100, 255]);
        let s = ImageBuf { width: 1, height: 1, bgra: vec![0, 0, 128, 128] };
        composite_over(&mut d, &s, 1, 0);
        assert_eq!(d.pixel(0, 0), [100, 100, 100, 255]);
        assert_eq!(d.pixel(1, 0), [50, 50, 178, 255]);
        composite_over(&mut d, &s, -5, 9);
    }
}
