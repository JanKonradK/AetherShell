//! Immutable base snapshot: BFS-ordered 32-byte nodes, UTF-8 names, CSR byte-trigram postings over
//! folded names, and a folded-name sort order (prefix lookups for 1–2 character queries). Persisted as
//! one memory-mapped `file-index.v3.<ms>.bin`; queries read OS file-backed pages, not private RAM.
//!
//! BFS order is load-bearing: roots come first and every other node's `parent` is non-decreasing,
//! so a directory's children are one contiguous run found by binary search ([`Base::children`]).
//! That gives path -> node lookups without a hash map (watcher tombstones, catch-up diffs).

use std::fs;
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READONLY,
};

use super::fs::{fold, fold_cmp, fold_eq, fold_path, fold_starts_with, join, list_dir, unix_now};
use super::rules::Rules;

pub(crate) const MAGIC: &[u8; 8] = b"AETHIDX3";
pub(crate) const FLAG_DIR: u8 = 1 << 0;
/// Inside Desktop / Documents / Downloads / Pictures / Videos / Music / OneDrive / favorites.
pub(crate) const FLAG_USER: u8 = 1 << 1;
/// Hidden or system, itself or an ancestor (AppData, ProgramData): ranked slightly lower, never dropped.
pub(crate) const FLAG_HIDDEN: u8 = 1 << 2;
/// Junction / symlink / mount point: indexed, never descended.
pub(crate) const FLAG_LINK: u8 = 1 << 3;
pub(crate) const NO_PARENT: u32 = u32::MAX;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Node {
    pub char_mask: u64,
    pub parent: u32,
    pub name_off: u32,
    pub ext_hash: u32,
    pub mtime: u32,
    pub size: u32,
    pub name_len: u16,
    pub flags: u8,
    pub _pad: u8,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.flags & FLAG_DIR != 0
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct TgEntry {
    pub trigram: u32,
    pub off: u32,
    pub len: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Header {
    magic: [u8; 8],
    built_epoch: u64,
    root_count: u64,
    node_count: u64,
    names_off: u64,
    names_len: u64,
    nodes_off: u64,
    tg_entries_off: u64,
    tg_entry_count: u64,
    tg_postings_off: u64,
    tg_posting_count: u64,
    order_off: u64,
    /// When the underlying full crawl ran (merge-compactions keep it; weekly recrawl uses it).
    crawled_epoch: u64,
    total_bytes: u64,
}

const HEADER_SIZE: usize = std::mem::size_of::<Header>();

struct MmapView {
    ptr: *const u8,
    len: usize,
}

// SAFETY: read-only immutable mapping owned by `MmapView` until `Drop`.
unsafe impl Send for MmapView {}
unsafe impl Sync for MmapView {}

impl MmapView {
    fn open(path: &Path) -> Option<Self> {
        let len = fs::metadata(path).ok()?.len() as usize;
        if len < HEADER_SIZE {
            return None;
        }
        let w = HSTRING::from(path.as_os_str());
        // SAFETY: read-only file + mapping; both kernel handles close right away while the view lives.
        unsafe {
            let file = CreateFileW(
                PCWSTR(w.as_ptr()),
                0x8000_0000, // GENERIC_READ
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
            .ok()?;
            if file == INVALID_HANDLE_VALUE {
                return None;
            }
            let mapping = CreateFileMappingW(file, None, PAGE_READONLY, 0, 0, None);
            let _ = CloseHandle(file);
            let mapping = mapping.ok()?;
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            let _ = CloseHandle(mapping);
            if view.Value.is_null() {
                return None;
            }
            Some(Self { ptr: view.Value.cast(), len })
        }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: `ptr` points to `len` valid read-only mapped bytes for `self`'s lifetime.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for MmapView {
    fn drop(&mut self) {
        // SAFETY: balances `MapViewOfFile` once.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr as *mut _ });
        }
    }
}

fn slice_at<T>(bytes: &[u8], off: u64, count: u64) -> Option<&[T]> {
    let start = usize::try_from(off).ok()?;
    let size = usize::try_from(count).ok()?.checked_mul(std::mem::size_of::<T>())?;
    let end = start.checked_add(size)?;
    if end > bytes.len() || !(bytes.as_ptr() as usize + start).is_multiple_of(std::mem::align_of::<T>()) {
        return None;
    }
    // SAFETY: aligned, bounds-checked, POD `#[repr(C)]` slice inside `bytes`.
    Some(unsafe { std::slice::from_raw_parts(bytes.as_ptr().add(start).cast::<T>(), count as usize) })
}

fn read_header(b: &[u8]) -> Option<Header> {
    if b.len() < HEADER_SIZE || &b[..8] != MAGIC {
        return None;
    }
    // SAFETY: `Header` is `#[repr(C)]` POD of integers; unaligned read is always valid.
    let h = unsafe { std::ptr::read_unaligned(b.as_ptr().cast::<Header>()) };
    (h.total_bytes == b.len() as u64 && h.root_count <= h.node_count && h.node_count < u64::from(u32::MAX)).then_some(h)
}

/// Reads only the fixed header of a cache file: `(node_count, built_epoch)`.
pub(crate) fn peek_header(path: &Path) -> Option<(u64, u64)> {
    use std::io::Read;
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut buf = [0u8; HEADER_SIZE];
    f.read_exact(&mut buf).ok()?;
    if &buf[..8] != MAGIC {
        return None;
    }
    // SAFETY: as in `read_header`.
    let h = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<Header>()) };
    (h.total_bytes == len).then_some((h.node_count, h.built_epoch))
}

#[derive(Default)]
pub(crate) struct Parts {
    pub nodes: Vec<Node>,
    pub names: Vec<u8>,
    pub tg_entries: Vec<TgEntry>,
    /// Delta + LEB128-varint encoded posting lists (`TgEntry::off` = byte offset, `len` = count).
    pub tg_postings: Vec<u8>,
    pub order: Vec<u32>,
    pub root_count: u32,
    pub built_epoch: u64,
    pub crawled_epoch: u64,
}

enum Storage {
    Owned(Parts),
    Mapped { view: MmapView, hdr: Header },
}

/// One immutable base snapshot (owned while building, memory-mapped once persisted).
pub(crate) struct Base(Storage);

impl Default for Base {
    fn default() -> Self {
        Self(Storage::Owned(Parts::default()))
    }
}

impl Base {
    pub fn nodes(&self) -> &[Node] {
        match &self.0 {
            Storage::Owned(p) => &p.nodes,
            Storage::Mapped { view, hdr } => slice_at(view.bytes(), hdr.nodes_off, hdr.node_count).unwrap_or(&[]),
        }
    }

    fn names(&self) -> &[u8] {
        match &self.0 {
            Storage::Owned(p) => &p.names,
            Storage::Mapped { view, hdr } => slice_at(view.bytes(), hdr.names_off, hdr.names_len).unwrap_or(&[]),
        }
    }

    pub fn tg_entries(&self) -> &[TgEntry] {
        match &self.0 {
            Storage::Owned(p) => &p.tg_entries,
            Storage::Mapped { view, hdr } => {
                slice_at(view.bytes(), hdr.tg_entries_off, hdr.tg_entry_count).unwrap_or(&[])
            }
        }
    }

    fn tg_postings(&self) -> &[u8] {
        match &self.0 {
            Storage::Owned(p) => &p.tg_postings,
            Storage::Mapped { view, hdr } => {
                slice_at(view.bytes(), hdr.tg_postings_off, hdr.tg_posting_count).unwrap_or(&[])
            }
        }
    }

    fn order(&self) -> &[u32] {
        match &self.0 {
            Storage::Owned(p) => &p.order,
            Storage::Mapped { view, hdr } => slice_at(view.bytes(), hdr.order_off, hdr.node_count).unwrap_or(&[]),
        }
    }

    pub fn root_count(&self) -> usize {
        match &self.0 {
            Storage::Owned(p) => p.root_count as usize,
            Storage::Mapped { hdr, .. } => hdr.root_count as usize,
        }
    }

    pub fn built_epoch(&self) -> u64 {
        match &self.0 {
            Storage::Owned(p) => p.built_epoch,
            Storage::Mapped { hdr, .. } => hdr.built_epoch,
        }
    }

    pub fn crawled_epoch(&self) -> u64 {
        match &self.0 {
            Storage::Owned(p) => p.crawled_epoch,
            Storage::Mapped { hdr, .. } => hdr.crawled_epoch,
        }
    }

    pub fn len(&self) -> usize {
        self.nodes().len()
    }

    /// `(nodes, names)` for hot loops (one storage dispatch instead of one per access).
    pub fn raw(&self) -> (&[Node], &[u8]) {
        (self.nodes(), self.names())
    }

    pub fn name(&self, idx: usize) -> &str {
        let Some(n) = self.nodes().get(idx) else { return "" };
        let s = n.name_off as usize;
        self.names().get(s..s + n.name_len as usize).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("")
    }

    /// Folded root paths (`c:`, `\\server\share`).
    pub fn root_keys(&self) -> Vec<String> {
        (0..self.root_count()).map(|i| fold_path(self.name(i))).collect()
    }

    /// Ids from `idx` up to its root (inclusive), leaf first.
    fn chain(&self, idx: usize, out: &mut Vec<u32>) {
        let nodes = self.nodes();
        out.clear();
        let mut cur = idx as u32;
        while (cur as usize) < nodes.len() && out.len() < 4096 {
            out.push(cur);
            cur = nodes[cur as usize].parent;
        }
    }

    /// `(parent dir, full path)` in original case.
    pub fn dir_and_full(&self, idx: usize) -> (String, String) {
        let mut chain = Vec::with_capacity(16);
        self.chain(idx, &mut chain);
        let Some((&leaf, ancestors)) = chain.split_first() else { return (String::new(), String::new()) };
        if ancestors.is_empty() {
            return (String::new(), self.name(leaf as usize).to_owned());
        }
        let mut dir = String::with_capacity(96);
        for &a in ancestors.iter().rev() {
            if dir.is_empty() {
                dir.push_str(self.name(a as usize));
            } else {
                dir = join(&dir, self.name(a as usize));
            }
        }
        let full = join(&dir, self.name(leaf as usize));
        (dir, full)
    }

    pub fn full(&self, idx: usize) -> String {
        self.dir_and_full(idx).1
    }

    /// Folded full path (`c:\users\x\a.txt`).
    #[cfg(test)]
    pub fn full_folded(&self, idx: usize) -> String {
        fold_path(&self.full(idx))
    }

    /// Contiguous child range of `idx` (BFS order invariant).
    pub fn children(&self, idx: u32) -> Range<usize> {
        let nodes = self.nodes();
        let rc = self.root_count().min(nodes.len());
        let tail = &nodes[rc..];
        let lo = tail.partition_point(|n| n.parent < idx);
        let hi = lo + tail[lo..].partition_point(|n| n.parent <= idx);
        rc + lo..rc + hi
    }

    /// Sibling runs are sorted by folded name, so this is a binary search.
    fn find_child(&self, parent: u32, name_folded: &str) -> Option<u32> {
        let r = self.children(parent);
        let (nodes, names) = self.raw();
        let name = |i: usize| std::str::from_utf8(node_name(names, &nodes[i])).unwrap_or("");
        let (mut lo, mut hi) = (r.start, r.end);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if fold_cmp(name(mid), name_folded).is_lt() {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (lo < r.end && fold_eq(name(lo), name_folded)).then_some(lo as u32)
    }

    /// Node id of a folded absolute path, if present.
    pub fn lookup(&self, path_folded: &str) -> Option<u32> {
        let mut best: Option<(usize, usize)> = None;
        for r in 0..self.root_count() {
            let key = fold_path(self.name(r));
            if super::fs::path_under(path_folded, &key) && best.is_none_or(|(_, l)| key.len() > l) {
                best = Some((r, key.len()));
            }
        }
        let (root, len) = best?;
        let rest = path_folded[len..].trim_start_matches('\\');
        let mut cur = root as u32;
        if rest.is_empty() {
            return Some(cur);
        }
        for comp in rest.split('\\') {
            cur = self.find_child(cur, comp)?;
        }
        Some(cur)
    }

    /// Posting-list length of `tg` (`None` = no name contains it).
    pub fn tg_len(&self, tg: u32) -> Option<usize> {
        let entries = self.tg_entries();
        entries.binary_search_by_key(&tg, |e| e.trigram).ok().map(|i| entries[i].len as usize)
    }

    /// Decoded (ascending) node ids whose folded name contains `tg`.
    pub fn tg_ids(&self, tg: u32) -> Vec<u32> {
        let entries = self.tg_entries();
        let Ok(i) = entries.binary_search_by_key(&tg, |e| e.trigram) else { return Vec::new() };
        let e = entries[i];
        let bytes = self.tg_postings().get(e.off as usize..).unwrap_or(&[]);
        let mut out = Vec::with_capacity(e.len as usize);
        let (mut pos, mut prev) = (0usize, 0u32);
        for _ in 0..e.len {
            let mut v = 0u32;
            let mut shift = 0;
            while let Some(&b) = bytes.get(pos) {
                pos += 1;
                v |= u32::from(b & 0x7F) << shift;
                shift += 7;
                if b & 0x80 == 0 || shift > 28 {
                    break;
                }
            }
            prev = prev.wrapping_add(v);
            out.push(prev);
        }
        out
    }

    pub fn has_trigrams(&self) -> bool {
        !self.tg_entries().is_empty()
    }

    /// Node ids whose folded name starts with `prefix_folded`, in folded-name order, at most `cap`.
    pub fn prefix_ids(&self, prefix_folded: &str, cap: usize) -> Vec<u32> {
        let order = self.order();
        let lo = order.partition_point(|&id| fold_cmp(self.name(id as usize), prefix_folded).is_lt());
        let tail = &order[lo..];
        let hi = tail.partition_point(|&id| fold_starts_with(self.name(id as usize), prefix_folded));
        let mut ids = tail[..hi.min(cap)].to_vec();
        ids.sort_unstable(); // ascending ids = sequential node / name reads
        ids
    }

    /// Writes the aligned, zero-copy `v3` file (temp + rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        let res = self.write_to(&tmp);
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        let _ = fs::remove_file(path);
        fs::rename(&tmp, path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    fn write_to(&self, tmp: &Path) -> std::io::Result<()> {
        fn bytes_of<T>(s: &[T]) -> &[u8] {
            // SAFETY: POD `#[repr(C)]` slices with deterministic layout.
            unsafe { std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s)) }
        }
        let align8 = |v: usize| (v + 7) & !7;
        let (names, nodes, tge, tgp, order) =
            (self.names(), self.nodes(), self.tg_entries(), self.tg_postings(), self.order());
        let names_off = align8(HEADER_SIZE);
        let nodes_off = align8(names_off + names.len());
        let tge_off = align8(nodes_off + std::mem::size_of_val(nodes));
        let tgp_off = align8(tge_off + std::mem::size_of_val(tge));
        let order_off = align8(tgp_off + std::mem::size_of_val(tgp));
        let total = order_off + std::mem::size_of_val(order);
        let hdr = Header {
            magic: *MAGIC,
            built_epoch: self.built_epoch(),
            root_count: self.root_count() as u64,
            node_count: nodes.len() as u64,
            names_off: names_off as u64,
            names_len: names.len() as u64,
            nodes_off: nodes_off as u64,
            tg_entries_off: tge_off as u64,
            tg_entry_count: tge.len() as u64,
            tg_postings_off: tgp_off as u64,
            tg_posting_count: tgp.len() as u64,
            order_off: order_off as u64,
            crawled_epoch: self.crawled_epoch(),
            total_bytes: total as u64,
        };
        let mut w = BufWriter::with_capacity(256 * 1024, fs::File::create(tmp)?);
        let mut pos = 0usize;
        let mut put = |w: &mut BufWriter<fs::File>, at: usize, data: &[u8]| -> std::io::Result<()> {
            w.write_all(&[0u8; 8][..at - pos])?;
            w.write_all(data)?;
            pos = at + data.len();
            Ok(())
        };
        put(&mut w, 0, bytes_of(std::slice::from_ref(&hdr)))?;
        put(&mut w, names_off, names)?;
        put(&mut w, nodes_off, bytes_of(nodes))?;
        put(&mut w, tge_off, bytes_of(tge))?;
        put(&mut w, tgp_off, bytes_of(tgp))?;
        put(&mut w, order_off, bytes_of(order))?;
        w.flush()
    }

    /// Memory-maps a `v3` file read-only after validating every section.
    pub fn load(path: &Path) -> Option<Self> {
        let view = MmapView::open(path)?;
        let b = view.bytes();
        let hdr = read_header(b)?;
        slice_at::<u8>(b, hdr.names_off, hdr.names_len)?;
        let nodes = slice_at::<Node>(b, hdr.nodes_off, hdr.node_count)?;
        slice_at::<TgEntry>(b, hdr.tg_entries_off, hdr.tg_entry_count)?;
        slice_at::<u8>(b, hdr.tg_postings_off, hdr.tg_posting_count)?;
        slice_at::<u32>(b, hdr.order_off, hdr.node_count)?;
        let rc = hdr.root_count as usize;
        // Cheap structural check of the BFS invariant on the boundaries.
        if nodes[..rc].iter().any(|n| n.parent != NO_PARENT) || nodes[rc..].first().is_some_and(|n| n.parent as usize >= nodes.len()) {
            return None;
        }
        Some(Self(Storage::Mapped { view, hdr }))
    }
}

// ---------- Builder ----------

/// Assembles a base in BFS order: roots first, then [`IndexBuilder::crawl`] appends each
/// directory's children as one contiguous run.
pub struct IndexBuilder {
    pub(crate) nodes: Vec<Node>,
    names: Vec<u8>,
    user: Vec<String>,
    pub(crate) rules: Rules,
    /// Next node the crawl cursor will expand.
    cursor: usize,
    /// `false` once a child was pushed out of BFS order (tests) -> renumbered in `finish`.
    ordered: bool,
}

impl IndexBuilder {
    /// `user_prefixes`: folded folders whose subtrees rank as user files.
    pub fn new(user_prefixes: Vec<String>) -> Self {
        Self::with_rules(user_prefixes, Rules::new(true, &[]))
    }

    pub(crate) fn with_rules(user_prefixes: Vec<String>, rules: Rules) -> Self {
        Self {
            nodes: Vec::with_capacity(4096),
            names: Vec::with_capacity(64 * 1024),
            user: user_prefixes,
            rules,
            cursor: 0,
            ordered: true,
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Adds a crawl root (`C:\`, a favorite folder, a test directory); its name is the full path.
    pub fn add_root(&mut self, path: &Path) -> u32 {
        let raw = path.to_string_lossy().replace('/', "\\");
        let t = raw.trim_end_matches('\\');
        let display = if t.is_empty() { raw.clone() } else if t.ends_with(':') { format!("{t}\\") } else { t.to_owned() };
        if self.nodes.iter().any(|n| n.parent != NO_PARENT) {
            self.ordered = false;
        }
        let key = fold_path(&display);
        let mut flags = FLAG_DIR;
        if self.user.iter().any(|u| super::fs::path_under(&key, u)) {
            flags |= FLAG_USER;
        }
        let mtime = super::fs::stat(&display).map_or(0, |s| s.time);
        self.push(NO_PARENT, &display, flags, 0, mtime)
    }

    /// Appends a child of `parent` (`flags` from `FLAG_*`).
    pub(crate) fn push(&mut self, parent: u32, name: &str, flags: u8, size: u64, mtime: u64) -> u32 {
        if parent != NO_PARENT && self.nodes.last().is_some_and(|l| l.parent != NO_PARENT && l.parent > parent) {
            self.ordered = false;
        }
        let name = truncate_utf8(name, u16::MAX as usize);
        let off = self.names.len();
        let (name_off, name_len) = if u32::try_from(off + name.len()).is_ok() {
            self.names.extend_from_slice(name.as_bytes());
            (off as u32, name.len() as u16)
        } else {
            (0, 0)
        };
        let id = self.nodes.len() as u32;
        self.nodes.push(Node {
            char_mask: char_mask(name),
            parent,
            name_off,
            ext_hash: if flags & FLAG_DIR != 0 { 0 } else { ext_hash(name) },
            mtime: mtime.min(u64::from(u32::MAX)) as u32,
            size: size.min(u64::from(u32::MAX)) as u32,
            name_len,
            flags,
            _pad: 0,
        });
        id
    }

    /// Test helper: a child entry with explicit metadata.
    pub fn push_child(&mut self, parent: u32, name: &str, is_dir: bool, size: u64, mtime: u64) -> u32 {
        let pf = self.nodes.get(parent as usize).map_or(0, |n| n.flags & (FLAG_USER | FLAG_HIDDEN));
        self.push(parent, name, pf | if is_dir { FLAG_DIR } else { 0 }, size, mtime)
    }

    fn name_of(&self, i: usize) -> &str {
        let n = &self.nodes[i];
        std::str::from_utf8(&self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]).unwrap_or("")
    }

    pub(crate) fn full_path(&self, i: usize) -> String {
        let mut chain = Vec::with_capacity(16);
        let mut cur = i as u32;
        while (cur as usize) < self.nodes.len() && chain.len() < 4096 {
            chain.push(cur);
            cur = self.nodes[cur as usize].parent;
        }
        let mut s = String::with_capacity(96);
        for &c in chain.iter().rev() {
            if s.is_empty() {
                s.push_str(self.name_of(c as usize));
            } else {
                s = join(&s, self.name_of(c as usize));
            }
        }
        s
    }

    /// Breadth-first crawl of every directory not yet expanded, until `stop` or `max_entries`.
    pub fn crawl(&mut self, stop: &AtomicBool, max_entries: usize) {
        let mut batch: Vec<(String, super::fs::Stat)> = Vec::with_capacity(256);
        while self.cursor < self.nodes.len() {
            if stop.load(Ordering::Relaxed) || self.nodes.len() >= max_entries {
                return;
            }
            let id = self.cursor;
            self.cursor += 1;
            let node = self.nodes[id];
            if !node.is_dir() || node.flags & FLAG_LINK != 0 {
                continue;
            }
            let dir = self.full_path(id);
            let dir_key = fold_path(&dir);
            let user_below = node.flags & FLAG_USER == 0
                && self.user.iter().any(|u| super::fs::path_strictly_under(u, &dir_key));
            batch.clear();
            list_dir(&dir, |name, st| batch.push((name.to_owned(), st)));
            batch.sort_unstable_by(|a, b| fold_cmp(&a.0, &b.0)); // sorted sibling runs (lookups)
            for (name, st) in batch.drain(..) {
                let is_dir = st.is_dir();
                let name_key = fold(&name);
                if is_dir && st.is_link() && st.hidden_and_system() {
                    continue; // legacy compat junctions ("Application Data", "Documents and Settings")
                }
                if self.rules.skip(&dir_key, &name_key, is_dir) {
                    continue;
                }
                let mut flags = node.flags & (FLAG_USER | FLAG_HIDDEN);
                if st.hidden() {
                    flags |= FLAG_HIDDEN;
                }
                if is_dir {
                    flags |= FLAG_DIR;
                    if st.is_link() {
                        flags |= FLAG_LINK;
                    }
                    if user_below && self.user.iter().any(|u| *u == format!("{dir_key}\\{name_key}")) {
                        flags |= FLAG_USER;
                    }
                }
                self.push(id as u32, &name, flags, if is_dir { 0 } else { st.size }, st.time);
            }
        }
    }

    pub(crate) fn finish_parts(mut self, crawled_epoch: u64) -> Parts {
        if !self.ordered {
            self.nodes = bfs_renumber(&self.nodes, &self.names);
            // Lay names out in node order too, so scans over ascending ids stay sequential.
            let mut names = Vec::with_capacity(self.names.len());
            for n in &mut self.nodes {
                let off = names.len() as u32;
                names.extend_from_slice(node_name(&self.names, n));
                n.name_off = off;
            }
            self.names = names;
        }
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
        let root_count = self.nodes.iter().take_while(|n| n.parent == NO_PARENT).count() as u32;
        let (tg_entries, tg_postings) = build_trigrams(&self.nodes, &self.names, root_count as usize);
        let order = build_order(&self.nodes, &self.names);
        Parts { nodes: self.nodes, names: self.names, tg_entries, tg_postings, order, root_count, built_epoch: unix_now(), crawled_epoch }
    }

    /// Builds trigram + name-order tables. `crawled_epoch`: `None` = this builder crawled now.
    pub(crate) fn finish_base(self, crawled_epoch: Option<u64>) -> Base {
        Base(Storage::Owned(self.finish_parts(crawled_epoch.unwrap_or_else(unix_now))))
    }
}

/// BFS order with each sibling run sorted by folded name (the layout every base must have).
fn bfs_renumber(nodes: &[Node], names: &[u8]) -> Vec<Node> {
    let n = nodes.len();
    let mut start = vec![0u32; n + 1];
    for node in nodes {
        if node.parent != NO_PARENT && (node.parent as usize) < n {
            start[node.parent as usize + 1] += 1;
        }
    }
    for i in 0..n {
        start[i + 1] += start[i];
    }
    let mut fill = start.clone();
    let mut kids = vec![0u32; start[n] as usize];
    for (i, node) in nodes.iter().enumerate() {
        if node.parent != NO_PARENT && (node.parent as usize) < n {
            let slot = &mut fill[node.parent as usize];
            kids[*slot as usize] = i as u32;
            *slot += 1;
        }
    }
    let name = |i: u32| std::str::from_utf8(node_name(names, &nodes[i as usize])).unwrap_or("");
    for p in 0..n {
        kids[start[p] as usize..start[p + 1] as usize].sort_by(|&a, &b| fold_cmp(name(a), name(b)));
    }
    let mut order: Vec<u32> = (0..n as u32).filter(|&i| nodes[i as usize].parent == NO_PARENT).collect();
    let mut new_id = vec![u32::MAX; n];
    for (k, &old) in order.iter().enumerate() {
        new_id[old as usize] = k as u32;
    }
    let mut head = 0;
    while head < order.len() {
        let old = order[head] as usize;
        head += 1;
        for &c in &kids[start[old] as usize..start[old + 1] as usize] {
            new_id[c as usize] = order.len() as u32;
            order.push(c);
        }
    }
    order
        .iter()
        .map(|&old| {
            let mut node = nodes[old as usize];
            if node.parent != NO_PARENT {
                node.parent = new_id[node.parent as usize];
            }
            node
        })
        .collect()
}

pub(crate) fn node_name<'a>(names: &'a [u8], n: &Node) -> &'a [u8] {
    names.get(n.name_off as usize..n.name_off as usize + n.name_len as usize).unwrap_or(&[])
}

/// Calls `f` for each distinct byte trigram of the folded name.
fn for_each_trigram(name: &[u8], seen: &mut Vec<u32>, mut f: impl FnMut(u32)) {
    seen.clear();
    let folded;
    let bytes: &[u8] = if name.is_ascii() {
        name
    } else {
        folded = std::str::from_utf8(name).map(str::to_lowercase).unwrap_or_default();
        folded.as_bytes()
    };
    for w in bytes.windows(3) {
        let tg = trigram(w[0], w[1], w[2]);
        if !seen.contains(&tg) {
            seen.push(tg);
            f(tg);
        }
    }
}

pub(crate) fn trigram(a: u8, b: u8, c: u8) -> u32 {
    (u32::from(a.to_ascii_lowercase()) << 16) | (u32::from(b.to_ascii_lowercase()) << 8) | u32::from(c.to_ascii_lowercase())
}

/// Postings scattered per pass (bounds build RAM to ~4 bytes x this, independent of index size).
const POSTINGS_PER_PASS: usize = 24 << 20;

fn put_varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Sorted trigram directory + delta-varint postings. Counts first, then the trigram space is
/// processed in passes of at most [`POSTINGS_PER_PASS`] ids, each encoded straight away.
fn build_trigrams(nodes: &[Node], names: &[u8], root_count: usize) -> (Vec<TgEntry>, Vec<u8>) {
    use std::collections::HashMap;
    let body = &nodes[root_count.min(nodes.len())..];
    let mut counts: HashMap<u32, u32> = HashMap::with_capacity(1 << 16);
    let mut seen = Vec::with_capacity(64);
    for n in body {
        for_each_trigram(node_name(names, n), &mut seen, |tg| *counts.entry(tg).or_insert(0) += 1);
    }
    let mut entries: Vec<TgEntry> = counts.into_iter().map(|(trigram, len)| TgEntry { trigram, off: 0, len }).collect();
    entries.sort_unstable_by_key(|e| e.trigram);
    // Typical delta-varint density is ~1.5–2 bytes per id: reserve once instead of doubling.
    let mut out: Vec<u8> = Vec::with_capacity(entries.iter().map(|e| e.len as usize).sum::<usize>() * 2);
    let mut start = 0;
    while start < entries.len() {
        let mut end = start;
        let mut total = 0usize;
        while end < entries.len() && (end == start || total + entries[end].len as usize <= POSTINGS_PER_PASS) {
            total += entries[end].len as usize;
            end += 1;
        }
        let group = &entries[start..end];
        let (lo, hi) = (group[0].trigram, group[group.len() - 1].trigram);
        let mut fill: Vec<u32> = Vec::with_capacity(group.len());
        let mut acc = 0u32;
        for e in group {
            fill.push(acc);
            acc += e.len;
        }
        let mut ids = vec![0u32; total];
        for (i, n) in nodes.iter().enumerate().skip(root_count) {
            for_each_trigram(node_name(names, n), &mut seen, |tg| {
                if tg >= lo && tg <= hi {
                    if let Ok(k) = group.binary_search_by_key(&tg, |e| e.trigram) {
                        ids[fill[k] as usize] = i as u32;
                        fill[k] += 1;
                    }
                }
            });
        }
        let mut at = 0usize;
        for e in &mut entries[start..end] {
            e.off = u32::try_from(out.len()).unwrap_or(u32::MAX);
            let mut prev = 0u32;
            for &id in &ids[at..at + e.len as usize] {
                put_varint(&mut out, id - prev);
                prev = id;
            }
            at += e.len as usize;
        }
        start = end;
    }
    if u32::try_from(out.len()).is_err() {
        return (Vec::new(), Vec::new()); // > 4 GB of postings: fall back to scans
    }
    out.shrink_to_fit();
    (entries, out)
}

fn build_order(nodes: &[Node], names: &[u8]) -> Vec<u32> {
    let name = |i: u32| std::str::from_utf8(node_name(names, &nodes[i as usize])).unwrap_or("");
    let mut order: Vec<u32> = (0..nodes.len() as u32).collect();
    order.sort_unstable_by(|&a, &b| fold_cmp(name(a), name(b)));
    order
}

fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 64-bit presence mask of `[a-z0-9._- ]` (folded): a 1-cycle pre-filter before substring search.
pub(crate) fn char_mask(s: &str) -> u64 {
    let mut m = 0u64;
    for &b in s.as_bytes() {
        let bit = match b.to_ascii_lowercase() {
            c @ b'a'..=b'z' => u32::from(c - b'a'),
            c @ b'0'..=b'9' => 26 + u32::from(c - b'0'),
            b'.' => 36,
            b'_' => 37,
            b'-' => 38,
            b' ' => 39,
            _ => continue,
        };
        m |= 1u64 << bit;
    }
    m
}

/// FNV-1a of the folded extension (0 if none / longer than 16 bytes).
pub(crate) fn ext_hash(name: &str) -> u32 {
    let Some((_, ext)) = name.rsplit_once('.') else { return 0 };
    if ext.is_empty() || ext.len() > 16 {
        return 0;
    }
    fnv1a(fold(ext).as_bytes())
}

pub(crate) fn fnv1a(bytes: &[u8]) -> u32 {
    let mut h = 0x811c_9dc5u32;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}
