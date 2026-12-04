//! Master clock: the audio device position when an audio stream plays, the monotonic system
//! clock otherwise (no audio stream, no audio device, or the audio has ended).
//!
//! The audio side is a [`Timeline`] of what was written to the device: each mark maps device
//! seconds to the media time and rate of the stretched audio written there, so rate changes and
//! device switches never accumulate error. `IAudioClock::GetPosition / GetFrequency` (sampled by
//! the audio thread, interpolated with `Instant`) gives the device seconds played, clamped to
//! what was written, so an audio underrun stalls the clock instead of letting video run ahead.
//!
//! Waits use [`Waiter`]: a high-resolution waitable timer plus a wake event, never a raised
//! global timer resolution.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

/// Media position of the audio now leaving the speaker.
pub trait AudioPosition: Send + Sync {
    /// `None` until audio has been written since the last flush.
    fn media_ms(&self) -> Option<f64>;
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Mark {
    at_s: f64,
    media_ms: f64,
    rate: f64,
}

/// Device-seconds → media-milliseconds map of the audio written to one device stream.
#[derive(Debug, Clone, Default)]
pub struct Timeline {
    marks: VecDeque<Mark>,
    written_s: f64,
}

impl Timeline {
    pub fn new() -> Self {
        Self::default()
    }

    /// Device seconds written so far.
    pub fn written_s(&self) -> f64 {
        self.written_s
    }

    /// Records `frames` device frames (at `sample_rate`) whose first frame is media `media_ms`,
    /// each frame advancing media time by `rate / sample_rate` seconds.
    pub fn push(&mut self, frames: u64, sample_rate: u32, media_ms: f64, rate: f64) {
        if frames == 0 {
            return;
        }
        let contiguous = self.marks.back().is_some_and(|m| {
            m.rate == rate && (m.media_ms + (self.written_s - m.at_s) * 1000.0 * m.rate - media_ms).abs() < 0.01
        });
        if !contiguous {
            self.marks.push_back(Mark { at_s: self.written_s, media_ms, rate });
        }
        self.written_s += frames as f64 / f64::from(sample_rate.max(1));
    }

    /// Media time at device second `played_s` (clamped to what was written).
    pub fn media_at(&self, played_s: f64) -> Option<f64> {
        let p = played_s.clamp(0.0, self.written_s);
        let i = self.marks.partition_point(|m| m.at_s <= p);
        let m = self.marks.get(i.checked_sub(1)?)?;
        Some(m.media_ms + (p - m.at_s) * 1000.0 * m.rate)
    }

    /// Forgets marks fully before `played_s`.
    pub fn prune(&mut self, played_s: f64) {
        while self.marks.len() > 1 && self.marks[1].at_s <= played_s {
            self.marks.pop_front();
        }
    }

    /// A new device stream (position 0).
    pub fn reset(&mut self) {
        self.marks.clear();
        self.written_s = 0.0;
    }
}

struct State {
    running: bool,
    rate: f64,
    anchor_ms: f64,
    anchor_s: f64,
    /// Last position returned (audio mode never goes backwards within a run).
    last_ms: f64,
    audio: Option<Arc<dyn AudioPosition>>,
}

/// The playback master clock.
pub struct Clock {
    st: Mutex<State>,
    now: Box<dyn Fn() -> f64 + Send + Sync>,
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.st.lock();
        f.debug_struct("Clock")
            .field("running", &s.running)
            .field("rate", &s.rate)
            .field("anchor_ms", &s.anchor_ms)
            .field("audio", &s.audio.is_some())
            .finish()
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock {
    /// A paused clock at 0 on the system time base.
    pub fn new() -> Self {
        let t0 = Instant::now();
        Self::with_time(move || t0.elapsed().as_secs_f64())
    }

    /// A clock on a custom monotonic time base in seconds (tests).
    pub fn with_time(now: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        Self {
            st: Mutex::new(State { running: false, rate: 1.0, anchor_ms: 0.0, anchor_s: 0.0, last_ms: 0.0, audio: None }),
            now: Box::new(now),
        }
    }

    fn pos(&self, s: &mut State) -> f64 {
        if !s.running {
            return s.anchor_ms;
        }
        let p = match &s.audio {
            Some(a) => a.media_ms().map_or(s.last_ms, |m| m.max(s.last_ms)),
            None => s.anchor_ms + ((self.now)() - s.anchor_s) * 1000.0 * s.rate,
        };
        s.last_ms = p;
        p
    }

    /// The current media position in milliseconds.
    pub fn position_ms(&self) -> f64 {
        let mut s = self.st.lock();
        self.pos(&mut s)
    }

    pub fn is_running(&self) -> bool {
        self.st.lock().running
    }

    pub fn rate(&self) -> f64 {
        self.st.lock().rate
    }

    /// `true` while the audio device drives the clock.
    pub fn is_audio_master(&self) -> bool {
        self.st.lock().audio.is_some()
    }

    /// Makes the audio device (`Some`) or the system clock (`None`) the master, continuing from
    /// the current position.
    pub fn set_audio(&self, audio: Option<Arc<dyn AudioPosition>>) {
        let mut s = self.st.lock();
        let p = self.pos(&mut s);
        s.audio = audio;
        s.anchor_ms = p;
        s.last_ms = p;
        s.anchor_s = (self.now)();
    }

    /// Freezes the position.
    pub fn pause(&self) {
        let mut s = self.st.lock();
        let p = self.pos(&mut s);
        s.anchor_ms = p;
        s.last_ms = p;
        s.running = false;
    }

    /// Runs from the current position.
    pub fn resume(&self) {
        let mut s = self.st.lock();
        if !s.running {
            s.anchor_s = (self.now)();
            s.last_ms = s.anchor_ms;
            s.running = true;
        }
    }

    /// Jumps to `pos_ms` at `rate`, keeping the running state. In audio mode the position holds
    /// at `pos_ms` until audio written after the jump starts playing.
    pub fn rebase(&self, pos_ms: f64, rate: f64) {
        let mut s = self.st.lock();
        s.anchor_ms = pos_ms;
        s.last_ms = pos_ms;
        s.anchor_s = (self.now)();
        s.rate = rate;
    }

    /// Changes the rate at the current position.
    pub fn set_rate(&self, rate: f64) {
        let mut s = self.st.lock();
        let p = self.pos(&mut s);
        s.anchor_ms = p;
        s.last_ms = p;
        s.anchor_s = (self.now)();
        s.rate = rate;
    }
}

/// An owned Win32 event or timer handle.
#[derive(Debug)]
pub struct Handle(HANDLE);

// SAFETY: kernel object handles are process-wide and usable from any thread.
unsafe impl Send for Handle {}
// SAFETY: as above; every operation on the handle is a thread-safe kernel call.
unsafe impl Sync for Handle {}

impl Handle {
    /// An auto-reset event, initially unsignalled.
    pub fn event() -> windows::core::Result<Self> {
        // SAFETY: plain unnamed event.
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map(Self)
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }

    /// Signals the event.
    pub fn set(&self) {
        // SAFETY: valid handle owned by `self`.
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned handle, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Sleeps with sub-millisecond precision (high-resolution waitable timer) until a timeout or
/// until another thread calls [`Waiter::wake`].
#[derive(Debug)]
pub struct Waiter {
    wake: Handle,
    timer: Handle,
}

impl Waiter {
    pub fn new() -> windows::core::Result<Self> {
        let wake = Handle::event()?;
        // SAFETY: unnamed timers; the high-resolution flag needs Windows 10 1803+, else plain.
        let timer = unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
                .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
        }?;
        Ok(Self { wake, timer: Handle(timer) })
    }

    /// Ends the current (or next) [`Waiter::wait`] early.
    pub fn wake(&self) {
        self.wake.set();
    }

    /// Waits up to `timeout` (`None` = until woken). Returns `true` when woken.
    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        match timeout {
            None => {
                // SAFETY: valid handle.
                unsafe { WaitForSingleObject(self.wake.raw(), INFINITE) == WAIT_OBJECT_0 }
            }
            Some(d) => {
                let due = -((d.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64);
                // SAFETY: valid timer handle; relative due time, no completion routine.
                if unsafe { SetWaitableTimer(self.timer.raw(), &due, 0, None, None, false) }.is_err() {
                    // SAFETY: valid handle; millisecond fallback.
                    return unsafe { WaitForSingleObject(self.wake.raw(), d.as_millis().max(1) as u32) == WAIT_OBJECT_0 };
                }
                // SAFETY: valid handles.
                unsafe { WaitForMultipleObjects(&[self.wake.raw(), self.timer.raw()], false, INFINITE) == WAIT_OBJECT_0 }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn manual() -> (Arc<AtomicU64>, Clock) {
        let t = Arc::new(AtomicU64::new(0));
        let t2 = t.clone();
        (t, Clock::with_time(move || t2.load(Ordering::SeqCst) as f64 / 1000.0))
    }

    #[test]
    fn system_clock_pause_resume_rebase_and_rate() {
        let (t, c) = manual();
        assert_eq!(c.position_ms(), 0.0);
        t.store(500, Ordering::SeqCst);
        assert_eq!(c.position_ms(), 0.0, "starts paused");
        c.resume();
        t.store(1500, Ordering::SeqCst);
        assert!((c.position_ms() - 1000.0).abs() < 1e-6);
        c.set_rate(2.0);
        t.store(2000, Ordering::SeqCst);
        assert!((c.position_ms() - 2000.0).abs() < 1e-6);
        c.pause();
        t.store(9000, Ordering::SeqCst);
        assert!((c.position_ms() - 2000.0).abs() < 1e-6, "paused holds");
        c.rebase(10_000.0, 0.5);
        assert!((c.position_ms() - 10_000.0).abs() < 1e-6);
        c.resume();
        t.store(11_000, Ordering::SeqCst);
        assert!((c.position_ms() - 11_000.0).abs() < 1e-6, "0.5x");
        assert!(c.is_running() && !c.is_audio_master());
    }

    struct FakeAudio(Mutex<Option<f64>>);
    impl AudioPosition for FakeAudio {
        fn media_ms(&self) -> Option<f64> {
            *self.0.lock()
        }
    }

    #[test]
    fn audio_master_follows_the_device_and_falls_back() {
        let (t, c) = manual();
        let a = Arc::new(FakeAudio(Mutex::new(None)));
        c.set_audio(Some(a.clone()));
        assert!(c.is_audio_master());
        c.rebase(5_000.0, 1.0);
        c.resume();
        t.store(100, Ordering::SeqCst);
        assert_eq!(c.position_ms(), 5_000.0, "holds until audio plays");
        *a.0.lock() = Some(5_040.0);
        assert_eq!(c.position_ms(), 5_040.0);
        *a.0.lock() = Some(5_030.0);
        assert_eq!(c.position_ms(), 5_040.0, "never backwards");
        *a.0.lock() = None;
        assert_eq!(c.position_ms(), 5_040.0, "holds through a device switch");
        c.set_audio(None);
        t.store(1100, Ordering::SeqCst);
        assert!((c.position_ms() - 6_040.0).abs() < 1e-6, "system clock continues");
    }

    #[test]
    fn timeline_maps_device_time_to_media_time() {
        let mut tl = Timeline::new();
        assert_eq!(tl.media_at(0.0), None);
        tl.push(48_000, 48_000, 1_000.0, 1.0); // 1 s of 1.0x from media 1000
        tl.push(24_000, 48_000, 2_000.0, 1.0); // contiguous: no new mark
        assert_eq!(tl.marks.len(), 1);
        tl.push(48_000, 48_000, 2_500.0, 2.0); // 1 s of 2.0x
        assert_eq!(tl.media_at(0.0), Some(1_000.0));
        assert_eq!(tl.media_at(1.25), Some(2_250.0));
        assert_eq!(tl.media_at(2.0), Some(3_500.0));
        assert_eq!(tl.media_at(9.0), Some(4_500.0), "clamped to what was written");
        tl.prune(2.0);
        assert_eq!(tl.marks.len(), 1);
        assert_eq!(tl.media_at(2.0), Some(3_500.0));
        tl.reset();
        assert_eq!((tl.media_at(1.0), tl.written_s()), (None, 0.0));
    }

    #[test]
    fn waiter_times_out_precisely_and_wakes() {
        let w = Arc::new(Waiter::new().unwrap());
        let t = Instant::now();
        assert!(!w.wait(Some(Duration::from_millis(3))));
        let e = t.elapsed();
        assert!(e >= Duration::from_micros(2_900) && e < Duration::from_millis(40), "{e:?}");
        w.wake();
        assert!(w.wait(Some(Duration::from_secs(5))), "a pending wake returns at once");
        let w2 = w.clone();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            w2.wake();
        });
        let t = Instant::now();
        assert!(w.wait(None));
        assert!(t.elapsed() < Duration::from_secs(5));
        h.join().unwrap();
    }
}
