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
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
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
/// Maximum queued tasks per worker lane; protects memory and keeps UI sends non-blocking.
const LANE_QUEUE_CAP: usize = 64;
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


mod lane;
mod lanes;
mod pollers;
mod v5;
#[cfg(test)]
mod tests;

pub use lane::{Lane, Outcome};
pub use pollers::{clip_thumb_dims, phase_message};
pub use v5::V5;
pub(crate) use lanes::{approved_game_plan, game_choices, game_choices_of_target, run_game_command};
pub(crate) use pollers::request_elevated_rtss_cap;
use lane::*;
use lanes::*;
use pollers::*;
use v5::*;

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
pub const POP_DATA_RECENT: usize = 1;
pub const POP_DATA_TRAY: usize = 2;
pub const POP_DATA_SOUND: usize = 3;
pub const POP_DATA_SHELF: usize = 4;
pub const POP_DATA_FOLDER: usize = 5;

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
    /// v5.1: popover owner window woken with `MSG_DATA` (Recent, Background apps).
    pop_owner: Mutex<Option<(isize, u32)>>,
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
    /// See [`Shared::set_plan_settled`].
    plan_settled: AtomicBool,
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
            plan_settled: AtomicBool::new(false),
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

    pub fn notify_pop(&self, code: usize) {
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
            if s.search_generation.load(Ordering::Acquire) != generation {
                return None; // typed on meanwhile: the newer query answers
            }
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
        match self.flush_config(force) {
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
            _ => {}
        }
    }

    /// Writes pending edits now and tells how it went. A settled desktop change leaves
    /// `preset_pending.toml` only once the config that holds its result is on disk.
    pub fn flush_config(&self, force: bool) -> Result<FlushStatus, String> {
        // Quiet: a conflict keeps the store dirty, and must not re-arm the deadline by itself.
        let mut store = self.config_store.quiet();
        let status = store.flush(force)?;
        if status == FlushStatus::Written {
            diag::bump(Counter::ConfigFlushes);
        }
        if matches!(status, FlushStatus::Written | FlushStatus::Clean) && self.plan_settled.swap(false, Ordering::AcqRel) {
            let cleared = aether_config::clear_pending();
            if cleared.is_err() {
                self.plan_settled.store(true, Ordering::Release);
            }
            cleared?;
        }
        Ok(status)
    }

    /// The desktop change on record reached its end: [`Self::flush_config`] may drop the record.
    /// `false` while a new change is being applied or waits for Keep.
    pub fn set_plan_settled(&self, settled: bool) {
        self.plan_settled.store(settled, Ordering::Release);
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
        if !aether_ai::has_accounts(&cfg) {
            return None;
        }
        collect_ai(c, s);
        Some(AI_EVERY)
    });
    configure_lane("aether-net", shared, &shared.net_lane, new_net, net_tick);
    configure_lane("aether-files", shared, &shared.files_lane, |_| (), files_tick);
    configure_lane("aether-v5", shared, &shared.v5_lane, new_v5, v5_tick);
    // Kick only lanes whose features are actually configured/visible on the bar.
    if aether_ai::has_accounts(&cfg) {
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



/// Shared state once the workers run (`None` in unit tests).
pub fn live() -> Option<&'static Arc<Shared>> {
    LIVE.get()
}

static LIVE: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();
