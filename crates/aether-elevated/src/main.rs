//! Elevated RTSS profile helper speaking over a session-locked, path-validated named pipe.

mod rtss;
mod rtss_api;

use std::io::{BufRead, BufReader, Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aether_types as _;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
};
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    PeekNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

#[link(name = "kernel32")]
extern "system" {
    fn ProcessIdToSessionId(dwprocessid: u32, psessionid: *mut u32) -> i32;
}

const SDDL_REVISION_1: u32 = 1;
/// DACL allowing LocalSystem, Administrators, and Interactive User RW access to connect as client.
const PIPE_SDDL: &str = "D:(A;;GRGW;;;SY)(A;;GRGW;;;BA)(A;;GRGW;;;IU)";
const MAX_CONCURRENT_CLIENTS: usize = 8;

static ACTIVE_CLIENTS: AtomicUsize = AtomicUsize::new(0);

struct ClientSlot;
impl ClientSlot {
    fn try_acquire() -> Option<Self> {
        let prev = ACTIVE_CLIENTS.fetch_add(1, Ordering::AcqRel);
        if prev < MAX_CONCURRENT_CLIENTS {
            Some(Self)
        } else {
            ACTIVE_CLIENTS.fetch_sub(1, Ordering::AcqRel);
            None
        }
    }
}
impl Drop for ClientSlot {
    fn drop(&mut self) {
        ACTIVE_CLIENTS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn create_pipe_instance(first: bool) -> windows::core::Result<HANDLE> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let sddl_w = HSTRING::from(PIPE_SDDL);
    // SAFETY: converts constant SDDL string into an OS-allocated security descriptor freed via LocalFree below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &sddl_w,
            SDDL_REVISION_1,
            &mut sd,
            None,
        )?;
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let name_w = HSTRING::from(rtss::PIPE_NAME);
    // SAFETY: valid SDDL-backed SECURITY_ATTRIBUTES, NUL-terminated pipe name, and remote clients rejected.
    let res = unsafe {
        CreateNamedPipeW(
            PCWSTR(name_w.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_CONCURRENT_CLIENTS as u32,
            rtss::MAX_REQUEST_BYTES as u32,
            rtss::MAX_REQUEST_BYTES as u32,
            1000,
            Some(&sa),
        )
    };
    // SAFETY: `sd` was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if res == INVALID_HANDLE_VALUE {
        Err(windows::core::Error::from_win32())
    } else {
        Ok(res)
    }
}

fn client_pid_for_pipe(pipe: HANDLE) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: valid connected server pipe handle.
    unsafe {
        GetNamedPipeClientProcessId(pipe, &mut pid).ok()?;
    }
    (pid != 0).then_some(pid)
}

fn same_session(client_pid: u32) -> bool {
    let (mut client_sess, mut own_sess) = (0u32, 0u32);
    // SAFETY: local u32 out-pointers on current process + client PID.
    unsafe {
        ProcessIdToSessionId(client_pid, &mut client_sess) != 0
            && ProcessIdToSessionId(std::process::id(), &mut own_sess) != 0
            && client_sess == own_sess
    }
}

fn process_exe_path(pid: u32) -> Option<String> {
    // SAFETY: limited-info process query closed immediately before return.
    unsafe {
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_h,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc_h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn wait_pipe_readable(pipe: HANDLE, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let mut avail = 0u32;
        // SAFETY: valid connected server pipe handle.
        if unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut avail), None) }.is_err() {
            return false;
        }
        if avail > 0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn serve_client(pipe: HANDLE, expected_shell: &Path) {
    let authorized = client_pid_for_pipe(pipe).is_some_and(|pid| {
        same_session(pid)
            && process_exe_path(pid)
                .as_deref()
                .is_some_and(|exe| rtss::is_allowed_caller_exe(exe, expected_shell))
    });

    // SAFETY: `pipe` stays open until DisconnectNamedPipe + CloseHandle below.
    let mut file = ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(pipe.0 as RawHandle) });
    let resp = if !authorized {
        rtss::HelperResponse::err("Unauthorized caller process or session")
    } else if !wait_pipe_readable(pipe, Duration::from_secs(2)) {
        rtss::HelperResponse::err("Pipe request timed out")
    } else {
        let mut line = String::new();
        let mut limited = (&mut *file).take(rtss::MAX_REQUEST_BYTES as u64);
        let mut reader = BufReader::new(&mut limited);
        match reader.read_line(&mut line) {
            Ok(0) => rtss::HelperResponse::err("Empty pipe request"),
            Ok(_) => dispatch(&line, &rtss::RtssEnv::system()).0,
            Err(e) => rtss::HelperResponse::err(format!("Pipe read error: {e}")),
        }
    };

    if let Ok(mut json) = serde_json::to_string(&resp) {
        json.push('\n');
        let _ = file.write_all(json.as_bytes());
        // Wait briefly for the client to finish draining the response without risking an infinite FlushFileBuffers stall.
        let wait_until = Instant::now() + Duration::from_millis(250);
        let mut avail = 0u32;
        while Instant::now() < wait_until {
            // SAFETY: the pipe handle is open for the whole call; `avail` is a valid out-pointer.
            if unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut avail), None) }.is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // SAFETY: server pipe cleanup without blocking on unresponsive clients.
    unsafe {
        let _ = DisconnectNamedPipe(pipe);
        let _ = CloseHandle(pipe);
    }
}

/// Op handled here (not in `rtss::HelperRequest`): RTSS self-exclusion only.
const OP_SELF_EXCLUDE: &str = "rtss_self_exclude";

/// Writes the AetherShell hooking-off profiles and asks a live RTSS to re-read them.
fn apply_self_exclusion(env: &rtss::RtssEnv) -> Result<Vec<String>, String> {
    let dir = env.profiles_dir.as_deref().ok_or("RTSS is not installed (Profiles folder not found)")?;
    let written = rtss_api::write_self_exclusion(dir)?;
    if env.use_api && !written.is_empty() {
        if let Ok(s) = rtss_api::session() {
            s.update();
        }
    }
    Ok(written)
}

/// Routes one request: `rtss_self_exclude` is handled here; everything else goes to
/// [`rtss::handle_request`]. A successful `set_rtss_profile` with `fix_detection` also applies the
/// self-exclusion (never failing the main request because of it).
fn dispatch(raw_json: &str, env: &rtss::RtssEnv) -> (rtss::HelperResponse, rtss::Outcome) {
    let parsed: Option<serde_json::Value> =
        (raw_json.trim().len() <= rtss::MAX_REQUEST_BYTES).then(|| serde_json::from_str(raw_json.trim()).ok()).flatten();
    let op = parsed.as_ref().and_then(|v| v.get("op")).and_then(|o| o.as_str()).unwrap_or_default();
    if op == OP_SELF_EXCLUDE {
        return match apply_self_exclusion(env) {
            Ok(written) => {
                let mut r = rtss::HelperResponse::ok(if written.is_empty() {
                    "RTSS already skips AetherShell".to_string()
                } else {
                    "RTSS hooking disabled for AetherShell".to_string()
                });
                r.data = Some(serde_json::json!({ "self_excluded": written }));
                (r, rtss::Outcome::Ok)
            }
            Err(e) => (rtss::HelperResponse::err(e), rtss::Outcome::RtssMissing),
        };
    }
    let (mut resp, outcome) = rtss::handle_request(raw_json, env);
    let fix = parsed.as_ref().and_then(|v| v.get("fix_detection")).and_then(|f| f.as_bool()).unwrap_or(false);
    if op == "set_rtss_profile" && fix && outcome == rtss::Outcome::Ok {
        match apply_self_exclusion(env) {
            Ok(written) => {
                if !written.is_empty() {
                    resp.message.push_str("; RTSS hooking disabled for AetherShell");
                }
                let mut data = resp.data.take().unwrap_or_else(|| serde_json::json!({}));
                if let Some(obj) = data.as_object_mut() {
                    obj.insert("self_excluded".into(), serde_json::json!(written));
                }
                resp.data = Some(data);
            }
            Err(e) => resp.message.push_str(&format!("; self-exclusion skipped: {e}")),
        }
    }
    (resp, outcome)
}

/// Parsed command line.
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    /// Pipe server accepting only `shell` as caller.
    Serve { shell: PathBuf },
    /// One-shot request (UAC `runas` path); exit code = [`rtss::Outcome::exit_code`].
    Apply { json: String },
}

/// `--apply <json>` | `--shell <abs path to aether-shell.exe>` | (sibling `aether-shell.exe`).
fn parse_cli(args: &[String], sibling: Option<PathBuf>) -> Result<Mode, String> {
    let mut shell = None;
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--apply" => {
                let json = it.next().ok_or("--apply needs a JSON request")?;
                return Ok(Mode::Apply { json: json.clone() });
            }
            "--shell" => {
                let p = PathBuf::from(it.next().ok_or("--shell needs a path")?);
                let named = p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("aether-shell.exe"));
                if !p.is_absolute() || !named {
                    return Err("--shell must be an absolute path to aether-shell.exe".into());
                }
                shell = Some(p);
            }
            other => return Err(format!("Unknown argument {other}")),
        }
    }
    shell
        .or(sibling)
        .map(|shell| Mode::Serve { shell })
        .ok_or_else(|| "Cannot resolve aether-shell.exe; pass --shell <path>".into())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("aether-shell.exe")))
        .filter(|p| p.is_file());
    let expected_shell: Arc<PathBuf> = match parse_cli(&args, sibling) {
        Ok(Mode::Serve { shell }) => Arc::new(shell),
        Ok(Mode::Apply { json }) => {
            let (resp, outcome) = dispatch(&json, &rtss::RtssEnv::system());
            if let Ok(line) = serde_json::to_string(&resp) {
                println!("{line}");
            }
            std::process::exit(outcome.exit_code());
        }
        Err(e) => {
            eprintln!("aether-elevated: {e}");
            std::process::exit(rtss::Outcome::Invalid.exit_code());
        }
    };

    let mut current_pipe = match create_pipe_instance(true) {
        Ok(h) => h,
        Err(_) => return,
    };

    loop {
        // SAFETY: connects client on owned server pipe handle.
        let connected = unsafe {
            match ConnectNamedPipe(current_pipe, None) {
                Ok(()) => true,
                Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            }
        };

        // Pre-allocate the next listening instance BEFORE disconnecting/handing off `current_pipe`
        // so there is never an instant where an unauthorized process can squat the pipe name.
        let next_pipe = create_pipe_instance(false).ok();

        if connected {
            if let Some(slot) = ClientSlot::try_acquire() {
                let raw_pipe = current_pipe.0 as usize;
                let expected = expected_shell.clone();
                if std::thread::Builder::new()
                    .name("aether-pipe-client".into())
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let _slot = slot;
                        serve_client(HANDLE(raw_pipe as *mut _), &expected);
                    })
                    .is_err()
                {
                    // SAFETY: we own this pipe handle and use it no more after this.
                    unsafe {
                        let _ = DisconnectNamedPipe(current_pipe);
                        let _ = CloseHandle(current_pipe);
                    }
                }
            } else {
                // SAFETY: we own this pipe handle and use it no more after this.
                unsafe {
                    let _ = DisconnectNamedPipe(current_pipe);
                    let _ = CloseHandle(current_pipe);
                }
            }
        } else {
            // SAFETY: we own this pipe handle and use it no more after this.
            unsafe {
                let _ = CloseHandle(current_pipe);
            }
        }

        current_pipe = match next_pipe {
            Some(p) => p,
            None => {
                std::thread::sleep(Duration::from_millis(100));
                match create_pipe_instance(false) {
                    Ok(p) => p,
                    Err(_) => break,
                }
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        std::iter::once("aether-elevated.exe").chain(v.iter().copied()).map(String::from).collect()
    }

    #[test]
    fn cli_requires_resolvable_shell_and_supports_apply() {
        let sib = PathBuf::from(r"C:\Program Files\AetherShell\aether-shell.exe");
        assert_eq!(parse_cli(&args(&[]), Some(sib.clone())), Ok(Mode::Serve { shell: sib.clone() }));
        assert!(parse_cli(&args(&[]), None).is_err());
        let explicit = r"C:\Users\u\AppData\Local\Programs\AetherShell\aether-shell.exe";
        assert_eq!(
            parse_cli(&args(&["--shell", explicit]), Some(sib)),
            Ok(Mode::Serve { shell: PathBuf::from(explicit) })
        );
        let bad: [&[&str]; 5] =
            [&["--shell", "aether-shell.exe"], &["--shell", r"C:\x\cmd.exe"], &["--shell"], &["--bogus"], &["--apply"]];
        for b in bad {
            assert!(parse_cli(&args(b), None).is_err(), "{b:?}");
        }
        assert_eq!(
            parse_cli(&args(&["--apply", r#"{"op":"ping"}"#]), None),
            Ok(Mode::Apply { json: r#"{"op":"ping"}"#.into() })
        );
    }

    #[test]
    fn apply_exit_codes() {
        let missing = rtss::RtssEnv { profiles_dir: None, use_api: false, exe: None };
        let code = |raw: &str, env: &rtss::RtssEnv| rtss::handle_request(raw, env).1.exit_code();
        assert_eq!(code(r#"{"op":"ping"}"#, &missing), 0);
        assert_eq!(code("not json", &missing), 2);
        assert_eq!(code(r#"{"op":"set_rtss_fps_cap","fps_limit":7}"#, &missing), 2);
        assert_eq!(code(r#"{"op":"set_rtss_fps_cap","fps_limit":60}"#, &missing), 3);
        let dir = std::env::temp_dir().join(format!("aether-elevated-apply-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let env = rtss::RtssEnv { profiles_dir: Some(dir.clone()), use_api: false, exe: None };
        assert_eq!(code(r#"{"op":"set_rtss_fps_cap","fps_limit":60}"#, &env), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_self_exclusion_via_dispatch() {
        let missing = rtss::RtssEnv { profiles_dir: None, use_api: false, exe: None };
        assert_eq!(dispatch(r#"{"op":"rtss_self_exclude"}"#, &missing).1.exit_code(), 3);
        let dir = std::env::temp_dir().join(format!("aether-elevated-selfex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env = rtss::RtssEnv { profiles_dir: Some(dir.clone()), use_api: false, exe: None };
        let (resp, out) = dispatch(r#"{"op":"rtss_self_exclude"}"#, &env);
        assert_eq!(out.exit_code(), 0, "{resp:?}");
        assert_eq!(resp.data.unwrap()["self_excluded"], serde_json::json!(["aether-shell.exe", "aether-lens.exe"]));
        for exe in rtss_api::SELF_EXCLUDED {
            let text = std::fs::read_to_string(dir.join(format!("{exe}.cfg"))).unwrap();
            assert!(text.contains("[Hooking]") && text.contains("EnableHooking=0"));
        }
        std::fs::remove_file(dir.join("aether-shell.exe.cfg")).unwrap();
        // `fix_detection` on a Global cap also excludes us; plain requests do not.
        let (resp, out) = dispatch(r#"{"op":"set_rtss_profile","fps_limit":120,"fix_detection":true}"#, &env);
        assert_eq!(out.exit_code(), 0, "{resp:?}");
        assert!(resp.message.contains("hooking disabled"), "{}", resp.message);
        assert!(dir.join("aether-shell.exe.cfg").is_file());
        std::fs::remove_file(dir.join("aether-shell.exe.cfg")).unwrap();
        let (_, out) = dispatch(r#"{"op":"set_rtss_profile","fps_limit":120}"#, &env);
        assert_eq!(out.exit_code(), 0);
        assert!(!dir.join("aether-shell.exe.cfg").exists());
        assert_eq!(
            parse_cli(&args(&["--apply", r#"{"op":"rtss_self_exclude"}"#]), None),
            Ok(Mode::Apply { json: r#"{"op":"rtss_self_exclude"}"#.into() })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
