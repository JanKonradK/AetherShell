//! The locked `Player` facade (public items frozen after v6.0-M3-W0).
//!
//! W1B (`ui`, `hud`, `srt`, `playlist`, `smtc`, `host`) uses only the public items in this file.
//!
//! [`Player::open`] runs the W1A pipeline: a decode thread owns the software
//! [`MfSource`](crate::source::MfSource) and keeps at most 4 video frames and ~200 ms of audio
//! ahead; the WASAPI render thread ([`crate::audio`]) stretches audio to the playback rate and is
//! the master clock ([`crate::clock`]); a presenter thread moves due frames to the front buffer
//! with the [`crate::sync`] planner on a high-resolution waitable timer and posts the notify
//! message. Opening pauses on the first frame.
//!
//! [`Player::test_pattern`] is the deterministic W0 synthetic source: colour bars with a moving
//! marker block, 1280x720 at 30 fps for 30 s, keyframes every second, no audio, on a wall clock.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::fmt;
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::audio::AudioOutput;
use crate::clock::{Clock, Waiter};
use crate::mf_dyn::AvrtGuard;
use crate::source::{ComApartment, MfSource, SourceInfo, VideoFrame};
use crate::sync::{self, Action};

/// Slowest and fastest playback rate.
pub const RATE_RANGE: std::ops::RangeInclusive<f32> = 0.25..=2.0;

/// Store product ids of the codec extensions Windows can install.
pub mod store_pid {
    pub const HEVC: &str = "9n4wgh0z6vhq";
    pub const AV1: &str = "9mvzqvxjbq9v";
    pub const VP9: &str = "9n4d0msmp0pt";
    pub const MPEG2: &str = "9n95q1zzpmh4";
    pub const WEB_MEDIA: &str = "9n5tdp8vcmhs";
}

/// Why a file could not be opened, as one plain actionable sentence (never a raw HRESULT).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenError {
    /// The sentence shown to the user.
    pub message: String,
    /// Display name of the codec Windows could not decode, when known.
    pub codec_hint: Option<String>,
    /// Store product id of the extension that adds the codec ([`OpenError::store_uri`]).
    pub store_pid: Option<&'static str>,
}

/// `(display codec name, extension name, store pid)` for a codec hint (FourCC, MIME-ish or name).
fn codec_extension(hint: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let key: String = hint.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    Some(match key.as_str() {
        "hevc" | "h265" | "x265" | "hvc1" | "hev1" | "dvh1" | "dvhe" => ("HEVC", "HEVC Video Extensions", store_pid::HEVC),
        "av1" | "av01" => ("AV1", "AV1 Video Extension", store_pid::AV1),
        "vp9" | "vp09" | "vp8" | "vp08" => ("VP9", "VP9 Video Extensions", store_pid::VP9),
        "mpeg2" | "mp2v" | "mpg2" | "m2v" | "h262" => ("MPEG-2", "MPEG-2 Video Extension", store_pid::MPEG2),
        "vorbis" | "opus" | "theora" | "webm" | "ogg" => ("WebM", "Web Media Extensions", store_pid::WEB_MEDIA),
        _ => return None,
    })
}

impl OpenError {
    /// A plain message with no codec action.
    pub fn other(message: impl Into<String>) -> Self {
        Self { message: message.into(), codec_hint: None, store_pid: None }
    }

    /// The file does not exist (or the path is not a file).
    pub fn not_found() -> Self {
        Self::other("This video can't be found. It may have been moved or deleted.")
    }

    /// The file exists but can't be read (locked or access denied).
    pub fn unreadable() -> Self {
        Self::other("This video can't be opened. It may be in use or you may not have access.")
    }

    /// The container is not one Windows can open.
    pub fn unsupported_format() -> Self {
        Self::other("Windows can't play this kind of file.")
    }

    /// Windows has no decoder for `codec` (a FourCC such as `hvc1`, or a name such as `HEVC`).
    /// Known codecs name the Store extension that adds them.
    pub fn missing_codec(codec: &str) -> Self {
        match codec_extension(codec) {
            Some((name, ext, pid)) => Self {
                message: format!("Windows can't decode {name}. Get {ext}."),
                codec_hint: Some(name.into()),
                store_pid: Some(pid),
            },
            None => {
                let name = codec.trim();
                if name.is_empty() {
                    Self::other("Windows can't decode this video.")
                } else {
                    Self { message: format!("Windows can't decode {name}."), codec_hint: Some(name.into()), store_pid: None }
                }
            }
        }
    }

    /// Maps an open / decode failure code to a plain message. `codec` is the stream's codec hint
    /// when the source got far enough to read it. The code itself is never shown.
    pub fn from_hresult(code: windows_core::HRESULT, codec: Option<&str>) -> Self {
        use windows::Win32::Foundation::{
            E_ACCESSDENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
        };
        use windows::Win32::Media::MediaFoundation::{
            MF_E_INVALIDMEDIATYPE, MF_E_TOPO_CODEC_NOT_FOUND, MF_E_UNSUPPORTED_BYTESTREAM_TYPE, MF_E_UNSUPPORTED_FORMAT,
        };
        if code == ERROR_FILE_NOT_FOUND.to_hresult() || code == ERROR_PATH_NOT_FOUND.to_hresult() {
            return Self::not_found();
        }
        if code == E_ACCESSDENIED || code == ERROR_SHARING_VIOLATION.to_hresult() {
            return Self::unreadable();
        }
        if code == MF_E_TOPO_CODEC_NOT_FOUND || code == MF_E_INVALIDMEDIATYPE || codec.is_some() {
            return Self::missing_codec(codec.unwrap_or(""));
        }
        if code == MF_E_UNSUPPORTED_BYTESTREAM_TYPE || code == MF_E_UNSUPPORTED_FORMAT {
            return Self::unsupported_format();
        }
        Self::other("This video can't be played.")
    }

    /// `ms-windows-store://pdp/?ProductId=<pid>` for the extension button, when there is one.
    pub fn store_uri(&self) -> Option<String> {
        self.store_pid.map(|pid| format!("ms-windows-store://pdp/?ProductId={pid}"))
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OpenError {}

/// Stream facts known after [`Player::open`].
#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    /// Native video size in pixels.
    pub width: u32,
    pub height: u32,
    /// `0` when the source has no known duration.
    pub duration_ms: u64,
    pub fps: f32,
    pub has_audio: bool,
    /// Display name of the video codec (for example `H.264`).
    pub codec_name: String,
}

/// One decoded frame: top-down BGRA (alpha 255), `stride` bytes per row.
#[derive(Clone)]
pub struct FrameRef {
    /// Increases with every new frame handed out; use as `Cmd::BitmapLive { gen }`.
    pub gen: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pts_ms: u64,
    pub bgra: Arc<[u8]>,
}

impl fmt::Debug for FrameRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameRef")
            .field("gen", &self.gen)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("pts_ms", &self.pts_ms)
            .field("bytes", &self.bgra.len())
            .finish()
    }
}

/// Transport state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerState {
    Playing,
    Paused,
    /// Reached the end; [`Player::play`] restarts from the beginning.
    Ended,
}

/// Output size for a native size inside a client area: aspect-preserving, never upscaled, and the
/// native size when the client area is empty.
pub fn output_size(native: (u32, u32), client: (u32, u32)) -> (u32, u32) {
    let (nw, nh) = (native.0.max(1), native.1.max(1));
    let (cw, ch) = client;
    if cw == 0 || ch == 0 {
        return (nw, nh);
    }
    let scale = (cw as f64 / nw as f64).min(ch as f64 / nh as f64).min(1.0);
    (((nw as f64 * scale).round() as u32).max(1), ((nh as f64 * scale).round() as u32).max(1))
}

// ---- W0 synthetic source --------------------------------------------------------------------

const PATTERN_W: u32 = 1280;
const PATTERN_H: u32 = 720;
const PATTERN_FPS: u32 = 30;
const PATTERN_DURATION_MS: u64 = 30_000;
const KEYFRAME_MS: u64 = 1_000;

/// Frame `index` of the test pattern at `w`x`h`: seven bars over the top two thirds, a dark
/// band below with a white marker block that moves 8 px per frame.
fn pattern(w: u32, h: u32, index: u64) -> Vec<u8> {
    const BARS: [[u8; 4]; 7] = [
        [192, 192, 192, 255],
        [0, 192, 192, 255],
        [192, 192, 0, 255],
        [0, 192, 0, 255],
        [192, 0, 192, 255],
        [0, 0, 192, 255],
        [192, 0, 0, 255],
    ];
    const BAND: [u8; 4] = [32, 24, 16, 255];
    const MARK: [u8; 4] = [255, 255, 255, 255];
    let (wu, hu) = (w as usize, h as usize);
    let mut px = vec![0u8; wu * hu * 4];
    let bars_h = hu * 2 / 3;
    let mark_w = (wu / 16).max(1);
    let mark_x = ((index as usize).wrapping_mul(8)) % wu.max(1);
    for (y, row) in px.chunks_exact_mut(wu * 4).enumerate() {
        for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = if y < bars_h {
                BARS[(x * 7 / wu).min(6)]
            } else if (mark_x..mark_x + mark_w).contains(&x) {
                MARK
            } else {
                BAND
            };
        }
    }
    px
}

struct Inner {
    info: VideoInfo,
    client: (u32, u32),
    state: PlayerState,
    /// Position at `anchor_t`.
    anchor_ms: f64,
    anchor_t: Duration,
    rate: f32,
    volume: f32,
    muted: bool,
    notify: Option<(isize, u32)>,
    gen: u64,
    /// `(frame index, width, height)` last handed out by `poll_frame`.
    delivered: Option<(u64, u32, u32)>,
    latest: Option<(u64, FrameRef)>,
    t0: Instant,
    /// Test-only clock skew added to the wall clock.
    skew: Duration,
}

impl Inner {
    fn now(&self) -> Duration {
        self.t0.elapsed() + self.skew
    }

    fn fps(&self) -> f64 {
        f64::from(self.info.fps.max(1.0))
    }

    /// Index of the last frame of the stream.
    fn last_index(&self) -> u64 {
        ((self.info.duration_ms as f64 * self.fps() / 1000.0).ceil() as u64).saturating_sub(1)
    }

    /// Start time of frame `index`.
    fn index_ms(&self, index: u64) -> f64 {
        index as f64 * 1000.0 / self.fps()
    }

    /// The frame shown at `pos` (the last frame stays on screen at the end).
    fn index_at(&self, pos: f64) -> u64 {
        // The epsilon keeps exact frame starts (k * 1000 / fps) on frame k despite rounding.
        ((pos.max(0.0) * self.fps() / 1000.0 + 1e-6).floor() as u64).min(self.last_index())
    }

    /// Current position; moves a playing player to `Ended` at the end.
    fn tick(&mut self) -> f64 {
        let now = self.now();
        if self.state == PlayerState::Playing {
            let elapsed = now.saturating_sub(self.anchor_t).as_secs_f64() * 1000.0;
            let pos = self.anchor_ms + elapsed * f64::from(self.rate);
            let end = self.info.duration_ms as f64;
            if pos >= end {
                self.state = PlayerState::Ended;
                self.anchor_ms = end;
            } else {
                return pos;
            }
            self.anchor_t = now;
        }
        self.anchor_ms
    }

    fn rebase(&mut self) {
        let pos = self.tick();
        self.anchor_ms = pos;
        self.anchor_t = self.now();
    }

    fn set_state(&mut self, s: PlayerState) {
        self.rebase();
        self.state = s;
    }

    fn move_to(&mut self, ms: f64) {
        self.rebase();
        let end = self.info.duration_ms as f64;
        self.anchor_ms = ms.clamp(0.0, end);
        if self.state == PlayerState::Ended && self.anchor_ms < end {
            self.state = PlayerState::Paused;
        }
    }

    fn frame_key(&mut self) -> (u64, u32, u32) {
        let pos = self.tick();
        let index = self.index_at(pos);
        let (w, h) = output_size((self.info.width, self.info.height), self.client);
        (index, w, h)
    }

    fn frame_for(&mut self, key: (u64, u32, u32)) -> FrameRef {
        if let Some((k, f)) = &self.latest {
            if *k == key.0 && f.width == key.1 && f.height == key.2 {
                return f.clone();
            }
        }
        self.gen += 1;
        let (index, w, h) = key;
        let f = FrameRef {
            gen: self.gen,
            width: w,
            height: h,
            stride: w * 4,
            pts_ms: self.index_ms(index).round() as u64,
            bgra: pattern(w, h, index).into(),
        };
        self.latest = Some((index, f.clone()));
        f
    }
}

/// The W0 synthetic source behind [`Player::test_pattern`].
struct PatternPlayer {
    inner: Mutex<Inner>,
}

impl PatternPlayer {
    fn new(client_size: (u32, u32)) -> Self {
        let info = VideoInfo {
            width: PATTERN_W,
            height: PATTERN_H,
            duration_ms: PATTERN_DURATION_MS,
            fps: PATTERN_FPS as f32,
            has_audio: false,
            codec_name: "Test pattern".into(),
        };
        let t0 = Instant::now();
        Self {
            inner: Mutex::new(Inner {
                info,
                client: client_size,
                state: PlayerState::Paused,
                anchor_ms: 0.0,
                anchor_t: Duration::ZERO,
                rate: 1.0,
                volume: 1.0,
                muted: false,
                notify: None,
                gen: 0,
                delivered: None,
                latest: None,
                t0,
                skew: Duration::ZERO,
            }),
        }
    }

    fn state(&self) -> PlayerState {
        let mut i = self.inner.lock();
        i.tick();
        i.state
    }

    fn play(&self) {
        let mut i = self.inner.lock();
        i.tick();
        if i.state == PlayerState::Ended {
            i.anchor_ms = 0.0;
            i.state = PlayerState::Paused;
        }
        i.set_state(PlayerState::Playing);
    }

    fn pause(&self) {
        let mut i = self.inner.lock();
        i.tick();
        if i.state == PlayerState::Playing {
            i.set_state(PlayerState::Paused);
        }
    }

    fn seek(&self, ms: u64, accurate: bool) {
        let mut i = self.inner.lock();
        let target = if accurate { ms } else { ms - ms % KEYFRAME_MS };
        i.move_to(target as f64);
    }

    fn step(&self, delta: i8) {
        let mut i = self.inner.lock();
        i.set_state(PlayerState::Paused);
        let index = i.index_at(i.anchor_ms) as i64 + i64::from(delta);
        let target = i.index_ms(index.clamp(0, i.last_index() as i64) as u64);
        i.move_to(target);
    }

    fn set_rate(&self, rate: f32) {
        let mut i = self.inner.lock();
        i.rebase();
        i.rate = rate;
    }

    fn poll_frame(&self) -> Option<FrameRef> {
        let mut i = self.inner.lock();
        let key = i.frame_key();
        if i.delivered == Some(key) {
            return None;
        }
        i.delivered = Some(key);
        Some(i.frame_for(key))
    }

    fn latest_frame(&self) -> Option<FrameRef> {
        let mut i = self.inner.lock();
        let key = i.frame_key();
        Some(i.frame_for(key))
    }
}

// ---- W1A Media Foundation pipeline ------------------------------------------------------------

/// Decoded video frames queued ahead of the presenter.
const MAX_VIDEO_QUEUE: usize = 4;
/// Stretched audio queued ahead of the render thread.
const AUDIO_AHEAD_MS: f64 = 200.0;
/// Resize debounce before the video processor is re-targeted.
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(150);
/// How long [`Player::open`] waits for the first frame.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
/// Minimum spacing of catch-up seeks.
const CATCHUP_SPACING: Duration = Duration::from_secs(3);
/// How far ahead of the clock a catch-up seek aims.
const CATCHUP_LEAD_MS: f64 = 500.0;
/// Audio gaps longer than this are filled with silence; shorter jitter is ignored.
const AUDIO_GAP_MS: f64 = 20.0;
/// Longest silence inserted for one gap.
const MAX_SILENCE_MS: f64 = 5_000.0;

#[derive(Debug, Clone, Copy)]
struct SeekReq {
    ms: u64,
    accurate: bool,
}

struct St {
    state: PlayerState,
    rate: f32,
    volume: f32,
    muted: bool,
    client: (u32, u32),
    resize_at: Option<Instant>,
    notify: Option<(isize, u32)>,
    queue: VecDeque<VideoFrame>,
    current: Option<FrameRef>,
    /// `gen` last handed out by `poll_frame`.
    delivered: u64,
    gen: u64,
    /// Bumped by every seek; decoded data from an older serial is discarded.
    serial: u64,
    seek: Option<SeekReq>,
    /// Show the next decoded frame at once, then start the clock from it.
    preroll: bool,
    /// Clock position after the preroll frame (accurate seeks); `None` = the frame's pts.
    preroll_anchor: Option<f64>,
    /// Frames still to step forward while paused.
    steps: u32,
    /// A step moved the picture away from the audio: re-seek before playing.
    resync: bool,
    video_eos: bool,
    audio_eos: bool,
    /// Decode failure before the first frame.
    error: Option<windows_core::HRESULT>,
    quit: bool,
    last_catchup: Option<Instant>,
    end_ms: f64,
}

struct Shared {
    info: VideoInfo,
    frame_ms: f64,
    st: Mutex<St>,
    cv: Condvar,
    waiter: Waiter,
    clock: Clock,
    audio: Option<AudioOutput>,
}

impl Shared {
    fn post(&self, st: &St) {
        if let Some((hwnd, msg)) = st.notify {
            // SAFETY: posting to a window handle; a destroyed window only makes the post fail.
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut c_void)), msg, WPARAM(0), LPARAM(0)) };
        }
    }

    fn present(&self, st: &mut St, f: VideoFrame) {
        st.gen += 1;
        st.current = Some(FrameRef {
            gen: st.gen,
            width: f.width,
            height: f.height,
            stride: f.width * 4,
            pts_ms: f.pts_ms.max(0.0).round() as u64,
            bgra: f.bgra,
        });
        self.post(st);
        self.cv.notify_all();
    }

    /// Starts the clock and the audio when playing and nothing holds them.
    fn run_if_playing(&self, st: &St) {
        if st.state == PlayerState::Playing && !st.preroll && st.steps == 0 {
            self.clock.resume();
            if let Some(a) = &self.audio {
                a.play();
            }
        }
    }

    fn halt(&self) {
        self.clock.pause();
        if let Some(a) = &self.audio {
            a.pause();
        }
    }

    /// Seeks: flushes queued video and audio, holds the clock at `ms` until the preroll frame.
    fn seek_locked(&self, st: &mut St, ms: u64, accurate: bool) {
        let ms = if self.info.duration_ms > 0 { ms.min(self.info.duration_ms) } else { ms };
        st.serial += 1;
        st.seek = Some(SeekReq { ms, accurate });
        st.queue.clear();
        st.preroll = true;
        st.preroll_anchor = accurate.then_some(ms as f64);
        st.steps = 0;
        st.resync = false;
        st.video_eos = false;
        st.audio_eos = false;
        if st.state == PlayerState::Ended {
            st.state = PlayerState::Paused;
        }
        if let Some(a) = &self.audio {
            a.flush();
            if a.device_ok() {
                self.clock.set_audio(Some(a.position()));
            }
        }
        self.halt();
        self.clock.rebase(ms as f64, f64::from(st.rate));
        self.cv.notify_all();
        self.waiter.wake();
    }
}

/// The Media Foundation backend: a decode thread, a presenter thread and (with audio) the WASAPI
/// render thread.
struct MediaPlayer {
    sh: Arc<Shared>,
    decode: Option<JoinHandle<()>>,
    present: Option<JoinHandle<()>>,
}

impl MediaPlayer {
    fn open(path: &Path, client: (u32, u32)) -> Result<Self, OpenError> {
        let generic = || OpenError::other("This video can't be played.");
        let (info_tx, info_rx) = mpsc::channel::<Result<SourceInfo, OpenError>>();
        let (sh_tx, sh_rx) = mpsc::channel::<Arc<Shared>>();
        let owned = path.to_path_buf();
        let decode = std::thread::Builder::new()
            .name("aether-video-decode".into())
            .spawn(move || decode_main(&owned, client, info_tx, sh_rx))
            .map_err(|_| generic())?;
        let si = match info_rx.recv() {
            Ok(Ok(si)) => si,
            Ok(Err(e)) => {
                let _ = decode.join();
                return Err(e);
            }
            Err(_) => {
                let _ = decode.join();
                return Err(generic());
            }
        };
        let Ok(waiter) = Waiter::new() else {
            drop(sh_tx);
            let _ = decode.join();
            return Err(generic());
        };
        let audio = si.audio.and_then(AudioOutput::start);
        let clock = Clock::new();
        if let Some(a) = &audio {
            clock.set_audio(Some(a.position()));
        }
        let info = VideoInfo {
            width: si.native.0,
            height: si.native.1,
            duration_ms: si.duration_ms,
            fps: si.fps,
            has_audio: si.audio.is_some(),
            codec_name: si.codec_name.clone(),
        };
        let sh = Arc::new(Shared {
            frame_ms: sync::frame_ms(si.fps),
            info,
            st: Mutex::new(St {
                state: PlayerState::Paused,
                rate: 1.0,
                volume: 1.0,
                muted: false,
                client,
                resize_at: None,
                notify: None,
                queue: VecDeque::new(),
                current: None,
                delivered: 0,
                gen: 0,
                serial: 0,
                seek: None,
                preroll: true,
                preroll_anchor: None,
                steps: 0,
                resync: false,
                video_eos: false,
                audio_eos: false,
                error: None,
                quit: false,
                last_catchup: None,
                end_ms: 0.0,
            }),
            cv: Condvar::new(),
            waiter,
            clock,
            audio,
        });
        let _ = sh_tx.send(sh.clone());
        let mut me = Self { sh: sh.clone(), decode: Some(decode), present: None };
        let psh = sh.clone();
        me.present = Some(
            std::thread::Builder::new()
                .name("aether-video-present".into())
                .spawn(move || present_main(&psh))
                .map_err(|_| generic())?,
        );
        // Paused on the first frame.
        let deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
        let mut st = sh.st.lock();
        loop {
            if st.current.is_some() {
                break;
            }
            if let Some(hr) = st.error {
                drop(st);
                return Err(OpenError::from_hresult(hr, Some(&si.codec_name)));
            }
            if st.video_eos && st.queue.is_empty() && !st.preroll {
                drop(st);
                return Err(OpenError::missing_codec(&si.codec_name));
            }
            if sh.cv.wait_until(&mut st, deadline).timed_out() {
                break;
            }
        }
        drop(st);
        Ok(me)
    }

    fn state(&self) -> PlayerState {
        self.sh.st.lock().state
    }

    fn play(&self) {
        let sh = &self.sh;
        let mut st = sh.st.lock();
        if st.state == PlayerState::Ended {
            sh.seek_locked(&mut st, 0, true);
        } else if st.resync {
            let pts = st.current.as_ref().map_or(0, |f| f.pts_ms);
            sh.seek_locked(&mut st, pts, true);
        }
        st.state = PlayerState::Playing;
        sh.run_if_playing(&st);
        sh.post(&st);
        sh.waiter.wake();
    }

    fn pause(&self) {
        let sh = &self.sh;
        let mut st = sh.st.lock();
        if st.state == PlayerState::Playing {
            st.state = PlayerState::Paused;
            sh.halt();
            sh.post(&st);
            sh.waiter.wake();
        }
    }

    fn seek(&self, ms: u64, accurate: bool) {
        let sh = &self.sh;
        let mut st = sh.st.lock();
        sh.seek_locked(&mut st, ms, accurate);
        sh.post(&st);
    }

    fn step(&self, delta: i8) {
        let sh = &self.sh;
        let mut st = sh.st.lock();
        if st.state != PlayerState::Paused {
            st.state = PlayerState::Paused;
            sh.halt();
        }
        match delta.cmp(&0) {
            std::cmp::Ordering::Greater => {
                st.steps += u32::from(delta.unsigned_abs());
                st.resync = true;
            }
            std::cmp::Ordering::Less => {
                let pts = st.current.as_ref().map_or_else(|| sh.clock.position_ms(), |f| f.pts_ms as f64);
                let target = pts + f64::from(delta) * sh.frame_ms + sh.frame_ms / 2.0;
                sh.seek_locked(&mut st, target.max(0.0).round() as u64, true);
            }
            std::cmp::Ordering::Equal => {}
        }
        sh.post(&st);
        sh.waiter.wake();
    }

    fn set_rate(&self, rate: f32) {
        let sh = &self.sh;
        let mut st = sh.st.lock();
        st.rate = rate;
        sh.clock.set_rate(f64::from(rate));
        if let Some(a) = &sh.audio {
            a.set_rate(f64::from(rate));
        }
        sh.cv.notify_all();
        sh.waiter.wake();
    }

    fn set_volume(&self, vol: f32) {
        self.sh.st.lock().volume = vol;
        if let Some(a) = &self.sh.audio {
            a.set_volume(vol);
        }
    }

    fn set_muted(&self, muted: bool) {
        self.sh.st.lock().muted = muted;
        if let Some(a) = &self.sh.audio {
            a.set_muted(muted);
        }
    }

    fn set_client_size(&self, w: u32, h: u32) {
        let mut st = self.sh.st.lock();
        if st.client != (w, h) {
            st.client = (w, h);
            st.resize_at = Some(Instant::now());
            self.sh.cv.notify_all();
        }
    }

    fn poll_frame(&self) -> Option<FrameRef> {
        let mut st = self.sh.st.lock();
        let f = st.current.as_ref().filter(|f| f.gen != st.delivered)?.clone();
        st.delivered = f.gen;
        Some(f)
    }

    fn latest_frame(&self) -> Option<FrameRef> {
        self.sh.st.lock().current.clone()
    }

    fn position_ms(&self) -> u64 {
        let st = self.sh.st.lock();
        let p = if st.state == PlayerState::Ended { st.end_ms } else { self.sh.clock.position_ms() };
        let d = self.sh.info.duration_ms;
        let p = p.max(0.0).round() as u64;
        if d > 0 {
            p.min(d)
        } else {
            p
        }
    }
}

impl Drop for MediaPlayer {
    fn drop(&mut self) {
        {
            let mut st = self.sh.st.lock();
            st.quit = true;
            st.notify = None;
        }
        self.sh.cv.notify_all();
        self.sh.waiter.wake();
        for t in [self.present.take(), self.decode.take()].into_iter().flatten() {
            let _ = t.join();
        }
        // The last `Arc<Shared>` drops here: the audio thread stops and joins.
    }
}

/// Presenter thread: moves due frames from the queue to `current` on the master clock.
fn present_main(sh: &Shared) {
    let _mmcss = AvrtGuard::join("Playback").ok();
    loop {
        let wait = {
            let mut st = sh.st.lock();
            present_step(sh, &mut st)
        };
        match wait {
            Some(Some(Duration::ZERO)) => {}
            Some(w) => {
                sh.waiter.wait(w);
            }
            None => return,
        }
    }
}

/// One presenter decision. `None` = quit; `Some(None)` = sleep until woken;
/// `Some(Some(d))` = sleep up to `d`; `Some(Some(ZERO))` = run again at once.
fn present_step(sh: &Shared, st: &mut St) -> Option<Option<Duration>> {
    const AGAIN: Option<Option<Duration>> = Some(Some(Duration::ZERO));
    if st.quit {
        return None;
    }
    if st.preroll {
        if let Some(f) = st.queue.pop_front() {
            let anchor = st.preroll_anchor.take().unwrap_or(f.pts_ms);
            sh.clock.rebase(anchor, f64::from(st.rate));
            st.preroll = false;
            sh.present(st, f);
            sh.run_if_playing(st);
            return AGAIN;
        }
        if st.video_eos {
            st.preroll = false;
            sh.cv.notify_all();
            sh.run_if_playing(st);
            return AGAIN;
        }
        return Some(None);
    }
    if st.steps > 0 {
        if let Some(f) = st.queue.pop_front() {
            st.steps -= 1;
            sh.clock.rebase(f.pts_ms, f64::from(st.rate));
            sh.present(st, f);
            return AGAIN;
        }
        if st.video_eos {
            st.steps = 0;
            return AGAIN;
        }
        return Some(None);
    }
    if st.state != PlayerState::Playing {
        return Some(None);
    }
    if let Some(a) = &sh.audio {
        if sh.clock.is_audio_master() && (a.drained() || !a.device_ok()) {
            // Audio ended (or the last device vanished): the rest runs on the system clock.
            sh.clock.set_audio(None);
        }
    }
    let now = sh.clock.position_ms();
    let Some(front) = st.queue.front() else {
        if st.video_eos {
            if sh.clock.is_audio_master() {
                return Some(Some(Duration::from_millis(10)));
            }
            st.state = PlayerState::Ended;
            let last = st.current.as_ref().map_or(0.0, |f| f.pts_ms as f64 + sh.frame_ms);
            st.end_ms = if sh.info.duration_ms > 0 { sh.info.duration_ms as f64 } else { last.max(now) };
            sh.halt();
            sh.post(st);
            sh.cv.notify_all();
            return AGAIN;
        }
        return Some(Some(Duration::from_millis(20)));
    };
    match sync::plan(front.pts_ms, now, sh.frame_ms, st.queue.len() > 1) {
        Action::Present => {
            if let Some(f) = st.queue.pop_front() {
                sh.present(st, f);
            }
            AGAIN
        }
        Action::Drop => {
            st.queue.pop_front();
            sh.cv.notify_all();
            AGAIN
        }
        Action::CatchUp => {
            if !st.video_eos && st.last_catchup.is_none_or(|t| t.elapsed() >= CATCHUP_SPACING) {
                st.last_catchup = Some(Instant::now());
                sh.seek_locked(st, (now + CATCHUP_LEAD_MS).round() as u64, false);
            } else if st.queue.len() > 1 {
                st.queue.pop_front();
                } else if let Some(f) = st.queue.pop_front() {
                sh.present(st, f);
            }
            sh.cv.notify_all();
            AGAIN
        }
        Action::Wait(ms) => {
            let rate = f64::from(st.rate).max(0.25);
            let wall = (ms / rate).clamp(0.2, 50.0);
            Some(Some(Duration::from_secs_f64(wall / 1000.0)))
        }
    }
}

/// What the decode thread does next.
enum Job {
    Seek(SeekReq, u64),
    Resize((u32, u32)),
    Video,
    Audio,
}

/// Decode-thread state (owns the `!Send` source).
struct Decoder<'a> {
    src: MfSource,
    sh: &'a Shared,
    serial: u64,
    /// pts of the last decoded video frame.
    video_pts: f64,
    /// Media time the next audio sample should start at.
    audio_next: Option<f64>,
    /// Audio before this media time is dropped; `None` until the first frame after a seek.
    anchor: Option<f64>,
    /// Accurate seek target: frames ending before it are decoded and discarded.
    discard_until: Option<f64>,
    /// Last frame discarded by an accurate seek (shown when the target is past the end).
    candidate: Option<VideoFrame>,
    /// Frames delivered since open (a decode error before the first one fails the open).
    delivered: u64,
}

fn decode_main(
    path: &Path,
    client: (u32, u32),
    info_tx: mpsc::Sender<Result<SourceInfo, OpenError>>,
    sh_rx: mpsc::Receiver<Arc<Shared>>,
) {
    let _com = ComApartment::mta();
    let mut src = match MfSource::open(path, client) {
        Ok(s) => s,
        Err(e) => {
            let _ = info_tx.send(Err(e));
            return;
        }
    };
    let _ = info_tx.send(Ok(src.info().clone()));
    let Ok(sh) = sh_rx.recv() else { return };
    if sh.audio.is_none() {
        // No output device: stop the reader from buffering audio nobody reads.
        src.disable_audio();
    }
    let mut d = Decoder {
        src,
        sh: &sh,
        serial: 0,
        video_pts: 0.0,
        audio_next: None,
        anchor: None,
        discard_until: None,
        candidate: None,
        delivered: 0,
    };
    d.run();
}

impl Decoder<'_> {
    fn next_job(&self) -> Option<Job> {
        let sh = self.sh;
        let mut st = sh.st.lock();
        loop {
            if st.quit {
                return None;
            }
            if let Some(req) = st.seek.take() {
                return Some(Job::Seek(req, st.serial));
            }
            // Audio drains without notifying: poll it while playing; otherwise sleep until a
            // seek, resize, pop or quit wakes the condvar (paused playback idles).
            let mut timeout =
                if st.state == PlayerState::Playing && sh.audio.is_some() { Duration::from_millis(20) } else { Duration::from_secs(1) };
            if let Some(t) = st.resize_at {
                let age = t.elapsed();
                if age >= RESIZE_DEBOUNCE {
                    st.resize_at = None;
                    return Some(Job::Resize(st.client));
                }
                timeout = timeout.min(RESIZE_DEBOUNCE - age);
            }
            let need_video = !st.video_eos && st.queue.len() < MAX_VIDEO_QUEUE;
            let need_audio = self.anchor.is_some()
                && !st.audio_eos
                && sh.audio.as_ref().is_some_and(|a| a.queued_ms() < AUDIO_AHEAD_MS * f64::from(st.rate).max(0.25));
            match (need_video, need_audio) {
                (true, true) => {
                    return Some(if self.audio_next.is_some_and(|a| a < self.video_pts) { Job::Audio } else { Job::Video });
                }
                (true, false) => return Some(Job::Video),
                (false, true) => return Some(Job::Audio),
                (false, false) => {
                    sh.cv.wait_for(&mut st, timeout);
                }
            }
        }
    }

    fn run(&mut self) {
        while let Some(job) = self.next_job() {
            match job {
                Job::Seek(req, serial) => self.seek(req, serial),
                Job::Resize(client) => {
                    let _ = self.src.set_client_size(client);
                }
                Job::Video => self.video(),
                Job::Audio => self.audio(),
            }
        }
    }

    fn seek(&mut self, req: SeekReq, serial: u64) {
        let _ = self.src.seek(req.ms);
        self.serial = serial;
        self.video_pts = req.ms as f64;
        self.audio_next = None;
        self.anchor = None;
        self.discard_until = req.accurate.then_some(req.ms as f64);
        self.candidate = None;
    }

    /// Queues a frame for the current serial; the first one after a seek anchors the audio.
    fn deliver(&mut self, st: &mut St, f: VideoFrame) {
        if self.anchor.is_none() {
            self.anchor = Some(st.preroll_anchor.unwrap_or(f.pts_ms));
        }
        self.delivered += 1;
        st.queue.push_back(f);
        self.sh.waiter.wake();
        self.sh.cv.notify_all();
    }

    fn video(&mut self) {
        let r = self.src.read_video();
        let sh = self.sh;
        let mut st = sh.st.lock();
        if st.serial != self.serial {
            return;
        }
        match r {
            Ok(Some(f)) => {
                self.video_pts = f.pts_ms;
                if let Some(target) = self.discard_until {
                    if f.pts_ms + f.dur_ms <= target + 0.01 {
                        self.candidate = Some(f);
                        return;
                    }
                    self.discard_until = None;
                    self.candidate = None;
                }
                self.deliver(&mut st, f);
            }
            Ok(None) | Err(_) => {
                if let (Err(hr), 0) = (&r, self.delivered) {
                    st.error = Some(*hr);
                }
                if let Some(c) = self.candidate.take() {
                    // Seek past the last frame: the last frame stays on screen.
                    st.preroll_anchor = None;
                    self.deliver(&mut st, c);
                }
                self.discard_until = None;
                if self.anchor.is_none() {
                    self.anchor = Some(st.preroll_anchor.unwrap_or(self.video_pts));
                }
                st.video_eos = true;
                sh.waiter.wake();
                sh.cv.notify_all();
            }
        }
    }

    fn audio(&mut self) {
        let r = self.src.read_audio();
        let sh = self.sh;
        let Some(out) = &sh.audio else { return };
        let fmt = out.format();
        let (sr, ch) = (f64::from(fmt.sample_rate), usize::from(fmt.channels));
        let st = sh.st.lock();
        if st.serial != self.serial {
            return;
        }
        let pkt = match r {
            Ok(Some(p)) => p,
            Ok(None) | Err(_) => {
                drop(st);
                sh.st.lock().audio_eos = true;
                out.set_eos();
                return;
            }
        };
        let Some(anchor) = self.anchor else { return };
        let expected = self.audio_next.unwrap_or(anchor);
        let mut data = pkt.data;
        let frames = data.len() / ch;
        let delta = ((pkt.pts_ms - expected) * sr / 1000.0).round() as i64;
        if delta < 0 {
            // Before the anchor (seek) or overlapping: trim.
            let cut = delta.unsigned_abs() as usize;
            if cut >= frames {
                return;
            }
            data.drain(..cut * ch);
        } else if delta as f64 > AUDIO_GAP_MS * sr / 1000.0 {
            let gap = (delta as f64).min(MAX_SILENCE_MS * sr / 1000.0) as usize;
            let mut v = vec![0.0f32; gap * ch];
            v.extend_from_slice(&data);
            data = v;
        }
        let n = data.len() / ch;
        out.push(expected, data);
        self.audio_next = Some(expected + n as f64 * 1000.0 / sr);
        drop(st);
    }
}

/// A video player. `Send + Sync`: every method takes `&self`; share it with `Arc` when needed.
/// Dropping it stops playback and releases the pipeline.
pub struct Player {
    backend: Backend,
}

enum Backend {
    Pattern(PatternPlayer),
    Media(MediaPlayer),
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player").field("info", &self.info()).field("state", &self.state()).finish()
    }
}

impl Player {
    /// Opens `path` for playback, paused on the first frame. Frames are produced at
    /// min(native, `client_size`) pixels, aspect preserved.
    pub fn open(path: &Path, client_size: (u32, u32)) -> Result<Self, OpenError> {
        match std::fs::metadata(path) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(OpenError::not_found()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Err(OpenError::unreadable()),
            Err(_) => return Err(OpenError::not_found()),
        }
        MediaPlayer::open(path, client_size).map(|m| Self { backend: Backend::Media(m) })
    }

    /// The deterministic synthetic source (no file): 1280x720, 30 fps, 30 s, no audio.
    pub fn test_pattern(client_size: (u32, u32)) -> Self {
        Self { backend: Backend::Pattern(PatternPlayer::new(client_size)) }
    }

    pub fn info(&self) -> VideoInfo {
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().info.clone(),
            Backend::Media(m) => m.sh.info.clone(),
        }
    }

    pub fn state(&self) -> PlayerState {
        match &self.backend {
            Backend::Pattern(p) => p.state(),
            Backend::Media(m) => m.state(),
        }
    }

    /// Starts or resumes playback; at the end it restarts from the beginning.
    pub fn play(&self) {
        match &self.backend {
            Backend::Pattern(p) => p.play(),
            Backend::Media(m) => m.play(),
        }
    }

    pub fn pause(&self) {
        match &self.backend {
            Backend::Pattern(p) => p.pause(),
            Backend::Media(m) => m.pause(),
        }
    }

    pub fn toggle_play(&self) {
        if self.state() == PlayerState::Playing {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Seeks to `ms` (clamped to the duration). `accurate = false` lands on the keyframe at or
    /// before `ms` (fast scrubbing); `true` lands on the frame containing `ms`. Keeps the
    /// playing / paused state; seeking back from `Ended` pauses.
    pub fn seek(&self, ms: u64, accurate: bool) {
        match &self.backend {
            Backend::Pattern(p) => p.seek(ms, accurate),
            Backend::Media(m) => m.seek(ms, accurate),
        }
    }

    /// Pauses and moves `delta` frames forward (positive) or back (negative), within the stream.
    pub fn step(&self, delta: i8) {
        match &self.backend {
            Backend::Pattern(p) => p.step(delta),
            Backend::Media(m) => m.step(delta),
        }
    }

    /// Playback rate, clamped to [`RATE_RANGE`]; non-finite values are ignored.
    pub fn set_rate(&self, rate: f32) {
        if !rate.is_finite() {
            return;
        }
        let rate = rate.clamp(*RATE_RANGE.start(), *RATE_RANGE.end());
        match &self.backend {
            Backend::Pattern(p) => p.set_rate(rate),
            Backend::Media(m) => m.set_rate(rate),
        }
    }

    pub fn rate(&self) -> f32 {
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().rate,
            Backend::Media(m) => m.sh.st.lock().rate,
        }
    }

    /// Linear volume, clamped to `0.0..=1.0`; non-finite values are ignored.
    pub fn set_volume(&self, vol: f32) {
        if !vol.is_finite() {
            return;
        }
        let vol = vol.clamp(0.0, 1.0);
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().volume = vol,
            Backend::Media(m) => m.set_volume(vol),
        }
    }

    pub fn volume(&self) -> f32 {
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().volume,
            Backend::Media(m) => m.sh.st.lock().volume,
        }
    }

    pub fn set_muted(&self, muted: bool) {
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().muted = muted,
            Backend::Media(m) => m.set_muted(muted),
        }
    }

    pub fn is_muted(&self) -> bool {
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().muted,
            Backend::Media(m) => m.sh.st.lock().muted,
        }
    }

    /// The window's client size in pixels; later frames use min(native, client). A media player
    /// re-targets its decoder 150 ms after the last change; the UI scales the frame meanwhile.
    pub fn set_client_size(&self, w: u32, h: u32) {
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().client = (w, h),
            Backend::Media(m) => m.set_client_size(w, h),
        }
    }

    /// `PostMessageW(hwnd, msg, 0, 0)` when a new frame is ready or the state changes, from the
    /// pipeline threads. `hwnd = 0` turns it off. The test pattern never posts: poll it on the
    /// pacer.
    pub fn set_notify(&self, hwnd: isize, msg: u32) {
        let n = (hwnd != 0).then_some((hwnd, msg));
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().notify = n,
            Backend::Media(m) => m.sh.st.lock().notify = n,
        }
    }

    /// The frame due now, if it differs from the last one this returned; `None` otherwise.
    pub fn poll_frame(&self) -> Option<FrameRef> {
        match &self.backend {
            Backend::Pattern(p) => p.poll_frame(),
            Backend::Media(m) => m.poll_frame(),
        }
    }

    /// The frame for the current position (for capture and repaint), produced if needed.
    pub fn latest_frame(&self) -> Option<FrameRef> {
        match &self.backend {
            Backend::Pattern(p) => p.latest_frame(),
            Backend::Media(m) => m.latest_frame(),
        }
    }

    pub fn position_ms(&self) -> u64 {
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().tick().round() as u64,
            Backend::Media(m) => m.position_ms(),
        }
    }

    pub fn duration_ms(&self) -> u64 {
        match &self.backend {
            Backend::Pattern(p) => p.inner.lock().info.duration_ms,
            Backend::Media(m) => m.sh.info.duration_ms,
        }
    }

    /// Test hook: advances the test pattern's clock.
    #[cfg(test)]
    fn advance(&self, ms: u64) {
        if let Backend::Pattern(p) = &self.backend {
            p.inner.lock().skew += Duration::from_millis(ms);
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // The media backend tears its threads down in its own `Drop`.
        if let Backend::Pattern(p) = &self.backend {
            let mut i = p.inner.lock();
            i.notify = None;
            i.state = PlayerState::Paused;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn facade_is_thread_safe_and_opens_only_files() {
        assert_send_sync::<Player>();
        assert_send_sync::<FrameRef>();
        assert_eq!(Player::open(Path::new(r"C:\aether-video-missing\a.mp4"), (640, 360)).unwrap_err(), OpenError::not_found());
        let dir = std::env::temp_dir();
        assert_eq!(Player::open(&dir, (640, 360)).unwrap_err(), OpenError::not_found());
        // Not a video: a plain sentence, never a raw code, and no panic or hang.
        for (name, bytes) in [("mp4", &b"not really a video"[..]), ("mkv", &[][..]), ("avi", &[0u8; 4096][..])] {
            let file = dir.join(format!("aether-video-player-test-{}.{name}", std::process::id()));
            std::fs::write(&file, bytes).unwrap();
            let e = Player::open(&file, (640, 360)).unwrap_err();
            std::fs::remove_file(&file).unwrap();
            assert!(!e.message.contains("0x") && e.message.ends_with('.'), "{name}: {e}");
        }
        let p = Player::test_pattern((640, 360));
        assert_eq!(p.state(), PlayerState::Paused);
        assert_eq!(p.position_ms(), 0);
        assert_eq!(p.duration_ms(), 30_000);
        let info = p.info();
        assert_eq!((info.width, info.height, info.fps, info.has_audio), (1280, 720, 30.0, false));
    }

    #[test]
    fn frames_are_deterministic_bgra_and_fit_the_client() {
        let p = Player::test_pattern((640, 480));
        let f = p.poll_frame().expect("first poll yields a frame");
        assert_eq!((f.width, f.height, f.stride, f.pts_ms), (640, 360, 640 * 4, 0));
        assert_eq!(f.bgra.len(), 640 * 360 * 4);
        assert!(f.bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 255), "opaque");
        assert_eq!(&f.bgra[..4], &[192, 192, 192, 255], "first bar");
        assert!(p.poll_frame().is_none(), "same frame is not handed out twice");
        let again = p.latest_frame().unwrap();
        assert_eq!((again.gen, &again.bgra[..]), (f.gen, &f.bgra[..]));
        assert_eq!(&pattern(64, 36, 3)[..], &pattern(64, 36, 3)[..]);
        assert_ne!(&pattern(64, 36, 3)[..], &pattern(64, 36, 4)[..], "the marker moves");

        p.set_client_size(4000, 4000);
        let big = p.poll_frame().expect("new size, new frame");
        assert_eq!((big.width, big.height), (1280, 720), "never upscaled");
        assert!(big.gen > f.gen);
        assert_eq!(output_size((1920, 1080), (0, 0)), (1920, 1080));
        assert_eq!(output_size((1920, 1080), (960, 1000)), (960, 540));
        assert_eq!(output_size((1080, 1920), (1000, 960)), (540, 960));
    }

    #[test]
    fn play_pause_rate_and_end_follow_the_clock() {
        let p = Player::test_pattern((320, 180));
        p.play();
        assert_eq!(p.state(), PlayerState::Playing);
        p.advance(1_000);
        let pos = p.position_ms();
        assert!((1_000..1_100).contains(&pos), "{pos}");
        p.set_rate(2.0);
        p.advance(1_000);
        let pos2 = p.position_ms();
        assert!((3_000..3_200).contains(&pos2), "{pos2}");
        p.pause();
        let held = p.position_ms();
        p.advance(5_000);
        assert_eq!(p.position_ms(), held, "paused holds position");
        p.toggle_play();
        assert_eq!(p.state(), PlayerState::Playing);
        p.advance(60_000);
        assert_eq!(p.state(), PlayerState::Ended);
        assert_eq!(p.position_ms(), 30_000);
        let last = p.poll_frame().unwrap();
        assert_eq!(last.pts_ms, 29_967, "the last frame stays on screen");
        p.play();
        assert_eq!(p.state(), PlayerState::Playing);
        assert!(p.position_ms() < 100, "play at the end restarts");
    }

    #[test]
    fn seek_and_step_land_on_frames_and_keyframes() {
        let p = Player::test_pattern((320, 180));
        p.seek(12_345, true);
        assert_eq!(p.position_ms(), 12_345);
        assert_eq!(p.poll_frame().unwrap().pts_ms, 12_333);
        p.seek(12_345, false);
        assert_eq!(p.position_ms(), 12_000, "keyframe seek");
        p.seek(99_000, true);
        assert_eq!(p.position_ms(), 30_000);
        p.step(-1);
        assert_eq!(p.state(), PlayerState::Paused);
        assert_eq!(p.poll_frame().unwrap().pts_ms, 29_933);
        p.seek(0, true);
        p.step(1);
        p.step(1);
        assert_eq!(p.poll_frame().unwrap().pts_ms, 67);
        p.step(-5);
        assert_eq!(p.position_ms(), 0, "clamped at the start");
        p.play();
        p.step(1);
        assert_eq!(p.state(), PlayerState::Paused, "step pauses");
        p.seek(29_990, true);
        p.step(1);
        assert_eq!(p.poll_frame().unwrap().pts_ms, 29_967, "clamped at the last frame");
    }

    #[test]
    fn rate_volume_and_mute_are_clamped() {
        let p = Player::test_pattern((0, 0));
        assert_eq!(p.rate(), 1.0);
        p.set_rate(8.0);
        assert_eq!(p.rate(), 2.0);
        p.set_rate(0.0);
        assert_eq!(p.rate(), 0.25);
        p.set_rate(f32::NAN);
        assert_eq!(p.rate(), 0.25);
        p.set_volume(1.5);
        assert_eq!(p.volume(), 1.0);
        p.set_volume(-1.0);
        assert_eq!(p.volume(), 0.0);
        p.set_volume(f32::INFINITY);
        assert_eq!(p.volume(), 0.0);
        p.set_volume(0.4);
        p.set_muted(true);
        assert!(p.is_muted());
        assert_eq!(p.volume(), 0.4, "mute keeps the volume");
        p.set_notify(0x1234, 0x8001);
        p.set_notify(0, 0);
    }

    #[test]
    fn open_errors_are_plain_and_actionable() {
        use windows::Win32::Foundation::{E_FAIL, ERROR_FILE_NOT_FOUND};
        use windows::Win32::Media::MediaFoundation::{MF_E_TOPO_CODEC_NOT_FOUND, MF_E_UNSUPPORTED_BYTESTREAM_TYPE};
        let cases = [
            ("hvc1", "HEVC", "HEVC Video Extensions", store_pid::HEVC),
            ("H.265", "HEVC", "HEVC Video Extensions", store_pid::HEVC),
            ("av01", "AV1", "AV1 Video Extension", store_pid::AV1),
            ("VP9", "VP9", "VP9 Video Extensions", store_pid::VP9),
            ("MPEG-2", "MPEG-2", "MPEG-2 Video Extension", store_pid::MPEG2),
            ("Opus", "WebM", "Web Media Extensions", store_pid::WEB_MEDIA),
        ];
        for (hint, name, ext, pid) in cases {
            let e = OpenError::missing_codec(hint);
            assert_eq!(e.message, format!("Windows can't decode {name}. Get {ext}."));
            assert_eq!(e.codec_hint.as_deref(), Some(name));
            assert_eq!(e.store_pid, Some(pid));
            assert_eq!(e.store_uri().unwrap(), format!("ms-windows-store://pdp/?ProductId={pid}"));
        }
        let unknown = OpenError::missing_codec("RV40");
        assert_eq!((unknown.message.as_str(), unknown.store_pid), ("Windows can't decode RV40.", None));
        assert_eq!(OpenError::missing_codec(" ").message, "Windows can't decode this video.");

        assert_eq!(OpenError::from_hresult(ERROR_FILE_NOT_FOUND.to_hresult(), None), OpenError::not_found());
        assert_eq!(OpenError::from_hresult(MF_E_TOPO_CODEC_NOT_FOUND, Some("hev1")).store_pid, Some(store_pid::HEVC));
        assert_eq!(OpenError::from_hresult(MF_E_UNSUPPORTED_BYTESTREAM_TYPE, None), OpenError::unsupported_format());
        for e in [
            OpenError::from_hresult(E_FAIL, None),
            OpenError::from_hresult(MF_E_TOPO_CODEC_NOT_FOUND, None),
            OpenError::unreadable(),
        ] {
            let m = e.to_string();
            assert!(!m.contains("0x") && !m.contains("HRESULT") && m.ends_with('.'), "{m}");
        }
    }
}
