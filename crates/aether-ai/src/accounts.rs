//! `ai_accounts.toml` location, template and loading.

use aether_types::{AiAccountConfig, Config};
use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

const TEMPLATE: &str = r##"# AetherShell AI accounts
#
# T3 Code accounts are discovered automatically; list anything else here.
# Tokens are never stored in this file: entries point at the credential file
# that the vendor's own CLI maintains. Remote usage is fetched at most once per
# 5 minutes per account.
#
# provider:    claude | chat_gpt | open_code | custom
# source:      t3_cache | claude_o_auth | codex_auth | custom_json
# path_or_url: file path (~ and %VARS% are expanded; use single quotes for
#              backslashes) or, for custom_json, an https:// URL
#
# A t3_cache entry with "enabled = false" hides that discovered account.
#
# Remove the leading "# " from a block to activate it.

# --- Claude Code login ---
# [[accounts]]
# label = "Claude Personal"
# provider = "claude"
# source = "claude_o_auth"
# path_or_url = '~\.claude\.credentials.json'
# enabled = true

# --- Codex / ChatGPT login ---
# [[accounts]]
# label = "ChatGPT"
# provider = "chat_gpt"
# source = "codex_auth"
# path_or_url = '~\.codex\auth.json'
# enabled = true

# --- Any JSON endpoint: { "used_percent": 12.5, "resets_at": "..." } ---
# [[accounts]]
# label = "My Service"
# provider = "custom"
# source = "custom_json"
# path_or_url = "https://example.com/usage.json"
# enabled = true

# --- A specific T3 Code cache file ---
# [[accounts]]
# label = "Claude Work"
# provider = "claude"
# source = "t3_cache"
# path_or_url = '%USERPROFILE%\.t3\caches\claudeAgent.json'
# enabled = true
"##;

#[derive(Default, Deserialize)]
#[serde(default)]
struct AccountsFile {
    accounts: Vec<AiAccountConfig>,
}

/// The user listed at least one enabled account, in the config or in `ai_accounts.toml`. Only then is
/// anything polled unasked.
pub fn has_accounts(cfg: &Config) -> bool {
    has_accounts_at(cfg, &accounts_file_path())
}

fn has_accounts_at(cfg: &Config, file: &Path) -> bool {
    let on = |list: &[AiAccountConfig]| list.iter().any(|a| a.enabled);
    on(&cfg.ai_accounts) || load_accounts(file).is_ok_and(|a| on(&a))
}

/// Path of the optional extra accounts file.
pub fn accounts_file_path() -> PathBuf {
    Config::app_dir().join("ai_accounts.toml")
}

/// Create a commented template when the accounts file is missing; never overwrites.
pub fn ensure_accounts_template() -> Result<PathBuf, String> {
    let path = accounts_file_path();
    ensure_template_at(&path)?;
    Ok(path)
}

fn ensure_template_at(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create config dir: {e}"))?;
    }
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => f
            .write_all(TEMPLATE.as_bytes())
            .map_err(|e| format!("write ai_accounts.toml: {e}")),
        Err(_) if path.is_file() => Ok(()),
        Err(e) => Err(format!("create ai_accounts.toml: {e}")),
    }
}

/// Load extra accounts; a missing file is empty. TOML errors are not echoed because they
/// quote file content.
pub(crate) fn load_accounts(path: &Path) -> Result<Vec<AiAccountConfig>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("Cannot read ai_accounts.toml".to_string()),
    };
    toml::from_str::<AccountsFile>(raw.trim_start_matches('\u{feff}'))
        .map(|f| f.accounts)
        .map_err(|_| "ai_accounts.toml is not valid".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use aether_types::AiSourceKind;

    #[test]
    fn template_is_valid_commented_and_uncommented() {
        assert!(toml::from_str::<AccountsFile>(TEMPLATE).unwrap().accounts.is_empty());
        let lower = TEMPLATE.to_lowercase();
        assert!(!lower.contains("gemini") && !lower.contains("antigravity"));
        let start = TEMPLATE.find("# --- Claude").unwrap();
        let active: String = TEMPLATE[start..]
            .lines()
            .filter_map(|l| l.strip_prefix("# "))
            .filter(|l| l.starts_with("[[") || l.contains(" = "))
            .map(|l| format!("{l}\n"))
            .collect();
        let sources: Vec<_> = toml::from_str::<AccountsFile>(&active)
            .unwrap()
            .accounts
            .into_iter()
            .map(|a| a.source)
            .collect();
        assert_eq!(
            sources,
            [
                AiSourceKind::ClaudeOAuth,
                AiSourceKind::CodexAuth,
                AiSourceKind::CustomJson,
                AiSourceKind::T3Cache
            ]
        );
    }

    #[test]
    fn template_never_overwrites() {
        let dir = TempDir::new();
        let path = dir.path().join("sub").join("ai_accounts.toml");
        ensure_template_at(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), TEMPLATE);
        fs::write(&path, "# mine").unwrap();
        ensure_template_at(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "# mine");
    }

    #[test]
    fn load_missing_and_invalid() {
        let dir = TempDir::new();
        assert!(load_accounts(&dir.path().join("none.toml")).unwrap().is_empty());
        assert!(!has_accounts_at(&Config::default(), &dir.path().join("none.toml")));
        let one = |on: bool| format!("[[accounts]]\nlabel = \"A\"\nprovider = \"claude\"\nsource = \"claude_o_auth\"\nenabled = {on}\n");
        for on in [true, false] {
            let file = dir.path().join(format!("{on}.toml"));
            std::fs::write(&file, one(on)).unwrap();
            assert_eq!(load_accounts(&file).unwrap().len(), 1);
            assert_eq!(has_accounts_at(&Config::default(), &file), on);
        }
        let bad = dir.write("bad.toml", "token = SECRET");
        assert!(!load_accounts(&bad).unwrap_err().contains("SECRET"));
    }

    #[test]
    fn path_is_under_app_dir() {
        assert_eq!(accounts_file_path(), Config::app_dir().join("ai_accounts.toml"));
    }
}
