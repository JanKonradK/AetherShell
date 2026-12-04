//! WASAPI shared-mode, event-driven audio render, re-opened when the default device changes.
//!
//! One MTA thread per player (MMCSS "Pro Audio" through [`crate::mf_dyn::AvrtGuard`]) owns the
//! device enumerator, an `IMMNotificationClient`, the `IAudioClient` and the WSOLA stretcher.
//! The stream is opened with the source's native rate and channel count as 32-bit float;
//! `AUTOCONVERTPCM | SRC_DEFAULT_QUALITY` lets Windows convert to the mix format. The decoder
//! pushes contiguous raw PCM ([`AudioOutput::push`]); the thread stretches it to the playback
//! rate, applies volume / mute with a short ramp, and records every write in the
//! [`Timeline`] the master clock reads ([`AudioOutput::position`]).
//!
//! No audio device (or no audio service) is not an error for playback: [`AudioOutput::start`]
//! returns `None` and the player runs on the system clock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::core::{implement, Result as WinResult, GUID, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    eConsole, eRender, EDataFlow, ERole, IAudioClient, IAudioClock, IAudioRenderClient, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Threading::WaitForMultipleObjects;

use crate::clock::{AudioPosition, Handle, Timeline};
use crate::mf_dyn::AvrtGuard;
use crate::source::ComApartment;
use crate::stretch::Wsola;

/// Native PCM format of the audio stream (interleaved `f32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Requested device buffer.
const BUFFER_HNS: i64 = 500_000; // 50 ms
/// How far the clock interpolates past the last device position sample.
const MAX_INTERP_S: f64 = 0.03;
/// How long [`AudioOutput::start`] waits for the device.
const START_TIMEOUT: Duration = Duration::from_secs(3);

/// Default speaker mask for a channel count (0 lets Windows pick).
pub fn channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4,
        2 => 0x3,
        3 => 0x7,
        4 => 0x33,
        5 => 0x37,
        6 => 0x3F,
        7 => 0x13F,
        8 => 0x63F,
        _ => 0,
    }
}

/// The float `WAVEFORMATEXTENSIBLE` for `fmt`.
pub fn wave_format(fmt: AudioFormat) -> WAVEFORMATEXTENSIBLE {
    let ch = fmt.channels.max(1);
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: ch,
            nSamplesPerSec: fmt.sample_rate,
            nAvgBytesPerSec: fmt.sample_rate * u32::from(ch) * 4,
            nBlockAlign: ch * 4,
            wBitsPerSample: 32,
            cbSize: (std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: channel_mask(ch),
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

/// Applies a linear gain ramp from `from` to `to` across `dst` (`channels` interleaved).
pub fn apply_gain(dst: &mut [f32], src: &[f32], channels: usize, from: f32, to: f32) {
    let frames = (dst.len() / channels.max(1)).max(1);
    let step = (to - from) / frames as f32;
    for (i, (d, s)) in dst.chunks_exact_mut(channels).zip(src.chunks_exact(channels)).enumerate() {
        let g = from + step * (i + 1) as f32;
        for (d, s) in d.iter_mut().zip(s) {
            *d = s * g;
        }
    }
}

struct RawChunk {
    pts_ms: f64,
    data: Vec<f32>,
}

struct Ctl {
    raw: VecDeque<RawChunk>,
    raw_frames: usize,
    playing: bool,
    serial: u64,
    rate: f64,
    eos: bool,
    quit: bool,
    rebind: bool,
}

struct Pos {
    serial: u64,
    timeline: Timeline,
    dev_s: f64,
    at: Instant,
    running: bool,
}

struct Shared {
    fmt: AudioFormat,
    wake: Handle,
    ctl: Mutex<Ctl>,
    pos: Mutex<Pos>,
    volume: AtomicU32,
    muted: AtomicBool,
    device_ok: AtomicBool,
    drained: AtomicBool,
}

impl AudioPosition for Shared {
    fn media_ms(&self) -> Option<f64> {
        let p = self.pos.lock();
        let interp = if p.running { p.at.elapsed().as_secs_f64().min(MAX_INTERP_S) } else { 0.0 };
        p.timeline.media_at(p.dev_s + interp)
    }
}

/// The audio render thread of one player.
pub struct AudioOutput {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for AudioOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioOutput").field("format", &self.shared.fmt).finish()
    }
}

impl AudioOutput {
    /// Opens the default render device for `fmt`. `None` when there is no usable device.
    pub fn start(fmt: AudioFormat) -> Option<Self> {
        if fmt.sample_rate == 0 || fmt.channels == 0 {
            return None;
        }
        let shared = Arc::new(Shared {
            fmt,
            wake: Handle::event().ok()?,
            ctl: Mutex::new(Ctl {
                raw: VecDeque::new(),
                raw_frames: 0,
                playing: false,
                serial: 0,
                rate: 1.0,
                eos: false,
                quit: false,
                rebind: false,
            }),
            pos: Mutex::new(Pos { serial: 0, timeline: Timeline::new(), dev_s: 0.0, at: Instant::now(), running: false }),
            volume: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            device_ok: AtomicBool::new(false),
            drained: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let sh = shared.clone();
        let thread = std::thread::Builder::new().name("aether-video-audio".into()).spawn(move || run(sh, tx)).ok()?;
        let out = Self { shared, thread: Some(thread) };
        match rx.recv_timeout(START_TIMEOUT) {
            Ok(true) => Some(out),
            _ => None, // `Drop` stops and joins the thread.
        }
    }

    pub fn format(&self) -> AudioFormat {
        self.shared.fmt
    }

    /// The clock source of this output.
    pub fn position(&self) -> Arc<dyn AudioPosition> {
        self.shared.clone()
    }

    /// Queues contiguous PCM; `pts_ms` of the first chunk after a flush anchors the media time.
    pub fn push(&self, pts_ms: f64, data: Vec<f32>) {
        let frames = data.len() / usize::from(self.shared.fmt.channels);
        if frames == 0 {
            return;
        }
        {
            let mut c = self.shared.ctl.lock();
            c.raw_frames += frames;
            c.raw.push_back(RawChunk { pts_ms, data });
        }
        self.shared.drained.store(false, Ordering::Release);
        self.shared.wake.set();
    }

    /// Media milliseconds queued and not yet taken by the render thread.
    pub fn queued_ms(&self) -> f64 {
        self.shared.ctl.lock().raw_frames as f64 * 1000.0 / f64::from(self.shared.fmt.sample_rate)
    }

    fn ctl(&self, f: impl FnOnce(&mut Ctl)) {
        f(&mut self.shared.ctl.lock());
        self.shared.wake.set();
    }

    pub fn play(&self) {
        self.ctl(|c| c.playing = true);
    }

    pub fn pause(&self) {
        self.ctl(|c| c.playing = false);
        self.shared.pos.lock().running = false;
    }

    /// Drops everything queued or buffered (seek). The clock holds until new audio plays.
    pub fn flush(&self) {
        let serial = {
            let mut c = self.shared.ctl.lock();
            c.raw.clear();
            c.raw_frames = 0;
            c.eos = false;
            c.serial += 1;
            c.serial
        };
        {
            let mut p = self.shared.pos.lock();
            p.serial = serial;
            p.timeline.reset();
            p.dev_s = 0.0;
            p.running = false;
        }
        self.shared.drained.store(false, Ordering::Release);
        self.shared.wake.set();
    }

    /// No more audio will be pushed until the next flush.
    pub fn set_eos(&self) {
        self.ctl(|c| c.eos = true);
    }

    pub fn set_rate(&self, rate: f64) {
        self.ctl(|c| c.rate = rate);
    }

    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }

    pub fn set_muted(&self, m: bool) {
        self.shared.muted.store(m, Ordering::Release);
    }

    /// `true` once end of stream was signalled and every sample has played.
    pub fn drained(&self) -> bool {
        self.shared.drained.load(Ordering::Acquire)
    }

    /// `false` while no output device is open (all devices removed).
    pub fn device_ok(&self) -> bool {
        self.shared.device_ok.load(Ordering::Acquire)
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.shared.ctl.lock().quit = true;
        self.shared.wake.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[implement(IMMNotificationClient)]
struct Notifier {
    shared: Arc<Shared>,
}

impl IMMNotificationClient_Impl for Notifier_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> WinResult<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> WinResult<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> WinResult<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> WinResult<()> {
        // Re-opening must not happen inside the callback: flag it for the render thread.
        if flow == eRender && role == eConsole {
            self.shared.ctl.lock().rebind = true;
            self.shared.wake.set();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> WinResult<()> {
        Ok(())
    }
}

/// One open device stream.
struct Device {
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    freq: f64,
    buffer: u32,
    event: Handle,
}

impl Device {
    fn open(en: &IMMDeviceEnumerator, fmt: AudioFormat) -> WinResult<Self> {
        let event = Handle::event()?;
        let wfx = wave_format(fmt);
        // SAFETY: COM calls on this MTA thread; `wfx` outlives `Initialize`.
        unsafe {
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_HNS,
                0,
                (&raw const wfx).cast::<WAVEFORMATEX>(),
                None::<*const GUID>,
            )?;
            client.SetEventHandle(event.raw())?;
            let buffer = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let freq = clock.GetFrequency()?.max(1) as f64;
            Ok(Self { client, render, clock, freq, buffer, event })
        }
    }

    fn stop(&self) {
        // SAFETY: COM on the owning thread.
        unsafe {
            let _ = self.client.Stop();
        }
    }

    fn played_s(&self) -> Option<f64> {
        let mut pos = 0u64;
        // SAFETY: COM on the owning thread; valid out-pointer.
        unsafe { self.clock.GetPosition(&mut pos, None) }.ok()?;
        Some(pos as f64 / self.freq)
    }
}

/// A stretched run waiting for the device.
struct OutChunk {
    media_ms: f64,
    rate: f64,
    data: Vec<f32>,
    off: usize,
}

/// Render-thread state.
struct Local {
    wsola: Wsola,
    base_ms: Option<f64>,
    out: VecDeque<OutChunk>,
    serial: u64,
    started: bool,
    gain: f32,
}

impl Local {
    fn reset(&mut self) {
        self.wsola.reset();
        self.base_ms = None;
        self.out.clear();
        self.started = false;
    }

    /// Makes at least one output chunk available. `false` when starved.
    fn refill(&mut self, sh: &Shared) -> bool {
        let sr = f64::from(sh.fmt.sample_rate);
        loop {
            if let Some(c) = self.wsola.pull() {
                let media_ms = self.base_ms.unwrap_or(0.0) + c.input_pos * 1000.0 / sr;
                self.out.push_back(OutChunk { media_ms, rate: c.rate, data: c.data, off: 0 });
                return true;
            }
            let (chunk, eos) = {
                let mut c = sh.ctl.lock();
                if c.serial != self.serial {
                    return false;
                }
                let chunk = c.raw.pop_front();
                if let Some(ch) = &chunk {
                    c.raw_frames = c.raw_frames.saturating_sub(ch.data.len() / usize::from(sh.fmt.channels));
                }
                (chunk, c.eos)
            };
            match chunk {
                Some(ch) => {
                    self.base_ms.get_or_insert(ch.pts_ms);
                    self.wsola.push(&ch.data);
                }
                None if eos => {
                    let Some(c) = self.wsola.flush() else { return false };
                    let media_ms = self.base_ms.unwrap_or(0.0) + c.input_pos * 1000.0 / sr;
                    self.out.push_back(OutChunk { media_ms, rate: c.rate, data: c.data, off: 0 });
                    return true;
                }
                None => return false,
            }
        }
    }

    /// Writes as much as the device buffer takes. Returns the padding after the write.
    fn fill(&mut self, sh: &Shared, d: &Device) -> WinResult<u32> {
        let ch = usize::from(sh.fmt.channels);
        // SAFETY: COM on the owning thread.
        let padding = unsafe { d.client.GetCurrentPadding() }?;
        let mut avail = d.buffer.saturating_sub(padding) as usize;
        let mut written = 0usize;
        while avail > 0 {
            if self.out.is_empty() && !self.refill(sh) {
                break;
            }
            let Some(c) = self.out.front_mut() else { break };
            let frames = c.data.len() / ch;
            let n = (frames - c.off).min(avail);
            if n > 0 {
                let target = if sh.muted.load(Ordering::Acquire) { 0.0 } else { f32::from_bits(sh.volume.load(Ordering::Acquire)) };
                // SAFETY: the render client hands out `n * ch` writable floats until ReleaseBuffer.
                unsafe {
                    let p = d.render.GetBuffer(n as u32)?.cast::<f32>();
                    let dst = std::slice::from_raw_parts_mut(p, n * ch);
                    apply_gain(dst, &c.data[c.off * ch..(c.off + n) * ch], ch, self.gain, target);
                    d.render.ReleaseBuffer(n as u32, 0)?;
                }
                self.gain = target;
                let media = c.media_ms + c.off as f64 * 1000.0 * c.rate / f64::from(sh.fmt.sample_rate);
                let mut p = sh.pos.lock();
                if p.serial == self.serial {
                    p.timeline.push(n as u64, sh.fmt.sample_rate, media, c.rate);
                }
                c.off += n;
                avail -= n;
                written += n;
            }
            if c.off * ch >= c.data.len() {
                self.out.pop_front();
            }
        }
        Ok(padding + written as u32)
    }
}

fn run(sh: Arc<Shared>, ready: mpsc::Sender<bool>) {
    let _com = ComApartment::mta();
    let _mmcss = AvrtGuard::join("Pro Audio").ok();
    // SAFETY: COM is initialised on this thread.
    let en: IMMDeviceEnumerator = match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
        Ok(e) => e,
        Err(_) => {
            let _ = ready.send(false);
            return;
        }
    };
    let Ok(mut dev) = Device::open(&en, sh.fmt).map(Some) else {
        let _ = ready.send(false);
        return;
    };
    let notifier: IMMNotificationClient = Notifier { shared: sh.clone() }.into();
    // SAFETY: COM on this thread; unregistered before returning.
    let registered = unsafe { en.RegisterEndpointNotificationCallback(&notifier) }.is_ok();
    sh.device_ok.store(true, Ordering::Release);
    let _ = ready.send(true);

    let mut l = Local {
        wsola: Wsola::new(sh.fmt.sample_rate, sh.fmt.channels),
        base_ms: None,
        out: VecDeque::new(),
        serial: 0,
        started: false,
        gain: f32::from_bits(sh.volume.load(Ordering::Acquire)),
    };
    let mut retry_at: Option<Instant> = None;
    let mut empty_since: Option<Instant> = None;
    loop {
        {
            let mut handles = vec![sh.wake.raw()];
            if let Some(d) = &dev {
                handles.push(d.event.raw());
            }
            // A stopped stream signals no events: idle at 1 Hz while paused or without a device.
            let timeout = if dev.is_some() && l.started { 100 } else { 1000 };
            // SAFETY: valid handles owned by this thread / `sh`.
            let _ = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
        }
        let (quit, serial, playing, rate, mut rebind, eos) = {
            let mut c = sh.ctl.lock();
            let r = (c.quit, c.serial, c.playing, c.rate, c.rebind, c.eos);
            c.rebind = false;
            r
        };
        if quit {
            break;
        }
        if serial != l.serial {
            if let Some(d) = &dev {
                d.stop();
                // SAFETY: COM on the owning thread; the stream is stopped.
                let _ = unsafe { d.client.Reset() };
            }
            l.reset();
            l.serial = serial;
            let mut p = sh.pos.lock();
            if p.serial == serial {
                p.timeline.reset();
                p.dev_s = 0.0;
                p.running = false;
            }
        }
        if dev.is_none() && retry_at.is_some_and(|t| t <= Instant::now()) {
            rebind = true;
        }
        if rebind {
            if let Some(d) = dev.take() {
                d.stop();
            }
            l.started = false;
            dev = Device::open(&en, sh.fmt).ok();
            retry_at = dev.is_none().then(|| Instant::now() + Duration::from_secs(2));
            sh.device_ok.store(dev.is_some(), Ordering::Release);
            let mut p = sh.pos.lock();
            if p.serial == l.serial {
                // Unplayed frames on the old device are lost; the clock holds until new ones play.
                p.timeline.reset();
                p.dev_s = 0.0;
                p.running = false;
            }
        }
        if (l.wsola.rate() - rate).abs() > 1e-9 {
            l.wsola.set_rate(rate);
        }
        let Some(d) = &dev else { continue };
        let padding = match l.fill(&sh, d) {
            Ok(p) => p,
            Err(e) => {
                if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                    sh.ctl.lock().rebind = true;
                    sh.wake.set();
                }
                continue;
            }
        };
        if playing && !l.started {
            // SAFETY: COM on the owning thread.
            l.started = unsafe { d.client.Start() }.is_ok();
        } else if !playing && l.started {
            d.stop();
            l.started = false;
        }
        let mut played_all = false;
        if let Some(s) = d.played_s() {
            let mut p = sh.pos.lock();
            if p.serial == l.serial {
                p.dev_s = s;
                p.at = Instant::now();
                p.running = l.started;
                p.timeline.prune(s);
                played_all = s + 0.001 >= p.timeline.written_s();
            }
        }
        // Drained once everything was written and the device position reached it (the padding
        // empties a device latency earlier); a driver whose position never quite gets there is
        // given 250 ms.
        let empty = eos && padding == 0 && l.out.is_empty() && l.wsola.pending_frames() == 0 && sh.ctl.lock().raw.is_empty();
        let since = *empty_since.get_or_insert_with(Instant::now);
        if !empty {
            empty_since = None;
        }
        let drained = empty && l.started && (played_all || since.elapsed() >= Duration::from_millis(250));
        sh.drained.store(drained, Ordering::Release);
    }
    if let Some(d) = dev.take() {
        d.stop();
    }
    if registered {
        // SAFETY: registered above on this thread.
        let _ = unsafe { en.UnregisterEndpointNotificationCallback(&notifier) };
    }
    sh.device_ok.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_format_is_float_extensible() {
        let w = wave_format(AudioFormat { sample_rate: 44_100, channels: 6 });
        let f = w.Format;
        let (tag, ch, sr, avg, align, bits, cb) =
            (f.wFormatTag, f.nChannels, f.nSamplesPerSec, f.nAvgBytesPerSec, f.nBlockAlign, f.wBitsPerSample, f.cbSize);
        assert_eq!((tag, ch, sr, avg, align, bits, cb), (0xFFFE, 6, 44_100, 44_100 * 24, 24, 32, 22));
        let (mask, sub) = (w.dwChannelMask, w.SubFormat);
        assert_eq!((mask, sub), (0x3F, KSDATAFORMAT_SUBTYPE_IEEE_FLOAT));
        assert_eq!(channel_mask(2), 0x3);
        assert_eq!(channel_mask(11), 0);
    }

    #[test]
    fn gain_ramps_and_mutes() {
        let src = vec![1.0f32; 8];
        let mut dst = vec![0.0f32; 8];
        apply_gain(&mut dst, &src, 2, 0.0, 1.0);
        assert_eq!(dst, [0.25, 0.25, 0.5, 0.5, 0.75, 0.75, 1.0, 1.0]);
        apply_gain(&mut dst, &src, 2, 0.5, 0.5);
        assert!(dst.iter().all(|v| *v == 0.5));
        apply_gain(&mut dst, &src, 2, 0.0, 0.0);
        assert!(dst.iter().all(|v| *v == 0.0));
    }

    /// Opens the real default device when there is one; machines without audio skip cleanly.
    #[test]
    fn device_plays_and_drives_the_clock() {
        let fmt = AudioFormat { sample_rate: 48_000, channels: 2 };
        let Some(out) = AudioOutput::start(fmt) else {
            eprintln!("no audio device; skipped");
            return;
        };
        assert!(out.device_ok());
        out.set_volume(0.0);
        let pos = out.position();
        assert_eq!(pos.media_ms(), None);
        for k in 0..10 {
            out.push(1_000.0 + f64::from(k) * 50.0, vec![0.0; 2_400 * 2]);
        }
        out.set_eos();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(pos.media_ms(), Some(1_000.0), "prefilled but paused");
        out.play();
        let t = Instant::now();
        while !out.drained() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(out.drained(), "all 500 ms played");
        let end = pos.media_ms().unwrap();
        assert!((end - 1_500.0).abs() < 5.0, "{end}");
        out.flush();
        assert_eq!(pos.media_ms(), None);
        out.set_rate(2.0);
        out.push(0.0, vec![0.0; 9_600 * 2]);
        out.set_eos();
        let t = Instant::now();
        while !out.drained() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let end = pos.media_ms().unwrap();
        assert!((150.0..=200.5).contains(&end), "2x reaches the end of the media: {end}");
        assert!(t.elapsed() < Duration::from_millis(1_000));
    }
}
