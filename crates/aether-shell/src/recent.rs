//! Recent: the newest files of Screenshots, Downloads and every folder the user added.
//!
//! One panel for the Dock's folder tiles, the bar's Captures button, the hotkey and the hot
//! corners; its tabs lead to the other folders. Every opening looks into the folder on a thread of
//! its own, whatever "Watch Downloads" says; until that answers, the panel shows what it showed
//! last. Pictures come from Explorer's thumbnail cache ([`ThumbService`]).
//!
//! Pressing between the files and dragging selects several; Ctrl and Shift do what they do in
//! Explorer.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aether_files::thumbs::{Thumb, ThumbService};
use aether_types::{ActionId, DesignTokens, FileEntry, HubTab, QuickActionKind, ThemePalette};
use aether_ui::motion::{PressFeedback, ValueSpring};
use aether_ui::overlay::menu::{ContextMenuHost, MenuEntry, MenuOutcome, MenuState};
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::widgets::focus_ring;
use parking_lot::Mutex;

use crate::anchor::BarAnchor;
use crate::bar_ui::HitAction;
use crate::control_center::pop::{self, Input, Pop};
use crate::folders::{self, Folder};
use crate::ole_drag::{self, DragResult, DragThumb};

pub const WIDTH: f32 = 688.0;
const PAD: f32 = 20.0;
const FOOT: f32 = 20.0;
const HEAD_Y: f32 = 16.0;
const HEAD_H: f32 = 32.0;
/// Top of the grid.
const TOP: f32 = HEAD_Y + HEAD_H + 12.0;
const COLS: usize = 3;
const CELL: (f32, f32) = (208.0, 132.0);
const CELL_R: f32 = 10.0;
const GAP: f32 = 12.0;
/// Rows on screen at most: pictures alone, and files with their names.
const ROWS: (usize, usize) = (4, 3);
/// Edge of a file-type icon in a cell.
const TYPE_ICON: f32 = 64.0;
/// Longest edge of a wide picture that covers a cell.
const THUMB: f32 = 236.0;
/// Room for the selection ring around the grid.
const RING: f32 = 6.0;
pub(crate) const ROW_H: f32 = 44.0;
const ROW_R: f32 = 8.0;
const ICON: f32 = 32.0;
const ICON_R: f32 = 6.0;
/// Pointer travel (DIPs) that turns a press into a file drag or a selection.
pub(crate) const DRAG_SLOP: f32 = 4.0;
/// Seconds per row while a selection is held past the end of the grid.
const EDGE_ROW: f32 = 0.12;
/// Files opened at once at most.
const OPEN_MAX: usize = 10;

const MENU_OPEN: u32 = 1;
const MENU_COPY: u32 = 2;
const MENU_REVEAL: u32 = 3;
const MENU_CONVERT_JPG: u32 = 4;
const MENU_SEARCH: u32 = 5;
const MENU_RECYCLE: u32 = 6;
const MENU_FOLDER_OPEN: u32 = 7;
const MENU_FOLDER_ADD: u32 = 8;
const MENU_FOLDER_REMOVE: u32 = 9;

/// Newest items of one folder; `None` when it cannot be read.
type List = Option<Vec<FileEntry>>;

/// The last answer of each folder, by [`Folder::id`].
static LISTS: Mutex<Option<HashMap<u64, Arc<List>>>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Act {
    Item(usize),
    Tab(usize),
    /// Asks for a folder to add.
    Add,
    /// Opens the folder on show.
    Open,
}

/// Inputs of one frame.
pub struct View<'a> {
    pub tabs: &'a [Folder],
    /// Index of the folder on show.
    pub tab: usize,
    /// `None` until the folder answered for the first time.
    pub list: Option<&'a List>,
    /// Rows that fit the display.
    pub rows: usize,
    /// How far the grid is scrolled, in DIPs.
    pub scroll: f32,
    pub thumb: &'a dyn Fn(&FileEntry) -> Option<Thumb>,
    pub measure: &'a dyn Fn(&str, FontRole) -> f32,
    pub selected: &'a BTreeSet<usize>,
    /// Selection being drawn, in card DIPs.
    pub band: Option<Rect>,
    pub press: &'a PressFeedback<Act>,
    /// Unix seconds.
    pub now: u64,
}

fn bitmap(e: &FileEntry, t: Thumb) -> BitmapData {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&e.path, e.modified_epoch, e.size_bytes, t.width, t.height, t.is_icon).hash(&mut h);
    BitmapData { key: h.finish(), width: t.width, height: t.height, bgra: t.bgra }
}

/// "12 MB", "1.4 GB".
pub(crate) fn size_text(b: u64) -> String {
    let b = b as f64;
    match b {
        _ if b >= 1e9 => format!("{:.1} GB", b / 1e9),
        _ if b >= 1e6 => format!("{:.0} MB", b / 1e6),
        _ => format!("{:.0} KB", (b / 1e3).ceil().max(1.0)),
    }
}

/// `name` in at most `max` characters, cut in the middle so the file type stays readable.
pub(crate) fn fit_name(name: &str, max: usize) -> String {
    let n = name.chars().count();
    if n <= max {
        return name.to_owned();
    }
    let tail = 9.min(max / 3);
    let head: String = name.chars().take(max - tail - 1).collect();
    format!("{}\u{2026}{}", head.trim_end(), name.chars().skip(n - tail).collect::<String>())
}

/// Heights of a name and of the details under it.
fn lines(tokens: &DesignTokens) -> (f32, f32) {
    ((tokens.body_size * 1.4).ceil(), (tokens.small_size * 1.4).ceil())
}

/// Room under each picture: none for pictures, which speak for themselves; everything else carries
/// its name.
fn caption(items: &[FileEntry], tokens: &DesignTokens) -> f32 {
    if items.iter().all(|e| !e.is_dir && aether_files::scanner::is_media_file(&e.name)) {
        return 0.0;
    }
    let (name, sub) = lines(tokens);
    6.0 + name + sub
}

/// Distance from one row to the next.
fn pitch(caption: f32) -> f32 {
    CELL.1 + caption + if caption > 0.0 { GAP + 4.0 } else { GAP }
}

/// Item `i` in the unscrolled grid, measured from its top.
fn cell(i: usize, caption: f32) -> Rect {
    Rect::new(PAD + (CELL.0 + GAP) * (i % COLS) as f32, pitch(caption) * (i / COLS) as f32, CELL.0, CELL.1 + caption)
}

/// Rows of `n` items that fit into `max_h` DIPs.
fn rows_for(n: usize, caption: f32, max_h: f32) -> usize {
    let most = if caption > 0.0 { ROWS.1 } else { ROWS.0 };
    let fit = ((max_h - TOP - FOOT + GAP) / pitch(caption)).floor().max(1.0) as usize;
    n.div_ceil(COLS).clamp(1, most).min(fit)
}

fn items(list: Option<&List>) -> &[FileEntry] {
    list.and_then(|l| l.as_deref()).unwrap_or_default()
}

/// Builds the panel in card-local DIPs; returns the canvas and its height.
pub fn build(v: &View<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<Act>, f32) {
    let mut c: Canvas<Act> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let muted = p.readable_muted(p.panel_bg);
    header(&mut c, v, muted);
    let list = items(v.list);
    if v.list.is_some() && list.is_empty() {
        let why = match v.list {
            Some(Some(_)) => v.tabs.get(v.tab).map_or("", Folder::empty),
            _ => "This folder isn't available",
        };
        c.text(Rect::new(PAD, TOP, WIDTH - 2.0 * PAD, 24.0), why, FontRole::Body, muted, Align::Left);
        return (c, TOP + 24.0 + FOOT);
    }
    let caption = caption(list, tokens);
    let step = pitch(caption);
    let view_h = (v.rows - 1) as f32 * step + CELL.1 + caption;
    let h = (TOP + view_h + FOOT).ceil();
    if v.list.is_none() {
        for i in 0..v.rows * COLS {
            let r = cell(i, 0.0);
            c.fill(Rect::new(r.x, TOP + r.y, CELL.0, CELL.1), CELL_R, p.pill_bg);
        }
        return (c, h);
    }
    c.begin_clip(Rect::new(0.0, TOP - RING, WIDTH, view_h + 2.0 * RING));
    let from = (v.scroll / step).max(0.0) as usize * COLS;
    for (i, e) in list.iter().enumerate().skip(from).take((v.rows + 1) * COLS) {
        let r = cell(i, caption);
        file(&mut c, v, i, e, Rect::new(r.x, TOP + r.y - v.scroll, r.w, r.h), lines(tokens));
    }
    if let Some(b) = v.band {
        c.fill(b, 4.0, ThemePalette::with_alpha(p.accent, 0x26));
        c.stroke(b, 4.0, ThemePalette::with_alpha(p.accent, 0xC0), 1.0);
    }
    c.end_clip();
    let all = list.len().div_ceil(COLS);
    if all > v.rows {
        // Where the visible rows are in the whole list.
        let track = Rect::new(WIDTH - 10.0, TOP, 4.0, view_h);
        let len = (track.h * v.rows as f32 / all as f32).max(24.0);
        let at = track.y + (track.h - len) * (v.scroll / ((all - v.rows) as f32 * step)).clamp(0.0, 1.0);
        c.fill(Rect::new(track.x, at, track.w, len), 1.6, ThemePalette::with_alpha(p.muted, 0x90));
    }
    (c, h)
}

/// A tab for every folder, "+" behind the last one, and what the selection or the folder offers.
fn header(c: &mut Canvas<Act>, v: &View<'_>, muted: u32) {
    let p = c.pal;
    let end = if v.selected.is_empty() { "Open folder".to_string() } else { format!("{} selected", v.selected.len()) };
    let w = (v.measure)(&end, FontRole::Body).ceil() + 24.0;
    let r = Rect::new(WIDTH - PAD - w, HEAD_Y, w, HEAD_H);
    if v.selected.is_empty() {
        let hot = c.hovered(&r);
        if hot {
            c.fill(r, ROW_R, p.pill_hover);
        }
        c.text(r, end, FontRole::Body, if hot { p.text } else { muted }, Align::Center);
        c.hit(r, Act::Open);
    } else {
        c.text(r, end, FontRole::Body, p.text, Align::Center);
    }

    let more = v.tabs.len() < aether_types::DockConfig::FOLDERS_MAX;
    let room = r.x - 8.0 - PAD - if more { HEAD_H + 4.0 } else { 0.0 };
    let titles: Vec<String> = v.tabs.iter().map(|f| fit_name(&f.title(), 22)).collect();
    // Bold is the wider one: choosing a tab moves no other.
    let mut widths: Vec<f32> = titles.iter().map(|t| (v.measure)(t, FontRole::BodyBold).ceil() + 24.0).collect();
    let gaps = 4.0 * titles.len().saturating_sub(1) as f32;
    let share = share(&widths, room - gaps);
    widths.iter_mut().for_each(|w| *w = w.min(share));
    let mut x = PAD;
    for (i, (title, w)) in titles.iter().zip(widths).enumerate() {
        let r = Rect::new(x, HEAD_Y, w, HEAD_H);
        let on = i == v.tab;
        if on || c.hovered(&r) {
            c.fill(r, ROW_R, if on { p.pill_hover } else { p.pill_bg });
        }
        let (role, ink) = if on { (FontRole::BodyBold, p.text) } else { (FontRole::Body, muted) };
        c.text(Rect::new(r.x + 8.0, r.y, r.w - 16.0, r.h), title.clone(), role, ink, Align::Center);
        c.hit(r, Act::Tab(i));
        x += w + 4.0;
    }
    if more {
        let r = Rect::new(x, HEAD_Y, HEAD_H, HEAD_H);
        let hot = c.hovered(&r);
        if hot {
            c.fill(r, ROW_R, p.pill_hover);
        }
        c.text(r, "\u{E710}", FontRole::Icon, if hot { p.text } else { muted }, Align::Center);
        c.hit(r, Act::Add);
    }
}

/// Widest tab allowed so that all of them take `room`: long names give way, short ones stay.
fn share(widths: &[f32], room: f32) -> f32 {
    let mut sorted = widths.to_vec();
    sorted.sort_by(f32::total_cmp);
    let mut left = room.max(0.0);
    for (i, w) in sorted.iter().enumerate() {
        let each = left / (sorted.len() - i) as f32;
        if *w > each {
            return each.floor();
        }
        left -= w;
    }
    f32::INFINITY
}

/// One file: its picture, or its type icon on a plain plate; name and details below while `r` has
/// room for them.
fn file(c: &mut Canvas<Act>, v: &View<'_>, i: usize, e: &FileEntry, r: Rect, (name_h, sub_h): (f32, f32)) {
    let p = c.pal;
    let pic = Rect::new(r.x, r.y, CELL.0, CELL.1);
    let hot = v.band.is_none() && c.hovered(&r);
    let on = v.selected.contains(&i);
    c.with_transform(pic, v.press.scale(Act::Item(i)), (0.0, 0.0), |c| {
        match (v.thumb)(e) {
            Some(t) if !t.is_icon && !e.is_dir => {
                c.bitmap_cover(pic, CELL_R, bitmap(e, t));
                // A hairline keeps a dark screenshot apart from a dark panel.
                c.stroke(pic, CELL_R, ThemePalette::with_alpha(p.text, if hot { 0x70 } else { 0x1E }), 1.0);
            }
            t => {
                c.fill(pic, CELL_R, if hot { p.pill_hover } else { p.pill_bg });
                if let Some(t) = t {
                    let k = TYPE_ICON / t.width.max(t.height).max(1) as f32;
                    let (w, h) = (t.width as f32 * k, t.height as f32 * k);
                    let b = bitmap(e, t);
                    c.bitmap(Rect::new(pic.x + (pic.w - w) * 0.5, pic.y + (pic.h - h) * 0.5, w, h), b.key, b.width, b.height, b.bgra);
                }
            }
        }
        if on {
            c.fill(pic, CELL_R, ThemePalette::with_alpha(p.accent, 0x30));
        }
    });
    if on {
        focus_ring(c, pic, CELL_R, p.accent);
    }
    if r.h > CELL.1 {
        let muted = p.readable_muted(p.panel_bg);
        let when = crate::launcher_window::relative_time(v.now, e.modified_epoch);
        // Cut in the middle, where the text layout would drop the file type.
        let (room, full) = (r.w - 6.0, e.name.chars().count());
        let wide = (v.measure)(&e.name, FontRole::Body).max(1.0);
        let mut keep = if wide <= room { full } else { (full as f32 * room / wide) as usize };
        let mut name = fit_name(&e.name, keep);
        while keep > 8 && (v.measure)(&name, FontRole::Body) > room {
            keep -= 1;
            name = fit_name(&e.name, keep);
        }
        let sub = if e.is_dir { when } else { format!("{when} · {}", size_text(e.size_bytes)) };
        c.text(Rect::new(r.x + 2.0, pic.bottom() + 6.0, r.w - 4.0, name_h), name, FontRole::Body, p.text, Align::Left);
        c.text(Rect::new(r.x + 2.0, pic.bottom() + 6.0 + name_h, r.w - 4.0, sub_h), sub, FontRole::Small, muted, Align::Left);
    }
    c.hit(r, Act::Item(i));
}

/// How one file row looks this frame.
pub(crate) struct RowLook<'a> {
    pub selected: bool,
    /// Press squish of the picture.
    pub scale: f32,
    /// Second line.
    pub sub: &'a str,
    /// Kept free at the end of the row.
    pub trailing: f32,
}

/// A file as a row: picture or type icon, name, one line of details.
pub(crate) fn file_row<A: Clone>(c: &mut Canvas<A>, r: Rect, e: &FileEntry, thumb: Option<Thumb>, look: RowLook<'_>, act: A) {
    let p = c.pal;
    if c.hovered(&r) || look.selected {
        c.fill(r, ROW_R, p.pill_hover);
    }
    if look.selected {
        focus_ring(c, r.inset(3.0, 3.0), ROW_R - 3.0, p.accent);
    }
    let pic = Rect::new(r.x + 8.0, r.y + (ROW_H - ICON) * 0.5, ICON, ICON);
    c.with_transform(pic, look.scale, (0.0, 0.0), |c| draw_picture(c, pic, e, thumb));
    let x = pic.right() + 12.0;
    let w = r.right() - 8.0 - look.trailing - x;
    let muted = p.readable_muted(p.panel_bg);
    c.text(Rect::new(x, r.y + 5.0, w, 18.0), fit_name(&e.name, (w / 7.0) as usize), FontRole::Body, p.text, Align::Left);
    c.text(Rect::new(x, r.y + 23.0, w, 16.0), look.sub, FontRole::Small, muted, Align::Left);
    c.hit(r, act);
}

/// Content fills `pic`; a file-type icon keeps its shape.
fn draw_picture<A>(c: &mut Canvas<A>, pic: Rect, e: &FileEntry, thumb: Option<Thumb>) {
    match thumb {
        Some(t) if t.is_icon => {
            let k = pic.w / t.width.max(t.height).max(1) as f32;
            let (w, h) = (t.width as f32 * k, t.height as f32 * k);
            let b = bitmap(e, t);
            c.bitmap(Rect::new(pic.x + (pic.w - w) * 0.5, pic.y + (pic.h - h) * 0.5, w, h), b.key, b.width, b.height, b.bgra);
        }
        Some(t) => c.bitmap_cover(pic, ICON_R, bitmap(e, t)),
        None => c.fill(pic, ICON_R, c.pal.pill_bg),
    }
}

/// Next item for an arrow key, Home, End or a page of `rows`.
fn step(at: Option<usize>, n: usize, rows: usize, vk: u16) -> Option<usize> {
    let last = n.checked_sub(1)?;
    let Some(i) = at.filter(|i| *i <= last) else { return Some(0) };
    let page = rows * COLS;
    Some(match vk {
        pop::VK_LEFT => i.saturating_sub(1),
        pop::VK_RIGHT => (i + 1).min(last),
        pop::VK_UP => if i >= COLS { i - COLS } else { i },
        // A half-filled last row is not skipped.
        pop::VK_DOWN => if i / COLS < last / COLS { (i + COLS).min(last) } else { i },
        VK_PRIOR => if i >= page { i - page } else { i % COLS },
        VK_NEXT => (i + page).min(last),
        VK_HOME => 0,
        VK_END => last,
        _ => i,
    })
}

const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_A: u16 = 0x41;

/// First row on screen so that item `i` is visible.
fn reveal(first: usize, i: usize, rows: usize) -> usize {
    first.clamp((i / COLS + 1).saturating_sub(rows), i / COLS)
}

/// The rectangle between two points.
fn between(a: (f32, f32), b: (f32, f32)) -> Rect {
    Rect::new(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
}

/// Items a selection drawn over the unscrolled grid touches.
fn touched(band: &Rect, n: usize, caption: f32) -> BTreeSet<usize> {
    (0..n).filter(|i| {
        let r = cell(*i, caption);
        band.x < r.right() && r.x < band.right() && band.y < r.bottom() && r.y < band.bottom()
    }).collect()
}

fn count_text(n: usize) -> String {
    if n == 1 { "1 item".into() } else { format!("{n} items") }
}

// ---- Folders ---------------------------------------------------------------------------------

/// Reads `folder` on a thread of its own: a sleeping disk or a busy worker never holds the panel
/// back.
fn scan(folder: &Folder) {
    let (cfg, folder) = (crate::app::config(), folder.clone());
    let _ = std::thread::Builder::new().name("aether-recent".into()).spawn(move || {
        let list = folder.list(&cfg);
        let new = {
            let mut g = LISTS.lock();
            let known = g.get_or_insert_default();
            known.retain(|id, _| folders::all(&cfg).iter().any(|f| f.id() == *id));
            let new = known.get(&folder.id()).is_none_or(|l| **l != list);
            if new {
                known.insert(folder.id(), Arc::new(list));
            }
            new
        };
        if new {
            crate::app::shared().notify_pop(crate::worker::POP_DATA_RECENT);
        }
    });
}

fn known(folder: &Folder) -> Option<Arc<List>> {
    LISTS.lock().as_ref()?.get(&folder.id()).cloned()
}

// ---- Window state ----------------------------------------------------------------------------

/// A selection being drawn. `from` is in the unscrolled grid, so it stays put while the grid
/// scrolls under it; `at` is in the card.
struct Band {
    from: (f32, f32),
    at: (f32, f32),
    /// Selected before (Ctrl keeps it).
    kept: BTreeSet<usize>,
    /// The pointer moved far enough.
    live: bool,
    /// Time held past the end of the grid.
    edge: f32,
}

enum MenuFor {
    Files(Vec<FileEntry>),
    Folder(Folder),
}

#[derive(Default)]
struct State {
    pop: Option<Pop<Act>>,
    thumbs: Option<ThumbService>,
    tabs: Vec<Folder>,
    tab: usize,
    list: Option<Arc<List>>,
    rows: usize,
    /// Room under each picture for its name.
    caption: f32,
    /// First row on screen, and the glide to it.
    first: usize,
    scroll: Option<ValueSpring>,
    /// Wheel travel short of a row.
    wheel: i32,
    selected: BTreeSet<usize>,
    /// Item the keyboard is on, and the other end of a Shift selection.
    cursor: Option<usize>,
    anchor: Option<usize>,
    band: Option<Band>,
    press: PressFeedback<Act>,
    /// What the button went down on, and where; `None` once it became a drag.
    down: Option<(Act, (f32, f32))>,
    menu: Option<ContextMenuHost>,
    menu_for: Option<MenuFor>,
    /// The Dock the panel hangs from, held in view meanwhile.
    dock: Option<crate::dock::PanelSpot>,
    scale: f32,
}

impl State {
    fn items(&self) -> &[FileEntry] {
        items(self.list.as_deref())
    }

    fn folder(&self) -> Option<&Folder> {
        self.tabs.get(self.tab)
    }

    /// Rows above the ones on screen at the end of the list.
    fn last_row(&self) -> usize {
        self.items().len().div_ceil(COLS).saturating_sub(self.rows.max(1))
    }

    /// Bottom of the grid in the card.
    fn end(&self) -> f32 {
        TOP + (self.rows.max(1) - 1) as f32 * pitch(self.caption) + CELL.1 + self.caption
    }

    /// Glides to `row`; `true` when that is somewhere else.
    fn scroll_to(&mut self, row: usize) -> bool {
        let row = row.min(self.last_row());
        let y = row as f32 * pitch(self.caption);
        if let Some(s) = &mut self.scroll {
            s.set_external(y);
        }
        std::mem::replace(&mut self.first, row) != row
    }

    fn select_none(&mut self) {
        self.selected.clear();
        self.cursor = None;
        self.anchor = None;
        self.band = None;
    }

    /// Selects from the anchor to `i`, as Shift does.
    fn select_to(&mut self, i: usize) {
        let a = *self.anchor.get_or_insert(i);
        self.selected = (a.min(i)..=a.max(i)).collect();
        self.cursor = Some(i);
    }

    fn select_only(&mut self, i: usize) {
        self.selected = BTreeSet::from([i]);
        (self.cursor, self.anchor) = (Some(i), Some(i));
    }

    /// The selection follows the band; `true` when it changed.
    fn draw_band(&mut self) -> bool {
        let scroll = self.scroll.map_or(0.0, |s| s.drawn());
        let (n, end) = (self.items().len(), self.end());
        let Some(b) = self.band.as_ref().filter(|b| b.live) else { return false };
        // Past the end of the grid it takes what comes into view, not what is still hidden.
        let area = between(b.from, (b.at.0, b.at.1.clamp(TOP - RING, end) - TOP + scroll));
        let now = &touched(&area, n, self.caption) | &b.kept;
        std::mem::replace(&mut self.selected, now.clone()) != now
    }

    /// Where the pointer pulls the grid while a selection is drawn: `-1`, `0` or `1` row.
    fn pull(&self) -> isize {
        match self.band.as_ref().filter(|b| b.live).map(|b| b.at.1) {
            Some(y) if y < TOP && self.first > 0 => -1,
            Some(y) if y > self.end() && self.first < self.last_row() => 1,
            _ => 0,
        }
    }

    fn picked(&self) -> Vec<FileEntry> {
        self.selected.iter().filter_map(|i| self.items().get(*i).cloned()).collect()
    }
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

/// [`Folder::id`] of the folder on show.
pub fn shown() -> Option<u64> {
    with_state(|s| s.pop.as_ref().filter(|p| p.is_visible()).and_then(|_| s.folder()).map(Folder::id)).flatten()
}

/// Opens or closes the panel without a button of its own (hotkey, tray menu, command).
pub fn toggle() {
    if is_open() {
        return hide();
    }
    let captures = |a: &HitAction| matches!(a, HitAction::Hub(HubTab::Captures) | HitAction::QuickAction(QuickActionKind::Captures));
    let folder = start();
    match crate::dock::folder_spot(folder.id()) {
        Some(spot) => show(folder, spot.anchor, Some(spot)),
        None => show(folder, pop::bar_anchor(captures), None),
    }
}

/// Opens or closes the panel at `anchor` (a bar button or a screen corner).
pub fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        return hide();
    }
    show(start(), anchor.popover(), None);
}

/// Opens the folder at its tile in the Dock, or closes it.
pub fn toggle_dock(id: u64, spot: crate::dock::PanelSpot) {
    let was = shown();
    hide();
    if let Some(folder) = folders::by_id(&crate::app::config(), id).filter(|_| was != Some(id)) {
        show(folder, spot.anchor, Some(spot));
    }
}

/// Screenshots, or the first folder while it has no tile.
fn start() -> Folder {
    let mut all = folders::all(&crate::app::config());
    let at = all.iter().position(|f| *f == Folder::Screenshots).unwrap_or(0);
    all.swap_remove(at)
}

fn show(folder: Folder, anchor: aether_ui::Anchor, dock: Option<crate::dock::PanelSpot>) {
    if crate::app::game_on_panel_monitor(anchor) {
        return;
    }
    pop::hide_all_except("recent");
    let animate = crate::app::animations();
    let at = match anchor {
        aether_ui::Anchor::Point(x, y) => (x, y),
        _ => anchor.rect().map_or((0, 0), |r| (r.left, r.top)),
    };
    let dpi = pop::monitor_work(at).1;
    if let Some(spot) = &dock {
        spot.hold(true);
    }
    let tabs = folders::all(&crate::app::config());
    let tab = tabs.iter().position(|f| *f == folder).unwrap_or(0);
    with_state(|s| {
        s.tabs = tabs;
        s.scale = dpi.max(96) as f32 / 96.0;
        s.press = PressFeedback::default();
        s.press.set_animate(animate);
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_RECENT)).show(anchor);
        s.dock = dock;
    });
    // After the panel exists: the answer comes back through its owner window.
    turn_to(tab);
}

/// Shows the folder of tab `i` from its start and looks for what is new in it.
fn turn_to(i: usize) {
    let animate = crate::app::animations();
    let folder = with_state(|s| {
        s.tab = i.min(s.tabs.len().saturating_sub(1));
        s.select_none();
        s.down = None;
        (s.first, s.wheel) = (0, 0);
        let mut scroll = ValueSpring::new(0.0).with_eps(0.3, 4.0);
        scroll.set_animate(animate);
        s.scroll = Some(scroll);
        if let Some(t) = &s.thumbs {
            t.bump_generation();
        }
        let folder = s.folder().cloned()?;
        s.list = known(&folder);
        Some(folder)
    });
    let Some(folder) = folder.flatten() else { return };
    crate::dock::folder_seen(folder.id());
    if folder == Folder::Screenshots {
        crate::app::with_app(|a| a.bar.shared.shots_unseen = 0);
        crate::app::invalidate_bars();
    }
    scan(&folder);
    render();
}

pub fn hide() {
    with_state(|s| {
        if let Some(m) = s.menu.as_mut() {
            m.dismiss();
        }
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(false);
            p.set_frames(false);
            p.hide();
        }
    });
    closed();
}

/// Bookkeeping of every way the panel closes.
fn closed() {
    /// Pictures kept for the next opening.
    const KEPT: usize = 12 << 20;
    let held = with_state(|s| {
        s.down = None;
        s.select_none();
        s.press.release_all();
        if let Some(t) = &s.thumbs {
            t.bump_generation();
            if t.cache_bytes() > KEPT {
                t.clear_cache();
            }
        }
        s.dock.take()
    });
    if let Some(spot) = held.flatten() {
        spot.hold(false);
    }
}

/// Drops the panel before OLE / COM teardown on process exit.
pub fn teardown() {
    with_state(|s| *s = State::default());
}

/// A folder changed.
pub fn refresh() {
    if is_open() {
        if let Some(f) = with_state(|s| s.folder().cloned()).flatten() {
            scan(&f);
        }
    }
}

/// The folder answered with something new. What was selected stays selected.
pub fn scanned() {
    if !is_open() {
        return;
    }
    with_state(|s| {
        let Some(new) = s.folder().and_then(known) else { return };
        if s.list.as_ref().is_some_and(|l| Arc::ptr_eq(l, &new)) {
            return;
        }
        let picked: Vec<String> = s.picked().into_iter().map(|e| e.path).collect();
        s.select_none();
        s.down = None;
        s.selected = items(Some(&new)).iter().enumerate().filter(|(_, e)| picked.contains(&e.path)).map(|(i, _)| i).collect();
        s.anchor = s.selected.first().copied();
        s.cursor = s.anchor;
        s.list = Some(new);
    });
    render();
}

/// Pictures arrived ([`pop::MSG_RECENT_THUMB`]).
pub fn thumbs_ready() {
    let any = with_state(|s| s.thumbs.as_ref().is_some_and(|t| !t.drain().is_empty())).unwrap_or(false);
    if any && is_open() {
        render();
    }
}

fn render() {
    let tokens = pop::tokens();
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
    with_state(|s| {
        s.thumbs.get_or_insert_with(|| ThumbService::new(pop::owner().map(|h| (h.0 as isize, pop::MSG_RECENT_THUMB))));
        let Some(max_h) = s.pop.as_ref().filter(|p| p.is_visible()).map(|p| p.max_height_dip().unwrap_or(900.0)) else { return };
        let waiting = s.list.is_none();
        let n = if waiting { folders::LISTED } else { s.items().len() };
        s.caption = caption(s.items(), &tokens);
        s.rows = rows_for(n, s.caption, max_h);
        if s.first > s.last_row() {
            s.scroll_to(s.first);
        }
        let scale = s.scale;
        let scroll = s.scroll.map_or(0.0, |v| (v.drawn() * scale).round() / scale);
        let pull = s.pull() != 0;
        let State { pop: Some(p), thumbs: Some(thumbs), tabs, tab, list, rows, selected, band, press, first, scroll: spring, .. } = s else { return };
        let thumb = |e: &FileEntry| thumbs.request(Path::new(&e.path), e.modified_epoch, e.size_bytes, (THUMB * scale).round() as u32);
        let measure = |t: &str, role: FontRole| gfx.measure(&tokens, t, role);
        let view = View {
            tabs,
            tab: *tab,
            list: list.as_deref(),
            rows: *rows,
            scroll,
            thumb: &thumb,
            measure: &measure,
            selected,
            band: band.as_ref().filter(|b| b.live).map(|b| between((b.from.0, b.from.1 + TOP - scroll), b.at)),
            press,
            now: chrono::Utc::now().timestamp().max(0) as u64,
        };
        let (canvas, h) = build(&view, &tokens, p.mouse);
        p.present(&tokens, canvas, (WIDTH, h));
        p.set_frames(press.is_moving() || spring.is_some_and(|v| v.is_moving()) || pull);
        // The next row is ready before it is scrolled to.
        items(list.as_deref()).iter().skip((*first + *rows) * COLS).take(COLS).for_each(|e| drop(thumb(e)));
    });
}

fn hit(s: &State, at: (f32, f32)) -> Option<Act> {
    s.pop.as_ref()?.hit_at(at).map(|(_, a)| a)
}

fn shift_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
    // SAFETY: plain key state query.
    unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 }
}

/// What one round of input asks for once the state is free again.
enum Then {
    Run(Act),
    OpenAll,
    Drag(usize),
    Menu((f32, f32)),
    FolderMenu(usize, (f32, f32)),
    Copy,
}

/// Drains the panel's input.
pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let mut redraw = false;
    let mut then = None;
    for ev in inputs {
        if matches!(ev, Input::Dismissed) {
            closed();
            return;
        }
        redraw |= with_state(|s| input(s, ev, &mut then)).unwrap_or(false);
    }
    match then {
        Some(Then::Drag(i)) => return start_drag(i),
        Some(Then::Run(a)) => return activate(a),
        Some(Then::OpenAll) => return open_all(),
        Some(Then::Menu(at)) => {
            let files = with_state(|s| s.picked()).unwrap_or_default();
            render();
            return open_menu(MenuFor::Files(files), at);
        }
        Some(Then::FolderMenu(i, at)) => {
            if let Some(f) = with_state(|s| s.tabs.get(i).cloned()).flatten() {
                open_menu(MenuFor::Folder(f), at);
            }
        }
        Some(Then::Copy) => copy(&with_state(|s| s.picked()).unwrap_or_default()),
        None => {}
    }
    if redraw && is_open() {
        render();
    }
}

/// Handles one event; `true` when the panel looks different now.
fn input(s: &mut State, ev: Input, then: &mut Option<Then>) -> bool {
    match ev {
        Input::Frame(dt) => {
            s.press.step(dt);
            if let Some(v) = &mut s.scroll {
                v.step(dt);
            }
            let pull = s.pull();
            if let Some(b) = s.band.as_mut().filter(|_| pull != 0) {
                b.edge += dt;
                if b.edge >= EDGE_ROW {
                    b.edge = 0.0;
                    s.scroll_to(s.first.saturating_add_signed(pull));
                }
            }
            s.draw_band();
            true
        }
        Input::Move(x, y) => {
            let far = |(dx, dy): (f32, f32)| (x - dx).abs().max((y - dy).abs()) > DRAG_SLOP;
            if let Some((Act::Item(i), at)) = s.down {
                if far(at) {
                    s.down = None;
                    s.press.release_all();
                    if !s.selected.contains(&i) {
                        s.select_only(i);
                    }
                    *then = Some(Then::Drag(i));
                    return true;
                }
            }
            if let Some(b) = &mut s.band {
                b.live |= far(b.at);
                if b.live {
                    b.at = (x, y);
                    s.draw_band();
                }
                return true;
            }
            let Some(p) = s.pop.as_mut() else { return false };
            let before = p.hit_at_mouse().map(|(_, a)| a);
            p.mouse = Some((x, y));
            before != p.hit_at_mouse().map(|(_, a)| a)
        }
        Input::Leave => s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some()),
        Input::Down(x, y) => {
            match hit(s, (x, y)) {
                Some(a) => {
                    s.press.press(a);
                    s.down = Some((a, (x, y)));
                }
                None => {
                    let scroll = s.scroll.map_or(0.0, |v| v.drawn());
                    let kept = if pop::ctrl_down() || shift_down() { s.selected.clone() } else { BTreeSet::new() };
                    s.band = Some(Band { from: (x, y - TOP + scroll), at: (x, y), kept, live: false, edge: 0.0 });
                }
            }
            true
        }
        Input::Up(x, y) => {
            s.press.release_all();
            if let Some(b) = s.band.take() {
                // A plain click beside the files selects nothing.
                if !b.live {
                    s.selected = b.kept;
                }
                s.anchor = s.selected.first().copied();
                s.cursor = s.selected.last().copied();
                if let Some(p) = s.pop.as_mut() {
                    p.mouse = Some((x, y));
                }
                return true;
            }
            let pressed = s.down.take().map(|(a, _)| a);
            match hit(s, (x, y)).filter(|a| pressed == Some(*a)) {
                Some(Act::Item(i)) if shift_down() => s.select_to(i),
                Some(Act::Item(i)) if pop::ctrl_down() => {
                    if !s.selected.remove(&i) {
                        s.selected.insert(i);
                    }
                    (s.cursor, s.anchor) = (Some(i), Some(i));
                }
                Some(a) => *then = Some(Then::Run(a)),
                None => {}
            }
            true
        }
        Input::RightUp(x, y) => match hit(s, (x, y)) {
            Some(Act::Item(i)) => {
                if !s.selected.contains(&i) {
                    s.select_only(i);
                }
                *then = Some(Then::Menu((x, y)));
                true
            }
            Some(Act::Tab(i)) => {
                *then = Some(Then::FolderMenu(i, (x, y)));
                false
            }
            _ => {
                *then = Some(Then::FolderMenu(s.tab, (x, y)));
                false
            }
        },
        Input::Wheel(d) => {
            const NOTCH: i32 = 120;
            s.wheel += d;
            let rows = (s.wheel / NOTCH) as isize;
            s.wheel %= NOTCH;
            rows != 0 && s.scroll_to(s.first.saturating_add_signed(-rows))
        }
        Input::Key(vk) => key(s, vk, then),
        Input::Back | Input::Dismissed => false,
    }
}

fn key(s: &mut State, vk: u16, then: &mut Option<Then>) -> bool {
    let n = s.items().len();
    match vk {
        pop::VK_TAB => {
            let k = s.tabs.len();
            if k > 1 {
                *then = Some(Then::Run(Act::Tab((s.tab + if shift_down() { k - 1 } else { 1 }) % k)));
            }
            return false;
        }
        pop::VK_RETURN if !s.selected.is_empty() => *then = Some(Then::OpenAll),
        pop::VK_C if pop::ctrl_down() && !s.selected.is_empty() => *then = Some(Then::Copy),
        VK_A if pop::ctrl_down() => {
            s.selected = (0..n).collect();
            s.anchor = (n > 0).then_some(0);
        }
        pop::VK_APPS | pop::VK_F10 => {
            let at = |a: Act| s.pop.as_ref().and_then(|p| (0..p.hit_count()).filter_map(|n| p.hit_rect_at_index(n)).find(|(_, h)| *h == a)).map(|(r, _)| (r.x + 24.0, r.bottom() - 8.0));
            let first = s.cursor.filter(|i| s.selected.contains(i)).or_else(|| s.selected.first().copied());
            *then = match first {
                Some(i) => Some(Then::Menu(at(Act::Item(i)).unwrap_or((PAD + 24.0, TOP + 24.0)))),
                None => at(Act::Tab(s.tab)).map(|p| Then::FolderMenu(s.tab, p)),
            };
        }
        pop::VK_LEFT | pop::VK_RIGHT | pop::VK_UP | pop::VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END => {
            let Some(i) = step(s.cursor, n, s.rows, vk) else { return false };
            if shift_down() {
                s.select_to(i);
            } else {
                s.select_only(i);
            }
            s.scroll_to(reveal(s.first, i, s.rows));
        }
        _ => return false,
    }
    true
}

fn open_entry(e: &FileEntry) {
    if e.is_dir {
        crate::app::open_folder(Path::new(&e.path));
    } else {
        crate::app::open_file(Path::new(&e.path));
    }
}

fn open_all() {
    let files = with_state(|s| s.picked()).unwrap_or_default();
    hide();
    files.iter().take(OPEN_MAX).for_each(open_entry);
}

fn activate(a: Act) {
    match a {
        Act::Item(i) => {
            if let Some(e) = with_state(|s| s.items().get(i).cloned()).flatten() {
                hide();
                open_entry(&e);
            }
        }
        Act::Tab(i) => turn_to(i),
        Act::Add => {
            hide();
            folders::choose();
        }
        Act::Open => {
            let folder = with_state(|s| s.folder().cloned()).flatten();
            hide();
            if let Some(f) = folder {
                folders::open(&f);
            }
        }
    }
}

/// Drags the selection out as files, item `i` in hand (modal). The panel stays put meanwhile and
/// closes once dropped.
fn start_drag(i: usize) {
    render();
    let Some((lead, mut files)) = with_state(|s| Some((s.items().get(i)?.clone(), s.picked()))).flatten() else { return };
    // The file in hand comes first.
    files.sort_by_key(|e| e.path != lead.path);
    let thumb = with_state(|s| {
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(true);
        }
        let px = (THUMB * s.scale).round() as u32;
        s.thumbs.as_ref()?.cached(Path::new(&lead.path), lead.modified_epoch, lead.size_bytes, px).filter(|t| !t.is_icon)
    })
    .flatten();
    let fitted = thumb.and_then(|t| ole_drag::fit_thumb(t.width, t.height, &t.bgra[..], 96));
    let thumb = fitted.as_ref().map(|(w, h, px)| DragThumb { width: *w, height: *h, bgra: px });
    let paths: Vec<String> = files.iter().map(|e| e.path.clone()).collect();
    let result = ole_drag::drag_files_with(&paths, thumb);
    with_state(|s| s.pop.as_mut().map(|p| p.set_locked(false)));
    match result {
        DragResult::Dropped => {
            crate::app::shared().record_quick(QuickActionKind::Captures, 1.0);
            hide();
        }
        DragResult::Cancelled => render(),
        DragResult::Failed(hr) => {
            hide();
            crate::app::set_bar_toast(format!("Couldn't drag {} ({hr:#010x})", what(&files)), false);
        }
    }
}

/// "photo.png", or "3 items".
fn what(files: &[FileEntry]) -> String {
    match files {
        [one] => fit_name(&one.name, 28),
        many => count_text(many.len()),
    }
}

fn is_picture(name: &str) -> bool {
    let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    ["png", "jpg", "jpeg", "bmp", "webp", "gif"].contains(&ext.as_str())
}

fn entry(id: u32, label: impl Into<String>, icon: char, danger: bool) -> MenuEntry {
    MenuEntry::Action { id: ActionId(id), label: label.into(), shortcut: None, icon: Some(icon), danger, disabled: false }
}

fn menu_items(files: &[FileEntry]) -> Vec<MenuEntry> {
    let mut m = Vec::new();
    if files.len() <= OPEN_MAX {
        m.push(entry(MENU_OPEN, "Open", '\u{E8E5}', false));
    }
    m.push(entry(MENU_COPY, "Copy", '\u{E8C8}', false));
    if let [e] = files {
        if !e.is_dir {
            m.push(entry(MENU_REVEAL, "Show in folder", '\u{E838}', false));
        }
        if is_picture(&e.name) {
            m.push(MenuEntry::Separator);
            if !e.name.to_ascii_lowercase().ends_with(".jpg") {
                m.push(entry(MENU_CONVERT_JPG, "Convert to JPG", '\u{E8B9}', false));
            }
            m.push(entry(MENU_SEARCH, "Search image", '\u{E721}', false));
        }
    }
    m.push(MenuEntry::Separator);
    // Undoable, so it needs no question.
    let recycle = if files.len() > 1 { format!("Move {} to Recycle Bin", count_text(files.len())) } else { "Move to Recycle Bin".into() };
    m.push(entry(MENU_RECYCLE, recycle, '\u{E74D}', true));
    m
}

fn folder_menu(room: bool) -> Vec<MenuEntry> {
    let mut m = vec![entry(MENU_FOLDER_OPEN, "Open folder", '\u{E838}', false)];
    if room {
        m.push(entry(MENU_FOLDER_ADD, "Add folder\u{2026}", '\u{E710}', false));
    }
    m.extend([MenuEntry::Separator, entry(MENU_FOLDER_REMOVE, "Remove from Dock", '\u{E77A}', false)]);
    m
}

/// Right-click menu at card point `at`.
fn open_menu(target: MenuFor, at: (f32, f32)) {
    let Some(owner) = pop::owner() else { return };
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
    let tokens = pop::tokens();
    with_state(|s| {
        let list = match &target {
            MenuFor::Files(f) if f.is_empty() => return,
            MenuFor::Files(f) => menu_items(f),
            MenuFor::Folder(_) => folder_menu(s.tabs.len() < aether_types::DockConfig::FOLDERS_MAX),
        };
        let Some(p) = s.pop.as_mut() else { return };
        let Some(pt) = p.to_screen(Rect::new(at.0, at.1, 0.0, 0.0)) else { return };
        let work = pop::monitor_work((pt.left, pt.top));
        p.set_locked(true);
        let m = s.menu.get_or_insert_with(ContextMenuHost::default);
        m.set_notify(owner, pop::MSG_RECENT_MENU);
        let state = MenuState::new(list, (pt.left as f32, pt.top as f32), work.0, work.1);
        s.menu_for = Some(target);
        if m.show(&gfx, &tokens, state).is_err() || !m.is_open() {
            p.set_locked(false);
        }
    });
}

fn copy(files: &[FileEntry]) {
    let done = match files {
        [] => return,
        // A picture is copied as a picture and as a file: it pastes into chats and folders alike.
        [e] if is_picture(&e.name) => ole_drag::copy_capture(Path::new(&e.path)),
        many => {
            let paths: Vec<String> = many.iter().map(|e| e.path.clone()).collect();
            ole_drag::copy_files_to_clipboard(None, &paths).map_err(|e| e.to_string())
        }
    };
    match done {
        Ok(()) => crate::app::set_bar_toast(format!("Copied {}", what(files)), true),
        Err(err) => crate::app::set_bar_toast(err, false),
    }
}

/// Context menu input.
pub fn pump_menu() {
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
    let tokens = pop::tokens();
    let Some(outcome) = with_state(|s| s.menu.as_mut().and_then(|m| m.pump(&gfx, &tokens))).flatten() else { return };
    let target = with_state(|s| {
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(false);
        }
        s.menu_for.take()
    })
    .flatten();
    let (MenuOutcome::Activated(ActionId(id)), Some(target)) = (outcome, target) else {
        // A press that closed the menu outside the panel closes the panel as well.
        // SAFETY: plain query.
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        if with_state(|s| s.pop.as_ref().and_then(Pop::hwnd)).flatten() != Some(fg) {
            hide();
        }
        return;
    };
    hide();
    match target {
        MenuFor::Files(files) => run_files(id, files),
        MenuFor::Folder(f) => match id {
            MENU_FOLDER_OPEN => folders::open(&f),
            MENU_FOLDER_ADD => folders::choose(),
            MENU_FOLDER_REMOVE => folders::remove(&f),
            _ => {}
        },
    }
}

fn run_files(id: u32, mut files: Vec<FileEntry>) {
    let shared = crate::app::shared();
    match id {
        MENU_OPEN => files.iter().take(OPEN_MAX).for_each(open_entry),
        MENU_COPY => copy(&files),
        MENU_RECYCLE => shared.run(move || {
            let paths: Vec<PathBuf> = files.iter().map(|e| PathBuf::from(&e.path)).collect();
            aether_system::recycle::recycle(&paths)?;
            // The bar's latest screenshot may be the one that went away.
            let shared = crate::app::shared();
            shared.shots_dirty.store(true, std::sync::atomic::Ordering::Release);
            shared.kick_slow();
            Ok(format!("Moved {} to the Recycle Bin", what(&files)))
        }),
        _ => {
            let Some(e) = files.pop() else { return };
            match id {
                MENU_REVEAL => crate::app::open_folder(Path::new(&e.path)),
                MENU_CONVERT_JPG => shared.run(move || {
                    let out = aether_system::convert_to_jpg(&e.path)?;
                    Ok(format!("Saved {}", Path::new(&out).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))
                }),
                MENU_SEARCH => shared.search_image_file(e.path),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::control_center::pop::test_util::*;
    use aether_types::Config;
    use aether_ui::scene::Cmd;

    fn file(name: &str, age: u64, size: u64) -> FileEntry {
        FileEntry { name: name.into(), path: format!(r"C:\Recent\{name}"), modified_epoch: NOW - age, size_bytes: size, ..FileEntry::default() }
    }

    const NOW: u64 = 1_800_000_000;

    fn shots(n: u64) -> Vec<FileEntry> {
        (0..n).map(|i| file(&format!("Screenshot {i}.png"), i * 700, 900_000)).collect()
    }

    fn downloads() -> Vec<FileEntry> {
        vec![
            file("Trip itinerary.pdf", 40, 412_000),
            file("Keyboard firmware 2.4 (release candidate).zip", 900, 14_600_000),
            file("Lake at dusk.jpg", 5_400, 3_300_000),
            FileEntry { is_dir: true, ..file("Holiday", 7_000, 0) },
            file("Budget 2026.xlsx", 86_400, 58_000),
            file("Winter Lights - Aurora Field.flac", 180_000, 31_000_000),
            file("setup.exe", 400_000, 1_400_000_000),
        ]
    }

    fn tabs() -> Vec<Folder> {
        vec![Folder::Screenshots, Folder::Downloads, Folder::Other(r"D:\Invoices".into())]
    }

    /// Stands in for the text layout.
    fn width(t: &str, _: FontRole) -> f32 {
        t.chars().count() as f32 * 7.5
    }

    struct Scene {
        tabs: Vec<Folder>,
        tab: usize,
        list: Option<List>,
        scroll: f32,
        selected: BTreeSet<usize>,
        band: Option<Rect>,
        max_h: f32,
        mouse: Option<(f32, f32)>,
    }

    fn scene(tab: usize, list: Option<List>) -> Scene {
        Scene { tabs: tabs(), tab, list, scroll: 0.0, selected: BTreeSet::new(), band: None, max_h: 900.0, mouse: None }
    }

    impl Scene {
        fn draw(&self, tokens: &DesignTokens, thumb: &dyn Fn(&FileEntry) -> Option<Thumb>, measure: &dyn Fn(&str, FontRole) -> f32) -> (Canvas<Act>, f32) {
            let press = PressFeedback::default();
            let l = items(self.list.as_ref());
            let rows = rows_for(if self.list.is_none() { folders::LISTED } else { l.len() }, caption(l, tokens), self.max_h);
            let v = View {
                tabs: &self.tabs, tab: self.tab, list: self.list.as_ref(), rows, scroll: self.scroll, thumb, measure,
                selected: &self.selected, band: self.band, press: &press, now: NOW,
            };
            build(&v, tokens, self.mouse)
        }

        fn plain(&self) -> (Canvas<Act>, f32) {
            self.draw(&DesignTokens::from_config(&Config::default()), &|_| None, &width)
        }
    }

    /// The panel filled with drawn pictures.
    pub(crate) fn sample(tokens: &DesignTokens) -> (Vec<Cmd>, f32) {
        let (c, h) = Scene { mouse: Some((60.0, 330.0)), ..scene(0, Some(Some(shots(40)))) }.draw(tokens, &|e| Some(drawn(e)), &width);
        (c.cmds, h)
    }

    /// A drawn landscape for pictures, a plain sheet for everything else.
    pub(crate) fn drawn(e: &FileEntry) -> Thumb {
            let seed = e.name.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
            let picture = is_picture(&e.name);
            let (w, h) = if picture { (196, 124) } else { (32, 32) };
            let hue = [(seed & 0x7F) as f32 + 60.0, (seed >> 7 & 0x7F) as f32 + 60.0, (seed >> 14 & 0x7F) as f32 + 60.0];
            let bgra: Vec<u8> = (0..w * h)
                .flat_map(|i| {
                    let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
                    let ridge = y > 0.62 + 0.12 * (x * 6.0 + seed as f32).sin();
                    let k = if !picture { 0.9 } else if ridge { 0.35 } else { 1.0 - 0.45 * y };
                    let page = picture || ((0.2..0.8).contains(&x) && (0.08..0.92).contains(&y));
                    let a = if page { 255 } else { 0 };
                    [(hue[0] * k) as u8 * u8::from(page), (hue[1] * k) as u8 * u8::from(page), (hue[2] * k) as u8 * u8::from(page), a]
                })
                .collect();
            Thumb { width: w, height: h, bgra: bgra.into(), is_icon: !picture }
    }

    fn texts(c: &Canvas<Act>) -> Vec<String> {
        c.cmds.iter().filter_map(|k| if let Cmd::Text { text, .. } = k { Some(text.to_string()) } else { None }).collect()
    }

    #[test]
    fn native_recent_folders_selection_and_states() {
        use aether_types::ThemeName;
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        for (theme, name) in [(ThemeName::PureOled, "oled"), (ThemeName::Snow, "snow"), (ThemeName::Glacier, "glacier"), (ThemeName::Hearth, "hearth")] {
            for (dpi, ui_scale) in [(96, 1.0), (144, 1.35), (192, 0.85)] {
                let mut cfg = Config { theme, ..Config::default() };
                cfg.typography.ui_scale = ui_scale;
                let tokens = DesignTokens::from_config(&cfg);
                let measure = |t: &str, r: FontRole| gfx.measure(&tokens, t, r);
                let selecting = Scene {
                    selected: BTreeSet::from([1, 2, 4, 5]),
                    band: Some(Rect::new(236.0, 90.0, 330.0, 190.0)),
                    ..scene(0, Some(Some(shots(40))))
                };
                let many = Scene {
                    tabs: (0..8).map(|i| Folder::Other(format!(r"D:\Folder with a long name {i}").into())).collect(),
                    selected: BTreeSet::from([1]),
                    mouse: Some((60.0, 330.0)),
                    ..scene(1, Some(Some(downloads())))
                };
                for (what, s) in [
                    ("shots", scene(0, Some(Some(shots(40))))),
                    ("selecting", selecting),
                    ("scrolled", Scene { scroll: 5.0 * 144.0, ..scene(0, Some(Some(shots(40)))) }),
                    ("files", Scene { mouse: Some((60.0, 330.0)), ..scene(1, Some(Some(downloads()))) }),
                    ("many", many),
                    ("empty", scene(2, Some(Some(Vec::new())))),
                    ("gone", scene(2, Some(None))),
                    ("waiting", scene(0, None)),
                ] {
                    if dpi != 96 && !["selecting", "files", "many"].contains(&what) {
                        continue;
                    }
                    let (c, h) = s.draw(&tokens, &|e| Some(drawn(e)), &measure);
                    assert_clamped(&c.cmds);
                    let mut cmds = vec![Cmd::FillRect { rect: Rect::new(0.0, 0.0, WIDTH, h), radius: 0.0, color: tokens.palette.panel_bg | 0xFF }];
                    cmds.extend(c.cmds);
                    crate::d2d::review_scene(&gfx, &tokens, &cmds, (WIDTH, h), dpi, &format!("recent-{name}-{what}-{dpi}"));
                }
            }
        }
    }

    #[test]
    #[ignore = "timing (release)"]
    fn redraw_cost() {
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let tokens = DesignTokens::from_config(&Config::default());
        let pictures: HashMap<String, Thumb> = shots(40).iter().map(|e| (e.name.clone(), drawn(e))).collect();
        for dpi in [96u32, 144, 192] {
            let mut surface = aether_ui::present::RetainedSurface::default();
            let mut ms: Vec<f64> = (0..200)
                .map(|i| {
                    // Scrolling redraws everything: the worst case.
                    let s = Scene { scroll: i as f32, selected: BTreeSet::from([1, 2, 4]), ..scene(0, Some(Some(shots(40)))) };
                    let t = std::time::Instant::now();
                    let (c, h) = s.draw(&tokens, &|e| pictures.get(&e.name).cloned(), &width);
                    let k = dpi as f32 / 96.0;
                    surface.render(&gfx, ((WIDTH * k) as i32, (h * k) as i32), dpi, &tokens, tokens.palette.panel_bg, &c.cmds, None).unwrap();
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            eprintln!("Recent at {dpi} dpi: p50 {:.2} ms, p99 {:.2} ms", ms[100], ms[197]);
        }
    }

    #[test]
    fn a_folder_shows_as_many_files_as_fit_and_every_other_folder_is_a_press_away() {
        for (s, on_screen) in [(scene(0, Some(Some(shots(40)))), 12), (scene(1, Some(Some(downloads()))), 7)] {
            let (c, h) = s.plain();
            assert_eq!(c.hits.iter().filter(|(_, a)| matches!(a, Act::Item(_))).count(), on_screen);
            for a in [Act::Tab(0), Act::Tab(1), Act::Tab(2), Act::Add, Act::Open] {
                assert_eq!(c.hits.iter().filter(|(_, b)| *b == a).count(), 1, "{a:?}");
            }
            assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH && r.bottom() <= h));
            for (i, (a, _)) in c.hits.iter().enumerate() {
                assert!(c.hits[i + 1..].iter().all(|(b, _)| a.intersect(b).is_none_or(|o| o.w < 0.01 || o.h < 0.01)));
            }
            assert_clamped(&c.cmds);
        }
        // Screenshots need no names; files do.
        assert!(!texts(&scene(0, Some(Some(shots(5)))).plain().0).iter().any(|t| t.contains(".png")));
        let t = texts(&scene(1, Some(Some(downloads()))).plain().0);
        for want in ["Trip itinerary.pdf", "Just now · 412 KB", "15 min ago · 15 MB", "Holiday"] {
            assert!(t.iter().any(|x| x == want), "{want}: {t:?}");
        }
        // Scrolled by two rows, the seventh item leads.
        let (c, _) = Scene { scroll: 2.0 * pitch(0.0), ..scene(0, Some(Some(shots(40)))) }.plain();
        assert_eq!(c.hits.iter().find(|(_, a)| matches!(a, Act::Item(_))).unwrap().1, Act::Item(6));
    }

    #[test]
    fn tabs_share_the_row_whatever_their_number_and_names() {
        assert_eq!(share(&[40.0, 60.0], 200.0), f32::INFINITY);
        assert_eq!(share(&[40.0, 300.0, 300.0], 240.0), 100.0, "short names stay whole");
        for n in 1..=8 {
            for selected in [0, 60] {
                let tabs = (0..n).map(|i| Folder::Other(format!(r"D:\A folder with quite a name {i}").into())).collect();
                let (c, _) = Scene { tabs, selected: (0..selected).collect(), ..scene(0, Some(Some(shots(60)))) }.plain();
                let r: Vec<Rect> = c.hits.iter().filter(|(r, _)| r.y == HEAD_Y).map(|(r, _)| *r).collect();
                assert_eq!(r.len(), n + usize::from(n < 8) + usize::from(selected == 0));
                assert!(r.iter().all(|r| r.w >= 32.0 && r.x >= PAD && r.right() <= WIDTH - PAD + 0.01), "{n}: {r:?}");
            }
        }
    }

    #[test]
    fn waiting_empty_and_missing_folders_say_so() {
        let (waiting, h) = scene(0, None).plain();
        assert_eq!(h, scene(0, Some(Some(shots(40)))).plain().1, "the first opening keeps its size when the folder answers");
        assert!(!waiting.hits.iter().any(|(_, a)| matches!(a, Act::Item(_))));
        for (tab, list, want) in [(0, Some(vec![]), "No screenshots yet"), (2, Some(vec![]), "This folder is empty"), (2, None, "This folder isn't available")] {
            let (c, low) = scene(tab, Some(list)).plain();
            assert!(low < h && texts(&c).iter().any(|t| t == want), "{want}");
        }
        // A short display shows fewer rows, never a cut-off one.
        for list in [shots(40), downloads()] {
            for max_h in [300.0, 420.0, 600.0, 900.0] {
                assert!(Scene { max_h, ..scene(0, Some(Some(list.clone()))) }.plain().1 <= max_h);
            }
        }
        assert_eq!(rows_for(60, 0.0, 100.0), 1);
    }

    #[test]
    fn keys_walk_the_grid_and_bring_the_file_into_view() {
        let go = |i, vk| step(Some(i), 11, 3, vk).unwrap();
        assert_eq!(step(None, 11, 3, pop::VK_DOWN), Some(0));
        assert_eq!(step(None, 0, 3, pop::VK_DOWN), None);
        assert_eq!((go(0, pop::VK_RIGHT), go(1, pop::VK_DOWN), go(4, pop::VK_UP), go(1, pop::VK_UP)), (1, 4, 1, 1));
        // A half-filled last row is not skipped, and the last one stays put.
        assert_eq!((go(8, pop::VK_DOWN), go(9, pop::VK_DOWN), go(10, pop::VK_RIGHT)), (10, 9, 10));
        assert_eq!((go(4, VK_HOME), go(4, VK_END), go(1, VK_NEXT), go(10, VK_PRIOR), go(4, VK_PRIOR)), (0, 10, 10, 1, 1));
        assert_eq!((reveal(0, 11, 3), reveal(0, 12, 3), reveal(4, 3, 3), reveal(2, 7, 3)), (1, 2, 1, 2));
    }

    /// A state without a window, on a list of `n` screenshots.
    fn state(n: u64) -> State {
        let mut scroll = ValueSpring::new(0.0);
        scroll.set_animate(false);
        State { tabs: tabs(), list: Some(Arc::new(Some(shots(n)))), rows: 4, scroll: Some(scroll), scale: 1.0, ..State::default() }
    }

    #[test]
    fn dragging_from_an_empty_spot_selects_what_it_touches() {
        let mut then = None;
        let mut s = state(40);
        let mut run = |s: &mut State, evs: &[Input]| {
            for e in evs {
                input(s, *e, &mut then);
            }
        };
        let list = |s: &State| s.selected.iter().copied().collect::<Vec<_>>();
        // From the gap left of the grid over the first two columns of two rows.
        run(&mut s, &[Input::Down(10.0, TOP + 20.0), Input::Move(12.0, TOP + 21.0)]);
        assert!(list(&s).is_empty(), "not yet a drag");
        run(&mut s, &[Input::Move(260.0, TOP + 160.0)]);
        assert_eq!(list(&s), [0, 1, 3, 4]);
        // Back to one, out of the panel to the left, and up again.
        run(&mut s, &[Input::Move(60.0, TOP + 30.0)]);
        assert_eq!(list(&s), [0]);
        run(&mut s, &[Input::Move(-300.0, TOP + 400.0)]);
        assert!(list(&s).is_empty());
        run(&mut s, &[Input::Move(60.0, TOP + 30.0), Input::Up(60.0, TOP + 30.0)]);
        assert_eq!((list(&s), s.band.is_none()), (vec![0], true));
        // Held below the grid, the list moves on and what scrolled away stays selected.
        run(&mut s, &[Input::Down(10.0, TOP + 5.0), Input::Move(100.0, TOP + 900.0)]);
        assert_eq!(list(&s), [0, 3, 6, 9]);
        run(&mut s, &[Input::Frame(0.1), Input::Frame(0.1)]);
        assert_eq!(s.first, 1);
        run(&mut s, &[Input::Frame(0.05); 200]);
        assert_eq!((s.first, s.last_row()), (10, 10));
        assert_eq!(list(&s), (0..40).step_by(3).collect::<Vec<_>>());
        run(&mut s, &[Input::Up(100.0, TOP + 900.0)]);
        // A click beside the files lets go of all of them.
        run(&mut s, &[Input::Down(10.0, TOP + 5.0), Input::Up(10.0, TOP + 5.0)]);
        assert!(list(&s).is_empty() && s.cursor.is_none());
    }

    #[test]
    fn the_selection_survives_a_new_file_and_keeps_its_ends() {
        let mut s = state(12);
        s.select_only(4);
        s.select_to(7);
        assert_eq!(s.selected.len(), 4);
        s.select_to(2);
        assert_eq!(s.selected.iter().copied().collect::<Vec<_>>(), [2, 3, 4], "Shift turns around at the first file");
        assert_eq!(s.picked().len(), 3);
        assert!(s.scroll_to(9) && s.first == 0 || s.first == s.last_row());
        // The wheel moves whole rows, also in small steps.
        let mut s = state(60);
        let mut then = None;
        assert!(!input(&mut s, Input::Wheel(-60), &mut then) && input(&mut s, Input::Wheel(-60), &mut then));
        assert_eq!(s.first, 1);
        assert!(input(&mut s, Input::Wheel(-120 * 99), &mut then));
        assert_eq!(s.first, 16);
    }

    #[test]
    fn names_keep_their_file_type() {
        assert_eq!(fit_name("short.txt", 36), "short.txt");
        let long = fit_name("Keyboard firmware 2.4 (release candidate).zip", 36);
        assert!(long.chars().count() <= 36 && long.ends_with(").zip"), "{long}");
        assert_eq!((size_text(10), size_text(14_600_000), size_text(1_400_000_000)), ("1 KB".into(), "15 MB".into(), "1.4 GB".into()));
    }

    #[test]
    fn menus_offer_what_fits_the_files() {
        let ids = |m: Vec<MenuEntry>| m.iter().filter_map(|m| if let MenuEntry::Action { id, .. } = m { Some(id.0) } else { None }).collect::<Vec<_>>();
        let one = |n: &str| ids(menu_items(&[file(n, 0, 1)]));
        assert_eq!(one("a.zip"), [MENU_OPEN, MENU_COPY, MENU_REVEAL, MENU_RECYCLE]);
        assert!(one("a.png").contains(&MENU_CONVERT_JPG) && !one("a.jpg").contains(&MENU_CONVERT_JPG));
        assert_eq!(ids(menu_items(&shots(3))), [MENU_OPEN, MENU_COPY, MENU_RECYCLE]);
        assert_eq!(ids(menu_items(&shots(30))), [MENU_COPY, MENU_RECYCLE], "thirty files are not opened at once");
        assert_eq!(ids(folder_menu(true)), [MENU_FOLDER_OPEN, MENU_FOLDER_ADD, MENU_FOLDER_REMOVE]);
        assert_eq!((what(&shots(1)), what(&shots(3))), ("Screenshot 0.png".into(), "3 items".into()));
    }

    #[test]
    fn reads_the_newest_files_of_a_folder() {
        let root = std::env::temp_dir().join(format!("aether-recent-{}", std::process::id()));
        let (shots, files) = (root.join("shots"), root.join("files"));
        std::fs::create_dir_all(files.join("a folder")).unwrap();
        std::fs::create_dir_all(shots.join("2026-12")).unwrap();
        for i in 0..9u64 {
            // The newest screenshots are in this month's folder.
            let month = if i > 5 { shots.join("2026-12") } else { shots.clone() };
            for (dir, name) in [(&month, format!("{i}.png")), (&files, format!("{i}.zip"))] {
                let f = std::fs::File::create(dir.join(name)).unwrap();
                f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(100 + i)).unwrap();
            }
        }
        // Just downloaded, but it kept the date it had on the server.
        let old = std::fs::File::create(files.join("old.pdf")).unwrap();
        old.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000)).unwrap();
        drop(old);
        std::fs::write(files.join("late.crdownload"), b"x").unwrap();
        let mut cfg = Config { screenshots_dir: shots.to_string_lossy().into_owned(), ..Config::default() };
        cfg.media.downloads_dir = Some(files.to_string_lossy().into_owned());
        cfg.media.watch_downloads = false;
        let (s, d) = (Folder::Screenshots.list(&cfg).unwrap(), Folder::Downloads.list(&cfg).unwrap());
        std::fs::remove_dir_all(&root).unwrap();
        let names = |v: &[FileEntry]| v.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&s), (0..9).rev().map(|i| format!("{i}.png")).collect::<Vec<_>>());
        assert_eq!(names(&d)[..2], ["8.zip", "7.zip"]);
        assert_eq!((d.len(), d[9].name.as_str(), d[9].modified_epoch > 1_700_000_000), (10, "old.pdf", true));
    }
}
