use super::*;
use std::fs as stdfs;

fn now() -> u64 {
    unix_now()
}

fn synthetic(count: usize) -> FileIndex {
    let mut b = IndexBuilder::new(vec![r"c:\users\demo\documents".into()]);
    let c = b.add_root(Path::new(r"C:\"));
    let d = b.add_root(Path::new(r"D:\"));
    let users = b.push_child(c, "Users", true, 0, 0);
    let demo = b.push_child(users, "Demo", true, 0, 0);
    let docs = b.push(demo, "Documents", FLAG_DIR | FLAG_USER, 0, 0);
    let appdata = b.push(demo, "AppData", FLAG_DIR | FLAG_HIDDEN, 0, 0);
    let proj = b.push_child(d, "Projects", true, 0, 0);
    let aether = b.push_child(proj, "AetherShell", true, 0, 0);
    let t = now();
    b.push_child(docs, "Quarterly Report 2026.pdf", false, 240_000, t - 600);
    b.push_child(docs, "Notes.md", false, 4_200, t - 3600);
    b.push_child(docs, "Über Straße.txt", false, 10, t - 7200);
    b.push_child(docs, "日本語メモ.txt", false, 10, t - 7200);
    b.push_child(docs, "my-file (final).docx", false, 10, t - 86_400 * 3);
    b.push_child(aether, "report_draft.txt", false, 1_100, t - 86_400 * 60);
    b.push_child(aether, "Cargo.toml", false, 900, t - 7200);
    b.push_child(aether, "README.md", false, 900, t - 86_400 * 90);
    b.push_child(aether, "cargo", true, 0, t - 86_400 * 90);
    b.push_child(appdata, "report_cache.bin", false, 10, t - 60);
    b.push_child(proj, "x", false, 1, t - 86_400 * 400);
    for i in 0..count {
        b.push_child(aether, &format!("asset_{i:05}_texture.png"), false, 1024, t - 86_400 * 40);
    }
    b.finish()
}

fn names(hits: &[FileHit]) -> Vec<&str> {
    hits.iter().map(|h| h.name.as_str()).collect()
}

#[test]
fn ranking_exact_prefix_wordstart_substring_and_scopes() {
    let idx = synthetic(200);
    let hits = idx.search("report", None, 10);
    assert_eq!(names(&hits)[..3], ["Quarterly Report 2026.pdf", "report_draft.txt", "report_cache.bin"]);
    assert_eq!(idx.search("quarterly 2026", None, 10)[0].full_path, r"C:\Users\Demo\Documents\Quarterly Report 2026.pdf");
    assert_eq!(idx.search("report ext:pdf", None, 10)[0].name, "Quarterly Report 2026.pdf");
    assert_eq!(idx.search("ext:toml", None, 10)[0].name, "Cargo.toml");
    assert_eq!(idx.search("*.toml", None, 10)[0].name, "Cargo.toml");
    assert_eq!(names(&idx.search(".pdf", None, 10)), ["Quarterly Report 2026.pdf"]);
    // Exact folder name beats a stem match; both beat substrings.
    assert_eq!(names(&idx.search("cargo", None, 10))[..2], ["cargo", "Cargo.toml"]);
    assert_eq!(idx.search(r"projects\aether report", None, 10)[0].name, "report_draft.txt");
    assert_eq!(idx.search("report", Some(Path::new(r"D:\Projects\AetherShell")), 10)[0].name, "report_draft.txt");
    assert!(idx.covers_dir(Path::new(r"D:\Projects\AetherShell")));
    assert!(!idx.covers_dir(Path::new(r"E:\Unindexed")));
    assert!(idx.search("zzzz_no_such_file", None, 10).is_empty());
}

#[test]
fn query_edge_cases() {
    let idx = synthetic(50);
    // 1–2 character queries (name-order prefix path).
    assert_eq!(idx.search("x", None, 5)[0].name, "x");
    assert!(names(&idx.search("no", None, 5)).contains(&"Notes.md"));
    // Folders are results too.
    assert!(idx.search("aethershell", None, 5).iter().any(|h| h.is_dir && h.name == "AetherShell"));
    // Unicode, case-insensitive; non-ASCII-only terms (no ASCII trigrams).
    assert_eq!(idx.search("über", None, 5)[0].name, "Über Straße.txt");
    assert_eq!(idx.search("STRASSE", None, 5).len(), 0); // no ß folding beyond lowercase
    assert_eq!(idx.search("straße", None, 5)[0].name, "Über Straße.txt");
    assert_eq!(idx.search("日本", None, 5)[0].name, "日本語メモ.txt");
    // Punctuation, quotes, wildcards.
    assert_eq!(idx.search("my-file", None, 5)[0].name, "my-file (final).docx");
    assert_eq!(idx.search("\"file (final)\"", None, 5)[0].name, "my-file (final).docx");
    assert_eq!(idx.search("my*final", None, 5)[0].name, "my-file (final).docx");
    assert_eq!(idx.search("(final)", None, 5)[0].name, "my-file (final).docx");
    // A term found only in the folder path still matches (ranked below name matches).
    assert_eq!(idx.search("aethershell readme", None, 5)[0].name, "README.md");
    // Path typed as a folder lists its children.
    let kids = idx.search(r"C:\Users\Demo\Documents\", None, 20);
    assert!(kids.iter().any(|h| h.name == "Notes.md"));
    assert!(kids.iter().all(|h| h.dir.eq_ignore_ascii_case(r"C:\Users\Demo\Documents")));
    // Full path of a file.
    assert_eq!(idx.search(r"d:\projects\aethershell\cargo.toml", None, 5)[0].name, "Cargo.toml");
    // Hidden locations rank below equivalent visible ones but are still returned.
    assert!(names(&idx.search("report", None, 10)).contains(&"report_cache.bin"));
}

#[test]
fn mmap_roundtrip_keeps_bfs_lookups() {
    let idx = synthetic(50);
    let dir = std::env::temp_dir().join(format!("aether-idx-v3-rt-{}", std::process::id()));
    let path = dir.join("file-index.v3.1.bin");
    let _ = stdfs::remove_dir_all(&dir);
    idx.save_to_path(&path).unwrap();
    {
        let loaded = FileIndex::load_from_path(&path).expect("mmap v3 index");
        assert_eq!(loaded.len(), idx.len());
        assert_eq!(loaded.search("quarterly 2026", None, 5)[0].name, "Quarterly Report 2026.pdf");
        assert_eq!(loaded.search("notes.md", None, 5).len(), 1);
        let l = loaded.live.read();
        let id = l.base.lookup(r"c:\users\demo\documents\notes.md").expect("lookup");
        assert_eq!(l.base.full(id as usize), r"C:\Users\Demo\Documents\Notes.md");
        assert!(l.base.lookup(r"c:\users\demo\missing.txt").is_none());
    }
    let ro = FileIndexHandle::start_readonly_at(Some(path.clone()));
    assert_eq!(ro.query_in_dir(Path::new(r"C:\Users\Demo\Documents"), "report", 5).expect("covered")[0].name, "Quarterly Report 2026.pdf");
    drop(ro);
    let _ = stdfs::remove_dir_all(&dir);
}

#[test]
fn overlay_create_rename_delete_and_merge() {
    let idx = synthetic(10);
    let t = now();
    let entry = |p: &str, dir: bool| Entry::new(p.into(), if dir { FLAG_DIR } else { 0 }, 5, t);
    {
        let mut l = idx.live.write();
        // Create.
        l.apply(vec![Op::Upsert(entry(r"D:\Projects\AetherShell\zq_new_obscure.weird", false))]);
        // Rename a base file.
        l.apply(vec![
            Op::Remove(r"C:\Users\Demo\Documents\Notes.md".into()),
            Op::Upsert(entry(r"C:\Users\Demo\Documents\Renamed Notes.md", false)),
        ]);
        // Delete a base folder (whole subtree) and an overlay-only file.
        l.apply(vec![Op::Remove(r"C:\Users\Demo\AppData".into())]);
        l.apply(vec![Op::Upsert(entry(r"D:\tmp_gone.txt", false)), Op::Remove(r"D:\tmp_gone.txt".into())]);
        // Re-creating a deleted path revives it.
        l.apply(vec![Op::Upsert(entry(r"C:\Users\Demo\AppData", true))]);
    }
    assert_eq!(idx.search("zq_new_obscure", None, 5)[0].full_path, r"D:\Projects\AetherShell\zq_new_obscure.weird");
    assert!(idx.search("notes.md", None, 5).iter().all(|h| h.name == "Renamed Notes.md"));
    assert!(idx.search("report_cache", None, 5).is_empty());
    assert!(idx.search("tmp_gone", None, 5).is_empty());
    assert_eq!(idx.search("appdata", None, 5)[0].name, "AppData");
    assert_eq!(idx.search("report", None, 10).len(), 2);

    // Merge-compaction folds everything into a new base with identical answers and an empty delta.
    let (base, dead, entries, dt, cutoff) = idx.live.read().compaction_input();
    let merged = live::merge(&base, &dead, entries, &dt, Rules::default()).finish_base(Some(1));
    idx.live.write().rebase(Arc::new(merged), cutoff);
    {
        let l = idx.live.read();
        assert!(l.overlay.is_empty(), "delta folded into base");
        assert_eq!(l.dead_count, 0);
    }
    assert_eq!(idx.search("zq_new_obscure", None, 5).len(), 1);
    assert!(idx.search("notes.md", None, 5).iter().all(|h| h.name == "Renamed Notes.md"));
    assert!(idx.search("report_cache", None, 5).is_empty());
    assert_eq!(idx.search("report", None, 10).len(), 2);
    assert_eq!(idx.search("cargo", None, 5)[0].name, "cargo");
}

fn temp_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("aether-idx-{tag}-{}", std::process::id()));
    let _ = stdfs::remove_dir_all(&root);
    stdfs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn crawl_has_no_depth_or_noise_caps() {
    let root = temp_root("crawl");
    let mut deep = root.clone();
    for i in 0..40 {
        deep.push(format!("lvl{i:02}"));
    }
    stdfs::create_dir_all(&deep).unwrap();
    stdfs::write(deep.join("bottom_of_the_well.q7z"), b"x").unwrap();
    for d in ["node_modules\\pkg", ".git\\objects", "AppData\\Local\\Temp", "__pycache__"] {
        stdfs::create_dir_all(root.join(d)).unwrap();
        stdfs::write(root.join(d).join("needle_inside.bin"), b"x").unwrap();
    }
    stdfs::write(root.join("Ünïcödé Ñame.txt"), b"x").unwrap();
    let hidden = root.join("secret_hidden.cfg");
    stdfs::write(&hidden, b"x").unwrap();
    let _ = std::process::Command::new("attrib").arg("+h").arg(&hidden).status();
    let mut b = IndexBuilder::new(Vec::new());
    crawl_root_into(&root, &mut b, &AtomicBool::new(false), usize::MAX);
    let idx = b.finish();
    assert_eq!(idx.search("bottom_of_the_well", None, 5).len(), 1, "depth 40");
    assert_eq!(idx.search("needle_inside", None, 10).len(), 4, "dev/cache folders are indexed");
    assert_eq!(idx.search("ünïcödé", None, 5).len(), 1);
    assert_eq!(idx.search("secret_hidden", None, 5).len(), 1);
    assert_eq!(idx.search("lvl39", None, 5)[0].is_dir, true);
    let _ = stdfs::remove_dir_all(&root);
}

fn wait_for(h: &FileIndexHandle, q: &str, timeout: Duration, want: bool) -> Option<Duration> {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if h.query(q, 5).iter().any(|x| x.name.contains("zq")) == want {
            return Some(t0.elapsed());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[test]
fn watcher_finds_new_deep_file_within_two_seconds() {
    let root = temp_root("watch");
    let cache = temp_root("watch-cache");
    stdfs::write(root.join("seed.txt"), b"x").unwrap();
    let h = FileIndexHandle::start_with(IndexOptions {
        roots: Some(vec![root.clone()]),
        cache_dir: Some(cache.clone()),
        start_delay: Duration::ZERO,
        ..IndexOptions::default()
    });
    let t0 = Instant::now();
    while h.status().phase != IndexPhase::Ready && t0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(h.status().phase, IndexPhase::Ready);
    assert_eq!(h.query("seed", 5).len(), 1);

    // New deeply nested obscure file.
    let deep = root.join("a b").join("ç").join("d").join("e").join("f").join("g").join("h");
    stdfs::create_dir_all(&deep).unwrap();
    stdfs::write(deep.join("zq_obscure_ä7f3.weird"), b"x").unwrap();
    let took = wait_for(&h, "zq_obscure", Duration::from_secs(2), true).expect("new file visible within 2 s");
    eprintln!("new file visible after {took:?}");

    // Rename, then delete.
    stdfs::rename(deep.join("zq_obscure_ä7f3.weird"), deep.join("zq_renamed.weird")).unwrap();
    wait_for(&h, "zq_renamed", Duration::from_secs(2), true).expect("rename visible");
    assert!(h.query("zq_obscure", 5).is_empty());
    stdfs::remove_dir_all(root.join("a b")).unwrap();
    wait_for(&h, "zq_renamed", Duration::from_secs(2), false).expect("delete visible");

    // A folder moved in from outside the watched root brings its whole subtree.
    let outside = temp_root("watch-outside");
    stdfs::create_dir_all(outside.join("sub")).unwrap();
    stdfs::write(outside.join("sub").join("zq_moved_in.txt"), b"x").unwrap();
    if stdfs::rename(outside.join("sub"), root.join("moved")).is_ok() {
        wait_for(&h, "zq_moved_in", Duration::from_secs(2), true).expect("moved-in subtree visible");
    }
    h.shutdown();
    let _ = stdfs::remove_dir_all(&outside);
    std::thread::sleep(Duration::from_millis(100));
    let _ = stdfs::remove_dir_all(&root);
    let _ = stdfs::remove_dir_all(&cache);
}

/// An index over `root` without threads: change batches are fed in by hand.
fn hand_fed(root: &Path) -> Inner {
    let opts = IndexOptions { roots: Some(vec![root.to_path_buf()]), ..IndexOptions::default() };
    Inner::new(opts, false, false)
}

#[test]
fn a_replaced_folder_keeps_nothing_from_before() {
    let root = temp_root("replaced");
    let out = root.join("out");
    let touch = |i: &Inner, paths: &[&Path]| i.apply_paths(paths.iter().map(|p| p.to_string_lossy().into_owned()).collect());
    stdfs::create_dir_all(&out).unwrap();
    stdfs::write(out.join("zq_first.js"), b"x").unwrap();
    let i = hand_fed(&root);
    touch(&i, &[&out]);
    assert_eq!(i.index.search("zq_first", None, 5).len(), 1);

    // Folder and file in one batch, as when a build empties and refills its output folder.
    stdfs::rename(out.join("zq_first.js"), out.join("zq_second.js")).unwrap();
    touch(&i, &[&out, &out.join("zq_first.js"), &out.join("zq_second.js")]);
    assert!(i.index.search("zq_first", None, 5).is_empty(), "renamed inside a rescanned folder");
    assert_eq!(i.index.search("zq_second", None, 5).len(), 1);

    // Folder moved away and made again: only the folder itself is reported.
    stdfs::rename(&out, root.join("elsewhere")).unwrap();
    stdfs::create_dir_all(&out).unwrap();
    touch(&i, &[&out]);
    assert!(i.index.search("zq_second", None, 5).is_empty(), "left with the moved folder");
    let _ = stdfs::remove_dir_all(&root);
}

/// Windows may report a path by its short name (`PROGRA~1`), also when the item is already gone.
#[test]
fn a_gone_path_under_a_short_folder_name_is_expanded() {
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    let Some(long) = std::env::var_os("ProgramFiles").map(|p| p.to_string_lossy().into_owned()) else { return };
    let mut buf = [0u16; 260];
    // SAFETY: NUL-terminated input, writable buffer.
    let n = unsafe { GetShortPathNameW(&windows::core::HSTRING::from(long.as_str()), Some(&mut buf)) } as usize;
    let short = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    if !short.contains('~') {
        return; // short names are off on this drive
    }
    assert_eq!(fs::long_name(&short), long);
    assert_eq!(fs::long_name(&format!(r"{short}\zq gone\zq gone.txt")), format!(r"{long}\zq gone\zq gone.txt"));
    assert_eq!(fs::long_name(r"C:\zq~gone.txt"), r"C:\zq~gone.txt");
}

#[test]
fn startup_catch_up_finds_files_created_while_not_running() {
    let root = temp_root("catchup");
    let cache = temp_root("catchup-cache");
    stdfs::create_dir_all(root.join("docs")).unwrap();
    stdfs::write(root.join("docs").join("old.txt"), b"x").unwrap();
    let opts = IndexOptions {
        roots: Some(vec![root.clone()]),
        cache_dir: Some(cache.clone()),
        start_delay: Duration::ZERO,
        ..IndexOptions::default()
    };
    let h = FileIndexHandle::start_with(opts.clone());
    let t0 = Instant::now();
    while h.status().phase != IndexPhase::Ready && t0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(20));
    }
    h.shutdown();
    std::thread::sleep(Duration::from_millis(300));
    drop(h);
    assert!(newest_cache(&cache).is_some(), "base persisted");

    // "Shell not running": create + delete files, wait so folder times move.
    std::thread::sleep(Duration::from_millis(1100));
    stdfs::write(root.join("docs").join("zq_offline.txt"), b"x").unwrap();
    stdfs::remove_file(root.join("docs").join("old.txt")).unwrap();

    let h2 = FileIndexHandle::start_with(opts);
    // The mapped base answers immediately (no blocking re-crawl)...
    assert!(h2.has_data());
    let found = wait_for(&h2, "zq_offline", Duration::from_secs(10), true).expect("catch-up finds offline file");
    eprintln!("offline file visible {found:?} after restart");
    assert!(h2.query("old.txt", 5).is_empty());
    h2.shutdown();
    std::thread::sleep(Duration::from_millis(100));
    let _ = stdfs::remove_dir_all(&root);
    let _ = stdfs::remove_dir_all(&cache);
}

/// Realistic-ish synthetic tree with `n` entries, built directly in BFS order.
fn big_index(n: usize) -> FileIndex {
    const WORDS: &[&str] = &[
        "report", "invoice", "photo", "img", "screenshot", "project", "main", "index", "test", "data", "backup", "final",
        "draft", "notes", "budget", "config", "readme", "setup", "build", "module", "chrome", "cache", "log", "temp",
        "music", "video", "game", "save", "steam", "user", "assets", "texture", "model", "scene", "shader", "util",
    ];
    const EXTS: &[&str] = &["txt", "png", "jpg", "pdf", "docx", "rs", "js", "json", "dll", "exe", "log", "mp4", "cfg", "bin"];
    let mut b = IndexBuilder::new(Vec::new());
    let root = b.add_root(Path::new(r"C:\"));
    let t = now();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut dirs = vec![root];
    let mut next_dir = 0;
    while b.len() < n {
        let parent = dirs[next_dir % dirs.len()];
        next_dir += 1;
        let kids = 8 + (rnd() % 40) as usize;
        for _ in 0..kids {
            let r = rnd();
            let w1 = WORDS[(r % WORDS.len() as u64) as usize];
            let w2 = WORDS[((r >> 8) % WORDS.len() as u64) as usize];
            let num = (r >> 16) % 100_000;
            if r % 9 == 0 {
                let id = b.push(parent, &format!("{w1} {w2}"), FLAG_DIR, 0, t - (r >> 24) % 50_000_000);
                dirs.push(id);
            } else {
                let ext = EXTS[((r >> 40) % EXTS.len() as u64) as usize];
                b.push(parent, &format!("{w1}_{w2}{num}.{ext}"), 0, 1000, t - (r >> 24) % 50_000_000);
            }
        }
    }
    b.finish()
}

fn bench(idx: &FileIndex, queries: &[&str]) -> (Duration, Duration) {
    let mut times = Vec::new();
    for _ in 0..5 {
        for q in queries {
            let t0 = Instant::now();
            let hits = idx.search(q, None, 20);
            times.push(t0.elapsed());
            std::hint::black_box(hits);
        }
    }
    times.sort();
    (times[times.len() / 2], times[(times.len() * 99 / 100).min(times.len() - 1)])
}

const BENCH_QUERIES: &[&str] = &[
    "report", "budget_final4242", "png", "a", "re", "photo img", "ext:pdf", "*.json", ".rs", "main index",
    "screenshot 2026", "zz_nothing_here", "steam save", "readme", "texture12", "c", "project data", "log",
];

#[test]
fn query_latency_fast_on_fifty_thousand_entries() {
    let idx = big_index(50_000);
    let (p50, p99) = bench(&idx, BENCH_QUERIES);
    eprintln!("50k entries: p50 {p50:?} p99 {p99:?}");
    assert!(p99 < Duration::from_millis(60), "p99 {p99:?}");
}

/// Release gate: `cargo test --release -p aether-files -- --nocapture query_latency_three_million`.
#[test]
#[cfg_attr(debug_assertions, ignore)]
fn query_latency_three_million_entries() {
    let t0 = Instant::now();
    let idx = big_index(3_000_000);
    eprintln!("built {} entries in {:?}", idx.len(), t0.elapsed());
    let (p50, p99) = bench(&idx, BENCH_QUERIES);
    eprintln!("3M entries: p50 {p50:?} p99 {p99:?}");
    for q in BENCH_QUERIES {
        let t = Instant::now();
        let n = idx.search(q, None, 20).len();
        eprintln!("  {q:>18}: {n:>2} hits {:?}", t.elapsed());
    }
    assert!(p99 < Duration::from_millis(10), "p99 {p99:?}");
}

const CLASSES: &[(&str, &[&str])] = &[
    ("short", &["a", "c", "re", "sc", "x9"]),
    ("common word", &["report", "readme", "log", "png", "texture"]),
    ("two words", &["photo img", "main index", "steam save", "project data", "report pdf"]),
    ("extension", &["ext:pdf", "ext:rs", ".rs", "ext:pdf,docx", "ext:c", "report ext:pdf"]),
    ("wildcard", &["*.json", "*.png", "rep*txt", "main*.rs", "?udget"]),
    ("path", &[r"c:\", r"c:\report", r"report invoice\photo", r"main\", r"photo img\log"]),
    ("rare", &["budget_final4242", "texture12", "screenshot 2026", "photo_img77", "scene_util9"]),
    ("no match", &["zz_nothing_here", "qqqqq", "ext:zzz", "report zzzz", "xyzzy.pdf"]),
];

/// 1,000 samples for each kind of query, and where the time goes:
/// `cargo test --release -p aether-files -- --ignored --nocapture query_classes`.
#[test]
#[ignore = "release-only benchmark"]
fn query_classes_three_million_entries() {
    let idx = big_index(3_000_000);
    let mut slow = Vec::new();
    for (class, queries) in CLASSES {
        let mut times: Vec<Duration> = (0..1000)
            .map(|i| {
                let t0 = Instant::now();
                std::hint::black_box(idx.search(queries[i % queries.len()], None, 20));
                t0.elapsed()
            })
            .collect();
        times.sort();
        let at = |q: usize| times[(times.len() * q / 100).min(times.len() - 1)];
        eprintln!("{class:>12}: p50 {:?} p95 {:?} p99 {:?} max {:?}", at(50), at(95), at(99), times[times.len() - 1]);
        for q in *queries {
            let [pick, score, paths] = query::stages(&idx.live.read(), q, 20, now());
            eprintln!("  {q:>24}: candidates {pick:?}, scoring {score:?}, paths {paths:?}");
        }
        if at(99) >= Duration::from_millis(10) {
            slow.push(*class);
        }
    }
    assert!(slow.is_empty(), "p99 at or above 10 ms: {slow:?}");
}

/// The narrowed search finds exactly what reading every entry finds.
#[test]
fn search_agrees_with_reading_every_entry() {
    let idx = big_index(20_000);
    let live = idx.live.read();
    let base = &live.base;
    let all: Vec<(String, String, bool)> = (base.root_count()..base.len())
        .map(|i| (fold(base.name(i)).into_owned(), base.full_folded(i), base.nodes()[i].is_dir()))
        .collect();
    let ext = |name: &str, want: &[&str]| name.rsplit_once('.').is_some_and(|(_, e)| want.contains(&e));
    type Want<'a> = Box<dyn Fn(&str, &str, bool) -> bool + 'a>;
    let cases: Vec<(&str, Want)> = vec![
        ("report", Box::new(|n, _, _| n.contains("report"))),
        ("REPORT", Box::new(|n, _, _| n.contains("report"))),
        ("main index", Box::new(|n, _, _| n.contains("main") && n.contains("index"))),
        ("texture12", Box::new(|n, _, _| n.contains("texture12"))),
        ("ext:pdf", Box::new(|n, _, d| !d && ext(n, &["pdf"]))),
        ("ext:pdf,docx", Box::new(|n, _, d| !d && ext(n, &["pdf", "docx"]))),
        ("ext:pdf,zzz", Box::new(|n, _, d| !d && ext(n, &["pdf"]))),
        ("ext:zzz,yyy", Box::new(|_, _, _| false)),
        ("ext:c", Box::new(|n, _, d| !d && ext(n, &["c"]))),
        ("ext:c,rs", Box::new(|n, _, d| !d && ext(n, &["c", "rs"]))),
        (r"photo\rep", Box::new(|n, f, _| n.contains("rep") && f.contains(r"photo\rep"))),
        ("*.json", Box::new(|n, _, d| !d && ext(n, &["json"]))),
        ("report ext:rs", Box::new(|n, _, d| !d && n.contains("report") && ext(n, &["rs"]))),
        (".rs", Box::new(|n, _, _| n.contains(".rs"))),
        ("rep*txt", Box::new(|n, _, _| n.contains("rep") && n.contains("txt"))),
        (r"photo\ report", Box::new(|n, f, _| n.contains("report") && f.contains(r"photo\"))),
        ("re", Box::new(|n, _, _| n.starts_with("re"))),
        ("qqqqq", Box::new(|_, _, _| false)),
    ];
    for (q, want) in cases {
        let mut expect: Vec<&str> = all.iter().filter(|(n, f, d)| want(n, f, *d)).map(|(_, f, _)| f.as_str()).collect();
        expect.sort_unstable();
        expect.dedup();
        let hits = idx.search(q, None, 50_000);
        let relaxed = q.contains(' ') || q.contains("p*"); // a part may also match in the folder name, always ranked lower
        let mut got: Vec<String> = hits.iter().map(|h| fold_path(&h.full_path)).collect();
        assert!(hits.windows(2).all(|w| w[0].score >= w[1].score), "{q}: order");
        if relaxed {
            got.retain(|f| expect.binary_search(&f.as_str()).is_ok());
        }
        got.sort_unstable();
        assert_eq!(got, expect, "{q}");
        // The first page is the head of the full ranking.
        let page: Vec<i32> = idx.search(q, None, 20).iter().map(|h| h.score).collect();
        let head: Vec<i32> = hits.iter().take(20).map(|h| h.score).collect();
        if !relaxed {
            assert_eq!(page, head, "{q}: first page");
        }
    }
}

#[test]
fn walked_paths_match_the_plain_ones() {
    for idx in [big_index(20_000), synthetic(50)] {
        let live = idx.live.read();
        for step in [1, 7, 333] {
            let mut walk = query::PathWalk::new(&live.base);
            for i in (0..live.base.len()).step_by(step) {
                assert_eq!(walk.full(i as u32), live.base.full_folded(i));
            }
            // Out of order costs time, never correctness.
            for i in [live.base.len() - 1, 0, 5, 2] {
                assert_eq!(walk.full(i as u32), live.base.full_folded(i));
            }
        }
    }
}

/// Measures the real machine (read-only crawl of the fixed drives into a temp file):
/// `cargo test --release -p aether-files -- --ignored --nocapture real_drives`.
#[test]
#[ignore]
fn real_drives_measurement() {
    background_thread();
    let cache = temp_root("real");
    let rules = Rules::new(true, &[]);
    let user: Vec<String> = user_priority_roots(&[]).iter().map(|p| fold_path(&p.to_string_lossy())).collect();
    let (watched, extra) = drive_roots(true);
    eprintln!("watched {watched:?} crawl-only {extra:?}");
    let t0 = Instant::now();
    let mut b = IndexBuilder::with_rules(user, rules.clone());
    for r in watched.iter().chain(&extra) {
        b.add_root(Path::new(r));
    }
    b.crawl(&AtomicBool::new(false), usize::MAX);
    let crawled = t0.elapsed();
    let n = b.len();
    let t1 = Instant::now();
    let base = b.finish_base(None);
    let path = cache.join("file-index.v3.1.bin");
    base.save(&path).unwrap();
    drop(base);
    eprintln!(
        "entries {n}, crawl {crawled:?}, build+save {:?}, file {:.1} MB",
        t1.elapsed(),
        stdfs::metadata(&path).unwrap().len() as f64 / 1e6
    );
    let idx = FileIndex::load_from_path(&path).unwrap();
    let qs = ["report", "readme", "a", "pd", "ext:pdf", "screenshot", "cargo toml", ".exe", "zz_nothing_here", "steam", "log", "png", "x"];
    for q in qs {
        let t = Instant::now();
        let n = idx.search(q, None, 20).len();
        eprintln!("  first touch {q:>16}: {n:>2} hits {:?}", t.elapsed());
    }
    let (p50, p99) = bench(&idx, &qs);
    eprintln!("real index (warm): p50 {p50:?} p99 {p99:?}");
    // How many folders a catch-up would re-list right after a crawl (parent-listing vs stat times).
    let inner = Inner::new(IndexOptions { roots: Some(Vec::new()), cache_dir: None, ..IndexOptions::default() }, false, false);
    *inner.index.live.write() = Live::with_base(idx.live.read().base.clone());
    let t2 = Instant::now();
    let relisted = inner.catch_up(CATCHUP_THREADS);
    eprintln!("catch-up: {relisted} folders re-listed in {:?}, overlay {}", t2.elapsed(), inner.index.live.read().present);
    drop(idx);
    drop(inner);
    let _ = stdfs::remove_dir_all(&cache);
}

/// Watches the real internal drives for `AETHER_WATCH_SECS` (default 60) and reports wake-ups,
/// touched paths and the watcher thread's CPU time (read-only):
/// `cargo test --release -p aether-files -- --ignored --nocapture real_watch_churn`.
#[test]
#[ignore]
fn real_watch_churn() {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let secs: u64 = std::env::var("AETHER_WATCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let (watched, _) = drive_roots(false);
    // SAFETY: unnamed manual-reset event, closed with the process.
    let stop = unsafe { CreateEventW(None, true, false, None) }.unwrap();
    let stop_raw = stop.0 as isize;
    let handle = std::thread::spawn(move || {
        background_thread();
        let mut w = watch::Watcher::new(&watched, HANDLE(stop_raw as *mut _));
        // Applying batches (stat + overlay upsert) is part of the watcher's real cost.
        let inner = Inner::new(IndexOptions { cache_dir: None, ..IndexOptions::default() }, false, false);
        let (mut batches, mut paths, mut overflows) = (0, 0, 0);
        loop {
            match w.next() {
                watch::Batch::Stop => break,
                watch::Batch::Changes { paths: p, overflow } => {
                    batches += 1;
                    paths += p.len();
                    overflows += overflow.len();
                    inner.apply_paths(p);
                }
            }
        }
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: valid pseudo-handle and out-pointers.
        unsafe {
            let _ = GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u);
        }
        let ms = |f: FILETIME| ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) / 10_000;
        eprintln!("overlay after run: {} entries", inner.index.live.read().present);
        (batches, paths, overflows, ms(k) + ms(u))
    });
    std::thread::sleep(Duration::from_secs(secs));
    // SAFETY: valid event handle.
    unsafe {
        let _ = SetEvent(stop);
    }
    let (batches, paths, overflows, cpu_ms) = handle.join().unwrap();
    eprintln!(
        "{secs} s on C:/D:: {batches} batches, {paths} paths, {overflows} overflows, watcher CPU {cpu_ms} ms ({:.3} % of one core)",
        cpu_ms as f64 / (secs as f64 * 10.0)
    );
}
