//! Explicit-prefix translation: query grammar, Google Translate `gtx` URL + response parser,
//! pending/done items, answer card and a small LRU. Fetching happens in the host (debounced).

use std::collections::{HashMap, VecDeque};

use aether_types::{AnswerKind, LauncherAction, LauncherAnswer, LauncherCategory, LauncherItem};
use serde_json::Value;

/// Longest text sent for translation (chars).
pub const MAX_TEXT_CHARS: usize = 500;
/// Shortest text worth translating (chars).
pub const MIN_TEXT_CHARS: usize = 2;
/// Host-side debounce before fetching.
pub const DEBOUNCE_MS: u64 = 220;
/// Entries kept by [`TranslateLru`].
pub const LRU_CAP: usize = 64;

/// `(code, native label, accepted aliases)`.
const LANGS: [(&str, &str, &[&str]); 29] = [
    ("en", "English", &["en", "eng", "english"]),
    ("ja", "日本語", &["ja", "jp", "jpn", "japanese"]),
    ("es", "Español", &["es", "spa", "spanish"]),
    ("de", "Deutsch", &["de", "ger", "german"]),
    ("fr", "Français", &["fr", "fre", "french"]),
    ("pl", "Polski", &["pl", "pol", "polish"]),
    ("ko", "한국어", &["ko", "kr", "kor", "korean"]),
    ("zh-CN", "中文(简体)", &["zh", "zh-cn", "cn", "chinese", "zh-hans"]),
    ("zh-TW", "中文(繁體)", &["zh-tw", "tw", "zh-hant"]),
    ("ru", "Русский", &["ru", "rus", "russian"]),
    ("uk", "Українська", &["uk", "ua", "ukr", "ukrainian"]),
    ("it", "Italiano", &["it", "ita", "italian"]),
    ("pt", "Português", &["pt", "por", "portuguese"]),
    ("nl", "Nederlands", &["nl", "dutch"]),
    ("sv", "Svenska", &["sv", "swedish"]),
    ("tr", "Türkçe", &["tr", "turkish"]),
    ("cs", "Čeština", &["cs", "cz", "czech"]),
    ("ar", "العربية", &["ar", "arabic"]),
    ("hi", "हिन्दी", &["hi", "hindi"]),
    ("th", "ไทย", &["th", "thai"]),
    ("vi", "Tiếng Việt", &["vi", "vietnamese"]),
    ("id", "Bahasa Indonesia", &["id", "indonesian"]),
    ("el", "Ελληνικά", &["el", "greek"]),
    ("he", "עברית", &["he", "iw", "hebrew"]),
    ("fi", "Suomi", &["fi", "finnish"]),
    ("da", "Dansk", &["da", "danish"]),
    ("no", "Norsk", &["no", "nb", "norwegian"]),
    ("hu", "Magyar", &["hu", "hungarian"]),
    ("ro", "Română", &["ro", "romanian"]),
];

/// Canonical target code for a code or language name (`jp` → `ja`, `chinese` → `zh-CN`).
pub fn lang_code(word: &str) -> Option<&'static str> {
    let w = word.trim().to_lowercase();
    LANGS.iter().find(|(_, _, aliases)| aliases.contains(&w.as_str())).map(|(code, _, _)| *code)
}

/// Native label for a code (`ja` → `日本語`); unknown codes are returned as-is.
pub fn lang_label(code: &str) -> String {
    LANGS
        .iter()
        .find(|(c, _, _)| c.eq_ignore_ascii_case(code))
        .map_or_else(|| code.to_string(), |(_, label, _)| label.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TranslateRequest {
    pub text: String,
    /// Source language (`auto`).
    pub sl: String,
    pub tl: &'static str,
}

/// `tr <text> [to <lang>]`, `tr:<lang> <text>`, `translate <text> [to <lang>]`.
/// The text needs >= 2 chars and is capped at 500.
pub fn parse(query: &str, default_tl: &str) -> Option<TranslateRequest> {
    let q = query.trim_start();
    let default = lang_code(default_tl).unwrap_or("en");
    let (text, tl) = if let Some(rest) = strip_prefix_ci(q, "tr:") {
        let (lang, text) = rest.trim_start().split_once(char::is_whitespace)?;
        (text, lang_code(lang)?)
    } else {
        let rest = strip_prefix_ci(q, "translate ").or_else(|| strip_prefix_ci(q, "tr "))?;
        match rest.rsplit_once(" to ").and_then(|(t, lang)| Some((t, lang_code(lang)?))) {
            Some((t, tl)) => (t, tl),
            None => (rest, default),
        }
    };
    let text = text.trim();
    if text.chars().count() < MIN_TEXT_CHARS {
        return None;
    }
    let text: String = text.chars().take(MAX_TEXT_CHARS).collect();
    Some(TranslateRequest { text, sl: "auto".into(), tl })
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &s[prefix.len()..])
}

fn pct(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Keyless Google Translate endpoint used by the host fetch.
pub fn gtx_url(req: &TranslateRequest) -> String {
    format!(
        "https://translate.googleapis.com/translate_a/single?client=gtx&sl={}&tl={}&dt=t&q={}",
        pct(&req.sl),
        pct(req.tl),
        pct(&req.text)
    )
}

/// Browser fallback page.
pub fn web_url(req: &TranslateRequest) -> String {
    format!("https://translate.google.com/?sl=auto&tl={}&text={}&op=translate", pct(req.tl), pct(&req.text))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Translation {
    pub text: String,
    /// Detected source code (`gtx` `[2]`).
    pub detected: Option<String>,
}

/// Concatenates `[0][i][0]` segments; detected source is `[2]`.
pub fn parse_gtx(body: &[u8]) -> Option<Translation> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let text: String = v.get(0)?.as_array()?.iter().filter_map(|seg| seg.get(0)?.as_str()).collect();
    let text = text.trim().to_string();
    (!text.is_empty()).then(|| Translation { text, detected: v.get(2).and_then(Value::as_str).map(str::to_string) })
}

fn preview(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// Disabled placeholder (`CopyText("")`) shown until the host patches in the result.
pub fn pending_item(req: &TranslateRequest) -> LauncherItem {
    LauncherItem {
        title: format!("Translating… → {}", lang_label(req.tl)),
        subtitle: format!("{} · Google Translate", preview(&req.text, 60)),
        category: LauncherCategory::Translation,
        score: i32::MAX,
        action: LauncherAction::CopyText(String::new()),
    }
}

/// Finished translation (Enter copies it).
pub fn done_item(req: &TranslateRequest, t: &Translation) -> LauncherItem {
    let src = t.detected.as_deref().map_or_else(|| "Auto".to_string(), lang_label);
    LauncherItem {
        title: t.text.clone(),
        subtitle: format!("{src} → {} · Enter to copy", lang_label(req.tl)),
        category: LauncherCategory::Translation,
        score: i32::MAX,
        action: LauncherAction::CopyText(t.text.clone()),
    }
}

/// Secondary row: open the same request in the browser.
pub fn open_item(req: &TranslateRequest) -> LauncherItem {
    LauncherItem {
        title: "Open in Google Translate".into(),
        subtitle: preview(&req.text, 60),
        category: LauncherCategory::Translation,
        score: i32::MAX - 1,
        action: LauncherAction::OpenUrl(web_url(req)),
    }
}

/// Answer card; `pending` until `t` is known.
pub fn answer(req: &TranslateRequest, t: Option<&Translation>) -> LauncherAnswer {
    LauncherAnswer {
        kind: AnswerKind::Translation,
        source: req.text.clone(),
        source_label: t
            .and_then(|t| t.detected.as_deref())
            .map_or_else(|| "Auto-detect".to_string(), lang_label),
        result: t.map(|t| t.text.clone()).unwrap_or_default(),
        result_label: lang_label(req.tl),
        note: "Google Translate".into(),
        pending: t.is_none(),
        stale: false,
    }
}

/// Bounded `(text, sl, tl)` → translation cache, least recently inserted evicted first.
#[derive(Debug, Default)]
pub struct TranslateLru {
    map: HashMap<TranslateRequest, Translation>,
    order: VecDeque<TranslateRequest>,
}

impl TranslateLru {
    pub fn get(&mut self, req: &TranslateRequest) -> Option<Translation> {
        let hit = self.map.get(req).cloned()?;
        if let Some(pos) = self.order.iter().position(|k| k == req) {
            let key = self.order.remove(pos)?;
            self.order.push_back(key);
        }
        Some(hit)
    }

    pub fn put(&mut self, req: TranslateRequest, t: Translation) {
        if self.map.insert(req.clone(), t).is_none() {
            self.order.push_back(req);
            while self.order.len() > LRU_CAP {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Cache hit, else `fetch(gtx_url)` + [`parse_gtx`] (cached on success).
pub fn lookup_or_fetch(
    lru: &mut TranslateLru,
    req: &TranslateRequest,
    fetch: impl FnOnce(&str) -> Result<Vec<u8>, String>,
) -> Result<Translation, String> {
    if let Some(hit) = lru.get(req) {
        return Ok(hit);
    }
    let body = fetch(&gtx_url(req))?;
    let t = parse_gtx(&body).ok_or_else(|| "Unexpected translation response".to_string())?;
    lru.put(req.clone(), t.clone());
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(q: &str) -> Option<(String, &'static str)> {
        parse(q, "en").map(|r| (r.text, r.tl))
    }

    #[test]
    fn grammar_variants() {
        assert_eq!(p("tr hello to ja"), Some(("hello".into(), "ja")));
        assert_eq!(p("tr:jp good morning"), Some(("good morning".into(), "ja")));
        assert_eq!(p("Translate dzień dobry to english"), Some(("dzień dobry".into(), "en")));
        assert_eq!(p("tr bonjour"), Some(("bonjour".into(), "en")));
        assert_eq!(p("tr go to school"), Some(("go to school".into(), "en")));
        assert_eq!(p("TR:zh-tw thanks"), Some(("thanks".into(), "zh-TW")));
        assert_eq!(parse("tr hola", "pl").unwrap().tl, "pl");
        assert_eq!(parse("tr hola", "klingon").unwrap().tl, "en");
    }

    #[test]
    fn grammar_rejects_short_unprefixed_and_bad_lang() {
        for q in ["tr a", "tr  ", "tr", "trash can", "translator", "tr:xx hello", "tr:ja", "hello to ja", "tr: hi"] {
            assert_eq!(p(q), None, "{q:?}");
        }
        let long = format!("tr {}", "x".repeat(900));
        assert_eq!(parse(&long, "en").unwrap().text.chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn urls_are_encoded() {
        let req = parse("tr a&b c to ja", "en").unwrap();
        assert_eq!(
            gtx_url(&req),
            "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl=ja&dt=t&q=a%26b%20c"
        );
        assert_eq!(web_url(&req), "https://translate.google.com/?sl=auto&tl=ja&text=a%26b%20c&op=translate");
    }

    #[test]
    fn parses_gtx_and_builds_items() {
        let body = r#"[[["Hello ","Cześć ",null,null,10],["world","świat",null,null,10]],null,"pl",null,null,null,1]"#.as_bytes();
        let t = parse_gtx(body).unwrap();
        assert_eq!(t, Translation { text: "Hello world".into(), detected: Some("pl".into()) });
        assert!(parse_gtx(b"[]").is_none());
        assert!(parse_gtx(b"nope").is_none());

        let req = parse("tr Cześć świat", "en").unwrap();
        let pending = pending_item(&req);
        assert_eq!(pending.title, "Translating… → English");
        assert_eq!(pending.action, LauncherAction::CopyText(String::new()));
        assert_eq!((pending.category, pending.score), (LauncherCategory::Translation, i32::MAX));
        assert!(answer(&req, None).pending);

        let done = done_item(&req, &t);
        assert_eq!(done.action, LauncherAction::CopyText("Hello world".into()));
        assert_eq!(done.subtitle, "Polski → English · Enter to copy");
        let a = answer(&req, Some(&t));
        assert!(!a.pending && a.result == "Hello world" && a.source_label == "Polski");
        assert_eq!(a.kind, AnswerKind::Translation);
        assert!(matches!(open_item(&req).action, LauncherAction::OpenUrl(_)));
    }

    #[test]
    fn lru_caches_and_evicts_with_injected_fetch() {
        let mut lru = TranslateLru::default();
        let req = parse("tr hello to ja", "en").unwrap();
        let body = r#"[[["こんにちは","hello",null,null,1]],null,"en"]"#.as_bytes().to_vec();
        let mut calls = 0;
        let first = lookup_or_fetch(&mut lru, &req, |url| {
            calls += 1;
            assert!(url.contains("tl=ja") && url.contains("q=hello"));
            Ok(body.clone())
        })
        .unwrap();
        assert_eq!(first.text, "こんにちは");
        let second = lookup_or_fetch(&mut lru, &req, |_| -> Result<Vec<u8>, String> { panic!("must hit cache") }).unwrap();
        assert_eq!((second, calls), (first, 1));
        assert!(lookup_or_fetch(&mut lru, &parse("tr other", "en").unwrap(), |_| Err("offline".into())).is_err());

        for i in 0..(LRU_CAP + 5) {
            let r = parse(&format!("tr word{i}"), "en").unwrap();
            lru.put(r, Translation { text: format!("w{i}"), detected: None });
        }
        assert_eq!(lru.len(), LRU_CAP);
        assert!(lru.get(&req).is_none());
        assert!(!lru.is_empty());
    }
}
