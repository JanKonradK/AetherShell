//! Stateful collector combining T3 discovery with configured accounts.

use crate::accounts::{accounts_file_path, load_accounts};
use crate::aggregate::build_snapshot;
use crate::http::{self, HttpGet};
use crate::sources::{self, expand_path};
use crate::t3::{self, Registry, T3Reader};
use crate::timefmt::to_iso;
use aether_types::{
    AiAccountConfig, AiAccountUsage, AiProviderKind, AiSourceKind, AiUsageSnapshot, Config,
};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const REMOTE_COOLDOWN: Duration = Duration::from_secs(300);

/// In-memory identity of a configured account. May contain a private URL, so it is never
/// exposed through snapshots.
type AccountKey = (u8, String);

struct RemoteEntry {
    attempted: Instant,
    usage: AiAccountUsage,
}

/// Collects AI quota usage across all known accounts.
pub struct AiUsageCollector {
    t3: T3Reader,
    registry: Registry,
    remote: HashMap<AccountKey, RemoteEntry>,
    force: bool,
    get: HttpGet,
}

impl Default for AiUsageCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl AiUsageCollector {
    pub fn new() -> Self {
        Self {
            t3: T3Reader::default(),
            registry: Registry::default(),
            remote: HashMap::new(),
            force: false,
            get: http::get,
        }
    }

    /// Bypass the remote cooldown on the next [`collect`](Self::collect).
    pub fn request_refresh(&mut self) {
        self.force = true;
    }

    /// Collect a fresh snapshot. May block for a few seconds when remote accounts are due.
    pub fn collect(&mut self, cfg: &Config) -> AiUsageSnapshot {
        let t3_root = dirs::home_dir().map(|h| h.join(".t3"));
        self.collect_from(cfg, t3_root.as_deref(), &accounts_file_path(), Utc::now())
    }

    /// [`collect`](Self::collect) with explicit inputs. `t3_root` is the T3 Code data folder
    /// (`~/.t3`), holding `caches/*.json` and `userdata/settings.json`.
    pub fn collect_from(
        &mut self,
        cfg: &Config,
        t3_root: Option<&Path>,
        accounts_file: &Path,
        now: DateTime<Utc>,
    ) -> AiUsageSnapshot {
        let force = std::mem::take(&mut self.force);
        let mut out = Vec::new();
        let mut configured = cfg.ai_accounts.clone();
        match load_accounts(accounts_file) {
            Ok(extra) => configured.extend(extra),
            Err(e) => {
                let mut usage = failed(None, e, now);
                usage.id = "cfg:ai_accounts.toml".to_string();
                usage.label = "ai_accounts.toml".to_string();
                out.push(usage);
            }
        }
        let mut seen = HashSet::new();
        // Gemini/Antigravity quotas are no longer tracked (entries stay parseable for back-compat).
        configured.retain(|a| {
            a.source != AiSourceKind::GeminiCli
                && sources::effective_provider(a).is_tracked()
                && seen.insert(account_key(a))
        });

        // Explicit T3 entries (enabled or not) replace their auto-discovered counterpart.
        let mut claimed: HashSet<String> = HashSet::new();
        let mut live: Vec<PathBuf> = Vec::new();
        for a in configured.iter().filter(|a| a.source == AiSourceKind::T3Cache) {
            let path = expand_path(&a.path_or_url);
            claimed.insert(path_key(&path));
            if a.enabled {
                let usage = match self.t3.read(&path) {
                    Ok(account) => account.usage,
                    Err(e) => failed(None, e, now),
                };
                let usage = present(a, usage, now);
                if usage.provider.is_tracked() {
                    out.push(usage);
                }
                live.push(path);
            }
        }
        if let Some(root) = t3_root.filter(|_| cfg.auto_discover_t3_caches) {
            let skip = |p: &Path| claimed.contains(&path_key(p));
            out.extend(t3::discover(&mut self.t3, &mut self.registry, root, skip, now, &mut live));
        }
        self.t3.retain(&live);

        let (remote, local): (Vec<_>, Vec<_>) = configured
            .iter()
            .filter(|a| a.enabled && a.source != AiSourceKind::T3Cache)
            .partition(|a| sources::is_remote(a));
        for a in local {
            let usage = sources::fetch(a, self.get, now).unwrap_or_else(|e| failed(None, e, now));
            out.push(present(a, usage, now));
        }
        self.refresh_remote(&remote, force, now);
        for a in remote {
            if let Some(entry) = self.remote.get(&account_key(a)) {
                out.push(present(a, entry.usage.clone(), now));
            }
        }

        // Ids derive from labels, so make them unique.
        let mut counts: HashMap<String, u32> = HashMap::new();
        for a in &mut out {
            let n = counts.entry(a.id.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                a.id = format!("{}#{n}", a.id);
            }
        }
        build_snapshot(out, now)
    }

    /// Fetch every due remote account in parallel. Failures also start the cooldown and keep
    /// the last good windows.
    fn refresh_remote(&mut self, accounts: &[&AiAccountConfig], force: bool, now: DateTime<Utc>) {
        let keys: HashSet<AccountKey> = accounts.iter().map(|a| account_key(a)).collect();
        self.remote.retain(|k, _| keys.contains(k));
        let due: Vec<&AiAccountConfig> = accounts
            .iter()
            .copied()
            .filter(|a| {
                force
                    || self
                        .remote
                        .get(&account_key(a))
                        .is_none_or(|e| e.attempted.elapsed() >= REMOTE_COOLDOWN)
            })
            .collect();
        let get = self.get;
        let results: Vec<_> = std::thread::scope(|scope| {
            let workers: Vec<_> = due
                .into_iter()
                .map(|a| (a, scope.spawn(move || sources::fetch(a, get, now))))
                .collect();
            workers
                .into_iter()
                .map(|(a, w)| {
                    let result = w.join();
                    (a, result.unwrap_or_else(|_| Err("Usage fetch failed".to_string())))
                })
                .collect()
        });
        for (a, result) in results {
            let key = account_key(a);
            let usage = match result {
                Ok(mut usage) => {
                    if usage.checked_at_iso.is_empty() {
                        usage.checked_at_iso = to_iso(now);
                    }
                    usage
                }
                Err(e) => failed(self.remote.remove(&key).map(|r| r.usage), e, now),
            };
            self.remote.insert(
                key,
                RemoteEntry {
                    attempted: Instant::now(),
                    usage,
                },
            );
        }
    }
}

fn account_key(a: &AiAccountConfig) -> AccountKey {
    let raw = a.path_or_url.trim();
    let target = if raw.is_empty() || sources::is_url(raw) {
        raw.to_string()
    } else {
        path_key(&expand_path(raw))
    };
    (a.source as u8, target)
}

/// Case- and separator-insensitive path identity (Windows).
fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

fn failed(previous: Option<AiAccountUsage>, error: String, now: DateTime<Utc>) -> AiAccountUsage {
    let mut usage = previous.unwrap_or_default();
    usage.status = if usage.windows.is_empty() {
        "Error"
    } else {
        "Stale"
    }
    .to_string();
    if usage.checked_at_iso.is_empty() {
        usage.checked_at_iso = to_iso(now);
    }
    usage.error = Some(error);
    usage
}

fn provider_name(p: AiProviderKind) -> &'static str {
    match p {
        AiProviderKind::Claude => "Claude",
        AiProviderKind::ChatGpt => "ChatGPT",
        AiProviderKind::OpenCode => "OpenCode",
        _ => "Custom",
    }
}

/// Overlay the user's label and provider onto fetched usage.
fn present(cfg: &AiAccountConfig, mut usage: AiAccountUsage, now: DateTime<Utc>) -> AiAccountUsage {
    let provider = sources::effective_provider(cfg);
    if provider != AiProviderKind::Custom {
        usage.provider = provider;
    }
    let label = cfg.label.trim();
    if !label.is_empty() {
        usage.label = label.to_string();
    } else if usage.label.is_empty() {
        usage.label = provider_name(usage.provider).to_string();
    }
    if usage.checked_at_iso.is_empty() {
        usage.checked_at_iso = to_iso(now);
    }
    if usage.id.is_empty() {
        let source = match cfg.source {
            AiSourceKind::T3Cache => "t3",
            AiSourceKind::ClaudeOAuth => "claude",
            AiSourceKind::CodexAuth => "codex",
            AiSourceKind::GeminiCli | AiSourceKind::CustomJson => "custom",
        };
        usage.id = format!("cfg:{source}:{}", usage.label);
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn account(source: AiSourceKind, label: &str, target: &str) -> AiAccountConfig {
        AiAccountConfig {
            label: label.into(),
            source,
            path_or_url: target.into(),
            ..Default::default()
        }
    }

    fn config(accounts: Vec<AiAccountConfig>) -> Config {
        Config {
            ai_accounts: accounts,
            ..Default::default()
        }
    }

    fn run(c: &mut AiUsageCollector, dir: &TempDir, cfg: &Config) -> AiUsageSnapshot {
        c.collect_from(
            cfg,
            Some(dir.path()),
            &dir.path().join("ai_accounts.toml"),
            Utc::now(),
        )
    }

    fn setup() -> TempDir {
        let dir = TempDir::new();
        std::fs::create_dir(dir.path().join("caches")).unwrap();
        dir
    }

    #[test]
    fn discovers_enabled_t3_and_honors_toggle() {
        let dir = setup();
        dir.write(
            "caches/a.json",
            r#"{"driver":"codex","displayName":"Codex","enabled":true,"status":"ready","usageLimits":null}"#,
        );
        dir.write(
            "caches/b.json",
            r#"{"driver":"grok","displayName":"Grok","enabled":false,"status":"disabled"}"#,
        );
        dir.write("caches/c.json", r#"{"not":"a provider"}"#);
        let mut c = AiUsageCollector::new();
        let mut cfg = config(vec![]);
        let s = run(&mut c, &dir, &cfg);
        assert_eq!(s.accounts.len(), 1);
        assert_eq!((s.accounts[0].label.as_str(), s.accounts[0].status.as_str()), ("Codex", "Ready (no quota API)"));
        cfg.auto_discover_t3_caches = false;
        assert!(run(&mut c, &dir, &cfg).accounts.is_empty());
    }

    #[test]
    fn explicit_t3_replaces_or_hides_discovered() {
        let dir = setup();
        let file = dir.write(
            "caches/a.json",
            r#"{"driver":"claudeAgent","displayName":"Claude 1","enabled":true}"#,
        );
        let target = file.to_string_lossy().to_uppercase();
        let mut entry = account(AiSourceKind::T3Cache, "Work", &target);
        let mut c = AiUsageCollector::new();
        let s = run(&mut c, &dir, &config(vec![entry.clone()]));
        assert_eq!(s.accounts.len(), 1);
        assert_eq!(
            (s.accounts[0].label.as_str(), s.accounts[0].provider),
            ("Work", AiProviderKind::Claude)
        );
        entry.enabled = false;
        assert!(run(&mut c, &dir, &config(vec![entry])).accounts.is_empty());
    }

    #[test]
    fn merges_accounts_file_and_reports_invalid() {
        let dir = setup();
        let json = dir.write("g.json", r#"{"used_percent": 33}"#);
        let entry = |label: &str| {
            format!(
                "[[accounts]]\nlabel='{label}'\nsource='custom_json'\npath_or_url='{}'\n",
                json.display()
            )
        };
        dir.write("ai_accounts.toml", &(entry("G") + &entry("dup")));
        let mut c = AiUsageCollector::new();
        let s = run(&mut c, &dir, &config(vec![]));
        assert_eq!(s.accounts.len(), 1);
        assert_eq!(s.accounts[0].provider, AiProviderKind::Custom);
        assert_eq!((s.min_left_pct, s.tightest_label.as_str()), (67.0, "G · Quota"));
        assert_eq!(s.best_left_pct, Some(67.0));

        dir.write("ai_accounts.toml", "nope = SECRET");
        let s = run(&mut c, &dir, &config(vec![]));
        assert_eq!(s.accounts[0].status, "Error");
        assert!(!format!("{s:?}").contains("SECRET"));
    }

    #[test]
    fn gemini_sources_ignored() {
        let dir = setup();
        let json = dir.write("g.json", r#"{"used_percent": 33}"#);
        let path = json.to_string_lossy().to_string();
        let mut as_gemini = account(AiSourceKind::CustomJson, "G2", &path);
        as_gemini.provider = AiProviderKind::Gemini;
        let mut as_ag = account(AiSourceKind::T3Cache, "AG", &dir.path().join("caches/ag.json").to_string_lossy());
        as_ag.provider = AiProviderKind::Antigravity;
        dir.write("caches/ag.json", r#"{"driver":"antigravity","displayName":"Gemini 1","enabled":true}"#);
        dir.write("caches/ag2.json", r#"{"driver":"antigravity","displayName":"Gemini 2","enabled":true}"#);
        let cfg = config(vec![account(AiSourceKind::GeminiCli, "G1", &path), as_gemini, as_ag]);
        let s = run(&mut AiUsageCollector::new(), &dir, &cfg);
        assert!(s.accounts.is_empty(), "{:?}", s.accounts);
    }

    static CLAUDE_CALLS: AtomicU32 = AtomicU32::new(0);

    fn claude_then_fail(url: &str, headers: &[(&str, &str)]) -> Result<Vec<u8>, String> {
        assert_eq!(url, sources::CLAUDE_USAGE_URL);
        assert!(headers.contains(&("Authorization", "Bearer SECRET-TOKEN")));
        assert!(headers.contains(&("anthropic-beta", "oauth-2025-04-20")));
        if CLAUDE_CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(br#"{"five_hour":{"utilization":40},"seven_day":null}"#.to_vec())
        } else {
            Err("HTTP 500".to_string())
        }
    }

    #[test]
    fn remote_cooldown_force_and_failure_keep_last_good() {
        let dir = setup();
        let creds = dir.write("c.json", r#"{"claudeAiOauth":{"accessToken":"SECRET-TOKEN"}}"#);
        let cfg = config(vec![account(
            AiSourceKind::ClaudeOAuth,
            "",
            &creds.to_string_lossy(),
        )]);
        let mut c = AiUsageCollector {
            get: claude_then_fail,
            ..AiUsageCollector::new()
        };
        let calls = || CLAUDE_CALLS.load(Ordering::SeqCst);

        let s = run(&mut c, &dir, &cfg);
        assert_eq!((s.accounts[0].label.as_str(), s.min_left_pct), ("Claude", 60.0));
        run(&mut c, &dir, &cfg);
        assert_eq!(calls(), 1);

        c.request_refresh();
        let s = run(&mut c, &dir, &cfg);
        assert_eq!(calls(), 2);
        assert_eq!((s.accounts[0].status.as_str(), s.min_left_pct), ("Stale", 60.0));
        assert_eq!(s.accounts[0].error.as_deref(), Some("HTTP 500"));
        assert!(!serde_json::to_string(&s).unwrap().contains("SECRET-TOKEN"));

        run(&mut c, &dir, &cfg);
        assert_eq!(calls(), 2, "failures must also cool down");

        for e in c.remote.values_mut() {
            e.attempted = Instant::now().checked_sub(REMOTE_COOLDOWN).unwrap();
        }
        run(&mut c, &dir, &cfg);
        assert_eq!(calls(), 3);
    }

    fn codex_get(url: &str, headers: &[(&str, &str)]) -> Result<Vec<u8>, String> {
        assert_eq!(url, sources::CODEX_USAGE_URL);
        assert!(headers.contains(&("ChatGPT-Account-Id", "acct")));
        Ok(br#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":5}}}"#.to_vec())
    }

    #[test]
    fn codex_end_to_end_and_unique_ids() {
        let dir = setup();
        let auth = r#"{"tokens":{"access_token":"t","account_id":"acct"}}"#;
        let a = dir.write("a.json", auth);
        let b = dir.write("b.json", auth);
        let cfg = config(vec![
            account(AiSourceKind::CodexAuth, "X", &a.to_string_lossy()),
            account(AiSourceKind::CodexAuth, "X", &b.to_string_lossy()),
        ]);
        let mut c = AiUsageCollector {
            get: codex_get,
            ..AiUsageCollector::new()
        };
        let s = run(&mut c, &dir, &cfg);
        assert_eq!(s.accounts.len(), 2);
        assert_ne!(s.accounts[0].id, s.accounts[1].id);
        assert_eq!(s.accounts[0].provider, AiProviderKind::ChatGpt);
    }

    #[test]
    fn url_secrets_never_reach_snapshot() {
        let dir = setup();
        let mut c = AiUsageCollector::new();
        let cfg = config(vec![account(
            AiSourceKind::CustomJson,
            "",
            "http://h/?key=SECRET",
        )]);
        let s = run(&mut c, &dir, &cfg);
        assert_eq!(
            s.accounts[0].error.as_deref(),
            Some("Only HTTPS URLs are supported")
        );
        assert!(!format!("{s:?}").contains("SECRET"));
    }

    #[test]
    #[ignore = "reads this machine's real T3 caches"]
    fn live_t3_caches() {
        let dir = setup();
        let home = dirs::home_dir().unwrap().join(".t3");
        let s = AiUsageCollector::new().collect_from(
            &config(vec![]),
            Some(&home),
            &dir.path().join("none.toml"),
            Utc::now(),
        );
        let now = Utc::now().timestamp();
        for a in &s.accounts {
            let left = |w: Option<&aether_types::AiWindowLimit>| w.map_or("-".to_string(), |w| format!("{:.0}%", w.left_at(now)));
            println!(
                "{:?} | {} | {} | 5-hour {} left | Weekly {} left",
                a.provider, a.label, a.status, left(a.five_hour()), left(a.weekly())
            );
        }
        println!("min_left {} ({}) best_left {:?}", s.min_left_pct, s.tightest_label, s.best_left_pct);
        assert!(!s.accounts.is_empty());
        assert!(s.accounts.iter().all(|a| a.provider.is_tracked() && a.label != "Work"));
    }

    #[test]
    #[ignore = "performs real unauthenticated HTTPS requests"]
    fn live_https() {
        let body = http::get("https://index.crates.io/config.json", &[]).unwrap();
        assert!(!body.is_empty());
        let err = http::get(sources::CLAUDE_USAGE_URL, &[]).unwrap_err();
        assert!(err.contains("HTTP 4"), "{err}");
    }
}
