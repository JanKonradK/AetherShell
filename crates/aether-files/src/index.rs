//! Native Medium-integrity parallel file indexer replacing Voidtools Everything.
//!
//! Architecture:
//! - **Warm cache (`< 50 ms`)**: loads `%LOCALAPPDATA%\AetherShell\file-index.v1.bin` on start so
//!   Spotlight and Aether Files answer immediately before the background refresh finishes.
//! - **Phase 1 (`< 500 ms`)**: crawls user priority folders (Desktop, Documents, Downloads,
//!   Pictures, Videos, Music, OneDrive, favorite folders) with `FindFirstFileExW(FindExInfoBasic,
//!   FIND_FIRST_EX_LARGE_FETCH)` and publishes immediately.
//! - **Phase 2 (background I/O priority)**: walks fixed NTFS/FAT drives in parallel using
//!   `THREAD_MODE_BACKGROUND_BEGIN`, skipping reparse points and high-churn system/build/cache
//!   trees, then atomically persists the binary snapshot.
//! - **Live updates (`0%` idle CPU, O(delta) RAM)**: watches priority roots via
//!   `ReadDirectoryChangesW` (`FILE_NAME | DIR_NAME` only, `bWatchSubtree = TRUE`) and applies
//!   debounced mutations into a tiny incremental [`LiveOverlay`] on top of the immutable
//!   `Arc<BaseIndex>` — never cloning 600k nodes or rebuilding trigrams per file change.
//! - **Sub-5 ms lock-free queries**: compact flat arena + ASCII 64-bit char mask + flat CSR
//!   trigram inverted index (`try_reserve_exact` OOM-safe with automatic `char_mask` fallback),
//!   multi-term AND, `ext:` filtering, path matching (`\`), subtree scoping, and recency ranking.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aether_types::EverythingResult;
use parking_lot::{Mutex, RwLock};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NOTIFY_ENUM_DIR, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetDriveTypeW,
    GetLogicalDrives, ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ACTION_RENAMED_OLD_NAME, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_INFORMATION,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, OPEN_EXISTING, WIN32_FIND_DATAW,
};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::System::Threading::{
    GetCurrentThread, OpenThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    THREAD_TERMINATE,
};

const CACHE_MAGIC: &[u8; 8] = b"AETHIDX1";
const MAX_DEPTH: usize = 16;
const MAX_INDEX_ENTRIES: usize = 600_000;
const DRIVE_FIXED_TYPE: u32 = 3;
const FLAG_DIR: u8 = 1 << 0;
const FLAG_USER_PRIORITY: u8 = 1 << 1;
/// Compact the live overlay back into the base snapshot once this many live mutations accumulate.
const OVERLAY_COMPACT_THRESHOLD: usize = 2048;

/// High-churn / OS-internal directory names skipped anywhere during full-drive crawl.
const SKIP_DIR_NAMES: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "$windows.~bt",
    "$windows.~ws",
    "recovery",
    "config.msi",
    "msocache",
    "perflogs",
    "node_modules",
    ".git",
    ".hg",
    ".svn",
    "__pycache__",
    ".venv",
    "venv",
    ".mypy_cache",
    ".pytest_cache",
    ".tox",
    "gpucache",
    "code cache",
    "dawncache",
    "shadercache",
    "shader_cache",
    "dxcache",
    "glcache",
    "nv_cache",
    "crashpad",
    "crashdumps",
    "inetcache",
    "webcache",
    "cache2",
    "cacheddata",
    "blob_storage",
    "indexeddb",
    "leveldb",
    "service worker",
    "npm-cache",
    "pnpm-store",
];

/// Relative path suffixes (lowercased, backslash-separated) skipped during crawl.
const SKIP_PATH_SUFFIXES: &[&str] = &[
    r"\windows\winsxs",
    r"\windows\servicing",
    r"\windows\installer",
    r"\windows\assembly",
    r"\windows\softwaredistribution",
    r"\windows\temp",
    r"\windows\logs",
    r"\windows\prefetch",
    r"\windows\system32\driverstore",
    r"\windows\syswow64\driverstore",
    r"\programdata\package cache",
    r"\appdata\local\aethershell",
    r"\appdata\local\crashdumps",
    r"\appdata\local\temp",
    r"\appdata\local\pip",
    r"\appdata\local\microsoft\windows\inetcache",
    r"\appdata\local\microsoft\windows\webcache",
    r"\appdata\local\packages\microsoft.windows.search",
    r"\.cargo\registry",
    r"\.cargo\git",
    r"\.rustup\toolchains",
    r"\.nuget\packages",
    r"\.gradle\caches",
    r"\.m2\repository",
    r"\target\debug",
    r"\target\release",
    r"\target\incremental",
];

/// Current lifecycle phase of the native file indexer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum IndexPhase {
    Cold = 0,
    PriorityReady = 1,
    Indexing = 2,
    Ready = 3,
}

impl IndexPhase {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PriorityReady,
            2 => Self::Indexing,
            3 => Self::Ready,
            _ => Self::Cold,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cold => "Starting",
            Self::PriorityReady => "Indexing drives",
            Self::Indexing => "Refreshing",
            Self::Ready => "Ready",
        }
    }
}

/// Read-only status snapshot for Settings UI and Spotlight diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIndexStatus {
    pub phase: IndexPhase,
    pub entry_count: usize,
    pub updated_epoch: u64,
}

/// One ranked hit returned by [`FileIndex::search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHit {
    pub name: String,
    pub dir: String,
    pub full_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_epoch: u64,
    pub score: i32,
}

impl From<FileHit> for EverythingResult {
    fn from(h: FileHit) -> Self {
        Self {
            name: h.name,
            path: h.dir,
            full_path: h.full_path,
            is_dir: h.is_dir,
            size_bytes: h.size_bytes,
        }
    }
}

/// Compact per-entry metadata stored in a flat contiguous `Vec<Node>`.
#[derive(Debug, Clone, Copy)]
struct Node {
    parent: u32,
    name_off: u32,
    name_len: u16,
    lower_off: u32,
    lower_len: u16,
    ext_hash: u32,
    char_mask: u64,
    mtime: u64,
    size: u64,
    flags: u8,
}

impl Node {
    fn is_dir(self) -> bool {
        self.flags & FLAG_DIR != 0
    }

    fn is_user_priority(self) -> bool {
        self.flags & FLAG_USER_PRIORITY != 0
    }
}

/// Flat CSR (Compressed Sparse Row) trigram inverted index.
///
/// Uses exactly two contiguous allocations (zero per-trigram `Vec` slack or heap fragmentation)
/// and reserves with `try_reserve_exact` so extreme system commit pressure degrades cleanly to
/// linear `char_mask` scanning instead of OOM-aborting the shell.
#[derive(Default)]
struct TrigramIndex {
    /// Sorted by packed 24-bit ASCII trigram: `(trigram, postings_offset, postings_len)`.
    entries: Vec<(u32, u32, u32)>,
    /// Flat contiguous posting lists; each slice is sorted ascending by node index.
    postings: Vec<u32>,
}

impl TrigramIndex {
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn get(&self, tg: u32) -> Option<&[u32]> {
        let pos = self.entries.binary_search_by_key(&tg, |e| e.0).ok()?;
        let (_, off, len) = self.entries[pos];
        let s = off as usize;
        let e = s.checked_add(len as usize)?;
        self.postings.get(s..e)
    }

    /// Two-pass counting-sort builder (OOM-safe: returns empty on allocation failure).
    fn build(nodes: &[Node], lowers: &str) -> Self {
        if nodes.is_empty() {
            return Self::default();
        }
        // Pass 1: count unique trigrams per node.
        let mut counts: HashMap<u32, u32> = HashMap::new();
        let mut seen_tgs: Vec<u32> = Vec::with_capacity(32);
        let mut total_postings: usize = 0;

        for node in nodes {
            if node.parent == u32::MAX {
                continue;
            }
            let s = node.lower_off as usize;
            let e = s + node.lower_len as usize;
            let Some(lower) = lowers.get(s..e) else { continue };
            seen_tgs.clear();
            for tg in ascii_trigrams(lower) {
                if !seen_tgs.contains(&tg) {
                    seen_tgs.push(tg);
                    if let Some(c) = counts.get_mut(&tg) {
                        *c = c.saturating_add(1);
                    } else {
                        if counts.len() == counts.capacity() && counts.try_reserve(1024).is_err() {
                            return Self::default();
                        }
                        counts.insert(tg, 1);
                    }
                    total_postings = total_postings.saturating_add(1);
                }
            }
        }
        if counts.is_empty() || total_postings > u32::MAX as usize {
            return Self::default();
        }

        // Allocate CSR arrays with exact capacity (OOM-safe).
        let mut entries: Vec<(u32, u32, u32)> = Vec::new();
        if entries.try_reserve_exact(counts.len()).is_err() {
            return Self::default();
        }
        let mut postings: Vec<u32> = Vec::new();
        if postings.try_reserve_exact(total_postings).is_err() {
            return Self::default();
        }

        for (&tg, &cnt) in &counts {
            entries.push((tg, 0, cnt));
        }
        entries.sort_unstable_by_key(|e| e.0);
        let mut offset = 0u32;
        for e in &mut entries {
            e.1 = offset;
            if let Some(cursor) = counts.get_mut(&e.0) {
                *cursor = offset;
            }
            offset = offset.saturating_add(e.2);
        }
        postings.resize(total_postings, 0);

        // Pass 2: fill contiguous posting slices in ascending node order.
        for (i, node) in nodes.iter().enumerate() {
            if node.parent == u32::MAX {
                continue;
            }
            let s = node.lower_off as usize;
            let e = s + node.lower_len as usize;
            let Some(lower) = lowers.get(s..e) else { continue };
            seen_tgs.clear();
            for tg in ascii_trigrams(lower) {
                if !seen_tgs.contains(&tg) {
                    seen_tgs.push(tg);
                    if let Some(cursor) = counts.get_mut(&tg) {
                        let slot = *cursor as usize;
                        if slot < postings.len() {
                            postings[slot] = i as u32;
                            *cursor = cursor.saturating_add(1);
                        }
                    }
                }
            }
        }

        Self { entries, postings }
    }
}

/// Immutable base snapshot shared across live delta updates via `Arc` (O(1) clone).
#[derive(Default)]
struct BaseIndex {
    nodes: Vec<Node>,
    names: String,
    lowers: String,
    trigrams: TrigramIndex,
    indexed_roots: Vec<String>,
    built_epoch: u64,
}

impl BaseIndex {
    fn name_of(&self, idx: usize) -> &str {
        let n = self.nodes[idx];
        let s = n.name_off as usize;
        &self.names[s..s + n.name_len as usize]
    }

    fn lower_of(&self, idx: usize) -> &str {
        let n = self.nodes[idx];
        let s = n.lower_off as usize;
        &self.lowers[s..s + n.lower_len as usize]
    }

    fn full_path_of(&self, idx: usize) -> (String, String) {
        let mut chain = Vec::with_capacity(8);
        let mut cur = idx as u32;
        let mut guard = 0usize;
        while cur != u32::MAX && (cur as usize) < self.nodes.len() && guard < 64 {
            chain.push(cur as usize);
            cur = self.nodes[cur as usize].parent;
            guard += 1;
        }
        chain.reverse();
        let Some(&leaf_idx) = chain.last() else {
            return (String::new(), String::new());
        };
        if chain.len() == 1 {
            let root = self.name_of(leaf_idx).to_string();
            return (String::new(), root);
        }
        let mut dir = String::with_capacity(64);
        for (i, &ci) in chain[..chain.len() - 1].iter().enumerate() {
            let seg = self.name_of(ci);
            if i == 0 {
                dir.push_str(seg);
            } else {
                if !dir.ends_with('\\') {
                    dir.push('\\');
                }
                dir.push_str(seg);
            }
        }
        let leaf = self.name_of(leaf_idx);
        let mut full = String::with_capacity(dir.len() + leaf.len() + 1);
        full.push_str(&dir);
        if !full.is_empty() && !full.ends_with('\\') {
            full.push('\\');
        }
        full.push_str(leaf);
        (dir, full)
    }

    fn full_lower_of(&self, idx: usize) -> String {
        let mut chain = Vec::with_capacity(8);
        let mut cur = idx as u32;
        let mut guard = 0usize;
        while cur != u32::MAX && (cur as usize) < self.nodes.len() && guard < 64 {
            chain.push(cur as usize);
            cur = self.nodes[cur as usize].parent;
            guard += 1;
        }
        chain.reverse();
        let mut out = String::with_capacity(64);
        for (i, &ci) in chain.iter().enumerate() {
            let seg = self.lower_of(ci);
            if i > 0 && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(seg);
        }
        out
    }

    fn narrow_candidates(&self, parsed: &ParsedQuery) -> Option<Vec<u32>> {
        if self.trigrams.is_empty() {
            return None;
        }
        let mut lists: Vec<&[u32]> = Vec::new();
        for term in &parsed.name_terms {
            for tg in ascii_trigrams(term) {
                let Some(posting) = self.trigrams.get(tg) else {
                    // Index is populated and this required ASCII trigram has zero entries.
                    return Some(Vec::new());
                };
                if posting.is_empty() {
                    return Some(Vec::new());
                }
                lists.push(posting);
            }
        }
        if lists.is_empty() {
            return None;
        }
        lists.sort_unstable_by_key(|l| l.len());
        // If even the rarest trigram hits > 40% of the index, linear char_mask scan is faster.
        if lists[0].len() * 5 > self.nodes.len() * 2 && lists.len() == 1 {
            return None;
        }
        let mut acc = lists[0].to_vec();
        for other in lists.iter().skip(1).take(4) {
            acc = intersect_sorted(&acc, other);
            if acc.is_empty() {
                break;
            }
        }
        Some(acc)
    }
}

/// One live-added or updated filesystem entry layered over [`BaseIndex`].
#[derive(Debug, Clone)]
struct LiveEntry {
    name: String,
    dir: String,
    full_path: String,
    lower_name: String,
    full_lower: String,
    ext_hash: u32,
    char_mask: u64,
    mtime: u64,
    size: u64,
    flags: u8,
}

impl LiveEntry {
    fn is_dir(&self) -> bool {
        self.flags & FLAG_DIR != 0
    }

    fn is_user_priority(&self) -> bool {
        self.flags & FLAG_USER_PRIORITY != 0
    }
}

/// Lightweight live delta overlay applied in O(deltas) without cloning [`BaseIndex`].
#[derive(Default, Clone)]
struct LiveOverlay {
    /// Normalized lowercase full path -> live added/updated entry.
    added: HashMap<String, LiveEntry>,
    /// Normalized lowercase full paths removed from `base`.
    removed: HashSet<String>,
    /// Normalized lowercase removed directory prefixes (each ending with `\`).
    removed_dirs: Vec<String>,
}

impl LiveOverlay {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.removed_dirs.is_empty()
    }

    fn change_count(&self) -> usize {
        self.added.len() + self.removed.len()
    }

    /// True if a `base` node at `full_lower` has been removed or superseded by a live entry.
    fn shadows_base(&self, full_lower: &str) -> bool {
        self.removed.contains(full_lower)
            || self.added.contains_key(full_lower)
            || self.removed_dirs.iter().any(|p| full_lower.starts_with(p))
    }

    fn apply_removed(&mut self, path: &Path) {
        let key = normalize_dir_str(&path.to_string_lossy());
        if key.is_empty() {
            return;
        }
        let prefix = format!("{key}\\");
        self.added.remove(&key);
        self.added.retain(|k, _| !k.starts_with(&prefix));
        self.removed.insert(key);
        if !self.removed_dirs.iter().any(|p| p == &prefix) {
            self.removed_dirs.push(prefix);
        }
    }

    fn apply_upserted(&mut self, path: &Path, user_prefixes: &[String]) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            self.apply_removed(path);
            return;
        };
        if meta.file_type().is_symlink() {
            return;
        }
        let Some(name_os) = path.file_name() else { return };
        let name = name_os.to_string_lossy().into_owned();
        if name.is_empty() {
            return;
        }
        let raw_full = path.to_string_lossy().replace('/', "\\");
        let full_path = trim_trailing_slash(&raw_full).to_string();
        let dir = path
            .parent()
            .map(|p| {
                let s = p.to_string_lossy().replace('/', "\\");
                let t = trim_trailing_slash(&s);
                if t.ends_with(':') { format!("{t}\\") } else { t.to_string() }
            })
            .unwrap_or_default();
        let full_lower = normalize_dir_str(&full_path);
        let lower_name = name.to_lowercase();
        let is_dir = meta.is_dir();
        let size = if is_dir { 0 } else { meta.len() };
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let user_pri = user_prefixes.iter().any(|p| path_under_root(&full_lower, p));
        let mut flags = 0u8;
        if is_dir {
            flags |= FLAG_DIR;
        }
        if user_pri {
            flags |= FLAG_USER_PRIORITY;
        }
        let ext_hash = if is_dir { 0 } else { ext_hash_of(&lower_name) };
        let char_mask = char_mask_of(&lower_name);
        self.removed.remove(&full_lower);
        self.added.insert(
            full_lower.clone(),
            LiveEntry {
                name,
                dir,
                full_path,
                lower_name,
                full_lower,
                ext_hash,
                char_mask,
                mtime,
                size,
                flags,
            },
        );
    }
}

/// Immutable searchable snapshot of indexed filesystem entries.
#[derive(Default)]
pub struct FileIndex {
    base: Arc<BaseIndex>,
    overlay: LiveOverlay,
}

impl FileIndex {
    pub fn len(&self) -> usize {
        self.base.nodes.len().saturating_sub(self.overlay.removed.len()) + self.overlay.added.len()
    }

    pub fn is_empty(&self) -> bool {
        self.base.nodes.is_empty() && self.overlay.added.is_empty()
    }

    /// True if `dir` is equal to or inside one of the indexed roots.
    pub fn covers_dir(&self, dir: &Path) -> bool {
        if self.is_empty() {
            return false;
        }
        let norm = normalize_dir_str(&dir.to_string_lossy());
        self.base.indexed_roots.iter().any(|root| path_under_root(&norm, root))
    }

    /// Searches indexed files and folders.
    ///
    /// Supports:
    /// - Multi-term AND (`invoice 2025`)
    /// - Extension filters (`ext:pdf`, `ext:png;jpg`)
    /// - Path fragments (`projects\aether` or `docs/spec`)
    /// - Optional `scope_dir` subtree restriction (for Aether Files)
    pub fn search(&self, raw_query: &str, scope_dir: Option<&Path>, limit: usize) -> Vec<FileHit> {
        let parsed = ParsedQuery::parse(raw_query);
        if parsed.is_empty() || self.is_empty() || limit == 0 {
            return Vec::new();
        }
        let scope_norm = scope_dir.map(|p| normalize_dir_str(&p.to_string_lossy()));
        let now = unix_now();
        let has_overlay = !self.overlay.is_empty();

        // Candidate selection from base CSR trigrams.
        let candidates = self.base.narrow_candidates(&parsed);

        enum MatchRef<'a> {
            Base(usize),
            Live(&'a LiveEntry),
        }

        let mut scored: Vec<(i32, u64, MatchRef<'_>)> = Vec::new();
        let mut eval_base = |idx: usize| {
            let node = self.base.nodes[idx];
            if node.parent == u32::MAX {
                return;
            }
            if !parsed.ext_hashes.is_empty() && (node.is_dir() || !parsed.ext_hashes.contains(&node.ext_hash)) {
                return;
            }
            if (node.char_mask & parsed.name_mask) != parsed.name_mask {
                return;
            }
            let lower_name = self.base.lower_of(idx);
            let mut score = 0i32;
            for term in &parsed.name_terms {
                let Some(pos) = lower_name.find(term.as_str()) else {
                    return;
                };
                score += match_term_score(lower_name, term, pos, node.is_dir());
            }
            let mut cached_full_lower: Option<String> = None;
            if !parsed.path_terms.is_empty() || scope_norm.is_some() {
                let full_lower = self.base.full_lower_of(idx);
                if let Some(scope) = &scope_norm {
                    if !path_strictly_under(&full_lower, scope) {
                        return;
                    }
                }
                for pterm in &parsed.path_terms {
                    if !full_lower.contains(pterm.as_str()) {
                        return;
                    }
                    score += 120;
                }
                cached_full_lower = Some(full_lower);
            }
            if has_overlay {
                let full_lower = cached_full_lower.unwrap_or_else(|| self.base.full_lower_of(idx));
                if self.overlay.shadows_base(&full_lower) {
                    return;
                }
            }
            if parsed.name_terms.is_empty() {
                score += 200;
            }
            if node.is_user_priority() {
                score += 200;
            }
            score += recency_boost(now, node.mtime);
            if !node.is_dir() {
                score += 10;
            }
            score -= (lower_name.len().min(80) / 4) as i32;
            scored.push((score, node.mtime, MatchRef::Base(idx)));
        };

        match candidates {
            Some(list) => {
                for idx in list {
                    eval_base(idx as usize);
                }
            }
            None => {
                for idx in 0..self.base.nodes.len() {
                    eval_base(idx);
                }
            }
        }

        // Also scan tiny live overlay entries (typically 0..500 items, < 0.05 ms).
        for entry in self.overlay.added.values() {
            if !parsed.ext_hashes.is_empty() && (entry.is_dir() || !parsed.ext_hashes.contains(&entry.ext_hash)) {
                continue;
            }
            if (entry.char_mask & parsed.name_mask) != parsed.name_mask {
                continue;
            }
            let mut score = 0i32;
            let mut ok = true;
            for term in &parsed.name_terms {
                let Some(pos) = entry.lower_name.find(term.as_str()) else {
                    ok = false;
                    break;
                };
                score += match_term_score(&entry.lower_name, term, pos, entry.is_dir());
            }
            if !ok {
                continue;
            }
            if let Some(scope) = &scope_norm {
                if !path_strictly_under(&entry.full_lower, scope) {
                    continue;
                }
            }
            for pterm in &parsed.path_terms {
                if !entry.full_lower.contains(pterm.as_str()) {
                    ok = false;
                    break;
                }
                score += 120;
            }
            if !ok {
                continue;
            }
            if parsed.name_terms.is_empty() {
                score += 200;
            }
            if entry.is_user_priority() {
                score += 200;
            }
            score += recency_boost(now, entry.mtime);
            if !entry.is_dir() {
                score += 10;
            }
            score -= (entry.lower_name.len().min(80) / 4) as i32;
            scored.push((score, entry.mtime, MatchRef::Live(entry)));
        }

        let keep = (limit * 2).min(scored.len());
        if keep < scored.len() {
            scored.select_nth_unstable_by(keep, |a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            scored.truncate(keep);
        }
        scored.sort_unstable_by(|a, b| {
            let na = match a.2 {
                MatchRef::Base(idx) => self.base.lower_of(idx),
                MatchRef::Live(e) => e.lower_name.as_str(),
            };
            let nb = match b.2 {
                MatchRef::Base(idx) => self.base.lower_of(idx),
                MatchRef::Live(e) => e.lower_name.as_str(),
            };
            b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| na.cmp(nb))
        });

        let mut seen = HashSet::with_capacity(limit);
        let mut out = Vec::with_capacity(limit.min(scored.len()));
        for (score, _, item) in scored {
            match item {
                MatchRef::Base(idx) => {
                    let (dir, full_path) = self.base.full_path_of(idx);
                    let key = full_path.to_ascii_lowercase();
                    if !seen.insert(key) {
                        continue;
                    }
                    let node = self.base.nodes[idx];
                    out.push(FileHit {
                        name: self.base.name_of(idx).to_string(),
                        dir,
                        full_path,
                        is_dir: node.is_dir(),
                        size_bytes: node.size,
                        modified_epoch: node.mtime,
                        score,
                    });
                }
                MatchRef::Live(entry) => {
                    if !seen.insert(entry.full_lower.clone()) {
                        continue;
                    }
                    out.push(FileHit {
                        name: entry.name.clone(),
                        dir: entry.dir.clone(),
                        full_path: entry.full_path.clone(),
                        is_dir: entry.is_dir(),
                        size_bytes: entry.size,
                        modified_epoch: entry.mtime,
                        score,
                    });
                }
            }
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    /// Serializes this index's base snapshot into an atomic binary cache file (`file-index.v1.bin`).
    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let pid = std::process::id();
        let tmp = path.with_extension(format!("bin.tmp.{pid}"));
        let write_res = (|| -> std::io::Result<()> {
            let file = fs::File::create(&tmp)?;
            let mut w = BufWriter::with_capacity(64 * 1024, file);
            w.write_all(CACHE_MAGIC)?;
            w.write_all(&self.base.built_epoch.to_le_bytes())?;
            w.write_all(&(self.base.indexed_roots.len() as u32).to_le_bytes())?;
            for r in &self.base.indexed_roots {
                let b = r.as_bytes();
                w.write_all(&(b.len() as u32).to_le_bytes())?;
                w.write_all(b)?;
            }
            w.write_all(&(self.base.names.len() as u32).to_le_bytes())?;
            w.write_all(self.base.names.as_bytes())?;
            w.write_all(&(self.base.lowers.len() as u32).to_le_bytes())?;
            w.write_all(self.base.lowers.as_bytes())?;
            w.write_all(&(self.base.nodes.len() as u32).to_le_bytes())?;
            for n in &self.base.nodes {
                w.write_all(&n.parent.to_le_bytes())?;
                w.write_all(&n.name_off.to_le_bytes())?;
                w.write_all(&n.name_len.to_le_bytes())?;
                w.write_all(&n.lower_off.to_le_bytes())?;
                w.write_all(&n.lower_len.to_le_bytes())?;
                w.write_all(&n.ext_hash.to_le_bytes())?;
                w.write_all(&n.char_mask.to_le_bytes())?;
                w.write_all(&n.mtime.to_le_bytes())?;
                w.write_all(&n.size.to_le_bytes())?;
                w.write_all(&[n.flags])?;
            }
            w.flush()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// Loads a previously persisted snapshot and builds the flat CSR trigram table (`< 50 ms`).
    /// OOM-safe: uses fallible `try_reserve_exact` so a large cache under memory pressure returns
    /// `None` instead of aborting the process.
    pub fn load_from_path(path: &Path) -> Option<Self> {
        let file = fs::File::open(path).ok()?;
        let mut r = BufReader::with_capacity(64 * 1024, file);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).ok()?;
        if &magic != CACHE_MAGIC {
            return None;
        }
        let built_epoch = read_u64(&mut r)?;
        let root_count = read_u32(&mut r)? as usize;
        if root_count > 512 {
            return None;
        }
        let mut indexed_roots = Vec::with_capacity(root_count);
        for _ in 0..root_count {
            let len = read_u32(&mut r)? as usize;
            if len > 4096 {
                return None;
            }
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf).ok()?;
            indexed_roots.push(String::from_utf8(buf).ok()?);
        }
        let names_len = read_u32(&mut r)? as usize;
        if names_len > 128 * 1024 * 1024 {
            return None;
        }
        let mut names_buf = Vec::new();
        names_buf.try_reserve_exact(names_len).ok()?;
        names_buf.resize(names_len, 0);
        r.read_exact(&mut names_buf).ok()?;
        let names = String::from_utf8(names_buf).ok()?;

        let lowers_len = read_u32(&mut r)? as usize;
        if lowers_len > 128 * 1024 * 1024 {
            return None;
        }
        let mut lowers_buf = Vec::new();
        lowers_buf.try_reserve_exact(lowers_len).ok()?;
        lowers_buf.resize(lowers_len, 0);
        r.read_exact(&mut lowers_buf).ok()?;
        let lowers = String::from_utf8(lowers_buf).ok()?;

        let node_count = read_u32(&mut r)? as usize;
        if node_count > MAX_INDEX_ENTRIES + 4096 {
            return None;
        }
        let mut nodes = Vec::new();
        nodes.try_reserve_exact(node_count).ok()?;
        for _ in 0..node_count {
            let parent = read_u32(&mut r)?;
            let name_off = read_u32(&mut r)?;
            let name_len = read_u16(&mut r)?;
            let lower_off = read_u32(&mut r)?;
            let lower_len = read_u16(&mut r)?;
            let ext_hash = read_u32(&mut r)?;
            let char_mask = read_u64(&mut r)?;
            let mtime = read_u64(&mut r)?;
            let size = read_u64(&mut r)?;
            let mut f = [0u8; 1];
            r.read_exact(&mut f).ok()?;
            // Bounds-check string slices so a truncated/corrupt cache can never panic.
            let ns = name_off as usize;
            let ne = ns.checked_add(name_len as usize)?;
            let ls = lower_off as usize;
            let le = ls.checked_add(lower_len as usize)?;
            if ne > names.len()
                || le > lowers.len()
                || !names.is_char_boundary(ns)
                || !names.is_char_boundary(ne)
                || !lowers.is_char_boundary(ls)
                || !lowers.is_char_boundary(le)
            {
                return None;
            }
            nodes.push(Node {
                parent,
                name_off,
                name_len,
                lower_off,
                lower_len,
                ext_hash,
                char_mask,
                mtime,
                size,
                flags: f[0],
            });
        }
        let trigrams = TrigramIndex::build(&nodes, &lowers);
        Some(Self {
            base: Arc::new(BaseIndex {
                nodes,
                names,
                lowers,
                trigrams,
                indexed_roots,
                built_epoch,
            }),
            overlay: LiveOverlay::default(),
        })
    }

    /// Applies a batch of live filesystem deltas in O(deltas) memory & time by sharing `base`
    /// via `Arc` and updating only the small [`LiveOverlay`].
    fn with_deltas(&self, deltas: &[FsDelta], user_prefixes: &[String]) -> Self {
        let mut overlay = self.overlay.clone();
        for d in deltas {
            match d {
                FsDelta::Removed(path) => overlay.apply_removed(path),
                FsDelta::Upserted(path) => overlay.apply_upserted(path, user_prefixes),
            }
        }
        Self { base: Arc::clone(&self.base), overlay }
    }

    /// Merges the accumulated [`LiveOverlay`] into a compacted [`BaseIndex`] without ever building
    /// a 600k-entry `HashMap<String, u32>`.
    fn compact_overlay(&self, user_prefixes: &[String]) -> Self {
        if self.overlay.is_empty() {
            return Self { base: Arc::clone(&self.base), overlay: LiveOverlay::default() };
        }
        let mut b = IndexBuilder::new(user_prefixes.to_vec());
        // Stream live base nodes in topological parent-before-child order, filtering against the
        // tiny overlay instead of hashing all 600k base paths.
        let mut remap = vec![u32::MAX; self.base.nodes.len()];
        for (i, n) in self.base.nodes.iter().enumerate() {
            if n.parent != u32::MAX && remap.get(n.parent as usize).copied().unwrap_or(u32::MAX) == u32::MAX {
                continue;
            }
            let full_lower = self.base.full_lower_of(i);
            if self.overlay.shadows_base(&full_lower) {
                continue;
            }
            let new_parent = if n.parent == u32::MAX { u32::MAX } else { remap[n.parent as usize] };
            let name = self.base.name_of(i);
            let new_id = if n.is_dir() {
                if new_parent == u32::MAX {
                    let id = b.push_node(u32::MAX, name, true, 0, n.mtime, false);
                    b.dir_to_idx.insert(normalize_dir_str(&full_lower), id);
                    id
                } else {
                    b.push_child(new_parent, name, true, 0, n.mtime, &normalize_dir_str(&full_lower))
                }
            } else {
                b.push_node(new_parent, name, false, n.size, n.mtime, n.is_user_priority())
            };
            remap[i] = new_id;
        }
        drop(remap);
        // Append live overlay additions (directories first so children resolve their parent).
        let mut live_dirs: Vec<&LiveEntry> = self.overlay.added.values().filter(|e| e.is_dir()).collect();
        live_dirs.sort_unstable_by_key(|e| e.full_lower.len());
        for e in live_dirs {
            let parent_id = Path::new(&e.full_path).parent().map(|p| b.ensure_root(p)).unwrap_or(u32::MAX);
            b.push_child(parent_id, &e.name, true, 0, e.mtime, &e.full_lower);
        }
        for e in self.overlay.added.values().filter(|e| !e.is_dir()) {
            let Some(parent) = Path::new(&e.full_path).parent() else { continue };
            let parent_id = b.ensure_root(parent);
            b.push_child(parent_id, &e.name, false, e.size, e.mtime, &e.full_lower);
        }
        b.finish(self.base.indexed_roots.clone())
    }
}

/// Mutable builder for assembling a [`FileIndex`] from crawled roots.
///
/// Tracks only directories in `dir_to_idx` (~5% of total entries) so crawling 600k files does not
/// allocate a 600k-entry `HashMap<String, u32>`.
pub struct IndexBuilder {
    nodes: Vec<Node>,
    names: String,
    lowers: String,
    /// Normalized lowercase directory path -> node index (directories only).
    dir_to_idx: HashMap<String, u32>,
    user_prefixes: Vec<String>,
}

impl IndexBuilder {
    pub fn new(user_prefixes: Vec<String>) -> Self {
        Self {
            nodes: Vec::with_capacity(4096),
            names: String::with_capacity(64 * 1024),
            lowers: String::with_capacity(64 * 1024),
            dir_to_idx: HashMap::with_capacity(1024),
            user_prefixes,
        }
    }

    /// Adds a root directory (e.g. `C:\` or `C:\Users\me\Documents`) and returns its node index.
    pub fn ensure_root(&mut self, path: &Path) -> u32 {
        let raw = path.to_string_lossy().replace('/', "\\");
        let trimmed = trim_trailing_slash(&raw);
        let key = trimmed.to_ascii_lowercase();
        if let Some(&id) = self.dir_to_idx.get(&key) {
            return id;
        }
        // If it has a parent directory (e.g. `C:\Users\me\Desktop`), chain parents up to drive root.
        if let Some(parent_path) = Path::new(trimmed).parent().filter(|p| !p.as_os_str().is_empty()) {
            let parent_owned = parent_path.to_string_lossy().replace('/', "\\");
            let parent_raw = trim_trailing_slash(&parent_owned);
            if !parent_raw.eq_ignore_ascii_case(trimmed) {
                let parent_id = self.ensure_root(Path::new(parent_raw));
                let leaf = Path::new(trimmed)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| trimmed.to_string());
                return self.push_child(parent_id, &leaf, true, 0, 0, &key);
            }
        }
        // Drive / top root node.
        let display = if trimmed.ends_with(':') { format!("{trimmed}\\") } else { trimmed.to_string() };
        let id = self.push_node(u32::MAX, &display, true, 0, 0, false);
        self.dir_to_idx.insert(key, id);
        id
    }

    pub fn push_child(
        &mut self,
        parent: u32,
        name: &str,
        is_dir: bool,
        size: u64,
        mtime: u64,
        full_lower_key: &str,
    ) -> u32 {
        if is_dir {
            if let Some(&existing) = self.dir_to_idx.get(full_lower_key) {
                let i = existing as usize;
                if i < self.nodes.len() {
                    self.nodes[i].mtime = mtime;
                    return existing;
                }
            }
        }
        let user_pri = self.user_prefixes.iter().any(|p| path_under_root(full_lower_key, p));
        let id = self.push_node(parent, name, is_dir, size, mtime, user_pri);
        if is_dir {
            self.dir_to_idx.insert(full_lower_key.to_string(), id);
        }
        id
    }

    fn push_node(&mut self, parent: u32, name: &str, is_dir: bool, size: u64, mtime: u64, user_pri: bool) -> u32 {
        let lower = name.to_lowercase();
        let name_slice = truncate_utf8(name, u16::MAX as usize);
        let lower_slice = truncate_utf8(&lower, u16::MAX as usize);
        // Guard u32 arena offsets against theoretical overflow.
        let (name_off, name_len) = if self.names.len().checked_add(name_slice.len()).is_some_and(|n| n <= u32::MAX as usize) {
            let off = self.names.len() as u32;
            self.names.push_str(name_slice);
            (off, name_slice.len() as u16)
        } else {
            (0, 0)
        };
        let (lower_off, lower_len) = if self.lowers.len().checked_add(lower_slice.len()).is_some_and(|n| n <= u32::MAX as usize) {
            let off = self.lowers.len() as u32;
            self.lowers.push_str(lower_slice);
            (off, lower_slice.len() as u16)
        } else {
            (0, 0)
        };
        let ext_hash = if is_dir { 0 } else { ext_hash_of(lower_slice) };
        let char_mask = char_mask_of(lower_slice);
        let mut flags = 0u8;
        if is_dir {
            flags |= FLAG_DIR;
        }
        if user_pri {
            flags |= FLAG_USER_PRIORITY;
        }
        let id = self.nodes.len() as u32;
        self.nodes.push(Node {
            parent,
            name_off,
            name_len,
            lower_off,
            lower_len,
            ext_hash,
            char_mask,
            mtime,
            size,
            flags,
        });
        id
    }

    /// Drops builder maps first, shrinks string/node slack, and builds the flat CSR trigram table.
    pub fn finish(mut self, indexed_roots: Vec<String>) -> FileIndex {
        // Release directory dedupe map before building CSR trigrams to minimize peak commit.
        drop(self.dir_to_idx);
        drop(self.user_prefixes);
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
        self.lowers.shrink_to_fit();
        let trigrams = TrigramIndex::build(&self.nodes, &self.lowers);
        FileIndex {
            base: Arc::new(BaseIndex {
                nodes: self.nodes,
                names: self.names,
                lowers: self.lowers,
                trigrams,
                indexed_roots,
                built_epoch: unix_now(),
            }),
            overlay: LiveOverlay::default(),
        }
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// ---------- Fast Win32 FindFirstFileExW crawler ----------

/// Crawls `root` recursively (iterative stack) into `builder` using
/// `FindFirstFileExW(FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)`.
/// Never follows reparse points/junctions and respects `stop`, `MAX_DEPTH`, and `max_entries`.
pub fn crawl_root_into(
    root: &Path,
    builder: &mut IndexBuilder,
    stop: &AtomicBool,
    max_entries: usize,
    extra_skip_roots: &[String],
) {
    if !root.is_dir() || stop.load(Ordering::Acquire) {
        return;
    }
    let root_id = builder.ensure_root(root);
    let root_norm = normalize_dir_str(&root.to_string_lossy());
    let mut stack: Vec<(u32, String, String, usize)> = vec![(
        root_id,
        trim_trailing_slash(&root.to_string_lossy().replace('/', "\\")).to_string(),
        root_norm,
        0,
    )];

    while let Some((dir_id, dir_path, dir_lower, depth)) = stack.pop() {
        if stop.load(Ordering::Acquire) || builder.nodes.len() >= max_entries {
            break;
        }
        let pattern = if dir_path.ends_with('\\') {
            format!("{dir_path}*")
        } else {
            format!("{dir_path}\\*")
        };
        let pattern_w = HSTRING::from(&pattern);
        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: `pattern_w` is NUL-terminated; handle closed with `FindClose` before loop exits.
        let handle = unsafe {
            FindFirstFileExW(
                PCWSTR(pattern_w.as_ptr()),
                FindExInfoBasic,
                (&mut data as *mut WIN32_FIND_DATAW).cast(),
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        let Ok(handle) = handle else {
            continue;
        };
        if handle == INVALID_HANDLE_VALUE {
            continue;
        }

        loop {
            if stop.load(Ordering::Acquire) || builder.nodes.len() >= max_entries {
                break;
            }
            let name_len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
            let name = String::from_utf16_lossy(&data.cFileName[..name_len]);
            if name != "." && name != ".." && !name.is_empty() {
                let attrs = data.dwFileAttributes;
                let is_reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
                let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
                let name_lower = name.to_lowercase();
                let child_lower = if dir_lower.ends_with('\\') {
                    format!("{dir_lower}{name_lower}")
                } else {
                    format!("{dir_lower}\\{name_lower}")
                };
                if is_dir {
                    let skip = is_reparse
                        || should_skip_dir(&name_lower, &child_lower)
                        || extra_skip_roots.iter().any(|s| s == &child_lower);
                    if !skip {
                        let mtime = filetime_to_unix(data.ftLastWriteTime.dwLowDateTime, data.ftLastWriteTime.dwHighDateTime);
                        let child_id = builder.push_child(dir_id, &name, true, 0, mtime, &child_lower);
                        if depth + 1 < MAX_DEPTH {
                            let child_path = if dir_path.ends_with('\\') {
                                format!("{dir_path}{name}")
                            } else {
                                format!("{dir_path}\\{name}")
                            };
                            stack.push((child_id, child_path, child_lower, depth + 1));
                        }
                    }
                } else {
                    let size = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
                    let mtime = filetime_to_unix(data.ftLastWriteTime.dwLowDateTime, data.ftLastWriteTime.dwHighDateTime);
                    builder.push_child(dir_id, &name, false, size, mtime, &child_lower);
                }
            }
            // SAFETY: valid active search handle.
            let more = unsafe { FindNextFileW(handle, &mut data) }.is_ok();
            if !more {
                break;
            }
        }
        // SAFETY: balances `FindFirstFileExW`.
        unsafe {
            let _ = FindClose(handle);
        }
    }
}

fn should_skip_dir(name_lower: &str, full_lower: &str) -> bool {
    if SKIP_DIR_NAMES.contains(&name_lower) {
        return true;
    }
    SKIP_PATH_SUFFIXES.iter().any(|s| full_lower.ends_with(s))
}

/// Enumerates all fixed local drive roots (`C:\`, `D:\`, ...).
pub fn fixed_drives() -> Vec<PathBuf> {
    let mut out = Vec::new();
    // SAFETY: stateless bitmask query.
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let w = HSTRING::from(&root);
        // SAFETY: NUL-terminated root path.
        if unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } == DRIVE_FIXED_TYPE {
            out.push(PathBuf::from(root));
        }
    }
    out
}

/// User priority folders crawled first (`< 500 ms`) and boosted in search ranking.
pub fn user_priority_roots(extra_favorites: &[String]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.is_dir() {
            return;
        }
        let key = normalize_dir_str(&p.to_string_lossy());
        if !roots.iter().any(|e| normalize_dir_str(&e.to_string_lossy()) == key) {
            roots.push(p);
        }
    };
    for p in [
        dirs::desktop_dir(),
        dirs::document_dir(),
        dirs::download_dir(),
        dirs::picture_dir(),
        dirs::video_dir(),
        dirs::audio_dir(),
    ]
    .into_iter()
    .flatten()
    {
        push_unique(p);
    }
    for var in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Some(p) = std::env::var_os(var).map(PathBuf::from) {
            push_unique(p);
        }
    }
    for fav in extra_favorites {
        let t = fav.trim();
        if !t.is_empty() {
            push_unique(PathBuf::from(t));
        }
    }
    roots
}

/// Default on-disk cache path: `%LOCALAPPDATA%\AetherShell\file-index.v1.bin`.
pub fn default_cache_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("AetherShell").join("file-index.v1.bin"))
}

// ---------- Live Watch & Lock-Free Handle ----------

#[derive(Debug, Clone)]
enum FsDelta {
    Upserted(PathBuf),
    Removed(PathBuf),
}

struct WatchSlot {
    thread_id: u32,
}

struct ReadonlyCacheState {
    path: PathBuf,
    last_mtime: Option<SystemTime>,
    last_checked: Option<Instant>,
}

struct IndexInner {
    snapshot: RwLock<Arc<FileIndex>>,
    phase: AtomicU8,
    entry_count: AtomicU64,
    updated_epoch: AtomicU64,
    stop: Arc<AtomicBool>,
    rescan_flag: AtomicBool,
    favorites: Mutex<Vec<String>>,
    watchers: Mutex<Vec<WatchSlot>>,
    readonly_cache: Option<Mutex<ReadonlyCacheState>>,
}

/// Cloneable, lock-free handle to the native file index.
///
/// Queries clone an `Arc<FileIndex>` under a nanosecond read lock and run completely outside any
/// worker or launcher engine mutex.
#[derive(Clone)]
pub struct FileIndexHandle {
    inner: Arc<IndexInner>,
}

impl FileIndexHandle {
    /// Starts the background indexer + live watcher with optional `favorite_folders`.
    pub fn start(favorites: Vec<String>) -> Self {
        let inner = Arc::new(IndexInner {
            snapshot: RwLock::new(Arc::new(FileIndex::default())),
            phase: AtomicU8::new(IndexPhase::Cold as u8),
            entry_count: AtomicU64::new(0),
            updated_epoch: AtomicU64::new(0),
            stop: Arc::new(AtomicBool::new(false)),
            rescan_flag: AtomicBool::new(false),
            favorites: Mutex::new(favorites),
            watchers: Mutex::new(Vec::new()),
            readonly_cache: None,
        });
        let handle = Self { inner: inner.clone() };
        let _ = std::thread::Builder::new()
            .name("aether-file-index".into())
            .stack_size(1024 * 1024)
            .spawn(move || run_indexer_loop(inner));
        handle
    }

    /// Creates a read-only cache-backed handle for child role processes (e.g. Aether Files):
    /// lazily loads and refreshes from `cache_path` without spawning crawlers or live watchers,
    /// and never writes to the cache file.
    pub fn start_readonly_at(cache_path: Option<PathBuf>) -> Self {
        let inner = Arc::new(IndexInner {
            snapshot: RwLock::new(Arc::new(FileIndex::default())),
            phase: AtomicU8::new(IndexPhase::Cold as u8),
            entry_count: AtomicU64::new(0),
            updated_epoch: AtomicU64::new(0),
            stop: Arc::new(AtomicBool::new(true)),
            rescan_flag: AtomicBool::new(false),
            favorites: Mutex::new(Vec::new()),
            watchers: Mutex::new(Vec::new()),
            readonly_cache: cache_path.map(|path| {
                Mutex::new(ReadonlyCacheState {
                    path,
                    last_mtime: None,
                    last_checked: None,
                })
            }),
        });
        Self { inner }
    }

    /// Creates a static handle backed by a pre-built [`FileIndex`] (tests & custom hosts).
    pub fn from_static(index: FileIndex) -> Self {
        let len = index.len() as u64;
        let built = index.base.built_epoch;
        Self {
            inner: Arc::new(IndexInner {
                snapshot: RwLock::new(Arc::new(index)),
                phase: AtomicU8::new(IndexPhase::Ready as u8),
                entry_count: AtomicU64::new(len),
                updated_epoch: AtomicU64::new(built),
                stop: Arc::new(AtomicBool::new(true)),
                rescan_flag: AtomicBool::new(false),
                favorites: Mutex::new(Vec::new()),
                watchers: Mutex::new(Vec::new()),
                readonly_cache: None,
            }),
        }
    }

    fn maybe_refresh_readonly(&self) {
        let Some(ref ro) = self.inner.readonly_cache else { return };
        let mut st = ro.lock();
        if st.last_checked.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            return;
        }
        st.last_checked = Some(Instant::now());
        let Ok(meta) = fs::metadata(&st.path) else { return };
        let mtime = meta.modified().ok();
        if mtime.is_some() && mtime == st.last_mtime {
            return;
        }
        let path = st.path.clone();
        drop(st);
        if let Some(idx) = FileIndex::load_from_path(&path) {
            if !idx.is_empty() {
                publish_snapshot(&self.inner, idx, IndexPhase::Ready);
                ro.lock().last_mtime = mtime;
            }
        }
    }

    pub fn snapshot(&self) -> Arc<FileIndex> {
        self.maybe_refresh_readonly();
        self.inner.snapshot.read().clone()
    }

    pub fn status(&self) -> FileIndexStatus {
        FileIndexStatus {
            phase: IndexPhase::from_u8(self.inner.phase.load(Ordering::Acquire)),
            entry_count: self.inner.entry_count.load(Ordering::Acquire) as usize,
            updated_epoch: self.inner.updated_epoch.load(Ordering::Acquire),
        }
    }

    /// Lock-free search across the whole index.
    pub fn query(&self, raw_query: &str, limit: usize) -> Vec<FileHit> {
        let snap = self.snapshot();
        snap.search(raw_query, None, limit)
    }

    /// Lock-free subtree search restricted to `dir` (returns `None` if `dir` is not indexed yet).
    pub fn query_in_dir(&self, dir: &Path, raw_query: &str, limit: usize) -> Option<Vec<FileHit>> {
        let snap = self.snapshot();
        if !snap.covers_dir(dir) {
            return None;
        }
        Some(snap.search(raw_query, Some(dir), limit))
    }

    /// Requests a background re-index pass (e.g. from Settings or `> rebuild file index`).
    pub fn request_rescan(&self) {
        self.inner.rescan_flag.store(true, Ordering::Release);
    }

    /// Signals background crawlers and `ReadDirectoryChangesW` watchers to exit cleanly.
    pub fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::Release);
        let slots = std::mem::take(&mut *self.inner.watchers.lock());
        for s in slots {
            // SAFETY: wakes blocking `ReadDirectoryChangesW` on our own watcher thread.
            unsafe {
                if let Ok(th) = OpenThread(THREAD_TERMINATE, false, s.thread_id) {
                    let _ = CancelSynchronousIo(th);
                    let _ = CloseHandle(th);
                }
            }
        }
    }
}

static GLOBAL_INDEX: OnceLock<FileIndexHandle> = OnceLock::new();
static READONLY_INDEX: OnceLock<FileIndexHandle> = OnceLock::new();

/// Process-wide native file index owned by the main shell (crawls & watches live).
pub fn global_index() -> &'static FileIndexHandle {
    GLOBAL_INDEX.get_or_init(|| FileIndexHandle::start(Vec::new()))
}

/// Initializes the process-wide index with user favorites before first use (no-op if already initialized).
pub fn init_global_index(favorites: Vec<String>) -> &'static FileIndexHandle {
    GLOBAL_INDEX.get_or_init(|| FileIndexHandle::start(favorites))
}

/// Read-only cache-backed file index for child role processes (e.g. Aether Files `--files`):
/// reads the main shell's persisted `file-index.v1.bin` without spawning duplicate crawlers or watchers.
pub fn readonly_index() -> &'static FileIndexHandle {
    READONLY_INDEX.get_or_init(|| FileIndexHandle::start_readonly_at(default_cache_path()))
}

fn publish_snapshot(inner: &IndexInner, idx: FileIndex, phase: IndexPhase) {
    let len = idx.len() as u64;
    let built = idx.base.built_epoch;
    *inner.snapshot.write() = Arc::new(idx);
    inner.entry_count.store(len, Ordering::Release);
    inner.updated_epoch.store(built, Ordering::Release);
    inner.phase.store(phase as u8, Ordering::Release);
}

fn sleep_interruptible(stop: &AtomicBool, total: Duration) {
    let step = Duration::from_millis(300);
    let mut rem = total;
    while !rem.is_zero() && !stop.load(Ordering::Acquire) {
        let d = rem.min(step);
        std::thread::sleep(d);
        rem = rem.saturating_sub(d);
    }
}

fn run_indexer_loop(inner: Arc<IndexInner>) {
    let cache_path = default_cache_path();

    // 0. Warm start from disk cache (< 50 ms) so file search works immediately.
    let had_cache = cache_path
        .as_deref()
        .and_then(FileIndex::load_from_path)
        .filter(|idx| !idx.is_empty())
        .map(|idx| {
            publish_snapshot(&inner, idx, IndexPhase::Indexing);
        })
        .is_some();

    let favs = inner.favorites.lock().clone();
    let priority_roots = user_priority_roots(&favs);
    let user_prefixes: Vec<String> = priority_roots
        .iter()
        .map(|p| normalize_dir_str(&p.to_string_lossy()))
        .collect();

    // 1. Phase 1: fast crawl of user folders (< 500 ms) when no warm cache existed.
    if !had_cache && !inner.stop.load(Ordering::Acquire) {
        let mut b = IndexBuilder::new(user_prefixes.clone());
        let mut indexed = Vec::new();
        for root in &priority_roots {
            crawl_root_into(root, &mut b, &inner.stop, MAX_INDEX_ENTRIES / 4, &[]);
            indexed.push(normalize_dir_str(&root.to_string_lossy()));
        }
        if !inner.stop.load(Ordering::Acquire) {
            publish_snapshot(&inner, b.finish(indexed), IndexPhase::PriorityReady);
        }
    }

    // 2. Spawn live incremental watchers on user profile + secondary fixed drives.
    let delta_buf: Arc<Mutex<Vec<FsDelta>>> = Arc::new(Mutex::new(Vec::new()));
    let overflow_flag = Arc::new(AtomicBool::new(false));
    start_live_watchers(&inner, &delta_buf, &overflow_flag);

    // 3. Phase 2: full fixed-drive crawl at background I/O priority, then serve live deltas & rescans.
    full_crawl_and_publish(&inner, &user_prefixes, cache_path.as_deref());

    let mut last_save = Instant::now();
    let mut dirty_since_save = false;
    while !inner.stop.load(Ordering::Acquire) {
        sleep_interruptible(&inner.stop, Duration::from_millis(1500));
        if inner.stop.load(Ordering::Acquire) {
            break;
        }
        if inner.rescan_flag.swap(false, Ordering::AcqRel) || overflow_flag.swap(false, Ordering::AcqRel) {
            inner.phase.store(IndexPhase::Indexing as u8, Ordering::Release);
            delta_buf.lock().clear();
            full_crawl_and_publish(&inner, &user_prefixes, cache_path.as_deref());
            dirty_since_save = false;
            last_save = Instant::now();
            continue;
        }
        let batch = {
            let mut g = delta_buf.lock();
            if g.is_empty() {
                None
            } else {
                Some(std::mem::take(&mut *g))
            }
        };
        if let Some(deltas) = batch {
            let cur = inner.snapshot.read().clone();
            let mut next = cur.with_deltas(&deltas, &user_prefixes);
            if next.overlay.change_count() >= OVERLAY_COMPACT_THRESHOLD {
                next = next.compact_overlay(&user_prefixes);
            }
            publish_snapshot(&inner, next, IndexPhase::Ready);
            dirty_since_save = true;
        }
        // Periodically compact & flush live delta updates to disk (at most once per 10 minutes).
        if dirty_since_save && last_save.elapsed() >= Duration::from_secs(600) {
            let cur = inner.snapshot.read().clone();
            let compacted = cur.compact_overlay(&user_prefixes);
            if let Some(path) = cache_path.as_deref() {
                let _ = compacted.save_to_path(path);
            }
            publish_snapshot(&inner, compacted, IndexPhase::Ready);
            dirty_since_save = false;
            last_save = Instant::now();
        }
    }
}

fn full_crawl_and_publish(inner: &IndexInner, user_prefixes: &[String], cache_path: Option<&Path>) {
    // Lower thread I/O + CPU priority so background indexing never causes stutters or frame drops.
    // SAFETY: toggles background priority mode on the current worker thread only.
    let bg_entered = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.is_ok();

    let drives = fixed_drives();
    let mut b = IndexBuilder::new(user_prefixes.to_vec());
    let mut indexed = Vec::new();
    // Crawl priority roots first so they are guaranteed under MAX_INDEX_ENTRIES even on huge disks.
    let favs = inner.favorites.lock().clone();
    let pri_roots = user_priority_roots(&favs);
    let pri_norms: Vec<String> = pri_roots.iter().map(|p| normalize_dir_str(&p.to_string_lossy())).collect();
    for root in &pri_roots {
        crawl_root_into(root, &mut b, &inner.stop, MAX_INDEX_ENTRIES, &[]);
        indexed.push(normalize_dir_str(&root.to_string_lossy()));
    }
    for drive in &drives {
        if inner.stop.load(Ordering::Acquire) || b.nodes.len() >= MAX_INDEX_ENTRIES {
            break;
        }
        crawl_root_into(drive, &mut b, &inner.stop, MAX_INDEX_ENTRIES, &pri_norms);
        indexed.push(normalize_dir_str(&drive.to_string_lossy()));
    }

    if bg_entered {
        // SAFETY: balances THREAD_MODE_BACKGROUND_BEGIN.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
        }
    }

    if inner.stop.load(Ordering::Acquire) {
        return;
    }
    let built = b.finish(indexed);
    if let Some(path) = cache_path {
        let _ = built.save_to_path(path);
    }
    publish_snapshot(inner, built, IndexPhase::Ready);
}

fn start_live_watchers(inner: &Arc<IndexInner>, delta_buf: &Arc<Mutex<Vec<FsDelta>>>, overflow: &Arc<AtomicBool>) {
    // Watch user home directory + secondary fixed drives so new/renamed/deleted files appear live.
    let mut watch_roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir().filter(|p| p.is_dir()) {
        watch_roots.push(home);
    }
    let home_drive = watch_roots
        .first()
        .and_then(|h| h.to_string_lossy().get(..2).map(|s| s.to_ascii_lowercase()));
    for d in fixed_drives() {
        let dl = d.to_string_lossy().get(..2).map(|s| s.to_ascii_lowercase());
        if dl != home_drive {
            watch_roots.push(d);
        }
    }

    for root in watch_roots {
        let stop = inner.stop.clone();
        let buf = delta_buf.clone();
        let ov = overflow.clone();
        let inner_ref = inner.clone();
        let _ = std::thread::Builder::new()
            .name("aether-file-watch".into())
            .stack_size(512 * 1024)
            .spawn(move || watch_subtree_thread(root, stop, buf, ov, inner_ref));
    }
}

fn watch_subtree_thread(
    root: PathBuf,
    stop: Arc<AtomicBool>,
    delta_buf: Arc<Mutex<Vec<FsDelta>>>,
    overflow: Arc<AtomicBool>,
    inner: Arc<IndexInner>,
) {
    // SAFETY: thread id query.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    inner.watchers.lock().push(WatchSlot { thread_id: tid });

    let root_w = HSTRING::from(root.as_os_str());
    // SAFETY: opens directory handle for ReadDirectoryChangesW; closed before exit.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(root_w.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    let Ok(handle) = handle else {
        return;
    };
    if handle == INVALID_HANDLE_VALUE {
        return;
    }

    // Watch name creation/deletion/rename only (skipping LAST_WRITE / SIZE avoids waking up on
    // background browser/SQLite/log writes that never change a filename or path).
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;
    let mut raw = vec![0u32; 16 * 1024]; // 64 KiB aligned to u32 for FILE_NOTIFY_INFORMATION.
    let mut returned = 0u32;

    while !stop.load(Ordering::Acquire) {
        // SAFETY: blocking ReadDirectoryChangesW on valid directory handle with aligned buffer.
        let ok = unsafe {
            ReadDirectoryChangesW(
                handle,
                raw.as_mut_ptr().cast(),
                (raw.len() * 4) as u32,
                true,
                filter,
                Some(&mut returned),
                None,
                None,
            )
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        if ok.is_err() {
            // SAFETY: thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOTIFY_ENUM_DIR {
                overflow.store(true, Ordering::Release);
                continue;
            }
            break;
        }
        if returned == 0 {
            continue;
        }
        let bytes = unsafe { std::slice::from_raw_parts(raw.as_ptr() as *const u8, (returned as usize).min(raw.len() * 4)) };
        let mut parsed = Vec::new();
        let mut off = 0usize;
        while off + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() <= bytes.len() {
            // SAFETY: `off` is 4-byte aligned (Windows guarantees NextEntryOffset is DWORD-aligned).
            let info = unsafe { &*(bytes.as_ptr().add(off) as *const FILE_NOTIFY_INFORMATION) };
            let name_bytes = info.FileNameLength as usize;
            let name_off = off + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
            if name_off + name_bytes <= bytes.len() {
                let units: Vec<u16> = bytes[name_off..name_off + name_bytes]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let rel = String::from_utf16_lossy(&units);
                let full = root.join(&rel);
                let full_lower = normalize_dir_str(&full.to_string_lossy());
                if !is_watcher_noise_path(&full_lower) {
                    match info.Action {
                        FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME => {
                            parsed.push(FsDelta::Removed(full));
                        }
                        FILE_ACTION_ADDED | FILE_ACTION_RENAMED_NEW_NAME => {
                            parsed.push(FsDelta::Upserted(full));
                        }
                        _ => {}
                    }
                }
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            off = off.saturating_add(info.NextEntryOffset as usize);
        }
        if !parsed.is_empty() {
            let mut g = delta_buf.lock();
            if g.len() < 4096 {
                g.extend(parsed);
            } else {
                g.clear();
                overflow.store(true, Ordering::Release);
            }
        }
    }

    // SAFETY: balances `CreateFileW`.
    unsafe {
        let _ = CloseHandle(handle);
    }
}

fn is_watcher_noise_path(full_lower: &str) -> bool {
    // Skip high-churn AppData subtrees (browser profiles, logs, SQLite temp files, AetherShell's own
    // cache writes) during live watching; regular full crawls still cover non-cache user data.
    if full_lower.contains(r"\appdata\") {
        return true;
    }
    if SKIP_PATH_SUFFIXES.iter().any(|s| full_lower.contains(s)) {
        return true;
    }
    full_lower.split('\\').any(|seg| SKIP_DIR_NAMES.contains(&seg))
}

// ---------- Query parser, scoring & small helpers ----------

struct ParsedQuery {
    name_terms: Vec<String>,
    path_terms: Vec<String>,
    ext_hashes: Vec<u32>,
    name_mask: u64,
}

impl ParsedQuery {
    fn parse(raw: &str) -> Self {
        let mut name_terms = Vec::new();
        let mut path_terms = Vec::new();
        let mut ext_hashes = Vec::new();
        let mut name_mask = 0u64;

        for tok in raw.split_whitespace() {
            let lower = tok.to_lowercase();
            if let Some(exts) = lower.strip_prefix("ext:") {
                for ext in exts.split([';', ',', '|']).map(|e| e.trim().trim_start_matches('.')).filter(|e| !e.is_empty()) {
                    ext_hashes.push(fnv1a(ext.as_bytes()));
                }
                continue;
            }
            if lower.contains('\\') || lower.contains('/') {
                path_terms.push(lower.replace('/', "\\"));
                continue;
            }
            name_mask |= char_mask_of(&lower);
            name_terms.push(lower);
        }
        Self { name_terms, path_terms, ext_hashes, name_mask }
    }

    fn is_empty(&self) -> bool {
        self.name_terms.is_empty() && self.path_terms.is_empty() && self.ext_hashes.is_empty()
    }
}

fn match_term_score(lower_name: &str, term: &str, pos: usize, is_dir: bool) -> i32 {
    if lower_name == term {
        return 1000;
    }
    if !is_dir {
        if let Some((stem, _)) = lower_name.rsplit_once('.') {
            if stem == term {
                return 900;
            }
        }
    }
    if pos == 0 {
        return 600;
    }
    let prev = lower_name.as_bytes().get(pos.saturating_sub(1)).copied().unwrap_or(0);
    if matches!(prev, b' ' | b'-' | b'_' | b'.' | b'(' | b'[') {
        return 350;
    }
    180
}

fn recency_boost(now: u64, mtime: u64) -> i32 {
    if mtime == 0 || mtime > now + 3600 {
        return 0;
    }
    let age = now.saturating_sub(mtime);
    if age < 86_400 {
        100
    } else if age < 7 * 86_400 {
        60
    } else if age < 30 * 86_400 {
        30
    } else {
        0
    }
}

/// 64-bit bitmask of ASCII alphanumerics + common filename punctuation for O(1) rejection.
fn char_mask_of(lower: &str) -> u64 {
    let mut mask = 0u64;
    for b in lower.bytes() {
        let bit = match b {
            b'a'..=b'z' => b - b'a',
            b'0'..=b'9' => 26 + (b - b'0'),
            b'.' => 36,
            b'-' => 37,
            b'_' => 38,
            b' ' => 39,
            b'(' | b')' => 40,
            b'[' | b']' => 41,
            _ => continue,
        };
        mask |= 1u64 << bit;
    }
    mask
}

/// Yields packed 24-bit ASCII trigrams from `lower`.
fn ascii_trigrams(lower: &str) -> impl Iterator<Item = u32> + '_ {
    let bytes = lower.as_bytes();
    bytes.windows(3).filter_map(|w| {
        if w[0].is_ascii() && w[1].is_ascii() && w[2].is_ascii() {
            Some(((w[0] as u32) << 16) | ((w[1] as u32) << 8) | (w[2] as u32))
        } else {
            None
        }
    })
}

fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().min(b.len()));
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    out
}

fn ext_hash_of(lower: &str) -> u32 {
    let Some((_, ext)) = lower.rsplit_once('.') else { return 0 };
    if ext.is_empty() || ext.len() > 16 {
        return 0;
    }
    fnv1a(ext.as_bytes())
}

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut h = 0x811c_9dc5u32;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn trim_trailing_slash(s: &str) -> &str {
    let t = s.trim_end_matches('\\');
    if t.is_empty() { s } else { t }
}

fn normalize_dir_str(s: &str) -> String {
    let replaced = s.replace('/', "\\");
    trim_trailing_slash(&replaced).to_ascii_lowercase()
}

fn path_under_root(path_lower: &str, root_lower: &str) -> bool {
    path_lower == root_lower
        || (path_lower.starts_with(root_lower)
            && path_lower.as_bytes().get(root_lower.len()) == Some(&b'\\'))
}

fn path_strictly_under(path_lower: &str, root_lower: &str) -> bool {
    path_lower.len() > root_lower.len()
        && path_lower.starts_with(root_lower)
        && path_lower.as_bytes().get(root_lower.len()) == Some(&b'\\')
}

fn filetime_to_unix(low: u32, high: u32) -> u64 {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    let raw = ((high as u64) << 32) | (low as u64);
    raw.saturating_sub(EPOCH_DIFF_100NS) / 10_000_000
}

/// Converts Unix epoch seconds back to a Windows 100 ns `FILETIME` (0 if unset).
pub fn unix_to_filetime(unix_secs: u64) -> u64 {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    if unix_secs == 0 {
        0
    } else {
        unix_secs.saturating_mul(10_000_000).saturating_add(EPOCH_DIFF_100NS)
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn read_u16(r: &mut impl Read) -> Option<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b).ok()?;
    Some(u16::from_le_bytes(b))
}

fn read_u32(r: &mut impl Read) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).ok()?;
    Some(u64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_index(count: usize) -> FileIndex {
        let mut b = IndexBuilder::new(vec![r"c:\users\demo\documents".into()]);
        let docs = b.ensure_root(Path::new(r"C:\Users\Demo\Documents"));
        let proj = b.ensure_root(Path::new(r"D:\Projects\AetherShell"));
        let now = unix_now();
        b.push_child(docs, "Quarterly Report 2026.pdf", false, 240_000, now - 600, r"c:\users\demo\documents\quarterly report 2026.pdf");
        b.push_child(docs, "Notes.md", false, 4_200, now - 3600, r"c:\users\demo\documents\notes.md");
        b.push_child(proj, "report_draft.txt", false, 1_100, now - 86_400 * 60, r"d:\projects\aethershell\report_draft.txt");
        b.push_child(proj, "Cargo.toml", false, 900, now - 7200, r"d:\projects\aethershell\cargo.toml");
        for i in 0..count {
            let name = format!("asset_{i:05}_texture.png");
            let key = format!(r"d:\projects\aethershell\{name}");
            b.push_child(proj, &name, false, 1024, now - 86_400 * 40, &key);
        }
        b.finish(vec![r"c:\users\demo\documents".into(), r"d:\projects\aethershell".into()])
    }

    #[test]
    fn trigram_multi_term_ext_path_and_scope_queries_work() {
        let idx = synthetic_index(200);
        // Multi-term AND + user-folder/recency priority puts Documents report ahead of old draft.
        let hits = idx.search("report", None, 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].name, "Quarterly Report 2026.pdf");
        assert_eq!(hits[1].name, "report_draft.txt");

        // Multi-term AND.
        let hits = idx.search("quarterly 2026", None, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].full_path, r"C:\Users\Demo\Documents\Quarterly Report 2026.pdf");

        // Extension filter (`ext:`).
        let hits = idx.search("report ext:pdf", None, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "Quarterly Report 2026.pdf");
        let hits = idx.search("ext:toml", None, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "Cargo.toml");

        // Path substring term.
        let hits = idx.search(r"projects\aether report", None, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "report_draft.txt");

        // Subtree scoping (used by Aether Files).
        let hits = idx.search("report", Some(Path::new(r"D:\Projects\AetherShell")), 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "report_draft.txt");
        assert!(idx.covers_dir(Path::new(r"D:\Projects\AetherShell")));
        assert!(!idx.covers_dir(Path::new(r"E:\Unindexed")));

        // Missing trigram returns empty immediately.
        assert!(idx.search("zzzz_no_such_file", None, 10).is_empty());
    }

    #[test]
    fn persistence_roundtrip_and_delta_updates() {
        let idx = synthetic_index(50);
        let path = std::env::temp_dir().join(format!("aether-idx-test-{}.bin", std::process::id()));
        let _ = fs::remove_file(&path);
        idx.save_to_path(&path).unwrap();
        let loaded = FileIndex::load_from_path(&path).expect("load saved index");
        let _ = fs::remove_file(&path);

        assert_eq!(loaded.len(), idx.len());
        let hits = loaded.search("quarterly 2026", None, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "Quarterly Report 2026.pdf");

        // Removal delta shares base Arc (O(1) memory, zero 600k clone) and shadows removed file.
        let updated = loaded.with_deltas(
            &[FsDelta::Removed(PathBuf::from(r"C:\Users\Demo\Documents\Notes.md"))],
            &[r"c:\users\demo\documents".into()],
        );
        assert!(Arc::ptr_eq(&loaded.base, &updated.base), "live delta must share immutable base");
        assert!(updated.search("notes.md", None, 5).is_empty());
        assert_eq!(updated.search("quarterly", None, 5).len(), 1);

        // Compaction folds overlay into a fresh base cleanly.
        let compacted = updated.compact_overlay(&[r"c:\users\demo\documents".into()]);
        assert!(compacted.overlay.is_empty());
        assert!(compacted.search("notes.md", None, 5).is_empty());
        assert_eq!(compacted.search("quarterly", None, 5).len(), 1);
    }

    #[test]
    fn live_overlay_handles_real_add_remove_and_directory_deletion() {
        let root = std::env::temp_dir().join(format!("aether-overlay-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Sub")).unwrap();
        let existing = root.join("Sub\\alpha.txt");
        fs::write(&existing, b"a").unwrap();

        let pri = vec![normalize_dir_str(&root.to_string_lossy())];
        let mut b = IndexBuilder::new(pri.clone());
        let stop = AtomicBool::new(false);
        crawl_root_into(&root, &mut b, &stop, 10_000, &[]);
        let base = b.finish(pri.clone());
        assert_eq!(base.search("alpha.txt", None, 5).len(), 1);

        // Add a new live file without re-crawling.
        let added = root.join("Sub\\beta_live.md");
        fs::write(&added, b"b").unwrap();
        let after_add = base.with_deltas(&[FsDelta::Upserted(added.clone())], &pri);
        assert!(Arc::ptr_eq(&base.base, &after_add.base));
        assert_eq!(after_add.search("beta_live", None, 5).len(), 1);
        assert_eq!(after_add.search("beta_live", Some(&root), 5).len(), 1);

        // Removing parent directory shadows both base and live descendants.
        let after_dir_rm = after_add.with_deltas(&[FsDelta::Removed(root.join("Sub"))], &pri);
        assert!(after_dir_rm.search("alpha.txt", None, 5).is_empty());
        assert!(after_dir_rm.search("beta_live", None, 5).is_empty());

        // Compacting after live add keeps new entry and drops removed entries.
        let compacted = after_add.compact_overlay(&pri);
        assert_eq!(compacted.search("beta_live", None, 5).len(), 1);
        assert_eq!(compacted.search("alpha.txt", None, 5).len(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn readonly_handle_loads_persisted_cache_without_crawling() {
        let idx = synthetic_index(25);
        let path = std::env::temp_dir().join(format!("aether-ro-idx-test-{}.bin", std::process::id()));
        let _ = fs::remove_file(&path);
        idx.save_to_path(&path).unwrap();

        let ro = FileIndexHandle::start_readonly_at(Some(path.clone()));
        let hits = ro.query_in_dir(Path::new(r"D:\Projects\AetherShell"), "report", 10).expect("indexed dir");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "report_draft.txt");
        assert_eq!(ro.status().phase, IndexPhase::Ready);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn crawler_indexes_real_temp_directory_and_skips_noise() {
        let root = std::env::temp_dir().join(format!("aether-crawl-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Docs")).unwrap();
        fs::create_dir_all(root.join("node_modules\\pkg")).unwrap();
        fs::write(root.join("Docs\\Budget_2026.xlsx"), b"hello").unwrap();
        fs::write(root.join("node_modules\\pkg\\Budget_2026.js"), b"noise").unwrap();

        let mut b = IndexBuilder::new(vec![normalize_dir_str(&root.to_string_lossy())]);
        let stop = AtomicBool::new(false);
        crawl_root_into(&root, &mut b, &stop, 10_000, &[]);
        let idx = b.finish(vec![normalize_dir_str(&root.to_string_lossy())]);
        let hits = idx.search("budget_2026", None, 10);
        assert_eq!(hits.len(), 1, "node_modules must be skipped: {hits:?}");
        assert_eq!(hits[0].name, "Budget_2026.xlsx");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn query_latency_stays_fast_on_fifty_thousand_entries() {
        let idx = synthetic_index(50_000);
        let t0 = Instant::now();
        let hits = idx.search("asset_42000", None, 20);
        let elapsed = t0.elapsed();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "asset_42000_texture.png");
        // Even in unoptimized debug builds, CSR trigram narrowing finishes well under 25 ms (< 2 ms in release).
        assert!(elapsed < Duration::from_millis(50), "50k query took {elapsed:?}");
    }
}
