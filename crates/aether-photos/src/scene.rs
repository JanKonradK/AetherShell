//! Scene building for a Photos window: viewer (tiles, filmstrip, info HUD, menu), editor (tool
//! rail, canvas with crop / markup overlays, inspector) and sheets (delete, save copy, overwrite).
//! Pure: no window or device, so the zero-circles / radius invariants are unit-tested.

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use aether_imaging::annotate::{self, Annotation};
use aether_imaging::edit::Aspect;
use aether_imaging::encode::{self, METADATA_NOTE, WEBP_NOTE};
use aether_types::DesignTokens;
use aether_ui::chrome::{self, ChromeState};
use aether_ui::scene::{Align, BitmapData, Canvas, Cmd, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, Segmented, Slider, Toggle};

use crate::model::*;

/// `BitmapLive` slots of the editor preview and its annotation overlay.
pub const EDIT_SLOT: u64 = 0xED17_0001;
pub const OVERLAY_SLOT: u64 = 0xED17_0002;

/// Dirty-tracking regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    Caption,
    Viewport,
    Film,
    Hud,
    Rail,
    Inspector,
    Canvas,
    Popover,
}

/// Inputs that are not part of [`State`].
pub struct Ctx<'a> {
    pub st: &'a State,
    pub size: (f32, f32),
    /// Device pixels per DIP.
    pub scale: f32,
    pub active: bool,
    pub chrome: &'a ChromeState,
    pub mouse: Option<(f32, f32)>,
    /// Cached filmstrip thumbnail (requests it when missing).
    pub thumb: &'a dyn Fn(&FolderItem, u32) -> Option<BitmapData>,
    /// Text width in DIPs.
    pub measure: &'a dyn Fn(&str, FontRole) -> f32,
}

/// A built frame.
pub struct SceneOut {
    pub canvas: Canvas<Act>,
    pub regions: Vec<(Region, Range<usize>, Rect)>,
    /// Caption rects that are buttons, not drag areas.
    pub interactive: Vec<Rect>,
    /// Sliders as drawn (for pointer → value).
    pub sliders: Vec<(Act, Rect, Slider<'static>)>,
}

fn alpha(c: u32, a: u8) -> u32 {
    (c & 0xFFFF_FF00) | u32::from(a)
}

/// Palette swatches for markup.
pub fn swatch_colors(tokens: &DesignTokens) -> [u32; SWATCHES] {
    let p = tokens.palette;
    [p.accent, p.crit, p.warn, p.ok, p.text].map(|c| alpha(c, 0xFF))
}

struct B<'a> {
    c: Canvas<Act>,
    regions: Vec<(Region, Range<usize>, Rect)>,
    interactive: Vec<Rect>,
    sliders: Vec<(Act, Rect, Slider<'static>)>,
    ctx: &'a Ctx<'a>,
}

impl B<'_> {
    fn region(&mut self, key: Region, bounds: Rect, f: impl FnOnce(&mut Self)) {
        let start = self.c.cmds.len();
        f(self);
        let end = self.c.cmds.len();
        self.regions.push((key, start..end, bounds));
    }

    fn caption_text(&mut self, title: &str, sub: Option<&str>, right: f32) {
        let pal = self.c.pal;
        let ink = if self.ctx.active { pal.text } else { pal.muted };
        let sub_w = if sub.is_some() { 180.0f32.min((right - 32.0) * 0.4).max(0.0) } else { 0.0 };
        let title_r = Rect::new(16.0, 0.0, (right - 16.0 - sub_w - 8.0).max(0.0), CAPTION_H);
        let body = self.c.tokens.body_size;
        let tr = Rect::new(title_r.x, (CAPTION_H - body * 1.4) * 0.5, title_r.w, body * 1.4);
        self.c.text(tr, title, FontRole::Body, ink, Align::Left);
        if let Some(s) = sub {
            let small = self.c.tokens.small_size;
            let sr = Rect::new(right - sub_w - 8.0, (CAPTION_H - small * 1.4) * 0.5, sub_w, small * 1.4);
            let col = if self.ctx.st.toast.is_some() { pal.text } else { pal.muted };
            self.c.text(sr, s, FontRole::Small, col, Align::Right);
        }
    }

    fn icon_button(&mut self, r: Rect, glyph: &str, act: Act, active: bool) {
        Button::new("", ButtonStyle::Ghost).icon(glyph).active(active).draw(&mut self.c, r.inset(2.0, 2.0), Some(act));
        self.interactive.push(r);
    }

    fn label(&mut self, r: Rect, text: &str) {
        let col = self.c.pal.muted;
        self.c.text(r, text, FontRole::Small, col, Align::Left);
    }

    fn slider(&mut self, r: Rect, v: f32, (lo, hi, step): (f32, f32, f32), suffix: &'static str, act: Act) {
        let dragging = matches!(self.ctx.st.drag, Some(Drag::Slider(a)) if a == act);
        let mut s = Slider::new(v, lo, hi, step, suffix);
        s.active = dragging;
        s.draw(&mut self.c, r, Some(act));
        self.sliders.push((act, r, s));
    }

    fn field(&mut self, r: Rect, text: &str, act: Act, focused: bool) {
        let pal = self.c.pal;
        let radius = 8.0;
        self.c.fill(r, radius, pal.pill_hover);
        if focused {
            self.c.stroke(r, radius, pal.accent, 1.5);
        }
        let tr = r.inset(10.0, 0.0);
        self.c.text(tr, text, FontRole::Body, pal.text, Align::Left);
        if focused {
            let x = (tr.x + (self.ctx.measure)(text, FontRole::Body) + 1.0).min(tr.right());
            let h = self.c.tokens.body_size * 1.2;
            self.c.line((x, r.y + (r.h - h) * 0.5), (x, r.y + (r.h + h) * 0.5), pal.accent, 1.5);
        }
        self.c.hit(r, act);
    }

    /// Level-2 popover card: `surface_hi` + 1 px border.
    fn popover(&mut self, r: Rect) {
        let (hi, border) = (self.c.tokens.surface_hi, self.c.pal.border);
        self.c.fill(r, 12.0, alpha(hi, 0xFF));
        self.c.stroke(r, 12.0, alpha(border, 0xFF), 1.0);
    }
}

/// Builds the window's scene.
pub fn build(ctx: &Ctx<'_>, tokens: &DesignTokens) -> SceneOut {
    let mut b = B { c: Canvas::new(tokens.clone(), ctx.mouse), regions: Vec::new(), interactive: Vec::new(), sliders: Vec::new(), ctx };
    let st = ctx.st;
    let l = st.layout(ctx.size.0, ctx.size.1);
    if st.editor.is_some() {
        editor(&mut b, &l);
    } else {
        viewer(&mut b, &l);
    }
    popovers(&mut b, &l);
    SceneOut { canvas: b.c, regions: b.regions, interactive: b.interactive, sliders: b.sliders }
}

fn viewer(b: &mut B<'_>, l: &Layout) {
    let st = b.ctx.st;
    let ctx = b.ctx;
    // Viewport first (so overlays above it win hit tests).
    b.region(Region::Viewport, l.viewport, |b| {
        b.c.hit(l.viewport, Act::Viewport);
        b.c.begin_clip(l.viewport);
        if let Some(doc) = &st.doc {
            for (t, bmp) in doc.pyramid.frame(st.view.xf(ctx.scale), l.viewport, ctx.scale) {
                b.c.bitmap_live(t.dst, Some(t.src), bmp.key, doc.pyramid.id, bmp);
            }
        } else {
            let pal = b.c.pal;
            let (msg, col) = match &st.error {
                Some(e) => (e.as_str(), pal.text),
                None if st.loading => ("Opening\u{2026}", pal.muted),
                None => ("", pal.muted),
            };
            let r = Rect::new(l.viewport.x, l.viewport.y + l.viewport.h * 0.5 - 12.0, l.viewport.w, 24.0);
            b.c.text(r, msg, FontRole::Body, col, Align::Center);
        }
        // Previous / next: revealed while the pointer is over the viewport.
        if let (Some(m), Some(i)) = (ctx.mouse, st.index) {
            if l.viewport.contains(m) && st.sheet.is_none() && st.menu.is_none() {
                let h = 48.0;
                let y = l.viewport.y + (l.viewport.h - h) * 0.5;
                if i > 0 {
                    Button::new("", ButtonStyle::Secondary).icon("\u{E76B}").draw(&mut b.c, Rect::new(l.viewport.x + 12.0, y, 40.0, h), Some(Act::Prev));
                }
                if i + 1 < st.folder.len() {
                    Button::new("", ButtonStyle::Secondary)
                        .icon("\u{E76C}")
                        .draw(&mut b.c, Rect::new(l.viewport.right() - 52.0, y, 40.0, h), Some(Act::Next));
                }
            }
        }
        b.c.end_clip();
    });
    if l.film.h > 0.0 {
        b.region(Region::Film, l.film, |b| filmstrip(b, l));
    }
    if st.hud {
        if let Some(doc) = &st.doc {
            let rows = doc.info.rows();
            let w = 300.0f32.min(l.viewport.w - 32.0).max(0.0);
            let r = Rect::new(l.viewport.right() - w - 16.0, l.viewport.y + 16.0, w, 16.0 + rows.len() as f32 * 44.0 + 8.0);
            b.region(Region::Hud, r, |b| {
                b.popover(r);
                let pal = b.c.pal;
                for (i, (k, v)) in rows.iter().enumerate() {
                    let y = r.y + 16.0 + i as f32 * 44.0;
                    b.label(Rect::new(r.x + 16.0, y, r.w - 32.0, 18.0), k);
                    b.c.text(Rect::new(r.x + 16.0, y + 18.0, r.w - 32.0, 22.0), v.as_str(), FontRole::Body, pal.text, Align::Left);
                }
            });
        }
    }
    let (w, _) = l.size;
    b.region(Region::Caption, l.caption, |b| {
        let tools = [("\u{E946}", Act::Info, st.hud), ("\u{E7AD}", Act::Rotate, false), ("\u{E70F}", Act::Edit, false), ("\u{E712}", Act::More, st.menu.is_some())];
        let first = l.tool_button(0, VIEWER_TOOLS);
        let sub = match (&st.toast, st.index) {
            (Some(t), _) => Some(t.clone()),
            (None, Some(i)) if st.folder.len() > 1 => Some(format!("{} of {} \u{00B7} {}%", i + 1, st.folder.len(), st.view.percent())),
            _ => st.doc.as_ref().map(|_| format!("{}%", st.view.percent())),
        };
        b.caption_text(&st.name(), sub.as_deref(), first.x);
        for (i, (g, a, on)) in tools.into_iter().enumerate() {
            if st.doc.is_none() && matches!(a, Act::Rotate | Act::Edit | Act::Info) {
                continue;
            }
            b.icon_button(l.tool_button(i, VIEWER_TOOLS), g, a, on);
        }
        chrome::draw_caption(&mut b.c, w, ctx.chrome, ctx.active);
    });
}

fn filmstrip(b: &mut B<'_>, l: &Layout) {
    let st = b.ctx.st;
    let ctx = b.ctx;
    let film = l.film;
    b.c.begin_clip(film);
    let px = (FILM_CELL * ctx.scale).round() as u32;
    let pal = b.c.pal;
    let first = ((st.film_scroll - FILM_GAP) / (FILM_CELL + FILM_GAP)).floor().max(0.0) as usize;
    let last = (((st.film_scroll + film.w) / (FILM_CELL + FILM_GAP)).ceil() as usize + 1).min(st.folder.len());
    for i in first..last {
        let cell = film_cell(film, st.film_scroll, i);
        let item = &st.folder[i];
        if Some(i) == st.index {
            b.c.stroke(cell.inset(-3.0, -3.0), 10.0, pal.accent, 2.0);
        }
        match (ctx.thumb)(item, px) {
            Some(bmp) => {
                let r = fit_rect(bmp.width, bmp.height, cell);
                b.c.fill(cell, 8.0, pal.pill_bg);
                b.c.bitmap_rounded(r, 8.0, bmp);
            }
            None => b.c.fill(cell, 8.0, pal.pill_bg),
        }
        b.c.hit(cell, Act::Film(i));
    }
    b.c.end_clip();
}

fn editor(b: &mut B<'_>, l: &Layout) {
    let st = b.ctx.st;
    let ctx = b.ctx;
    let Some(e) = &st.editor else { return };
    let pal = b.c.pal;
    // Canvas.
    let canvas_bounds = Rect::new(l.rail.right(), l.rail.y, (l.inspector.x - l.rail.right()).max(0.0), l.rail.h);
    b.region(Region::Canvas, canvas_bounds, |b| {
        b.c.begin_clip(canvas_bounds);
        if let (Some(img), Some(prev)) = (st.editor_image_rect(l.canvas), e.preview.clone()) {
            b.c.bitmap_live(img, None, EDIT_SLOT, e.preview_gen, prev);
            if e.tool != Tool::Crop {
                if let Some(((ox, oy), ov)) = &e.overlay {
                    let (pw, ph) = e.preview_size().unwrap_or((1, 1));
                    let (kx, ky) = (img.w / pw as f32, img.h / ph as f32);
                    let r = Rect::new(img.x + *ox as f32 * kx, img.y + *oy as f32 * ky, ov.width as f32 * kx, ov.height as f32 * ky);
                    b.c.bitmap_live(r, None, OVERLAY_SLOT, e.overlay_gen, ov.clone());
                }
            }
            b.c.hit(img, Act::Canvas);
            match e.tool {
                Tool::Crop => crop_overlay(b, img, e),
                Tool::Markup => {
                    if let Some(d) = &e.draft {
                        draft(b, img, d);
                    }
                }
                _ => {}
            }
        } else {
            let r = Rect::new(l.canvas.x, l.canvas.y + l.canvas.h * 0.5 - 12.0, l.canvas.w, 24.0);
            b.c.text(r, "Preparing preview\u{2026}", FontRole::Body, pal.muted, Align::Center);
        }
        b.c.end_clip();
    });
    // Tool rail.
    b.region(Region::Rail, l.rail, |b| {
        for (i, t) in Tool::ALL.into_iter().enumerate() {
            let r = Rect::new(l.rail.x + 8.0, l.rail.y + 12.0 + i as f32 * 64.0, (l.rail.w - 16.0).max(0.0), 56.0);
            let on = e.tool == t;
            let hover = b.c.hovered(&r);
            if on || hover {
                b.c.fill(r, 8.0, if on { pal.pill_hover } else { pal.pill_bg });
            }
            let ink = if on { pal.text } else { pal.muted };
            let body = b.c.tokens.body_size;
            b.c.text(Rect::new(r.x, r.y + 8.0, r.w, body * 1.4), t.glyph(), FontRole::Icon, ink, Align::Center);
            let small = b.c.tokens.small_size;
            b.c.text(Rect::new(r.x, r.bottom() - small * 1.5 - 6.0, r.w, small * 1.5), t.label(), FontRole::Small, ink, Align::Center);
            b.c.hit(r, Act::Tool(t));
        }
    });
    b.region(Region::Inspector, l.inspector, |b| inspector(b, l, e));
    let (w, _) = l.size;
    b.region(Region::Caption, l.caption, |b| {
        // Right to left: Save copy (primary), Done, Reset, Redo, Undo.
        let right = w - 3.0 * chrome::BUTTON_DIP - 8.0;
        let specs: [(&str, Option<&str>, f32, ButtonStyle, Act, bool); 5] = [
            ("Save copy", None, 100.0, ButtonStyle::Primary, Act::SaveCopy, true),
            ("Done", None, 72.0, ButtonStyle::Secondary, Act::Done, true),
            ("Reset", None, 72.0, ButtonStyle::Ghost, Act::Reset, e.stack.can_undo() || e.stack.can_redo()),
            ("", Some("\u{E7A6}"), TOOLBAR_BTN, ButtonStyle::Ghost, Act::Redo, e.stack.can_redo()),
            ("", Some("\u{E7A7}"), TOOLBAR_BTN, ButtonStyle::Ghost, Act::Undo, e.stack.can_undo()),
        ];
        let mut x = right;
        let mut rects = Vec::new();
        for (label, icon, bw, style, act, enabled) in specs {
            x -= bw + 4.0;
            let r = Rect::new(x, 4.0, bw, CAPTION_H - 8.0);
            rects.push((r, label, icon, style, act, enabled));
        }
        let sub = st.toast.clone();
        b.caption_text(&format!("Editing {}", st.name()), sub.as_deref(), x);
        for (r, label, icon, style, act, enabled) in rects {
            let mut btn = Button::new(label, style);
            if let Some(g) = icon {
                btn = btn.icon(g);
            }
            btn.draw(&mut b.c, r, enabled.then_some(act));
            b.interactive.push(r);
        }
        chrome::draw_caption(&mut b.c, w, ctx.chrome, ctx.active);
    });
}

fn crop_overlay(b: &mut B<'_>, img: Rect, e: &Editor) {
    let pal = b.c.pal;
    let cr = e.crop.place(img);
    let scrim = alpha(pal.panel_bg, 0xA8);
    for r in [
        Rect::new(img.x, img.y, img.w, (cr.y - img.y).max(0.0)),
        Rect::new(img.x, cr.bottom(), img.w, (img.bottom() - cr.bottom()).max(0.0)),
        Rect::new(img.x, cr.y, (cr.x - img.x).max(0.0), cr.h),
        Rect::new(cr.right(), cr.y, (img.right() - cr.right()).max(0.0), cr.h),
    ] {
        if r.w > 0.0 && r.h > 0.0 {
            b.c.fill(r, 0.0, scrim);
        }
    }
    let grid = alpha(pal.text, 0x80);
    for k in [1.0f32 / 3.0, 2.0 / 3.0] {
        let x = cr.x + cr.w * k;
        let y = cr.y + cr.h * k;
        b.c.line((x, cr.y), (x, cr.bottom()), grid, 1.0);
        b.c.line((cr.x, y), (cr.right(), y), grid, 1.0);
    }
    b.c.stroke(cr, 0.0, alpha(pal.text, 0xFF), 1.5);
    b.c.hit(cr, Act::CropMove);
    for (i, h) in crop_handles(cr, 12.0).into_iter().enumerate() {
        b.c.fill(h, 2.0, alpha(pal.text, 0xFF));
        b.c.stroke(h, 2.0, alpha(pal.panel_bg, 0xFF), 1.0);
        b.c.hit(h.inset(-6.0, -6.0), Act::CropHandle(i as u8));
    }
}

fn draft(b: &mut B<'_>, img: Rect, d: &Annotation) {
    let pal = b.c.pal;
    match d {
        Annotation::Redact { rect, .. } => {
            let r = rect.place(img);
            if r.w > 0.0 && r.h > 0.0 {
                b.c.fill(r, 0.0, alpha(pal.panel_bg, 0xE0));
                b.c.stroke(r, 0.0, alpha(pal.text, 0xC0), 1.0);
            }
        }
        _ => {
            for cmd in annotate::to_cmds(std::slice::from_ref(d), img) {
                b.c.push(cmd);
            }
        }
    }
}

fn inspector(b: &mut B<'_>, l: &Layout, e: &Editor) {
    let st = b.ctx.st;
    let pal = b.c.pal;
    let panel = l.inspector.inset(12.0, 12.0);
    if panel.w <= 32.0 || panel.h <= 32.0 {
        return;
    }
    b.c.fill(panel, 12.0, pal.pill_bg);
    let x = panel.x + 16.0;
    let w = panel.w - 32.0;
    let mut y = panel.y + 16.0;
    let title_h = b.c.tokens.title_size * 1.4;
    b.c.text(Rect::new(x, y, w, title_h), e.tool.label(), FontRole::Title, pal.text, Align::Left);
    y += title_h + 12.0;
    match e.tool {
        Tool::Crop => {
            b.label(Rect::new(x, y, w, 18.0), "Aspect ratio");
            y += 26.0;
            let items: Vec<&str> = Aspect::ALL.iter().map(|a| a.label()).collect();
            let sel = Aspect::ALL.iter().position(|a| *a == e.aspect);
            Segmented { items: &items, selected: sel }.draw(&mut b.c, Rect::new(x, y, w, 32.0), |i| Act::Aspect(i as u8));
            y += 32.0 + 20.0;
            b.label(Rect::new(x, y, w, 18.0), "Straighten");
            y += 26.0;
            b.slider(Rect::new(x, y, w, 28.0), e.straighten, (-45.0, 45.0, 0.5), "\u{00B0}", Act::Straighten);
            y += 28.0 + 20.0;
            let bw = (w - 8.0) * 0.5;
            let rows = [[("Rotate left", Act::RotL), ("Rotate right", Act::RotR)], [("Flip horizontal", Act::FlipH), ("Flip vertical", Act::FlipV)]];
            for row in rows {
                for (j, (label, act)) in row.into_iter().enumerate() {
                    Button::new(label, ButtonStyle::Secondary).draw(&mut b.c, Rect::new(x + j as f32 * (bw + 8.0), y, bw, 36.0), Some(act));
                }
                y += 44.0;
            }
        }
        Tool::Adjust => {
            let p = e.stack.adjust();
            let avail = panel.bottom() - 16.0 - y;
            let pitch = (avail / aether_imaging::adjust::SLIDERS.len() as f32).clamp(36.0, 52.0);
            for (i, (label, ..)) in aether_imaging::adjust::SLIDERS.iter().enumerate() {
                b.label(Rect::new(x, y, w, 16.0), label);
                let (lo, hi, step) = adjust_range(i);
                let suffix = if i == 0 { " EV" } else { "" };
                b.slider(Rect::new(x, y + 16.0, w, (pitch - 20.0).max(16.0)), p.get(i), (lo, hi, step), suffix, Act::Adjust(i as u8));
                y += pitch;
            }
        }
        Tool::Markup => {
            for k in MarkupKind::ALL {
                let on = e.markup == k;
                let style = if on { ButtonStyle::Secondary } else { ButtonStyle::Ghost };
                Button::new(k.label(), style).active(on).draw(&mut b.c, Rect::new(x, y, w, 34.0), Some(Act::Markup(k)));
                y += 38.0;
            }
            y += 12.0;
            if e.markup != MarkupKind::Redact {
                b.label(Rect::new(x, y, w, 18.0), "Color");
                y += 26.0;
                let colors = swatch_colors(&b.c.tokens);
                for (i, col) in colors.into_iter().enumerate() {
                    let r = Rect::new(x + i as f32 * 40.0, y, 28.0, 28.0);
                    if e.swatch as usize == i {
                        b.c.stroke(r.inset(-4.0, -4.0), 8.0, pal.text, 2.0);
                    }
                    b.c.fill(r, 6.0, col);
                    b.c.hit(r.inset(-4.0, -4.0), Act::Swatch(i as u8));
                }
                y += 28.0 + 20.0;
            }
            if e.markup == MarkupKind::Text {
                b.label(Rect::new(x, y, w, 18.0), "Text");
                y += 26.0;
                b.field(Rect::new(x, y, w, 34.0), e.text.text(), Act::TextField, e.focus == Some(Act::TextField));
                y += 34.0 + 12.0;
            }
            let hint = match e.markup {
                MarkupKind::Text => "Click the photo to place the text.",
                MarkupKind::Redact => "Redactions are burned into the saved pixels.",
                _ => "Drag on the photo to draw.",
            };
            b.label(Rect::new(x, y, w, 36.0), hint);
        }
        Tool::Resize => {
            let fw = (w - 24.0) * 0.5;
            b.label(Rect::new(x, y, fw, 18.0), "Width");
            b.label(Rect::new(x + fw + 24.0, y, fw, 18.0), "Height");
            y += 26.0;
            b.field(Rect::new(x, y, fw, 34.0), e.resize_w.text(), Act::ResizeW, e.focus == Some(Act::ResizeW));
            b.c.text(Rect::new(x + fw, y, 24.0, 34.0), "\u{00D7}", FontRole::Body, pal.muted, Align::Center);
            b.field(Rect::new(x + fw + 24.0, y, fw, 34.0), e.resize_h.text(), Act::ResizeH, e.focus == Some(Act::ResizeH));
            y += 34.0 + 20.0;
            let (tw, th) = Toggle::size(&b.c.tokens);
            b.c.text(Rect::new(x, y, w - tw - 8.0, th.max(24.0)), "Keep aspect ratio", FontRole::Body, pal.text, Align::Left);
            Toggle::new(e.lock).draw(&mut b.c, Rect::new(x + w - tw, y, tw, th), Some(Act::ResizeLock));
            y += th.max(24.0) + 20.0;
            Button::new("Apply", ButtonStyle::Secondary).draw(&mut b.c, Rect::new(x, y, 96.0, 36.0), Some(Act::ResizeApply));
            y += 36.0 + 16.0;
            if let Some(doc) = &st.doc {
                b.label(Rect::new(x, y, w, 18.0), &format!("Original {} \u{00D7} {}", doc.source.width, doc.source.height));
            }
        }
    }
}

fn popovers(b: &mut B<'_>, l: &Layout) {
    let st = b.ctx.st;
    let full = Rect::new(0.0, 0.0, l.size.0, l.size.1);
    if let Some(anchor) = st.menu {
        let items = menu_items(st);
        let w = 260.0;
        let h = 8.0 + items.iter().map(|(i, ..)| if i.is_none() { 9.0 } else { 36.0 }).sum::<f32>() + 8.0;
        let x = anchor.0.min(l.size.0 - w - 8.0).max(8.0);
        let y = anchor.1.min(l.size.1 - h - 8.0).max(CAPTION_H);
        let r = Rect::new(x, y, w, h);
        b.region(Region::Popover, full, |b| {
            b.c.hit(full, Act::Scrim);
            b.popover(r);
            let pal = b.c.pal;
            let mut yy = r.y + 8.0;
            for (item, label, key) in items {
                let Some(item) = item else {
                    b.c.fill(Rect::new(r.x + 16.0, yy + 4.0, r.w - 32.0, 1.0), 0.0, alpha(pal.border, 0x80));
                    yy += 9.0;
                    continue;
                };
                let row = Rect::new(r.x + 4.0, yy, r.w - 8.0, 36.0);
                if b.c.hovered(&row) {
                    b.c.fill(row, 8.0, pal.pill_hover);
                }
                let ink = if item == MenuItem::Delete || item == MenuItem::Overwrite { pal.crit } else { pal.text };
                b.c.text(Rect::new(row.x + 12.0, row.y, row.w - 24.0, row.h), label, FontRole::Body, ink, Align::Left);
                if !key.is_empty() {
                    b.c.text(Rect::new(row.x + 12.0, row.y, row.w - 24.0, row.h), key, FontRole::Small, pal.muted, Align::Right);
                }
                b.c.hit(row, Act::Menu(item));
                yy += 36.0;
            }
        });
    }
    let Some(sheet) = st.sheet else { return };
    b.region(Region::Popover, full, |b| {
        let pal = b.c.pal;
        b.c.fill(full, 0.0, alpha(pal.panel_bg, 0x99));
        b.c.hit(full, Act::Scrim);
        let w = 440.0f32.min(l.size.0 - 32.0).max(0.0);
        let name = st.name();
        let (title, body, confirm, style): (&str, String, &str, ButtonStyle) = match sheet {
            Sheet::Delete => ("Move to Recycle Bin?", format!("\u{201C}{name}\u{201D} can be restored from the Recycle Bin."), "Move to Recycle Bin", ButtonStyle::Danger),
            Sheet::Overwrite => (
                "Replace the original?",
                format!("\u{201C}{name}\u{201D} will be overwritten with your edits. This can\u{2019}t be undone."),
                "Replace original",
                ButtonStyle::Danger,
            ),
            Sheet::Export => ("Save copy", String::new(), "Save copy", ButtonStyle::Primary),
        };
        let export = sheet == Sheet::Export;
        let jpeg = export && st.export_fmt == 1;
        let webp = export && st.export_fmt == 2;
        let more = if export && st.sheet_more && st.can_overwrite() { 44.0 } else { 0.0 };
        let body_h = if export { 44.0 + if jpeg { 56.0 } else { 0.0 } + if webp { 22.0 } else { 0.0 } + 44.0 } else { 44.0 };
        let h = 20.0 + b.c.tokens.title_size * 1.4 + 8.0 + body_h + 16.0 + 36.0 + more + 20.0;
        let r = Rect::new((l.size.0 - w) * 0.5, ((l.size.1 - h) * 0.5).max(CAPTION_H), w, h);
        b.popover(r);
        // The card swallows clicks (the host ignores `Viewport` while a sheet is up).
        b.c.hit(r, Act::Viewport);
        let x = r.x + 20.0;
        let iw = r.w - 40.0;
        let mut y = r.y + 20.0;
        let th = b.c.tokens.title_size * 1.4;
        b.c.text(Rect::new(x, y, iw, th), title, FontRole::Title, pal.text, Align::Left);
        y += th + 8.0;
        if export {
            let labels = ["PNG", "JPEG", "WebP"];
            Segmented { items: &labels, selected: Some(st.export_fmt as usize) }.draw(&mut b.c, Rect::new(x, y, 240.0f32.min(iw), 32.0), |i| Act::Format(i as u8));
            y += 32.0 + 12.0;
            if jpeg {
                b.label(Rect::new(x, y, iw, 18.0), "Quality");
                y += 22.0;
                b.slider(Rect::new(x, y, iw, 28.0), f32::from(st.jpeg_quality), (1.0, 100.0, 1.0), "", Act::Quality);
                y += 34.0;
            }
            if webp {
                b.label(Rect::new(x, y, iw, 18.0), WEBP_NOTE);
                y += 22.0;
            }
            b.label(Rect::new(x, y, iw, 18.0), METADATA_NOTE);
            y += 22.0;
            let dest = encode::copy_name(&st.path, st.export_format());
            let dest_name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            b.label(Rect::new(x, y, iw, 18.0), &format!("Saves \u{201C}{dest_name}\u{201D} next to the original."));
        } else {
            b.c.text(Rect::new(x, y, iw, 44.0), body.as_str(), FontRole::Body, pal.muted, Align::Left);
        }
        let by = r.bottom() - 20.0 - 36.0 - more;
        let cw = (b.ctx.measure)(confirm, FontRole::Body) + 40.0;
        let confirm_r = Rect::new(r.right() - 20.0 - cw, by, cw, 36.0);
        let cancel_r = Rect::new(confirm_r.x - 8.0 - 92.0, by, 92.0, 36.0);
        Button::new("Cancel", ButtonStyle::Secondary).draw(&mut b.c, cancel_r, Some(Act::SheetCancel));
        Button::new(confirm, style).draw(&mut b.c, confirm_r, (!st.busy).then_some(Act::SheetConfirm));
        if export && st.can_overwrite() {
            Button::new("More\u{2026}", ButtonStyle::Ghost).active(st.sheet_more).draw(&mut b.c, Rect::new(x, by, 92.0, 36.0), Some(Act::SheetMore));
            if st.sheet_more {
                let row = Rect::new(x, by + 44.0, iw, 36.0);
                if b.c.hovered(&row) {
                    b.c.fill(row, 8.0, pal.pill_hover);
                }
                b.c.text(row.inset(12.0, 0.0), "Overwrite original\u{2026}", FontRole::Body, pal.crit, Align::Left);
                b.c.hit(row, Act::Menu(MenuItem::Overwrite));
            }
        }
    });
}

/// Rows of the viewer's context / More menu: `(item, label, shortcut)`; `None` = separator.
pub fn menu_items(st: &State) -> Vec<(Option<MenuItem>, &'static str, &'static str)> {
    let mut v = Vec::new();
    if st.doc.is_some() {
        v.push((Some(MenuItem::Copy), "Copy", "Ctrl+C"));
        v.push((Some(MenuItem::Wallpaper), "Set as desktop background", ""));
        v.push((Some(MenuItem::Fit), "Fit to window", "0"));
        v.push((Some(MenuItem::Actual), "Actual size", "1"));
        v.push((None, "", ""));
    }
    v.push((Some(MenuItem::Delete), "Delete\u{2026}", "Del"));
    v
}

/// Order-sensitive signature of `cmds` (dirty tracking).
pub fn signature(cmds: &[Cmd]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let f = |h: &mut std::collections::hash_map::DefaultHasher, v: f32| v.to_bits().hash(h);
    let r = |h: &mut std::collections::hash_map::DefaultHasher, r: &Rect| {
        for v in [r.x, r.y, r.w, r.h] {
            f(h, v);
        }
    };
    for c in cmds {
        std::mem::discriminant(c).hash(&mut h);
        match c {
            Cmd::FillRect { rect, radius, color } | Cmd::FillRectLive { rect, radius, color } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                color.hash(&mut h);
            }
            Cmd::StrokeRect { rect, radius, color, width } | Cmd::StrokeRectLive { rect, radius, color, width } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                f(&mut h, *width);
                color.hash(&mut h);
            }
            Cmd::GradRect { rect, radius, c0, c1, vertical } | Cmd::GradRectLive { rect, radius, c0, c1, vertical } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                (c0, c1, vertical).hash(&mut h);
            }
            Cmd::GradStrokeRect { rect, radius, width, angle_deg, stops, live } => {
                r(&mut h, rect);
                for v in [*radius, *width, *angle_deg] {
                    f(&mut h, v);
                }
                for (p, col) in stops {
                    f(&mut h, *p);
                    col.hash(&mut h);
                }
                live.hash(&mut h);
            }
            Cmd::Line { a, b, color, width } => {
                for v in [a.0, a.1, b.0, b.1, *width] {
                    f(&mut h, v);
                }
                color.hash(&mut h);
            }
            Cmd::Text { rect, text, role, color, align } | Cmd::TextWrap { rect, text, role, color, align } => {
                r(&mut h, rect);
                text.hash(&mut h);
                (role, color, align).hash(&mut h);
            }
            Cmd::Spark { points, color, fill, base_y } => {
                for p in points {
                    f(&mut h, p.0);
                    f(&mut h, p.1);
                }
                f(&mut h, *base_y);
                (color, fill).hash(&mut h);
            }
            Cmd::Bitmap { rect, bitmap } => {
                r(&mut h, rect);
                bitmap.key.hash(&mut h);
            }
            Cmd::BitmapRounded { rect, radius, bitmap } | Cmd::BitmapCover { rect, radius, bitmap } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                bitmap.key.hash(&mut h);
            }
            Cmd::BitmapLive { rect, src, slot, gen, bitmap } => {
                r(&mut h, rect);
                if let Some(s) = src {
                    r(&mut h, s);
                }
                (slot, gen).hash(&mut h);
                (Arc::as_ptr(bitmap) as usize).hash(&mut h);
            }
            Cmd::PushClip(rc) => r(&mut h, rc),
            Cmd::PushTransform { cx, cy, scale, dx, dy } => {
                for v in [*cx, *cy, *scale, *dx, *dy] {
                    f(&mut h, v);
                }
            }
            Cmd::PopClip | Cmd::PopTransform => {}
        }
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use aether_imaging::annotate::NRect;
    use aether_imaging::edit::EditStack;
    use aether_imaging::exif::ExifInfo;
    use aether_imaging::pyramid::Pyramid;
    use aether_imaging::ImageBuf;
    use aether_types::Config;

    use super::*;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn state(editor: bool) -> State {
        let mut s = State::new(PathBuf::from(r"C:\p\img1.jpg"), false);
        let items = (0..6)
            .map(|i| FolderItem { path: PathBuf::from(format!(r"C:\p\img{i}.jpg")), name: format!("img{i}.jpg"), size: 10, mtime: 1 })
            .collect();
        s.set_folder(items);
        let src = Arc::new(ImageBuf::filled(640, 480, [40, 80, 120, 255]));
        s.doc = Some(Doc {
            path: s.path.clone(),
            info: DocInfo {
                width: 640,
                height: 480,
                file_size: 123_456,
                format: "JPEG".into(),
                exif: ExifInfo { make: Some("Make".into()), model: Some("Model".into()), iso: Some(200), ..Default::default() },
            },
            source: src.clone(),
            pyramid: Arc::new(Pyramid::new(7, src)),
            view_turns: (0, false),
        });
        s.loading = false;
        let l = s.layout(1200.0, 800.0);
        s.view.fit_to(640, 480, l.viewport, 1.0, true);
        if editor {
            s.enter_editor(EditStack::default());
            let e = s.editor.as_mut().unwrap();
            e.preview = Some(Arc::new(BitmapData { key: 1, width: 640, height: 480, bgra: Arc::from(vec![0u8; 640 * 480 * 4]) }));
            e.overlay = Some(((10, 10), Arc::new(BitmapData { key: 2, width: 20, height: 20, bgra: Arc::from(vec![0u8; 20 * 20 * 4]) })));
        }
        s
    }

    fn build_with(st: &State, mouse: Option<(f32, f32)>) -> SceneOut {
        let chrome = ChromeState::default();
        let thumb = |_: &FolderItem, px: u32| Some(BitmapData { key: 9, width: px, height: px * 3 / 4, bgra: Arc::from(vec![0u8; (px * (px * 3 / 4) * 4) as usize]) });
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0;
        let ctx = Ctx { st, size: (1200.0, 800.0), scale: 1.0, active: true, chrome: &chrome, mouse, thumb: &thumb, measure: &measure };
        build(&ctx, &tokens())
    }

    /// Zero circles: no rounded primitive may exceed `0.4 × min(w, h)` (so none is a pill /
    /// circle), and every radius is finite and non-negative.
    fn assert_invariants(out: &SceneOut, what: &str) {
        assert!(!out.canvas.cmds.is_empty(), "{what}: empty scene");
        for c in &out.canvas.cmds {
            if let Some((r, radius)) = c.rounded_shape() {
                let cap = 0.4 * r.w.min(r.h).max(0.0);
                assert!(radius.is_finite() && radius >= 0.0, "{what}: bad radius {radius}");
                assert!(radius <= cap + 1e-3, "{what}: radius {radius} > 0.4 * min({}, {})", r.w, r.h);
            }
        }
        for (k, range, _) in &out.regions {
            assert!(range.end <= out.canvas.cmds.len(), "{what}: region {k:?} out of range");
        }
    }

    #[test]
    fn viewer_filmstrip_hud_and_menu_keep_invariants() {
        let mut s = state(false);
        let out = build_with(&s, Some((600.0, 400.0)));
        assert_invariants(&out, "viewer");
        assert!(out.canvas.cmds.iter().any(|c| matches!(c, Cmd::BitmapLive { .. })), "pyramid tiles drawn");
        assert!(out.regions.iter().any(|(k, ..)| *k == Region::Film), "filmstrip for a multi-image folder");
        assert!(out.canvas.hits.iter().any(|(_, a)| matches!(a, Act::Prev)) && out.canvas.hits.iter().any(|(_, a)| matches!(a, Act::Next)));
        s.hud = true;
        s.menu = Some((900.0, 40.0));
        let out = build_with(&s, None);
        assert_invariants(&out, "hud + menu");
        assert!(out.regions.iter().any(|(k, ..)| *k == Region::Hud));
        assert!(out.canvas.hits.iter().any(|(_, a)| *a == Act::Menu(MenuItem::Delete)));
        // Loading / error states.
        s.doc = None;
        s.error = Some("Couldn't open the file".into());
        assert_invariants(&build_with(&s, None), "error");
    }

    #[test]
    fn sheets_keep_invariants_and_offer_one_primary() {
        let mut s = state(false);
        s.sheet = Some(Sheet::Delete);
        let out = build_with(&s, None);
        assert_invariants(&out, "delete sheet");
        assert!(out.canvas.hits.iter().any(|(_, a)| *a == Act::SheetConfirm));
        let mut s = state(true);
        for fmt in 0..3u8 {
            s.sheet = Some(Sheet::Export);
            s.export_fmt = fmt;
            s.sheet_more = fmt == 1;
            let out = build_with(&s, None);
            assert_invariants(&out, "export sheet");
            let texts: Vec<&str> = out.canvas.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(&**text) } else { None }).collect();
            assert!(texts.contains(&METADATA_NOTE), "metadata note shown");
            assert_eq!(texts.contains(&WEBP_NOTE), fmt == 2, "lossless note only for WebP");
            if fmt == 1 {
                assert!(out.canvas.hits.iter().any(|(_, a)| *a == Act::Menu(MenuItem::Overwrite)), "overwrite lives in the secondary menu");
            }
        }
        s.sheet = Some(Sheet::Overwrite);
        assert_invariants(&build_with(&s, None), "overwrite confirm");
    }

    #[test]
    fn editor_tools_keep_invariants() {
        let mut s = state(true);
        for t in Tool::ALL {
            s.set_tool(t);
            if t == Tool::Markup {
                for k in MarkupKind::ALL {
                    s.editor.as_mut().unwrap().markup = k;
                    let d = s.draft_for((0.1, 0.1), (0.6, 0.5), 0xF7_76_8E_FF);
                    s.editor.as_mut().unwrap().draft = d;
                    let out = build_with(&s, Some((500.0, 400.0)));
                    assert_invariants(&out, k.label());
                }
                continue;
            }
            if t == Tool::Crop {
                s.editor.as_mut().unwrap().crop = NRect { x: 0.1, y: 0.1, w: 0.7, h: 0.6 };
            }
            let out = build_with(&s, Some((500.0, 400.0)));
            assert_invariants(&out, t.label());
            match t {
                Tool::Crop => {
                    let handles = out.canvas.hits.iter().filter(|(_, a)| matches!(a, Act::CropHandle(_))).count();
                    assert_eq!(handles, 8, "8 square crop handles");
                    assert!(out.canvas.hits.iter().any(|(_, a)| matches!(a, Act::Aspect(_))));
                    assert!(out.sliders.iter().any(|(a, ..)| *a == Act::Straighten));
                }
                Tool::Adjust => assert_eq!(out.sliders.iter().filter(|(a, ..)| matches!(a, Act::Adjust(_))).count(), 9),
                Tool::Resize => assert!(out.canvas.hits.iter().any(|(_, a)| *a == Act::ResizeLock)),
                Tool::Markup => {}
            }
            assert!(out.canvas.hits.iter().any(|(_, a)| *a == Act::SaveCopy));
            assert!(out.regions.iter().all(|(k, ..)| *k != Region::Film), "no filmstrip in the editor");
        }
    }

    #[test]
    fn signature_tracks_changes() {
        let s = state(false);
        let a = build_with(&s, None);
        let b = build_with(&s, None);
        assert_eq!(signature(&a.canvas.cmds), signature(&b.canvas.cmds));
        let mut s2 = state(false);
        s2.hud = true;
        let c = build_with(&s2, None);
        assert_ne!(signature(&a.canvas.cmds), signature(&c.canvas.cmds));
    }
}
