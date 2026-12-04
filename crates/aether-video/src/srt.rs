//! Sidecar `.srt` subtitles (W1B): `<video stem>.srt` next to the video.
//!
//! - Text: UTF-8 (with or without BOM), UTF-16 LE / BE with BOM, otherwise a lossless Latin-1
//!   fallback (legacy ANSI files keep their accented letters instead of turning into U+FFFD).
//! - Cues: `HH:MM:SS,mmm --> HH:MM:SS,mmm` (`.` accepted for `,`, trailing position specs
//!   ignored), index lines optional, CRLF / LF / CR line ends.
//! - Markup: `<i>`, `<b>`, `<u>`, `<s>`, `<font ...>` and their closing tags plus `{\an8}`-style
//!   override blocks are stripped; anything else (`a < b`) stays as text.
//! - [`Subtitles::cue_at`] is a binary search over start times plus a prefix maximum of end
//!   times, so overlapping cues resolve to the latest-starting active one in O(log n + overlap).
//!
//! Embedded (MKV) subtitles are out of scope.

use std::path::{Path, PathBuf};

/// Sidecar files above this size are ignored (a real `.srt` is a few hundred KiB).
pub const MAX_SRT_BYTES: u64 = 8 << 20;

/// One subtitle cue: `[start_ms, end_ms)` and its plain text (lines joined by `\n`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

impl SrtCue {
    /// Whether the cue is on screen at `pts_ms`.
    pub fn active_at(&self, pts_ms: u64) -> bool {
        (self.start_ms..self.end_ms).contains(&pts_ms)
    }

    /// Non-empty text lines.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.text.lines().map(str::trim).filter(|l| !l.is_empty())
    }
}

/// A parsed subtitle track, sorted by start time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Subtitles {
    cues: Vec<SrtCue>,
    /// `max_end[i]` = the largest `end_ms` of `cues[..=i]`.
    max_end: Vec<u64>,
}

impl Subtitles {
    /// Parses SRT text. Malformed blocks are skipped; the rest still load.
    pub fn parse(text: &str) -> Self {
        let mut cues = Vec::new();
        // CR-only line ends (classic Mac) become LF.
        let normalized;
        let text = if text.contains('\n') {
            text
        } else {
            normalized = text.replace('\r', "\n");
            &normalized
        };
        let mut pending: Option<(u64, u64)> = None;
        let mut body: Vec<String> = Vec::new();
        let flush = |pending: &mut Option<(u64, u64)>, body: &mut Vec<String>, cues: &mut Vec<SrtCue>| {
            if let Some((start_ms, end_ms)) = pending.take() {
                let text = body.iter().map(|l| strip_tags(l)).map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
                if end_ms > start_ms && !text.is_empty() {
                    cues.push(SrtCue { start_ms, end_ms, text });
                }
            }
            body.clear();
        };
        for raw in text.split('\n').map(|l| l.trim_end_matches('\r')) {
            let line = raw.trim_start_matches('\u{FEFF}');
            if let Some(times) = parse_timing(line) {
                // A timing line always starts a new cue (tolerates a missing blank separator);
                // a bare index line right before it is not text.
                if pending.is_some() && body.last().is_some_and(|l| is_index(l)) {
                    body.pop();
                }
                flush(&mut pending, &mut body, &mut cues);
                pending = Some(times);
            } else if line.trim().is_empty() {
                flush(&mut pending, &mut body, &mut cues);
            } else if pending.is_some() {
                body.push(line.to_string());
            }
        }
        flush(&mut pending, &mut body, &mut cues);
        Self::from_cues(cues)
    }

    /// Decodes raw file bytes (see the module docs for the encodings) and parses them.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self::parse(&decode_text(bytes))
    }

    /// Builds a track from cues in any order.
    pub fn from_cues(mut cues: Vec<SrtCue>) -> Self {
        cues.sort_by(|a, b| a.start_ms.cmp(&b.start_ms).then(a.end_ms.cmp(&b.end_ms)));
        let mut max_end = Vec::with_capacity(cues.len());
        let mut m = 0;
        for c in &cues {
            m = m.max(c.end_ms);
            max_end.push(m);
        }
        Self { cues, max_end }
    }

    /// `<dir>\<stem>.srt` for `video` (the file may not exist).
    pub fn sidecar_path(video: &Path) -> PathBuf {
        video.with_extension("srt")
    }

    /// Loads the sidecar of `video`; `None` when there is none, it is too large or has no cues.
    pub fn load_sidecar(video: &Path) -> Option<Self> {
        let path = Self::sidecar_path(video);
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_SRT_BYTES {
            return None;
        }
        let subs = Self::from_bytes(&std::fs::read(&path).ok()?);
        (!subs.is_empty()).then_some(subs)
    }

    /// The cue on screen at `pts_ms` (the latest-starting one when cues overlap).
    pub fn cue_at(&self, pts_ms: u64) -> Option<&SrtCue> {
        let upto = self.cues.partition_point(|c| c.start_ms <= pts_ms);
        let mut i = upto;
        while i > 0 {
            i -= 1;
            if self.max_end[i] <= pts_ms {
                return None;
            }
            if self.cues[i].end_ms > pts_ms {
                return Some(&self.cues[i]);
            }
        }
        None
    }

    pub fn cues(&self) -> &[SrtCue] {
        &self.cues
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }
}

/// UTF-8 (BOM optional), UTF-16 with BOM, else Latin-1.
pub fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, false);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
    }
}

fn is_index(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
}

/// `00:01:02,345 --> 00:01:04,000 X1:...` → `(62_345, 64_000)`.
fn parse_timing(line: &str) -> Option<(u64, u64)> {
    let (a, b) = line.split_once("-->")?;
    let start = parse_time(a.trim())?;
    let end = parse_time(b.split_whitespace().next()?)?;
    Some((start, end))
}

/// `H:MM:SS,mmm` / `HH:MM:SS.mmm` (also `MM:SS,mmm`) → milliseconds.
pub fn parse_time(s: &str) -> Option<u64> {
    let (hms, frac) = match s.find([',', '.']) {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let num = |p: &str| -> Option<u64> { (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse().ok()).flatten() };
    let (h, m, sec) = match parts.as_slice() {
        [h, m, s] => (num(h)?, num(m)?, num(s)?),
        [m, s] => (0, num(m)?, num(s)?),
        _ => return None,
    };
    if m >= 60 || sec >= 60 {
        return None;
    }
    let ms = if frac.is_empty() {
        0
    } else {
        if !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // Normalise to 3 digits: ",5" = 500 ms, ",0500" = 50 ms.
        let digits: String = frac.chars().chain(std::iter::repeat('0')).take(3).collect();
        digits.parse::<u64>().ok()?
    };
    Some(((h * 60 + m) * 60 + sec) * 1000 + ms)
}

/// Removes `<i> <b> <u> <s> <font ...>` (and closing) tags and `{\...}` override blocks.
pub fn strip_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            if let Some(end) = rest.find('>') {
                let inner = rest[1..end].trim().trim_start_matches('/').trim_start();
                let name: String = inner.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_lowercase();
                let after = inner[name.len()..].chars().next();
                let known = matches!(name.as_str(), "i" | "b" | "u" | "s" | "font");
                if known && after.is_none_or(|c| c.is_whitespace()) {
                    rest = &rest[end + 1..];
                    continue;
                }
            }
        } else if c == '{' && rest[1..].starts_with('\\') {
            if let Some(end) = rest.find('}') {
                rest = &rest[end + 1..];
                continue;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "1\r\n00:00:01,000 --> 00:00:03,500\r\n<i>Hello</i> there\r\n\r\n2\r\n00:00:04,000 --> 00:00:06,000 X1:10 X2:20\r\n<font color=\"#ff0000\">Red</font> <b>bold</b>\r\nsecond <u>line</u>\r\n\r\n3\r\n00:01:00.250 --> 00:01:02.000\r\n{\\an8}Top a < b\r\n";

    #[test]
    fn parses_cues_tags_and_timing_variants() {
        let s = Subtitles::parse(SAMPLE);
        assert_eq!(s.len(), 3);
        let c = s.cues();
        assert_eq!((c[0].start_ms, c[0].end_ms, c[0].text.as_str()), (1_000, 3_500, "Hello there"));
        assert_eq!((c[1].start_ms, c[1].end_ms), (4_000, 6_000), "position specs ignored");
        assert_eq!(c[1].text, "Red bold\nsecond line");
        assert_eq!(c[1].lines().collect::<Vec<_>>(), ["Red bold", "second line"]);
        assert_eq!((c[2].start_ms, c[2].text.as_str()), (60_250, "Top a < b"), "'.' separator, override block stripped");
    }

    #[test]
    fn cue_lookup_is_half_open_and_handles_gaps_and_overlaps() {
        let s = Subtitles::parse(SAMPLE);
        assert_eq!(s.cue_at(0), None);
        assert_eq!(s.cue_at(999), None);
        assert_eq!(s.cue_at(1_000).unwrap().start_ms, 1_000);
        assert_eq!(s.cue_at(3_499).unwrap().start_ms, 1_000);
        assert_eq!(s.cue_at(3_500), None, "end is exclusive");
        assert_eq!(s.cue_at(5_000).unwrap().start_ms, 4_000);
        assert_eq!(s.cue_at(61_000).unwrap().start_ms, 60_250);
        assert_eq!(s.cue_at(u64::MAX), None);
        let cue = |a, b, t: &str| SrtCue { start_ms: a, end_ms: b, text: t.into() };
        // A long cue spanning short ones; lookup prefers the latest-starting active cue and still
        // finds the long one between the short ones.
        let o = Subtitles::from_cues(vec![cue(5_000, 6_000, "short2"), cue(0, 10_000, "long"), cue(2_000, 3_000, "short1")]);
        assert_eq!(o.cue_at(1_000).unwrap().text, "long");
        assert_eq!(o.cue_at(2_500).unwrap().text, "short1");
        assert_eq!(o.cue_at(4_000).unwrap().text, "long");
        assert_eq!(o.cue_at(5_500).unwrap().text, "short2");
        assert_eq!(o.cue_at(9_999).unwrap().text, "long");
        assert_eq!(o.cue_at(10_000), None);
        assert!(Subtitles::default().cue_at(0).is_none());
    }

    #[test]
    fn malformed_blocks_are_skipped_and_missing_separators_tolerated() {
        let text = "1\n00:00:01,000 --> 00:00:02,000\nok\n2\n00:00:03,000 --> 00:00:04,000\nnext\n\n3\n00:00:05,000 --> 00:00:04,000\nbackwards\n\nx\nnot a timing\n\n4\n00:00:09,000 --> 00:00:10,000\n\n5\n00:00:61,000 --> 00:00:62,000\nbad seconds\n";
        let s = Subtitles::parse(text);
        let texts: Vec<&str> = s.cues().iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["ok", "next"], "index line before a timing is not text; empty / backwards / invalid dropped");
        assert_eq!(Subtitles::parse("").len(), 0);
        assert_eq!(Subtitles::parse("garbage\n\n\n").len(), 0);
        // CR-only line ends.
        assert_eq!(Subtitles::parse("1\r00:00:01,000 --> 00:00:02,000\rcr\r").cues()[0].text, "cr");
    }

    #[test]
    fn decodes_bom_utf16_and_latin1() {
        let utf8 = format!("\u{FEFF}{SAMPLE}");
        assert_eq!(Subtitles::from_bytes(utf8.as_bytes()).len(), 3);
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain(SAMPLE.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(Subtitles::from_bytes(&le), Subtitles::parse(SAMPLE));
        let be: Vec<u8> = [0xFE, 0xFF].into_iter().chain(SAMPLE.encode_utf16().flat_map(u16::to_be_bytes)).collect();
        assert_eq!(Subtitles::from_bytes(&be), Subtitles::parse(SAMPLE));
        // Windows-1252 / Latin-1 "Café" is not UTF-8: decoded losslessly per byte.
        let latin = b"1\n00:00:01,000 --> 00:00:02,000\nCaf\xE9\n";
        assert_eq!(Subtitles::from_bytes(latin).cues()[0].text, "Caf\u{E9}");
    }

    #[test]
    fn time_and_tag_helpers() {
        assert_eq!(parse_time("01:02:03,004"), Some(3_723_004));
        assert_eq!(parse_time("1:02:03.5"), Some(3_723_500));
        assert_eq!(parse_time("02:03,250"), Some(123_250));
        assert_eq!(parse_time("100:00:00,000"), Some(360_000_000));
        assert_eq!(parse_time("aa:00:00,000"), None);
        assert_eq!(parse_time("00:60:00,000"), None);
        assert_eq!(parse_time("00:00:00,0x0"), None);
        assert_eq!(strip_tags("<I>x</I> <font face=\"a\" color=red>y</FONT>"), "x y");
        assert_eq!(strip_tags("<b >z</b>"), "z");
        assert_eq!(strip_tags("1 < 2 and <bold> <br>"), "1 < 2 and <bold> <br>", "unknown tags stay");
        assert_eq!(strip_tags("{\\an8}{\\i1}a{not}"), "a{not}");
        assert_eq!(strip_tags("é <i>ü</i>"), "é ü");
    }

    #[test]
    fn sidecar_uses_the_video_stem() {
        let dir = std::env::temp_dir().join(format!("aether-video-srt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("Clip 01.final.mp4");
        assert_eq!(Subtitles::sidecar_path(&video), dir.join("Clip 01.final.srt"));
        assert!(Subtitles::load_sidecar(&video).is_none(), "no sidecar");
        std::fs::write(dir.join("Clip 01.final.srt"), SAMPLE).unwrap();
        assert_eq!(Subtitles::load_sidecar(&video).unwrap().len(), 3);
        std::fs::write(dir.join("Clip 01.final.srt"), "no cues").unwrap();
        assert!(Subtitles::load_sidecar(&video).is_none(), "a sidecar without cues is ignored");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
