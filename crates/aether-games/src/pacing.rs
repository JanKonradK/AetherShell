//! Rolling frame-pacing statistics over the last 30 s of frame times (µs, at most 16,384 frames).
//!
//! 1% / 0.1% lows use RTSS's integral percentile (`FrametimeStats.cpp`): frame times sorted
//! slowest first, the low is the frame at which the running sum reaches `total / 100`
//! (`total / 1000`), reported as `1e6 / frame_us`. While RTSS benchmark recording is on its own
//! numbers are passed through untouched (`FpsSource::RtssNative`).

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

use aether_types::{FpsSource, FramePacingStats};

/// Time window kept, in µs.
pub const WINDOW_US: u64 = 30_000_000;
/// Hard cap on frames kept (≈ 546 fps over 30 s).
pub const MAX_FRAMES: usize = 16_384;
/// Kept for API compatibility: the old frame-count window.
pub const DEFAULT_CAPACITY: usize = MAX_FRAMES;
/// Frames shown in the live frame-time strip.
pub const STRIP_LEN: usize = 120;
/// A frame this slow is a hitch.
pub const HITCH_US: u32 = 100_000;
/// Gaps longer than this are pauses (alt-tab, loading, suspend), not frames.
const MAX_FRAME_US: u32 = 2_000_000;
/// A capped frame slower than this multiple of the target interval is a stutter.
const STUTTER_FACTOR: f32 = 1.5;
/// Stutter threshold when no cap is set.
const UNCAPPED_STUTTER_MS: f32 = 25.0;
/// A frame holds the cap when within this fraction of the target interval, either side.
const CAP_TOLERANCE: f32 = 0.10;

/// RTSS benchmark-mode statistics passed through as-is.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NativeStats {
    pub avg_fps: f32,
    pub one_percent_low_fps: f32,
    pub point_one_percent_low_fps: f32,
}

/// Rolling frame-pacing telemetry aggregator.
#[derive(Debug)]
pub struct FramePacerMonitor {
    frames: VecDeque<u32>,
    total_us: u64,
    max_frames: usize,
    window_us: u64,
    target_cap: Option<u32>,
    pid: Option<u32>,
    live_fps: f32,
    source: FpsSource,
    native: Option<NativeStats>,
    /// Lazily computed; cleared whenever inputs change.
    stats: OnceLock<FramePacingStats>,
}

impl Default for FramePacerMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl FramePacerMonitor {
    pub fn new() -> Self {
        Self::with_capacity(MAX_FRAMES)
    }

    /// Monitor holding at most `capacity` frames (at least 1) within the 30 s window.
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_window(capacity, WINDOW_US)
    }

    /// Monitor with an explicit frame cap and time window (µs).
    pub fn with_window(capacity: usize, window_us: u64) -> Self {
        let max_frames = capacity.max(1);
        Self {
            frames: VecDeque::with_capacity(max_frames.min(4096)),
            total_us: 0,
            max_frames,
            window_us: window_us.max(1),
            target_cap: None,
            pid: None,
            live_fps: 0.0,
            source: FpsSource::RtssComputed,
            native: None,
            stats: OnceLock::new(),
        }
    }

    /// Adds one frame interval in µs. Zero and pause-length values are ignored.
    pub fn record_frame_us(&mut self, us: u32) {
        if us == 0 || us > MAX_FRAME_US {
            return;
        }
        self.frames.push_back(us);
        self.total_us += u64::from(us);
        while self.frames.len() > self.max_frames || (self.total_us > self.window_us && self.frames.len() > 1) {
            if let Some(old) = self.frames.pop_front() {
                self.total_us -= u64::from(old);
            }
        }
        self.stats.take();
    }

    /// Adds frame intervals in µs, oldest first.
    pub fn push_frames_us(&mut self, frames: &[u32]) {
        for &us in frames {
            self.record_frame_us(us);
        }
    }

    /// Adds one frame interval in ms. Non-finite, non-positive and pause-length values are ignored.
    pub fn record_frame_ms(&mut self, dt_ms: f32) {
        if !dt_ms.is_finite() || dt_ms <= 0.0 || dt_ms > MAX_FRAME_US as f32 / 1000.0 {
            return;
        }
        self.record_frame_us(((dt_ms * 1000.0).round() as u32).max(1));
    }

    /// Sets the FPS cap frames are judged against; `None` or `Some(0)` means uncapped.
    pub fn set_target_cap(&mut self, cap: Option<u32>) {
        self.target_cap = cap.filter(|&c| c > 0);
        self.stats.take();
    }

    /// Tracks the measured process; a different PID drops the history.
    pub fn set_pid(&mut self, pid: Option<u32>) {
        if self.pid != pid {
            self.reset();
            self.pid = pid;
        }
    }

    /// Clears frames and native stats (keeps cap, source and PID).
    pub fn reset(&mut self) {
        self.frames.clear();
        self.total_us = 0;
        self.native = None;
        self.live_fps = 0.0;
        self.stats.take();
    }

    /// Live FPS reported by the source (e.g. RTSS `dwStatFrameTimeBufFramerate / 10`).
    pub fn set_live_fps(&mut self, fps: f32) {
        let fps = if fps.is_finite() { fps.max(0.0) } else { 0.0 };
        if fps != self.live_fps {
            self.live_fps = fps;
            self.stats.take();
        }
    }

    pub fn set_source(&mut self, source: FpsSource) {
        if self.source != source {
            self.source = source;
            self.stats.take();
        }
    }

    /// RTSS benchmark stats; when set they replace the computed Avg / 1% / 0.1%.
    pub fn set_native(&mut self, native: Option<NativeStats>) {
        if self.native != native {
            self.native = native;
            self.stats.take();
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Statistics over the current window.
    pub fn snapshot(&self) -> &FramePacingStats {
        self.stats.get_or_init(|| self.compute())
    }

    fn compute(&self) -> FramePacingStats {
        let mut s = FramePacingStats { target_cap_fps: self.target_cap, live_fps: self.live_fps, ..Default::default() };
        let n = self.frames.len();
        if n == 0 && self.native.is_none() {
            return s;
        }
        s.source = self.source;
        if n > 0 {
            let mut desc: Vec<u32> = self.frames.iter().copied().collect();
            desc.sort_unstable_by(|a, b| b.cmp(a));
            let total = self.total_us;
            s.sample_count = n as u32;
            s.window_secs = total as f32 / 1e6;
            s.avg_fps = (n as f64 * 1e6 / total as f64) as f32;
            s.frame_time_ms = (total as f64 / n as f64 / 1000.0) as f32;
            s.one_percent_low_fps = integral_low_fps(&desc, total, 100);
            s.point_one_percent_low_fps = integral_low_fps(&desc, total, 1000);
            s.max_frame_ms = desc[0] as f32 / 1000.0;
            s.hitch_count = desc.iter().take_while(|&&us| us >= HITCH_US).count() as u32;
            // p99 on the ascending order: index n*99/100.
            s.p99_frame_ms = desc[n - 1 - (n * 99 / 100).min(n - 1)] as f32 / 1000.0;

            let target_ms = self.target_cap.map(|c| 1000.0 / c as f32);
            let stutter_ms = target_ms.map_or(UNCAPPED_STUTTER_MS, |t| t * STUTTER_FACTOR);
            s.stutter_count = desc.iter().take_while(|&&us| us as f32 / 1000.0 > stutter_ms).count() as u32;
            if let Some(t) = target_ms {
                let held = desc.iter().filter(|&&us| (us as f32 / 1000.0 - t).abs() <= t * CAP_TOLERANCE).count();
                s.cap_holding_pct = held as f32 * 100.0 / n as f32;
            }
            let strip: Vec<u16> = self
                .frames
                .iter()
                .skip(n.saturating_sub(STRIP_LEN))
                .map(|&us| (us / 100).min(u32::from(u16::MAX)) as u16)
                .collect();
            s.strip = Arc::from(strip);
        }
        if let Some(nat) = self.native {
            s.avg_fps = nat.avg_fps;
            s.one_percent_low_fps = nat.one_percent_low_fps;
            s.point_one_percent_low_fps = nat.point_one_percent_low_fps;
            s.source = FpsSource::RtssNative;
        }
        s
    }
}

/// RTSS integral percentile: `desc` = frame times (µs) slowest first, `total` = their sum.
/// Returns `1e6 / frame` for the frame at which the running sum reaches `total / divisor`.
pub fn integral_low_fps(desc: &[u32], total: u64, divisor: u64) -> f32 {
    let threshold = total / divisor.max(1);
    let mut sum = 0u64;
    for &us in desc {
        sum += u64::from(us);
        if sum >= threshold {
            return (1e6 / f64::from(us.max(1))) as f32;
        }
    }
    desc.last().map_or(0.0, |&us| (1e6 / f64::from(us.max(1))) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(frames: impl IntoIterator<Item = f32>, cap: Option<u32>) -> FramePacerMonitor {
        let mut m = FramePacerMonitor::new();
        m.set_target_cap(cap);
        frames.into_iter().for_each(|f| m.record_frame_ms(f));
        m
    }

    fn close(a: f32, b: f32) {
        assert!((a - b).abs() < 0.01, "{a} != {b}");
    }

    /// Straight port of the RTSS SDK `FrametimeStats.cpp` low-framerate loop.
    fn rtss_reference(frames_us: &[u32], divisor: u64) -> f32 {
        let mut v = frames_us.to_vec();
        v.sort_by(|a, b| b.cmp(a));
        let total: u64 = v.iter().map(|&x| u64::from(x)).sum();
        let mut acc = 0u64;
        let mut low = 0u32;
        for &ft in &v {
            acc += u64::from(ft);
            low = ft;
            if acc >= total / divisor {
                break;
            }
        }
        1e6 / low as f32
    }

    #[test]
    fn empty_monitor_is_zeroed() {
        assert_eq!(*FramePacerMonitor::new().snapshot(), FramePacingStats::default());
    }

    #[test]
    fn steady_frames() {
        let m = monitor([10.0; 200], Some(100));
        let s = m.snapshot();
        close(s.avg_fps, 100.0);
        close(s.one_percent_low_fps, 100.0);
        close(s.point_one_percent_low_fps, 100.0);
        close(s.p99_frame_ms, 10.0);
        close(s.frame_time_ms, 10.0);
        close(s.cap_holding_pct, 100.0);
        close(s.window_secs, 2.0);
        assert_eq!((s.stutter_count, s.sample_count, s.target_cap_fps, s.hitch_count), (0, 200, Some(100), 0));
        assert_eq!(s.source, FpsSource::RtssComputed);
        assert_eq!((s.strip.len(), s.strip[0]), (STRIP_LEN, 100));
    }

    #[test]
    fn average_is_time_weighted() {
        // Two frames in 40 ms is 50 FPS, not the mean of 100 and 33.3.
        close(monitor([10.0, 30.0], None).snapshot().avg_fps, 50.0);
    }

    #[test]
    fn one_percent_low_averages_slowest_frames() {
        // Integral percentile: total 2080 ms, 1% = 20.8 ms → the 60 ms frame alone crosses it.
        let m = monitor([10.0; 198].into_iter().chain([40.0, 60.0]), None);
        close(m.snapshot().one_percent_low_fps, 1000.0 / 60.0);
        close(monitor([10.0, 10.0, 50.0], None).snapshot().one_percent_low_fps, 20.0);
        // Many slow frames: the running sum needs several of them.
        let mut frames = vec![10_000u32; 9_900];
        frames.extend([30_000u32; 100]);
        frames.extend([20_000u32; 100]);
        let mut m = FramePacerMonitor::new();
        m.push_frames_us(&frames);
        let s = m.snapshot();
        // total = 104 s → only the last 30 s are kept; compare against the reference over those.
        let kept: Vec<u32> = m.frames.iter().copied().collect();
        assert_eq!(kept.len(), 2700);
        close(s.one_percent_low_fps, rtss_reference(&kept, 100));
        close(s.point_one_percent_low_fps, rtss_reference(&kept, 1000));
        close(s.point_one_percent_low_fps, 1e6 / 30_000.0);
    }

    #[test]
    fn lows_match_rtss_reference_on_noisy_data() {
        let mut seed = 0x1234_5678u32;
        let frames: Vec<u32> = (0..5000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let base = 6_000 + seed % 4_000;
                if seed % 97 == 0 { base * 6 } else { base }
            })
            .collect();
        let mut m = FramePacerMonitor::new();
        m.push_frames_us(&frames);
        let s = m.snapshot();
        // ~40 s of frames: compare against the reference over the 30 s actually kept.
        let kept: Vec<u32> = m.frames.iter().copied().collect();
        assert!(kept.len() < frames.len());
        close(s.one_percent_low_fps, rtss_reference(&kept, 100));
        close(s.point_one_percent_low_fps, rtss_reference(&kept, 1000));
        assert!(s.point_one_percent_low_fps <= s.one_percent_low_fps && s.one_percent_low_fps <= s.avg_fps);
    }

    #[test]
    fn window_is_thirty_seconds_and_frame_capped() {
        let mut m = FramePacerMonitor::new();
        // 40 s of 10 ms frames: only the last 30 s stay.
        for _ in 0..4000 {
            m.record_frame_us(10_000);
        }
        let s = m.snapshot();
        assert_eq!(s.sample_count, 3000);
        close(s.window_secs, 30.0);
        // 1 ms frames: the 16,384-frame cap binds before 30 s.
        let mut m = FramePacerMonitor::new();
        for _ in 0..20_000 {
            m.record_frame_us(1_000);
        }
        assert_eq!(m.snapshot().sample_count, MAX_FRAMES as u32);
        let mut m = FramePacerMonitor::with_capacity(3);
        for f in [100.0, 10.0, 10.0, 10.0] {
            m.record_frame_ms(f);
        }
        assert_eq!(m.snapshot().sample_count, 3);
        close(m.snapshot().avg_fps, 100.0);
    }

    #[test]
    fn hitches_and_max_frame() {
        let m = monitor([8.0; 50].into_iter().chain([99.9, 100.0, 512.0]), None);
        let s = m.snapshot();
        assert_eq!(s.hitch_count, 2);
        close(s.max_frame_ms, 512.0);
        // The strip carries ms × 10, newest last, saturating.
        assert_eq!(*s.strip.last().unwrap(), 5120);
        assert_eq!(s.strip.len(), 53);
    }

    #[test]
    fn pid_change_resets_history() {
        let mut m = monitor([10.0; 10], None);
        m.set_pid(Some(42));
        assert_eq!(m.snapshot().sample_count, 0, "first pid assignment starts clean");
        m.push_frames_us(&[10_000; 5]);
        m.set_pid(Some(42));
        assert_eq!(m.snapshot().sample_count, 5, "same pid keeps frames");
        m.set_pid(Some(43));
        assert_eq!((m.snapshot().sample_count, m.pid()), (0, Some(43)));
    }

    #[test]
    fn native_stats_pass_through() {
        let mut m = monitor([10.0; 100], None);
        m.set_live_fps(118.0);
        m.set_native(Some(NativeStats { avg_fps: 118.0, one_percent_low_fps: 96.0, point_one_percent_low_fps: 61.0 }));
        let s = m.snapshot();
        assert_eq!((s.avg_fps, s.one_percent_low_fps, s.point_one_percent_low_fps), (118.0, 96.0, 61.0));
        assert_eq!((s.source, s.live_fps, s.sample_count), (FpsSource::RtssNative, 118.0, 100));
        m.set_native(None);
        assert_eq!(m.snapshot().source, FpsSource::RtssComputed);
        close(m.snapshot().avg_fps, 100.0);
    }

    #[test]
    fn p99_picks_the_99th_percentile() {
        close(monitor([8.0; 99].into_iter().chain([16.0]), None).snapshot().p99_frame_ms, 16.0);
        close(monitor((1..=200).map(|i| i as f32), None).snapshot().p99_frame_ms, 199.0);
        close(monitor([7.0], None).snapshot().p99_frame_ms, 7.0);
    }

    #[test]
    fn stutters_follow_cap_or_fixed_threshold() {
        // 100 FPS cap: threshold is strictly above 15 ms.
        assert_eq!(monitor([10.0, 15.0, 15.1, 30.0], Some(100)).snapshot().stutter_count, 2);
        assert_eq!(monitor([10.0, 25.0, 25.1], None).snapshot().stutter_count, 1);
    }

    #[test]
    fn cap_holding_counts_frames_near_target() {
        let m = monitor([10.0, 9.5, 10.5, 5.0, 20.0], Some(100));
        close(m.snapshot().cap_holding_pct, 60.0);
        close(monitor([10.0], None).snapshot().cap_holding_pct, 0.0);
    }

    #[test]
    fn invalid_frames_are_ignored() {
        let m = monitor([f32::NAN, f32::INFINITY, 0.0, -1.0, 2000.1, 10.0], None);
        assert_eq!(m.snapshot().sample_count, 1);
    }

    #[test]
    fn snapshot_refreshes_after_changes() {
        let mut m = monitor([10.0], None);
        assert_eq!(m.snapshot().sample_count, 1);
        m.record_frame_ms(10.0);
        assert_eq!(m.snapshot().sample_count, 2);
        m.set_target_cap(Some(100));
        close(m.snapshot().cap_holding_pct, 100.0);
        m.set_target_cap(Some(0));
        assert_eq!(m.snapshot().target_cap_fps, None);
    }
}
