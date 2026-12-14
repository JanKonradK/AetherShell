//! Win32 host of the Photos role: one hidden `AetherPhotosHost` window (single-instance
//! forwarding target) plus any number of borderless photo windows on one STA UI thread.
//! Decoding, folder listing, previews, export, copy, wallpaper and recycle run on worker threads
//! and post their results back as boxed `WM_APP` messages.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use aether_config::ConfigStore;
use aether_files::listing::{self, Filter, SortSpec};
use aether_files::thumbs::ThumbService;
use aether_imaging::adjust::CancelToken;
use aether_imaging::annotate::{self, Annotation};
use aether_imaging::decode::{self, IMAGE_EXTENSIONS};
use aether_imaging::edit::{self, Aspect, EditOp, EditStack};
use aether_imaging::encode::{self, ExportFormat};
use aether_imaging::pyramid::Pyramid;
use aether_imaging::wic::ComScope;
use aether_imaging::{geom, ImageBuf};
use aether_oleio::drag::{build_image_clip_payload, write_clipboard, ClipPayload};
use aether_oleio::drop::{self as oledrop, DropTarget};
use aether_types::{AppRole, DesignTokens};
use aether_ui::chrome::{self, ChromeEvent, ChromeState};
use aether_ui::dirty::{Dirty, DirtyTracker};
use aether_ui::gfx::Gfx;
use aether_ui::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use aether_ui::present::RetainedSurface;
use aether_ui::role_host;
use aether_ui::scene::{hit_test, BitmapData, Cmd, FontRole, Rect};
use aether_ui::widgets::Slider;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ADD, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END,
    VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SUBTRACT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateMessage, CS_DBLCLKS, CW_USEDEFAULT, IDC_ARROW, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOWNORMAL, WINDOW_EX_STYLE,
    WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

use crate::model::*;
use crate::scene::{self, Ctx, Region};

const PHOTO_CLASS: PCWSTR = w!("AetherPhotosWindow");

const WM_DECODED: u32 = 0x8000 + 0x5A1;
const WM_FOLDER: u32 = 0x8000 + 0x5A2;
const WM_PREVIEW: u32 = 0x8000 + 0x5A3;
const WM_TASK: u32 = 0x8000 + 0x5A4;
const WM_VIEWBUF: u32 = 0x8000 + 0x5A5;
const WM_THUMB: u32 = 0x8000 + 0x5A6;
const WM_DROPPED: u32 = 0x8000 + 0x5A7;
const WM_OPEN_REQ: u32 = 0x8000 + 0x5A8;

/// `WM_MOUSELEAVE` (not exported by the `WindowsAndMessaging` bindings).
const WM_MOUSELEAVE: u32 = 0x02A3;

const TIMER_TOAST: usize = 1;
const TOAST_MS: u32 = 2600;

/// A window to open: `--photos <path> [--edit]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub path: PathBuf,
    pub edit: bool,
}

impl Request {
    /// Forwarding payload: `"view\n<path>"` / `"edit\n<path>"`.
    pub fn payload(&self) -> String {
        format!("{}\n{}", if self.edit { "edit" } else { "view" }, self.path.display())
    }

    pub fn parse_payload(s: &str) -> Option<Self> {
        let (mode, path) = s.split_once('\n')?;
        let edit = match mode {
            "edit" => true,
            "view" => false,
            _ => return None,
        };
        let path = PathBuf::from(path);
        (path.is_absolute() && path.is_file()).then_some(Self { path, edit })
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------------------------
// Worker results

struct Decoded {
    gen: u64,
    result: Result<Box<Loaded>, String>,
}

struct Loaded {
    path: PathBuf,
    info: DocInfo,
    source: Arc<ImageBuf>,
    view: Arc<ImageBuf>,
    view_turns: (u8, bool),
    stack: EditStack,
}

struct FolderResult {
    dir: PathBuf,
    items: Vec<FolderItem>,
}

struct PreviewResult {
    gen: u64,
    image: ImageBuf,
    uncropped: bool,
}

struct ViewBuf {
    gen: u64,
    view: Arc<ImageBuf>,
    turns: (u8, bool),
}

enum Task {
    Copied(Result<ClipPayload, String>),
    Wallpaper(Result<(), String>),
    Recycled { path: PathBuf, result: Result<(), String> },
    Exported { dest: PathBuf, overwrite: bool, result: Result<(), String> },
}

fn post_box<T>(hwnd: isize, msg: u32, value: T) {
    let p = Box::into_raw(Box::new(value));
    // SAFETY: posting to a window of this process; on failure we reclaim the box.
    let ok = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(p as isize)) }.is_ok();
    if !ok {
        // SAFETY: the message was not queued, so we still own `p`.
        drop(unsafe { Box::from_raw(p) });
    }
}

/// # Safety
/// `lp` must come from [`post_box`] with the same `T`, taken exactly once.
unsafe fn take_box<T>(lp: LPARAM) -> Option<Box<T>> {
    (lp.0 != 0).then(|| unsafe { Box::from_raw(lp.0 as *mut T) })
}

// ---------------------------------------------------------------------------------------------
// Per-window state

struct Win {
    hwnd: HWND,
    st: State,
    /// The persisted stack of the open image (viewer rotate edits it too).
    stack: EditStack,
    chrome: ChromeState,
    surface: RetainedSurface,
    tracker: DirtyTracker<(Region, u8)>,
    cmds: Vec<Cmd>,
    hits: Vec<(Rect, Act)>,
    sliders: Vec<(Act, Rect, Slider<'static>)>,
    built_for: Option<(i32, i32, u32)>,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    active: bool,
    load_gen: u64,
    view_gen: u64,
    preview_cancel: CancelToken,
    frame: Option<FrameToken>,
    last_frame: Option<Instant>,
    press: Option<(Act, (f32, f32))>,
    folder_dir: Option<PathBuf>,
}

impl Win {
    fn new(hwnd: HWND, req: &Request) -> Self {
        Self {
            hwnd,
            st: State::new(req.path.clone(), req.edit),
            stack: EditStack::default(),
            chrome: ChromeState::default(),
            surface: RetainedSurface::default(),
            tracker: DirtyTracker::new(),
            cmds: Vec::new(),
            hits: Vec::new(),
            sliders: Vec::new(),
            built_for: None,
            mouse: None,
            tracking: false,
            active: true,
            load_gen: 0,
            view_gen: 0,
            preview_cancel: CancelToken::default(),
            frame: None,
            last_frame: None,
            press: None,
            folder_dir: None,
        }
    }

    fn raw(&self) -> isize {
        self.hwnd.0 as isize
    }

    fn metrics(&self) -> ((i32, i32), u32, f32) {
        let mut rc = RECT::default();
        // SAFETY: queries on our own live window.
        let dpi = unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
            GetDpiForWindow(self.hwnd).max(96)
        };
        ((rc.right - rc.left, rc.bottom - rc.top), dpi, dpi as f32 / 96.0)
    }

    fn size_dip(&self) -> (f32, f32) {
        let (px, _, s) = self.metrics();
        (px.0 as f32 / s, px.1 as f32 / s)
    }

    fn layout(&self) -> Layout {
        let (w, h) = self.size_dip();
        self.st.layout(w, h)
    }
}

struct App {
    gfx: Gfx,
    tokens: DesignTokens,
    thumbs: ThumbService,
    wins: HashMap<isize, Win>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Work done after the app borrow is released (anything that may re-enter a window procedure).
enum Later {
    Destroy(HWND),
    SetPos(HWND, RECT),
    Open(Request),
    Title(HWND, String),
    Capture(HWND),
    Release,
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn run_later(later: Vec<Later>) {
    for l in later {
        // SAFETY: plain window calls on this UI thread, outside any app borrow.
        unsafe {
            match l {
                Later::Destroy(h) => {
                    let _ = DestroyWindow(h);
                }
                Later::SetPos(h, r) => {
                    let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                Later::Open(req) => open_window(&req),
                Later::Title(h, t) => {
                    let _ = SetWindowTextW(h, &HSTRING::from(t));
                }
                Later::Capture(h) => {
                    SetCapture(h);
                }
                Later::Release => {
                    let _ = ReleaseCapture();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Entry

/// Runs the Photos UI thread until the last window closes. COM (STA) and OLE must be initialised
/// on this thread by the caller.
pub fn run(first: Request) -> i32 {
    let gfx = match Gfx::new() {
        Ok(g) => g,
        Err(_) => return 1,
    };
    let tokens = load_tokens();
    // SAFETY: module handle / class registration / window creation on this thread.
    let host = unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return 1 };
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let host_class = HSTRING::from(AppRole::Photos.host_class().unwrap_or("AetherPhotosHost"));
        let hc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(host_class.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&hc);
        let pc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(photo_proc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: PHOTO_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&pc);
        // Hidden top-level (not message-only, so FindWindowW finds it).
        match CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(host_class.as_ptr()),
            w!("Aether Photos"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return 1,
        }
    };
    let thumbs = ThumbService::new(Some((host.0 as isize, WM_THUMB)));
    APP.with(|a| *a.borrow_mut() = Some(App { gfx, tokens, thumbs, wins: HashMap::new() }));
    open_window(&first);
    let mut msg = MSG::default();
    // SAFETY: standard message loop on this thread (`> 0` exits on both WM_QUIT and error -1).
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = DestroyWindow(host);
    }
    APP.with(|a| a.borrow_mut().take());
    0
}

fn load_tokens() -> DesignTokens {
    let store = ConfigStore::load();
    DesignTokens::from_config(store.config())
}

fn open_window(req: &Request) {
    // SAFETY: creating our own window class on this thread; size scaled by the system DPI.
    let hwnd = unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let s = GetDpiForSystem().max(96) as i32;
        let (w, h) = (1200 * s / 96, 820 * s / 96);
        let title = HSTRING::from(req.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Aether Photos".into()));
        match CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PHOTO_CLASS,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            w,
            h,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        }
    };
    let registered = with_app(|app| {
        let mut win = Win::new(hwnd, req);
        start_decode(&mut win, &req.path);
        start_folder(&mut win);
        app.wins.insert(hwnd.0 as isize, win);
    })
    .is_some();
    if !registered {
        // SAFETY: our window, never shown.
        let _ = unsafe { DestroyWindow(hwnd) };
        return;
    }
    chrome::install(hwnd);
    aether_ui::dwm::set_dark(hwnd, true);
    DropTarget::new(hwnd, WM_DROPPED).register(hwnd);
    // SAFETY: showing / focusing our own new window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
    with_app(|app| refresh(app, hwnd.0 as isize));
}

// ---------------------------------------------------------------------------------------------
// Workers

fn start_decode(win: &mut Win, path: &Path) {
    win.load_gen = next_id();
    let (gen, hwnd, path) = (win.load_gen, win.raw(), path.to_path_buf());
    let _ = std::thread::Builder::new().name("aether-photos-decode".into()).spawn(move || {
        let _com = ComScope::mta();
        let result = decode::decode_file(&path).map(|d| {
            let stack = edit::load(&path);
            let source = Arc::new(d.image);
            let f = stack.fold(source.width, source.height);
            let turns = (f.turns % 4, f.mirror);
            let view = view_image(&source, turns);
            Box::new(Loaded {
                info: DocInfo { width: source.width, height: source.height, file_size: d.file_size, format: d.format, exif: d.exif },
                path: path.clone(),
                source,
                view,
                view_turns: turns,
                stack,
            })
        });
        post_box(hwnd, WM_DECODED, Decoded { gen, result });
    });
}

fn view_image(source: &Arc<ImageBuf>, (turns, mirror): (u8, bool)) -> Arc<ImageBuf> {
    if turns == 0 && !mirror {
        return source.clone();
    }
    let mut v = geom::rotate90((**source).clone(), turns);
    if mirror {
        geom::flip(&mut v, true, false);
    }
    Arc::new(v)
}

fn start_folder(win: &mut Win) {
    let Some(dir) = win.st.path.parent().map(Path::to_path_buf) else { return };
    if win.folder_dir.as_deref().is_some_and(|d| same_path(d, &dir)) {
        return;
    }
    win.folder_dir = Some(dir.clone());
    let hwnd = win.raw();
    let _ = std::thread::Builder::new().name("aether-photos-folder".into()).spawn(move || {
        let filter = Filter::files_with_extensions(IMAGE_EXTENSIONS);
        let mut rows = listing::list_dir(&dir, &filter).unwrap_or_default();
        rows.retain(|e| !e.is_dir);
        listing::sort_entries(&mut rows, SortSpec::default());
        let items = rows
            .into_iter()
            .map(|e| FolderItem { path: e.path, name: e.name, size: e.size_bytes, mtime: e.mtime_100ns })
            .collect();
        post_box(hwnd, WM_FOLDER, FolderResult { dir, items });
    });
}

fn start_view_rotation(win: &mut Win) {
    let Some(doc) = &win.st.doc else { return };
    let f = win.stack.fold(doc.source.width, doc.source.height);
    let turns = (f.turns % 4, f.mirror);
    if turns == doc.view_turns {
        return;
    }
    win.view_gen = next_id();
    let (gen, hwnd, source) = (win.view_gen, win.raw(), doc.source.clone());
    let _ = std::thread::Builder::new().name("aether-photos-rotate".into()).spawn(move || {
        let view = view_image(&source, turns);
        post_box(hwnd, WM_VIEWBUF, ViewBuf { gen, view, turns });
    });
}

fn start_preview(win: &mut Win) {
    let (Some(doc), Some(e)) = (&win.st.doc, &win.st.editor) else { return };
    let f = e.folded((doc.source.width, doc.source.height));
    let uncropped = e.tool == Tool::Crop;
    let (proxy, scale) = (e.proxy.clone(), e.proxy_scale);
    let token = win.preview_cancel.clone();
    let gen = token.bump();
    let hwnd = win.raw();
    let _ = std::thread::Builder::new().name("aether-photos-preview".into()).spawn(move || {
        let stale = || token.is_stale(gen);
        let image = if uncropped {
            let mut img = edit::render_geometry(&proxy, &f, false, scale);
            if stale() || !aether_imaging::adjust::apply(&mut img, &f.adjust, &stale) {
                return;
            }
            Some(img)
        } else {
            edit::render(&proxy, &f, scale, &stale)
        };
        if let Some(image) = image {
            if !stale() {
                post_box(hwnd, WM_PREVIEW, PreviewResult { gen, image, uncropped });
            }
        }
    });
}

fn start_export(tokens: &DesignTokens, win: &mut Win, dest: PathBuf, fmt: ExportFormat, overwrite: bool) {
    let (Some(doc), Some(e)) = (&win.st.doc, &win.st.editor) else { return };
    let f = e.folded((doc.source.width, doc.source.height));
    let source = doc.source.clone();
    let tokens = tokens.clone();
    let hwnd = win.raw();
    win.st.busy = true;
    let _ = std::thread::Builder::new().name("aether-photos-export".into()).spawn(move || {
        let _com = ComScope::mta();
        let result = (|| {
            let gfx = Gfx::new().map_err(|e| e.message().to_string())?;
            let mut img = edit::render(&source, &f, 1.0, &|| false).ok_or("Cancelled")?;
            annotate::render_final(&gfx, &tokens, &mut img, &f.annotations)?;
            encode::export(&img, fmt, &dest).map(|_| ())
        })();
        post_box(hwnd, WM_TASK, Task::Exported { dest, overwrite, result });
    });
}

fn start_copy(win: &Win) {
    let (hwnd, path) = (win.raw(), win.st.path.to_string_lossy().into_owned());
    let _ = std::thread::Builder::new().name("aether-photos-copy".into()).spawn(move || {
        let p = build_image_clip_payload(&path);
        post_box(hwnd, WM_TASK, Task::Copied(Ok(p)));
    });
}

fn start_wallpaper(win: &Win) {
    let (hwnd, path) = (win.raw(), win.st.path.clone());
    let _ = std::thread::Builder::new().name("aether-photos-wallpaper".into()).spawn(move || {
        let _com = ComScope::mta();
        post_box(hwnd, WM_TASK, Task::Wallpaper(aether_system::wallpaper::set(None, &path)));
    });
}

fn start_recycle(win: &mut Win) {
    let (hwnd, path) = (win.raw(), win.st.path.clone());
    win.st.busy = true;
    let _ = std::thread::Builder::new().name("aether-photos-recycle".into()).spawn(move || {
        let _com = role_host::ComApartment::sta();
        let result = aether_system::recycle::recycle(std::slice::from_ref(&path));
        post_box(hwnd, WM_TASK, Task::Recycled { path, result });
    });
}

// ---------------------------------------------------------------------------------------------
// Effects

fn toast(win: &mut Win, text: impl Into<String>) {
    win.st.toast = Some(text.into());
    // SAFETY: timer on our own window.
    unsafe {
        SetTimer(Some(win.hwnd), TIMER_TOAST, TOAST_MS, None);
    }
}

fn apply_effects(app: &mut App, raw: isize, fx: Vec<Effect>, later: &mut Vec<Later>) {
    let tokens = app.tokens.clone();
    let Some(win) = app.wins.get_mut(&raw) else { return };
    let mut overlay = false;
    let mut preview = false;
    for e in fx {
        match e {
            Effect::Open(p) => {
                // Stacks are saved on every change (`SaveStack`); `st.path` already names `p`
                // here, so saving now would write the old image's history under the new path.
                win.stack = EditStack::default();
                win.preview_cancel.bump();
                win.st.doc = None;
                win.st.editor = None;
                start_decode(win, &p);
                later.push(Later::Title(win.hwnd, file_name(&p)));
                start_folder(win);
            }
            Effect::Copy(_) => start_copy(win),
            Effect::Wallpaper(_) => start_wallpaper(win),
            Effect::Recycle(_) => start_recycle(win),
            Effect::Export { dest, fmt, overwrite } => start_export(&tokens, win, dest, fmt, overwrite),
            Effect::SaveStack => save_stack(win),
            Effect::Preview => preview = true,
            Effect::Overlay => overlay = true,
            Effect::RotateView => start_view_rotation(win),
            Effect::Close => later.push(Later::Destroy(win.hwnd)),
        }
    }
    if preview {
        start_preview(win);
    }
    if overlay {
        rebuild_overlay(app, raw);
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn save_stack(win: &mut Win) {
    if let Some(e) = &win.st.editor {
        win.stack = e.stack.clone();
    }
    if win.st.doc.is_some() {
        let _ = edit::save(&win.st.path, &win.stack);
    }
}

/// Re-rasterises the annotation overlay at the preview size (one renderer with export).
fn rebuild_overlay(app: &mut App, raw: isize) {
    let App { gfx, tokens, wins, .. } = app;
    let Some(win) = wins.get_mut(&raw) else { return };
    let anns: Vec<Annotation> = win.st.annotations();
    let Some(e) = &mut win.st.editor else { return };
    let Some((pw, ph)) = e.preview_size() else { return };
    if e.preview_uncropped || anns.iter().all(|a| !a.is_vector()) {
        e.overlay = None;
        return;
    }
    e.overlay = match annotate::rasterize(gfx, tokens, &anns, pw, ph) {
        Ok(Some(ov)) => {
            e.overlay_gen = next_id();
            Some(((ov.x, ov.y), Arc::new(bitmap_of(ov.image))))
        }
        _ => None,
    };
}

fn bitmap_of(img: ImageBuf) -> BitmapData {
    BitmapData { key: next_id(), width: img.width, height: img.height, bgra: Arc::from(img.bgra.into_boxed_slice()) }
}

// ---------------------------------------------------------------------------------------------
// Scene / paint

fn thumb_key(path: &Path, px: u32) -> u64 {
    aether_imaging::fnv1a(0xcbf2_9ce4_8422_2325, path.to_string_lossy().as_bytes()) ^ u64::from(px).rotate_left(48)
}

/// Rebuilds the scene and invalidates what changed.
fn refresh(app: &mut App, raw: isize) {
    let App { gfx, tokens, thumbs, wins, .. } = app;
    let Some(win) = wins.get_mut(&raw) else { return };
    let (px, dpi, scale) = win.metrics();
    if px.0 <= 0 || px.1 <= 0 {
        return;
    }
    let size = (px.0 as f32 / scale, px.1 as f32 / scale);
    let thumb = |item: &FolderItem, tpx: u32| {
        thumbs.request(&item.path, item.mtime, item.size, tpx).map(|t| BitmapData {
            key: thumb_key(&item.path, tpx),
            width: t.width,
            height: t.height,
            bgra: t.bgra,
        })
    };
    let measure = |t: &str, role: FontRole| gfx.measure(tokens, t, role);
    let out = {
        let ctx = Ctx { st: &win.st, size, scale, active: win.active, chrome: &win.chrome, mouse: win.mouse, thumb: &thumb, measure: &measure };
        scene::build(&ctx, tokens)
    };
    win.chrome.interactive = out.interactive;
    let full = win.built_for != Some((px.0, px.1, dpi));
    win.tracker.set_surface(size.0, size.1);
    if full {
        win.tracker.invalidate();
    }
    win.tracker.begin();
    let mut seen: HashMap<Region, u8> = HashMap::new();
    for (k, range, bounds) in &out.regions {
        let n = seen.entry(*k).or_insert(0);
        win.tracker.item((*k, *n), scene::signature(&out.canvas.cmds[range.clone()]), *bounds);
        *n += 1;
    }
    let dirty = win.tracker.finish(scale);
    win.cmds = out.canvas.cmds;
    win.hits = out.canvas.hits;
    win.sliders = out.sliders;
    win.built_for = Some((px.0, px.1, dpi));
    // SAFETY: invalidation of our own window (async; WM_PAINT renders the dirty rect).
    unsafe {
        match dirty {
            Dirty::None => {}
            Dirty::Rect(r) => {
                let rc = RECT { left: r.l, top: r.t, right: r.r, bottom: r.b };
                let _ = InvalidateRect(Some(win.hwnd), Some(&rc), false);
            }
            Dirty::Full => {
                let _ = InvalidateRect(Some(win.hwnd), None, false);
            }
        }
    }
}

fn paint(app: &mut App, raw: isize) {
    let stale = app.wins.get(&raw).is_some_and(|w| {
        let (px, dpi, _) = w.metrics();
        w.built_for != Some((px.0, px.1, dpi))
    });
    if stale {
        refresh(app, raw);
    }
    let App { gfx, tokens, wins, .. } = app;
    let Some(win) = wins.get_mut(&raw) else { return };
    let (px, dpi, _) = win.metrics();
    let bg = tokens.palette.bar_bg | 0xFF;
    win.surface.paint(gfx, win.hwnd, px, dpi, tokens, bg, &win.cmds);
}

/// Subscribes to the pacer while the view animates (0 Hz when idle).
fn update_animation(win: &mut Win) {
    let moving = win.st.view.is_moving();
    if moving && win.frame.is_none() {
        win.frame = Some(pacer::subscribe(win.hwnd, RateCap::FULL_REDRAW));
        win.last_frame = Some(Instant::now());
    } else if !moving {
        win.frame = None;
    }
}

fn fit_view(win: &mut Win, snap: bool) {
    let (Some((w, h)), l) = (win.st.view_size(), win.layout()) else { return };
    let (_, _, scale) = win.metrics();
    win.st.view.fit_to(w, h, l.viewport, scale, snap);
}

fn relayout(win: &mut Win) {
    let l = win.layout();
    let (_, _, scale) = win.metrics();
    if let Some(sz) = win.st.view_size() {
        if win.st.view.fit {
            win.st.view.fit_to(sz.0, sz.1, l.viewport, scale, true);
        } else {
            win.st.view.clamp(sz, l.viewport, scale);
        }
    }
    if l.film.h > 0.0 {
        win.st.reveal_in_film(l.film);
    }
}

// ---------------------------------------------------------------------------------------------
// Input

fn key_down(vk: u16) -> bool {
    // SAFETY: keyboard state query.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

fn lparam_pt(lp: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

/// Point → normalised coordinates of the editor image.
fn norm_point(win: &Win, pt: (f32, f32)) -> Option<(f32, f32)> {
    let r = win.st.editor_image_rect(win.layout().canvas)?;
    Some((((pt.0 - r.x) / r.w.max(1.0)).clamp(0.0, 1.0), ((pt.1 - r.y) / r.h.max(1.0)).clamp(0.0, 1.0)))
}

fn swatch_color(tokens: &DesignTokens, i: u8) -> u32 {
    scene::swatch_colors(tokens)[(i as usize).min(SWATCHES - 1)]
}

fn crop_frame(win: &Win) -> Option<((u32, u32), Option<f32>)> {
    let (doc, e) = (win.st.doc.as_ref()?, win.st.editor.as_ref()?);
    let f = e.folded((doc.source.width, doc.source.height));
    Some((f.oriented_size(doc.source.width, doc.source.height), e.aspect.ratio()))
}

fn slider_value(win: &Win, tokens: &DesignTokens, act: Act, x: f32) -> Option<f32> {
    win.sliders.iter().find(|(a, ..)| *a == act).map(|(_, r, s)| s.value_at(tokens, *r, x))
}

fn set_slider(win: &mut Win, act: Act, v: f32, drag: bool) -> Vec<Effect> {
    match act {
        Act::Adjust(i) => win.st.set_adjust(i as usize, v, drag),
        Act::Straighten => {
            if let Some(e) = &mut win.st.editor {
                if (e.straighten - v).abs() < 1e-4 {
                    return Vec::new();
                }
                e.straighten = v;
            }
            win.st.edit(EditOp::Straighten(v), drag)
        }
        Act::Quality => {
            win.st.jpeg_quality = v.round().clamp(1.0, 100.0) as u8;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn menu_item(win: &mut Win, item: MenuItem) -> Vec<Effect> {
    win.st.menu = None;
    let path = win.st.path.clone();
    match item {
        MenuItem::Copy if win.st.doc.is_some() => vec![Effect::Copy(path)],
        MenuItem::Wallpaper if win.st.doc.is_some() => vec![Effect::Wallpaper(path)],
        MenuItem::Fit => {
            fit_view(win, false);
            Vec::new()
        }
        MenuItem::Actual => {
            zoom_to(win, 1.0, None);
            Vec::new()
        }
        MenuItem::Delete => {
            win.st.sheet = Some(Sheet::Delete);
            Vec::new()
        }
        MenuItem::Overwrite => {
            win.st.sheet = Some(Sheet::Overwrite);
            win.st.sheet_more = false;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn zoom_to(win: &mut Win, target: f32, at: Option<(f32, f32)>) {
    let Some(sz) = win.st.view_size() else { return };
    let l = win.layout();
    let (_, _, scale) = win.metrics();
    let at = at.unwrap_or((l.viewport.x + l.viewport.w * 0.5, l.viewport.y + l.viewport.h * 0.5));
    win.st.view.zoom_at(target, at, sz, l.viewport, scale);
}

fn zoom_by(win: &mut Win, k: f32, at: Option<(f32, f32)>) {
    let t = win.st.view.zoom.target() * k;
    zoom_to(win, t, at);
}

fn confirm_sheet(win: &mut Win) -> Vec<Effect> {
    let Some(sheet) = win.st.sheet else { return Vec::new() };
    if win.st.busy {
        return Vec::new();
    }
    match sheet {
        Sheet::Delete => {
            win.st.sheet = None;
            vec![Effect::Recycle(win.st.path.clone())]
        }
        Sheet::Export => {
            let fmt = win.st.export_format();
            win.st.sheet = None;
            let mut fx = win.st.commit_crop();
            fx.push(Effect::Export { dest: encode::copy_name(&win.st.path, fmt), fmt, overwrite: false });
            fx
        }
        Sheet::Overwrite => {
            win.st.sheet = None;
            let Some(fmt) = ExportFormat::for_path(&win.st.path, win.st.jpeg_quality) else { return Vec::new() };
            let mut fx = win.st.commit_crop();
            // The edits go into the file itself; its saved history (keyed by the current mtime)
            // would be orphaned. On failure the editor still holds the stack and saves it again.
            let _ = edit::save(&win.st.path, &EditStack::default());
            fx.push(Effect::Export { dest: win.st.path.clone(), fmt, overwrite: true });
            fx
        }
    }
}

fn enter_editor(win: &mut Win) -> Vec<Effect> {
    if win.st.doc.is_none() || win.st.editor.is_some() {
        return Vec::new();
    }
    win.st.view.vel = (0.0, 0.0);
    win.st.enter_editor(win.stack.clone())
}

fn exit_editor(win: &mut Win) -> Vec<Effect> {
    let mut fx = win.st.commit_crop();
    if let Some(e) = &win.st.editor {
        win.stack = e.stack.clone();
    }
    win.preview_cancel.bump();
    fx.extend(win.st.exit_editor());
    // The stack is already copied: `SaveStack` persists `win.stack`.
    fx
}

fn on_act(app: &mut App, raw: isize, act: Act, pt: (f32, f32), later: &mut Vec<Later>) -> Vec<Effect> {
    let tokens = app.tokens.clone();
    let Some(win) = app.wins.get_mut(&raw) else { return Vec::new() };
    let st = &mut win.st;
    // A focused field loses focus on any other click.
    if let Some(e) = &mut st.editor {
        if e.focus.is_some() && e.focus != Some(act) {
            let was = e.focus.take();
            if matches!(was, Some(Act::ResizeW | Act::ResizeH)) {
                st.sync_editor();
            }
        }
    }
    match act {
        Act::Info => {
            st.hud = !st.hud;
            Vec::new()
        }
        Act::Rotate => rotate_viewer(win),
        Act::Edit => enter_editor(win),
        Act::More => {
            let l = win.layout();
            let b = l.tool_button(VIEWER_TOOLS - 1, VIEWER_TOOLS);
            win.st.menu = if win.st.menu.is_some() { None } else { Some((b.right() - 260.0, CAPTION_H + 4.0)) };
            Vec::new()
        }
        Act::Prev => st.step_image(-1).into_iter().collect(),
        Act::Next => st.step_image(1).into_iter().collect(),
        Act::Film(i) => {
            win.press = Some((act, pt));
            win.st.drag = Some(Drag::FilmScroll { last: pt.0 });
            let _ = i;
            later.push(Later::Capture(win.hwnd));
            Vec::new()
        }
        Act::Viewport => {
            if st.sheet.is_some() || st.doc.is_none() {
                return Vec::new();
            }
            st.view.vel = (0.0, 0.0);
            st.view.fling.0.reset();
            st.view.fling.1.reset();
            st.drag = Some(Drag::Pan { last: pt, t: Instant::now() });
            later.push(Later::Capture(win.hwnd));
            Vec::new()
        }
        Act::Menu(item) => menu_item(win, item),
        Act::Scrim => {
            st.menu = None;
            if !st.busy {
                st.sheet = None;
                st.sheet_more = false;
            }
            Vec::new()
        }
        Act::SheetCancel => {
            st.sheet = None;
            st.sheet_more = false;
            Vec::new()
        }
        Act::SheetConfirm => confirm_sheet(win),
        Act::SheetMore => {
            st.sheet_more = !st.sheet_more;
            Vec::new()
        }
        Act::Format(i) => {
            st.export_fmt = i.min(2);
            Vec::new()
        }
        Act::Quality | Act::Straighten | Act::Adjust(_) => {
            win.st.drag = Some(Drag::Slider(act));
            later.push(Later::Capture(win.hwnd));
            match slider_value(win, &tokens, act, pt.0) {
                Some(v) => set_slider(win, act, v, true),
                None => Vec::new(),
            }
        }
        Act::Tool(t) => st.set_tool(t),
        Act::Aspect(i) => {
            st.set_aspect(Aspect::ALL[(i as usize).min(Aspect::ALL.len() - 1)]);
            st.commit_crop()
        }
        Act::RotL => st.edit(EditOp::Rotate90(-1), false),
        Act::RotR => st.edit(EditOp::Rotate90(1), false),
        Act::FlipH => st.edit(EditOp::Flip { h: true, v: false }, false),
        Act::FlipV => st.edit(EditOp::Flip { h: false, v: true }, false),
        Act::Markup(k) => {
            if let Some(e) = &mut st.editor {
                e.markup = k;
                e.draft = None;
                if k == MarkupKind::Text {
                    e.focus = Some(Act::TextField);
                    e.text.select_all();
                }
            }
            Vec::new()
        }
        Act::Swatch(i) => {
            if let Some(e) = &mut st.editor {
                e.swatch = i.min(SWATCHES as u8 - 1);
            }
            Vec::new()
        }
        Act::TextField | Act::ResizeW | Act::ResizeH => {
            if let Some(e) = &mut st.editor {
                e.focus = Some(act);
                match act {
                    Act::TextField => e.text.select_all(),
                    Act::ResizeW => e.resize_w.select_all(),
                    _ => e.resize_h.select_all(),
                };
            }
            Vec::new()
        }
        Act::ResizeLock => {
            if let Some(e) = &mut st.editor {
                e.lock = !e.lock;
            }
            Vec::new()
        }
        Act::ResizeApply => st.apply_resize(),
        Act::Undo => st.undo(),
        Act::Redo => st.redo(),
        Act::Reset => st.reset_edits(),
        Act::SaveCopy => {
            st.sheet = Some(Sheet::Export);
            st.sheet_more = false;
            Vec::new()
        }
        Act::Done => exit_editor(win),
        Act::Canvas => {
            let Some(n) = norm_point(win, pt) else { return Vec::new() };
            let Some(e) = &win.st.editor else { return Vec::new() };
            match (e.tool, e.markup) {
                (Tool::Markup, MarkupKind::Text) => {
                    let color = swatch_color(&tokens, e.swatch);
                    match win.st.draft_for(n, n, color) {
                        Some(a) => win.st.edit(EditOp::Annotate(a), false),
                        None => Vec::new(),
                    }
                }
                (Tool::Markup, _) => {
                    win.st.drag = Some(Drag::Draw { from: n });
                    later.push(Later::Capture(win.hwnd));
                    Vec::new()
                }
                _ => Vec::new(),
            }
        }
        Act::CropHandle(h) => {
            let (Some(n), Some(e)) = (norm_point(win, pt), &win.st.editor) else { return Vec::new() };
            win.st.drag = Some(Drag::CropHandle { handle: h, start: e.crop, from: n });
            later.push(Later::Capture(win.hwnd));
            Vec::new()
        }
        Act::CropMove => {
            let (Some(n), Some(e)) = (norm_point(win, pt), &win.st.editor) else { return Vec::new() };
            win.st.drag = Some(Drag::CropMove { start: e.crop, from: n });
            later.push(Later::Capture(win.hwnd));
            Vec::new()
        }
    }
}

fn rotate_viewer(win: &mut Win) -> Vec<Effect> {
    if win.st.doc.is_none() {
        return Vec::new();
    }
    win.stack.push(EditOp::Rotate90(1));
    win.st.view.fit = true;
    vec![Effect::SaveStack, Effect::RotateView]
}

fn mouse_move(app: &mut App, raw: isize, pt: (f32, f32)) -> Vec<Effect> {
    let tokens = app.tokens.clone();
    let Some(win) = app.wins.get_mut(&raw) else { return Vec::new() };
    win.mouse = Some(pt);
    let Some(drag) = win.st.drag else { return Vec::new() };
    match drag {
        Drag::Pan { last, t } => {
            let (dx, dy) = (pt.0 - last.0, pt.1 - last.1);
            let dt = t.elapsed().as_secs_f32();
            win.st.view.pan(dx, dy);
            win.st.view.fling.0.push(dt, dx);
            win.st.view.fling.1.push(dt, dy);
            if let Some(sz) = win.st.view_size() {
                let l = win.layout();
                let (_, _, scale) = win.metrics();
                win.st.view.clamp(sz, l.viewport, scale);
            }
            win.st.drag = Some(Drag::Pan { last: pt, t: Instant::now() });
            Vec::new()
        }
        Drag::Slider(act) => match slider_value(win, &tokens, act, pt.0) {
            Some(v) => set_slider(win, act, v, true),
            None => Vec::new(),
        },
        Drag::CropHandle { handle, start, from } => {
            let (Some(n), Some((frame, ratio))) = (norm_point(win, pt), crop_frame(win)) else { return Vec::new() };
            if let Some(e) = &mut win.st.editor {
                e.crop = drag_crop_handle(start, handle, n.0 - from.0, n.1 - from.1, ratio, frame);
            }
            Vec::new()
        }
        Drag::CropMove { start, from } => {
            let Some(n) = norm_point(win, pt) else { return Vec::new() };
            if let Some(e) = &mut win.st.editor {
                e.crop = move_crop(start, n.0 - from.0, n.1 - from.1);
            }
            Vec::new()
        }
        Drag::Draw { from } => {
            let Some(n) = norm_point(win, pt) else { return Vec::new() };
            let color = win.st.editor.as_ref().map_or(0, |e| swatch_color(&tokens, e.swatch));
            let d = win.st.draft_for(from, n, color);
            if let Some(e) = &mut win.st.editor {
                e.draft = d;
            }
            Vec::new()
        }
        Drag::FilmScroll { last } => {
            let l = win.layout();
            win.st.film_scroll = (win.st.film_scroll - (pt.0 - last)).clamp(0.0, win.st.film_max_scroll(l.film));
            win.st.drag = Some(Drag::FilmScroll { last: pt.0 });
            Vec::new()
        }
    }
}

fn mouse_up(app: &mut App, raw: isize, pt: (f32, f32), later: &mut Vec<Later>) -> Vec<Effect> {
    let Some(win) = app.wins.get_mut(&raw) else { return Vec::new() };
    let drag = win.st.drag.take();
    let press = win.press.take();
    if drag.is_some() {
        later.push(Later::Release);
    }
    match drag {
        Some(Drag::Pan { t, .. }) => {
            let fresh = t.elapsed().as_secs_f32() < 0.08;
            if fresh {
                win.st.view.vel = (win.st.view.fling.0.velocity(), win.st.view.fling.1.velocity());
            }
            Vec::new()
        }
        Some(Drag::Slider(_)) => {
            win.st.end_drag();
            Vec::new()
        }
        Some(Drag::CropHandle { .. } | Drag::CropMove { .. }) => win.st.commit_crop(),
        Some(Drag::Draw { .. }) => {
            let d = win.st.editor.as_mut().and_then(|e| e.draft.take());
            match d {
                Some(a) if meaningful(&a) => win.st.edit(EditOp::Annotate(a), false),
                _ => Vec::new(),
            }
        }
        Some(Drag::FilmScroll { .. }) => match press {
            Some((Act::Film(i), from)) if (pt.0 - from.0).abs() < 4.0 && (pt.1 - from.1).abs() < 4.0 => win.st.go_to(i).into_iter().collect(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

fn meaningful(a: &Annotation) -> bool {
    match a {
        Annotation::Arrow { a, b, .. } => (a.0 - b.0).abs() + (a.1 - b.1).abs() > 0.01,
        _ => {
            let b = a.bounds();
            b.w > 0.004 && b.h > 0.004
        }
    }
}

fn wheel(win: &mut Win, delta: f32, pt: (f32, f32)) {
    let l = win.layout();
    if win.st.editor.is_some() || win.st.sheet.is_some() {
        return;
    }
    if l.film.h > 0.0 && l.film.contains(pt) {
        win.st.film_scroll = (win.st.film_scroll - delta * 0.5).clamp(0.0, win.st.film_max_scroll(l.film));
        return;
    }
    if !l.viewport.contains(pt) {
        return;
    }
    if key_down(VK_CONTROL.0) {
        let k = ZOOM_STEP.powf(delta / 120.0);
        zoom_by(win, k, Some(pt));
    } else if let Some(sz) = win.st.view_size() {
        let (_, _, scale) = win.metrics();
        if key_down(VK_SHIFT.0) {
            win.st.view.pan(delta * 0.5, 0.0);
        } else {
            win.st.view.pan(0.0, delta * 0.5);
        }
        win.st.view.clamp(sz, l.viewport, scale);
    }
}

fn field_key(win: &mut Win, vk: u16) -> Option<Vec<Effect>> {
    let e = win.st.editor.as_mut()?;
    let focus = e.focus?;
    let ctrl = key_down(VK_CONTROL.0);
    let shift = key_down(VK_SHIFT.0);
    let input = match focus {
        Act::TextField => &mut e.text,
        Act::ResizeW => &mut e.resize_w,
        Act::ResizeH => &mut e.resize_h,
        _ => return None,
    };
    let mut changed = false;
    match vk {
        v if v == VK_BACK.0 => changed = if ctrl { input.backspace_word() } else { input.backspace() },
        v if v == VK_DELETE.0 => changed = input.delete_forward(ctrl),
        v if v == VK_LEFT.0 => {
            input.move_left(ctrl, shift);
        }
        v if v == VK_RIGHT.0 => {
            input.move_right(ctrl, shift);
        }
        v if v == VK_HOME.0 => {
            input.move_home(shift);
        }
        v if v == VK_END.0 => {
            input.move_end(shift);
        }
        v if v == u16::from(b'A') && ctrl => {
            input.select_all();
        }
        v if v == VK_ESCAPE.0 => {
            e.focus = None;
            win.st.sync_editor();
            return Some(Vec::new());
        }
        v if v == VK_RETURN.0 => {
            e.focus = None;
            return Some(match focus {
                Act::ResizeW | Act::ResizeH => win.st.apply_resize(),
                _ => Vec::new(),
            });
        }
        _ => return Some(Vec::new()),
    }
    if changed {
        win.st.resize_field_changed(focus);
    }
    Some(Vec::new())
}

fn char_input(win: &mut Win, c: char) {
    let Some(e) = win.st.editor.as_mut() else { return };
    let Some(focus) = e.focus else { return };
    if c.is_control() {
        return;
    }
    let changed = match focus {
        Act::TextField if e.text.char_len() < 120 => e.text.insert_char(c),
        Act::ResizeW if c.is_ascii_digit() && e.resize_w.char_len() < 5 => e.resize_w.insert_char(c),
        Act::ResizeH if c.is_ascii_digit() && e.resize_h.char_len() < 5 => e.resize_h.insert_char(c),
        _ => false,
    };
    if changed {
        win.st.resize_field_changed(focus);
    }
}

fn key(win: &mut Win, vk: u16) -> Vec<Effect> {
    if let Some(fx) = field_key(win, vk) {
        return fx;
    }
    let ctrl = key_down(VK_CONTROL.0);
    let shift = key_down(VK_SHIFT.0);
    if vk == VK_ESCAPE.0 {
        if win.st.menu.take().is_some() {
            return Vec::new();
        }
        if win.st.sheet.is_some() {
            if !win.st.busy {
                win.st.sheet = None;
                win.st.sheet_more = false;
            }
            return Vec::new();
        }
        if let Some(e) = &mut win.st.editor {
            if e.draft.take().is_some() {
                return Vec::new();
            }
            return exit_editor(win);
        }
        if win.st.hud {
            win.st.hud = false;
        }
        return Vec::new();
    }
    if win.st.sheet.is_some() {
        return if vk == VK_RETURN.0 { confirm_sheet(win) } else { Vec::new() };
    }
    if win.st.editor.is_some() {
        return match vk {
            v if ctrl && (v == u16::from(b'Y') || (v == u16::from(b'Z') && shift)) => win.st.redo(),
            v if ctrl && v == u16::from(b'Z') => win.st.undo(),
            v if ctrl && v == u16::from(b'S') => {
                win.st.sheet = Some(Sheet::Export);
                Vec::new()
            }
            v if v == VK_RETURN.0 && !ctrl => exit_editor(win),
            _ => Vec::new(),
        };
    }
    match vk {
        v if v == VK_LEFT.0 || v == VK_PRIOR.0 => win.st.step_image(-1).into_iter().collect(),
        v if v == VK_RIGHT.0 || v == VK_NEXT.0 => win.st.step_image(1).into_iter().collect(),
        v if v == VK_HOME.0 => win.st.go_to(0).into_iter().collect(),
        v if v == VK_END.0 => {
            let n = win.st.folder.len();
            if n > 0 {
                win.st.go_to(n - 1).into_iter().collect()
            } else {
                Vec::new()
            }
        }
        v if v == VK_UP.0 || v == VK_DOWN.0 => Vec::new(),
        v if !ctrl && (v == u16::from(b'0') || v == 0x60) => {
            fit_view(win, false);
            Vec::new()
        }
        v if !ctrl && (v == u16::from(b'1') || v == 0x61) => {
            zoom_to(win, 1.0, win.mouse);
            Vec::new()
        }
        v if v == VK_OEM_PLUS.0 || v == VK_ADD.0 => {
            zoom_by(win, ZOOM_STEP, None);
            Vec::new()
        }
        v if v == VK_OEM_MINUS.0 || v == VK_SUBTRACT.0 => {
            zoom_by(win, 1.0 / ZOOM_STEP, None);
            Vec::new()
        }
        v if !ctrl && v == u16::from(b'I') => {
            win.st.hud = !win.st.hud;
            Vec::new()
        }
        v if !ctrl && v == u16::from(b'E') => enter_editor(win),
        v if !ctrl && v == u16::from(b'R') => rotate_viewer(win),
        v if ctrl && v == u16::from(b'C') && win.st.doc.is_some() => vec![Effect::Copy(win.st.path.clone())],
        v if v == VK_DELETE.0 && win.st.doc.is_some() => {
            win.st.sheet = Some(Sheet::Delete);
            Vec::new()
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------------------------
// Results

fn on_decoded(app: &mut App, raw: isize, d: Decoded, later: &mut Vec<Later>) -> Vec<Effect> {
    let Some(win) = app.wins.get_mut(&raw) else { return Vec::new() };
    if d.gen != win.load_gen {
        return Vec::new();
    }
    win.st.loading = false;
    match d.result {
        Err(e) => {
            win.st.doc = None;
            win.st.error = Some(e);
            Vec::new()
        }
        Ok(l) => {
            let l = *l;
            if !same_path(&l.path, &win.st.path) {
                return Vec::new();
            }
            win.stack = l.stack;
            win.st.error = None;
            win.st.doc = Some(Doc {
                path: l.path.clone(),
                info: l.info,
                source: l.source,
                pyramid: Arc::new(Pyramid::new(next_id(), l.view)),
                view_turns: l.view_turns,
            });
            later.push(Later::Title(win.hwnd, file_name(&l.path)));
            fit_view(win, true);
            relayout(win);
            if std::mem::take(&mut win.st.open_editor_on_load) {
                return enter_editor(win);
            }
            Vec::new()
        }
    }
}

fn on_preview(app: &mut App, raw: isize, p: PreviewResult) {
    let Some(win) = app.wins.get_mut(&raw) else { return };
    if win.preview_cancel.is_stale(p.gen) {
        return;
    }
    let Some(e) = &mut win.st.editor else { return };
    e.preview = Some(Arc::new(bitmap_of(p.image)));
    e.preview_gen = next_id();
    e.preview_uncropped = p.uncropped;
    rebuild_overlay(app, raw);
}

fn on_task(app: &mut App, raw: isize, t: Task, later: &mut Vec<Later>) -> Vec<Effect> {
    let Some(win) = app.wins.get_mut(&raw) else { return Vec::new() };
    match t {
        Task::Copied(Ok(p)) => match write_clipboard(Some(win.hwnd), &p) {
            Ok(()) => toast(win, "Copied"),
            Err(e) => toast(win, format!("Couldn\u{2019}t copy: {e}")),
        },
        Task::Copied(Err(e)) => toast(win, format!("Couldn\u{2019}t copy: {e}")),
        Task::Wallpaper(Ok(())) => toast(win, "Set as desktop background"),
        Task::Wallpaper(Err(e)) => toast(win, e),
        Task::Recycled { path, result } => {
            win.st.busy = false;
            match result {
                Ok(()) if same_path(&path, &win.st.path) => {
                    let _ = edit::save(&path, &EditStack::default());
                    let fx = win.st.removed_current();
                    if fx == Effect::Close {
                        later.push(Later::Destroy(win.hwnd));
                        return Vec::new();
                    }
                    toast(win, "Moved to Recycle Bin");
                    return vec![fx];
                }
                Ok(()) => {}
                Err(e) => toast(win, e),
            }
        }
        Task::Exported { dest, overwrite, result } => {
            win.st.busy = false;
            match result {
                Ok(()) if overwrite => {
                    // The edits are now in the file: drop the history and reload.
                    win.stack = EditStack::default();
                    if let Some(e) = &mut win.st.editor {
                        e.stack = EditStack::default();
                    }
                    win.st.editor = None;
                    toast(win, "Original replaced");
                    win.st.loading = true;
                    return vec![Effect::Open(dest)];
                }
                Ok(()) => {
                    toast(win, format!("Saved \u{201C}{}\u{201D}", file_name(&dest)));
                    // Show the copy in the filmstrip.
                    win.folder_dir = None;
                    start_folder(win);
                }
                Err(e) => toast(win, format!("Couldn\u{2019}t save: {e}")),
            }
        }
    }
    Vec::new()
}

// ---------------------------------------------------------------------------------------------
// Window procedures

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA {
        // SAFETY: WM_COPYDATA lParam is a COPYDATASTRUCT valid for this call.
        let payload = unsafe { role_host::parse_forward_copydata(lp) };
        if let Some(req) = payload.as_deref().and_then(Request::parse_payload) {
            // Opened after this send returns (window creation must not run inside it).
            post_box(hwnd.0 as isize, WM_OPEN_REQ, req);
            return LRESULT(1);
        }
        return LRESULT(0);
    }
    if msg == WM_OPEN_REQ {
        // SAFETY: posted by `post_box::<Request>` above.
        if let Some(req) = unsafe { take_box::<Request>(lp) } {
            open_window(&req);
        }
        return LRESULT(0);
    }
    if msg == WM_THUMB {
        with_app(|app| {
            let _ = app.thumbs.drain();
            let keys: Vec<isize> = app.wins.iter().filter(|(_, w)| w.st.editor.is_none() && w.st.folder.len() > 1).map(|(k, _)| *k).collect();
            for k in keys {
                refresh(app, k);
            }
        });
        return LRESULT(0);
    }
    if msg == role_host::config_changed_msg() && msg != 0 {
        reload_config();
        return LRESULT(0);
    }
    // SAFETY: default processing.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn reload_config() {
    let tokens = load_tokens();
    with_app(|app| {
        app.tokens = tokens;
        let keys: Vec<isize> = app.wins.keys().copied().collect();
        for k in keys {
            if let Some(w) = app.wins.get_mut(&k) {
                w.surface.reset();
                w.built_for = None;
            }
            rebuild_overlay(app, k);
            refresh(app, k);
        }
    });
}

unsafe extern "system" fn photo_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let raw = hwnd.0 as isize;
    let mut later = Vec::new();
    let handled = with_app(|app| handle(app, raw, msg, wp, lp, &mut later)).flatten();
    run_later(later);
    match handled {
        Some(r) => r,
        // SAFETY: default processing.
        None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// The photo window procedure body (app borrowed). `None` = default processing.
fn handle(app: &mut App, raw: isize, msg: u32, wp: WPARAM, lp: LPARAM, later: &mut Vec<Later>) -> Option<LRESULT> {
    let hwnd = app.wins.get(&raw)?.hwnd;
    // Chrome first (caption buttons, hit-testing, frame).
    {
        let win = app.wins.get_mut(&raw)?;
        let mut cs = std::mem::take(&mut win.chrome);
        let r = chrome::handle(hwnd, msg, wp, lp, &mut cs);
        win.chrome = cs;
        if let Some((res, ev)) = r {
            if matches!(ev, Some(ChromeEvent::Repaint | ChromeEvent::ToggleMaximize)) {
                refresh(app, raw);
            }
            return Some(res);
        }
    }
    let mut fx: Vec<Effect> = Vec::new();
    let result = match msg {
        WM_PAINT => {
            paint(app, raw);
            return Some(LRESULT(0));
        }
        WM_SIZE => {
            if let Some(w) = app.wins.get_mut(&raw) {
                relayout(w);
            }
            None
        }
        WM_DPICHANGED => {
            // SAFETY: lParam is the suggested RECT for this message.
            let r = unsafe { *(lp.0 as *const RECT) };
            later.push(Later::SetPos(hwnd, r));
            if let Some(w) = app.wins.get_mut(&raw) {
                w.surface.reset();
                w.built_for = None;
            }
            Some(LRESULT(0))
        }
        WM_ACTIVATE => {
            if let Some(w) = app.wins.get_mut(&raw) {
                w.active = (wp.0 & 0xFFFF) != 0;
            }
            None
        }
        WM_SETTINGCHANGE => None,
        WM_MOUSEMOVE => {
            let w = app.wins.get_mut(&raw)?;
            let (_, _, scale) = w.metrics();
            if !w.tracking {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                // SAFETY: tracking our own window.
                w.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
            }
            let pt = lparam_pt(lp, scale);
            fx = mouse_move(app, raw, pt);
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            let w = app.wins.get_mut(&raw)?;
            w.tracking = false;
            if w.st.drag.is_none() {
                w.mouse = None;
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let w = app.wins.get_mut(&raw)?;
            let (_, _, scale) = w.metrics();
            let pt = lparam_pt(lp, scale);
            w.mouse = Some(pt);
            let act = hit_test(&w.hits, pt);
            if msg == WM_LBUTTONDBLCLK && act == Some(Act::Viewport) && w.st.sheet.is_none() && w.st.doc.is_some() {
                if w.st.view.fit {
                    zoom_to(w, 1.0, Some(pt));
                } else {
                    fit_view(w, false);
                }
            } else if let Some(act) = act {
                fx = on_act(app, raw, act, pt, later);
            } else if let Some(w) = app.wins.get_mut(&raw) {
                w.st.menu = None;
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            let w = app.wins.get_mut(&raw)?;
            let (_, _, scale) = w.metrics();
            fx = mouse_up(app, raw, lparam_pt(lp, scale), later);
            Some(LRESULT(0))
        }
        WM_RBUTTONUP => {
            let w = app.wins.get_mut(&raw)?;
            let (_, _, scale) = w.metrics();
            let pt = lparam_pt(lp, scale);
            if w.st.editor.is_none() && w.st.sheet.is_none() && w.layout().viewport.contains(pt) {
                w.st.menu = Some(pt);
            }
            Some(LRESULT(0))
        }
        WM_MOUSEWHEEL => {
            let w = app.wins.get_mut(&raw)?;
            let (_, _, scale) = w.metrics();
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
            let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
            // SAFETY: coordinate conversion on our own window.
            let _ = unsafe { ScreenToClient(hwnd, &mut p) };
            wheel(w, delta, (p.x as f32 / scale, p.y as f32 / scale));
            Some(LRESULT(0))
        }
        WM_KEYDOWN => {
            let w = app.wins.get_mut(&raw)?;
            fx = key(w, wp.0 as u16);
            Some(LRESULT(0))
        }
        WM_CHAR => {
            let w = app.wins.get_mut(&raw)?;
            if let Some(c) = char::from_u32(wp.0 as u32) {
                char_input(w, c);
            }
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_TOAST => {
            let w = app.wins.get_mut(&raw)?;
            w.st.toast = None;
            // SAFETY: our own timer.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_TOAST) };
            Some(LRESULT(0))
        }
        WM_AETHER_FRAME => {
            let info = pacer::receive(wp.0, lp.0);
            let w = app.wins.get_mut(&raw)?;
            let dt = if info.dt > 0.0 { info.dt } else { w.last_frame.map_or(1.0 / 60.0, |t| t.elapsed().as_secs_f32()) };
            w.last_frame = Some(Instant::now());
            w.st.view.step(dt.min(0.1));
            if let Some(sz) = w.st.view_size() {
                let l = w.layout();
                let (_, _, scale) = w.metrics();
                if w.st.view.vel != (0.0, 0.0) {
                    w.st.view.clamp(sz, l.viewport, scale);
                }
            }
            Some(LRESULT(0))
        }
        WM_DECODED => {
            // SAFETY: posted by `post_box::<Decoded>`.
            let d = unsafe { take_box::<Decoded>(lp) }?;
            fx = on_decoded(app, raw, *d, later);
            Some(LRESULT(0))
        }
        WM_FOLDER => {
            // SAFETY: posted by `post_box::<FolderResult>`.
            let f = unsafe { take_box::<FolderResult>(lp) }?;
            let w = app.wins.get_mut(&raw)?;
            if w.folder_dir.as_deref().is_some_and(|d| same_path(d, &f.dir)) {
                w.st.set_folder(f.items);
                relayout(w);
            }
            Some(LRESULT(0))
        }
        WM_VIEWBUF => {
            // SAFETY: posted by `post_box::<ViewBuf>`.
            let v = unsafe { take_box::<ViewBuf>(lp) }?;
            let w = app.wins.get_mut(&raw)?;
            if v.gen == w.view_gen {
                if let Some(doc) = &mut w.st.doc {
                    doc.pyramid = Arc::new(Pyramid::new(next_id(), v.view));
                    doc.view_turns = v.turns;
                }
                fit_view(w, true);
            }
            Some(LRESULT(0))
        }
        WM_PREVIEW => {
            // SAFETY: posted by `post_box::<PreviewResult>`.
            let p = unsafe { take_box::<PreviewResult>(lp) }?;
            on_preview(app, raw, *p);
            Some(LRESULT(0))
        }
        WM_TASK => {
            // SAFETY: posted by `post_box::<Task>`.
            let t = unsafe { take_box::<Task>(lp) }?;
            fx = on_task(app, raw, *t, later);
            Some(LRESULT(0))
        }
        WM_DROPPED => {
            // SAFETY: posted by the OLE drop target with a boxed payload.
            let p = unsafe { oledrop::take_payload(lp) }?;
            let w = app.wins.get_mut(&raw)?;
            if let Some(path) = p.paths.into_iter().find(|p| decode::is_image_path(p) && p.is_file()) {
                if w.st.editor.is_some() {
                    later.push(Later::Open(Request { path, edit: false }));
                } else {
                    w.st.path = path.clone();
                    w.st.index = None;
                    w.folder_dir = None;
                    fx = vec![Effect::Open(path)];
                }
            }
            Some(LRESULT(0))
        }
        WM_CLOSE => {
            let w = app.wins.get_mut(&raw)?;
            if w.st.busy {
                return Some(LRESULT(0));
            }
            if w.st.editor.is_some() {
                let _ = exit_editor(w);
            }
            save_stack(w);
            later.push(Later::Destroy(hwnd));
            return Some(LRESULT(0));
        }
        WM_DESTROY => {
            oledrop::revoke(hwnd);
            if let Some(mut w) = app.wins.remove(&raw) {
                w.preview_cancel.bump();
                w.frame = None;
            }
            if app.wins.is_empty() {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
            }
            return Some(LRESULT(0));
        }
        _ => None,
    };
    if !fx.is_empty() {
        apply_effects(app, raw, fx, later);
    }
    if let Some(w) = app.wins.get_mut(&raw) {
        update_animation(w);
    }
    if matches!(
        msg,
        WM_SIZE
            | WM_ACTIVATE
            | WM_MOUSEMOVE
            | WM_MOUSELEAVE
            | WM_LBUTTONDOWN
            | WM_LBUTTONDBLCLK
            | WM_LBUTTONUP
            | WM_RBUTTONUP
            | WM_MOUSEWHEEL
            | WM_KEYDOWN
            | WM_CHAR
            | WM_TIMER
            | WM_AETHER_FRAME
            | WM_DECODED
            | WM_FOLDER
            | WM_VIEWBUF
            | WM_PREVIEW
            | WM_TASK
            | WM_DROPPED
            | WM_DPICHANGED
    ) {
        if let Some(w) = app.wins.get_mut(&raw) {
            if matches!(msg, WM_FOLDER | WM_DECODED | WM_SIZE) {
                let l = w.layout();
                if l.film.h > 0.0 {
                    w.st.reveal_in_film(l.film);
                }
            }
        }
        refresh(app, raw);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_round_trip_requires_existing_absolute_file() {
        let dir = std::env::temp_dir().join(format!("aether-photos-req-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a b.png");
        std::fs::write(&p, b"x").unwrap();
        let r = Request { path: p.clone(), edit: true };
        assert_eq!(Request::parse_payload(&r.payload()), Some(r));
        assert_eq!(Request::parse_payload("view\nrelative.png"), None);
        assert_eq!(Request::parse_payload(&format!("open\n{}", p.display())), None);
        assert_eq!(Request::parse_payload(&format!("view\n{}", dir.join("missing.png").display())), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
