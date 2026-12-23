//! State shared between the UI thread and background threads, and the pollers themselves.
//!
//! Workers never touch windows: they publish data and post `WM_APP` wakeups to the bar window.
//!
//! Every slow subsystem (audio, AI usage, connectivity, files, launcher search)
//! owns a [`Lane`]: one thread holding that subsystem's state, fed with closures. The UI thread
//! only ever sends to a lane and later reads the snapshot it published.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicIsize, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use aether_ai::AiUsageCollector;
use aether_audio::AudioMixer;
use aether_config::{ConfigStore, FlushStatus};
use aether_connectivity::{scan_devices, scan_vpns, scan_vpns_with, EthernetInfo, IpChangeWatcher, LocalSendListener};
use aether_launcher::fx::{self, FxTable};
use aether_launcher::translate::{self, TranslateLru, TranslateRequest};
use aether_launcher::{score_match, LauncherEngine};
use aether_games::pacing::{FramePacerMonitor, NativeStats};
use aether_system::census::Census;
use aether_system::folder_watch::{CaptureEvent, DropKind, FolderWatcher};
use aether_system::metrics::CollectOpts;
use aether_system::{
    detect_game_status_with_census, get_audio, get_keyboard_layout, FeedUpdate, MetricsCollector, PomodoroTimer,
    RtssReader, ScreenshotStore, ThumbSize,
};
use aether_types::{
    AiUsageSnapshot, AudioMixerSnapshot, BarModuleId, ClipboardEntry, Config, ControlCenterSnapshot, ControlCommand,
    DevicesSnapshot, DiscoveredGame, ForegroundApp, RadioKind,
    FilesHubSnapshot, FpsSource, FramePacingStats, GameState, GameStatus, GpuTelemetry, HelperState, HubTab,
    LauncherAction, LauncherAnswer, LauncherCategory, LauncherItem, LocalSendSnapshot,
    PomodoroPhase, PomodoroSnapshot, RtssLive, ScreenshotItem, SystemSnapshot,
    VpnSnapshot,
};
use aether_types::{BtDevice, CcPage, PowerMode, PowerPlan, QuickActionKind, TrayState, WifiListState, WifiNetwork};
use parking_lot::{Condvar, Mutex};
use windows::core::HSTRING;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};
use windows::Win32::System::Pipes::{PeekNamedPipe, WaitNamedPipeW};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::frame::diag::{self, Counter};

// Message ids moved to `crate::msg`; re-exported so existing `worker::WM_APP_*` paths keep working.
pub use crate::msg::*;

pub const GAME_FOCUS_NONE: u8 = 0;
pub const GAME_FOCUS_WINDOWED: u8 = 1;
pub const GAME_FOCUS_FULLSCREEN: u8 = 2;

const METRICS_EVERY: Duration = Duration::from_secs(2);
/// Metrics cadence while a game is in focus (no `top_processes`).
const METRICS_GAME_EVERY: Duration = Duration::from_secs(5);
/// Metrics cadence when nothing visible shows CPU / RAM / GPU / network (audio and the keyboard
/// layout still refresh), and while the session is locked or the display is off.
const METRICS_IDLE_EVERY: Duration = Duration::from_secs(15);
/// Process census cadence: idle (60 s safety net; foreground changes trigger immediately), Metrics hub visible, game in focus, paused.
const CENSUS_EVERY: Duration = Duration::from_secs(60);
const CENSUS_METRICS_EVERY: Duration = Duration::from_secs(2);
const CENSUS_GAME_EVERY: Duration = Duration::from_secs(5);
const CENSUS_PAUSED_EVERY: Duration = Duration::from_secs(60);
/// RTSS frame-time feed while a game runs.
const FEED_EVERY: Duration = Duration::from_secs(1);
/// Slow loop cadence while a game runs or the Gaming hub is open, and otherwise.
const SLOW_GAME_EVERY: Duration = Duration::from_secs(3);
const SLOW_IDLE_EVERY: Duration = Duration::from_secs(30);
/// Idle duration after which a lane thread with `tick() == None` exits cleanly (re-spawns on demand).
const LANE_IDLE_EXIT: Duration = Duration::from_secs(20);
/// Screenshot rescan debounce after a watcher event, and the safety resync.
const SHOTS_DEBOUNCE: Duration = Duration::from_millis(500);
const SHOTS_RESYNC: Duration = Duration::from_secs(120);
/// Game discovery: idle refresh, and the staleness that the launcher may refresh.
const GAMES_IDLE_EVERY: Duration = Duration::from_secs(15 * 60);
const GAMES_LAUNCHER_STALE: Duration = Duration::from_secs(10 * 60);
/// Pipe probe for a helper that is not up yet (never while a game runs).
const HELPER_PROBE_EVERY: Duration = Duration::from_secs(30);
/// Safety re-read of the primary refresh rate (also on `display_changed`).
const REFRESH_HZ_EVERY: Duration = Duration::from_secs(60);
/// Pomodoro tick while the timer runs (never while it is idle or paused).
const POMODORO_EVERY: Duration = Duration::from_secs(1);
/// Config flush deadline after an edit: `ConfigStore`'s 400 ms debounce plus slack.
const CONFIG_FLUSH_AFTER: Duration = Duration::from_millis(425);
/// Peak sampling while the Audio hub is visible; the UI smooths in between.
const METER_EVERY: Duration = Duration::from_millis(66);
const AI_EVERY: Duration = Duration::from_secs(60);

/// Result of a background action. `loud` outcomes are shown even when no hub is open.
pub struct Outcome {
    pub result: Result<String, String>,
    pub loud: bool,
}

type Job = Box<dyn FnOnce() -> Result<String, String> + Send>;
type Task<T> = Box<dyn FnOnce(&mut T, &Arc<Shared>) -> Option<Outcome> + Send>;
type InitFn<T> = Box<dyn FnOnce(&Arc<Shared>) -> T + Send>;
type TickFn<T> = Box<dyn FnMut(&mut T, &Arc<Shared>) -> Option<Duration> + Send>;

struct LaneSpec<T> {
    name: &'static str,
    shared: Weak<Shared>,
    init: Option<InitFn<T>>,
    state: Option<T>,
    tick: Option<TickFn<T>>,
}

struct LaneInner<T> {
    tx: Option<Sender<Task<T>>>,
    spec: Option<LaneSpec<T>>,
    closed: bool,
}

/// Lazy, auto-exiting mailbox of a worker thread that owns a `T`.
/// Spawns an OS thread only on first task (or explicit `start_lane`) and exits after
/// `LANE_IDLE_EXIT` with `tick() == None`, preserving `T` for the next wakeup.
pub struct Lane<T>(Arc<Mutex<LaneInner<T>>>);

impl<T> Default for Lane<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(LaneInner { tx: None, spec: None, closed: false })))
    }
}

impl<T: Send + 'static> Lane<T> {
    fn configure(
        &self,
        name: &'static str,
        shared: &Arc<Shared>,
        init: impl FnOnce(&Arc<Shared>) -> T + Send + 'static,
        tick: impl FnMut(&mut T, &Arc<Shared>) -> Option<Duration> + Send + 'static,
    ) {
        let mut g = self.0.lock();
        g.closed = false;
        g.spec = Some(LaneSpec {
            name,
            shared: Arc::downgrade(shared),
            init: Some(Box::new(init)),
            state: None,
            tick: Some(Box::new(tick)),
        });
    }

    fn ensure_running(&self, initial: Option<Task<T>>) -> bool {
        let mut g = self.0.lock();
        if g.closed {
            return false;
        }
        if let Some(tx) = g.tx.as_ref() {
            return match initial {
                Some(t) => tx.send(t).is_ok(),
                None => true,
            };
        }
        let Some(spec) = g.spec.as_mut() else {
            return false;
        };
        let Some(s) = spec.shared.upgrade() else {
            return false;
        };
        if *s.stop.lock() {
            return false;
        }
        let name = spec.name;
        let init = spec.init.take();
        let parked_state = spec.state.take();
        let Some(tick) = spec.tick.take() else {
            return false;
        };
        let (tx, rx) = channel::<Task<T>>();
        if let Some(t) = initial {
            let _ = tx.send(t);
        }
        g.tx = Some(tx);
        let inner = Arc::clone(&self.0);
        let ok = std::thread::Builder::new()
            .name(name.into())
            .stack_size(512 * 1024)
            .spawn(move || run_lane_thread(inner, s, rx, init, parked_state, tick))
            .is_ok();
        if !ok {
            g.tx = None;
        }
        ok
    }

    fn close(&self) {
        let mut g = self.0.lock();
        g.closed = true;
        g.tx = None;
        g.spec = None;
    }

    fn send(&self, f: impl FnOnce(&mut T, &Arc<Shared>) -> Option<Outcome> + Send + 'static) -> bool {
        self.ensure_running(Some(Box::new(f)))
    }

    /// Runs `f` on the lane; its result becomes a toast.
    pub fn run(&self, loud: bool, f: impl FnOnce(&mut T, &Arc<Shared>) -> Result<String, String> + Send + 'static) {
        let _ = self.send(move |t, s| Some(Outcome { result: f(t, s), loud }));
    }

    /// Runs `f` without reporting success; failures still surface. Returns `false` if the lane is closed.
    pub fn quiet(&self, f: impl FnOnce(&mut T, &Arc<Shared>) -> Result<(), String> + Send + 'static) -> bool {
        self.send(move |t, s| f(t, s).err().map(|e| Outcome { result: Err(e), loud: false }))
    }
}

fn run_lane_thread<T: Send + 'static>(
    inner: Arc<Mutex<LaneInner<T>>>,
    s: Arc<Shared>,
    rx: Receiver<Task<T>>,
    init: Option<InitFn<T>>,
    parked: Option<T>,
    mut tick: TickFn<T>,
) {
    let _com = Com::new(COINIT_MULTITHREADED);
    let mut state = match parked {
        Some(st) => st,
        None => match init {
            Some(f) => f(&s),
            None => return,
        },
    };
    // Drain any tasks already queued before the first tick (e.g. the task that woke this lane).
    for task in rx.try_iter() {
        if *s.stop.lock() {
            return;
        }
        if let Some(outcome) = task(&mut state, &s) {
            s.finish(outcome);
        }
    }
    loop {
        if *s.stop.lock() {
            return;
        }
        let next = tick(&mut state, &s);
        let first = match next {
            Some(d) => match rx.recv_timeout(d) {
                Ok(t) => Some(t),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv_timeout(LANE_IDLE_EXIT) {
                Ok(t) => Some(t),
                Err(RecvTimeoutError::Timeout) => {
                    let mut g = inner.lock();
                    if let Ok(t) = rx.try_recv() {
                        drop(g);
                        Some(t)
                    } else {
                        g.tx = None;
                        if let Some(spec) = g.spec.as_mut() {
                            spec.state = Some(state);
                            spec.tick = Some(tick);
                        }
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            },
        };
        for task in first.into_iter().chain(rx.try_iter()) {
            if *s.stop.lock() {
                return;
            }
            if let Some(outcome) = task(&mut state, &s) {
                s.finish(outcome);
            }
        }
    }
}

/// Connectivity lane state.
pub struct Net {
    listener: LocalSendListener,
    vpn_at: Instant,
    devices_at: Instant,
    /// v5.1: `NotifyIpInterfaceChange` / `NotifyUnicastIpAddressChange` subscription; while it
    /// lives, VPN rescans are event-driven and the idle scan is only a 5-minute safety net.
    ip: Option<IpChangeWatcher>,
    /// An IP change is queued on the lane (coalesces bursts into one rescan).
    ip_pending: Arc<AtomicBool>,
}

/// VPN safety rescan while the IP change watcher is live and nothing shows VPNs.
const VPN_SAFETY_EVERY: u64 = 300;

/// What a volume slider controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolTarget {
    Device { id: String, flow: aether_types::AudioFlow },
    Session(String),
}

/// v5.1 Control Center drill-down data, loaded only for the page being shown.
///
/// Wi-Fi keys never reach this struct (they travel in `ControlCommand::WifiConnect` only).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CcDetail {
    pub wifi_state: WifiListState,
    pub networks: Vec<WifiNetwork>,
    /// A scan is running (the Wi-Fi page shows a muted "Searching…").
    pub wifi_scanning: bool,
    /// SSID a connect is in flight for.
    pub wifi_connecting: Option<Box<str>>,
    /// The Wi-Fi list was read at least once since the page opened.
    pub wifi_loaded: bool,
    pub bt: Vec<BtDevice>,
    pub bt_loaded: bool,
    /// Device id a Bluetooth connect / disconnect is in flight for.
    pub bt_busy: Option<Box<str>>,
    pub ethernet: Option<EthernetInfo>,
    pub plans: Vec<PowerPlan>,
    /// `None` when the power mode overlay is unsupported (the selector is hidden).
    pub power_mode: Option<PowerMode>,
}

/// `CcPage` as a stable code for the atomic page slot.
fn page_code(page: CcPage) -> u8 {
    match page {
        CcPage::Main => 0,
        CcPage::WiFi => 1,
        CcPage::Bluetooth => 2,
        CcPage::Sound => 3,
        CcPage::Display => 4,
        CcPage::Power => 5,
    }
}

fn page_of(code: u8) -> CcPage {
    match code {
        1 => CcPage::WiFi,
        2 => CcPage::Bluetooth,
        3 => CcPage::Sound,
        4 => CcPage::Display,
        5 => CcPage::Power,
        _ => CcPage::Main,
    }
}

/// `wParam` codes of [`crate::control_center::pop::MSG_DATA`] (popover data wakeups).
pub const POP_DATA_QUICK_THUMBS: usize = 1;
pub const POP_DATA_TRAY: usize = 2;
pub const POP_DATA_SOUND: usize = 3;

/// Launcher results tagged with the query generation that produced them.
pub struct SearchResults {
    pub generation: u64,
    /// `None` while the app index does not exist yet.
    pub items: Option<Vec<LauncherItem>>,
    /// Inline answer card mirroring `items[0]`; read by the launcher window.
    pub answer: Option<LauncherAnswer>,
    /// `true` when a web lookup completed an already shown result: keep selection and scroll.
    pub patch: bool,
}

/// Web lane state (FX refresh + translation fetches).
#[derive(Default)]
pub struct WebCache {
    tr_lru: TranslateLru,
}

/// Retry spacing for FX refreshes (also after a failed fetch).
const FX_RETRY_SECS: i64 = 600;

/// Payload posted via `WM_APP_CAPTURE` so the UI thread never blocks decoding thumbnails.
pub struct CaptureNotification {
    pub event: aether_system::folder_watch::CaptureEvent,
    pub title: String,
    pub meta: String,
    pub thumb_bgra: Option<(u32, u32, Vec<u8>)>,
}

/// A `Mutex<T>` whose mutable access wakes `aether-fast` through `on_touch` when the guard drops,
/// so the fast loop sleeps until a config edit or a Pomodoro change instead of polling.
pub struct Kicked<T> {
    inner: Mutex<T>,
    owner: Weak<Shared>,
    /// Runs with the value still locked (so it must not lock this cell again).
    on_touch: fn(&Shared, &T),
}

impl<T> Kicked<T> {
    fn new(value: T, owner: Weak<Shared>, on_touch: fn(&Shared, &T)) -> Self {
        Self { inner: Mutex::new(value), owner, on_touch }
    }

    /// Locks; a mutable access wakes the fast loop when the guard drops.
    pub fn lock(&self) -> KickedGuard<'_, T> {
        KickedGuard { guard: self.inner.lock(), cell: self, touched: false }
    }

    /// Locks without waking anyone (the fast loop's own reads, ticks and flushes).
    fn quiet(&self) -> parking_lot::MutexGuard<'_, T> {
        self.inner.lock()
    }
}

pub struct KickedGuard<'a, T> {
    guard: parking_lot::MutexGuard<'a, T>,
    cell: &'a Kicked<T>,
    touched: bool,
}

impl<T> Deref for KickedGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for KickedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.touched = true;
        &mut self.guard
    }
}

impl<T> Drop for KickedGuard<'_, T> {
    fn drop(&mut self) {
        if self.touched {
            if let Some(s) = self.cell.owner.upgrade() {
                (self.cell.on_touch)(&s, &self.guard);
            }
        }
    }
}

pub struct Shared {
    bar_hwnd: AtomicIsize,
    /// `0` = closed, else `1 + index` into [`HubTab::ALL`].
    open_hub: AtomicU8,
    pub config: Mutex<Arc<Config>>,
    /// Edits wake `aether-fast`, which flushes once the debounce has passed (no polling).
    pub config_store: Kicked<ConfigStore>,
    clip_lane: Lane<()>,
    pub snapshot: Mutex<Arc<SystemSnapshot>>,
    pub shots: Mutex<Arc<Vec<ScreenshotItem>>>,
    pub clipboard: Mutex<Arc<Vec<ClipboardEntry>>>,
    pub game: Mutex<Arc<GameStatus>>,
    pub game_state: Mutex<Arc<GameState>>,
    /// Latest process census (names, working sets); sampled by `aether-fast`.
    pub census: Mutex<Arc<Census>>,
    /// Rolling frame pacing from the RTSS frame feed (1 Hz while a game runs).
    pub frame_stats: Mutex<Arc<FramePacingStats>>,
    pub game_focus: AtomicU8,
    /// v5: Control Center data (radios, quiet, brightness, now playing, battery).
    pub control: Mutex<Arc<ControlCenterSnapshot>>,
    /// v5: app owning the foreground (`None` for the desktop and our own windows).
    pub foreground: Mutex<Option<Arc<ForegroundApp>>>,
    /// v5: the Control Center is open (brightness is sampled only then).
    cc_open: AtomicBool,
    /// Dedicated Sound & Media popover is open (live VU meters & mixer refresh while open).
    sound_open: AtomicBool,
    /// v5: AetherShell quiet: island cards, toasts and capture cards are held back.
    aether_quiet: AtomicBool,
    /// v5: `(hwnd, msg)` woken when [`Self::control`] changes while the Control Center is open.
    cc_notify: Mutex<Option<(isize, u32)>>,
    /// v5: Control Center sampler and commands.
    v5_lane: Lane<V5>,
    /// v5.1: Control Center drill-down data (Wi-Fi list, Bluetooth, Ethernet, power plans).
    pub cc_detail: Mutex<Arc<CcDetail>>,
    /// v5.1: Control Center page shown ([`page_code`]); only its data is loaded.
    cc_page: AtomicU8,
    /// v5.1: tray UIA snapshot for Background apps (`None` until first read).
    pub tray: Mutex<Option<Arc<TrayState>>>,
    /// v5.1: someone shows tray icons (Background apps open): the Explorer event hook runs.
    tray_wanted: AtomicBool,
    /// v5.1: thread id of `aether-tray` (0 = not running).
    tray_tid: AtomicU32,
    /// v5.1: popover owner window woken with `MSG_DATA` (Quick Captures, Background apps).
    pop_owner: Mutex<Option<(isize, u32)>>,
    /// v5.1: Quick Captures thumbnails at `ThumbSize::Quick`.
    pub quick_thumbs: Mutex<Arc<Vec<ScreenshotItem>>>,
    /// v5.1: QuickAction usage signals raised by popovers (copy / drag of a capture), drained by
    /// the bar's `quick_action::Engine` (the popovers never own the engine).
    quick_signals: Mutex<Vec<(QuickActionKind, f32)>>,
    /// The screenshots folder changed: `aether-slow` rescans it (debounced).
    pub shots_dirty: AtomicBool,
    /// Wakes `aether-slow` before its deadline.
    slow_kick: AtomicBool,
    /// Cached primary refresh rate; `0` = re-read on the next slow tick.
    refresh_hz: AtomicU32,
    /// Helper state must be re-read (after install / apply actions).
    helper_stale: AtomicBool,
    /// The launcher searched since the last slow tick (may refresh a stale game list).
    launcher_used: AtomicBool,
    pub ai: Mutex<Arc<AiUsageSnapshot>>,
    pub ai_busy: AtomicBool,
    pub vpn: Mutex<Arc<VpnSnapshot>>,
    pub devices: Mutex<Arc<DevicesSnapshot>>,
    pub localsend: Mutex<Arc<LocalSendSnapshot>>,
    pub files: Mutex<Arc<FilesHubSnapshot>>,
    pub mixer: Mutex<Arc<AudioMixerSnapshot>>,
    /// Changes wake `aether-fast`, which ticks only while the timer runs.
    pub pomodoro: Kicked<PomodoroTimer>,
    /// `None` until the first app scan finishes.
    pub engine: Mutex<Option<LauncherEngine>>,
    /// Lock-free published snapshot of the installed-app catalog so the UI never misses updates on `try_lock`.
    pub catalog: Mutex<Option<Arc<aether_launcher::AppsCatalog>>>,
    /// Native file indexer handle replacing Voidtools Everything (`None` in unit tests).
    file_index: OnceLock<aether_files::FileIndexHandle>,
    /// Newest query generation; older search requests are skipped.
    pub search_generation: AtomicU64,
    pub search_results: Mutex<Option<SearchResults>>,
    /// Newest published `(generation, items, answer)`; web patches rewrite it atomically.
    last_items: Mutex<(u64, Vec<LauncherItem>, Option<LauncherAnswer>)>,
    /// The on-disk FX cache was consulted (first FX query only).
    fx_loaded: AtomicBool,
    /// Single-flight guard for the FX refresh.
    fx_refreshing: AtomicBool,
    /// Unix time of the last FX refresh attempt.
    fx_attempt_unix: AtomicI64,
    /// Result of the launcher action in flight.
    pub launched: Mutex<Option<Result<String, String>>>,
    /// Results of background jobs awaiting display as toasts.
    pub results: Mutex<Vec<Outcome>>,
    /// Latest volume wanted per target; dragging overwrites instead of queueing up.
    pending_volumes: Mutex<Vec<(VolTarget, u8)>>,
    pub audio_lane: Lane<AudioMixer>,
    pub ai_lane: Lane<AiUsageCollector>,
    pub net_lane: Lane<Net>,
    pub files_lane: Lane<()>,
    search_lane: Lane<()>,
    web_lane: Lane<WebCache>,
    jobs: Lane<()>,
    /// Wakes `aether-fast` before its deadline (pause resume, foreground change, hub change).
    fast_kick: AtomicBool,
    /// `config_store` was edited: `aether-fast` restarts the flush deadline.
    config_kick: AtomicBool,
    /// Sample the process census on the next fast wakeup (foreground changed).
    census_now: AtomicBool,
    stop: Mutex<bool>,
    wake: Condvar,
}

/// The shared state of this process, as soon as it exists (before the workers start).
static CURRENT: OnceLock<Weak<Shared>> = OnceLock::new();

/// Shared state once [`Shared::from_store`] ran (`None` before, and in unit tests).
pub fn current() -> Option<Arc<Shared>> {
    CURRENT.get().and_then(Weak::upgrade)
}

impl Shared {
    #[cfg(test)]
    pub fn new(config: Config) -> Arc<Self> {
        Self::from_store(ConfigStore::in_memory(config), false)
    }

    pub fn from_store(store: ConfigStore, _running_elevated: bool) -> Arc<Self> {
        let config = store.config().clone();
        let pomodoro = PomodoroTimer::new(config.pomodoro_focus_mins, config.pomodoro_break_mins);
        let shared = Arc::new_cyclic(|me: &Weak<Self>| Self {
            bar_hwnd: AtomicIsize::new(0),
            open_hub: AtomicU8::new(0),
            config: Mutex::new(Arc::new(config)),
            config_store: Kicked::new(store, me.clone(), |s, store| s.config_touched(store)),
            clip_lane: Lane::default(),
            snapshot: Mutex::default(),
            shots: Mutex::default(),
            clipboard: Mutex::default(),
            game: Mutex::default(),
            game_state: Mutex::default(),
            census: Mutex::default(),
            frame_stats: Mutex::default(),
            game_focus: AtomicU8::new(GAME_FOCUS_NONE),
            control: Mutex::default(),
            foreground: Mutex::default(),
            cc_open: AtomicBool::new(false),
            sound_open: AtomicBool::new(false),
            aether_quiet: AtomicBool::new(false),
            cc_notify: Mutex::new(None),
            v5_lane: Lane::default(),
            cc_detail: Mutex::default(),
            cc_page: AtomicU8::new(0),
            tray: Mutex::new(None),
            tray_wanted: AtomicBool::new(false),
            tray_tid: AtomicU32::new(0),
            pop_owner: Mutex::new(None),
            quick_thumbs: Mutex::default(),
            quick_signals: Mutex::default(),
            shots_dirty: AtomicBool::new(false),
            slow_kick: AtomicBool::new(false),
            refresh_hz: AtomicU32::new(0),
            helper_stale: AtomicBool::new(false),
            launcher_used: AtomicBool::new(false),
            ai: Mutex::default(),
            ai_busy: AtomicBool::new(false),
            vpn: Mutex::default(),
            devices: Mutex::default(),
            localsend: Mutex::default(),
            files: Mutex::default(),
            mixer: Mutex::default(),
            pomodoro: Kicked::new(pomodoro, me.clone(), |s, _| s.kick_fast()),
            engine: Mutex::new(None),
            catalog: Mutex::new(None),
            file_index: OnceLock::new(),
            search_generation: AtomicU64::new(0),
            search_results: Mutex::new(None),
            last_items: Mutex::new((0, Vec::new(), None)),
            fx_loaded: AtomicBool::new(false),
            fx_refreshing: AtomicBool::new(false),
            fx_attempt_unix: AtomicI64::new(0),
            launched: Mutex::new(None),
            results: Mutex::default(),
            pending_volumes: Mutex::default(),
            audio_lane: Lane::default(),
            ai_lane: Lane::default(),
            net_lane: Lane::default(),
            files_lane: Lane::default(),
            search_lane: Lane::default(),
            web_lane: Lane::default(),
            jobs: Lane::default(),
            fast_kick: AtomicBool::new(false),
            config_kick: AtomicBool::new(false),
            census_now: AtomicBool::new(false),
            stop: Mutex::new(false),
            wake: Condvar::new(),
        });
        #[cfg(not(test))]
        let _ = CURRENT.set(Arc::downgrade(&shared));
        shared
    }

    /// Wakes `aether-fast` now instead of at its next deadline.
    pub fn kick_fast(&self) {
        self.fast_kick.store(true, Ordering::Release);
        // Taking the lock orders the flag with a waiter that is about to sleep.
        drop(self.stop.lock());
        self.wake.notify_all();
    }

    fn config_touched(&self, store: &ConfigStore) {
        if store.is_dirty() {
            self.config_kick.store(true, Ordering::Release);
            self.kick_fast();
            // `desktop.replace_osd` may have changed: the v5 lane (re)starts or drops the watchers.
            self.v5_lane.send(|_, _| None);
        }
    }

    pub fn set_bar(&self, hwnd: HWND) {
        self.bar_hwnd.store(hwnd.0 as isize, Ordering::Release);
    }

    pub fn post(&self, msg: u32) {
        let raw = self.bar_hwnd.load(Ordering::Acquire);
        if raw != 0 {
            // SAFETY: posting to a (possibly already destroyed) window handle is harmless.
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn pomodoro_snapshot(&self) -> PomodoroSnapshot {
        self.pomodoro.lock().snapshot()
    }

    fn finish(&self, outcome: Outcome) {
        self.results.lock().push(outcome);
        self.post(WM_APP_TASK_DONE);
    }

    /// Runs `job` on the background job thread; its result is shown as a toast.
    pub fn run(&self, job: impl FnOnce() -> Result<String, String> + Send + 'static) {
        self.jobs.run(false, move |_, _| job());
    }

    /// Like [`run`](Self::run) but only failures are shown, even with no hub open.
    /// Returns `false` if the jobs lane is not yet open (so callers never wedge pending flags).
    pub fn run_quiet(&self, job: impl FnOnce() -> Result<(), String> + Send + 'static) -> bool {
        self.jobs.quiet(move |_, _| job())
    }

    /// Latest installed-app catalog snapshot (cheap `Arc` clone, never blocks on indexing/search).
    pub fn catalog_snapshot(&self) -> Option<Arc<aether_launcher::AppsCatalog>> {
        self.catalog.lock().clone()
    }

    /// Publishes `cat` for instant lock-free UI reads.
    pub fn publish_catalog(&self, cat: aether_launcher::AppsCatalog) {
        *self.catalog.lock() = Some(Arc::new(cat));
    }

    pub fn set_game_focus(&self, focus: u8) {
        let prev = self.game_focus.swap(focus, Ordering::AcqRel);
        if prev != focus {
            // No DDC/WMI brightness traffic and no album-art decoding while a game has the focus.
            let game = focus != GAME_FOCUS_NONE;
            aether_system::brightness::set_game_focus(game);
            aether_audio::smtc::set_game_focus(game);
            self.kick_slow();
        }
    }

    /// v5: AetherShell quiet mode (island cards, toasts and capture cards held back).
    pub fn aether_quiet(&self) -> bool {
        self.aether_quiet.load(Ordering::Acquire)
    }

    pub fn set_aether_quiet(&self, on: bool) {
        if self.aether_quiet.swap(on, Ordering::AcqRel) != on {
            let mut cc = self.control.lock();
            Arc::make_mut(&mut *cc).aether_quiet = on;
            drop(cc);
            self.post(WM_APP_NET);
            self.notify_cc();
        }
    }

    pub fn cc_is_open(&self) -> bool {
        self.cc_open.load(Ordering::Acquire)
    }

    pub fn sound_is_open(&self) -> bool {
        self.sound_open.load(Ordering::Acquire)
    }

    /// Dedicated Sound & Media popover opened or closed. While open, the audio lane samples live
    /// devices, per-app sessions and VU peaks at `METER_EVERY` and drops back to 0 Hz on close.
    pub fn set_sound_open(&self, open: bool) {
        if self.sound_open.swap(open, Ordering::AcqRel) != open && open {
            self.audio_lane.send(|_, _| None);
            self.refresh_media();
        }
    }

    /// Immediately updates `snapshot.keyboard_layout` after the user switches layout in the bar.
    pub fn set_keyboard_layout_hint(&self, label: Option<String>, target_hwnd: Option<isize>) {
        let next = label.unwrap_or_else(|| aether_system::get_keyboard_layout_for(target_hwnd));
        let mut snap = self.snapshot.lock();
        if snap.keyboard_layout != next {
            Arc::make_mut(&mut *snap).keyboard_layout = next;
            drop(snap);
            self.post(WM_APP_METRICS);
        }
    }

    /// The Control Center opened (`notify` is woken on data changes) or closed. Opening samples
    /// radios, brightness and media right away; closing stops brightness sampling.
    pub fn set_cc_open(&self, open: bool, notify: Option<(isize, u32)>) {
        *self.cc_notify.lock() = notify.filter(|_| open);
        if self.cc_open.swap(open, Ordering::AcqRel) != open && open {
            self.v5_lane.send(|v, s| {
                v.status_at = Instant::now();
                v.brightness_due = true;
                load_page(s, s.cc_page());
                None
            });
            self.audio_lane.send(|_, _| None);
            self.rescan_network();
        }
    }

    /// v5.1: the Control Center page shown; the v5 lane loads only that page's data.
    pub fn set_cc_page(&self, page: CcPage) {
        let before = self.cc_page.swap(page_code(page), Ordering::AcqRel);
        if before != page_code(page) && self.cc_is_open() {
            self.v5_lane.send(move |_, s| {
                load_page(s, page);
                None
            });
        }
    }

    pub fn cc_page(&self) -> CcPage {
        page_of(self.cc_page.load(Ordering::Acquire))
    }

    /// v5.1: the popover owner window woken with `(msg, wParam = POP_DATA_*)` on popover data.
    pub fn set_pop_owner(&self, owner: Option<(isize, u32)>) {
        *self.pop_owner.lock() = owner;
    }

    fn notify_pop(&self, code: usize) {
        if let Some((raw, msg)) = *self.pop_owner.lock() {
            // SAFETY: posting to a (possibly already destroyed) window handle is harmless.
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), msg, WPARAM(code), LPARAM(0));
            }
        }
    }

    /// v5.1: a popover saw a QuickAction usage signal (capture copied / dragged).
    pub fn record_quick(&self, kind: QuickActionKind, weight: f32) {
        let mut q = self.quick_signals.lock();
        // Bounded: the bar drains it; a stuck bar never grows memory.
        if q.len() < 64 {
            q.push((kind, weight));
        }
    }

    /// v5.1: QuickAction signals since the last call (the bar credits its engine with them).
    pub fn take_quick_signals(&self) -> Vec<(QuickActionKind, f32)> {
        std::mem::take(&mut *self.quick_signals.lock())
    }

    /// v5.1: decodes `ThumbSize::Quick` thumbnails of `items` (`(path, mtime)`) on the jobs lane
    /// and wakes the popover owner when they are ready.
    pub fn request_quick_thumbs(&self, items: Vec<(String, u64)>, dpi_scale: f32) {
        self.jobs.send(move |_, s| {
            let thumbs = quick_thumbs(&items, dpi_scale);
            // ScreenshotItem has no PartialEq: compare (path, mtime, decoded size) instead.
            let sig = |v: &[ScreenshotItem]| -> Vec<(String, u64, u32)> {
                v.iter().map(|t| (t.path.clone(), t.modified_epoch, t.thumb_width)).collect()
            };
            let changed = {
                let mut g = s.quick_thumbs.lock();
                let changed = sig(&g) != sig(&thumbs);
                if changed {
                    *g = Arc::new(thumbs);
                }
                changed
            };
            if changed {
                s.notify_pop(POP_DATA_QUICK_THUMBS);
            }
            None
        });
    }

    /// v5.1: Background apps is (not) showing tray icons. While wanted, `aether-tray` hooks
    /// Explorer's `EVENT_OBJECT_NAMECHANGE` / `REORDER` and re-reads the tray (debounced 500 ms);
    /// closed, nothing runs (no polling). Without `desktop.tray_uia` it publishes `Unavailable`.
    pub fn set_tray_wanted(self: &Arc<Self>, on: bool) {
        let was = self.tray_wanted.swap(on, Ordering::SeqCst);
        if !self.config.lock().desktop.tray_uia {
            if on {
                *self.tray.lock() = Some(Arc::new(TrayState::Unavailable));
                self.notify_pop(POP_DATA_TRAY);
                self.post(WM_APP_TRAY_STATE);
            }
            return;
        }
        match (was, on) {
            (false, true) => start_tray_watch(self),
            (true, false) => {
                let tid = self.tray_tid.load(Ordering::SeqCst);
                if tid != 0 {
                    // SAFETY: posting WM_QUIT to our own worker thread.
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                            tid,
                            windows::Win32::UI::WindowsAndMessaging::WM_QUIT,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn notify_cc(&self) {
        if let Some((raw, msg)) = *self.cc_notify.lock() {
            // SAFETY: posting to a (possibly already destroyed) window handle is harmless.
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Runs a Control Center command off the UI thread; failures surface as toasts.
    pub fn control_command(&self, cmd: ControlCommand) {
        match cmd {
            ControlCommand::SetAetherQuiet(on) => self.set_aether_quiet(on),
            // Input device writes run on the audio lane (tagged with `AETHER_AUDIO_CONTEXT`).
            ControlCommand::SetDefaultInput(id) => {
                self.audio_lane.quiet(move |m, _| m.set_default_input(&id));
            }
            ControlCommand::InputVolume(pct) => {
                self.set_volume(VolTarget::Device { id: String::new(), flow: aether_types::AudioFlow::Capture }, pct)
            }
            ControlCommand::InputMute(want) => {
                self.audio_lane.quiet(move |m, s| {
                    let muted = s.mixer.lock().inputs.iter().find(|d| d.is_default).map(|d| d.muted);
                    if muted == Some(want) {
                        return Ok(());
                    }
                    m.toggle_device_mute("", aether_types::AudioFlow::Capture).map(drop)
                });
            }
            cmd => {
                self.v5_lane.send(move |v, s| run_control(v, s, cmd));
            }
        }
    }

    /// Re-reads the current player on the v5 lane; a change wakes the UI with `WM_APP_NET`.
    pub fn refresh_media(&self) {
        self.v5_lane.send(|_, s| {
            refresh_control(s, |cc| cc.now_playing = aether_audio::smtc::now_playing());
            None
        });
    }

    /// Latest foreground app identity.
    pub fn foreground_app(&self) -> Option<Arc<ForegroundApp>> {
        self.foreground.lock().clone()
    }

    pub fn game_focus(&self) -> u8 {
        self.game_focus.load(Ordering::Acquire)
    }

    /// Wakes `aether-slow` now instead of at its next deadline.
    pub fn kick_slow(&self) {
        self.slow_kick.store(true, Ordering::Release);
        // Taking the stop lock orders the flag with a waiter about to enter `wait_until`.
        drop(self.stop.lock());
        self.wake.notify_all();
    }

    /// `WM_DISPLAYCHANGE`: the cached refresh rate is re-read on the next slow tick.
    pub fn display_changed(&self) {
        self.refresh_hz.store(0, Ordering::Release);
        self.kick_slow();
    }

    /// After a helper install / RTSS apply: re-read the helper state and the RTSS profiles.
    pub fn helper_changed(&self) {
        self.helper_stale.store(true, Ordering::Release);
        self.kick_slow();
    }

    /// Opens reverse image search for a saved file off the UI thread without touching the clipboard.
    pub fn search_image_file(&self, path: String) {
        let engine = self.config.lock().lens_search_engine.clone();
        self.run_quiet(move || aether_lens::open_image_search_file(std::path::Path::new(&path), &engine));
    }

    /// Runs `job` on its own STA thread. For `ShellExecute`, which may sit on a UAC prompt.
    pub fn run_shell(self: &Arc<Self>, job: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let job: Job = Box::new(job);
        spawn("aether-shellexec", self, move |s| {
            let _com = Com::new(COINIT_APARTMENTTHREADED);
            let result = job();
            s.finish(Outcome { result, loud: false });
        });
    }

    /// Performs a launcher action off the UI thread; answers with [`WM_APP_LAUNCHED`].
    pub fn launch(self: &Arc<Self>, action: LauncherAction) {
        let cfg = self.config.lock().clone();
        spawn("aether-launch", self, move |s| {
            let _com = Com::new(COINIT_APARTMENTTHREADED);
            let mut updated_catalog = None;
            let result = execute_host_launcher_action(&s, &action).unwrap_or_else(|| {
                match s.engine.lock().as_mut() {
                    Some(e) => {
                        let r = e.execute_with_config(&action, &cfg);
                        if r.is_ok()
                            && matches!(
                                action,
                                LauncherAction::LaunchApp { .. }
                                    | LauncherAction::LaunchAppAdmin { .. }
                                    | LauncherAction::LaunchGame(_)
                            )
                        {
                            updated_catalog = Some(e.catalog());
                        }
                        r
                    }
                    None => Err("App index is busy, try again".into()),
                }
            });
            if let Some(cat) = updated_catalog {
                s.publish_catalog(cat);
                s.post(WM_APP_ENGINE);
            }
            // The new window is the confirmation. Keep errors and launcher fallback notices.
            let result = result.map(|message| match action {
                LauncherAction::LaunchApp { .. } | LauncherAction::LaunchGame(_)
                    if !message.contains("opened its launcher") => String::new(),
                _ => message,
            });
            *s.launched.lock() = Some(result);
            s.post(WM_APP_LAUNCHED);
        });
    }

    /// Records app usage (from Dock, shell actions, or throttled foreground switches) on the jobs
    /// lane and republishes the catalog so Most Used Apps reflects real usage across the shell.
    pub fn record_app_use(&self, ident: String, weight: u32) {
        if ident.trim().is_empty() || weight == 0 {
            return;
        }
        self.jobs.send(move |_, s| {
            let cat = {
                let mut g = s.engine.lock();
                g.as_mut().and_then(|e| e.record_use(&ident, weight).then(|| e.catalog()))
            };
            if let Some(cat) = cat {
                s.publish_catalog(cat);
                s.post(WM_APP_ENGINE);
            }
            None
        });
    }

    /// Native file index status (Settings UI & diagnostics).
    pub fn file_index_status(&self) -> Option<aether_files::FileIndexStatus> {
        self.file_index.get().map(aether_files::FileIndexHandle::status)
    }

    /// Triggers a background rebuild of the native file index.
    pub fn request_file_reindex(&self) {
        if let Some(idx) = self.file_index.get() {
            idx.request_rescan();
        }
    }

    /// Queries the native file index snapshot (cloned lock-free before acquiring `engine`).
    fn search_with_native_files(&self, query: &str, cfg: &Config) -> Option<(Vec<LauncherItem>, Option<LauncherAnswer>)> {
        ensure_engine(self);
        // Live base + watcher overlay; before the first base exists the handle answers from a
        // bounded direct scan of the user folders, so files are never just missing.
        let index = self.file_index.get();
        let find = |q: &str, max: u32| -> Vec<aether_types::EverythingResult> {
            index.map(|i| i.query(q, max as usize).into_iter().map(Into::into).collect()).unwrap_or_default()
        };
        let files: Option<aether_launcher::FileQuery> = index.is_some().then_some(&find as aether_launcher::FileQuery);
        self.engine.lock().as_ref().map(|e| {
            if query.trim().is_empty() {
                (e.top_apps(32), None)
            } else {
                e.search_full_with_files(query, cfg, files)
            }
        })
    }

    /// Queues a launcher query; answers with [`WM_APP_SEARCH`]. Returns its generation.
    ///
    /// Currency and translation answers are completed later on the web lane and re-published
    /// as a `patch` of the same generation.
    pub fn search(&self, query: String) -> u64 {
        let generation = self.search_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let first_kick = !self.launcher_used.swap(true, Ordering::AcqRel);
        if first_kick && self.game_state.lock().discovered.is_empty() {
            self.kick_slow();
        }
        let cfg = self.config.lock().clone();
        self.search_lane.send(move |_, s| {
            if s.search_generation.load(Ordering::Acquire) != generation {
                return None;
            }
            let web = &cfg.launcher_web;
            let fx_query = web.fx_enabled && fx::parse_query(query.trim()).is_some();
            if fx_query {
                s.load_fx_cache_once();
            }
            let found = s.search_with_native_files(&query, &cfg);
            let (items, answer) = match found {
                Some((mut items, answer)) => {
                    blend_connected(s, &query, &mut items);
                    (Some(items), answer)
                }
                None => (None, None),
            };
            if let Some(items) = &items {
                *s.last_items.lock() = (generation, items.clone(), answer.clone());
            }
            let pending_tr = answer
                .as_ref()
                .is_some_and(|a| a.kind == aether_types::AnswerKind::Translation && a.pending);
            *s.search_results.lock() = Some(SearchResults { generation, items, answer, patch: false });
            s.post(WM_APP_SEARCH);
            if fx_query {
                s.refresh_fx(generation, &query, &cfg);
            }
            if web.translate_enabled && pending_tr {
                if let Some(req) = translate::parse(&query, &web.translate_default_target) {
                    s.translate(generation, req);
                }
            }
            None
        });
        generation
    }

    /// Swaps the engine's baseline rates for the disk cache on the first FX query (no network).
    fn load_fx_cache_once(&self) {
        if self.fx_loaded.swap(true, Ordering::AcqRel) {
            return;
        }
        let cached = FxTable::load_cached_or_baseline();
        if let Some(e) = self.engine.lock().as_mut() {
            if e.fx().is_baseline() && !cached.is_baseline() {
                e.set_fx(cached);
            }
        }
    }

    /// Single-flight background rate refresh when the table is older than 6 h; re-runs the
    /// query afterwards if it is still the newest.
    fn refresh_fx(&self, generation: u64, query: &str, cfg: &Arc<Config>) {
        let now = chrono::Utc::now().timestamp();
        let due = self.engine.lock().as_ref().is_some_and(|e| e.fx().needs_refresh(now));
        if !due || now - self.fx_attempt_unix.load(Ordering::Acquire) < FX_RETRY_SECS {
            return;
        }
        if self.fx_refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        self.fx_attempt_unix.store(now, Ordering::Release);
        let (query, cfg) = (query.to_string(), cfg.clone());
        self.web_lane.send(move |_, s| {
            let fetched = fetch_fx(|url| aether_ai::http::get(url, &[]));
            s.fx_refreshing.store(false, Ordering::Release);
            if let Ok(table) = fetched {
                let _ = table.save_cache();
                if let Some(e) = s.engine.lock().as_mut() {
                    e.set_fx(table);
                }
                s.rerun_search(generation, &query, &cfg);
            }
            None
        });
    }

    /// Re-evaluates `query` and publishes it as a patch while `generation` is still current.
    fn rerun_search(&self, generation: u64, query: &str, cfg: &Config) {
        if self.search_generation.load(Ordering::Acquire) != generation {
            return;
        }
        let Some((mut items, answer)) = self.search_with_native_files(query, cfg) else {
            return;
        };
        blend_connected(self, query, &mut items);
        {
            let mut last = self.last_items.lock();
            if last.0 != generation {
                return;
            }
            *last = (generation, items.clone(), answer.clone());
        }
        self.publish_patch(generation, items, answer);
    }

    /// Debounced (220 ms) Google `gtx` lookup that replaces the pending translation row.
    fn translate(&self, generation: u64, req: TranslateRequest) {
        self.web_lane.send(move |cache, s| {
            let current = || s.search_generation.load(Ordering::Acquire) == generation;
            if !current() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(translate::DEBOUNCE_MS));
            if !current() {
                return None;
            }
            let result = translate::lookup_or_fetch(&mut cache.tr_lru, &req, |url| aether_ai::http::get(url, &[]));
            if !current() {
                return None;
            }
            let (items, answer) = {
                let mut last = s.last_items.lock();
                if last.0 != generation {
                    return None;
                }
                let (_, items, answer) = &mut *last;
                apply_translation(items, answer, &req, result.as_ref().ok());
                (items.clone(), answer.clone())
            };
            s.publish_patch(generation, items, answer);
            None
        });
    }

    /// Writes a web patch unless a newer query took over; a still-unread first result of the same
    /// generation stays a full (non-patch) update.
    fn publish_patch(&self, generation: u64, items: Vec<LauncherItem>, answer: Option<LauncherAnswer>) {
        {
            let mut slot = self.search_results.lock();
            if self.search_generation.load(Ordering::Acquire) != generation {
                return;
            }
            let patch = match slot.as_ref() {
                None => true,
                Some(r) if r.generation == generation => r.patch,
                Some(_) => false,
            };
            *slot = Some(SearchResults { generation, items: Some(items), answer, patch });
        }
        self.post(WM_APP_SEARCH);
    }

    /// Marks config dirty in `ConfigStore` (debounced atomic `ReplaceFileW` flush).
    pub fn save_config(&self) {
        let cfg = self.config.lock().clone();
        self.config_store.lock().update(|c| *c = (*cfg).clone());
    }

    /// Immediately flushes pending config edits synchronously (used before external edit / exit).
    pub fn flush_config_now(&self, force: bool) {
        // Quiet: a conflict keeps the store dirty, and must not re-arm the deadline by itself.
        let status = self.config_store.quiet().flush(force);
        match status {
            Ok(FlushStatus::ConflictExternalEdit) => {
                self.finish(Outcome {
                    result: Err("config.v3.toml modified externally; reload or force save".into()),
                    loud: true,
                });
            }
            Err(e) => {
                self.finish(Outcome {
                    result: Err(format!("Could not save config: {e}")),
                    loud: true,
                });
            }
            Ok(FlushStatus::Written) => diag::bump(Counter::ConfigFlushes),
            _ => {}
        }
    }

    /// Event-driven wakeup from `WM_CLIPBOARDUPDATE` onto the dedicated clipboard lane.
    pub fn wake_clipboard(self: &Arc<Self>) {
        self.clip_lane.send(|_, s| {
            let raw = s.bar_hwnd.load(Ordering::Acquire);
            let owner = (raw != 0).then_some(HWND(raw as *mut _));
            let (budget, max_items) = {
                let cfg = s.config.lock();
                (cfg.media.clipboard_max_ram_mb.max(4) * 1024 * 1024, cfg.media.clipboard_max_items)
            };
            let limits = |e: &mut LauncherEngine| {
                e.clipboard_mut().set_image_budget(budget);
                e.clipboard_mut().set_max_entries(max_items);
            };
            match crate::clipboard_watch::read_clipboard_once(owner) {
                crate::clipboard_watch::ClipboardReadResult::Text { text, meta } => {
                    let updated = s
                        .engine
                        .lock()
                        .as_mut()
                        .and_then(|e| {
                            limits(e);
                            e.push_clipboard_checked(text, &meta)
                                .then(|| e.clipboard().rich_entries().to_vec())
                        });
                    if let Some(entries) = updated {
                        *s.clipboard.lock() = Arc::new(entries);
                        s.post(WM_APP_CLIPBOARD);
                        s.post(WM_APP_ENGINE);
                    }
                }
                crate::clipboard_watch::ClipboardReadResult::Files { files, meta } => {
                    let source = meta
                        .owner_exe
                        .as_deref()
                        .and_then(|p| p.rsplit(['\\', '/']).next())
                        .unwrap_or("")
                        .to_string();
                    let updated = s
                        .engine
                        .lock()
                        .as_mut()
                        .and_then(|e| {
                            limits(e);
                            e.clipboard_mut()
                                .record_files(files, &source, &meta)
                                .then(|| e.clipboard().rich_entries().to_vec())
                        });
                    if let Some(entries) = updated {
                        *s.clipboard.lock() = Arc::new(entries);
                        s.post(WM_APP_CLIPBOARD);
                        s.post(WM_APP_ENGINE);
                    }
                }
                crate::clipboard_watch::ClipboardReadResult::Cleared => {
                    let updated = s
                        .engine
                        .lock()
                        .as_mut()
                        .and_then(|e| e.on_clipboard_cleared().then(|| e.clipboard().rich_entries().to_vec()));
                    if let Some(entries) = updated {
                        *s.clipboard.lock() = Arc::new(entries);
                        s.post(WM_APP_CLIPBOARD);
                        s.post(WM_APP_ENGINE);
                    }
                }
                // Bitmaps (screenshot tools, browsers) were copied out inside the same session and
                // recorded by `clipboard_watch::forward_image` already.
                crate::clipboard_watch::ClipboardReadResult::IgnoredOrEmpty
                | crate::clipboard_watch::ClipboardReadResult::Busy => {}
            }
            None
        });
    }

    pub fn hub_is(&self, tab: HubTab) -> bool {
        self.open_hub.load(Ordering::Acquire) == hub_code(Some(tab))
    }

    /// Publishes the visible hub tab and wakes the lane that feeds it.
    pub fn set_open_hub(&self, tab: Option<HubTab>) {
        self.open_hub.store(hub_code(tab), Ordering::Release);
        match tab {
            Some(HubTab::Audio) => {
                self.audio_lane.send(|_, _| None);
            }
            Some(HubTab::Gaming) => self.kick_slow(),
            Some(HubTab::Network) => self.rescan_network(),
            Some(HubTab::Files) => {
                self.files_lane.send(|_, _| None);
            }
            // Full-rate metrics (and the process list) start now, not at the idle deadline.
            Some(HubTab::Metrics | HubTab::Productivity) => self.kick_fast(),
            _ => {}
        }
    }

    pub fn rescan_network(&self) {
        self.net_lane.send(|n, _| {
            (n.vpn_at, n.devices_at) = (Instant::now(), Instant::now());
            None
        });
    }

    /// Forces an AI usage refresh on its lane.
    pub fn refresh_ai(&self) {
        self.ai_busy.store(true, Ordering::Release);
        self.post(WM_APP_AI);
        self.ai_lane.run(false, |c, s| {
            c.request_refresh();
            collect_ai(c, s);
            Ok("AI usage refreshed".into())
        });
    }

    /// Requests a volume; superseded requests are dropped before they reach Core Audio.
    pub fn set_volume(&self, target: VolTarget, pct: u8) {
        {
            let mut p = self.pending_volumes.lock();
            match p.iter_mut().find(|(t, _)| *t == target) {
                Some(slot) => slot.1 = pct,
                None => p.push((target, pct)),
            }
        }
        self.audio_lane.quiet(|mixer, s| {
            let pending = std::mem::take(&mut *s.pending_volumes.lock());
            pending.into_iter().try_for_each(|(target, pct)| match target {
                VolTarget::Device { id, flow } => mixer.set_device_volume(&id, flow, pct),
                VolTarget::Session(id) => mixer.set_session_volume(&id, pct),
            })
        });
    }

    pub fn shutdown(&self) {
        *self.stop.lock() = true;
        if let Some(idx) = self.file_index.get() {
            idx.shutdown();
        }
        self.flush_config_now(false);
        self.v5_lane.close();
        self.clip_lane.close();
        self.audio_lane.close();
        self.ai_lane.close();
        self.net_lane.close();
        self.files_lane.close();
        self.search_lane.close();
        self.web_lane.close();
        self.jobs.close();
        self.wake.notify_all();
    }

    /// Like [`Self::sleep_until`], but [`Self::kick_slow`] ends the wait early.
    fn wait_slow(&self, deadline: Instant) -> bool {
        let mut stop = self.stop.lock();
        while !*stop && !self.slow_kick.swap(false, Ordering::AcqRel) {
            if self.wake.wait_until(&mut stop, deadline).timed_out() {
                break;
            }
        }
        !*stop
    }

    /// Like [`Self::sleep_until`], but [`Self::kick_fast`] ends the wait early.
    fn wait_fast(&self, deadline: Instant) -> bool {
        let mut stop = self.stop.lock();
        while !*stop && !self.fast_kick.swap(false, Ordering::AcqRel) {
            if self.wake.wait_until(&mut stop, deadline).timed_out() {
                break;
            }
        }
        !*stop
    }

    /// Sleeps until `deadline`; returns `false` when shutting down.
    #[cfg(test)]
    fn sleep_until(&self, deadline: Instant) -> bool {
        let mut stop = self.stop.lock();
        while !*stop {
            if self.wake.wait_until(&mut stop, deadline).timed_out() {
                break;
            }
        }
        !*stop
    }
}

fn hub_code(tab: Option<HubTab>) -> u8 {
    tab.and_then(|t| HubTab::ALL.iter().position(|x| *x == t)).map_or(0, |i| i as u8 + 1)
}

/// Stores `value` and reports whether it differs from what was published before.
fn publish<T: PartialEq>(slot: &Mutex<Arc<T>>, value: T) -> bool {
    let mut g = slot.lock();
    let changed = **g != value;
    if changed {
        *g = Arc::new(value);
    }
    changed
}

/// VPN and audio-output rows for the launcher; the engine itself has no live device data.
fn connected_items(query: &str, vpn: &VpnSnapshot, mixer: &AudioMixerSnapshot) -> Vec<LauncherItem> {
    let query = query.trim();
    if query.len() < 2 || query.starts_with(['>', '/']) {
        return Vec::new();
    }
    let vpns = vpn.entries.iter().filter_map(|v| {
        let verb = if v.connected { "Disconnect" } else { "Connect" };
        Some(LauncherItem {
            title: v.name.clone(),
            subtitle: format!("{verb} VPN  ·  {}", v.status_text),
            category: LauncherCategory::Vpn,
            score: score_match(query, &v.name).filter(|s| *s >= 100)?,
            action: LauncherAction::VpnToggle(v.id.clone()),
        })
    });
    let outputs = mixer.outputs.iter().filter(|d| !d.is_default).filter_map(|d| {
        Some(LauncherItem {
            title: d.name.clone(),
            subtitle: "Switch audio output".into(),
            category: LauncherCategory::AudioDevice,
            score: score_match(query, &d.name).filter(|s| *s >= 100)?,
            action: LauncherAction::SwitchAudioOutput(d.id.clone()),
        })
    });
    vpns.chain(outputs).collect()
}

/// Adds VPN/audio rows; the stable sort keeps the `i32::MAX` answer row first.
fn blend_connected(s: &Shared, query: &str, items: &mut Vec<LauncherItem>) {
    let extra = connected_items(query, &s.vpn.lock(), &s.mixer.lock());
    if !extra.is_empty() {
        items.extend(extra);
        items.sort_by_key(|i| std::cmp::Reverse(i.score));
        items.truncate(aether_launcher::MAX_RESULTS);
    }
}

/// First valid table from [`fx::SOURCES`], in order.
fn fetch_fx(mut get: impl FnMut(&str) -> Result<Vec<u8>, String>) -> Result<FxTable, String> {
    let mut last = String::from("No FX source");
    for url in fx::SOURCES {
        match get(url).and_then(|body| FxTable::parse_response(url, &body)) {
            Ok(table) => return Ok(table),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Swaps the pending translation row for the result (or drops it on failure, leaving the
/// "Open in Google Translate" row) and updates the answer card to match.
fn apply_translation(
    items: &mut Vec<LauncherItem>,
    answer: &mut Option<LauncherAnswer>,
    req: &TranslateRequest,
    result: Option<&translate::Translation>,
) {
    let pending = translate::pending_item(req);
    let pos = items.iter().position(|i| *i == pending);
    match result {
        Some(t) => {
            if let Some(i) = pos {
                items[i] = translate::done_item(req, t);
            }
            *answer = Some(translate::answer(req, Some(t)));
        }
        None => {
            if let Some(i) = pos {
                items.remove(i);
            }
            *answer = None;
        }
    }
}

#[cfg(test)]
fn image_clip_payload(png: &[u8]) -> Option<crate::ole_drag::ClipPayload> {
    if png.is_empty() {
        return None;
    }
    let dibv5 = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()
        .map(|img| img.to_rgba8())
        .and_then(|rgba| crate::ole_drag::build_dibv5(rgba.width(), rgba.height(), rgba.as_raw()));
    Some(crate::ole_drag::ClipPayload { paths: Vec::new(), dibv5, png: Some(png.to_vec()), self_tag: true })
}

struct Com(bool);

impl Com {
    fn new(model: COINIT) -> Self {
        // SAFETY: per-thread COM init, balanced in Drop.
        Self(unsafe { CoInitializeEx(None, model) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful init above.
            unsafe { CoUninitialize() };
        }
    }
}

/// Lazily constructs `LauncherEngine` on first search / Launcher open instead of at boot.
fn ensure_engine(s: &Shared) {
    if s.engine.lock().is_some() {
        return;
    }
    let mut engine = LauncherEngine::new();
    let games = s.game_state.lock().discovered.clone();
    if !games.is_empty() {
        engine.set_games(games);
    }
    let cat = engine.catalog();
    {
        let mut g = s.engine.lock();
        if g.is_none() {
            *g = Some(engine);
        }
    }
    s.publish_catalog(cat);
    s.post(WM_APP_ENGINE);
}

/// Starts minimal core background threads; all optional lanes are lazy and auto-exit when idle.
pub fn start(shared: &Arc<Shared>) {
    let _ = LIVE.set(shared.clone());
    let cfg = shared.config.lock().clone();
    let index_opts = aether_files::IndexOptions::from_config(&cfg);
    let _ = shared.file_index.set(aether_files::init_global_index_with(index_opts).clone());
    spawn("aether-fast", shared, fast_loop);
    spawn("aether-slow", shared, slow_loop);
    // All lanes below are lazy (0 threads at boot) and auto-exit after LANE_IDLE_EXIT when idle.
    configure_lane("aether-jobs", shared, &shared.jobs, |_| (), |_, _| None);
    configure_lane("aether-clip", shared, &shared.clip_lane, |_| (), |_, _| None);
    configure_lane("aether-search", shared, &shared.search_lane, |_| (), |_, _| None);
    configure_lane("aether-web", shared, &shared.web_lane, |_| WebCache::default(), |_, _| None);
    configure_lane("aether-audio", shared, &shared.audio_lane, |_| AudioMixer::new(), audio_tick);
    configure_lane("aether-ai", shared, &shared.ai_lane, |_| AiUsageCollector::new(), |c, s| {
        let cfg = s.config.lock().clone();
        if cfg.ai_accounts.is_empty() {
            return None;
        }
        collect_ai(c, s);
        Some(AI_EVERY)
    });
    configure_lane("aether-net", shared, &shared.net_lane, new_net, net_tick);
    configure_lane("aether-files", shared, &shared.files_lane, |_| (), files_tick);
    configure_lane("aether-v5", shared, &shared.v5_lane, new_v5, v5_tick);
    // Kick only lanes whose features are actually configured/visible on the bar.
    if !cfg.ai_accounts.is_empty() {
        shared.ai_lane.ensure_running(None);
    }
    if cfg.desktop.replace_osd || bar_needs_v5(&cfg) {
        shared.v5_lane.ensure_running(None);
    }
    start_foreground_watch(shared);
}

fn bar_needs_v5(cfg: &Config) -> bool {
    use BarModuleId::{Network, StatusCluster};
    cfg.bar_layout.modules.iter().any(|m| m.visible && matches!(m.id, Network | StatusCluster))
}

fn bar_needs_shot_scan(cfg: &Config) -> bool {
    cfg.bar_layout.modules.iter().any(|m| m.visible && m.id == BarModuleId::Captures)
}

/// Rescans installed apps without blocking the UI.
pub fn refresh_apps(shared: &Arc<Shared>) {
    shared.jobs.send(|_, s| {
        ensure_engine(s);
        let cat = {
            let mut g = s.engine.lock();
            if let Some(e) = g.as_mut() {
                e.refresh_apps();
                Some(e.catalog())
            } else {
                None
            }
        };
        if let Some(cat) = cat {
            s.publish_catalog(cat);
        }
        s.post(WM_APP_ENGINE);
        None
    });
}

fn spawn(name: &str, shared: &Arc<Shared>, f: impl FnOnce(Arc<Shared>) + Send + 'static) {
    let s = shared.clone();
    // A failed spawn only loses that worker; the UI keeps working.
    let _ = std::thread::Builder::new().name(name.into()).stack_size(512 * 1024).spawn(move || f(s));
}

fn configure_lane<T: Send + 'static>(
    name: &'static str,
    shared: &Arc<Shared>,
    lane: &Lane<T>,
    init: impl FnOnce(&Arc<Shared>) -> T + Send + 'static,
    tick: impl FnMut(&mut T, &Arc<Shared>) -> Option<Duration> + Send + 'static,
) {
    lane.configure(name, shared, init, tick);
}

#[cfg(test)]
/// Configures and immediately starts `lane` on its own thread (auto-exits after idle).
fn start_lane<T: Send + 'static>(
    name: &'static str,
    shared: &Arc<Shared>,
    lane: &Lane<T>,
    init: impl FnOnce(&Arc<Shared>) -> T + Send + 'static,
    tick: impl FnMut(&mut T, &Arc<Shared>) -> Option<Duration> + Send + 'static,
) {
    lane.configure(name, shared, init, tick);
    lane.ensure_running(None);
}

fn advance(next: &mut Instant, every: Duration) {
    // Re-anchor on now so a stall (sleep/resume) never causes a burst of catch-up work.
    *next = Instant::now() + every;
}

// ---- Lane ticks ----------------------------------------------------------------------------

/// Mixer equality ignoring the live meters, which the UI samples on its own timer.
fn without_peaks(m: &AudioMixerSnapshot) -> AudioMixerSnapshot {
    let mut m = m.clone();
    m.outputs.iter_mut().chain(&mut m.inputs).for_each(|d| d.peak = 0.0);
    m.sessions.iter_mut().for_each(|s| s.peak = 0.0);
    m
}

fn audio_tick(mixer: &mut AudioMixer, s: &Arc<Shared>) -> Option<Duration> {
    let sound = s.sound_is_open();
    let visible = s.hub_is(HubTab::Audio) || sound;
    // The Control Center's Sound group shows devices and per-app volumes, without meters.
    let cc = s.cc_is_open();
    let mut changed = false;
    let mut peaks_moved = false;
    let summary = if visible || cc {
        let snap = mixer.snapshot();
        let summary = snap.default_output.clone();
        let mut slot = s.mixer.lock();
        changed = without_peaks(&slot) != without_peaks(&snap);
        if sound {
            peaks_moved = *slot.as_ref() != snap;
        }
        *slot = Arc::new(snap);
        summary
    } else {
        get_audio()
    };
    {
        let mut snap = s.snapshot.lock();
        let a = &snap.audio;
        if (a.volume_pct, a.muted) != (summary.volume_pct, summary.muted)
            || (a.device_name != summary.device_name && !summary.device_name.is_empty())
        {
            Arc::make_mut(&mut *snap).audio = summary;
            changed = true;
        }
    }
    if changed {
        s.post(WM_APP_AUDIO);
        if cc {
            s.notify_cc();
        }
    }
    if sound && (changed || peaks_moved) {
        s.notify_pop(POP_DATA_SOUND);
    }
    if visible {
        Some(METER_EVERY)
    } else {
        cc.then_some(CC_AUDIO_EVERY)
    }
}

/// Never infer a game's identity from its display name or a placement hint. Shared
/// launchers and shortcuts with their own arguments keep their Windows behavior.
fn game_target<'a>(
    games: &'a [DiscoveredGame], cfg: &aether_types::GamingConfig, target: &str,
) -> Option<&'a DiscoveredGame> {
    let t = target.trim().trim_matches('"');
    if t.is_empty() {
        return None;
    }
    if let Some(game) = games.iter().find(|g| {
        g.id.eq_ignore_ascii_case(t) || g.exe_path.eq_ignore_ascii_case(t) || g.launch_uri.eq_ignore_ascii_case(t)
    }) {
        return Some(game);
    }
    only_game_of(games, t).filter(|g| g.starts_direct(cfg) && g.elevation(cfg) == aether_types::GameElevation::Task)
}

/// `exe` is the launcher of `g`.
fn is_launcher_of(g: &DiscoveredGame, exe: &str) -> bool {
    if g.launcher_exe.is_empty() {
        return false;
    }
    if g.launcher_exe.eq_ignore_ascii_case(exe) {
        return true;
    }
    // Perfect World installs the same launcher in the root (Start menu)
    // and region directory (desktop). Only match these two exact paths.
    if g.launcher != aether_types::GameLauncherKind::PerfectWorld {
        return false;
    }
    let Some(file) = std::path::Path::new(&g.launcher_exe).file_name() else { return false };
    [&g.install_dir, &g.working_dir].iter().any(|dir| {
        !dir.is_empty() && std::path::Path::new(dir).join(file).to_string_lossy().eq_ignore_ascii_case(exe)
    })
}

/// The game started by launcher `exe`, unless that launcher serves several games.
fn only_game_of<'a>(games: &'a [DiscoveredGame], exe: &str) -> Option<&'a DiscoveredGame> {
    let mut of = games.iter().filter(|g| is_launcher_of(g, exe));
    of.next().filter(|_| of.next().is_none())
}

/// Game behind a Dock tile or app row that stands for program `exe`: the game itself, a program
/// in its folder, or its launcher when `launcher` is set (a pin, not an open launcher window).
fn game_of<'a>(games: &'a [DiscoveredGame], exe: &str, launcher: bool) -> Option<&'a DiscoveredGame> {
    let exe = exe.trim().trim_matches('"');
    if exe.is_empty() {
        return None;
    }
    if let Some(g) = games.iter().find(|g| g.exe_path.eq_ignore_ascii_case(exe)) {
        return Some(g);
    }
    let low = exe.to_ascii_lowercase();
    if low.rsplit('\\').next().is_some_and(|f| f.contains("launcher")) {
        return only_game_of(games, exe).filter(|_| launcher);
    }
    games.iter().find(|g| {
        let dir = g.install_dir.trim_end_matches('\\').to_ascii_lowercase();
        !dir.is_empty() && low.strip_prefix(&dir).is_some_and(|rest| rest.starts_with('\\'))
    })
}

/// Menu rows for the game behind an app row or Dock tile, empty for other apps: `opened` is the
/// path a click starts (a shortcut is looked into), `windows` the programs of its open windows.
/// Only looks at games already found.
pub(crate) fn game_choices(s: &Shared, opened: Option<&str>, windows: &[&str]) -> Vec<(String, LauncherAction)> {
    let games = s.game_state.lock().clone();
    if games.discovered.is_empty() {
        return Vec::new();
    }
    let path = opened.unwrap_or_default().trim().trim_matches('"');
    let (program, args) = if path.to_ascii_lowercase().ends_with(".lnk") {
        aether_launcher::indexer::resolve_lnk(std::path::Path::new(path)).unwrap_or_default()
    } else {
        (path.to_string(), None)
    };
    let gaming = s.config.lock().gaming.clone();
    choices_for(&games.discovered, &gaming, (&program, args.as_deref().unwrap_or_default()), windows)
}

fn choices_for(
    games: &[DiscoveredGame], cfg: &aether_types::GamingConfig, (program, args): (&str, &str), windows: &[&str],
) -> Vec<(String, LauncherAction)> {
    // A shared launcher is told its game: `--game=hk4e_global`.
    let named = || {
        let biz = args.split_whitespace().find_map(|a| a.strip_prefix("--game="))?;
        games.iter().find(|g| is_launcher_of(g, program) && g.id.strip_prefix("hoyoplay:") == Some(biz))
    };
    let game = windows.iter().find_map(|w| game_of(games, w, false)).or_else(named).or_else(|| game_of(games, program, true));
    let Some(g) = game else { return Vec::new() };
    // A click that already opens the launcher only lacks the direct start, unless the click is
    // redirected to the approved game (see `game_target`).
    let redirected = args.trim().is_empty() && game_target(games, cfg, program).is_some();
    if is_launcher_of(g, program) && g.starts_direct(cfg) && !redirected {
        return vec![aether_launcher::direct_choice(g)];
    }
    aether_launcher::game_choices(g, cfg)
}

/// [`game_choices`] of the game a [`LauncherAction::LaunchGame`] target stands for.
pub(crate) fn game_choices_of_target(s: &Arc<Shared>, target: &str) -> Vec<(String, LauncherAction)> {
    let game = find_discovered_game(s, target);
    game.map(|g| aether_launcher::game_choices(&g, &s.config.lock().gaming)).unwrap_or_default()
}

/// Performs a [`aether_launcher::GameCommand`]; `None` when `cmd` is something else. Not for the
/// UI thread. An opened window is its own confirmation, so only notices carry text.
pub(crate) fn run_game_command(s: &Arc<Shared>, cmd: &str) -> Option<Result<String, String>> {
    use aether_launcher::GameCommand as G;
    let (cmd, id, _) = G::parse(cmd)?;
    let Some(g) = find_discovered_game(s, id) else {
        return Some(Err("That game is no longer installed".into()));
    };
    let set_default = |direct: bool| {
        crate::app::edit_config(|c| {
            c.gaming.direct_launch_overrides.insert(g.id.clone(), direct);
        });
    };
    Some(match cmd {
        G::Launcher => aether_games::open_launcher(&g).map(|()| {
            s.record_app_use(g.name.clone(), 2);
            String::new()
        }),
        G::Direct => {
            let plan = aether_games::plan_direct(&g, &s.config.lock().gaming);
            aether_games::execute(&plan).map(|m| {
                s.record_app_use(g.name.clone(), 2);
                if m.contains("opened its launcher") { m } else { String::new() }
            })
        }
        G::AlwaysLauncher => {
            set_default(false);
            Ok(match g.launcher_route() {
                Some(aether_types::GameLauncher::Program(_)) => format!("{} now opens its launcher", g.name),
                _ => format!("{} now starts with {}", g.name, g.launcher.label()),
            })
        }
        G::AlwaysDirect => {
            set_default(true);
            Ok(format!("{} now starts without its launcher", g.name))
        }
    })
}

fn find_discovered_game(s: &Arc<Shared>, target: &str) -> Option<DiscoveredGame> {
    let games = s.game_state.lock().clone();
    let cfg = s.config.lock().clone();
    game_target(&games.discovered, &cfg.gaming, target).cloned()
}

/// Called off the UI thread by the Dock, layout runner and application search.
/// Only redirect ordinary application shortcuts to previously approved game tasks, and the
/// executable of a game the user wants opened through its launcher.
pub(crate) fn approved_game_plan(s: &Arc<Shared>, path: &str) -> Option<aether_games::LaunchPlan> {
    let cfg = s.config.lock().clone();
    let by_launcher = |g: &DiscoveredGame| cfg.gaming.direct_launch_overrides.get(&g.id) == Some(&false);
    if cfg.gaming.elevated_game_tasks.is_empty() && cfg.gaming.direct_launch_overrides.values().all(|direct| *direct) {
        return None;
    }
    let path = path.trim().trim_matches('"');
    let resolved;
    let target = if path.to_ascii_lowercase().ends_with(".lnk") {
        let (exe, args) = aether_launcher::indexer::resolve_lnk(std::path::Path::new(path))?;
        if args.is_some_and(|a| !a.trim().is_empty()) {
            return None;
        }
        resolved = exe;
        resolved.as_str()
    } else {
        path
    };
    let games = s.game_state.lock().clone();
    // A pin can be clicked before Spotlight has ever been opened. Discovery
    // normally runs on first search, so hydrate on this worker for cold starts.
    let cold;
    let library = if games.discovered.is_empty() {
        // Avoid scanning the game library for unrelated apps during a game.
        let dir = std::path::Path::new(target).parent()?;
        if !dir.is_absolute() || !cfg.gaming.elevated_game_tasks.iter().any(|task| {
            std::path::Path::new(&task.exe_path).ancestors()
                .any(|p| p.to_string_lossy().eq_ignore_ascii_case(&dir.to_string_lossy()))
        }) {
            return None;
        }
        cold = aether_games::discover_games(&cfg.gaming);
        &cold
    } else {
        &games.discovered
    };
    let game = game_target(library, &cfg.gaming, target)?;
    let plan = aether_games::plan_launch(game, &cfg.gaming);
    (plan.task.is_some() || by_launcher(game)).then_some(plan)
}

/// Starts `g` through its launch plan: the game process itself (never its developer launcher,
/// unless the game can't start, which the returned status line says).
fn launch_game_direct(s: &Arc<Shared>, g: &DiscoveredGame) -> Result<String, String> {
    let plan = aether_games::plan_launch(g, &s.config.lock().gaming);
    let res = aether_games::execute(&plan);
    if res.is_ok() {
        s.record_app_use(g.name.clone(), 2);
    }
    res
}

fn execute_host_launcher_action(s: &Arc<Shared>, action: &LauncherAction) -> Option<Result<String, String>> {
    use aether_system as sys;
    match action {
        LauncherAction::AdjustMouseScroll(lines) => Some(
            sys::set_wheel_scroll_lines(*lines).map(|_| {
                if *lines == u32::MAX {
                    "Mouse scroll: one screen (Page)".into()
                } else {
                    format!("Mouse scroll: {lines} lines")
                }
            }),
        ),
        LauncherAction::AdjustMouseSpeed(speed) => {
            Some(sys::set_mouse_speed(*speed).map(|_| format!("Mouse speed: {speed}/20")))
        }
        LauncherAction::ToggleEnhancePointerPrecision => Some((|| {
            let next = !sys::get_enhance_pointer_precision();
            sys::set_enhance_pointer_precision(next)?;
            Ok(format!("Enhance pointer precision: {}", if next { "ON" } else { "OFF" }))
        })()),
        LauncherAction::ToggleWindowsTheme => Some((|| {
            let dark = !sys::is_windows_dark_mode();
            sys::set_windows_dark_mode(dark)?;
            Ok(format!("Windows theme: {}", if dark { "Dark" } else { "Light" }))
        })()),
        LauncherAction::SetDisplayRefresh { device, hz } => Some(
            sys::set_display_refresh((!device.is_empty()).then_some(device.as_str()), *hz)
                .map(|applied| format!("Display refresh: {applied} Hz")),
        ),
        LauncherAction::LaunchGame(target) => {
            // Discovered games start the game process itself (aether_games::launch); anything
            // else (a pinned URI or path) keeps the plain shell route.
            let Some(g) = find_discovered_game(s, target) else {
                let res = aether_games::execute(&aether_games::plan_for_target(target));
                if res.is_ok() {
                    s.record_app_use(target.clone(), 2);
                }
                return Some(res);
            };
            Some(launch_game_direct(s, &g))
        }
        // App Drawer / Start Deck rows of discovered games launch like the Spotlight game row.
        LauncherAction::OpenPath(path) => {
            let plan = approved_game_plan(s, path)?;
            Some(aether_games::execute(&plan).map(|_| String::new()))
        }
        LauncherAction::LaunchApp { path, args: None } => {
            if let Some(g) = find_discovered_game(s, path) {
                return Some(launch_game_direct(s, &g));
            }
            let plan = approved_game_plan(s, path)?;
            Some(aether_games::execute(&plan))
        }
        LauncherAction::RunCommand(cmd) if aether_launcher::GameCommand::parse(cmd).is_some() => run_game_command(s, cmd),
        LauncherAction::RunCommand(cmd) if cmd.starts_with(aether_launcher::GAME_PROMPT_FREE_PREFIX) => {
            let target = &cmd[aether_launcher::GAME_PROMPT_FREE_PREFIX.len()..];
            let Some(g) = find_discovered_game(s, target) else {
                return Some(Err("That game is no longer installed".into()));
            };
            // One UAC prompt (schtasks /create); this runs on the launch thread, never the UI thread.
            let plan = aether_games::plan_direct(&g, &s.config.lock().gaming);
            Some(aether_games::register_prompt_free(&plan).map(|task| {
                crate::app::edit_config(|c| {
                    c.gaming.elevated_game_tasks.retain(|t| t.game_id != task.game_id);
                    c.gaming.elevated_game_tasks.push(task);
                });
                format!("{} now starts without an administrator prompt", g.name)
            }))
        }
        LauncherAction::ToggleDock => {
            s.post(WM_APP_DOCK);
            Some(Ok("Toggled App Dock".into()))
        }
        _ => None,
    }
}

fn collect_ai(c: &mut AiUsageCollector, s: &Arc<Shared>) {
    let cfg = s.config.lock().clone();
    let snap = c.collect(&cfg);
    *s.ai.lock() = Arc::new(snap);
    s.ai_busy.store(false, Ordering::Release);
    s.post(WM_APP_AI);
}

fn new_net(s: &Arc<Shared>) -> Net {
    let cfg = s.config.lock().clone();
    let now = Instant::now();
    let pending = Arc::new(AtomicBool::new(false));
    let (weak, flag) = (Arc::downgrade(s), pending.clone());
    // Callbacks run on an IP Helper pool thread: only flag + queue, never scan there.
    let ip = IpChangeWatcher::start(move || {
        let Some(s) = weak.upgrade() else { return };
        if !flag.swap(true, Ordering::AcqRel) {
            s.net_lane.send(|n, s| {
                on_ip_change(n, s);
                None
            });
        }
    });
    Net { listener: LocalSendListener::start(&cfg), vpn_at: now, devices_at: now, ip, ip_pending: pending }
}

/// An IP interface / address changed: VPN tunnels come and go with it. Rescans VPNs now (cached
/// slow facts unless the adapters changed) and refreshes the link state and Ethernet detail.
fn on_ip_change(n: &mut Net, s: &Arc<Shared>) {
    n.ip_pending.store(false, Ordering::Release);
    if s.game_focus() != GAME_FOCUS_NONE && !s.hub_is(HubTab::Network) {
        // Picked up by the next tick once the game loses focus.
        n.vpn_at = Instant::now();
        return;
    }
    let cfg = s.config.lock().clone();
    if publish(&s.vpn, scan_vpns_with(&cfg.vpn, false)) {
        s.post(WM_APP_NET);
    }
    n.vpn_at = Instant::now() + Duration::from_secs(if s.cc_is_open() || s.hub_is(HubTab::Network) { 6 } else { VPN_SAFETY_EVERY });
    s.v5_lane.send(|v, s| {
        v.status_at = Instant::now();
        if s.cc_is_open() && s.cc_page() == CcPage::Display {
            update_detail(s, |d| d.ethernet = aether_connectivity::ethernet::details());
        }
        None
    });
}

fn net_tick(n: &mut Net, s: &Arc<Shared>) -> Option<Duration> {
    let visible = s.hub_is(HubTab::Network) || s.cc_is_open();
    n.listener.set_game_focused(s.game_focus() != GAME_FOCUS_NONE);
    let census = s.census.lock().clone();
    if !census.is_empty() {
        let exe = s.config.lock().localsend_exe.clone();
        n.listener.set_app_running(census.has_process(exe_file_name(&exe)));
    }
    let pace = |open: u64, closed: u64| Duration::from_secs(if visible { open } else { closed });
    let mut changed = publish(&s.localsend, n.listener.snapshot());
    // A game in focus: no VPN / device scans unless the Network hub asks for them.
    if s.game_focus() != GAME_FOCUS_NONE && !visible {
        if changed {
            s.post(WM_APP_NET);
        }
        return Some(pace(2, 15));
    }
    if Instant::now() >= n.vpn_at {
        let cfg = s.config.lock().clone();
        changed |= publish(&s.vpn, scan_vpns(&cfg.vpn));
        // With the IP change watcher live, closed rescans are only a safety net.
        n.vpn_at = Instant::now() + pace(6, if n.ip.is_some() { VPN_SAFETY_EVERY } else { 45 });
    }
    if Instant::now() >= n.devices_at && visible {
        let mixer = AudioMixer::new().snapshot();
        changed |= publish(&s.devices, scan_devices(&mixer.outputs));
        if !s.hub_is(HubTab::Audio) {
            *s.mixer.lock() = Arc::new(mixer);
        }
        n.devices_at = Instant::now() + pace(8, 60);
    }
    if changed {
        s.post(WM_APP_NET);
    }
    visible.then(|| pace(2, 15))
}

// ---- v5: Control Center sampler, commands and foreground identity ---------------------------

/// Mixer refresh while the Control Center is open (no meters there).
const CC_AUDIO_EVERY: Duration = Duration::from_millis(500);
/// Control Center refresh while it is open.
const CC_OPEN_EVERY: Duration = Duration::from_secs(2);
/// Battery / quiet / link refresh for the bar's status cluster while the Control Center is closed.
const CC_IDLE_EVERY: Duration = Duration::from_secs(30);

/// `aether-v5` lane state: live listeners and sampling deadlines.
pub struct V5 {
    /// WLAN notification subscription (connect, disconnect, signal, scan done); `None` without
    /// WLAN service.
    _wifi: Option<aether_connectivity::wifi::WifiWatcher>,
    /// Radios, link, battery and Windows quiet are re-read at this deadline.
    status_at: Instant,
    /// Brightness is listed once per Control Center opening (and after a write fails).
    brightness_due: bool,
    /// v5.1 (`desktop.replace_osd`): external volume / mute changes post `WM_APP_VOLUME_EXT`.
    volume: Option<aether_audio::VolumeWatcher>,
    /// v5.1 (`desktop.replace_osd`): WMI panel brightness events post `WM_APP_OSD`.
    brightness: Option<aether_system::brightness::WatchHandle>,
    /// The OSD watchers were attempted for the current `replace_osd` state (no retry storm).
    osd_tried: bool,
}

fn new_v5(_s: &Arc<Shared>) -> V5 {
    // Lazy: do not spawn WinRT SMTC or WLAN watcher threads at idle boot; started on Control Center / Sound open.
    V5 { _wifi: None, status_at: Instant::now(), brightness_due: false, volume: None, brightness: None, osd_tried: false }
}

/// Publishes `f(detail)` and wakes the open Control Center on change.
fn update_detail(s: &Shared, f: impl FnOnce(&mut CcDetail)) {
    let mut d = s.cc_detail.lock().as_ref().clone();
    f(&mut d);
    if publish(&s.cc_detail, d) {
        s.notify_cc();
    }
}

/// Re-reads the visible networks; `scan_done` ends the "Searching…" state.
fn load_wifi(s: &Shared, scan_done: bool) {
    let (state, networks) = aether_connectivity::wifi::networks();
    update_detail(s, |d| {
        d.wifi_state = state;
        d.networks = networks;
        d.wifi_loaded = true;
        if scan_done {
            d.wifi_scanning = false;
        }
    });
}

/// Starts a Wi-Fi scan; the result arrives through the watcher's scan callback.
fn start_wifi_scan(s: &Shared) -> Result<(), String> {
    let r = aether_connectivity::wifi::scan();
    update_detail(s, |d| d.wifi_scanning = r.is_ok());
    r
}

/// Re-lists paired Bluetooth devices off the lane (WinRT may take up to 4 s).
fn load_bt(s: &Arc<Shared>) {
    spawn("aether-bt", s, |s| {
        let _com = Com::new(COINIT_MULTITHREADED);
        let devices = aether_connectivity::bluetooth::paired();
        update_detail(&s, |d| {
            d.bt = devices;
            d.bt_loaded = true;
        });
    });
}

fn load_power(s: &Shared) {
    let (plans, mode) = (aether_system::power::plans(), aether_system::power::power_mode());
    update_detail(s, |d| {
        d.plans = plans;
        d.power_mode = mode;
    });
}

/// Loads what `page` shows (only while the Control Center is open).
fn load_page(s: &Arc<Shared>, page: CcPage) {
    match page {
        CcPage::WiFi => {
            load_wifi(s, false);
            let _ = start_wifi_scan(s);
        }
        CcPage::Bluetooth => load_bt(s),
        CcPage::Display => update_detail(s, |d| d.ethernet = aether_connectivity::ethernet::details()),
        CcPage::Power => load_power(s),
        CcPage::Sound => {
            s.audio_lane.send(|_, _| None);
        }
        CcPage::Main => {}
    }
}

/// Starts or drops the external volume / brightness watchers to follow `desktop.replace_osd`.
/// Both are event-driven (0 CPU between changes) and only post to the bar window.
fn sync_osd_watchers(v: &mut V5, s: &Shared) {
    let raw = s.bar_hwnd.load(Ordering::Acquire);
    let want = raw != 0 && s.config.lock().desktop.replace_osd;
    if !want {
        if v.osd_tried {
            v.volume = None;
            v.brightness = None;
            v.osd_tried = false;
        }
        return;
    }
    if v.osd_tried {
        return;
    }
    v.osd_tried = true;
    let bar = HWND(raw as *mut _);
    v.volume = aether_audio::VolumeWatcher::start(bar, WM_APP_VOLUME_EXT);
    v.brightness = aether_system::brightness::watch(bar, WM_APP_OSD);
}

/// Publishes `f(snapshot)` (plus the network summaries) and wakes the bar / Control Center on change.
fn refresh_control(s: &Shared, f: impl FnOnce(&mut ControlCenterSnapshot)) {
    let mut cc = s.control.lock().as_ref().clone();
    f(&mut cc);
    let (vpn, ls) = (s.vpn.lock().clone(), s.localsend.lock().clone());
    cc = cc.with_network(&vpn, &ls);
    cc.aether_quiet = s.aether_quiet();
    if publish(&s.control, cc) {
        s.post(WM_APP_NET);
        s.notify_cc();
        if s.sound_is_open() {
            s.notify_pop(POP_DATA_SOUND);
        }
    }
}

fn ensure_v5_watchers(v: &mut V5, s: &Arc<Shared>) {
    static SMTC_WIRED: AtomicBool = AtomicBool::new(false);
    if !SMTC_WIRED.swap(true, Ordering::AcqRel) {
        let weak = Arc::downgrade(s);
        aether_audio::smtc::set_listener(move || {
            if let Some(s) = weak.upgrade() {
                s.v5_lane.send(|_, s| {
                    refresh_control(s, |cc| cc.now_playing = aether_audio::smtc::now_playing());
                    None
                });
            }
        });
    }
    if v._wifi.is_none() {
        let (weak, weak_scan) = (Arc::downgrade(s), Arc::downgrade(s));
        v._wifi = aether_connectivity::wifi::WifiWatcher::start_with_scans(
            move || {
                if let Some(s) = weak.upgrade() {
                    s.v5_lane.send(|v, s| {
                        v.status_at = Instant::now();
                        if s.cc_is_open() && s.cc_page() == CcPage::WiFi {
                            load_wifi(s, false);
                        }
                        None
                    });
                }
            },
            move || {
                if let Some(s) = weak_scan.upgrade() {
                    s.v5_lane.send(|_, s| {
                        load_wifi(s, true);
                        s.post(WM_APP_NET);
                        None
                    });
                }
            },
        );
    }
}

/// Event-driven sampler: idle it re-reads cheap state every 30 s; open it refreshes every 2 s and
/// lists brightness once. Only an open Control Center may request DDC/WMI during gameplay.
fn v5_tick(v: &mut V5, s: &Arc<Shared>) -> Option<Duration> {
    sync_osd_watchers(v, s);
    let open = s.cc_is_open();
    if open || s.sound_is_open() {
        ensure_v5_watchers(v, s);
    }
    let now = Instant::now();
    let status = now >= v.status_at;
    let brightness = open && std::mem::take(&mut v.brightness_due);
    if status {
        v.status_at = now + if open { CC_OPEN_EVERY } else { CC_IDLE_EVERY };
    }
    if status || brightness {
        refresh_control(s, |cc| {
            if status {
                cc.windows_quiet = aether_system::notify_state::windows_quiet();
                cc.battery = aether_system::notify_state::battery();
                cc.ethernet_connected = aether_connectivity::wifi::ethernet_connected();
                cc.wifi = aether_connectivity::wifi::wifi_tile();
                // The Bluetooth radio query goes through WinRT: only while Control Center is open.
                if open {
                    cc.bluetooth = aether_connectivity::radios::radio_tile(RadioKind::Bluetooth);
                    cc.now_playing = aether_audio::smtc::now_playing();
                }
            }
            if brightness {
                cc.displays = aether_system::brightness::list_for_controls();
            }
        });
    }
    let until = v.status_at.saturating_duration_since(Instant::now());
    if open || v.osd_tried || bar_needs_v5(&s.config.lock()) {
        Some(until.max(Duration::from_millis(50)))
    } else {
        None
    }
}

fn run_control(v: &mut V5, s: &Arc<Shared>, cmd: ControlCommand) -> Option<Outcome> {
    let result = match cmd {
        ControlCommand::SetRadio(kind, on) => {
            let r = aether_connectivity::radios::set_radio(kind, on);
            v.status_at = Instant::now();
            r
        }
        ControlCommand::SetBrightness { monitor_key, pct } => {
            let r = aether_system::brightness::set_from_controls(&monitor_key, pct);
            if r.is_ok() { refresh_control(s, |cc| {
                if let Some(d) = cc.displays.iter_mut().find(|d| d.monitor_key == monitor_key) {
                    d.pct = pct.min(100);
                }
            }); }
            if r.is_err() {
                v.brightness_due = true;
            }
            r
        }
        ControlCommand::Media(cmd) => aether_audio::smtc::send(cmd),
        ControlCommand::SetAetherQuiet(on) => {
            s.set_aether_quiet(on);
            Ok(())
        }
        ControlCommand::ToggleVpn(id) => {
            crate::app::toggle_vpn(id, false);
            Ok(())
        }
        ControlCommand::OpenUri(uri) => {
            crate::app::open_target(uri.to_string());
            Ok(())
        }
        ControlCommand::WifiScan => start_wifi_scan(s),
        ControlCommand::WifiConnect { ssid, key } => {
            update_detail(s, |d| d.wifi_connecting = Some(ssid.clone()));
            // The key lives only in this `SecretString` (wiped on drop below); errors never echo it.
            let r = aether_connectivity::wifi::connect(&ssid, key.as_ref());
            drop(key);
            update_detail(s, |d| d.wifi_connecting = None);
            load_wifi(s, false);
            v.status_at = Instant::now();
            r
        }
        ControlCommand::WifiDisconnect => {
            let r = aether_connectivity::wifi::disconnect();
            load_wifi(s, false);
            v.status_at = Instant::now();
            r
        }
        ControlCommand::WifiForget(ssid) => {
            let r = aether_connectivity::wifi::forget(&ssid);
            load_wifi(s, false);
            r
        }
        ControlCommand::BtConnect(id) | ControlCommand::BtDisconnect(id) if s.cc_detail.lock().bt_busy.is_some() => {
            let _ = id;
            Err("Bluetooth is busy".to_string())
        }
        ControlCommand::BtConnect(id) => {
            run_bt(s, id, true);
            Ok(())
        }
        ControlCommand::BtDisconnect(id) => {
            run_bt(s, id, false);
            Ok(())
        }
        ControlCommand::SetPowerPlan(guid) => {
            let r = aether_system::power::set_plan(guid);
            load_power(s);
            r
        }
        ControlCommand::SetPowerMode(mode) => {
            let r = aether_system::power::set_power_mode(mode);
            load_power(s);
            r
        }
        // Routed to the audio lane by `Shared::control_command`; kept for direct lane callers.
        ControlCommand::SetDefaultInput(id) => AudioMixer::new().set_default_input(&id),
        ControlCommand::InputVolume(pct) => AudioMixer::new().set_device_volume("", aether_types::AudioFlow::Capture, pct),
        ControlCommand::InputMute(want) => {
            let muted = s.mixer.lock().inputs.iter().find(|d| d.is_default).map(|d| d.muted);
            if muted == Some(want) {
                Ok(())
            } else {
                AudioMixer::new().toggle_device_mute("", aether_types::AudioFlow::Capture).map(drop)
            }
        }
    };
    result.err().map(|e| Outcome { result: Err(e), loud: false })
}

/// Bluetooth audio connect / disconnect on its own thread (KS IOCTL + WinRT re-list).
fn run_bt(s: &Arc<Shared>, id: Box<str>, connect: bool) {
    update_detail(s, |d| d.bt_busy = Some(id.clone()));
    spawn("aether-bt", s, move |s| {
        let _com = Com::new(COINIT_MULTITHREADED);
        let r = if connect {
            aether_connectivity::bluetooth::connect_audio(&id)
        } else {
            aether_connectivity::bluetooth::disconnect_audio(&id)
        };
        let devices = aether_connectivity::bluetooth::paired();
        update_detail(&s, |d| {
            d.bt_busy = None;
            d.bt = devices;
            d.bt_loaded = true;
        });
        // Audio endpoints appear / vanish with the connection.
        s.audio_lane.send(|_, _| None);
        if let Err(e) = r {
            s.finish(Outcome { result: Err(e), loud: false });
        }
    });
}

thread_local! {
    /// Files-lane decoder of Quick Captures thumbnails (bounded LRU).
    static QUICK_STORE: std::cell::RefCell<ScreenshotStore> = std::cell::RefCell::new(ScreenshotStore::new());
}

/// Aspect-preserved thumbnails of `(path, mtime)` items for Captures (`BitmapCover`), decoded on
/// the files lane without baked 16:9 letterboxing.
fn quick_thumbs(items: &[(String, u64)], dpi_scale: f32) -> Vec<ScreenshotItem> {
    let s = if dpi_scale.is_finite() { dpi_scale.clamp(1.0, 3.0) } else { 1.0 };
    let max_w = (368.0 * s).round() as u32;
    let max_h = (208.0 * s).round() as u32;
    QUICK_STORE.with(|st| {
        let mut st = st.borrow_mut();
        items
            .iter()
            .filter_map(|(path, mtime)| {
                let p = Path::new(path);
                let (w, h, bgra) = st.thumbnail_natural(p, *mtime, max_w, max_h)?;
                Some(ScreenshotItem {
                    path: path.clone(),
                    name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    modified_epoch: *mtime,
                    size_bytes: 0,
                    thumb_width: w,
                    thumb_height: h,
                    thumb_bgra: bgra,
                })
            })
            .collect()
    })
}

// ---- v5.1: tray UIA watch (Background apps) -----------------------------------------------

/// Debounce between an Explorer tray event and the UIA re-read.
const TRAY_DEBOUNCE_MS: u32 = 500;
const EVENT_OBJECT_REORDER: u32 = 0x8004;
const EVENT_OBJECT_NAMECHANGE: u32 = 0x800C;

thread_local! {
    /// `aether-tray` state: shared handle and the armed debounce timer id (0 = none).
    static TRAY_CTX: std::cell::RefCell<Option<(Arc<Shared>, usize)>> = const { std::cell::RefCell::new(None) };
}

/// Reads the tray through UIA (<= 500 ms) and publishes it on change. Names and tooltips stay in
/// memory only: never logged, never persisted.
fn publish_tray(s: &Shared) {
    let state = aether_system::tray_icons::snapshot();
    let changed = {
        let mut slot = s.tray.lock();
        let same = slot.as_deref() == Some(&state);
        if !same {
            *slot = Some(Arc::new(state));
        }
        !same
    };
    if changed {
        s.notify_pop(POP_DATA_TRAY);
        s.post(WM_APP_TRAY_STATE);
    }
}

/// `aether-tray`: out-of-context `EVENT_OBJECT_NAMECHANGE` / `REORDER` hooks on Explorer's
/// process, debounced into one UIA snapshot. Runs only while [`Shared::set_tray_wanted`] holds.
fn start_tray_watch(shared: &Arc<Shared>) {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, FindWindowW, GetMessageW, GetWindowThreadProcessId, KillTimer, MSG, WM_TIMER,
    };
    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    spawn("aether-tray", shared, |s| {
        // SAFETY: plain thread id query.
        let tid = unsafe { GetCurrentThreadId() };
        s.tray_tid.store(tid, Ordering::SeqCst);
        // Paired with `set_tray_wanted`: either it sees our id or we see `wanted == false`.
        if !s.tray_wanted.load(Ordering::SeqCst) {
            let _ = s.tray_tid.compare_exchange(tid, 0, Ordering::SeqCst, Ordering::SeqCst);
            return;
        }
        publish_tray(&s);
        let mut pid = 0u32;
        // SAFETY: read-only window lookups.
        unsafe {
            if let Ok(tray) = FindWindowW(windows::core::w!("Shell_TrayWnd"), None) {
                GetWindowThreadProcessId(tray, Some(&mut pid));
            }
        }
        TRAY_CTX.with(|c| *c.borrow_mut() = Some((s.clone(), 0)));
        // No Explorer (isolated desktop): nothing to hook; the snapshot above said Unavailable.
        let hooks: Vec<_> = if pid == 0 {
            Vec::new()
        } else {
            [EVENT_OBJECT_REORDER, EVENT_OBJECT_NAMECHANGE]
                .into_iter()
                // SAFETY: out-of-context hooks serviced by this thread's message loop.
                .map(|ev| unsafe { SetWinEventHook(ev, ev, None, Some(tray_event), pid, 0, WINEVENT_OUTOFCONTEXT) })
                .filter(|h| !h.is_invalid())
                .collect()
        };
        let mut msg = MSG::default();
        // SAFETY: standard message loop; WM_QUIT from `set_tray_wanted(false)` ends it.
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
                    let armed = TRAY_CTX.with(|c| c.borrow_mut().as_mut().map(|(_, t)| std::mem::take(t))).unwrap_or(0);
                    if armed != 0 && msg.wParam.0 == armed {
                        let _ = KillTimer(None, armed);
                        if s.tray_wanted.load(Ordering::SeqCst) {
                            publish_tray(&s);
                        }
                    }
                    continue;
                }
                DispatchMessageW(&msg);
            }
            for h in hooks {
                let _ = UnhookWinEvent(h);
            }
            let armed = TRAY_CTX.with(|c| c.borrow_mut().take().map_or(0, |(_, t)| t));
            if armed != 0 {
                let _ = KillTimer(None, armed);
            }
        }
        let _ = s.tray_tid.compare_exchange(tid, 0, Ordering::SeqCst, Ordering::SeqCst);
        // Re-wanted while we were shutting down: start over.
        if s.tray_wanted.load(Ordering::SeqCst) && s.tray_tid.load(Ordering::SeqCst) == 0 {
            start_tray_watch(&s);
        }
    });
}

unsafe extern "system" fn tray_event(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    use windows::Win32::UI::WindowsAndMessaging::SetTimer;
    TRAY_CTX.with(|c| {
        if let Some((_, armed)) = c.borrow_mut().as_mut() {
            if *armed == 0 {
                // SAFETY: thread timer on this hook thread (delivered to its message loop).
                *armed = unsafe { SetTimer(None, 0, TRAY_DEBOUNCE_MS, None) };
            }
        }
    });
}

thread_local! {
    /// Shared state seen by the foreground hook on the `aether-fg` thread.
    static FG_SHARED: std::cell::RefCell<Option<Arc<Shared>>> = const { std::cell::RefCell::new(None) };
}

/// `aether-fg`: an out-of-context `EVENT_SYSTEM_FOREGROUND` hook (0 CPU between switches) that
/// resolves the foreground app's display name. Games are named without opening their process.
fn start_foreground_watch(shared: &Arc<Shared>) {
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetForegroundWindow, GetMessageW, MSG};
    const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
    spawn("aether-fg", shared, |s| {
        let _com = Com::new(COINIT_APARTMENTTHREADED);
        FG_SHARED.with(|f| *f.borrow_mut() = Some(s.clone()));
        // SAFETY: out-of-context hook serviced by this thread's message loop below.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(fg_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        // SAFETY: simple query.
        resolve_foreground(&s, unsafe { GetForegroundWindow() }.0 as isize);
        let mut msg = MSG::default();
        // SAFETY: standard message loop for the hook; ends with the process.
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            if !hook.is_invalid() {
                let _ = UnhookWinEvent(hook);
            }
        }
    });
}

unsafe extern "system" fn fg_event(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // OBJID_WINDOW only.
    if id_object != 0 {
        return;
    }
    let s = FG_SHARED.with(|f| f.borrow().clone());
    if let Some(s) = s {
        resolve_foreground(&s, hwnd.0 as isize);
    }
}

/// Game executables known to the shell: configured plus discovered.
fn game_exes(s: &Shared) -> Vec<String> {
    let mut exes = s.config.lock().game_executables.clone();
    exes.extend(s.game_state.lock().discovered.iter().map(|g| g.exe_name.clone()));
    exes
}

thread_local! {
    /// Per-app throttle for foreground-activation Most Used tracking (once per 120 s per app).
    static FG_USE_LAST: std::cell::RefCell<std::collections::HashMap<String, Instant>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn resolve_foreground(s: &Shared, hwnd: isize) {
    let app = aether_system::app_identity::foreground_app(hwnd, &game_exes(s)).map(Arc::new);
    // Our own windows and the desktop keep the last app.
    let Some(app) = app else { return };
    let mut slot = s.foreground.lock();
    let same = slot.as_ref().is_some_and(|old| old.pid == app.pid && old.display_name == app.display_name);
    if !same {
        let ident = if !app.exe.trim().is_empty() {
            app.exe.to_string()
        } else {
            app.display_name.to_string()
        };
        *slot = Some(app);
        drop(slot);
        // Throttled usage tracking so everyday app usage feeds Most Used Apps.
        let key = ident.to_ascii_lowercase();
        if !key.is_empty() {
            let now = Instant::now();
            let should_record = FG_USE_LAST.with(|m| {
                let mut map = m.borrow_mut();
                if map.len() > 256 {
                    map.retain(|_, t| now.saturating_duration_since(*t) < Duration::from_secs(300));
                }
                match map.get(&key) {
                    Some(last) if now.saturating_duration_since(*last) < Duration::from_secs(120) => false,
                    _ => {
                        map.insert(key, now);
                        true
                    }
                }
            });
            if should_record {
                s.record_app_use(ident, 1);
            }
        }
        s.post(WM_APP_METRICS);
        // A newly focused game is detected now rather than at the idle census deadline.
        s.census_now.store(true, Ordering::Release);
        s.kick_fast();
    }
}

/// Shared state once the workers run (`None` in unit tests).
pub fn live() -> Option<&'static Arc<Shared>> {
    LIVE.get()
}

static LIVE: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();

fn files_tick(_: &mut (), s: &Arc<Shared>) -> Option<Duration> {
    if !s.hub_is(HubTab::Files) {
        return None;
    }
    let cfg = s.config.lock().clone();
    if publish(&s.files, aether_files::scan_files_hub(&cfg)) {
        s.post(WM_APP_FILES);
    }
    Some(Duration::from_secs(15))
}

// ---- Pollers -------------------------------------------------------------------------------

/// `aether-fast`: Pomodoro, config flush, census, frame feed and metrics. Every job has its own
/// deadline and the loop sleeps until the earliest one (or a [`Shared::kick_fast`]); nothing polls.
fn fast_loop(s: Arc<Shared>) {
    let _com = Com::new(COINIT_MULTITHREADED);
    let mut metrics = MetricsCollector::new();
    let mut pacing = PacingFeed::default();
    let start = Instant::now();
    let (mut next_metrics, mut next_census, mut next_feed) = (start, start, start);
    let mut next_pomo: Option<Instant> = None;
    let mut flush_at: Option<Instant> = None;
    let mut last_key: Option<BarMetricsKey> = None;
    let mut was_paused = false;
    loop {
        let feeding = s.game.lock().active_game.is_some();
        let mut wake = next_metrics.min(next_census);
        for t in [next_pomo, flush_at, feeding.then_some(next_feed)].into_iter().flatten() {
            wake = wake.min(t);
        }
        if !s.wait_fast(wake) {
            return;
        }
        diag::bump(Counter::WorkerWakeups);
        let now = Instant::now();
        diag::tick(now);
        let paused = crate::frame::is_paused();
        if was_paused && !paused {
            // Resumed (unlock / display on): fresh values right away, and the slow loop too.
            (next_metrics, next_census) = (now, now);
            s.kick_slow();
        }
        was_paused = paused;

        // Config: every edit restarts the debounce deadline; a failed flush waits for the next edit.
        if s.config_kick.swap(false, Ordering::AcqRel) {
            flush_at = Some(now + CONFIG_FLUSH_AFTER);
        }
        if flush_at.is_some_and(|t| now >= t) {
            flush_at = None;
            let (due, dirty) = {
                let store = s.config_store.quiet();
                (store.flush_due(), store.is_dirty())
            };
            if due {
                s.flush_config_now(false);
            } else if dirty {
                flush_at = Some(now + CONFIG_FLUSH_AFTER);
            }
        }

        // Pomodoro: 1 Hz only while it runs; a start / resume wakes the loop through the cell.
        let running = s.pomodoro.quiet().snapshot().running;
        match (running, next_pomo) {
            (false, _) => next_pomo = None,
            (true, None) => next_pomo = Some(now + POMODORO_EVERY),
            (true, Some(t)) if now >= t => {
                next_pomo = Some(now + POMODORO_EVERY);
                if s.pomodoro.quiet().tick() {
                    s.post(WM_APP_POMODORO);
                }
            }
            (true, Some(_)) => {}
        }

        let census_forced = s.census_now.swap(false, Ordering::AcqRel);
        if census_forced || now >= next_census {
            advance(&mut next_census, census_every(s.game_focus(), s.hub_is(HubTab::Metrics), paused));
            if !paused {
                sample_census(&s);
            }
        }
        let feeding = s.game.lock().active_game.is_some();
        if feeding && now >= next_feed {
            advance(&mut next_feed, FEED_EVERY);
            pacing.tick(&s);
        } else if !feeding && pacing.active {
            pacing.stop(&s);
        }
        if now >= next_metrics {
            let focus = s.game_focus();
            let cfg = s.config.lock().clone();
            let watched = metrics_watched(&s);
            let gaming_active = s.game.lock().active_game.is_some();
            advance(&mut next_metrics, metrics_every(focus, watched || bar_shows_live_metrics(&cfg, gaming_active), paused));
            if paused {
                continue;
            }
            let census = s.census.lock().clone();
            let active_game = s.game.lock().active_game.clone();
            let opts = CollectOpts {
                active_game: active_game.as_deref(),
                network: network_wanted(&s, &cfg),
                disks: s.hub_is(HubTab::Metrics),
                // The process list is shown only by the Metrics hub.
                top_processes: focus == GAME_FOCUS_NONE && s.hub_is(HubTab::Metrics),
                presentmon_fallback: cfg.gaming.presentmon_fallback,
            };
            let mut snap = metrics.collect_census(get_audio(), get_keyboard_layout(), &census, opts);
            // The 1 Hz pacing feed owns the frame history; this coarser poll is only telemetry.
            let _ = metrics.take_rtss_feed();
            if active_game.is_some() {
                pacing.apply_to(&mut snap.gpu);
            }
            let key = BarMetricsKey::of(&snap, &cfg);
            let post = watched || last_key.as_ref() != Some(&key);
            last_key = Some(key);
            *s.snapshot.lock() = Arc::new(snap);
            if post {
                diag::bump(Counter::MetricsPosts);
                s.post(WM_APP_METRICS);
            } else {
                diag::bump(Counter::MetricsSkipped);
            }
        }
    }
}

/// Someone shows the full snapshot: the Metrics or Productivity hub, or the Control Center.
fn metrics_watched(s: &Shared) -> bool {
    s.hub_is(HubTab::Metrics) || s.hub_is(HubTab::Productivity) || s.cc_is_open()
}

/// The bar shows a value that moves every sample (CPU, RAM, GPU, network, or active gaming).
fn bar_shows_live_metrics(cfg: &Config, gaming_active: bool) -> bool {
    use BarModuleId::{Cpu, Gaming, Gpu, Network, Ram};
    cfg.bar_layout.modules.iter().any(|m| {
        m.visible
            && (matches!(m.id, Cpu | Ram | Gpu | Network)
                || (gaming_active && m.id == Gaming))
    })
}

/// Metrics cadence: game in focus 5 s; someone looks 2 s; else (and while paused) 10 s.
fn metrics_every(focus: u8, live: bool, paused: bool) -> Duration {
    if paused {
        METRICS_IDLE_EVERY
    } else if focus != GAME_FOCUS_NONE {
        METRICS_GAME_EVERY
    } else if live {
        METRICS_EVERY
    } else {
        METRICS_IDLE_EVERY
    }
}

/// What the bar draws from a [`SystemSnapshot`], at the precision it draws it. Samples with an
/// equal key skip `WM_APP_METRICS` (no bar repaint) unless a hub or the Control Center watches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct BarMetricsKey {
    cpu: Option<u8>,
    ram: Option<u8>,
    /// Load %, VRAM in 100 MiB steps, fps, frame time in 0.1 ms, active.
    gpu: Option<(u8, u64, Option<u16>, Option<u16>, bool)>,
    /// rx / tx in KiB/s.
    net: Option<(u64, u64)>,
    /// Volume and mute (status cluster and the audio module).
    audio: (u8, bool),
    layout: Option<String>,
}

impl BarMetricsKey {
    fn of(snap: &SystemSnapshot, cfg: &Config) -> Self {
        let shows = |id: BarModuleId| cfg.bar_layout.modules.iter().any(|m| m.visible && m.id == id);
        let pct = |v: f32| v.round().clamp(0.0, 255.0) as u8;
        let g = &snap.gpu;
        Self {
            cpu: shows(BarModuleId::Cpu).then(|| pct(snap.cpu.usage_pct)),
            ram: shows(BarModuleId::Ram).then(|| pct(snap.memory.usage_pct)),
            gpu: (shows(BarModuleId::Gpu) || shows(BarModuleId::Gaming)).then(|| {
                (
                    pct(g.load_pct),
                    g.vram_used_bytes / (100 << 20),
                    g.fps.map(|f| f.round().clamp(0.0, u16::MAX as f32) as u16),
                    g.frame_time_ms.map(|f| (f * 10.0).round().clamp(0.0, u16::MAX as f32) as u16),
                    g.active,
                )
            }),
            net: shows(BarModuleId::Network).then(|| (snap.network.rx_bytes_per_sec >> 10, snap.network.tx_bytes_per_sec >> 10)),
            audio: (snap.audio.volume_pct, snap.audio.muted),
            layout: shows(BarModuleId::Keyboard).then(|| snap.keyboard_layout.clone()),
        }
    }
}

/// Census cadence: 5 s with a game in focus (names only), 2 s while Metrics is visible, else 5 s;
/// 10 s while the session is locked or the display is off.
fn census_every(focus: u8, metrics_open: bool, paused: bool) -> Duration {
    if paused {
        CENSUS_PAUSED_EVERY
    } else if focus != GAME_FOCUS_NONE {
        CENSUS_GAME_EVERY
    } else if metrics_open {
        CENSUS_METRICS_EVERY
    } else {
        CENSUS_EVERY
    }
}

/// Network counters only while someone shows them: the bar module or the Metrics / Network hub.
fn network_wanted(s: &Shared, cfg: &Config) -> bool {
    s.hub_is(HubTab::Metrics)
        || s.hub_is(HubTab::Network)
        || cfg.bar_layout.modules.iter().any(|m| m.visible && m.id == BarModuleId::Network)
}

/// One `NtQuerySystemInformation` census: game / RTSS / OBS detection by name, published on change.
fn sample_census(s: &Arc<Shared>) {
    diag::bump(Counter::CensusSamples);
    let census = Census::capture_shared();
    *s.census.lock() = census.clone();
    let games = s.config.lock().game_executables.clone();
    let game = detect_game_status_with_census(&census, &games);
    let game_changed = s.game.lock().active_game != game.active_game;
    if publish(&s.game, game) {
        s.post(WM_APP_GAME);
    }
    if game_changed {
        // The slow loop republishes the game state.
        s.kick_slow();
    }
}

/// File name of a path or bare exe name.
fn exe_file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// RTSS frame-time ring → [`FramePacerMonitor`] at 1 Hz while a game runs; publishes
/// `Shared.frame_stats` and `GameState.pacing`.
#[derive(Default)]
struct PacingFeed {
    reader: RtssReader,
    monitor: FramePacerMonitor,
    /// Live `(fps, frame time ms)` of the tracked entry.
    live: Option<(Option<f32>, Option<f32>)>,
    active: bool,
}

impl PacingFeed {
    fn tick(&mut self, s: &Shared) {
        let game = s.game.lock().active_game.clone();
        let pid = game.as_deref().and_then(|g| s.census.lock().pid_of(exe_file_name(g)));
        self.monitor.set_target_cap(live_cap(&s.game_state.lock().rtss));
        if let Some(up) = self.reader.tick(pid) {
            self.feed(&up);
        }
        self.active = true;
        let stats = self.monitor.snapshot().clone();
        publish_pacing(s, stats);
    }

    fn feed(&mut self, up: &FeedUpdate) {
        self.monitor.set_pid(Some(up.pid));
        if up.reset {
            self.monitor.reset();
        }
        if !up.paused {
            self.monitor.push_frames_us(&up.frames);
        }
        if let Some(fps) = up.live_fps {
            self.monitor.set_live_fps(fps);
        }
        self.monitor.set_source(FpsSource::RtssComputed);
        self.monitor.set_native(up.native.map(|n| NativeStats {
            avg_fps: n.avg_fps,
            one_percent_low_fps: n.one_percent_low_fps,
            point_one_percent_low_fps: n.point_one_percent_low_fps,
        }));
        self.live = Some((up.live_fps, up.frame_time_ms));
    }

    /// The game exited: drop the history and publish empty stats.
    fn stop(&mut self, s: &Shared) {
        *self = Self::default();
        publish_pacing(s, FramePacingStats::default());
    }

    /// GPU pill values follow the feed (live fps, frame time, p99) instead of the coarse poll.
    fn apply_to(&self, gpu: &mut GpuTelemetry) {
        let Some((fps, ft)) = self.live else { return };
        gpu.fps = fps.or(gpu.fps);
        gpu.frame_time_ms = ft.or(gpu.frame_time_ms);
        let stats = self.monitor.snapshot();
        if stats.sample_count > 0 {
            gpu.frame_time_p99_ms = Some(stats.p99_frame_ms);
        }
    }
}

/// Stores the stats and mirrors them into `GameState.pacing`; the Gaming hub repaints at 1 Hz.
fn publish_pacing(s: &Shared, stats: FramePacingStats) {
    if !publish(&s.frame_stats, stats.clone()) {
        return;
    }
    let changed = {
        let mut gs = s.game_state.lock();
        let changed = gs.pacing != stats;
        if changed {
            Arc::make_mut(&mut *gs).pacing = stats;
        }
        changed
    };
    if changed && s.hub_is(HubTab::Gaming) {
        s.post(WM_APP_GAMES);
    }
}

const ELEVATED_PIPE_NAME: &str = r"\\.\pipe\AetherShellElevatedV1";
pub const ERR_ELEVATED_NOT_RUNNING: &str = "ELEVATED_NOT_RUNNING";

/// Fast non-blocking check whether the optional elevated RTSS helper named pipe is listening.
pub fn probe_elevated_helper() -> bool {
    let name = HSTRING::from(ELEVATED_PIPE_NAME);
    // SAFETY: NUL-terminated HSTRING pipe name; 20ms max wait.
    unsafe { WaitNamedPipeW(&name, 20).as_bool() }
}

/// Scheduled task registered by `Install-AetherShell.ps1 -RegisterElevatedTask`.
const HELPER_TASK: &str = r"\AetherShell\ElevatedHelper";
const PIPE_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
const TASK_START_TIMEOUT: Duration = Duration::from_secs(3);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Sends a single RTSS global FPS cap request (`0` = unlimited or `30..=500`) for every configured
/// game, falling back to the scheduled task when installed.
pub fn request_elevated_rtss_cap(fps_limit: u32) -> Result<String, String> {
    let games = crate::app::shared().config.lock().game_executables.clone();
    let r = request_elevated_rtss_profile(None, fps_limit, None, false, games);
    if r.is_ok() {
        helper_self_exclude();
    }
    r
}

/// Best-effort `rtss_self_exclude` (`aether-shell.exe` / `aether-lens.exe` profiles with hooking
/// off). Pipe only, so it never adds a second UAC prompt.
fn helper_self_exclude() {
    if probe_elevated_helper() {
        let _ = pipe_request(&serde_json::json!({ "op": "rtss_self_exclude" }));
    }
}

/// One JSON request line over the helper pipe, with a strict reply timeout so a stalled helper
/// never blocks the calling lane.
fn pipe_request(req: &serde_json::Value) -> Result<String, String> {
    use std::os::windows::io::AsRawHandle;
    if !probe_elevated_helper() {
        return Err(ERR_ELEVATED_NOT_RUNNING.into());
    }
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(ELEVATED_PIPE_NAME)
        .map_err(|e| format!("Connect elevated helper: {e}"))?;
    let mut line = req.to_string();
    line.push('\n');
    pipe.write_all(line.as_bytes()).map_err(|e| format!("Send helper request: {e}"))?;
    let _ = pipe.flush();

    let raw_h = HANDLE(pipe.as_raw_handle() as *mut _);
    let deadline = Instant::now() + PIPE_REPLY_TIMEOUT;
    loop {
        let mut avail = 0u32;
        // SAFETY: `raw_h` is our open client pipe handle.
        if unsafe { PeekNamedPipe(raw_h, None, 0, None, Some(&mut avail), None) }.is_err() {
            return Err("Elevated helper disconnected before replying".into());
        }
        if avail > 0 {
            break;
        }
        if Instant::now() >= deadline {
            return Err("Timed out waiting for elevated helper response".into());
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let mut reply = String::new();
    BufReader::new(pipe).read_line(&mut reply).map_err(|e| format!("Read helper reply: {e}"))?;
    helper_reply(&reply)
}

/// `{"ok":bool,"message":".."}` → `Ok(message)` / `Err(message)`.
fn helper_reply(line: &str) -> Result<String, String> {
    let val: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("Invalid helper reply: {e}"))?;
    let msg = val.get("message").and_then(|v| v.as_str()).unwrap_or("RTSS updated").to_string();
    if val.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        Ok(msg)
    } else {
        Err(msg)
    }
}

/// `%ProgramFiles%\AetherShell\aether-elevated.exe` (admin-only ACL) when installed.
fn helper_exe() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("ProgramFiles")?;
    Some(std::path::PathBuf::from(dir).join("AetherShell").join("aether-elevated.exe")).filter(|p| p.is_file())
}

fn system32(exe: &str) -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    std::path::PathBuf::from(root).join("System32").join(exe)
}

/// `schtasks.exe <args>` without a console window; `true` on exit code 0.
fn schtasks(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(system32("schtasks.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn helper_task_exists() -> bool {
    schtasks(&["/Query", "/TN", HELPER_TASK])
}

/// Pipe up → `Ready`; task + Program Files exe → `TaskInstalled`; else `Missing`.
fn helper_state() -> HelperState {
    if probe_elevated_helper() {
        HelperState::Ready
    } else if helper_exe().is_some() && helper_task_exists() {
        HelperState::TaskInstalled
    } else {
        HelperState::Missing
    }
}

fn wait_for_helper(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if probe_elevated_helper() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Starts the registered helper task (no UAC: its DACL grants the user GRGX) and waits for its pipe.
fn start_helper_task() -> bool {
    helper_exe().is_some()
        && helper_task_exists()
        && schtasks(&["/Run", "/TN", HELPER_TASK])
        && wait_for_helper(TASK_START_TIMEOUT)
}

/// Use only the already configured helper, without triggering an elevation prompt.
pub fn request_elevated_rtss_profile(
    profile: Option<String>,
    fps_limit: u32,
    stealth: Option<bool>,
    fix_detection: bool,
    games: Vec<String>,
) -> Result<String, String> {
    let req = serde_json::json!({
        "op": "set_rtss_profile",
        "profile": profile,
        "fps_limit": fps_limit,
        "stealth": stealth,
        "fix_detection": fix_detection,
        "games": games,
    });
    if probe_elevated_helper() || start_helper_task() {
        return pipe_request(&req);
    }
    Err(ERR_ELEVATED_NOT_RUNNING.into())
}

/// RTSS profile files read only when one of their mtimes (or the game list) changed.
#[derive(Default)]
struct RtssProfiles {
    root: Option<PathBuf>,
    root_at: Option<Instant>,
    key: Option<(Vec<String>, Vec<Option<std::time::SystemTime>>)>,
    live: RtssLive,
}

impl RtssProfiles {
    /// `Profiles\Global`, `ProfileTemplates\Global` and every per-game `<exe>.cfg`.
    fn files(root: &Path, games: &[String]) -> Vec<PathBuf> {
        let profiles = root.join("Profiles");
        let mut v = vec![profiles.join("Global"), root.join("ProfileTemplates").join("Global")];
        v.extend(games.iter().map(|g| profiles.join(format!("{g}.cfg"))));
        v
    }

    fn read(&mut self, games: &[String]) -> RtssLive {
        if self.root_at.is_none_or(|t| t.elapsed() >= REFRESH_HZ_EVERY) {
            self.root = aether_games::rtss_install_dir();
            self.root_at = Some(Instant::now());
        }
        let Some(root) = self.root.clone() else {
            self.key = None;
            self.live = RtssLive::default();
            return RtssLive::default();
        };
        let mtimes = Self::files(&root, games)
            .iter()
            .map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok())
            .collect();
        let key = Some((games.to_vec(), mtimes));
        if key != self.key {
            self.live = aether_games::rtss_live_from_dir(&root, games);
            self.key = key;
        }
        self.live.clone()
    }

    /// Forces a re-read (after an RTSS apply that may keep the same second-resolution mtime).
    fn invalidate(&mut self) {
        self.key = None;
    }
}

/// Effective cap RTSS enforces (Global profile), not the configured intent.
fn live_cap(live: &RtssLive) -> Option<u32> {
    live.global_limit.filter(|l| l.is_finite() && *l > 0.0).map(|l| l.round() as u32)
}

/// Helper state without `schtasks.exe`: the pipe decides `Ready`; a helper that went away keeps
/// its installed task (re-queried only after actions).
fn probe_helper(prev: HelperState) -> HelperState {
    if probe_elevated_helper() {
        HelperState::Ready
    } else if prev == HelperState::Ready {
        if helper_exe().is_some() { HelperState::TaskInstalled } else { HelperState::Missing }
    } else {
        prev
    }
}

/// When the game list is refreshed (never while a game runs).
fn games_due(last: Option<Instant>, gaming_opened: bool, launcher_used: bool) -> bool {
    match last {
        None => true,
        Some(t) => {
            let age = t.elapsed();
            gaming_opened || (launcher_used && age >= GAMES_LAUNCHER_STALE) || age >= GAMES_IDLE_EVERY
        }
    }
}

fn start_watcher(s: &Arc<Shared>, dirs: Vec<(PathBuf, DropKind, bool)>) -> Option<FolderWatcher> {
    if dirs.is_empty() {
        return None;
    }
    let (events, overflow) = (s.clone(), s.clone());
    let on_event = move |ev: CaptureEvent| {
        events.shots_dirty.store(true, Ordering::Release);
        events.kick_slow();
        events.jobs.send(move |_, s| {
            post_capture(s, ev);
            None
        });
    };
    let on_overflow = move |_: DropKind| {
        overflow.shots_dirty.store(true, Ordering::Release);
        overflow.kick_slow();
    };
    FolderWatcher::start(dirs, on_event, on_overflow).ok()
}

/// DPI scale of the bar window (1.0 = 96 DPI).
fn bar_scale(raw: isize) -> f32 {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    // SAFETY: plain query; a stale handle returns 0.
    let dpi = unsafe { GetDpiForWindow(HWND(raw as *mut _)) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

/// Card title and meta line of a new capture (sentence case, no paths).
fn capture_text(kind: DropKind, path: &Path, dims: Option<(u32, u32)>, bytes: u64) -> (String, String) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let title = match kind {
        DropKind::Screenshot => "Screenshot saved",
        DropKind::Download => "Download finished",
    };
    let mut parts = Vec::new();
    if kind == DropKind::Download {
        parts.push(name);
    }
    if let Some((w, h)) = dims {
        parts.push(format!("{w}×{h}"));
    }
    if bytes > 0 {
        parts.push(crate::scene::fmt_bytes(bytes));
    }
    (title.into(), parts.join(" · "))
}

/// Decodes a crisp pop-up thumbnail off the UI thread and hands the capture to the bar window.
fn post_capture(s: &Shared, event: CaptureEvent) {
    let raw = s.bar_hwnd.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let md = std::fs::metadata(&event.path).ok();
    let bytes = md.as_ref().map_or(0, |m| m.len());
    let mtime = md
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let dims = image::image_dimensions(&event.path).ok();
    let thumb = ScreenshotStore::new()
        .thumbnail(&event.path, mtime, ThumbSize::Popup, bar_scale(raw))
        .map(|(w, h, px)| (w, h, px.to_vec()));
    let (title, meta) = capture_text(event.kind, &event.path, dims, bytes);
    let ptr = Box::into_raw(Box::new(CaptureNotification { event, title, meta, thumb_bgra: thumb }));
    // SAFETY: on success the bar window takes ownership of `ptr` (`Box::from_raw`); on failure
    // the message never exists, so the box is reclaimed here exactly once.
    unsafe {
        if PostMessageW(Some(HWND(raw as *mut _)), WM_APP_CAPTURE, WPARAM(0), LPARAM(ptr as isize)).is_err() {
            drop(Box::from_raw(ptr));
        }
    }
}

/// Screenshot strip (plus the opt-in Downloads watch), rescanned on watcher events (debounced)
/// or every 120 s.
struct ShotScan {
    store: ScreenshotStore,
    watcher: Option<(Vec<(PathBuf, DropKind, bool)>, FolderWatcher)>,
    scanned_at: Option<Instant>,
    dirty_since: Option<Instant>,
    shots_sig: Option<Vec<(String, u64, u64)>>,
}

impl ShotScan {
    fn new() -> Self {
        Self {
            store: ScreenshotStore::with_thumb(ThumbSize::Card, 1.0),
            watcher: None,
            scanned_at: None,
            dirty_since: None,
            shots_sig: None,
        }
    }

    /// Rescans when due; returns the next instant it wants to run (debounce end).
    fn tick(&mut self, s: &Arc<Shared>, cfg: &Config, focused_game: bool) -> Option<Instant> {
        let now = Instant::now();
        if s.shots_dirty.swap(false, Ordering::AcqRel) && self.dirty_since.is_none() {
            self.dirty_since = Some(now);
        }
        // A game in focus: changes wait (the pop-up is posted by the watcher regardless).
        if focused_game && self.scanned_at.is_some() {
            return None;
        }
        let debounced = self.dirty_since.filter(|t| now.saturating_duration_since(*t) < SHOTS_DEBOUNCE);
        if let Some(t) = debounced {
            return Some(t + SHOTS_DEBOUNCE);
        }
        let due = self.scanned_at.is_none_or(|t| now.saturating_duration_since(t) >= SHOTS_RESYNC);
        // Lazy at idle: no scan at boot unless the Shots pill is visible or explicitly dirtied.
        if self.dirty_since.is_none() && (!due || !bar_needs_shot_scan(cfg)) {
            return None;
        }
        self.dirty_since = None;
        self.scan(s, cfg);
        None
    }

    fn scan(&mut self, s: &Arc<Shared>, cfg: &Config) {
        self.scanned_at = Some(Instant::now());
        let shots_dir = match cfg.screenshots_dir.trim() {
            "" => aether_system::resolve_screenshots_dir().unwrap_or_default(),
            d => PathBuf::from(d),
        };
        let mut dirs = Vec::new();
        if !shots_dir.as_os_str().is_empty() {
            dirs.push((shots_dir.clone(), DropKind::Screenshot, false));
        }
        // Opt-in Downloads watch: "Download finished" cards and the Dock's Downloads stack.
        if cfg.media.watch_downloads {
            let custom = cfg.media.downloads_dir.as_deref().map(str::trim).filter(|d| !d.is_empty());
            if let Some(d) = custom.map(PathBuf::from).or_else(dirs::download_dir) {
                dirs.push((d, DropKind::Download, false));
            }
        }
        let healthy = self.watcher.as_ref().is_some_and(|(d, w)| *d == dirs && w.is_healthy());
        if !healthy {
            self.watcher = start_watcher(s, dirs.clone()).map(|w| (dirs, w));
        }
        let scale = bar_scale(s.bar_hwnd.load(Ordering::Acquire));
        self.store.set_thumb(ThumbSize::Card, scale);
        let shots = self.store.refresh(&shots_dir.to_string_lossy());
        let sig: Vec<_> = shots.iter().map(|i| (i.path.clone(), i.modified_epoch, i.size_bytes)).collect();
        if self.shots_sig.as_ref() != Some(&sig) {
            *s.shots.lock() = Arc::new(shots.to_vec());
            self.shots_sig = Some(sig);
            s.post(WM_APP_SHOTS);
        }
    }
}

fn slow_loop(s: Arc<Shared>) {
    let _com = Com::new(COINIT_MULTITHREADED);
    let mut shot_scan = ShotScan::new();
    let mut profiles = RtssProfiles::default();
    let mut cached_games: Arc<Vec<DiscoveredGame>> = Arc::default();
    let mut games_changed = false;
    let mut games_at: Option<Instant> = None;
    // Lazy: avoid spawning `schtasks.exe` or scanning 11 game storefronts at idle boot.
    let mut helper = HelperState::default();
    let mut helper_checked = false;
    let mut probe_at = Instant::now() + HELPER_PROBE_EVERY;
    let mut hz_at: Option<Instant> = None;
    let mut gaming_was_open = false;
    let mut next = Instant::now();
    while s.wait_slow(next) {
        diag::bump(Counter::WorkerWakeups);
        let now = Instant::now();
        if crate::frame::is_paused() {
            // Locked / display off: nothing to show; `aether-fast` kicks this loop on resume.
            next = now + SLOW_IDLE_EVERY;
            continue;
        }
        let cfg = s.config.lock().clone();
        let focused = s.game_focus() != GAME_FOCUS_NONE;
        let game = s.game.lock().clone();
        let playing = focused || game.active_game.is_some();
        let gaming_hub = s.hub_is(HubTab::Gaming);
        let gaming_opened = gaming_hub && !gaming_was_open;
        gaming_was_open = gaming_hub;
        let launcher_used = s.launcher_used.swap(false, Ordering::AcqRel);

        let approvals_pending = games_at.is_none() && !cfg.gaming.elevated_game_tasks.is_empty();
        if !playing && (gaming_opened || launcher_used || approvals_pending) && games_due(games_at, gaming_opened, launcher_used) {
            let found = aether_games::discover_games(&cfg.gaming);
            let updated_games = *cached_games != found;
            games_changed |= updated_games;
            let first_scan = games_at.is_none();
            cached_games = Arc::new(found);
            games_at = Some(now);
            // Games in focus are named from discovery, never by opening their process.
            aether_system::app_identity::set_game_names(cached_games.iter().map(|g| (g.exe_name.as_str(), g.name.as_str())));
            let mut cat_to_publish = None;
            if let Some(mut e) = s.engine.try_lock() {
                if let Some(eng) = e.as_mut() {
                    eng.set_games((*cached_games).clone());
                    if updated_games || first_scan {
                        cat_to_publish = Some(eng.catalog());
                    }
                }
            }
            if let Some(cat) = cat_to_publish {
                s.publish_catalog(cat);
                s.post(WM_APP_ENGINE);
            }
        }
        if s.helper_stale.swap(false, Ordering::AcqRel) || (gaming_opened && !helper_checked) {
            helper = helper_state();
            helper_checked = true;
            profiles.invalidate();
            probe_at = now + HELPER_PROBE_EVERY;
        } else if helper_checked && !playing && now >= probe_at {
            helper = probe_helper(helper);
            probe_at = now + HELPER_PROBE_EVERY;
        }

        let stale_hz = hz_at.is_none_or(|t| now.saturating_duration_since(t) >= REFRESH_HZ_EVERY);
        if s.refresh_hz.load(Ordering::Acquire) == 0 || gaming_opened || stale_hz {
            s.refresh_hz.store(aether_games::primary_refresh_hz().max(1), Ordering::Release);
            hz_at = Some(now);
        }
        let hz = s.refresh_hz.load(Ordering::Acquire);
        let cap = cfg
            .gaming
            .default_fps_cap
            .unwrap_or_else(|| aether_games::recommended_fps_cap(hz, cfg.gaming.auto_cap_margin_hz));

        // RTSS profiles (mtime-gated) and hooked apps only while someone looks at them.
        let prev = s.game_state.lock().clone();
        let mut rtss = if gaming_hub || game.active_game.is_some() || prev.rtss == RtssLive::default() {
            let mut live = profiles.read(&cfg.game_executables);
            if game.rtss_running && (gaming_hub || game.active_game.is_some()) {
                live.hooked = aether_system::read_rtss_apps();
            }
            live
        } else {
            prev.rtss.clone()
        };
        rtss.running = game.rtss_running;
        rtss.installed |= game.rtss_running;
        rtss.helper = helper;
        let mut pacing = s.frame_stats.lock().as_ref().clone();
        pacing.target_cap_fps = live_cap(&rtss);
        let ready = helper == HelperState::Ready;
        // Compare the cheap parts first: the discovered list is only copied when something moved.
        let same = !games_changed
            && prev.status == *game
            && prev.pacing == pacing
            && prev.display_refresh_hz == hz
            && prev.recommended_cap_fps == cap
            && prev.elevated_helper_available == ready
            && prev.rtss == rtss;
        if !same {
            let discovered = if games_changed { (*cached_games).clone() } else { prev.discovered.clone() };
            games_changed = false;
            let gs = GameState {
                status: game.as_ref().clone(),
                discovered,
                pacing,
                display_refresh_hz: hz,
                recommended_cap_fps: cap,
                elevated_helper_available: ready,
                rtss,
            };
            if publish(&s.game_state, gs) {
                s.post(WM_APP_GAMES);
            }
        }

        let wake = shot_scan.tick(&s, &cfg, focused);
        let every = slow_every(playing, gaming_hub);
        next = wake.map_or(now + every, |w| w.min(now + every));
    }
}

/// Slow loop cadence: 3 s while a game runs or the Gaming hub is open, else 10 s.
fn slow_every(playing: bool, gaming_hub: bool) -> Duration {
    if playing || gaming_hub {
        SLOW_GAME_EVERY
    } else {
        SLOW_IDLE_EVERY
    }
}

/// Notification text for a finished Pomodoro phase (given the phase just entered).
pub fn phase_message(entered: PomodoroPhase) -> &'static str {
    match entered {
        PomodoroPhase::Break => "Focus session complete. Take a break.",
        PomodoroPhase::Idle => "Break over. Ready for the next session.",
        PomodoroPhase::Focus => "Focus session started.",
    }
}

/// Clipboard history thumbnail size for an image of `w`×`h` (fits 320×180, never upscales).
pub fn clip_thumb_dims(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0);
    }
    let s = (320.0 / w as f32).min(180.0 / h as f32).min(1.0);
    (((w as f32 * s).round() as u32).max(1), ((h as f32 * s).round() as u32).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{AudioDeviceItem, VpnEntry};

    #[test]
    fn only_unique_approved_launchers_redirect() {
        let mut game = DiscoveredGame {
            id: "one".into(), exe_path: "game.exe".into(), launcher_exe: "studio.exe".into(),
            requires_admin: true, kernel_anticheat: true, prefer_direct_exe: true, ..Default::default()
        };
        let mut cfg = aether_types::GamingConfig::default();
        assert!(game_target(&[game.clone()], &cfg, "studio.exe").is_none());
        cfg.elevated_game_tasks.push(aether_types::ElevatedGameTask {
            game_id: game.id.clone(), name: "One".into(), task: "one".into(), exe_path: game.exe_path.clone(),
        });
        assert!(game_target(&[game.clone()], &cfg, "STUDIO.EXE").is_some());
        assert!(game_target(&[game.clone(), game.clone()], &cfg, "studio.exe").is_none());
        game.launcher = aether_types::GameLauncherKind::PerfectWorld;
        game.install_dir = r"C:\Games".into();
        game.working_dir = r"C:\Games\Region".into();
        assert!(game_target(&[game.clone()], &cfg, r"C:\Games\Region\studio.exe").is_some());
        assert!(game_target(&[game.clone()], &cfg, r"C:\Other\studio.exe").is_none());
        game.prefer_direct_exe = false;
        assert!(game_target(&[game], &cfg, "studio.exe").is_none());
    }

    #[test]
    fn game_menus_find_the_game_behind_a_tile() {
        let make = |id: &str, dir: &str, exe: &str, launcher: &str| DiscoveredGame {
            id: id.into(), install_dir: dir.into(), exe_path: format!(r"{dir}\{exe}"), launcher_exe: launcher.into(),
            prefer_direct_exe: true, ..Default::default()
        };
        let games = [
            make("a", r"C:\Games\A", r"Client\a.exe", r"C:\Games\A\launcher.exe"),
            make("b", r"C:\Hub\games\B", "b.exe", r"C:\Hub\launcher.exe"),
            make("c", r"C:\Hub\games\C", "c.exe", r"C:\Hub\launcher.exe"),
        ];
        let id = |exe: &str, launcher: bool| game_of(&games, exe, launcher).map(|g| g.id.as_str());
        assert_eq!(id(r"c:\games\a\CLIENT\a.exe", false), Some("a"));
        assert_eq!(id(r"C:\Games\A\Client\Win64\Sub.exe", false), Some("a"), "the window may be another program");
        assert_eq!(id(r"C:\Games\A\launcher.exe", true), Some("a"), "pinned launcher");
        assert_eq!(id(r"C:\Games\A\launcher.exe", false), None, "open launcher window");
        assert_eq!(id(r"C:\Games\A\3.1\launcher_main.exe", false), None);
        assert_eq!(id(r"C:\Hub\launcher.exe", true), None, "shared launcher");
        assert_eq!(id(r"C:\Games\AB\x.exe", false), None, "folder with the same start");
        assert_eq!((id("", true), id("a.exe", true)), (None, None));
    }

    #[test]
    fn game_menus_offer_what_a_click_does_not_do() {
        let mut game = DiscoveredGame {
            id: "hoyoplay:hk4e_global".into(), install_dir: r"C:\Hub\games\B".into(), exe_path: r"C:\Hub\games\B\b.exe".into(),
            launcher_exe: r"C:\Hub\launcher.exe".into(), prefer_direct_exe: true, requires_admin: true, kernel_anticheat: true,
            ..Default::default()
        };
        let other = DiscoveredGame { id: "hoyoplay:nap_global".into(), exe_path: r"C:\Hub\games\C\c.exe".into(), install_dir: r"C:\Hub\games\C".into(), ..game.clone() };
        let mut cfg = aether_types::GamingConfig::default();
        let labels = |games: &[DiscoveredGame], cfg: &aether_types::GamingConfig, opened, windows: &[&str]| {
            choices_for(games, cfg, opened, windows).into_iter().map(|(l, _)| l).collect::<Vec<_>>()
        };
        let both = ["Open launcher", "Always open launcher"];
        let hub = [game.clone(), other];
        assert_eq!(labels(&hub, &cfg, (r"C:\Hub\games\B\b.exe", ""), &[]), both, "started directly");
        assert_eq!(labels(&hub, &cfg, ("", ""), &[r"C:\Hub\games\B\b.exe"]), both, "running");
        // Its shortcut opens the shared launcher already.
        assert_eq!(labels(&hub, &cfg, (r"C:\Hub\launcher.exe", "--game=hk4e_global"), &[]), ["Start without launcher"]);
        assert!(labels(&hub, &cfg, (r"C:\Hub\launcher.exe", ""), &[]).is_empty(), "the launcher itself");
        // A launcher shortcut that is redirected to the approved game starts it directly.
        game.id = "kuro:wuwa".into();
        let alone = [game.clone()];
        assert_eq!(labels(&alone, &cfg, (r"C:\Hub\launcher.exe", ""), &[]), ["Start without launcher"]);
        cfg.elevated_game_tasks.push(aether_types::ElevatedGameTask {
            game_id: game.id.clone(), name: "B".into(), task: "b".into(), exe_path: game.exe_path.clone(),
        });
        assert_eq!(labels(&alone, &cfg, (r"C:\Hub\launcher.exe", ""), &[]), both);
        assert_eq!(labels(&alone, &cfg, (r"C:\Hub\launcher.exe", "--game Aki"), &[]), ["Start without launcher"]);
        assert!(labels(&alone, &cfg, (r"C:\Windows\notepad.exe", ""), &[]).is_empty());
    }

    #[test]
    #[ignore = "read-only check of installed games and current profile"]
    fn validate_live_game_approvals() {
        let profile = aether_config::load_readonly().config;
        let shared = Shared::new(profile.clone());
        let cfg = profile.gaming;
        let games = aether_games::discover_games(&cfg);
        if let Some(paths) = std::env::var_os("SNOW_CHECK_GAME_SHORTCUTS") {
            for path in std::env::split_paths(&paths) {
                let plan = approved_game_plan(&shared, &path.to_string_lossy()).expect("shortcut has an approval");
                aether_games::launch::validate_task(&plan).unwrap();
                println!("Verified {} -> {}", path.display(), plan.name);
            }
        }
        for task in &cfg.elevated_game_tasks {
            let game = game_target(&games, &cfg, &task.exe_path).expect("approved game discovered");
            let plan = aether_games::plan_launch(game, &cfg);
            println!("{}: {} / {}", game.name, plan.describe(), game.launcher_exe);
            aether_games::launch::validate_task(&plan).unwrap();
            let cold = approved_game_plan(&shared, &task.exe_path).expect("cold pin");
            assert_eq!(cold, plan);
            if let Some(shortcut) = profile.dock.window_exes.iter().find(|(_, exe)| exe.eq_ignore_ascii_case(&task.exe_path)) {
                let shortcut_plan = approved_game_plan(&shared, shortcut.0).expect("approved shortcut");
                assert_eq!(shortcut_plan, plan);
                println!("Verified shortcut for {}", game.name);
            }
        }
    }

    #[test]
    fn clip_thumbs_fit_320x180_without_upscaling() {
        assert_eq!(clip_thumb_dims(1920, 1080), (320, 180));
        assert_eq!(clip_thumb_dims(1080, 1920), (101, 180));
        assert_eq!(clip_thumb_dims(100, 50), (100, 50));
        assert_eq!(clip_thumb_dims(4000, 10), (320, 1));
        assert_eq!(clip_thumb_dims(0, 10), (0, 0));
    }

    #[test]
    fn capture_text_names_downloads_and_sizes_stills() {
        let p = Path::new(r"C:\x\Screenshot 2026.png");
        assert_eq!(capture_text(DropKind::Screenshot, p, Some((2560, 1440)), 0), ("Screenshot saved".into(), "2560×1440".into()));
        let (t, m) = capture_text(DropKind::Download, Path::new(r"C:\d\setup.zip"), None, 2048);
        assert_eq!(t, "Download finished");
        assert!(m.starts_with("setup.zip · "), "{m}");
    }

    #[test]
    fn census_cadence_follows_focus_and_metrics() {
        assert_eq!(census_every(GAME_FOCUS_NONE, false, false), CENSUS_EVERY);
        assert_eq!(census_every(GAME_FOCUS_NONE, true, false), CENSUS_METRICS_EVERY);
        assert_eq!(census_every(GAME_FOCUS_NONE + 1, true, false), CENSUS_GAME_EVERY);
        assert_eq!(census_every(GAME_FOCUS_NONE, true, true), CENSUS_PAUSED_EVERY);
        assert_eq!((CENSUS_EVERY, CENSUS_METRICS_EVERY, CENSUS_GAME_EVERY, CENSUS_PAUSED_EVERY), (
            Duration::from_secs(60),
            Duration::from_secs(2),
            Duration::from_secs(5),
            Duration::from_secs(60)
        ));
    }

    #[test]
    fn idle_cadences_back_off() {
        let (fast, game, idle) = (Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(15));
        assert_eq!(metrics_every(GAME_FOCUS_NONE, true, false), fast);
        assert_eq!(metrics_every(GAME_FOCUS_NONE, false, false), idle);
        assert_eq!(metrics_every(GAME_FOCUS_FULLSCREEN, true, false), game);
        assert_eq!(metrics_every(GAME_FOCUS_NONE, true, true), idle, "paused");
        assert_eq!(slow_every(false, false), Duration::from_secs(30));
        assert_eq!(slow_every(true, false), Duration::from_secs(3));
        assert_eq!(slow_every(false, true), Duration::from_secs(3));
    }

    #[test]
    fn bar_metrics_key_tracks_only_what_the_bar_draws() {
        let mut cfg = Config::default();
        for m in &mut cfg.bar_layout.modules {
            m.visible = false;
        }
        let mut snap = SystemSnapshot::default();
        snap.cpu.usage_pct = 12.2;
        let hidden = BarMetricsKey::of(&snap, &cfg);
        snap.cpu.usage_pct = 47.9;
        snap.network.rx_bytes_per_sec = 9 << 20;
        assert_eq!(BarMetricsKey::of(&snap, &cfg), hidden, "hidden modules never repaint the bar");
        snap.audio.muted = !snap.audio.muted;
        assert_ne!(BarMetricsKey::of(&snap, &cfg), hidden, "volume / mute always do");
        assert!(!bar_shows_live_metrics(&cfg, false));

        if let Some(m) = cfg.bar_layout.modules.iter_mut().find(|m| m.id == BarModuleId::Cpu) {
            m.visible = true;
            assert!(bar_shows_live_metrics(&cfg, false));
            let a = BarMetricsKey::of(&snap, &cfg);
            snap.cpu.usage_pct = 48.2;
            assert_eq!(BarMetricsKey::of(&snap, &cfg), a, "same rounded percent");
            snap.cpu.usage_pct = 49.0;
            assert_ne!(BarMetricsKey::of(&snap, &cfg), a);
        }
    }

    #[test]
    fn config_edits_arm_the_flush_deadline_and_pomodoro_wakes_the_fast_loop() {
        let s = Shared::new(Config::default());
        let _ = s.config_store.lock().config().clone();
        assert!(!s.config_kick.load(Ordering::Acquire), "reads never arm");
        s.config_store.lock().update(|c| c.pomodoro_focus_mins = 31);
        assert!(s.config_kick.swap(false, Ordering::AcqRel));
        assert!(s.fast_kick.swap(false, Ordering::AcqRel));
        s.flush_config_now(false);
        assert!(!s.config_kick.load(Ordering::Acquire), "the fast loop's own flush never re-arms");
        let _ = s.pomodoro_snapshot();
        assert!(!s.fast_kick.load(Ordering::Acquire));
        s.pomodoro.lock().toggle_pause();
        assert!(s.fast_kick.swap(false, Ordering::AcqRel));
        assert!(s.pomodoro_snapshot().running);
        assert!(s.wait_fast(Instant::now() + Duration::from_millis(5)));
        s.kick_fast();
        let begun = Instant::now();
        assert!(s.wait_fast(Instant::now() + Duration::from_secs(30)));
        assert!(begun.elapsed() < Duration::from_secs(5), "a kick ends the wait");
        assert!(current().is_none(), "unit tests never publish the process-wide state");
    }

    #[test]
    fn game_discovery_runs_at_start_on_gaming_and_when_stale() {
        assert!(games_due(None, false, false), "startup");
        let fresh = Some(Instant::now());
        assert!(!games_due(fresh, false, false));
        assert!(!games_due(fresh, false, true), "launcher use only rescans a stale library");
        assert!(games_due(fresh, true, false), "Gaming hub opened");
        if let Some(old) = Instant::now().checked_sub(GAMES_LAUNCHER_STALE + Duration::from_secs(1)) {
            assert!(games_due(Some(old), false, true));
            assert!(!games_due(Some(old), false, false));
        }
        if let Some(older) = Instant::now().checked_sub(GAMES_IDLE_EVERY + Duration::from_secs(1)) {
            assert!(games_due(Some(older), false, false), "idle refresh");
        }
    }

    #[test]
    fn network_only_when_someone_looks() {
        let s = Shared::new(Config::default());
        let mut cfg = Config::default();
        for m in &mut cfg.bar_layout.modules {
            if m.id == BarModuleId::Network {
                m.visible = false;
            }
        }
        assert!(!network_wanted(&s, &cfg));
        s.set_open_hub(Some(HubTab::Network));
        assert!(network_wanted(&s, &cfg));
        s.set_open_hub(Some(HubTab::Metrics));
        assert!(network_wanted(&s, &cfg));
        s.set_open_hub(None);
        if let Some(m) = cfg.bar_layout.modules.iter_mut().find(|m| m.id == BarModuleId::Network) {
            m.visible = true;
            assert!(network_wanted(&s, &cfg));
        }
        assert_eq!(exe_file_name(r"C:\Program Files\LocalSend\localsend_app.exe"), "localsend_app.exe");
        assert_eq!(live_cap(&RtssLive { global_limit: Some(140.6), ..Default::default() }), Some(141));
        assert_eq!(live_cap(&RtssLive { global_limit: Some(0.0), ..Default::default() }), None);
    }

    #[test]
    fn sleep_until_honours_deadline_and_shutdown() {
        let s = Shared::new(Config::default());
        assert!(s.sleep_until(Instant::now() + Duration::from_millis(5)));
        let s2 = s.clone();
        let t = std::thread::spawn(move || s2.sleep_until(Instant::now() + Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(20));
        let begun = Instant::now();
        s.shutdown();
        assert!(!t.join().unwrap());
        assert!(begun.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn jobs_after_shutdown_are_dropped() {
        let s = Shared::new(Config::default());
        s.shutdown();
        s.run(|| Ok("never".into()));
        assert!(s.results.lock().is_empty());
    }

    fn wait_for(mut done: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn idle_lanes_tick_only_on_demand_and_run_tasks_in_order() {
        let s = Shared::new(Config::default());
        let ticks = Arc::new(AtomicU64::new(0));
        let t = ticks.clone();
        start_lane("test", &s, &s.files_lane, |_| (), move |_, _| {
            t.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert!(wait_for(|| ticks.load(Ordering::SeqCst) == 1));
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(ticks.load(Ordering::SeqCst), 1, "no polling while idle");
        s.files_lane.run(true, |_, _| Ok("a".into()));
        s.files_lane.quiet(|_, _| Ok(()));
        s.files_lane.quiet(|_, _| Err("b".into()));
        assert!(wait_for(|| s.results.lock().len() == 2));
        let r = s.results.lock();
        assert_eq!(r[0].result, Ok("a".to_string()));
        assert!(r[0].loud);
        assert_eq!(r[1].result, Err("b".to_string()));
    }

    #[test]
    fn volume_requests_coalesce() {
        let s = Shared::new(Config::default());
        for pct in [10, 20, 30] {
            s.set_volume(VolTarget::Session("x".into()), pct);
        }
        s.set_volume(VolTarget::Session("y".into()), 5);
        let p = s.pending_volumes.lock();
        assert_eq!(*p, vec![(VolTarget::Session("x".into()), 30), (VolTarget::Session("y".into()), 5)]);
    }

    #[test]
    fn open_hub_tracks_exactly_one_tab() {
        let s = Shared::new(Config::default());
        assert!(HubTab::ALL.iter().all(|t| !s.hub_is(*t)));
        s.set_open_hub(Some(HubTab::Audio));
        assert!(s.hub_is(HubTab::Audio) && !s.hub_is(HubTab::Metrics));
        s.set_open_hub(None);
        assert!(!s.hub_is(HubTab::Audio));
    }

    #[test]
    fn publish_detects_changes() {
        let slot = Mutex::new(Arc::new(1));
        assert!(!publish(&slot, 1));
        assert!(publish(&slot, 2));
        assert_eq!(**slot.lock(), 2);
    }

    #[test]
    fn launcher_offers_vpns_and_other_outputs() {
        let vpn = VpnSnapshot {
            entries: vec![VpnEntry { id: "ras:home".into(), name: "Homelab".into(), ..Default::default() }],
            ..Default::default()
        };
        let dev = |id: &str, name: &str, is_default| AudioDeviceItem {
            id: id.into(),
            name: name.into(),
            is_default,
            ..Default::default()
        };
        let mixer = AudioMixerSnapshot {
            outputs: vec![dev("1", "The Executive", false), dev("2", "Executive Desk", true)],
            ..Default::default()
        };
        let items = connected_items("homelab", &vpn, &mixer);
        assert_eq!(items[0].action, LauncherAction::VpnToggle("ras:home".into()));
        let items = connected_items("the executive", &vpn, &mixer);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].action, LauncherAction::SwitchAudioOutput("1".into()));
        assert!(connected_items("> homelab", &vpn, &mixer).is_empty());
        assert!(connected_items("h", &vpn, &mixer).is_empty());
    }

    #[test]
    fn phase_messages() {
        assert!(phase_message(PomodoroPhase::Break).contains("break"));
        assert!(phase_message(PomodoroPhase::Idle).contains("over"));
    }

    #[test]
    fn helper_replies_map_to_outcomes() {
        assert_eq!(helper_reply(r#"{"ok":true,"message":"Global 141"}"#), Ok("Global 141".into()));
        assert_eq!(helper_reply(r#"{"ok":false,"message":"bad"}"#), Err("bad".into()));
        assert!(helper_reply("not json").is_err());
    }

    #[test]
    fn live_cap_comes_from_the_rtss_profile() {
        let mut live = aether_types::RtssLive::default();
        assert_eq!(live_cap(&live), None);
        live.global_limit = Some(0.0);
        assert_eq!(live_cap(&live), None, "uncapped");
        live.global_limit = Some(59.94);
        assert_eq!(live_cap(&live), Some(60));
        live.global_limit = Some(f32::NAN);
        assert_eq!(live_cap(&live), None);
    }

    #[test]
    fn fx_fetch_falls_back_through_sources_in_order() {
        let er = r#"{"result":"success","time_last_update_unix":1800000000,"rates":{}}"#;
        let mut seen = Vec::new();
        let r = fetch_fx(|url| {
            seen.push(url.to_string());
            if url == fx::SOURCES[0] {
                Ok(er.as_bytes().to_vec())
            } else {
                Err("offline".into())
            }
        });
        assert!(r.is_err(), "too few rates is rejected");
        assert_eq!(seen, fx::SOURCES.map(str::to_string).to_vec());

        let base = FxTable::baseline();
        let rates: serde_json::Map<String, serde_json::Value> =
            base.rates.iter().map(|(k, v)| (k.to_ascii_lowercase(), serde_json::json!(v))).collect();
        let body = serde_json::json!({ "date": "2026-11-30", "usd": rates }).to_string();
        let table = fetch_fx(|url| {
            if url == fx::SOURCES[1] {
                Ok(body.clone().into_bytes())
            } else {
                Err("offline".into())
            }
        })
        .unwrap();
        assert!(!table.is_baseline());
        assert_eq!(table.rates.get("USD"), Some(&1.0));
    }

    #[test]
    fn translation_patch_replaces_only_the_placeholder() {
        let req = translate::parse("tr hello to ja", "en").unwrap();
        let other = LauncherItem {
            title: "Hello app".into(),
            subtitle: String::new(),
            category: LauncherCategory::App,
            score: 10,
            action: LauncherAction::CopyText("x".into()),
        };
        let base = vec![translate::pending_item(&req), translate::open_item(&req), other.clone()];
        let t = translate::Translation { text: "こんにちは".into(), detected: Some("en".into()) };

        let (mut items, mut answer) = (base.clone(), Some(translate::answer(&req, None)));
        apply_translation(&mut items, &mut answer, &req, Some(&t));
        assert_eq!(items[0], translate::done_item(&req, &t));
        assert_eq!(items[1..], base[1..]);
        let a = answer.unwrap();
        assert!(!a.pending);
        assert_eq!(a.result, "こんにちは");

        let (mut items, mut answer) = (base.clone(), Some(translate::answer(&req, None)));
        apply_translation(&mut items, &mut answer, &req, None);
        assert_eq!(items, base[1..].to_vec(), "failure keeps the browser fallback row");
        assert!(answer.is_none());
    }

    #[test]
    fn web_patches_respect_generation_and_unread_results() {
        let s = Shared::new(Config::default());
        let item = |t: &str| LauncherItem {
            title: t.into(),
            subtitle: String::new(),
            category: LauncherCategory::App,
            score: 1,
            action: LauncherAction::CopyText(String::new()),
        };
        s.search_generation.store(3, Ordering::Release);
        // Stale generation: dropped.
        s.publish_patch(2, vec![item("old")], None);
        assert!(s.search_results.lock().is_none());
        // First result already consumed: a real patch.
        s.publish_patch(3, vec![item("a")], None);
        assert!(s.search_results.lock().as_ref().is_some_and(|r| r.patch && r.generation == 3));
        // Unread full result of the same generation stays a full update.
        *s.search_results.lock() = Some(SearchResults { generation: 3, items: None, answer: None, patch: false });
        s.publish_patch(3, vec![item("b")], None);
        let r = s.search_results.lock().take().unwrap();
        assert!(!r.patch);
        assert_eq!(r.items.unwrap()[0].title, "b");
        // An unread older generation is replaced by a full update.
        *s.search_results.lock() = Some(SearchResults { generation: 2, items: None, answer: None, patch: false });
        s.publish_patch(3, vec![item("c")], None);
        assert!(!s.search_results.lock().as_ref().unwrap().patch);
    }

    #[test]
    fn translate_debounce_drops_superseded_queries_before_fetching() {
        let s = Shared::new(Config::default());
        start_lane("test-web", &s, &s.web_lane, |_| WebCache::default(), |_, _| None);
        let req = translate::parse("tr hello to ja", "en").unwrap();
        let generation = s.search_generation.fetch_add(1, Ordering::AcqRel) + 1;
        *s.last_items.lock() = (generation, vec![translate::pending_item(&req)], Some(translate::answer(&req, None)));
        s.translate(generation, req.clone());
        // A newer keystroke lands inside the 220 ms window.
        s.search_generation.fetch_add(1, Ordering::AcqRel);
        std::thread::sleep(Duration::from_millis(translate::DEBOUNCE_MS + 120));
        assert!(s.search_results.lock().is_none(), "superseded lookup never publishes");
        assert_eq!(s.last_items.lock().1, vec![translate::pending_item(&req)]);
        s.shutdown();
    }

    #[test]
    fn image_history_entries_become_png_and_dib_payloads() {
        assert!(image_clip_payload(&[]).is_none());
        let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let p = image_clip_payload(&png).unwrap();
        assert!(p.paths.is_empty() && p.self_tag);
        assert_eq!(p.png.as_deref(), Some(png.as_slice()));
        assert!(p.dibv5.is_some());
        use crate::ole_drag::ClipFormat;
        assert_eq!(p.formats(), vec![ClipFormat::DibV5, ClipFormat::Png, ClipFormat::SelfTag]);
        let junk = image_clip_payload(b"not a png").unwrap();
        assert!(junk.dibv5.is_none() && junk.png.is_some());
    }

    #[test]
    fn wm_app_constants_are_unique() {
        let ids = [
            WM_APP_TRAY,
            WM_APP_APPBAR,
            WM_APP_METRICS,
            WM_APP_SHOTS,
            WM_APP_GAME,
            WM_APP_ENGINE,
            WM_APP_POMODORO,
            WM_APP_TASK_DONE,
            WM_APP_REDRAW,
            WM_APP_DISMISS,
            WM_APP_AI,
            WM_APP_NET,
            WM_APP_FILES,
            WM_APP_AUDIO,
            WM_APP_SEARCH,
            WM_APP_LAUNCHED,
            WM_APP_WIN_START,
            WM_APP_DOCK,
            WM_APP_CLIPBOARD,
            WM_APP_GAMES,
            WM_APP_SETTINGS,
            WM_APP_TRAY_MENU,
            WM_APP_HUB_MENU,
            WM_APP_DOCK_MENU,
            WM_APP_DOCK_ICONS,
            WM_APP_DOCK_REVEAL,
            WM_APP_LAUNCHER_MENU,
            WM_APP_SETTINGS_MENU,
            WM_APP_LAUNCHER_ICONS,
            WM_APP_DOCK_EVENT,
            WM_APP_WIN_S,
        ];
        let set: std::collections::HashSet<u32> = ids.iter().copied().collect();
        assert_eq!(set.len(), ids.len(), "duplicate WM_APP_* constant id");
    }
}
