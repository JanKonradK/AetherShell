//! `--video <file>` role entry point and window host (W1B).
//!
//! Aether Video runs one process per window: `AppRole::Video.host_class()` is `None`, so there is
//! no single-instance forwarding. The top-level window class is [`HOST_CLASS`], which the shell's
//! `app::ROLE_HOST_CLASSES` uses to post `aether_ui::role_host::config_changed_msg()`.
//!
//! - Invalid arguments (missing, relative or non-existent path) return `2` before any side effect
//!   (no window, no COM, no Media Foundation). `--video --test-pattern` opens the synthetic source.
//! - STA COM + OLE (drop target), a 2 GiB job memory cap kept for the process lifetime, per-monitor
//!   v2 DPI, borderless Snap-preserving chrome (`aether_ui::chrome`), retained dirty-rect paint.
//! - The player is opened on a worker thread and driven only through the [`crate::player`] facade.
//! - Frames: `pacer::subscribe` only while playing, while a HUD / drawer / thumb spring moves or
//!   for a short settle after a seek, so a paused window with the HUD hidden runs at 0 Hz.
//! - Power: `ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED | ES_CONTINUOUS` only while playing.
//! - Keys are window-local `WM_KEYDOWN` only: no `RegisterHotKey`, no hook, never `VK_TAB`.

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use aether_config::ConfigStore;
use aether_oleio::drop::{self as oledrop, DropTarget};
use aether_types::{AppRole, DesignTokens, WmCorners};
use aether_ui::chrome::{self, ChromeEvent, ChromeState};
use aether_ui::dirty::{Dirty, DirtyTracker};
use aether_ui::gfx::Gfx;
use aether_ui::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use aether_ui::present::RetainedSurface;
use aether_ui::role_host;
use aether_ui::scene::{hit_test, Cmd, Rect};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, InvalidateRect, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, EXECUTION_STATE};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_OEM_4, VK_OEM_6, VK_OEM_COMMA, VK_OEM_PERIOD, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, GetWindowLongPtrW, GetWindowPlacement, KillTimer,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CS_DBLCLKS, CW_USEDEFAULT, GWL_STYLE, HTCLIENT, HWND_TOP, IDC_ARROW, MSG,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNORMAL, WINDOWPLACEMENT, WINDOW_EX_STYLE,
    WM_ACTIVATE, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};

use crate::hud::{self, Hud, JlAction, SPEEDS};
use crate::player::{OpenError, Player, PlayerState, VideoInfo};
use crate::playlist::{self, Playlist, PlaylistItem};
use crate::smtc::{MediaButton, Smtc};
use crate::srt::Subtitles;
use crate::ui::{self, Act, Layout, Region, StageFrame, View};

/// Window class of every Aether Video top-level window.
pub const HOST_CLASS: &str = "AetherVideoHost";

const WM_OPENED: u32 = 0x8000 + 0x5B1;
const WM_FOLDER: u32 = 0x8000 + 0x5B2;
const WM_TASK: u32 = 0x8000 + 0x5B3;
const WM_DROPPED: u32 = 0x8000 + 0x5B4;
/// The player's "new frame / state changed" notification (`Player::set_notify`).
const WM_PLAYER: u32 = 0x8000 + 0x5B5;
/// SMTC button presses (`wParam` = [`MediaButton::wparam`]).
const WM_SMTC: u32 = 0x8000 + 0x5B6;
/// `WM_MOUSELEAVE` (not exported by the `WindowsAndMessaging` bindings).
const WM_MOUSELEAVE: u32 = 0x02A3;

const TIMER_HUD: usize = 1;
const TIMER_RESIZE: usize = 2;
const TIMER_TOAST: usize = 3;
const RESIZE_SETTLE_MS: u32 = 150;
const TOAST_MS: u32 = 2400;
/// Frames keep flowing this long after a seek / step while paused (the decoded frame arrives
/// asynchronously).
const SEEK_SETTLE: Duration = Duration::from_millis(300);
const VOLUME_STEP: f32 = 0.05;
const ARROW_SEEK_MS: i64 = 5_000;

/// What `--video` opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    File(PathBuf),
    /// `--video --test-pattern`: the synthetic source (manual testing).
    TestPattern,
}

/// Parses `--video <path>`; `None` unless `path` is an absolute, existing file (or
/// `--test-pattern`).
pub fn parse_args(args: &[String]) -> Option<Request> {
    let i = args.iter().position(|a| a == "--video")?;
    let a = args.get(i + 1)?;
    if a == "--test-pattern" {
        return Some(Request::TestPattern);
    }
    let path = PathBuf::from(a);
    (path.is_absolute() && path.is_file()).then_some(Request::File(path))
}

/// Runs the `--video` role and returns the process exit code: `2` for missing / invalid
/// arguments (checked before any side effect), `0` after the window closes, `1` when the UI could
/// not start.
pub fn run_role(args: &[String]) -> i32 {
    let Some(req) = parse_args(args) else { return 2 };
    // A failed cap (e.g. already inside a job that forbids nesting) is not fatal. The job kills
    // its processes when its handle closes, so it must live until the process exits.
    if let Ok(job) = role_host::apply_job_memory_cap(AppRole::Video.mem_cap_mb()) {
        std::mem::forget(job);
    }
    let com = role_host::ComApartment::sta();
    if !com.is_usable() {
        return 1;
    }
    // SAFETY: process DPI mode (may already be set by the shell), OLE on this STA thread, and a
    // process-wide MTA so the opener / pipeline threads share one apartment.
    let ole = unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoIncrementMTAUsage();
        OleInitialize(None).is_ok()
    };
    let code = run(req);
    aether_ui::overlay::clear_thread_gfx();
    if ole {
        // SAFETY: balances the successful OleInitialize above on this thread.
        unsafe { OleUninitialize() };
    }
    drop(com);
    code
}

// ---------------------------------------------------------------------------------------------
// Power and pacing (pure decisions + thin Win32 wrappers, unit-tested)

/// `SetThreadExecutionState` flags: keep the display and system awake only while playing.
pub fn execution_flags(playing: bool) -> EXECUTION_STATE {
    if playing {
        ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED | ES_CONTINUOUS
    } else {
        ES_CONTINUOUS
    }
}

/// The display / system wake request of the window (released on drop).
#[derive(Debug, Default)]
pub struct PowerRequest {
    held: bool,
}

impl PowerRequest {
    /// Holds or releases the request (calls the OS only on a change).
    pub fn set(&mut self, playing: bool) {
        if playing != self.held {
            self.held = playing;
            // SAFETY: plain call on this thread.
            unsafe {
                SetThreadExecutionState(execution_flags(playing));
            }
        }
    }

    pub fn held(&self) -> bool {
        self.held
    }
}

impl Drop for PowerRequest {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// Whether the window needs vblank frames: playing, a spring moving, or a seek settling.
pub fn wants_frames(state: Option<PlayerState>, hud_animating: bool, settling: bool) -> bool {
    state == Some(PlayerState::Playing) || hud_animating || settling
}

/// The window's pacer subscription.
#[derive(Debug, Default)]
pub struct Pacing {
    token: Option<FrameToken>,
}

impl Pacing {
    /// Subscribes while `on`, drops the token otherwise (0 Hz).
    pub fn set(&mut self, hwnd: HWND, on: bool) {
        match (on, self.token.is_some()) {
            (true, false) => self.token = Some(pacer::subscribe(hwnd, RateCap::FULL_REDRAW)),
            (false, true) => self.token = None,
            _ => {}
        }
    }

    pub fn active(&self) -> bool {
        self.token.is_some()
    }
}

/// `<dir>\<stem> <stamp>.png`, numbered ` (2)`, ` (3)`… when taken.
pub fn capture_path(dir: &Path, stem: &str, stamp: &str) -> PathBuf {
    let clean: String = stem.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c }).collect();
    let base = format!("{} {stamp}", clean.trim());
    let mut p = dir.join(format!("{base}.png"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{base} ({n}).png"));
        n += 1;
    }
    p
}

/// Writes top-down BGRA as an RGB PNG to `dest` through a temporary file and a rename.
pub fn write_png(dest: &Path, width: u32, height: u32, stride: u32, bgra: &[u8]) -> Result<(), String> {
    let (w, h, stride) = (width as usize, height as usize, stride as usize);
    if w == 0 || h == 0 || stride < w * 4 || bgra.len() < stride * (h - 1) + w * 4 {
        return Err("This frame can\u{2019}t be saved.".into());
    }
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in bgra.chunks(stride).take(h) {
        for px in row[..w * 4].chunks_exact(4) {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    let tmp = dest.with_extension("png.part");
    image::save_buffer_with_format(&tmp, &rgb, width, height, image::ColorType::Rgb8, image::ImageFormat::Png)
        .map_err(|e| format!("Couldn\u{2019}t save the frame: {e}"))?;
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Couldn\u{2019}t save the frame: {e}")
    })
}

// ---------------------------------------------------------------------------------------------
// Worker results

static NEXT_GEN: AtomicU64 = AtomicU64::new(1);

struct Opened {
    gen: u64,
    result: Result<Player, OpenError>,
    subs: Option<Subtitles>,
}

struct Folder {
    dir: PathBuf,
    items: Vec<PlaylistItem>,
}

enum Task {
    Captured { result: Result<PathBuf, String>, photos: bool },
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
// Window state

struct Restore {
    placement: WINDOWPLACEMENT,
    style: isize,
}

struct App {
    hwnd: HWND,
    gfx: Gfx,
    tokens: DesignTokens,
    source: Request,
    title: String,
    open_gen: u64,
    loading: bool,
    player: Option<Player>,
    info: Option<VideoInfo>,
    error: Option<OpenError>,
    frame: Option<StageFrame>,
    subs: Option<Subtitles>,
    subs_on: bool,
    playlist: Playlist,
    hud: Hud,
    /// Kept across playlist items.
    volume: f32,
    muted: bool,
    rate: f32,
    chrome: ChromeState,
    surface: RetainedSurface,
    tracker: DirtyTracker<(Region, u8)>,
    cmds: Vec<Cmd>,
    hits: Vec<(Rect, Act)>,
    layout: Option<Layout>,
    built_for: Option<(i32, i32, u32)>,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    active: bool,
    fullscreen: Option<Restore>,
    pacing: Pacing,
    power: PowerRequest,
    settle_until: Option<Instant>,
    last_tick: Option<Instant>,
    last_state: Option<PlayerState>,
    smtc: Option<Smtc>,
    toast: Option<String>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

/// Work done after the app borrow is released (anything that may re-enter the window procedure).
enum Later {
    Destroy,
    SetPos(RECT),
    Capture,
    Release,
    Title(String),
    /// Applies the fullscreen state already recorded in `App::fullscreen`.
    Fullscreen { on: bool, restore: Option<(WINDOWPLACEMENT, isize)> },
    OpenUri(String),
}

fn run_later(hwnd: HWND, later: Vec<Later>) {
    for l in later {
        // SAFETY: plain window calls on this UI thread, outside any app borrow.
        unsafe {
            match l {
                Later::Destroy => {
                    let _ = DestroyWindow(hwnd);
                }
                Later::SetPos(r) => {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                Later::Capture => {
                    SetCapture(hwnd);
                }
                Later::Release => {
                    let _ = ReleaseCapture();
                }
                Later::Title(t) => {
                    let _ = SetWindowTextW(hwnd, &HSTRING::from(t));
                }
                Later::Fullscreen { on: true, .. } => {
                    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                    if GetMonitorInfoW(mon, &mut mi).as_bool() {
                        let r = mi.rcMonitor;
                        aether_ui::dwm::set_corners(hwnd, WmCorners::Square);
                        SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
                        let _ = SetWindowPos(hwnd, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED | SWP_NOOWNERZORDER);
                    }
                }
                Later::Fullscreen { on: false, restore } => {
                    if let Some((placement, style)) = restore {
                        SetWindowLongPtrW(hwnd, GWL_STYLE, style);
                        let _ = SetWindowPlacement(hwnd, &placement);
                        aether_ui::dwm::set_corners(hwnd, WmCorners::Round);
                        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER);
                    }
                }
                Later::OpenUri(uri) => {
                    let _ = ShellExecuteW(None, w!("open"), &HSTRING::from(uri), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
                }
            }
        }
    }
}

fn load_tokens() -> DesignTokens {
    let store = ConfigStore::load();
    DesignTokens::from_config(store.config())
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn metrics(hwnd: HWND) -> ((i32, i32), u32, f32) {
    let mut rc = RECT::default();
    // SAFETY: queries on our own live window.
    let dpi = unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
        GetDpiForWindow(hwnd).max(96)
    };
    ((rc.right - rc.left, rc.bottom - rc.top), dpi, dpi as f32 / 96.0)
}

// ---------------------------------------------------------------------------------------------
// Entry

fn run(req: Request) -> i32 {
    let gfx = match Gfx::new() {
        Ok(g) => g,
        Err(_) => return 1,
    };
    let tokens = load_tokens();
    let class = HSTRING::from(HOST_CLASS);
    let title = match &req {
        Request::File(p) => file_name(p),
        Request::TestPattern => "Test pattern".to_string(),
    };
    // SAFETY: class registration / window creation on this thread, sized by the system DPI.
    let hwnd = unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return 1 };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        let s = GetDpiForSystem().max(96) as i32;
        let (w, h) = (1280 * s / 96, 760 * s / 96);
        match CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class.as_ptr()),
            &HSTRING::from(title.as_str()),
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
            Err(_) => return 1,
        }
    };
    let now = Instant::now();
    let mut hud = Hud::new(now);
    hud.set_animate(aether_ui::motion::enabled());
    let app = App {
        hwnd,
        gfx,
        tokens,
        source: req.clone(),
        title,
        open_gen: 0,
        loading: true,
        player: None,
        info: None,
        error: None,
        frame: None,
        subs: None,
        subs_on: true,
        playlist: Playlist::default(),
        hud,
        volume: 1.0,
        muted: false,
        rate: 1.0,
        chrome: ChromeState::default(),
        surface: RetainedSurface::default(),
        tracker: DirtyTracker::new(),
        cmds: Vec::new(),
        hits: Vec::new(),
        layout: None,
        built_for: None,
        mouse: None,
        tracking: false,
        active: true,
        fullscreen: None,
        pacing: Pacing::default(),
        power: PowerRequest::default(),
        settle_until: None,
        last_tick: None,
        last_state: None,
        smtc: None,
        toast: None,
    };
    APP.with(|a| *a.borrow_mut() = Some(app));
    chrome::install(hwnd);
    aether_ui::dwm::set_dark(hwnd, true);
    DropTarget::new(hwnd, WM_DROPPED).register(hwnd);
    let smtc = Smtc::attach(hwnd, WM_SMTC);
    with_app(|app| {
        app.smtc = smtc;
        start_open(app, req);
    });
    // SAFETY: showing / focusing our own new window, then the standard message loop.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        with_app(|app| refresh(app));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    APP.with(|a| a.borrow_mut().take());
    0
}

// ---------------------------------------------------------------------------------------------
// Opening

fn client_px(hwnd: HWND) -> (u32, u32) {
    let (px, ..) = metrics(hwnd);
    (px.0.max(0) as u32, px.1.max(0) as u32)
}

fn start_open(app: &mut App, req: Request) {
    app.open_gen = NEXT_GEN.fetch_add(1, Ordering::Relaxed);
    app.loading = true;
    app.player = None;
    app.info = None;
    app.error = None;
    app.frame = None;
    app.subs = None;
    app.last_state = None;
    app.hud.ab = hud::AbLoop::default();
    app.hud.scrub = None;
    app.hud.thumb.snap(0.0);
    app.source = req.clone();
    let (gen, hwnd, client) = (app.open_gen, app.hwnd.0 as isize, client_px(app.hwnd));
    if let Request::File(p) = &req {
        app.title = file_name(p);
        app.playlist.select(p);
        if let Some(dir) = p.parent() {
            if !app.playlist.lists(dir) {
                start_folder(hwnd, dir.to_path_buf());
            }
        }
    }
    let _ = std::thread::Builder::new().name("aether-video-open".into()).spawn(move || {
        let (result, subs) = match &req {
            Request::File(p) => (Player::open(p, client), Subtitles::load_sidecar(p)),
            Request::TestPattern => (Ok(Player::test_pattern(client)), None),
        };
        post_box(hwnd, WM_OPENED, Opened { gen, result, subs });
    });
}

fn start_folder(hwnd: isize, dir: PathBuf) {
    let _ = std::thread::Builder::new().name("aether-video-folder".into()).spawn(move || {
        let items = playlist::list_folder(&dir);
        post_box(hwnd, WM_FOLDER, Folder { dir, items });
    });
}

fn on_opened(app: &mut App, o: Opened, now: Instant, later: &mut Vec<Later>) {
    if o.gen != app.open_gen {
        return;
    }
    app.loading = false;
    later.push(Later::Title(app.title.clone()));
    match o.result {
        Ok(p) => {
            p.set_notify(app.hwnd.0 as isize, WM_PLAYER);
            p.set_volume(app.volume);
            p.set_muted(app.muted);
            p.set_rate(app.rate);
            let info = p.info();
            if let Some(s) = &app.smtc {
                s.set_metadata(&app.title, &info.codec_name);
            }
            p.play();
            app.info = Some(info);
            app.subs = o.subs;
            app.player = Some(p);
            app.hud.volume.snap(app.volume);
            tick(app, now);
        }
        Err(e) => {
            app.error = Some(e);
            app.hud.poke(now);
        }
    }
}

fn open_path(app: &mut App, path: PathBuf) {
    if path.is_file() {
        start_open(app, Request::File(path));
    }
}

// ---------------------------------------------------------------------------------------------
// Playback actions

fn settle(app: &mut App, now: Instant) {
    app.settle_until = Some(now + SEEK_SETTLE);
}

fn state(app: &App) -> Option<PlayerState> {
    app.player.as_ref().map(Player::state)
}

fn toggle_play(app: &mut App, now: Instant) {
    let Some(p) = &app.player else { return };
    if p.state() == PlayerState::Playing {
        p.pause();
        app.hud.poke(now);
    } else {
        p.play();
    }
    settle(app, now);
}

fn seek_to(app: &mut App, ms: u64, accurate: bool, now: Instant) {
    if let Some(p) = &app.player {
        p.seek(ms.min(p.duration_ms()), accurate);
        settle(app, now);
    }
}

fn seek_rel(app: &mut App, delta: i64, now: Instant) {
    let Some(p) = &app.player else { return };
    let target = (p.position_ms() as i64 + delta).clamp(0, p.duration_ms() as i64) as u64;
    seek_to(app, target, true, now);
}

fn set_rate(app: &mut App, rate: f32) {
    app.rate = rate.clamp(*crate::player::RATE_RANGE.start(), *crate::player::RATE_RANGE.end());
    if let Some(p) = &app.player {
        p.set_rate(app.rate);
    }
    toast(app, format!("Speed {}", hud::SPEED_LABELS[hud::speed_index(app.rate)]));
}

fn set_volume(app: &mut App, v: f32, drag: bool) {
    app.volume = v.clamp(0.0, 1.0);
    if app.muted && app.volume > 0.0 {
        app.muted = false;
    }
    if drag {
        app.hud.volume.track(app.volume);
    } else {
        app.hud.volume.set_external(app.volume);
    }
    if let Some(p) = &app.player {
        p.set_volume(app.volume);
        p.set_muted(app.muted);
    }
}

fn toggle_mute(app: &mut App) {
    app.muted = !app.muted;
    if let Some(p) = &app.player {
        p.set_muted(app.muted);
    }
}

fn step_frame(app: &mut App, delta: i8, now: Instant) {
    if let Some(p) = &app.player {
        p.step(delta);
        settle(app, now);
    }
}

fn go_neighbour(app: &mut App, next: bool) {
    let target = if next { app.playlist.next() } else { app.playlist.prev() }.map(Path::to_path_buf);
    if let Some(p) = target {
        open_path(app, p);
    }
}

fn toggle_drawer(app: &mut App, now: Instant) {
    let open = app.playlist.toggle();
    app.hud.set_drawer(open);
    if open {
        if let Some(l) = app.layout.as_ref().and_then(|l| l.list) {
            app.playlist.reveal_current(ui::ROW_H, l.h);
        }
    }
    app.hud.poke(now);
}

fn toggle_subs(app: &mut App) {
    if app.subs.is_some() {
        app.subs_on = !app.subs_on;
        let t = if app.subs_on { "Subtitles on" } else { "Subtitles off" };
        toast(app, t);
    } else {
        toast(app, "No subtitles for this video");
    }
}

fn toast(app: &mut App, text: impl Into<String>) {
    app.toast = Some(text.into());
    // SAFETY: timer on our own window.
    unsafe {
        SetTimer(Some(app.hwnd), TIMER_TOAST, TOAST_MS, None);
    }
}

fn set_fullscreen(app: &mut App, on: bool, later: &mut Vec<Later>) {
    if on == app.fullscreen.is_some() {
        return;
    }
    if on {
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // SAFETY: queries on our own window (no messages sent).
        let style = unsafe {
            let _ = GetWindowPlacement(app.hwnd, &mut placement);
            GetWindowLongPtrW(app.hwnd, GWL_STYLE)
        };
        app.fullscreen = Some(Restore { placement, style });
        later.push(Later::Fullscreen { on: true, restore: None });
    } else if let Some(r) = app.fullscreen.take() {
        later.push(Later::Fullscreen { on: false, restore: Some((r.placement, r.style)) });
    }
    app.surface.reset();
    app.built_for = None;
}

/// Captures the current frame into the Screenshots folder (picked up by Quick Captures through
/// the shell's folder watcher); `photos` also opens it in Aether Photos.
fn capture(app: &mut App, photos: bool) {
    let Some(f) = app.player.as_ref().and_then(Player::latest_frame) else { return };
    let Some(dir) = aether_system::screenshots::resolve_screenshots_dir() else {
        toast(app, "The Screenshots folder isn\u{2019}t available");
        return;
    };
    let stem = match &app.source {
        Request::File(p) => p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Video".into()),
        Request::TestPattern => "Test pattern".into(),
    };
    let stamp = chrono::Local::now().format("%Y-%m-%d %H%M%S").to_string();
    let hwnd = app.hwnd.0 as isize;
    toast(app, "Saving frame\u{2026}");
    let _ = std::thread::Builder::new().name("aether-video-capture".into()).spawn(move || {
        let result = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|_| {
            let dest = capture_path(&dir, &stem, &stamp);
            write_png(&dest, f.width, f.height, f.stride, &f.bgra).map(|_| dest)
        });
        post_box(hwnd, WM_TASK, Task::Captured { result, photos });
    });
}

fn act(app: &mut App, a: Act, pt: (f32, f32), dbl: bool, now: Instant, later: &mut Vec<Later>) {
    app.hud.poke(now);
    match a {
        Act::Stage => {
            if app.error.is_some() || app.player.is_none() {
                return;
            }
            if dbl {
                // The first click of the double-click toggled playback: undo it.
                toggle_play(app, now);
                let on = app.fullscreen.is_none();
                set_fullscreen(app, on, later);
            } else {
                toggle_play(app, now);
            }
        }
        Act::Panel | Act::Drawer => {}
        Act::PlayPause => toggle_play(app, now),
        Act::Back10 => seek_rel(app, -hud::JL_SEEK_MS, now),
        Act::Fwd10 => seek_rel(app, hud::JL_SEEK_MS, now),
        Act::Prev => go_neighbour(app, false),
        Act::Next => go_neighbour(app, true),
        Act::Mute => toggle_mute(app),
        Act::Volume => {
            if let Some(v) = app.layout.as_ref().and_then(|l| l.hud.as_ref()).and_then(|h| h.volume_at(pt.0)) {
                app.hud.volume_drag = true;
                set_volume(app, v, true);
                later.push(Later::Capture);
            }
        }
        Act::Speed(i) => set_rate(app, SPEEDS[(i as usize).min(SPEEDS.len() - 1)]),
        Act::Loop => {
            let pos = app.player.as_ref().map_or(0, Player::position_ms);
            app.hud.ab.cycle(pos);
        }
        Act::Captions => toggle_subs(app),
        Act::Capture => capture(app, key_down(VK_SHIFT.0)),
        Act::Playlist => toggle_drawer(app, now),
        Act::Fullscreen => {
            let on = app.fullscreen.is_none();
            set_fullscreen(app, on, later);
        }
        Act::Scrub => {
            let (Some(p), Some(l)) = (&app.player, app.layout.as_ref().and_then(|l| l.hud.as_ref())) else { return };
            let dur = p.duration_ms();
            let ms = l.ms_at(pt.0, dur);
            let playing = p.state() == PlayerState::Playing;
            if playing {
                p.pause();
            }
            let s = app.hud.begin_scrub(ms, dur, now, playing);
            seek_to(app, s.ms, s.accurate, now);
            later.push(Later::Capture);
        }
        Act::Item(i) => {
            if let Some(item) = app.playlist.get(i).map(|i| i.path.clone()) {
                if app.playlist.current() != Some(i) {
                    open_path(app, item);
                }
            }
        }
        Act::Store => {
            if let Some(uri) = app.error.as_ref().and_then(OpenError::store_uri) {
                later.push(Later::OpenUri(uri));
            }
        }
    }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: keyboard state query.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

/// Window-local shortcuts (see the README). `repeat` = auto-repeat of a held key.
fn key(app: &mut App, vk: u16, repeat: bool, now: Instant, later: &mut Vec<Later>) -> bool {
    if key_down(VK_CONTROL.0) {
        return false;
    }
    app.hud.poke(now);
    let ch = |c: u8| vk == u16::from(c);
    match vk {
        v if v == VK_ESCAPE.0 => {
            if app.fullscreen.is_some() {
                set_fullscreen(app, false, later);
            } else if app.playlist.is_open() {
                toggle_drawer(app, now);
            }
        }
        v if v == VK_SPACE.0 || ch(b'K') => {
            if !repeat {
                toggle_play(app, now);
            }
        }
        _ if ch(b'J') || ch(b'L') => {
            if repeat {
                return true;
            }
            let dir = if ch(b'L') { 1 } else { -1 };
            match app.hud.jl(dir, now, app.rate) {
                JlAction::Seek(d) => seek_rel(app, d, now),
                JlAction::Rate(r) => set_rate(app, r),
            }
        }
        v if v == VK_LEFT.0 => seek_rel(app, -ARROW_SEEK_MS, now),
        v if v == VK_RIGHT.0 => seek_rel(app, ARROW_SEEK_MS, now),
        v if v == VK_HOME.0 => seek_to(app, 0, true, now),
        v if v == VK_END.0 => {
            let end = app.player.as_ref().map_or(0, |p| p.duration_ms().saturating_sub(1));
            seek_to(app, end, true, now);
        }
        v if v == VK_UP.0 => set_volume(app, app.volume + VOLUME_STEP, false),
        v if v == VK_DOWN.0 => set_volume(app, app.volume - VOLUME_STEP, false),
        v if v == VK_OEM_COMMA.0 => step_frame(app, -1, now),
        v if v == VK_OEM_PERIOD.0 => step_frame(app, 1, now),
        v if v == VK_OEM_4.0 => {
            if !repeat {
                set_rate(app, hud::step_speed(app.rate, -1));
            }
        }
        v if v == VK_OEM_6.0 => {
            if !repeat {
                set_rate(app, hud::step_speed(app.rate, 1));
            }
        }
        _ if repeat => {}
        _ if ch(b'F') => {
            let on = app.fullscreen.is_none();
            set_fullscreen(app, on, later);
        }
        _ if ch(b'M') => toggle_mute(app),
        _ if ch(b'A') => {
            let pos = app.player.as_ref().map_or(0, Player::position_ms);
            app.hud.ab.press_a(pos);
            let t = if app.hud.ab.a.is_some() { "Loop start set" } else { "Loop cleared" };
            toast(app, t);
        }
        _ if ch(b'B') => {
            let pos = app.player.as_ref().map_or(0, Player::position_ms);
            app.hud.ab.press_b(pos);
            let t = match (app.hud.ab.a, app.hud.ab.b) {
                (None, _) => "Press A to set the loop start",
                (Some(_), Some(_)) => "Looping A to B",
                (Some(_), None) => "Loop end cleared",
            };
            toast(app, t);
        }
        _ if ch(b'S') => toggle_subs(app),
        _ if ch(b'P') => toggle_drawer(app, now),
        _ if ch(b'C') => capture(app, key_down(VK_SHIFT.0)),
        _ => return false,
    }
    true
}

// ---------------------------------------------------------------------------------------------
// Frames

/// Pulls the due frame and the transport state from the player.
fn tick(app: &mut App, now: Instant) {
    let Some(p) = &app.player else { return };
    if let Some(f) = p.poll_frame() {
        if let Some(sf) = StageFrame::from_frame(&f) {
            app.frame = Some(sf);
        }
    }
    let mut st = p.state();
    let pos = p.position_ms();
    let dur = p.duration_ms();
    if let Some(a) = app.hud.ab.wrap(pos, st == PlayerState::Ended) {
        p.seek(a, true);
        if st == PlayerState::Ended {
            p.play();
        }
        st = p.state();
        app.settle_until = Some(now + SEEK_SETTLE);
    }
    if let Some(s) = app.hud.flush_scrub(now) {
        p.seek(s.ms, s.accurate);
    }
    app.hud.set_position(p.position_ms(), dur, st == PlayerState::Playing);
    if app.last_state != Some(st) {
        app.last_state = Some(st);
        if st != PlayerState::Playing {
            app.hud.poke(now);
        }
    }
}

/// Power, SMTC, the HUD idle timer and the pacer subscription after every message.
fn sync(app: &mut App, now: Instant) {
    let st = state(app);
    app.hud.update(now, app.error.is_some() || app.loading);
    app.power.set(st == Some(PlayerState::Playing));
    let (prev, next) = (app.playlist.has_prev(), app.playlist.has_next());
    if let (Some(s), Some(st)) = (app.smtc.as_mut(), st) {
        s.set_state(st, prev, next);
    }
    if let Some(d) = app.hud.hide_in(now) {
        if !app.hud.pinned(app.error.is_some()) {
            // SAFETY: timer on our own window.
            unsafe {
                SetTimer(Some(app.hwnd), TIMER_HUD, d.as_millis() as u32 + 16, None);
            }
        }
    }
    let settling = app.settle_until.is_some_and(|t| now < t);
    if !settling {
        app.settle_until = None;
    }
    let on = wants_frames(st, app.hud.animating(), settling);
    if on && !app.pacing.active() {
        app.last_tick = Some(now);
    }
    app.pacing.set(app.hwnd, on);
}

/// Rebuilds the scene and invalidates what changed.
fn refresh(app: &mut App) {
    let (px, dpi, scale) = metrics(app.hwnd);
    if px.0 <= 0 || px.1 <= 0 {
        return;
    }
    let size = (px.0 as f32 / scale, px.1 as f32 / scale);
    let App { gfx, tokens, player, info, error, frame, subs, subs_on, playlist, hud, chrome: ch, mouse, active, fullscreen, toast, title, loading, muted, rate, tracker, built_for, cmds, hits, layout, hwnd, .. } = app;
    let measure = |t: &str, role| gfx.measure(tokens, t, role);
    let (st, pos, dur) = match player {
        Some(p) => (p.state(), p.position_ms(), p.duration_ms()),
        None => (PlayerState::Paused, 0, 0),
    };
    let cue = subs.as_ref().and_then(|s| s.cue_at(pos));
    let out = {
        let v = View {
            size,
            title,
            frame: frame.as_ref(),
            video_size: info.as_ref().map_or((0, 0), |i| (i.width, i.height)),
            error: error.as_ref(),
            loading: *loading,
            state: st,
            position_ms: pos,
            duration_ms: dur,
            rate: *rate,
            muted: *muted,
            has_audio: info.as_ref().is_some_and(|i| i.has_audio),
            hud,
            cue,
            has_subs: subs.is_some(),
            subs_on: *subs_on,
            playlist,
            fullscreen: fullscreen.is_some(),
            chrome: ch,
            active: *active,
            mouse: *mouse,
            toast: toast.as_deref(),
            measure: &measure,
        };
        ui::build(&v, tokens)
    };
    ch.interactive = out.interactive;
    let full = *built_for != Some((px.0, px.1, dpi));
    tracker.set_surface(size.0, size.1);
    if full {
        tracker.invalidate();
    }
    tracker.begin();
    let mut seen: std::collections::HashMap<Region, u8> = std::collections::HashMap::new();
    for (k, range, bounds) in &out.regions {
        let n = seen.entry(*k).or_insert(0);
        tracker.item((*k, *n), ui::signature(&out.canvas.cmds[range.clone()]), *bounds);
        *n += 1;
    }
    let dirty = tracker.finish(scale);
    *cmds = out.canvas.cmds;
    *hits = out.canvas.hits;
    *layout = Some(out.layout);
    *built_for = Some((px.0, px.1, dpi));
    // SAFETY: invalidation of our own window (async; WM_PAINT renders the dirty rect).
    unsafe {
        match dirty {
            Dirty::None => {}
            Dirty::Rect(r) => {
                let rc = RECT { left: r.l, top: r.t, right: r.r, bottom: r.b };
                let _ = InvalidateRect(Some(*hwnd), Some(&rc), false);
            }
            Dirty::Full => {
                let _ = InvalidateRect(Some(*hwnd), None, false);
            }
        }
    }
}

fn paint(app: &mut App) {
    let (px, dpi, _) = metrics(app.hwnd);
    if app.built_for != Some((px.0, px.1, dpi)) {
        refresh(app);
    }
    let bg = app.tokens.palette.bar_bg | 0xFF;
    app.surface.paint(&app.gfx, app.hwnd, px, dpi, &app.tokens, bg, &app.cmds);
}

fn reload_config(app: &mut App) {
    app.tokens = load_tokens();
    app.hud.set_animate(aether_ui::motion::enabled());
    app.surface.reset();
    app.built_for = None;
}

// ---------------------------------------------------------------------------------------------
// Window procedure

fn lparam_pt(lp: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let mut later = Vec::new();
    let handled = with_app(|app| handle(app, msg, wp, lp, &mut later)).flatten();
    run_later(hwnd, later);
    match handled {
        Some(r) => r,
        // SAFETY: default processing.
        None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// The window procedure body (app borrowed). `None` = default processing.
fn handle(app: &mut App, msg: u32, wp: WPARAM, lp: LPARAM, later: &mut Vec<Later>) -> Option<LRESULT> {
    let hwnd = app.hwnd;
    let now = Instant::now();
    // Chrome first (caption buttons, hit-testing, frame); a fullscreen popup has none.
    if app.fullscreen.is_none() {
        let mut cs = std::mem::take(&mut app.chrome);
        let r = chrome::handle(hwnd, msg, wp, lp, &mut cs);
        app.chrome = cs;
        if let Some((res, ev)) = r {
            if matches!(ev, Some(ChromeEvent::Repaint | ChromeEvent::ToggleMaximize)) {
                app.hud.poke(now);
                refresh(app);
            }
            return Some(res);
        }
    }
    let (_, _, scale) = metrics(hwnd);
    let result = match msg {
        WM_PAINT => {
            paint(app);
            return Some(LRESULT(0));
        }
        WM_SIZE => {
            // SAFETY: timer on our own window.
            unsafe {
                SetTimer(Some(hwnd), TIMER_RESIZE, RESIZE_SETTLE_MS, None);
            }
            None
        }
        WM_DPICHANGED => {
            // SAFETY: lParam is the suggested RECT for this message.
            let r = unsafe { *(lp.0 as *const RECT) };
            if app.fullscreen.is_none() {
                later.push(Later::SetPos(r));
            }
            app.surface.reset();
            app.built_for = None;
            Some(LRESULT(0))
        }
        WM_ACTIVATE => {
            app.active = (wp.0 & 0xFFFF) != 0;
            None
        }
        WM_SETCURSOR => {
            // Hide the pointer over a playing picture once the HUD has hidden.
            let over_client = (lp.0 & 0xFFFF) as u32 == HTCLIENT;
            if over_client && !app.hud.shown() && state(app) == Some(PlayerState::Playing) {
                // SAFETY: cursor change for our own window.
                unsafe {
                    SetCursor(None);
                }
                return Some(LRESULT(1));
            }
            return None;
        }
        WM_MOUSEMOVE => {
            if !app.tracking {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                // SAFETY: tracking our own window.
                app.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
            }
            let pt = lparam_pt(lp, scale);
            if app.mouse != Some(pt) {
                app.hud.poke(now);
            }
            app.mouse = Some(pt);
            mouse_move(app, pt, now);
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            app.tracking = false;
            if app.hud.scrub.is_none() && !app.hud.volume_drag {
                app.mouse = None;
                app.hud.hover_track = None;
                app.hud.over_hud = false;
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let pt = lparam_pt(lp, scale);
            app.mouse = Some(pt);
            if let Some(a) = hit_test(&app.hits, pt) {
                act(app, a, pt, msg == WM_LBUTTONDBLCLK, now, later);
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            if let Some((s, resume)) = app.hud.end_scrub() {
                seek_to(app, s.ms, s.accurate, now);
                if resume {
                    if let Some(p) = &app.player {
                        p.play();
                    }
                }
                later.push(Later::Release);
            }
            if std::mem::take(&mut app.hud.volume_drag) {
                app.hud.volume.end_track();
                later.push(Later::Release);
            }
            Some(LRESULT(0))
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
            let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
            // SAFETY: coordinate conversion on our own window.
            let _ = unsafe { ScreenToClient(hwnd, &mut p) };
            let pt = (p.x as f32 / scale, p.y as f32 / scale);
            app.hud.poke(now);
            match app.layout.as_ref().and_then(|l| l.list) {
                Some(list) if list.contains(pt) => {
                    app.playlist.scroll -= delta * 0.5;
                    app.playlist.clamp_scroll(ui::ROW_H, list.h);
                }
                _ => set_volume(app, app.volume + VOLUME_STEP * delta / 120.0, false),
            }
            Some(LRESULT(0))
        }
        WM_KEYDOWN => {
            let repeat = lp.0 & (1 << 30) != 0;
            if key(app, wp.0 as u16, repeat, now, later) {
                Some(LRESULT(0))
            } else {
                None
            }
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_HUD | TIMER_RESIZE | TIMER_TOAST => {
                    // SAFETY: our own timer.
                    let _ = unsafe { KillTimer(Some(hwnd), wp.0) };
                }
                _ => return None,
            }
            if wp.0 == TIMER_RESIZE {
                let (w, h) = client_px(hwnd);
                if let Some(p) = &app.player {
                    p.set_client_size(w, h);
                    settle(app, now);
                }
            } else if wp.0 == TIMER_TOAST {
                app.toast = None;
            }
            Some(LRESULT(0))
        }
        WM_AETHER_FRAME => {
            let info = pacer::receive(wp.0, lp.0);
            let dt = if info.dt > 0.0 { info.dt } else { app.last_tick.map_or(1.0 / 60.0, |t| now.saturating_duration_since(t).as_secs_f32()) };
            app.last_tick = Some(now);
            app.hud.step(dt.min(0.1));
            tick(app, now);
            Some(LRESULT(0))
        }
        WM_PLAYER => {
            tick(app, now);
            Some(LRESULT(0))
        }
        WM_SMTC => {
            match MediaButton::from_wparam(wp.0) {
                Some(MediaButton::Play) => {
                    if let Some(p) = &app.player {
                        p.play();
                    }
                }
                Some(MediaButton::Pause) => {
                    if let Some(p) = &app.player {
                        p.pause();
                    }
                }
                Some(MediaButton::Stop) => {
                    if let Some(p) = &app.player {
                        p.pause();
                        p.seek(0, true);
                    }
                }
                Some(MediaButton::Next) => go_neighbour(app, true),
                Some(MediaButton::Previous) => go_neighbour(app, false),
                None => {}
            }
            app.hud.poke(now);
            settle(app, now);
            Some(LRESULT(0))
        }
        WM_OPENED => {
            // SAFETY: posted by `post_box::<Opened>`.
            let o = unsafe { take_box::<Opened>(lp) }?;
            on_opened(app, *o, now, later);
            Some(LRESULT(0))
        }
        WM_FOLDER => {
            // SAFETY: posted by `post_box::<Folder>`.
            let f = unsafe { take_box::<Folder>(lp) }?;
            if let Request::File(cur) = &app.source {
                if cur.parent().is_some_and(|d| d.as_os_str().eq_ignore_ascii_case(f.dir.as_os_str())) {
                    let cur = cur.clone();
                    app.playlist.set_items(f.dir, f.items, &cur);
                }
            }
            Some(LRESULT(0))
        }
        WM_TASK => {
            // SAFETY: posted by `post_box::<Task>`.
            let t = unsafe { take_box::<Task>(lp) }?;
            match *t {
                Task::Captured { result: Ok(path), photos } => {
                    toast(app, "Frame saved to Screenshots");
                    if photos {
                        let _ = aether_system::process::spawn_self_role(AppRole::Photos, &[OsString::from(path.into_os_string())]);
                    }
                }
                Task::Captured { result: Err(e), .. } => toast(app, e),
            }
            Some(LRESULT(0))
        }
        WM_DROPPED => {
            // SAFETY: posted by the OLE drop target with a boxed payload.
            let p = unsafe { oledrop::take_payload(lp) }?;
            if let Some(path) = p.paths.into_iter().find(|p| playlist::is_video_path(p) && p.is_file()) {
                open_path(app, path);
            }
            Some(LRESULT(0))
        }
        WM_CLOSE => {
            later.push(Later::Destroy);
            return Some(LRESULT(0));
        }
        WM_DESTROY => {
            oledrop::revoke(hwnd);
            app.player = None;
            app.pacing.set(hwnd, false);
            app.power.set(false);
            app.smtc = None;
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            return Some(LRESULT(0));
        }
        m if m == role_host::config_changed_msg() && m != 0 => {
            reload_config(app);
            Some(LRESULT(0))
        }
        _ => return None,
    };
    sync(app, now);
    refresh(app);
    result
}

fn mouse_move(app: &mut App, pt: (f32, f32), now: Instant) {
    let hud = app.layout.as_ref().and_then(|l| l.hud.clone());
    let dur = app.player.as_ref().map_or(0, Player::duration_ms);
    if app.hud.scrub.is_some() {
        if let Some(l) = &hud {
            let ms = l.ms_at(pt.0, dur);
            if let Some(s) = app.hud.drag_scrub(ms, dur, now) {
                seek_to(app, s.ms, s.accurate, now);
            }
        }
        return;
    }
    if app.hud.volume_drag {
        if let Some(v) = hud.as_ref().and_then(|l| l.volume_at(pt.0)) {
            set_volume(app, v, true);
        }
        return;
    }
    app.hud.over_hud = hud.as_ref().is_some_and(|l| l.panel.contains(pt));
    app.hud.hover_track = hud.as_ref().filter(|l| l.track_hit.contains(pt)).map(|_| pt.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn invalid_arguments_return_2_without_side_effects() {
        assert_eq!(run_role(&args(&["exe", "--video"])), 2);
        assert_eq!(run_role(&args(&["exe", "--video", r"C:\aether-missing\a.mp4"])), 2);
        assert_eq!(run_role(&args(&["exe", "--video", "relative.mp4"])), 2);
        assert_eq!(run_role(&args(&["exe", "--video", ""])), 2);
        assert_eq!(parse_args(&args(&["exe", "--video", &std::env::temp_dir().to_string_lossy()])), None, "a folder is not a video");
        assert_eq!(HOST_CLASS, "AetherVideoHost");
        assert_eq!(AppRole::Video.host_class(), None, "one process per window");
    }

    #[test]
    fn parses_files_and_the_test_pattern() {
        let dir = std::env::temp_dir().join(format!("aether-video-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a b.mp4");
        std::fs::write(&p, b"x").unwrap();
        let s = p.to_string_lossy().into_owned();
        assert_eq!(parse_args(&args(&["exe", "--video", &s])), Some(Request::File(p)));
        assert_eq!(parse_args(&args(&["exe", "--video", "--test-pattern"])), Some(Request::TestPattern));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn display_is_held_only_while_playing() {
        assert_eq!(execution_flags(true), ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED | ES_CONTINUOUS);
        assert_eq!(execution_flags(false), ES_CONTINUOUS);
        let mut p = PowerRequest::default();
        p.set(true);
        assert!(p.held());
        p.set(false);
        assert!(!p.held());
        p.set(true);
        drop(p);
    }

    #[test]
    fn zero_hz_when_paused_and_the_hud_is_hidden() {
        let now = Instant::now();
        let mut hud = Hud::new(now);
        hud.set_animate(false);
        let base = pacer::subscribers();
        let mut pacing = Pacing::default();
        let hwnd = HWND::default();
        pacing.set(hwnd, wants_frames(Some(PlayerState::Playing), hud.animating(), false));
        assert_eq!(pacer::subscribers(), base + 1, "playing paces frames");
        hud.update(now + hud::HIDE_AFTER, false);
        assert!(!hud.shown());
        pacing.set(hwnd, wants_frames(Some(PlayerState::Paused), hud.animating(), false));
        assert!(!pacing.active());
        assert_eq!(pacer::subscribers(), base, "paused + hidden HUD = 0 Hz");
        pacing.set(hwnd, wants_frames(Some(PlayerState::Paused), false, true));
        assert_eq!(pacer::subscribers(), base + 1, "a seek settles with frames");
        pacing.set(hwnd, wants_frames(Some(PlayerState::Ended), false, false));
        assert_eq!(pacer::subscribers(), base);
        assert!(!wants_frames(None, false, false), "no player, nothing moving");
        // An animating HUD (glide in after a pause) paces until it settles.
        let mut h2 = Hud::new(now);
        h2.update(now + hud::HIDE_AFTER, false);
        assert!(wants_frames(Some(PlayerState::Paused), h2.animating(), false));
        while h2.step(1.0 / 60.0) {}
        assert!(!wants_frames(Some(PlayerState::Paused), h2.animating(), false));
    }

    #[test]
    fn capture_writes_a_png_with_a_unique_name() {
        let dir = std::env::temp_dir().join(format!("aether-video-capture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = Player::test_pattern((64, 36));
        let f = p.latest_frame().unwrap();
        let a = capture_path(&dir, "My: clip", "2026-12-04 101500");
        assert_eq!(a.file_name().unwrap(), "My_ clip 2026-12-04 101500.png");
        write_png(&a, f.width, f.height, f.stride, &f.bgra).unwrap();
        let b = capture_path(&dir, "My: clip", "2026-12-04 101500");
        assert_eq!(b.file_name().unwrap(), "My_ clip 2026-12-04 101500 (2).png");
        let img = image::open(&a).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (f.width, f.height));
        // First bar: BGRA (192, 192, 192) → RGB (192, 192, 192); second bar (0, 192, 192) BGR → RGB (192, 192, 0).
        assert_eq!(img.get_pixel(0, 0).0, [192, 192, 192]);
        let x2 = f.width * 3 / 14;
        assert_eq!(img.get_pixel(x2, 0).0, [192, 192, 0]);
        assert!(!dir.join("My_ clip 2026-12-04 101500.png.part").exists(), "no temp file left");
        assert!(write_png(&dir.join("bad.png"), 4, 4, 8, &[0; 8]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
