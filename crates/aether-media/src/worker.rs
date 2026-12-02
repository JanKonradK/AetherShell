//! Job-object sandboxed child processes for decoding untrusted images.
//!
//! The shell re-launches itself with `--thumb-worker <src_path> <max_w> <max_h> <out_bin>` inside
//! a Job Object whose per-process memory limit kills a runaway decode instead of letting it
//! balloon the shell. `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` guarantees the child dies with the
//! job handle, even if the parent crashes.

use std::ffi::c_void;
use std::fs;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};

use crate::convert::decode_bgra_fit;

/// Command-line switch selecting [`run_thumb_worker`].
pub const THUMB_WORKER_FLAG: &str = "--thumb-worker";
const THUMB_MAGIC: &[u8; 4] = b"ATHB";
/// Largest edge a worker may be asked to produce (keeps the output file bounded).
const MAX_WORKER_EDGE: u32 = 4096;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// `CreateJobObjectW` is gated behind `Win32_Security` in the `windows` crate, which this crate
// does not enable; the signature is stable kernel32 ABI.
#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
}

/// Owned Job Object handle; closing it kills every process still assigned.
#[derive(Debug)]
pub struct JobHandle(HANDLE);

// SAFETY: a kernel handle value may be used and closed from any thread.
unsafe impl Send for JobHandle {}

impl JobHandle {
    pub fn raw(&self) -> HANDLE {
        self.0
    }

    /// Place `child` into this job.
    pub fn assign(&self, child: &Child) -> Result<(), String> {
        let process = HANDLE(child.as_raw_handle());
        // SAFETY: both handles are valid for the duration of the call.
        unsafe { AssignProcessToJobObject(self.0, process) }
            .map_err(|e| format!("AssignProcessToJobObject failed: {e}"))
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Anonymous job with a per-process commit limit of `limit_mb` MiB that kills its processes
/// when the last handle closes.
pub fn create_memory_capped_job(limit_mb: usize) -> Result<JobHandle, String> {
    // SAFETY: null attributes and name create an anonymous job with default security.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(format!(
            "CreateJobObjectW failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let job = JobHandle(HANDLE(raw));
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    info.ProcessMemoryLimit = limit_mb.max(1).saturating_mul(1024 * 1024);
    // SAFETY: `info` is a properly sized, initialised JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
    unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }
    .map_err(|e| format!("SetInformationJobObject failed: {e}"))?;
    Ok(job)
}

/// Run `exe args...` hidden inside a fresh memory-capped job and wait up to `timeout`.
/// Returns the exit code; a timed-out child is killed. (The child is assigned right after
/// spawn; it cannot allocate meaningfully before it has parsed its arguments.)
pub fn spawn_sandboxed_convert(
    exe: &Path,
    args: &[String],
    limit_mb: usize,
    timeout: Duration,
) -> Result<i32, String> {
    let job = create_memory_capped_job(limit_mb)?;
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Cannot start worker: {e}"))?;
    if let Err(e) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.code().unwrap_or(-1)),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(15)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Worker timed out".into());
            }
            Err(e) => return Err(format!("Worker wait failed: {e}")),
        }
    }
}

fn write_thumb_bin(out: &Path, w: u32, h: u32, bgra: &[u8]) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(12 + bgra.len());
    bytes.extend_from_slice(THUMB_MAGIC);
    bytes.extend_from_slice(&w.to_le_bytes());
    bytes.extend_from_slice(&h.to_le_bytes());
    bytes.extend_from_slice(bgra);
    let mut tmp = out.as_os_str().to_owned();
    tmp.push(".tmp");
    fs::write(&tmp, &bytes)?;
    fs::rename(&tmp, out).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Parse a worker output file: `ATHB`, width/height (u32 LE), premultiplied BGRA pixels.
pub fn read_thumb_bin(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = fs::read(path).ok()?;
    let (head, px) = bytes.split_at_checked(12)?;
    if &head[..4] != THUMB_MAGIC {
        return None;
    }
    let w = u32::from_le_bytes(head[4..8].try_into().ok()?);
    let h = u32::from_le_bytes(head[8..12].try_into().ok()?);
    let ok = w > 0
        && h > 0
        && w <= MAX_WORKER_EDGE
        && h <= MAX_WORKER_EDGE
        && px.len() as u64 == u64::from(w) * u64::from(h) * 4;
    ok.then(|| (w, h, px.to_vec()))
}

/// `--thumb-worker <src_path> <max_w> <max_h> <out_bin>` entry point. `args` may include the
/// program name and flag, or be just the four operands. Exit codes: 0 ok, 2 usage, 3 decode
/// failure (including the pixel cap), 4 write failure.
pub fn run_thumb_worker(args: &[String]) -> i32 {
    let operands = args
        .iter()
        .position(|a| a == THUMB_WORKER_FLAG)
        .map_or(args, |i| &args[i + 1..]);
    let [src, max_w, max_h, out, ..] = operands else {
        return 2;
    };
    let edge = |s: &String| {
        s.parse::<u32>()
            .ok()
            .filter(|v| (1..=MAX_WORKER_EDGE).contains(v))
    };
    let (Some(max_w), Some(max_h)) = (edge(max_w), edge(max_h)) else {
        return 2;
    };
    let Ok((w, h, bgra)) = decode_bgra_fit(Path::new(src), max_w, max_h) else {
        return 3;
    };
    match write_thumb_bin(Path::new(out), w, h, &bgra) {
        Ok(()) => 0,
        Err(_) => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::tests::fake_png_header;
    use crate::test_util::temp_dir;
    use windows::Win32::System::JobObjects::QueryInformationJobObject;

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn job_has_memory_and_kill_limits() {
        let job = create_memory_capped_job(96).unwrap();
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: valid job handle and correctly sized output buffer.
        unsafe {
            QueryInformationJobObject(
                Some(job.raw()),
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                std::mem::size_of_val(&info) as u32,
                None,
            )
        }
        .unwrap();
        let flags = info.BasicLimitInformation.LimitFlags;
        assert_eq!(info.ProcessMemoryLimit, 96 * 1024 * 1024);
        assert_eq!(
            flags.0 & JOB_OBJECT_LIMIT_PROCESS_MEMORY.0,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY.0
        );
        assert_eq!(
            flags.0 & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.0,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.0
        );
    }

    fn cmd() -> std::path::PathBuf {
        std::env::var_os("ComSpec")
            .map(Into::into)
            .unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into())
    }

    #[test]
    fn sandboxed_child_reports_exit_code_and_times_out() {
        let code =
            spawn_sandboxed_convert(&cmd(), &[s("/c"), s("exit 7")], 64, Duration::from_secs(20));
        assert_eq!(code, Ok(7));
        let start = Instant::now();
        let slow = spawn_sandboxed_convert(
            &cmd(),
            &[s("/c"), s("ping -n 30 127.0.0.1 >nul")],
            64,
            Duration::from_millis(300),
        );
        assert_eq!(slow, Err("Worker timed out".into()));
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(spawn_sandboxed_convert(
            Path::new(r"C:\nope\missing.exe"),
            &[],
            64,
            Duration::from_secs(1)
        )
        .is_err());
    }

    #[test]
    fn thumb_worker_writes_readable_bin() {
        let dir = temp_dir("worker");
        let src = dir.join("in.png");
        image::RgbaImage::from_pixel(640, 480, image::Rgba([10, 20, 30, 255]))
            .save(&src)
            .unwrap();
        let out = dir.join("out.bin");
        let path = |p: &Path| p.to_string_lossy().into_owned();
        let args = [
            s("aether-shell.exe"),
            s(THUMB_WORKER_FLAG),
            path(&src),
            s("320"),
            s("180"),
            path(&out),
        ];
        let code = run_thumb_worker(&args);
        let thumb = read_thumb_bin(&out);
        let huge = dir.join("huge.png");
        fs::write(&huge, fake_png_header(10_000, 10_000)).unwrap();
        let rejected =
            run_thumb_worker(&[path(&huge), s("320"), s("180"), path(&dir.join("h.bin"))]);
        let usage = run_thumb_worker(&[s(THUMB_WORKER_FLAG), path(&src), s("0"), s("180")]);
        fs::write(dir.join("junk.bin"), b"ATHB\x01\0\0\0\x01\0\0\0").unwrap();
        let junk = read_thumb_bin(&dir.join("junk.bin"));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        let (w, h, px) = thumb.unwrap();
        assert_eq!((w, h), (240, 180));
        assert_eq!(&px[..4], [30, 20, 10, 255]);
        assert_eq!(rejected, 3, ">32 MP rejected by the worker");
        assert_eq!(usage, 2);
        assert_eq!(junk, None);
    }
}
