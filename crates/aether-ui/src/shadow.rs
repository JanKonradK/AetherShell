//! Cached two-layer soft drop shadow (wide ambient + tight key light) rendered in a click-through
//! companion HWND ([`ShadowHost`]), or baked 9-slice into a surface's own canvas ([`BakedShadow`]).
//! Pure per-pixel distance falloff: no ellipses, arcs or blur kernels.

use std::collections::HashMap;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::present::RectPx;
use crate::scene::{BitmapData, Cmd, Rect};

unsafe extern "system" fn shadow_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: passes on the message this window procedure was called with.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Distance over which the shadow fades out, in physical pixels.
pub const SHADOW_SPREAD: i32 = 32;
/// Extra rows below the owner covered by the bitmap (the ambient layer's downward offset).
const DY: i32 = 8;
const MAX_RADIUS_PX: i32 = 48;

/// One light of the shadow: owner outline shifted down by `dy`, fading to zero over `blur`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layer {
    dy: f32,
    blur: f32,
    alpha: f32,
}

/// Wide, faint ambient occlusion (24 px, α≈0.10).
const AMBIENT: Layer = Layer { dy: 8.0, blur: 24.0, alpha: 0.10 };
/// Tight, darker key-light contact shadow (6 px, α≈0.18).
const KEY: Layer = Layer { dy: 3.0, blur: 6.0, alpha: 0.18 };
/// Strongest combined alpha at any strength.
const MAX_ALPHA: f32 = 150.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ShadowKey {
    w: i32,
    h: i32,
    radius_px: i32,
    strength_pct: u8,
}

/// Manages a click-through companion shadow window synced behind a floating popup HWND.
#[derive(Default)]
pub struct ShadowHost {
    hwnd: HWND,
    cache: HashMap<ShadowKey, (HDC, HBITMAP, HGDIOBJ)>,
    last_key: Option<ShadowKey>,
    /// Physical top-left the shadow window was last committed at.
    origin: Option<(i32, i32)>,
}

impl ShadowHost {
    /// The companion window, once created.
    pub fn hwnd(&self) -> Option<HWND> {
        (!self.hwnd.is_invalid()).then_some(self.hwnd)
    }

    /// Physical top-left last committed by [`Self::sync_behind`], while shown. Overlay motion moves
    /// the shadow from here with zero-copy ULW updates, in lockstep with its owner.
    pub fn origin(&self) -> Option<(i32, i32)> {
        self.origin
    }

    pub fn ensure_created(&mut self) -> Option<HWND> {
        if !self.hwnd.is_invalid() {
            return Some(self.hwnd);
        }
        // SAFETY: registers class & creates hidden click-through layered companion window.
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            let class = w!("AetherShadowHost");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(shadow_wndproc),
                hInstance: hinst.into(),
                lpszClassName: class,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .ok()?;
            // No DWM frame, border or corner rounding on the companion: it is pure per-pixel alpha.
            crate::gfx::apply_dwm_style(hwnd, false);
            self.hwnd = hwnd;
            Some(hwnd)
        }
    }

    /// [`Self::sync_behind`], then z-orders the shadow directly below `owner`, so no other
    /// topmost window can slip between a surface and its own shadow.
    pub fn sync_behind_owner(&mut self, owner: HWND, owner_rc: RECT, radius_px: i32, strength: f32, alpha: u8) {
        self.sync_behind(owner_rc, radius_px, strength, alpha);
        if !self.hwnd.is_invalid() && strength > 0.01 && alpha > 0 && !owner.is_invalid() {
            // SAFETY: owns `self.hwnd`; `owner` is a live window handle supplied by the caller.
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(owner), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    pub fn sync_behind(&mut self, owner_rc: RECT, radius_px: i32, strength: f32, alpha: u8) {
        if strength <= 0.01 || alpha == 0 {
            self.hide();
            return;
        }
        let Some(hwnd) = self.ensure_created() else {
            return;
        };
        let ow = (owner_rc.right - owner_rc.left).max(1);
        let oh = (owner_rc.bottom - owner_rc.top).max(1);
        let spread = SHADOW_SPREAD;
        let sw = ow + spread * 2;
        let sh = oh + spread * 2 + DY;
        let key = ShadowKey {
            w: sw,
            h: sh,
            radius_px: radius_px.clamp(0, MAX_RADIUS_PX),
            strength_pct: (strength.clamp(0.0, 1.5) * 100.0).round() as u8,
        };
        if !self.cache.contains_key(&key) {
            if self.cache.len() > 8 {
                self.clear_cache();
            }
            if let Some(entry) = build_shadow_dib(ow, oh, spread, key.radius_px, strength) {
                self.cache.insert(key, entry);
            }
        }
        let Some(&(mem_dc, _, _)) = self.cache.get(&key) else {
            return;
        };
        let changed = self.last_key != Some(key);
        self.last_key = Some(key);
        let dst = POINT {
            x: owner_rc.left - spread,
            y: owner_rc.top - spread,
        };
        let sz = SIZE { cx: sw, cy: sh };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: valid companion HWND positioned below `owner_rc` with cached DIB or zero-copy transform.
        unsafe {
            let info = UPDATELAYEREDWINDOWINFO {
                cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                hdcDst: HDC::default(),
                pptDst: &dst,
                psize: if changed { &sz } else { std::ptr::null() },
                hdcSrc: if changed { mem_dc } else { HDC::default() },
                pptSrc: if changed { &src } else { std::ptr::null() },
                crKey: COLORREF(0),
                pblend: &blend,
                dwFlags: ULW_ALPHA,
                prcDirty: std::ptr::null(),
            };
            let _ = UpdateLayeredWindowIndirect(hwnd, &info);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        self.origin = Some((dst.x, dst.y));
    }

    pub fn hide(&mut self) {
        self.origin = None;
        self.last_key = None;
        if !self.hwnd.is_invalid() {
            // SAFETY: owns `self.hwnd`.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        self.clear_cache();
    }

    fn clear_cache(&mut self) {
        // SAFETY: releases cached GDI handles owned exclusively by `ShadowHost`.
        unsafe {
            for (_, (dc, bmp, prev)) in self.cache.drain() {
                let _ = SelectObject(dc, prev);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
            }
        }
    }
}

impl Drop for ShadowHost {
    fn drop(&mut self) {
        self.clear_cache();
        if !self.hwnd.is_invalid() {
            // SAFETY: destroys companion window owned by `ShadowHost`.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

/// Signed distance to a rounded rectangle of half size `half` centred on the origin.
fn rounded_distance((x, y): (f32, f32), half: (f32, f32), rad: f32) -> f32 {
    let (px, py) = (x.abs() - (half.0 - rad), y.abs() - (half.1 - rad));
    px.max(0.0).hypot(py.max(0.0)) + px.max(py).min(0.0) - rad
}

/// Coverage of one layer at signed distance `d` from its shifted outline: a smoothstep from full
/// at the outline to zero at `blur`.
fn layer_alpha(layer: Layer, d: f32) -> f32 {
    let t = (1.0 - d.max(0.0) / layer.blur).clamp(0.0, 1.0);
    layer.alpha * t * t * (3.0 - 2.0 * t)
}

/// Writes the shadow of an `ow` x `oh` owner into a zeroed premultiplied bitmap that surrounds it by
/// `spread`, plus [`DY`] at the bottom. The hole follows the owner itself, so no gap opens above it,
/// while each light follows the owner shifted down by its own offset; the lights combine like
/// stacked translucent layers.
fn paint_shadow(px: &mut [u32], ow: i32, oh: i32, spread: i32, radius: i32, strength: f32) {
    let (w, h) = (ow + spread * 2, oh + spread * 2 + DY);
    let half = (ow as f32 * 0.5, oh as f32 * 0.5);
    let rad = (radius as f32).min(half.0.min(half.1));
    let (cx, cy) = (spread as f32 + half.0, spread as f32 + half.1);
    let scale = 255.0 * strength.clamp(0.0, 1.5);
    for y in 0..h {
        let dy = y as f32 + 0.5 - cy;
        let row = (y * w) as usize;
        // Between the corners everything but the outermost pixel columns is covered by the owner.
        let solid = dy.abs() < half.1 - rad.max(1.0) && ow > 2;
        let mut x = 0;
        while x < w {
            if solid && x == spread + 1 {
                x = spread + ow - 1;
            }
            let dx = x as f32 + 0.5 - cx;
            if rounded_distance((dx, dy), half, rad) >= -1.0 {
                let [amb, key] = [AMBIENT, KEY].map(|l| layer_alpha(l, rounded_distance((dx, dy - l.dy), half, rad)));
                let cover = 1.0 - (1.0 - amb) * (1.0 - key);
                let a = (cover * scale).min(MAX_ALPHA).round() as u32;
                // Premultiplied pure black shadow: R=0,G=0,B=0,A=a
                px[row + x as usize] = a << 24;
            }
            x += 1;
        }
    }
}

fn build_shadow_dib(ow: i32, oh: i32, spread: i32, radius: i32, strength: f32) -> Option<(HDC, HBITMAP, HGDIOBJ)> {
    let (w, h) = (ow + spread * 2, oh + spread * 2 + DY);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: creates a zeroed top-down PBGRA DIB of exactly `w * h` pixels and paints into it.
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let _ = ReleaseDC(None, screen);
        if dc.is_invalid() {
            return None;
        }
        let mut bits = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let prev = SelectObject(dc, bmp.into());
        let slice = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
        paint_shadow(slice, ow, oh, spread, radius, strength);
        Some((dc, bmp, prev))
    }
}


// ---- Baked 9-slice shadow (painted into the surface's own DIB) --------------------------------
//
// Floating surfaces that own their padding (popovers, the Dock) bake the shadow into their own
// premultiplied canvas instead of a companion HWND: one small source tile set per
// (radius, DPI, strength) is computed per pixel, then 4 corners + 4 one-pixel edge strips are
// blitted (or drawn as D2D bitmaps) around any card size.

/// Shadow margin around a card, in DIPs (the window padding the shadow lives in).
pub const BAKED_MARGIN_DIP: f32 = 12.0;
/// The outermost pixels fade smoothly to alpha 0, so the padding's outer edge never takes clicks.
pub const BAKED_FADE_PX: i32 = 4;

/// Ambient (DIPs): falls 3 below, fades over 9 -> fits the 12 DIP margin.
const BAKED_AMBIENT: Layer = Layer { dy: 3.0, blur: 9.0, alpha: 0.10 };
/// Key light (DIPs): tight contact shadow.
const BAKED_KEY: Layer = Layer { dy: 1.0, blur: 3.0, alpha: 0.16 };

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct BakedKey {
    radius_px: i32,
    dpi: u32,
    strength_pct: u16,
}

/// Pre-computed 9-slice shadow tiles for one corner radius / DPI / strength.
#[derive(Debug, Clone)]
pub struct BakedShadow {
    key: BakedKey,
    /// Margin `M` (physical px) around the card.
    margin: i32,
    /// Card-side extent `I` of a corner tile (corner radius + light offset + 1).
    inner: i32,
    /// Corner tiles (`M + I` square): top-left, top-right, bottom-left, bottom-right.
    corners: [Vec<u32>; 4],
    /// Edge strips including the card's 1 px anti-aliased rim: top / bottom (`1 x (M + 1)`),
    /// left / right (`(M + 1) x 1`).
    edges: [Vec<u32>; 4],
}

/// Physical shadow margin at `dpi`.
pub fn baked_margin_px(dpi: u32) -> i32 {
    (BAKED_MARGIN_DIP * dpi.max(96) as f32 / 96.0).floor() as i32
}

impl BakedShadow {
    /// `radius_px` is the card's corner radius in physical pixels.
    pub fn new(radius_px: i32, dpi: u32, strength: f32) -> Self {
        let dpi = dpi.max(96);
        let s = dpi as f32 / 96.0;
        let strength = if strength.is_finite() { strength.clamp(0.0, 1.5) } else { 1.0 };
        let key = BakedKey { radius_px: radius_px.clamp(0, MAX_RADIUS_PX), dpi, strength_pct: (strength * 100.0).round() as u16 };
        let margin = baked_margin_px(dpi);
        let dy = (BAKED_AMBIENT.dy.max(BAKED_KEY.dy) * s).ceil() as i32;
        let inner = key.radius_px + dy + 1;
        // Minimal source: a `(2I + 1)²` card in its margin; the centre row / column are the strips.
        let card = 2 * inner + 1;
        let size = card + 2 * margin;
        let src = baked_pixels((size, size), RectPx { l: margin, t: margin, r: margin + card, b: margin + card }, key.radius_px, s, strength);
        let tile = margin + inner;
        let cut = |x0: i32, y0: i32, w: i32, h: i32| -> Vec<u32> {
            (y0..y0 + h).flat_map(|y| (x0..x0 + w).map(move |x| (x, y))).map(|(x, y)| src[(y * size + x) as usize]).collect()
        };
        let far = size - tile;
        let mid = margin + inner;
        Self {
            key,
            margin,
            inner,
            corners: [cut(0, 0, tile, tile), cut(far, 0, tile, tile), cut(0, far, tile, tile), cut(far, far, tile, tile)],
            edges: [
                cut(mid, 0, 1, margin + 1),
                cut(mid, size - margin - 1, 1, margin + 1),
                cut(0, mid, margin + 1, 1),
                cut(size - margin - 1, mid, margin + 1, 1),
            ],
        }
    }

    pub fn margin_px(&self) -> i32 {
        self.margin
    }

    /// Smallest card (each side, physical px) the 9-slice covers exactly.
    pub fn min_card_px(&self) -> i32 {
        2 * self.inner + 1
    }

    /// Paints the shadow of `card` (physical px, inside a `w x h` premultiplied top-down
    /// buffer with at least [`Self::margin_px`] around it). Pixels under the card stay untouched
    /// except its anti-aliased rim; cards smaller than [`Self::min_card_px`] are painted directly.
    pub fn paint(&self, px: &mut [u32], (w, h): (i32, i32), card: RectPx) {
        if (w * h) as usize > px.len() || card.is_empty() {
            return;
        }
        let m = self.margin;
        if card.width() < self.min_card_px() || card.height() < self.min_card_px() {
            let s = self.key.dpi as f32 / 96.0;
            let canvas = RectPx { l: card.l - m, t: card.t - m, r: card.r + m, b: card.b + m };
            let local = RectPx { l: m, t: m, r: m + card.width(), b: m + card.height() };
            let src = baked_pixels((canvas.width(), canvas.height()), local, self.key.radius_px, s, self.key.strength_pct as f32 / 100.0);
            blit(px, (w, h), &src, canvas.width(), (canvas.l, canvas.t), (canvas.width(), canvas.height()));
            return;
        }
        let tile = m + self.inner;
        let (l, t, r, b) = (card.l - m, card.t - m, card.r + m, card.b + m);
        blit(px, (w, h), &self.corners[0], tile, (l, t), (tile, tile));
        blit(px, (w, h), &self.corners[1], tile, (r - tile, t), (tile, tile));
        blit(px, (w, h), &self.corners[2], tile, (l, b - tile), (tile, tile));
        blit(px, (w, h), &self.corners[3], tile, (r - tile, b - tile), (tile, tile));
        let (x0, x1) = (card.l + self.inner, card.r - self.inner);
        let (y0, y1) = (card.t + self.inner, card.b - self.inner);
        for x in x0..x1 {
            blit(px, (w, h), &self.edges[0], 1, (x, t), (1, m + 1));
            blit(px, (w, h), &self.edges[1], 1, (x, card.b - 1), (1, m + 1));
        }
        for y in y0..y1 {
            blit(px, (w, h), &self.edges[2], m + 1, (l, y), (m + 1, 1));
            blit(px, (w, h), &self.edges[3], m + 1, (card.r - 1, y), (m + 1, 1));
        }
    }

    /// Canvas commands drawing the shadow around `card` (DIPs) at this shadow's DPI: four corner
    /// bitmaps and four stretched one-pixel edge strips. Draw them before the card itself.
    pub fn cmds(&self, card: Rect) -> Vec<Cmd> {
        let s = self.key.dpi as f32 / 96.0;
        let (m, tile) = (self.margin as f32 / s, (self.margin + self.inner) as f32 / s);
        let inner = self.inner as f32 / s;
        if card.w < self.min_card_px() as f32 / s || card.h < self.min_card_px() as f32 / s {
            // Small cards: one directly painted bitmap.
            let (cw, ch) = ((card.w * s).round() as i32, (card.h * s).round() as i32);
            let mp = self.margin;
            let (bw, bh) = (cw + 2 * mp, ch + 2 * mp);
            let px = baked_pixels((bw, bh), RectPx { l: mp, t: mp, r: mp + cw, b: mp + ch }, self.key.radius_px, s, self.key.strength_pct as f32 / 100.0);
            let key = self.bitmap_key(100 + ((cw as u64) << 16) + ch as u64);
            return vec![Cmd::Bitmap { rect: Rect::new(card.x - m, card.y - m, card.w + 2.0 * m, card.h + 2.0 * m), bitmap: to_bitmap(key, bw, bh, &px) }];
        }
        let tp = self.margin + self.inner;
        let mut out = Vec::with_capacity(8);
        let corner_at = [(card.x - m, card.y - m), (card.right() + m - tile, card.y - m), (card.x - m, card.bottom() + m - tile), (card.right() + m - tile, card.bottom() + m - tile)];
        for (i, (x, y)) in corner_at.into_iter().enumerate() {
            out.push(Cmd::Bitmap { rect: Rect::new(x, y, tile, tile), bitmap: to_bitmap(self.bitmap_key(i as u64), tp, tp, &self.corners[i]) });
        }
        let span_w = (card.w - 2.0 * inner).max(0.0);
        let span_h = (card.h - 2.0 * inner).max(0.0);
        let (rim, mp) = (1.0 / s, self.margin + 1);
        let strips = [
            (Rect::new(card.x + inner, card.y - m, span_w, m + rim), 1, mp),
            (Rect::new(card.x + inner, card.bottom() - rim, span_w, m + rim), 1, mp),
            (Rect::new(card.x - m, card.y + inner, m + rim, span_h), mp, 1),
            (Rect::new(card.right() - rim, card.y + inner, m + rim, span_h), mp, 1),
        ];
        for (i, (rect, bw, bh)) in strips.into_iter().enumerate() {
            out.push(Cmd::Bitmap { rect, bitmap: to_bitmap(self.bitmap_key(4 + i as u64), bw, bh, &self.edges[i]) });
        }
        out
    }

    fn bitmap_key(&self, slot: u64) -> u64 {
        // High bit set: never collides with screenshot / icon keys derived from small hashes.
        let k = self.key;
        0xB5AD_0000_0000_0000 ^ (k.radius_px as u64) << 40 ^ (k.dpi as u64) << 28 ^ (k.strength_pct as u64) << 16 ^ slot
    }
}

fn to_bitmap(key: u64, w: i32, h: i32, px: &[u32]) -> BitmapData {
    let bgra: Vec<u8> = px.iter().flat_map(|p| p.to_le_bytes()).collect();
    BitmapData { key, width: w.max(0) as u32, height: h.max(0) as u32, bgra: bgra.into() }
}

/// Copies a `sw`-stride source block of `size` into `dst` at `at`, clipped to `dst`.
fn blit(dst: &mut [u32], (w, h): (i32, i32), src: &[u32], sw: i32, at: (i32, i32), size: (i32, i32)) {
    for sy in 0..size.1 {
        let y = at.1 + sy;
        if y < 0 || y >= h {
            continue;
        }
        for sx in 0..size.0 {
            let x = at.0 + sx;
            if x >= 0 && x < w {
                dst[(y * w + x) as usize] = src[(sy * sw + sx) as usize];
            }
        }
    }
}

/// Per-pixel shadow of `card` inside a `w x h` canvas (physical px): ambient + key light below a
/// hole that follows the card, faded to exactly 0 over the canvas' outer [`BAKED_FADE_PX`].
fn baked_pixels((w, h): (i32, i32), card: RectPx, radius_px: i32, s: f32, strength: f32) -> Vec<u32> {
    let mut px = vec![0u32; (w.max(0) * h.max(0)) as usize];
    let half = (card.width() as f32 * 0.5, card.height() as f32 * 0.5);
    let rad = (radius_px as f32).min(half.0.min(half.1));
    let (cx, cy) = (card.l as f32 + half.0, card.t as f32 + half.1);
    let [amb, key] = [BAKED_AMBIENT, BAKED_KEY].map(|l| Layer { dy: l.dy * s, blur: l.blur * s, alpha: l.alpha });
    let scale = 255.0 * strength;
    let fade = BAKED_FADE_PX as f32;
    for y in 0..h {
        let dy = y as f32 + 0.5 - cy;
        for x in 0..w {
            let dx = x as f32 + 0.5 - cx;
            if rounded_distance((dx, dy), half, rad) < -1.0 {
                continue;
            }
            let [a, k] = [amb, key].map(|l| layer_alpha(l, rounded_distance((dx, dy - l.dy), half, rad)));
            let cover = 1.0 - (1.0 - a) * (1.0 - k);
            let edge = x.min(y).min(w - 1 - x).min(h - 1 - y) as f32;
            let t = (edge / fade).clamp(0.0, 1.0);
            let win = t * t * (3.0 - 2.0 * t);
            let a = (cover * scale * win).min(MAX_ALPHA).round() as u32;
            px[(y * w + x) as usize] = a << 24;
        }
    }
    px
}

#[cfg(test)]
mod baked_tests {
    use super::*;

    fn canvas(shadow: &BakedShadow, cw: i32, ch: i32) -> (Vec<u32>, i32, i32, RectPx) {
        let m = shadow.margin_px();
        let (w, h) = (cw + 2 * m, ch + 2 * m);
        let mut px = vec![0u32; (w * h) as usize];
        let card = RectPx { l: m, t: m, r: m + cw, b: m + ch };
        shadow.paint(&mut px, (w, h), card);
        (px, w, h, card)
    }

    #[test]
    fn margin_fits_12_dip_and_the_outer_ring_is_click_through() {
        for dpi in [96, 120, 144, 192] {
            let sh = BakedShadow::new((12.0 * dpi as f32 / 96.0) as i32, dpi, 1.0);
            assert!(sh.margin_px() as f32 <= BAKED_MARGIN_DIP * dpi as f32 / 96.0);
            let (px, w, h, card) = canvas(&sh, 400, 240);
            let a = |x: i32, y: i32| px[(y * w + x) as usize] >> 24;
            for x in 0..w {
                assert_eq!((a(x, 0), a(x, h - 1)), (0, 0), "outer ring at x={x}");
            }
            for y in 0..h {
                assert_eq!((a(0, y), a(w - 1, y)), (0, 0), "outer ring at y={y}");
            }
            // Below the card: non-increasing towards the edge, smooth over the last 4 px.
            let col: Vec<u32> = (card.b..h).map(|y| a(w / 2, y)).collect();
            assert!(col[0] > 0 && col.windows(2).all(|p| p[1] <= p[0]), "{dpi}: {col:?}");
            assert_eq!(*col.last().unwrap(), 0);
            // Falls downwards; nothing deep under the card.
            assert!(a(w / 2, card.b) > a(w / 2, card.t - 1));
            assert_eq!(a(w / 2, h / 2), 0);
        }
    }

    #[test]
    fn nine_slice_matches_a_direct_paint() {
        for (dpi, radius, cw, ch) in [(96, 12, 300, 180), (144, 18, 401, 257), (192, 24, 1000, 97), (192, 0, 120, 60)] {
            let sh = BakedShadow::new(radius, dpi, 1.0);
            let (px, w, h, card) = canvas(&sh, cw, ch);
            let direct = baked_pixels((w, h), card, sh.key.radius_px, dpi as f32 / 96.0, 1.0);
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) as usize;
                    let inside = x >= card.l && x < card.r && y >= card.t && y < card.b;
                    if !inside || direct[i] != 0 {
                        assert_eq!(px[i], direct[i], "{dpi} dpi {cw}x{ch} at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn tiny_cards_and_cmds_are_circle_free_and_inside_the_margin() {
        let sh = BakedShadow::new(16, 192, 1.0);
        let (px, w, _, _) = canvas(&sh, 20, 20);
        assert!(px.iter().any(|p| *p != 0) && px[0] == 0 && w == 20 + 2 * sh.margin_px());
        let card = Rect::new(30.0, 20.0, 200.0, 120.0);
        let cmds = sh.cmds(card);
        assert_eq!(cmds.len(), 8);
        let m = BAKED_MARGIN_DIP;
        let outer = Rect::new(card.x - m, card.y - m, card.w + 2.0 * m, card.h + 2.0 * m);
        for c in &cmds {
            let Cmd::Bitmap { rect, bitmap } = c else { panic!("{c:?}") };
            assert!(rect.x >= outer.x - 1e-3 && rect.right() <= outer.right() + 1e-3, "{rect:?}");
            assert!(rect.y >= outer.y - 1e-3 && rect.bottom() <= outer.bottom() + 1e-3, "{rect:?}");
            assert_eq!(bitmap.bgra.len(), (bitmap.width * bitmap.height * 4) as usize);
        }
        let small = sh.cmds(Rect::new(0.0, 0.0, 10.0, 10.0));
        assert_eq!(small.len(), 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companion_is_frameless_and_sits_right_behind_its_owner() {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_NCRENDERING_ENABLED};
        let mut owner = ShadowHost::default();
        let owner_hwnd = owner.ensure_created().expect("owner window");
        let mut sh = ShadowHost::default();
        let hwnd = sh.ensure_created().expect("shadow window");
        assert_eq!(sh.ensure_created(), Some(hwnd), "created once");
        // SAFETY: own windows, local out-params.
        unsafe {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            for bit in [WS_EX_LAYERED, WS_EX_TRANSPARENT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW] {
                assert_ne!(ex & bit.0, 0, "{bit:?}");
            }
            // A borderless popup: DWM draws no non-client frame.
            let mut nc = windows::core::BOOL(1);
            let got = DwmGetWindowAttribute(hwnd, DWMWA_NCRENDERING_ENABLED, (&raw mut nc).cast(), 4);
            assert!(got.is_err() || !nc.as_bool(), "no DWM frame");
        }
        // Off-screen so the test never flashes on a desktop.
        let rc = RECT { left: -32000, top: -32000, right: -31800, bottom: -31880 };
        sh.sync_behind_owner(owner_hwnd, rc, 12, 1.0, 255);
        // SAFETY: z-order query of own windows.
        let above = unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok();
        assert_eq!(above, Some(owner_hwnd), "shadow directly below its owner");
        assert_eq!(sh.origin(), Some((rc.left - SHADOW_SPREAD, rc.top - SHADOW_SPREAD)));
        // Zero strength hides it; an invalid owner never reorders.
        sh.sync_behind_owner(owner_hwnd, rc, 12, 0.0, 255);
        assert_eq!(sh.origin(), None);
        sh.sync_behind_owner(HWND::default(), rc, 12, 1.0, 255);
        assert!(sh.origin().is_some());
        sh.hide();
        drop(owner);
    }

    #[test]
    fn shadow_dib_builds_cleanly() {
        let entry = build_shadow_dib(120, 80, SHADOW_SPREAD, 8, 1.0).unwrap();
        // SAFETY: restores the original bitmap into the memory DC before deleting both GDI objects.
        unsafe {
            let _ = SelectObject(entry.0, entry.2);
            let _ = DeleteObject(entry.1.into());
            let _ = DeleteDC(entry.0);
        }
    }

    #[test]
    fn owner_is_cut_out_without_a_gap_and_the_shadow_falls_downwards() {
        for (ow, oh, radius) in [(200, 120, 22), (200, 120, 0), (64, 40, 48), (3, 3, 8), (1, 1, 0)] {
            let (s, w) = (SHADOW_SPREAD, ow + SHADOW_SPREAD * 2);
            let h = oh + s * 2 + DY;
            let mut px = vec![0u32; (w * h) as usize];
            paint_shadow(&mut px, ow, oh, s, radius, 1.0);
            let at = |x: i32, y: i32| px[(y * w + x) as usize] >> 24;
            let (half, rad) = ((ow as f32 * 0.5, oh as f32 * 0.5), (radius as f32).min(ow.min(oh) as f32 * 0.5));
            for y in 0..h {
                for x in 0..w {
                    let p = (x as f32 + 0.5 - s as f32 - half.0, y as f32 + 0.5 - s as f32 - half.1);
                    let d = rounded_distance(p, half, rad);
                    // Nothing deep under the owner; no unshadowed seam along its whole outline.
                    if d < -1.0 {
                        assert_eq!(at(x, y), 0, "{x},{y}");
                    } else if d < 2.0 {
                        assert!(at(x, y) > 0, "gap at {x},{y} in {ow}x{oh}");
                    }
                }
            }
            let (mx, above, below) = (w / 2, at(w / 2, s - 1), at(w / 2, s + oh));
            if oh > DY {
                assert!(below > above, "{below} <= {above}");
                // Directly under the owner both lights are at full coverage.
                let full = ((1.0 - (1.0 - AMBIENT.alpha) * (1.0 - KEY.alpha)) * 255.0).round() as u32;
                assert_eq!(below, full);
            }
            assert_eq!(at(mx, h - 1), 0, "fades out before the edge");
        }
    }

    #[test]
    fn two_layers_tight_key_and_wide_ambient() {
        let (ow, oh, s) = (200, 120, SHADOW_SPREAD);
        let w = ow + s * 2;
        let mut px = vec![0u32; (w * (oh + s * 2 + DY)) as usize];
        paint_shadow(&mut px, ow, oh, s, 12, 1.0);
        let at = |y: i32| px[(y * w + w / 2) as usize] >> 24;
        let base = s + oh;
        // Key light dominates right under the owner and is gone after its blur + offset ...
        let near = at(base + 1);
        let mid = at(base + KEY.dy as i32 + KEY.blur as i32 + 1);
        assert!(near > mid && mid > 0, "{near} {mid}");
        // ... while the ambient layer keeps fading out over the full spread.
        assert!(mid <= (AMBIENT.alpha * 255.0).round() as u32 + 1);
        assert!(at(base + 20) > 0 && at(base + 20) < mid);
        assert!(SHADOW_SPREAD as f32 >= AMBIENT.blur + AMBIENT.dy);
    }

    #[test]
    fn strength_is_capped() {
        let mut px = vec![0u32; ((40 + 64) * (40 + 64 + DY)) as usize];
        paint_shadow(&mut px, 40, 40, 32, 8, 99.0);
        assert!(px.iter().all(|p| p >> 24 <= 150));
    }
}
