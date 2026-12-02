//! Offline-first currency conversion: query grammar, rate table (bundled baseline, disk cache,
//! live payload parsers) and the launcher item + answer card. No network I/O happens here; the
//! host fetches [`ER_API_URL`] (then the fallbacks) and hands the parsed table to
//! `LauncherEngine::set_fx`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use aether_types::{AnswerKind, LauncherAction, LauncherAnswer, LauncherCategory, LauncherItem};
use serde_json::{json, Value};

use crate::calc;

/// Primary keyless source (attribution shown in the subtitle).
pub const ER_API_URL: &str = "https://open.er-api.com/v6/latest/USD";
/// Fallback 1: fawazahmed0 currency-api via jsDelivr.
pub const JSDELIVR_URL: &str = "https://cdn.jsdelivr.net/npm/@fawazahmed0/currency-api@latest/v1/currencies/usd.json";
/// Fallback 2: the same dataset on Cloudflare Pages.
pub const PAGES_URL: &str = "https://latest.currency-api.pages.dev/v1/currencies/usd.json";
/// Rate sources in fetch order.
pub const SOURCES: [&str; 3] = [ER_API_URL, JSDELIVR_URL, PAGES_URL];
/// Rates older than this are flagged stale (`≈ offline rates`).
pub const STALE_AFTER_SECS: i64 = 48 * 3600;
/// The host refreshes when the table is older than this.
pub const REFRESH_AFTER_SECS: i64 = 6 * 3600;
const MIN_RATES: usize = 30;
const BASELINE_SOURCE: &str = "baseline";
const BASELINE_DATE: &str = "2025-06-02";
const BASELINE_UNIX: i64 = 1_748_822_400;

/// ISO codes treated as currencies. Anything else (`cup`, `all`, `top`) never triggers FX.
const CURRENCIES: [&str; 42] = [
    "USD", "EUR", "GBP", "JPY", "PLN", "CHF", "CAD", "AUD", "NZD", "CNY", "HKD", "SGD", "KRW", "INR",
    "RUB", "TRY", "UAH", "SEK", "NOK", "DKK", "CZK", "HUF", "RON", "BGN", "ISK", "MXN", "BRL", "ARS",
    "CLP", "COP", "ZAR", "ILS", "AED", "SAR", "THB", "IDR", "MYR", "PHP", "VND", "TWD", "EGP", "KZT",
];
/// Codes that are also everyday words: only accepted in the explicit `<amt> <cur> to <cur>` form.
const AMBIGUOUS: [&str; 3] = ["TRY", "PHP", "COP"];
/// Bundled USD-based baseline (approximate mid-market, dated [`BASELINE_DATE`]).
const BASELINE: [(&str, f64); 42] = [
    ("USD", 1.0), ("EUR", 0.877), ("GBP", 0.739), ("JPY", 143.0), ("PLN", 3.75), ("CHF", 0.822),
    ("CAD", 1.372), ("AUD", 1.548), ("NZD", 1.665), ("CNY", 7.19), ("HKD", 7.845), ("SGD", 1.288),
    ("KRW", 1372.0), ("INR", 85.6), ("RUB", 78.6), ("TRY", 39.2), ("UAH", 41.5), ("SEK", 9.58),
    ("NOK", 10.15), ("DKK", 6.54), ("CZK", 21.8), ("HUF", 352.0), ("RON", 4.36), ("BGN", 1.715),
    ("ISK", 126.5), ("MXN", 19.2), ("BRL", 5.64), ("ARS", 1180.0), ("CLP", 935.0), ("COP", 4150.0),
    ("ZAR", 17.9), ("ILS", 3.52), ("AED", 3.6725), ("SAR", 3.75), ("THB", 32.7), ("IDR", 16280.0),
    ("MYR", 4.24), ("PHP", 55.8), ("VND", 25950.0), ("TWD", 29.9), ("EGP", 49.6), ("KZT", 511.0),
];
const SYMBOLS: [(&str, &str); 10] = [
    ("zł", "PLN"), ("$", "USD"), ("€", "EUR"), ("£", "GBP"), ("¥", "JPY"),
    ("₩", "KRW"), ("₹", "INR"), ("₽", "RUB"), ("₺", "TRY"), ("₴", "UAH"),
];
const NAMES: [(&str, &str); 15] = [
    ("dollar", "USD"), ("dollars", "USD"), ("euro", "EUR"), ("euros", "EUR"), ("yen", "JPY"),
    ("pound", "GBP"), ("pounds", "GBP"), ("zloty", "PLN"), ("zlotys", "PLN"), ("złoty", "PLN"),
    ("złotych", "PLN"), ("yuan", "CNY"), ("rmb", "CNY"), ("rupee", "INR"), ("rupees", "INR"),
];

/// USD-based rate table.
#[derive(Debug, Clone, PartialEq)]
pub struct FxTable {
    pub base: String,
    pub fetched_unix: i64,
    pub source: String,
    pub rates: HashMap<String, f64>,
}

impl Default for FxTable {
    fn default() -> Self {
        Self::baseline()
    }
}

impl FxTable {
    /// Bundled offline rates (always stale; replaced by the cache or a live fetch).
    pub fn baseline() -> Self {
        Self {
            base: "USD".into(),
            fetched_unix: BASELINE_UNIX,
            source: BASELINE_SOURCE.into(),
            rates: BASELINE.iter().map(|(c, r)| (c.to_string(), *r)).collect(),
        }
    }

    pub fn is_baseline(&self) -> bool {
        self.source == BASELINE_SOURCE
    }

    /// Keeps allowlisted codes and requires >= 30 finite positive rates with `USD = 1`.
    pub fn validated(mut self) -> Result<Self, String> {
        if !self.base.eq_ignore_ascii_case("USD") {
            return Err("FX base must be USD".into());
        }
        self.rates.retain(|code, _| CURRENCIES.contains(&code.as_str()));
        if self.rates.len() < MIN_RATES {
            return Err(format!("FX table has only {} known rates", self.rates.len()));
        }
        if self.rates.values().any(|r| !r.is_finite() || *r <= 0.0) {
            return Err("FX table has invalid rates".into());
        }
        if self.rates.get("USD").is_none_or(|r| (r - 1.0).abs() > 1e-9) {
            return Err("FX table USD rate is not 1".into());
        }
        Ok(self)
    }

    /// `open.er-api.com/v6/latest/USD`: `{result:"success", time_last_update_unix, rates:{EUR:..}}`.
    pub fn parse_er_api(body: &[u8]) -> Result<Self, String> {
        let v: Value = serde_json::from_slice(body).map_err(|_| "FX response is not JSON".to_string())?;
        if v["result"] != "success" {
            return Err("FX provider reported failure".into());
        }
        let rates = rate_map(&v["rates"], false)?;
        let fetched_unix = v["time_last_update_unix"].as_i64().ok_or("FX response has no timestamp")?;
        Self { base: "USD".into(), fetched_unix, source: "open.er-api.com".into(), rates }.validated()
    }

    /// fawazahmed0 currency-api: `{date:"YYYY-MM-DD", usd:{eur:..}}` (lowercase keys).
    pub fn parse_currency_api(body: &[u8], source: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_slice(body).map_err(|_| "FX response is not JSON".to_string())?;
        let date = v["date"].as_str().ok_or("FX response has no date")?;
        let fetched_unix = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map_err(|_| "FX response date invalid".to_string())?
            .and_hms_opt(0, 0, 0)
            .map(|d| d.and_utc().timestamp())
            .ok_or("FX response date invalid")?;
        let rates = rate_map(&v["usd"], true)?;
        Self { base: "USD".into(), fetched_unix, source: source.into(), rates }.validated()
    }

    /// Parses a body fetched from one of [`SOURCES`].
    pub fn parse_response(url: &str, body: &[u8]) -> Result<Self, String> {
        match url {
            ER_API_URL => Self::parse_er_api(body),
            JSDELIVR_URL => Self::parse_currency_api(body, "jsDelivr currency-api"),
            _ => Self::parse_currency_api(body, "currency-api"),
        }
    }

    pub fn to_json(&self) -> String {
        json!({ "base": self.base, "fetched_unix": self.fetched_unix, "source": self.source, "rates": self.rates })
            .to_string()
    }

    pub fn from_json(text: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(text).ok()?;
        Self {
            base: v["base"].as_str()?.to_string(),
            fetched_unix: v["fetched_unix"].as_i64()?,
            source: v["source"].as_str()?.to_string(),
            rates: rate_map(&v["rates"], false).ok()?,
        }
        .validated()
        .ok()
    }

    /// `%LOCALAPPDATA%\AetherShell\fx-cache.json`.
    pub fn cache_path() -> Option<PathBuf> {
        dirs::data_local_dir().map(|d| d.join("AetherShell").join("fx-cache.json"))
    }

    /// Valid disk cache newer than the baseline, else the baseline.
    pub fn load_cached_or_baseline() -> Self {
        Self::cache_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| Self::from_json(&t))
            .filter(|t| t.fetched_unix > BASELINE_UNIX)
            .unwrap_or_else(Self::baseline)
    }

    /// Atomic (temp + rename) cache write.
    pub fn save_cache(&self) -> Result<(), String> {
        let path = Self::cache_path().ok_or("No local app data directory")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, self.to_json()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }

    pub fn age_secs(&self, now_unix: i64) -> i64 {
        (now_unix - self.fetched_unix).max(0)
    }

    pub fn is_stale(&self, now_unix: i64) -> bool {
        self.age_secs(now_unix) > STALE_AFTER_SECS
    }

    pub fn needs_refresh(&self, now_unix: i64) -> bool {
        self.is_baseline() || self.age_secs(now_unix) > REFRESH_AFTER_SECS
    }

    /// `amount * rate[to] / rate[from]`.
    pub fn convert(&self, amount: f64, from: &str, to: &str) -> Option<f64> {
        let (rf, rt) = (self.rates.get(from)?, self.rates.get(to)?);
        let v = amount * rt / rf;
        v.is_finite().then_some(v)
    }

    /// Answer-card note: `open.er-api.com · 2h ago`, or `Offline rates · <date>` for the baseline.
    pub fn note(&self, now_unix: i64) -> String {
        if self.is_baseline() {
            format!("Offline rates · {BASELINE_DATE}")
        } else {
            format!("{} · {}", self.source, age_label(self.age_secs(now_unix)))
        }
    }
}

fn rate_map(v: &Value, upper: bool) -> Result<HashMap<String, f64>, String> {
    let obj = v.as_object().ok_or("FX response has no rates")?;
    Ok(obj
        .iter()
        .filter_map(|(k, r)| Some((if upper { k.to_ascii_uppercase() } else { k.clone() }, r.as_f64()?)))
        .collect())
}

fn age_label(secs: i64) -> String {
    match secs {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < STALE_AFTER_SECS => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

/// Parsed conversion request; `to: None` means "convert to the default currency".
#[derive(Debug, Clone, PartialEq)]
pub struct FxQuery {
    pub amount: f64,
    pub from: &'static str,
    pub to: Option<&'static str>,
}

/// Grammar (case-insensitive): `<amt> <cur> (to|in|into|->|=) <cur>`, `<amt> <cur> <cur>`,
/// `<sym><amt> [to <cur>]`, `<amt><sym>`, `<amt> <cur>`. Amounts accept `1,000`, `10k`/`5m`/`2b`
/// and calculator expressions such as `(5+5)usd`.
pub fn parse_query(query: &str) -> Option<FxQuery> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || q.chars().count() > 64 || !q.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    for sep in [" to ", " into ", " in ", "->", "→", " = "] {
        if let Some((left, right)) = q.split_once(sep) {
            let (amount, from) = amount_currency(left, true)?;
            let to = currency(right.trim(), true)?;
            return Some(FxQuery { amount, from, to: Some(to) });
        }
    }
    if let Some((left, right)) = q.rsplit_once(char::is_whitespace) {
        if let (Some(to), Some((amount, from))) = (currency(right, false), amount_currency(left, false)) {
            return Some(FxQuery { amount, from, to: Some(to) });
        }
    }
    let (amount, from) = amount_currency(&q, false)?;
    Some(FxQuery { amount, from, to: None })
}

/// `$20`, `20€`, `20 zł`, `10k jpy`, `(5+5)usd`.
fn amount_currency(s: &str, explicit: bool) -> Option<(f64, &'static str)> {
    let s = s.trim();
    for (sym, code) in SYMBOLS {
        if let Some(rest) = s.strip_prefix(sym).or_else(|| s.strip_suffix(sym)) {
            return Some((parse_amount(rest)?, code));
        }
    }
    let split = s.char_indices().rev().find(|(_, c)| !c.is_alphabetic()).map(|(i, c)| i + c.len_utf8())?;
    let (num, word) = s.split_at(split);
    let code = currency(word, explicit)?;
    Some((parse_amount(num)?, code))
}

/// Allowlisted ISO code, name or symbol.
fn currency(word: &str, explicit: bool) -> Option<&'static str> {
    let w = word.trim();
    if w.is_empty() {
        return None;
    }
    let upper = w.to_uppercase();
    if let Some(code) = CURRENCIES.iter().find(|c| **c == upper) {
        return (explicit || !AMBIGUOUS.contains(code)).then_some(*code);
    }
    let lower = w.to_lowercase();
    NAMES
        .iter()
        .chain(SYMBOLS.iter())
        .find(|(name, _)| *name == lower)
        .map(|(_, code)| *code)
}

/// `1,234.5`, `10k`, `2.5m`, `1b`, or a calculator expression.
fn parse_amount(s: &str) -> Option<f64> {
    let s = s.trim();
    let first = s.chars().next()?;
    if !(first.is_ascii_digit() || first == '.' || first == '(') {
        return None;
    }
    let clean: String = s.chars().filter(|c| *c != ',' && *c != '_' && !c.is_whitespace()).collect();
    let (num, mult) = match clean.chars().last()? {
        'k' => (&clean[..clean.len() - 1], 1e3),
        'm' => (&clean[..clean.len() - 1], 1e6),
        'b' => (&clean[..clean.len() - 1], 1e9),
        _ => (clean.as_str(), 1.0),
    };
    let value = match num.parse::<f64>() {
        Ok(v) => v,
        Err(_) => calc::evaluate(num)?.copy_value.parse::<f64>().ok()?,
    } * mult;
    (value.is_finite() && (0.0..1e15).contains(&value)).then_some(value)
}

/// Default target: config (`fx_default_target`), else the Windows region currency; never `from`.
pub fn default_target(cfg_target: &str, from: &str) -> &'static str {
    let preferred = currency(cfg_target, true).unwrap_or_else(locale_currency);
    if preferred != from {
        preferred
    } else if from != "USD" {
        "USD"
    } else {
        "EUR"
    }
}

/// Currency of the user's Windows region (`HKCU\Control Panel\International\LocaleName`).
pub fn locale_currency() -> &'static str {
    static CACHE: OnceLock<&'static str> = OnceLock::new();
    CACHE.get_or_init(|| read_locale_name().as_deref().map_or("USD", region_currency))
}

fn read_locale_name() -> Option<String> {
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let mut buf = [0u16; 128];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: fixed UTF-16 buffer with its byte size; REG_SZ only.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Control Panel\International"),
            w!("LocaleName"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    (rc == ERROR_SUCCESS && len > 0).then(|| String::from_utf16_lossy(&buf[..len]))
}

/// `pl-PL` → `PLN`, `de-DE` → `EUR`; unknown regions → `USD`.
pub fn region_currency(locale: &str) -> &'static str {
    let region = locale.rsplit(['-', '_']).next().unwrap_or("").to_ascii_uppercase();
    const EURO: [&str; 20] = [
        "AT", "BE", "CY", "DE", "EE", "ES", "FI", "FR", "GR", "HR", "IE", "IT", "LT", "LU", "LV", "MT", "NL", "PT", "SI", "SK",
    ];
    if EURO.contains(&region.as_str()) {
        return "EUR";
    }
    match region.as_str() {
        "GB" => "GBP",
        "PL" => "PLN",
        "JP" => "JPY",
        "KR" => "KRW",
        "CN" => "CNY",
        "TW" => "TWD",
        "HK" => "HKD",
        "IN" => "INR",
        "CA" => "CAD",
        "AU" => "AUD",
        "NZ" => "NZD",
        "CH" => "CHF",
        "SE" => "SEK",
        "NO" => "NOK",
        "DK" => "DKK",
        "CZ" => "CZK",
        "HU" => "HUF",
        "RO" => "RON",
        "BG" => "BGN",
        "UA" => "UAH",
        "RU" => "RUB",
        "TR" => "TRY",
        "BR" => "BRL",
        "MX" => "MXN",
        "ZA" => "ZAR",
        "SG" => "SGD",
        _ => "USD",
    }
}

fn decimals(code: &str) -> usize {
    if matches!(code, "JPY" | "KRW" | "HUF" | "VND" | "IDR" | "CLP" | "ISK") { 0 } else { 2 }
}

/// Fixed decimals without grouping (clipboard value).
fn plain(v: f64, dec: usize) -> String {
    format!("{v:.dec$}")
}

/// Fixed decimals with `,` thousands grouping (display value).
fn grouped(v: f64, dec: usize) -> String {
    let s = plain(v, dec);
    let (int, frac) = s.split_once('.').map_or((s.as_str(), None), |(i, f)| (i, Some(f)));
    let digits: Vec<char> = int.chars().collect();
    let mut out = String::with_capacity(s.len() + digits.len() / 3);
    for (i, c) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

fn rate_text(r: f64) -> String {
    if r >= 100.0 {
        format!("{r:.2}")
    } else if r >= 0.01 {
        format!("{r:.4}")
    } else {
        format!("{r:.6}")
    }
}

fn amount_text(v: f64) -> String {
    if v.fract() == 0.0 { grouped(v, 0) } else { grouped(v, 2) }
}

/// Launcher item (`= 92.13 EUR`, copies `92.13`) and answer card for a currency query.
pub fn answer(query: &str, table: &FxTable, cfg_target: &str, now_unix: i64) -> Option<(LauncherItem, LauncherAnswer)> {
    let q = parse_query(query)?;
    let to = q.to.unwrap_or_else(|| default_target(cfg_target, q.from));
    let result = table.convert(q.amount, q.from, to)?;
    let unit = table.convert(1.0, q.from, to)?;
    let dec = decimals(to);
    let stale = table.is_stale(now_unix);
    let note = table.note(now_unix);
    let src = amount_text(q.amount);
    let shown = grouped(result, dec);
    let freshness = if table.is_baseline() {
        format!("≈ offline rates {BASELINE_DATE}")
    } else if stale {
        format!("≈ {}", note)
    } else {
        note.replace(" · ", ", ")
    };
    let item = LauncherItem {
        title: format!("= {shown} {to}"),
        subtitle: format!(
            "{src} {} → {to} · 1 {} = {} {to} · {freshness} · Enter to copy",
            q.from,
            q.from,
            rate_text(unit)
        ),
        category: LauncherCategory::Currency,
        score: i32::MAX,
        action: LauncherAction::CopyText(plain(result, dec)),
    };
    let answer = LauncherAnswer {
        kind: AnswerKind::Currency,
        source: src,
        source_label: q.from.to_string(),
        result: shown,
        result_label: to.to_string(),
        note,
        pending: false,
        stale,
    };
    Some((item, answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> Option<(f64, &'static str, Option<&'static str>)> {
        parse_query(s).map(|f| (f.amount, f.from, f.to))
    }

    #[test]
    fn grammar_covers_codes_symbols_names_and_suffixes() {
        assert_eq!(q("100 usd to eur"), Some((100.0, "USD", Some("EUR"))));
        assert_eq!(q("100 USD in EUR"), Some((100.0, "USD", Some("EUR"))));
        assert_eq!(q("$20 in jpy"), Some((20.0, "USD", Some("JPY"))));
        assert_eq!(q("50 eur gbp"), Some((50.0, "EUR", Some("GBP"))));
        assert_eq!(q("10k jpy to usd"), Some((10_000.0, "JPY", Some("USD"))));
        assert_eq!(q("1,250.50 pln -> eur"), Some((1250.5, "PLN", Some("EUR"))));
        assert_eq!(q("20€"), Some((20.0, "EUR", None)));
        assert_eq!(q("99 zł to usd"), Some((99.0, "PLN", Some("USD"))));
        assert_eq!(q("5 euros to dollars"), Some((5.0, "EUR", Some("USD"))));
        assert_eq!(q("(5+5)usd to eur"), Some((10.0, "USD", Some("EUR"))));
        assert_eq!(q("2.5m krw"), Some((2_500_000.0, "KRW", None)));
        assert_eq!(q("100 try to usd"), Some((100.0, "TRY", Some("USD"))));
    }

    #[test]
    fn grammar_rejects_words_units_and_ambiguous_codes() {
        for s in ["cup", "2 cup", "3 all", "top 10", "5 in to cm", "5 pounds to kg", "usd to eur", "1 try", "hello", "100 xyz to eur", ""] {
            assert_eq!(q(s), None, "{s}");
        }
    }

    #[test]
    fn converts_and_formats_item_and_answer() {
        let t = FxTable::baseline();
        let now = BASELINE_UNIX + 3600;
        let (item, ans) = answer("100 usd to eur", &t, "", now).unwrap();
        assert_eq!(item.title, "= 87.70 EUR");
        assert_eq!(item.action, LauncherAction::CopyText("87.70".into()));
        assert_eq!(item.category, LauncherCategory::Currency);
        assert_eq!(item.score, i32::MAX);
        assert!(item.subtitle.starts_with("100 USD → EUR · 1 USD = 0.8770 EUR · ≈ offline rates"), "{}", item.subtitle);
        assert_eq!((ans.kind, ans.source.as_str(), ans.source_label.as_str()), (AnswerKind::Currency, "100", "USD"));
        assert_eq!((ans.result.as_str(), ans.result_label.as_str()), ("87.70", "EUR"));
        assert!(ans.note.starts_with("Offline rates"));

        let (jpy, _) = answer("10k usd to jpy", &t, "", now).unwrap();
        assert_eq!(jpy.title, "= 1,430,000 JPY");
        assert_eq!(jpy.action, LauncherAction::CopyText("1430000".into()));

        let (bare, _) = answer("100 usd", &t, "pln", now).unwrap();
        assert_eq!(bare.title, "= 375.00 PLN");
        let (same, _) = answer("100 usd", &t, "usd", now).unwrap();
        assert!(same.title.ends_with("EUR"));
    }

    #[test]
    fn parses_both_rate_payloads_and_validates() {
        let mut rates = serde_json::Map::new();
        for (c, r) in BASELINE {
            rates.insert(c.to_string(), json!(r));
        }
        rates.insert("BTC".into(), json!(0.00001));
        let er = json!({ "result": "success", "time_last_update_unix": 1_800_000_000i64, "rates": rates }).to_string();
        let t = FxTable::parse_response(ER_API_URL, er.as_bytes()).unwrap();
        assert_eq!((t.source.as_str(), t.fetched_unix, t.rates.len()), ("open.er-api.com", 1_800_000_000, 42));
        assert!(!t.rates.contains_key("BTC"));

        let lower: serde_json::Map<String, Value> =
            BASELINE.iter().map(|(c, r)| (c.to_lowercase(), json!(r))).collect();
        let ca = json!({ "date": "2026-11-30", "usd": lower }).to_string();
        let t2 = FxTable::parse_response(JSDELIVR_URL, ca.as_bytes()).unwrap();
        assert_eq!(t2.rates.get("EUR"), Some(&0.877));
        assert_eq!(t2.fetched_unix, chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap().and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp());

        assert!(FxTable::parse_er_api(br#"{"result":"error"}"#).is_err());
        assert!(FxTable::parse_er_api(b"<html>").is_err());
        let few = json!({ "result": "success", "time_last_update_unix": 1, "rates": { "USD": 1.0, "EUR": 0.9 } }).to_string();
        assert!(FxTable::parse_er_api(few.as_bytes()).is_err());
        let mut bad = FxTable::baseline();
        bad.rates.insert("EUR".into(), f64::NAN);
        assert!(bad.validated().is_err());

        let round = FxTable::from_json(&t.to_json()).unwrap();
        assert_eq!(round, t);
    }

    #[test]
    fn freshness_ttl_and_notes() {
        let mut t = FxTable::baseline();
        assert!(t.needs_refresh(BASELINE_UNIX) && t.is_stale(BASELINE_UNIX + STALE_AFTER_SECS + 1));
        t.source = "open.er-api.com".into();
        t.fetched_unix = 1_000_000;
        assert!(!t.needs_refresh(1_000_000 + 3600));
        assert!(t.needs_refresh(1_000_000 + REFRESH_AFTER_SECS + 1));
        assert_eq!(t.note(1_000_000 + 7200), "open.er-api.com · 2h ago");
        assert!(!t.is_stale(1_000_000 + STALE_AFTER_SECS));
        assert!(t.is_stale(1_000_000 + STALE_AFTER_SECS + 1));
        let (_, ans) = answer("1 eur to usd", &t, "", 1_000_000 + 3 * 86_400).unwrap();
        assert!(ans.stale && ans.note.ends_with("3d ago"));
    }

    #[test]
    fn region_currency_maps_locales() {
        assert_eq!(region_currency("pl-PL"), "PLN");
        assert_eq!(region_currency("de-DE"), "EUR");
        assert_eq!(region_currency("en-GB"), "GBP");
        assert_eq!(region_currency("en-US"), "USD");
        assert_eq!(region_currency("xx"), "USD");
    }
}
