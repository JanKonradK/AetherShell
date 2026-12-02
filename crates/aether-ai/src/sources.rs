//! Fetching of explicitly configured accounts.

use crate::http::HttpGet;
use crate::parse;
use aether_types::{AiAccountConfig, AiAccountUsage, AiProviderKind, AiSourceKind};
use chrono::{DateTime, Utc};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub(crate) const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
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

/// Fetch usage for any non-T3 source.
pub(crate) fn fetch(
    cfg: &AiAccountConfig,
    get: HttpGet,
    now: DateTime<Utc>,
) -> Result<AiAccountUsage, String> {
    match cfg.source {
        AiSourceKind::ClaudeOAuth => {
            let path = credential_path(cfg, "~/.claude/.credentials.json");
            let creds = parse::claude_credentials(&parse::json_bytes(&read_capped(&path)?)?, now)?;
            let bearer = format!("Bearer {}", creds.token);
            let headers = [
                ("Authorization", bearer.as_str()),
                ("anthropic-beta", "oauth-2025-04-20"),
            ];
            let body = get(CLAUDE_USAGE_URL, &headers)?;
            let mut usage = parse::claude_usage(&parse::json_bytes(&body)?)?;
            usage.plan_label = creds.plan_label;
            Ok(usage)
        }
        AiSourceKind::CodexAuth => {
            let path = credential_path(cfg, "~/.codex/auth.json");
            let creds = parse::codex_credentials(&parse::json_bytes(&read_capped(&path)?)?)?;
            let bearer = format!("Bearer {}", creds.token);
            let mut headers = vec![("Authorization", bearer.as_str())];
            if let Some(id) = creds.account_id.as_deref() {
                headers.push(("ChatGPT-Account-Id", id));
            }
            let body = get(CODEX_USAGE_URL, &headers)?;
            parse::codex_usage(&parse::json_bytes(&body)?)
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
            parse::flexible_usage(&parse::json_bytes(&body)?)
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
