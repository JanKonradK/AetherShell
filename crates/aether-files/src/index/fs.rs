//! Path folding and thin Win32 filesystem helpers shared by the crawler, watcher and catch-up.

use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetFileAttributesExW,
    GetFileExInfoStandard, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SYSTEM, FIND_FIRST_EX_LARGE_FETCH, WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};

/// Lower-case (case-insensitive key) form of `s`; borrows when `s` is already lower-case ASCII.
pub(crate) fn fold(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        if s.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(s.to_ascii_lowercase())
        } else {
            Cow::Borrowed(s)
        }
    } else {
        Cow::Owned(s.to_lowercase())
    }
}

/// Total order of `fold(a)` vs `fold(b)` without allocating for ASCII names.
pub(crate) fn fold_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        let (x, y) = (a.as_bytes(), b.as_bytes());
        for (p, q) in x.iter().zip(y) {
            let c = p.to_ascii_lowercase().cmp(&q.to_ascii_lowercase());
            if c.is_ne() {
                return c;
            }
        }
        x.len().cmp(&y.len())
    } else {
        a.to_lowercase().cmp(&b.to_lowercase())
    }
}

/// `fold(name)` starts with the already-folded `prefix`.
pub(crate) fn fold_starts_with(name: &str, prefix: &str) -> bool {
    if name.is_ascii() && prefix.is_ascii() {
        name.len() >= prefix.len() && name.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    } else {
        name.to_lowercase().starts_with(prefix)
    }
}

/// `fold(a) == b` for an already-folded `b`.
pub(crate) fn fold_eq(a: &str, b_folded: &str) -> bool {
    if a.is_ascii() && b_folded.is_ascii() {
        a.eq_ignore_ascii_case(b_folded)
    } else {
        a.to_lowercase() == b_folded
    }
}

/// `C:\` / `C:` / `c:/x/` -> `c:` / `c:\x`: folded, `\`-separated, no trailing separator.
pub(crate) fn fold_path(s: &str) -> String {
    let replaced = s.replace('/', "\\");
    let t = replaced.trim_end_matches('\\');
    let t = if t.is_empty() { replaced.as_str() } else { t };
    fold(t).into_owned()
}

/// `path` equals `root` or lies below it (both folded).
pub(crate) fn path_under(path: &str, root: &str) -> bool {
    path.len() >= root.len()
        && path.as_bytes()[..root.len()] == *root.as_bytes()
        && (path.len() == root.len() || path.as_bytes()[root.len()] == b'\\')
}

/// Strictly below `root` (both folded).
pub(crate) fn path_strictly_under(path: &str, root: &str) -> bool {
    path.len() > root.len() && path_under(path, root)
}

/// `parent\name` without doubling a trailing `\` (drive roots are displayed as `C:\`).
pub(crate) fn join(parent: &str, name: &str) -> String {
    let mut s = String::with_capacity(parent.len() + name.len() + 1);
    s.push_str(parent);
    if !s.ends_with('\\') {
        s.push('\\');
    }
    s.push_str(name);
    s
}

/// Byte offset of the final component of `full`.
pub(crate) fn name_start(full: &str) -> usize {
    let t = full.trim_end_matches('\\');
    t.rfind('\\').map_or(0, |i| i + 1)
}

/// `\\?\` form for paths that may exceed `MAX_PATH`.
pub(crate) fn long_path(p: &str) -> Cow<'_, str> {
    if p.len() < 240 || p.starts_with(r"\\?\") {
        Cow::Borrowed(p)
    } else if let Some(unc) = p.strip_prefix(r"\\") {
        Cow::Owned(format!(r"\\?\UNC\{unc}"))
    } else {
        Cow::Owned(format!(r"\\?\{p}"))
    }
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

fn ft_unix(ft: FILETIME) -> u64 {
    ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)).saturating_sub(EPOCH_DIFF_100NS) / 10_000_000
}

/// Converts Unix epoch seconds back to a Windows 100 ns `FILETIME` (0 if unset).
pub fn unix_to_filetime(unix_secs: u64) -> u64 {
    if unix_secs == 0 { 0 } else { unix_secs.saturating_mul(10_000_000).saturating_add(EPOCH_DIFF_100NS) }
}

/// One directory entry or stat result. `time` = newest of creation / last write (activity time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stat {
    pub attrs: u32,
    pub reparse_tag: u32,
    pub size: u64,
    pub time: u64,
}

const NAME_SURROGATE_BIT: u32 = 0x2000_0000;

impl Stat {
    pub fn is_dir(&self) -> bool {
        self.attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    }
    pub fn hidden(&self) -> bool {
        self.attrs & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0
    }
    pub fn hidden_and_system(&self) -> bool {
        let m = FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;
        self.attrs & m == m
    }
    /// Junction / symlink / mount point: indexed as an entry, never descended (no loops). Cloud-file
    /// placeholders (OneDrive) are reparse points too, but not name surrogates, so they are crawled.
    pub fn is_link(&self) -> bool {
        self.attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && (self.reparse_tag == 0 || self.reparse_tag & NAME_SURROGATE_BIT != 0)
    }
}

/// `GetFileAttributesExW` (no handle opened; works on locked files).
pub(crate) fn stat(path: &str) -> Option<Stat> {
    let w = HSTRING::from(long_path(path).as_ref());
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    // SAFETY: `w` is NUL-terminated; `d` is a valid out-pointer of the requested info level.
    unsafe { GetFileAttributesExW(PCWSTR(w.as_ptr()), GetFileExInfoStandard, (&mut d as *mut WIN32_FILE_ATTRIBUTE_DATA).cast()) }
        .ok()?;
    let mut st = Stat {
        attrs: d.dwFileAttributes,
        reparse_tag: 0,
        size: (u64::from(d.nFileSizeHigh) << 32) | u64::from(d.nFileSizeLow),
        time: ft_unix(d.ftLastWriteTime).max(ft_unix(d.ftCreationTime)),
    };
    if st.attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        // The reparse tag is only reported by FindFirstFile; ask it for this one entry.
        st.reparse_tag = find_one(path).map_or(0, |f| f.reparse_tag);
    }
    Some(st)
}

fn find_one(path: &str) -> Option<Stat> {
    let mut out = None;
    let w = HSTRING::from(long_path(path).as_ref());
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: NUL-terminated pattern; the handle is closed below.
    let h = unsafe {
        FindFirstFileExW(PCWSTR(w.as_ptr()), FindExInfoBasic, (&mut data as *mut WIN32_FIND_DATAW).cast(), FindExSearchNameMatch, None, Default::default())
    }
    .ok()?;
    if h != INVALID_HANDLE_VALUE {
        out = Some(find_stat(&data));
        // SAFETY: valid find handle.
        unsafe {
            let _ = FindClose(h);
        }
    }
    out
}

fn find_stat(d: &WIN32_FIND_DATAW) -> Stat {
    Stat {
        attrs: d.dwFileAttributes,
        reparse_tag: if d.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 { d.dwReserved0 } else { 0 },
        size: (u64::from(d.nFileSizeHigh) << 32) | u64::from(d.nFileSizeLow),
        time: ft_unix(d.ftLastWriteTime).max(ft_unix(d.ftCreationTime)),
    }
}

/// Lists `dir` (`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`, long-path safe). Returns `false`
/// when the directory cannot be opened (missing, access denied, not ready).
pub(crate) fn list_dir(dir: &str, mut f: impl FnMut(&str, Stat)) -> bool {
    let pattern = join(&long_path(dir), "*");
    let w = HSTRING::from(&pattern);
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: NUL-terminated pattern; handle closed with `FindClose`.
    let Ok(h) = (unsafe {
        FindFirstFileExW(
            PCWSTR(w.as_ptr()),
            FindExInfoBasic,
            (&mut data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    }) else {
        return false;
    };
    if h == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut name = String::with_capacity(64);
    loop {
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let raw = &data.cFileName[..len];
        if !(raw == [b'.' as u16] || raw == [b'.' as u16, b'.' as u16] || raw.is_empty()) {
            name.clear();
            name.extend(char::decode_utf16(raw.iter().copied()).map(|c| c.unwrap_or('\u{FFFD}')));
            f(&name, find_stat(&data));
        }
        // SAFETY: valid find handle and out-pointer.
        if unsafe { FindNextFileW(h, &mut data) }.is_err() {
            break;
        }
    }
    // SAFETY: balances `FindFirstFileExW`.
    unsafe {
        let _ = FindClose(h);
    }
    true
}

/// Expands 8.3 short components (`PROGRA~1`) that change notifications sometimes report. For an
/// item that is already gone, expands the nearest folder that still exists.
pub(crate) fn long_name(path: &str) -> String {
    let mut end = path.len();
    while path[..end].contains('~') {
        if let Some(s) = expand_short(&path[..end]) {
            return s + &path[end..];
        }
        let Some(i) = path[..end].rfind('\\') else { break };
        end = i;
    }
    path.to_owned()
}

fn expand_short(path: &str) -> Option<String> {
    use windows::Win32::Storage::FileSystem::GetLongPathNameW;
    let w = HSTRING::from(long_path(path).as_ref());
    let mut buf = vec![0u16; 1024];
    // SAFETY: `w` is NUL-terminated; `buf` is a writable UTF-16 buffer.
    let n = unsafe { GetLongPathNameW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(s))
}
