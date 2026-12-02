//! In-memory clipboard history (text, images, files) with privacy filtering, self-copy tagging, and clear-purge.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aether_types::{ClipboardContentKind, ClipboardEntry};

/// Maximum number of retained entries of each kind (text, image, files).
/// Default per-kind history cap; see [`ClipboardStore::set_max_entries`].
pub const MAX_ENTRIES: usize = 40;
/// Bounds accepted by [`ClipboardStore::set_max_entries`].
pub const MAX_ENTRIES_RANGE: std::ops::RangeInclusive<usize> = 1..=200;
/// Default RAM budget for images (encoded bytes plus thumbnails).
pub const DEFAULT_IMAGE_BUDGET: usize = 24 * 1024 * 1024;
/// Longest text preview, in characters.
const PREVIEW_CHARS: usize = 80;
/// Window during which a clipboard-empty event purges the most recent capture.
pub const CLEAR_PURGE_WINDOW: Duration = Duration::from_secs(120);
/// Private format registered to tag copies originated by AetherShell itself.
pub const SELF_COPY_FORMAT: &str = "AetherShell.InternalCopy";

/// Password managers & secret tools whose copies are always skipped regardless of clipboard flags.
const SENSITIVE_PROCESSES: &[&str] = &[
    "protonpass.exe",
    "proton pass.exe",
    "keepass.exe",
    "keepassxc.exe",
    "1password.exe",
    "bitwarden.exe",
    "lastpass.exe",
    "dashlane.exe",
    "roboform.exe",
    "enpass.exe",
];

pub fn is_sensitive_process(exe_name: &str) -> bool {
    let base = exe_name.rsplit(['\\', '/']).next().unwrap_or(exe_name).trim();
    SENSITIVE_PROCESSES.iter().any(|p| p.eq_ignore_ascii_case(base))
}

/// Pure privacy inspection result produced inside a single `OpenClipboard` session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardPrivacyMeta {
    pub owner_exe: Option<String>,
    pub has_self_tag: bool,
    pub has_exclude_monitor: bool,
    pub has_viewer_ignore: bool,
    /// `None` if format absent; `Some(Ok(v))` if DWORD read; `Some(Err(()))` if malformed/unreadable.
    pub can_include_history: Option<Result<u32, ()>>,
    /// `None` if format absent; `Some(Ok(v))` if DWORD read; `Some(Err(()))` if malformed/unreadable.
    pub can_upload_cloud: Option<Result<u32, ()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureVerdict {
    Allow,
    SkipSelfCopy,
    RejectSensitive,
}

impl ClipboardPrivacyMeta {
    pub fn evaluate(&self) -> CaptureVerdict {
        if self.has_self_tag {
            return CaptureVerdict::SkipSelfCopy;
        }
        if self.has_exclude_monitor || self.has_viewer_ignore {
            return CaptureVerdict::RejectSensitive;
        }
        if let Some(res) = self.can_include_history {
            match res {
                Ok(v) if v != 0 => {}
                _ => return CaptureVerdict::RejectSensitive,
            }
        }
        if let Some(res) = self.can_upload_cloud {
            match res {
                Ok(v) if v != 0 => {}
                _ => return CaptureVerdict::RejectSensitive,
            }
        }
        if let Some(ref exe) = self.owner_exe {
            if is_sensitive_process(exe) {
                return CaptureVerdict::RejectSensitive;
            }
        }
        CaptureVerdict::Allow
    }
}

/// Deduplicated clipboard history, newest first.
///
/// Images are LRU-bounded by a byte budget; each kind is capped separately, so images never push out text.
/// The store lives in RAM only and never writes to disk itself.
#[derive(Debug)]
pub struct ClipboardStore {
    /// Text-only view; mirrors the text entries of `rich` in order.
    entries: Vec<String>,
    rich: Vec<ClipboardEntry>,
    next_id: u64,
    image_budget: usize,
    /// Per-kind entry cap (text, images and files are each capped separately).
    max_entries: usize,
    persist_images_to_disk: bool,
    /// Entry the clear-purge applies to, with its capture time.
    last_capture: Option<(u64, Instant)>,
    paused: bool,
}

impl Default for ClipboardStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardStore {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            rich: Vec::new(),
            next_id: 1,
            image_budget: DEFAULT_IMAGE_BUDGET,
            max_entries: MAX_ENTRIES,
            persist_images_to_disk: false,
            last_capture: None,
            paused: false,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Whether the user opted in to an on-disk image cache (default `false`); hosts must check this
    /// before writing any captured image to disk.
    pub fn persist_images_to_disk(&self) -> bool {
        self.persist_images_to_disk
    }

    pub fn set_persist_images_to_disk(&mut self, persist: bool) {
        self.persist_images_to_disk = persist;
    }

    /// Sets the image RAM budget in bytes, evicting the oldest images over it.
    pub fn set_image_budget(&mut self, bytes: usize) {
        self.image_budget = bytes;
        self.enforce_limits();
    }

    /// Sets the per-kind history cap (clamped to [`MAX_ENTRIES_RANGE`]), evicting the oldest over it.
    pub fn set_max_entries(&mut self, max: usize) {
        self.max_entries = max.clamp(*MAX_ENTRIES_RANGE.start(), *MAX_ENTRIES_RANGE.end());
        self.enforce_limits();
    }

    /// Current per-kind history cap.
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// RAM currently held by images (encoded bytes plus thumbnails).
    pub fn image_bytes(&self) -> usize {
        self.rich.iter().map(image_cost).sum()
    }

    /// Reads the system clipboard via `arboard` (fallback helper). Prefer single-`OpenClipboard`
    /// `push_checked` from the clipboard listener lane.
    pub fn poll(&mut self) -> bool {
        if self.paused {
            return false;
        }
        let text = arboard::Clipboard::new().and_then(|mut c| c.get_text());
        match text {
            Ok(text) => self.push(text),
            Err(_) => false,
        }
    }

    fn allows(&self, source_app: &str, meta: &ClipboardPrivacyMeta) -> bool {
        !self.paused && meta.evaluate() == CaptureVerdict::Allow && !is_sensitive_process(source_app)
    }

    /// Evaluates privacy metadata and inserts `text` if allowed.
    pub fn push_checked(&mut self, text: String, meta: &ClipboardPrivacyMeta, now: Instant) -> bool {
        let source = meta.owner_exe.as_deref().map(base_name).unwrap_or_default();
        self.allows(source, meta) && self.push_at(text, source, now)
    }

    /// Records a PNG-encoded image if privacy metadata allows it.
    ///
    /// An image that alone exceeds the RAM budget is dropped, leaving existing entries untouched.
    pub fn record_image(
        &mut self,
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        thumb_bgra: Arc<[u8]>,
        source_app: &str,
        meta: &ClipboardPrivacyMeta,
    ) -> bool {
        // Checked on the raw Vec, before an oversized blob is copied into an Arc.
        if !self.allows(source_app, meta)
            || png_bytes.is_empty()
            || png_bytes.len().saturating_add(thumb_bgra.len()) > self.image_budget
        {
            return false;
        }
        self.insert(
            ClipboardEntry {
                kind: ClipboardContentKind::Image,
                preview: format!("Image {width}×{height}"),
                byte_size: png_bytes.len(),
                image_png: png_bytes.into(),
                width,
                height,
                thumb_bgra,
                source_app: source_app.to_string(),
                ..ClipboardEntry::default()
            },
            Instant::now(),
        )
    }

    /// Records a copied file list if privacy metadata allows it.
    pub fn record_files(&mut self, paths: Vec<String>, source_app: &str, meta: &ClipboardPrivacyMeta) -> bool {
        let files: Vec<String> = paths.into_iter().filter(|p| !p.trim().is_empty()).collect();
        let Some(first) = files.first() else { return false };
        if !self.allows(source_app, meta) {
            return false;
        }
        let name = base_name(first);
        let preview = match files.len() {
            1 => name.to_string(),
            n => format!("{name} (+{} more)", n - 1),
        };
        self.insert(
            ClipboardEntry {
                kind: ClipboardContentKind::Files,
                preview,
                byte_size: files.iter().map(String::len).sum(),
                files,
                source_app: source_app.to_string(),
                ..ClipboardEntry::default()
            },
            Instant::now(),
        )
    }

    /// Purges the newest entry if the clipboard was cleared within `CLEAR_PURGE_WINDOW`
    /// (protects auto-cleared passwords from password managers or browser extensions).
    pub fn on_clipboard_cleared(&mut self, now: Instant) -> bool {
        let Some((id, at)) = self.last_capture else { return false };
        if now.saturating_duration_since(at) > CLEAR_PURGE_WINDOW {
            return false;
        }
        self.last_capture = None;
        let before = self.rich.len();
        self.rich.retain(|e| e.id != id);
        self.sync_text();
        self.rich.len() != before
    }

    /// Inserts `text` at the top, moving duplicates; returns `true` if the top changed.
    pub fn push(&mut self, text: String) -> bool {
        self.push_at(text, "", Instant::now())
    }

    fn push_at(&mut self, text: String, source_app: &str, now: Instant) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        self.insert(
            ClipboardEntry {
                kind: ClipboardContentKind::Text,
                preview: text.trim_start().lines().next().unwrap_or("").chars().take(PREVIEW_CHARS).collect(),
                byte_size: text.len(),
                text: Some(text),
                source_app: source_app.to_string(),
                ..ClipboardEntry::default()
            },
            now,
        )
    }

    /// Inserts at the top, replacing an older copy of the same payload; `false` if it is already on top.
    fn insert(&mut self, mut entry: ClipboardEntry, now: Instant) -> bool {
        if self.rich.first().is_some_and(|top| same_payload(top, &entry)) {
            return false;
        }
        self.rich.retain(|e| !same_payload(e, &entry));
        entry.id = self.next_id;
        entry.captured_epoch = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.next_id += 1;
        self.last_capture = Some((entry.id, now));
        self.rich.insert(0, entry);
        self.enforce_limits();
        true
    }

    /// Applies the per-kind caps and the image budget; newest entries are kept.
    fn enforce_limits(&mut self) {
        let (mut text, mut images, mut files) = (0, 0, 0);
        let mut bytes = 0usize;
        let mut full = false;
        let (budget, cap) = (self.image_budget, self.max_entries);
        self.rich.retain(|e| match e.kind {
            ClipboardContentKind::Text => {
                text += 1;
                text <= cap
            }
            ClipboardContentKind::Files => {
                files += 1;
                files <= cap
            }
            ClipboardContentKind::Image => {
                images += 1;
                bytes = bytes.saturating_add(image_cost(e));
                // Once one image is evicted all older ones go too, keeping eviction strictly LRU.
                full |= bytes > budget || images > cap;
                !full
            }
        });
        self.sync_text();
    }

    fn sync_text(&mut self) {
        let text = || self.rich.iter().filter_map(|e| e.text.as_ref());
        if !self.entries.iter().eq(text()) {
            let next = text().cloned().collect();
            self.entries = next;
        }
    }

    /// Text history, newest first.
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Unified history of text, images and files, newest first.
    pub fn rich_entries(&self) -> &[ClipboardEntry] {
        &self.rich
    }
}

fn base_name(path: &str) -> &str {
    path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(path)
}

fn image_cost(e: &ClipboardEntry) -> usize {
    e.image_png.len().saturating_add(e.thumb_bgra.len())
}

fn same_payload(a: &ClipboardEntry, b: &ClipboardEntry) -> bool {
    a.kind == b.kind && a.text == b.text && a.files == b.files && a.image_png == b.image_png
}

/// Places `text` on the system clipboard in one `OpenClipboard` session with AetherShell's
/// `SELF_COPY_FORMAT` tag so our listener does not re-capture or duplicate it.
pub fn copy_text(text: &str) -> Result<(), String> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    const CF_UNICODETEXT_FMT: u32 = 13;

    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0);
    let byte_len = utf16.len() * 2;

    // SAFETY: Win32 clipboard sequence opens, transfers HGLOBAL ownership on SetClipboardData success, and closes.
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !opened {
            return Err("OpenClipboard failed".into());
        }
        let res = (|| {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard: {e}"))?;
            let hg = GlobalAlloc(GMEM_MOVEABLE, byte_len).map_err(|e| format!("GlobalAlloc: {e}"))?;
            let ptr = GlobalLock(hg) as *mut u16;
            if ptr.is_null() {
                let _ = GlobalFree(Some(hg));
                return Err("GlobalLock failed".into());
            }
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
            let _ = GlobalUnlock(hg);
            if SetClipboardData(CF_UNICODETEXT_FMT, Some(HANDLE(hg.0))).is_err() {
                let _ = GlobalFree(Some(hg));
                return Err("SetClipboardData(CF_UNICODETEXT) failed".into());
            }

            let tag_fmt = RegisterClipboardFormatW(&HSTRING::from(SELF_COPY_FORMAT));
            if tag_fmt != 0 {
                if let Ok(thg) = GlobalAlloc(GMEM_MOVEABLE, 4) {
                    let tp = GlobalLock(thg) as *mut u32;
                    if !tp.is_null() {
                        *tp = 1;
                        let _ = GlobalUnlock(thg);
                        if SetClipboardData(tag_fmt, Some(HANDLE(thg.0))).is_err() {
                            let _ = GlobalFree(Some(thg));
                        }
                    } else {
                        let _ = GlobalFree(Some(thg));
                    }
                }
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_meta() -> ClipboardPrivacyMeta {
        ClipboardPrivacyMeta {
            owner_exe: Some("notepad.exe".into()),
            has_self_tag: false,
            has_exclude_monitor: false,
            has_viewer_ignore: false,
            can_include_history: None,
            can_upload_cloud: None,
        }
    }

    #[test]
    fn dedupes_and_orders_newest_first() {
        let mut store = ClipboardStore::new();
        assert!(store.push("a".into()));
        assert!(store.push("b".into()));
        assert!(!store.push("b".into()));
        assert!(store.push("a".into()));
        assert_eq!(store.entries(), ["a", "b"]);
    }

    #[test]
    fn caps_at_max_and_skips_blank() {
        let mut store = ClipboardStore::new();
        assert!(!store.push("   ".into()));
        for i in 0..50 {
            store.push(i.to_string());
        }
        assert_eq!(store.entries().len(), MAX_ENTRIES);
        assert_eq!(store.entries()[0], "49");
    }

    #[test]
    fn privacy_rules_block_proton_pass_and_control_formats() {
        let mut m = clean_meta();
        assert_eq!(m.evaluate(), CaptureVerdict::Allow);

        // Proton Pass sets CanIncludeInClipboardHistory = 0 and CanUploadToCloudClipboard = 0
        m.can_include_history = Some(Ok(0));
        assert_eq!(m.evaluate(), CaptureVerdict::RejectSensitive);

        m = clean_meta();
        m.can_upload_cloud = Some(Ok(0));
        assert_eq!(m.evaluate(), CaptureVerdict::RejectSensitive);

        // Malformed / unreadable control format must fail closed
        m = clean_meta();
        m.can_include_history = Some(Err(()));
        assert_eq!(m.evaluate(), CaptureVerdict::RejectSensitive);

        m = clean_meta();
        m.has_exclude_monitor = true;
        assert_eq!(m.evaluate(), CaptureVerdict::RejectSensitive);

        m = clean_meta();
        m.has_viewer_ignore = true;
        assert_eq!(m.evaluate(), CaptureVerdict::RejectSensitive);

        m = clean_meta();
        m.owner_exe = Some(r"C:\Program Files\ProtonPass.exe".into());
        assert_eq!(m.evaluate(), CaptureVerdict::RejectSensitive);

        m = clean_meta();
        m.has_self_tag = true;
        assert_eq!(m.evaluate(), CaptureVerdict::SkipSelfCopy);
    }

    #[test]
    fn clear_purge_removes_recent_entry_within_120s_only() {
        let mut store = ClipboardStore::new();
        let t0 = Instant::now();
        assert!(store.push_checked("normal".into(), &clean_meta(), t0));
        assert!(store.push_checked("secret-from-ext".into(), &clean_meta(), t0 + Duration::from_secs(10)));
        assert!(store.on_clipboard_cleared(t0 + Duration::from_secs(60)));
        assert_eq!(store.entries(), ["normal"]);

        // Clearing much later (>120s) does not purge older entry
        let mut store2 = ClipboardStore::new();
        assert!(store2.push_checked("keep".into(), &clean_meta(), t0));
        assert!(!store2.on_clipboard_cleared(t0 + Duration::from_secs(125)));
        assert_eq!(store2.entries(), ["keep"]);
    }

    const MB: usize = 1024 * 1024;

    fn add_image(store: &mut ClipboardStore, tag: u8, len: usize) -> bool {
        store.record_image(vec![tag; len], 100, 50, Arc::from([0u8; 16]), "snip.exe", &clean_meta())
    }

    fn image_tags(store: &ClipboardStore) -> Vec<u8> {
        store.rich_entries().iter().filter_map(|e| e.image_png.first().copied()).collect()
    }

    #[test]
    fn image_budget_evicts_oldest_images_and_keeps_text() {
        let mut store = ClipboardStore::new();
        store.push("oldest text".into());
        for tag in 1..=3 {
            assert!(add_image(&mut store, tag, 10 * MB));
        }
        assert_eq!(image_tags(&store), [3, 2]);
        assert!(store.image_bytes() <= DEFAULT_IMAGE_BUDGET);
        assert_eq!(store.entries(), ["oldest text"]);
        assert_eq!(store.rich_entries().len(), 3);

        // Re-copying the older image refreshes it, so the other one is evicted next.
        assert!(add_image(&mut store, 2, 10 * MB));
        assert!(add_image(&mut store, 4, 10 * MB));
        assert_eq!(image_tags(&store), [4, 2]);

        store.set_image_budget(11 * MB);
        assert_eq!(image_tags(&store), [4]);
        store.set_image_budget(0);
        assert!(image_tags(&store).is_empty());
        assert_eq!(store.entries(), ["oldest text"]);
    }

    #[test]
    fn oversized_image_is_rejected_without_evicting() {
        let mut store = ClipboardStore::new();
        assert!(add_image(&mut store, 1, MB));
        assert!(!add_image(&mut store, 2, DEFAULT_IMAGE_BUDGET));
        assert_eq!(image_tags(&store), [1]);
        // Thumbnails count towards the budget.
        let thumb = Arc::from(vec![0u8; DEFAULT_IMAGE_BUDGET]);
        assert!(!store.record_image(vec![3], 1, 1, thumb, "snip.exe", &clean_meta()));
    }

    #[test]
    fn rich_entries_describe_every_kind_newest_first() {
        use ClipboardContentKind as K;
        let mut store = ClipboardStore::new();
        assert!(store.push_checked("hello\nworld".into(), &clean_meta(), Instant::now()));
        assert!(add_image(&mut store, 7, 64));
        let files = vec![r"C:\a\one.png".to_string(), " ".into(), r"C:\a\two.png".into()];
        assert!(store.record_files(files.clone(), "explorer.exe", &clean_meta()));
        assert!(!store.record_files(files, "explorer.exe", &clean_meta()));

        let rich = store.rich_entries();
        assert_eq!(rich.iter().map(|e| e.kind).collect::<Vec<_>>(), [K::Files, K::Image, K::Text]);
        assert_eq!(rich[0].preview, "one.png (+1 more)");
        assert_eq!(rich[0].files.len(), 2);
        assert_eq!((rich[1].width, rich[1].height, rich[1].byte_size), (100, 50, 64));
        assert_eq!(rich[2].preview, "hello");
        assert_eq!(rich[2].source_app, "notepad.exe");
        assert!(rich[0].id > rich[1].id && rich[1].id > rich[2].id);
        assert_eq!(store.entries(), ["hello\nworld"]);

        // Re-copied text returns to the top of the unified view without duplicating.
        assert!(store.push("hello\nworld".into()));
        assert_eq!(store.rich_entries()[0].kind, K::Text);
        assert_eq!(store.rich_entries().len(), 3);
    }

    #[test]
    fn privacy_rules_cover_images_and_files() {
        let mut store = ClipboardStore::new();
        let mut blocked = vec![clean_meta(); 4];
        blocked[0].has_exclude_monitor = true;
        blocked[1].can_include_history = Some(Ok(0));
        blocked[2].owner_exe = Some("KeePassXC.exe".into());
        blocked[3].has_self_tag = true;
        for meta in &blocked {
            assert!(!store.record_image(vec![1], 1, 1, Arc::from([]), "app.exe", meta));
            assert!(!store.record_files(vec!["a".into()], "app.exe", meta));
        }
        assert!(!store.record_image(vec![1], 1, 1, Arc::from([]), r"C:\x\bitwarden.exe", &clean_meta()));
        assert!(!store.record_image(Vec::new(), 1, 1, Arc::from([]), "app.exe", &clean_meta()));
        assert!(!store.record_files(Vec::new(), "app.exe", &clean_meta()));
        store.set_paused(true);
        assert!(!add_image(&mut store, 1, 8));
        assert!(!store.record_files(vec!["a".into()], "app.exe", &clean_meta()));
        assert!(store.rich_entries().is_empty());
        assert!(!store.persist_images_to_disk());
    }

    #[test]
    fn clear_purges_only_the_last_capture_of_any_kind() {
        let mut store = ClipboardStore::new();
        store.push("keep".into());
        add_image(&mut store, 1, 8);
        assert!(store.on_clipboard_cleared(Instant::now()));
        assert!(!store.on_clipboard_cleared(Instant::now()));
        assert_eq!(store.rich_entries().len(), 1);
        assert_eq!(store.entries(), ["keep"]);

        // An already evicted capture must not cost another entry.
        add_image(&mut store, 2, 8);
        store.set_image_budget(0);
        assert!(!store.on_clipboard_cleared(Instant::now()));
        assert_eq!(store.entries(), ["keep"]);
    }

    #[test]
    fn kinds_are_capped_separately() {
        let mut store = ClipboardStore::new();
        store.push("text".into());
        for i in 0..60 {
            add_image(&mut store, i, 8);
            store.record_files(vec![i.to_string()], "explorer.exe", &clean_meta());
        }
        assert_eq!(store.rich_entries().len(), 2 * MAX_ENTRIES + 1);
        assert_eq!(store.entries(), ["text"]);
    }

    #[test]
    fn max_entries_is_configurable_clamped_and_evicts_oldest() {
        let mut store = ClipboardStore::new();
        for i in 0..30 {
            store.push(i.to_string());
        }
        store.set_max_entries(5);
        assert_eq!(store.max_entries(), 5);
        assert_eq!(store.entries(), ["29", "28", "27", "26", "25"]);
        store.set_max_entries(0);
        assert_eq!(store.max_entries(), 1);
        assert_eq!(store.entries(), ["29"]);
        store.set_max_entries(10_000);
        assert_eq!(store.max_entries(), 200);
        for i in 0..250 {
            store.push(format!("n{i}"));
        }
        assert_eq!(store.entries().len(), 200);
        assert_eq!(store.entries()[0], "n249");
    }
}
