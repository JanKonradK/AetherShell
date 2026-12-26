//! One cheap process census shared by every consumer.
//!
//! A single `NtQuerySystemInformation(SystemProcessInformation)` call per sample: names, parent
//! PIDs, working sets, CPU times and creation times for every process, with **zero**
//! `OpenProcess` handles (so anti-cheat handle callbacks never fire on the active game).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};

/// `STATUS_INFO_LENGTH_MISMATCH`.
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
/// Upper bound for the snapshot buffer (a few thousand processes fit comfortably in 4 MiB).
const MAX_BUF: usize = 64 * 1024 * 1024;

// Native x64 `SYSTEM_PROCESS_INFORMATION` offsets (the documented struct hides the times in
// `Reserved1[48]`).
const OFF_NEXT: usize = 0x00;
const OFF_CREATE_TIME: usize = 0x20;
const OFF_USER_TIME: usize = 0x28;
const OFF_KERNEL_TIME: usize = 0x30;
const OFF_NAME_LEN: usize = 0x38;
const OFF_NAME_BUF: usize = 0x40;
const OFF_PID: usize = 0x50;
const OFF_PPID: usize = 0x58;
const OFF_WORKING_SET: usize = 0x90;
/// Smallest record that still contains every field read above.
const MIN_RECORD: usize = OFF_WORKING_SET + 8;

/// Lightweight per-process record from one census.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcLite {
    pub pid: u32,
    pub ppid: u32,
    pub name: Box<str>,
    pub working_set: u64,
    /// Kernel + user time in 100 ns units.
    pub cpu_100ns: u64,
    /// Creation FILETIME (100 ns since 1601), to tell a reused PID from the original process.
    pub create_time: u64,
}

/// Snapshot of every running process plus a PID→index map.
#[derive(Debug, Clone)]
pub struct Census {
    procs: Vec<ProcLite>,
    by_pid: HashMap<u32, usize>,
    taken_at: Instant,
}

impl Default for Census {
    fn default() -> Self {
        Self::from_procs(Vec::new())
    }
}

impl Census {
    /// Takes a fresh census (one syscall; empty on failure).
    pub fn capture() -> Self {
        Self::from_procs(sample())
    }

    /// Shared, freshly captured census.
    pub fn capture_shared() -> Arc<Self> {
        Arc::new(Self::capture())
    }

    /// Builds a census from explicit records (tests, synthetic data).
    pub fn from_procs(procs: Vec<ProcLite>) -> Self {
        let by_pid = procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
        Self { procs, by_pid, taken_at: Instant::now() }
    }

    pub fn procs(&self) -> &[ProcLite] {
        &self.procs
    }

    pub fn len(&self) -> usize {
        self.procs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.procs.is_empty()
    }

    pub fn taken_at(&self) -> Instant {
        self.taken_at
    }

    pub fn get(&self, pid: u32) -> Option<&ProcLite> {
        self.by_pid.get(&pid).map(|&i| &self.procs[i])
    }

    /// Image name (file name only) for `pid`.
    pub fn name_of(&self, pid: u32) -> Option<&str> {
        self.get(pid).map(|p| &*p.name)
    }

    /// Whether any process has image name `exe` (case-insensitive).
    pub fn has_process(&self, exe: &str) -> bool {
        self.procs.iter().any(|p| p.name.eq_ignore_ascii_case(exe))
    }

    /// PIDs whose image name is `exe` (case-insensitive).
    pub fn pids_named<'a>(&'a self, exe: &'a str) -> impl Iterator<Item = u32> + 'a {
        self.procs.iter().filter(move |p| p.name.eq_ignore_ascii_case(exe)).map(|p| p.pid)
    }

    /// First PID whose image name is `exe` (case-insensitive).
    pub fn pid_of(&self, exe: &str) -> Option<u32> {
        self.pids_named(exe).next()
    }
}

thread_local! {
    /// Reused per-thread snapshot buffer, grown on demand.
    static BUF: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// One `NtQuerySystemInformation(SystemProcessInformation)` call; excludes the idle process.
pub fn sample() -> Vec<ProcLite> {
    BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        if buf.is_empty() {
            buf.resize(512 * 1024 / 8, 0);
        }
        loop {
            let bytes = buf.len() * 8;
            let mut needed = 0u32;
            // SAFETY: `buf` is a live, 8-byte aligned buffer of `bytes` bytes.
            let status = unsafe {
                NtQuerySystemInformation(SystemProcessInformation, buf.as_mut_ptr().cast(), bytes as u32, &mut needed)
            };
            if status.0 == STATUS_INFO_LENGTH_MISMATCH {
                let want = (needed as usize).max(bytes * 2) + 64 * 1024;
                if want > MAX_BUF {
                    return Vec::new();
                }
                buf.resize(want.div_ceil(8), 0);
                continue;
            }
            if status.0 < 0 {
                return Vec::new();
            }
            let used = if needed == 0 { bytes } else { (needed as usize).min(bytes) };
            // SAFETY: reinterpreting the initialised u64 buffer as bytes.
            let raw = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), used) };
            return parse(raw);
        }
    })
}

fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap_or_default()))
}

fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
    b.get(off..off + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap_or_default()))
}

/// Walks the `NextEntryOffset` chain. `ImageName.Buffer` points inside the same buffer; it is
/// resolved relative to the buffer base and bounds-checked, never dereferenced blindly.
fn parse(raw: &[u8]) -> Vec<ProcLite> {
    let base = raw.as_ptr() as usize;
    let mut out = Vec::with_capacity(400);
    let mut off = 0usize;
    loop {
        let Some(rec) = raw.get(off..).filter(|r| r.len() >= MIN_RECORD) else { break };
        let next = rd_u32(rec, OFF_NEXT).unwrap_or(0) as usize;
        let pid = rd_u64(rec, OFF_PID).unwrap_or(0) as u32;
        if pid != 0 {
            let name_len = rd_u16(rec, OFF_NAME_LEN).unwrap_or(0) as usize;
            let name_ptr = rd_u64(rec, OFF_NAME_BUF).unwrap_or(0) as usize;
            let name = name_ptr
                .checked_sub(base)
                .and_then(|start| raw.get(start..start.checked_add(name_len)?))
                .map(|b| {
                    let wide: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    String::from_utf16_lossy(&wide)
                })
                .unwrap_or_else(|| if pid == 4 { "System".into() } else { String::new() });
            let user = rd_u64(rec, OFF_USER_TIME).unwrap_or(0);
            let kernel = rd_u64(rec, OFF_KERNEL_TIME).unwrap_or(0);
            out.push(ProcLite {
                pid,
                ppid: rd_u64(rec, OFF_PPID).unwrap_or(0) as u32,
                name: name.into_boxed_str(),
                working_set: rd_u64(rec, OFF_WORKING_SET).unwrap_or(0),
                cpu_100ns: user.saturating_add(kernel),
                create_time: rd_u64(rec, OFF_CREATE_TIME).unwrap_or(0),
            });
        }
        if next == 0 {
            break;
        }
        off = match off.checked_add(next) {
            Some(n) if n < raw.len() => n,
            _ => break,
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

    #[test]
    fn census_lists_this_process_with_times() {
        let c = Census::capture();
        assert!(c.len() > 10, "only {} processes", c.len());
        let me = c.get(std::process::id()).expect("own process listed");
        let exe = std::env::current_exe().unwrap();
        assert!(exe.file_name().unwrap().eq_ignore_ascii_case(&*me.name));
        assert!(me.working_set > 0 && me.create_time > 0 && me.ppid != 0);
        assert!(c.has_process(&me.name.to_ascii_uppercase()));
        assert_eq!(c.name_of(std::process::id()), Some(&*me.name));
        assert_eq!(c.name_of(4), Some("System"));
        assert!(c.procs().iter().all(|p| p.pid != 0));
        assert!(!c.has_process("aether-definitely-not-running.exe"));
    }

    #[test]
    fn census_opens_no_handles() {
        let count = || {
            let mut n = 0u32;
            // SAFETY: queries current process handle count into local `n`.
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            n
        };
        let _ = sample();
        // Parallel tests open handles of their own, so take the quietest of several windows; a
        // census that opened processes would grow by hundreds in every window.
        let grown = (0..8)
            .map(|_| {
                let before = count();
                let seen: usize = (0..10).map(|_| sample().len()).sum();
                assert!(seen > 0);
                count().saturating_sub(before)
            })
            .min()
            .unwrap();
        assert!(grown < 20, "handle count grew by {grown}");
    }

    #[test]
    fn synthetic_lookup() {
        let c = Census::from_procs(vec![
            ProcLite { pid: 10, name: "obs64.exe".into(), ..Default::default() },
            ProcLite { pid: 11, name: "OBS64.EXE".into(), ..Default::default() },
            ProcLite { pid: 12, name: "RTSS.exe".into(), ..Default::default() },
        ]);
        assert_eq!(c.pids_named("Obs64.exe").collect::<Vec<_>>(), [10, 11]);
        assert_eq!(c.pid_of("rtss.exe"), Some(12));
        assert_eq!(c.name_of(13), None);
        assert!(Census::default().is_empty());
    }

    #[test]
    fn parser_rejects_truncated_buffers() {
        assert!(parse(&[]).is_empty());
        assert!(parse(&[0u8; MIN_RECORD - 1]).is_empty());
        // A record whose name pointer is foreign yields an empty name, not a crash.
        let mut rec = vec![0u8; MIN_RECORD];
        rec[OFF_PID..OFF_PID + 8].copy_from_slice(&77u64.to_le_bytes());
        rec[OFF_NAME_LEN..OFF_NAME_LEN + 2].copy_from_slice(&8u16.to_le_bytes());
        rec[OFF_NAME_BUF..OFF_NAME_BUF + 8].copy_from_slice(&1u64.to_le_bytes());
        let p = parse(&rec);
        assert_eq!((p.len(), p[0].pid, &*p[0].name), (1, 77, ""));
    }
}
