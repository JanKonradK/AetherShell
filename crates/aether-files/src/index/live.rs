//! Live view = immutable base + small in-memory delta.
//!
//! Invariant: every path the watcher / catch-up touched is authoritative in `overlay`
//! (`Present` = exists with fresh metadata, `Gone` = deleted) and its base node, if any, is
//! tombstoned in `dead` (a tombstoned directory hides its whole base subtree). Queries therefore
//! never see a stale or duplicate base entry for a touched path.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::base::{char_mask, ext_hash, Base, FLAG_DIR, FLAG_HIDDEN, FLAG_USER, NO_PARENT};
use super::fs::{fold_cmp, fold_path, name_start};

#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// Original-case absolute path.
    pub full: Box<str>,
    pub name_at: u32,
    pub flags: u8,
    pub size: u64,
    pub mtime: u64,
    pub char_mask: u64,
    pub ext_hash: u32,
    pub seq: u64,
}

impl Entry {
    pub fn new(full: String, flags: u8, size: u64, mtime: u64) -> Self {
        let name_at = name_start(&full) as u32;
        let name = &full[name_at as usize..];
        let char_mask = char_mask(name);
        let ext_hash = if flags & FLAG_DIR != 0 { 0 } else { ext_hash(name) };
        Self { full: full.into_boxed_str(), name_at, flags, size, mtime, char_mask, ext_hash, seq: 0 }
    }

    pub fn name(&self) -> &str {
        &self.full[self.name_at as usize..]
    }

    pub fn dir(&self) -> &str {
        let d = &self.full[..self.name_at as usize];
        if d.len() > 3 { d.trim_end_matches('\\') } else { d }
    }

    pub fn is_dir(&self) -> bool {
        self.flags & FLAG_DIR != 0
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Touch {
    Present(Entry),
    Gone(u64),
}

impl Touch {
    pub fn seq(&self) -> u64 {
        match self {
            Self::Present(e) => e.seq,
            Self::Gone(s) => *s,
        }
    }
}

/// One planned mutation (computed outside the lock, applied inside).
#[derive(Debug, Clone)]
pub(crate) enum Op {
    Upsert(Entry),
    Remove(String),
}

#[derive(Default)]
pub(crate) struct Live {
    pub base: Arc<Base>,
    dead: Vec<u64>,
    pub dead_count: usize,
    pub overlay: BTreeMap<String, Touch>,
    pub present: usize,
    pub seq: u64,
    /// Fresh directory times seen by catch-up (base node -> time), folded into the next compaction.
    pub dir_time: HashMap<u32, u32>,
    /// A crawl / compaction is building the next base: keep every `Gone` marker until it lands.
    pub building: bool,
}

impl Live {
    pub fn with_base(base: Arc<Base>) -> Self {
        Self { base, ..Self::default() }
    }

    fn kill(&mut self, id: u32) {
        let n = self.base.len();
        if (id as usize) >= n {
            return;
        }
        if self.dead.is_empty() {
            self.dead = vec![0; n.div_ceil(64)];
        }
        let (w, b) = (id as usize / 64, id % 64);
        if self.dead[w] & (1 << b) == 0 {
            self.dead[w] |= 1 << b;
            self.dead_count += 1;
        }
    }

    pub fn is_killed(&self, id: u32) -> bool {
        !self.dead.is_empty() && self.dead.get(id as usize / 64).is_some_and(|w| w & (1 << (id % 64)) != 0)
    }

    /// Base node and all its ancestors are not tombstoned.
    pub fn alive(&self, id: u32) -> bool {
        if self.dead_count == 0 {
            return true;
        }
        let nodes = self.base.nodes();
        let mut cur = id;
        let mut guard = 0;
        while (cur as usize) < nodes.len() && guard < 4096 {
            if self.is_killed(cur) {
                return false;
            }
            cur = nodes[cur as usize].parent;
            guard += 1;
        }
        true
    }

    /// Flags of the nearest indexed ancestor of `key` (for inherited user / hidden ranking).
    pub fn parent_flags(&self, key: &str) -> u8 {
        let mut k = key;
        while let Some(i) = k.rfind('\\') {
            k = &k[..i];
            match self.overlay.get(k) {
                Some(Touch::Present(e)) => return e.flags & (FLAG_USER | FLAG_HIDDEN),
                Some(Touch::Gone(_)) => return 0,
                None => {}
            }
            if let Some(id) = self.base.lookup(k) {
                return self.base.nodes()[id as usize].flags & (FLAG_USER | FLAG_HIDDEN);
            }
        }
        0
    }

    pub fn apply(&mut self, ops: Vec<Op>) {
        for op in ops {
            match op {
                Op::Upsert(e) => self.upsert(e),
                Op::Remove(full) => self.remove(&full),
            }
        }
    }

    fn upsert(&mut self, mut e: Entry) {
        let key = fold_path(&e.full);
        self.seq += 1;
        e.seq = self.seq;
        // A directory upsert replaces its base subtree: the planner crawled it fresh.
        if let Some(id) = self.base.lookup(&key) {
            self.kill(id);
        }
        if !matches!(self.overlay.insert(key, Touch::Present(e)), Some(Touch::Present(_))) {
            self.present += 1;
        }
    }

    fn remove(&mut self, full: &str) {
        let key = fold_path(full);
        self.seq += 1;
        let in_base = self.base.lookup(&key);
        if let Some(id) = in_base {
            self.kill(id);
        }
        let lo = format!("{key}\\");
        let hi = format!("{key}]");
        let below: Vec<String> = self.overlay.range(lo..hi).map(|(k, _)| k.clone()).collect();
        for k in below {
            if let Some(Touch::Present(_)) = self.overlay.remove(&k) {
                self.present -= 1;
            }
        }
        // A temp file created and deleted again needs no marker unless the base has (or the base
        // being built may have) that path: churn must not grow the overlay.
        if in_base.is_some() || self.building {
            if let Some(Touch::Present(_)) = self.overlay.insert(key, Touch::Gone(self.seq)) {
                self.present -= 1;
            }
        } else if let Some(Touch::Present(_)) = self.overlay.remove(&key) {
            self.present -= 1;
        }
    }

    /// Direct overlay children of folded dir `key`: `(folded child key, entry or None if gone)`.
    pub fn overlay_children(&self, key: &str) -> Vec<(String, bool)> {
        let lo = format!("{key}\\");
        let hi = format!("{key}]");
        self.overlay
            .range(lo.clone()..hi)
            .filter(|(k, _)| !k[lo.len()..].contains('\\'))
            .map(|(k, t)| (k.clone(), matches!(t, Touch::Present(_))))
            .collect()
    }

    /// Moves onto a freshly built base. Overlay entries the new base already reflects are dropped:
    /// everything up to `cutoff` (crawl start / compaction snapshot), except `Present` entries the
    /// new base still lacks, and `Gone` markers for paths the new base does not have. The rest stay
    /// authoritative and re-tombstone their new base node.
    pub fn rebase(&mut self, base: Arc<Base>, cutoff: u64) {
        self.base = base;
        self.dead = Vec::new();
        self.dead_count = 0;
        self.dir_time.clear();
        let old = std::mem::take(&mut self.overlay);
        self.present = 0;
        for (key, t) in old {
            let found = self.base.lookup(&key);
            let keep = match t {
                Touch::Present(_) => t.seq() > cutoff || found.is_none(),
                // A deletion marker only matters while the base still has the path.
                Touch::Gone(_) => t.seq() > cutoff && found.is_some(),
            };
            if !keep {
                continue;
            }
            if let Some(id) = found {
                self.kill(id);
            }
            if matches!(t, Touch::Present(_)) {
                self.present += 1;
            }
            self.overlay.insert(key, t);
        }
    }

    /// Effective entry count (base live estimate + overlay).
    pub fn len(&self) -> usize {
        self.base.len().saturating_sub(self.dead_count) + self.present
    }

    pub fn is_empty(&self) -> bool {
        self.base.len() == 0 && self.present == 0
    }

    /// Root nodes of the base (folded) — used for `covers_dir`.
    pub fn base_roots(&self) -> Vec<String> {
        self.base.root_keys()
    }

    /// Snapshot of what a merge-compaction needs (taken under the read lock).
    pub fn compaction_input(&self) -> (Arc<Base>, Vec<u64>, Vec<Entry>, HashMap<u32, u32>, u64) {
        let entries = self
            .overlay
            .values()
            .filter_map(|t| match t {
                Touch::Present(e) => Some(e.clone()),
                Touch::Gone(_) => None,
            })
            .collect();
        (self.base.clone(), self.dead.clone(), entries, self.dir_time.clone(), self.seq)
    }
}

/// Merge-compaction: live base nodes + overlay entries -> a new BFS-ordered builder (no disk crawl).
pub(crate) fn merge(
    base: &Base,
    dead: &[u64],
    overlay: Vec<Entry>,
    dir_time: &HashMap<u32, u32>,
    rules: super::rules::Rules,
) -> super::base::IndexBuilder {
    use super::base::IndexBuilder;
    let killed = |id: usize| dead.get(id / 64).is_some_and(|w| w & (1 << (id % 64)) != 0);
    let mut by_parent: HashMap<String, Vec<Entry>> = HashMap::new();
    for e in overlay {
        let key = fold_path(&e.full);
        let parent = match key.rfind('\\') {
            Some(i) => key[..i].to_owned(),
            None => continue,
        };
        by_parent.entry(parent).or_default().push(e);
    }
    enum Src {
        Base(u32),
        Over,
    }
    let mut b = IndexBuilder::with_rules(Vec::new(), rules);
    let mut src: Vec<Src> = Vec::with_capacity(base.len() + 16);
    let nodes = base.nodes();
    for r in 0..base.root_count() {
        if killed(r) {
            continue;
        }
        let n = nodes[r];
        b.push(NO_PARENT, base.name(r), n.flags, u64::from(n.size), u64::from(*dir_time.get(&(r as u32)).unwrap_or(&n.mtime)));
        src.push(Src::Base(r as u32));
    }
    let mut cursor = 0;
    while cursor < b.nodes.len() {
        let id = cursor as u32;
        cursor += 1;
        if !b.nodes[id as usize].is_dir() {
            continue;
        }
        // Gather live base children + overlay children, then push them as one name-sorted run.
        let mut kids: Vec<(String, u8, u64, u64, Src)> = Vec::new();
        if let Src::Base(old) = src[id as usize] {
            for c in base.children(old) {
                if killed(c) {
                    continue;
                }
                let n = nodes[c];
                let t = if n.is_dir() { *dir_time.get(&(c as u32)).unwrap_or(&n.mtime) } else { n.mtime };
                kids.push((base.name(c).to_owned(), n.flags, u64::from(n.size), u64::from(t), Src::Base(c as u32)));
            }
        }
        if !by_parent.is_empty() {
            let key = fold_path(&b.full_path(id as usize));
            if let Some(over) = by_parent.remove(&key) {
                for e in over {
                    kids.push((e.name().to_owned(), e.flags, e.size, e.mtime, Src::Over));
                }
            }
        }
        kids.sort_by(|a, b| fold_cmp(&a.0, &b.0));
        for (name, flags, size, t, s) in kids {
            b.push(id, &name, flags, size, t);
            src.push(s);
        }
    }
    b
}
