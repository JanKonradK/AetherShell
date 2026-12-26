//! Pomodoro timer and persisted quick notes.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aether_types::{Config, PomodoroPhase, PomodoroSnapshot, QuickNote};

pub struct PomodoroTimer {
    focus_mins: u32,
    break_mins: u32,
    phase: PomodoroPhase,
    total: Duration,
    remaining: Duration,
    running: bool,
    last_tick: Instant,
}

impl PomodoroTimer {
    pub fn new(focus_mins: u32, break_mins: u32) -> Self {
        Self {
            focus_mins: focus_mins.max(1),
            break_mins: break_mins.max(1),
            phase: PomodoroPhase::Idle,
            total: Duration::ZERO,
            remaining: Duration::ZERO,
            running: false,
            last_tick: Instant::now(),
        }
    }

    fn start(&mut self, phase: PomodoroPhase, mins: u32) {
        self.phase = phase;
        self.total = Duration::from_secs(mins.max(1) as u64 * 60);
        self.remaining = self.total;
        self.running = true;
        self.last_tick = Instant::now();
    }

    pub fn start_focus(&mut self, mins: u32) {
        self.focus_mins = mins.max(1);
        self.start(PomodoroPhase::Focus, mins);
    }

    pub fn start_break(&mut self, mins: u32) {
        self.break_mins = mins.max(1);
        self.start(PomodoroPhase::Break, mins);
    }

    pub fn toggle_pause(&mut self) {
        if self.phase == PomodoroPhase::Idle {
            self.start_focus(self.focus_mins);
            return;
        }
        if self.running {
            self.advance(self.last_tick.elapsed());
        }
        self.running = !self.running;
        self.last_tick = Instant::now();
    }

    pub fn reset(&mut self) {
        self.phase = PomodoroPhase::Idle;
        self.total = Duration::ZERO;
        self.remaining = Duration::ZERO;
        self.running = false;
    }

    /// Advances by wall time since last tick. Returns true when the phase changed.
    pub fn tick(&mut self) -> bool {
        let dt = self.last_tick.elapsed();
        self.last_tick = Instant::now();
        if !self.running {
            return false;
        }
        self.advance(dt)
    }

    /// Advances by `dt` (test-friendly). Focus → Break → Idle.
    pub fn advance(&mut self, dt: Duration) -> bool {
        if !self.running || self.phase == PomodoroPhase::Idle {
            return false;
        }
        if dt < self.remaining {
            self.remaining -= dt;
            return false;
        }
        match self.phase {
            PomodoroPhase::Focus => self.start(PomodoroPhase::Break, self.break_mins),
            _ => self.reset(),
        }
        true
    }

    pub fn snapshot(&self) -> PomodoroSnapshot {
        PomodoroSnapshot {
            phase: self.phase,
            remaining_secs: self.remaining.as_secs_f64().ceil() as u32,
            total_secs: self.total.as_secs() as u32,
            running: self.running,
        }
    }
}

pub struct NotesStore {
    path: PathBuf,
    notes: Vec<QuickNote>,
    /// The file is there but cannot be read right now; writing would lose what it holds.
    unread: bool,
    failed: bool,
}

impl NotesStore {
    /// Loads from `%APPDATA%\AetherShell\notes.json` (empty if missing). A damaged file is kept as
    /// `notes.bad.json`.
    pub fn load() -> Self {
        Self::load_from(Config::app_dir().join("notes.json"))
    }

    pub fn load_from(path: PathBuf) -> Self {
        let (notes, unread) = match std::fs::read(&path) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(notes) => (notes, false),
                Err(_) => (Vec::new(), !set_aside(&path)),
            },
            Err(e) => (Vec::new(), e.kind() != std::io::ErrorKind::NotFound),
        };
        Self { path, notes, unread, failed: false }
    }

    /// Whether the last change did not reach the disk; asking clears it.
    pub fn take_failed(&mut self) -> bool {
        std::mem::take(&mut self.failed)
    }

    pub fn items(&self) -> &[QuickNote] {
        &self.notes
    }

    pub fn add(&mut self, text: &str) -> Option<u64> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let id = self.notes.iter().map(|n| n.id).max().map_or(1, |m| m + 1);
        let created_epoch = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        self.notes.push(QuickNote { id, text: text.to_string(), done: false, created_epoch });
        self.save();
        Some(id)
    }

    pub fn toggle_done(&mut self, id: u64) -> bool {
        let Some(n) = self.notes.iter_mut().find(|n| n.id == id) else { return false };
        n.done = !n.done;
        self.save();
        true
    }

    pub fn delete(&mut self, id: u64) -> bool {
        let before = self.notes.len();
        self.notes.retain(|n| n.id != id);
        let changed = self.notes.len() != before;
        if changed {
            self.save();
        }
        changed
    }

    /// Temp file, flushed to disk, then rename.
    fn save(&mut self) {
        let write = || -> std::io::Result<()> {
            if self.unread {
                return Err(std::io::Error::other("notes.json could not be read"));
            }
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let json = serde_json::to_vec_pretty(&self.notes)?;
            let tmp = self.path.with_extension("json.tmp");
            let mut f = std::fs::File::create(&tmp)?;
            std::io::Write::write_all(&mut f, &json)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &self.path)
        };
        self.failed = write().is_err();
    }
}

/// Moves a damaged file to the first free `notes.bad.json`, `notes.bad2.json`, …
fn set_aside(path: &std::path::Path) -> bool {
    (1..100)
        .map(|n| path.with_extension(if n == 1 { "bad.json".to_string() } else { format!("bad{n}.json") }))
        .find(|p| !p.exists())
        .is_some_and(|p| std::fs::rename(path, p).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pomodoro_flow() {
        let mut p = PomodoroTimer::new(25, 5);
        assert_eq!(p.snapshot().phase, PomodoroPhase::Idle);
        p.start_focus(1);
        let s = p.snapshot();
        assert_eq!((s.phase, s.total_secs, s.remaining_secs, s.running), (PomodoroPhase::Focus, 60, 60, true));
        assert!(!p.advance(Duration::from_secs(30)));
        assert_eq!(p.snapshot().remaining_secs, 30);
        p.toggle_pause();
        assert!(!p.snapshot().running);
        assert!(!p.advance(Duration::from_secs(100)), "paused timer must not advance");
        p.toggle_pause();
        assert!(p.advance(Duration::from_secs(30)));
        let s = p.snapshot();
        assert_eq!((s.phase, s.total_secs), (PomodoroPhase::Break, 300));
        assert!(p.advance(Duration::from_secs(300)));
        assert_eq!(p.snapshot().phase, PomodoroPhase::Idle);
        p.start_break(2);
        p.reset();
        let s = p.snapshot();
        assert_eq!((s.phase, s.remaining_secs, s.running), (PomodoroPhase::Idle, 0, false));
    }

    #[test]
    fn damaged_or_unreadable_notes_are_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("aether-notes-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.json");
        for (n, kept) in ["notes.bad.json", "notes.bad2.json"].iter().enumerate() {
            let bytes = format!("[{{\"id\":{n}, half").into_bytes();
            std::fs::write(&path, &bytes).unwrap();
            let mut s = NotesStore::load_from(path.clone());
            assert!(s.items().is_empty());
            s.add("new").unwrap();
            assert!(!s.take_failed());
            assert_eq!(std::fs::read(dir.join(kept)).unwrap(), bytes);
            assert_eq!(NotesStore::load_from(path.clone()).items().len(), 1);
        }
        // Not readable (here: a folder of that name): nothing is written and the failure is known.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut s = NotesStore::load_from(path.clone());
        s.add("new").unwrap();
        assert!(s.take_failed() && !s.take_failed());
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notes_persist() {
        let path = std::env::temp_dir().join(format!("aether-notes-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = NotesStore::load_from(path.clone());
        assert!(s.add("   ").is_none());
        let a = s.add("buy milk").unwrap();
        let b = s.add("ship it").unwrap();
        assert_ne!(a, b);
        assert!(s.toggle_done(a));
        assert!(s.delete(b));
        assert!(!s.delete(999));
        let r = NotesStore::load_from(path.clone());
        assert_eq!(r.items().len(), 1);
        assert!(r.items()[0].done && r.items()[0].text == "buy milk");
        let _ = std::fs::remove_file(&path);
    }
}
