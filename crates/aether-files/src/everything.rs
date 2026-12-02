//! Voidtools Everything IPC client (`WM_COPYDATA` QUERY2W with QUERYW fallback).
//!
//! Both protocols use `DWORD` handles and offsets, so a 64-bit client can talk to a 32-bit
//! (WoW64) Everything instance safely.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use aether_types::EverythingResult;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    MsgWaitForMultipleObjects, PeekMessageW, PostQuitMessage, RegisterClassExW, SendMessageTimeoutW, TranslateMessage, HWND_MESSAGE,
    MSG, MSGFLT_ALLOW, PM_REMOVE, QS_POSTMESSAGE, QS_SENDMESSAGE, SMTO_ABORTIFHUNG, SW_HIDE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_COPYDATA, WM_QUIT, WNDCLASSEXW,
};

/// Window class of Everything's hidden IPC window.
pub const EVERYTHING_IPC_WNDCLASS: PCWSTR = w!("EVERYTHING_TASKBAR_NOTIFICATION");
/// `COPYDATASTRUCT::dwData` for the legacy `EVERYTHING_IPC_QUERYW`.
pub const EVERYTHING_IPC_COPYDATAQUERYW: usize = 2;
/// `COPYDATASTRUCT::dwData` for `EVERYTHING_IPC_QUERY2W`.
pub const EVERYTHING_IPC_COPYDATA_QUERY2W: usize = 18;

/// `EVERYTHING_IPC_ITEM*::flags` bit marking a folder.
pub const EVERYTHING_IPC_FOLDER: u32 = 0x0000_0001;
/// `EVERYTHING_IPC_ITEM*::flags` bit marking a drive root.
pub const EVERYTHING_IPC_DRIVE: u32 = 0x0000_0002;

pub const EVERYTHING_IPC_QUERY2_REQUEST_NAME: u32 = 0x0000_0001;
pub const EVERYTHING_IPC_QUERY2_REQUEST_PATH: u32 = 0x0000_0002;
pub const EVERYTHING_IPC_QUERY2_REQUEST_FULL_PATH_AND_NAME: u32 = 0x0000_0004;
pub const EVERYTHING_IPC_QUERY2_REQUEST_EXTENSION: u32 = 0x0000_0008;
pub const EVERYTHING_IPC_QUERY2_REQUEST_SIZE: u32 = 0x0000_0010;
pub const EVERYTHING_IPC_QUERY2_REQUEST_DATE_CREATED: u32 = 0x0000_0020;
pub const EVERYTHING_IPC_QUERY2_REQUEST_DATE_MODIFIED: u32 = 0x0000_0040;
pub const EVERYTHING_IPC_QUERY2_REQUEST_DATE_ACCESSED: u32 = 0x0000_0080;
pub const EVERYTHING_IPC_QUERY2_REQUEST_ATTRIBUTES: u32 = 0x0000_0100;
pub const EVERYTHING_IPC_QUERY2_REQUEST_FILE_LIST_FILE_NAME: u32 = 0x0000_0200;
pub const EVERYTHING_IPC_QUERY2_REQUEST_RUN_COUNT: u32 = 0x0000_0400;
pub const EVERYTHING_IPC_QUERY2_REQUEST_DATE_RUN: u32 = 0x0000_0800;
pub const EVERYTHING_IPC_QUERY2_REQUEST_DATE_RECENTLY_CHANGED: u32 = 0x0000_1000;
pub const EVERYTHING_IPC_QUERY2_REQUEST_HIGHLIGHTED_NAME: u32 = 0x0000_2000;
pub const EVERYTHING_IPC_QUERY2_REQUEST_HIGHLIGHTED_PATH: u32 = 0x0000_4000;
pub const EVERYTHING_IPC_QUERY2_REQUEST_HIGHLIGHTED_FULL_PATH_AND_NAME: u32 = 0x0000_8000;

pub const EVERYTHING_IPC_SORT_NAME_ASCENDING: u32 = 1;
pub const EVERYTHING_IPC_SORT_DATE_MODIFIED_DESCENDING: u32 = 14;

/// Fields requested for launcher results.
pub const DEFAULT_REQUEST_FLAGS: u32 =
    EVERYTHING_IPC_QUERY2_REQUEST_NAME | EVERYTHING_IPC_QUERY2_REQUEST_PATH | EVERYTHING_IPC_QUERY2_REQUEST_SIZE;

const SEND_TIMEOUT_MS: u32 = 150;
const REPLY_DEADLINE_MS: u64 = 120;
const MAX_RESULTS_CAP: u32 = 1000;
const REPLY_CLASS: PCWSTR = w!("AetherShell.EverythingReply");

/// Size of the `EVERYTHING_IPC_LIST2` header (`totitems, numitems, offset, request_flags, sort_type`).
const LIST2_HEADER: usize = 20;
/// Size of one `EVERYTHING_IPC_ITEM2` (`flags, data_offset`).
const ITEM2_SIZE: usize = 8;
/// Size of the `EVERYTHING_IPC_LISTW` header (7 DWORDs).
const LISTW_HEADER: usize = 28;
/// Size of one `EVERYTHING_IPC_ITEMW` (`flags, filename_offset, path_offset`).
const ITEMW_SIZE: usize = 12;

/// ABI mirror of the SDK `EVERYTHING_IPC_QUERY2` header; the UTF-16 null-terminated search
/// string follows immediately after these 28 bytes.
#[repr(C, packed(1))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EverythingIpcQuery2 {
    pub reply_hwnd: u32,
    pub reply_copydata_message: u32,
    pub search_flags: u32,
    pub offset: u32,
    pub max_results: u32,
    pub request_flags: u32,
    pub sort_type: u32,
}

const _: () = assert!(std::mem::size_of::<EverythingIpcQuery2>() == 28);

impl EverythingIpcQuery2 {
    /// Serialize header + UTF-16LE null-terminated query exactly as the SDK lays it out.
    pub fn encode(&self, query: &str) -> Vec<u8> {
        let Self {
            reply_hwnd,
            reply_copydata_message,
            search_flags,
            offset,
            max_results,
            request_flags,
            sort_type,
        } = *self;
        let mut out = Vec::with_capacity(28 + (query.len() + 1) * 2);
        for v in [reply_hwnd, reply_copydata_message, search_flags, offset, max_results, request_flags, sort_type] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        push_utf16z(&mut out, query);
        out
    }
}

/// Serialize the legacy `EVERYTHING_IPC_QUERYW` (5 DWORDs + UTF-16 null-terminated query).
pub fn encode_queryw(reply_hwnd: u32, reply_copydata_message: u32, search_flags: u32, offset: u32, max_results: u32, query: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(20 + (query.len() + 1) * 2);
    for v in [reply_hwnd, reply_copydata_message, search_flags, offset, max_results] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    push_utf16z(&mut out, query);
    out
}

fn push_utf16z(out: &mut Vec<u8>, s: &str) {
    for unit in s.encode_utf16().chain(std::iter::once(0)) {
        out.extend_from_slice(&unit.to_le_bytes());
    }
}

fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let bytes = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_u64(buf: &[u8], off: usize) -> Option<u64> {
    let bytes = buf.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

fn decode_utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(&units)
}

/// Read a QUERY2 string field: `DWORD len` (chars, excluding null) + `len` UTF-16 units + null.
/// Returns the string and the offset just past the terminator.
fn read_len_string(buf: &[u8], off: usize) -> Option<(String, usize)> {
    let len = read_u32(buf, off)? as usize;
    let start = off.checked_add(4)?;
    let end = start.checked_add(len.checked_mul(2)?)?;
    let text = decode_utf16(buf.get(start..end)?);
    Some((text, end.checked_add(2)?))
}

/// Read a null-terminated UTF-16 string at `off` (bounded by the buffer end).
fn read_utf16z(buf: &[u8], off: usize) -> Option<String> {
    let tail = buf.get(off..)?;
    let units: Vec<u16> = tail
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Join Everything's `path` + `name` into a full path.
pub fn join_full_path(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_string()
    } else if path.ends_with('\\') {
        format!("{path}{name}")
    } else {
        format!("{path}\\{name}")
    }
}

/// Byte width of a fixed-size QUERY2 field, or `None` for length-prefixed strings.
const fn query2_field_width(bit: u32) -> Option<usize> {
    match bit {
        EVERYTHING_IPC_QUERY2_REQUEST_SIZE
        | EVERYTHING_IPC_QUERY2_REQUEST_DATE_CREATED
        | EVERYTHING_IPC_QUERY2_REQUEST_DATE_MODIFIED
        | EVERYTHING_IPC_QUERY2_REQUEST_DATE_ACCESSED
        | EVERYTHING_IPC_QUERY2_REQUEST_DATE_RUN
        | EVERYTHING_IPC_QUERY2_REQUEST_DATE_RECENTLY_CHANGED => Some(8),
        EVERYTHING_IPC_QUERY2_REQUEST_ATTRIBUTES | EVERYTHING_IPC_QUERY2_REQUEST_RUN_COUNT => Some(4),
        _ => None,
    }
}

fn parse_item2(buf: &[u8], request_flags: u32, flags: u32, data_offset: usize) -> Option<EverythingResult> {
    let mut cursor = data_offset;
    let mut name = String::new();
    let mut path = String::new();
    let mut full = String::new();
    let mut size = 0u64;
    // Fields appear in ascending bit order of the request flags the server actually honoured.
    let mut bit = 1u32;
    while bit <= EVERYTHING_IPC_QUERY2_REQUEST_HIGHLIGHTED_FULL_PATH_AND_NAME {
        if request_flags & bit != 0 {
            match query2_field_width(bit) {
                Some(width) => {
                    if bit == EVERYTHING_IPC_QUERY2_REQUEST_SIZE {
                        let raw = read_u64(buf, cursor)?;
                        size = if raw == u64::MAX { 0 } else { raw };
                    } else if buf.len() < cursor.checked_add(width)? {
                        return None;
                    }
                    cursor = cursor.checked_add(width)?;
                }
                None => {
                    let (text, next) = read_len_string(buf, cursor)?;
                    match bit {
                        EVERYTHING_IPC_QUERY2_REQUEST_NAME => name = text,
                        EVERYTHING_IPC_QUERY2_REQUEST_PATH => path = text,
                        EVERYTHING_IPC_QUERY2_REQUEST_FULL_PATH_AND_NAME => full = text,
                        _ => {}
                    }
                    cursor = next;
                }
            }
        }
        bit <<= 1;
    }
    if full.is_empty() {
        full = join_full_path(&path, &name);
    }
    if name.is_empty() {
        name = Path::new(&full).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| full.clone());
    }
    if full.is_empty() {
        return None;
    }
    Some(EverythingResult {
        name,
        path,
        full_path: full,
        is_dir: flags & (EVERYTHING_IPC_FOLDER | EVERYTHING_IPC_DRIVE) != 0,
        size_bytes: size,
    })
}

/// Bounds-safe parser for an `EVERYTHING_IPC_LIST2` reply. Malformed items are skipped.
pub fn parse_list2(buf: &[u8]) -> Result<Vec<EverythingResult>, String> {
    if buf.len() < LIST2_HEADER {
        return Err(format!("LIST2 reply too short ({} bytes)", buf.len()));
    }
    let numitems = read_u32(buf, 4).unwrap_or(0) as usize;
    let request_flags = read_u32(buf, 12).unwrap_or(0);
    let max_fit = (buf.len() - LIST2_HEADER) / ITEM2_SIZE;
    let count = numitems.min(max_fit);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = LIST2_HEADER + i * ITEM2_SIZE;
        let (Some(flags), Some(data_offset)) = (read_u32(buf, base), read_u32(buf, base + 4)) else {
            break;
        };
        if let Some(item) = parse_item2(buf, request_flags, flags, data_offset as usize) {
            out.push(item);
        }
    }
    Ok(out)
}

/// Bounds-safe parser for a legacy `EVERYTHING_IPC_LISTW` reply. Malformed items are skipped.
pub fn parse_listw(buf: &[u8]) -> Result<Vec<EverythingResult>, String> {
    if buf.len() < LISTW_HEADER {
        return Err(format!("LISTW reply too short ({} bytes)", buf.len()));
    }
    let numitems = read_u32(buf, 20).unwrap_or(0) as usize;
    let max_fit = (buf.len() - LISTW_HEADER) / ITEMW_SIZE;
    let count = numitems.min(max_fit);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = LISTW_HEADER + i * ITEMW_SIZE;
        let (Some(flags), Some(name_off), Some(path_off)) =
            (read_u32(buf, base), read_u32(buf, base + 4), read_u32(buf, base + 8))
        else {
            break;
        };
        let (Some(name), Some(path)) = (read_utf16z(buf, name_off as usize), read_utf16z(buf, path_off as usize)) else {
            continue;
        };
        if name.is_empty() && path.is_empty() {
            continue;
        }
        let full_path = join_full_path(&path, &name);
        out.push(EverythingResult {
            name,
            path,
            full_path,
            is_dir: flags & (EVERYTHING_IPC_FOLDER | EVERYTHING_IPC_DRIVE) != 0,
            size_bytes: 0,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Win32 IPC transport
// ---------------------------------------------------------------------------------------------

thread_local! {
    static PENDING_ID: Cell<u32> = const { Cell::new(0) };
    static REPLY: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

static NEXT_REPLY_ID: AtomicU32 = AtomicU32::new(0x4145_0001);

fn next_reply_id() -> u32 {
    loop {
        let id = NEXT_REPLY_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

unsafe extern "system" fn reply_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA && lparam.0 != 0 {
        // SAFETY: for WM_COPYDATA, lParam points to a COPYDATASTRUCT valid for this call.
        let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
        let expected = PENDING_ID.with(Cell::get);
        if expected != 0 && cds.dwData == expected as usize {
            let bytes = if cds.lpData.is_null() || cds.cbData == 0 {
                Vec::new()
            } else {
                // SAFETY: the system marshals cbData bytes at lpData for the duration of the call.
                unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }.to_vec()
            };
            REPLY.with(|r| *r.borrow_mut() = Some(bytes));
            return LRESULT(1);
        }
    }
    // SAFETY: default handling for every other message.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn module_instance() -> HINSTANCE {
    // SAFETY: querying the current module handle has no preconditions.
    unsafe { GetModuleHandleW(None) }.map(|h| HINSTANCE(h.0)).unwrap_or_default()
}

fn ensure_reply_class() -> Result<(), String> {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    let ok = *REGISTERED.get_or_init(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(reply_wndproc),
            hInstance: module_instance(),
            lpszClassName: REPLY_CLASS,
            ..Default::default()
        };
        // SAFETY: wc is fully initialised and the class name is a static wide string.
        unsafe { RegisterClassExW(&wc) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS }
    });
    if ok {
        Ok(())
    } else {
        Err("failed to register Everything reply window class".into())
    }
}

struct ReceiverWindow(HWND);

impl Drop for ReceiverWindow {
    fn drop(&mut self) {
        PENDING_ID.with(|c| c.set(0));
        // SAFETY: the window was created on this thread and is destroyed exactly once.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn take_reply() -> Option<Vec<u8>> {
    REPLY.with(|r| r.borrow_mut().take())
}

/// Send one `WM_COPYDATA` query to Everything and wait (briefly) for the reply payload.
fn ipc_roundtrip(copydata_kind: usize, build: impl FnOnce(u32, u32) -> Vec<u8>) -> Result<Vec<u8>, String> {
    // SAFETY: FindWindowW with static class name.
    let everything =
        unsafe { FindWindowW(EVERYTHING_IPC_WNDCLASS, PCWSTR::null()) }.map_err(|_| "Everything is not running".to_string())?;
    ensure_reply_class()?;
    // SAFETY: registered class, message-only parent; window owned by ReceiverWindow guard.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            REPLY_CLASS,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(module_instance()),
            None,
        )
    }
    .map_err(|e| format!("create Everything reply window: {e}"))?;
    let receiver = ReceiverWindow(hwnd);
    // Allow replies from a lower-integrity Everything when we run elevated.
    // SAFETY: valid window handle owned by this thread.
    unsafe {
        let _ = ChangeWindowMessageFilterEx(receiver.0, WM_COPYDATA, MSGFLT_ALLOW, None);
    }

    let reply_id = next_reply_id();
    take_reply();
    PENDING_ID.with(|c| c.set(reply_id));

    // HWNDs are 32-bit significant across WoW64 boundaries.
    let payload = build(receiver.0 .0 as usize as u32, reply_id);
    let cds = COPYDATASTRUCT {
        dwData: copydata_kind,
        cbData: u32::try_from(payload.len()).map_err(|_| "query too large".to_string())?,
        lpData: payload.as_ptr() as *mut _,
    };
    let mut accepted = 0usize;
    // SAFETY: cds and payload outlive the synchronous send.
    let sent = unsafe {
        SendMessageTimeoutW(
            everything,
            WM_COPYDATA,
            WPARAM(receiver.0 .0 as usize),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            SEND_TIMEOUT_MS,
            Some(&mut accepted),
        )
    };
    if let Some(reply) = take_reply() {
        return Ok(reply);
    }
    if sent.0 == 0 {
        return Err("Everything IPC send timed out".into());
    }
    if accepted == 0 {
        return Err("Everything rejected the IPC query".into());
    }

    let deadline = Instant::now() + Duration::from_millis(REPLY_DEADLINE_MS);
    loop {
        let mut msg = MSG::default();
        // SAFETY: standard message pump filtered to our receiver; sent messages are dispatched too.
        while unsafe { PeekMessageW(&mut msg, Some(receiver.0), 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                // WM_QUIT bypasses the window filter; hand it back to the caller's own loop.
                // SAFETY: no preconditions.
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
                return Err("Everything IPC interrupted by thread shutdown".into());
            }
            // SAFETY: msg was filled in by PeekMessageW.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(reply) = take_reply() {
            return Ok(reply);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err("Everything IPC reply timed out".into());
        }
        let remaining = (deadline - now).as_millis().clamp(1, u128::from(u32::MAX)) as u32;
        // SAFETY: waits for queue activity with no handles.
        unsafe {
            let _ = MsgWaitForMultipleObjects(None, false, remaining, QS_SENDMESSAGE | QS_POSTMESSAGE);
        }
    }
}

/// `true` when Everything's IPC window is present.
pub fn is_everything_running() -> bool {
    // SAFETY: FindWindowW with static class name.
    unsafe { FindWindowW(EVERYTHING_IPC_WNDCLASS, PCWSTR::null()) }.is_ok_and(|h| !h.is_invalid())
}

/// Standard voidtools install locations probed when no explicit path is configured.
pub const EVERYTHING_DEFAULT_PATHS: [&str; 2] =
    [r"C:\Program Files\Everything\Everything.exe", r"C:\Program Files (x86)\Everything\Everything.exe"];

/// Resolve the Everything executable: the configured path when it exists; an empty path means
/// auto-detect the first standard install location that exists.
pub fn resolve_everything_exe(configured: &str) -> Option<String> {
    let configured = configured.trim();
    if !configured.is_empty() {
        return Path::new(configured).is_file().then(|| configured.to_owned());
    }
    EVERYTHING_DEFAULT_PATHS.iter().find(|p| Path::new(p).is_file()).map(|p| (*p).to_owned())
}

/// Start Everything in the background (`-startup`) unless it is already running.
/// An empty `exe_path` auto-detects a standard install.
pub fn start_everything(exe_path: &str) -> Result<(), String> {
    if is_everything_running() {
        return Ok(());
    }
    let Some(exe) = resolve_everything_exe(exe_path) else {
        return Err(format!("Everything executable not found: {exe_path}"));
    };
    let dir = Path::new(&exe).parent().map(|p| p.to_string_lossy().into_owned());
    crate::util::shell_execute_show("open", &exe, "-startup", dir.as_deref(), SW_HIDE)
}

/// Query Everything via `EVERYTHING_IPC_QUERY2W`, falling back to `EVERYTHING_IPC_QUERYW`.
pub fn query_everything(query: &str, max_results: u32) -> Result<Vec<EverythingResult>, String> {
    query_everything_sorted(query, max_results, EVERYTHING_IPC_SORT_NAME_ASCENDING)
}

/// Same as [`query_everything`] with an explicit QUERY2 sort type.
pub fn query_everything_sorted(query: &str, max_results: u32, sort_type: u32) -> Result<Vec<EverythingResult>, String> {
    let query = query.trim();
    if query.is_empty() || max_results == 0 {
        return Ok(Vec::new());
    }
    if !is_everything_running() {
        return Err("Everything is not running".into());
    }
    let max = max_results.min(MAX_RESULTS_CAP);
    let q2 = ipc_roundtrip(EVERYTHING_IPC_COPYDATA_QUERY2W, |hwnd, reply_id| {
        EverythingIpcQuery2 {
            reply_hwnd: hwnd,
            reply_copydata_message: reply_id,
            search_flags: 0,
            offset: 0,
            max_results: max,
            request_flags: DEFAULT_REQUEST_FLAGS,
            sort_type,
        }
        .encode(query)
    })
    .and_then(|buf| parse_list2(&buf));
    match q2 {
        Ok(items) => Ok(items),
        Err(q2_err) => ipc_roundtrip(EVERYTHING_IPC_COPYDATAQUERYW, |hwnd, reply_id| {
            encode_queryw(hwnd, reply_id, 0, 0, max, query)
        })
        .and_then(|buf| parse_listw(&buf))
        .map(|mut items| {
            items.truncate(max as usize);
            items
        })
        .map_err(|w_err| format!("QUERY2W: {q2_err}; QUERYW: {w_err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn len_string(s: &str) -> Vec<u8> {
        let mut v = (s.encode_utf16().count() as u32).to_le_bytes().to_vec();
        v.extend(utf16(s));
        v.extend([0, 0]);
        v
    }

    /// Build a LIST2 reply with NAME | PATH | SIZE data blocks.
    fn build_list2(items: &[(u32, &str, &str, u64)], request_flags: u32) -> Vec<u8> {
        let mut data = Vec::new();
        let mut offsets = Vec::new();
        let data_base = LIST2_HEADER + items.len() * ITEM2_SIZE;
        for &(_, name, path, size) in items {
            offsets.push((data_base + data.len()) as u32);
            if request_flags & EVERYTHING_IPC_QUERY2_REQUEST_NAME != 0 {
                data.extend(len_string(name));
            }
            if request_flags & EVERYTHING_IPC_QUERY2_REQUEST_PATH != 0 {
                data.extend(len_string(path));
            }
            if request_flags & EVERYTHING_IPC_QUERY2_REQUEST_SIZE != 0 {
                data.extend(size.to_le_bytes());
            }
        }
        let mut buf = Vec::new();
        for v in [items.len() as u32, items.len() as u32, 0, request_flags, EVERYTHING_IPC_SORT_NAME_ASCENDING] {
            buf.extend(v.to_le_bytes());
        }
        for (i, &(flags, ..)) in items.iter().enumerate() {
            buf.extend(flags.to_le_bytes());
            buf.extend(offsets[i].to_le_bytes());
        }
        buf.extend(data);
        buf
    }

    #[test]
    fn query2_header_encoding_matches_sdk_layout() {
        let q = EverythingIpcQuery2 {
            reply_hwnd: 0x0012_3456,
            reply_copydata_message: 0x4145_0001,
            search_flags: 0,
            offset: 0,
            max_results: 50,
            request_flags: DEFAULT_REQUEST_FLAGS,
            sort_type: EVERYTHING_IPC_SORT_DATE_MODIFIED_DESCENDING,
        };
        let bytes = q.encode("ab");
        assert_eq!(bytes.len(), 28 + 6);
        assert_eq!(&bytes[0..4], &0x0012_3456u32.to_le_bytes());
        assert_eq!(&bytes[4..8], &0x4145_0001u32.to_le_bytes());
        assert_eq!(&bytes[16..20], &50u32.to_le_bytes());
        assert_eq!(&bytes[20..24], &0x13u32.to_le_bytes());
        assert_eq!(&bytes[24..28], &14u32.to_le_bytes());
        assert_eq!(&bytes[28..], &[b'a', 0, b'b', 0, 0, 0]);
        assert_eq!(DEFAULT_REQUEST_FLAGS, 0x01 | 0x02 | 0x10);
    }

    #[test]
    fn queryw_encoding() {
        let bytes = encode_queryw(7, 9, 0, 0, 10, "x");
        assert_eq!(bytes.len(), 20 + 4);
        assert_eq!(&bytes[16..20], &10u32.to_le_bytes());
        assert_eq!(&bytes[20..], &[b'x', 0, 0, 0]);
    }

    #[test]
    fn list2_parses_name_path_size() {
        let buf = build_list2(
            &[
                (0, "notes.txt", r"C:\Users\me", 1234),
                (EVERYTHING_IPC_FOLDER, "Docs", r"D:\", u64::MAX),
                (EVERYTHING_IPC_FOLDER | EVERYTHING_IPC_DRIVE, "E:", "", 0),
            ],
            DEFAULT_REQUEST_FLAGS,
        );
        let items = parse_list2(&buf).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].name, "notes.txt");
        assert_eq!(items[0].full_path, r"C:\Users\me\notes.txt");
        assert_eq!(items[0].size_bytes, 1234);
        assert!(!items[0].is_dir);
        assert_eq!(items[1].full_path, r"D:\Docs");
        assert_eq!(items[1].size_bytes, 0);
        assert!(items[1].is_dir);
        assert_eq!(items[2].full_path, "E:");
    }

    #[test]
    fn list2_honours_server_request_flags_and_skips_unknown_fixed_fields() {
        let flags = EVERYTHING_IPC_QUERY2_REQUEST_NAME | EVERYTHING_IPC_QUERY2_REQUEST_PATH;
        let buf = build_list2(&[(0, "a.rs", r"C:\src", 0)], flags);
        let items = parse_list2(&buf).unwrap();
        assert_eq!(items[0].full_path, r"C:\src\a.rs");
        assert_eq!(items[0].size_bytes, 0);
    }

    #[test]
    fn list2_is_bounds_safe() {
        assert!(parse_list2(&[]).is_err());
        assert!(parse_list2(&[0u8; 19]).is_err());
        let full = build_list2(&[(0, "file.bin", r"C:\x", 9), (0, "two.bin", r"C:\y", 10)], DEFAULT_REQUEST_FLAGS);
        for cut in 0..full.len() {
            let _ = parse_list2(&full[..cut]);
        }
        // Truncated tail: first item survives, second is skipped.
        let partial = parse_list2(&full[..full.len() - 3]).unwrap();
        assert_eq!(partial.len(), 1);
        // Absurd numitems / offsets / lengths.
        let mut bad = vec![0u8; LIST2_HEADER + ITEM2_SIZE];
        bad[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        bad[12..16].copy_from_slice(&DEFAULT_REQUEST_FLAGS.to_le_bytes());
        bad[LIST2_HEADER + 4..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_list2(&bad).unwrap().is_empty());
        let mut huge_len = build_list2(&[(0, "a", "b", 1)], DEFAULT_REQUEST_FLAGS);
        let off = LIST2_HEADER + ITEM2_SIZE;
        huge_len[off..off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_list2(&huge_len).unwrap().is_empty());
    }

    #[test]
    fn listw_parses_and_is_bounds_safe() {
        let name = utf16("x.txt");
        let path = utf16(r"C:\tmp");
        let mut buf = Vec::new();
        for v in [0u32, 1, 1, 0, 1, 1, 0] {
            buf.extend(v.to_le_bytes());
        }
        let name_off = (LISTW_HEADER + ITEMW_SIZE) as u32;
        let path_off = name_off + name.len() as u32 + 2;
        for v in [0u32, name_off, path_off] {
            buf.extend(v.to_le_bytes());
        }
        buf.extend(&name);
        buf.extend([0, 0]);
        buf.extend(&path);
        buf.extend([0, 0]);
        let items = parse_listw(&buf).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].full_path, r"C:\tmp\x.txt");
        for cut in 0..buf.len() {
            let _ = parse_listw(&buf[..cut]);
        }
    }

    #[test]
    fn join_full_path_handles_roots() {
        assert_eq!(join_full_path(r"C:\", "a"), r"C:\a");
        assert_eq!(join_full_path("", "C:"), "C:");
        assert_eq!(join_full_path(r"C:\x", "a"), r"C:\x\a");
    }
}
