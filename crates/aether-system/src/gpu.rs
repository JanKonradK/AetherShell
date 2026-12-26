//! Zero-injection GPU utilization, dedicated VRAM, and frame-pacing telemetry.
//!
//! GPU load / VRAM come from the kernel graphics statistics (`gpu_kmt`, gdi32 only); PDH
//! `\GPU Engine(*)` counters are a fallback opened **once** and never re-opened. Live FPS comes
//! from the persistent RTSS mapping (`rtss_shm`). PresentMon is never started while the
//! `RTSSSharedMemoryV2` mapping exists, and otherwise only with `presentmon_fallback` after RTSS
//! has been absent for 10 s. A stale RTSS entry keeps its last values (paused) and never switches
//! tiers. No vendor GPU driver DLL is ever loaded into the shell.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aether_types::{GpuTelemetry, RtssHookedApp};
use parking_lot::Mutex;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_FMT_LARGE, PDH_HCOUNTER,
    PDH_HQUERY, PDH_MORE_DATA,
};

use crate::census::Census;
use crate::gpu_kmt::KmtGpu;
use crate::rtss_shm::{self, FeedUpdate, RtssReader};

const PM_STOP_AFTER_IDLE: Duration = Duration::from_secs(15);
const FPS_WINDOW: Duration = Duration::from_millis(1250);
const ACTIVE_HOLD: Duration = Duration::from_secs(6);
/// RTSS must be absent this long before the optional PresentMon fallback may start.
const RTSS_ABSENT_BEFORE_PM: Duration = Duration::from_secs(10);

#[derive(Default)]
struct PdhGpu {
    query: Option<PDH_HQUERY>,
    util_counter: Option<PDH_HCOUNTER>,
    vram_counter: Option<PDH_HCOUNTER>,
    /// Opened once; a failed open is not retried.
    tried: bool,
    primed: bool,
    last_load: f32,
    last_top_pid: Option<u32>,
}

impl PdhGpu {
    fn open(&mut self) {
        self.close();
        // SAFETY: valid out-pointers; the query is closed in `close` and counters belong to it.
        unsafe {
            let mut q = PDH_HQUERY(std::ptr::null_mut());
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut q) != ERROR_SUCCESS.0 {
                return;
            }
            let mut util = PDH_HCOUNTER(std::ptr::null_mut());
            let mut vram = PDH_HCOUNTER(std::ptr::null_mut());
            let ok_u = PdhAddEnglishCounterW(
                q,
                w!(r"\GPU Engine(*)\Utilization Percentage"),
                0,
                &mut util,
            ) == ERROR_SUCCESS.0;
            let ok_v = PdhAddEnglishCounterW(
                q,
                w!(r"\GPU Adapter Memory(*)\Dedicated Usage"),
                0,
                &mut vram,
            ) == ERROR_SUCCESS.0;
            if ok_u || ok_v {
                let _ = PdhCollectQueryData(q);
                self.query = Some(q);
                self.util_counter = ok_u.then_some(util);
                self.vram_counter = ok_v.then_some(vram);
                self.primed = false;
            } else {
                let _ = PdhCloseQuery(q);
            }
        }
    }

    fn close(&mut self) {
        if let Some(q) = self.query.take() {
            // SAFETY: `take` hands the open query over, so it is closed once.
            unsafe {
                let _ = PdhCloseQuery(q);
            }
        }
        self.util_counter = None;
        self.vram_counter = None;
        self.primed = false;
    }

    /// Samples GPU utilization (%, busiest engine like Task Manager), busiest PID, and total
    /// dedicated VRAM bytes. The wildcard query is opened once and never re-opened; the first
    /// collection only primes the counters.
    fn sample(&mut self) -> (f32, Option<u32>, u64) {
        if !self.tried {
            self.tried = true;
            self.open();
            return (self.last_load, self.last_top_pid, self.sample_vram());
        }
        let Some(q) = self.query else {
            return (0.0, None, 0);
        };
        // SAFETY: `q` is open until `close`.
        unsafe {
            if PdhCollectQueryData(q) != ERROR_SUCCESS.0 {
                return (self.last_load, self.last_top_pid, 0);
            }
        }
        if !self.primed {
            self.primed = true;
            return (self.last_load, self.last_top_pid, self.sample_vram());
        }
        let (load, top_pid) = self.sample_util();
        self.last_load = load;
        self.last_top_pid = top_pid;
        let vram = self.sample_vram();
        (load, top_pid, vram)
    }

    fn sample_util(&self) -> (f32, Option<u32>) {
        let Some(c) = self.util_counter else {
            return (0.0, None);
        };
        let mut items: Vec<(String, f64)> = Vec::with_capacity(64);
        read_pdh_array(c, PDH_FMT_DOUBLE.0, |name, val| {
            // SAFETY: the counter was read in the format that fills this member of the union.
            let v = unsafe { val.Anonymous.doubleValue };
            items.push((name, v));
        });
        aggregate_engine_util(items)
    }

    fn sample_vram(&self) -> u64 {
        let Some(c) = self.vram_counter else {
            return 0;
        };
        let mut total = 0u64;
        read_pdh_array(c, PDH_FMT_LARGE.0, |_, val| {
            // SAFETY: the counter was read in the format that fills this member of the union.
            let v = unsafe { val.Anonymous.largeValue };
            if v > 0 {
                total = total.saturating_add(v as u64);
            }
        });
        total
    }
}

impl Drop for PdhGpu {
    fn drop(&mut self) {
        self.close();
    }
}

fn read_pdh_array(
    counter: PDH_HCOUNTER,
    fmt: u32,
    mut on_item: impl FnMut(String, &windows::Win32::System::Performance::PDH_FMT_COUNTERVALUE),
) {
    // SAFETY: the buffer has the byte size passed with it, and names inside it are read before it is dropped.
    unsafe {
        let mut bytes = 0u32;
        let mut count = 0u32;
        let rc = PdhGetFormattedCounterArrayW(
            counter,
            windows::Win32::System::Performance::PDH_FMT(fmt),
            &mut bytes,
            &mut count,
            None,
        );
        if rc != PDH_MORE_DATA || bytes == 0 {
            return;
        }
        let item_size = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>().max(1);
        let cap = (bytes as usize).div_ceil(item_size) + 4;
        let mut buf: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); cap];
        let mut actual_bytes = (cap * item_size) as u32;
        let rc2 = PdhGetFormattedCounterArrayW(
            counter,
            windows::Win32::System::Performance::PDH_FMT(fmt),
            &mut actual_bytes,
            &mut count,
            Some(buf.as_mut_ptr()),
        );
        if rc2 != ERROR_SUCCESS.0 {
            return;
        }
        for item in buf.iter().take((count as usize).min(buf.len())) {
            // 0 = PDH_CSTATUS_VALID_DATA, 1 = PDH_CSTATUS_NEW_DATA
            if item.FmtValue.CStatus > 1 {
                continue;
            }
            let name = item.szName.to_string().unwrap_or_default();
            on_item(name, &item.FmtValue);
        }
    }
}

/// Extracts `<N>` from PDH GPU engine instance names like `pid_15356_luid_0x0_phys_0_eng_0_engtype_3D`.
pub fn parse_pdh_pid(instance: &str) -> Option<u32> {
    let rest = instance.strip_prefix("pid_").or_else(|| instance.find("pid_").map(|i| &instance[i + 4..]))?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { None } else { digits.parse().ok() }
}

/// Splits a PDH GPU engine instance into `(pid, physical_engine_key)`.
///
/// `pid_15356_luid_0x0_0x8e7f31_phys_0_eng_0_engtype_3D` → `(Some(15356), "luid_0x0_0x8e7f31_phys_0_eng_0_engtype_3D")`.
/// Instances without a `pid_<N>_` segment use the whole name as the engine key.
pub fn split_engine_instance(instance: &str) -> (Option<u32>, &str) {
    let Some(i) = instance.find("pid_") else {
        return (None, instance);
    };
    let rest = &instance[i + 4..];
    let n = rest.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 {
        return (None, instance);
    }
    let pid = rest[..n].parse().ok();
    let engine = rest[n..].trim_start_matches('_');
    (pid, if engine.is_empty() { instance } else { engine })
}

/// Task-Manager-style aggregation: sums each physical engine across processes, reports the
/// busiest engine (0..=100), and picks the PID with the highest single-engine utilization.
pub fn aggregate_engine_util(items: impl IntoIterator<Item = (String, f64)>) -> (f32, Option<u32>) {
    let mut per_engine: HashMap<String, f64> = HashMap::new();
    let mut per_pid: HashMap<u32, f64> = HashMap::new();
    for (name, v) in items {
        if !v.is_finite() || v <= 0.01 {
            continue;
        }
        let (pid, engine) = split_engine_instance(&name);
        *per_engine.entry(engine.to_ascii_lowercase()).or_insert(0.0) += v;
        if let Some(pid) = pid {
            let e = per_pid.entry(pid).or_insert(0.0);
            *e = e.max(v);
        }
    }
    let load = per_engine.values().copied().fold(0.0f64, f64::max).clamp(0.0, 100.0);
    let top_pid = per_pid
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
        .map(|(pid, _)| pid);
    (load as f32, top_pid)
}

/// One live (non-stale) `RTSS_SHARED_MEMORY_APP_ENTRY`.
#[derive(Debug, Clone, PartialEq)]
pub struct RtssEntry {
    pub pid: u32,
    /// File name only (no directory).
    pub exe: String,
    pub fps: f32,
    pub frame_time_ms: f32,
    /// `dwFlags & 0xFFFF` (`APPFLAG_*` API id).
    pub api: u16,
    /// `APPFLAG_ARCHITECTURE_X64`.
    pub x64: bool,
    pub time1: u32,
}

fn to_entry(a: rtss_shm::RtssApp) -> Option<RtssEntry> {
    let fps = a.live_fps()?;
    let frame_time_ms = a.frame_time_ms().unwrap_or(1000.0 / fps);
    Some(RtssEntry {
        pid: a.pid,
        exe: a.exe,
        fps,
        frame_time_ms,
        api: (a.flags & 0xFFFF) as u16,
        x64: a.flags & 0x1_0000 != 0,
        time1: a.time1,
    })
}

/// Parses an `RTSSSharedMemoryV2` snapshot (`buf` = header + app array), skipping empty and
/// stale (`now - dwTime1 > 2.5 s`) entries. Bounds-checked: a short or foreign buffer yields nothing.
pub fn parse_rtss_shared(buf: &[u8], now_ms: u32) -> Vec<RtssEntry> {
    rtss_shm::parse_apps(buf).into_iter().filter(|a| !a.is_stale(now_ms)).filter_map(to_entry).collect()
}

/// Live entries from the persistent, read-only RTSS mapping.
fn read_rtss_entries() -> Vec<RtssEntry> {
    let now = rtss_shm::now_ms();
    rtss_shm::with_shm(|shm, _| shm.apps().1)
        .unwrap_or_default()
        .into_iter()
        .filter(|a| !a.is_stale(now))
        .filter_map(to_entry)
        .collect()
}

/// Processes RTSS is hooking right now, with live FPS (shared by GPU telemetry and the Gaming readout).
pub fn read_rtss_apps() -> Vec<RtssHookedApp> {
    read_rtss_entries()
        .into_iter()
        .map(|e| RtssHookedApp { pid: e.pid, exe: e.exe, fps: e.fps, api: e.api, x64: e.x64 })
        .collect()
}

/// Smooth RTSS rates: averages `dwFrames` over `dwTime0..dwTime1` when available, falling back to
/// the instantaneous `dwFrameTime` (µs). Returns `(fps, frame_time_ms)`.
pub fn rtss_entry_rates(time0: u32, time1: u32, frames: u32, ft_us: u32) -> Option<(f32, f32)> {
    if frames > 0 && time1 > time0 {
        let fps = (frames as f32 * 1000.0 / (time1 - time0) as f32).clamp(1.0, 2000.0);
        let ft_ms = if ft_us > 0 { ft_us as f32 / 1000.0 } else { 1000.0 / fps };
        Some((fps, ft_ms))
    } else if ft_us > 0 {
        Some(((1_000_000.0 / ft_us as f32).clamp(1.0, 2000.0), ft_us as f32 / 1000.0))
    } else {
        None
    }
}

#[derive(Default)]
struct FpsSamples {
    per_proc: HashMap<String, VecDeque<(Instant, f32)>>,
}

impl FpsSamples {
    fn push(&mut self, proc_name: String, ft_ms: f32, now: Instant) {
        if ft_ms <= 0.05 || ft_ms > 2000.0 || is_shell_noise(&proc_name) {
            return;
        }
        let q = self.per_proc.entry(proc_name).or_default();
        q.push_back((now, ft_ms));
        while q.front().is_some_and(|(t, _)| now.saturating_duration_since(*t) > FPS_WINDOW) {
            q.pop_front();
        }
        if self.per_proc.len() > 24 {
            self.prune(now);
        }
    }

    fn prune(&mut self, now: Instant) {
        self.per_proc.retain(|_, q| {
            while q.front().is_some_and(|(t, _)| now.saturating_duration_since(*t) > FPS_WINDOW) {
                q.pop_front();
            }
            !q.is_empty()
        });
    }

    fn summary(&mut self, preferred: Option<&str>, now: Instant) -> Option<(String, f32, f32, f32)> {
        self.prune(now);
        let entry = preferred
            .and_then(|pref| {
                self.per_proc
                    .iter()
                    .find(|(k, q)| k.eq_ignore_ascii_case(pref) && !q.is_empty())
            })
            .or_else(|| self.per_proc.iter().max_by_key(|(_, q)| q.len()))?;
        let vals: Vec<f32> = entry.1.iter().map(|(_, ft)| *ft).collect();
        let (fps, avg, p99) = compute_frame_stats(&vals)?;
        Some((entry.0.clone(), fps, avg, p99))
    }
}

pub fn compute_frame_stats(frame_times_ms: &[f32]) -> Option<(f32, f32, f32)> {
    if frame_times_ms.is_empty() {
        return None;
    }
    let sum: f32 = frame_times_ms.iter().copied().sum();
    let avg = (sum / frame_times_ms.len() as f32).max(0.05);
    let fps = (1000.0 / avg).clamp(1.0, 2000.0);
    let mut sorted = frame_times_ms.to_vec();
    sorted.sort_by(f32::total_cmp);
    let p99_idx = ((sorted.len() as f32 * 0.99).floor() as usize).min(sorted.len() - 1);
    let p99 = sorted[p99_idx];
    Some((fps, avg, p99))
}

/// Column indices; `ms_between` is the per-frame interval column (`FrameTime` for PresentMon 2.x
/// `--v2_metrics`, `MsBetweenPresents` for 1.x / `--v1_metrics`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CsvCols {
    pub app: usize,
    pub pid: usize,
    pub ms_between: usize,
}

pub fn parse_presentmon_header(line: &str) -> Option<CsvCols> {
    let mut app = None;
    let mut pid = None;
    let mut frame_time = None;
    let mut ms_between = None;
    for (idx, raw) in line.trim().split(',').enumerate() {
        match raw.trim() {
            "Application" => app = Some(idx),
            "ProcessID" => pid = Some(idx),
            "FrameTime" => frame_time = Some(idx),
            "MsBetweenPresents" => ms_between = Some(idx),
            _ => {}
        }
    }
    Some(CsvCols { app: app?, pid: pid?, ms_between: frame_time.or(ms_between)? })
}

pub fn parse_presentmon_row(line: &str, cols: CsvCols) -> Option<(String, u32, f32)> {
    let mut app = None;
    let mut pid = None;
    let mut ms = None;
    for (idx, raw) in line.trim().split(',').enumerate() {
        if idx == cols.app {
            app = Some(raw.trim());
        } else if idx == cols.pid {
            pid = raw.trim().parse::<u32>().ok();
        } else if idx == cols.ms_between {
            ms = raw.trim().parse::<f32>().ok();
        }
    }
    Some((app?.to_string(), pid?, ms?))
}

pub fn is_shell_noise(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower == "<unknown>"
        || lower == "dwm.exe"
        || lower == "explorer.exe"
        || lower == "csrss.exe"
        || lower == "aether-shell.exe"
        || lower == "aether-lens.exe"
        || lower == "searchhost.exe"
        || lower == "shellexperiencehost.exe"
        || lower == "startmenuexperiencehost.exe"
        || lower == "textinputhost.exe"
        || lower == "applicationframehost.exe"
}

fn find_presentmon_exe() -> Option<PathBuf> {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let winget = PathBuf::from(local).join(r"Microsoft\WinGet\Links\presentmon.exe");
        if winget.exists() {
            return Some(winget);
        }
    }
    let pf = PathBuf::from(r"C:\Program Files\PresentMon\PresentMon.exe");
    if pf.exists() {
        return Some(pf);
    }
    Some(PathBuf::from("presentmon.exe"))
}

struct PresentMonChild {
    child: Child,
    samples: Arc<Mutex<FpsSamples>>,
}

impl PresentMonChild {
    fn spawn() -> Option<Self> {
        let exe = find_presentmon_exe()?;
        let mut child = Command::new(exe)
            .args([
                "--output_stdout",
                "--no_console_stats",
                "--no_track_input",
                "--no_track_gpu",
                "--session_name",
                "AetherShellFps",
                "--stop_existing_session",
                "--exclude",
                "dwm.exe",
                "--exclude",
                "explorer.exe",
                "--exclude",
                "aether-shell.exe",
                "--exclude",
                "aether-lens.exe",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(crate::CREATE_NO_WINDOW)
            .spawn()
            .ok()?;

        let stdout = child.stdout.take()?;
        let samples = Arc::new(Mutex::new(FpsSamples::default()));
        let s_clone = samples.clone();
        let _ = std::thread::Builder::new()
            .name("aether-fps".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                let mut cols: Option<CsvCols> = None;
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if cols.is_none() {
                        if let Some(c) = parse_presentmon_header(&line) {
                            cols = Some(c);
                        }
                    } else if let Some(c) = cols {
                        if let Some((app, _pid, ft_ms)) = parse_presentmon_row(&line, c) {
                            s_clone.lock().push(app, ft_ms, Instant::now());
                        }
                    }
                    line.clear();
                }
            });
        Some(Self { child, samples })
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for PresentMonChild {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Kernel (D3DKMT) GPU sampler with a once-opened PDH fallback.
enum LoadSource {
    Kmt(KmtGpu),
    Pdh(PdhGpu),
}

/// Combined GPU load + RTSS / PresentMon FPS telemetry collector.
pub struct GpuCollector {
    load: LoadSource,
    rtss: RtssReader,
    /// Last RTSS feed poll (frames are drained by [`GpuCollector::take_feed`]).
    feed: Option<FeedUpdate>,
    rtss_absent_since: Option<Instant>,
    pm: Option<PresentMonChild>,
    pm_failed_at: Option<Instant>,
    last_busy: Instant,
    last_active: Option<Instant>,
}

impl Default for GpuCollector {
    fn default() -> Self {
        Self::new()
    }
}

/// Instantaneous "GPU workload is running" heuristic before hysteresis.
fn busy_now(active_game: bool, load_pct: f32, fps: Option<f32>) -> bool {
    active_game || load_pct >= 8.0 || (fps.is_some_and(|f| f >= 10.0) && load_pct >= 3.0)
}

/// PresentMon may run only when RTSS's mapping is absent, the user opted in, and RTSS has been
/// gone for at least 10 s.
fn presentmon_allowed(rtss_mapped: bool, fallback: bool, absent_for: Option<Duration>) -> bool {
    !rtss_mapped && fallback && absent_for.is_some_and(|d| d >= RTSS_ABSENT_BEFORE_PM)
}

impl GpuCollector {
    pub fn new() -> Self {
        let load = KmtGpu::open().map_or_else(|| LoadSource::Pdh(PdhGpu::default()), LoadSource::Kmt);
        Self {
            load,
            rtss: RtssReader::new(),
            feed: None,
            rtss_absent_since: None,
            pm: None,
            pm_failed_at: None,
            last_busy: Instant::now() - PM_STOP_AFTER_IDLE,
            last_active: None,
        }
    }

    /// Whether load / VRAM come from the kernel statistics (no PDH).
    pub fn uses_kmt(&self) -> bool {
        matches!(self.load, LoadSource::Kmt(_))
    }

    /// Keeps `active` latched for [`ACTIVE_HOLD`] after the last busy sample so brief dips
    /// (loading screens, alt-tab) don't flicker the GPU widget.
    fn hold_active(&mut self, busy: bool, now: Instant) -> bool {
        if busy {
            self.last_active = Some(now);
        }
        busy || self
            .last_active
            .is_some_and(|t| now.saturating_duration_since(t) < ACTIVE_HOLD)
    }

    /// The last RTSS feed poll, taking its new frames (feed them to `FramePacerMonitor`).
    pub fn take_feed(&mut self) -> Option<FeedUpdate> {
        self.feed.take()
    }

    /// Legacy entry point: no census (process names unknown), PresentMon fallback off.
    pub fn collect(&mut self, active_game: Option<&str>) -> GpuTelemetry {
        self.collect_with(&Census::default(), active_game, false)
    }

    /// One tick. `census` resolves the active game's PID (RTSS entry selection) and the PDH
    /// fallback's busiest PID without opening any process.
    pub fn collect_with(&mut self, census: &Census, active_game: Option<&str>, presentmon_fallback: bool) -> GpuTelemetry {
        let (load_pct, top_pid, vram_used_bytes) = match &mut self.load {
            LoadSource::Kmt(k) => {
                let s = k.sample();
                (s.load_pct, None, s.vram_bytes)
            }
            LoadSource::Pdh(p) => p.sample(),
        };
        let game_pid = active_game.and_then(|g| census.pid_of(g));
        let top_name = top_pid.and_then(|pid| census.name_of(pid)).filter(|n| !is_shell_noise(n));
        let preferred = active_game.or(top_name);

        let now = Instant::now();
        let high_gpu = active_game.is_some() || load_pct >= 12.0;
        if high_gpu {
            self.last_busy = now;
        }

        // Tier 1: RTSS (persistent mapping). A mapped RTSS always wins, even while paused.
        let tick = self.rtss.tick(game_pid);
        let rtss_mapped = self.rtss.mapped();
        if rtss_mapped {
            self.rtss_absent_since = None;
            if let Some(mut pm) = self.pm.take() {
                pm.stop();
            }
        } else if self.rtss_absent_since.is_none() {
            self.rtss_absent_since = Some(now);
        }
        if let Some(up) = tick {
            let busy = busy_now(active_game.is_some(), load_pct, up.live_fps);
            let active = self.hold_active(busy, now);
            let telemetry = GpuTelemetry {
                active,
                load_pct,
                vram_used_bytes,
                process_name: if up.exe.is_empty() { preferred.unwrap_or_default().into() } else { up.exe.clone() },
                fps: up.live_fps,
                frame_time_ms: up.frame_time_ms,
                frame_time_p99_ms: None,
            };
            self.feed = Some(up);
            return telemetry;
        }
        self.feed = None;

        // Reap a PresentMon child that exited on its own; retry after the usual cooldown.
        if self
            .pm
            .as_mut()
            .is_some_and(|pm| !matches!(pm.child.try_wait(), Ok(None)))
        {
            self.pm = None;
            self.pm_failed_at = Some(now);
        }

        // Tier 2: opt-in PresentMon, only with RTSS absent for 10 s and a real GPU workload.
        let absent_for = self.rtss_absent_since.map(|t| now.saturating_duration_since(t));
        let allowed = presentmon_allowed(rtss_mapped, presentmon_fallback, absent_for);
        if allowed && high_gpu && self.pm.is_none() {
            let cooldown_ok = self.pm_failed_at.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(30));
            if cooldown_ok {
                match PresentMonChild::spawn() {
                    Some(child) => self.pm = Some(child),
                    None => self.pm_failed_at = Some(now),
                }
            }
        } else if !allowed
            || (!high_gpu && load_pct < 6.0 && now.saturating_duration_since(self.last_busy) >= PM_STOP_AFTER_IDLE)
        {
            if let Some(mut pm) = self.pm.take() {
                pm.stop();
            }
        }

        let pm_stats = self
            .pm
            .as_ref()
            .and_then(|pm| pm.samples.lock().summary(preferred, now));

        let (fps, frame_time_ms, frame_time_p99_ms, pm_name) = match pm_stats {
            Some((name, fps, ft, p99)) => (Some(fps), Some(ft), Some(p99), Some(name)),
            None => (None, None, None, None),
        };

        let busy = busy_now(active_game.is_some(), load_pct, fps);
        let active = self.hold_active(busy, now);

        GpuTelemetry {
            active,
            load_pct,
            vram_used_bytes,
            process_name: pm_name.or_else(|| preferred.map(str::to_string)).unwrap_or_default(),
            fps,
            frame_time_ms,
            frame_time_p99_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pdh_pid_and_filters_shell_noise() {
        assert_eq!(parse_pdh_pid("pid_15356_luid_0x00000000_0x008e7f31_phys_0_eng_0_engtype_3d"), Some(15356));
        assert_eq!(parse_pdh_pid("no_pid_here"), None);
        assert!(is_shell_noise("dwm.exe"));
        assert!(is_shell_noise("<unknown>"));
        assert!(!is_shell_noise("GenshinImpact.exe"));
    }

    #[test]
    fn parses_presentmon_csv_and_computes_fps_p99() {
        let header = "Application,ProcessID,SwapChainAddress,PresentRuntime,SyncInterval,PresentFlags,AllowsTearing,PresentMode,TimeInMs,MsBetweenSimulationStart,MsBetweenPresents,MsBetweenDisplayChange";
        let cols = parse_presentmon_header(header).unwrap();
        let row = "GenshinImpact.exe,4420,0x1234,DXGI,0,0,1,Hardware: Independent Flip,120.5,NA,8.333,8.33";
        let (app, pid, ft) = parse_presentmon_row(row, cols).unwrap();
        assert_eq!(app, "GenshinImpact.exe");
        assert_eq!(pid, 4420);
        assert!((ft - 8.333).abs() < 0.001);

        let mut samples = vec![8.0; 99];
        samples.push(16.0);
        let (fps, avg, p99) = compute_frame_stats(&samples).unwrap();
        assert!((avg - 8.08).abs() < 0.01);
        assert!((fps - 123.76).abs() < 0.5);
        assert!((p99 - 16.0).abs() < 0.01);
    }

    #[test]
    fn parses_presentmon2_frametime_csv() {
        let header = "Application,ProcessID,SwapChainAddress,PresentRuntime,SyncInterval,PresentFlags,AllowsTearing,PresentMode,FrameType,CPUStartTime,FrameTime,CPUBusy,CPUWait,GPULatency,GPUTime,GPUBusy,GPUWait,VideoBusy,DisplayLatency,DisplayedTime,AnimationError,AllInputToPhotonLatency,ClickToPhotonLatency";
        let cols = parse_presentmon_header(header).unwrap();
        assert_eq!(cols, CsvCols { app: 0, pid: 1, ms_between: 10 });
        let row = "StarRail.exe,9120,0x0000020A1B2C3D40,DXGI,1,0,0,Hardware: Independent Flip,Application,1234.5678,6.944,5.1,1.8,0.4,6.2,6.0,0.9,0.0,12.3,6.944,0.01,NA,NA";
        let (app, pid, ft) = parse_presentmon_row(row, cols).unwrap();
        assert_eq!((app.as_str(), pid), ("StarRail.exe", 9120));
        assert!((ft - 6.944).abs() < 0.001);

        // FrameTime wins when both columns are present.
        let both = parse_presentmon_header("Application,ProcessID,MsBetweenPresents,FrameTime").unwrap();
        assert_eq!(both.ms_between, 3);
        assert!(parse_presentmon_header("Application,ProcessID,CPUBusy").is_none());
    }

    #[test]
    fn aggregates_engines_like_task_manager() {
        assert_eq!(
            split_engine_instance("pid_42_luid_0x0_0x1_phys_0_eng_3_engtype_VideoDecode"),
            (Some(42), "luid_0x0_0x1_phys_0_eng_3_engtype_VideoDecode")
        );
        assert_eq!(split_engine_instance("luid_0x0_phys_0_eng_0_engtype_3D"), (None, "luid_0x0_phys_0_eng_0_engtype_3D"));

        let items = vec![
            ("pid_100_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 40.0),
            ("pid_200_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 35.0),
            ("pid_200_luid_0x0_0x1_phys_0_eng_1_engtype_Compute".to_string(), 50.0),
            ("pid_300_luid_0x0_0x1_phys_0_eng_3_engtype_VideoDecode".to_string(), 20.0),
            ("pid_300_luid_0x0_0x1_phys_0_eng_4_engtype_Copy".to_string(), f64::NAN),
        ];
        let (load, top) = aggregate_engine_util(items);
        // 3D engine: 40 + 35 = 75 (busiest engine), not the 145 grand total.
        assert!((load - 75.0).abs() < 0.001);
        assert_eq!(top, Some(200));

        let (load, top) = aggregate_engine_util(vec![
            ("pid_1_luid_0x0_phys_0_eng_0_engtype_3D".to_string(), 80.0),
            ("pid_2_luid_0x0_phys_0_eng_0_engtype_3D".to_string(), 70.0),
        ]);
        assert_eq!((load, top), (100.0, Some(1)));
        assert_eq!(aggregate_engine_util(Vec::new()), (0.0, None));
    }

    fn rtss_buf(entries: &[(u32, &str, u32, u32, u32, u32)]) -> Vec<u8> {
        let (entry_sz, arr_off) = (0x120usize, 0x40usize);
        let mut buf = vec![0u8; arr_off + entries.len() * entry_sz];
        for (off, v) in [(0, 0x5254_5353u32), (4, 0x0002_0015), (8, entry_sz as u32), (12, arr_off as u32), (16, entries.len() as u32)] {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        }
        for (i, (pid, name, flags, t0, t1, frames)) in entries.iter().enumerate() {
            let e = arr_off + i * entry_sz;
            buf[e..e + 4].copy_from_slice(&pid.to_le_bytes());
            buf[e + 4..e + 4 + name.len()].copy_from_slice(name.as_bytes());
            for (off, v) in [(0x108, *flags), (0x10C, *t0), (0x110, *t1), (0x114, *frames)] {
                buf[e + off..e + off + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        buf
    }

    #[test]
    fn parses_rtss_shared_entries_and_skips_stale() {
        let buf = rtss_buf(&[
            (42, r"C:\Games\ZZZ\ZenlessZoneZero.exe", 0x1_0009, 9_000, 10_000, 141),
            (0, "empty.exe", 0, 9_000, 10_000, 60),
            (7, "Old.exe", 9, 1_000, 2_000, 60),
            (8, "Idle.exe", 9, 9_000, 10_000, 0),
        ]);
        let apps = parse_rtss_shared(&buf, 10_500);
        assert_eq!(apps.len(), 1);
        let a = &apps[0];
        assert_eq!((a.pid, a.exe.as_str(), a.api, a.x64), (42, "ZenlessZoneZero.exe", 9, true));
        assert!((a.fps - 141.0).abs() < 0.01);
        assert!(parse_rtss_shared(&buf[..100], 10_500).is_empty());
        assert!(parse_rtss_shared(&[0u8; 8], 0).is_empty());
        let mut foreign = buf.clone();
        foreign[0] = 0;
        assert!(parse_rtss_shared(&foreign, 10_500).is_empty());
    }

    #[test]
    fn rtss_rates_prefer_frame_counter() {
        let (fps, ft) = rtss_entry_rates(1000, 2000, 144, 6900).unwrap();
        assert!((fps - 144.0).abs() < 0.01);
        assert!((ft - 6.9).abs() < 0.001);
        let (fps, ft) = rtss_entry_rates(1000, 1500, 30, 0).unwrap();
        assert!((fps - 60.0).abs() < 0.01);
        assert!((ft - 16.666).abs() < 0.01);
        let (fps, ft) = rtss_entry_rates(0, 0, 0, 8333).unwrap();
        assert!((fps - 120.0).abs() < 0.1);
        assert!((ft - 8.333).abs() < 0.001);
        assert!(rtss_entry_rates(5, 5, 0, 0).is_none());
    }

    #[test]
    fn presentmon_never_runs_beside_rtss() {
        let ten = Some(Duration::from_secs(10));
        assert!(!presentmon_allowed(true, true, ten), "RTSS mapping exists");
        assert!(!presentmon_allowed(false, false, ten), "fallback off by default");
        assert!(!presentmon_allowed(false, true, Some(Duration::from_secs(9))), "absent < 10 s");
        assert!(!presentmon_allowed(false, true, None));
        assert!(presentmon_allowed(false, true, ten));
    }

    #[test]
    fn collector_runs_without_rtss_or_census() {
        let mut c = GpuCollector::new();
        for _ in 0..2 {
            let t = c.collect(None);
            assert!((0.0..=100.0).contains(&t.load_pct));
        }
        let census = Census::capture();
        let _ = c.collect_with(&census, Some("aether-no-such-game.exe"), false);
        assert!(c.pm.is_none(), "PresentMon must not start without the opt-in");
    }

    #[test]
    fn active_flag_has_six_second_hysteresis() {
        assert!(busy_now(true, 0.0, None));
        assert!(busy_now(false, 8.0, None));
        assert!(busy_now(false, 3.0, Some(60.0)));
        assert!(!busy_now(false, 2.0, Some(60.0)));
        assert!(!busy_now(false, 7.0, None));

        let mut c = GpuCollector::new();
        let t0 = Instant::now();
        assert!(!c.hold_active(false, t0));
        assert!(c.hold_active(true, t0));
        assert!(c.hold_active(false, t0 + Duration::from_secs(5)));
        assert!(!c.hold_active(false, t0 + Duration::from_secs(6)));
    }
}
