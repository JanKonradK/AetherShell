//! 2× box-downsampled mip pyramid with 2048² tiles per level.
//!
//! Level 0 is the decoded image; level `n` halves level `n - 1` (built lazily). The viewer picks
//! the smallest level that is still at least as sharp as the zoom and draws only the visible tiles,
//! each as one `Cmd::BitmapLive` with a `src` sub-rectangle.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use aether_ui::scene::{BitmapData, Rect};
use parking_lot::Mutex;

use crate::{geom, ImageBuf};

/// Tile edge in pixels.
pub const TILE: u32 = 2048;
/// Tile bitmaps kept before older ones are dropped.
const MAX_CACHED_TILES: usize = 24;

/// One tile to draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileDraw {
    pub level: usize,
    pub tx: u32,
    pub ty: u32,
    /// Sub-rectangle in tile bitmap pixels.
    pub src: Rect,
    /// Destination in view DIPs.
    pub dst: Rect,
}

/// Image px → view DIPs: `(ox + x * zoom, oy + y * zoom)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewXf {
    pub zoom: f32,
    pub ox: f32,
    pub oy: f32,
}

impl ViewXf {
    pub fn to_view(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (self.ox + x * self.zoom, self.oy + y * self.zoom)
    }

    pub fn to_image(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let z = if self.zoom > 0.0 { self.zoom } else { 1.0 };
        ((x - self.ox) / z, (y - self.oy) / z)
    }
}

/// Number of levels for a `w × h` image (down to a long edge of at most 256 px).
pub fn level_count(w: u32, h: u32) -> usize {
    let mut n = 1;
    let (mut w, mut h) = (w, h);
    while w.max(h) > 256 && w > 1 && h > 1 {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        n += 1;
    }
    n
}

/// Size of level `l`.
pub fn level_size(w: u32, h: u32, l: usize) -> (u32, u32) {
    let (mut w, mut h) = (w, h);
    for _ in 0..l {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    (w, h)
}

/// Level for a device zoom (device pixels per image pixel): the smallest level whose scale is
/// still `>= zoom`, clamped to `levels - 1`.
pub fn level_for_zoom(device_zoom: f32, levels: usize) -> usize {
    if !(device_zoom.is_finite() && device_zoom > 0.0) || levels <= 1 {
        return 0;
    }
    let l = (1.0 / device_zoom).log2().floor();
    if l <= 0.0 {
        0
    } else {
        (l as usize).min(levels - 1)
    }
}

/// Tiles of level `level` (of a `w × h` image) that intersect `viewport` under `xf`.
pub fn visible_tiles(w: u32, h: u32, level: usize, xf: ViewXf, viewport: Rect) -> Vec<TileDraw> {
    let (lw, lh) = level_size(w, h, level);
    let (sx, sy) = (lw as f32 / w as f32, lh as f32 / h as f32);
    let (a, b) = (xf.to_image((viewport.x, viewport.y)), xf.to_image((viewport.right(), viewport.bottom())));
    // Visible region in level pixels.
    let vx0 = (a.0.max(0.0) * sx).floor().max(0.0);
    let vy0 = (a.1.max(0.0) * sy).floor().max(0.0);
    let vx1 = (b.0.min(w as f32) * sx).ceil().min(lw as f32);
    let vy1 = (b.1.min(h as f32) * sy).ceil().min(lh as f32);
    if vx1 <= vx0 || vy1 <= vy0 {
        return Vec::new();
    }
    let (t0x, t0y) = ((vx0 as u32) / TILE, (vy0 as u32) / TILE);
    let (t1x, t1y) = ((vx1 as u32 - 1) / TILE, (vy1 as u32 - 1) / TILE);
    let mut out = Vec::new();
    for ty in t0y..=t1y {
        for tx in t0x..=t1x {
            let (x0, y0) = (tx * TILE, ty * TILE);
            let (tw, th) = (TILE.min(lw - x0), TILE.min(lh - y0));
            let tile = Rect::new(x0 as f32, y0 as f32, tw as f32, th as f32);
            let vis = Rect::new(vx0, vy0, vx1 - vx0, vy1 - vy0);
            let Some(r) = tile.intersect(&vis) else { continue };
            let src = Rect::new(r.x - x0 as f32, r.y - y0 as f32, r.w, r.h);
            let (p0, p1) = (xf.to_view((r.x / sx, r.y / sy)), xf.to_view((r.right() / sx, r.bottom() / sy)));
            out.push(TileDraw { level, tx, ty, src, dst: Rect::new(p0.0, p0.1, p1.0 - p0.0, p1.1 - p0.1) });
        }
    }
    out
}

/// Fit zoom (DIPs per image px) for a `w × h` image in `view`, never above 1:1.
pub fn fit_zoom(w: u32, h: u32, view: Rect) -> f32 {
    if w == 0 || h == 0 || view.w <= 0.0 || view.h <= 0.0 {
        return 1.0;
    }
    (view.w / w as f32).min(view.h / h as f32).min(1.0)
}

/// Mip pyramid over an image. Thread-safe; levels and tiles are built on demand.
pub struct Pyramid {
    /// Distinguishes pyramids in `BitmapLive` slot keys.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    levels: Vec<OnceLock<Arc<ImageBuf>>>,
    tiles: Mutex<TileCache>,
}

#[derive(Default)]
struct TileCache {
    map: HashMap<(usize, u32, u32), (Arc<BitmapData>, u64)>,
    clock: u64,
}

impl Pyramid {
    pub fn new(id: u64, base: Arc<ImageBuf>) -> Self {
        let n = level_count(base.width, base.height);
        let levels: Vec<OnceLock<Arc<ImageBuf>>> = (0..n).map(|_| OnceLock::new()).collect();
        let (width, height) = (base.width, base.height);
        let _ = levels[0].set(base);
        Self { id, width, height, levels, tiles: Mutex::new(TileCache::default()) }
    }

    pub fn levels(&self) -> usize {
        self.levels.len()
    }

    /// Level `l` (built from the level above on first use).
    pub fn level(&self, l: usize) -> Arc<ImageBuf> {
        let l = l.min(self.levels.len() - 1);
        if let Some(b) = self.levels[l].get() {
            return b.clone();
        }
        let above = self.level(l - 1);
        self.levels[l].get_or_init(|| Arc::new(geom::downsample2x(&above))).clone()
    }

    /// The full-resolution image.
    pub fn base(&self) -> Arc<ImageBuf> {
        self.level(0)
    }

    /// `BitmapLive` slot of a tile (stable per pyramid / level / tile).
    pub fn slot(&self, level: usize, tx: u32, ty: u32) -> u64 {
        crate::fnv1a(self.id, &[(level as u64).to_le_bytes(), u64::from(tx).to_le_bytes(), u64::from(ty).to_le_bytes()].concat())
    }

    /// Bitmap of tile `(tx, ty)` of level `level` (copied out once, then cached).
    pub fn tile(&self, level: usize, tx: u32, ty: u32) -> Arc<BitmapData> {
        let key = (level, tx, ty);
        {
            let mut c = self.tiles.lock();
            c.clock += 1;
            let now = c.clock;
            if let Some((b, used)) = c.map.get_mut(&key) {
                *used = now;
                return b.clone();
            }
        }
        let lv = self.level(level);
        let (x0, y0) = (tx * TILE, ty * TILE);
        let (tw, th) = (TILE.min(lv.width.saturating_sub(x0)).max(1), TILE.min(lv.height.saturating_sub(y0)).max(1));
        let bgra: Arc<[u8]> = if x0 == 0 && y0 == 0 && tw == lv.width && th == lv.height {
            Arc::from(lv.bgra.as_slice())
        } else {
            let mut v = Vec::with_capacity(tw as usize * th as usize * 4);
            for y in y0..y0 + th {
                let i = (y as usize * lv.width as usize + x0 as usize) * 4;
                v.extend_from_slice(&lv.bgra[i..i + tw as usize * 4]);
            }
            Arc::from(v)
        };
        let bmp = Arc::new(BitmapData { key: self.slot(level, tx, ty), width: tw, height: th, bgra });
        let mut c = self.tiles.lock();
        if c.map.len() >= MAX_CACHED_TILES {
            if let Some(oldest) = c.map.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| *k) {
                c.map.remove(&oldest);
            }
        }
        let now = c.clock;
        c.map.insert(key, (bmp.clone(), now));
        bmp
    }

    /// Visible tiles for `xf` in `viewport` at `dpi_scale` device px per DIP, with bitmaps.
    pub fn frame(&self, xf: ViewXf, viewport: Rect, dpi_scale: f32) -> Vec<(TileDraw, Arc<BitmapData>)> {
        let level = level_for_zoom(xf.zoom * dpi_scale.max(0.1), self.levels());
        visible_tiles(self.width, self.height, level, xf, viewport)
            .into_iter()
            .map(|t| {
                let b = self.tile(t.level, t.tx, t.ty);
                (t, b)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_selection() {
        assert_eq!(level_for_zoom(1.0, 6), 0);
        assert_eq!(level_for_zoom(4.0, 6), 0);
        assert_eq!(level_for_zoom(0.6, 6), 0);
        assert_eq!(level_for_zoom(0.5, 6), 1);
        assert_eq!(level_for_zoom(0.3, 6), 1);
        assert_eq!(level_for_zoom(0.25, 6), 2);
        assert_eq!(level_for_zoom(0.01, 6), 5);
        assert_eq!(level_for_zoom(f32::NAN, 6), 0);
        assert_eq!(level_count(6000, 4000), 6);
        assert_eq!(level_count(200, 100), 1);
        assert_eq!(level_size(6000, 4000, 2), (1500, 1000));
    }

    #[test]
    fn tiles_cover_the_visible_region_only() {
        // 6000 × 4000 at 1:1, viewport 1000 × 800 panned to (3000, 2000).
        let xf = ViewXf { zoom: 1.0, ox: -1500.0, oy: -1500.0 };
        let vp = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let t = visible_tiles(6000, 4000, 0, xf, vp);
        // Image x 1500..2500 spans tiles 0 and 1; y 1500..2300 spans tiles 0 and 1.
        assert_eq!(t.len(), 4);
        let total: f32 = t.iter().map(|d| d.dst.w * d.dst.h).sum();
        assert!((total - 1000.0 * 800.0).abs() < 1.0, "{total}");
        for d in &t {
            assert!(d.src.x >= 0.0 && d.src.right() <= TILE as f32 && d.src.bottom() <= TILE as f32);
            assert!(d.dst.x >= -0.01 && d.dst.right() <= 1000.01);
        }
        // Fit: whole image at level 2 is a single tile.
        let z = fit_zoom(6000, 4000, Rect::new(0.0, 0.0, 1500.0, 1000.0));
        assert_eq!(z, 0.25);
        let fit = visible_tiles(6000, 4000, level_for_zoom(z, 6), ViewXf { zoom: z, ox: 0.0, oy: 0.0 }, Rect::new(0.0, 0.0, 1500.0, 1000.0));
        assert_eq!(fit.len(), 1);
        assert_eq!(fit[0].level, 2);
        assert_eq!(fit[0].src, Rect::new(0.0, 0.0, 1500.0, 1000.0));
        // Off-screen: nothing.
        assert!(visible_tiles(100, 100, 0, ViewXf { zoom: 1.0, ox: 500.0, oy: 0.0 }, Rect::new(0.0, 0.0, 400.0, 400.0)).is_empty());
    }

    #[test]
    fn pyramid_builds_levels_and_caches_tiles() {
        let base = Arc::new(ImageBuf::filled(5000, 300, [1, 2, 3, 255]));
        let p = Pyramid::new(7, base);
        assert_eq!(p.levels(), 6);
        let l2 = p.level(2);
        assert_eq!((l2.width, l2.height), (1250, 75));
        let t = p.tile(0, 2, 0);
        assert_eq!((t.width, t.height), (5000 - 4096, 300));
        assert!(Arc::ptr_eq(&t, &p.tile(0, 2, 0)));
        assert_ne!(p.slot(0, 0, 0), p.slot(1, 0, 0));
        let f = p.frame(ViewXf { zoom: 0.2, ox: 0.0, oy: 0.0 }, Rect::new(0.0, 0.0, 1000.0, 60.0), 1.0);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].0.level, 2);
        assert_eq!(f[0].1.width, 1250);
    }
}
