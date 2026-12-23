//! One kernel-blocking watcher for all watched roots: overlapped `ReadDirectoryChangesW`
//! (`bWatchSubtree = TRUE`, `FILE_NAME | DIR_NAME` only — no last-write churn) on each root,
//! `WaitForMultipleObjects(INFINITE)` while idle (0 % CPU, no polling). Bursts are coalesced:
//! after a completion the read is re-armed after a short pause (the kernel keeps buffering), and a
//! batch is handed over once the volume has been quiet for [`QUIET`] or [`MAX_BATCH`] elapsed.
//! A buffer overflow (`ERROR_NOTIFY_ENUM_DIR` / 0 bytes) reports the root so the caller can run a
//! catch-up instead of losing changes.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::fs::{fold, join};

const BUF_BYTES: usize = 1024 * 1024;
/// Hand a batch over after this much quiet...
const QUIET: Duration = Duration::from_millis(250);
/// ...or at the latest this long after its first change (keeps new files visible within ~1 s).
const MAX_BATCH: Duration = Duration::from_millis(900);
/// Pause before re-arming a completed read, so bursts arrive as one completion.
const REARM_PAUSE: u32 = 30;

struct Root {
    path: String,
    handle: HANDLE,
    event: HANDLE,
    ov: Box<OVERLAPPED>,
    buf: Vec<u64>,
    armed: bool,
}

impl Root {
    fn open(path: &str) -> Option<Self> {
        let w = HSTRING::from(path);
        // SAFETY: plain directory open for change notifications; handles are owned by `Root`.
        unsafe {
            let handle = CreateFileW(
                PCWSTR(w.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
            .ok()?;
            if handle == INVALID_HANDLE_VALUE {
                return None;
            }
            let Ok(event) = CreateEventW(None, true, false, None) else {
                let _ = CloseHandle(handle);
                return None;
            };
            let mut r = Self {
                path: path.to_owned(),
                handle,
                event,
                ov: Box::new(OVERLAPPED::default()),
                buf: vec![0u64; BUF_BYTES / 8],
                armed: false,
            };
            if !r.arm() {
                return None;
            }
            Some(r)
        }
    }

    fn arm(&mut self) -> bool {
        *self.ov = OVERLAPPED { hEvent: self.event, ..Default::default() };
        // SAFETY: `buf` and `ov` are heap-owned by `self` and outlive the pending I/O (cancelled in Drop).
        let res = unsafe {
            let _ = ResetEvent(self.event);
            ReadDirectoryChangesW(
                self.handle,
                self.buf.as_mut_ptr().cast(),
                BUF_BYTES as u32,
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                None,
                Some(&mut *self.ov),
                None,
            )
        };
        self.armed = res.is_ok() || res.as_ref().is_err_and(|e| e.code() == ERROR_IO_PENDING.to_hresult());
        self.armed
    }

    /// Collects a finished read: `Some(true)` = overflow, `Some(false)` = paths added, `None` = dead root.
    fn collect(&mut self, out: &mut HashMap<String, String>) -> Option<bool> {
        self.armed = false;
        let mut bytes = 0u32;
        // SAFETY: the read on `ov` has completed (its event is signalled).
        let res = unsafe { GetOverlappedResult(self.handle, &*self.ov, &mut bytes, false) };
        if let Err(e) = res {
            // ERROR_NOTIFY_ENUM_DIR (1022): the kernel buffer overflowed.
            return if e.code().0 as u32 & 0xFFFF == 1022 { Some(true) } else { None };
        }
        if bytes == 0 {
            return Some(true);
        }
        // SAFETY: the kernel wrote `bytes` bytes of FILE_NOTIFY_INFORMATION records into `buf`.
        let raw = unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), (bytes as usize).min(BUF_BYTES)) };
        let mut off = 0usize;
        while off + 12 <= raw.len() {
            let next = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap_or_default()) as usize;
            let len = u32::from_le_bytes(raw[off + 8..off + 12].try_into().unwrap_or_default()) as usize;
            let name_end = (off + 12 + len).min(raw.len());
            let units: Vec<u16> =
                raw[off + 12..name_end].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let rel = String::from_utf16_lossy(&units);
            if !rel.is_empty() {
                let full = join(&self.path, &rel);
                out.insert(fold(&full).into_owned(), full);
            }
            if next == 0 {
                break;
            }
            off += next;
        }
        Some(false)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // SAFETY: cancel and wait out the pending read before freeing `buf` / `ov`, then close handles.
        unsafe {
            if self.armed {
                let _ = CancelIoEx(self.handle, Some(&*self.ov));
                let mut b = 0u32;
                let _ = GetOverlappedResult(self.handle, &*self.ov, &mut b, true);
            }
            let _ = CloseHandle(self.handle);
            let _ = CloseHandle(self.event);
        }
    }
}

/// What a wait produced.
pub(crate) enum Batch {
    /// Touched absolute paths (original case, deduplicated) and roots whose buffer overflowed
    /// (run a catch-up over those).
    Changes { paths: Vec<String>, overflow: Vec<String> },
    Stop,
}

pub(crate) struct Watcher {
    roots: Vec<Root>,
    stop: HANDLE,
}

impl Watcher {
    /// Opens and arms every root that can be watched (others are skipped).
    pub fn new(paths: &[String], stop: HANDLE) -> Self {
        Self { roots: paths.iter().filter_map(|p| Root::open(p)).collect(), stop }
    }

    /// Blocks in the kernel until a coalesced batch is ready or `stop` is signalled.
    pub fn next(&mut self) -> Batch {
        let mut pending: HashMap<String, String> = HashMap::new();
        let mut overflow: Vec<String> = Vec::new();
        let mut first: Option<Instant> = None;
        loop {
            let mut handles = vec![self.stop];
            handles.extend(self.roots.iter().map(|r| r.event));
            let timeout = match first {
                None => u32::MAX, // INFINITE
                Some(t0) => {
                    let left = MAX_BATCH.saturating_sub(t0.elapsed()).min(QUIET);
                    left.as_millis() as u32
                }
            };
            // SAFETY: all handles are valid for the duration of the wait.
            let w = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
            if w == WAIT_OBJECT_0 {
                return Batch::Stop;
            }
            if w == WAIT_TIMEOUT {
                if !overflow.is_empty() || !pending.is_empty() {
                    return Batch::Changes { paths: pending.into_values().collect(), overflow };
                }
                first = None;
                continue;
            }
            let idx = w.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if idx == 0 || idx > self.roots.len() {
                // WAIT_FAILED / abandoned: never spin.
                // SAFETY: valid event handle.
                if unsafe { WaitForSingleObject(self.stop, 1000) } == WAIT_OBJECT_0 {
                    return Batch::Stop;
                }
                continue;
            }
            let ri = idx - 1;
            match self.roots[ri].collect(&mut pending) {
                Some(true) => overflow.push(self.roots[ri].path.clone()),
                Some(false) => {}
                None => {
                    self.roots.remove(ri);
                    continue;
                }
            }
            first.get_or_insert_with(Instant::now);
            // Let a burst accumulate in the kernel buffer before re-arming.
            // SAFETY: valid event handle.
            if unsafe { WaitForSingleObject(self.stop, REARM_PAUSE) } == WAIT_OBJECT_0 {
                return Batch::Stop;
            }
            if !self.roots[ri].arm() {
                self.roots.remove(ri);
            }
            if first.is_some_and(|t| t.elapsed() >= MAX_BATCH) {
                return Batch::Changes { paths: pending.into_values().collect(), overflow };
            }
        }
    }
}
