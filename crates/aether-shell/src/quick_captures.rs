//! Captures popover: segmented media grid (`All` | `Screenshots` | `Recordings` | `Downloads`)
//! under the bar's Captures / Quick Action pill.
//!
//! Uses natural aspect-preserved thumbnails rendered via `Cmd::BitmapCover` (zero baked 16:9
//! letterbox pillars and zero portrait squashing), supports OLE drag-out, click-to-copy, right-click
//! Open / Copy / Reveal / Convert to JPG / Search image / inline-confirmed Delete, keyboard grid
//! navigation, and vertical scroll.

use std::cell::RefCell;

use aether_types::{ActionId, DesignTokens, MediaItem, MediaKind, QuickActionKind, ScreenshotItem, ThemePalette};
use aether_ui::motion::PressFeedback;
use aether_ui::overlay::menu::{ContextMenuHost, MenuEntry, MenuOutcome, MenuState};
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::widgets::{focus_ring, Button, ButtonStyle, ListRow, ListRowStyle, SectionHeader, Segmented};

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 408.0;
const PAD: f32 = 16.0;
const IW: f32 = WIDTH - 2.0 * PAD;
const GAP: f32 = 8.0;
const GROUP_GAP: f32 = 16.0;
const ROW_H: f32 = 44.0;
/// Maximum tiles shown in the scrollable grid.
pub const MAX_TILES: usize = 24;
const COLS: usize = 2;
/// Tile size in DIPs (2 columns inside `IW = 376`).
pub const THUMB_W: f32 = (IW - GAP) * 0.5;
pub const THUMB_H: f32 = 104.0;
/// Pointer travel (DIPs) that turns a press into an OLE file drag.
const DRAG_SLOP: f32 = 4.0;

const MENU_OPEN: u32 = 1;
const MENU_COPY: u32 = 2;
const MENU_REVEAL: u32 = 3;
const MENU_CONVERT_JPG: u32 = 4;
const MENU_SEARCH: u32 = 5;
const MENU_DELETE: u32 = 6;

const FILTER_LABELS: [&str; 4] = ["All", "Screenshots", "Recordings", "Downloads"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CaptureFilter {
    #[default]
    All,
    Screenshots,
    Recordings,
    Downloads,
}

impl CaptureFilter {
    pub fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Screenshots => 1,
            Self::Recordings => 2,
            Self::Downloads => 3,
        }
    }

    pub fn from_index(i: usize) -> Self {
        match i {
            1 => Self::Screenshots,
            2 => Self::Recordings,
            3 => Self::Downloads,
            _ => Self::All,
        }
    }

    pub fn matches(self, kind: MediaKind) -> bool {
        match self {
            Self::All => kind != MediaKind::ClipboardImage,
            Self::Screenshots => kind == MediaKind::Screenshot,
            Self::Recordings => matches!(kind, MediaKind::ObsRecording | MediaKind::ObsReplay),
            Self::Downloads => kind == MediaKind::Download,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaptureEntry {
    pub path: String,
    pub name: String,
    pub modified_epoch: u64,
    pub kind: MediaKind,
}

impl CaptureEntry {
    pub fn is_video(&self) -> bool {
        matches!(self.kind, MediaKind::ObsRecording | MediaKind::ObsReplay)
            || crate::app::is_video_path(std::path::Path::new(&self.path))
    }

    pub fn from_shot(s: &ScreenshotItem) -> Self {
        Self {
            path: s.path.clone(),
            name: s.name.clone(),
            modified_epoch: s.modified_epoch,
            kind: MediaKind::Screenshot,
        }
    }

    pub fn from_media(m: &MediaItem) -> Self {
        Self {
            path: m.path.clone(),
            name: m.name.clone(),
            modified_epoch: m.modified_epoch,
            kind: m.kind,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum QcAction {
    /// Screen Lens region capture.
    Capture,
    /// Switch active filter tab.
    Filter(CaptureFilter),
    /// Click tile `i` (copies image or opens recording).
    Activate(usize),
    /// Open captures directory in Aether Files / preferred file manager.
    OpenFolder,
    Delete(String),
    CancelDelete,
}

impl QcAction {
    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{self:?}").hash(&mut h);
        h.finish()
    }
}

/// Inputs of one Captures frame.
pub struct QcView<'a> {
    pub filter: CaptureFilter,
    /// Filtered entries, newest first, up to [`MAX_TILES`].
    pub items: &'a [CaptureEntry],
    /// Decoded natural thumbnails (matched by path + mtime).
    pub thumbs: &'a [ScreenshotItem],
    pub selected: Option<usize>,
    /// Inline delete confirmation for this path.
    pub confirm: Option<&'a str>,
    /// `desktop.shell_chords`: Win+Shift+S opens Lens.
    pub shell_chords: bool,
    pub scroll: f32,
    pub press: &'a PressFeedback<u64>,
}

/// Decoded thumbnail of `item`, if its pixels are ready and well formed.
fn thumb_of<'a>(thumbs: &'a [ScreenshotItem], item: &CaptureEntry) -> Option<&'a ScreenshotItem> {
    thumbs.iter().find(|t| {
        t.path == item.path
            && t.modified_epoch == item.modified_epoch
            && t.thumb_width > 0
            && t.thumb_bgra.len() == (t.thumb_width * t.thumb_height * 4) as usize
    })
}

/// Grid rect of tile `i` with its top at `y`.
fn tile_rect(y: f32, i: usize) -> Rect {
    let (col, row) = (i % COLS, i / COLS);
    Rect::new(PAD + (THUMB_W + GAP) * col as f32, y + (THUMB_H + GAP) * row as f32, THUMB_W, THUMB_H)
}

fn key_hash(path: &str, mtime: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (path, mtime).hash(&mut h);
    h.finish()
}

/// Builds the popover content in card-local DIPs; returns `(canvas, total_content_height)`.
pub fn build(v: &QcView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<QcAction>, f32) {
    let mut c: Canvas<QcAction> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let muted = p.readable_muted(p.pill_bg);
    let hh = SectionHeader::height(tokens);
    let mut y = PAD - v.scroll;

    SectionHeader { title: "Captures", action: Some("Capture") }.draw(
        &mut c,
        Rect::new(PAD, y, IW, hh),
        Some(QcAction::Capture),
    );
    y += hh;

    // Segmented media filter (`All` | `Screenshots` | `Recordings` | `Downloads`).
    let seg_r = Rect::new(PAD, y, IW, 34.0);
    Segmented { items: &FILTER_LABELS, selected: Some(v.filter.index()) }
        .draw(&mut c, seg_r, |i| QcAction::Filter(CaptureFilter::from_index(i)));
    y = seg_r.bottom() + GROUP_GAP;

    if v.items.is_empty() {
        let (title, sub) = match v.filter {
            CaptureFilter::All | CaptureFilter::Screenshots => (
                "No screenshots yet",
                if v.shell_chords {
                    "Choose Capture to grab a region, or press Win+Shift+S"
                } else {
                    "Choose Capture to grab a region"
                },
            ),
            CaptureFilter::Recordings => ("No recordings yet", "OBS recordings and saved replays appear here"),
            CaptureFilter::Downloads => ("No recent downloads", "Recent images and clips in Downloads appear here"),
        };
        let g = Rect::new(PAD, y, IW, 76.0);
        c.fill(g, 12.0, p.pill_bg);
        c.text(Rect::new(PAD + 12.0, y + 12.0, IW - 24.0, 22.0), title, FontRole::Body, p.text, Align::Left);
        c.text_wrap(Rect::new(PAD + 12.0, y + 36.0, IW - 24.0, 32.0), sub, FontRole::Small, muted, Align::Left);
        y = g.bottom();
    } else {
        for (i, item) in v.items.iter().take(MAX_TILES).enumerate() {
            let r = tile_rect(y, i);
            let a = QcAction::Activate(i);
            let scale = v.press.scale(a.key());
            let hovered = c.hovered(&r);
            let selected = v.selected == Some(i);
            c.with_transform(r, scale, (0.0, 0.0), |c| match thumb_of(v.thumbs, item) {
                Some(t) => {
                    let bmp = BitmapData {
                        key: key_hash(&t.path, t.modified_epoch),
                        width: t.thumb_width,
                        height: t.thumb_height,
                        bgra: t.thumb_bgra.clone(),
                    };
                    // Aspect-preserving center-crop: fills the rounded tile with zero squashing or pillars.
                    c.bitmap_cover(r, 8.0, bmp);
                    if hovered {
                        c.fill(r, 8.0, ThemePalette::with_alpha(0xFFFF_FFFF, 0x18));
                    }
                }
                None => {
                    let fill = if hovered { p.pill_hover } else { p.pill_bg };
                    c.fill(r, 8.0, fill);
                    c.text(
                        r.inset(10.0, 8.0),
                        &*item.name,
                        FontRole::Small,
                        muted,
                        Align::Center,
                    );
                }
            });
            if item.is_video() {
                let badge = Rect::new(r.right() - 44.0, r.bottom() - 22.0, 38.0, 16.0);
                c.fill(badge, 4.0, ThemePalette::with_alpha(p.panel_bg, 0xD8));
                c.text(badge, "CLIP", FontRole::Tiny, p.text, Align::Center);
            }
            if selected {
                focus_ring(&mut c, r, 8.0, p.accent);
            }
            c.hit(r, a);
        }
        let rows = v.items.len().min(MAX_TILES).div_ceil(COLS);
        y += (THUMB_H + GAP) * rows as f32 - GAP;
    }

    y += GROUP_GAP;
    if let Some(path) = v.confirm {
        let name = std::path::Path::new(path)
            .file_name()
            .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
        let g = Rect::new(PAD, y, IW, ROW_H + 8.0);
        c.fill(g, 12.0, p.pill_bg);
        c.text(Rect::new(PAD + 12.0, y, IW - 196.0, g.h), format!("Delete {name}?"), FontRole::Body, p.text, Align::Left);
        let go = Rect::new(PAD + IW - 8.0 - 84.0, y + 10.0, 84.0, 32.0);
        let cancel = Rect::new(go.x - 8.0 - 80.0, y + 10.0, 80.0, 32.0);
        Button::new("Cancel", ButtonStyle::Secondary).draw(&mut c, cancel, Some(QcAction::CancelDelete));
        Button::new("Delete", ButtonStyle::Danger).draw(&mut c, go, Some(QcAction::Delete(path.to_string())));
        y = g.bottom();
    } else {
        let r = Rect::new(PAD, y, IW, ROW_H);
        c.fill(r, 12.0, p.pill_bg);
        let row = ListRow { label: "Open Captures folder", ..Default::default() };
        row.draw(&mut c, r, ListRowStyle { value: Some("›"), ..Default::default() }, Some(QcAction::OpenFolder));
        y = r.bottom();
    }
    (c, (y + v.scroll + PAD).ceil())
}

/// Next selection for an arrow key over `n` tiles in a 2-column grid.
pub fn move_sel(sel: Option<usize>, n: usize, vk: u16) -> Option<usize> {
    const VK_LEFT: u16 = 0x25;
    const VK_UP: u16 = 0x26;
    const VK_RIGHT: u16 = 0x27;
    const VK_DOWN: u16 = 0x28;
    if n == 0 {
        return None;
    }
    let Some(i) = sel else { return Some(0) };
    let j = match vk {
        VK_LEFT => i.checked_sub(1),
        VK_RIGHT => Some(i + 1),
        VK_UP => i.checked_sub(COLS),
        VK_DOWN => Some(i + COLS),
        _ => Some(i),
    };
    Some(j.filter(|j| *j < n).unwrap_or(i))
}

fn collect_entries(filter: CaptureFilter) -> Vec<CaptureEntry> {
    let shared = crate::app::shared();
    let media = shared.media.lock().clone();
    let shots = shared.shots.lock().clone();
    let mut out: Vec<CaptureEntry> = media
        .iter()
        .filter(|m| filter.matches(m.kind))
        .map(CaptureEntry::from_media)
        .collect();
    if matches!(filter, CaptureFilter::All | CaptureFilter::Screenshots) {
        for s in shots.iter() {
            if !out.iter().any(|e| e.path.eq_ignore_ascii_case(&s.path)) {
                out.push(CaptureEntry::from_shot(s));
            }
        }
    }
    out.sort_by(|a, b| b.modified_epoch.cmp(&a.modified_epoch));
    out.truncate(MAX_TILES);
    out
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<QcAction>>,
    filter: CaptureFilter,
    items: Vec<CaptureEntry>,
    selected: Option<usize>,
    confirm: Option<String>,
    press: PressFeedback<u64>,
    down: Option<(usize, (f32, f32))>,
    menu: Option<ContextMenuHost>,
    menu_path: Option<String>,
    dpi: u32,
    scroll: f32,
    content_h: f32,
    dirty: Option<Rect>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

pub fn is_open() -> bool {
    with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false)
}

pub fn toggle() {
    if is_open() {
        hide();
        return;
    }
    let anchor = pop::bar_anchor(|a| {
        matches!(
            a,
            crate::bar_ui::HitAction::Hub(aether_types::HubTab::Captures)
                | crate::bar_ui::HitAction::QuickAction(QuickActionKind::Captures)
        )
    });
    open_at(anchor, 96);
}

/// Toggles the popover under `anchor`.
pub fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        hide();
        return;
    }
    open_at(anchor.popover(), anchor.dpi.max(96));
}

fn open_at(anchor: aether_ui::Anchor, dpi: u32) {
    let shared = crate::app::shared();
    if shared.game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::control_center::hide();
    crate::sound_flyout::hide();
    crate::keyboard_flyout::hide();
    crate::today::hide();
    crate::background_apps::hide();
    crate::gaming_flyout::hide();
    crate::ai_flyout::hide();

    let filter = CaptureFilter::All;
    let items = collect_entries(filter);
    shared.request_quick_thumbs(
        items.iter().map(|i| (i.path.clone(), i.modified_epoch)).collect(),
        dpi as f32 / 96.0,
    );
    crate::app::with_app(|a| a.bar.shared.shots_unseen = 0);
    crate::app::invalidate_bars();
    let animate = crate::app::animations();
    with_state(|s| {
        s.filter = filter;
        s.items = items;
        s.selected = None;
        s.confirm = None;
        s.down = None;
        s.dpi = dpi;
        s.scroll = 0.0;
        s.dirty = None;
        s.press = PressFeedback::default();
        s.press.set_animate(animate);
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_QC)).show(anchor);
    });
    render();
}

pub fn hide() {
    with_state(|s| {
        s.down = None;
        s.confirm = None;
        s.scroll = 0.0;
        if let Some(m) = s.menu.as_mut() {
            m.dismiss();
        }
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(false);
            p.set_frames(false);
            p.hide();
        }
    });
}

/// Drops popover and context menu UI state before OLE / COM teardown on process exit.
pub fn teardown() {
    with_state(|s| *s = State::default());
}

/// Thumbnails decoded (or the media/screenshot list changed) while open.
pub fn refresh() {
    if !is_open() {
        return;
    }
    let filter = with_state(|s| s.filter).unwrap_or_default();
    let fresh = collect_entries(filter);
    let dpi = with_state(|s| s.dpi.max(96)).unwrap_or(96);
    let list_changed = with_state(|s| {
        if s.items != fresh {
            s.items = fresh.clone();
            s.dirty = None;
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if list_changed {
        crate::app::shared().request_quick_thumbs(
            fresh.iter().map(|i| (i.path.clone(), i.modified_epoch)).collect(),
            dpi as f32 / 96.0,
        );
    }
    render();
}

fn render() {
    let thumbs = crate::app::shared().quick_thumbs.lock().clone();
    let shell_chords = crate::app::config().desktop.shell_chords;
    let tokens = pop::tokens();
    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        let max_h = p.max_height_dip().unwrap_or(620.0).max(260.0);
        let view = QcView {
            filter: s.filter,
            items: &s.items,
            thumbs: &thumbs,
            selected: s.selected,
            confirm: s.confirm.as_deref(),
            shell_chords,
            scroll: s.scroll,
            press: &s.press,
        };
        let (canvas, total_h) = build(&view, &tokens, p.mouse);
        s.content_h = total_h;
        let max_scroll = (total_h - max_h).max(0.0);
        let dirty = s.dirty.take();
        if s.scroll > max_scroll {
            s.scroll = max_scroll;
            let view = QcView { scroll: s.scroll, ..view };
            let (canvas, _) = build(&view, &tokens, p.mouse);
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        } else {
            p.present_dirty(&tokens, canvas, (WIDTH, total_h.min(max_h)), dirty);
        }
        p.set_frames(s.press.is_moving());
    });
}

/// Drains popover input.
pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let mut redraw = false;
    let mut run: Vec<QcAction> = Vec::new();
    let mut drag: Option<usize> = None;
    let mut menu: Option<(usize, (f32, f32))> = None;
    for ev in inputs {
        match ev {
            Input::Dismissed => {
                with_state(|s| {
                    s.down = None;
                    s.press.release_all();
                    if let Some(p) = s.pop.as_mut() {
                        p.set_frames(false);
                    }
                });
                return;
            }
            Input::Frame(dt) => {
                let moving = with_state(|s| s.press.step(dt)).unwrap_or(false);
                redraw = true;
                if !moving {
                    with_state(|s| s.pop.as_mut().map(|p| p.set_frames(false)));
                }
            }
            Input::Move(x, y) => {
                redraw |= with_state(|s| {
                    if let Some((i, (dx, dy))) = s.down {
                        if (x - dx).abs().max((y - dy).abs()) > DRAG_SLOP {
                            s.down = None;
                            s.press.release_all();
                            drag = Some(i);
                            return true;
                        }
                    }
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    let after = p.hit_at_mouse().map(|(r, _)| r);
                    if before == after {
                        return false;
                    }
                    s.dirty = pad_union(before, after);
                    true
                })
                .unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some())).unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    if let Some((_, a)) = s.pop.as_ref().and_then(|p| p.hit_at((x, y))) {
                        s.press.press(a.key());
                        if let QcAction::Activate(i) = a {
                            s.down = Some((i, (x, y)));
                        }
                    }
                });
                redraw = true;
            }
            Input::Up(x, y) => {
                let a = with_state(|s| {
                    s.press.release_all();
                    s.down = None;
                    s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)
                })
                .flatten();
                run.extend(a);
                redraw = true;
            }
            Input::RightUp(x, y) => {
                let hit = with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten();
                if let Some(QcAction::Activate(i)) = hit {
                    menu = Some((i, (x, y)));
                }
            }
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(620.0);
                    let max_scroll = (s.content_h - max_h).max(0.0);
                    if max_scroll <= 0.0 {
                        return false;
                    }
                    let next = (s.scroll - (delta as f32 / 120.0) * (THUMB_H * 0.5)).clamp(0.0, max_scroll);
                    let changed = (next - s.scroll).abs() > 0.5;
                    s.scroll = next;
                    s.dirty = None;
                    changed
                })
                .unwrap_or(false);
            }
            Input::Key(vk) => {
                const VK_RETURN: u16 = 0x0D;
                const VK_C: u16 = 0x43;
                let ctrl = pop::ctrl_down();
                let sel = with_state(|s| {
                    let n = s.items.len().min(MAX_TILES);
                    match vk {
                        VK_RETURN => s.selected.or((n > 0).then_some(0)).map(QcAction::Activate),
                        VK_C if ctrl => s.selected.or((n > 0).then_some(0)).map(QcAction::Activate),
                        _ => {
                            s.selected = move_sel(s.selected, n, vk);
                            s.dirty = None;
                            None
                        }
                    }
                })
                .flatten();
                run.extend(sel);
                redraw = true;
            }
            Input::Back => {}
        }
    }
    if let Some(i) = drag {
        start_drag(i);
        return;
    }
    if let Some((i, at)) = menu {
        open_menu(i, at);
    }
    for a in run {
        redraw |= activate(a);
    }
    if redraw && is_open() {
        render();
    }
}

fn pad_union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    let pad = |r: Rect| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0);
    match (a.map(pad), b.map(pad)) {
        (Some(a), Some(b)) => {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Some(Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y))
        }
        (a, b) => a.or(b),
    }
}

/// OLE file drag of tile `i` (modal); the popover stays put while it runs, then closes.
fn start_drag(i: usize) {
    let Some(item) = with_state(|s| s.items.get(i).cloned()).flatten() else { return };
    let thumbs = crate::app::shared().quick_thumbs.lock().clone();
    let thumb = thumb_of(&thumbs, &item).cloned();
    with_state(|s| s.pop.as_mut().map(|p| p.set_locked(true)));
    let drag_thumb = thumb.as_ref().map(|t| crate::ole_drag::DragThumb {
        width: t.thumb_width,
        height: t.thumb_height,
        bgra: &t.thumb_bgra,
    });
    let _ = crate::ole_drag::drag_files_with(std::slice::from_ref(&item.path), drag_thumb);
    crate::app::shared().record_quick(QuickActionKind::Captures, 1.0);
    hide();
}

/// Right-click menu for tile `i` at card point `at`.
fn open_menu(i: usize, at: (f32, f32)) {
    let Some(owner) = pop::owner() else { return };
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
    let tokens = pop::tokens();
    let entry = |id: u32, label: &str, icon: char, danger: bool| MenuEntry::Action {
        id: ActionId(id),
        label: label.into(),
        shortcut: None,
        icon: Some(icon),
        danger,
        disabled: false,
    };
    let is_video = with_state(|s| s.items.get(i).is_some_and(CaptureEntry::is_video)).unwrap_or(false);
    let mut items = vec![
        entry(MENU_OPEN, "Open", '\u{E8E5}', false),
        entry(MENU_COPY, "Copy file", '\u{E8C8}', false),
        entry(MENU_REVEAL, "Reveal in folder", '\u{E838}', false),
    ];
    if !is_video {
        items.push(entry(MENU_CONVERT_JPG, "Convert to JPG", '\u{E8B9}', false));
        items.push(entry(MENU_SEARCH, "Search image", '\u{E721}', false));
    }
    items.push(MenuEntry::Separator);
    items.push(entry(MENU_DELETE, "Delete…", '\u{E74D}', true));

    with_state(|s| {
        let Some(path) = s.items.get(i).map(|x| x.path.clone()) else { return };
        let Some(p) = s.pop.as_mut() else { return };
        let Some(pt) = p.to_screen(Rect::new(at.0, at.1, 0.0, 0.0)) else { return };
        let work = monitor_work((pt.left, pt.top));
        p.set_locked(true);
        s.menu_path = Some(path);
        let m = s.menu.get_or_insert_with(ContextMenuHost::default);
        m.set_notify(owner, pop::MSG_QC_MENU);
        let state = MenuState::new(items, (pt.left as f32, pt.top as f32), work.0, work.1);
        if m.show(&gfx, &tokens, state).is_err() || !m.is_open() {
            p.set_locked(false);
        }
    });
}

fn monitor_work(pt: (i32, i32)) -> (Rect, u32) {
    let monitors = aether_ui::overlay::toast::enum_monitors();
    let mon = aether_ui::overlay::toast::monitor_index_at(&monitors, pt).and_then(|i| monitors.get(i));
    mon.map_or((Rect::new(0.0, 0.0, 1920.0, 1040.0), 96), |m| (m.rect(), m.dpi))
}

/// Context menu input.
pub fn pump_menu() {
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
    let tokens = pop::tokens();
    let Some(outcome) = with_state(|s| s.menu.as_mut().and_then(|m| m.pump(&gfx, &tokens))).flatten() else { return };
    let path = with_state(|s| {
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(false);
        }
        s.menu_path.take()
    })
    .flatten();
    let Some(path) = path else { return };
    match outcome {
        MenuOutcome::Activated(ActionId(MENU_OPEN)) => {
            hide();
            crate::app::open_media(std::path::Path::new(&path));
        }
        MenuOutcome::Activated(ActionId(MENU_COPY)) => {
            hide();
            match crate::ole_drag::copy_capture(std::path::Path::new(&path)) {
                Ok(()) => crate::app::set_bar_toast("Copied capture".into(), true),
                Err(e) => crate::app::set_bar_toast(e, false),
            }
        }
        MenuOutcome::Activated(ActionId(MENU_REVEAL)) => {
            hide();
            crate::app::open_folder_or_files(std::path::Path::new(&path));
        }
        MenuOutcome::Activated(ActionId(MENU_CONVERT_JPG)) => {
            hide();
            crate::app::shared().run(move || {
                let out = aether_system::convert_to_jpg(&path)?;
                let name = std::path::Path::new(&out)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(out);
                Ok(format!("Saved {name}"))
            });
        }
        MenuOutcome::Activated(ActionId(MENU_SEARCH)) => {
            hide();
            crate::app::shared().search_image_file(path);
        }
        MenuOutcome::Activated(ActionId(MENU_DELETE)) => {
            with_state(|s| s.confirm = Some(path));
            render();
        }
        MenuOutcome::Activated(_) | MenuOutcome::Dismissed => {
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            let ours = with_state(|s| s.pop.as_ref().and_then(Pop::hwnd)).flatten();
            if ours != Some(fg) {
                hide();
            }
        }
    }
}

fn activate_tile(i: usize) {
    let Some(item) = with_state(|s| s.items.get(i).cloned()).flatten() else { return };
    hide();
    if item.is_video() {
        crate::app::open_media(std::path::Path::new(&item.path));
        return;
    }
    let r = crate::ole_drag::copy_capture(std::path::Path::new(&item.path));
    match r {
        Ok(()) => {
            crate::app::set_bar_toast("Copied screenshot".into(), true);
            crate::app::shared().record_quick(QuickActionKind::Captures, 1.0);
        }
        Err(e) => crate::app::set_bar_toast(e, false),
    }
}

fn delete_file(path: String) {
    let shared = crate::app::shared();
    shared.run(move || {
        let p = std::path::Path::new(&path);
        std::fs::remove_file(p).map_err(|e| format!("Couldn't delete file: {e}"))?;
        Ok("Capture deleted".into())
    });
    shared.media_dirty.store(true, std::sync::atomic::Ordering::Release);
    shared.kick_slow();
}

fn activate(a: QcAction) -> bool {
    match a {
        QcAction::Capture => {
            hide();
            crate::app::launch_lens("--lens");
            return false;
        }
        QcAction::Filter(next) => {
            let items = collect_entries(next);
            let dpi = with_state(|s| {
                s.filter = next;
                s.items = items.clone();
                s.selected = None;
                s.confirm = None;
                s.scroll = 0.0;
                s.dirty = None;
                s.dpi.max(96)
            })
            .unwrap_or(96);
            crate::app::shared().request_quick_thumbs(
                items.iter().map(|i| (i.path.clone(), i.modified_epoch)).collect(),
                dpi as f32 / 96.0,
            );
        }
        QcAction::Activate(i) => {
            activate_tile(i);
            return false;
        }
        QcAction::OpenFolder => {
            hide();
            let dir = {
                let cfg = crate::app::config();
                if !cfg.screenshots_dir.trim().is_empty() {
                    std::path::PathBuf::from(cfg.screenshots_dir.trim())
                } else {
                    aether_system::resolve_screenshots_dir()
                        .unwrap_or_else(|| std::env::var_os("USERPROFILE").map(std::path::PathBuf::from).unwrap_or_default())
                }
            };
            crate::app::open_folder_or_files(&dir);
            return false;
        }
        QcAction::Delete(path) => {
            with_state(|s| {
                s.confirm = None;
                s.items.retain(|x| x.path != path);
                s.selected = None;
                s.dirty = None;
            });
            delete_file(path);
        }
        QcAction::CancelDelete => {
            with_state(|s| {
                s.confirm = None;
                s.dirty = None;
            });
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_center::pop::test_util::*;
    use aether_types::Config;
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn texts(c: &Canvas<QcAction>) -> Vec<String> {
        c.cmds
            .iter()
            .filter_map(|c| match c {
                Cmd::Text { text, .. } | Cmd::TextWrap { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    fn entry(i: u64) -> CaptureEntry {
        CaptureEntry {
            path: format!(r"C:\shots\s{i}.png"),
            name: format!("s{i}.png"),
            modified_epoch: 100 + i,
            kind: MediaKind::Screenshot,
        }
    }

    fn decoded(e: &CaptureEntry) -> ScreenshotItem {
        ScreenshotItem {
            path: e.path.clone(),
            name: e.name.clone(),
            modified_epoch: e.modified_epoch,
            size_bytes: 0,
            thumb_width: 184,
            thumb_height: 104,
            thumb_bgra: vec![0u8; 184 * 104 * 4].into(),
        }
    }

    fn view<'a>(items: &'a [CaptureEntry], thumbs: &'a [ScreenshotItem], press: &'a PressFeedback<u64>) -> QcView<'a> {
        QcView {
            filter: CaptureFilter::All,
            items,
            thumbs,
            selected: None,
            confirm: None,
            shell_chords: false,
            scroll: 0.0,
            press,
        }
    }

    #[test]
    fn empty_state_explains_capture_and_filters_exist() {
        let press = PressFeedback::default();
        let (c, h) = build(&view(&[], &[], &press), &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "No screenshots yet"), "{t:?}");
        assert!(t.iter().any(|x| x == "Choose Capture to grab a region"), "{t:?}");
        assert!(!t.iter().any(|x| x.contains("Win+Shift+S")));
        assert!(c.hits.iter().any(|(_, a)| *a == QcAction::Capture));
        assert!(c.hits.iter().any(|(_, a)| *a == QcAction::Filter(CaptureFilter::Recordings)));
        assert!(c.hits.iter().any(|(_, a)| *a == QcAction::OpenFolder));
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }

    #[test]
    fn tiles_render_with_aspect_preserving_bitmap_cover_without_hero_slab() {
        let press = PressFeedback::default();
        let items: Vec<_> = (0..6).map(entry).collect();
        let thumbs = vec![decoded(&items[0]), decoded(&items[3])];
        let (c, h) = build(&view(&items, &thumbs, &press), &tokens(), None);
        let tiles: Vec<_> = c.hits.iter().filter(|(_, a)| matches!(a, QcAction::Activate(_))).map(|(r, _)| *r).collect();
        assert_eq!(tiles.len(), 6);
        for r in &tiles {
            assert_eq!((r.w, r.h), (THUMB_W, THUMB_H));
        }
        assert_eq!(tiles[1].y, tiles[0].y, "two columns");
        let covers = c.cmds.iter().filter(|k| matches!(k, Cmd::BitmapCover { radius, .. } if *radius == 8.0)).count();
        assert_eq!(covers, 2, "decoded thumbs use aspect-preserving BitmapCover");
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }

    #[test]
    fn keys_move_grid_selection_and_delete_confirms_inline() {
        let press = PressFeedback::default();
        let items: Vec<_> = (0..5).map(entry).collect();
        assert_eq!(move_sel(None, 5, 0x27), Some(0));
        assert_eq!(move_sel(Some(0), 5, 0x27), Some(1));
        assert_eq!(move_sel(Some(1), 5, 0x28), Some(3));
        assert_eq!(move_sel(Some(3), 5, 0x28), Some(3));
        assert_eq!(move_sel(Some(2), 5, 0x26), Some(0));
        let v = QcView { confirm: Some(&items[1].path), ..view(&items, &[], &press) };
        let (c, _) = build(&v, &tokens(), None);
        assert!(c.hits.iter().any(|(_, a)| *a == QcAction::Delete(items[1].path.clone())));
        assert!(texts(&c).iter().any(|x| x == "Delete s1.png?"));
    }
}
