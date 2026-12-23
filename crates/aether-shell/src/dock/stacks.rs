//! Stack popovers (Downloads / Screenshots, 3×3 grid) and the window cards of open apps: live
//! previews ([`super::thumbs`]) with title and close button, or a scrolling list when there are
//! more windows than fit. Hover-open/close grace; middle click closes a window. One no-activate layered window with a baked 9-slice
//! shadow; the hover highlight glides on Dock frames.

use aether_types::{DesignTokens, DockPosition, HubTab, ScreenshotItem, ThemePalette};
use aether_ui::motion::SelectionPill;
use aether_ui::present::{Frame, LayeredSurface};
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::shadow::{BakedShadow, BAKED_MARGIN_DIP};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use std::sync::OnceLock;

use super::icons as dock_icons;
use super::menu;
use super::state::{DockGroup, StackKind, TileKey};
use super::thumbs::Thumbs;
use super::window::{self, with_dock};
use crate::app;
use crate::ole_drag;

// Popover geometry (DIP).
pub const POP_COLS: usize = 3;
pub const POP_MAX: usize = 9;
pub const POP_CELL: (f32, f32) = (120.0, 68.0);
pub const POP_CELL_R: f32 = 8.0;
pub const POP_GAP: f32 = 8.0;
pub const POP_PAD: f32 = 12.0;
pub const POP_HEAD: f32 = 28.0;
pub const POP_FOOT: f32 = 32.0;
pub const POP_BTN_W: f32 = 116.0;
/// Window preview card rows.
pub const ROW_H: f32 = 48.0;
pub const ROW_W: f32 = 344.0;
pub const ROW_MAX: usize = 8;
/// Live preview cell: title row, then a picture box.
pub const SHOT: (f32, f32) = (216.0, 122.0);
pub const SHOT_PAD: f32 = 8.0;
pub const SHOT_TITLE: f32 = 24.0;
pub const SHOT_GAP: f32 = 4.0;
/// More windows than this are listed by name.
pub const SHOT_MAX: usize = 10;
/// Distance between the Dock body and its popover.
pub const POP_OFFSET: f32 = 8.0;
const WM_MOUSELEAVE_EVT: u32 = 0x02A3;
const TIMER_HOVER_CLOSE: usize = 0xD0CC;
const HOVER_CLOSE_MS: u32 = 240;


/// What the popover shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopKind {
    Stack(StackKind),
    /// Window preview card of the app tile `TileKey`.
    Windows(TileKey),
}

/// What a press on the popover hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopHit {
    Item(usize),
    Minimize(usize),
    Close(usize),
    NewWindow,
    CloseAll,
    Folder,
    Hub,
}

/// One popover cell or window preview row.
#[derive(Clone)]
pub struct PopItem {
    pub path: String,
    pub hwnd: isize,
    pub name: String,
    pub is_active: bool,
    pub is_minimized: bool,
    pub thumb: Option<BitmapData>,
}

/// Popover geometry: card-local DIPs plus the screen placement of the card.
#[derive(Debug, Clone, PartialEq)]
pub struct PopoverLayout {
    pub dip_w: f32,
    pub dip_h: f32,
    /// Card origin / size (physical px).
    pub origin: (i32, i32),
    pub phys: (i32, i32),
    pub title: Rect,
    pub cells: Vec<Rect>,
    /// Picture box of each cell (live previews only).
    pub shots: Vec<Rect>,
    pub empty: Option<Rect>,
    pub folder: Option<Rect>,
    pub hub: Option<Rect>,
    pub new_win: Option<Rect>,
    pub close_all: Option<Rect>,
}

/// The open popover; its window is created once and hidden when closed.
#[derive(Default)]
pub struct Popover {
    pub open: Option<PopKind>,
    pub hover_opened: bool,
    layered: LayeredSurface,
    shadow: Option<BakedShadow>,
    pub items: Vec<PopItem>,
    pub scroll: usize,
    title: String,
    folder: Option<String>,
    layout: Option<PopoverLayout>,
    hits: Vec<(Rect, PopHit)>,
    hover: Option<PopHit>,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    press: Option<(PopHit, POINT)>,
    pub glide: SelectionPill,
    /// App icon shown on window preview rows.
    icon: Option<aether_ui::icons::CachedIcon>,
    thumbs: Thumbs,
}

/// Places a card of `(dip_w, dip_h)` next to the Dock body (`dock`, physical) on the inner side,
/// centred on `anchor` (physical) and kept inside `work`.
fn place_card(dip_w: f32, dip_h: f32, dock: RECT, anchor: RECT, work: RECT, dpi: u32, pos: DockPosition) -> ((i32, i32), (i32, i32)) {
    let scale = dpi.max(96) as f32 / 96.0;
    let (pw, ph) = ((dip_w * scale).round() as i32, (dip_h * scale).round() as i32);
    let gap = (POP_OFFSET * scale).round() as i32;
    let (cx, cy) = ((anchor.left + anchor.right) / 2, (anchor.top + anchor.bottom) / 2);
    let (x, y) = match pos {
        DockPosition::Bottom => (cx - pw / 2, dock.top - gap - ph),
        DockPosition::Left => (dock.right + gap, cy - ph / 2),
        DockPosition::Right => (dock.left - gap - pw, cy - ph / 2),
    };
    let x = x.clamp(work.left, (work.right - pw).max(work.left));
    let y = y.clamp(work.top, (work.bottom - ph).max(work.top));
    ((x, y), (pw, ph))
}

/// Stack popover: a title, up to 3×3 cells (or an empty state) and a footer.
pub fn popover_layout(n: usize, dock: RECT, anchor: RECT, work: RECT, dpi: u32, pos: DockPosition, folder: bool) -> PopoverLayout {
    let shown = n.min(POP_MAX);
    let rows = shown.div_ceil(POP_COLS).max(1);
    let dip_w = 2.0 * POP_PAD + POP_COLS as f32 * POP_CELL.0 + (POP_COLS - 1) as f32 * POP_GAP;
    let title = Rect::new(POP_PAD, POP_PAD, dip_w - 2.0 * POP_PAD, POP_HEAD);
    let top = title.bottom() + 8.0;
    let cells = (0..shown)
        .map(|i| {
            let (row, col) = (i / POP_COLS, i % POP_COLS);
            Rect::new(POP_PAD + col as f32 * (POP_CELL.0 + POP_GAP), top + row as f32 * (POP_CELL.1 + POP_GAP), POP_CELL.0, POP_CELL.1)
        })
        .collect();
    let body_h = rows as f32 * POP_CELL.1 + (rows - 1) as f32 * POP_GAP;
    let empty = (shown == 0).then(|| Rect::new(POP_PAD, top, dip_w - 2.0 * POP_PAD, body_h));
    let foot_y = top + body_h + 8.0;
    let dip_h = foot_y + POP_FOOT + POP_PAD;
    let (origin, phys) = place_card(dip_w, dip_h, dock, anchor, work, dpi, pos);
    PopoverLayout {
        dip_w,
        dip_h,
        origin,
        phys,
        title,
        cells,
        shots: Vec::new(),
        empty,
        folder: folder.then(|| Rect::new(POP_PAD, foot_y, POP_BTN_W, POP_FOOT)),
        hub: Some(Rect::new(dip_w - POP_PAD - POP_BTN_W, foot_y, POP_BTN_W, POP_FOOT)),
        new_win: None,
        close_all: None,
    }
}

/// Live previews side by side at a bottom Dock, stacked at a side one; `None` when `n` windows do
/// not fit beside the Dock.
pub fn gallery_layout(n: usize, dock: RECT, anchor: RECT, work: RECT, dpi: u32, pos: DockPosition) -> Option<PopoverLayout> {
    if n == 0 || n > SHOT_MAX {
        return None;
    }
    let scale = dpi.max(96) as f32 / 96.0;
    let gap = POP_OFFSET;
    let room = match pos {
        DockPosition::Bottom => (work.right - work.left, dock.top - work.top),
        DockPosition::Left => (work.right - dock.right, work.bottom - work.top),
        DockPosition::Right => (dock.left - work.left, work.bottom - work.top),
    };
    let room = (room.0 as f32 / scale - gap, room.1 as f32 / scale - gap);
    let cell = (SHOT.0 + 2.0 * SHOT_PAD, SHOT_TITLE + SHOT.1 + 2.0 * SHOT_PAD);
    let size = |cols: usize, rows: usize| {
        (
            2.0 * SHOT_PAD + cols as f32 * (cell.0 + SHOT_GAP) - SHOT_GAP,
            2.0 * SHOT_PAD + rows as f32 * (cell.1 + SHOT_GAP) - SHOT_GAP,
        )
    };
    let fits = |cols: usize| {
        let (w, h) = size(cols, n.div_ceil(cols));
        w <= room.0 && h <= room.1
    };
    // One row at the bottom, one column at the side, folded only as far as needed.
    let cols = match pos {
        DockPosition::Bottom => (1..=n.min(5)).rev().find(|c| fits(*c)),
        _ => (n.div_ceil(4)..=n).find(|c| fits(*c)),
    }?;
    let (dip_w, dip_h) = size(cols, n.div_ceil(cols));
    let cells: Vec<Rect> = (0..n)
        .map(|i| {
            let (row, col) = ((i / cols) as f32, (i % cols) as f32);
            Rect::new(SHOT_PAD + col * (cell.0 + SHOT_GAP), SHOT_PAD + row * (cell.1 + SHOT_GAP), cell.0, cell.1)
        })
        .collect();
    let shots = cells.iter().map(|c| Rect::new(c.x + SHOT_PAD, c.y + SHOT_PAD + SHOT_TITLE, SHOT.0, SHOT.1)).collect();
    let (origin, phys) = place_card(dip_w, dip_h, dock, anchor, work, dpi, pos);
    Some(PopoverLayout {
        dip_w,
        dip_h,
        origin,
        phys,
        title: Rect::new(0.0, 0.0, 0.0, 0.0),
        cells,
        shots,
        empty: None,
        folder: None,
        hub: None,
        new_win: None,
        close_all: None,
    })
}

/// Live previews when they fit, else the list.
fn windows_layout(n: usize, dock: RECT, anchor: RECT, work: RECT, dpi: u32, pos: DockPosition) -> PopoverLayout {
    gallery_layout(n, dock, anchor, work, dpi, pos).unwrap_or_else(|| picker_layout(n, dock, anchor, work, dpi, pos))
}

fn window_items(g: &DockGroup) -> Vec<PopItem> {
    g.windows
        .iter()
        .map(|w| PopItem {
            path: String::new(),
            hwnd: w.hwnd,
            name: w.title.trim().to_string(),
            is_active: w.is_active,
            is_minimized: w.is_minimized,
            thumb: None,
        })
        .collect()
}

/// Window preview card: header, up to `ROW_MAX` visible 48 DIP rows (scrollable when more), and footer.
pub fn picker_layout(n: usize, dock: RECT, anchor: RECT, work: RECT, dpi: u32, pos: DockPosition) -> PopoverLayout {
    let shown = n.min(ROW_MAX);
    let title = Rect::new(POP_PAD, POP_PAD, ROW_W - 2.0 * POP_PAD, POP_HEAD);
    let top = title.bottom() + 6.0;
    let cells = (0..shown).map(|i| Rect::new(8.0, top + i as f32 * ROW_H, ROW_W - 16.0, ROW_H)).collect();
    let foot_y = top + shown as f32 * ROW_H + 8.0;
    let dip_h = foot_y + POP_FOOT + POP_PAD;
    let (origin, phys) = place_card(ROW_W, dip_h, dock, anchor, work, dpi, pos);
    PopoverLayout {
        dip_w: ROW_W,
        dip_h,
        origin,
        phys,
        title,
        cells,
        shots: Vec::new(),
        empty: None,
        folder: None,
        hub: None,
        new_win: Some(Rect::new(POP_PAD, foot_y, 110.0, POP_FOOT)),
        close_all: (n > 1).then(|| Rect::new(ROW_W - POP_PAD - 96.0, foot_y, 96.0, POP_FOOT)),
    }
}

pub fn popover_open() -> bool {
    with_dock(|s| s.pop.open.is_some()).unwrap_or(false)
}

pub fn open_kind() -> Option<PopKind> {
    with_dock(|s| s.pop.open).flatten()
}

pub fn is_hover_opened() -> bool {
    with_dock(|s| s.pop.open.is_some() && s.pop.hover_opened).unwrap_or(false)
}

pub fn pop_hwnd() -> HWND {
    window::host().pop.get()
}

/// Destroys the dock popover window on shell teardown before OLE / COM uninitializes.
pub fn destroy_window() {
    let raw = window::host().pop.replace(HWND::default()).0 as isize;
    if raw != 0 {
        // SAFETY: own layered popup window created on the UI thread.
        unsafe {
            let _ = DestroyWindow(HWND(raw as *mut _));
        }
    }
}

fn ensure_pop_hwnd() -> HWND {
    let raw = pop_hwnd().0 as isize;
    if raw != 0 {
        return HWND(raw as *mut _);
    }
    // SAFETY: registers and creates the no-activate layered popover once on the UI thread.
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return HWND::default() };
        let class = w!("AetherShellDockStack");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(pop_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            w!("AetherShell Dock popover"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            return HWND::default();
        };
        crate::d2d::apply_dwm_style(hwnd, false);
        window::host().pop.set(hwnd);
        hwnd
    }
}

/// Stable bitmap key for a capture thumbnail (distinct from icon ids).
pub fn thumb_key(path: &str, mtime: u64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.bytes().chain(mtime.to_le_bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h | (1 << 63)
}

/// Screenshots newest first (`shared.shots`).
fn shots_newest() -> Vec<ScreenshotItem> {
    let mut v: Vec<ScreenshotItem> = app::shared().shots.lock().as_ref().clone();
    v.sort_by(|a, b| b.modified_epoch.cmp(&a.modified_epoch));
    v
}

/// Whether the Screenshots folder holds any capture (B7: the stack hides while empty).
pub fn screenshots_nonempty() -> bool {
    !app::shared().shots.lock().is_empty()
}

/// Allocation-free fingerprint of everything the stack tiles draw from: the newest screenshot,
/// the newest downloads and the newest reported capture.
pub fn art_fingerprint(reported_shot: Option<&String>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(newest) = app::shared().shots.lock().iter().max_by_key(|i| i.modified_epoch) {
        (newest.modified_epoch, newest.path.as_str()).hash(&mut h);
    }
    reported_shot.hash(&mut h);
    h.finish()
}

fn newest_download() -> Option<String> {
    app::shared().files.lock().recent_downloads.iter().find(|e| !e.is_dir).map(|e| e.path.clone())
}

fn stack_items(kind: StackKind) -> Vec<PopItem> {
    match kind {
        StackKind::Screenshots => shots_newest()
            .into_iter()
            .take(POP_MAX)
            .map(|i| PopItem {
                thumb: (i.thumb_width > 0 && i.thumb_height > 0).then(|| BitmapData {
                    key: thumb_key(&i.path, i.modified_epoch),
                    width: i.thumb_width,
                    height: i.thumb_height,
                    bgra: i.thumb_bgra.clone(),
                }),
                path: i.path,
                hwnd: 0,
                name: i.name,
                is_active: false,
                is_minimized: false,
            })
            .collect(),
        StackKind::Downloads => app::shared()
            .files
            .lock()
            .recent_downloads
            .iter()
            .filter(|e| !e.is_dir)
            .take(POP_MAX)
            .map(|e| PopItem {
                path: e.path.clone(),
                hwnd: 0,
                name: e.name.clone(),
                is_active: false,
                is_minimized: false,
                thumb: None,
            })
            .collect(),
    }
}

/// Newest capture of a stack: the watcher's last report, else the newest scanned file.
pub fn latest_path(reported: Option<&String>, kind: StackKind) -> Option<String> {
    reported.cloned().or_else(|| match kind {
        StackKind::Screenshots => shots_newest().into_iter().next().map(|i| i.path),
        StackKind::Downloads => newest_download(),
    })
}

fn known_downloads() -> Option<String> {
    static DIR: OnceLock<Option<String>> = OnceLock::new();
    DIR.get_or_init(|| {
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
        // SAFETY: the returned PWSTR is CoTaskMemAlloc'd and freed right after copying it.
        unsafe {
            let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s.filter(|s| !s.is_empty())
        }
    })
    .clone()
}

pub fn stack_folder(kind: StackKind, cfg: &aether_types::Config) -> Option<String> {
    let set = |d: Option<&str>| d.map(str::trim).filter(|d| !d.is_empty()).map(String::from);
    match kind {
        StackKind::Screenshots => set(Some(cfg.screenshots_dir.as_str()))
            .or_else(|| aether_system::resolve_screenshots_dir().map(|p| p.to_string_lossy().into_owned())),
        StackKind::Downloads => set(cfg.media.downloads_dir.as_deref()).or_else(known_downloads),
    }
}

pub fn copy_path(kind: StackKind, path: String) {
    let shared = app::shared();
    match kind {
        StackKind::Screenshots => shared.run(move || aether_system::copy_image_to_clipboard(&path).map(|_| "Image copied".into())),
        StackKind::Downloads => shared.run(move || ole_drag::copy_files_to_clipboard(None, &[path]).map(|_| "File copied".into())),
    }
}

fn short_name(name: &str, max: usize) -> String {
    if name.chars().count() <= max {
        return name.to_string();
    }
    let mut s: String = name.chars().take(max.saturating_sub(1)).collect();
    s.push('\u{2026}');
    s
}

/// Cancels any pending hover-close timer on the popover.
pub fn cancel_hover_close() {
    let hwnd = pop_hwnd();
    if !hwnd.is_invalid() {
        app::stop_timer(hwnd, TIMER_HOVER_CLOSE);
    }
}

fn cursor_on_card(hwnd: HWND) -> bool {
    let (mut pt, mut rc) = (POINT::default(), RECT::default());
    // SAFETY: stateless queries on the own popover.
    unsafe { GetCursorPos(&mut pt).is_ok() && GetWindowRect(hwnd, &mut rc).is_ok() && pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom }
}

/// Schedules closing a hover-opened window preview after `HOVER_CLOSE_MS` grace (allows gliding
/// smoothly between the Dock tile and the preview card across the 8 DIP gap).
pub fn schedule_hover_close() {
    if !is_hover_opened() {
        return;
    }
    let hwnd = pop_hwnd();
    if !hwnd.is_invalid() {
        // SAFETY: one-shot timer on own popover window.
        unsafe {
            SetTimer(Some(hwnd), TIMER_HOVER_CLOSE, HOVER_CLOSE_MS, None);
        }
    }
}

/// A click on a stack or app tile opens its popover (sticky until dismissed), or closes it when open.
pub fn toggle(kind: PopKind) {
    let open = open_kind();
    let was_hover = is_hover_opened();
    if open == Some(kind) && was_hover {
        // Clicking the tile whose preview is already hover-open promotes it to sticky (no flicker).
        cancel_hover_close();
        with_dock(|s| s.pop.hover_opened = false);
        return;
    }
    close(true);
    if open != Some(kind) {
        open_popover(kind, false);
    }
}

/// Opens (or seamlessly retargets) the Window Preview Card on hover of a running app tile.
pub fn open_windows_hover(key: TileKey) {
    cancel_hover_close();
    if open_kind() == Some(PopKind::Windows(key)) {
        return;
    }
    let has_windows = with_dock(|s| s.group(key).is_some_and(|g| g.is_running())).unwrap_or(false);
    if !has_windows {
        return;
    }
    let already_open = popover_open();
    if already_open {
        // Switching between two running tiles: keep the Dock hold balanced without flickering hide/show.
        open_popover_retarget(PopKind::Windows(key), true);
    } else {
        open_popover(PopKind::Windows(key), true);
    }
}

/// Refreshes an already-open `PopKind::Windows(key)` card in place after live window changes.
/// Closes cleanly only when the app has no remaining windows.
pub fn refresh_windows(key: TileKey) {
    if open_kind() != Some(PopKind::Windows(key)) {
        return;
    }
    let items: Option<(Vec<PopItem>, String)> = with_dock(|s| {
        let g = s.group(key)?;
        if g.windows.is_empty() {
            return None;
        }
        Some((window_items(g), g.display_name.clone()))
    })
    .flatten();
    let Some((items, title)) = items else {
        close(true);
        return;
    };
    let ok = with_dock(|s| {
        let g = s.geom.as_ref()?;
        let (_, m) = g.tile(key)?;
        let anchor = g.to_screen(s.origin, g.icon_rect(m, 0.0));
        let dock_rc = g.to_screen(s.origin, g.body);
        let work = s.monitor.work;
        let max_scroll = items.len().saturating_sub(ROW_MAX);
        s.pop.scroll = s.pop.scroll.min(max_scroll);
        s.pop.layout = Some(windows_layout(items.len(), dock_rc, anchor, work, s.monitor.dpi, g.pos));
        s.pop.items = items;
        s.pop.title = title;
        Some(())
    })
    .flatten();
    if ok.is_some() {
        paint();
    } else {
        close(true);
    }
}

fn open_popover(kind: PopKind, hover_opened: bool) {
    if !populate_popover(kind, hover_opened) {
        return;
    }
    let hwnd = ensure_pop_hwnd();
    if hwnd.is_invalid() {
        return;
    }
    window::hold(true);
    paint();
    // SAFETY: own no-activate popover window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    window::repaint();
}

fn open_popover_retarget(kind: PopKind, hover_opened: bool) {
    if !populate_popover(kind, hover_opened) {
        close(true);
        return;
    }
    paint();
    window::repaint();
}

fn populate_popover(kind: PopKind, hover_opened: bool) -> bool {
    let cfg = app::config();
    let (items, title, folder, icon_ident) = match kind {
        PopKind::Stack(k) => (stack_items(k), k.label().to_string(), stack_folder(k, &cfg), None),
        PopKind::Windows(key) => {
            let Some(g) = with_dock(|s| s.group(key).cloned()).flatten() else { return false };
            if g.windows.is_empty() {
                return false;
            }
            (window_items(&g), g.display_name.clone(), None, Some(g.identity()))
        }
    };
    let animate = window::animate();
    with_dock(|s| {
        let g = s.geom.as_ref()?;
        let tile = match kind {
            PopKind::Stack(k) => TileKey::Stack(k),
            PopKind::Windows(k) => k,
        };
        let (_, m) = g.tile(tile)?;
        let anchor = g.to_screen(s.origin, g.icon_rect(m, 0.0));
        let dock_rc = g.to_screen(s.origin, g.body);
        let work = s.monitor.work;
        let layout = match kind {
            PopKind::Stack(_) => popover_layout(items.len(), dock_rc, anchor, work, s.monitor.dpi, g.pos, folder.is_some()),
            PopKind::Windows(_) => windows_layout(items.len(), dock_rc, anchor, work, s.monitor.dpi, g.pos),
        };
        if let PopKind::Stack(k) = kind {
            s.stacks[k.index()].unseen = 0;
        }
        let px = (24.0 * s.monitor.scale()).round() as u32;
        let icon = icon_ident.and_then(|id| match s.icons.slot(&id, aether_ui::icons::px_bucket(px)).cloned() {
            Some(aether_ui::icons::Slot::Ready(i)) => Some(i),
            _ => match s.icons.slot(&id, aether_ui::icons::px_bucket((s.geom.as_ref()?.icon * s.monitor.scale()).round() as u32)).cloned() {
                Some(aether_ui::icons::Slot::Ready(i)) => Some(i),
                _ => None,
            },
        });
        let p = &mut s.pop;
        p.open = Some(kind);
        p.hover_opened = hover_opened;
        p.items = items;
        p.scroll = 0;
        p.title = title;
        p.folder = folder;
        p.layout = Some(layout);
        p.hits.clear();
        p.hover = None;
        p.mouse = None;
        p.tracking = false;
        p.press = None;
        p.glide = SelectionPill::default();
        p.glide.set_animate(animate);
        p.icon = icon;
        Some(())
    })
    .flatten()
    .is_some()
}

/// Hides the popover; `release` drops the Dock's hold (skipped while the Dock hides).
pub fn close(release: bool) {
    cancel_hover_close();
    let was_open = with_dock(|s| {
        let open = s.pop.open.take().is_some();
        if open {
            s.pop.thumbs.clear();
            s.pop.hover_opened = false;
            s.pop.layered.reset();
            s.pop.items.clear();
            s.pop.scroll = 0;
            s.pop.hits.clear();
            s.pop.hover = None;
            s.pop.press = None;
            s.pop.icon = None;
        }
        open
    })
    .unwrap_or(false);
    if !was_open {
        return;
    }
    let hwnd = pop_hwnd();
    if !hwnd.is_invalid() {
        // SAFETY: own popover window.
        unsafe {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    if release {
        window::hold(false);
    }
}

fn highlight(layout: Option<&PopoverLayout>, hover: Option<PopHit>, scroll: usize) -> Option<Rect> {
    let idx = match hover? {
        PopHit::Item(i) | PopHit::Minimize(i) | PopHit::Close(i) => i.checked_sub(scroll)?,
        PopHit::Folder | PopHit::Hub | PopHit::NewWindow | PopHit::CloseAll => return None,
    };
    let out = if layout?.shots.is_empty() { -2.0 } else { 0.0 };
    layout?.cells.get(idx).map(|r| r.inset(out, out))
}

/// Steps the hover glide; `true` while it moves.
pub fn step(dt: f32) -> bool {
    with_dock(|s| s.pop.open.is_some() && s.pop.glide.step(dt)).unwrap_or(false)
}

pub fn paint() {
    let hwnd = pop_hwnd();
    if hwnd.is_invalid() {
        return;
    }
    let cfg = app::config();
    let tokens = DesignTokens::from_config(&cfg);
    app::with_app(|a| with_dock(|s| draw(a.gfx.ui(), s, hwnd, &tokens)));
}

/// Draws the open popover into its window.
fn draw(gfx: &aether_ui::gfx::Gfx, s: &mut window::DockState, hwnd: HWND, tokens: &DesignTokens) {
    let (Some(kind), Some(l)) = (s.pop.open, s.pop.layout.clone()) else { return };
    let dpi = s.monitor.dpi;
    let scale = s.monitor.scale();
    let m = BAKED_MARGIN_DIP;
    let card = Rect::new(m, m, l.dip_w, l.dip_h);
    let mouse = s.pop.mouse.map(|(x, y)| (x + m, y + m));
    let mut c: Canvas<PopHit> = Canvas::new(tokens.clone(), mouse);
    let pal = c.pal;
    let r_surf = 12.0f32.min(0.4 * card.w.min(card.h));
    let radius_px = (r_surf * scale).round() as i32;
    let strength = tokens.shadow_strength;
    let stale = s.pop.shadow.as_ref().is_none_or(|b| b.margin_px() != aether_ui::shadow::baked_margin_px(dpi));
    if stale {
        s.pop.shadow = Some(BakedShadow::new(radius_px, dpi, strength));
    }
    if let Some(b) = &s.pop.shadow {
        for cmd in b.cmds(card) {
            c.push(cmd);
        }
    }
    c.fill(card, r_surf, tokens.surface_hi);
    c.stroke(card, r_surf, pal.border, 1.0);
    let at = |r: Rect| Rect::new(r.x + m, r.y + m, r.w, r.h);

    // Live pictures follow the layout; DWM draws them above everything painted here.
    let edge = (m * scale).round();
    let boxes: Vec<(isize, RECT)> = l
        .shots
        .iter()
        .zip(&s.pop.items)
        .filter(|(_, i)| !i.is_minimized)
        .map(|(r, i)| {
            let px = |v: f32| (v * scale + edge).round() as i32;
            (i.hwnd, RECT { left: px(r.x), top: px(r.y), right: px(r.right()), bottom: px(r.bottom()) })
        })
        .collect();
    s.pop.thumbs.sync(hwnd, &boxes);

    // Header
    let tr_head = at(l.title);
    match kind {
        PopKind::Windows(_) if !l.shots.is_empty() => {}
        PopKind::Windows(_) => {
            let mut x = tr_head.x;
            if let Some(icon) = s.pop.icon.clone() {
                let ic = Rect::new(x, tr_head.y + (tr_head.h - 18.0) * 0.5, 18.0, 18.0);
                c.bitmap(ic, icon.id, icon.width, icon.height, icon.bgra);
                x = ic.right() + 8.0;
            }
            let count_str = match s.pop.items.len() {
                1 => "1 window".to_string(),
                n => format!("{n} windows"),
            };
            let count_r = Rect::new(tr_head.right() - 84.0, tr_head.y, 84.0, tr_head.h);
            c.text(Rect::new(x, tr_head.y, (count_r.x - x - 6.0).max(40.0), tr_head.h), s.pop.title.as_str(), FontRole::BodyBold, pal.text, Align::Left);
            c.text(count_r, count_str, FontRole::Small, pal.muted, Align::Right);
        }
        PopKind::Stack(_) => {
            c.text(tr_head, s.pop.title.as_str(), FontRole::BodyBold, pal.text, Align::Left);
        }
    }

    if let Some(g) = s.pop.glide.rect() {
        c.fill(at(g), POP_CELL_R, pal.pill_hover);
    }
    let icon_px = aether_ui::icons::px_bucket((32.0 * scale).round() as u32);
    let items = s.pop.items.clone();
    let scroll = s.pop.scroll;
    let hover_hit = s.pop.hover;
    for (vis_i, cell) in l.cells.iter().enumerate() {
        let idx = if matches!(kind, PopKind::Windows(_)) { scroll + vis_i } else { vis_i };
        let Some(item) = items.get(idx) else { continue };
        let cell_c = at(*cell);
        match kind {
            PopKind::Windows(_) if !l.shots.is_empty() => {
                let shot = at(l.shots[vis_i]);
                let live = s.pop.thumbs.at(item.hwnd).map(|r| {
                    let dip = |v: i32| v as f32 / scale;
                    Rect::new(dip(r.left), dip(r.top), dip(r.right - r.left), dip(r.bottom - r.top))
                });
                draw_shot(&mut c, item, idx, cell_c, shot, live, s.pop.icon.as_ref(), hover_hit);
            }
            PopKind::Windows(_) => {
                let row_hovered = matches!(hover_hit, Some(PopHit::Item(i) | PopHit::Minimize(i) | PopHit::Close(i)) if i == idx);
                if item.is_active && !row_hovered {
                    c.fill(cell_c, POP_CELL_R, ThemePalette::with_alpha(pal.accent, 0x1A));
                }
                // Left status accent bar (active = accent, open = border, minimized = muted)
                let bar_r = Rect::new(cell_c.x + 4.0, cell_c.y + 10.0, 3.0, cell_c.h - 20.0);
                let bar_col = if item.is_active {
                    pal.accent
                } else if item.is_minimized {
                    ThemePalette::with_alpha(pal.muted, 0x60)
                } else {
                    ThemePalette::with_alpha(pal.text, 0x55)
                };
                c.fill(bar_r, 1.2, bar_col);

                // Action buttons on right edge (Minimize/Restore + Close)
                let btn_s = 28.0;
                let btn_y = cell_c.y + (cell_c.h - btn_s) * 0.5;
                let close_r = Rect::new(cell_c.right() - btn_s - 6.0, btn_y, btn_s, btn_s);
                let min_r = Rect::new(close_r.x - btn_s - 4.0, btn_y, btn_s, btn_s);

                let text_x = bar_r.right() + 10.0;
                let text_w = (min_r.x - text_x - 8.0).max(40.0);
                let title_r = Rect::new(text_x, cell_c.y + 6.0, text_w, 19.0);
                let sub_r = Rect::new(text_x, cell_c.y + 25.0, text_w, 16.0);
                let name = if item.name.is_empty() { "Untitled window".to_string() } else { short_name(&item.name, 36) };
                let title_role = if item.is_active { FontRole::BodyBold } else { FontRole::Body };
                let title_ink = if item.is_minimized { pal.muted } else { pal.text };
                c.text(title_r, name, title_role, title_ink, Align::Left);
                let (status, status_ink) = if item.is_active {
                    ("Active", pal.accent)
                } else if item.is_minimized {
                    ("Minimized", pal.muted)
                } else {
                    ("Open", pal.muted)
                };
                c.text(sub_r, status, FontRole::Small, status_ink, Align::Left);

                // Draw row action controls (always clickable, highlighted cleanly on hover)
                let min_hov = hover_hit == Some(PopHit::Minimize(idx));
                if min_hov {
                    c.fill(min_r, 6.0, tokens.control_hi);
                }
                let min_glyph = if item.is_minimized { "\u{E923}" } else { "\u{E921}" };
                let min_ink = if min_hov || row_hovered { pal.text } else { pal.muted };
                c.text(min_r, min_glyph, FontRole::Icon, min_ink, Align::Center);

                let close_hov = hover_hit == Some(PopHit::Close(idx));
                if close_hov {
                    c.fill(close_r, 6.0, ThemePalette::with_alpha(pal.crit, 0x38));
                }
                let close_ink = if close_hov { pal.crit } else if row_hovered { pal.text } else { pal.muted };
                c.text(close_r, "\u{E711}", FontRole::Icon, close_ink, Align::Center);

                // Register row hit first, then action buttons on top (hit_test checks reverse order!)
                c.hit(cell_c, PopHit::Item(idx));
                c.hit(min_r, PopHit::Minimize(idx));
                c.hit(close_r, PopHit::Close(idx));
            }
            PopKind::Stack(_) => {
                match item.thumb.clone() {
                    Some(b) => c.bitmap_rounded(cell_c, POP_CELL_R, b),
                    None => {
                        c.fill(cell_c, POP_CELL_R, pal.pill_bg);
                        let ic = Rect::new(cell_c.x + (cell_c.w - 32.0) * 0.5, cell_c.y + 8.0, 32.0, 32.0);
                        let ident = format!("file:{}", item.path.to_ascii_lowercase());
                        let path = item.path.clone();
                        match window::cached_icon(&mut s.icons, &ident, icon_px, || dock_icons::file_icon_job(path)) {
                            Some(icon) => c.bitmap(ic, icon.id, icon.width, icon.height, icon.bgra),
                            None => c.text(ic, "\u{E8A5}", FontRole::Icon, pal.muted, Align::Center),
                        }
                        let label = Rect::new(cell_c.x + 6.0, cell_c.y + 44.0, cell_c.w - 12.0, 20.0);
                        c.text(label, short_name(&item.name, 18), FontRole::Small, pal.text, Align::Center);
                    }
                }
                c.hit(cell_c, PopHit::Item(idx));
            }
        }
    }
    // Scroll hint bar when > ROW_MAX windows
    if matches!(kind, PopKind::Windows(_)) && l.shots.is_empty() && items.len() > ROW_MAX {
        if let (Some(first), Some(last)) = (l.cells.first(), l.cells.last()) {
            let track_y = first.y + m;
            let track_h = last.bottom() - first.y;
            let ratio = ROW_MAX as f32 / items.len() as f32;
            let thumb_h = (track_h * ratio).max(20.0);
            let max_scroll = (items.len() - ROW_MAX).max(1) as f32;
            let thumb_y = track_y + (track_h - thumb_h) * (scroll as f32 / max_scroll);
            c.fill(Rect::new(card.right() - 5.0, thumb_y, 3.0, thumb_h), 1.2, ThemePalette::with_alpha(pal.muted, 0x90));
        }
    }
    if let (Some(e), PopKind::Stack(k)) = (l.empty, kind) {
        let e = at(e);
        c.text(Rect::new(e.x, e.y + 8.0, e.w, 28.0), k.glyph(), FontRole::Icon, pal.muted, Align::Center);
        c.text(Rect::new(e.x, e.y + 40.0, e.w, 20.0), k.empty_text(), FontRole::Small, pal.muted, Align::Center);
    }
    let button = |c: &mut Canvas<PopHit>, r: Rect, label: &str, hit: PopHit, ink: u32, danger: bool| {
        let r = at(r);
        if c.hovered(&r) {
            let bg = if danger { ThemePalette::with_alpha(pal.crit, 0x2E) } else { pal.pill_hover };
            c.fill(r, 8.0, bg);
        }
        c.text(r, label, FontRole::Body, if danger && c.hovered(&r) { pal.crit } else { ink }, Align::Center);
        c.hit(r, hit);
    };
    if let Some(f) = l.folder {
        button(&mut c, f, "Open folder", PopHit::Folder, pal.text, false);
    }
    if let Some(h) = l.hub {
        button(&mut c, h, "Open Captures", PopHit::Hub, pal.accent, false);
    }
    if let Some(nw) = l.new_win {
        button(&mut c, nw, "New window", PopHit::NewWindow, pal.text, false);
    }
    if let Some(ca) = l.close_all {
        button(&mut c, ca, "Close all", PopHit::CloseAll, pal.muted, true);
    }
    let mp = (m * scale).round() as i32;
    let (pw, ph) = (l.phys.0 + 2 * mp, l.phys.1 + 2 * mp);
    let frame = Frame { pos: Some((l.origin.0 - mp, l.origin.1 - mp)), ..Frame::new(pw, ph, dpi, tokens, &c.cmds) };
    let _ = s.pop.layered.present(gfx, hwnd, &frame);
    // Hits are card-local.
    s.pop.hits = c.hits.into_iter().map(|(r, h)| (Rect::new(r.x - m, r.y - m, r.w, r.h), h)).collect();
}

/// One live preview cell: title, a close button while the pointer is on it, and the picture (or
/// the app icon for a minimized window, which has none).
#[allow(clippy::too_many_arguments)]
fn draw_shot(
    c: &mut Canvas<PopHit>,
    item: &PopItem,
    idx: usize,
    cell: Rect,
    shot: Rect,
    live: Option<Rect>,
    icon: Option<&aether_ui::icons::CachedIcon>,
    hover: Option<PopHit>,
) {
    let pal = c.pal;
    let on = matches!(hover, Some(PopHit::Item(i) | PopHit::Close(i)) if i == idx);
    if item.is_active && !on {
        c.fill(cell, POP_CELL_R, ThemePalette::with_alpha(pal.text, 0x14));
    }
    let head = Rect::new(shot.x, cell.y + 4.0, shot.w, SHOT_TITLE);
    let close = Rect::new(head.right() - SHOT_TITLE + 4.0, head.y, SHOT_TITLE, SHOT_TITLE);
    let title_w = if on { close.x - head.x - 4.0 } else { head.w };
    let name = if item.name.is_empty() { "Untitled window".to_string() } else { item.name.clone() };
    let ink = if item.is_minimized { pal.muted } else { pal.text };
    c.text(Rect::new(head.x, head.y, title_w, head.h), name, if item.is_active { FontRole::BodyBold } else { FontRole::Body }, ink, Align::Left);
    match live {
        // A hairline keeps a white window apart from a white card.
        Some(r) => {
            let px = 1.0;
            c.stroke(r.inset(-px * 0.5, -px * 0.5), 0.0, pal.border, px);
        }
        None => {
            c.fill(shot, POP_CELL_R, pal.pill_bg);
            let ic = Rect::new(shot.x + (shot.w - 32.0) * 0.5, shot.y + (shot.h - 32.0) * 0.5 - if item.is_minimized { 10.0 } else { 0.0 }, 32.0, 32.0);
            if let Some(i) = icon {
                c.bitmap(ic, i.id, i.width, i.height, i.bgra.clone());
            }
            if item.is_minimized {
                c.text(Rect::new(shot.x, ic.bottom() + 6.0, shot.w, 18.0), "Minimized", FontRole::Small, pal.muted, Align::Center);
            }
        }
    }
    c.hit(cell, PopHit::Item(idx));
    if on {
        let hot = hover == Some(PopHit::Close(idx));
        if hot {
            c.fill(close, 6.0, ThemePalette::with_alpha(pal.crit, 0x38));
        }
        c.text(close, "\u{E711}", FontRole::Icon, if hot { pal.crit } else { pal.text }, Align::Center);
    }
    c.hit(close, PopHit::Close(idx));
}

fn hit_at(lp: LPARAM) -> Option<PopHit> {
    with_dock(|s| {
        let (x, y) = app::mouse_dip(lp, s.monitor.scale());
        let m = BAKED_MARGIN_DIP;
        aether_ui::scene::hit_test(&s.pop.hits, (x - m, y - m))
    })
    .flatten()
}

fn mouse_move(hwnd: HWND, lp: LPARAM) {
    cancel_hover_close();
    let mut cur = POINT::default();
    // SAFETY: stateless metric / cursor queries.
    let drag_px = unsafe {
        let _ = GetCursorPos(&mut cur);
        GetSystemMetrics(SM_CXDRAG).max(4)
    };
    let res = with_dock(|s| {
        let (x, y) = app::mouse_dip(lp, s.monitor.scale());
        let m = BAKED_MARGIN_DIP;
        let pt = (x - m, y - m);
        s.pop.mouse = Some(pt);
        let first = !s.pop.tracking;
        s.pop.tracking = true;
        if let (Some((PopHit::Item(i), p0)), Some(PopKind::Stack(_))) = (s.pop.press, s.pop.open) {
            if (cur.x - p0.x).abs() > drag_px || (cur.y - p0.y).abs() > drag_px {
                s.pop.press = None;
                return (first, false, s.pop.items.get(i).cloned());
            }
        }
        let next = aether_ui::scene::hit_test(&s.pop.hits, pt);
        let changed = s.pop.hover != next;
        if changed {
            s.pop.hover = next;
            match highlight(s.pop.layout.as_ref(), next, s.pop.scroll) {
                Some(r) => s.pop.glide.to(r),
                None => s.pop.glide.clear(),
            }
        }
        (first, changed, None)
    });
    let Some((first, changed, drag)) = res else { return };
    if first {
        let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
        // SAFETY: struct sized correctly; own window.
        unsafe {
            let _ = TrackMouseEvent(&mut t);
        }
    }
    if let Some(item) = drag {
        return drag_out(hwnd, item);
    }
    if changed {
        window::request_frames();
        paint();
    }
}

/// Native OLE drag of one stack item (copy/link, never move).
fn drag_out(hwnd: HWND, item: PopItem) {
    // SAFETY: own popover window.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
    let fitted = item.thumb.as_ref().and_then(|b| ole_drag::fit_thumb(b.width, b.height, &b.bgra[..], 96));
    let thumb = fitted.as_ref().map(|(w, h, px)| ole_drag::DragThumb { width: *w, height: *h, bgra: px });
    if ole_drag::drag_files_with(&[item.path], thumb) == ole_drag::DragResult::Dropped {
        close(true);
    }
}

fn activate(hit: PopHit) {
    let (kind, item, folder) = with_dock(|s| {
        let idx = match hit {
            PopHit::Item(i) | PopHit::Minimize(i) | PopHit::Close(i) => Some(i),
            _ => None,
        };
        let item = idx.and_then(|i| s.pop.items.get(i).cloned());
        (s.pop.open, item, s.pop.folder.clone())
    })
    .unwrap_or((None, None, None));

    match (hit, kind) {
        (PopHit::Minimize(_), Some(PopKind::Windows(_))) => {
            if let Some(i) = item {
                if i.is_minimized {
                    window::activate_window(i.hwnd);
                } else {
                    window::minimize_window(i.hwnd);
                }
                window::notify_windows_changed();
            }
            return;
        }
        (PopHit::Close(_), Some(PopKind::Windows(key))) => {
            if let Some(i) = item {
                window::close_window(i.hwnd);
                // Optimistically remove the row for instant feedback; WM_DOCK_WINDOWS reconciles.
                let empty = with_dock(|s| {
                    s.pop.items.retain(|w| w.hwnd != i.hwnd);
                    s.pop.items.is_empty()
                })
                .unwrap_or(true);
                if empty {
                    close(true);
                } else {
                    refresh_windows_local(key);
                }
                window::notify_windows_changed();
            }
            return;
        }
        (PopHit::NewWindow, Some(PopKind::Windows(key))) => {
            close(true);
            window::new_window(key);
            return;
        }
        (PopHit::CloseAll, Some(PopKind::Windows(key))) => {
            let hwnds: Vec<isize> = with_dock(|s| {
                s.group(key).map(|g| g.windows.iter().map(|w| w.hwnd).collect()).unwrap_or_default()
            })
            .unwrap_or_default();
            close(true);
            for h in hwnds {
                window::close_window(h);
            }
            window::notify_windows_changed();
            return;
        }
        _ => {}
    }

    close(true);
    match (hit, kind) {
        (PopHit::Item(_), Some(PopKind::Windows(_))) => {
            if let Some(i) = item {
                window::activate_window(i.hwnd);
            }
        }
        (PopHit::Item(_), _) => {
            if let Some(p) = item.map(|i| i.path) {
                window::open_item(p);
            }
        }
        (PopHit::Folder, _) => {
            if let Some(d) = folder {
                crate::app::open_folder(std::path::Path::new(&d));
            }
        }
        (PopHit::Hub, _) => crate::app::open_hub_tab(HubTab::Captures),
        _ => {}
    }
}

fn refresh_windows_local(key: TileKey) {
    let ok = with_dock(|s| {
        let g = s.geom.as_ref()?;
        let (_, m) = g.tile(key)?;
        let anchor = g.to_screen(s.origin, g.icon_rect(m, 0.0));
        let dock_rc = g.to_screen(s.origin, g.body);
        let work = s.monitor.work;
        let max_scroll = s.pop.items.len().saturating_sub(ROW_MAX);
        s.pop.scroll = s.pop.scroll.min(max_scroll);
        s.pop.layout = Some(windows_layout(s.pop.items.len(), dock_rc, anchor, work, s.monitor.dpi, g.pos));
        Some(())
    })
    .flatten();
    if ok.is_some() {
        paint();
    }
}

fn on_wheel(wp: WPARAM) {
    let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16;
    let changed = with_dock(|s| {
        if !matches!(s.pop.open, Some(PopKind::Windows(_))) || s.pop.items.len() <= ROW_MAX {
            return false;
        }
        let max_scroll = s.pop.items.len().saturating_sub(ROW_MAX);
        let next = if delta < 0 {
            (s.pop.scroll + 1).min(max_scroll)
        } else {
            s.pop.scroll.saturating_sub(1)
        };
        let c = next != s.pop.scroll;
        s.pop.scroll = next;
        c
    })
    .unwrap_or(false);
    if changed {
        paint();
    }
}

unsafe extern "system" fn pop_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    window::for_window(hwnd, || dispatch_pop(hwnd, msg, wp, lp))
}

unsafe fn dispatch_pop(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            mouse_move(hwnd, lp);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            on_wheel(wp);
            LRESULT(0)
        }
        WM_MOUSELEAVE_EVT => {
            with_dock(|s| {
                s.pop.tracking = false;
                s.pop.mouse = None;
                s.pop.hover = None;
                s.pop.glide.clear();
            });
            paint();
            if is_hover_opened() {
                schedule_hover_close();
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_HOVER_CLOSE => {
            app::stop_timer(hwnd, TIMER_HOVER_CLOSE);
            if is_hover_opened() {
                // Returning to the tile or moving on the card cancels this timer, so it only fires
                // once the pointer left both, also when it rests on another tile.
                if cursor_on_card(hwnd) {
                    schedule_hover_close();
                } else {
                    close(true);
                    window::resume_label();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let hit = hit_at(lp);
            let mut pt = POINT::default();
            // SAFETY: local out-pointer; own window.
            unsafe {
                let _ = GetCursorPos(&mut pt);
                if hit.is_some() {
                    SetCapture(hwnd);
                }
            }
            with_dock(|s| s.pop.press = hit.map(|h| (h, pt)));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let hit = hit_at(lp);
            let pressed = with_dock(|s| s.pop.press.take()).flatten();
            // SAFETY: own window.
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            if let Some((h, _)) = pressed.filter(|(h, _)| Some(*h) == hit) {
                activate(h);
            }
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            if let Some(PopHit::Item(i) | PopHit::Minimize(i) | PopHit::Close(i)) = hit_at(lp) {
                activate(PopHit::Close(i));
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(PopHit::Item(i) | PopHit::Minimize(i) | PopHit::Close(i)) = hit_at(lp) {
                let item = with_dock(|s| s.pop.open.zip(s.pop.items.get(i).cloned())).flatten();
                match item {
                    Some((PopKind::Stack(kind), it)) => {
                        let fm = app::folder_opener_name(&app::config());
                        window::open_menu(menu::stack_item_menu(kind, &it.path, &fm));
                    }
                    Some((PopKind::Windows(_), it)) => window::open_menu(menu::window_menu(it.hwnd, it.is_minimized)),
                    None => {}
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            with_dock(|s| s.pop.press = None);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_popover_is_a_3x3_grid_beside_the_dock() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let dock = RECT { left: 600, top: 960, right: 1320, bottom: 1030 };
        let anchor = RECT { left: 1100, top: 967, right: 1144, bottom: 1011 };
        let l = popover_layout(14, dock, anchor, work, 96, DockPosition::Bottom, true);
        assert_eq!(l.cells.len(), 9);
        for (i, a) in l.cells.iter().enumerate() {
            assert!(POP_CELL_R <= 0.4 * a.w.min(a.h));
            assert!(a.bottom() < l.hub.unwrap().y);
            for b in &l.cells[i + 1..] {
                assert!(a.intersect(b).filter(|o| o.w > 0.01 && o.h > 0.01).is_none());
            }
        }
        assert!(l.origin.1 + l.phys.1 <= dock.top - POP_OFFSET as i32, "above the Dock");
        assert_eq!(l.origin.0 + l.phys.0 / 2, (anchor.left + anchor.right) / 2, "centred on the tile");
        let none = popover_layout(0, dock, anchor, work, 96, DockPosition::Bottom, false);
        assert!(none.cells.is_empty() && none.empty.is_some() && none.folder.is_none());
        // Side Docks open towards the screen centre.
        let left = RECT { left: 8, top: 300, right: 76, bottom: 800 };
        let tile = RECT { left: 20, top: 700, right: 68, bottom: 748 };
        let s = popover_layout(5, left, tile, work, 144, DockPosition::Left, true);
        assert!(s.origin.0 >= left.right && s.origin.1 + s.phys.1 <= work.bottom);
        assert_eq!(s.phys.0, (s.dip_w * 1.5).round() as i32);
        let right = RECT { left: 1844, top: 300, right: 1912, bottom: 800 };
        let r = popover_layout(5, right, tile, work, 96, DockPosition::Right, true);
        assert!(r.origin.0 + r.phys.0 <= right.left);
    }

    #[test]
    fn live_previews_line_up_with_the_dock_and_give_way_to_the_list() {
        let work = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let left = (RECT { left: 0, top: 40, right: 52, bottom: 1440 }, RECT { left: 10, top: 50, right: 42, bottom: 82 });
        let bottom = (RECT { left: 800, top: 1360, right: 1700, bottom: 1436 }, RECT { left: 1000, top: 1370, right: 1048, bottom: 1418 });
        for (pos, (dock, tile), dpi) in [(DockPosition::Left, left, 96), (DockPosition::Bottom, bottom, 96), (DockPosition::Bottom, bottom, 192), (DockPosition::Left, left, 192)] {
            for n in 1..=SHOT_MAX {
                let l = windows_layout(n, dock, tile, work, dpi, pos);
                if l.shots.is_empty() {
                    assert!(dpi == 192, "{pos:?} {n}: fits at 100%");
                    continue;
                }
                assert_eq!((l.cells.len(), l.shots.len()), (n, n));
                assert!(l.origin.0 >= work.left && l.origin.0 + l.phys.0 <= work.right && l.origin.1 >= work.top && l.origin.1 + l.phys.1 <= work.bottom);
                match pos {
                    DockPosition::Bottom => assert!(l.origin.1 + l.phys.1 <= dock.top, "{n}: above the Dock"),
                    _ => assert!(l.origin.0 >= dock.right, "{n}: beside the Dock"),
                }
                for (i, c) in l.cells.iter().enumerate() {
                    assert!(c.right() <= l.dip_w && c.bottom() <= l.dip_h && c.intersect(&l.shots[i]) == Some(l.shots[i]));
                    assert!(l.cells[i + 1..].iter().all(|o| c.intersect(o).is_none_or(|x| x.w < 0.01 || x.h < 0.01)));
                }
            }
        }
        let cols = |n, pos, (dock, tile): (RECT, RECT)| {
            let l = gallery_layout(n, dock, tile, work, 96, pos).unwrap();
            l.cells.iter().filter(|c| c.y == l.cells[0].y).count()
        };
        assert_eq!((cols(3, DockPosition::Bottom, bottom), cols(3, DockPosition::Left, left)), (3, 1), "along the edge");
        assert!(gallery_layout(SHOT_MAX + 1, bottom.0, bottom.1, work, 96, DockPosition::Bottom).is_none());
        // A short screen lists the windows instead of running off it.
        let low = RECT { left: 0, top: 0, right: 300, bottom: 200 };
        assert!(gallery_layout(4, RECT { left: 0, top: 0, right: 52, bottom: 200 }, left.1, low, 96, DockPosition::Left).is_none());
    }

    /// Shows the real popover of a running app for a moment and saves what DWM put on screen.
    #[test]
    #[ignore = "briefly shows a window on this desktop; needs AETHER_DISPLAY_PROOFS and open apps"]
    fn native_live_previews() {
        use windows::Win32::Graphics::Gdi::*;
        let mut cfg = aether_types::Config { theme: aether_types::ThemeName::Hearth, ..Default::default() };
        cfg.dock.position = DockPosition::Left;
        cfg.dock.pin_apps.clear();
        cfg.animations_enabled = false;
        app::init_shared(aether_config::ConfigStore::in_memory(cfg.clone()), false);
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let tokens = DesignTokens::from_config(&cfg);
        window::create().unwrap();
        let groups = window::live_groups(&cfg.dock);
        let monitor = crate::appbar::enumerate().into_iter().find(|m| m.primary).unwrap();
        with_dock(|s| (s.groups, s.monitor) = (groups.clone().into(), monitor));
        window::relayout();
        for (n, g) in groups.iter().enumerate().take(3) {
            assert!(populate_popover(PopKind::Windows(g.key()), true));
            let hwnd = ensure_pop_hwnd();
            let rc = with_dock(|s| {
                s.pop.hover = Some(PopHit::Item(0));
                draw(&gfx, s, hwnd, &tokens);
                draw(&gfx, s, hwnd, &tokens);
                let l = s.pop.layout.clone().unwrap();
                assert!(l.shots.is_empty() || s.pop.items.iter().filter(|i| !i.is_minimized).all(|i| s.pop.thumbs.at(i.hwnd).is_some()));
                (l.origin, l.phys)
            })
            .unwrap();
            // SAFETY: own popover window; a screen copy of exactly its rectangle.
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let until = std::time::Instant::now() + std::time::Duration::from_millis(400);
                let mut msg = MSG::default();
                while std::time::Instant::now() < until {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let ((x, y), (w, h)) = rc;
                let screen = GetDC(None);
                let dc = CreateCompatibleDC(Some(screen));
                let bmp = CreateCompatibleBitmap(screen, w, h);
                let old = SelectObject(dc, bmp.into());
                BitBlt(dc, 0, 0, w, h, Some(screen), x, y, SRCCOPY | CAPTUREBLT).unwrap();
                SelectObject(dc, old);
                let mut info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
                let mut px = vec![0u8; (w * h * 4) as usize];
                GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                ReleaseDC(None, screen);
                for p in px.chunks_exact_mut(4) {
                    p.swap(0, 2);
                    p[3] = 255;
                }
                if let Some(dir) = std::env::var_os("AETHER_DISPLAY_PROOFS") {
                    image::save_buffer(std::path::Path::new(&dir).join(format!("own-preview-{n}.png")), &px, w as u32, h as u32, image::ColorType::Rgba8).unwrap();
                }
            }
            close(false);
            assert!(with_dock(|s| s.pop.thumbs.at(g.windows[0].hwnd).is_none()).unwrap());
        }
        window::teardown();
    }

    #[test]
    fn window_picker_rows() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let dock = RECT { left: 8, top: 300, right: 76, bottom: 800 };
        let tile = RECT { left: 20, top: 400, right: 68, bottom: 448 };
        let l = picker_layout(3, dock, tile, work, 96, DockPosition::Left);
        assert_eq!(l.cells.len(), 3);
        assert!(l.cells.iter().all(|c| c.h == ROW_H));
        assert!(l.origin.0 >= dock.right && l.folder.is_none() && l.hub.is_none());
        assert!(l.new_win.is_some() && l.close_all.is_some());
        assert!(picker_layout(1, dock, tile, work, 96, DockPosition::Left).close_all.is_none());
        assert_eq!(picker_layout(20, dock, tile, work, 96, DockPosition::Left).cells.len(), ROW_MAX);
        assert_ne!(thumb_key("a", 1), thumb_key("a", 2));
        assert_eq!(short_name("abcdef", 4), "abc\u{2026}");
    }
}
