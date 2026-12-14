//! The Win32 side of Aether Files: one host process, many `AetherFilesHost` windows, each with
//! tabs. Borderless Win11 chrome (`aether_ui::chrome`), retained dirty-rect painting with
//! `RetainedSurface::scroll` for list scrolling, frame pacing only while a scroll animates (0 Hz
//! idle), window-local keyboard shortcuts, OLE drag and drop, our own context menu plus the
//! native "More options…", single-host forwarding and session persistence.
//!
//! Re-entrancy: the app state lives in a thread-local `RefCell`. Calls that can pump messages
//! (window creation, focus changes, modal drags, native menus, message boxes) are queued as
//! [`After`] actions and run once the state is released; a message that arrives while the state
//! is borrowed gets default handling.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use aether_files::listing::{self, Entry, Filter, ListRequest, Listing, ListingEvent, SortBy, SortSpec};
use aether_files::thumbs::{Thumb, ThumbService};
use aether_system::{EntryEvent, FolderWatcher};
use aether_types::{ActionId, AppRole, Config, DesignTokens};
use aether_ui::chrome::{self, ChromeEvent, ChromeState};
use aether_ui::gfx::Gfx;
use aether_ui::motion::SmoothScroll;
use aether_ui::overlay::menu::{ContextMenuHost, MenuEntry, MenuOutcome, MenuState};
use aether_ui::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use aether_ui::present::RectPx;
use aether_ui::role_host::{self, ComApartment};
use aether_ui::scene::{hit_test, FontRole, Rect};
use aether_ui::text_input::TextInput;
use aether_ui::widgets::{VirtualGrid, VirtualList};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowPlacement, IsZoomed,
    KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, CS_DBLCLKS, CW_USEDEFAULT, HWND_MESSAGE, IDC_ARROW, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED,
    WINDOWPLACEMENT, WINDOW_EX_STYLE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_DEVICECHANGE, WM_DPICHANGED,
    WM_ENDSESSION, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WM_XBUTTONUP, WNDCLASSEXW, WS_CLIPCHILDREN,
    WS_OVERLAPPEDWINDOW, MINMAXINFO,
};

use crate::cli::Request;
use crate::dnd::{drop_op, DropDest};
use crate::drives::DriveInfo;
use crate::folder::{FolderData, LoadState};
use crate::keys::{self, map_key, Command, Mods};
use crate::model::{display_name, resolve_launch, Location, Tab, ViewMode};
use crate::paint::Painter;
use crate::ops::{invalid_name, unique_name, Op, OpDone, OpWorker, UndoJournal};
use crate::preview::{self, Kind, Preview};
use crate::search::{self, SearchEvent, SearchJob};
use crate::session::{self, same_path, Session, TabSession, WindowSession};
use crate::shell;
use crate::ui::{self, Hit, Layout, PreviewView, SidebarItem, View};

const PUMP_CLASS: PCWSTR = w!("AetherFilesPump");
/// Listing / thumbnail / op / watcher wake-up (to the pump window).
const WM_APP_WAKE: u32 = WM_APP + 0x51;
/// OLE drop payload (to a files window).
const WM_APP_DROP: u32 = WM_APP + 0x52;
/// Our context menu has input waiting.
const WM_APP_MENU: u32 = WM_APP + 0x53;
/// Re-run a refresh that arrived while the state was borrowed.
const WM_APP_REFRESH: u32 = WM_APP + 0x54;
/// `WM_MOUSELEAVE` (not exported by the `WindowsAndMessaging` bindings).
const WM_MOUSELEAVE: u32 = 0x02A3;

const TIMER_CARET: usize = 1;
const TIMER_SAVE: usize = 2;
const TIMER_STATUS: usize = 3;
const DRAG_THRESHOLD_DIP: f32 = 6.0;
const WHEEL_NOTCH_DIP: f32 = ui::ROW_H * 3.0;

// Our menu's action ids.
const M_OPEN: u32 = 1;
const M_OPEN_PHOTOS: u32 = 2;
const M_TERMINAL: u32 = 3;
const M_CUT: u32 = 4;
const M_COPY: u32 = 5;
const M_PASTE: u32 = 6;
const M_COPY_PATH: u32 = 7;
const M_RENAME: u32 = 8;
const M_DELETE: u32 = 9;
const M_PROPERTIES: u32 = 10;
const M_MORE: u32 = 11;
const M_NEW_FOLDER: u32 = 12;
const M_PIN: u32 = 13;
const M_UNPIN: u32 = 14;
const M_NEW_TAB: u32 = 15;
const M_NEW_WINDOW: u32 = 16;
const M_EMPTY_BIN: u32 = 17;
const M_REFRESH: u32 = 18;
const M_SELECT_ALL: u32 = 19;
const M_SORT_BASE: u32 = 100;
const M_SORT_ASC: u32 = 110;
const M_SORT_DESC: u32 = 111;
const M_OPEN_VIDEO: u32 = 20;

/// Extensions Aether Video plays. Mirrors `aether_video::playlist::VIDEO_EXTENSIONS` (this
/// crate's manifest is frozen and does not depend on `aether-video`).
const VIDEO_ROLE_EXTS: [&str; 10] = ["mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "asf", "ts", "m2ts"];

/// Whether Aether Video plays `path` (by extension, any case).
fn is_video_role_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| VIDEO_ROLE_EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// How opening a file (Enter / double-click) runs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileOpen {
    /// `aether-shell.exe --video <path>` (with `apps.files_internal`).
    Video,
    /// The file's Windows handler.
    Default,
}

fn file_open_route(path: &Path, files_internal: bool) -> FileOpen {
    if files_internal && is_video_role_path(path) {
        FileOpen::Video
    } else {
        FileOpen::Default
    }
}

/// Opens a file: videos in Aether Video with `apps.files_internal` (its Windows handler when the
/// role fails to start), everything else with its Windows handler.
fn open_file(sh: &Shared, path: &Path) -> Result<(), String> {
    if file_open_route(path, sh.cfg.apps.files_internal) == FileOpen::Video
        && aether_system::process::spawn_self_role(AppRole::Video, &[path.as_os_str().to_os_string()]).is_ok()
    {
        return Ok(());
    }
    shell::open_default(path)
}

/// Which field has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    List,
    Path,
    Search,
    Rename,
}

struct TabState {
    id: u64,
    tab: Tab,
    folder: FolderData,
    listing: Option<Listing>,
    watcher: Option<FolderWatcher>,
    search: Option<SearchJob>,
    /// Start an inline rename once this path shows up (new folder).
    rename_after_load: Option<PathBuf>,
}

impl TabState {
    fn stop(&mut self) {
        self.listing = None;
        self.watcher = None;
        self.search = None;
    }

    /// Runs `f` on the rows, keeping selection and focus on the same paths.
    fn mutate_rows(&mut self, f: impl FnOnce(&mut FolderData)) {
        let sel = self.folder.paths_of(self.tab.selection.iter().copied());
        let focus = self.tab.focus.and_then(|i| self.folder.row(i)).map(|e| e.path.clone());
        let anchor = self.tab.anchor.and_then(|i| self.folder.row(i)).map(|e| e.path.clone());
        f(&mut self.folder);
        self.tab.selection = self.folder.indices_of(&sel).into_iter().collect();
        self.tab.focus = focus.and_then(|p| self.folder.index_of(&p));
        self.tab.anchor = anchor.and_then(|p| self.folder.index_of(&p));
    }
}

#[derive(Debug, Clone, Copy)]
struct Press {
    pt: (f32, f32),
    hit: Option<Hit>,
    /// The press landed on an already-selected row without modifiers: collapse the selection on
    /// release unless a drag starts.
    collapse: Option<usize>,
    scrollbar: bool,
}

struct Win {
    hwnd: HWND,
    tabs: Vec<TabState>,
    active: usize,
    painter: Painter,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    hits: Vec<(Rect, Hit)>,
    layout: Layout,
    crumbs: Vec<(String, Location)>,
    crumb_rects: Vec<(usize, Rect)>,
    grid_cols: usize,
    content_h: f32,
    focus: Focus,
    path_edit: TextInput,
    search_edit: TextInput,
    rename: Option<(PathBuf, TextInput)>,
    caret_on: bool,
    preview_on: bool,
    preview: Option<Preview>,
    preview_path: Option<PathBuf>,
    preview_gen: u64,
    scroll: SmoothScroll,
    frame: Option<FrameToken>,
    last_frame: Option<Instant>,
    press: Option<Press>,
    status: String,
    drop_targets: Vec<DropDest>,
    active_window: bool,
    typeahead: (String, Option<Instant>),
}

/// Process-wide state shared by every window.
struct Shared {
    gfx: Rc<Gfx>,
    cfg: Config,
    tokens: DesignTokens,
    thumbs: ThumbService,
    ops: OpWorker,
    journal: UndoJournal,
    session: Session,
    events_tx: Sender<Event>,
    events_rx: Receiver<Event>,
    preview_tx: Sender<Preview>,
    preview_rx: Receiver<Preview>,
    pump: HWND,
    next_id: u64,
    drives: Vec<DriveInfo>,
    known: Vec<(String, &'static str, PathBuf)>,
    sidebar: Vec<SidebarItem>,
    /// Paths most recently cut with Ctrl+X (faded until pasted).
    cut: Vec<PathBuf>,
    /// Op id → (window, tab) that asked for it.
    op_origin: HashMap<u64, (isize, u64)>,
}

struct App {
    sh: Shared,
    windows: Vec<Win>,
}

/// Background results routed by tab id.
enum Event {
    Watch { tab: u64, ev: EntryEvent },
    Relist { tab: u64 },
    Rows { tab: u64, gen: u64, rows: Result<Vec<Entry>, String> },
    Drives(Vec<DriveInfo>),
}

/// Work that may pump messages, run after the state is released.
enum After {
    Drag { paths: Vec<PathBuf>, thumb: Option<Thumb> },
    MoreOptions { hwnd: HWND, paths: Vec<PathBuf>, pt: (i32, i32) },
    Properties { hwnd: HWND, paths: Vec<PathBuf> },
    ConfirmDelete { hwnd: HWND, paths: Vec<PathBuf> },
    ConfirmEmptyBin { hwnd: HWND },
    Menu { hwnd: HWND, items: Vec<MenuEntry>, ctx: MenuCtx },
    NewWindow { tabs: Vec<Tab>, active: usize, rect: Option<[i32; 4]>, maximized: bool, preview: bool },
    Destroy(HWND),
    Focus(HWND),
}

#[derive(Debug, Clone)]
struct MenuCtx {
    paths: Vec<PathBuf>,
    /// Folder the menu was opened in (background menu / paste target).
    folder: Option<PathBuf>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static AFTER: RefCell<Vec<After>> = const { RefCell::new(Vec::new()) };
    static CHROME: RefCell<HashMap<isize, ChromeState>> = RefCell::new(HashMap::new());
    static MENU: RefCell<Option<ContextMenuHost>> = const { RefCell::new(None) };
    static MENU_CTX: RefCell<Option<(HWND, MenuCtx)>> = const { RefCell::new(None) };
}

fn after(a: After) {
    AFTER.with(|q| q.borrow_mut().push(a));
}

/// Runs `f` with the app state; `None` when it is already borrowed (re-entrant message).
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| {
        let mut g = a.try_borrow_mut().ok()?;
        let app = g.as_mut()?;
        Some(f(app))
    })
}

fn mods() -> Mods {
    // SAFETY: plain key-state queries.
    unsafe {
        Mods {
            ctrl: GetKeyState(VK_CONTROL.0 as i32) < 0,
            shift: GetKeyState(VK_SHIFT.0 as i32) < 0,
            alt: GetKeyState(VK_MENU.0 as i32) < 0,
        }
    }
}

fn dpi_of(hwnd: HWND) -> u32 {
    // SAFETY: plain query on our window.
    unsafe { GetDpiForWindow(hwnd) }.max(96)
}

fn client_px(hwnd: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    // SAFETY: our own window.
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1))
}

fn lparam_pt(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

fn to_dip(hwnd: HWND, (x, y): (i32, i32)) -> (f32, f32) {
    let s = dpi_of(hwnd) as f32 / 96.0;
    (x as f32 / s, y as f32 / s)
}

fn post(hwnd: HWND, msg: u32) {
    // SAFETY: posting to a window that may be gone only fails.
    unsafe {
        let _ = PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0));
    }
}

fn known_folders() -> Vec<(String, &'static str, PathBuf)> {
    let mut v = Vec::new();
    let mut add = |label: &str, glyph: &'static str, p: Option<PathBuf>| {
        if let Some(p) = p {
            v.push((label.to_string(), glyph, p));
        }
    };
    add("Home", ui::GLYPH_HOME, dirs::home_dir());
    add("Desktop", ui::GLYPH_DESKTOP, dirs::desktop_dir());
    add("Downloads", ui::GLYPH_DOWNLOADS, dirs::download_dir());
    add("Documents", ui::GLYPH_DOCUMENTS, dirs::document_dir());
    add("Pictures", ui::GLYPH_PICTURES, dirs::picture_dir());
    add("Screenshots", ui::GLYPH_SCREENSHOTS, aether_system::resolve_screenshots_dir());
    v
}

impl Shared {
    fn rebuild_sidebar(&mut self) {
        self.sidebar = ui::sidebar_items(&self.known, &self.session.quick_access, &self.drives);
    }

    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn notify(&self) -> Option<(isize, u32)> {
        Some((self.pump.0 as isize, WM_APP_WAKE))
    }

    /// Starts loading the tab's current location (cancelling whatever ran before).
    fn load(&mut self, ts: &mut TabState) {
        ts.stop();
        let gen = self.next();
        ts.folder.sort = ts.tab.sort;
        ts.folder.filter.clear();
        ts.folder.reset(gen);
        self.thumbs.bump_generation();
        let tab_id = ts.id;
        match ts.tab.location().clone() {
            Location::Folder(dir) => {
                ts.listing = Some(listing::start(ListRequest {
                    dir: dir.clone(),
                    gen,
                    filter: Filter::default(),
                    notify: Some((self.pump.0 as isize, WM_APP_WAKE, 0)),
                }));
                let (tx1, tx2) = (self.events_tx.clone(), self.events_tx.clone());
                let pump = self.pump.0 as isize;
                ts.watcher = FolderWatcher::start_entries(
                    vec![(dir, false)],
                    move |ev| {
                        let _ = tx1.send(Event::Watch { tab: tab_id, ev });
                        post(HWND(pump as *mut _), WM_APP_WAKE);
                    },
                    move |_| {
                        let _ = tx2.send(Event::Relist { tab: tab_id });
                        post(HWND(pump as *mut _), WM_APP_WAKE);
                    },
                )
                .ok();
            }
            Location::Drives => {
                ts.folder.finish(None);
                self.refresh_drives();
            }
            Location::RecycleBin => {
                let tx = self.events_tx.clone();
                let pump = self.pump.0 as isize;
                let _ = std::thread::Builder::new().name("aether-files-bin".into()).spawn(move || {
                    let _com = ComApartment::sta();
                    let rows = shell::list_recycle_bin();
                    let _ = tx.send(Event::Rows { tab: tab_id, gen, rows });
                    post(HWND(pump as *mut _), WM_APP_WAKE);
                });
            }
            Location::Search { root, query } => {
                ts.search = Some(search::start(root, query, gen, self.notify(), true));
            }
        }
    }

    fn refresh_drives(&self) {
        let tx = self.events_tx.clone();
        let pump = self.pump.0 as isize;
        let _ = std::thread::Builder::new().name("aether-files-drives".into()).spawn(move || {
            let _ = tx.send(Event::Drives(crate::drives::list()));
            post(HWND(pump as *mut _), WM_APP_WAKE);
        });
    }

    fn new_tab(&mut self, tab: Tab) -> TabState {
        let mut ts = TabState { id: self.next(), tab, folder: FolderData::default(), listing: None, watcher: None, search: None, rename_after_load: None };
        self.load(&mut ts);
        ts
    }

    fn session_changed(&self) {
        // Debounced save through the pump window's timer.
        // SAFETY: timer on our own window.
        unsafe {
            let _ = SetTimer(Some(self.pump), TIMER_SAVE, 1500, None);
        }
    }
}

impl Win {
    fn new(hwnd: HWND, tabs: Vec<TabState>, active: usize, preview: bool) -> Self {
        let active = active.min(tabs.len().saturating_sub(1));
        let mut scroll = SmoothScroll::default();
        scroll.jump_to(0.0);
        Self {
            hwnd,
            tabs,
            active,
            painter: Painter::default(),
            mouse: None,
            tracking: false,
            hits: Vec::new(),
            layout: Layout::new((1.0, 1.0), 1.0, false, true),
            crumbs: Vec::new(),
            crumb_rects: Vec::new(),
            grid_cols: 1,
            content_h: 0.0,
            focus: Focus::List,
            path_edit: TextInput::default(),
            search_edit: TextInput::default(),
            rename: None,
            caret_on: true,
            preview_on: preview,
            preview: None,
            preview_path: None,
            preview_gen: 0,
            scroll,
            frame: None,
            last_frame: None,
            press: None,
            status: String::new(),
            drop_targets: Vec::new(),
            active_window: true,
            typeahead: (String::new(), None),
        }
    }

    fn ts(&self) -> &TabState {
        &self.tabs[self.active]
    }

    fn ts_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active]
    }

    fn invalidate_all(&mut self) {
        self.painter.invalidate();
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let ts = self.ts();
        ts.folder.paths_of(ts.tab.selection.iter().copied())
    }

    fn current_folder(&self) -> Option<PathBuf> {
        match self.ts().tab.location() {
            Location::Folder(p) => Some(p.clone()),
            _ => None,
        }
    }

    fn set_status(&mut self, s: impl Into<String>) {
        self.status = s.into();
        // SAFETY: timer on our own window.
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_STATUS, 5000, None);
        }
    }

    fn rows(&self) -> usize {
        match self.ts().tab.location() {
            Location::Drives => 0,
            _ => self.ts().folder.len(),
        }
    }

    /// Keeps the focused row in view.
    fn reveal(&mut self, i: usize) {
        let k = 1.0f32;
        let view = self.layout.view;
        let (top, h) = match self.ts().tab.view {
            ViewMode::List => (i as f32 * ui::ROW_H * k, ui::ROW_H * k),
            ViewMode::Grid => {
                let cols = self.grid_cols.max(1);
                let pitch = (ui::GRID_CELL_H + ui::GRID_GAP) * k;
                ((i / cols) as f32 * pitch + ui::GRID_GAP, ui::GRID_CELL_H * k)
            }
        };
        if self.scroll.ensure_visible(top, top + h, view.h, 0.0) {
            self.ensure_frames();
        }
    }

    fn ensure_frames(&mut self) {
        if self.frame.is_none() {
            self.frame = Some(pacer::subscribe(self.hwnd, RateCap::Monitor));
            self.last_frame = None;
        }
    }

    fn reset_scroll(&mut self) {
        self.scroll.set_max(0.0);
        self.scroll.jump_to(0.0);
        self.frame = None;
    }
}

/// Builds and renders one window's frame (dirty regions only), then invalidates what changed.
fn refresh(sh: &Shared, w: &mut Win) {
    let hwnd = w.hwnd;
    let dpi = dpi_of(hwnd);
    let s = dpi as f32 / 96.0;
    let size_px = client_px(hwnd);
    let size = (size_px.0 as f32 / s, size_px.1 as f32 / s);
    let animate = sh.cfg.animations_enabled;
    w.scroll.set_animate(animate);

    // Scroll range from the layout and row count (same rules the builder uses).
    let ts_view = w.ts().tab.view;
    let is_drives = matches!(w.ts().tab.location(), Location::Drives);
    let list_mode = ts_view == ViewMode::List && !is_drives;
    let layout = Layout::new(size, sh.tokens.ui_scale, w.preview_on, list_mode);
    let k = sh.tokens.ui_scale.clamp(0.85, 1.35);
    let content = if is_drives {
        VirtualGrid::new(sh.drives.len(), ui::DRIVE_CARD_W * k, ui::DRIVE_CARD_H * k, ui::GRID_GAP * k).content_height(layout.view.w)
    } else if list_mode {
        VirtualList::new(w.ts().folder.len(), ui::ROW_H * k).content_height()
    } else {
        VirtualGrid::new(w.ts().folder.len(), ui::GRID_CELL_W * k, ui::GRID_CELL_H * k, ui::GRID_GAP * k).content_height(layout.view.w)
    };
    w.scroll.set_max((content - layout.view.h).max(0.0));
    // Integral device pixels, so a scroll is an exact row move of the retained frame.
    let scroll_px = (w.scroll.offset() * s).round() as i32;
    let scroll_dip = scroll_px as f32 / s;
    w.ts_mut().tab.scroll = scroll_dip;

    let tabs: Vec<String> = w.tabs.iter().map(|t| t.tab.location().title()).collect();
    let chrome_state = CHROME.with(|c| c.borrow().get(&(hwnd.0 as isize)).cloned()).unwrap_or_else(|| ChromeState { caption_dip: ui::CAPTION_H * k, ..Default::default() });
    let gfx = sh.gfx.clone();
    let tokens = sh.tokens.clone();
    let measure = move |t: &str, role: FontRole| gfx.measure(&tokens, t, role);
    let thumbs = &sh.thumbs;
    let thumb = |e: &Entry, px: u32| thumbs.request(&e.path, e.mtime_100ns, e.size_bytes, px);
    let rename_idx = w.rename.as_ref().and_then(|(p, _)| w.ts().folder.index_of(p));
    let preview_thumb = w.preview.as_ref().filter(|p| matches!(p.kind, Kind::Image | Kind::Video)).and_then(|p| {
        let e = w.ts().folder.index_of(&p.path).and_then(|i| w.ts().folder.row(i))?;
        let px = ((ui::PREVIEW_W - 32.0) * s).round() as u32;
        thumbs.request(&e.path, e.mtime_100ns, e.size_bytes, px.min(preview::PREVIEW_PX))
    });
    let selected_one = w.ts().tab.selection.len() == 1;
    let scene = {
        let ts = w.ts();
        let v = View {
            size,
            tokens: &sh.tokens,
            mouse: w.mouse,
            chrome: &chrome_state,
            active_window: w.active_window,
            tabs: &tabs,
            active_tab: w.active,
            tab: &ts.tab,
            folder: &ts.folder,
            drives: &sh.drives,
            sidebar: &sh.sidebar,
            path_edit: (w.focus == Focus::Path).then_some(&w.path_edit),
            search: &w.search_edit,
            search_focused: w.focus == Focus::Search,
            rename: match (rename_idx, &w.rename) {
                (Some(i), Some((_, t))) if w.focus == Focus::Rename => Some((i, t)),
                _ => None,
            },
            caret_on: w.caret_on,
            preview: w.preview_on.then(|| PreviewView {
                preview: w.preview.as_ref().filter(|_| selected_one),
                thumb: preview_thumb.clone(),
                loading: selected_one && w.preview.is_none(),
            }),
            status: &w.status,
            drop_hover: None,
            cut: &sh.cut,
            measure: &measure,
            thumb: &thumb,
            scale: s,
        };
        ui::build(&v)
    };

    let blit = w.painter.paint(&sh.gfx, &sh.tokens, size_px, dpi, &scene, scroll_px);
    if w.painter.surface.should_retry() {
        post(hwnd, WM_APP_REFRESH);
    }
    if !blit.is_empty() {
        let rc = RECT { left: blit.l - 1, top: blit.t - 1, right: blit.r + 1, bottom: blit.b + 1 };
        // SAFETY: invalidating part of our own window.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), Some(&rc), false);
        }
    }

    // Caption hit-test: everything interactive in the caption strip stays client.
    CHROME.with(|c| {
        let mut c = c.borrow_mut();
        let st = c.entry(hwnd.0 as isize).or_default();
        st.caption_dip = scene.layout.caption.h;
        st.interactive = scene.hits.iter().filter(|(r, _)| r.y < scene.layout.caption.h).map(|(r, _)| *r).collect();
    });
    publish_drop_zones(w, &scene, s);
    w.hits = scene.hits;
    w.layout = scene.layout;
    w.crumbs = scene.crumbs;
    w.crumb_rects = scene.crumb_rects;
    w.grid_cols = scene.grid_columns;
    w.content_h = scene.content_height;
}

/// Drop zones in screen pixels: folder rows, breadcrumb segments, sidebar folders and the Recycle
/// Bin, then the whole view (current folder).
fn publish_drop_zones(w: &mut Win, scene: &ui::Scene, s: f32) {
    let mut origin = POINT::default();
    // SAFETY: our own window.
    let _ = unsafe { ClientToScreen(w.hwnd, &mut origin) };
    let mut zones = Vec::new();
    let mut targets = Vec::new();
    let push = |r: Rect, dest: DropDest, zones: &mut Vec<aether_oleio::drop::DropZone>, targets: &mut Vec<DropDest>| {
        let px = RectPx::from_dip(r, (s * 96.0).round() as u32);
        zones.push(aether_oleio::drop::DropZone {
            left: origin.x + px.l,
            top: origin.y + px.t,
            right: origin.x + px.r,
            bottom: origin.y + px.b,
            slot: targets.len(),
            prefers_move: false,
        });
        targets.push(dest);
    };
    let ts = &w.tabs[w.active];
    for (r, hit) in &scene.hits {
        match hit {
            Hit::Row(i) => {
                if let Some(e) = ts.folder.row(*i).filter(|e| e.is_dir) {
                    push(*r, DropDest::Folder(e.path.clone()), &mut zones, &mut targets);
                }
            }
            _ => {}
        }
    }
    for (i, r) in &scene.crumb_rects {
        if let Some((_, Location::Folder(p))) = scene.crumbs.get(*i) {
            push(*r, DropDest::Folder(p.clone()), &mut zones, &mut targets);
        }
    }
    if let Location::Folder(cur) = ts.tab.location() {
        push(scene.layout.view, DropDest::Folder(cur.clone()), &mut zones, &mut targets);
    }
    w.drop_targets = targets;
    aether_oleio::drop::set_zones(w.hwnd, &zones);
}

fn sidebar_drop_dest(item: &SidebarItem) -> Option<DropDest> {
    match &item.target {
        Location::Folder(p) => Some(DropDest::Folder(p.clone())),
        Location::RecycleBin => Some(DropDest::Recycle),
        _ => None,
    }
}

/// Poll every background channel and refresh the windows that changed.
fn poll(app: &mut App) {
    let App { sh, windows } = app;
    let mut dirty: Vec<usize> = Vec::new();
    let mark = |i: usize, dirty: &mut Vec<usize>| {
        if !dirty.contains(&i) {
            dirty.push(i);
        }
    };
    for (wi, w) in windows.iter_mut().enumerate() {
        for ti in 0..w.tabs.len() {
            let mut changed = false;
            let ts = &mut w.tabs[ti];
            // Listing batches.
            if let Some(l) = ts.listing.as_ref() {
                let events: Vec<ListingEvent> = l.rx.try_iter().collect();
                for ev in events {
                    if ev.gen() != ts.folder.gen {
                        continue;
                    }
                    match ev {
                        ListingEvent::Batch { rows, .. } => ts.mutate_rows(|f| f.add_batch(rows)),
                        ListingEvent::Done { error, .. } => {
                            ts.mutate_rows(|f| f.finish(error));
                            ts.listing = None;
                        }
                    }
                    changed = true;
                }
            }
            // Search batches.
            if let Some(job) = ts.search.as_ref() {
                let events: Vec<SearchEvent> = job.rx.try_iter().collect();
                for ev in events {
                    match ev {
                        SearchEvent::Batch { gen, rows } if gen == ts.folder.gen => ts.mutate_rows(|f| f.add_batch(rows)),
                        SearchEvent::Done { gen, total, capped, engine, .. } if gen == ts.folder.gen => {
                            ts.folder.finish(None);
                            if ti == w.active {
                                let via = if engine == search::Engine::NativeIndex { " (Indexed)" } else { "" };
                                w.status = if capped { format!("Showing the first {total} results{via}") } else { format!("{total} results{via}") };
                            }
                        }
                        _ => {}
                    }
                    changed = true;
                }
            }
            if changed {
                apply_pending_selection(w, ti);
                mark(wi, &mut dirty);
            }
        }
    }
    // Watcher / recycle bin / drives events.
    let events: Vec<Event> = sh.events_rx.try_iter().collect();
    for ev in events {
        match ev {
            Event::Drives(d) => {
                sh.drives = d;
                sh.rebuild_sidebar();
                for i in 0..windows.len() {
                    mark(i, &mut dirty);
                }
            }
            Event::Watch { tab, ev } => {
                if let Some((wi, ti)) = find_tab(windows, tab) {
                    let ts = &mut windows[wi].tabs[ti];
                    let mut changed = false;
                    ts.mutate_rows(|f| changed = f.apply_watch(&ev, false));
                    if changed {
                        apply_pending_selection(&mut windows[wi], ti);
                        mark(wi, &mut dirty);
                    }
                }
            }
            Event::Relist { tab } => {
                if let Some((wi, ti)) = find_tab(windows, tab) {
                    let sel = windows[wi].tabs[ti].folder.paths_of(windows[wi].tabs[ti].tab.selection.iter().copied());
                    sh.load(&mut windows[wi].tabs[ti]);
                    windows[wi].tabs[ti].tab.select_after_load = sel.into_iter().next();
                    mark(wi, &mut dirty);
                }
            }
            Event::Rows { tab, gen, rows } => {
                if let Some((wi, ti)) = find_tab(windows, tab) {
                    let ts = &mut windows[wi].tabs[ti];
                    if ts.folder.gen == gen {
                        match rows {
                            Ok(r) => {
                                ts.mutate_rows(|f| f.add_batch(r));
                                ts.folder.finish(None);
                            }
                            Err(e) => ts.folder.finish(Some(e)),
                        }
                        mark(wi, &mut dirty);
                    }
                }
            }
        }
    }
    // Finished file operations.
    let done: Vec<OpDone> = sh.ops.rx.try_iter().collect();
    for d in done {
        let origin = sh.op_origin.remove(&d.id);
        let ok = d.result.is_ok();
        if ok && !d.undo {
            sh.journal.record(&d.op);
        }
        if ok && matches!(d.op, Op::Move { .. } | Op::MoveBack { .. }) {
            sh.cut.retain(|c| !d.op.produced().is_empty() && c.exists());
        }
        let text = match &d.result {
            Ok(()) if d.aborted => "Cancelled".to_string(),
            Ok(()) => d.op.done_text(),
            Err(e) => e.clone(),
        };
        if let Some((hwnd, tab)) = origin {
            if let Some(wi) = windows.iter().position(|w| w.hwnd.0 as isize == hwnd) {
                let w = &mut windows[wi];
                w.set_status(text);
                if ok {
                    if let Some(ti) = w.tabs.iter().position(|t| t.id == tab) {
                        let produced = d.op.produced();
                        if let Some(first) = produced.first() {
                            w.tabs[ti].tab.select_after_load = Some(first.clone());
                            if matches!(d.op, Op::NewFolder { .. }) {
                                w.tabs[ti].rename_after_load = Some(first.clone());
                            }
                            apply_pending_selection(w, ti);
                        }
                        // Locations without a watcher reload after a change.
                        if matches!(w.tabs[ti].tab.location(), Location::RecycleBin | Location::Search { .. }) {
                            sh.load(&mut w.tabs[ti]);
                        }
                    }
                }
                mark(wi, &mut dirty);
            }
        }
    }
    // Previews.
    let previews: Vec<Preview> = sh.preview_rx.try_iter().collect();
    for p in previews {
        for (wi, w) in windows.iter_mut().enumerate() {
            if w.preview_gen == p.gen && w.preview_path.as_deref() == Some(p.path.as_path()) {
                w.preview = Some(p.clone());
                mark(wi, &mut dirty);
            }
        }
    }
    // Thumbnails: any result may change visible rows.
    if !sh.thumbs.drain().is_empty() {
        for i in 0..windows.len() {
            mark(i, &mut dirty);
        }
    }
    for wi in dirty {
        let w = &mut windows[wi];
        sync_preview(sh, w);
        refresh(sh, w);
    }
}

fn find_tab(windows: &[Win], id: u64) -> Option<(usize, usize)> {
    windows.iter().enumerate().find_map(|(wi, w)| w.tabs.iter().position(|t| t.id == id).map(|ti| (wi, ti)))
}

/// Selects `select_after_load` once it is listed (and starts a pending rename).
fn apply_pending_selection(w: &mut Win, ti: usize) {
    let ts = &mut w.tabs[ti];
    let Some(p) = ts.tab.select_after_load.clone() else { return };
    let Some(i) = ts.folder.index_of(&p) else {
        if ts.folder.state != LoadState::Loading && ts.listing.is_none() && ts.search.is_none() && ts.rename_after_load.is_none() {
            ts.tab.select_after_load = None;
        }
        return;
    };
    let count = ts.folder.len();
    ts.tab.click(i, count, false, false);
    ts.tab.select_after_load = None;
    let rename = ts.rename_after_load.take().filter(|r| same_path(r, &p));
    if ti == w.active {
        w.reveal(i);
        if let Some(path) = rename {
            begin_rename(w, path);
        }
    }
}

fn begin_rename(w: &mut Win, path: PathBuf) {
    let name = display_name(&path);
    let mut t = TextInput::default();
    t.set(name.clone());
    // Select the stem, keep the extension.
    let stem = if path.is_dir() { name.chars().count() } else { name.rfind('.').filter(|&i| i > 0).map(|i| name[..i].chars().count()).unwrap_or(name.chars().count()) };
    t.set_cursor(0, false);
    t.set_cursor(stem, true);
    w.rename = Some((path, t));
    set_focus(w, Focus::Rename);
}

fn set_focus(w: &mut Win, f: Focus) {
    w.focus = f;
    w.caret_on = true;
    // SAFETY: timers on our own window.
    unsafe {
        if f == Focus::List {
            let _ = KillTimer(Some(w.hwnd), TIMER_CARET);
        } else {
            let _ = SetTimer(Some(w.hwnd), TIMER_CARET, 530, None);
        }
    }
}

/// Starts a preview load when the single selection changed.
fn sync_preview(sh: &Shared, w: &mut Win) {
    if !w.preview_on {
        return;
    }
    let ts = w.ts();
    let path = (ts.tab.selection.len() == 1).then(|| ts.tab.selection.iter().next().and_then(|&i| ts.folder.row(i)).map(|e| e.path.clone())).flatten();
    if path == w.preview_path {
        return;
    }
    w.preview_path = path.clone();
    w.preview = None;
    w.preview_gen += 1;
    if let Some(p) = path {
        preview::spawn(p, w.preview_gen, sh.preview_tx.clone(), sh.notify());
    }
}

/// Navigates the active tab of `w`.
fn navigate(sh: &mut Shared, w: &mut Win, loc: Location) {
    let moved = w.ts_mut().tab.navigate(loc);
    if moved {
        after_nav(sh, w);
    }
}

fn after_nav(sh: &mut Shared, w: &mut Win) {
    w.search_edit.set("");
    w.rename = None;
    if w.focus != Focus::List {
        set_focus(w, Focus::List);
    }
    w.reset_scroll();
    let ts = &mut w.tabs[w.active];
    sh.load(ts);
    w.preview_path = None;
    w.preview = None;
    w.invalidate_all();
    sh.session_changed();
}

fn open_entry(sh: &mut Shared, w: &mut Win, i: usize) {
    if matches!(w.ts().tab.location(), Location::Drives) {
        if let Some(d) = sh.drives.get(i) {
            navigate(sh, w, Location::Folder(PathBuf::from(&d.root)));
        }
        return;
    }
    let Some(e) = w.ts().folder.row(i).cloned() else { return };
    if e.is_dir && !matches!(w.ts().tab.location(), Location::RecycleBin) {
        navigate(sh, w, Location::Folder(e.path));
    } else if let Err(err) = open_file(sh, &e.path) {
        w.set_status(err);
    }
}

fn open_selection(sh: &mut Shared, w: &mut Win) {
    let sel: Vec<usize> = w.ts().tab.selection.iter().copied().collect();
    match sel.as_slice() {
        [] => {}
        [one] => open_entry(sh, w, *one),
        many => {
            // Several: open files with their handlers; the first folder navigates.
            let mut nav = None;
            for &i in many.iter().take(16) {
                if let Some(e) = w.ts().folder.row(i).cloned() {
                    if e.is_dir {
                        nav.get_or_insert(e.path);
                    } else {
                        let _ = open_file(sh, &e.path);
                    }
                }
            }
            if let Some(p) = nav {
                navigate(sh, w, Location::Folder(p));
            }
        }
    }
}

fn submit(sh: &mut Shared, w: &Win, op: Op, undo: bool) {
    let tab = w.ts().id;
    let id = sh.ops.submit(w.hwnd, op, undo);
    sh.op_origin.insert(id, (w.hwnd.0 as isize, tab));
}

fn paste_into(sh: &mut Shared, w: &mut Win, dest: Option<PathBuf>) {
    let Some(dest) = dest.or_else(|| w.current_folder()) else {
        w.set_status("Paste works inside a folder");
        return;
    };
    let Some((paths, cut)) = shell::clipboard_files(w.hwnd) else {
        w.set_status("Nothing to paste");
        return;
    };
    let op = if cut { Op::Move { items: paths, dest } } else { Op::Copy { items: paths, dest } };
    if cut {
        shell::clear_clipboard(w.hwnd);
        sh.cut.clear();
    }
    submit(sh, w, op, false);
}

fn copy_selection(sh: &mut Shared, w: &mut Win, cut: bool) {
    let paths = w.selected_paths();
    if paths.is_empty() {
        return;
    }
    match shell::set_clipboard_files(w.hwnd, &paths, cut) {
        Ok(()) => {
            sh.cut = if cut { paths.clone() } else { Vec::new() };
            let n = paths.len();
            w.set_status(format!("{} {}", if cut { "Cut" } else { "Copied" }, if n == 1 { "1 item".into() } else { format!("{n} items") }));
        }
        Err(e) => w.set_status(e),
    }
}

fn delete_selection(sh: &mut Shared, w: &mut Win, permanent: bool) {
    let paths = w.selected_paths();
    if paths.is_empty() {
        return;
    }
    if permanent || matches!(w.ts().tab.location(), Location::RecycleBin) {
        after(After::ConfirmDelete { hwnd: w.hwnd, paths });
    } else {
        submit(sh, w, Op::Recycle { items: paths }, false);
    }
}

fn new_folder(sh: &mut Shared, w: &mut Win) {
    let Some(dir) = w.current_folder() else { return };
    let name = unique_name(&dir, "New folder");
    submit(sh, w, Op::NewFolder { dir, name }, false);
}

fn commit_rename(sh: &mut Shared, w: &mut Win) {
    let Some((path, t)) = w.rename.take() else { return };
    set_focus(w, Focus::List);
    let new_name = t.text().trim().to_string();
    if new_name == display_name(&path) || new_name.is_empty() {
        return;
    }
    if let Some(why) = invalid_name(&new_name) {
        w.set_status(why);
        return;
    }
    submit(sh, w, Op::Rename { path, new_name }, false);
}

fn commit_path(sh: &mut Shared, w: &mut Win) {
    let text = w.path_edit.text().trim().trim_matches('"').to_string();
    set_focus(w, Focus::List);
    if text.is_empty() {
        return;
    }
    let lower = text.to_lowercase();
    if lower == "this pc" || lower == "computer" {
        return navigate(sh, w, Location::Drives);
    }
    if lower == "recycle bin" || lower == "shell:recyclebinfolder" {
        return navigate(sh, w, Location::RecycleBin);
    }
    let expanded = expand_env(&text);
    let p = PathBuf::from(&expanded);
    let p = if p.is_absolute() { p } else { w.current_folder().map(|c| c.join(&p)).unwrap_or(p) };
    if p.is_dir() {
        navigate(sh, w, Location::Folder(p));
    } else if p.is_file() {
        if let Some(parent) = p.parent() {
            navigate(sh, w, Location::Folder(parent.to_path_buf()));
            w.ts_mut().tab.select_after_load = Some(p);
        }
    } else {
        w.set_status(format!("Can\u{2019}t find \u{201C}{text}\u{201D}"));
    }
}

/// `%VAR%` expansion for the path field.
fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after_a = &rest[a + 1..];
        match after_a.find('%') {
            Some(b) => {
                let name = &after_a[..b];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after_a[b + 1..];
            }
            None => {
                out.push_str(&rest[a..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn start_search(sh: &mut Shared, w: &mut Win) {
    let q = w.search_edit.text().trim().to_string();
    if q.is_empty() {
        return;
    }
    let root = match w.ts().tab.location() {
        Location::Folder(p) | Location::Search { root: p, .. } => p.clone(),
        _ => return,
    };
    let loc = Location::Search { root, query: q.clone() };
    if matches!(w.ts().tab.location(), Location::Search { .. }) {
        w.ts_mut().tab.replace(loc);
    } else {
        w.ts_mut().tab.navigate(loc);
    }
    after_nav(sh, w);
    w.search_edit.set(q);
    w.status = "Searching\u{2026}".into();
}

fn set_sort(sh: &mut Shared, w: &mut Win, sort: SortSpec) {
    let ts = w.ts_mut();
    ts.tab.sort = sort;
    ts.mutate_rows(|f| f.set_sort(sort));
    sh.session_changed();
}

fn close_tab(sh: &mut Shared, w: &mut Win, i: usize) {
    if w.tabs.len() <= 1 {
        after(After::Destroy(w.hwnd));
        return;
    }
    let mut ts = w.tabs.remove(i);
    ts.stop();
    if w.active >= w.tabs.len() || w.active > i {
        w.active = w.active.saturating_sub(1).min(w.tabs.len() - 1);
    }
    switched_tab(w);
    sh.session_changed();
}

fn switched_tab(w: &mut Win) {
    let scroll = w.ts().tab.scroll;
    w.scroll.set_max(f32::MAX / 4.0);
    w.scroll.jump_to(scroll);
    w.frame = None;
    w.search_edit.set(w.ts().folder.filter.clone());
    w.rename = None;
    w.preview_path = None;
    w.preview = None;
    if w.focus != Focus::List {
        set_focus(w, Focus::List);
    }
    w.invalidate_all();
}

/// Window-local shortcuts.
fn exec(sh: &mut Shared, w: &mut Win, cmd: Command) {
    let count = w.rows().max(if matches!(w.ts().tab.location(), Location::Drives) { sh.drives.len() } else { 0 });
    match cmd {
        Command::NewTab => {
            let tab = Tab::new(w.ts().tab.location().clone());
            let ts = sh.new_tab(tab);
            w.tabs.insert(w.active + 1, ts);
            w.active += 1;
            switched_tab(w);
            sh.session_changed();
        }
        Command::CloseTab => close_tab(sh, w, w.active),
        Command::NextTab | Command::PrevTab => {
            let n = w.tabs.len();
            if n > 1 {
                w.active = if cmd == Command::NextTab { (w.active + 1) % n } else { (w.active + n - 1) % n };
                switched_tab(w);
            }
        }
        Command::Back => {
            if w.ts_mut().tab.back() {
                after_nav(sh, w);
            }
        }
        Command::Forward => {
            if w.ts_mut().tab.forward() {
                after_nav(sh, w);
            }
        }
        Command::Up => {
            if w.ts_mut().tab.up() {
                let sel = w.ts().tab.select_after_load.clone();
                after_nav(sh, w);
                w.ts_mut().tab.select_after_load = sel;
            }
        }
        Command::Rename => {
            let paths = w.selected_paths();
            if let [one] = paths.as_slice() {
                if !matches!(w.ts().tab.location(), Location::RecycleBin) {
                    begin_rename(w, one.clone());
                }
            }
        }
        Command::Delete => delete_selection(sh, w, false),
        Command::DeletePermanent => delete_selection(sh, w, true),
        Command::Copy => copy_selection(sh, w, false),
        Command::Cut => copy_selection(sh, w, true),
        Command::Paste => paste_into(sh, w, None),
        Command::Undo => match sh.journal.pop() {
            Some(op) => submit(sh, w, op, true),
            None => w.set_status("Nothing to undo"),
        },
        Command::SelectAll => {
            w.ts_mut().tab.select_all(count);
        }
        Command::Find => {
            w.search_edit.select_all();
            set_focus(w, Focus::Search);
        }
        Command::EditPath => {
            let text = match w.ts().tab.location() {
                Location::Folder(p) | Location::Search { root: p, .. } => p.to_string_lossy().into_owned(),
                Location::Drives => "This PC".into(),
                Location::RecycleBin => "Recycle Bin".into(),
            };
            w.path_edit.set(text);
            w.path_edit.select_all();
            set_focus(w, Focus::Path);
        }
        Command::NewFolder => new_folder(sh, w),
        Command::Refresh => {
            let sel = w.selected_paths().into_iter().next();
            let ts = &mut w.tabs[w.active];
            sh.load(ts);
            ts.tab.select_after_load = sel;
            if matches!(w.ts().tab.location(), Location::Drives) {
                sh.refresh_drives();
            }
        }
        Command::TogglePreview => {
            w.preview_on = !w.preview_on;
            w.preview_path = None;
            w.preview = None;
            w.invalidate_all();
            sh.session_changed();
        }
        Command::Open => open_selection(sh, w),
        Command::Properties => after(After::Properties { hwnd: w.hwnd, paths: w.selected_paths() }),
        Command::MoveFocus { delta, extend } => {
            let delta = if w.ts().tab.view == ViewMode::Grid || matches!(w.ts().tab.location(), Location::Drives) {
                // Up/down move by a row of cells in the grid.
                if delta.abs() == 1 && is_vertical_key() {
                    delta * w.grid_cols.max(1) as i32
                } else {
                    delta
                }
            } else if is_horizontal_key() {
                return;
            } else {
                delta
            };
            if let Some(i) = w.ts_mut().tab.move_focus(delta as isize, count, extend) {
                w.reveal(i);
            }
        }
        Command::Home { extend } | Command::End { extend } | Command::PageUp { extend } | Command::PageDown { extend } => {
            if count == 0 {
                return;
            }
            let page = ((w.layout.view.h / ui::ROW_H).floor() as isize).max(1);
            let cur = w.ts().tab.focus.unwrap_or(0) as isize;
            let target = match cmd {
                Command::Home { .. } => 0,
                Command::End { .. } => count as isize - 1,
                Command::PageUp { .. } => (cur - page).max(0),
                _ => (cur + page).min(count as isize - 1),
            };
            if let Some(i) = w.ts_mut().tab.move_focus(target - cur, count, extend) {
                w.reveal(i);
            }
        }
        Command::Escape => {
            if !sh.cut.is_empty() {
                sh.cut.clear();
            } else {
                w.ts_mut().tab.clear_selection();
            }
        }
        Command::ContextMenu => {
            let mut pt = POINT::default();
            // SAFETY: plain cursor query.
            let _ = unsafe { GetCursorPos(&mut pt) };
            open_menu(sh, w, (pt.x, pt.y), w.ts().tab.selection.is_empty());
        }
    }
}

/// Last key was Up/Down (grid moves by a row).
fn is_vertical_key() -> bool {
    // SAFETY: plain key-state queries.
    unsafe { GetKeyState(keys::VK_UP as i32) < 0 || GetKeyState(keys::VK_DOWN as i32) < 0 }
}

fn is_horizontal_key() -> bool {
    // SAFETY: plain key-state queries.
    unsafe { GetKeyState(keys::VK_LEFT as i32) < 0 || GetKeyState(keys::VK_RIGHT as i32) < 0 }
}

fn action(id: u32, label: &str, icon: Option<char>, shortcut: Option<&str>) -> MenuEntry {
    MenuEntry::Action { id: ActionId(id), label: label.into(), shortcut: shortcut.map(Into::into), icon, danger: false, disabled: false }
}

/// Our context menu for the selection (or the folder background).
fn open_menu(sh: &mut Shared, w: &mut Win, pt: (i32, i32), background: bool) {
    let paths = if background { Vec::new() } else { w.selected_paths() };
    let in_bin = matches!(w.ts().tab.location(), Location::RecycleBin);
    let folder = w.current_folder();
    let mut items = Vec::new();
    if paths.is_empty() {
        if in_bin {
            items.push(MenuEntry::Action { id: ActionId(M_EMPTY_BIN), label: "Empty Recycle Bin\u{2026}".into(), shortcut: None, icon: Some('\u{E74D}'), danger: true, disabled: false });
        } else if let Some(f) = &folder {
            items.push(action(M_NEW_FOLDER, "New folder", Some('\u{E8F4}'), Some("Ctrl+Shift+N")));
            items.push(action(M_PASTE, "Paste", Some('\u{E77F}'), Some("Ctrl+V")));
            items.push(MenuEntry::Separator);
            items.push(action(M_TERMINAL, "Open in Terminal", Some('\u{E756}'), None));
            if sh.session.is_pinned(f) {
                items.push(action(M_UNPIN, "Unpin from Quick Access", Some('\u{E77A}'), None));
            } else {
                items.push(action(M_PIN, "Pin to Quick Access", Some('\u{E718}'), None));
            }
            items.push(action(M_SELECT_ALL, "Select all", None, Some("Ctrl+A")));
            items.push(action(M_REFRESH, "Refresh", Some('\u{E72C}'), Some("F5")));
            items.push(MenuEntry::Separator);
            items.push(action(M_PROPERTIES, "Properties", Some('\u{E946}'), Some("Alt+Enter")));
            items.push(action(M_MORE, "More options\u{2026}", Some('\u{E712}'), None));
        } else {
            items.push(action(M_REFRESH, "Refresh", Some('\u{E72C}'), Some("F5")));
        }
    } else {
        let one = paths.len() == 1;
        let first = &paths[0];
        let is_dir = one && first.is_dir();
        let ext = aether_files::listing::extension_of(&display_name(first));
        items.push(action(M_OPEN, "Open", Some('\u{E8E5}'), Some("Enter")));
        if is_dir {
            items.push(action(M_NEW_TAB, "Open in new tab", Some('\u{E8A7}'), None));
            items.push(action(M_NEW_WINDOW, "Open in new window", Some('\u{E8A7}'), None));
        }
        if !in_bin && paths.iter().all(|p| preview::kind_of(&aether_files::listing::extension_of(&display_name(p)), false) == Kind::Image) {
            items.push(action(M_OPEN_PHOTOS, "Open with Aether Photos", Some('\u{EB9F}'), None));
        }
        if !in_bin && paths.iter().all(|p| is_video_role_path(p)) {
            items.push(action(M_OPEN_VIDEO, "Open with Aether Video", Some('\u{E714}'), None));
        }
        let _ = ext;
        if is_dir {
            items.push(action(M_TERMINAL, "Open in Terminal", Some('\u{E756}'), None));
        }
        items.push(MenuEntry::Separator);
        if !in_bin {
            items.push(action(M_CUT, "Cut", Some('\u{E8C6}'), Some("Ctrl+X")));
            items.push(action(M_COPY, "Copy", Some('\u{E8C8}'), Some("Ctrl+C")));
            if is_dir {
                items.push(action(M_PASTE, "Paste into folder", Some('\u{E77F}'), None));
            }
        }
        items.push(action(M_COPY_PATH, "Copy path", Some('\u{E71B}'), None));
        if is_dir && !in_bin {
            if sh.session.is_pinned(first) {
                items.push(action(M_UNPIN, "Unpin from Quick Access", Some('\u{E77A}'), None));
            } else {
                items.push(action(M_PIN, "Pin to Quick Access", Some('\u{E718}'), None));
            }
        }
        items.push(MenuEntry::Separator);
        if one && !in_bin {
            items.push(action(M_RENAME, "Rename", Some('\u{E8AC}'), Some("F2")));
        }
        let del_label = if in_bin { "Delete permanently\u{2026}" } else { "Delete" };
        items.push(MenuEntry::Action { id: ActionId(M_DELETE), label: del_label.into(), shortcut: Some("Del".into()), icon: Some('\u{E74D}'), danger: in_bin, disabled: false });
        items.push(action(M_PROPERTIES, "Properties", Some('\u{E946}'), Some("Alt+Enter")));
        items.push(action(M_MORE, "More options\u{2026}", Some('\u{E712}'), None));
    }
    let _ = pt;
    after(After::Menu { hwnd: w.hwnd, items, ctx: MenuCtx { paths, folder } });
}

fn sort_menu(w: &Win) -> Vec<MenuEntry> {
    let s = w.ts().tab.sort;
    let check = |on: bool| on.then_some('\u{E73E}');
    let mut items: Vec<MenuEntry> = [(SortBy::Name, "Name"), (SortBy::Modified, "Date modified"), (SortBy::Size, "Size"), (SortBy::Kind, "Type")]
        .iter()
        .enumerate()
        .map(|(i, (by, label))| action(M_SORT_BASE + i as u32, label, check(s.by == *by), None))
        .collect();
    items.push(MenuEntry::Separator);
    items.push(action(M_SORT_ASC, "Ascending", check(!s.descending), None));
    items.push(action(M_SORT_DESC, "Descending", check(s.descending), None));
    items
}

fn menu_action(sh: &mut Shared, w: &mut Win, id: u32, ctx: MenuCtx) {
    let paths = ctx.paths.clone();
    match id {
        M_OPEN => open_selection(sh, w),
        M_OPEN_PHOTOS => {
            let args: Vec<OsString> = paths.iter().take(1).map(|p| p.as_os_str().to_os_string()).collect();
            if let Err(e) = aether_system::process::spawn_self_role(AppRole::Photos, &args) {
                w.set_status(e);
            }
        }
        M_OPEN_VIDEO => {
            // One window per video (Aether Video runs a process per window).
            for p in paths.iter().take(4) {
                if let Err(e) = aether_system::process::spawn_self_role(AppRole::Video, &[p.as_os_str().to_os_string()]) {
                    w.set_status(e);
                    break;
                }
            }
        }
        M_TERMINAL => {
            let dir = paths.first().filter(|p| p.is_dir()).cloned().or(ctx.folder.clone());
            if let Some(d) = dir {
                if let Err(e) = aether_files::open_terminal(&sh.cfg.preferred_terminal, Some(&d.to_string_lossy()), false) {
                    w.set_status(e);
                }
            }
        }
        M_CUT => copy_selection(sh, w, true),
        M_COPY => copy_selection(sh, w, false),
        M_PASTE => {
            let dest = paths.first().filter(|p| p.is_dir()).cloned().or(ctx.folder.clone());
            paste_into(sh, w, dest);
        }
        M_COPY_PATH => {
            let text = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\r\n");
            let text = if text.is_empty() { ctx.folder.map(|f| f.to_string_lossy().into_owned()).unwrap_or_default() } else { text };
            match aether_system::copy_path_to_clipboard(&text) {
                Ok(()) => w.set_status("Path copied"),
                Err(e) => w.set_status(e),
            }
        }
        M_RENAME => exec(sh, w, Command::Rename),
        M_DELETE => delete_selection(sh, w, false),
        M_PROPERTIES => {
            let target = if paths.is_empty() { ctx.folder.into_iter().collect() } else { paths };
            after(After::Properties { hwnd: w.hwnd, paths: target });
        }
        M_MORE => {
            let target = if paths.is_empty() { ctx.folder.into_iter().collect() } else { paths };
            let mut pt = POINT::default();
            // SAFETY: plain cursor query.
            let _ = unsafe { GetCursorPos(&mut pt) };
            after(After::MoreOptions { hwnd: w.hwnd, paths: target, pt: (pt.x, pt.y) });
        }
        M_NEW_FOLDER => new_folder(sh, w),
        M_PIN | M_UNPIN => {
            let target = paths.first().cloned().or(ctx.folder);
            if let Some(t) = target {
                let changed = if id == M_PIN { sh.session.pin(&t) } else { sh.session.unpin(&t) };
                if changed {
                    sh.rebuild_sidebar();
                    sh.session_changed();
                }
            }
        }
        M_NEW_TAB => {
            for p in paths.iter().filter(|p| p.is_dir()).take(8) {
                let ts = sh.new_tab(Tab::new(Location::Folder(p.clone())));
                w.tabs.push(ts);
            }
            sh.session_changed();
        }
        M_NEW_WINDOW => {
            if let Some(p) = paths.first() {
                after(After::NewWindow { tabs: vec![Tab::new(Location::Folder(p.clone()))], active: 0, rect: None, maximized: false, preview: w.preview_on });
            }
        }
        M_EMPTY_BIN => after(After::ConfirmEmptyBin { hwnd: w.hwnd }),
        M_REFRESH => exec(sh, w, Command::Refresh),
        M_SELECT_ALL => exec(sh, w, Command::SelectAll),
        M_SORT_ASC | M_SORT_DESC => {
            let mut s = w.ts().tab.sort;
            s.descending = id == M_SORT_DESC;
            set_sort(sh, w, s);
        }
        x if (M_SORT_BASE..M_SORT_BASE + 4).contains(&x) => {
            let by = [SortBy::Name, SortBy::Modified, SortBy::Size, SortBy::Kind][(x - M_SORT_BASE) as usize];
            let mut s = w.ts().tab.sort;
            s.by = by;
            set_sort(sh, w, s);
        }
        _ => {}
    }
}

/// Text field editing; `Some(true)` = handled and changed.
enum Edit {
    Changed,
    Moved,
    Commit,
    Cancel,
    Ignored,
}

fn edit_key(hwnd: HWND, t: &mut TextInput, vk: u16, m: Mods) -> Edit {
    let ch = |c: char| vk == c as u16;
    let changed = |b: bool| if b { Edit::Changed } else { Edit::Moved };
    match vk {
        keys::VK_RETURN => Edit::Commit,
        keys::VK_ESCAPE => Edit::Cancel,
        keys::VK_BACK => changed(if m.ctrl { t.backspace_word() } else { t.backspace() }),
        keys::VK_DELETE => changed(t.delete_forward(m.ctrl)),
        keys::VK_LEFT => {
            t.move_left(m.ctrl, m.shift);
            Edit::Moved
        }
        keys::VK_RIGHT => {
            t.move_right(m.ctrl, m.shift);
            Edit::Moved
        }
        keys::VK_HOME => {
            t.move_home(m.shift);
            Edit::Moved
        }
        keys::VK_END => {
            t.move_end(m.shift);
            Edit::Moved
        }
        _ if m.ctrl && ch('A') => {
            t.select_all();
            Edit::Moved
        }
        _ if m.ctrl && ch('C') => {
            if let Some(s) = t.selected_text() {
                let _ = aether_system::copy_path_to_clipboard(s);
            }
            Edit::Moved
        }
        _ if m.ctrl && ch('X') => match t.cut() {
            Some(s) => {
                let _ = aether_system::copy_path_to_clipboard(&s);
                Edit::Changed
            }
            None => Edit::Moved,
        },
        _ if m.ctrl && ch('V') => match shell::clipboard_text(hwnd) {
            Some(s) => changed(t.paste(&s.replace(['\r', '\n'], " "))),
            None => Edit::Moved,
        },
        _ if m.ctrl && ch('Z') => changed(t.undo()),
        _ if m.ctrl && ch('Y') => changed(t.redo()),
        _ => Edit::Ignored,
    }
}

fn on_key(sh: &mut Shared, w: &mut Win, vk: u16, sys: bool) -> bool {
    let m = mods();
    match w.focus {
        Focus::Path | Focus::Search | Focus::Rename => {
            let focus = w.focus;
            let hwnd = w.hwnd;
            let t = match focus {
                Focus::Path => &mut w.path_edit,
                Focus::Search => &mut w.search_edit,
                _ => match w.rename.as_mut() {
                    Some((_, t)) => t,
                    None => {
                        set_focus(w, Focus::List);
                        return true;
                    }
                },
            };
            match edit_key(hwnd, t, vk, m) {
                Edit::Changed => {
                    if focus == Focus::Search {
                        let q = w.search_edit.text().to_string();
                        if !matches!(w.ts().tab.location(), Location::Search { .. }) {
                            w.ts_mut().mutate_rows(|f| f.set_filter(&q));
                        }
                    }
                    w.caret_on = true;
                    true
                }
                Edit::Moved => {
                    w.caret_on = true;
                    true
                }
                Edit::Commit => {
                    match focus {
                        Focus::Path => commit_path(sh, w),
                        Focus::Search => start_search(sh, w),
                        _ => commit_rename(sh, w),
                    }
                    true
                }
                Edit::Cancel => {
                    match focus {
                        Focus::Rename => w.rename = None,
                        Focus::Search => {
                            w.search_edit.set("");
                            w.ts_mut().mutate_rows(|f| f.set_filter(""));
                        }
                        _ => {}
                    }
                    set_focus(w, Focus::List);
                    true
                }
                Edit::Ignored => {
                    // Global-to-the-window shortcuts still work from a field (Ctrl+T, Ctrl+Tab, …).
                    match map_key(vk, m) {
                        Some(c @ (Command::NewTab | Command::CloseTab | Command::NextTab | Command::PrevTab | Command::EditPath | Command::Find | Command::TogglePreview)) => {
                            set_focus(w, Focus::List);
                            exec(sh, w, c);
                            true
                        }
                        _ => !sys,
                    }
                }
            }
        }
        Focus::List => match map_key(vk, m) {
            Some(cmd) => {
                exec(sh, w, cmd);
                true
            }
            None => false,
        },
    }
}

fn on_char(w: &mut Win, unit: u16) -> bool {
    if unit < 0x20 || unit == 0x7F {
        return false;
    }
    match w.focus {
        Focus::Path => w.path_edit.push_unit(unit),
        Focus::Search => {
            let r = w.search_edit.push_unit(unit);
            let q = w.search_edit.text().to_string();
            if !matches!(w.ts().tab.location(), Location::Search { .. }) {
                w.ts_mut().mutate_rows(|f| f.set_filter(&q));
            }
            r
        }
        Focus::Rename => w.rename.as_mut().is_some_and(|(_, t)| t.push_unit(unit)),
        Focus::List => {
            // Type-ahead: jump to the first name starting with what was typed in the last second.
            let Some(c) = char::from_u32(u32::from(unit)) else { return false };
            let now = Instant::now();
            if w.typeahead.1.is_none_or(|t| now.duration_since(t).as_millis() > 1000) {
                w.typeahead.0.clear();
            }
            w.typeahead.0.extend(c.to_lowercase());
            w.typeahead.1 = Some(now);
            let prefix = w.typeahead.0.clone();
            let ts = w.ts();
            let found = (0..ts.folder.len()).find(|&i| ts.folder.row(i).is_some_and(|e| e.name.to_lowercase().starts_with(&prefix)));
            if let Some(i) = found {
                let n = ts.folder.len();
                w.ts_mut().tab.click(i, n, false, false);
                w.reveal(i);
            }
            true
        }
    }
}

fn hit_at(w: &Win, pt: (f32, f32)) -> Option<Hit> {
    hit_test(&w.hits, pt)
}

fn on_click(sh: &mut Shared, w: &mut Win, hit: Hit) {
    match hit {
        Hit::Tab(i) => {
            if i != w.active && i < w.tabs.len() {
                w.active = i;
                switched_tab(w);
            }
        }
        Hit::CloseTab(i) => close_tab(sh, w, i),
        Hit::NewTab => exec(sh, w, Command::NewTab),
        Hit::Back => exec(sh, w, Command::Back),
        Hit::Forward => exec(sh, w, Command::Forward),
        Hit::Up => exec(sh, w, Command::Up),
        Hit::Crumb(i) => {
            if let Some((_, loc)) = w.crumbs.get(i).cloned() {
                navigate(sh, w, loc);
            }
        }
        Hit::CrumbOverflow | Hit::PathBar => exec(sh, w, Command::EditPath),
        Hit::SearchBox => set_focus(w, Focus::Search),
        Hit::NewFolder => new_folder(sh, w),
        Hit::ToggleView => {
            let ts = w.ts_mut();
            ts.tab.view = if ts.tab.view == ViewMode::List { ViewMode::Grid } else { ViewMode::List };
            w.reset_scroll();
            w.invalidate_all();
            sh.session_changed();
        }
        Hit::SortMenu => after(After::Menu { hwnd: w.hwnd, items: sort_menu(w), ctx: MenuCtx { paths: Vec::new(), folder: None } }),
        Hit::TogglePreview => exec(sh, w, Command::TogglePreview),
        Hit::Sidebar(i) => {
            if let Some(item) = sh.sidebar.get(i).cloned() {
                navigate(sh, w, item.target);
            }
        }
        Hit::SortColumn(by) => {
            let mut s = w.ts().tab.sort;
            if s.by == by {
                s.descending = !s.descending;
            } else {
                s.by = by;
                s.descending = by != SortBy::Name;
            }
            set_sort(sh, w, s);
        }
        Hit::Row(_) | Hit::Drive(_) | Hit::ListBackground | Hit::PreviewPane => {}
    }
}

/// Mouse press: selection (rows), focus changes, scrollbar drag, drag tracking.
fn on_lbutton_down(sh: &mut Shared, w: &mut Win, pt: (f32, f32)) {
    let m = mods();
    let hit = hit_at(w, pt);
    // Leaving a field commits / cancels it.
    match (w.focus, hit) {
        (Focus::Rename, Some(Hit::Row(i))) if w.rename.as_ref().is_some_and(|(p, _)| w.ts().folder.index_of(p) == Some(i)) => {}
        (Focus::Rename, _) => commit_rename(sh, w),
        (Focus::Path, Some(Hit::PathBar)) | (Focus::Search, Some(Hit::SearchBox)) => {}
        (Focus::Path | Focus::Search, _) => set_focus(w, Focus::List),
        _ => {}
    }
    let scrollbar = w.layout.scrollbar.contains(pt) && w.content_h > w.layout.view.h;
    let mut collapse = None;
    let count = w.rows();
    match hit {
        Some(Hit::Row(i)) => {
            let selected = w.ts().tab.selection.contains(&i);
            if selected && !m.ctrl && !m.shift {
                collapse = Some(i);
                w.ts_mut().tab.focus = Some(i);
            } else {
                w.ts_mut().tab.click(i, count, m.ctrl, m.shift);
            }
        }
        Some(Hit::Drive(i)) => {
            let n = sh.drives.len();
            w.ts_mut().tab.click(i, n, false, false);
        }
        Some(Hit::ListBackground) if !scrollbar => {
            if !m.ctrl && !m.shift {
                w.ts_mut().tab.clear_selection();
            }
        }
        _ => {}
    }
    w.press = Some(Press { pt, hit, collapse, scrollbar });
    if scrollbar {
        scrollbar_to(w, pt.1);
    }
    // SAFETY: capture for our own window.
    unsafe {
        SetCapture(w.hwnd);
    }
}

fn scrollbar_to(w: &mut Win, y: f32) {
    let sb = w.layout.scrollbar;
    let frac = ((y - sb.y) / sb.h.max(1.0)).clamp(0.0, 1.0);
    let max = (w.content_h - w.layout.view.h).max(0.0);
    w.scroll.jump_to(frac * max);
}

fn on_lbutton_up(sh: &mut Shared, w: &mut Win, pt: (f32, f32)) {
    // SAFETY: releasing our own capture (WM_CAPTURECHANGED re-enters and gets default handling).
    unsafe {
        let _ = ReleaseCapture();
    }
    let Some(press) = w.press.take() else { return };
    if press.scrollbar {
        return;
    }
    let hit = hit_at(w, pt);
    if let (Some(i), Some(Hit::Row(j))) = (press.collapse, hit) {
        if i == j {
            let n = w.rows();
            w.ts_mut().tab.click(i, n, false, false);
        }
    }
    if hit.is_some() && hit == press.hit {
        if let Some(h) = hit {
            on_click(sh, w, h);
        }
    }
}

fn on_mouse_move(w: &mut Win, pt: (f32, f32), left_down: bool) {
    w.mouse = Some(pt);
    if !w.tracking {
        let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: w.hwnd, dwHoverTime: 0 };
        // SAFETY: valid struct for our own window.
        w.tracking = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
    }
    let Some(press) = w.press else { return };
    if !left_down {
        w.press = None;
        return;
    }
    if press.scrollbar {
        scrollbar_to(w, pt.1);
        return;
    }
    let moved = ((pt.0 - press.pt.0).powi(2) + (pt.1 - press.pt.1).powi(2)).sqrt();
    if let (Some(Hit::Row(i)), true) = (press.hit, moved >= DRAG_THRESHOLD_DIP) {
        if matches!(w.ts().tab.location(), Location::Drives) {
            return;
        }
        w.press = None;
        // SAFETY: the modal drag owns the mouse from here.
        unsafe {
            let _ = ReleaseCapture();
        }
        if !w.ts().tab.selection.contains(&i) {
            let n = w.rows();
            w.ts_mut().tab.click(i, n, false, false);
        }
        let paths = w.selected_paths();
        if !paths.is_empty() {
            after(After::Drag { paths, thumb: None });
        }
    }
}

fn on_wheel(w: &mut Win, delta: i32) {
    w.scroll.wheel(delta, WHEEL_NOTCH_DIP);
    w.ensure_frames();
}

fn on_frame(w: &mut Win) {
    let now = Instant::now();
    let dt = w.last_frame.map_or(1.0 / 60.0, |t| now.duration_since(t).as_secs_f32()).min(0.1);
    w.last_frame = Some(now);
    if !w.scroll.step(dt) {
        // Settled: stop frame delivery (0 Hz idle).
        w.frame = None;
        w.last_frame = None;
    }
}

/// A drop arrived over `slot` (or the whole window).
fn on_drop(sh: &mut Shared, w: &mut Win, payload: aether_oleio::drop::DropPayload) {
    let dest = match payload.slot.and_then(|s| w.drop_targets.get(s).cloned()) {
        Some(d) => Some(d),
        None => w.current_folder().map(DropDest::Folder),
    };
    // Sidebar items are hit-tested here (not published as zones) so their order can change freely.
    let dest = {
        let mut client = POINT { x: payload.pt.0, y: payload.pt.1 };
        // SAFETY: our own window.
        let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(w.hwnd, &mut client) };
        let pt = to_dip(w.hwnd, (client.x, client.y));
        match hit_at(w, pt) {
            Some(Hit::Sidebar(i)) => sh.sidebar.get(i).and_then(sidebar_drop_dest).or(dest),
            _ => dest,
        }
    };
    let Some(dest) = dest else {
        w.set_status("Drop files into a folder");
        return;
    };
    match drop_op(&payload.paths, &dest, payload.copy, payload.effect.max(1)) {
        Some(op) => submit(sh, w, op, false),
        None => w.set_status("Already here"),
    }
}

fn window_session(w: &Win) -> WindowSession {
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: our own window.
    let placed = unsafe { GetWindowPlacement(w.hwnd, &mut wp) }.is_ok();
    let r = wp.rcNormalPosition;
    WindowSession {
        tabs: w.tabs.iter().map(|t| TabSession::of(&t.tab)).collect(),
        active: w.active,
        rect: placed.then_some([r.left, r.top, r.right, r.bottom]),
        // SAFETY: plain query.
        maximized: unsafe { IsZoomed(w.hwnd) }.as_bool(),
        preview: w.preview_on,
    }
}

fn save_session(app: &mut App, closing: Option<HWND>) {
    let all: Vec<WindowSession> = app.windows.iter().map(window_session).collect();
    let others: Vec<WindowSession> = app.windows.iter().filter(|w| Some(w.hwnd) != closing).map(window_session).collect();
    // Closing the last window keeps it for next time; closing one of several forgets it.
    app.sh.session.windows = if others.is_empty() { all } else { others };
    let _ = session::save(&app.sh.session);
}

fn reload_config(app: &mut App) {
    app.sh.cfg = aether_config::load_readonly().config;
    app.sh.tokens = DesignTokens::from_config(&app.sh.cfg);
    for w in &mut app.windows {
        w.painter.reset();
        apply_dark(w.hwnd, &app.sh.tokens);
        refresh(&app.sh, w);
    }
}

fn apply_dark(hwnd: HWND, tokens: &DesignTokens) {
    let (r, g, b, _) = aether_types::ThemePalette::to_rgba_f32(tokens.palette.panel_bg);
    let dark = 0.299 * r + 0.587 * g + 0.114 * b < 0.5;
    aether_ui::dwm::set_dark(hwnd, dark);
}

/// Where a launch or forwarded request opens: the Recycle Bin flag wins over any path.
fn request_location(req: &Request) -> (Location, Option<PathBuf>) {
    if req.recycle_bin {
        return (Location::RecycleBin, None);
    }
    resolve_launch(req.path.as_deref(), req.select.as_deref())
}

/// Handles a forwarded or initial launch request: a new window at the requested place.
fn open_request(req: &Request) -> After {
    let (loc, select) = request_location(req);
    let mut tab = Tab::new(loc);
    tab.select_after_load = select;
    After::NewWindow { tabs: vec![tab], active: 0, rect: None, maximized: false, preview: false }
}

/// Creates and shows a window (outside any state borrow).
fn create_window(tabs: Vec<Tab>, active: usize, rect: Option<[i32; 4]>, maximized: bool, preview: bool) -> Option<HWND> {
    let class = HSTRING::from(AppRole::Files.host_class().unwrap_or("AetherFilesHost"));
    // SAFETY: plain system query.
    let sys = unsafe { GetDpiForSystem() }.max(96) as i32;
    let (mut x, mut y, mut cw, mut ch) = (CW_USEDEFAULT, CW_USEDEFAULT, 1180 * sys / 96, 760 * sys / 96);
    if let Some([l, t, r, b]) = rect {
        let center = POINT { x: (l + r) / 2, y: (t + b) / 2 };
        // SAFETY: plain monitor query.
        if !unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONULL) }.is_invalid() && r - l > 200 && b - t > 150 {
            (x, y, cw, ch) = (l, t, r - l, b - t);
        }
    }
    // SAFETY: registered class; the window procedure handles the creation messages.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            &class,
            w!("Aether Files"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y,
            cw,
            ch,
            None,
            None,
            GetModuleHandleW(None).ok().map(|h| HINSTANCE(h.0)),
            None,
        )
    }
    .ok()?;
    with_app(|app| {
        let tabs: Vec<TabState> = tabs.into_iter().map(|t| app.sh.new_tab(t)).collect();
        let mut w = Win::new(hwnd, tabs, active, preview);
        w.scroll.jump_to(0.0);
        apply_dark(hwnd, &app.sh.tokens);
        app.windows.push(w);
    })?;
    chrome::install(hwnd);
    let target = aether_oleio::drop::DropTarget::new(hwnd, WM_APP_DROP);
    target.register(hwnd);
    // SAFETY: showing our own new window.
    unsafe {
        let _ = ShowWindow(hwnd, if maximized { SW_SHOWMAXIMIZED } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
    with_app(|app| {
        if let Some(w) = app.windows.iter_mut().find(|w| w.hwnd == hwnd) {
            refresh(&app.sh, w);
        }
        app.sh.session_changed();
    });
    Some(hwnd)
}

/// Runs queued [`After`] actions (state released).
fn flush_after() {
    loop {
        let Some(a) = AFTER.with(|q| {
            let mut q = q.borrow_mut();
            (!q.is_empty()).then(|| q.remove(0))
        }) else {
            break;
        };
        match a {
            After::Drag { paths, thumb } => {
                let strings: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                let t = thumb.as_ref().map(|t| aether_oleio::drag::DragThumb { width: t.width, height: t.height, bgra: &t.bgra });
                let _ = aether_oleio::drag::drag_files_with(&strings, t);
            }
            After::MoreOptions { hwnd, paths, pt } => {
                if let Err(e) = shell::more_options(hwnd, &paths, pt) {
                    with_win(hwnd, |_, w| w.set_status(e));
                }
            }
            After::Properties { hwnd, paths } => {
                if let Err(e) = shell::properties(hwnd, &paths) {
                    with_win(hwnd, |_, w| w.set_status(e));
                }
            }
            After::ConfirmDelete { hwnd, paths } => {
                let n = paths.len();
                let what = if n == 1 { format!("\u{201C}{}\u{201D}", display_name(&paths[0])) } else { format!("these {n} items") };
                if shell::confirm(hwnd, "Delete permanently", &format!("Permanently delete {what}? This can\u{2019}t be undone.")) {
                    with_win(hwnd, |sh, w| submit(sh, w, Op::Delete { items: paths }, false));
                }
            }
            After::ConfirmEmptyBin { hwnd } => {
                if shell::confirm(hwnd, "Empty Recycle Bin", "Permanently delete everything in the Recycle Bin?") {
                    let r = aether_system::recycle::empty();
                    with_win(hwnd, |sh, w| {
                        match r {
                            Ok(()) => w.set_status("Recycle Bin emptied"),
                            Err(e) => w.set_status(e),
                        }
                        let ts = &mut w.tabs[w.active];
                        sh.load(ts);
                    });
                }
            }
            After::Menu { hwnd, items, ctx } => show_menu(hwnd, items, ctx),
            After::NewWindow { tabs, active, rect, maximized, preview } => {
                let _ = create_window(tabs, active, rect, maximized, preview);
            }
            After::Destroy(hwnd) => {
                // SAFETY: destroying our own window (WM_DESTROY runs re-entrantly with the state released).
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            After::Focus(hwnd) => {
                // SAFETY: focusing our own window.
                unsafe {
                    let _ = SetFocus(Some(hwnd));
                }
            }
        }
        // Anything above may have changed state.
        with_app(|app| {
            for w in &mut app.windows {
                sync_preview(&app.sh, w);
                refresh(&app.sh, w);
            }
        });
    }
}

fn with_win<R>(hwnd: HWND, f: impl FnOnce(&mut Shared, &mut Win) -> R) -> Option<R> {
    with_app(|app| {
        let App { sh, windows } = app;
        let w = windows.iter_mut().find(|w| w.hwnd == hwnd)?;
        Some(f(sh, w))
    })
    .flatten()
}

fn show_menu(hwnd: HWND, items: Vec<MenuEntry>, ctx: MenuCtx) {
    let Some((tokens, gfx)) = with_app(|app| (app.sh.tokens.clone(), app.sh.gfx.clone())) else { return };
    let mut pt = POINT::default();
    // SAFETY: plain queries.
    let work = unsafe {
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        mi.rcWork
    };
    let state = MenuState::new(items, (pt.x as f32, pt.y as f32), Rect::new(work.left as f32, work.top as f32, (work.right - work.left) as f32, (work.bottom - work.top) as f32), dpi_of(hwnd));
    MENU_CTX.with(|c| *c.borrow_mut() = Some((hwnd, ctx)));
    MENU.with(|m| {
        let mut m = m.borrow_mut();
        let host = m.get_or_insert_with(ContextMenuHost::default);
        if host.show(&gfx, &tokens, state).is_ok() {
            host.set_notify(hwnd, WM_APP_MENU);
        }
    });
}

fn pump_menu(hwnd: HWND) {
    let Some((tokens, gfx)) = with_app(|app| (app.sh.tokens.clone(), app.sh.gfx.clone())) else { return };
    let outcome = MENU.with(|m| m.borrow_mut().as_mut().and_then(|h| h.pump(&gfx, &tokens)));
    if let Some(MenuOutcome::Activated(id)) = outcome {
        let ctx = MENU_CTX.with(|c| c.borrow_mut().take());
        if let Some((owner, ctx)) = ctx.filter(|(o, _)| *o == hwnd) {
            with_win(owner, |sh, w| menu_action(sh, w, id.0, ctx));
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = shell::forward_menu_msg(msg, wp, lp) {
        return r;
    }
    // Chrome first: caption, resize borders, caption buttons (Snap Layouts on HTMAXBUTTON).
    let chrome_out = CHROME.with(|c| {
        let mut c = c.borrow_mut();
        let st = c.entry(hwnd.0 as isize).or_insert_with(|| ChromeState { caption_dip: ui::CAPTION_H, ..Default::default() });
        chrome::handle(hwnd, msg, wp, lp, st)
    });
    if let Some((r, ev)) = chrome_out {
        if ev.is_some_and(|e| e == ChromeEvent::Repaint) {
            with_win(hwnd, |sh, w| refresh(sh, w));
        }
        return r;
    }
    let r = handle(hwnd, msg, wp, lp);
    flush_after();
    match r {
        Some(r) => r,
        // SAFETY: default processing for our own window.
        None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// `Some(result)` when handled; `None` = default processing.
fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let cfg_msg = role_host::config_changed_msg();
    if cfg_msg != 0 && msg == cfg_msg {
        with_app(reload_config);
        return Some(LRESULT(0));
    }
    match msg {
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: paired BeginPaint / EndPaint inside WM_PAINT of our window.
            unsafe {
                let hdc = BeginPaint(hwnd, &mut ps);
                let painted = with_win(hwnd, |sh, w| {
                    if !w.painter.surface.has_frame() {
                        w.invalidate_all();
                        refresh(sh, w);
                    }
                    w.painter.surface.blit(hdc, ps.rcPaint)
                });
                let _ = EndPaint(hwnd, &ps);
                if painted.is_none() {
                    post(hwnd, WM_APP_REFRESH);
                }
            }
            Some(LRESULT(0))
        }
        WM_APP_REFRESH => {
            with_win(hwnd, |sh, w| refresh(sh, w));
            Some(LRESULT(0))
        }
        WM_SIZE => {
            if with_win(hwnd, |sh, w| {
                w.invalidate_all();
                refresh(sh, w);
            })
            .is_none()
            {
                post(hwnd, WM_APP_REFRESH);
            }
            Some(LRESULT(0))
        }
        WM_GETMINMAXINFO => {
            let mmi = lp.0 as *mut MINMAXINFO;
            if !mmi.is_null() {
                let s = dpi_of(hwnd) as i32;
                // SAFETY: the system passes a valid MINMAXINFO.
                unsafe {
                    (*mmi).ptMinTrackSize = POINT { x: 520 * s / 96, y: 360 * s / 96 };
                }
            }
            Some(LRESULT(0))
        }
        WM_DPICHANGED => {
            let r = lp.0 as *const RECT;
            if !r.is_null() {
                // SAFETY: the suggested rect from the system; SetWindowPos re-enters (WM_SIZE posts a refresh).
                unsafe {
                    let r = *r;
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            with_win(hwnd, |sh, w| {
                w.painter.reset();
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_ACTIVATE => {
            let active = (wp.0 & 0xFFFF) != 0;
            with_win(hwnd, |sh, w| {
                w.active_window = active;
                refresh(sh, w);
            });
            None
        }
        WM_MOUSEMOVE => {
            let pt = to_dip(hwnd, lparam_pt(lp));
            let left = wp.0 & 0x0001 != 0;
            with_win(hwnd, |sh, w| {
                on_mouse_move(w, pt, left);
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            with_win(hwnd, |sh, w| {
                w.tracking = false;
                w.mouse = None;
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => {
            after(After::Focus(hwnd));
            let pt = to_dip(hwnd, lparam_pt(lp));
            with_win(hwnd, |sh, w| {
                on_lbutton_down(sh, w, pt);
                sync_preview(sh, w);
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            let pt = to_dip(hwnd, lparam_pt(lp));
            with_win(hwnd, |sh, w| {
                on_lbutton_up(sh, w, pt);
                sync_preview(sh, w);
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_LBUTTONDBLCLK => {
            let pt = to_dip(hwnd, lparam_pt(lp));
            with_win(hwnd, |sh, w| {
                match hit_at(w, pt) {
                    Some(Hit::Row(i)) | Some(Hit::Drive(i)) => {
                        let n = w.rows().max(sh.drives.len());
                        w.ts_mut().tab.click(i, n, false, false);
                        open_entry(sh, w, i);
                    }
                    Some(Hit::Tab(_)) | None => {}
                    Some(h @ (Hit::Back | Hit::Forward | Hit::Up)) => on_click(sh, w, h),
                    _ => {}
                }
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_RBUTTONUP => {
            let pt = to_dip(hwnd, lparam_pt(lp));
            let mut screen = POINT { x: lparam_pt(lp).0, y: lparam_pt(lp).1 };
            // SAFETY: our own window.
            let _ = unsafe { ClientToScreen(hwnd, &mut screen) };
            with_win(hwnd, |sh, w| {
                let hit = hit_at(w, pt);
                match hit {
                    Some(Hit::Row(i)) => {
                        if !w.ts().tab.selection.contains(&i) {
                            let n = w.rows();
                            w.ts_mut().tab.click(i, n, false, false);
                        }
                        open_menu(sh, w, (screen.x, screen.y), false);
                    }
                    Some(Hit::ListBackground) => {
                        w.ts_mut().tab.clear_selection();
                        open_menu(sh, w, (screen.x, screen.y), true);
                    }
                    Some(Hit::Sidebar(i)) => {
                        if let Some(Location::Folder(p)) = sh.sidebar.get(i).map(|s| s.target.clone()) {
                            after(After::Menu {
                                hwnd,
                                items: vec![
                                    action(M_NEW_TAB, "Open in new tab", Some('\u{E8A7}'), None),
                                    action(M_NEW_WINDOW, "Open in new window", Some('\u{E8A7}'), None),
                                    if sh.session.is_pinned(&p) { action(M_UNPIN, "Unpin from Quick Access", Some('\u{E77A}'), None) } else { action(M_PIN, "Pin to Quick Access", Some('\u{E718}'), None) },
                                    action(M_PROPERTIES, "Properties", Some('\u{E946}'), None),
                                ],
                                ctx: MenuCtx { paths: vec![p], folder: None },
                            });
                        }
                    }
                    Some(Hit::Tab(i)) => {
                        w.active = i.min(w.tabs.len() - 1);
                        switched_tab(w);
                    }
                    _ => {}
                }
                sync_preview(sh, w);
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_MBUTTONUP => {
            let pt = to_dip(hwnd, lparam_pt(lp));
            with_win(hwnd, |sh, w| {
                match hit_at(w, pt) {
                    Some(Hit::Tab(i)) | Some(Hit::CloseTab(i)) => close_tab(sh, w, i),
                    Some(Hit::Row(i)) => {
                        if let Some(e) = w.ts().folder.row(i).filter(|e| e.is_dir).cloned() {
                            let ts = sh.new_tab(Tab::new(Location::Folder(e.path)));
                            w.tabs.push(ts);
                        }
                    }
                    _ => {}
                }
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_XBUTTONUP => {
            let back = ((wp.0 >> 16) & 0xFFFF) == 1;
            with_win(hwnd, |sh, w| {
                exec(sh, w, if back { Command::Back } else { Command::Forward });
                refresh(sh, w);
            });
            Some(LRESULT(1))
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
            with_win(hwnd, |sh, w| {
                on_wheel(w, delta);
                refresh(sh, w);
            });
            Some(LRESULT(0))
        }
        WM_AETHER_FRAME => {
            pacer::receive(wp.0, lp.0);
            with_win(hwnd, |sh, w| {
                if w.frame.as_ref().is_some_and(|t| t.id() == pacer::token_of(wp.0)) {
                    on_frame(w);
                    refresh(sh, w);
                }
            });
            Some(LRESULT(0))
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u16;
            let handled = with_win(hwnd, |sh, w| {
                let h = on_key(sh, w, vk, msg == WM_SYSKEYDOWN);
                if h {
                    sync_preview(sh, w);
                    refresh(sh, w);
                }
                h
            })
            .unwrap_or(false);
            handled.then_some(LRESULT(0))
        }
        WM_CHAR => {
            let unit = wp.0 as u16;
            with_win(hwnd, |sh, w| {
                if on_char(w, unit) {
                    sync_preview(sh, w);
                    refresh(sh, w);
                }
            });
            Some(LRESULT(0))
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_CARET => {
                    with_win(hwnd, |sh, w| {
                        w.caret_on = !w.caret_on;
                        refresh(sh, w);
                    });
                }
                TIMER_STATUS => {
                    // SAFETY: our own timer.
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_STATUS);
                    }
                    with_win(hwnd, |sh, w| {
                        w.status.clear();
                        refresh(sh, w);
                    });
                }
                _ => {}
            }
            Some(LRESULT(0))
        }
        WM_COPYDATA => {
            // SAFETY: `lp` is the COPYDATASTRUCT of the WM_COPYDATA being handled.
            let payload = unsafe { role_host::parse_forward_copydata(lp) };
            match payload.and_then(|p| Request::from_payload(&p)) {
                Some(req) => {
                    after(open_request(&req));
                    Some(LRESULT(1))
                }
                None => Some(LRESULT(0)),
            }
        }
        WM_APP_DROP => {
            // SAFETY: posted by our drop target with an owned payload, taken once.
            if let Some(p) = unsafe { aether_oleio::drop::take_payload(lp) } {
                with_win(hwnd, |sh, w| {
                    on_drop(sh, w, p);
                    refresh(sh, w);
                });
            }
            Some(LRESULT(0))
        }
        WM_APP_MENU => {
            pump_menu(hwnd);
            Some(LRESULT(0))
        }
        WM_DEVICECHANGE => {
            with_app(|app| app.sh.refresh_drives());
            None
        }
        WM_CLOSE => {
            with_app(|app| save_session(app, Some(hwnd)));
            after(After::Destroy(hwnd));
            Some(LRESULT(0))
        }
        WM_DESTROY => {
            aether_oleio::drop::revoke(hwnd);
            CHROME.with(|c| c.borrow_mut().remove(&(hwnd.0 as isize)));
            let last = with_app(|app| {
                if let Some(i) = app.windows.iter().position(|w| w.hwnd == hwnd) {
                    let mut w = app.windows.remove(i);
                    for t in &mut w.tabs {
                        t.stop();
                    }
                }
                app.windows.is_empty()
            })
            .unwrap_or(false);
            if last {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
            }
            Some(LRESULT(0))
        }
        WM_ENDSESSION => {
            with_app(|app| save_session(app, None));
            None
        }
        _ => None,
    }
}

extern "system" fn pump_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP_WAKE => {
            with_app(poll);
            flush_after();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_SAVE => {
            // SAFETY: our own timer.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SAVE);
            }
            with_app(|app| save_session(app, None));
            LRESULT(0)
        }
        // SAFETY: default processing for our own window.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn register_classes() -> bool {
    // SAFETY: class registration with static names and procedures.
    unsafe {
        let hinst = GetModuleHandleW(None).ok().map(|h| HINSTANCE(h.0)).unwrap_or_default();
        let class = HSTRING::from(AppRole::Files.host_class().unwrap_or("AetherFilesHost"));
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        let pump = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(pump_proc), hInstance: hinst, lpszClassName: PUMP_CLASS, ..Default::default() };
        RegisterClassExW(&wc) != 0 && RegisterClassExW(&pump) != 0
    }
}

/// The role entry point (after argument parsing).
pub fn run(req: Request) -> i32 {
    let class = AppRole::Files.host_class().unwrap_or("AetherFilesHost");
    if role_host::find_and_forward(class, &req.to_payload()) {
        return 0;
    }
    // SAFETY: process-wide DPI awareness before any window exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let com = ComApartment::sta();
    if !com.is_usable() {
        return 3;
    }
    // A failed cap is not fatal. The job kills its processes when its handle closes
    // (`KILL_ON_JOB_CLOSE`), so the handle must live until the process exits.
    if let Ok(job) = role_host::apply_job_memory_cap(AppRole::Files.mem_cap_mb()) {
        std::mem::forget(job);
    }
    // SAFETY: OLE for drag and drop and the clipboard on this STA (balanced below).
    let ole = unsafe { OleInitialize(None) }.is_ok();
    let code = run_loop(req);
    // Release all Direct2D / COM state before OLE & COM teardown so TLS cleanup never touches D2D/WARP.
    aether_ui::overlay::clear_thread_gfx();
    if ole {
        // SAFETY: balances the successful OleInitialize.
        unsafe { OleUninitialize() };
    }
    drop(com);
    code
}

fn cleanup_loop_tls(pump: HWND) {
    crate::shell::clear_active_menu();
    MENU_CTX.with(|m| {
        if let Ok(mut g) = m.try_borrow_mut() {
            g.take();
        }
    });
    MENU.with(|m| {
        if let Ok(mut g) = m.try_borrow_mut() {
            g.take();
        }
    });
    AFTER.with(|q| {
        if let Ok(mut g) = q.try_borrow_mut() {
            g.clear();
        }
    });
    CHROME.with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            g.clear();
        }
    });
    APP.with(|a| {
        if let Ok(mut g) = a.try_borrow_mut() {
            g.take();
        }
    });
    if !pump.is_invalid() {
        // SAFETY: message-only window owned by this thread.
        unsafe {
            let _ = DestroyWindow(pump);
        }
    }
}

fn run_loop(req: Request) -> i32 {
    if !register_classes() {
        return 4;
    }
    // SAFETY: message-only window of our registered class.
    let pump = unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), PUMP_CLASS, w!(""), Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, GetModuleHandleW(None).ok().map(|h| HINSTANCE(h.0)), None)
    };
    let Ok(pump) = pump else { return 5 };
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else {
        cleanup_loop_tls(pump);
        return 6;
    };
    let cfg = aether_config::load_readonly().config;
    let tokens = DesignTokens::from_config(&cfg);
    let (events_tx, events_rx) = mpsc::channel();
    let (preview_tx, preview_rx) = mpsc::channel();
    let session = session::load();
    let mut sh = Shared {
        gfx,
        tokens,
        thumbs: ThumbService::new(Some((pump.0 as isize, WM_APP_WAKE))),
        ops: OpWorker::start(Some((pump.0 as isize, WM_APP_WAKE))),
        journal: UndoJournal::default(),
        session,
        cfg,
        events_tx,
        events_rx,
        preview_tx,
        preview_rx,
        pump,
        next_id: 0,
        drives: Vec::new(),
        known: known_folders(),
        sidebar: Vec::new(),
        cut: Vec::new(),
        op_origin: HashMap::new(),
    };
    sh.rebuild_sidebar();
    sh.refresh_drives();
    let restore: Vec<WindowSession> = if req.path.is_none() && req.select.is_none() && !req.recycle_bin { sh.session.windows.clone() } else { Vec::new() };
    APP.with(|a| *a.borrow_mut() = Some(App { sh, windows: Vec::new() }));

    let mut opened = 0;
    for ws in restore {
        let tabs: Vec<Tab> = ws.tabs.iter().map(TabSession::to_tab).filter(|t| t.location().folder().is_none_or(Path::is_dir)).collect();
        if tabs.is_empty() {
            continue;
        }
        if create_window(tabs, ws.active, ws.rect, ws.maximized, ws.preview).is_some() {
            opened += 1;
        }
    }
    if opened == 0 {
        if let After::NewWindow { tabs, active, rect, maximized, preview } = open_request(&req) {
            if create_window(tabs, active, rect, maximized, preview).is_none() {
                cleanup_loop_tls(pump);
                return 7;
            }
        }
    }
    flush_after();
    let mut msg = MSG::default();
    // SAFETY: standard message loop on this thread (`> 0` exits on both WM_QUIT (0) and error (-1)).
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    cleanup_loop_tls(pump);
    0
}

#[allow(dead_code)]
fn restore_window(hwnd: HWND) {
    // SAFETY: plain show call.
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_open_in_aether_video_only_with_files_internal() {
        let rec = Path::new(r"C:\Videos\Clip 01.MKV");
        assert_eq!(file_open_route(rec, true), FileOpen::Video);
        assert_eq!(file_open_route(rec, false), FileOpen::Default, "off by default: Windows' handler");
        for other in [r"C:\a.png", r"C:\a.srt", r"C:\a.txt", r"C:\noext", r"C:\a.flv"] {
            assert_eq!(file_open_route(Path::new(other), true), FileOpen::Default, "{other}");
        }
        for ext in VIDEO_ROLE_EXTS {
            assert!(is_video_role_path(Path::new(&format!(r"C:\v\a.{}", ext.to_uppercase()))), "{ext}");
        }
        let ids = [
            M_OPEN, M_OPEN_PHOTOS, M_TERMINAL, M_CUT, M_COPY, M_PASTE, M_COPY_PATH, M_RENAME, M_DELETE, M_PROPERTIES, M_MORE, M_NEW_FOLDER, M_PIN,
            M_UNPIN, M_NEW_TAB, M_NEW_WINDOW, M_EMPTY_BIN, M_REFRESH, M_SELECT_ALL,
        ];
        assert!(!ids.contains(&M_OPEN_VIDEO), "menu id is unique");
    }

    #[test]
    fn env_expansion_keeps_unknown_vars() {
        std::env::set_var("AETHER_FILES_TEST_VAR", r"C:\X");
        assert_eq!(expand_env(r"%AETHER_FILES_TEST_VAR%\sub"), r"C:\X\sub");
        assert_eq!(expand_env("%NOPE_NOT_SET_42%"), "%NOPE_NOT_SET_42%");
        assert_eq!(expand_env("50% off"), "50% off");
        assert_eq!(expand_env("plain"), "plain");
    }

    #[test]
    fn recycle_bin_request_opens_bin_on_launch_and_forward() {
        let fresh = Request::from_args(&["exe".into(), "--files".into(), "--recycle-bin".into()]);
        assert_eq!(request_location(&fresh), (Location::RecycleBin, None));
        let fwd = Request::from_payload(&fresh.to_payload()).expect("payload");
        assert_eq!(request_location(&fwd), (Location::RecycleBin, None));
        let uri = Request::from_args(&["exe".into(), "--files".into(), "shell:RecycleBinFolder".into()]);
        assert_eq!(request_location(&uri).0, Location::RecycleBin);
        let dir = std::env::temp_dir();
        let plain = Request { path: Some(dir.clone()), ..Request::default() };
        assert_eq!(request_location(&plain).0, Location::Folder(dir));
    }
}
