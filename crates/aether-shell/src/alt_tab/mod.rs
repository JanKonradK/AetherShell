//! Alt+Tab: live cards of the open windows, most recently used first (`desktop.alt_tab`, off by
//! default).
//!
//! The keyboard hook ([`crate::win_key`]) decides who owns a Tab and posts [`SwitchKey`]s here.
//! Everything else happens on the thread `aether-switcher`, which does nothing but this: a busy
//! bar can neither delay a switch nor lose one. It answers a question at every Alt down
//! ([`ask`]); while the last answer is missing, the hook leaves Alt+Tab to Windows.
//!
//! - A quick tap switches with nothing drawn; the cards come up after [`SHOW_AFTER_MS`].
//! - The pictures are DWM's own live thumbnails: nothing is captured or copied.
//! - A release of Alt that nobody saw (lock screen, administrator window) is found by looking at
//!   the real key every [`LOOK_MS`] while the cards are open.

mod view;
#[cfg(test)]
pub(crate) use tests::trace_key;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use aether_system::windows_ctl::{self, MruTracker};
use aether_types::{Config, DockAppItem, RingColors};
use aether_ui::gfx::Gfx;
use aether_ui::icons::{px_bucket, CachedIcon, IconStore, Slot};
use aether_ui::motion::SelectionPill;
use aether_ui::overlay::PressWatch;
use aether_ui::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use aether_ui::present::{Frame, LayeredSurface};
use aether_ui::scene::{BitmapData, Rect};
use aether_ui::shadow::{baked_margin_px, BakedShadow};
use parking_lot::Mutex;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::cmd_dirty::CmdDirty;
use crate::dock::ring::{self, Border, Wheel};
use crate::dock::thumbs::Thumbs;
use crate::dock::{activation, icons as app_icons, window as dock};
use view::{Card, Hit, Layout, View};

/// What the keyboard asks the open switcher to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum SwitchKey {
    Next = 1,
    Prev,
    Left,
    Right,
    Up,
    Down,
    /// Closes the selected window.
    Close,
    Cancel,
    Commit,
}

impl SwitchKey {
    const ALL: [Self; 9] =
        [Self::Next, Self::Prev, Self::Left, Self::Right, Self::Up, Self::Down, Self::Close, Self::Cancel, Self::Commit];

    fn from_wparam(v: usize) -> Option<Self> {
        Self::ALL.into_iter().find(|k| *k as usize == v)
    }
}

const MSG_KEY: u32 = WM_APP + 0x3D0;
const MSG_ASK: u32 = WM_APP + 0x3D1;
const MSG_ICONS: u32 = WM_APP + 0x3D2;
const WM_MOUSELEAVE_EVT: u32 = 0x02A3;

/// A tap shorter than this shows nothing.
const SHOW_AFTER_MS: u32 = 60;
const LOOK_MS: u32 = 30;
/// Icons are fetched ahead of time, once the new window had time to settle.
const WARM_MS: u32 = 700;
const TIMER_SHOW: usize = 1;
const TIMER_LOOK: usize = 2;
const TIMER_TURN: usize = 3;
const TIMER_WARM: usize = 4;
/// Live slot of the selection ring.
const RING_SLOT: u64 = 0xA17A_B000;

static SWITCHER: AtomicIsize = AtomicIsize::new(0);
static ASKED: AtomicU32 = AtomicU32::new(0);
static ANSWERED: AtomicU32 = AtomicU32::new(0);
/// The cards closed without a key (a click, or the last window went away).
static CLOSED: AtomicBool = AtomicBool::new(false);

// ---- Called from the keyboard hook: atomics and posts only ------------------------------------

fn send(msg: u32, wp: usize) -> bool {
    let hwnd = SWITCHER.load(Ordering::Acquire);
    // SAFETY: asynchronous post to our own window.
    hwnd != 0 && unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(wp), LPARAM(0)) }.is_ok()
}

/// Alt went down: is the switcher awake?
pub fn ask() {
    CLOSED.store(false, Ordering::Release);
    let n = ASKED.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    send(MSG_ASK, n as usize);
}

/// It answered the last question.
pub fn answered() -> bool {
    SWITCHER.load(Ordering::Acquire) != 0 && ANSWERED.load(Ordering::Acquire) == ASKED.load(Ordering::Acquire)
}

pub fn post(key: SwitchKey) {
    send(MSG_KEY, key as usize);
}

/// The cards closed by themselves since the last look.
pub fn take_closed() -> bool {
    CLOSED.swap(false, Ordering::AcqRel)
}

// ---- Thread -----------------------------------------------------------------------------------

static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// Starts or stops the switcher thread to match the setting.
pub fn sync(on: bool) {
    let mut thread = THREAD.lock();
    if on == thread.is_some() {
        return;
    }
    if !on {
        send(WM_CLOSE, 0);
        if let Some(t) = thread.take() {
            let _ = t.join();
        }
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("aether-switcher".into()).spawn(move || run(tx)).ok();
    // Wait for the window, so a stop right after a start still reaches it.
    if rx.recv() == Ok(true) {
        *thread = spawned;
    }
}

fn run(ready: std::sync::mpsc::Sender<bool>) {
    // SAFETY: this thread's own priority. It sleeps unless Alt is pressed or the foreground changes.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let Some(hwnd) = create_window() else {
        let _ = ready.send(false);
        return;
    };
    let mut icons = IconStore::new();
    icons.set_notify(hwnd.0 as isize, MSG_ICONS);
    STATE.with(|s| *s.borrow_mut() = Some(Switcher::new(icons)));
    // SAFETY: out-of-context events arrive in this thread's message loop; undone below.
    let watch = unsafe {
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT)
    };
    // Windows 11 can omit EVENT_SYSTEM_FOREGROUND on the first activation of a window that opened
    // behind another; HSHELL_WINDOWACTIVATED still reports it reliably.
    SHELL_HOOK.set(aether_system::shell_hook::register(hwnd.0 as isize).unwrap_or(0));
    on_foreground(watch, 0, HWND::default(), 0, 0, 0, 0);
    ANSWERED.store(ASKED.load(Ordering::Acquire), Ordering::Release);
    SWITCHER.store(hwnd.0 as isize, Ordering::Release);
    let _ = ready.send(true);
    // No question is answered before this is done, so until then Alt+Tab stays with Windows.
    rehearse(hwnd);
    let mut msg = MSG::default();
    // SAFETY: plain message loop of the thread that owns the window.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
        let _ = UnhookWinEvent(watch);
    }
    aether_system::shell_hook::deregister(hwnd.0 as isize);
    SHELL_HOOK.set(0);
    STATE.with(|s| s.borrow_mut().take());
    aether_ui::overlay::clear_thread_gfx();
}

fn create_window() -> Option<HWND> {
    // SAFETY: registers a class of our own and creates one hidden window that never activates.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let class = w!("AetherShellSwitcher");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        // Zero when it exists already: the thread was started again.
        RegisterClassExW(&wc);
        let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(ex, class, w!("Switch windows"), WS_POPUP, 0, 0, 1, 1, None, None, Some(module.into()), None).ok()?;
        crate::d2d::apply_dwm_style(hwnd, false);
        Some(hwnd)
    }
}

/// Keeps the order of use. Every event counts, also one that arrives after the next window came
/// up; the window in front right now always ends up first.
extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, window: HWND, _: i32, _: i32, _: u32, _at: u32) {
    record_foreground(window, Some(_at));
}

fn record_foreground(window: HWND, _at: Option<u32>) {
    let (window, front) = (app_window(window), foreground());
    #[cfg(test)]
    tests::trace(|| match _at {
        // SAFETY: plain query.
        Some(at) => format!(
            "event {window:x} (made {} ms ago), front {front:x}",
            unsafe { windows::Win32::System::SystemInformation::GetTickCount() }.wrapping_sub(at)
        ),
        None => format!("shell activate {window:x}, front {front:x}"),
    });
    #[cfg(test)]
    tests::seen_in_front(window);
    with(|s| {
        s.mru.touch(window);
        s.mru.touch(front);
    });
    let hwnd = SWITCHER.load(Ordering::Acquire);
    if hwnd != 0 {
        timer(HWND(hwnd as *mut _), TIMER_WARM, WARM_MS);
    }
}

/// The app window in front (`0` = none).
fn foreground() -> isize {
    // SAFETY: plain query.
    app_window(unsafe { GetForegroundWindow() })
}

/// The window whose card stands for `fg` (`0` = none).
fn app_window(fg: HWND) -> isize {
    if fg.is_invalid() {
        return 0;
    }
    // SAFETY: plain query. An owned window with a taskbar entry of its own has its own card too.
    let own_entry = unsafe { GetWindowLongPtrW(fg, GWL_EXSTYLE) } as u32 & WS_EX_APPWINDOW.0 != 0;
    if own_entry { fg.0 as isize } else { dock::active_root(fg).0 as isize }
}

fn config() -> Arc<Config> {
    crate::worker::current().map_or_else(Default::default, |s| s.config.lock().clone())
}

fn timer(hwnd: HWND, id: usize, ms: u32) {
    // SAFETY: timer on our own window.
    unsafe {
        SetTimer(Some(hwnd), id, ms, None);
    }
}

fn stop(hwnd: HWND, id: usize) {
    // SAFETY: timer on our own window; an unknown id only fails.
    unsafe {
        let _ = KillTimer(Some(hwnd), id);
    }
}

// ---- State ------------------------------------------------------------------------------------

struct Win {
    hwnd: isize,
    title: String,
    minimized: bool,
    app: DockAppItem,
}

impl Win {
    /// Windows of one app share their icon.
    fn icon_id(&self) -> String {
        let a = &self.app;
        format!("{}|{}|{}|{}", a.exe_path, a.app_id, a.aumid.as_deref().unwrap_or_default(), a.icon_path)
    }
}

/// The placed panel.
struct Shown {
    layout: Layout,
    first: usize,
    /// Window rect (panel and shadow margin) and scale.
    at: RECT,
    dpi: u32,
    glide: SelectionPill,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    /// The pointer counts only after it moved: the cards may appear under it.
    pointer: POINT,
    tracking: bool,
    since: Instant,
}

impl Shown {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }
}

struct Session {
    wins: Vec<Win>,
    sel: usize,
    /// In front when the session began.
    front: isize,
    shown: Option<Shown>,
    /// Looks in a row that found Alt released.
    up: u8,
}

struct Switcher {
    session: Option<Session>,
    mru: MruTracker,
    icons: IconStore,
    surface: LayeredSurface,
    shadow: Option<(u32, BakedShadow)>,
    diff: CmdDirty,
    thumbs: Thumbs,
    ring: Option<(RingColors, Wheel, Border)>,
    /// `(wheel offset, generation, pixels)` of the ring last drawn.
    ring_px: Option<(usize, u64, Arc<BitmapData>)>,
    frames: Option<FrameToken>,
    presses: PressWatch,
}

thread_local! {
    static STATE: RefCell<Option<Switcher>> = const { RefCell::new(None) };
    static SHELL_HOOK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn with<R>(f: impl FnOnce(&mut Switcher) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}

/// One window as [`by_use`] sees it.
#[derive(Debug, Clone, Copy)]
struct Seen {
    hwnd: isize,
    /// `0` = used last; `None` = no use was reported.
    rank: Option<usize>,
    /// Always on top, or minimised: its place on screen says nothing about its use.
    apart: bool,
}

/// Puts `z` (top of the screen first) in order of use, `front` first.
///
/// Windows does not report the first use of a window that opened in the background. Such a window
/// goes where it lies on screen: right behind the one that covers it.
fn by_use(z: &[Seen], front: isize) -> Vec<isize> {
    let known = |w: &&Seen| w.rank.is_some() || w.hwnd == front;
    let mut used: Vec<&Seen> = z.iter().filter(known).collect();
    used.sort_by_key(|w| (w.hwnd != front, w.rank));
    let mut out: Vec<isize> = used.into_iter().map(|w| w.hwnd).collect();
    let mut above = front;
    for w in z.iter().filter(|w| !w.apart) {
        if !known(&w) {
            let at = out.iter().position(|h| *h == above).map_or(0, |i| i + 1);
            out.insert(at, w.hwnd);
        }
        above = w.hwnd;
    }
    out.extend(z.iter().filter(|w| w.apart && !known(w)).map(|w| w.hwnd));
    out
}

fn is_topmost(raw: isize) -> bool {
    // SAFETY: plain query.
    unsafe { GetWindowLongPtrW(HWND(raw as *mut _), GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Open windows, most recently used first: the one in front leads, minimised ones close the list.
fn list(mru: &mut MruTracker, front: isize) -> Vec<Win> {
    let mut wins = windows_ctl::switchable_windows();
    let z: Vec<Seen> =
        wins.iter().map(|w| Seen { hwnd: w.hwnd, rank: mru.rank(w.hwnd), apart: w.minimized || is_topmost(w.hwnd) }).collect();
    by_use(&z, front).into_iter().rev().for_each(|h| mru.touch(h));
    mru.sort(&mut wins);
    wins.sort_by_key(|w| if w.hwnd == front { 0 } else { 1 + u8::from(w.minimized) });
    wins.into_iter()
        .filter(|w| w.title.trim() != "Program Manager")
        .map(|w| {
            let app = dock::known_window(w.hwnd).unwrap_or_else(|| DockAppItem {
                hwnd: w.hwnd,
                pid: w.pid,
                title: w.title.clone(),
                exe_path: dock::query_exe(w.pid).unwrap_or_default(),
                ..DockAppItem::default()
            });
            Win { hwnd: w.hwnd, title: w.title, minimized: w.minimized, app }
        })
        .collect()
}

/// Where the first Tab lands: past the window in front, or on the first one when none is.
fn first_pick(n: usize, front_leads: bool, back: bool) -> usize {
    match (back, front_leads) {
        (true, _) => n - 1,
        (false, true) => 1 % n,
        (false, false) => 0,
    }
}

/// `(window rect centre)` decides the display the cards appear on.
fn place(front: isize) -> (Rect, u32) {
    let mut p = POINT::default();
    let mut r = RECT::default();
    let h = HWND(front as *mut _);
    // SAFETY: plain queries into sized locals.
    unsafe {
        if front != 0 && !IsIconic(h).as_bool() && GetWindowRect(h, &mut r).is_ok() {
            p = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
        } else {
            let _ = GetCursorPos(&mut p);
        }
    }
    crate::control_center::pop::monitor_work((p.x, p.y))
}

impl Switcher {
    fn new(icons: IconStore) -> Self {
        Self {
            session: None,
            mru: MruTracker::default(),
            icons,
            surface: LayeredSurface::default(),
            shadow: None,
            diff: CmdDirty::default(),
            thumbs: Thumbs::default(),
            ring: None,
            ring_px: None,
            frames: None,
            presses: PressWatch::default(),
        }
    }

    /// Icon of a window at `dip`, fetched in the background when it is not known yet.
    fn icon(icons: &mut IconStore, w: &Win, dip: f32, scale: f32) -> Option<CachedIcon> {
        let (id, px) = (w.icon_id(), px_bucket((dip * scale).round() as u32));
        if let Some(Slot::Ready(i)) = icons.slot(&id, px) {
            return Some(i.clone());
        }
        icons.request(&id, px, app_icons::app_icon_job(id.clone(), None, Some(w.app.clone())))
    }

    /// Fetches the icons of all open windows, so the first cards already have them.
    fn warm(&mut self) {
        if self.session.is_some() {
            return;
        }
        #[cfg(test)]
        tests::trace(|| "warm: start".into());
        let front = foreground();
        let scale = place(front).1 as f32 / 96.0;
        let wins = list(&mut self.mru, front);
        self.mru.retain_live(&wins.iter().map(|w| w.hwnd).collect::<Vec<_>>());
        for w in &wins {
            Self::icon(&mut self.icons, w, 18.0, scale);
            if w.minimized {
                Self::icon(&mut self.icons, w, view::BIG_ICON, scale);
            }
        }
        #[cfg(test)]
        tests::trace(|| "warm: end".into());
    }

    /// `false` when there is nothing to switch to.
    fn open(&mut self, back: bool) -> bool {
        let front = foreground();
        let wins = list(&mut self.mru, front);
        let Some(lead) = wins.first() else { return false };
        let sel = first_pick(wins.len(), lead.hwnd == front, back);
        self.presses.arm();
        #[cfg(test)]
        tests::trace(|| format!("open: front {front:x}, list {:x?}, pick {sel}", wins.iter().take(6).map(|w| w.hwnd).collect::<Vec<_>>()));
        self.session = Some(Session { wins, sel, front, shown: None, up: 0 });
        true
    }

    /// Places the cards on the display in use.
    fn reveal(&mut self) {
        let Some(s) = self.session.as_mut().filter(|s| s.shown.is_none()) else { return };
        let (work, dpi) = place(s.front);
        let k = dpi as f32 / 96.0;
        let layout = Layout::new(s.wins.len(), (work.w / k, work.h / k));
        let m = baked_margin_px(dpi);
        let (w, h) = ((layout.size.0 * k).round() as i32 + 2 * m, (layout.size.1 * k).round() as i32 + 2 * m);
        let (x, y) = ((work.x + work.w * 0.5) as i32 - w / 2, (work.y + work.h * 0.5) as i32 - h / 2);
        let mut pointer = POINT::default();
        // SAFETY: out-pointer to a local.
        unsafe {
            let _ = GetCursorPos(&mut pointer);
        }
        let mut glide = SelectionPill::default();
        glide.set_animate(animations(&config()));
        s.shown = Some(Shown {
            layout,
            first: layout.follow(s.sel, 0),
            at: RECT { left: x, top: y, right: x + w, bottom: y + h },
            dpi,
            glide,
            hits: Vec::new(),
            hover: None,
            pointer,
            tracking: false,
            since: Instant::now(),
        });
        self.aim();
    }

    /// Sends the selection to its card, scrolling when the card is off screen.
    fn aim(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some(v) = &mut s.shown else { return };
        let first = v.layout.follow(s.sel, v.first);
        let scrolled = std::mem::replace(&mut v.first, first) != first;
        if let Some(r) = v.layout.card(s.sel, first) {
            if scrolled { v.glide.snap(r) } else { v.glide.to(r) }
        }
    }

    fn select(&mut self, key: SwitchKey) {
        let Some(s) = &mut self.session else { return };
        let n = s.wins.len();
        let step = |dx, dy| s.shown.as_ref().map(|v| v.layout.step(s.sel, dx, dy));
        s.sel = match key {
            SwitchKey::Next => (s.sel + 1) % n,
            SwitchKey::Prev => (s.sel + n - 1) % n,
            SwitchKey::Left => step(-1, 0).unwrap_or(s.sel.saturating_sub(1)),
            SwitchKey::Right => step(1, 0).unwrap_or((s.sel + 1).min(n - 1)),
            SwitchKey::Up => step(0, -1).unwrap_or(s.sel),
            SwitchKey::Down => step(0, 1).unwrap_or(s.sel),
            _ => return,
        };
        self.aim();
    }

    /// Takes the windows out of the list for which `gone` holds; `false` once none is left.
    fn drop_windows(&mut self, gone: impl Fn(&Win) -> bool) -> bool {
        let Some(s) = &mut self.session else { return true };
        let before = s.wins.len();
        let ahead = s.wins[..s.sel].iter().filter(|w| gone(w)).count();
        s.wins.retain(|w| !gone(w));
        if s.wins.is_empty() {
            return false;
        }
        if s.wins.len() == before {
            return true;
        }
        s.sel = (s.sel - ahead).min(s.wins.len() - 1);
        if let Some(old) = s.shown.take() {
            // Keep glide and pointer: only the grid changes.
            self.reveal();
            if let Some(v) = self.session.as_mut().and_then(|s| s.shown.as_mut()) {
                v.glide = old.glide;
                (v.pointer, v.tracking, v.since) = (old.pointer, old.tracking, old.since);
            }
            self.aim();
        }
        true
    }

    fn paint(&mut self, hwnd: HWND, gfx: &Gfx) {
        let cfg = config();
        let tokens = aether_ui::high_contrast::tokens_from_config(&cfg);
        let Some(s) = &mut self.session else { return };
        let Some(v) = &mut s.shown else { return };
        let (k, dpi) = (v.scale(), v.dpi);
        let m = baked_margin_px(dpi) as f32;

        let cards: Vec<(usize, Rect)> = (0..s.wins.len()).filter_map(|i| Some((i, v.layout.card(i, v.first)?))).collect();
        let px = |r: Rect| RECT {
            left: (r.x * k + m).round() as i32,
            top: (r.y * k + m).round() as i32,
            right: (r.right() * k + m).round() as i32,
            bottom: (r.bottom() * k + m).round() as i32,
        };
        let want: Vec<(isize, RECT)> =
            cards.iter().filter(|(i, _)| !s.wins[*i].minimized).map(|(i, r)| (s.wins[*i].hwnd, px(Layout::picture(*r)))).collect();
        self.thumbs.sync(hwnd, &want);
        let faces: Vec<(Option<CachedIcon>, Option<Rect>)> = cards
            .iter()
            .map(|(i, _)| {
                let w = &s.wins[*i];
                let live = self.thumbs.at(w.hwnd).map(|r| {
                    let dip = |v: i32| (v as f32 - m) / k;
                    Rect::new(dip(r.left), dip(r.top), (r.right - r.left) as f32 / k, (r.bottom - r.top) as f32 / k)
                });
                let size = if live.is_some() { 18.0 } else { view::BIG_ICON };
                (Self::icon(&mut self.icons, w, size, k), live)
            })
            .collect();
        let cards: Vec<Card<'_>> = cards
            .iter()
            .zip(&faces)
            .map(|((i, r), (icon, live))| Card { index: *i, rect: *r, title: &s.wins[*i].title, icon: icon.as_ref(), live: *live })
            .collect();

        let turned = if turning(&cfg) { ring::offset_at(v.since.elapsed()) } else { 0 };
        let size = ((view::CARD.0 * k).round() as u32, (view::CARD.1 * k).round() as u32);
        let colors = cfg.dock.ring_colors;
        if self.ring.as_ref().is_none_or(|(c, _, b)| *c != colors || (b.width, b.height) != size) {
            self.ring = Some((colors, Wheel::new(colors), Border::new(size.0, size.1, view::CARD_R * k, ring::RING * k)));
            self.ring_px = None;
        }
        if let Some((_, wheel, border)) = &self.ring {
            let gen = self.ring_px.as_ref().map_or(1, |r| r.1 + 1);
            if self.ring_px.as_ref().is_none_or(|r| r.0 != turned) {
                let bgra = border.turned(wheel, turned).into();
                self.ring_px = Some((turned, gen, Arc::new(BitmapData { key: 0, width: size.0, height: size.1, bgra })));
            }
        }
        if self.shadow.as_ref().is_none_or(|(d, _)| *d != dpi) {
            let radius = ((view::CARD_R + 12.0) * k).round() as i32;
            self.shadow = Some((dpi, BakedShadow::new(radius, dpi, tokens.shadow_strength)));
            self.diff.invalidate();
        }
        let Some((_, shadow)) = &self.shadow else { return };
        let scene = View {
            layout: &v.layout,
            cards: &cards,
            selected: s.sel,
            hover: v.hover,
            glide: v.glide.rect(),
            ring: self.ring_px.as_ref().map(|(_, gen, px)| (RING_SLOT, *gen, px.clone())),
        };
        let c = view::build(&scene, &tokens, shadow);
        let (w, h) = (v.at.right - v.at.left, v.at.bottom - v.at.top);
        let dirty = self.diff.diff(&c.cmds, (w as f32 / k, h as f32 / k), k).as_present();
        let frame = Frame { pos: Some((v.at.left, v.at.top)), dirty, ..Frame::new(w, h, dpi, &tokens, &c.cmds) };
        if self.surface.present(gfx, hwnd, &frame).is_err() {
            self.diff.invalidate();
        }
        aether_ui::uia::publish(hwnd, || {
            aether_ui::uia::canvas_tree("Switch windows", &c, ((0, 0), k), |h| view::describe(&cards, s.sel, h))
        });
        v.hits = c.hits;
    }

    /// Ends the session; the selected window when there was one.
    fn finish(&mut self) -> Option<isize> {
        let s = self.session.take()?;
        self.thumbs.clear();
        self.frames = None;
        self.ring_px = None;
        self.surface.reset();
        self.diff.invalidate();
        s.wins.get(s.sel).map(|w| w.hwnd)
    }
}

fn animations(cfg: &Config) -> bool {
    cfg.animations_enabled && aether_ui::motion::enabled()
}

fn turning(cfg: &Config) -> bool {
    animations(cfg) && !aether_system::notify_state::battery_saver()
}

// ---- Window -----------------------------------------------------------------------------------

fn gfx() -> Option<Rc<Gfx>> {
    aether_ui::overlay::thread_gfx().ok()
}

fn paint(hwnd: HWND) {
    if let Some(g) = gfx() {
        with(|s| s.paint(hwnd, &g));
    }
}

/// Repaints and keeps frames coming while the selection glides.
fn refresh(hwnd: HWND) {
    let moving = with(|s| s.session.as_ref().and_then(|s| s.shown.as_ref()).map(|v| v.glide.is_moving())).flatten();
    let Some(moving) = moving else { return };
    paint(hwnd);
    if moving {
        with(|s| {
            if s.frames.is_none() {
                s.frames = Some(pacer::subscribe(hwnd, RateCap::FULL_REDRAW));
            }
        });
    }
}

/// Draws the cards once without showing them. Fonts, Direct2D and the first icons take up to a
/// second on a cold start, and a switch would have to wait behind them.
fn rehearse(hwnd: HWND) {
    if gfx().is_some() && with(|s| s.open(false)) == Some(true) {
        with(Switcher::reveal);
        paint(hwnd);
        with(Switcher::finish);
    }
    #[cfg(test)]
    tests::trace(|| "rehearsed".into());
}

fn show(hwnd: HWND) {
    stop(hwnd, TIMER_SHOW);
    if with(|s| {
        s.reveal();
        s.session.as_ref().is_some_and(|s| s.shown.is_some())
    }) != Some(true)
    {
        return;
    }
    paint(hwnd);
    // SAFETY: own window, shown on top without taking the focus.
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
    if turning(&config()) {
        timer(hwnd, TIMER_TURN, ring::STEP.as_millis() as u32);
    }
    #[cfg(test)]
    tests::note(tests::Note::Shown);
}

fn on_key(hwnd: HWND, key: SwitchKey) {
    let open = with(|s| s.session.is_some()).unwrap_or(false);
    match key {
        SwitchKey::Next | SwitchKey::Prev if !open => {
            #[cfg(test)]
            tests::note(tests::Note::Asked);
            if with(|s| s.open(key == SwitchKey::Prev)) == Some(true) {
                timer(hwnd, TIMER_SHOW, SHOW_AFTER_MS);
                timer(hwnd, TIMER_LOOK, LOOK_MS);
            } else {
                CLOSED.store(true, Ordering::Release);
            }
        }
        _ if !open => {}
        SwitchKey::Commit => commit(hwnd),
        SwitchKey::Cancel => {
            close(hwnd);
        }
        SwitchKey::Close => {
            if let Some(w) = with(|s| s.session.as_ref().and_then(|s| s.wins.get(s.sel)).map(|w| w.hwnd)).flatten() {
                close_app_window(hwnd, w);
            }
        }
        _ => {
            with(|s| s.select(key));
            refresh(hwnd);
        }
    }
}

/// Hides the cards; the window that was selected.
fn close(hwnd: HWND) -> Option<isize> {
    for id in [TIMER_SHOW, TIMER_LOOK, TIMER_TURN] {
        stop(hwnd, id);
    }
    let picked = with(Switcher::finish).flatten();
    // SAFETY: own window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    picked
}

fn commit(hwnd: HWND) {
    let Some(target) = close(hwnd) else { return };
    // The hook speaks before Windows has passed the release on: let the old app have it first.
    let t = Instant::now();
    while alt_held() && t.elapsed() < Duration::from_millis(8) {
        std::thread::yield_now();
    }
    let landed = switch_to(target);
    #[cfg(test)]
    tests::trace(|| format!("switched to {target:x}: {landed}, front {:x}", foreground()));
    if landed {
        with(|s| s.mru.touch(target));
    }
    #[cfg(test)]
    tests::note(tests::Note::Switched);
}

/// Asks a window to close and takes its card away.
fn close_app_window(hwnd: HWND, window: isize) {
    // SAFETY: asynchronous request, as its own close button sends.
    unsafe {
        let _ = PostMessageW(Some(HWND(window as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    without(hwnd, |w| w.hwnd == window);
}

fn without(hwnd: HWND, gone: impl Fn(&Win) -> bool) {
    if with(|s| s.drop_windows(gone)) == Some(false) {
        CLOSED.store(true, Ordering::Release);
        close(hwnd);
    } else {
        refresh(hwnd);
    }
}

/// Brings a window forward and checks that it is really in front.
fn switch_to(raw: isize) -> bool {
    let target = HWND(raw as *mut _);
    let landed = || foreground() == raw;
    #[cfg(test)]
    tests::AIM.store(raw, Ordering::Release);
    for attempt in 0..4 {
        // Windows gives the foreground to the process behind the last input. Asking without it
        // would only make the window's taskbar button flash.
        crate::win_key::send_mask_key();
        // SAFETY: plain query.
        if !unsafe { IsWindow(Some(target)).as_bool() } {
            return false;
        }
        let asked = activation::activate(target).is_ok();
        #[cfg(test)]
        tests::trace(|| format!("  try {attempt} for {raw:x}: {asked}, front {:x}, alt {}", foreground(), alt_held()));
        if asked && landed() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1 << attempt));
        if landed() {
            return true;
        }
    }
    // SAFETY: what Windows' own switcher does with the picked window.
    unsafe { SwitchToThisWindow(target, true) };
    landed()
}

fn alt_held() -> bool {
    // SAFETY: plain key state query.
    unsafe { GetAsyncKeyState(i32::from(VK_MENU.0)) < 0 }
}

/// Every [`LOOK_MS`] while the session lasts.
fn look(hwnd: HWND) {
    let held = alt_held();
    // SAFETY: plain query.
    let gone = |w: &Win| !unsafe { IsWindow(Some(HWND(w.hwnd as *mut _))).as_bool() };
    let dead = with(|s| s.session.as_ref().is_some_and(|s| s.wins.iter().any(gone))) == Some(true);
    // The hook tells about a release at once; two misses in a row mean that it never saw it.
    let missed = with(|s| {
        s.session.as_mut().is_some_and(|s| {
            s.up = if held { 0 } else { s.up + 1 };
            s.up >= 2
        })
    }) == Some(true);
    if missed {
        #[cfg(test)]
        tests::trace(|| "look: Alt is up, no release seen".into());
        CLOSED.store(true, Ordering::Release);
        let same = with(|s| s.session.as_ref().map(|s| s.front)).flatten() == Some(foreground());
        // Something else came up meanwhile (a prompt, the lock screen): leave it in front.
        if !same {
            close(hwnd);
            return;
        }
        return commit(hwnd);
    }
    if let Some(at) = with(|s| s.presses.pressed()).flatten() {
        #[cfg(test)]
        tests::disturbed("a mouse button while the cards were open");
        if at != hwnd {
            CLOSED.store(true, Ordering::Release);
            close(hwnd);
            return;
        }
    }
    if dead {
        without(hwnd, gone);
    }
}

fn hit(s: &Session, lp: LPARAM) -> Option<Hit> {
    let v = s.shown.as_ref()?;
    let (x, y) = ((lp.0 & 0xFFFF) as i16, ((lp.0 >> 16) & 0xFFFF) as i16);
    aether_ui::scene::hit_test(&v.hits, (f32::from(x) / v.scale(), f32::from(y) / v.scale()))
}

fn on_move(hwnd: HWND, lp: LPARAM) {
    let mut now = POINT::default();
    // SAFETY: out-pointer to a local.
    unsafe {
        let _ = GetCursorPos(&mut now);
    }
    let changed = with(|s| {
        let Some(s) = &mut s.session else { return false };
        let to = hit(s, lp);
        let Some(v) = s.shown.as_mut().filter(|v| v.pointer != now) else { return false };
        if !std::mem::replace(&mut v.tracking, true) {
            let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            // SAFETY: sized struct, own window.
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
        }
        std::mem::replace(&mut v.hover, to) != to
    });
    if changed == Some(true) {
        paint(hwnd);
    }
}

fn on_click(hwnd: HWND, lp: LPARAM, middle: bool) {
    let picked = with(|s| {
        let s = s.session.as_mut()?;
        let to = hit(s, lp)?;
        let (Hit::Card(i) | Hit::Close(i)) = to;
        let w = s.wins.get(i)?.hwnd;
        let shut = middle || matches!(to, Hit::Close(_));
        if !shut {
            s.sel = i;
        }
        Some((w, shut))
    });
    match picked.flatten() {
        Some((w, true)) => close_app_window(hwnd, w),
        Some(_) => {
            CLOSED.store(true, Ordering::Release);
            commit(hwnd);
        }
        None => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        MSG_ASK => {
            ANSWERED.store(wp.0 as u32, Ordering::Release);
            #[cfg(test)]
            tests::trace(|| format!("answered {}", wp.0));
        }
        MSG_KEY => {
            if let Some(key) = SwitchKey::from_wparam(wp.0) {
                on_key(hwnd, key);
            }
        }
        MSG_ICONS => {
            if with(|s| s.icons.drain()) == Some(true) {
                paint(hwnd);
            }
        }
        WM_TIMER => match wp.0 {
            TIMER_SHOW => show(hwnd),
            TIMER_LOOK => look(hwnd),
            TIMER_TURN => paint(hwnd),
            TIMER_WARM => {
                stop(hwnd, TIMER_WARM);
                with(Switcher::warm);
            }
            _ => {}
        },
        WM_AETHER_FRAME => {
            let dt = pacer::receive(wp.0, lp.0).dt;
            let moving = with(|s| s.session.as_mut().and_then(|s| s.shown.as_mut()).is_some_and(|v| v.glide.step(dt)));
            paint(hwnd);
            if moving != Some(true) {
                with(|s| s.frames = None);
            }
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_GETOBJECT => {
            if let Some(r) = aether_ui::uia::get_object(hwnd, wp, lp, || paint(hwnd)) {
                return r;
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_MOUSEMOVE => on_move(hwnd, lp),
        WM_MOUSELEAVE_EVT => {
            let left = with(|s| {
                let v = s.session.as_mut().and_then(|s| s.shown.as_mut())?;
                v.tracking = false;
                v.hover.take()
            });
            if left.flatten().is_some() {
                paint(hwnd);
            }
        }
        WM_LBUTTONUP => on_click(hwnd, lp, false),
        WM_MBUTTONUP => on_click(hwnd, lp, true),
        WM_MOUSEWHEEL => on_key(hwnd, if (wp.0 >> 16) as u16 as i16 > 0 { SwitchKey::Prev } else { SwitchKey::Next }),
        WM_CLOSE => {
            SWITCHER.store(0, Ordering::Release);
            close(hwnd);
            let _ = DestroyWindow(hwnd);
        }
        WM_DESTROY => PostQuitMessage(0),
        m if m != 0 && m == SHELL_HOOK.get() => {
            if let Some(aether_system::shell_hook::ShellEvent::Activated(h)) = aether_system::shell_hook::decode(wp.0, lp.0) {
                record_foreground(HWND(h as *mut _), None);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests;
