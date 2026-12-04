//! Runtime-resolved Media Foundation and AVRT entry points.
//!
//! `windows` 0.61 links flat Win32 functions with `raw-dylib`, so a single direct call to an MF
//! creation function or to the MMCSS thread-characteristics pair anywhere in `aether-shell.exe`
//! (role crates included) would add `mfplat.dll` / `mfreadwrite.dll` / `avrt.dll` to the main
//! shell's import table. This module is the only place those functions are named: each DLL is
//! loaded on first use with `LoadLibraryExW(LOAD_LIBRARY_SEARCH_SYSTEM32)`, its exports are
//! resolved once with `GetProcAddress` into typed `extern "system"` pointers matching the
//! `windows` 0.61 signatures, and the table is cached in a `OnceLock` for the process lifetime
//! (the modules are never freed). COM methods on the returned interfaces are vtable calls and add
//! no imports. A CI grep gate keeps these calls out of every other file.

use std::ffi::{c_void, OsStr};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;
use std::sync::OnceLock;

use windows::core::{s, w, Interface, BOOL, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, E_INVALIDARG, E_POINTER, ERROR_MOD_NOT_FOUND, ERROR_PROC_NOT_FOUND, HANDLE, HMODULE,
};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFByteStream, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader, MFSTARTUP_FULL,
    MFSTARTUP_LITE, MF_VERSION,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

pub use windows_core::{Error, Result};

type StartupFn = unsafe extern "system" fn(version: u32, dw_flags: u32) -> HRESULT;
type ShutdownFn = unsafe extern "system" fn() -> HRESULT;
type CreateAttributesFn = unsafe extern "system" fn(pp_mf_attributes: *mut *mut c_void, c_initial_size: u32) -> HRESULT;
type CreateMediaTypeFn = unsafe extern "system" fn(pp_mf_type: *mut *mut c_void) -> HRESULT;
type CreateMemoryBufferFn = unsafe extern "system" fn(cb_max_length: u32, pp_buffer: *mut *mut c_void) -> HRESULT;
type CreateSampleFn = unsafe extern "system" fn(pp_sample: *mut *mut c_void) -> HRESULT;
type ReaderFromUrlFn =
    unsafe extern "system" fn(url: PCWSTR, p_attributes: *mut c_void, pp_source_reader: *mut *mut c_void) -> HRESULT;
type ReaderFromByteStreamFn = unsafe extern "system" fn(
    p_byte_stream: *mut c_void,
    p_attributes: *mut c_void,
    pp_source_reader: *mut *mut c_void,
) -> HRESULT;
type SinkWriterFromUrlFn = unsafe extern "system" fn(
    url: PCWSTR,
    p_byte_stream: *mut c_void,
    p_attributes: *mut c_void,
    pp_sink_writer: *mut *mut c_void,
) -> HRESULT;
type AvSetFn = unsafe extern "system" fn(task_name: PCWSTR, task_index: *mut u32) -> HANDLE;
type AvRevertFn = unsafe extern "system" fn(avrt_handle: HANDLE) -> BOOL;

/// `mfplat.dll` exports.
#[derive(Clone, Copy)]
struct MfPlat {
    startup: StartupFn,
    shutdown: ShutdownFn,
    create_attributes: CreateAttributesFn,
    create_media_type: CreateMediaTypeFn,
    create_memory_buffer: CreateMemoryBufferFn,
    create_sample: CreateSampleFn,
}

/// `mfreadwrite.dll` exports.
#[derive(Clone, Copy)]
struct MfReadWrite {
    from_url: ReaderFromUrlFn,
    from_byte_stream: ReaderFromByteStreamFn,
    sink_from_url: SinkWriterFromUrlFn,
}

/// `avrt.dll` exports.
#[derive(Clone, Copy)]
struct Avrt {
    set: AvSetFn,
    revert: AvRevertFn,
}

/// Loads a System32 DLL (never the application directory or `PATH`).
fn load(name: PCWSTR) -> std::result::Result<HMODULE, HRESULT> {
    // SAFETY: `name` is a static NUL-terminated wide string; System32-only search.
    unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.map_err(|_| ERROR_MOD_NOT_FOUND.to_hresult())
}

/// Resolves one export into the typed pointer `T`.
///
/// # Safety
/// `T` must be an `extern "system" fn` pointer type whose signature matches the export.
unsafe fn sym<T: Copy>(module: HMODULE, name: PCSTR) -> std::result::Result<T, HRESULT> {
    const { assert!(std::mem::size_of::<T>() == std::mem::size_of::<usize>()) };
    // SAFETY: valid module handle and static NUL-terminated name.
    let f = unsafe { GetProcAddress(module, name) }.ok_or(ERROR_PROC_NOT_FOUND.to_hresult())?;
    // SAFETY: same-size function pointer reinterpretation; the caller guarantees the signature.
    Ok(unsafe { std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, T>(&f) })
}

fn mfplat() -> Result<MfPlat> {
    static T: OnceLock<std::result::Result<MfPlat, HRESULT>> = OnceLock::new();
    let r = T.get_or_init(|| {
        let m = load(w!("mfplat.dll"))?;
        // SAFETY: each type alias matches the documented mfplat signature.
        unsafe {
            Ok(MfPlat {
                startup: sym(m, s!("MFStartup"))?,
                shutdown: sym(m, s!("MFShutdown"))?,
                create_attributes: sym(m, s!("MFCreateAttributes"))?,
                create_media_type: sym(m, s!("MFCreateMediaType"))?,
                create_memory_buffer: sym(m, s!("MFCreateMemoryBuffer"))?,
                create_sample: sym(m, s!("MFCreateSample"))?,
            })
        }
    });
    r.map_err(Error::from)
}

fn mfreadwrite() -> Result<MfReadWrite> {
    static T: OnceLock<std::result::Result<MfReadWrite, HRESULT>> = OnceLock::new();
    let r = T.get_or_init(|| {
        let m = load(w!("mfreadwrite.dll"))?;
        // SAFETY: each type alias matches the documented mfreadwrite signature.
        unsafe {
            Ok(MfReadWrite {
                from_url: sym(m, s!("MFCreateSourceReaderFromURL"))?,
                from_byte_stream: sym(m, s!("MFCreateSourceReaderFromByteStream"))?,
                sink_from_url: sym(m, s!("MFCreateSinkWriterFromURL"))?,
            })
        }
    });
    r.map_err(Error::from)
}

fn avrt() -> Result<Avrt> {
    static T: OnceLock<std::result::Result<Avrt, HRESULT>> = OnceLock::new();
    let r = T.get_or_init(|| {
        let m = load(w!("avrt.dll"))?;
        // SAFETY: each type alias matches the documented avrt signature.
        unsafe {
            Ok(Avrt {
                set: sym(m, s!("AvSetMmThreadCharacteristicsW"))?,
                revert: sym(m, s!("AvRevertMmThreadCharacteristics"))?,
            })
        }
    });
    r.map_err(Error::from)
}

/// `true` when `mfplat.dll` and `mfreadwrite.dll` load and export everything this module needs
/// (false on N/KN editions without the Media Feature Pack and on servers without Media Foundation).
pub fn mf_available() -> bool {
    mfplat().is_ok() && mfreadwrite().is_ok()
}

/// `true` when `avrt.dll` loads and exports the MMCSS pair.
pub fn avrt_available() -> bool {
    avrt().is_ok()
}

/// Turns an out-pointer filled by a successful creation call into an owned interface.
///
/// # Safety
/// `raw` must be null or an owned (AddRef'd) pointer to an object implementing `T`.
unsafe fn take<T: Interface>(hr: HRESULT, raw: *mut c_void) -> Result<T> {
    hr.ok()?;
    if raw.is_null() {
        return Err(E_POINTER.into());
    }
    // SAFETY: the callee returned an owned reference; `from_raw` adopts it without AddRef.
    Ok(unsafe { T::from_raw(raw) })
}

fn raw_or_null<T: Interface>(i: Option<&T>) -> *mut c_void {
    i.map_or(null_mut(), Interface::as_raw)
}

/// `MFStartup(version, flags)`. Prefer [`MfSession`], which balances it.
pub fn startup(version: u32, flags: u32) -> Result<()> {
    let t = mfplat()?;
    // SAFETY: resolved export with a matching signature.
    unsafe { (t.startup)(version, flags) }.ok()
}

/// `MFShutdown()`; one per successful [`startup`].
pub fn shutdown() -> Result<()> {
    let t = mfplat()?;
    // SAFETY: resolved export with a matching signature.
    unsafe { (t.shutdown)() }.ok()
}

/// RAII `MFStartup` / `MFShutdown` pair. MF reference-counts startups, so sessions may nest and
/// may be created and dropped on different threads.
#[derive(Debug)]
#[must_use = "Media Foundation shuts down when the session drops"]
pub struct MfSession {
    _private: (),
}

impl MfSession {
    /// `MFStartup(MF_VERSION, MFSTARTUP_LITE)`: local files only, no socket library.
    pub fn startup() -> Result<Self> {
        Self::startup_with(MFSTARTUP_LITE)
    }

    /// `MFStartup(MF_VERSION, MFSTARTUP_FULL)`.
    pub fn startup_full() -> Result<Self> {
        Self::startup_with(MFSTARTUP_FULL)
    }

    /// `MFStartup(MF_VERSION, flags)`.
    pub fn startup_with(flags: u32) -> Result<Self> {
        startup(MF_VERSION, flags)?;
        Ok(Self { _private: () })
    }
}

impl Drop for MfSession {
    fn drop(&mut self) {
        let _ = shutdown();
    }
}

/// `MFCreateAttributes`.
pub fn create_attributes(initial_size: u32) -> Result<IMFAttributes> {
    let t = mfplat()?;
    let mut raw = null_mut();
    // SAFETY: valid out-pointer; ownership is adopted by `take`.
    unsafe { take((t.create_attributes)(&mut raw, initial_size), raw) }
}

/// `MFCreateMediaType`.
pub fn create_media_type() -> Result<IMFMediaType> {
    let t = mfplat()?;
    let mut raw = null_mut();
    // SAFETY: valid out-pointer; ownership is adopted by `take`.
    unsafe { take((t.create_media_type)(&mut raw), raw) }
}

/// `MFCreateMemoryBuffer`.
pub fn create_memory_buffer(max_length: u32) -> Result<IMFMediaBuffer> {
    let t = mfplat()?;
    let mut raw = null_mut();
    // SAFETY: valid out-pointer; ownership is adopted by `take`.
    unsafe { take((t.create_memory_buffer)(max_length, &mut raw), raw) }
}

/// `MFCreateSample`.
pub fn create_sample() -> Result<IMFSample> {
    let t = mfplat()?;
    let mut raw = null_mut();
    // SAFETY: valid out-pointer; ownership is adopted by `take`.
    unsafe { take((t.create_sample)(&mut raw), raw) }
}

/// NUL-terminated UTF-16 copy of `s`; `E_INVALIDARG` for an embedded NUL.
fn wide(s: &OsStr) -> Result<Vec<u16>> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    if v.contains(&0) {
        return Err(E_INVALIDARG.into());
    }
    v.push(0);
    Ok(v)
}

/// `MFCreateSourceReaderFromURL` for a path or URL (a local path is the normal case).
/// Requires a live [`MfSession`].
pub fn create_source_reader_from_url(url: &OsStr, attributes: Option<&IMFAttributes>) -> Result<IMFSourceReader> {
    let t = mfreadwrite()?;
    let url = wide(url)?;
    let mut raw = null_mut();
    // SAFETY: NUL-terminated URL and optional attributes outlive the call; owned out-pointer.
    unsafe { take((t.from_url)(PCWSTR(url.as_ptr()), raw_or_null(attributes), &mut raw), raw) }
}

/// `MFCreateSourceReaderFromByteStream`. Requires a live [`MfSession`].
pub fn create_source_reader_from_byte_stream(
    stream: &IMFByteStream,
    attributes: Option<&IMFAttributes>,
) -> Result<IMFSourceReader> {
    let t = mfreadwrite()?;
    let mut raw = null_mut();
    // SAFETY: the stream and optional attributes outlive the call; owned out-pointer.
    unsafe { take((t.from_byte_stream)(stream.as_raw(), raw_or_null(attributes), &mut raw), raw) }
}

/// `MFCreateSinkWriterFromURL` for a local output path (the container follows the extension).
/// Requires a live [`MfSession`]. Used by tests to synthesise real media files.
pub fn create_sink_writer_from_url(url: &OsStr, attributes: Option<&IMFAttributes>) -> Result<IMFSinkWriter> {
    let t = mfreadwrite()?;
    let url = wide(url)?;
    let mut raw = null_mut();
    // SAFETY: NUL-terminated URL and optional attributes outlive the call; owned out-pointer.
    unsafe { take((t.sink_from_url)(PCWSTR(url.as_ptr()), null_mut(), raw_or_null(attributes), &mut raw), raw) }
}

/// RAII MMCSS registration of the calling thread (`AvSetMmThreadCharacteristicsW`), reverted on
/// drop. Thread-affine, so it is neither `Send` nor `Sync`: create and drop it on the same thread.
#[derive(Debug)]
#[must_use = "the thread leaves its MMCSS task when the guard drops"]
pub struct AvrtGuard {
    handle: HANDLE,
    task_index: u32,
    _thread_bound: PhantomData<*const ()>,
}

impl AvrtGuard {
    /// Joins the MMCSS task `task` (for example `"Pro Audio"` or `"Playback"`) on this thread.
    pub fn join(task: &str) -> Result<Self> {
        let t = avrt()?;
        let name = wide(OsStr::new(task))?;
        let mut task_index = 0u32;
        // SAFETY: NUL-terminated task name; `task_index` is a valid in/out pointer (0 = new).
        let handle = unsafe { (t.set)(PCWSTR(name.as_ptr()), &mut task_index) };
        if handle.is_invalid() {
            // SAFETY: reads this thread's last error, set by the failed call above.
            let e = unsafe { GetLastError() };
            return Err(e.to_hresult().into());
        }
        Ok(Self { handle, task_index, _thread_bound: PhantomData })
    }

    /// The MMCSS task handle.
    pub fn handle(&self) -> HANDLE {
        self.handle
    }

    /// The task index MMCSS assigned.
    pub fn task_index(&self) -> u32 {
        self.task_index
    }
}

impl Drop for AvrtGuard {
    fn drop(&mut self) {
        if let Ok(t) = avrt() {
            // SAFETY: `handle` came from a successful set call on this (non-Send) guard's thread.
            let _ = unsafe { (t.revert)(self.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::MediaFoundation::{MFMediaType_Video, MFVideoFormat_RGB32, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE};

    /// Media Foundation is an optional feature (N editions, some servers): skip, never fake.
    fn mf_or_skip(test: &str) -> bool {
        let ok = mf_available();
        if !ok {
            eprintln!("{test}: Media Foundation is not installed; skipped");
        }
        ok
    }

    #[test]
    fn missing_modules_and_exports_fail_cleanly() {
        assert_eq!(load(w!("aether-video-no-such-module.dll")), Err(ERROR_MOD_NOT_FOUND.to_hresult()));
        let k = load(w!("kernel32.dll")).expect("kernel32 loads");
        // SAFETY: the type is irrelevant for a missing export.
        let missing = unsafe { sym::<ShutdownFn>(k, s!("AetherVideoNoSuchExport")) };
        assert_eq!(missing.err(), Some(ERROR_PROC_NOT_FOUND.to_hresult()));
        assert!(wide(OsStr::new("a\0b")).is_err());
        assert_eq!(wide(OsStr::new("ab")).unwrap(), [b'a' as u16, b'b' as u16, 0]);
    }

    #[test]
    fn session_starts_nests_and_shuts_down() {
        if !mf_or_skip("session") {
            return;
        }
        let outer = MfSession::startup().expect("MFStartup lite");
        let inner = MfSession::startup_full().expect("MFStartup full");
        drop(inner);
        drop(outer);
        // A fresh session after a full shutdown works again.
        let again = MfSession::startup().expect("MFStartup again");
        drop(again);
    }

    #[test]
    fn creates_attributes_media_types_buffers_and_samples() {
        if !mf_or_skip("create") {
            return;
        }
        let _mf = MfSession::startup().unwrap();
        // SAFETY (below): COM vtable calls on live interfaces with valid arguments.
        let attrs = create_attributes(4).unwrap();
        unsafe {
            attrs.SetUINT32(&MF_MT_MAJOR_TYPE, 7).unwrap();
            assert_eq!(attrs.GetUINT32(&MF_MT_MAJOR_TYPE).unwrap(), 7);
            assert_eq!(attrs.GetCount().unwrap(), 1);
        }

        let mt = create_media_type().unwrap();
        unsafe {
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).unwrap();
            assert_eq!(mt.GetMajorType().unwrap(), MFMediaType_Video);
            assert_eq!(mt.GetGUID(&MF_MT_SUBTYPE).unwrap(), MFVideoFormat_RGB32);
        }

        let buf = create_memory_buffer(4096).unwrap();
        unsafe {
            assert_eq!(buf.GetMaxLength().unwrap(), 4096);
            assert_eq!(buf.GetCurrentLength().unwrap(), 0);
            let mut p = null_mut();
            let mut max = 0u32;
            buf.Lock(&mut p, Some(&mut max), None).unwrap();
            assert!(!p.is_null() && max == 4096);
            std::ptr::write_bytes(p, 0xAB, 16);
            buf.Unlock().unwrap();
            buf.SetCurrentLength(16).unwrap();
        }

        let sample = create_sample().unwrap();
        unsafe {
            sample.AddBuffer(&buf).unwrap();
            sample.SetSampleTime(1_000_000).unwrap();
            assert_eq!(sample.GetBufferCount().unwrap(), 1);
            assert_eq!(sample.GetSampleTime().unwrap(), 1_000_000);
            assert_eq!(sample.GetTotalLength().unwrap(), 16);
        }
    }

    #[test]
    fn source_reader_reports_errors_without_panicking() {
        if !mf_or_skip("reader") {
            return;
        }
        let _mf = MfSession::startup().unwrap();
        let attrs = create_attributes(1).unwrap();
        let missing = OsStr::new(r"C:\aether-video-missing\clip.mp4");
        assert!(create_source_reader_from_url(missing, Some(&attrs)).is_err());
        assert!(create_source_reader_from_url(missing, None).is_err());
        assert!(create_source_reader_from_url(OsStr::new("a\0b"), None).is_err());
    }

    #[test]
    fn avrt_joins_and_reverts_on_this_thread() {
        assert!(avrt_available(), "avrt.dll ships with every Windows edition");
        assert!(AvrtGuard::join("Aether Video no such task\0").is_err(), "embedded NUL");
        // Joining runs on a fresh thread so the test runner's thread keeps its scheduling class.
        std::thread::spawn(|| {
            for task in ["Playback", "Pro Audio"] {
                match AvrtGuard::join(task) {
                    Ok(g) => {
                        assert!(!g.handle().is_invalid(), "{task}");
                        drop(g);
                    }
                    // MMCSS can be disabled (Server SKUs); the failure is a clean error.
                    Err(e) => eprintln!("{task}: MMCSS unavailable ({e}); skipped"),
                }
            }
        })
        .join()
        .unwrap();
    }
}
