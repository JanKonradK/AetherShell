//! A/V sync planner (pure): decides what to do with the oldest queued video frame given the
//! master clock.
//!
//! - present when `pts <= clock + frame / 2`;
//! - drop a frame more than one frame late while a newer frame is already queued;
//! - ask for a keyframe catch-up seek when video lags the clock by more than 250 ms.

/// Lag beyond which the decoder cannot catch up by dropping and should seek ahead.
pub const CATCHUP_MS: f64 = 250.0;

/// What to do with the oldest queued frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    /// Show it now.
    Present,
    /// Discard it (late, and a newer frame is queued).
    Drop,
    /// Video lags the clock by more than [`CATCHUP_MS`]: seek to a keyframe ahead.
    CatchUp,
    /// Not due yet; due in this many media milliseconds.
    Wait(f64),
}

/// Duration of one frame at `fps` (30 fps when unknown).
pub fn frame_ms(fps: f32) -> f64 {
    if fps.is_finite() && fps > 1.0 {
        1000.0 / f64::from(fps)
    } else {
        1000.0 / 30.0
    }
}

/// Plans the oldest queued frame (`pts_ms`) against the master clock (`clock_ms`).
/// `has_next` is true when a newer frame is already queued behind it.
pub fn plan(pts_ms: f64, clock_ms: f64, frame_ms: f64, has_next: bool) -> Action {
    let lag = clock_ms - pts_ms;
    if lag > CATCHUP_MS {
        return Action::CatchUp;
    }
    if lag > frame_ms && has_next {
        return Action::Drop;
    }
    let due = pts_ms - 0.5 * frame_ms;
    if due <= clock_ms {
        Action::Present
    } else {
        Action::Wait(due - clock_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn plan_rules() {
        let fd = 1000.0 / 30.0;
        assert_eq!(plan(100.0, 100.0, fd, false), Action::Present);
        assert_eq!(plan(110.0, 100.0, fd, false), Action::Present, "half a frame early is on time");
        match plan(150.0, 100.0, fd, true) {
            Action::Wait(ms) => assert!((ms - (150.0 - fd / 2.0 - 100.0)).abs() < 1e-9),
            a => panic!("{a:?}"),
        }
        assert_eq!(plan(100.0, 140.0, fd, true), Action::Drop);
        assert_eq!(plan(100.0, 140.0, fd, false), Action::Present, "the only frame is shown late");
        assert_eq!(plan(100.0, 120.0, fd, true), Action::Present, "less than a frame late");
        assert_eq!(plan(100.0, 351.0, fd, true), Action::CatchUp);
        assert_eq!(plan(100.0, 351.0, fd, false), Action::CatchUp);
        assert!((frame_ms(25.0) - 40.0).abs() < 1e-9);
        assert!((frame_ms(0.0) - fd).abs() < 1e-9 && (frame_ms(f32::NAN) - fd).abs() < 1e-9);
    }

    /// Deterministic LCG in `[0, 1)`.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    struct Run {
        presented: u64,
        dropped: u64,
        catchups: u64,
        max_abs_drift: f64,
        final_drift: f64,
    }

    /// Simulates `duration_ms` of playback: a decoder filling a 4-frame queue (with stalls), an
    /// audio master clock that runs `clock_ppm` fast and only updates every 10 ms (WASAPI period)
    /// plus a 0.4 ms read jitter, and a presenter whose timer wakes up to 1 ms late.
    fn simulate(fps: f64, duration_ms: f64, clock_ppm: f64, stall_every: u64, seed: u64) -> Run {
        let fd = 1000.0 / fps;
        let total = (duration_ms / fd) as u64;
        let mut rng = Lcg(seed);
        let mut wall = 0.0f64;
        let clock_at = |wall: f64, rng: &mut Lcg| {
            let media = wall * (1.0 + clock_ppm * 1e-6);
            (media / 10.0).floor() * 10.0 + rng.next() * 0.4
        };
        let mut queue: VecDeque<f64> = VecDeque::new();
        let mut next_decode = 0u64;
        let mut decoder_free_at = 0.0f64;
        let mut run = Run { presented: 0, dropped: 0, catchups: 0, max_abs_drift: 0.0, final_drift: 0.0 };
        while (run.presented + run.dropped) < total {
            // The decoder fills the queue; every `stall_every` frames it stalls for 3 frames.
            while queue.len() < 4 && next_decode < total && decoder_free_at <= wall {
                queue.push_back(next_decode as f64 * fd);
                let cost = if stall_every > 0 && next_decode % stall_every == stall_every - 1 { 3.0 * fd } else { fd * 0.3 };
                decoder_free_at = decoder_free_at.max(wall) + cost;
                next_decode += 1;
            }
            let clock = clock_at(wall, &mut rng);
            let Some(&pts) = queue.front() else {
                wall = decoder_free_at.max(wall + 0.5);
                continue;
            };
            match plan(pts, clock, fd, queue.len() > 1) {
                Action::Present => {
                    queue.pop_front();
                    let drift = pts - clock;
                    run.max_abs_drift = run.max_abs_drift.max(drift.abs());
                    run.final_drift = drift;
                    run.presented += 1;
                }
                Action::Drop => {
                    queue.pop_front();
                    run.dropped += 1;
                }
                Action::CatchUp => {
                    run.catchups += 1;
                    queue.pop_front();
                    run.dropped += 1;
                }
                Action::Wait(ms) => wall += ms.min(50.0) / (1.0 + clock_ppm * 1e-6) + rng.next(),
            }
        }
        run
    }

    #[test]
    fn ten_minutes_stay_within_40_ms() {
        for (fps, ppm, stall, seed) in [(30.0, 0.0, 0, 1), (29.97, 80.0, 0, 2), (59.94, -120.0, 500, 3), (23.976, 250.0, 97, 4), (60.0, 0.0, 61, 5)] {
            let r = simulate(fps, 600_000.0, ppm, stall, seed);
            assert!(r.max_abs_drift <= 40.0, "{fps} fps: max drift {} ms", r.max_abs_drift);
            assert!(r.final_drift.abs() <= 40.0, "{fps} fps: final drift {} ms", r.final_drift);
            assert_eq!(r.catchups, 0, "{fps} fps: short stalls never need a catch-up seek");
            let total = (600_000.0 / (1000.0 / fps)) as u64;
            assert_eq!(r.presented + r.dropped, total);
            if stall == 0 {
                assert_eq!(r.dropped, 0, "{fps} fps: a decoder that keeps up drops nothing");
            } else {
                assert!(r.dropped < total / 20, "{fps} fps: {} drops", r.dropped);
            }
        }
    }
}
