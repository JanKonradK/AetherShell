//! Fast and slow background polling loops, frame-pacing feed, RTSS profiles, and screenshot scanning.

use super::*;

// ---- Pollers -------------------------------------------------------------------------------

/// `aether-fast`: Pomodoro, config flush, census, frame feed and metrics. Every job has its own
/// deadline and the loop sleeps until the earliest one (or a [`Shared::kick_fast`]); nothing polls.
pub(super) fn fast_loop(s: Arc<Shared>) {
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
pub(super) fn bar_shows_live_metrics(cfg: &Config, gaming_active: bool) -> bool {
    use BarModuleId::{Cpu, Gaming, Gpu, Network, Ram};
    cfg.bar_layout.modules.iter().any(|m| {
        m.visible
            && (matches!(m.id, Cpu | Ram | Gpu | Network)
                || (gaming_active && m.id == Gaming))
    })
}

/// Metrics cadence: game in focus 5 s; someone looks 2 s; else (and while paused) 10 s.
pub(super) fn metrics_every(focus: u8, live: bool, paused: bool) -> Duration {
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
pub(super) struct BarMetricsKey {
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
    pub(super) fn of(snap: &SystemSnapshot, cfg: &Config) -> Self {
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
pub(super) fn census_every(focus: u8, metrics_open: bool, paused: bool) -> Duration {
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
pub(super) fn network_wanted(s: &Shared, cfg: &Config) -> bool {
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
pub(super) fn exe_file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// RTSS frame-time ring → [`FramePacerMonitor`] at 1 Hz while a game runs; publishes
/// `Shared.frame_stats` and `GameState.pacing`.
#[derive(Default)]
pub(super) struct PacingFeed {
    reader: RtssReader,
    monitor: FramePacerMonitor,
    /// Live `(fps, frame time ms)` of the tracked entry.
    live: Option<(Option<f32>, Option<f32>)>,
    active: bool,
}

impl PacingFeed {
    pub(super) fn tick(&mut self, s: &Shared) {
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
pub(super) fn helper_reply(line: &str) -> Result<String, String> {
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
pub(super) struct RtssProfiles {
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
pub(super) fn live_cap(live: &RtssLive) -> Option<u32> {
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
pub(super) fn games_due(last: Option<Instant>, gaming_opened: bool, launcher_used: bool) -> bool {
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
    let seen = Mutex::new(Vec::new());
    let on_event = move |ev: CaptureEvent| {
        events.shots_dirty.store(true, Ordering::Release);
        events.kick_slow();
        if ev.kind == DropKind::Screenshot && !is_new_shot(&ev.path, &mut seen.lock()) {
            return;
        }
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

/// Screenshots sorted into other folders keep the time they were taken: only one taken just now,
/// and seen for the first time, is announced.
pub(super) fn is_new_shot(path: &Path, seen: &mut Vec<(std::time::SystemTime, u64)>) -> bool {
    const FRESH: Duration = Duration::from_secs(120);
    let Some((created, size)) = std::fs::metadata(path).ok().and_then(|m| Some((m.created().ok()?, m.len()))) else { return true };
    if created.elapsed().is_ok_and(|age| age > FRESH) || seen.contains(&(created, size)) {
        return false;
    }
    seen.retain(|(t, _)| t.elapsed().map_or(true, |age| age <= FRESH));
    seen.push((created, size));
    true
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
pub(super) fn capture_text(kind: DropKind, path: &Path, dims: Option<(u32, u32)>, bytes: u64) -> (String, String) {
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
pub(super) struct ShotScan {
    store: ScreenshotStore,
    watcher: Option<(Vec<(PathBuf, DropKind, bool)>, FolderWatcher)>,
    scanned_at: Option<Instant>,
    dirty_since: Option<Instant>,
    shots_sig: Option<Vec<(String, u64, u64)>>,
}

impl ShotScan {
    pub(super) fn new() -> Self {
        Self {
            store: ScreenshotStore::with_thumb(ThumbSize::Card, 1.0),
            watcher: None,
            scanned_at: None,
            dirty_since: None,
            shots_sig: None,
        }
    }

    /// Rescans when due; returns the next instant it wants to run (debounce end).
    pub(super) fn tick(&mut self, s: &Arc<Shared>, cfg: &Config, focused_game: bool) -> Option<Instant> {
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
            // With its subfolders: some tools keep one folder a month.
            dirs.push((shots_dir.clone(), DropKind::Screenshot, true));
        }
        // Opt-in Downloads watch: "Download finished" cards and the badge of the Dock's Downloads.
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
        let newest = aether_files::scanner::list_media_tree(&shots_dir, 4 * aether_system::screenshots::MAX_ITEMS);
        let shots = self.store.refresh(newest.into_iter().map(|e| (e.path.into(), e.modified_epoch, e.size_bytes)).collect());
        let sig: Vec<_> = shots.iter().map(|i| (i.path.clone(), i.modified_epoch, i.size_bytes)).collect();
        if self.shots_sig.as_ref() != Some(&sig) {
            *s.shots.lock() = Arc::new(shots.to_vec());
            self.shots_sig = Some(sig);
            s.post(WM_APP_SHOTS);
        }
    }
}

pub(super) fn slow_loop(s: Arc<Shared>) {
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
pub(super) fn slow_every(playing: bool, gaming_hub: bool) -> Duration {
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

