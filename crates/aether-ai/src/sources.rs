//! Fetching of explicitly configured accounts.

use crate::http::{HttpGet, HttpPost};
use crate::parse;
use crate::timefmt::to_iso;
use aether_types::{AiAccountConfig, AiAccountUsage, AiProviderKind, AiSourceKind};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub(crate) const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub(crate) const CLAUDE_TOKEN_URL: &str = "https://console.anthropic.com/v1/oauth/token";
pub(crate) const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub(crate) const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
pub(crate) const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub(crate) const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Read a file, refusing oversized content.
pub(crate) fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|_| "Cannot open file".to_string())?;
    let mut buf = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "Cannot read file".to_string())?;
    if buf.len() as u64 > MAX_FILE_BYTES {
        return Err("File too large".to_string());
    }
    Ok(buf)
}

pub(crate) fn is_url(s: &str) -> bool {
    s.contains("://")
}

/// Whether fetching this account performs network I/O (and so is subject to the cooldown).
pub(crate) fn is_remote(cfg: &AiAccountConfig) -> bool {
    match cfg.source {
        AiSourceKind::ClaudeOAuth | AiSourceKind::CodexAuth => true,
        AiSourceKind::CustomJson => is_url(&cfg.path_or_url),
        AiSourceKind::GeminiCli | AiSourceKind::T3Cache => false,
    }
}

/// Expand a leading `~` and `%VAR%` references.
pub(crate) fn expand_path(raw: &str) -> PathBuf {
    let mut out = String::new();
    let mut rest = raw.trim().trim_matches('"');
    while let Some((before, tail)) = rest.split_once('%') {
        out.push_str(before);
        let var = tail
            .split_once('%')
            .filter(|(name, _)| !name.is_empty())
            .and_then(|(name, after)| Some((std::env::var(name).ok()?, after)));
        match var {
            Some((value, after)) => {
                out.push_str(&value);
                rest = after;
            }
            None => {
                out.push('%');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    if let Some(tail) = out.strip_prefix('~') {
        if tail.is_empty() || tail.starts_with(['/', '\\']) {
            if let Some(home) = dirs::home_dir() {
                return home.join(tail.trim_start_matches(['/', '\\']));
            }
        }
    }
    PathBuf::from(out)
}

/// Credential path, defaulting to the vendor CLI's location when left blank.
fn credential_path(cfg: &AiAccountConfig, default: &str) -> PathBuf {
    if cfg.path_or_url.trim().is_empty() {
        expand_path(default)
    } else {
        expand_path(&cfg.path_or_url)
    }
}

/// Provider for a configured account, inferred from the source when left as `Custom`.
pub(crate) fn effective_provider(cfg: &AiAccountConfig) -> AiProviderKind {
    match (cfg.provider, cfg.source) {
        (AiProviderKind::Custom, AiSourceKind::ClaudeOAuth) => AiProviderKind::Claude,
        (AiProviderKind::Custom, AiSourceKind::CodexAuth) => AiProviderKind::ChatGpt,
        (provider, _) => provider,
    }
}

fn file_stamp(path: &Path) -> Option<(Option<SystemTime>, u64)> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok(), m.len()))
}

fn is_auth_error(err: &str) -> bool {
    err.contains("HTTP 401")
}

/// Atomically persist rotated OAuth tokens back to the vendor credentials file ONLY when its
/// on-disk `(mtime, size)` still matches `expected_stamp`, so we never clobber concurrent CLI writes.
fn write_back_if_unchanged(path: &Path, expected_stamp: Option<(Option<SystemTime>, u64)>, root: &Value) {
    if expected_stamp.is_none() || file_stamp(path) != expected_stamp {
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(root) else {
        return;
    };
    let tmp = path.with_extension("json.aether.tmp");
    if fs::write(&tmp, &bytes).is_ok() {
        // The CLI may be reading the file this moment: wait a little before writing in place.
        for _ in 0..5 {
            if file_stamp(path) != expected_stamp {
                break; // the CLI wrote its own newer tokens
            }
            if fs::rename(&tmp, path).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // The old refresh token is used up: without this the CLI would be signed out.
        if file_stamp(path) == expected_stamp {
            let _ = fs::write(path, &bytes);
        }
        let _ = fs::remove_file(&tmp);
    }
}

fn refresh_claude_token(
    path: &Path,
    stamp: Option<(Option<SystemTime>, u64)>,
    root: &Value,
    refresh_token: &str,
    post: HttpPost,
    now: DateTime<Utc>,
) -> Result<String, String> {
    let payload = json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_OAUTH_CLIENT_ID,
    })
    .to_string();
    let headers = [("Content-Type", "application/json")];
    let body = post(CLAUDE_TOKEN_URL, &headers, payload.as_bytes())
        .map_err(|_| "Access token expired; sign in again".to_string())?;
    let refreshed = parse::oauth_token_response(&parse::json_bytes(&body)?)?;
    let mut updated = root.clone();
    let target = if updated.get("claudeAiOauth").is_some_and(Value::is_object) {
        updated.get_mut("claudeAiOauth")
    } else {
        Some(&mut updated)
    };
    if let Some(obj) = target.and_then(Value::as_object_mut) {
        if obj.contains_key("accessToken") || !obj.contains_key("access_token") {
            obj.insert("accessToken".into(), Value::String(refreshed.access_token.clone()));
        } else {
            obj.insert("access_token".into(), Value::String(refreshed.access_token.clone()));
        }
        if let Some(ref rot) = refreshed.refresh_token {
            if obj.contains_key("refreshToken") || !obj.contains_key("refresh_token") {
                obj.insert("refreshToken".into(), Value::String(rot.clone()));
            } else {
                obj.insert("refresh_token".into(), Value::String(rot.clone()));
            }
        }
        if let Some(exp_secs) = refreshed.expires_in_secs {
            let exp_ms = (now + Duration::seconds(exp_secs)).timestamp_millis();
            obj.insert("expiresAt".into(), json!(exp_ms));
        }
    }
    write_back_if_unchanged(path, stamp, &updated);
    Ok(refreshed.access_token)
}

fn refresh_codex_token(
    path: &Path,
    stamp: Option<(Option<SystemTime>, u64)>,
    root: &Value,
    refresh_token: &str,
    post: HttpPost,
    now: DateTime<Utc>,
) -> Result<String, String> {
    let payload = json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CODEX_OAUTH_CLIENT_ID,
    })
    .to_string();
    let headers = [("Content-Type", "application/json")];
    let body = post(CODEX_TOKEN_URL, &headers, payload.as_bytes())
        .map_err(|_| "Access token expired; sign in again".to_string())?;
    let refreshed = parse::oauth_token_response(&parse::json_bytes(&body)?)?;
    let mut updated = root.clone();
    let target = if updated.get("tokens").is_some_and(Value::is_object) {
        updated.get_mut("tokens")
    } else {
        Some(&mut updated)
    };
    if let Some(obj) = target.and_then(Value::as_object_mut) {
        obj.insert("access_token".into(), Value::String(refreshed.access_token.clone()));
        if let Some(ref rot) = refreshed.refresh_token {
            obj.insert("refresh_token".into(), Value::String(rot.clone()));
        }
    }
    if let Some(root_obj) = updated.as_object_mut() {
        root_obj.insert("last_refresh".into(), Value::String(to_iso(now)));
    }
    write_back_if_unchanged(path, stamp, &updated);
    Ok(refreshed.access_token)
}

/// Fetch usage for any non-T3 source, transparently refreshing expired/401 OAuth tokens when a
/// `refresh_token` is present in the vendor CLI credentials file.
pub(crate) fn fetch(
    cfg: &AiAccountConfig,
    get: HttpGet,
    post: HttpPost,
    now: DateTime<Utc>,
) -> Result<AiAccountUsage, String> {
    match cfg.source {
        AiSourceKind::ClaudeOAuth => {
            let path = credential_path(cfg, "~/.claude/.credentials.json");
            let stamp = file_stamp(&path);
            let root = parse::json_bytes(&read_capped(&path)?)?;
            let creds = parse::claude_credentials(&root, now)?;
            let mut token = creds.token;
            let mut refreshed = false;
            if creds.expired {
                let ref_tok = creds
                    .refresh_token
                    .as_deref()
                    .ok_or_else(|| "Access token expired; sign in again".to_string())?;
                token = refresh_claude_token(&path, stamp, &root, ref_tok, post, now)?;
                refreshed = true;
            }
            let fetch_claude = |tok: &str| {
                let bearer = format!("Bearer {tok}");
                let headers = [
                    ("Authorization", bearer.as_str()),
                    ("anthropic-beta", "oauth-2025-04-20"),
                ];
                get(CLAUDE_USAGE_URL, &headers)
            };
            let body = match fetch_claude(&token) {
                Ok(b) => b,
                Err(e) if is_auth_error(&e) && !refreshed => {
                    if let Some(ref_tok) = creds.refresh_token.as_deref() {
                        token = refresh_claude_token(&path, stamp, &root, ref_tok, post, now)?;
                        fetch_claude(&token)?
                    } else {
                        return Err(e);
                    }
                }
                Err(e) => return Err(e),
            };
            let mut usage = parse::claude_usage(&parse::json_bytes(&body)?, now)?;
            usage.plan_label = creds.plan_label;
            Ok(usage)
        }
        AiSourceKind::CodexAuth => {
            let path = credential_path(cfg, "~/.codex/auth.json");
            let stamp = file_stamp(&path);
            let root = parse::json_bytes(&read_capped(&path)?)?;
            let creds = parse::codex_credentials(&root)?;
            let fetch_codex = |tok: &str| {
                let bearer = format!("Bearer {tok}");
                let mut headers = vec![("Authorization", bearer.as_str())];
                if let Some(id) = creds.account_id.as_deref() {
                    headers.push(("ChatGPT-Account-Id", id));
                }
                get(CODEX_USAGE_URL, &headers)
            };
            let body = match fetch_codex(&creds.token) {
                Ok(b) => b,
                Err(e) if is_auth_error(&e) => {
                    if let Some(ref_tok) = creds.refresh_token.as_deref() {
                        let new_tok = refresh_codex_token(&path, stamp, &root, ref_tok, post, now)?;
                        fetch_codex(&new_tok)?
                    } else {
                        return Err(e);
                    }
                }
                Err(e) => return Err(e),
            };
            parse::codex_usage(&parse::json_bytes(&body)?, now)
        }
        AiSourceKind::GeminiCli => Err("Gemini quotas are not supported".to_string()),
        AiSourceKind::CustomJson => {
            let target = cfg.path_or_url.trim();
            if target.is_empty() {
                return Err("No path or URL configured".to_string());
            }
            let body = if is_url(target) {
                get(target, &[])?
            } else {
                read_capped(&expand_path(target))?
            };
            parse::flexible_usage(&parse::json_bytes(&body)?, now)
        }
        AiSourceKind::T3Cache => Err("T3 caches are read locally".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_home_and_env() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(expand_path("~/x.json"), home.join("x.json"));
        assert_eq!(expand_path("~"), home.join(""));
        assert_eq!(expand_path("~other"), PathBuf::from("~other"));
        let profile = std::env::var("USERPROFILE").unwrap();
        assert_eq!(
            expand_path(r"%USERPROFILE%\a"),
            PathBuf::from(format!(r"{profile}\a"))
        );
        assert_eq!(
            expand_path("100%/%NOPE_AETHER%/x"),
            PathBuf::from("100%/%NOPE_AETHER%/x")
        );
    }

    #[test]
    fn remote_classification() {
        let cfg = |source, p: &str| AiAccountConfig {
            source,
            path_or_url: p.into(),
            ..Default::default()
        };
        assert!(is_remote(&cfg(AiSourceKind::ClaudeOAuth, "x")));
        assert!(is_remote(&cfg(AiSourceKind::CustomJson, "https://a/b")));
        assert!(!is_remote(&cfg(AiSourceKind::CustomJson, r"C:\a.json")));
        assert!(!is_remote(&cfg(AiSourceKind::GeminiCli, "https://a/b")));
        assert!(!is_remote(&cfg(AiSourceKind::T3Cache, "x")));
    }
}
