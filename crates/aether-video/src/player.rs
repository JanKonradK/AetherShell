//! The locked `Player` facade (frozen after v6.0-M3-W0).
//!
//! W1B (`ui`, `hud`, `srt`, `playlist`, `smtc`, `host`) uses only the public items in this file.
//! W1A replaces the body of [`Player`] with the real pipeline (`source`, `audio`, `clock`, `sync`,
//! `stretch`) and keeps every public signature and documented behaviour below.
//!
//! The W0 body is a deterministic synthetic source: colour bars with a moving marker block,
//! 1280x720 at 30 fps for 30 s, keyframes every second, no audio. It runs the full
//! play / pause / seek / step / rate / volume / mute state machine on a wall clock, so the UI can
//! be built and tested before the pipeline exists.

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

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

/// A video player. `Send + Sync`: every method takes `&self`; share it with `Arc` when needed.
/// Dropping it stops playback and releases the pipeline.
pub struct Player {
    inner: Mutex<Inner>,
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let i = self.inner.lock();
        f.debug_struct("Player").field("info", &i.info).field("state", &i.state).finish()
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
        Ok(Self::test_pattern(client_size))
    }

    /// The deterministic synthetic source (no file): 1280x720, 30 fps, 30 s, no audio.
    pub fn test_pattern(client_size: (u32, u32)) -> Self {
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

    pub fn info(&self) -> VideoInfo {
        self.inner.lock().info.clone()
    }

    pub fn state(&self) -> PlayerState {
        let mut i = self.inner.lock();
        i.tick();
        i.state
    }

    /// Starts or resumes playback; at the end it restarts from the beginning.
    pub fn play(&self) {
        let mut i = self.inner.lock();
        i.tick();
        if i.state == PlayerState::Ended {
            i.anchor_ms = 0.0;
            i.state = PlayerState::Paused;
        }
        i.set_state(PlayerState::Playing);
    }

    pub fn pause(&self) {
        let mut i = self.inner.lock();
        i.tick();
        if i.state == PlayerState::Playing {
            i.set_state(PlayerState::Paused);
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
        let mut i = self.inner.lock();
        let target = if accurate { ms } else { ms - ms % KEYFRAME_MS };
        i.move_to(target as f64);
    }

    /// Pauses and moves `delta` frames forward (positive) or back (negative), within the stream.
    pub fn step(&self, delta: i8) {
        let mut i = self.inner.lock();
        i.set_state(PlayerState::Paused);
        let index = i.index_at(i.anchor_ms) as i64 + i64::from(delta);
        let target = i.index_ms(index.clamp(0, i.last_index() as i64) as u64);
        i.move_to(target);
    }

    /// Playback rate, clamped to [`RATE_RANGE`]; non-finite values are ignored.
    pub fn set_rate(&self, rate: f32) {
        if !rate.is_finite() {
            return;
        }
        let mut i = self.inner.lock();
        i.rebase();
        i.rate = rate.clamp(*RATE_RANGE.start(), *RATE_RANGE.end());
    }

    pub fn rate(&self) -> f32 {
        self.inner.lock().rate
    }

    /// Linear volume, clamped to `0.0..=1.0`; non-finite values are ignored.
    pub fn set_volume(&self, vol: f32) {
        if vol.is_finite() {
            self.inner.lock().volume = vol.clamp(0.0, 1.0);
        }
    }

    pub fn volume(&self) -> f32 {
        self.inner.lock().volume
    }

    pub fn set_muted(&self, muted: bool) {
        self.inner.lock().muted = muted;
    }

    pub fn is_muted(&self) -> bool {
        self.inner.lock().muted
    }

    /// The window's client size in pixels; later frames use min(native, client).
    pub fn set_client_size(&self, w: u32, h: u32) {
        self.inner.lock().client = (w, h);
    }

    /// `PostMessageW(hwnd, msg, 0, 0)` when a new frame is ready or the state changes, from the
    /// pipeline threads. `hwnd = 0` turns it off. The W0 source never posts: poll on the pacer.
    pub fn set_notify(&self, hwnd: isize, msg: u32) {
        self.inner.lock().notify = (hwnd != 0).then_some((hwnd, msg));
    }

    /// The frame due now, if it differs from the last one this returned; `None` otherwise.
    pub fn poll_frame(&self) -> Option<FrameRef> {
        let mut i = self.inner.lock();
        let key = i.frame_key();
        if i.delivered == Some(key) {
            return None;
        }
        i.delivered = Some(key);
        Some(i.frame_for(key))
    }

    /// The frame for the current position (for capture and repaint), produced if needed.
    pub fn latest_frame(&self) -> Option<FrameRef> {
        let mut i = self.inner.lock();
        let key = i.frame_key();
        Some(i.frame_for(key))
    }

    pub fn position_ms(&self) -> u64 {
        self.inner.lock().tick().round() as u64
    }

    pub fn duration_ms(&self) -> u64 {
        self.inner.lock().info.duration_ms
    }

    /// Test hook: advances the player's clock.
    #[cfg(test)]
    fn advance(&self, ms: u64) {
        self.inner.lock().skew += Duration::from_millis(ms);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let mut i = self.inner.lock();
        i.notify = None;
        i.state = PlayerState::Paused;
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
        let file = dir.join(format!("aether-video-player-test-{}.mp4", std::process::id()));
        std::fs::write(&file, b"not really a video").unwrap();
        let p = Player::open(&file, (640, 360)).unwrap();
        std::fs::remove_file(&file).unwrap();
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
