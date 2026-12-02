//! Raycast++ extensions: prefix modes, emoji picker, quicklinks, snippets, and Ctrl+K context actions.

use std::path::Path;

use aether_types::{Config, LauncherAction, LauncherCategory, LauncherItem};

use crate::calc;
use crate::fuzzy::score_match;
use crate::media;

/// Active input mode pill inferred from the launcher query prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryMode {
    All,
    Files,
    Commands,
    Clipboard,
    Emoji,
    Quicklinks,
    Snippets,
    Calc,
    /// `#`: Windows settings pages only.
    Settings,
}

impl QueryMode {
    /// Sentence-case chip shown next to the query (never ALL-CAPS).
    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Files => Some("Files"),
            Self::Commands => Some("Commands"),
            Self::Clipboard => Some("Clipboard"),
            Self::Emoji => Some("Emoji"),
            Self::Quicklinks => Some("Quicklinks"),
            Self::Snippets => Some("Snippets"),
            Self::Calc => Some("Calculator"),
            Self::Settings => Some("System settings"),
        }
    }

    /// Same as [`Self::label`]; kept for older hosts.
    pub const fn badge(self) -> Option<&'static str> {
        self.label()
    }
}

pub fn parse_mode(query: &str) -> QueryMode {
    let q = query.trim_start();
    if let Some(rest) = q.strip_prefix('>') {
        let rest = rest.trim_start();
        if rest == "clip" || rest.starts_with("clip ") {
            return QueryMode::Clipboard;
        }
        return QueryMode::Commands;
    }
    if q.starts_with("f ") || q.starts_with("F ") || (q.starts_with('/') && !q.starts_with("//")) {
        return QueryMode::Files;
    }
    if q.starts_with(':') {
        return QueryMode::Emoji;
    }
    if q.starts_with('@') {
        return QueryMode::Quicklinks;
    }
    if q.starts_with(';') {
        return QueryMode::Snippets;
    }
    if q.starts_with(crate::SETTINGS_PREFIX) {
        return QueryMode::Settings;
    }
    if q.starts_with('=') || (!q.is_empty() && calc::evaluate(q).is_some()) {
        return QueryMode::Calc;
    }
    QueryMode::All
}

/// Web answer mode for the input badge: `Currency` (tag `FX`) or `Translation` (tag `TR`).
///
/// Kept separate from [`QueryMode`] so hosts matching `QueryMode` exhaustively keep compiling;
/// render with [`LauncherCategory::tag`]. Honours the `launcher_web` toggles; calc wins over FX.
pub fn web_mode(query: &str, cfg: &Config) -> Option<LauncherCategory> {
    let q = query.trim();
    let web = &cfg.launcher_web;
    if web.fx_enabled && calc::evaluate(q).is_none() && crate::fx::parse_query(q).is_some() {
        return Some(LauncherCategory::Currency);
    }
    (web.translate_enabled && crate::translate::parse(q, &web.translate_default_target).is_some())
        .then_some(LauncherCategory::Translation)
}

struct EmojiDef {
    glyph: &'static str,
    name: &'static str,
    keywords: &'static str,
}

const EMOJIS: &[EmojiDef] = &[
    EmojiDef { glyph: "🚀", name: "Rocket", keywords: "rocket launch ship fast" },
    EmojiDef { glyph: "🔥", name: "Fire", keywords: "fire hot lit flame" },
    EmojiDef { glyph: "✅", name: "Check", keywords: "check ok yes done verify" },
    EmojiDef { glyph: "❌", name: "Cross", keywords: "no cancel error fail x" },
    EmojiDef { glyph: "⚠️", name: "Warning", keywords: "warn alert caution" },
    EmojiDef { glyph: "⚡", name: "Zap", keywords: "bolt lightning fast power" },
    EmojiDef { glyph: "✨", name: "Sparkles", keywords: "sparkle magic clean polish" },
    EmojiDef { glyph: "❤️", name: "Heart", keywords: "heart love red" },
    EmojiDef { glyph: "👍", name: "Thumbs Up", keywords: "thumbs up yes ok good" },
    EmojiDef { glyph: "👎", name: "Thumbs Down", keywords: "thumbs down bad" },
    EmojiDef { glyph: "🎉", name: "Party", keywords: "party celebrate congrats" },
    EmojiDef { glyph: "👀", name: "Eyes", keywords: "eyes look watch see" },
    EmojiDef { glyph: "🧠", name: "Brain", keywords: "brain think smart ai" },
    EmojiDef { glyph: "🤖", name: "Robot", keywords: "robot bot ai agent" },
    EmojiDef { glyph: "⭐", name: "Star", keywords: "star favorite gold" },
    EmojiDef { glyph: "💎", name: "Gem", keywords: "gem diamond luxury" },
    EmojiDef { glyph: "🕰️", name: "Chronometer", keywords: "clock watch time tourbillon" },
    EmojiDef { glyph: "🎯", name: "Target", keywords: "target bullseye focus aim" },
    EmojiDef { glyph: "🔒", name: "Lock", keywords: "lock security private" },
    EmojiDef { glyph: "🔑", name: "Key", keywords: "key password auth" },
    EmojiDef { glyph: "📁", name: "Folder", keywords: "folder dir file" },
    EmojiDef { glyph: "📸", name: "Camera", keywords: "camera screenshot capture photo" },
    EmojiDef { glyph: "🎧", name: "Headphones", keywords: "headphones audio music" },
    EmojiDef { glyph: "🔊", name: "Speaker", keywords: "volume sound audio" },
    EmojiDef { glyph: "🎮", name: "Gamepad", keywords: "game play controller" },
    EmojiDef { glyph: "📅", name: "Calendar", keywords: "calendar schedule date" },
    EmojiDef { glyph: "📌", name: "Pin", keywords: "pin note stick" },
    EmojiDef { glyph: "🔍", name: "Lens", keywords: "search lens magnifier find" },
    EmojiDef { glyph: "🎨", name: "Palette", keywords: "color design art theme" },
    EmojiDef { glyph: "🛠️", name: "Tools", keywords: "tools wrench config settings" },
    EmojiDef { glyph: "💻", name: "Laptop", keywords: "pc computer terminal code" },
    EmojiDef { glyph: "🌐", name: "Globe", keywords: "web internet vpn net" },
    EmojiDef { glyph: "☕", name: "Coffee", keywords: "coffee break focus" },
    EmojiDef { glyph: "😂", name: "Joy", keywords: "laugh lol haha tear" },
    EmojiDef { glyph: "😅", name: "Sweat Smile", keywords: "phew awkward smile" },
    EmojiDef { glyph: "🤔", name: "Thinking", keywords: "hmm think question" },
    EmojiDef { glyph: "😭", name: "Cry", keywords: "sad sob cry" },
    EmojiDef { glyph: "😎", name: "Cool", keywords: "sunglasses cool win" },
    EmojiDef { glyph: "🤝", name: "Handshake", keywords: "deal agree team" },
    EmojiDef { glyph: "🙏", name: "Thanks", keywords: "please pray thanks" },
    EmojiDef { glyph: "→", name: "Arrow Right", keywords: "arrow right next" },
    EmojiDef { glyph: "←", name: "Arrow Left", keywords: "arrow left back" },
    EmojiDef { glyph: "↑", name: "Arrow Up", keywords: "arrow up" },
    EmojiDef { glyph: "↓", name: "Arrow Down", keywords: "arrow down" },
    EmojiDef { glyph: "•", name: "Bullet", keywords: "bullet dot point" },
    EmojiDef { glyph: "·", name: "Middle Dot", keywords: "middledot separator" },
    EmojiDef { glyph: "—", name: "Em Dash", keywords: "emdash dash" },
    EmojiDef { glyph: "€", name: "Euro", keywords: "euro currency money" },
    EmojiDef { glyph: "£", name: "Pound", keywords: "pound gbp currency" },
    EmojiDef { glyph: "zł", name: "Zloty", keywords: "pln zloty polish currency" },
    EmojiDef { glyph: "¯\\_(ツ)_/¯", name: "Shrug", keywords: "shrug idk kaomoji" },
    EmojiDef { glyph: "(╯°□°)╯︵ ┻━┻", name: "Table Flip", keywords: "flip rage table kaomoji" },
    EmojiDef { glyph: "ą ć ę ł ń ó ś ź ż", name: "Polish Set", keywords: "polish diacritics pl letters" },
];

pub fn emoji_items(filter: &str) -> Vec<LauncherItem> {
    let filter = filter.trim().to_lowercase();
    let mut items: Vec<_> = EMOJIS
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let score = if filter.is_empty() {
                1000 - i as i32
            } else {
                let hay = format!("{} {}", e.name, e.keywords);
                score_match(&filter, &hay)?
            };
            Some(LauncherItem {
                title: format!("{}  {}", e.glyph, e.name),
                subtitle: "Enter to copy symbol".into(),
                category: LauncherCategory::Emoji,
                score,
                action: LauncherAction::CopyText(e.glyph.to_string()),
            })
        })
        .collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.score));
    items
}

pub fn quicklink_items(filter: &str, cfg: &Config) -> Vec<LauncherItem> {
    let raw = filter.trim();
    let (kw_part, search_arg) = match raw.split_once(char::is_whitespace) {
        Some((k, a)) => (k.trim(), a.trim()),
        None => (raw, ""),
    };
    let mut items: Vec<_> = cfg
        .quicklinks
        .iter()
        .enumerate()
        .filter_map(|(i, ql)| {
            let (score, arg) = if kw_part.is_empty() {
                (1000 - i as i32, "")
            } else if ql.keyword.eq_ignore_ascii_case(kw_part) {
                (2000, search_arg)
            } else {
                let hay = format!("{} {}", ql.keyword, ql.name);
                (score_match(kw_part, &hay)?, search_arg)
            };
            let url = format_quicklink(&ql.url_template, arg);
            Some(LauncherItem {
                title: if arg.is_empty() {
                    format!("@{}  {}", ql.keyword, ql.name)
                } else {
                    format!("{}  \"{}\"", ql.name, arg)
                },
                subtitle: url.clone(),
                category: LauncherCategory::Quicklink,
                score,
                action: LauncherAction::OpenUrl(url),
            })
        })
        .collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.score));
    items
}

pub fn format_quicklink(template: &str, query: &str) -> String {
    if query.is_empty() && template.contains("{query}") {
        if let Some(base) = template.split('?').next() {
            return base.to_string();
        }
    }
    let encoded = percent_encode(query);
    template.replace("{query}", &encoded)
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            b' ' => out.push('+'),
            other => {
                use std::fmt::Write;
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

pub fn snippet_items(filter: &str, cfg: &Config) -> Vec<LauncherItem> {
    let filter = filter.trim();
    let now = chrono::Local::now();
    let builtins = [
        ("date", "Today's Date (YYYY-MM-DD)", now.format("%Y-%m-%d").to_string()),
        ("now", "Local Date & Time", now.format("%Y-%m-%d %H:%M").to_string()),
        ("iso", "ISO-8601 UTC Timestamp", chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
    ];
    let mut items = Vec::new();
    for (idx, (kw, name, val)) in builtins.into_iter().enumerate() {
        let score = if filter.is_empty() {
            900 - idx as i32
        } else {
            let Some(s) = score_match(filter, &format!("{kw} {name}")) else { continue };
            s
        };
        items.push(LauncherItem {
            title: format!(";{kw}  {name}"),
            subtitle: val.clone(),
            category: LauncherCategory::Snippet,
            score,
            action: LauncherAction::CopyText(val),
        });
    }
    for (idx, snip) in cfg.snippets.iter().enumerate() {
        let score = if filter.is_empty() {
            1000 - idx as i32
        } else {
            let Some(s) = score_match(filter, &format!("{} {}", snip.keyword, snip.name)) else { continue };
            s + 200
        };
        items.push(LauncherItem {
            title: format!(";{}  {}", snip.keyword, snip.name),
            subtitle: snip.text.lines().next().unwrap_or("").chars().take(72).collect(),
            category: LauncherCategory::Snippet,
            score,
            action: LauncherAction::CopyText(snip.text.clone()),
        });
    }
    items.sort_by_key(|i| std::cmp::Reverse(i.score));
    items
}

/// Builds the context action menu shown on `Ctrl+K` or right-click for `item`.
pub fn actions_for(item: &LauncherItem, cfg: &Config) -> Vec<(String, LauncherAction)> {
    let mut out = vec![("Open".into(), item.action.clone())];
    match &item.action {
        LauncherAction::LaunchApp { path, .. } => {
            out.push(("Run as administrator".into(), LauncherAction::LaunchAppAdmin { path: path.clone() }));
            out.push(("Open file location".into(), LauncherAction::RevealPath(path.clone())));
            out.push(("Copy path".into(), LauncherAction::CopyText(path.clone())));
        }
        LauncherAction::OpenPath(path) => {
            out.push(("Open file location".into(), LauncherAction::RevealPath(path.clone())));
            let dir = Path::new(path).parent().map_or_else(|| path.clone(), |p| p.to_string_lossy().into_owned());
            out.push((
                format!("Open {} here", cfg.preferred_terminal),
                LauncherAction::OpenTerminal { terminal: None, cwd: Some(dir.clone()), admin: false },
            ));
            out.push((
                format!("Open {} as administrator", cfg.preferred_terminal),
                LauncherAction::OpenTerminal { terminal: None, cwd: Some(dir), admin: true },
            ));
            out.push(("Copy full path".into(), LauncherAction::CopyText(path.clone())));
        }
        LauncherAction::OpenFileManager { path, .. } => {
            out.push((
                "Open in File Explorer".into(),
                LauncherAction::OpenFileManager { manager: Some("explorer.exe".into()), path: path.clone() },
            ));
            out.push((
                format!("Open {} here", cfg.preferred_terminal),
                LauncherAction::OpenTerminal { terminal: None, cwd: Some(path.clone()), admin: false },
            ));
            out.push((
                format!("Open {} as administrator", cfg.preferred_terminal),
                LauncherAction::OpenTerminal { terminal: None, cwd: Some(path.clone()), admin: true },
            ));
            out.push(("Copy folder path".into(), LauncherAction::CopyText(path.clone())));
        }
        LauncherAction::OpenUrl(url) => {
            out.push(("Copy link".into(), LauncherAction::CopyText(url.clone())));
        }
        LauncherAction::OpenTerminal { terminal, cwd, admin } => {
            out.push((
                if *admin { "Open standard terminal" } else { "Open terminal as administrator" }.into(),
                LauncherAction::OpenTerminal { terminal: terminal.clone(), cwd: cwd.clone(), admin: !*admin },
            ));
        }
        LauncherAction::CopyText(text) => {
            out.push(("Search the web for this text".into(), LauncherAction::OpenUrl(format_quicklink("https://www.google.com/search?q={query}", text))));
        }
        LauncherAction::OpenSystemSetting(uri) => {
            out.push(("Copy settings link".into(), LauncherAction::CopyText(uri.clone())));
        }
        LauncherAction::CopyMediaFile(path) => {
            out.push(("Open".into(), LauncherAction::OpenPath(path.clone())));
            out.push(("Open file location".into(), LauncherAction::RevealPath(path.clone())));
            out.extend(media::convert_formats(path).map(|f| {
                let action = LauncherAction::ConvertMedia { path: path.clone(), format: f.into() };
                (format!("Convert to {}", f.to_uppercase()), action)
            }));
            out.push(("Copy full path".into(), LauncherAction::CopyText(path.clone())));
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_prefix_modes() {
        assert_eq!(parse_mode("hello"), QueryMode::All);
        assert_eq!(parse_mode("f report"), QueryMode::Files);
        assert_eq!(parse_mode("/report"), QueryMode::Files);
        assert_eq!(parse_mode("//server/share"), QueryMode::All);
        assert_eq!(parse_mode("> metrics"), QueryMode::Commands);
        assert_eq!(parse_mode("> clip abc"), QueryMode::Clipboard);
        assert_eq!(parse_mode(":fire"), QueryMode::Emoji);
        assert_eq!(parse_mode("@g rust"), QueryMode::Quicklinks);
        assert_eq!(parse_mode(";date"), QueryMode::Snippets);
        assert_eq!(parse_mode("2+2"), QueryMode::Calc);
        assert_eq!(parse_mode("#display"), QueryMode::Settings);
        for mode in [QueryMode::Files, QueryMode::Commands, QueryMode::Clipboard, QueryMode::Settings] {
            let label = mode.label().unwrap();
            assert!(label.chars().skip(1).all(|c| !c.is_uppercase()), "{label}");
        }
    }

    #[test]
    fn web_mode_tags_fx_and_translation() {
        let mut cfg = Config::default();
        assert_eq!(web_mode("100 usd to eur", &cfg).map(LauncherCategory::tag), Some("FX"));
        assert_eq!(web_mode("tr hello to ja", &cfg).map(LauncherCategory::tag), Some("TR"));
        assert_eq!(web_mode("5 in to cm", &cfg), None);
        assert_eq!(web_mode("steam", &cfg), None);
        cfg.launcher_web.fx_enabled = false;
        assert_eq!(web_mode("100 usd to eur", &cfg), None);
    }

    #[test]
    fn quicklinks_encode_queries_cleanly() {
        let cfg = Config::default();
        let items = quicklink_items("g hello world!", &cfg);
        assert_eq!(items[0].category, LauncherCategory::Quicklink);
        assert_eq!(items[0].action, LauncherAction::OpenUrl("https://www.google.com/search?q=hello+world%21".into()));
    }

    #[test]
    fn emoji_and_snippets_return_copy_actions() {
        let e = emoji_items("rocket");
        assert_eq!(e[0].action, LauncherAction::CopyText("🚀".into()));
        let s = snippet_items("date", &Config::default());
        assert_eq!(s[0].category, LauncherCategory::Snippet);
        assert!(matches!(s[0].action, LauncherAction::CopyText(_)));
    }

    #[test]
    fn context_actions_include_admin_and_terminal() {
        let item = LauncherItem {
            title: "report.txt".into(),
            subtitle: r"C:\Work".into(),
            category: LauncherCategory::File,
            score: 100,
            action: LauncherAction::OpenPath(r"C:\Work\report.txt".into()),
        };
        let actions = actions_for(&item, &Config::default());
        assert!(actions.iter().any(|(_, a)| matches!(a, LauncherAction::RevealPath(_))));
        assert!(actions.iter().any(|(_, a)| matches!(a, LauncherAction::OpenTerminal { admin: true, .. })));
        assert!(actions.iter().any(|(_, a)| matches!(a, LauncherAction::CopyText(_))));
    }
}
