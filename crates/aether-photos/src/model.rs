//! Window-free Photos state: layout, viewer zoom/pan math, folder navigation, editor tools and
//! the input state machine. The Win32 host ([`crate::host`]) feeds input in and executes the
//! returned [`Effect`]s; scenes are built from this state by [`crate::scene`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use aether_imaging::adjust::{AdjustParams, SLIDERS};
use aether_imaging::annotate::{Annotation, NRect};
use aether_imaging::edit::{Aspect, EditOp, EditStack, Folded};
use aether_imaging::encode::ExportFormat;
use aether_imaging::exif::ExifInfo;
use aether_imaging::pyramid::{fit_zoom, Pyramid, ViewXf};
use aether_imaging::ImageBuf;
use aether_ui::motion::{FlingTracker, ValueSpring};
use aether_ui::scene::{BitmapData, Rect};
use aether_ui::text_input::TextInput;

/// Device-pixel zoom range (10%–1600%).
pub const ZOOM_MIN: f32 = 0.1;
pub const ZOOM_MAX: f32 = 16.0;
/// Ctrl+wheel / keyboard zoom step.
pub const ZOOM_STEP: f32 = 1.25;

pub const CAPTION_H: f32 = aether_ui::chrome::CAPTION_DIP;
pub const FILM_H: f32 = 76.0;
pub const FILM_CELL: f32 = 56.0;
pub const FILM_GAP: f32 = 6.0;
pub const RAIL_W: f32 = 72.0;
pub const INSPECTOR_W: f32 = 300.0;
pub const TOOLBAR_BTN: f32 = 40.0;
/// Viewer toolbar buttons in the caption (Info, Rotate, Edit, More).
pub const VIEWER_TOOLS: usize = 4;
/// Annotation colors: indices into the palette (accent, crit, warn, ok, text).
pub const SWATCHES: usize = 5;

/// Hit targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Act {
    Info,
    Rotate,
    Edit,
    More,
    Prev,
    Next,
    Film(usize),
    Viewport,
    Menu(MenuItem),
    Scrim,
    SheetCancel,
    SheetConfirm,
    SheetMore,
    Format(u8),
    Quality,
    Tool(Tool),
    Aspect(u8),
    Straighten,
    RotL,
    RotR,
    FlipH,
    FlipV,
    Adjust(u8),
    Markup(MarkupKind),
    Swatch(u8),
    TextField,
    ResizeW,
    ResizeH,
    ResizeLock,
    ResizeApply,
    Undo,
    Redo,
    Reset,
    SaveCopy,
    Done,
    Canvas,
    CropHandle(u8),
    CropMove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuItem {
    Copy,
    Wallpaper,
    Fit,
    Actual,
    Delete,
    Overwrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    Crop,
    Adjust,
    Markup,
    Resize,
}

impl Tool {
    pub const ALL: [Tool; 4] = [Tool::Crop, Tool::Adjust, Tool::Markup, Tool::Resize];

    pub fn label(self) -> &'static str {
        match self {
            Tool::Crop => "Crop",
            Tool::Adjust => "Adjust",
            Tool::Markup => "Markup",
            Tool::Resize => "Resize",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Tool::Crop => "\u{E7A8}",
            Tool::Adjust => "\u{E9E9}",
            Tool::Markup => "\u{E76D}",
            Tool::Resize => "\u{E740}",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarkupKind {
    Arrow,
    Box,
    Highlight,
    Redact,
    Text,
}

impl MarkupKind {
    pub const ALL: [MarkupKind; 5] = [Self::Arrow, Self::Box, Self::Highlight, Self::Redact, Self::Text];

    pub fn label(self) -> &'static str {
        match self {
            Self::Arrow => "Arrow",
            Self::Box => "Box",
            Self::Highlight => "Highlight",
            Self::Redact => "Redact",
            Self::Text => "Text",
        }
    }
}

/// What a sheet (modal card) is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sheet {
    Delete,
    Export,
    Overwrite,
}

/// Work the host performs.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Open(PathBuf),
    Copy(PathBuf),
    Wallpaper(PathBuf),
    Recycle(PathBuf),
    Export { dest: PathBuf, fmt: ExportFormat, overwrite: bool },
    SaveStack,
    Preview,
    Overlay,
    RotateView,
    Close,
}

/// One image in the folder.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderItem {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub mtime: u64,
}

/// HUD facts about the open image.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocInfo {
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub format: String,
    pub exif: ExifInfo,
}

impl DocInfo {
    /// `(label, value)` rows of the info HUD.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let mut r = vec![
            ("Dimensions", format!("{} \u{00D7} {}", self.width, self.height)),
            ("Size", format_bytes(self.file_size)),
            ("Format", self.format.clone()),
        ];
        r.extend(self.exif.rows());
        r
    }
}

pub fn format_bytes(b: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if b < 1024 {
        return format!("{b} bytes");
    }
    let mut v = b as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// A decoded image.
pub struct Doc {
    pub path: PathBuf,
    pub info: DocInfo,
    /// EXIF-oriented decode (editor and export source).
    pub source: Arc<ImageBuf>,
    /// What the viewer shows: `source` with the saved quarter turns / mirror.
    pub pyramid: Arc<Pyramid>,
    /// `(turns, mirror)` baked into `pyramid`.
    pub view_turns: (u8, bool),
}

/// Window regions in DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub size: (f32, f32),
    pub caption: Rect,
    pub viewport: Rect,
    pub film: Rect,
    pub rail: Rect,
    pub inspector: Rect,
    pub canvas: Rect,
}

impl Layout {
    pub fn new(w: f32, h: f32, editor: bool, film: bool) -> Self {
        let (w, h) = (w.max(1.0), h.max(1.0));
        let caption = Rect::new(0.0, 0.0, w, CAPTION_H);
        let body_h = (h - CAPTION_H).max(0.0);
        let film_h = if film && !editor && body_h > FILM_H * 3.0 { FILM_H } else { 0.0 };
        let viewport = Rect::new(0.0, CAPTION_H, w, body_h - film_h);
        let film = Rect::new(0.0, h - film_h, w, film_h);
        let (rail_w, insp_w) = if editor { (RAIL_W.min(w * 0.2), INSPECTOR_W.min(w * 0.4)) } else { (0.0, 0.0) };
        let rail = Rect::new(0.0, CAPTION_H, rail_w, body_h);
        let inspector = Rect::new(w - insp_w, CAPTION_H, insp_w, body_h);
        let canvas = Rect::new(rail_w, CAPTION_H, (w - rail_w - insp_w).max(1.0), body_h).inset(24.0, 24.0);
        Self { size: (w, h), caption, viewport, film, rail, inspector, canvas }
    }

    /// Caption toolbar button `i` (right-aligned before the caption buttons).
    pub fn tool_button(&self, i: usize, count: usize) -> Rect {
        let right = self.size.0 - 3.0 * aether_ui::chrome::BUTTON_DIP - 8.0;
        let x = right - (count - i) as f32 * TOOLBAR_BTN;
        Rect::new(x, 0.0, TOOLBAR_BTN, CAPTION_H)
    }
}

/// Zoom / pan of the viewer. The image point `anchor_img` is drawn at `anchor_view`, so an
/// animating zoom stays centred on the cursor.
#[derive(Debug, Clone, Copy)]
pub struct View {
    /// Device pixels per image pixel.
    pub zoom: ValueSpring,
    pub anchor_img: (f32, f32),
    pub anchor_view: (f32, f32),
    /// Follow the window: refit on every layout.
    pub fit: bool,
    /// Fling velocity in DIP/s.
    pub vel: (f32, f32),
    pub fling: (FlingTracker, FlingTracker),
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: ValueSpring::new(1.0).with_eps(1e-4, 1e-3),
            anchor_img: (0.0, 0.0),
            anchor_view: (0.0, 0.0),
            fit: true,
            vel: (0.0, 0.0),
            fling: (FlingTracker::default(), FlingTracker::default()),
        }
    }
}

impl View {
    /// Image → view transform at `scale` device px per DIP.
    pub fn xf(&self, scale: f32) -> ViewXf {
        let z = self.zoom.drawn() / scale.max(0.1);
        ViewXf { zoom: z, ox: self.anchor_view.0 - self.anchor_img.0 * z, oy: self.anchor_view.1 - self.anchor_img.1 * z }
    }

    /// Fit `w × h` into `vp` (animated unless `snap`).
    pub fn fit_to(&mut self, w: u32, h: u32, vp: Rect, scale: f32, snap: bool) {
        let z = fit_zoom(w, h, vp) * scale;
        self.fit = true;
        self.anchor_img = (w as f32 * 0.5, h as f32 * 0.5);
        self.anchor_view = (vp.x + vp.w * 0.5, vp.y + vp.h * 0.5);
        self.vel = (0.0, 0.0);
        if snap {
            self.zoom.snap(z);
        } else {
            self.zoom.set_external(z);
        }
    }

    /// Lowest zoom allowed for a `w × h` image (fit may go below 10% for huge images).
    pub fn min_zoom(w: u32, h: u32, vp: Rect, scale: f32) -> f32 {
        (fit_zoom(w, h, vp) * scale).min(ZOOM_MIN)
    }

    /// Zooms to `target` (device zoom) keeping the image point under `at` (view DIPs) fixed.
    pub fn zoom_at(&mut self, target: f32, at: (f32, f32), img: (u32, u32), vp: Rect, scale: f32) {
        let lo = Self::min_zoom(img.0, img.1, vp, scale);
        let t = target.clamp(lo, ZOOM_MAX);
        let xf = self.xf(scale);
        let ip = xf.to_image(at);
        self.anchor_img = (ip.0.clamp(0.0, img.0 as f32), ip.1.clamp(0.0, img.1 as f32));
        self.anchor_view = xf.to_view(self.anchor_img);
        self.fit = false;
        self.vel = (0.0, 0.0);
        self.zoom.set_external(t);
    }

    /// Moves the image by `(dx, dy)` DIPs.
    pub fn pan(&mut self, dx: f32, dy: f32) {
        self.anchor_view.0 += dx;
        self.anchor_view.1 += dy;
        if dx != 0.0 || dy != 0.0 {
            self.fit = false;
        }
    }

    /// Keeps the image covering the viewport (or centred on an axis where it is smaller).
    pub fn clamp(&mut self, img: (u32, u32), vp: Rect, scale: f32) {
        let xf = self.xf(scale);
        let (iw, ih) = (img.0 as f32 * xf.zoom, img.1 as f32 * xf.zoom);
        let clamp_axis = |o: f32, size: f32, lo: f32, len: f32| {
            if size <= len {
                lo + (len - size) * 0.5
            } else {
                o.clamp(lo + len - size, lo)
            }
        };
        let ox = clamp_axis(xf.ox, iw, vp.x, vp.w);
        let oy = clamp_axis(xf.oy, ih, vp.y, vp.h);
        self.anchor_view.0 += ox - xf.ox;
        self.anchor_view.1 += oy - xf.oy;
        if (ox - xf.ox).abs() > 0.01 {
            self.vel.0 = 0.0;
        }
        if (oy - xf.oy).abs() > 0.01 {
            self.vel.1 = 0.0;
        }
    }

    /// Advances zoom and fling; `true` while still moving.
    pub fn step(&mut self, dt: f32) -> bool {
        let zooming = self.zoom.step(dt);
        let flinging = self.vel.0.abs() > 4.0 || self.vel.1.abs() > 4.0;
        if flinging {
            let dt = dt.clamp(0.0, 0.05);
            self.anchor_view.0 += self.vel.0 * dt;
            self.anchor_view.1 += self.vel.1 * dt;
            let decay = (-dt * 4.5).exp();
            self.vel = (self.vel.0 * decay, self.vel.1 * decay);
        } else {
            self.vel = (0.0, 0.0);
        }
        zooming || self.zoom.is_moving() || flinging
    }

    pub fn is_moving(&self) -> bool {
        self.zoom.is_moving() || self.vel.0.abs() > 4.0 || self.vel.1.abs() > 4.0
    }

    /// Zoom percentage (device pixels) for the toolbar readout.
    pub fn percent(&self) -> u32 {
        (self.zoom.target() * 100.0).round().max(1.0) as u32
    }
}

/// An in-progress pointer gesture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Drag {
    Pan { last: (f32, f32), t: Instant },
    Slider(Act),
    CropHandle { handle: u8, start: NRect, from: (f32, f32) },
    CropMove { start: NRect, from: (f32, f32) },
    Draw { from: (f32, f32) },
    FilmScroll { last: f32 },
}

/// Editor state.
pub struct Editor {
    pub stack: EditStack,
    pub tool: Tool,
    /// Source scaled to at most `PROXY_EDGE`, and its scale against the source.
    pub proxy: Arc<ImageBuf>,
    pub proxy_scale: f32,
    /// Latest rendered preview (`slot`, generation, bitmap).
    pub preview: Option<Arc<BitmapData>>,
    pub preview_gen: u64,
    /// The preview shows the crop frame (crop tool) instead of the cropped result.
    pub preview_uncropped: bool,
    /// Annotation overlay at preview size: origin in preview px and bitmap.
    pub overlay: Option<((u32, u32), Arc<BitmapData>)>,
    pub overlay_gen: u64,
    pub crop: NRect,
    pub aspect: Aspect,
    pub straighten: f32,
    pub markup: MarkupKind,
    pub swatch: u8,
    pub text: TextInput,
    pub draft: Option<Annotation>,
    pub resize_w: TextInput,
    pub resize_h: TextInput,
    pub lock: bool,
    pub focus: Option<Act>,
    pub dirty_since_save: bool,
}

impl Editor {
    pub fn new(source: &ImageBuf, proxy: Arc<ImageBuf>, stack: EditStack) -> Self {
        let proxy_scale = proxy.width as f32 / source.width.max(1) as f32;
        let f = stack.fold(source.width, source.height);
        let (ow, oh) = f.output_size(source.width, source.height);
        let mut e = Self {
            tool: Tool::Adjust,
            proxy,
            proxy_scale,
            preview: None,
            preview_gen: 0,
            preview_uncropped: false,
            overlay: None,
            overlay_gen: 0,
            crop: f.crop,
            aspect: f.aspect,
            straighten: f.straighten,
            markup: MarkupKind::Arrow,
            swatch: 0,
            text: TextInput::default(),
            draft: None,
            resize_w: TextInput::default(),
            resize_h: TextInput::default(),
            lock: true,
            focus: None,
            dirty_since_save: false,
            stack,
        };
        e.text.set("Text");
        e.resize_w.set(ow.to_string());
        e.resize_h.set(oh.to_string());
        e
    }

    pub fn folded(&self, src: (u32, u32)) -> Folded {
        self.stack.fold(src.0, src.1)
    }

    /// Size of what the preview shows, in preview px (proxy scale).
    pub fn preview_size(&self) -> Option<(u32, u32)> {
        self.preview.as_ref().map(|b| (b.width, b.height))
    }
}

/// Everything one Photos window shows.
pub struct State {
    pub path: PathBuf,
    pub doc: Option<Doc>,
    pub loading: bool,
    pub error: Option<String>,
    pub folder: Vec<FolderItem>,
    pub index: Option<usize>,
    pub view: View,
    pub hud: bool,
    pub menu: Option<(f32, f32)>,
    pub sheet: Option<Sheet>,
    pub export_fmt: u8,
    pub jpeg_quality: u8,
    pub sheet_more: bool,
    pub toast: Option<String>,
    pub editor: Option<Editor>,
    pub open_editor_on_load: bool,
    pub film_scroll: f32,
    pub drag: Option<Drag>,
    pub busy: bool,
}

impl State {
    pub fn new(path: PathBuf, edit: bool) -> Self {
        Self {
            path,
            doc: None,
            loading: true,
            error: None,
            folder: Vec::new(),
            index: None,
            view: View::default(),
            hud: false,
            menu: None,
            sheet: None,
            export_fmt: 0,
            jpeg_quality: 90,
            sheet_more: false,
            toast: None,
            editor: None,
            open_editor_on_load: edit,
            film_scroll: 0.0,
            drag: None,
            busy: false,
        }
    }

    pub fn layout(&self, w: f32, h: f32) -> Layout {
        Layout::new(w, h, self.editor.is_some(), self.folder.len() > 1)
    }

    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Size of the image the viewer shows.
    pub fn view_size(&self) -> Option<(u32, u32)> {
        self.doc.as_ref().map(|d| (d.pyramid.width, d.pyramid.height))
    }

    pub fn export_format(&self) -> ExportFormat {
        match self.export_fmt {
            1 => ExportFormat::Jpeg { quality: self.jpeg_quality },
            2 => ExportFormat::WebpLossless,
            _ => ExportFormat::Png,
        }
    }

    /// Overwrite is offered only for formats we can write back.
    pub fn can_overwrite(&self) -> bool {
        ExportFormat::for_path(&self.path, self.jpeg_quality).is_some()
    }

    /// Sets the folder list and finds the open image in it.
    pub fn set_folder(&mut self, items: Vec<FolderItem>) {
        self.index = items.iter().position(|i| same_path(&i.path, &self.path));
        self.folder = items;
    }

    /// `Open` of the neighbour `delta` away, if any.
    pub fn step_image(&mut self, delta: i32) -> Option<Effect> {
        if self.editor.is_some() || self.folder.is_empty() {
            return None;
        }
        let i = self.index? as i64 + i64::from(delta);
        if i < 0 || i >= self.folder.len() as i64 {
            return None;
        }
        self.go_to(i as usize)
    }

    pub fn go_to(&mut self, i: usize) -> Option<Effect> {
        let item = self.folder.get(i)?;
        if Some(i) == self.index {
            return None;
        }
        self.index = Some(i);
        self.path = item.path.clone();
        self.loading = true;
        self.error = None;
        Some(Effect::Open(item.path.clone()))
    }

    /// The image was removed from disk: drop it and move to a neighbour (or close).
    pub fn removed_current(&mut self) -> Effect {
        let Some(i) = self.index else { return Effect::Close };
        self.folder.remove(i);
        self.doc = None;
        if self.folder.is_empty() {
            return Effect::Close;
        }
        let next = i.min(self.folder.len() - 1);
        self.index = None;
        self.go_to(next).unwrap_or(Effect::Close)
    }

    /// Keeps the filmstrip scrolled so the current item is visible.
    pub fn reveal_in_film(&mut self, film: Rect) {
        let Some(i) = self.index else { return };
        let x = film_x(i);
        if x - self.film_scroll < FILM_GAP {
            self.film_scroll = (x - FILM_GAP).max(0.0);
        } else if x + FILM_CELL - self.film_scroll > film.w - FILM_GAP {
            self.film_scroll = x + FILM_CELL + FILM_GAP - film.w;
        }
        self.film_scroll = self.film_scroll.clamp(0.0, self.film_max_scroll(film));
    }

    pub fn film_max_scroll(&self, film: Rect) -> f32 {
        (film_x(self.folder.len()) + FILM_GAP - film.w).max(0.0)
    }

    /// Opens the editor over the loaded image.
    pub fn enter_editor(&mut self, stack: EditStack) -> Vec<Effect> {
        let Some(doc) = &self.doc else { return Vec::new() };
        let proxy = Arc::new(aether_imaging::adjust::make_proxy(&doc.source, aether_imaging::PROXY_EDGE));
        self.editor = Some(Editor::new(&doc.source, proxy, stack));
        self.menu = None;
        self.hud = false;
        vec![Effect::Preview, Effect::Overlay]
    }

    /// Leaves the editor, committing a pending crop and saving the stack.
    pub fn exit_editor(&mut self) -> Vec<Effect> {
        let mut fx = self.commit_crop();
        if self.editor.take().is_some() {
            fx.push(Effect::SaveStack);
            fx.push(Effect::RotateView);
        }
        self.sheet = None;
        self.sheet_more = false;
        fx
    }

    /// Pushes the crop being edited, if it changed.
    pub fn commit_crop(&mut self) -> Vec<Effect> {
        let Some(doc) = &self.doc else { return Vec::new() };
        let src = (doc.source.width, doc.source.height);
        let Some(e) = &mut self.editor else { return Vec::new() };
        let f = e.folded(src);
        let mut fx = Vec::new();
        if e.crop != f.crop || e.aspect != f.aspect {
            e.stack.push(EditOp::Crop { rect: e.crop, aspect: e.aspect });
            e.dirty_since_save = true;
            fx.push(Effect::Preview);
            fx.push(Effect::Overlay);
        }
        e.stack.end_drag();
        fx
    }

    /// Re-syncs editor controls from the stack (after undo / redo / reset / rotate).
    pub fn sync_editor(&mut self) {
        let Some(doc) = &self.doc else { return };
        let src = (doc.source.width, doc.source.height);
        if let Some(e) = &mut self.editor {
            let f = e.folded(src);
            e.crop = f.crop;
            e.aspect = f.aspect;
            e.straighten = f.straighten;
            let (ow, oh) = f.output_size(src.0, src.1);
            if e.focus != Some(Act::ResizeW) {
                e.resize_w.set(ow.to_string());
            }
            if e.focus != Some(Act::ResizeH) {
                e.resize_h.set(oh.to_string());
            }
        }
    }

    /// Applies an editor op (undoable).
    pub fn edit(&mut self, op: EditOp, drag: bool) -> Vec<Effect> {
        let mut fx = self.commit_crop_if_geometry(&op);
        let Some(e) = &mut self.editor else { return fx };
        if drag {
            e.stack.push_drag(op);
        } else {
            e.stack.push(op);
        }
        e.dirty_since_save = true;
        self.sync_editor();
        fx.push(Effect::Preview);
        fx.push(Effect::Overlay);
        fx
    }

    fn commit_crop_if_geometry(&mut self, op: &EditOp) -> Vec<Effect> {
        if matches!(op, EditOp::Rotate90(_) | EditOp::Flip { .. } | EditOp::Resize { .. } | EditOp::Annotate(_)) {
            self.commit_crop()
        } else {
            Vec::new()
        }
    }

    pub fn undo(&mut self) -> Vec<Effect> {
        let mut fx = self.commit_crop();
        if let Some(e) = &mut self.editor {
            if e.stack.undo() {
                e.dirty_since_save = true;
                fx.extend([Effect::Preview, Effect::Overlay]);
            }
        }
        self.sync_editor();
        fx
    }

    pub fn redo(&mut self) -> Vec<Effect> {
        let mut fx = Vec::new();
        if let Some(e) = &mut self.editor {
            if e.stack.redo() {
                e.dirty_since_save = true;
                fx.extend([Effect::Preview, Effect::Overlay]);
            }
        }
        self.sync_editor();
        fx
    }

    pub fn reset_edits(&mut self) -> Vec<Effect> {
        if let Some(e) = &mut self.editor {
            e.stack.reset();
            e.draft = None;
            e.dirty_since_save = true;
        }
        self.sync_editor();
        vec![Effect::Preview, Effect::Overlay]
    }

    /// Switches editor tool (crop shows the uncropped frame).
    pub fn set_tool(&mut self, t: Tool) -> Vec<Effect> {
        let mut fx = Vec::new();
        if self.editor.as_ref().is_some_and(|e| e.tool == Tool::Crop && t != Tool::Crop) {
            fx = self.commit_crop();
        }
        if let Some(e) = &mut self.editor {
            if e.tool != t {
                e.tool = t;
                e.focus = None;
                e.draft = None;
                fx.extend([Effect::Preview, Effect::Overlay]);
            }
        }
        fx
    }

    /// Where the editor preview is drawn inside `canvas` (DIPs), for a preview of `w × h`.
    pub fn editor_image_rect(&self, canvas: Rect) -> Option<Rect> {
        let e = self.editor.as_ref()?;
        let (w, h) = e.preview_size()?;
        Some(fit_rect(w, h, canvas))
    }

    /// Applies the aspect constraint to the crop draft (largest centred rect).
    pub fn set_aspect(&mut self, a: Aspect) {
        let Some(doc) = &self.doc else { return };
        let src = (doc.source.width, doc.source.height);
        if let Some(e) = &mut self.editor {
            e.aspect = a;
            let f = e.folded(src);
            let (ow, oh) = f.oriented_size(src.0, src.1);
            if a != Aspect::Free {
                e.crop = a.max_rect(ow, oh);
            }
        }
    }

    /// Committed annotations in the final frame.
    pub fn annotations(&self) -> Vec<Annotation> {
        let (Some(doc), Some(e)) = (&self.doc, &self.editor) else { return Vec::new() };
        e.folded((doc.source.width, doc.source.height)).annotations
    }

    /// Size of the image being edited (source px, after geometry).
    pub fn edited_size(&self) -> Option<(u32, u32)> {
        let (doc, e) = (self.doc.as_ref()?, self.editor.as_ref()?);
        Some(e.folded((doc.source.width, doc.source.height)).output_size(doc.source.width, doc.source.height))
    }

    /// Applies the resize fields.
    pub fn apply_resize(&mut self) -> Vec<Effect> {
        let Some(e) = &self.editor else { return Vec::new() };
        let (w, h) = (e.resize_w.text().parse::<u32>().ok(), e.resize_h.text().parse::<u32>().ok());
        match (w, h) {
            (Some(w), Some(h)) if w > 0 && h > 0 && aether_imaging::decode_fits(w, h) => {
                if let Some(e) = &mut self.editor {
                    e.focus = None;
                }
                self.edit(EditOp::Resize { width: w, height: h }, false)
            }
            _ => {
                self.toast = Some("Enter a width and height between 1 and 16384".into());
                self.sync_editor();
                Vec::new()
            }
        }
    }

    /// Keeps the other resize field proportional while the aspect lock is on.
    pub fn resize_field_changed(&mut self, which: Act) {
        let Some((ow, oh)) = self.edited_size() else { return };
        let Some(e) = &mut self.editor else { return };
        if !e.lock || ow == 0 || oh == 0 {
            return;
        }
        match which {
            Act::ResizeW => {
                if let Ok(w) = e.resize_w.text().parse::<u32>() {
                    e.resize_h.set(((w as f64 * oh as f64 / ow as f64).round() as u32).max(1).to_string());
                }
            }
            Act::ResizeH => {
                if let Ok(h) = e.resize_h.text().parse::<u32>() {
                    e.resize_w.set(((h as f64 * ow as f64 / oh as f64).round() as u32).max(1).to_string());
                }
            }
            _ => {}
        }
    }

    /// The annotation being drawn from `a` to `b` (normalised), for the current markup tool.
    pub fn draft_for(&self, a: (f32, f32), b: (f32, f32), color: u32) -> Option<Annotation> {
        let e = self.editor.as_ref()?;
        let r = NRect::from_points(a, b).clamped();
        Some(match e.markup {
            MarkupKind::Arrow => Annotation::Arrow { a, b, width: 0.006, color },
            MarkupKind::Box => Annotation::RoundRect { rect: r, radius: 0.012, width: 0.005, color },
            MarkupKind::Highlight => Annotation::Highlight { rect: r, color: (color & 0xFFFF_FF00) | 0x60 },
            MarkupKind::Redact => Annotation::Redact { rect: r, block_size: 0.0 },
            MarkupKind::Text => {
                let t = e.text.text().trim();
                let text = if t.is_empty() { "Text".to_string() } else { t.to_string() };
                Annotation::Text { rect: NRect { x: a.0, y: a.1, w: 0.4, h: 0.1 }.clamped(), text, size: 0.04, color }
            }
        })
    }

    /// Adjust slider `i` moved to `v` (drag collapses).
    pub fn set_adjust(&mut self, i: usize, v: f32, drag: bool) -> Vec<Effect> {
        let Some(e) = &self.editor else { return Vec::new() };
        let mut p: AdjustParams = e.stack.adjust();
        if (p.get(i) - v).abs() < 1e-6 {
            return Vec::new();
        }
        p.set(i, v);
        self.edit(EditOp::Adjust(p), drag)
    }

    pub fn end_drag(&mut self) {
        if let Some(e) = &mut self.editor {
            e.stack.end_drag();
        }
    }
}

/// Slider ranges of the adjust panel.
pub fn adjust_range(i: usize) -> (f32, f32, f32) {
    let (_, lo, hi, step) = SLIDERS[i.min(SLIDERS.len() - 1)];
    (lo, hi, step)
}

/// `w × h` fitted and centred in `r`.
pub fn fit_rect(w: u32, h: u32, r: Rect) -> Rect {
    if w == 0 || h == 0 {
        return r;
    }
    let k = (r.w / w as f32).min(r.h / h as f32);
    let (dw, dh) = (w as f32 * k, h as f32 * k);
    Rect::new(r.x + (r.w - dw) * 0.5, r.y + (r.h - dh) * 0.5, dw, dh)
}

/// Left edge of filmstrip cell `i` in strip coordinates.
pub fn film_x(i: usize) -> f32 {
    FILM_GAP + i as f32 * (FILM_CELL + FILM_GAP)
}

/// Filmstrip cell `i` on screen.
pub fn film_cell(film: Rect, scroll: f32, i: usize) -> Rect {
    Rect::new(film.x + film_x(i) - scroll, film.y + (film.h - FILM_CELL) * 0.5, FILM_CELL, FILM_CELL)
}

/// Case-insensitive path equality (Windows).
pub fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
}

/// The 8 crop handles of `r` (corners then edge midpoints), as `size` squares.
pub fn crop_handles(r: Rect, size: f32) -> [Rect; 8] {
    let h = size * 0.5;
    let (x0, y0, x1, y1, xm, ym) = (r.x, r.y, r.right(), r.bottom(), r.x + r.w * 0.5, r.y + r.h * 0.5);
    [(x0, y0), (x1, y0), (x0, y1), (x1, y1), (xm, y0), (xm, y1), (x0, ym), (x1, ym)].map(|(x, y)| Rect::new(x - h, y - h, size, size))
}

/// Moves crop handle `handle` of `start` by `(dx, dy)` (normalised), keeping `aspect` (a ratio of
/// pixel width / height on a `fw × fh` frame) and a minimum size.
pub fn drag_crop_handle(start: NRect, handle: u8, dx: f32, dy: f32, aspect: Option<f32>, frame: (u32, u32)) -> NRect {
    const MIN: f32 = 0.02;
    let (mut x0, mut y0, mut x1, mut y1) = (start.x, start.y, start.x + start.w, start.y + start.h);
    let (left, right, top, bottom) = match handle {
        0 => (true, false, true, false),
        1 => (false, true, true, false),
        2 => (true, false, false, true),
        3 => (false, true, false, true),
        4 => (false, false, true, false),
        5 => (false, false, false, true),
        6 => (true, false, false, false),
        _ => (false, true, false, false),
    };
    if left {
        x0 = (x0 + dx).clamp(0.0, x1 - MIN);
    }
    if right {
        x1 = (x1 + dx).clamp(x0 + MIN, 1.0);
    }
    if top {
        y0 = (y0 + dy).clamp(0.0, y1 - MIN);
    }
    if bottom {
        y1 = (y1 + dy).clamp(y0 + MIN, 1.0);
    }
    let mut r = NRect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
    if let Some(ratio) = aspect {
        // Normalised height for the pixel ratio: h_n = w_n * fw / (ratio * fh).
        let k = frame.0 as f32 / (ratio * frame.1.max(1) as f32);
        let mut h = r.w * k;
        let mut w = r.w;
        if (top || bottom) && !(left || right) {
            w = r.h / k;
            h = r.h;
        }
        // Shrink to stay inside the frame.
        let max_w = if left { x1 } else { 1.0 - x0 };
        let max_h = if top { y1 } else { 1.0 - y0 };
        let s = (max_w / w.max(1e-6)).min(max_h / h.max(1e-6)).min(1.0);
        w *= s;
        h *= s;
        let nx = if left { x1 - w } else if right { x0 } else { (r.x + r.w * 0.5 - w * 0.5).clamp(0.0, 1.0 - w) };
        let ny = if top { y1 - h } else if bottom { y0 } else { (r.y + r.h * 0.5 - h * 0.5).clamp(0.0, 1.0 - h) };
        r = NRect { x: nx, y: ny, w, h };
    }
    r.clamped()
}

/// Moves the crop rect, keeping it inside the frame.
pub fn move_crop(start: NRect, dx: f32, dy: f32) -> NRect {
    NRect { x: (start.x + dx).clamp(0.0, 1.0 - start.w), y: (start.y + dy).clamp(0.0, 1.0 - start.h), ..start }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(n: usize) -> Vec<FolderItem> {
        (0..n)
            .map(|i| FolderItem { path: PathBuf::from(format!(r"C:\p\img{i}.png")), name: format!("img{i}.png"), size: 1, mtime: 1 })
            .collect()
    }

    #[test]
    fn folder_navigation() {
        let mut s = State::new(PathBuf::from(r"C:\P\IMG1.PNG"), false);
        s.set_folder(items(3));
        assert_eq!(s.index, Some(1));
        assert_eq!(s.step_image(1), Some(Effect::Open(PathBuf::from(r"C:\p\img2.png"))));
        assert_eq!(s.step_image(1), None, "last image");
        assert!(s.step_image(-1).is_some());
        assert_eq!(s.index, Some(1));
        assert_eq!(s.removed_current(), Effect::Open(PathBuf::from(r"C:\p\img2.png")));
        assert_eq!(s.folder.len(), 2);
        s.removed_current();
        assert_eq!(s.removed_current(), Effect::Close);
    }

    #[test]
    fn zoom_keeps_the_cursor_point_fixed() {
        let vp = Rect::new(0.0, 32.0, 1000.0, 700.0);
        let mut v = View::default();
        v.fit_to(4000, 3000, vp, 1.0, true);
        assert!((v.zoom.drawn() - 0.2333).abs() < 1e-3);
        let cursor = (300.0, 200.0);
        let before = v.xf(1.0).to_image(cursor);
        v.zoom_at(2.0, cursor, (4000, 3000), vp, 1.0);
        for _ in 0..200 {
            v.step(1.0 / 60.0);
            let p = v.xf(1.0).to_image(cursor);
            assert!((p.0 - before.0).abs() < 0.5 && (p.1 - before.1).abs() < 0.5, "drifted: {p:?} vs {before:?}");
        }
        assert!((v.zoom.drawn() - 2.0).abs() < 1e-2);
        assert!(!v.fit);
        // Clamped to 1600 %.
        v.zoom_at(1000.0, cursor, (4000, 3000), vp, 1.0);
        assert_eq!(v.zoom.target(), ZOOM_MAX);
        assert_eq!(v.percent(), 1600);
    }

    #[test]
    fn pan_is_clamped_and_small_images_centre() {
        let vp = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut v = View::default();
        v.fit_to(400, 300, vp, 1.0, true);
        v.pan(500.0, 0.0);
        v.clamp((400, 300), vp, 1.0);
        let xf = v.xf(1.0);
        assert!((xf.ox - 200.0).abs() < 0.01 && (xf.oy - 150.0).abs() < 0.01, "{xf:?}");
        v.zoom.snap(4.0);
        v.pan(10_000.0, 10_000.0);
        v.clamp((400, 300), vp, 1.0);
        let xf = v.xf(1.0);
        assert!(xf.ox <= 0.01 && xf.oy <= 0.01);
        assert!(xf.ox + 1600.0 >= 800.0);
        // Fling decays to rest.
        v.vel = (800.0, 0.0);
        let mut n = 0;
        while v.step(1.0 / 60.0) && n < 1000 {
            n += 1;
        }
        assert!(n < 1000 && !v.is_moving());
    }

    #[test]
    fn crop_handles_respect_aspect_and_frame() {
        let full = NRect::FULL;
        let r = drag_crop_handle(full, 3, -0.5, -0.1, None, (400, 200));
        assert!((r.w - 0.5).abs() < 1e-5 && (r.h - 0.9).abs() < 1e-5);
        // 1:1 on a 2:1 frame: normalised height = 2 × width.
        let sq = drag_crop_handle(full, 3, -0.6, 0.0, Some(1.0), (400, 200));
        assert!((sq.h - 2.0 * sq.w).abs() < 1e-4 || sq.h <= 1.0, "{sq:?}");
        assert!(sq.x >= 0.0 && sq.y >= 0.0 && sq.x + sq.w <= 1.0001 && sq.y + sq.h <= 1.0001);
        let px_ratio = (sq.w * 400.0) / (sq.h * 200.0);
        assert!((px_ratio - 1.0).abs() < 0.01, "{px_ratio}");
        let m = move_crop(NRect { x: 0.2, y: 0.2, w: 0.5, h: 0.5 }, 0.9, -0.9);
        assert_eq!((m.x, m.y), (0.5, 0.0));
        assert_eq!(crop_handles(Rect::new(0.0, 0.0, 100.0, 50.0), 10.0)[3], Rect::new(95.0, 45.0, 10.0, 10.0));
    }

    #[test]
    fn layout_regions() {
        let l = Layout::new(1200.0, 800.0, false, true);
        assert_eq!(l.film.h, FILM_H);
        assert_eq!(l.viewport.bottom(), l.film.y);
        let e = Layout::new(1200.0, 800.0, true, true);
        assert_eq!(e.film.h, 0.0);
        assert!(e.canvas.x >= e.rail.right() && e.canvas.right() <= e.inspector.x);
        let b = l.tool_button(VIEWER_TOOLS - 1, VIEWER_TOOLS);
        assert!(b.right() <= 1200.0 - 3.0 * aether_ui::chrome::BUTTON_DIP);
        assert_eq!(fit_rect(200, 100, Rect::new(0.0, 0.0, 100.0, 100.0)), Rect::new(0.0, 25.0, 100.0, 50.0));
        assert_eq!(format_bytes(8_400_000), "8.0 MB");
        assert_eq!(format_bytes(512), "512 bytes");
    }

    #[test]
    fn editor_ops_resize_lock_and_undo() {
        let mut s = State::new(PathBuf::from(r"C:\p\a.png"), true);
        let src = Arc::new(ImageBuf::filled(400, 200, [1, 2, 3, 255]));
        s.doc = Some(Doc {
            path: s.path.clone(),
            info: DocInfo::default(),
            source: src.clone(),
            pyramid: Arc::new(Pyramid::new(1, src)),
            view_turns: (0, false),
        });
        let fx = s.enter_editor(EditStack::default());
        assert!(fx.contains(&Effect::Preview));
        s.set_adjust(0, 0.5, true);
        s.set_adjust(0, 0.7, true);
        s.end_drag();
        assert_eq!(s.editor.as_ref().unwrap().stack.ops.len(), 1);
        s.edit(EditOp::Rotate90(1), false);
        assert_eq!(s.edited_size(), Some((200, 400)));
        assert_eq!(s.editor.as_ref().unwrap().resize_w.text(), "200");
        s.editor.as_mut().unwrap().resize_w.set("100");
        s.resize_field_changed(Act::ResizeW);
        assert_eq!(s.editor.as_ref().unwrap().resize_h.text(), "200");
        s.apply_resize();
        assert_eq!(s.edited_size(), Some((100, 200)));
        s.undo();
        assert_eq!(s.edited_size(), Some((200, 400)));
        s.redo();
        assert_eq!(s.edited_size(), Some((100, 200)));
        s.editor.as_mut().unwrap().resize_w.set("0");
        s.apply_resize();
        assert!(s.toast.is_some());
        // Crop tool: draft commits when leaving the tool.
        s.set_tool(Tool::Crop);
        s.set_aspect(Aspect::Square);
        let fx = s.set_tool(Tool::Adjust);
        assert!(fx.contains(&Effect::Preview));
        let (w, h) = s.edited_size().unwrap();
        assert_eq!(w, h, "1:1 crop committed");
        s.reset_edits();
        assert_eq!(s.edited_size(), Some((400, 200)));
        let d = s.draft_for((0.1, 0.1), (0.5, 0.5), 0x1122_33FF).unwrap();
        assert!(matches!(d, Annotation::Arrow { .. }));
        let fx = s.exit_editor();
        assert!(fx.contains(&Effect::SaveStack) && s.editor.is_none());
    }
}
