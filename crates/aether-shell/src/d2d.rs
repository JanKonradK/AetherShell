//! Thin adapter bridging legacy shell scenes onto `aether-ui` software rendering & surfaces.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use aether_types::{DesignTokens, ScreenshotItem};
use aether_ui::gfx::Gfx as UiGfx;
use aether_ui::present::{Frame, LayeredSurface, OpaqueSurface, Presented, RectPx, RetainedSurface};
use aether_ui::scene::{Align as UiAlign, BitmapData, Cmd as UiCmd, FontRole, Rect as UiRect};
use windows::core::Result;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::HDC;

use crate::scene::{Align, Cmd, Font, Rect, VU_STOPS};

pub use aether_ui::gfx::apply_dwm_style;

/// Shared `aether-ui` Direct2D/DirectWrite core used by all windows on the UI thread (reuses
/// `aether_ui::overlay::thread_gfx()` so popovers, bar, dock, launcher and Settings share one factory).
pub struct Gfx {
    inner: std::rc::Rc<UiGfx>,
}

impl Gfx {
    pub fn new() -> Result<Self> {
        Ok(Self { inner: aether_ui::overlay::thread_gfx()? })
    }

    pub fn ui(&self) -> &UiGfx {
        &self.inner
    }

    /// Width of `text` in DIPs with the live (cached) tokens.
    #[allow(dead_code)]
    pub fn measure(&self, text: &str, font: Font) -> f32 {
        self.measure_with(&crate::app::tokens(), text, font)
    }

    /// [`Self::measure`] with borrowed tokens: a `LayoutCache` hit allocates nothing.
    pub fn measure_with(&self, tokens: &DesignTokens, text: &str, font: Font) -> f32 {
        self.inner.measure(tokens, text, map_font(font))
    }

    pub fn measure_prefix(&self, text: &str, char_idx: usize, font: Font) -> f32 {
        self.inner.measure_prefix(&crate::app::tokens(), text, char_idx, map_font(font))
    }

    pub fn hit_test_x(&self, text: &str, font: Font, x_dip: f32) -> usize {
        self.inner.hit_test_x(&crate::app::tokens(), text, map_font(font), x_dip)
    }
}

/// Software `OpaqueSurface` adapter for Bar, Hub and Overlay windows.
#[derive(Default)]
pub struct Surface {
    inner: OpaqueSurface,
}

impl Surface {
    pub fn release(&mut self) {
        self.inner.reset();
    }

    pub fn paint(
        &mut self,
        gfx: &Gfx,
        hwnd: HWND,
        dpi: u32,
        bg: u32,
        cmds: &[Cmd],
        shots: &[ScreenshotItem],
    ) {
        let tokens = crate::app::tokens();
        let ui_cmds = to_ui_cmds(cmds, shots);
        self.inner.paint(&gfx.inner, hwnd, dpi, &tokens, bg, &ui_cmds);
    }
}

/// Software `RetainedSurface` adapter (bar slots, input overlay) for `WS_EX_LAYERED + LWA_ALPHA`
/// windows: render into a retained DIB, then `BitBlt` the `WM_PAINT` rect. Never touches
/// `UpdateLayeredWindow*` (SLWA and ULW are mutually exclusive).
#[derive(Default)]
pub struct Retained {
    inner: RetainedSurface,
}

impl Retained {
    pub fn release(&mut self) {
        self.inner.reset();
    }

    pub fn has_frame(&self) -> bool {
        self.inner.has_frame()
    }

    pub fn should_retry(&self) -> bool {
        self.inner.should_retry()
    }

    /// Renders already-converted `cmds` into the DIB (`dirty`: `None` = full, `Some(empty)` =
    /// nothing changed). No window I/O.
    #[allow(clippy::too_many_arguments)]
    pub fn render_ui(
        &mut self,
        gfx: &Gfx,
        size_px: (i32, i32),
        dpi: u32,
        tokens: &DesignTokens,
        bg: u32,
        cmds: &[UiCmd],
        dirty: Option<RectPx>,
    ) -> Result<Presented> {
        self.inner.render(&gfx.inner, size_px, dpi, tokens, bg, cmds, dirty)
    }

    /// Converts shell `cmds` and renders them (see [`Self::render_ui`]).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        gfx: &Gfx,
        size_px: (i32, i32),
        dpi: u32,
        tokens: &DesignTokens,
        bg: u32,
        cmds: &[Cmd],
        dirty: Option<RectPx>,
    ) -> Result<Presented> {
        let ui_cmds = to_ui_cmds(cmds, &[]);
        self.render_ui(gfx, size_px, dpi, tokens, bg, &ui_cmds, dirty)
    }

    /// `BitBlt`s `rc_paint` of the retained frame; `false` before the first frame.
    pub fn blit(&self, hdc: HDC, rc_paint: RECT) -> bool {
        self.inner.blit(hdc, rc_paint)
    }
}

/// Software `LayeredSurface` adapter for shell popups: dirty-rect commits and zero-copy moves.
#[derive(Default)]
#[allow(dead_code)]
pub struct Layered {
    inner: LayeredSurface,
}

#[allow(dead_code)]
impl Layered {
    pub fn release(&mut self) {
        self.inner.reset();
    }

    /// Renders shell `cmds` into a `size` (physical px) surface and commits it; `dirty` limits the
    /// redraw when safe (see [`LayeredSurface::present`]).
    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &mut self,
        gfx: &Gfx,
        hwnd: HWND,
        size: (i32, i32),
        dpi: u32,
        cmds: &[Cmd],
        shots: &[ScreenshotItem],
        pos: Option<(i32, i32)>,
        alpha: u8,
        dirty: Option<RectPx>,
    ) -> Result<Presented> {
        let tokens = crate::app::tokens();
        let ui_cmds = to_ui_cmds(cmds, shots);
        let frame = Frame { pos, alpha, dirty, ..Frame::new(size.0, size.1, dpi, &tokens, &ui_cmds) };
        self.inner.present(&gfx.inner, hwnd, &frame)
    }

    /// Moves / re-fades the last frame without redrawing; `false` before the first frame.
    pub fn transform(&self, hwnd: HWND, pos: Option<(i32, i32)>, alpha: u8) -> bool {
        self.inner.transform(hwnd, pos, alpha)
    }
}

pub fn map_font(f: Font) -> FontRole {
    match f {
        Font::Tiny => FontRole::Tiny,
        Font::Small => FontRole::Small,
        Font::Ui => FontRole::Body,
        Font::UiBold => FontRole::BodyBold,
        Font::Title => FontRole::Title,
        Font::Input => FontRole::Input,
        Font::Mono => FontRole::Mono,
        Font::MonoBig | Font::MonoHuge => FontRole::MonoBig,
        Font::Icon => FontRole::Icon,
    }
}

fn map_rect(r: &Rect) -> UiRect {
    UiRect::new(r.x, r.y, r.w, r.h)
}

fn map_align(a: Align) -> UiAlign {
    match a {
        Align::Left => UiAlign::Left,
        Align::Center => UiAlign::Center,
        Align::Right => UiAlign::Right,
    }
}

fn hash_shot_key(path: &str, mtime: u64) -> u64 {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    mtime.hash(&mut h);
    h.finish()
}

/// Translate shell scene commands into circle-free `aether-ui` commands.
pub fn to_ui_cmds(cmds: &[Cmd], shots: &[ScreenshotItem]) -> Vec<UiCmd> {
    to_ui_cmds_live(cmds, shots, &[])
}

/// [`to_ui_cmds`] where the `Fill`s at the sorted source indices `live` are size-animating: they
/// become `FillRectLive` (a clamped rounded rect, no per-frame squircle geometry).
pub fn to_ui_cmds_live(cmds: &[Cmd], shots: &[ScreenshotItem], live: &[usize]) -> Vec<UiCmd> {
    let mut out = Vec::with_capacity(cmds.len());
    for (i, c) in cmds.iter().enumerate() {
        match c {
            Cmd::Fill { rect, radius, color } if live.binary_search(&i).is_ok() => out.push(UiCmd::FillRectLive {
                rect: map_rect(rect),
                radius: map_rect(rect).clamped_radius(*radius),
                color: *color,
            }),
            Cmd::Fill { rect, radius, color } => out.push(UiCmd::FillRect {
                rect: map_rect(rect),
                radius: map_rect(rect).clamped_radius(*radius),
                color: *color,
            }),
            Cmd::Stroke { rect, radius, color, width } => out.push(UiCmd::StrokeRect {
                rect: map_rect(rect),
                radius: map_rect(rect).clamped_radius(*radius),
                color: *color,
                width: *width,
            }),
            Cmd::Text { rect, text, font, color, align } => out.push(UiCmd::Text {
                rect: map_rect(rect),
                text: text.clone(),
                role: map_font(*font),
                color: *color,
                align: map_align(*align),
            }),
            Cmd::Line { a, b, color, width } => out.push(UiCmd::Line {
                a: *a,
                b: *b,
                color: *color,
                width: *width,
            }),
            Cmd::Spark { points, color, fill, base_y } => out.push(UiCmd::Spark {
                points: points.clone(),
                color: *color,
                fill: *fill,
                base_y: *base_y,
            }),
            Cmd::VuMeter { rect, level, radius } => {
                let ur = map_rect(rect);
                out.push(UiCmd::FillRect {
                    rect: ur,
                    radius: ur.clamped_radius(*radius),
                    color: 0xFFFF_FF14,
                });
                let w = rect.w * if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
                if w >= 0.5 {
                    let fg = UiRect::new(rect.x, rect.y, w, rect.h);
                    out.push(UiCmd::GradRect {
                        rect: fg,
                        radius: fg.clamped_radius(*radius),
                        c0: VU_STOPS[0],
                        c1: VU_STOPS[2],
                        vertical: false,
                    });
                }
            }
            Cmd::Bitmap { rect, path } => {
                if let Some(s) = shots.iter().find(|s| s.path == *path) {
                    let need = s.thumb_width as usize * s.thumb_height as usize * 4;
                    if need > 0 && s.thumb_bgra.len() >= need {
                        out.push(UiCmd::Bitmap {
                            rect: map_rect(rect),
                            bitmap: BitmapData {
                                key: hash_shot_key(&s.path, s.modified_epoch),
                                width: s.thumb_width,
                                height: s.thumb_height,
                                bgra: s.thumb_bgra.clone(),
                            },
                        });
                    }
                }
            }
            Cmd::BitmapRounded { rect, radius, path } => {
                if let Some(s) = shots.iter().find(|s| s.path == *path) {
                    let need = s.thumb_width as usize * s.thumb_height as usize * 4;
                    if need > 0 && s.thumb_bgra.len() >= need {
                        let ur = map_rect(rect);
                        out.push(UiCmd::BitmapRounded {
                            rect: ur,
                            radius: ur.clamped_radius(*radius),
                            bitmap: BitmapData {
                                key: hash_shot_key(&s.path, s.modified_epoch),
                                width: s.thumb_width,
                                height: s.thumb_height,
                                bgra: s.thumb_bgra.clone(),
                            },
                        });
                    }
                }
            }
            Cmd::PushClip(r) => out.push(UiCmd::PushClip(map_rect(r))),
            Cmd::PopClip => out.push(UiCmd::PopClip),
            &Cmd::PushTransform { cx, cy, scale, dx, dy } => out.push(UiCmd::PushTransform { cx, cy, scale, dx, dy }),
            Cmd::PopTransform => out.push(UiCmd::PopTransform),
        }
    }
    out
}
