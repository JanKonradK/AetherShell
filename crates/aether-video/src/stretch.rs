//! WSOLA (waveform-similarity overlap-add) pitch-preserving time-stretch for 0.25-2.0x playback.
//!
//! Pure Rust, any sample rate, interleaved multi-channel `f32`. Each synthesis step takes a
//! periodic-Hann window of 20 ms from the input near its nominal analysis position
//! (`k * hop * rate`), shifted by up to ±6 ms to the offset whose first half best matches
//! (normalised cross-correlation on the channel mix) the natural continuation of the previous
//! segment, and overlap-adds it at `k * hop` in the output. The 50 % overlap of a periodic Hann
//! window sums to exactly one, so the output is a convex blend of input samples: no gain change,
//! no clipping beyond the input's own peak. At `|rate - 1| < 1e-4` input passes through
//! bit-exact.
//!
//! Every emitted [`Chunk`] carries the nominal input frame its first output frame maps to and the
//! rate it was produced at, so the audio clock can map device time back to media time exactly.

use std::collections::VecDeque;

/// `|rate - 1|` below which input passes through untouched.
pub const PASSTHROUGH_EPS: f64 = 1e-4;
/// Window length (two synthesis hops).
const WINDOW_S: f64 = 0.020;
/// Largest shift from the nominal analysis position.
const SEEK_S: f64 = 0.006;

/// A run of output frames.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// Input frame (counted from the last [`Wsola::reset`]) the first output frame maps to.
    pub input_pos: f64,
    /// Input frames consumed per output frame across this chunk.
    pub rate: f64,
    /// Interleaved output samples.
    pub data: Vec<f32>,
}

/// Streaming WSOLA time-stretcher.
#[derive(Debug, Clone)]
pub struct Wsola {
    channels: usize,
    win: usize,
    hop: usize,
    seek: usize,
    window: Vec<f32>,
    rate: f64,
    /// Interleaved input from absolute frame `base`.
    input: VecDeque<f32>,
    /// Channel mix of `input` (one value per frame), for the similarity search.
    mono: VecDeque<f32>,
    base: u64,
    /// Absolute input frame of the next frame to pass through (passthrough mode).
    pass_pos: u64,
    /// Nominal analysis position of the next segment.
    nominal: f64,
    /// Actual start of the previous segment; `None` before the first segment of a run.
    prev: Option<u64>,
    /// Windowed second half of the previous segment (`hop` frames), not yet emitted.
    tail: Vec<f32>,
    /// Absolute input frame of the end of the last emitted content (seamless mode switches).
    content_end: u64,
    /// Input position the next chunk maps to at the latest (keeps reported positions monotonic).
    mapped_end: f64,
    /// Rate the pending `tail` was produced at.
    tail_rate: f64,
}

impl Wsola {
    /// A stretcher for `channels`-channel audio at `sample_rate`, starting at 1.0x.
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        let channels = usize::from(channels.max(1));
        let sr = f64::from(sample_rate.max(1000));
        let hop = ((sr * WINDOW_S / 2.0).round() as usize).max(8);
        let win = hop * 2;
        let seek = ((sr * SEEK_S).round() as usize).max(2);
        let window = (0..win)
            .map(|n| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / win as f64).cos()) as f32)
            .collect();
        Self {
            channels,
            win,
            hop,
            seek,
            window,
            rate: 1.0,
            input: VecDeque::new(),
            mono: VecDeque::new(),
            base: 0,
            pass_pos: 0,
            nominal: 0.0,
            prev: None,
            tail: Vec::new(),
            content_end: 0,
            mapped_end: 0.0,
            tail_rate: 1.0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// Output latency bound in input frames (window plus search range).
    pub fn latency_frames(&self) -> usize {
        self.win + self.seek
    }

    fn passthrough(rate: f64) -> bool {
        (rate - 1.0).abs() < PASSTHROUGH_EPS
    }

    fn end(&self) -> u64 {
        self.base + self.mono.len() as u64
    }

    /// Drops all state and input; positions restart at 0.
    pub fn reset(&mut self) {
        self.input.clear();
        self.mono.clear();
        self.base = 0;
        self.pass_pos = 0;
        self.nominal = 0.0;
        self.prev = None;
        self.tail.clear();
        self.content_end = 0;
        self.mapped_end = 0.0;
    }

    /// Wraps output and advances the monotonic mapping.
    fn emit(&mut self, input_pos: f64, rate: f64, data: Vec<f32>) -> Chunk {
        let input_pos = input_pos.max(self.mapped_end);
        self.mapped_end = input_pos + (data.len() / self.channels) as f64 * rate;
        Chunk { input_pos, rate, data }
    }

    /// Changes the rate (clamped to 0.25..=2.0) without a discontinuity.
    pub fn set_rate(&mut self, rate: f64) {
        if !rate.is_finite() {
            return;
        }
        let rate = rate.clamp(0.25, 2.0);
        let (was, now) = (Self::passthrough(self.rate), Self::passthrough(rate));
        if was && !now {
            // Start a fresh WSOLA run where passthrough stopped; its first hop is raw input.
            self.nominal = self.pass_pos as f64;
            self.prev = None;
            self.tail.clear();
        } else if !was && now {
            // The pending tail is emitted by `pull`; passthrough continues after its content.
            self.pass_pos = if self.prev.is_some() { self.content_end } else { self.nominal.round().max(0.0) as u64 };
        }
        self.rate = rate;
    }

    /// Appends interleaved input (a trailing partial frame is ignored).
    pub fn push(&mut self, samples: &[f32]) {
        let ch = self.channels;
        let frames = samples.len() / ch;
        self.input.extend(&samples[..frames * ch]);
        let inv = 1.0 / ch as f32;
        self.mono.extend(samples[..frames * ch].chunks_exact(ch).map(|f| f.iter().sum::<f32>() * inv));
    }

    /// Input frames buffered and not yet turned into output.
    pub fn pending_frames(&self) -> usize {
        let from = if Self::passthrough(self.rate) { self.pass_pos as f64 } else { self.nominal };
        (self.end() as f64 - from).max(0.0) as usize
    }

    /// The next output chunk, when enough input is buffered.
    pub fn pull(&mut self) -> Option<Chunk> {
        if Self::passthrough(self.rate) {
            if !self.tail.is_empty() {
                // Leftover from a WSOLA run before switching to 1.0x.
                let data = std::mem::take(&mut self.tail);
                let rate = self.tail_rate;
                return Some(self.emit(self.nominal, rate, data));
            }
            let end = self.end();
            let from = self.pass_pos.max(self.base);
            if from >= end {
                self.trim(end);
                return None;
            }
            let ch = self.channels;
            let s = ((from - self.base) as usize) * ch;
            let data: Vec<f32> = self.input.range(s..).copied().collect();
            self.pass_pos = end;
            self.content_end = end;
            self.trim(end);
            return Some(self.emit(from as f64, 1.0, data));
        }
        self.step()
    }

    /// Emits whatever is left at the end of the stream (the last partial window is faded out).
    pub fn flush(&mut self) -> Option<Chunk> {
        if let Some(c) = self.pull() {
            return Some(c);
        }
        if Self::passthrough(self.rate) {
            return None;
        }
        if !self.tail.is_empty() {
            let data = std::mem::take(&mut self.tail);
            let rate = self.rate;
            return Some(self.emit(self.nominal, rate, data));
        }
        // The input after the last window (shorter than one window plus the search range).
        let end = self.end();
        let from = if self.prev.is_some() { self.content_end } else { self.nominal.round().max(0.0) as u64 }.max(self.base);
        let pos = self.nominal.max(self.mapped_end);
        self.prev = None;
        self.nominal = end as f64;
        self.content_end = end;
        // Raw input, cut to the length the rate asks for.
        let want = ((end as f64 - pos).max(0.0) / self.rate).round() as u64;
        let frames = end.saturating_sub(from).min(want) as usize;
        if frames == 0 {
            self.trim(end);
            return None;
        }
        let data: Vec<f32> = self.frame_range(from, frames).copied().collect();
        self.trim(end);
        let rate = self.rate;
        Some(self.emit(pos, rate, data))
    }

    fn frame_range(&self, start: u64, frames: usize) -> impl Iterator<Item = &f32> + '_ {
        let s = ((start - self.base) as usize) * self.channels;
        self.input.range(s..s + frames * self.channels)
    }

    /// One WSOLA synthesis step.
    fn step(&mut self) -> Option<Chunk> {
        let (hop, win, seek, ch) = (self.hop, self.win, self.seek, self.channels);
        let n = self.nominal.round().max(0.0) as u64;
        let n = n.max(self.base);
        let end = self.end();
        let nominal_k = self.nominal;
        let start = match self.prev {
            None => {
                if n + win as u64 > end {
                    return None;
                }
                n
            }
            Some(prev) => {
                let target = prev + hop as u64;
                if n + (seek + win) as u64 > end || target + hop as u64 > end {
                    return None;
                }
                self.best_offset(target, n)
            }
        };
        let mut out = Vec::with_capacity(hop * ch);
        if self.prev.is_none() {
            // First segment of a run: its first half is raw input (no fade-in).
            out.extend(self.frame_range(start, hop).copied());
        } else {
            let w = &self.window[..hop];
            out.extend(self.frame_range(start, hop).enumerate().map(|(i, &x)| x * w[i / ch] + self.tail[i]));
        }
        let wt = &self.window[hop..];
        let tail: Vec<f32> = self.frame_range(start + hop as u64, hop).enumerate().map(|(i, &x)| x * wt[i / ch]).collect();
        self.tail = tail;
        self.tail_rate = self.rate;
        self.prev = Some(start);
        self.content_end = start + win as u64;
        self.nominal += hop as f64 * self.rate;
        let keep = (start + hop as u64).min((self.nominal - seek as f64).max(0.0) as u64);
        self.trim(keep);
        let rate = self.rate;
        Some(self.emit(nominal_k, rate, out))
    }

    /// The start in `[n - seek, n + seek]` whose first hop best matches the frames at `target`.
    fn best_offset(&self, target: u64, n: u64) -> u64 {
        let hop = self.hop;
        let lo = n.saturating_sub(self.seek as u64).max(self.base);
        let hi = n + self.seek as u64;
        let t0 = (target - self.base) as usize;
        let t: Vec<f32> = self.mono.range(t0..t0 + hop).copied().collect();
        let t_energy: f32 = t.iter().step_by(2).map(|v| v * v).sum();
        if t_energy < 1e-9 {
            return n.max(lo);
        }
        let (mono_a, mono_b) = self.mono.as_slices();
        let get = |i: usize| if i < mono_a.len() { mono_a[i] } else { mono_b[i - mono_a.len()] };
        let score = |c: u64, stride: usize| {
            let c0 = (c - self.base) as usize;
            let (mut xy, mut yy) = (0.0f32, 0.0f32);
            let mut i = 0;
            while i < hop {
                let y = get(c0 + i);
                xy += t[i] * y;
                yy += y * y;
                i += stride;
            }
            xy / (yy + 1e-9).sqrt()
        };
        let mut best = (f32::NEG_INFINITY, n.clamp(lo, hi));
        let mut c = lo;
        while c <= hi {
            let s = score(c, 2);
            if s > best.0 {
                best = (s, c);
            }
            c += 2;
        }
        let centre = best.1;
        let mut fine = (f32::NEG_INFINITY, centre);
        for c in centre.saturating_sub(1).max(lo)..=(centre + 1).min(hi) {
            let s = score(c, 1);
            if s > fine.0 {
                fine = (s, c);
            }
        }
        fine.1
    }

    /// Forgets input before absolute frame `keep`.
    fn trim(&mut self, keep: u64) {
        if keep <= self.base {
            return;
        }
        let drop = ((keep - self.base) as usize).min(self.mono.len());
        self.mono.drain(..drop);
        self.input.drain(..drop * self.channels);
        self.base += drop as u64;
    }
}

/// Stretches a whole buffer (tests and offline use): output length ≈ `input / rate`.
pub fn stretch(input: &[f32], sample_rate: u32, channels: u16, rate: f64) -> Vec<f32> {
    let mut w = Wsola::new(sample_rate, channels);
    w.set_rate(rate);
    w.push(input);
    let mut out = Vec::with_capacity((input.len() as f64 / rate.max(0.25)) as usize + 64);
    while let Some(c) = w.flush() {
        out.extend_from_slice(&c.data);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(freq: f64, secs: f64, channels: usize, amp: f32) -> Vec<f32> {
        let n = (f64::from(SR) * secs) as usize;
        let mut v = Vec::with_capacity(n * channels);
        for i in 0..n {
            for c in 0..channels {
                let f = freq * (1.0 + c as f64);
                v.push(amp * (2.0 * std::f64::consts::PI * f * i as f64 / f64::from(SR)).sin() as f32);
            }
        }
        v
    }

    /// Frequency from positive-going zero crossings (linear interpolation) of one channel.
    fn freq(data: &[f32], channels: usize, channel: usize) -> f64 {
        let x: Vec<f32> = data.iter().skip(channel).step_by(channels).copied().collect();
        let (a, b) = (x.len() / 5, x.len() * 4 / 5);
        let mut cross = Vec::new();
        for i in a..b {
            if x[i - 1] < 0.0 && x[i] >= 0.0 {
                let t = (i - 1) as f64 + f64::from(-x[i - 1]) / f64::from(x[i] - x[i - 1]);
                cross.push(t);
            }
        }
        assert!(cross.len() > 10, "too few crossings");
        (cross.len() - 1) as f64 * f64::from(SR) / (cross[cross.len() - 1] - cross[0])
    }

    fn assert_clean(out: &[f32], peak: f32) {
        assert!(out.iter().all(|v| v.is_finite()), "NaN / inf");
        let max = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(max <= peak + 1e-5, "clipping: {max} > {peak}");
    }

    #[test]
    fn unit_rate_is_bit_exact_passthrough() {
        let input = sine(440.0, 0.5, 2, 0.8);
        assert_eq!(stretch(&input, SR, 2, 1.0), input);
        assert_eq!(stretch(&input, SR, 2, 1.0 + 5e-5), input);
        let mut w = Wsola::new(SR, 2);
        let mut out = Vec::new();
        for part in input.chunks(2 * 123) {
            w.push(part);
            while let Some(c) = w.pull() {
                assert_eq!(c.input_pos as usize * 2, out.len(), "positions are exact");
                out.extend(c.data);
            }
        }
        assert_eq!(out, input);
    }

    #[test]
    fn output_duration_follows_the_rate() {
        let input = sine(440.0, 2.0, 2, 0.9);
        let frames_in = input.len() / 2;
        for rate in [0.25, 0.5, 1.25, 1.5, 2.0] {
            let out = stretch(&input, SR, 2, rate);
            assert_eq!(out.len() % 2, 0);
            let expect = frames_in as f64 / rate;
            let got = (out.len() / 2) as f64;
            assert!((got - expect).abs() / expect < 0.02, "rate {rate}: {got} vs {expect}");
            assert_clean(&out, 0.9);
        }
    }

    #[test]
    fn pitch_is_preserved() {
        let input = sine(440.0, 2.0, 1, 0.9);
        for rate in [0.25, 0.5, 0.75, 1.25, 1.5, 2.0] {
            let out = stretch(&input, SR, 1, rate);
            let f = freq(&out, 1, 0);
            assert!((f - 440.0).abs() < 440.0 * 0.01, "rate {rate}: {f} Hz");
            assert_clean(&out, 0.9);
        }
    }

    #[test]
    fn channels_stay_separate() {
        let input = sine(300.0, 1.5, 6, 0.7);
        for rate in [0.5, 1.5] {
            let out = stretch(&input, SR, 6, rate);
            assert_eq!(out.len() % 6, 0);
            assert_clean(&out, 0.7);
            for c in 0..6 {
                let want = 300.0 * (1.0 + c as f64);
                let f = freq(&out, 6, c);
                assert!((f - want).abs() < want * 0.015, "rate {rate} ch {c}: {f} vs {want}");
            }
        }
    }

    #[test]
    fn any_sample_rate_and_streaming_rate_changes() {
        for sr in [8_000u32, 22_050, 44_100, 96_000] {
            let mut w = Wsola::new(sr, 2);
            let n = sr as usize; // 1 s stereo
            let input: Vec<f32> = (0..n * 2).map(|i| (0.5 * ((i / 2) as f64 * 0.05).sin()) as f32).collect();
            let mut out = 0usize;
            let mut last = -1.0f64;
            let rates = [1.0, 0.5, 2.0, 1.0, 0.25, 1.5];
            for (k, part) in input.chunks(2 * 777).enumerate() {
                w.set_rate(rates[k % rates.len()]);
                w.push(part);
                while let Some(c) = w.pull() {
                    assert!(c.input_pos >= last - 1e-9, "monotonic input positions");
                    last = c.input_pos;
                    assert!(c.data.iter().all(|v| v.is_finite() && v.abs() <= 0.5 + 1e-5));
                    out += c.data.len();
                }
                assert!(w.pending_frames() <= 777 + w.latency_frames() * 2, "bounded buffering");
            }
            assert!(out > 0 && out % 2 == 0);
        }
    }

    #[test]
    fn silence_and_reset_are_safe() {
        let out = stretch(&vec![0.0; 48_000], SR, 1, 0.5);
        assert!(out.len() > 90_000 && out.iter().all(|v| *v == 0.0));
        let mut w = Wsola::new(SR, 1);
        w.set_rate(0.5);
        w.push(&sine(440.0, 0.2, 1, 0.5));
        assert!(w.pull().is_some());
        w.reset();
        assert_eq!(w.pending_frames(), 0);
        assert!(w.pull().is_none());
        assert_eq!(w.rate(), 0.5, "reset keeps the rate");
        assert!(stretch(&[], SR, 2, 2.0).is_empty());
    }
}
