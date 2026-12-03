//! The adaptive Quick Action engine: which action the center pill offers in `Auto`.
//!
//! - Per kind an exponentially decayed score `s = s * 2^(-dt/H) + w` with half-life `H` = 5 days.
//!   Decay is applied lazily when a score is read or written: no timers, idle stays at 0 Hz.
//! - New files in the Screenshots folder credit Captures with 0.5, at most once per 60 s burst.
//! - Hysteresis: a challenger replaces the leader only at >= 1.3x its score and >= 2.0, and the
//!   visible leader changes at most once per 10 minutes, so the bar never flips under the cursor.
//! - Cold start: Captures is seeded from the last 14 days of screenshots; with no leader `Auto`
//!   shows Captures.
//! - `usage.json` (`aether_config::usage_path`, never `config.v3.toml`) holds only
//!   `{v, updated, scores, current}`: no paths, titles or event logs. Written atomically through
//!   `aether_config::write_state_atomic`, at most once per 10 minutes plus once on shutdown. A
//!   corrupt or unknown-version file loads as a fresh state.
#![allow(dead_code)] // TODO(seam): W2A calls `load`/`record`/`current`/`flush` from the bar.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use aether_types::{QuickActionKind, QuickActionPref};
use serde::{Deserialize, Serialize};

/// Score half-life.
pub const HALF_LIFE_SECS: f64 = 5.0 * 86_400.0;
/// Weight of an explicit open / copy / drag.
pub const OPEN_WEIGHT: f32 = 1.0;
/// Weight of a new screenshot file (passive signal).
pub const SHOT_WEIGHT: f32 = 0.5;
/// Screenshot bursts within this window earn one credit.
pub const SHOT_BURST_SECS: i64 = 60;
/// A challenger needs this multiple of the leader's score...
pub const SWITCH_RATIO: f64 = 1.3;
/// ...and at least this absolute score.
pub const SWITCH_FLOOR: f64 = 2.0;
/// The visible leader changes at most this often.
pub const SWITCH_COOLDOWN_SECS: i64 = 10 * 60;
/// `usage.json` is written at most this often (plus [`Engine::flush`] on shutdown).
pub const FLUSH_EVERY_SECS: i64 = 10 * 60;
/// Cold start looks this far back in the screenshot list.
pub const COLD_START_DAYS: i64 = 14;
const SCHEMA_V: u32 = 1;

/// One lazily decayed score.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Score {
    value: f64,
    /// Unix seconds `value` was last brought up to date.
    at: i64,
}

impl Score {
    fn at(self, now: i64) -> f64 {
        decay(self.value, now.saturating_sub(self.at))
    }

    fn add(&mut self, w: f64, now: i64) {
        // A clock that went backwards never inflates a score.
        let now = now.max(self.at);
        self.value = self.at(now) + w;
        self.at = now;
    }
}

/// `value * 2^(-dt / H)`; `dt <= 0` leaves it unchanged.
pub fn decay(value: f64, dt_secs: i64) -> f64 {
    if dt_secs <= 0 {
        value
    } else {
        value * (-(dt_secs as f64) / HALF_LIFE_SECS).exp2()
    }
}

/// On-disk shape of `usage.json` (exactly these keys).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct UsageFile {
    v: u32,
    updated: i64,
    scores: BTreeMap<String, f64>,
    current: Option<String>,
}

/// Usage scores per [`QuickActionKind`] and the current leader.
#[derive(Debug, Clone, Default)]
pub struct Engine {
    scores: [Score; 6],
    leader: Option<QuickActionKind>,
    /// When the visible leader last changed (this session).
    switched_at: Option<i64>,
    /// Start of the current screenshot burst.
    shot_burst_at: Option<i64>,
    /// Nothing was ever recorded or loaded (cold start applies).
    fresh: bool,
    dirty: bool,
    last_write: i64,
    path: Option<PathBuf>,
}

fn slot(kind: QuickActionKind) -> usize {
    QuickActionKind::ALL.iter().position(|k| *k == kind).unwrap_or(0)
}

fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Engine {
    /// Loads `usage.json`; a missing or corrupt file is a fresh state.
    pub fn load() -> Self {
        Self::load_from(aether_config::usage_path(), unix_now())
    }

    /// Loads `path` (tests and alternate app dirs).
    pub fn load_from(path: PathBuf, now: i64) -> Self {
        let file = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<UsageFile>(&b).ok());
        let mut e = Self { fresh: true, last_write: now, path: Some(path), ..Self::default() };
        if let Some(f) = file.filter(|f| f.v == SCHEMA_V) {
            let at = f.updated.min(now);
            for (key, v) in &f.scores {
                if let (Some(kind), true) = (QuickActionKind::from_key(key), v.is_finite() && *v > 0.0) {
                    e.scores[slot(kind)] = Score { value: *v, at };
                    e.fresh = false;
                }
            }
            e.leader = f.current.as_deref().and_then(QuickActionKind::from_key);
            e.fresh &= e.leader.is_none();
        }
        e
    }

    /// Decayed score of `kind` at `now`.
    pub fn score(&self, kind: QuickActionKind, now: i64) -> f64 {
        self.scores[slot(kind)].at(now)
    }

    /// Credits `kind` with weight `w` at `now` (Unix seconds) and re-evaluates the leader.
    /// Callers record only while the pref is Auto (see [`Engine::record_for`]).
    pub fn record(&mut self, kind: QuickActionKind, w: f32, now: i64) {
        if !(w.is_finite() && w > 0.0) {
            return;
        }
        self.scores[slot(kind)].add(f64::from(w), now);
        self.fresh = false;
        self.dirty = true;
        self.reevaluate(now);
    }

    /// [`Engine::record`] only while `pref` lets the engine choose (Auto / unknown values).
    pub fn record_for(&mut self, pref: &QuickActionPref, kind: QuickActionKind, w: f32, now: i64) {
        if pref.is_auto() {
            self.record(kind, w, now);
        }
    }

    /// A new file in the Screenshots folder: Captures +0.5, coalesced to one credit per 60 s burst.
    pub fn record_shot(&mut self, now: i64) {
        if self.shot_burst_at.is_some_and(|t| (0..SHOT_BURST_SECS).contains(&now.saturating_sub(t))) {
            return;
        }
        self.shot_burst_at = Some(now);
        self.record(QuickActionKind::Captures, SHOT_WEIGHT, now);
    }

    /// Cold start: with no usage history yet, Captures starts at `0.5 x` the age-decayed count of
    /// screenshots from the last 14 days (`modified` in Unix seconds, e.g. `shared().shots`).
    pub fn seed_from_shots(&mut self, modified: impl IntoIterator<Item = u64>, now: i64) {
        if !self.fresh {
            return;
        }
        let horizon = COLD_START_DAYS * 86_400;
        let seed: f64 = modified
            .into_iter()
            .map(|m| now.saturating_sub(i64::try_from(m).unwrap_or(i64::MAX)))
            .filter(|age| (0..=horizon).contains(age))
            .map(|age| decay(f64::from(SHOT_WEIGHT), age))
            .sum();
        if seed > 0.0 {
            self.scores[slot(QuickActionKind::Captures)] = Score { value: seed, at: now };
            self.fresh = false;
            self.dirty = true;
            self.reevaluate(now);
        }
    }

    /// Hysteresis: the best kind replaces the leader (`None` reads as Captures) only at >= 1.3x
    /// its score and >= 2.0, and a visible change waits out the 10-minute cooldown. Call on usage
    /// events and on bar rebuilds while no popover is open.
    pub fn reevaluate(&mut self, now: i64) -> bool {
        let shown = self.leader.unwrap_or(QuickActionKind::Captures);
        let Some(best) = QuickActionKind::ALL
            .into_iter()
            .max_by(|a, b| self.score(*a, now).total_cmp(&self.score(*b, now)).then(slot(*b).cmp(&slot(*a))))
        else {
            return false;
        };
        let best_score = self.score(best, now);
        if best == shown {
            // Captures earned the spot it already shows by default: make it explicit, no visible change.
            if self.leader.is_none() && best_score >= SWITCH_FLOOR {
                self.leader = Some(best);
                self.dirty = true;
            }
            return false;
        }
        let beats = best_score >= SWITCH_FLOOR && best_score >= SWITCH_RATIO * self.score(shown, now);
        let cooled = self.switched_at.is_none_or(|t| now.saturating_sub(t) >= SWITCH_COOLDOWN_SECS);
        if beats && cooled {
            self.leader = Some(best);
            self.switched_at = Some(now);
            self.dirty = true;
            return true;
        }
        false
    }

    /// What the pill shows for `pref`; `None` hides it. Auto (and unknown values) follow the
    /// leader, falling back to Captures.
    pub fn current(&self, pref: &QuickActionPref) -> Option<QuickActionKind> {
        if pref.is_hidden() {
            return None;
        }
        pref.kind().or(self.leader).or(Some(QuickActionKind::Captures))
    }

    /// The `usage.json` document at `now`.
    fn to_file(&self, now: i64) -> UsageFile {
        let scores = QuickActionKind::ALL
            .into_iter()
            .map(|k| (k.key().to_owned(), (self.score(k, now) * 1000.0).round() / 1000.0))
            .filter(|(_, v)| *v > 0.0)
            .collect();
        UsageFile { v: SCHEMA_V, updated: now, scores, current: self.leader.map(|k| k.key().to_owned()) }
    }

    fn write_at(&mut self, path: &Path, now: i64) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.to_file(now)).map_err(|e| format!("usage json: {e}"))?;
        aether_config::write_state_atomic(path, &bytes)?;
        self.dirty = false;
        self.last_write = now;
        Ok(())
    }

    /// Writes `usage.json` when there is something new and the 10-minute debounce allows it.
    pub fn flush_if_due(&mut self) {
        let _ = self.flush_if_due_at(unix_now());
    }

    pub fn flush_if_due_at(&mut self, now: i64) -> Result<bool, String> {
        if !self.dirty || now.saturating_sub(self.last_write) < FLUSH_EVERY_SECS {
            return Ok(false);
        }
        let Some(path) = self.path.clone() else { return Ok(false) };
        self.write_at(&path, now).map(|()| true)
    }

    /// Shutdown: writes pending changes now.
    pub fn flush(&mut self) -> Result<(), String> {
        let now = unix_now();
        match (self.dirty, self.path.clone()) {
            (true, Some(path)) => self.write_at(&path, now),
            _ => Ok(()),
        }
    }

    /// Settings ▸ "Clear usage history": forgets everything and deletes the file.
    pub fn clear(&mut self) -> Result<(), String> {
        let path = self.path.take();
        *self = Self { fresh: true, last_write: unix_now(), path: path.clone(), ..Self::default() };
        match path.map(std::fs::remove_file) {
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove usage.json: {e}")),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use QuickActionKind::{Captures, Clipboard, Files, Lens, Media, Notes};

    const DAY: i64 = 86_400;
    const T0: i64 = 1_800_000_000;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aether-usage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("usage.json")
    }

    fn engine() -> Engine {
        Engine { fresh: true, last_write: T0, ..Engine::default() }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn scores_halve_every_five_days_lazily() {
        let mut e = engine();
        e.record(Lens, 4.0, T0);
        assert!(close(e.score(Lens, T0), 4.0));
        assert!(close(e.score(Lens, T0 + 5 * DAY), 2.0));
        assert!(close(e.score(Lens, T0 + 10 * DAY), 1.0));
        e.record(Lens, 1.0, T0 + 5 * DAY);
        assert!(close(e.score(Lens, T0 + 5 * DAY), 3.0));
        // A clock jump backwards never inflates.
        e.record(Lens, 1.0, T0);
        assert!(close(e.score(Lens, T0 + 5 * DAY), 4.0));
        assert_eq!(decay(8.0, -5), 8.0);
        e.record(Notes, f32::NAN, T0);
        e.record(Notes, -1.0, T0);
        assert_eq!(e.score(Notes, T0), 0.0);
    }

    #[test]
    fn screenshot_bursts_coalesce_to_one_credit_per_minute() {
        let mut e = engine();
        for i in 0..10 {
            e.record_shot(T0 + i * 5);
        }
        assert!(close(e.score(Captures, T0), 0.5), "10 shots in 50 s -> 0.5");
        e.record_shot(T0 + SHOT_BURST_SECS);
        assert!(e.score(Captures, T0 + SHOT_BURST_SECS) > 0.99);
    }

    #[test]
    fn hysteresis_needs_1_3x_and_2_0_and_respects_the_cooldown() {
        let mut e = engine();
        e.record(Captures, 10.0, T0);
        assert_eq!(e.current(&QuickActionPref::Auto), Some(Captures));
        assert_eq!(e.leader, Some(Captures));
        e.record(Lens, 12.0, T0);
        assert!(close(e.score(Lens, T0) / e.score(Captures, T0), 1.2));
        assert_eq!(e.current(&QuickActionPref::Auto), Some(Captures), "1.2x holds");
        e.record(Lens, 1.1, T0);
        assert!(close(e.score(Lens, T0), 13.1), "1.31x");
        assert_eq!(e.current(&QuickActionPref::Auto), Some(Lens), "1.31x switches");
        // Within 10 minutes another challenger waits, even far ahead.
        e.record(Files, 100.0, T0 + 60);
        assert_eq!(e.current(&QuickActionPref::Auto), Some(Lens));
        assert!(e.reevaluate(T0 + SWITCH_COOLDOWN_SECS));
        assert_eq!(e.current(&QuickActionPref::Auto), Some(Files));

        // The 2.0 floor: 1.5 vs nothing is not enough to leave the Captures default.
        let mut low = engine();
        low.record(Media, 1.5, T0);
        assert_eq!((low.current(&QuickActionPref::Auto), low.leader), (Some(Captures), None));
        low.record(Media, 0.5, T0);
        assert_eq!(low.current(&QuickActionPref::Auto), Some(Media));
    }

    #[test]
    fn cold_start_seeds_captures_from_recent_shots_only() {
        let mut e = engine();
        let recent = (T0 - DAY) as u64;
        let old = (T0 - 20 * DAY) as u64;
        let future = (T0 + DAY) as u64;
        e.seed_from_shots([recent, recent, recent, recent, recent, old, future], T0);
        let want = 5.0 * 0.5 * decay(1.0, DAY);
        assert!(close(e.score(Captures, T0), want), "{} vs {want}", e.score(Captures, T0));
        assert_eq!(e.leader, Some(Captures), "seed above the floor makes Captures explicit");
        // Only once: history wins over later seeding.
        e.seed_from_shots([recent; 50], T0);
        assert!(close(e.score(Captures, T0), want));
        // Nothing recent: Auto still shows Captures.
        let mut empty = engine();
        empty.seed_from_shots([old], T0);
        assert_eq!((empty.current(&QuickActionPref::Auto), empty.leader), (Some(Captures), None));
    }

    #[test]
    fn prefs_pin_hide_or_follow_the_engine() {
        let mut e = engine();
        e.record(Clipboard, 5.0, T0);
        assert_eq!(e.current(&QuickActionPref::Auto), Some(Clipboard));
        assert_eq!(e.current(&QuickActionPref::Unknown("sparkles".into())), Some(Clipboard), "unknown = Auto");
        assert_eq!(e.current(&QuickActionPref::Notes), Some(Notes));
        assert_eq!(e.current(&QuickActionPref::None), None);
        // Recording happens only while the engine chooses.
        e.record_for(&QuickActionPref::Lens, Media, 50.0, T0);
        e.record_for(&QuickActionPref::None, Media, 50.0, T0);
        assert_eq!(e.score(Media, T0), 0.0);
        e.record_for(&QuickActionPref::Auto, Media, 1.0, T0);
        assert!(close(e.score(Media, T0), 1.0));
    }

    #[test]
    fn usage_json_round_trips_with_exact_keys_and_debounced_writes() {
        let path = temp("rt");
        let mut e = Engine::load_from(path.clone(), T0);
        assert!(e.fresh && e.leader.is_none());
        e.record(Lens, 3.0, T0);
        assert_eq!(e.flush_if_due_at(T0 + 60), Ok(false), "debounced");
        assert!(!path.exists());
        assert_eq!(e.flush_if_due_at(T0 + FLUSH_EVERY_SECS), Ok(true));
        assert_eq!(e.flush_if_due_at(T0 + 2 * FLUSH_EVERY_SECS), Ok(false), "nothing new");

        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut keys: Vec<&str> = raw.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["current", "scores", "updated", "v"]);
        assert_eq!(raw["v"], 1);
        assert_eq!(raw["current"], "lens");
        assert_eq!(raw["updated"], T0 + FLUSH_EVERY_SECS);
        let lens = raw["scores"]["lens"].as_f64().unwrap();
        assert!((lens - decay(3.0, FLUSH_EVERY_SECS)).abs() < 1e-3);

        let back = Engine::load_from(path.clone(), T0 + FLUSH_EVERY_SECS);
        assert_eq!(back.leader, Some(Lens));
        assert!((back.score(Lens, T0 + FLUSH_EVERY_SECS) - lens).abs() < 1e-9);
        assert!(!back.fresh);
        // No temp files left beside it.
        let leftovers = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1);

        let mut cleared = back;
        cleared.clear().unwrap();
        assert!(!path.exists() && cleared.fresh && cleared.leader.is_none());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn corrupt_or_foreign_usage_json_loads_fresh() {
        let path = temp("bad");
        for bad in [
            &b"{not json"[..],
            br#"{"v":2,"updated":1,"scores":{"lens":9.0},"current":"lens"}"#,
            br#"{"v":1,"updated":1,"scores":{"lens":"x"},"current":"lens"}"#,
            b"",
        ] {
            std::fs::write(&path, bad).unwrap();
            let e = Engine::load_from(path.clone(), T0);
            assert!(e.fresh && e.leader.is_none(), "{}", String::from_utf8_lossy(bad));
            assert_eq!(e.current(&QuickActionPref::Auto), Some(Captures));
        }
        // Unknown kinds and junk values are dropped, the rest kept.
        std::fs::write(&path, br#"{"v":1,"updated":5,"scores":{"lens":2.5,"sparkles":9,"notes":-1},"current":"nope"}"#)
            .unwrap();
        let e = Engine::load_from(path.clone(), T0);
        assert!(close(e.score(Lens, 5), 2.5) && e.score(Notes, 5) == 0.0 && e.leader.is_none());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
