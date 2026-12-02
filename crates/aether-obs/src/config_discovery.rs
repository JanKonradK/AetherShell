//! Reads OBS Studio's on-disk configuration; works while OBS is closed.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Relevant part of obs-websocket's `config.json`. Deliberately not `Debug`: holds the password.
#[derive(Clone, Deserialize)]
#[serde(default)]
pub(crate) struct WsConfig {
    pub server_enabled: bool,
    pub server_port: u16,
    pub auth_required: bool,
    pub server_password: String,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            server_enabled: false,
            server_port: 4455,
            auth_required: true,
            server_password: String::new(),
        }
    }
}

impl WsConfig {
    pub fn password(&self) -> Option<&str> {
        (self.auth_required && !self.server_password.is_empty())
            .then_some(self.server_password.as_str())
    }
}

fn obs_root() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("obs-studio"))
}

fn read_text(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    Some(text.trim_start_matches('\u{feff}').to_string())
}

pub(crate) fn read_ws_config() -> Option<WsConfig> {
    read_ws_config_from(&obs_root()?)
}

fn read_ws_config_from(root: &Path) -> Option<WsConfig> {
    let path = root
        .join("plugin_config")
        .join("obs-websocket")
        .join("config.json");
    serde_json::from_str(&read_text(&path)?).ok()
}

/// OBS profile names found on disk.
pub fn discover_profiles() -> Vec<String> {
    obs_root().map_or_else(Vec::new, |r| profiles_in(&r))
}

/// OBS scene collection names found on disk.
pub fn discover_scene_collections() -> Vec<String> {
    obs_root().map_or_else(Vec::new, |r| collections_in(&r))
}

/// Profile OBS last used, from `user.ini` (OBS 31+) or `global.ini`.
pub(crate) fn last_used_profile() -> Option<String> {
    let root = obs_root()?;
    ["user.ini", "global.ini"]
        .iter()
        .find_map(|f| ini_value(&read_text(&root.join(f))?, "Basic", "Profile"))
}

const DEFAULT_REPLAY_PREFIX: &str = "Replay";

/// Where OBS writes recordings and how it names replay-buffer files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObsOutputDirs {
    pub recordings: Option<PathBuf>,
    /// Replay-buffer filename prefix (OBS default `Replay`).
    pub replay_prefix: String,
}

impl Default for ObsOutputDirs {
    fn default() -> Self {
        Self {
            recordings: None,
            replay_prefix: DEFAULT_REPLAY_PREFIX.to_string(),
        }
    }
}

/// Output folder and replay prefix of the active OBS profile (read from its `basic.ini`).
pub fn discover_output_dirs() -> ObsOutputDirs {
    obs_root()
        .and_then(|root| {
            let dir = active_profile_dir(&root, last_used_profile().as_deref())?;
            read_text(&dir.join("basic.ini"))
        })
        .map_or_else(ObsOutputDirs::default, |t| parse_basic_ini(&t))
}

/// Profile folder whose `basic.ini` name (or folder name) matches `name`; else the only profile.
fn active_profile_dir(root: &Path, name: Option<&str>) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = entries(&root.join("basic").join("profiles"))
        .filter(|p| p.is_dir())
        .collect();
    if let Some(name) = name {
        let found = dirs.iter().find(|p| {
            read_text(&p.join("basic.ini"))
                .and_then(|t| ini_value(&t, "General", "Name"))
                .or_else(|| lossy(p.file_name()))
                .is_some_and(|n| n == name)
        });
        if let Some(found) = found {
            return Some(found.clone());
        }
    }
    match dirs.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// Parse a profile `basic.ini`. `[Output] Mode` selects `[AdvOut]` (`RecFilePath`,
/// `RecRBPrefix`) or `[SimpleOutput]` (`FilePath`, `RecRBPrefix`) first; the other section is
/// the fallback when the preferred one has no value. OBS defaults to Simple mode.
pub fn parse_basic_ini(ini: &str) -> ObsOutputDirs {
    let advanced =
        ini_value(ini, "Output", "Mode").is_some_and(|m| m.eq_ignore_ascii_case("Advanced"));
    let pick = |adv_key: &str, simple_key: &str| {
        let adv = ini_value(ini, "AdvOut", adv_key);
        let simple = ini_value(ini, "SimpleOutput", simple_key);
        if advanced {
            adv.or(simple)
        } else {
            simple.or(adv)
        }
    };
    ObsOutputDirs {
        recordings: pick("RecFilePath", "FilePath").map(|p| PathBuf::from(p.replace('/', "\\"))),
        replay_prefix: pick("RecRBPrefix", "RecRBPrefix")
            .unwrap_or_else(|| DEFAULT_REPLAY_PREFIX.to_string()),
    }
}

fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

fn lossy(name: Option<&std::ffi::OsStr>) -> Option<String> {
    name.map(|n| n.to_string_lossy().into_owned())
}

/// OBS addresses profiles by the name in `basic.ini`; the folder name is a sanitized fallback.
fn profiles_in(root: &Path) -> Vec<String> {
    let names = entries(&root.join("basic").join("profiles"))
        .filter(|p| p.is_dir())
        .filter_map(|p| {
            read_text(&p.join("basic.ini"))
                .and_then(|t| ini_value(&t, "General", "Name"))
                .or_else(|| lossy(p.file_name()))
        })
        .collect();
    sorted(names)
}

fn collections_in(root: &Path) -> Vec<String> {
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }
    let names = entries(&root.join("basic").join("scenes"))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        })
        .filter_map(|p| {
            read_text(&p)
                .and_then(|t| serde_json::from_str::<Named>(&t).ok())
                .map(|n| n.name)
                .filter(|n| !n.is_empty())
                .or_else(|| lossy(p.file_stem()))
        })
        .collect();
    sorted(names)
}

fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut in_section = false;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = name.eq_ignore_ascii_case(section);
        } else if in_section {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) && !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_from_disk() {
        let root =
            std::env::temp_dir().join(format!("aether-obs-discovery-{}", std::process::id()));
        let prof = root.join("basic").join("profiles");
        let scenes = root.join("basic").join("scenes");
        let ws = root.join("plugin_config").join("obs-websocket");
        for d in [&prof.join("My_Prof"), &prof.join("Bare"), &scenes, &ws] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(
            prof.join("My_Prof").join("basic.ini"),
            "\u{feff}[General]\r\nName=My Prof\r\n",
        )
        .unwrap();
        fs::write(scenes.join("A_B.json"), r#"{"name":"A B","sources":[]}"#).unwrap();
        fs::write(scenes.join("Broken.json"), "{").unwrap();
        fs::write(scenes.join("A_B.json.bak"), "{}").unwrap();
        fs::write(
            ws.join("config.json"),
            r#"{"server_enabled":true,"server_port":4460,"auth_required":true,"server_password":"pw","alerts_enabled":false}"#,
        )
        .unwrap();

        let profiles = profiles_in(&root);
        let collections = collections_in(&root);
        let cfg = read_ws_config_from(&root);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(profiles, ["Bare", "My Prof"]);
        assert_eq!(collections, ["A B", "Broken"]);
        let cfg = cfg.unwrap();
        assert!(cfg.server_enabled);
        assert_eq!((cfg.server_port, cfg.password()), (4460, Some("pw")));
        assert!(profiles_in(&root).is_empty());
    }

    #[test]
    fn basic_ini_advanced_and_simple() {
        let adv = "\u{feff}[General]\r\nName=P\r\n[Output]\r\nMode=Advanced\r\n\
                   [SimpleOutput]\r\nFilePath=C:/Simple\r\n\
                   [AdvOut]\r\nRecFilePath=D:/Clips/OBS\r\nRecRBPrefix=Clip\r\n";
        let d = parse_basic_ini(adv.trim_start_matches('\u{feff}'));
        assert_eq!(d.recordings, Some(PathBuf::from(r"D:\Clips\OBS")));
        assert_eq!(d.replay_prefix, "Clip");

        let simple = "[SimpleOutput]\nFilePath=C:/Users/me/Videos\nRecRBPrefix=\n\
                      [AdvOut]\nRecFilePath=D:/x\n";
        let d = parse_basic_ini(simple);
        assert_eq!(d.recordings, Some(PathBuf::from(r"C:\Users\me\Videos")));
        assert_eq!(d.replay_prefix, "Replay");

        let adv_only = "[Output]\nMode=Simple\n[AdvOut]\nRecFilePath=E:/Rec\n";
        assert_eq!(
            parse_basic_ini(adv_only).recordings,
            Some(PathBuf::from(r"E:\Rec"))
        );
        assert_eq!(parse_basic_ini(""), ObsOutputDirs::default());
    }

    #[test]
    fn active_profile_dir_matches_name() {
        let root = std::env::temp_dir().join(format!("aether-obs-active-{}", std::process::id()));
        let prof = root.join("basic").join("profiles");
        fs::create_dir_all(prof.join("A")).unwrap();
        fs::create_dir_all(prof.join("B_C")).unwrap();
        fs::write(prof.join("B_C").join("basic.ini"), "[General]\nName=B C\n").unwrap();
        let hit = active_profile_dir(&root, Some("B C"));
        let miss = active_profile_dir(&root, Some("Z"));
        let _ = fs::remove_dir_all(&root);
        assert_eq!(hit, Some(prof.join("B_C")));
        assert_eq!(miss, None);
    }

    #[test]
    fn ini_respects_sections() {
        let t = "[Other]\nProfile=x\n[Basic]\nProfile = Game\n";
        assert_eq!(ini_value(t, "Basic", "Profile").as_deref(), Some("Game"));
        assert_eq!(ini_value(t, "Basic", "Missing"), None);
    }
}
