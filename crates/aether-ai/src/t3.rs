//! T3 Code provider cache discovery and parsing.

use crate::parse::{self, json_bytes, pick, pick_str};
use crate::sources::read_capped;
use crate::timefmt::parse_iso;
use aether_types::{AiAccountUsage, AiProviderKind};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Auto-discovered caches not refreshed by T3 for this long are orphans (T3 removed the
/// instance but left its cache file behind).
pub(crate) const ORPHAN_AFTER: Duration = Duration::days(7);

/// Parsed cache file plus its T3 `enabled` flag.
#[derive(Clone)]
pub(crate) struct T3Account {
    pub usage: AiAccountUsage,
    pub enabled: bool,
    /// T3 `instanceId` (falls back to the driver name).
    pub instance: String,
    /// Hash of the lowercased auth email. Only used to collapse duplicate logins; never
    /// serialised, logged or copied into [`AiAccountUsage`].
    identity: Option<u64>,
}

type Stamp = (Option<SystemTime>, u64);

/// mtime-cached view of `<t3_root>/userdata/settings.json` → `providerInstances`.
#[derive(Default)]
pub(crate) struct Registry {
    cached: Option<RegistryFile>,
}

struct RegistryFile {
    path: PathBuf,
    stamp: Stamp,
    /// Instance id → enabled; `None` when the file did not parse.
    instances: Option<HashMap<String, bool>>,
}

impl Registry {
    /// Instance id → enabled. `None` when `settings.json` is missing or unparseable, in which
    /// case no registry gate applies.
    pub fn load(&mut self, t3_root: &Path) -> Option<&HashMap<String, bool>> {
        let path = t3_root.join("userdata").join("settings.json");
        let Some(meta) = fs::metadata(&path).ok().filter(|m| m.is_file()) else {
            self.cached = None;
            return None;
        };
        let stamp = (meta.modified().ok(), meta.len());
        let fresh = self.cached.as_ref().is_some_and(|c| c.path == path && c.stamp == stamp);
        if !fresh {
            let instances = read_capped(&path).and_then(|b| json_bytes(&b)).ok().and_then(|v| parse_registry(&v));
            self.cached = Some(RegistryFile { path, stamp, instances });
        }
        self.cached.as_ref().and_then(|c| c.instances.as_ref())
    }
}

fn parse_registry(v: &Value) -> Option<HashMap<String, bool>> {
    let map = v.get("providerInstances")?.as_object()?;
    Some(
        map.iter()
            .map(|(id, inst)| (id.clone(), inst.get("enabled").and_then(Value::as_bool).unwrap_or(true)))
            .collect(),
    )
}

fn identity_of(auth: &Value) -> Option<u64> {
    let email = auth.get("email")?.as_str()?.trim();
    if email.is_empty() {
        return None;
    }
    let mut h = DefaultHasher::new();
    email.to_lowercase().hash(&mut h);
    Some(h.finish())
}

/// Whether an auto-discovered cache should be shown.
fn keep_discovered(a: &T3Account, registry: Option<&HashMap<String, bool>>, now: DateTime<Utc>) -> bool {
    if !a.enabled || !a.usage.provider.is_tracked() {
        return false;
    }
    if let Some(reg) = registry {
        if reg.get(&a.instance) != Some(&true) {
            return false;
        }
    }
    !parse_iso(&a.usage.checked_at_iso).is_some_and(|at| now - at > ORPHAN_AFTER)
}

/// Collapse caches that share a provider and login: keep the one with windows, then the
/// newest check, then the lowest instance id. Accounts without an email are kept as-is.
fn dedupe(accounts: Vec<T3Account>) -> Vec<T3Account> {
    let better = |a: &T3Account, b: &T3Account| {
        let checked = |x: &T3Account| parse_iso(&x.usage.checked_at_iso);
        let ka = (!a.usage.windows.is_empty(), checked(a));
        let kb = (!b.usage.windows.is_empty(), checked(b));
        ka > kb || (ka == kb && a.instance < b.instance)
    };
    let mut out: Vec<T3Account> = Vec::with_capacity(accounts.len());
    for a in accounts {
        let dup = a.identity.and_then(|id| {
            out.iter()
                .position(|b| b.identity == Some(id) && b.usage.provider == a.usage.provider)
        });
        match dup {
            Some(i) if better(&a, &out[i]) => out[i] = a,
            Some(_) => {}
            None => out.push(a),
        }
    }
    out
}

/// Read every auto-discovered cache under `<t3_root>/caches` (except `skip`ped paths), gate it
/// through the registry, orphan age and tracked-provider filter, then dedupe by login.
/// Every scanned path is appended to `live`.
pub(crate) fn discover(
    reader: &mut T3Reader,
    registry: &mut Registry,
    t3_root: &Path,
    skip: impl Fn(&Path) -> bool,
    now: DateTime<Utc>,
    live: &mut Vec<PathBuf>,
) -> Vec<AiAccountUsage> {
    let reg = registry.load(t3_root);
    let mut found = Vec::new();
    for path in cache_files(&t3_root.join("caches")) {
        if skip(&path) {
            continue;
        }
        if let Ok(account) = reader.read(&path) {
            if keep_discovered(&account, reg, now) {
                found.push(account);
            }
        }
        live.push(path);
    }
    dedupe(found).into_iter().map(|a| a.usage).collect()
}

struct Cached {
    stamp: Stamp,
    account: T3Account,
}

/// Cache-file reader that only re-parses files whose mtime or size changed.
#[derive(Default)]
pub(crate) struct T3Reader {
    files: HashMap<PathBuf, Cached>,
}

impl T3Reader {
    /// Read one cache file. If T3 is mid-write, the last good parse is returned.
    pub fn read(&mut self, path: &Path) -> Result<T3Account, String> {
        let meta = match fs::metadata(path) {
            Ok(meta) if meta.is_file() => meta,
            _ => {
                self.files.remove(path);
                return Err("T3 cache file not found".to_string());
            }
        };
        let stamp = (meta.modified().ok(), meta.len());
        if let Some(hit) = self.files.get(path).filter(|c| c.stamp == stamp) {
            return Ok(hit.account.clone());
        }
        match read_capped(path).and_then(|b| parse_t3_cache(&json_bytes(&b)?)) {
            Ok(account) => {
                self.files.insert(
                    path.to_path_buf(),
                    Cached {
                        stamp,
                        account: account.clone(),
                    },
                );
                Ok(account)
            }
            Err(e) => self.files.get(path).map(|c| c.account.clone()).ok_or(e),
        }
    }

    /// Forget files that are no longer in use.
    pub fn retain(&mut self, live: &[PathBuf]) {
        self.files.retain(|p, _| live.contains(p));
    }
}

/// Candidate `*.json` files directly inside the T3 cache directory.
pub(crate) fn cache_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
                && !p
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("codex-local-probe.json"))
                && p.is_file()
        })
        .collect();
    files.sort();
    files
}

fn provider_for(driver: &str) -> AiProviderKind {
    match driver {
        "claudeAgent" => AiProviderKind::Claude,
        "codex" => AiProviderKind::ChatGpt,
        "antigravity" => AiProviderKind::Antigravity,
        "opencode" => AiProviderKind::OpenCode,
        _ => AiProviderKind::Custom,
    }
}

pub(crate) fn parse_t3_cache(v: &Value) -> Result<T3Account, String> {
    let driver = pick_str(v, &["driver"]).ok_or("Not a T3 provider cache")?;
    let instance = pick_str(v, &["instanceId"]).unwrap_or_else(|| driver.clone());
    let enabled = v.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let null = Value::Null;
    let limits = v.get("usageLimits").unwrap_or(&null);
    let auth = v.get("auth").unwrap_or(&null);
    let windows = parse::window_list(limits.get("windows"));
    let (status, error) = status_and_error(v, limits, auth, enabled, !windows.is_empty());
    let reset_credits = limits
        .pointer("/resetCredits/availableCount")
        .and_then(Value::as_u64)
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX));
    let checked_at_iso = [limits, v]
        .iter()
        .find_map(|o| pick(o, &["checkedAt"]).and_then(crate::timefmt::value_to_iso))
        .unwrap_or_default();

    Ok(T3Account {
        enabled,
        identity: identity_of(auth),
        usage: AiAccountUsage {
            id: format!("t3:{instance}"),
            label: pick_str(v, &["displayName"]).unwrap_or_else(|| instance.clone()),
            provider: provider_for(&driver),
            plan_label: pick_str(auth, &["label"]).unwrap_or_default(),
            status,
            windows,
            reset_credits,
            checked_at_iso,
            error,
        },
        instance,
    })
}

fn status_and_error(
    v: &Value,
    limits: &Value,
    auth: &Value,
    enabled: bool,
    has_windows: bool,
) -> (String, Option<String>) {
    let status = pick_str(v, &["status"]).unwrap_or_else(|| "ready".to_string());
    let auth_status = pick_str(auth, &["status"]).unwrap_or_default();
    if !enabled || status == "disabled" {
        ("Disabled".to_string(), None)
    } else if auth_status == "unauthenticated" {
        ("Not signed in".to_string(), Some("Not signed in".to_string()))
    } else if status != "ready" {
        let s = parse::title_case(&status);
        (s.clone(), Some(s))
    } else if has_windows {
        (parse::READY.to_string(), None)
    } else if let Some(unavailable) = pick(limits, &["unavailable"]) {
        let msg = match pick_str(unavailable, &["reason"]) {
            Some(reason) => {
                let reason: String = reason.chars().filter(|c| !c.is_control()).take(40).collect();
                format!("Unavailable ({reason})")
            }
            None => "Unavailable".to_string(),
        };
        (msg.clone(), Some(msg))
    } else if limits.get("needsUsageAccess").and_then(Value::as_bool) == Some(true) {
        ("Needs usage access".to_string(), Some("Needs usage access".to_string()))
    } else {
        (parse::NO_QUOTA.to_string(), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use serde_json::json;

    fn parse(v: Value) -> T3Account {
        parse_t3_cache(&v).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn claude_agent() {
        let a = parse(json!({
            "displayName": "Claude 3", "driver": "claudeAgent", "instanceId": "claudeAgent_account3",
            "enabled": true, "status": "ready", "checkedAt": "2026-11-29T05:07:48.633Z",
            "auth": {"status": "authenticated", "label": "Claude Pro Subscription"},
            "usageLimits": {
                "checkedAt": "2026-11-29T05:07:49.180Z",
                "windows": [
                    {"id": "five_hour", "kind": "session", "label": "Session", "windowDurationMins": 300, "usedPercent": 6, "resetsAt": "2026-11-29T08:50:00.057Z"},
                    {"id": "seven_day", "kind": "weekly", "label": "Weekly", "windowDurationMins": 10080, "usedPercent": 100, "resetsAt": "2026-11-30T08:00:00.057Z"}
                ],
                "resetCredits": {"availableCount": 1}
            }
        }));
        assert!(a.enabled);
        let u = a.usage;
        assert_eq!(u.id, "t3:claudeAgent_account3");
        assert_eq!((u.label.as_str(), u.provider), ("Claude 3", AiProviderKind::Claude));
        assert_eq!(u.plan_label, "Claude Pro Subscription");
        assert_eq!((u.status.as_str(), u.reset_credits), ("Ready", 1));
        assert_eq!(u.checked_at_iso, "2026-11-29T05:07:49Z");
        assert_eq!(u.windows.len(), 2);
        assert_eq!((u.windows[1].used_percent, u.windows[1].window_mins), (100.0, 10_080));
    }

    #[test]
    fn codex() {
        let u = parse(json!({
            "displayName": "Codex", "driver": "codex", "instanceId": "codex", "enabled": true, "status": "ready",
            "auth": {"label": "ChatGPT Free Subscription"},
            "usageLimits": {
                "windows": [{"id": "primary", "kind": "monthly", "label": "Monthly", "usedPercent": 27, "windowDurationMins": 43200}],
                "resetCredits": {"availableCount": 2}
            }
        }))
        .usage;
        assert_eq!(u.provider, AiProviderKind::ChatGpt);
        assert_eq!((u.windows[0].kind.as_str(), u.reset_credits), ("monthly", 2));
    }

    #[test]
    fn antigravity_without_limits() {
        for limits in [json!(null), json!({"windows": []})] {
            let u = parse(json!({
                "displayName": "Antigravity", "driver": "antigravity", "enabled": true,
                "status": "ready", "usageLimits": limits
            }))
            .usage;
            assert_eq!(u.provider, AiProviderKind::Antigravity);
            assert_eq!(u.status, "Ready (no quota API)");
            assert!(u.windows.is_empty() && u.error.is_none());
        }
    }

    #[test]
    fn unavailable_and_other_statuses() {
        let status = |extra: Value| {
            let mut v = json!({"driver": "claudeAgent", "enabled": true, "status": "ready"});
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            parse(v).usage.status
        };
        assert_eq!(
            status(json!({"usageLimits": {"windows": [], "unavailable": {"reason": "unsupported"}}})),
            "Unavailable (unsupported)"
        );
        assert_eq!(
            status(json!({"usageLimits": {"windows": [], "needsUsageAccess": true}})),
            "Needs usage access"
        );
        assert_eq!(status(json!({"enabled": false})), "Disabled");
        assert_eq!(status(json!({"status": "error"})), "Error");
        assert_eq!(status(json!({"auth": {"status": "unauthenticated"}})), "Not signed in");
    }

    #[test]
    fn drivers_and_non_provider_json() {
        assert_eq!(provider_for("opencode"), AiProviderKind::OpenCode);
        assert_eq!(provider_for("grok"), AiProviderKind::Custom);
        assert!(parse_t3_cache(&json!({"executablePath": "x"})).is_err());
    }

    fn now() -> DateTime<Utc> {
        parse_iso("2026-12-02T00:00:00Z").unwrap()
    }

    fn root() -> TempDir {
        let dir = TempDir::new();
        fs::create_dir_all(dir.path().join("caches")).unwrap();
        fs::create_dir_all(dir.path().join("userdata")).unwrap();
        dir
    }

    fn cache(dir: &TempDir, instance: &str, driver: &str, extra: Value) {
        let mut v = json!({
            "driver": driver, "instanceId": instance, "displayName": instance,
            "enabled": true, "status": "ready", "checkedAt": "2026-12-01T23:00:00Z"
        });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        dir.write(&format!("caches/{instance}.json"), &v.to_string());
    }

    fn labels(dir: &TempDir) -> Vec<String> {
        let mut live = Vec::new();
        let mut found = discover(&mut T3Reader::default(), &mut Registry::default(), dir.path(), |_| false, now(), &mut live);
        found.sort_by(|a, b| a.label.cmp(&b.label));
        found.into_iter().map(|u| u.label).collect()
    }

    fn windows() -> Value {
        json!({"usageLimits": {"windows": [{"id": "five_hour", "usedPercent": 10}]}})
    }

    #[test]
    fn registry_drops_orphan_instances() {
        let dir = root();
        cache(&dir, "claudeAgent", "claudeAgent", json!({}));
        cache(&dir, "claudeAgent_work", "claudeAgent", json!({}));
        cache(&dir, "codex", "codex", json!({}));
        cache(&dir, "grok", "grok", json!({}));
        dir.write(
            "userdata/settings.json",
            r#"{"providerInstances":{"claudeAgent":{"enabled":true},"codex":{},"grok":{"enabled":false}}}"#,
        );
        assert_eq!(labels(&dir), ["claudeAgent", "codex"]);

        // Unparseable registry: no gate (all fresh, enabled, tracked caches shown).
        dir.write("userdata/settings.json", "{ not json");
        assert_eq!(labels(&dir), ["claudeAgent", "claudeAgent_work", "codex", "grok"]);

        // The registry is mtime/size cached but picks up edits.
        let mut reg = Registry::default();
        dir.write("userdata/settings.json", r#"{"providerInstances":{"codex":{}}}"#);
        assert_eq!(reg.load(dir.path()).map(HashMap::len), Some(1));
        dir.write("userdata/settings.json", r#"{"providerInstances":{"codex":{},"claudeAgent":{"enabled":false}}}"#);
        assert_eq!(reg.load(dir.path()).and_then(|r| r.get("claudeAgent").copied()), Some(false));
        fs::remove_file(dir.path().join("userdata/settings.json")).unwrap();
        assert!(reg.load(dir.path()).is_none());
    }

    #[test]
    fn stale_orphan_dropped_without_registry() {
        let dir = root();
        cache(&dir, "claudeAgent", "claudeAgent", json!({}));
        cache(&dir, "claudeAgent_work", "claudeAgent", json!({"checkedAt": "2026-09-11T22:57:19Z"}));
        cache(&dir, "codex", "codex", json!({"checkedAt": "2026-11-25T00:00:01Z"}));
        cache(&dir, "nodate", "codex", json!({"checkedAt": null}));
        assert_eq!(labels(&dir), ["claudeAgent", "codex", "nodate"]);
    }

    #[test]
    fn same_email_dedupes_keep_fresh_with_windows() {
        let dir = root();
        let auth = |email: &str| json!({"auth": {"email": email, "label": "Claude Pro"}});
        let mut a = auth("Someone@Example.com");
        a.as_object_mut().unwrap().extend(windows().as_object().unwrap().clone());
        // Same login (case-insensitive): fresher but window-less copy loses to the one with windows.
        cache(&dir, "claudeAgent_account3", "claudeAgent", a);
        cache(&dir, "claudeAgent_b", "claudeAgent", {
            let mut v = auth("someone@example.com");
            v["checkedAt"] = json!("2026-12-01T23:59:00Z");
            v
        });
        // Newer of two window-bearing copies wins; ties fall back to the lowest instance id.
        let mut fresh = auth("two@example.com");
        fresh.as_object_mut().unwrap().extend(windows().as_object().unwrap().clone());
        let mut older = fresh.clone();
        older["checkedAt"] = json!("2026-12-01T20:00:00Z");
        cache(&dir, "claudeAgent_x", "claudeAgent", older);
        cache(&dir, "claudeAgent_y", "claudeAgent", fresh.clone());
        cache(&dir, "claudeAgent_z", "claudeAgent", fresh);
        // Same email on a different provider is a different account.
        cache(&dir, "codex", "codex", auth("someone@example.com"));
        assert_eq!(labels(&dir), ["claudeAgent_account3", "claudeAgent_y", "codex"]);

        let a = parse(json!({"driver": "claudeAgent", "auth": {"email": "SECRET@example.com"}}));
        assert!(a.identity.is_some());
        let out = format!("{:?}{}", a.usage, serde_json::to_string(&a.usage).unwrap());
        assert!(!out.to_lowercase().contains("secret"));
    }

    #[test]
    fn antigravity_not_tracked() {
        let dir = root();
        cache(&dir, "antigravity", "antigravity", json!({"displayName": "Gemini 1"}));
        cache(&dir, "antigravity_account2", "antigravity", json!({"displayName": "Gemini 2"}));
        cache(&dir, "codex", "codex", json!({}));
        dir.write(
            "userdata/settings.json",
            r#"{"providerInstances":{"antigravity":{},"antigravity_account2":{},"codex":{}}}"#,
        );
        assert_eq!(labels(&dir), ["codex"]);
    }

    #[test]
    fn scan_skips_probe_and_dirs_and_survives_partial_write() {
        let dir = TempDir::new();
        let file = dir.write("codex.json", r#"{"driver":"codex","displayName":"Codex"}"#);
        dir.write("codex-local-probe.json", "{}");
        dir.write("notes.txt", "x");
        fs::create_dir(dir.path().join("dir.json")).unwrap();
        assert_eq!(cache_files(dir.path()), vec![file.clone()]);
        assert!(cache_files(&dir.path().join("missing")).is_empty());

        let mut reader = T3Reader::default();
        assert_eq!(reader.read(&file).ok().unwrap().usage.label, "Codex");
        dir.write("codex.json", r#"{"driver":"#);
        assert_eq!(reader.read(&file).ok().unwrap().usage.label, "Codex");
        fs::remove_file(&file).unwrap();
        assert!(reader.read(&file).is_err());
    }
}
