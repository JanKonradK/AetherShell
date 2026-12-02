//! Feed synchronization, on-disk caching and snapshot entry points.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use aether_types::{CalendarEvent, CalendarFeedConfig, CalendarKind, Config, ScheduleSnapshot};

use crate::{fetch, ics, manual, summary};

pub const CALENDARS_DIR: &str = "calendars";
const CACHE_DIR: &str = "calendar_cache";
const EVENTS_CACHE: &str = "events.json";
const COOLDOWN_SECS: u64 = 600;
const LOOKBACK_SECS: i64 = 2 * 86_400;
const LOOKAHEAD_SECS: i64 = 60 * 86_400;

type Fetcher = fn(&str) -> Result<String, String>;

/// Last fetch attempt for one remote feed.
#[derive(Debug, Clone)]
struct Attempt {
    epoch: u64,
    error: Option<String>,
}

/// Loads calendar feeds and answers schedule queries.
///
/// [`ScheduleManager::sync`] performs blocking network I/O; call it off the UI thread.
pub struct ScheduleManager {
    base: PathBuf,
    fetcher: Fetcher,
    events: Vec<CalendarEvent>,
    errors: Vec<String>,
    last_sync_epoch: u64,
    attempts: HashMap<String, Attempt>,
}

impl Default for ScheduleManager {
    fn default() -> Self {
        Self::new()
    }
}

fn now_epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn within_cooldown(then: u64, now: u64) -> bool {
    now.checked_sub(then).is_some_and(|age| age < COOLDOWN_SECS)
}

fn modified_epoch(path: &Path) -> Option<u64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

fn read_calendar(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if text.contains("BEGIN:VCALENDAR") {
        Ok(text)
    } else {
        Err("not an iCalendar file".into())
    }
}

fn local_path(source: &str) -> PathBuf {
    let s = source.trim().trim_matches('"');
    PathBuf::from(s.strip_prefix("file:///").or_else(|| s.strip_prefix("file://")).unwrap_or(s))
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn label(feed: &CalendarFeedConfig) -> String {
    match feed.name.trim() {
        "" => format!("{:?}", feed.kind),
        name => name.to_string(),
    }
}

fn kind_from_name(name: &str) -> CalendarKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("dayforce") {
        CalendarKind::Dayforce
    } else if lower.contains("proton") {
        CalendarKind::Proton
    } else {
        CalendarKind::Custom
    }
}

impl ScheduleManager {
    /// Create a manager pre-populated with the events saved by the previous sync.
    pub fn new() -> Self {
        Self::with_base(Config::app_dir(), fetch::http_get)
    }

    fn with_base(base: PathBuf, fetcher: Fetcher) -> Self {
        let mut mgr =
            Self { base, fetcher, events: Vec::new(), errors: Vec::new(), last_sync_epoch: 0, attempts: HashMap::new() };
        let path = mgr.events_cache();
        if let Some(events) = fs::read(&path).ok().and_then(|raw| serde_json::from_slice(&raw).ok()) {
            mgr.events = events;
            mgr.last_sync_epoch = modified_epoch(&path).unwrap_or(0);
        }
        mgr
    }

    fn events_cache(&self) -> PathBuf {
        self.base.join(CACHE_DIR).join(EVENTS_CACHE)
    }

    fn feed_cache(&self, url: &str) -> PathBuf {
        self.base.join(CACHE_DIR).join(format!("{:016x}.ics", ics::fnv1a(url)))
    }

    /// Reload every enabled feed, drop-in `.ics` file and manual shift.
    ///
    /// Remote feeds are downloaded at most every 10 minutes unless `force` is set;
    /// the last good download is used in between and whenever a download fails.
    pub fn sync(&mut self, feeds: &[CalendarFeedConfig], force: bool) -> ScheduleSnapshot {
        let now = now_epoch();
        let now_i = now as i64;
        let (lo, hi) = (now_i - LOOKBACK_SECS, now_i + LOOKAHEAD_SECS);
        let active: Vec<&CalendarFeedConfig> =
            feeds.iter().filter(|f| f.enabled && !f.source.trim().is_empty()).collect();
        self.errors.clear();
        self.download(&active, now, force);

        let mut events = Vec::new();
        for feed in active {
            let name = label(feed);
            let loaded = if fetch::is_remote(&feed.source) {
                let url = fetch::normalize_url(&feed.source);
                let cached = read_calendar(&self.feed_cache(&url));
                if let Some(err) = self.attempts.get(&url).and_then(|a| a.error.as_ref()) {
                    let suffix = if cached.is_ok() { " (showing cached events)" } else { "" };
                    self.errors.push(format!("{name}: {err}{suffix}"));
                    cached.ok()
                } else {
                    self.note(&name, cached)
                }
            } else {
                self.note(&name, read_calendar(&local_path(&feed.source)))
            };
            if let Some(raw) = loaded {
                events.extend(ics::parse_ics(&raw, &name, feed.kind, feed.color_hex, lo, hi));
            }
        }

        // Files already configured as feeds (even disabled ones) are not loaded twice.
        let configured: HashSet<PathBuf> = feeds
            .iter()
            .filter(|f| !f.source.trim().is_empty() && !fetch::is_remote(&f.source))
            .map(|f| canonical(&local_path(&f.source)))
            .collect();
        for path in self.drop_in_files() {
            if configured.contains(&canonical(&path)) {
                continue;
            }
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(raw) = self.note(&name, read_calendar(&path)) {
                let color = CalendarFeedConfig::default().color_hex;
                events.extend(ics::parse_ics(&raw, &name, kind_from_name(&name), color, lo, hi));
            }
        }
        match manual::events(&self.base.join(manual::FILE_NAME), lo, hi) {
            Ok(shifts) => events.extend(shifts),
            Err(e) => self.errors.push(e),
        }

        events.sort_by(|a, b| a.start_epoch.cmp(&b.start_epoch).then_with(|| a.title.cmp(&b.title)));
        let mut seen = HashSet::new();
        events.retain(|e| seen.insert((e.id.clone(), e.start_epoch, e.end_epoch, e.title.clone())));
        self.events = events;
        self.last_sync_epoch = now;
        let saved = serde_json::to_vec(&self.events)
            .map_err(|e| e.to_string())
            .and_then(|json| crate::write_atomic(&self.events_cache(), &json));
        if let Err(e) = saved {
            self.errors.push(format!("could not save calendar cache: {e}"));
        }
        self.snapshot(now_i)
    }

    /// Compute the schedule state at `now_epoch` from already loaded events.
    pub fn snapshot(&self, now_epoch: i64) -> ScheduleSnapshot {
        let mut snap = summary::build(&self.events, now_epoch);
        snap.feed_errors = self.errors.clone();
        snap.last_sync_epoch = self.last_sync_epoch;
        snap
    }

    fn note<T>(&mut self, name: &str, result: Result<T, String>) -> Option<T> {
        result.map_err(|e| self.errors.push(format!("{name}: {e}"))).ok()
    }

    fn drop_in_files(&self) -> Vec<PathBuf> {
        let Ok(dir) = fs::read_dir(self.base.join(CALENDARS_DIR)) else { return Vec::new() };
        let mut files: Vec<PathBuf> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ics")))
            .collect();
        files.sort();
        files
    }

    /// Download all due remote feeds in parallel and refresh their cache files.
    fn download(&mut self, feeds: &[&CalendarFeedConfig], now: u64, force: bool) {
        let mut due: Vec<String> = Vec::new();
        for feed in feeds.iter().filter(|f| fetch::is_remote(&f.source)) {
            let url = fetch::normalize_url(&feed.source);
            let last = match self.attempts.get(&url) {
                Some(a) => Some(a.epoch),
                None => modified_epoch(&self.feed_cache(&url)),
            };
            if (force || !last.is_some_and(|t| within_cooldown(t, now))) && !due.contains(&url) {
                due.push(url);
            }
        }
        let fetcher = self.fetcher;
        let results: Vec<(String, Result<String, String>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = due
                .into_iter()
                .map(|url| {
                    let target = url.clone();
                    (url, scope.spawn(move || fetcher(&target)))
                })
                .collect();
            handles
                .into_iter()
                .map(|(url, h)| (url, h.join().unwrap_or_else(|_| Err("download failed".into()))))
                .collect()
        });
        for (url, result) in results {
            let saved = result.and_then(|body| {
                crate::write_atomic(&self.feed_cache(&url), body.as_bytes())
                    .map_err(|e| format!("could not save calendar cache: {e}"))
            });
            self.attempts.insert(url, Attempt { epoch: now, error: saved.err() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("aether-schedule-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn one_event(uid: &str, start: i64) -> String {
        let fmt = |t: i64| chrono::DateTime::from_timestamp(t, 0).unwrap().format("%Y%m%dT%H%M%SZ").to_string();
        format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:{uid}\r\nDTSTART:{}\r\nDTEND:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            fmt(start),
            fmt(start + 3600)
        )
    }

    fn feed(source: &str) -> CalendarFeedConfig {
        CalendarFeedConfig { name: "Feed".into(), source: source.into(), ..Default::default() }
    }

    static CALLS: AtomicUsize = AtomicUsize::new(0);

    fn counting(url: &str) -> Result<String, String> {
        assert_eq!(url, "https://example.invalid/a.ics");
        CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(one_event("remote", now_epoch() as i64 + 7200))
    }

    fn offline(_: &str) -> Result<String, String> {
        Err("offline".into())
    }

    #[test]
    fn remote_cooldown_restart_and_offline_fallback() {
        let dir = TempDir::new("remote");
        let feeds = [feed("webcal://example.invalid/a.ics")];
        let mut mgr = ScheduleManager::with_base(dir.0.clone(), counting);
        assert_eq!(mgr.sync(&feeds, false).upcoming_7d.len(), 1);
        mgr.sync(&feeds, false);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        mgr.sync(&feeds, true);
        assert_eq!(CALLS.load(Ordering::SeqCst), 2);

        // Restart: events are available before any sync, and the cooldown survives.
        let mut mgr = ScheduleManager::with_base(dir.0.clone(), offline);
        let snap = mgr.snapshot(now_epoch() as i64);
        assert_eq!(snap.upcoming_7d.len(), 1);
        assert!(snap.last_sync_epoch > 0);
        assert!(mgr.sync(&feeds, false).feed_errors.is_empty());

        let snap = mgr.sync(&feeds, true);
        assert_eq!(snap.upcoming_7d.len(), 1);
        assert_eq!(snap.feed_errors, ["Feed: offline (showing cached events)"]);
        // The failure stays visible while the cooldown suppresses retries.
        assert_eq!(mgr.sync(&feeds, false).feed_errors.len(), 1);
        // Removing the feed drops its events and errors.
        let snap = mgr.sync(&[], false);
        assert!(snap.upcoming_7d.is_empty() && snap.feed_errors.is_empty());
    }

    #[test]
    fn local_files_drop_ins_and_manual_shifts() {
        let dir = TempDir::new("local");
        let cal_dir = dir.0.join(CALENDARS_DIR);
        fs::create_dir_all(&cal_dir).unwrap();
        let start = now_epoch() as i64 + 3600;
        fs::write(cal_dir.join("dayforce.ICS"), one_event("drop", start)).unwrap();
        fs::write(cal_dir.join("disabled.ics"), one_event("disabled", start)).unwrap();
        fs::write(cal_dir.join("bad.ics"), "nope").unwrap();
        let local = dir.0.join("mine.ics");
        fs::write(&local, one_event("local", start + 60)).unwrap();
        let shifts = dir.0.join(manual::FILE_NAME);
        manual::add(&shifts, " ", start + 120, start + 240, "Store").unwrap();
        manual::add(&shifts, "Close", start + 180, start + 240, "").unwrap();
        assert!(manual::add(&shifts, "x", 10, 10, "").is_err());

        let mut off = feed(cal_dir.join("disabled.ics").to_str().unwrap());
        off.enabled = false;
        let feeds = [feed(local.to_str().unwrap()), off, feed("")];
        let snap = ScheduleManager::with_base(dir.0.clone(), offline).sync(&feeds, false);
        let titles: Vec<&str> = snap.upcoming_7d.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["drop", "local", "Shift", "Close"]);
        assert_eq!(snap.upcoming_7d[0].kind, CalendarKind::Dayforce);
        assert_eq!(snap.upcoming_7d[2].location, "Store");
        assert_eq!(snap.feed_errors, ["bad: not an iCalendar file"]);

        // A corrupt file is reported and never overwritten.
        fs::write(&shifts, "{broken").unwrap();
        assert!(manual::add(&shifts, "x", 1, 2, "").is_err());
        assert_eq!(fs::read_to_string(&shifts).unwrap(), "{broken");
    }
}
