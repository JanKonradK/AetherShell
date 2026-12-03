//! v5.1 seam: the adaptive Quick Action engine (owner W1C).
//!
//! W1C replaces the body with the decayed-score engine and `usage.json` persistence
//! (`aether_config::usage_path` + `write_state_atomic`). Until then the pill follows the pref and
//! `Auto` falls back to Captures, exactly like the engine's cold start.
#![allow(dead_code)] // TODO(seam): W1C engine, W2A callers.

use aether_types::{QuickActionKind, QuickActionPref};

/// Usage scores per [`QuickActionKind`] and the current leader.
#[derive(Debug, Clone, Default)]
pub struct Engine {
    leader: Option<QuickActionKind>,
}

impl Engine {
    /// Loads `usage.json`; a missing or corrupt file is a fresh state.
    pub fn load() -> Self {
        // TODO(seam): W1C reads `aether_config::usage_path()`.
        Self::default()
    }

    /// Credits `kind` with weight `w` at `now` (Unix seconds). Recorded only while the pref is Auto.
    pub fn record(&mut self, kind: QuickActionKind, w: f32, now: i64) {
        // TODO(seam): W1C decayed scores + hysteresis.
        let _ = (w, now);
        self.leader.get_or_insert(kind);
    }

    /// What the pill shows for `pref`; `None` hides it.
    pub fn current(&self, pref: &QuickActionPref) -> Option<QuickActionKind> {
        if pref.is_hidden() {
            return None;
        }
        pref.kind().or(self.leader).or(Some(QuickActionKind::Captures))
    }

    /// Writes `usage.json` when the debounce allows it.
    pub fn flush_if_due(&mut self) {
        // TODO(seam): W1C debounced `write_state_atomic`.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_follows_the_pref_and_falls_back_to_captures() {
        let mut e = Engine::load();
        assert_eq!(e.current(&QuickActionPref::Auto), Some(QuickActionKind::Captures));
        assert_eq!(e.current(&QuickActionPref::Unknown("x".into())), Some(QuickActionKind::Captures));
        assert_eq!(e.current(&QuickActionPref::Lens), Some(QuickActionKind::Lens));
        assert_eq!(e.current(&QuickActionPref::None), None);
        e.record(QuickActionKind::Notes, 1.0, 0);
        e.flush_if_due();
        assert_eq!(e.current(&QuickActionPref::Auto), Some(QuickActionKind::Notes));
    }
}
