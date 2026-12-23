//! Query parsing, candidate narrowing and ranking over base + overlay.
//!
//! Ranking (per name term): exact name > exact stem (`cargo` -> `Cargo.toml`) > prefix > word start
//! (`_ - . space ( [`, camelCase, letter/digit) > substring; a term found only in the folder path
//! still matches (relaxed pass) but ranks below every name match. Then: user folders +200, recently
//! created / modified up to +160 (halved for hidden), hidden / system -100, shorter names first.

use std::thread;

use super::base::{fnv1a, trigram, Base, FLAG_DIR, FLAG_HIDDEN, FLAG_USER};
use super::fs::{fold, fold_path, path_strictly_under};
use super::live::{Entry, Live, Touch};
use super::FileHit;

/// Max name-order candidates scanned for a query whose terms are all 1–2 bytes.
const PREFIX_CAP: usize = 30_000;
/// Candidate count above which evaluation fans out over scoped threads (one short burst per query).
const PAR_THRESHOLD: usize = 12_000;
/// Upper bound of that fan-out.
const MAX_THREADS: usize = 8;
/// Per-term candidate budget of the relaxed (term-in-folder-path) pass.
const RELAXED_CAP: usize = 40_000;

#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub names: Vec<String>,
    pub paths: Vec<String>,
    pub exts: Vec<u32>,
    ext_texts: Vec<String>,
    mask: u64,
}

fn tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in raw.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                if !quoted && !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

impl Parsed {
    pub fn parse(raw: &str) -> Self {
        let mut p = Self::default();
        let add_ext = |p: &mut Self, e: &str| {
            let e = e.trim().trim_start_matches('.');
            if !e.is_empty() && e.len() <= 16 {
                p.exts.push(fnv1a(e.as_bytes()));
                p.ext_texts.push(e.to_owned());
            }
        };
        for tok in tokens(raw) {
            let low = fold(&tok).into_owned();
            if let Some(rest) = low.strip_prefix("ext:") {
                for e in rest.split([';', ',']) {
                    add_ext(&mut p, e);
                }
            } else if let Some(rest) = low.strip_prefix("*.").filter(|r| !r.contains(['*', '?', '\\', '/'])) {
                add_ext(&mut p, rest);
            } else if low.contains(['\\', '/']) {
                p.paths.push(low.replace('/', "\\"));
            } else {
                for piece in low.split(['*', '?']).filter(|s| !s.is_empty()) {
                    p.mask |= super::base::char_mask(piece);
                    p.names.push(piece.to_owned());
                }
            }
        }
        p
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.paths.is_empty() && self.exts.is_empty()
    }
}

pub(crate) fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if hay.is_ascii() && needle.is_ascii() {
        let (h, n) = (hay.as_bytes(), needle.as_bytes());
        if n.len() > h.len() {
            return None;
        }
        let first = n[0];
        (0..=h.len() - n.len()).find(|&i| {
            h[i].to_ascii_lowercase() == first && h[i + 1..i + n.len()].iter().zip(&n[1..]).all(|(a, b)| a.to_ascii_lowercase() == *b)
        })
    } else {
        hay.to_lowercase().find(needle)
    }
}

fn word_start(name: &str, pos: usize) -> bool {
    let b = name.as_bytes();
    let (Some(&prev), Some(&cur)) = (b.get(pos.wrapping_sub(1)), b.get(pos)) else { return false };
    matches!(prev, b' ' | b'_' | b'-' | b'.' | b'(' | b'[' | b'+' | b',' | b'&' | b'@' | b'#')
        || (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
        || (prev.is_ascii_alphabetic() && cur.is_ascii_digit())
        || (prev.is_ascii_digit() && cur.is_ascii_alphabetic())
}

fn term_score(name: &str, t: &str, pos: usize, is_dir: bool) -> i32 {
    let mut s = 300;
    if pos == 0 && name.len() == t.len() {
        s += 1000;
    } else if pos == 0 && !is_dir && name.rfind('.') == Some(t.len()) {
        s += 700;
    } else if pos == 0 {
        s += 450;
    } else if word_start(name, pos) {
        s += 250;
    }
    if t.starts_with('.') && pos + t.len() == name.len() {
        s += 300;
    }
    s - pos.min(40) as i32 * 4
}

fn recency(now: u64, t: u64) -> i32 {
    if t == 0 || t > now + 86_400 {
        return 0;
    }
    match now.saturating_sub(t) {
        0..3_600 => 160,
        3_600..86_400 => 120,
        86_400..604_800 => 80,
        604_800..2_592_000 => 40,
        _ => 0,
    }
}

fn common(flags: u8, time: u64, name_len: usize, now: u64) -> i32 {
    let mut s = -((name_len.min(80) / 4) as i32);
    if flags & FLAG_USER != 0 {
        s += 200;
    }
    // AppData / ProgramData churn constantly: keep them findable but below the user's own files.
    if flags & FLAG_HIDDEN != 0 {
        s += recency(now, time) / 2 - 100;
    } else {
        s += recency(now, time);
    }
    if flags & FLAG_DIR == 0 {
        s += 10;
    }
    s
}

struct Ctx<'a> {
    p: &'a Parsed,
    scope: Option<&'a str>,
    now: u64,
}

/// A candidate's searchable fields (base node or overlay entry).
struct View<'a> {
    name: &'a str,
    flags: u8,
    time: u64,
    ext_hash: u32,
    mask: u64,
}

impl Ctx<'_> {
    fn path_ok(&self, full: &str, s: &mut i32) -> bool {
        if let Some(sc) = self.scope {
            if !path_strictly_under(full, sc) {
                return false;
            }
        }
        for pt in &self.p.paths {
            let Some(at) = full.find(pt.as_str()) else { return false };
            *s += 120;
            if at == 0 && full.len() == pt.len() {
                *s += 600;
            } else if pt.ends_with('\\') && !full[at + pt.len()..].contains('\\') {
                *s += 100;
            }
        }
        true
    }

    fn eval(&self, v: &View, full: impl FnOnce() -> String) -> Option<i32> {
        let is_dir = v.flags & FLAG_DIR != 0;
        let p = self.p;
        if !p.exts.is_empty() && (is_dir || !p.exts.contains(&v.ext_hash)) {
            return None;
        }
        if v.mask & p.mask != p.mask {
            return None;
        }
        let mut s = 0;
        for t in &p.names {
            let pos = find_ci(v.name, t)?;
            s += term_score(v.name, t, pos, is_dir);
        }
        if (!p.paths.is_empty() || self.scope.is_some()) && !self.path_ok(&full(), &mut s) {
            return None;
        }
        if p.names.is_empty() {
            s += 200;
        }
        Some(s + common(v.flags, v.time, v.name.len(), self.now))
    }

    /// Multi-term fallback: every term in the name or the folder path, at least one in the name.
    fn eval_relaxed(&self, v: &View, full: impl FnOnce() -> String) -> Option<i32> {
        let is_dir = v.flags & FLAG_DIR != 0;
        let p = self.p;
        if !p.exts.is_empty() && (is_dir || !p.exts.contains(&v.ext_hash)) {
            return None;
        }
        let f = full();
        let dir = &f[..f.rfind('\\').unwrap_or(0)];
        let (mut s, mut in_name) = (-150, 0);
        for t in &p.names {
            if let Some(pos) = find_ci(v.name, t) {
                s += term_score(v.name, t, pos, is_dir);
                in_name += 1;
            } else if dir.contains(t.as_str()) {
                s += 40;
            } else {
                return None;
            }
        }
        if in_name == 0 || in_name == p.names.len() || !self.path_ok(&f, &mut s) {
            return None;
        }
        Some(s + common(v.flags, v.time, v.name.len(), self.now))
    }
}

fn entry_view(e: &Entry) -> View<'_> {
    View { name: e.name(), flags: e.flags, time: e.mtime, ext_hash: e.ext_hash, mask: e.char_mask }
}

fn intersect(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (small, big) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(small.len());
    if big.len() / small.len().max(1) > 16 {
        let mut lo = 0;
        for &x in small {
            match big[lo..].binary_search(&x) {
                Ok(i) => {
                    out.push(x);
                    lo += i + 1;
                }
                Err(i) => lo += i,
            }
            if lo >= big.len() {
                break;
            }
        }
    } else {
        let (mut i, mut j) = (0, 0);
        while i < small.len() && j < big.len() {
            match small[i].cmp(&big[j]) {
                std::cmp::Ordering::Equal => {
                    out.push(small[i]);
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
            }
        }
    }
    out
}

enum Cands {
    Ids(Vec<u32>),
    All,
}

/// Narrowing list per text: the intersection of its two rarest trigram postings (`None` if a
/// trigram is absent: no base match possible). Texts shorter than 3 bytes add nothing.
fn trigram_lists<'b>(base: &Base, texts: impl Iterator<Item = &'b str>, lists: &mut Vec<Vec<u32>>) -> Option<()> {
    for t in texts {
        let mut per: Vec<(usize, u32)> = Vec::new();
        for w in t.as_bytes().windows(3) {
            let tg = trigram(w[0], w[1], w[2]);
            per.push((base.tg_len(tg)?, tg));
        }
        per.sort_unstable();
        per.dedup_by_key(|p| p.1);
        match per.as_slice() {
            [] => {}
            [(_, a)] => lists.push(base.tg_ids(*a)),
            [(_, a), (_, b), ..] => lists.push(intersect(&base.tg_ids(*a), &base.tg_ids(*b))),
        }
    }
    Some(())
}

/// Intersects per-text lists (smallest first); remaining terms are verified per candidate.
fn narrow(lists: &mut [Vec<u32>]) -> Vec<u32> {
    lists.sort_unstable_by_key(Vec::len);
    let mut acc = std::mem::take(&mut lists[0]);
    for l in &lists[1..] {
        if acc.len() < 48 {
            break; // the remaining checks are cheaper per candidate than another intersection
        }
        acc = intersect(&acc, l);
    }
    acc
}

fn base_candidates(base: &Base, p: &Parsed) -> Cands {
    if !base.has_trigrams() {
        return Cands::All;
    }
    let mut lists: Vec<Vec<u32>> = Vec::new();
    let long_names = p.names.iter().filter(|t| t.len() >= 3).map(String::as_str);
    if trigram_lists(base, long_names, &mut lists).is_none() {
        return Cands::Ids(Vec::new());
    }
    if p.names.is_empty() {
        // Path-only query: the last segment names the entry (`docs\rep` -> names containing `rep`).
        for pt in &p.paths {
            let seg = pt.rsplit('\\').next().unwrap_or("");
            if seg.len() >= 3 {
                if trigram_lists(base, std::iter::once(seg), &mut lists).is_none() {
                    return Cands::Ids(Vec::new());
                }
            } else if seg.is_empty() && lists.is_empty() {
                // `C:\Users\me\Documents\` lists that folder's children.
                let dir = fold_path(pt);
                return match base.lookup(&dir) {
                    Some(id) => Cands::Ids(base.children(id).map(|i| i as u32).collect()),
                    None => Cands::Ids(Vec::new()),
                };
            }
        }
    }
    if let [ext] = p.ext_texts.as_slice() {
        let dotted = format!(".{ext}");
        if dotted.len() >= 3 && trigram_lists(base, std::iter::once(dotted.as_str()), &mut lists).is_none() {
            return Cands::Ids(Vec::new());
        }
    }
    if !lists.is_empty() {
        return Cands::Ids(narrow(&mut lists));
    }
    match p.names.iter().max_by_key(|t| t.len()) {
        Some(short) => Cands::Ids(base.prefix_ids(short, PREFIX_CAP)),
        None => Cands::All,
    }
}

type Scored = (i32, u32, u32);

#[inline(always)]
fn prefetch(p: *const u8) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a prefetch hint never faults, whatever the address.
    unsafe {
        std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(p.cast());
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = p;
}

fn keep_top(v: &mut Vec<Scored>, k: usize) {
    if v.len() > k {
        v.select_nth_unstable_by(k, |a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        v.truncate(k);
    }
}

/// Scores `ids` (fanned out over up to 4 scoped threads for very large candidate sets).
fn score_ids(live: &Live, ctx: &Ctx, ids: &[u32], k: usize, relaxed: bool) -> Vec<Scored> {
    let base = &*live.base;
    let (nodes, names) = base.raw();
    let roots = base.root_count();
    let check_dead = live.dead_count > 0;
    let run = |chunk: &[u32]| -> Vec<Scored> {
        let mut out = Vec::new();
        for (i, &id) in chunk.iter().enumerate() {
            // Candidates are ascending but sparse: hide DRAM latency by touching nodes 16 ahead and
            // the names of nodes 8 ahead (their node lines arrived meanwhile).
            if let Some(&ahead) = chunk.get(i + 16) {
                prefetch(nodes.as_ptr().wrapping_add(ahead as usize).cast());
            }
            if let Some(m) = chunk.get(i + 8).and_then(|&a| nodes.get(a as usize)) {
                prefetch(names.as_ptr().wrapping_add(m.name_off as usize));
            }
            let Some(n) = nodes.get(id as usize) else { continue };
            if (id as usize) < roots || (check_dead && !live.alive(id)) {
                continue;
            }
            let Ok(name) = std::str::from_utf8(super::base::node_name(names, n)) else { continue };
            let v = View { name, flags: n.flags, time: u64::from(n.mtime), ext_hash: n.ext_hash, mask: n.char_mask };
            let full = || base.full_folded(id as usize);
            let s = if relaxed { ctx.eval_relaxed(&v, full) } else { ctx.eval(&v, full) };
            if let Some(s) = s {
                out.push((s, v.time as u32, id));
                if out.len() >= k * 8 {
                    keep_top(&mut out, k);
                }
            }
        }
        keep_top(&mut out, k);
        out
    };
    if ids.len() < PAR_THRESHOLD {
        return run(ids);
    }
    let n = thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, MAX_THREADS).min(ids.len() / (PAR_THRESHOLD / 2));
    let chunk = ids.len().div_ceil(n);
    thread::scope(|sc| {
        let handles: Vec<_> = ids.chunks(chunk).map(|c| sc.spawn(move || run(c))).collect();
        let mut all: Vec<Scored> = handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect();
        keep_top(&mut all, k);
        all
    })
}

enum Hit<'a> {
    Base(u32),
    Over(&'a Entry),
}

/// Full search over the live view. `drives`: `GetLogicalDrives` mask (hits on absent drives are dropped).
pub(crate) fn search(live: &Live, raw: &str, scope: Option<&str>, limit: usize, now: u64, drives: u32) -> Vec<FileHit> {
    let p = Parsed::parse(raw);
    if p.is_empty() || limit == 0 || live.is_empty() {
        return Vec::new();
    }
    let ctx = Ctx { p: &p, scope, now };
    let k = limit * 3 + 8;
    let base = &*live.base;
    let mut scored: Vec<(i32, u64, Hit)> = Vec::new();

    let ids: Vec<u32> = match base_candidates(base, &p) {
        Cands::Ids(ids) => ids,
        Cands::All => (base.root_count() as u32..base.len() as u32).collect(),
    };
    scored.extend(score_ids(live, &ctx, &ids, k, false).into_iter().map(|(s, t, id)| (s, u64::from(t), Hit::Base(id))));
    for t in live.overlay.values() {
        if let Touch::Present(e) = t {
            if let Some(s) = ctx.eval(&entry_view(e), || fold_path(&e.full)) {
                scored.push((s, e.mtime, Hit::Over(e)));
            }
        }
    }

    if scored.len() < limit && p.names.len() >= 2 {
        let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
        for t in p.names.iter().filter(|t| t.len() >= 3) {
            let mut lists = Vec::new();
            if trigram_lists(base, std::iter::once(t.as_str()), &mut lists).is_none() || lists.is_empty() {
                continue;
            }
            let mut ids = narrow(&mut lists);
            ids.truncate(RELAXED_CAP);
            ids.retain(|id| seen.insert(*id));
            scored.extend(score_ids(live, &ctx, &ids, k, true).into_iter().map(|(s, t, id)| (s, u64::from(t), Hit::Base(id))));
        }
        for t in live.overlay.values() {
            if let Touch::Present(e) = t {
                if let Some(s) = ctx.eval_relaxed(&entry_view(e), || fold_path(&e.full)) {
                    scored.push((s, e.mtime, Hit::Over(e)));
                }
            }
        }
    }

    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let mut seen = std::collections::HashSet::with_capacity(limit * 2);
    let mut out = Vec::with_capacity(limit);
    for (score, _, hit) in scored {
        let (name, dir, full, is_dir, size, time) = match hit {
            Hit::Base(id) => {
                let n = base.nodes()[id as usize];
                let (dir, full) = base.dir_and_full(id as usize);
                (base.name(id as usize).to_owned(), dir, full, n.is_dir(), u64::from(n.size), u64::from(n.mtime))
            }
            Hit::Over(e) => (e.name().to_owned(), e.dir().to_owned(), e.full.to_string(), e.is_dir(), e.size, e.mtime),
        };
        if !drive_present(&full, drives) || !seen.insert(fold_path(&full)) {
            continue;
        }
        let size_bytes = if size == u64::from(u32::MAX) && !is_dir {
            super::fs::stat(&full).map_or(size, |s| s.size)
        } else {
            size
        };
        out.push(FileHit { name, dir, full_path: full, is_dir, size_bytes, modified_epoch: time, score });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn drive_present(full: &str, mask: u32) -> bool {
    let b = full.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return mask & (1 << (b[0].to_ascii_uppercase() - b'A')) != 0;
    }
    true
}

/// Scores an arbitrary directory entry (bounded direct scan while the index is still cold).
pub(crate) fn score_loose(p: &Parsed, name: &str, flags: u8, time: u64, full_folded: &str, now: u64) -> Option<i32> {
    let ctx = Ctx { p, scope: None, now };
    let ext = if flags & FLAG_DIR != 0 { 0 } else { super::base::ext_hash(name) };
    let v = View { name, flags, time, ext_hash: ext, mask: super::base::char_mask(name) };
    ctx.eval(&v, || full_folded.to_owned())
}
