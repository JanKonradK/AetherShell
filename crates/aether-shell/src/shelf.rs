//! Files held in the bar's centre pill: drop files anywhere on a bar, take them out again later.
//!
//! The pill holds references. Dropping onto it is a copy or a link to the source app, never a
//! move, so nothing touches the originals; a file leaves the pill once a drop elsewhere took it.
//! Every bar is a drop target and shows the same files. While a drag is over a bar, a panel grows
//! out of the pill as a larger target. The list survives a restart in
//! `%LOCALAPPDATA%\AetherShell\shelf.json`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aether_files::scanner::Look;
use aether_files::thumbs::{Thumb, ThumbService};
use aether_oleio::drop::{self as od, DropTarget, DropZone};
use aether_types::{DesignTokens, FileEntry, ThemePalette};
use aether_ui::motion::PressFeedback;
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};
use crate::ole_drag::{self, DragResult, DragThumb};
use crate::recent::{file_row, fit_name, size_text, RowLook, DRAG_SLOP, ROW_H};

/// Most files the pill holds.
pub const MAX: usize = 50;
/// Files drawn in the pill itself; the count tells the rest.
pub const FAN: usize = 3;
pub const WIDTH: f32 = 300.0;
const PAD: f32 = 16.0;
const HEAD_H: f32 = 28.0;
const FOOT: f32 = 12.0;
/// Rows on screen; the wheel and the arrow keys reach the others.
const ROWS: usize = 8;
const CROSS: f32 = 28.0;
/// Pictures are asked for once at this size (DIPs): pill, list and drag image share them.
const THUMB: f32 = 48.0;
/// The panel under the pill while files are dragged over the bar.
pub const AIM: (f32, f32) = (256.0, 72.0);

/// One held file. Size and date arrive from a thread; a slow drive never holds up the drop.
type Held = FileEntry;

/// Adds `new` behind `held`: every file once (the latest place wins), at most [`MAX`]. Returns how
/// many did not fit.
fn add(held: &mut Vec<Held>, new: impl IntoIterator<Item = PathBuf>) -> usize {
    let mut left_out = 0;
    for p in new {
        let path = p.to_string_lossy().into_owned();
        let known = held.iter().position(|h| h.path.eq_ignore_ascii_case(&path)).map(|i| held.remove(i));
        if held.len() >= MAX {
            left_out += 1;
            continue;
        }
        held.push(known.unwrap_or_else(|| Held {
            name: p.file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned()),
            dir: p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
            path,
            ..Held::default()
        }));
    }
    left_out
}

/// Takes over what a look at the disk found: details of the files that answered, and out with those
/// that are deleted. A file that is only out of reach stays and is listed in `away`. Files added
/// since the look stay.
fn merge(held: &mut Vec<Held>, away: &mut HashSet<String>, looked: Vec<(String, Look)>) {
    for (path, found) in looked {
        let Some(i) = held.iter().position(|h| h.path == path) else { continue };
        away.remove(&path);
        match found {
            Look::Found(e) => held[i] = e,
            Look::Gone => {
                held.remove(i);
            }
            Look::Away => {
                away.insert(path);
            }
        }
    }
    away.retain(|p| held.iter().any(|h| h.path == *p));
}

// ---- The bar's part --------------------------------------------------------------------------

/// A square picture for the bar.
#[derive(Clone)]
pub struct Tile {
    pub key: u64,
    pub px: u32,
    pub bgra: Arc<[u8]>,
    pub icon: bool,
}

/// What the pill shows: how many files, and the newest [`FAN`] of them (`None` = still loading).
#[derive(Clone, Default)]
pub struct PillFiles {
    pub count: usize,
    pub tiles: Vec<Option<Tile>>,
}

/// The middle square of `t`.
fn square(e: &Held, t: &Thumb) -> Option<Tile> {
    let n = t.width.min(t.height);
    if n == 0 || t.bgra.len() < (t.width * t.height * 4) as usize {
        return None;
    }
    let (x0, y0) = ((t.width - n) / 2, (t.height - n) / 2);
    let row = |y: u32| {
        let at = (((y0 + y) * t.width + x0) * 4) as usize;
        &t.bgra[at..at + (n * 4) as usize]
    };
    let bgra: Arc<[u8]> = if t.width == t.height { t.bgra.clone() } else { (0..n).flat_map(|y| row(y).iter().copied()).collect() };
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ("shelf", &e.path, e.modified_epoch, e.size_bytes, n, t.is_icon).hash(&mut h);
    Some(Tile { key: h.finish(), px: n, bgra, icon: t.is_icon })
}

/// Files for the bar's next frame.
pub fn pill() -> PillFiles {
    with_state(|s| s.pill.clone()).unwrap_or_default()
}

// ---- State -----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Act {
    File(usize),
    Remove(usize),
    Clear,
}

#[derive(Default)]
struct State {
    held: Vec<Held>,
    /// Held files that did not answer the last look: their drive is unplugged, their share is away.
    away: HashSet<String>,
    pill: PillFiles,
    thumbs: Option<ThumbService>,
    list: Option<Pop<Act>>,
    first: usize,
    selected: Option<usize>,
    press: PressFeedback<Act>,
    down: Option<(Act, (f32, f32))>,
    /// Shown while files are dragged over a bar.
    aim: Option<Pop<()>>,
    /// The bar that panel hangs from.
    aim_bar: isize,
    /// Bars registered as drop targets.
    bars: Vec<isize>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// What the last look at the disk found, for the UI thread to take over.
static LOOKED: Mutex<Vec<(String, Look)>> = Mutex::new(Vec::new());
/// The list as read at startup.
static LOADED: Mutex<Option<Vec<PathBuf>>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

/// Rebuilds what the bars show and repaints them.
fn publish() {
    let px = (THUMB * crate::app::bar_scale()).round() as u32;
    with_state(|s| {
        if s.held.is_empty() {
            s.pill = PillFiles::default();
            return;
        }
        let thumbs = s.thumbs.get_or_insert_with(|| ThumbService::new(pop::owner().map(|h| (h.0 as isize, pop::MSG_SHELF_THUMB))));
        let from = s.held.len().saturating_sub(FAN);
        let tiles = s.held[from..].iter().map(|e| thumbs.request(Path::new(&e.path), e.modified_epoch, e.size_bytes, px).and_then(|t| square(e, &t))).collect();
        s.pill = PillFiles { count: s.held.len(), tiles };
    });
    crate::app::shelf_changed();
}

/// Size, date and existence of the files the pill holds, read off the UI thread.
fn look() {
    let paths: Vec<String> = with_state(|s| s.held.iter().map(|h| h.path.clone()).collect()).unwrap_or_default();
    if paths.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new().name("aether-shelf".into()).spawn(move || {
        let found = paths.into_iter().map(|p| {
            let e = aether_files::scanner::look(Path::new(&p));
            (p, e)
        });
        LOOKED.lock().extend(found);
        crate::app::shared().notify_pop(crate::worker::POP_DATA_SHELF);
    });
}

/// `POP_DATA_SHELF`: the saved list or fresh details are in.
pub fn data_ready() {
    if let Some(saved) = LOADED.lock().take() {
        // Files dropped before the saved list was read stay the newest.
        let dropped_early = with_state(|s| {
            let now: Vec<PathBuf> = s.held.iter().map(|h| PathBuf::from(&h.path)).collect();
            let some = !now.is_empty();
            add(&mut s.held, saved);
            add(&mut s.held, now);
            some
        });
        if dropped_early == Some(true) {
            // That drop saved a list without the older files.
            store();
        }
        look();
    }
    let looked = std::mem::take(&mut *LOOKED.lock());
    if looked.is_empty() {
        return;
    }
    with_state(|s| merge(&mut s.held, &mut s.away, looked));
    changed(false);
}

/// Pictures arrived ([`pop::MSG_SHELF_THUMB`]).
pub fn thumbs_ready() {
    if with_state(|s| s.thumbs.as_ref().is_some_and(|t| !t.drain().is_empty())) == Some(true) {
        publish();
        render();
    }
}

/// The files changed: bars, open list and (with `save`) the saved list follow.
fn changed(save: bool) {
    publish();
    if with_state(|s| s.held.is_empty()) == Some(true) {
        hide();
    } else {
        render();
    }
    if save {
        store();
    }
}

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("AetherShell").join("shelf.json"))
}

/// Writes the list in the background, newest state last.
fn store() {
    static WRITE: Mutex<()> = Mutex::new(());
    static LATEST: Mutex<Option<Vec<String>>> = Mutex::new(None);
    let Some(path) = file() else { return };
    *LATEST.lock() = with_state(|s| s.held.iter().map(|h| h.path.clone()).collect());
    let _ = std::thread::Builder::new().name("aether-shelf".into()).spawn(move || {
        let _one = WRITE.lock();
        let Some(list) = LATEST.lock().take() else { return };
        let _ = write_list(&path, &list);
    });
}

fn write_list(path: &Path, list: &[String]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Swapped in whole: a crash never leaves half a list.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(list)?)?;
    std::fs::rename(&tmp, path)
}

fn read_list(path: &Path) -> Option<Vec<PathBuf>> {
    let list: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some(list.into_iter().filter(|p| p.is_absolute()).take(MAX).collect())
}

/// Reads the saved list once the shell is up.
pub fn load() {
    // The answer comes back through the panels' owner window.
    let Some((path, _)) = file().zip(pop::owner()) else { return };
    let _ = std::thread::Builder::new().name("aether-shelf".into()).spawn(move || {
        let list = read_list(&path);
        if list.is_none() && path.exists() {
            // Damaged: set aside, so the next drop does not write over it.
            let _ = std::fs::rename(&path, path.with_extension("bad.json"));
        }
        if let Some(list) = list.filter(|l| !l.is_empty()) {
            *LOADED.lock() = Some(list);
            crate::app::shared().notify_pop(crate::worker::POP_DATA_SHELF);
        }
    });
}

// ---- Files coming in -------------------------------------------------------------------------

fn target() -> Option<DropTarget> {
    pop::owner().map(|o| DropTarget::new(o, pop::MSG_SHELF_DROP).for_references(pop::MSG_SHELF_AIM))
}

/// Makes the bar `hwnd` take files.
pub fn register(hwnd: HWND) {
    if target().is_some_and(|t| t.register(hwnd)) {
        with_state(|s| {
            if !s.bars.contains(&(hwnd.0 as isize)) {
                s.bars.push(hwnd.0 as isize);
            }
        });
    }
}

/// Undoes [`register`]; call before the bar's window goes away.
pub fn revoke(hwnd: HWND) {
    with_state(|s| s.bars.retain(|b| *b != hwnd.0 as isize));
    od::revoke(hwnd);
}

/// [`pop::MSG_SHELF_AIM`]: a file drag came over a bar or the panel below it, or left.
pub fn aim() {
    let over = od::session();
    let on_panel = with_state(|s| s.aim.as_ref().and_then(Pop::hwnd)).flatten().is_some_and(|h| h.0 as isize == over.hwnd);
    if !over.accept {
        with_state(|s| s.aim.as_mut().filter(|p| p.is_visible()).map(Pop::hide));
        return;
    }
    // The next display's bar opens its own; on the panel nothing changes.
    if on_panel || with_state(|s| s.aim_bar == over.hwnd && s.aim.as_ref().is_some_and(Pop::is_visible)) == Some(true) {
        return;
    }
    let Some(anchor) = crate::app::shelf_anchor(HWND(over.hwnd as *mut _)) else { return };
    hide();
    let tokens = pop::tokens();
    with_state(|s| {
        let p = s.aim.get_or_insert_with(|| {
            let mut p = Pop::new(pop::MSG_SHELF_AIM_INPUT);
            // The drag belongs to another window: the panel must not take the foreground from it.
            p.set_passive(true);
            p
        });
        s.aim_bar = over.hwnd;
        p.show(anchor.popover());
        p.present(&tokens, build_aim(&tokens, s.held.len()), AIM);
    });
    // The panel is a larger target than the bar; it takes the same files.
    if let Some((t, h)) = target().zip(with_state(|s| s.aim.as_ref().and_then(Pop::hwnd)).flatten()) {
        t.register(h);
    }
}

/// Keeps the aim panel's motion going; it has no input of its own.
pub fn pump_aim() {
    with_state(|s| s.aim.as_mut().map(Pop::inputs));
}

fn build_aim(tokens: &DesignTokens, held: usize) -> Canvas<()> {
    let mut c: Canvas<()> = Canvas::new(tokens.clone(), None);
    let p = c.pal;
    let zone = Rect::new(8.0, 8.0, AIM.0 - 16.0, AIM.1 - 16.0);
    c.fill(zone, 12.0, ThemePalette::with_alpha(p.accent, 0x1F));
    c.stroke(zone.inset(1.0, 1.0), 11.0, p.accent, 2.0);
    let text = if held == 0 { "Drop to hold here".to_owned() } else { format!("Drop to add to {}", count_text(held)) };
    c.text(zone, text, FontRole::BodyBold, p.text, Align::Center);
    c
}

pub fn count_text(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

/// [`pop::MSG_SHELF_DROP`]: files were dropped on a bar.
pub fn dropped(_wp: WPARAM, lp: LPARAM) {
    // SAFETY: posted only by the targets of [`target`], which give up ownership; taken once.
    let payload = unsafe { od::take_payload(lp) };
    with_state(|s| s.aim.as_mut().map(Pop::hide));
    let Some(p) = payload else { return };
    let left_out = with_state(|s| add(&mut s.held, p.paths)).unwrap_or(0);
    changed(true);
    look();
    if left_out > 0 {
        crate::app::set_bar_toast(format!("The bar holds {MAX} files"), false);
    }
}

// ---- Files going out -------------------------------------------------------------------------

/// The pill's files were pressed on the bar `hwnd`: a drag takes all of them, a click opens the
/// list.
pub fn pressed(hwnd: HWND, anchor: &BarAnchor) {
    let mut pt = POINT::default();
    // SAFETY: local out-pointer; `DragDetect` runs its own short loop on our window until the
    // button is up or the pointer has moved, with nothing of ours borrowed.
    let dragged = unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
        windows::Win32::UI::Input::KeyboardAndMouse::DragDetect(hwnd, pt).as_bool()
    };
    crate::app::bar_release();
    if dragged {
        hide();
        take_out(None);
    } else {
        toggle_at(anchor);
    }
}

/// Drags file `only`, or all of them, out of the pill (modal). What a drop took leaves the pill.
fn take_out(only: Option<usize>) {
    let scale = crate::app::bar_scale();
    let Some((paths, thumb, bars)) = with_state(|s| {
        let taken: Vec<&Held> = match only {
            Some(i) => s.held.get(i).into_iter().collect(),
            None => s.held.iter().collect(),
        };
        // An app would get a path it cannot open; those files stay for later.
        let taken: Vec<&Held> = taken.into_iter().filter(|h| !s.away.contains(&h.path)).collect();
        let top = taken.last()?;
        let px = (THUMB * scale).round() as u32;
        let thumb = s.thumbs.as_ref().and_then(|t| t.cached(Path::new(&top.path), top.modified_epoch, top.size_bytes, px));
        Some((taken.iter().map(|h| h.path.clone()).collect::<Vec<_>>(), thumb, s.bars.clone()))
    })
    .flatten() else {
        return crate::app::set_bar_toast("These files are not available right now".into(), false);
    };
    // The pill does not take back what is being taken out of it.
    let nowhere = [DropZone { left: 0, top: 0, right: 0, bottom: 0, slot: 0, prefers_move: false }];
    bars.iter().for_each(|b| od::set_zones(HWND(*b as *mut _), &nowhere));
    let fitted = thumb.and_then(|t| ole_drag::fit_thumb(t.width, t.height, &t.bgra[..], 96));
    let thumb = fitted.as_ref().map(|(w, h, px)| DragThumb { width: *w, height: *h, bgra: px });
    let result = ole_drag::drag_files_with(&paths, thumb);
    bars.iter().for_each(|b| od::set_zones(HWND(*b as *mut _), &[]));
    match result {
        DragResult::Dropped => {
            with_state(|s| s.held.retain(|h| !paths.contains(&h.path)));
            changed(true);
        }
        DragResult::Cancelled => {}
        DragResult::Failed(hr) => crate::app::set_bar_toast(format!("Couldn't drag {} ({hr:#010x})", count_text(paths.len())), false),
    }
}

// ---- The list --------------------------------------------------------------------------------

pub fn is_open() -> bool {
    with_state(|s| s.list.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false)
}

fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        return hide();
    }
    if with_state(|s| s.held.is_empty()) != Some(false) {
        return;
    }
    pop::hide_all_except("shelf");
    let animate = crate::app::animations();
    with_state(|s| {
        s.first = 0;
        s.selected = None;
        s.down = None;
        s.press = PressFeedback::default();
        s.press.set_animate(animate);
        s.list.get_or_insert_with(|| Pop::new(pop::MSG_SHELF)).show(anchor.popover());
    });
    render();
    look();
}

pub fn hide() {
    with_state(|s| {
        s.down = None;
        s.press.release_all();
        if let Some(p) = s.list.as_mut().filter(|p| p.is_visible()) {
            p.set_locked(false);
            p.set_frames(false);
            p.hide();
        }
    });
}

/// Drops windows and drop targets before OLE / COM teardown on process exit.
pub fn teardown() {
    let old = with_state(std::mem::take);
    let Some(old) = old else { return };
    old.bars.iter().for_each(|b| od::revoke(HWND(*b as *mut _)));
    if let Some(h) = old.aim.as_ref().and_then(Pop::hwnd) {
        od::revoke(h);
    }
}

/// Inputs of one list frame.
pub struct View<'a> {
    pub held: &'a [FileEntry],
    /// First row on screen.
    pub first: usize,
    pub thumb: &'a dyn Fn(&FileEntry) -> Option<Thumb>,
    /// Out of reach right now.
    pub away: &'a dyn Fn(&FileEntry) -> bool,
    pub selected: Option<usize>,
    pub press: &'a PressFeedback<Act>,
}

/// Folder and size: enough to tell two files of one name apart.
fn details(e: &FileEntry) -> String {
    let dir = Path::new(&e.dir).file_name().map(|d| fit_name(&d.to_string_lossy(), 22)).unwrap_or_else(|| e.dir.clone());
    match (dir.is_empty(), e.is_dir || e.modified_epoch == 0) {
        (true, true) => String::new(),
        (false, true) => dir,
        (true, false) => size_text(e.size_bytes),
        (false, false) => format!("{dir} · {}", size_text(e.size_bytes)),
    }
}

/// Builds the list in card-local DIPs, newest file first; returns the canvas and its height.
pub fn build(v: &View<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<Act>, f32) {
    let mut c: Canvas<Act> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let head = Rect::new(PAD, PAD, WIDTH - 2.0 * PAD, HEAD_H);
    c.text(head, count_text(v.held.len()), FontRole::BodyBold, p.text, Align::Left);
    let clear = Rect::new(head.right() - 48.0, head.y, 56.0, HEAD_H);
    if c.hovered(&clear) {
        c.fill(clear, 8.0, p.pill_hover);
    }
    c.text(clear, "Clear", FontRole::Body, p.readable_muted(p.panel_bg), Align::Center);
    c.hit(clear, Act::Clear);
    let mut y = head.bottom() + 4.0;
    let n = v.held.len();
    for i in v.first..n.min(v.first + ROWS) {
        let e = &v.held[n - 1 - i];
        let r = Rect::new(PAD - 8.0, y, WIDTH - 2.0 * PAD + 16.0, ROW_H);
        let on = c.hovered(&r) || v.selected == Some(i);
        let sub = if (v.away)(e) { "Not available right now".to_owned() } else { details(e) };
        let look = RowLook { selected: v.selected == Some(i), scale: v.press.scale(Act::File(i)), sub: &sub, trailing: if on { CROSS + 4.0 } else { 0.0 } };
        file_row(&mut c, r, e, (v.thumb)(e), look, Act::File(i));
        if on {
            let x = Rect::new(r.right() - CROSS - 8.0, r.y + (ROW_H - CROSS) * 0.5, CROSS, CROSS);
            let hot = c.hovered(&x);
            if hot {
                c.fill(x, 8.0, tokens.control_hi);
            }
            c.text(x, "\u{E711}", FontRole::Icon, if hot { p.text } else { p.muted }, Align::Center);
            c.hit(x, Act::Remove(i));
        }
        y += ROW_H;
    }
    if n > ROWS {
        // Where the visible rows are in the whole list.
        let track = Rect::new(WIDTH - 5.0, head.bottom() + 4.0, 3.0, ROWS as f32 * ROW_H);
        let h = (track.h * ROWS as f32 / n as f32).max(20.0);
        let at = track.y + (track.h - h) * v.first as f32 / (n - ROWS) as f32;
        c.fill(Rect::new(track.x, at, track.w, h), 1.2, ThemePalette::with_alpha(p.muted, 0x90));
    }
    (c, (y + FOOT).ceil())
}

fn render() {
    if !is_open() {
        return;
    }
    let tokens = pop::tokens();
    let px = (THUMB * crate::app::bar_scale()).round() as u32;
    with_state(|s| {
        let Some(p) = s.list.as_mut() else { return };
        s.first = s.first.min(s.held.len().saturating_sub(ROWS));
        let thumbs = s.thumbs.as_ref();
        let thumb = |e: &FileEntry| thumbs?.request(Path::new(&e.path), e.modified_epoch, e.size_bytes, px);
        let view = View { held: &s.held, first: s.first, thumb: &thumb, away: &|e| s.away.contains(&e.path), selected: s.selected, press: &s.press };
        let (canvas, h) = build(&view, &tokens, p.mouse);
        p.present(&tokens, canvas, (WIDTH, h));
        p.set_frames(s.press.is_moving());
    });
}

/// Next selected row and first visible row for an arrow key.
fn step(sel: Option<usize>, first: usize, n: usize, vk: u16) -> (Option<usize>, usize) {
    if n == 0 {
        return (None, 0);
    }
    let i = match (vk, sel) {
        (pop::VK_DOWN, Some(i)) => (i + 1).min(n - 1),
        (pop::VK_UP, Some(i)) => i.saturating_sub(1),
        (pop::VK_DOWN | pop::VK_UP, None) => first,
        _ => return (sel, first),
    };
    (Some(i), first.clamp((i + 1).saturating_sub(ROWS), i))
}

const VK_DELETE: u16 = 0x2E;

/// Drains the list's input.
pub fn pump() {
    let Some(inputs) = with_state(|s| s.list.as_mut().map(Pop::inputs)).flatten() else { return };
    let (mut redraw, mut run, mut drag) = (false, None, None);
    for ev in inputs {
        redraw |= with_state(|s| {
            let n = s.held.len();
            let p = s.list.as_mut()?;
            let act = |p: &Pop<Act>, at| p.hit_at(at).map(|(_, a)| a);
            Some(match ev {
                Input::Dismissed => {
                    s.down = None;
                    s.press.release_all();
                    false
                }
                Input::Frame(dt) => {
                    s.press.step(dt);
                    true
                }
                Input::Move(x, y) => {
                    if let Some((Act::File(i), (dx, dy))) = s.down {
                        if (x - dx).abs().max((y - dy).abs()) > DRAG_SLOP {
                            s.down = None;
                            s.press.release_all();
                            drag = Some(i);
                            return Some(true);
                        }
                    }
                    let before = p.hit_at_mouse().map(|(_, a)| a);
                    p.mouse = Some((x, y));
                    before != p.hit_at_mouse().map(|(_, a)| a)
                }
                Input::Leave => p.mouse.take().is_some(),
                Input::Down(x, y) => {
                    let a = act(p, (x, y))?;
                    s.press.press(a);
                    s.down = Some((a, (x, y)));
                    s.selected = None;
                    true
                }
                Input::Up(x, y) => {
                    s.press.release_all();
                    let pressed = s.down.take().map(|(a, _)| a);
                    run = act(p, (x, y)).filter(|a| pressed == Some(*a));
                    true
                }
                Input::Wheel(d) => {
                    let to = if d < 0 { (s.first + 1).min(n.saturating_sub(ROWS)) } else { s.first.saturating_sub(1) };
                    std::mem::replace(&mut s.first, to) != to
                }
                Input::Key(vk) => {
                    match (vk, s.selected) {
                        (pop::VK_RETURN, Some(i)) => run = Some(Act::File(i)),
                        (VK_DELETE, Some(i)) => run = Some(Act::Remove(i)),
                        _ => (s.selected, s.first) = step(s.selected, s.first, n, vk),
                    }
                    true
                }
                Input::RightUp(..) | Input::Back => false,
            })
        })
        .flatten()
        .unwrap_or(false);
    }
    // Rows run newest first; the list keeps the newest last.
    let index = |row: usize| with_state(|s| s.held.len().checked_sub(row + 1)).flatten();
    if let Some(i) = drag.and_then(index) {
        with_state(|s| s.list.as_mut().map(|p| p.set_locked(true)));
        take_out(Some(i));
        with_state(|s| s.list.as_mut().map(|p| p.set_locked(false)));
        return render();
    }
    match run {
        Some(Act::Clear) => {
            with_state(|s| s.held.clear());
            changed(true);
        }
        Some(Act::Remove(row)) => {
            if let Some(i) = index(row) {
                with_state(|s| {
                    s.held.remove(i);
                    s.selected = s.selected.map(|r| r.min(s.held.len().saturating_sub(1)));
                });
                changed(true);
            }
        }
        Some(Act::File(row)) => {
            let path = index(row).and_then(|i| with_state(|s| s.held.get(i).map(|h| h.path.clone())).flatten());
            hide();
            if let Some(p) = path {
                crate::app::open_file(Path::new(&p));
            }
        }
        None if redraw => render(),
        None => {}
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::control_center::pop::test_util::*;
    use aether_types::Config;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|n| PathBuf::from(format!(r"C:\Held\{n}"))).collect()
    }

    fn names(h: &[Held]) -> Vec<&str> {
        h.iter().map(|h| h.name.as_str()).collect()
    }

    /// A few held files with drawn pictures, for the frame renders.
    pub(crate) fn sample(tokens: &DesignTokens) -> (Vec<aether_ui::scene::Cmd>, f32) {
        let held = sample_files();
        let press = PressFeedback::default();
        let v = View { held: &held, first: 0, thumb: &|e| Some(crate::recent::tests::drawn(e)), away: &|e| e.name.starts_with("Budget"), selected: None, press: &press };
        let (c, h) = build(&v, tokens, Some((120.0, 70.0)));
        (c.cmds, h)
    }

    pub(crate) fn aim_sample(tokens: &DesignTokens) -> Vec<aether_ui::scene::Cmd> {
        build_aim(tokens, 3).cmds
    }

    fn sample_files() -> Vec<Held> {
        [("Trip itinerary.pdf", "Downloads", 412_000), ("Lake at dusk.jpg", "Pictures", 3_300_000), ("Budget 2026.xlsx", "Documents", 58_000)]
            .map(|(name, dir, size)| Held { name: name.into(), path: format!(r"C:\{dir}\{name}"), dir: format!(r"C:\{dir}"), size_bytes: size, modified_epoch: 9, is_dir: false })
            .to_vec()
    }

    pub(crate) fn sample_pill() -> PillFiles {
        let held = sample_files();
        PillFiles { count: 3, tiles: held.iter().map(|e| square(e, &crate::recent::tests::drawn(e))).collect() }
    }

    #[test]
    fn every_file_is_held_once_and_the_last_drop_is_the_newest() {
        let mut h = Vec::new();
        assert_eq!(add(&mut h, paths(&["a.png", "b.zip"])), 0);
        assert_eq!(add(&mut h, vec![PathBuf::from(r"c:\held\A.PNG")]), 0);
        assert_eq!(names(&h), ["b.zip", "a.png"]);
        let many: Vec<PathBuf> = (0..MAX + 3).map(|i| PathBuf::from(format!(r"C:\Many\{i}"))).collect();
        assert_eq!(add(&mut h, many), 5);
        assert_eq!(h.len(), MAX);
        // A full pill still moves a file it already holds to the front.
        assert_eq!(add(&mut h, paths(&["b.zip"])), 0);
        assert_eq!((h.len(), h[MAX - 1].name.as_str()), (MAX, "b.zip"));
    }

    #[test]
    fn missing_files_leave_quietly_and_new_ones_wait_for_their_details() {
        let mut h = Vec::new();
        add(&mut h, paths(&["a", "b", "c"]));
        let found = |n: &str, size| Look::Found(Held { name: n.into(), path: format!(r"C:\Held\{n}"), size_bytes: size, ..Held::default() });
        let at = |n: &str| format!(r"C:\Held\{n}");
        let mut away = HashSet::new();
        merge(&mut h, &mut away, vec![(at("a"), found("a", 7)), (at("b"), Look::Gone), (at("gone"), found("gone", 1))]);
        assert_eq!(names(&h), ["a", "c"]);
        assert_eq!(h[0].size_bytes, 7);
        // Out of reach: held, marked, details kept; back again: the mark goes.
        merge(&mut h, &mut away, vec![(at("a"), Look::Away)]);
        assert_eq!((names(&h), h[0].size_bytes, away.contains(&at("a"))), (vec!["a", "c"], 7, true));
        merge(&mut h, &mut away, vec![(at("a"), found("a", 8))]);
        assert!(away.is_empty() && h[0].size_bytes == 8);
        merge(&mut h, &mut away, vec![(at("a"), Look::Away)]);
        merge(&mut h, &mut away, vec![(at("a"), Look::Gone)]);
        assert!(away.is_empty() && names(&h) == ["c"]);
    }

    #[test]
    fn the_saved_list_survives_and_a_broken_one_is_ignored() {
        let dir = std::env::temp_dir().join(format!("aether-shelf-{}", std::process::id()));
        let f = dir.join("shelf.json");
        assert!(read_list(&f).is_none());
        write_list(&f, &[r"C:\Held\a.png".into(), "relative.txt".into(), r"D:\żółć.txt".into()]).unwrap();
        assert_eq!(read_list(&f).unwrap(), [PathBuf::from(r"C:\Held\a.png"), PathBuf::from(r"D:\żółć.txt")]);
        std::fs::write(&f, b"[\"C:").unwrap();
        assert!(read_list(&f).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_list_shows_the_newest_first_and_scrolls() {
        let tokens = DesignTokens::from_config(&Config::default());
        let mut held = Vec::new();
        add(&mut held, (0..12).map(|i| PathBuf::from(format!(r"C:\Held\{i:02}.txt"))));
        let press = PressFeedback::default();
        let list = |first, mouse| build(&View { held: &held, first, thumb: &|_| None, away: &|_| false, selected: None, press: &press }, &tokens, mouse);
        let (c, h) = list(0, None);
        assert_eq!(c.hits.iter().filter(|(_, a)| matches!(a, Act::File(_))).count(), ROWS);
        assert!(c.cmds.iter().any(|k| matches!(k, aether_ui::scene::Cmd::Text { text, .. } if &**text == "11.txt")));
        assert!(!c.hits.iter().any(|(_, a)| matches!(a, Act::Remove(_))), "the cross belongs to the row under the pointer");
        assert!(c.hits.iter().all(|(r, _)| r.right() <= WIDTH && r.bottom() <= h));
        assert_clamped(&c.cmds);
        let (c, _) = list(4, Some((100.0, 60.0)));
        assert!(c.hits.iter().any(|(_, a)| *a == Act::Remove(4)) && c.hits.iter().any(|(_, a)| *a == Act::File(11)));
        // Keys carry the view along.
        assert_eq!(step(None, 0, 12, pop::VK_DOWN), (Some(0), 0));
        assert_eq!(step(Some(7), 0, 12, pop::VK_DOWN), (Some(8), 1));
        assert_eq!(step(Some(4), 4, 12, pop::VK_UP), (Some(3), 3));
        assert_eq!(step(Some(11), 4, 12, pop::VK_DOWN), (Some(11), 4));
        assert_eq!(step(Some(1), 0, 0, pop::VK_DOWN), (None, 0));
    }

    #[test]
    fn pill_pictures_are_the_middle_of_the_file() {
        let e = Held { path: "x".into(), ..Held::default() };
        // 4×2: the middle 2×2 starts one pixel in.
        let bgra: Vec<u8> = (0..8u8).flat_map(|i| [i; 4]).collect();
        let t = square(&e, &Thumb { width: 4, height: 2, bgra: bgra.into(), is_icon: false }).unwrap();
        assert_eq!((t.px, t.bgra.chunks(4).map(|p| p[0]).collect::<Vec<_>>()), (2, vec![1, 2, 5, 6]));
        assert!(square(&e, &Thumb { width: 4, height: 2, bgra: vec![0; 4].into(), is_icon: false }).is_none());
    }
}
