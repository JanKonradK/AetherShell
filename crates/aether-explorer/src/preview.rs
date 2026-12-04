//! Preview pane (Alt+P) content: text/code (first 64 KiB, UTF-8 / UTF-16 BOM sniffing), images
//! and videos (shell thumbnail; videos add duration and frame size from `IPropertyStore`), and
//! generic metadata for everything. Loading runs on a short-lived worker thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::Variant::{VT_UI4, VT_UI8};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreFromParsingName, GPS_BESTEFFORT};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Bytes of a text file shown.
pub const TEXT_BYTES: usize = 64 * 1024;
/// Lines of text kept for drawing.
pub const MAX_LINES: usize = 400;
/// Characters kept per line.
pub const MAX_LINE_CHARS: usize = 240;
/// Thumbnail size requested for images and videos.
pub const PREVIEW_PX: u32 = 512;

/// `PKEY_Media_Duration` (100 ns units, `VT_UI8`).
pub const PKEY_MEDIA_DURATION: PROPERTYKEY = PROPERTYKEY { fmtid: windows_core::GUID::from_u128(0x64440490_4c8b_11d1_8b70_080036b11a03), pid: 3 };
/// `PKEY_Video_FrameWidth` (`VT_UI4`).
pub const PKEY_VIDEO_FRAME_WIDTH: PROPERTYKEY = PROPERTYKEY { fmtid: windows_core::GUID::from_u128(0x64440491_4c8b_11d1_8b70_080036b11a03), pid: 3 };
/// `PKEY_Video_FrameHeight` (`VT_UI4`).
pub const PKEY_VIDEO_FRAME_HEIGHT: PROPERTYKEY = PROPERTYKEY { fmtid: windows_core::GUID::from_u128(0x64440491_4c8b_11d1_8b70_080036b11a03), pid: 4 };

const TEXT_EXTS: &[&str] = &[
    "txt", "md", "markdown", "log", "csv", "tsv", "ini", "cfg", "conf", "toml", "yaml", "yml", "json", "jsonc", "xml", "html", "htm",
    "css", "scss", "js", "mjs", "cjs", "ts", "tsx", "jsx", "rs", "c", "h", "cpp", "hpp", "cc", "cs", "java", "kt", "go", "py", "rb",
    "php", "lua", "sh", "bash", "ps1", "psm1", "bat", "cmd", "sql", "swift", "m", "r", "pl", "vb", "fs", "gradle", "properties",
    "gitignore", "gitattributes", "editorconfig", "lock", "svg", "srt", "vtt", "nfo", "reg",
];
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "heic", "heif", "avif", "jxr", "ico", "jfif"];
pub const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "mov", "webm", "avi", "wmv", "m4v", "ts", "flv", "mpg", "mpeg", "3gp"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Folder,
    Text,
    Image,
    Video,
    Other,
}

/// Preview kind from the lower-case extension.
pub fn kind_of(ext: &str, is_dir: bool) -> Kind {
    if is_dir {
        Kind::Folder
    } else if IMAGE_EXTS.contains(&ext) {
        Kind::Image
    } else if VIDEO_EXTS.contains(&ext) {
        Kind::Video
    } else if TEXT_EXTS.contains(&ext) {
        Kind::Text
    } else {
        Kind::Other
    }
}

/// Text encoding found by [`decode_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8Bom,
    Utf8,
    Utf16Le,
    Utf16Be,
    /// Not valid UTF-8 but text-like: decoded lossily.
    Ansi,
}

/// Decodes a file prefix as text, or `None` for binary data. Honors UTF-8 / UTF-16 LE / BE BOMs,
/// recognises BOM-less UTF-16 LE by its zero high bytes, and tolerates a code point cut at the
/// end of the prefix.
pub fn decode_text(bytes: &[u8]) -> Option<(String, Encoding)> {
    let utf16 = |b: &[u8], le: bool| -> String {
        let units: Vec<u16> = b.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    let (text, enc) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (String::from_utf8_lossy(rest).into_owned(), Encoding::Utf8Bom)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        (utf16(rest, true), Encoding::Utf16Le)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        (utf16(rest, false), Encoding::Utf16Be)
    } else if looks_utf16le(bytes) {
        (utf16(bytes, true), Encoding::Utf16Le)
    } else if bytes.contains(&0) {
        return None;
    } else {
        match std::str::from_utf8(bytes) {
            Ok(s) => (s.to_string(), Encoding::Utf8),
            // A sequence cut by the 64 KiB prefix is still UTF-8.
            Err(e) if e.error_len().is_none() && bytes.len() - e.valid_up_to() < 4 => {
                (String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned(), Encoding::Utf8)
            }
            Err(_) => (bytes.iter().map(|&b| b as char).collect(), Encoding::Ansi),
        }
    };
    let control = text.chars().filter(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}')).count();
    let total = text.chars().count().max(1);
    (control * 20 <= total).then_some((text, enc))
}

fn looks_utf16le(b: &[u8]) -> bool {
    let n = b.len().min(512) & !1;
    if n < 4 {
        return false;
    }
    let pairs = n / 2;
    let odd_zero = (0..pairs).filter(|i| b[i * 2 + 1] == 0).count();
    let even_zero = (0..pairs).filter(|i| b[i * 2] == 0).count();
    odd_zero * 10 >= pairs * 6 && even_zero * 10 <= pairs
}

/// Display lines: tabs expanded, long lines and line count capped.
pub fn lines_of(text: &str) -> Vec<String> {
    text.lines()
        .take(MAX_LINES)
        .map(|l| {
            let l = l.replace('\t', "    ");
            if l.chars().count() > MAX_LINE_CHARS {
                l.chars().take(MAX_LINE_CHARS).collect::<String>() + "\u{2026}"
            } else {
                l
            }
        })
        .collect()
}

/// Reads and decodes the first [`TEXT_BYTES`] of `path`.
pub fn read_text(path: &Path) -> Option<(String, Encoding, bool)> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut buf = Vec::with_capacity(TEXT_BYTES.min(len as usize));
    f.take(TEXT_BYTES as u64).read_to_end(&mut buf).ok()?;
    let (s, enc) = decode_text(&buf)?;
    Some((s, enc, len > TEXT_BYTES as u64))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoProps {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
}

impl VideoProps {
    /// `1:02:03 · 1920 × 1080`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.duration_ms > 0 {
            parts.push(format_duration(self.duration_ms));
        }
        if self.width > 0 && self.height > 0 {
            parts.push(format!("{} \u{D7} {}", self.width, self.height));
        }
        parts.join(" \u{B7} ")
    }
}

pub fn format_duration(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Duration and frame size via the shell property store (needs COM on this thread).
pub fn video_props(path: &Path) -> Option<VideoProps> {
    // SAFETY: COM call with a NUL-terminated path; every PROPVARIANT is cleared after reading.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreFromParsingName(&HSTRING::from(path.as_os_str()), None::<&IBindCtx>, GPS_BESTEFFORT).ok()?;
        let read = |key: &PROPERTYKEY| -> u64 {
            let Ok(mut pv) = store.GetValue(key) else { return 0 };
            let v = prop_u64(&pv);
            let _ = PropVariantClear(&mut pv);
            v
        };
        let p = VideoProps {
            duration_ms: read(&PKEY_MEDIA_DURATION) / 10_000,
            width: read(&PKEY_VIDEO_FRAME_WIDTH) as u32,
            height: read(&PKEY_VIDEO_FRAME_HEIGHT) as u32,
        };
        (p != VideoProps::default()).then_some(p)
    }
}

/// `VT_UI8` / `VT_UI4` payload, else 0.
fn prop_u64(pv: &PROPVARIANT) -> u64 {
    // SAFETY: the union member read matches the variant type tag.
    unsafe {
        let inner = &pv.Anonymous.Anonymous;
        if inner.vt == VT_UI8 {
            inner.Anonymous.uhVal
        } else if inner.vt == VT_UI4 {
            u64::from(inner.Anonymous.ulVal)
        } else {
            0
        }
    }
}

/// Everything the pane shows besides the thumbnail.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub path: PathBuf,
    pub gen: u64,
    pub kind: Kind,
    pub name: String,
    pub size: Option<u64>,
    pub modified: String,
    pub created: String,
    pub attributes: String,
    pub lines: Vec<String>,
    pub encoding: Option<Encoding>,
    pub truncated: bool,
    pub video: Option<VideoProps>,
    /// Items inside a folder (first level, capped at 10 000).
    pub items: Option<usize>,
}

fn attrs_text(a: u32) -> String {
    let mut v = Vec::new();
    for (bit, name) in [(0x1, "Read-only"), (0x2, "Hidden"), (0x4, "System"), (0x20, "Archive"), (0x800, "Compressed"), (0x4000, "Encrypted")] {
        if a & bit != 0 {
            v.push(name);
        }
    }
    v.join(", ")
}

/// Loads the preview of `path` (blocking; COM must be initialised for videos).
pub fn load(path: &Path, gen: u64) -> Preview {
    use std::os::windows::fs::MetadataExt;
    let md = std::fs::metadata(path).ok();
    let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
    let ext = if is_dir { String::new() } else { aether_files::listing::extension_of(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()) };
    let mut kind = kind_of(&ext, is_dir);
    let mut p = Preview {
        path: path.to_path_buf(),
        gen,
        kind,
        name: crate::model::display_name(path),
        size: md.as_ref().filter(|m| !m.is_dir()).map(|m| m.file_size()),
        modified: md.as_ref().map(|m| crate::folder::format_filetime(m.last_write_time())).unwrap_or_default(),
        created: md.as_ref().map(|m| crate::folder::format_filetime(m.creation_time())).unwrap_or_default(),
        attributes: md.as_ref().map(|m| attrs_text(m.file_attributes())).unwrap_or_default(),
        lines: Vec::new(),
        encoding: None,
        truncated: false,
        video: None,
        items: None,
    };
    match kind {
        Kind::Folder => p.items = std::fs::read_dir(path).ok().map(|r| r.take(10_000).count()),
        Kind::Video => p.video = video_props(path),
        Kind::Text | Kind::Other => {
            // Unknown extensions are sniffed: small text-like files preview as text.
            let small = p.size.is_some_and(|s| s <= 8 * 1024 * 1024);
            if kind == Kind::Text || small {
                if let Some((text, enc, truncated)) = read_text(path) {
                    kind = Kind::Text;
                    p.lines = lines_of(&text);
                    p.encoding = Some(enc);
                    p.truncated = truncated;
                }
            }
        }
        Kind::Image => {}
    }
    p.kind = kind;
    p
}

/// Loads on a worker thread (STA for the property store), sends the result and posts `notify`.
pub fn spawn(path: PathBuf, gen: u64, tx: Sender<Preview>, notify: Option<(isize, u32)>) {
    let _ = std::thread::Builder::new().name("aether-files-preview".into()).spawn(move || {
        // SAFETY: fresh thread; balanced below when the init succeeded.
        let inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        let p = load(&path, gen);
        if inited {
            // SAFETY: matches the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        let _ = tx.send(p);
        if let Some((h, msg)) = notify {
            // SAFETY: posting to a window that may be gone only fails.
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_with_and_without_bom() {
        let (s, e) = decode_text("h\u{e9}llo\nw\u{f6}rld".as_bytes()).unwrap();
        assert_eq!((s.as_str(), e), ("h\u{e9}llo\nw\u{f6}rld", Encoding::Utf8));
        let mut b = vec![0xEF, 0xBB, 0xBF];
        b.extend_from_slice("fn main() {}".as_bytes());
        assert_eq!(decode_text(&b).unwrap(), ("fn main() {}".into(), Encoding::Utf8Bom));
        // A multi-byte char cut by the 64 KiB prefix.
        let mut cut = "abc\u{20AC}".as_bytes().to_vec();
        cut.pop();
        assert_eq!(decode_text(&cut).unwrap(), ("abc".into(), Encoding::Utf8));
    }

    #[test]
    fn utf16_le_be_and_bomless_le() {
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain("Gr\u{fc}\u{df}e".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode_text(&le).unwrap(), ("Gr\u{fc}\u{df}e".into(), Encoding::Utf16Le));
        let be: Vec<u8> = [0xFE, 0xFF].into_iter().chain("\u{65e5}\u{672c}".encode_utf16().flat_map(u16::to_be_bytes)).collect();
        assert_eq!(decode_text(&be).unwrap(), ("\u{65e5}\u{672c}".into(), Encoding::Utf16Be));
        let bare: Vec<u8> = "plain utf16 text".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_text(&bare).unwrap(), ("plain utf16 text".into(), Encoding::Utf16Le));
    }

    #[test]
    fn binary_is_rejected_and_ansi_is_lossy() {
        assert!(decode_text(&[0x4D, 0x5A, 0x90, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00]).is_none(), "PE header");
        assert!(decode_text(&[1, 2, 3, 4, 5, 6, 7, 8, 65, 66]).is_none(), "control-heavy");
        let (s, e) = decode_text(b"caf\xe9 au lait").unwrap();
        assert_eq!((s.as_str(), e), ("caf\u{e9} au lait", Encoding::Ansi));
    }

    #[test]
    fn files_kinds_lines_and_durations() {
        assert_eq!(kind_of("rs", false), Kind::Text);
        assert_eq!(kind_of("jpg", false), Kind::Image);
        assert_eq!(kind_of("mkv", false), Kind::Video);
        assert_eq!(kind_of("", true), Kind::Folder);
        assert_eq!(kind_of("bin", false), Kind::Other);
        let long = "x".repeat(MAX_LINE_CHARS + 10);
        let l = lines_of(&format!("a\tb\n{long}"));
        assert_eq!(l[0], "a    b");
        assert_eq!(l[1].chars().count(), MAX_LINE_CHARS + 1);
        assert_eq!(format_duration(3_723_000), "1:02:03");
        assert_eq!(format_duration(65_000), "1:05");
        assert_eq!(VideoProps { duration_ms: 65_000, width: 1920, height: 1080 }.summary(), "1:05 \u{B7} 1920 \u{D7} 1080");

        let dir = std::env::temp_dir().join(format!("aether-explorer-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("big.log");
        std::fs::write(&big, "line\n".repeat(20_000)).unwrap();
        let p = load(&big, 4);
        assert_eq!((p.kind, p.truncated, p.gen, p.lines.len()), (Kind::Text, true, 4, MAX_LINES));
        let sniffed = dir.join("README");
        std::fs::write(&sniffed, b"plain words").unwrap();
        assert_eq!(load(&sniffed, 0).kind, Kind::Text, "extension-less text is sniffed");
        let bin = dir.join("blob.dat");
        std::fs::write(&bin, [0u8, 1, 2, 3, 0, 0, 9, 9]).unwrap();
        let b = load(&bin, 0);
        assert_eq!((b.kind, b.size), (Kind::Other, Some(8)));
        assert_eq!(load(&dir, 0).items, Some(3));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
