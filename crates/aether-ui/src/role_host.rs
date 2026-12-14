//! Shared helpers for app-role processes (`--files`, `--photos`, `--video`).
//!
//! - Single-host forwarding: a second launch finds the host window by class and hands it the
//!   request with `WM_COPYDATA` (`dwData = ROLE_IPC_DWDATA`, UTF-16, at most
//!   `ROLE_IPC_MAX_BYTES`), then exits. [`parse_forward_copydata`] is the strict receiver side.
//! - [`ComApartment`]: RAII STA COM init for the role's UI thread.
//! - [`apply_job_memory_cap`]: puts the role process in a memory-capped, kill-on-close Job Object.
//! - Config change fan-out: the shell posts [`config_changed_msg`] to every top-level window of
//!   the role classes after a config flush ([`broadcast_config_changed`]); never `HWND_BROADCAST`.

use std::marker::PhantomData;
use std::sync::OnceLock;

use aether_types::{CONFIG_CHANGED_MSG, ROLE_IPC_DWDATA, ROLE_IPC_MAX_BYTES};
use windows::core::{HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowExW, FindWindowW, GetWindowThreadProcessId, PostMessageW,
    RegisterWindowMessageW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA,
};

/// How long a forwarding launch waits for the host to accept.
pub const FORWARD_TIMEOUT_MS: u32 = 3000;

/// UTF-16 bytes of `payload` when it is non-empty and fits [`ROLE_IPC_MAX_BYTES`].
pub fn encode_payload(payload: &str) -> Option<Vec<u16>> {
    let wide: Vec<u16> = payload.encode_utf16().collect();
    let bytes = wide.len().checked_mul(2)?;
    (bytes > 0 && bytes <= ROLE_IPC_MAX_BYTES as usize).then_some(wide)
}

/// Strict payload check: right `dw_data`, 1..=`ROLE_IPC_MAX_BYTES` bytes, even length, valid UTF-16.
pub fn parse_forward_payload(dw_data: usize, bytes: &[u8]) -> Option<String> {
    if dw_data != ROLE_IPC_DWDATA || bytes.is_empty() || bytes.len() > ROLE_IPC_MAX_BYTES as usize || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16(&units).ok()
}

/// Sends `payload` to the first top-level window of `class_name`. `true` when a host accepted it
/// (its `WM_COPYDATA` handler returned non-zero); the caller then exits.
pub fn find_and_forward(class_name: &str, payload: &str) -> bool {
    let Some(wide) = encode_payload(payload) else { return false };
    let class = HSTRING::from(class_name);
    // SAFETY: `wide` and `cds` outlive the synchronous, time-bounded send; the receiver only reads.
    unsafe {
        let Ok(host) = FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) else { return false };
        if host.is_invalid() {
            return false;
        }
        // Let the host bring its window to the front for this request.
        let mut pid = 0u32;
        if GetWindowThreadProcessId(host, Some(&mut pid)) != 0 && pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let cds = COPYDATASTRUCT { dwData: ROLE_IPC_DWDATA, cbData: (wide.len() * 2) as u32, lpData: wide.as_ptr() as *mut _ };
        let mut result = 0usize;
        let sent = SendMessageTimeoutW(
            host,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            FORWARD_TIMEOUT_MS,
            Some(&mut result),
        );
        sent.0 != 0 && result != 0
    }
}

/// Receiver side of [`find_and_forward`]: the payload of a valid role `WM_COPYDATA`, else `None`
/// (null pointers, wrong `dwData`, empty / oversized / odd-length data, invalid UTF-16).
///
/// # Safety
/// `lp` must be `0` or the `COPYDATASTRUCT` pointer of a `WM_COPYDATA` being handled, whose
/// `lpData` is readable for `cbData` bytes.
pub unsafe fn parse_forward_copydata(lp: LPARAM) -> Option<String> {
    let cds = lp.0 as *const COPYDATASTRUCT;
    if cds.is_null() {
        return None;
    }
    let cds = &*cds;
    if cds.dwData != ROLE_IPC_DWDATA || cds.lpData.is_null() || cds.cbData == 0 || cds.cbData > ROLE_IPC_MAX_BYTES {
        return None;
    }
    let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
    parse_forward_payload(cds.dwData, bytes)
}

/// Outcome of [`ComApartment::sta`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComInit {
    /// `S_OK`: this guard initialised COM.
    Initialized,
    /// `S_FALSE`: already an STA on this thread; still balanced with `CoUninitialize`.
    AlreadyInitialized,
    /// `RPC_E_CHANGED_MODE`: the thread is MTA; COM is usable but not ours to uninitialise.
    ChangedMode,
    Failed(HRESULT),
}

/// RAII single-threaded apartment (`COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE`).
/// Thread-bound (`!Send`): it must drop on the thread that created it.
#[derive(Debug)]
pub struct ComApartment {
    init: ComInit,
    _thread_bound: PhantomData<*const ()>,
}

impl ComApartment {
    pub fn sta() -> Self {
        // SAFETY: per-thread COM init; balanced in Drop exactly when it succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let init = if hr.0 == 0 {
            ComInit::Initialized
        } else if hr.0 == 1 {
            ComInit::AlreadyInitialized
        } else if hr == RPC_E_CHANGED_MODE {
            ComInit::ChangedMode
        } else {
            ComInit::Failed(hr)
        };
        Self { init, _thread_bound: PhantomData }
    }

    pub fn init(&self) -> ComInit {
        self.init
    }

    /// COM is usable on this thread (in some apartment).
    pub fn is_usable(&self) -> bool {
        !matches!(self.init, ComInit::Failed(_))
    }

    fn owns_init(&self) -> bool {
        matches!(self.init, ComInit::Initialized | ComInit::AlreadyInitialized)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // Release any thread-local Direct2D / DirectWrite factory before leaving COM.
        crate::overlay::clear_thread_gfx();
        if self.owns_init() {
            // SAFETY: balances the successful (S_OK / S_FALSE) CoInitializeEx on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Owned Job Object handle. Closing it (drop / process exit) kills every assigned process.
#[derive(Debug)]
pub struct JobHandle(HANDLE);

// SAFETY: a kernel handle value may be used and closed from any thread.
unsafe impl Send for JobHandle {}
// SAFETY: the handle is only read; closing needs `&mut` (Drop).
unsafe impl Sync for JobHandle {}

impl JobHandle {
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        // SAFETY: owned handle, closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Creates an unnamed Job Object (`JOB_OBJECT_LIMIT_PROCESS_MEMORY | KILL_ON_JOB_CLOSE`, at most
/// `mem_cap_mb` MiB committed) and assigns the current process. Keep the handle alive for the
/// process lifetime.
pub fn apply_job_memory_cap(mem_cap_mb: u32) -> Result<JobHandle, String> {
    // SAFETY: null attributes and name create an anonymous job with default security.
    let job = JobHandle(unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|e| format!("CreateJobObjectW failed: {e}"))?);
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    info.ProcessMemoryLimit = (mem_cap_mb.max(1) as usize).saturating_mul(1024 * 1024);
    // SAFETY: `info` is a fully initialised JOBOBJECT_EXTENDED_LIMIT_INFORMATION of the stated size.
    unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }
    .map_err(|e| format!("SetInformationJobObject failed: {e}"))?;
    // SAFETY: valid job handle and the current-process pseudo handle.
    unsafe { AssignProcessToJobObject(job.0, GetCurrentProcess()) }.map_err(|e| format!("AssignProcessToJobObject failed: {e}"))?;
    Ok(job)
}

/// `RegisterWindowMessageW(CONFIG_CHANGED_MSG)`, registered once per process (`0` on failure).
pub fn config_changed_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| {
        let name = HSTRING::from(CONFIG_CHANGED_MSG);
        // SAFETY: NUL-terminated name that outlives the call.
        unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
    })
}

/// Posts [`config_changed_msg`] to every top-level window of each class; returns how many
/// windows were posted to. Never `HWND_BROADCAST`.
pub fn broadcast_config_changed(classes: &[&str]) -> usize {
    let msg = config_changed_msg();
    if msg == 0 {
        return 0;
    }
    let mut posted = 0;
    for class in classes {
        let wide = HSTRING::from(*class);
        let mut after: Option<HWND> = None;
        // Bounded walk: a role host has a handful of windows at most.
        for _ in 0..256 {
            // SAFETY: plain window enumeration; `after` is a window returned by the previous call.
            let next = unsafe { FindWindowExW(None, after, PCWSTR(wide.as_ptr()), PCWSTR::null()) };
            let Ok(hwnd) = next else { break };
            if hwnd.is_invalid() {
                break;
            }
            // SAFETY: posting to a live top-level window; a window closing meanwhile only fails.
            if unsafe { PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)) }.is_ok() {
                posted += 1;
            }
            after = Some(hwnd);
        }
    }
    posted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn parse_cds(dw: usize, data: &[u8], cb: u32) -> Option<String> {
        let cds = COPYDATASTRUCT { dwData: dw, cbData: cb, lpData: data.as_ptr() as *mut _ };
        // SAFETY: `cds` points at `data`, readable for `cb <= data.len()` bytes in these tests.
        unsafe { parse_forward_copydata(LPARAM(&cds as *const _ as isize)) }
    }

    #[test]
    fn forward_payload_validation() {
        let p = r"C:\Users\x\Pictures\ä 𝄞.png";
        let b = bytes(p);
        assert_eq!(parse_forward_payload(ROLE_IPC_DWDATA, &b).as_deref(), Some(p));
        assert_eq!(parse_cds(ROLE_IPC_DWDATA, &b, b.len() as u32).as_deref(), Some(p));
        // Wrong dwData.
        assert_eq!(parse_cds(ROLE_IPC_DWDATA + 1, &b, b.len() as u32), None);
        // Odd byte count.
        assert_eq!(parse_cds(ROLE_IPC_DWDATA, &b, b.len() as u32 - 1), None);
        // Empty.
        assert_eq!(parse_cds(ROLE_IPC_DWDATA, &b, 0), None);
        // Null struct and null data.
        // SAFETY: null LPARAM is explicitly allowed.
        assert_eq!(unsafe { parse_forward_copydata(LPARAM(0)) }, None);
        let cds = COPYDATASTRUCT { dwData: ROLE_IPC_DWDATA, cbData: 4, lpData: std::ptr::null_mut() };
        // SAFETY: valid struct; its null data pointer is rejected before any read.
        assert_eq!(unsafe { parse_forward_copydata(LPARAM(&cds as *const _ as isize)) }, None);
        // Lone surrogate is invalid UTF-16.
        assert_eq!(parse_forward_payload(ROLE_IPC_DWDATA, &0xD800u16.to_le_bytes()), None);
        // Size cap: exactly 32 KiB passes, one more code unit fails (both sides).
        let max = "a".repeat(ROLE_IPC_MAX_BYTES as usize / 2);
        assert!(encode_payload(&max).is_some());
        let mb = bytes(&max);
        assert_eq!(parse_cds(ROLE_IPC_DWDATA, &mb, mb.len() as u32).map(|s| s.len()), Some(max.len()));
        let over = format!("{max}a");
        assert!(encode_payload(&over).is_none());
        let ob = bytes(&over);
        assert_eq!(parse_cds(ROLE_IPC_DWDATA, &ob, ob.len() as u32), None);
        assert!(encode_payload("").is_none());
        assert!(!find_and_forward("AetherNoSuchHostClass.Test", "x"), "no host window");
        assert!(!find_and_forward("AetherNoSuchHostClass.Test", &over), "oversized never sent");
    }

    #[test]
    fn com_apartment_balances_on_drop() {
        std::thread::spawn(|| {
            let a = ComApartment::sta();
            assert_eq!(a.init(), ComInit::Initialized);
            let b = ComApartment::sta();
            assert_eq!(b.init(), ComInit::AlreadyInitialized);
            assert!(a.is_usable() && b.is_usable());
            drop(b);
            drop(a);
            // Fully uninitialised: a fresh guard initialises again.
            assert_eq!(ComApartment::sta().init(), ComInit::Initialized);
        })
        .join()
        .unwrap();
        std::thread::spawn(|| {
            // SAFETY: MTA init on this test thread, balanced below.
            unsafe { CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) }.unwrap();
            let sta = ComApartment::sta();
            assert_eq!(sta.init(), ComInit::ChangedMode);
            assert!(sta.is_usable());
            drop(sta);
            // SAFETY: balances the MTA init above (the ChangedMode guard did not uninitialise).
            unsafe { CoUninitialize() };
        })
        .join()
        .unwrap();
    }

    #[test]
    fn job_memory_cap_applies_to_a_child_process() {
        // Assigning the test runner itself would cap every other test: run in a child process.
        if std::env::var_os("AETHER_ROLE_HOST_JOB_CHILD").is_some() {
            let job = apply_job_memory_cap(512).expect("job");
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // SAFETY: valid job handle and out-buffer of the stated size.
            unsafe {
                windows::Win32::System::JobObjects::QueryInformationJobObject(
                    Some(job.raw()),
                    JobObjectExtendedLimitInformation,
                    (&raw mut info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    None,
                )
            }
            .expect("query");
            assert_eq!(info.ProcessMemoryLimit, 512 * 1024 * 1024);
            let flags = info.BasicLimitInformation.LimitFlags;
            assert_eq!(flags & JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_MEMORY);
            assert_eq!(flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE);
            let mut inside = windows::core::BOOL(0);
            // SAFETY: valid process pseudo-handle, job handle and out-param.
            unsafe { windows::Win32::System::JobObjects::IsProcessInJob(GetCurrentProcess(), Some(job.raw()), &mut inside) }
                .expect("IsProcessInJob");
            assert!(inside.as_bool());
            std::mem::forget(job); // Process exit closes it.
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args(["--exact", "role_host::tests::job_memory_cap_applies_to_a_child_process", "--nocapture", "--test-threads=1"])
            .env("AETHER_ROLE_HOST_JOB_CHILD", "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "child failed: {text}\n{}", String::from_utf8_lossy(&out.stderr));
        assert!(text.contains("1 passed"), "child ran the test: {text}");
    }

    #[test]
    fn config_changed_message_is_registered_once() {
        let m = config_changed_msg();
        assert!((0xC000..=0xFFFF).contains(&m), "registered message range: {m:#x}");
        assert_eq!(config_changed_msg(), m);
        let name = HSTRING::from(CONFIG_CHANGED_MSG);
        // SAFETY: NUL-terminated name.
        assert_eq!(unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }, m, "same name, same id");
        assert_eq!(broadcast_config_changed(&["AetherNoSuchHostClass.Test"]), 0);
    }
}
