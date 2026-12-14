//! Scene builder for one Aether Files window (pure: state in, `Cmd`s + hits + dirty regions out).
//!
//! Layout: a 40 DIP titlebar (tabs + caption buttons), a 48 DIP toolbar (Back / Forward / Up,
//! breadcrumb or path field, search, New folder, View, Sort, Preview), a sidebar, the main list
//! (`VirtualList`, 44 DIP rows) or grid (`VirtualGrid`), an optional preview pane and a status
//! bar. Colours come from the theme tokens only; every rounded rect goes through the canvas'
//! radius clamp (`<= 0.4 * min(w, h)`), and nothing draws circles, ellipses or arcs.
//!
//! Every drawn element is recorded as a [`Region`] with a signature of its commands (coordinates
//! relative to the region), so the host can diff frames with `DirtyTracker`: fixed chrome in
//! window coordinates, list rows / grid cells in content coordinates so scrolling (handled by
//! `RetainedSurface::scroll`) never dirties a row that didn't change.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use aether_files::listing::{Entry, SortBy};
use aether_files::thumbs::Thumb;
use aether_types::{DesignTokens, ThemePalette};
use aether_ui::chrome::{self, ChromeState};
use aether_ui::scene::{mix, Align, BitmapData, Canvas, Cmd, FontRole, Rect};
use aether_ui::text_input::TextInput;
use aether_ui::widgets::{Breadcrumb, TextInputWidget, VirtualGrid, VirtualList};

use crate::drives::DriveInfo;
use crate::folder::{format_filetime, format_size, FolderData, LoadState};
use crate::model::{Location, Tab, ViewMode};
use crate::preview::{Kind, Preview};

pub const CAPTION_H: f32 = 40.0;
pub const TOOLBAR_H: f32 = 48.0;
pub const STATUS_H: f32 = 28.0;
pub const SIDEBAR_W: f32 = 220.0;
pub const PREVIEW_W: f32 = 320.0;
pub const HEADER_H: f32 = 32.0;
pub const ROW_H: f32 = 44.0;
pub const SCROLLBAR_W: f32 = 10.0;
pub const SIDEBAR_ROW_H: f32 = 34.0;
pub const GRID_CELL_W: f32 = 116.0;
pub const GRID_CELL_H: f32 = 140.0;
pub const GRID_GAP: f32 = 12.0;
pub const GRID_THUMB: f32 = 96.0;
pub const LIST_ICON: f32 = 24.0;
pub const DRIVE_CARD_W: f32 = 300.0;
pub const DRIVE_CARD_H: f32 = 84.0;

pub const GLYPH_BACK: &str = "\u{E72B}";
pub const GLYPH_FORWARD: &str = "\u{E72A}";
pub const GLYPH_UP: &str = "\u{E74A}";
pub const GLYPH_SEARCH: &str = "\u{E721}";
pub const GLYPH_NEW_FOLDER: &str = "\u{E8F4}";
pub const GLYPH_LIST: &str = "\u{E8FD}";
pub const GLYPH_GRID: &str = "\u{F0E2}";
pub const GLYPH_SORT: &str = "\u{E8CB}";
pub const GLYPH_PREVIEW: &str = "\u{E8A1}";
pub const GLYPH_FOLDER: &str = "\u{E8B7}";
pub const GLYPH_FILE: &str = "\u{E7C3}";
pub const GLYPH_ADD: &str = "\u{E710}";
pub const GLYPH_CLOSE: &str = "\u{E711}";
pub const GLYPH_HOME: &str = "\u{E80F}";
pub const GLYPH_DESKTOP: &str = "\u{E7F4}";
pub const GLYPH_DOWNLOADS: &str = "\u{E896}";
pub const GLYPH_DOCUMENTS: &str = "\u{E8A5}";
pub const GLYPH_PICTURES: &str = "\u{EB9F}";
pub const GLYPH_SCREENSHOTS: &str = "\u{E722}";
pub const GLYPH_PIN: &str = "\u{E718}";
pub const GLYPH_PC: &str = "\u{E7F8}";
pub const GLYPH_RECYCLE: &str = "\u{E74D}";

/// Click / hover targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hit {
    Tab(usize),
    CloseTab(usize),
    NewTab,
    Back,
    Forward,
    Up,
    Crumb(usize),
    CrumbOverflow,
    PathBar,
    SearchBox,
    NewFolder,
    ToggleView,
    SortMenu,
    TogglePreview,
    Sidebar(usize),
    Row(usize),
    ListBackground,
    SortColumn(SortBy),
    Drive(usize),
    PreviewPane,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Layer {
    /// Window coordinates.
    Fixed,
    /// List content coordinates (window y + scroll).
    Scrolled,
}

/// One diffable element of the frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region {
    pub key: u64,
    pub layer: Layer,
    /// Bounds in the layer's coordinates.
    pub bounds: Rect,
    pub sig: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SidebarItem {
    pub label: String,
    pub glyph: &'static str,
    pub target: Location,
    /// Group index; a gap separates groups.
    pub group: u8,
}

/// Window layout in DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub size: (f32, f32),
    pub caption: Rect,
    pub toolbar: Rect,
    pub sidebar: Rect,
    pub main: Rect,
    /// Column header (List view only; zero height otherwise).
    pub header: Rect,
    /// Scroll viewport of the rows / cells.
    pub view: Rect,
    pub scrollbar: Rect,
    pub preview: Option<Rect>,
    pub status: Rect,
    /// Tab strip area inside the caption.
    pub tabs: Rect,
}

impl Layout {
    pub fn new(size: (f32, f32), ui_scale: f32, preview: bool, header: bool) -> Self {
        let k = if ui_scale.is_finite() { ui_scale.clamp(0.85, 1.35) } else { 1.0 };
        let (w, h) = (size.0.max(1.0), size.1.max(1.0));
        let cap = CAPTION_H * k;
        let bar = TOOLBAR_H * k;
        let status_h = STATUS_H * k;
        let side_w = (SIDEBAR_W * k).min(w * 0.3);
        let prev_w = if preview { (PREVIEW_W * k).min((w - side_w) * 0.45) } else { 0.0 };
        let body_y = cap + bar;
        let body_h = (h - body_y - status_h).max(0.0);
        let main = Rect::new(side_w, body_y, (w - side_w - prev_w).max(0.0), body_h);
        let header_h = if header { HEADER_H * k } else { 0.0 };
        let header = Rect::new(main.x, main.y, main.w, header_h.min(main.h));
        let sb = SCROLLBAR_W * k;
        let view = Rect::new(main.x, main.y + header.h, (main.w - sb).max(0.0), (main.h - header.h).max(0.0));
        let buttons = chrome::BUTTON_DIP * 3.0;
        Self {
            size: (w, h),
            caption: Rect::new(0.0, 0.0, w, cap),
            toolbar: Rect::new(0.0, cap, w, bar),
            sidebar: Rect::new(0.0, body_y, side_w, body_h),
            main,
            header,
            view,
            scrollbar: Rect::new(view.right(), view.y, sb, view.h),
            preview: preview.then(|| Rect::new(main.right(), body_y, prev_w, body_h)),
            status: Rect::new(0.0, h - status_h, w, status_h),
            tabs: Rect::new(8.0 * k, 4.0 * k, (w - buttons - 16.0 * k).max(0.0), cap - 4.0 * k),
        }
    }
}

/// Preview pane content.
#[derive(Debug, Clone, Default)]
pub struct PreviewView<'a> {
    pub preview: Option<&'a Preview>,
    pub thumb: Option<Thumb>,
    pub loading: bool,
}

/// Everything one frame needs.
pub struct View<'a> {
    pub size: (f32, f32),
    pub tokens: &'a DesignTokens,
    pub mouse: Option<(f32, f32)>,
    pub chrome: &'a ChromeState,
    pub active_window: bool,
    pub tabs: &'a [String],
    pub active_tab: usize,
    pub tab: &'a Tab,
    pub folder: &'a FolderData,
    pub drives: &'a [DriveInfo],
    pub sidebar: &'a [SidebarItem],
    /// Path field contents while the breadcrumb is being edited (Ctrl+L).
    pub path_edit: Option<&'a TextInput>,
    pub search: &'a TextInput,
    pub search_focused: bool,
    /// Inline rename of a visible row.
    pub rename: Option<(usize, &'a TextInput)>,
    pub caret_on: bool,
    pub preview: Option<PreviewView<'a>>,
    pub status: &'a str,
    /// Drop target under a drag (highlighted).
    pub drop_hover: Option<Hit>,
    /// Rows being cut (drawn faded).
    pub cut: &'a [std::path::PathBuf],
    pub measure: &'a dyn Fn(&str, FontRole) -> f32,
    /// Cached thumbnail / icon of an entry at `px` device pixels (queues a request on a miss).
    pub thumb: &'a dyn Fn(&Entry, u32) -> Option<Thumb>,
    /// Device pixels per DIP.
    pub scale: f32,
}

/// One built frame.
pub struct Scene {
    pub cmds: Vec<Cmd>,
    pub hits: Vec<(Rect, Hit)>,
    pub regions: Vec<Region>,
    pub layout: Layout,
    /// Breadcrumb segments (label, location) in draw order.
    pub crumbs: Vec<(String, Location)>,
    /// Rects of breadcrumb segments (drop zones), by segment index.
    pub crumb_rects: Vec<(usize, Rect)>,
    pub content_height: f32,
    pub grid_columns: usize,
}

fn key_of<T: Hash>(v: &T) -> u64 {
    aether_ui::dirty::signature(v)
}

/// Hashes `cmds` with coordinates relative to `(ox, oy)`.
pub fn signature_of(cmds: &[Cmd], ox: f32, oy: f32) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let f = |h: &mut std::hash::DefaultHasher, v: f32| v.to_bits().hash(h);
    let r = |h: &mut std::hash::DefaultHasher, r: &Rect| {
        f(h, r.x - ox);
        f(h, r.y - oy);
        f(h, r.w);
        f(h, r.h);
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
                color.hash(&mut h);
                f(&mut h, *width);
            }
            Cmd::GradRect { rect, radius, c0, c1, vertical } | Cmd::GradRectLive { rect, radius, c0, c1, vertical } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                (c0, c1, vertical).hash(&mut h);
            }
            Cmd::GradStrokeRect { rect, radius, width, angle_deg, stops, live } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                f(&mut h, *width);
                f(&mut h, *angle_deg);
                for (t, c) in stops {
                    f(&mut h, *t);
                    c.hash(&mut h);
                }
                live.hash(&mut h);
            }
            Cmd::Line { a, b, color, width } => {
                f(&mut h, a.0 - ox);
                f(&mut h, a.1 - oy);
                f(&mut h, b.0 - ox);
                f(&mut h, b.1 - oy);
                color.hash(&mut h);
                f(&mut h, *width);
            }
            Cmd::Text { rect, text, role, color, align } | Cmd::TextWrap { rect, text, role, color, align } => {
                r(&mut h, rect);
                text.hash(&mut h);
                (role, color, align).hash(&mut h);
            }
            Cmd::Spark { points, color, fill, base_y } => {
                for p in points {
                    f(&mut h, p.0 - ox);
                    f(&mut h, p.1 - oy);
                }
                (color, fill).hash(&mut h);
                f(&mut h, *base_y - oy);
            }
            Cmd::Bitmap { rect, bitmap } => {
                r(&mut h, rect);
                (bitmap.key, bitmap.width, bitmap.height).hash(&mut h);
            }
            Cmd::BitmapRounded { rect, radius, bitmap } | Cmd::BitmapCover { rect, radius, bitmap } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                (bitmap.key, bitmap.width, bitmap.height).hash(&mut h);
            }
            Cmd::BitmapLive { rect, src, slot, gen, .. } => {
                r(&mut h, rect);
                if let Some(s) = src {
                    r(&mut h, s);
                }
                (slot, gen).hash(&mut h);
            }
            Cmd::PushClip(rect) => r(&mut h, rect),
            Cmd::PushTransform { cx, cy, scale, dx, dy } => {
                for v in [*cx - ox, *cy - oy, *scale, *dx, *dy] {
                    f(&mut h, v);
                }
            }
            Cmd::PopClip | Cmd::PopTransform => {}
        }
    }
    h.finish()
}

struct Builder<'a> {
    c: Canvas<Hit>,
    regions: Vec<Region>,
    scroll: f32,
    v: &'a View<'a>,
    k: f32,
}

impl Builder<'_> {
    /// Records the commands `f` draws as one region.
    fn region(&mut self, key: u64, layer: Layer, bounds: Rect, f: impl FnOnce(&mut Self)) {
        let start = self.c.cmds.len();
        f(self);
        let sig = signature_of(&self.c.cmds[start..], bounds.x, bounds.y);
        let stored = match layer {
            Layer::Fixed => bounds,
            Layer::Scrolled => Rect::new(bounds.x, bounds.y + self.scroll, bounds.w, bounds.h),
        };
        self.regions.push(Region { key, layer, bounds: stored, sig });
    }

    fn u(&self, v: f32) -> f32 {
        v * self.k
    }

    fn pal(&self) -> ThemePalette {
        self.c.pal
    }

    /// Quiet icon button (control radius 8, hover fill only).
    fn icon_button(&mut self, r: Rect, glyph: &str, hit: Hit, enabled: bool, active: bool) {
        let p = self.pal();
        if enabled {
            self.c.hit(r, hit);
        }
        let hovered = enabled && self.c.hovered(&r);
        if active || hovered {
            let fill = if active { p.pill_bg } else { p.pill_hover };
            self.c.fill(r, self.u(8.0), fill);
        }
        let ink = if !enabled {
            ThemePalette::with_alpha(p.muted, 0x70)
        } else if active {
            p.accent
        } else {
            p.text
        };
        let g = self.c.tokens.body_size;
        self.c.text(Rect::new(r.x, r.y + (r.h - g) * 0.5, r.w, g + 2.0), glyph, FontRole::Icon, ink, Align::Center);
    }
}

/// The bitmap key of a thumbnail.
fn thumb_key(e: &Entry, px: u32) -> u64 {
    key_of(&(e.path.as_os_str(), e.mtime_100ns, e.size_bytes, px))
}

fn bitmap_of(t: &Thumb, key: u64) -> BitmapData {
    BitmapData { key, width: t.width, height: t.height, bgra: t.bgra.clone() }
}

/// Fits `w × h` into `r` (centred, aspect kept, never upscaled past 2x).
fn fit(r: Rect, w: u32, h: u32, scale: f32) -> Rect {
    let (w, h) = (w.max(1) as f32 / scale.max(1.0), h.max(1) as f32 / scale.max(1.0));
    let k = (r.w / w).min(r.h / h).min(2.0);
    let (fw, fh) = (w * k, h * k);
    Rect::new(r.x + (r.w - fw) * 0.5, r.y + (r.h - fh) * 0.5, fw, fh)
}

/// Builds the whole frame.
pub fn build(v: &View<'_>) -> Scene {
    let list_mode = v.tab.view == ViewMode::List && !matches!(v.tab.location(), Location::Drives);
    let layout = Layout::new(v.size, v.tokens.ui_scale, v.preview.is_some(), list_mode);
    let mut b = Builder { c: Canvas::new(v.tokens.clone(), v.mouse), regions: Vec::new(), scroll: v.tab.scroll, v, k: v.tokens.ui_scale.clamp(0.85, 1.35) };
    let p = b.pal();

    // Window background (level 0) as one region.
    b.region(key_of(&"bg"), Layer::Fixed, Rect::new(0.0, 0.0, layout.size.0, layout.size.1), |b| {
        b.c.fill(Rect::new(0.0, 0.0, layout.size.0, layout.size.1), 0.0, p.panel_bg);
    });

    titlebar(&mut b, &layout);
    let (crumbs, crumb_rects) = toolbar(&mut b, &layout);
    sidebar(&mut b, &layout);
    let (content_height, grid_columns) = match v.tab.location() {
        Location::Drives => drives(&mut b, &layout),
        _ if list_mode => list(&mut b, &layout),
        _ => grid(&mut b, &layout),
    };
    scrollbar(&mut b, &layout, content_height);
    if let (Some(r), Some(pv)) = (layout.preview, v.preview.as_ref()) {
        preview_pane(&mut b, r, pv);
    }
    status_bar(&mut b, &layout);

    Scene { cmds: b.c.cmds, hits: b.c.hits, regions: b.regions, layout, crumbs, crumb_rects, content_height, grid_columns }
}

fn titlebar(b: &mut Builder<'_>, l: &Layout) {
    let v = b.v;
    let p = b.pal();
    let n = v.tabs.len().max(1);
    let add_w = b.u(32.0);
    let gap = b.u(4.0);
    let avail = (l.tabs.w - add_w - gap).max(0.0);
    let tab_w = ((avail - gap * (n as f32 - 1.0)) / n as f32).clamp(b.u(48.0), b.u(220.0));
    let th = l.tabs.h - b.u(4.0);
    for (i, title) in v.tabs.iter().enumerate() {
        let r = Rect::new(l.tabs.x + i as f32 * (tab_w + gap), l.tabs.y, tab_w, th);
        if r.right() > l.tabs.right() - add_w {
            break;
        }
        b.region(key_of(&("tab", i)), Layer::Fixed, r, |b| {
            let active = i == v.active_tab;
            b.c.hit(r, Hit::Tab(i));
            let hovered = b.c.hovered(&r);
            if active {
                b.c.fill(r, b.u(8.0), p.pill_bg);
            } else if hovered {
                b.c.fill(r, b.u(8.0), p.pill_hover);
            }
            let close = Rect::new(r.right() - b.u(28.0), r.y + (r.h - b.u(22.0)) * 0.5, b.u(22.0), b.u(22.0));
            let show_close = active || hovered;
            let text_r = Rect::new(r.x + b.u(12.0), r.y, (r.w - b.u(12.0) - if show_close { b.u(30.0) } else { b.u(8.0) }).max(0.0), r.h);
            let (role, ink) = if active { (FontRole::BodyBold, p.text) } else { (FontRole::Body, p.muted) };
            b.c.text(text_r, title.as_str(), role, ink, Align::Left);
            if show_close {
                b.c.hit(close, Hit::CloseTab(i));
                if b.c.hovered(&close) {
                    b.c.fill(close, b.u(6.0), p.pill_hover);
                }
                let s = b.c.tokens.small_size;
                b.c.text(Rect::new(close.x, close.y + (close.h - s) * 0.5, close.w, s + 2.0), GLYPH_CLOSE, FontRole::Icon, p.muted, Align::Center);
            }
        });
    }
    let shown = v.tabs.len().min(((l.tabs.w - add_w) / (tab_w + gap)).floor().max(0.0) as usize);
    let add = Rect::new(l.tabs.x + shown as f32 * (tab_w + gap), l.tabs.y + (th - b.u(28.0)) * 0.5, add_w, b.u(28.0));
    b.region(key_of(&"newtab"), Layer::Fixed, add, |b| b.icon_button(add, GLYPH_ADD, Hit::NewTab, true, false));
    let bw = chrome::BUTTON_DIP * 3.0;
    let cap = Rect::new(l.size.0 - bw, 0.0, bw, l.caption.h);
    b.region(key_of(&"caption"), Layer::Fixed, cap, |b| {
        chrome::draw_caption(&mut b.c, l.size.0, v.chrome, v.active_window);
    });
}

fn toolbar(b: &mut Builder<'_>, l: &Layout) -> (Vec<(String, Location)>, Vec<(usize, Rect)>) {
    let v = b.v;
    let p = b.pal();
    let t = l.toolbar;
    let bh = b.u(32.0);
    let y = t.y + (t.h - bh) * 0.5;
    let mut x = t.x + b.u(8.0);
    for (glyph, hit, enabled) in [
        (GLYPH_BACK, Hit::Back, v.tab.can_back()),
        (GLYPH_FORWARD, Hit::Forward, v.tab.can_forward()),
        (GLYPH_UP, Hit::Up, v.tab.location().parent().is_some()),
    ] {
        let r = Rect::new(x, y, bh, bh);
        b.region(key_of(&("nav", glyph)), Layer::Fixed, r, |b| b.icon_button(r, glyph, hit, enabled, false));
        x += bh + b.u(4.0);
    }
    // Right-hand buttons.
    let right_buttons = [
        (GLYPH_NEW_FOLDER, Hit::NewFolder, matches!(v.tab.location(), Location::Folder(_)), false),
        (if v.tab.view == ViewMode::List { GLYPH_GRID } else { GLYPH_LIST }, Hit::ToggleView, !matches!(v.tab.location(), Location::Drives), false),
        (GLYPH_SORT, Hit::SortMenu, !matches!(v.tab.location(), Location::Drives), false),
        (GLYPH_PREVIEW, Hit::TogglePreview, true, v.preview.is_some()),
    ];
    let mut rx = t.right() - b.u(8.0);
    for (glyph, hit, enabled, active) in right_buttons.iter().rev() {
        rx -= bh;
        let r = Rect::new(rx, y, bh, bh);
        b.region(key_of(&("tool", *glyph)), Layer::Fixed, r, |b| b.icon_button(r, glyph, *hit, *enabled, *active));
        rx -= b.u(4.0);
    }
    // Search field.
    let search_w = b.u(240.0).min((rx - x) * 0.4).max(0.0);
    let sr = Rect::new(rx - b.u(8.0) - search_w, y, search_w, bh);
    let placeholder = match v.tab.location() {
        Location::Search { root, .. } | Location::Folder(root) => format!("Search {}", crate::model::display_name(root)),
        _ => "Filter".to_string(),
    };
    b.region(key_of(&"search"), Layer::Fixed, sr, |b| {
        let measure = |s: &str| (v.measure)(s, FontRole::Body);
        let w = TextInputWidget {
            text: v.search.text(),
            placeholder: &placeholder,
            icon: Some(GLYPH_SEARCH),
            role: FontRole::Body,
            focused: v.search_focused,
            caret_visible: v.caret_on,
            caret: v.search.cursor(),
            selection: v.search.selection(),
            scroll_x: 0.0,
        };
        w.draw(&mut b.c, sr, Some(Hit::SearchBox), measure);
    });
    // Breadcrumb / path field between the nav buttons and the search field.
    let pr = Rect::new(x + b.u(4.0), y, (sr.x - b.u(8.0) - x - b.u(4.0)).max(0.0), bh);
    let mut crumbs: Vec<(String, Location)> = Vec::new();
    let mut crumb_rects = Vec::new();
    match v.tab.location() {
        Location::Folder(path) | Location::Search { root: path, .. } => {
            crumbs = crate::model::crumbs(path).into_iter().map(|(n, p)| (n, Location::Folder(p))).collect();
        }
        Location::Drives => crumbs.push(("This PC".into(), Location::Drives)),
        Location::RecycleBin => crumbs.push(("Recycle Bin".into(), Location::RecycleBin)),
    }
    if let Location::Search { query, .. } = v.tab.location() {
        crumbs.push((format!("Results for \u{201C}{query}\u{201D}"), v.tab.location().clone()));
    }
    b.region(key_of(&"path"), Layer::Fixed, pr, |b| {
        if let Some(edit) = v.path_edit {
            let measure = |s: &str| (v.measure)(s, FontRole::Body);
            let w = TextInputWidget {
                text: edit.text(),
                placeholder: "Type a path",
                icon: None,
                role: FontRole::Body,
                focused: true,
                caret_visible: v.caret_on,
                caret: edit.cursor(),
                selection: edit.selection(),
                scroll_x: 0.0,
            };
            w.draw(&mut b.c, pr, Some(Hit::PathBar), measure);
        } else {
            b.c.hit(pr, Hit::PathBar);
            let drop = v.drop_hover == Some(Hit::PathBar);
            b.c.fill(pr, b.c.tokens.pill_radius, if drop { mix(p.pill_bg, p.accent, 0.25) } else { p.pill_bg });
            let labels: Vec<&str> = crumbs.iter().map(|(s, _)| s.as_str()).collect();
            let inner = pr.inset(b.u(4.0), 0.0);
            let measure = |s: &str| (v.measure)(s, FontRole::Body);
            let k = b.k;
            let parts = Breadcrumb::new(&labels).draw(&mut b.c, inner, measure, |i| if i == usize::MAX { Hit::CrumbOverflow } else { Hit::Crumb(i) });
            for (i, hit) in parts {
                if i != usize::MAX {
                    if v.drop_hover == Some(Hit::Crumb(i)) {
                        b.c.stroke(hit.rect.inset(0.0, k * 4.0), k * 8.0, p.accent, 1.0);
                    }
                    crumb_rects.push((i, hit.rect));
                }
            }
        }
    });
    (crumbs, crumb_rects)
}

fn sidebar(b: &mut Builder<'_>, l: &Layout) {
    let v = b.v;
    let p = b.pal();
    let s = l.sidebar;
    let mut y = s.y + b.u(8.0);
    let mut last_group = None;
    let current = v.tab.location();
    b.c.begin_clip(s);
    for (i, item) in v.sidebar.iter().enumerate() {
        if last_group.is_some_and(|g| g != item.group) {
            y += b.u(12.0);
        }
        last_group = Some(item.group);
        let r = Rect::new(s.x + b.u(8.0), y, s.w - b.u(16.0), b.u(SIDEBAR_ROW_H));
        y += r.h + b.u(2.0);
        if r.bottom() > s.bottom() {
            break;
        }
        b.region(key_of(&("side", i)), Layer::Fixed, r, |b| {
            b.c.hit(r, Hit::Sidebar(i));
            let selected = *current == item.target;
            let hovered = b.c.hovered(&r);
            let drop = v.drop_hover == Some(Hit::Sidebar(i));
            if selected {
                b.c.fill(r, b.u(8.0), p.pill_bg);
            } else if hovered || drop {
                b.c.fill(r, b.u(8.0), p.pill_hover);
            }
            if drop {
                b.c.stroke(r, b.u(8.0), p.accent, 1.0);
            }
            let g = b.c.tokens.body_size;
            b.c.text(Rect::new(r.x + b.u(8.0), r.y + (r.h - g) * 0.5, b.u(22.0), g + 2.0), item.glyph, FontRole::Icon, if selected { p.accent } else { p.muted }, Align::Center);
            let role = if selected { FontRole::BodyBold } else { FontRole::Body };
            b.c.text(Rect::new(r.x + b.u(38.0), r.y, r.w - b.u(42.0), r.h), item.label.as_str(), role, p.text, Align::Left);
        });
    }
    b.c.end_clip();
}

fn empty_state(b: &mut Builder<'_>, l: &Layout, title: &str, detail: &str) {
    let p = b.pal();
    let r = Rect::new(l.view.x, l.view.y + b.u(48.0), l.view.w, b.u(72.0));
    b.region(key_of(&"empty"), Layer::Scrolled, r, |b| {
        b.c.text(Rect::new(r.x, r.y, r.w, b.u(28.0)), title, FontRole::BodyBold, p.text, Align::Center);
        if !detail.is_empty() {
            b.c.text(Rect::new(r.x + b.u(24.0), r.y + b.u(30.0), (r.w - b.u(48.0)).max(0.0), b.u(36.0)), detail, FontRole::Small, p.muted, Align::Center);
        }
    });
}

/// Empty / loading / error text for the current rows, if any.
fn empty_text(v: &View<'_>) -> Option<(String, String)> {
    if !v.folder.is_empty() {
        return None;
    }
    Some(match (&v.folder.state, v.tab.location()) {
        (LoadState::Loading, Location::Search { .. }) => ("Searching\u{2026}".into(), String::new()),
        (LoadState::Loading, _) => ("Loading\u{2026}".into(), String::new()),
        (LoadState::Error(e), _) => ("Can\u{2019}t open this folder".into(), e.clone()),
        (_, _) if !v.folder.filter.is_empty() => ("No matches".into(), format!("Nothing here is named like \u{201C}{}\u{201D}", v.folder.filter)),
        (_, Location::Search { query, .. }) => ("No results".into(), format!("Nothing matched \u{201C}{query}\u{201D}")),
        (_, Location::RecycleBin) => ("The Recycle Bin is empty".into(), String::new()),
        _ => ("This folder is empty".into(), "Drop files here or create a folder".into()),
    })
}

fn row_ink(v: &View<'_>, e: &Entry, p: &ThemePalette) -> u32 {
    if v.cut.iter().any(|c| crate::session::same_path(c, &e.path)) || e.is_hidden {
        ThemePalette::with_alpha(p.text, 0x90)
    } else {
        p.text
    }
}

fn list(b: &mut Builder<'_>, l: &Layout) -> (f32, usize) {
    let v = b.v;
    let p = b.pal();
    let row_h = b.u(ROW_H);
    // Column header.
    let date_w = b.u(150.0);
    let size_w = b.u(96.0);
    let cols_visible = l.view.w > b.u(520.0);
    let h = l.header;
    b.region(key_of(&"header"), Layer::Fixed, h, |b| {
        let cols: [(&str, SortBy, Rect); 3] = [
            ("Name", SortBy::Name, Rect::new(h.x + b.u(16.0), h.y, (h.w - date_w - size_w - b.u(40.0)).max(0.0), h.h)),
            ("Date modified", SortBy::Modified, Rect::new(h.right() - SCROLLBAR_W * b.k - size_w - date_w - b.u(12.0), h.y, date_w, h.h)),
            ("Size", SortBy::Size, Rect::new(h.right() - SCROLLBAR_W * b.k - size_w - b.u(12.0), h.y, size_w, h.h)),
        ];
        for (i, (label, by, r)) in cols.into_iter().enumerate() {
            if i > 0 && !cols_visible {
                continue;
            }
            b.c.hit(r, Hit::SortColumn(by));
            let hovered = b.c.hovered(&r);
            let on = v.tab.sort.by == by;
            let arrow = if on { if v.tab.sort.descending { " \u{2193}" } else { " \u{2191}" } } else { "" };
            let align = if i == 2 { Align::Right } else { Align::Left };
            let ink = if hovered || on { p.text } else { p.muted };
            b.c.text(r, format!("{label}{arrow}"), FontRole::Small, ink, align);
        }
        let sep = b.c.tokens.palette.border;
        b.c.fill(Rect::new(h.x + b.u(16.0), h.bottom() - 1.0, (h.w - b.u(32.0)).max(0.0), 1.0), 0.0, ThemePalette::with_alpha(sep, 0x80));
    });
    let vl = VirtualList::new(v.folder.len(), row_h);
    let content = vl.content_height();
    if let Some((t, d)) = empty_text(v) {
        b.c.hit(l.view, Hit::ListBackground);
        empty_state(b, l, &t, &d);
        return (content, 1);
    }
    b.c.hit(l.view, Hit::ListBackground);
    let icon_px = (b.u(LIST_ICON) * v.scale).round() as u32;
    b.c.begin_clip(l.view);
    for i in vl.visible_range(v.tab.scroll, l.view.h) {
        let r = vl.row_rect(l.view, v.tab.scroll, i);
        let Some(e) = v.folder.row(i) else { continue };
        b.region(key_of(&("row", i)), Layer::Scrolled, r, |b| {
            b.c.hit(r, Hit::Row(i));
            let pill = r.inset(b.u(8.0), b.u(2.0));
            let selected = v.tab.selection.contains(&i);
            let hovered = b.c.hovered(&r);
            let drop = v.drop_hover == Some(Hit::Row(i));
            if selected {
                b.c.fill(pill, b.u(8.0), ThemePalette::with_alpha(p.accent, 0x40));
            } else if hovered || drop {
                b.c.fill(pill, b.u(8.0), p.pill_hover);
            }
            if drop {
                b.c.stroke(pill, b.u(8.0), p.accent, 1.0);
            }
            if v.tab.focus == Some(i) && !selected && v.tab.selection.is_empty() {
                b.c.stroke(pill, b.u(8.0), ThemePalette::with_alpha(p.muted, 0x60), 1.0);
            }
            let ir = Rect::new(r.x + b.u(18.0), r.y + (r.h - b.u(LIST_ICON)) * 0.5, b.u(LIST_ICON), b.u(LIST_ICON));
            match (v.thumb)(e, icon_px) {
                Some(t) => {
                    let fr = fit(ir, t.width, t.height, v.scale);
                    b.c.bitmap_rounded(fr, if t.is_icon { 0.0 } else { b.u(3.0) }, bitmap_of(&t, thumb_key(e, icon_px)));
                }
                None => {
                    let g = if e.is_dir { GLYPH_FOLDER } else { GLYPH_FILE };
                    b.c.text(ir, g, FontRole::Icon, if e.is_dir { p.accent } else { p.muted }, Align::Center);
                }
            }
            let name_x = ir.right() + b.u(12.0);
            let right_cols = if cols_visible { date_w + size_w + b.u(28.0) } else { b.u(8.0) };
            let name_r = Rect::new(name_x, r.y, (r.right() - right_cols - name_x).max(0.0), r.h);
            if let Some((ri, input)) = v.rename.filter(|(ri, _)| *ri == i) {
                let _ = ri;
                let field = Rect::new(name_r.x - b.u(6.0), r.y + b.u(6.0), name_r.w + b.u(6.0), r.h - b.u(12.0));
                let w = TextInputWidget {
                    text: input.text(),
                    placeholder: "Name",
                    icon: None,
                    role: FontRole::Body,
                    focused: true,
                    caret_visible: v.caret_on,
                    caret: input.cursor(),
                    selection: input.selection(),
                    scroll_x: 0.0,
                };
                w.draw(&mut b.c, field, Some(Hit::Row(i)), |s| (v.measure)(s, FontRole::Body));
            } else {
                let role = if selected { FontRole::BodyBold } else { FontRole::Body };
                b.c.text(name_r, e.name.as_str(), role, row_ink(v, e, &p), Align::Left);
            }
            if cols_visible {
                let dr = Rect::new(r.right() - size_w - date_w - b.u(12.0), r.y, date_w, r.h);
                b.c.text(dr, format_filetime(e.mtime_100ns), FontRole::Small, p.muted, Align::Left);
                if !e.is_dir {
                    let sr = Rect::new(r.right() - size_w - b.u(12.0), r.y, size_w, r.h);
                    b.c.text(sr, format_size(e.size_bytes), FontRole::Small, p.muted, Align::Right);
                }
            }
        });
    }
    b.c.end_clip();
    (content, 1)
}

fn grid(b: &mut Builder<'_>, l: &Layout) -> (f32, usize) {
    let v = b.v;
    let p = b.pal();
    let g = VirtualGrid::new(v.folder.len(), b.u(GRID_CELL_W), b.u(GRID_CELL_H), b.u(GRID_GAP));
    let content = g.content_height(l.view.w);
    let cols = g.columns(l.view.w);
    b.c.hit(l.view, Hit::ListBackground);
    if let Some((t, d)) = empty_text(v) {
        empty_state(b, l, &t, &d);
        return (content, cols);
    }
    let thumb_px = (b.u(GRID_THUMB) * v.scale).round() as u32;
    b.c.begin_clip(l.view);
    for i in g.visible_range(l.view, v.tab.scroll) {
        let r = g.cell_rect(l.view, v.tab.scroll, i);
        let Some(e) = v.folder.row(i) else { continue };
        b.region(key_of(&("cell", i)), Layer::Scrolled, r, |b| {
            b.c.hit(r, Hit::Row(i));
            let selected = v.tab.selection.contains(&i);
            let hovered = b.c.hovered(&r);
            let drop = v.drop_hover == Some(Hit::Row(i));
            if selected {
                b.c.fill(r, b.u(12.0), ThemePalette::with_alpha(p.accent, 0x40));
            } else if hovered || drop {
                b.c.fill(r, b.u(12.0), p.pill_hover);
            }
            if drop {
                b.c.stroke(r, b.u(12.0), p.accent, 1.0);
            }
            let tr = Rect::new(r.x + (r.w - b.u(GRID_THUMB)) * 0.5, r.y + b.u(8.0), b.u(GRID_THUMB), b.u(GRID_THUMB));
            match (v.thumb)(e, thumb_px) {
                Some(t) => {
                    let fr = fit(tr, t.width, t.height, v.scale);
                    b.c.bitmap_rounded(fr, if t.is_icon { 0.0 } else { b.u(8.0) }, bitmap_of(&t, thumb_key(e, thumb_px)));
                }
                None => {
                    let gl = if e.is_dir { GLYPH_FOLDER } else { GLYPH_FILE };
                    let gs = b.u(40.0);
                    b.c.text(Rect::new(tr.x, tr.y + (tr.h - gs) * 0.5, tr.w, gs), gl, FontRole::Icon, if e.is_dir { p.accent } else { p.muted }, Align::Center);
                }
            }
            let nr = Rect::new(r.x + b.u(6.0), tr.bottom() + b.u(4.0), r.w - b.u(12.0), r.bottom() - tr.bottom() - b.u(6.0));
            if let Some((_, input)) = v.rename.filter(|(ri, _)| *ri == i) {
                let w = TextInputWidget {
                    text: input.text(),
                    placeholder: "Name",
                    icon: None,
                    role: FontRole::Small,
                    focused: true,
                    caret_visible: v.caret_on,
                    caret: input.cursor(),
                    selection: input.selection(),
                    scroll_x: 0.0,
                };
                let field = Rect::new(nr.x, nr.y, nr.w, b.u(26.0));
                w.draw(&mut b.c, field, Some(Hit::Row(i)), |s| (v.measure)(s, FontRole::Small));
            } else {
                b.c.text(nr, e.name.as_str(), FontRole::Small, row_ink(v, e, &p), Align::Center);
            }
        });
    }
    b.c.end_clip();
    (content, cols)
}

fn drives(b: &mut Builder<'_>, l: &Layout) -> (f32, usize) {
    let v = b.v;
    let p = b.pal();
    let g = VirtualGrid::new(v.drives.len(), b.u(DRIVE_CARD_W), b.u(DRIVE_CARD_H), b.u(GRID_GAP));
    b.c.hit(l.view, Hit::ListBackground);
    if v.drives.is_empty() {
        empty_state(b, l, "No drives", "");
        return (0.0, 1);
    }
    b.c.begin_clip(l.view);
    for i in g.visible_range(l.view, v.tab.scroll) {
        let r = g.cell_rect(l.view, v.tab.scroll, i);
        let d = &v.drives[i];
        b.region(key_of(&("drive", i)), Layer::Scrolled, r, |b| {
            b.c.hit(r, Hit::Drive(i));
            let hovered = b.c.hovered(&r);
            let selected = v.tab.selection.contains(&i);
            let fill = if selected { ThemePalette::with_alpha(p.accent, 0x40) } else if hovered { p.pill_hover } else { p.pill_bg };
            b.c.fill(r, b.u(12.0), fill);
            let gs = b.u(28.0);
            b.c.text(Rect::new(r.x + b.u(14.0), r.y + b.u(14.0), gs, gs), d.kind.glyph(), FontRole::Icon, p.accent, Align::Center);
            let tx = r.x + b.u(54.0);
            let tw = (r.right() - tx - b.u(14.0)).max(0.0);
            b.c.text(Rect::new(tx, r.y + b.u(10.0), tw, b.u(22.0)), d.title(), FontRole::BodyBold, p.text, Align::Left);
            if d.ready && d.total > 0 {
                let bar = Rect::new(tx, r.y + b.u(38.0), tw, b.u(6.0));
                let color = if d.low_space() { p.crit } else { p.accent };
                b.c.progress(bar, d.used_pct(), color);
                b.c.text(Rect::new(tx, r.y + b.u(50.0), tw, b.u(20.0)), d.capacity_text(), FontRole::Small, p.muted, Align::Left);
            } else {
                b.c.text(Rect::new(tx, r.y + b.u(38.0), tw, b.u(20.0)), "Not ready", FontRole::Small, p.muted, Align::Left);
            }
        });
    }
    b.c.end_clip();
    (g.content_height(l.view.w), g.columns(l.view.w))
}

fn scrollbar(b: &mut Builder<'_>, l: &Layout, content: f32) {
    let v = b.v;
    let p = b.pal();
    let s = l.scrollbar;
    b.region(key_of(&"scrollbar"), Layer::Fixed, s, |b| {
        if content <= l.view.h + 0.5 || s.h <= 0.0 {
            return;
        }
        let frac = (l.view.h / content).clamp(0.05, 1.0);
        let th = (s.h * frac).max(b.u(24.0)).min(s.h);
        let max = (content - l.view.h).max(1.0);
        let ty = s.y + (s.h - th) * (v.tab.scroll / max).clamp(0.0, 1.0);
        let r = Rect::new(s.x + s.w * 0.5 - b.u(2.0), ty, b.u(4.0), th);
        b.c.fill(r, b.u(2.0), ThemePalette::with_alpha(p.muted, 0x70));
    });
}

fn meta_row(b: &mut Builder<'_>, x: f32, y: &mut f32, w: f32, label: &str, value: &str) {
    if value.is_empty() {
        return;
    }
    let p = b.pal();
    let lh = b.u(20.0);
    let lw = b.u(88.0).min(w * 0.4);
    b.c.text(Rect::new(x, *y, lw, lh), label, FontRole::Small, p.muted, Align::Left);
    b.c.text(Rect::new(x + lw, *y, (w - lw).max(0.0), lh), value, FontRole::Small, p.text, Align::Left);
    *y += lh + b.u(2.0);
}

fn preview_pane(b: &mut Builder<'_>, r: Rect, pv: &PreviewView<'_>) {
    let p = b.pal();
    b.region(key_of(&"preview"), Layer::Fixed, r, |b| {
        b.c.hit(r, Hit::PreviewPane);
        // Separator: 1 px, border @ 50 %.
        b.c.fill(Rect::new(r.x, r.y + b.u(8.0), 1.0, (r.h - b.u(16.0)).max(0.0)), 0.0, ThemePalette::with_alpha(p.border, 0x80));
        let x = r.x + b.u(16.0);
        let w = (r.w - b.u(32.0)).max(0.0);
        let mut y = r.y + b.u(16.0);
        let Some(pr) = pv.preview else {
            let msg = if pv.loading { "Loading preview\u{2026}" } else { "Select a file to preview it" };
            b.c.text(Rect::new(x, y + b.u(32.0), w, b.u(24.0)), msg, FontRole::Small, p.muted, Align::Center);
            return;
        };
        if let Some(t) = &pv.thumb {
            let box_h = w.min(b.u(240.0));
            let tr = fit(Rect::new(x, y, w, box_h), t.width, t.height, b.v.scale);
            b.c.bitmap_rounded(tr, if t.is_icon { 0.0 } else { b.u(8.0) }, BitmapData { key: key_of(&("preview", pr.path.as_os_str(), t.width)), width: t.width, height: t.height, bgra: t.bgra.clone() });
            y += box_h + b.u(12.0);
        } else if matches!(pr.kind, Kind::Folder | Kind::Other | Kind::Image | Kind::Video) {
            let gs = b.u(48.0);
            let g = if pr.kind == Kind::Folder { GLYPH_FOLDER } else { GLYPH_FILE };
            b.c.text(Rect::new(x, y, w, gs), g, FontRole::Icon, p.muted, Align::Center);
            y += gs + b.u(12.0);
        }
        b.c.text(Rect::new(x, y, w, b.u(24.0)), pr.name.as_str(), FontRole::BodyBold, p.text, Align::Left);
        y += b.u(28.0);
        let size = pr.size.map(format_size).unwrap_or_default();
        meta_row(b, x, &mut y, w, "Size", &size);
        if let Some(n) = pr.items {
            meta_row(b, x, &mut y, w, "Items", &n.to_string());
        }
        if let Some(vp) = pr.video {
            meta_row(b, x, &mut y, w, "Video", &vp.summary());
        }
        meta_row(b, x, &mut y, w, "Modified", &pr.modified);
        meta_row(b, x, &mut y, w, "Created", &pr.created);
        meta_row(b, x, &mut y, w, "Attributes", &pr.attributes);
        if !pr.lines.is_empty() {
            y += b.u(8.0);
            let code = Rect::new(x - b.u(4.0), y, w + b.u(8.0), (r.bottom() - y - b.u(12.0)).max(0.0));
            if code.h > b.u(24.0) {
                b.c.fill(code, b.u(8.0), p.pill_bg);
                let lh = (b.c.tokens.small_size * 1.45).max(12.0);
                let inner = code.inset(b.u(8.0), b.u(6.0));
                b.c.begin_clip(code);
                let mut ly = inner.y;
                for line in &pr.lines {
                    if ly + lh > inner.bottom() {
                        break;
                    }
                    if !line.is_empty() {
                        b.c.text(Rect::new(inner.x, ly, inner.w, lh), line.as_str(), FontRole::Mono, p.text, Align::Left);
                    }
                    ly += lh;
                }
                b.c.end_clip();
            }
        }
    });
}

fn status_bar(b: &mut Builder<'_>, l: &Layout) {
    let v = b.v;
    let p = b.pal();
    let s = l.status;
    b.region(key_of(&"status"), Layer::Fixed, s, |b| {
        let n = match v.tab.location() {
            Location::Drives => v.drives.len(),
            _ => v.folder.len(),
        };
        let mut left = if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        let sel = v.tab.selection.len();
        if sel > 0 && !matches!(v.tab.location(), Location::Drives) {
            let bytes = v.folder.size_of(v.tab.selection.iter().copied());
            left.push_str(&format!("  \u{B7}  {sel} selected"));
            if bytes > 0 {
                left.push_str(&format!(" ({})", format_size(bytes)));
            }
        }
        let half = (s.w * 0.5 - b.u(16.0)).max(0.0);
        b.c.text(Rect::new(s.x + b.u(16.0), s.y, half, s.h), left, FontRole::Small, p.muted, Align::Left);
        if !v.status.is_empty() {
            b.c.text(Rect::new(s.right() - b.u(16.0) - half, s.y, half, s.h), v.status, FontRole::Small, p.muted, Align::Right);
        }
    });
}

/// Sidebar items: known folders, pins, This PC and drives, Recycle Bin.
pub fn sidebar_items(known: &[(String, &'static str, std::path::PathBuf)], pins: &[std::path::PathBuf], drives: &[DriveInfo]) -> Vec<SidebarItem> {
    let mut out: Vec<SidebarItem> = known
        .iter()
        .filter(|(_, _, p)| p.is_dir())
        .map(|(label, glyph, p)| SidebarItem { label: label.clone(), glyph, target: Location::Folder(p.clone()), group: 0 })
        .collect();
    for p in pins {
        if out.iter().any(|i| i.target.folder().is_some_and(|f| crate::session::same_path(f, p))) {
            continue;
        }
        out.push(SidebarItem { label: crate::model::display_name(p), glyph: GLYPH_PIN, target: Location::Folder(p.clone()), group: 1 });
    }
    out.push(SidebarItem { label: "This PC".into(), glyph: GLYPH_PC, target: Location::Drives, group: 2 });
    for d in drives {
        out.push(SidebarItem { label: d.title(), glyph: d.kind.glyph(), target: Location::Folder(d.root.clone().into()), group: 2 });
    }
    out.push(SidebarItem { label: "Recycle Bin".into(), glyph: GLYPH_RECYCLE, target: Location::RecycleBin, group: 3 });
    out
}

/// Arc helper for cached thumbnails in tests.
pub fn solid_thumb(w: u32, h: u32, icon: bool) -> Thumb {
    Thumb { width: w, height: h, bgra: Arc::from(vec![0x80u8; (w * h * 4) as usize]), is_icon: icon }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drives::DriveKind;
    use aether_types::Config;
    use std::path::PathBuf;

    struct Fixture {
        tokens: DesignTokens,
        chrome: ChromeState,
        tab: Tab,
        folder: FolderData,
        drives: Vec<DriveInfo>,
        sidebar: Vec<SidebarItem>,
        search: TextInput,
        rename: TextInput,
        preview: Option<Preview>,
    }

    fn fixture(n: usize, loc: Location) -> Fixture {
        let mut folder = FolderData::default();
        let dir = PathBuf::from(r"C:\Data");
        folder.add_batch((0..n).map(|i| Entry::new(&dir, &format!("file {i}.jpg"), i % 7 == 0, i as u64 * 1000, 133_000_000_000_000_000)).collect());
        folder.finish(None);
        let drives = vec![
            DriveInfo { root: r"C:\".into(), label: "System".into(), fs: "NTFS".into(), kind: DriveKind::Fixed, total: 512 << 30, free: 20 << 30, ready: true },
            DriveInfo { root: r"E:\".into(), label: String::new(), fs: String::new(), kind: DriveKind::Removable, total: 0, free: 0, ready: false },
        ];
        let known = vec![("Home".to_string(), GLYPH_HOME, std::env::temp_dir())];
        let mut tab = Tab::new(loc);
        tab.selection.insert(1);
        let mut rename = TextInput::default();
        rename.set("file 2.jpg");
        Fixture {
            tokens: DesignTokens::from_config(&Config::default()),
            chrome: ChromeState { caption_dip: CAPTION_H, ..ChromeState::default() },
            tab,
            folder,
            sidebar: sidebar_items(&known, &[PathBuf::from(r"C:\Pinned")], &drives),
            drives,
            search: TextInput::default(),
            rename,
            preview: None,
        }
    }

    fn scene(f: &Fixture, size: (f32, f32), preview: bool, rename: bool, mouse: Option<(f32, f32)>) -> Scene {
        let measure = |s: &str, _r: FontRole| s.chars().count() as f32 * 7.0;
        let thumb = |e: &Entry, px: u32| (e.size_bytes % 3000 == 0).then(|| solid_thumb(px.min(64), px.min(48), e.is_dir));
        let tabs = vec!["Data".to_string(), "Downloads".to_string()];
        let v = View {
            size,
            tokens: &f.tokens,
            mouse,
            chrome: &f.chrome,
            active_window: true,
            tabs: &tabs,
            active_tab: 0,
            tab: &f.tab,
            folder: &f.folder,
            drives: &f.drives,
            sidebar: &f.sidebar,
            path_edit: None,
            search: &f.search,
            search_focused: false,
            rename: rename.then_some((2, &f.rename)),
            caret_on: true,
            preview: preview.then(|| PreviewView { preview: f.preview.as_ref(), thumb: Some(solid_thumb(64, 40, false)), loading: false }),
            status: "Copied 3 items",
            drop_hover: Some(Hit::Row(3)),
            cut: &[],
            measure: &measure,
            thumb: &thumb,
            scale: 2.0,
        };
        build(&v)
    }

    /// Zero circles / ellipses / arcs (the Cmd set has none) and every rounded shape within
    /// `0.4 * min(w, h)`.
    fn assert_craft(cmds: &[Cmd]) {
        let mut depth = 0i32;
        for c in cmds {
            if let Some((r, radius)) = c.rounded_shape() {
                assert!(radius >= 0.0 && radius <= 0.4 * r.w.min(r.h) + 1e-3, "radius {radius} too large for {r:?} in {c:?}");
                assert!(radius <= aether_ui::scene::MAX_RADIUS + 1e-3);
            }
            match c {
                Cmd::PushClip(_) => depth += 1,
                Cmd::PopClip => depth -= 1,
                Cmd::Spark { .. } | Cmd::PushTransform { .. } => panic!("unexpected {c:?}"),
                _ => {}
            }
            assert!((0..=1).contains(&depth), "clips balanced and flat");
        }
        assert_eq!(depth, 0);
    }

    #[test]
    fn scenes_are_circle_free_and_radii_clamped() {
        let sizes = [(960.0, 680.0), (640.0, 420.0), (1920.0, 1080.0), (300.0, 200.0)];
        let mut f = fixture(500, Location::Folder(PathBuf::from(r"C:\Data")));
        f.preview = Some(crate::preview::Preview {
            path: PathBuf::from(r"C:\Data\a.txt"),
            gen: 0,
            kind: Kind::Text,
            name: "a.txt".into(),
            size: Some(10),
            modified: "2025-01-01 10:00".into(),
            created: String::new(),
            attributes: "Archive".into(),
            lines: vec!["fn main() {".into(), String::new(), "}".into()],
            encoding: None,
            truncated: false,
            video: Some(crate::preview::VideoProps { duration_ms: 1000, width: 2, height: 2 }),
            items: None,
        });
        for size in sizes {
            for (view, loc) in [
                (ViewMode::List, Location::Folder(PathBuf::from(r"C:\Data"))),
                (ViewMode::Grid, Location::Folder(PathBuf::from(r"C:\Data"))),
                (ViewMode::List, Location::Drives),
                (ViewMode::List, Location::Search { root: PathBuf::from(r"C:\Data"), query: "x".into() }),
            ] {
                f.tab.history = vec![loc];
                f.tab.cursor = 0;
                f.tab.view = view;
                for preview in [false, true] {
                    let s = scene(&f, size, preview, true, Some((400.0, 200.0)));
                    assert_craft(&s.cmds);
                    assert!(!s.cmds.is_empty() && !s.hits.is_empty());
                }
            }
        }
        // Empty, loading and error states.
        for state in [LoadState::Ready, LoadState::Loading, LoadState::Error("Access is denied.".into())] {
            let mut e = fixture(0, Location::Folder(PathBuf::from(r"C:\Empty")));
            e.folder.state = state;
            let s = scene(&e, (960.0, 680.0), true, false, None);
            assert_craft(&s.cmds);
            assert!(s.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if text.contains("empty") || text.contains("Loading") || text.contains("open"))));
        }
    }

    #[test]
    fn list_emits_only_visible_rows_and_hits_map_to_rows() {
        let mut f = fixture(10_000, Location::Folder(PathBuf::from(r"C:\Data")));
        f.tab.scroll = 44.0 * 5000.0;
        let s = scene(&f, (960.0, 680.0), false, false, None);
        let rows: Vec<_> = s.regions.iter().filter(|r| r.layer == Layer::Scrolled).collect();
        assert!(rows.len() < 30, "virtualised: {} rows drawn", rows.len());
        assert!((s.content_height - 440_000.0).abs() < 1.0);
        let y = s.layout.view.y + 10.0;
        let hit = aether_ui::scene::hit_test(&s.hits, (s.layout.view.x + 50.0, y));
        assert_eq!(hit, Some(Hit::Row(5000)));
        // Scrolled rows keep content coordinates: the same row at another scroll has the same bounds and signature.
        f.tab.scroll += 22.0;
        let s2 = scene(&f, (960.0, 680.0), false, false, None);
        let row = |s: &Scene, k: u64| s.regions.iter().find(|r| r.key == k).copied();
        let k = key_of(&("row", 5003usize));
        assert_eq!(row(&s, k), row(&s2, k), "scrolling never dirties an unchanged row");
    }

    #[test]
    fn hover_and_selection_change_only_their_regions() {
        let f = fixture(50, Location::Folder(PathBuf::from(r"C:\Data")));
        let l = Layout::new((960.0, 680.0), 1.0, false, true);
        let a = scene(&f, (960.0, 680.0), false, false, Some((l.view.x + 40.0, l.view.y + 5.0 * ROW_H + 10.0)));
        let b = scene(&f, (960.0, 680.0), false, false, Some((l.view.x + 40.0, l.view.y + 6.0 * ROW_H + 10.0)));
        let changed: Vec<u64> = a.regions.iter().filter(|r| b.regions.iter().find(|q| q.key == r.key).is_none_or(|q| q.sig != r.sig)).map(|r| r.key).collect();
        assert_eq!(changed.len(), 2, "hover moved between two rows only");
        assert!(changed.contains(&key_of(&("row", 5usize))) && changed.contains(&key_of(&("row", 6usize))));
    }

    #[test]
    fn layout_and_sidebar() {
        let l = Layout::new((960.0, 680.0), 1.0, true, true);
        assert_eq!(l.view.y, CAPTION_H + TOOLBAR_H + HEADER_H);
        assert_eq!(l.preview.unwrap().w, PREVIEW_W);
        assert!((l.view.right() + SCROLLBAR_W - l.preview.unwrap().x).abs() < 0.01);
        assert_eq!(l.status.bottom(), 680.0);
        let f = fixture(0, Location::Drives);
        assert_eq!(f.sidebar.last().unwrap().target, Location::RecycleBin);
        assert!(f.sidebar.iter().any(|i| i.label == "System (C:)"));
        assert!(f.sidebar.iter().any(|i| i.glyph == GLYPH_PIN && i.label == "Pinned"));
        assert!(signature_of(&[], 0.0, 0.0) == signature_of(&[], 5.0, 5.0));
    }
}
