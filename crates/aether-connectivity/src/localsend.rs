//! Passive LocalSend (v1/v2) multicast peer discovery and app integration.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::os::windows::io::{AsRawSocket, FromRawSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aether_types::{Config, LocalSendPeer, LocalSendSnapshot};
use parking_lot::Mutex;
use serde::Deserialize;
use windows::Win32::Networking::WinSock::{
    bind, closesocket, setsockopt, WSASocketW, WSAStartup, AF_INET, IPPROTO_UDP, SOCKADDR_IN,
    SOCK_DGRAM, SOL_SOCKET, SO_REUSEADDR, WSADATA, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED,
};

use crate::win;

const PORT: u16 = 53317;
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
const PEER_TTL_SECS: u64 = 90;
const MAX_PEERS: usize = 64;
const MAX_TEXT: usize = 64;
const APP_IMAGE: &str = "localsend_app.exe";
const DEFAULT_EXE: &str = r"C:\Program Files\LocalSend\localsend_app.exe";

/// Receive timeout: the thread wakes at most every 2 s while idle (stop cancels the wait).
const POLL: Duration = Duration::from_secs(2);
const PROCESS_REFRESH: Duration = Duration::from_secs(30);
const NETWORK_REFRESH: Duration = Duration::from_secs(30);
const BIND_RETRY: Duration = Duration::from_secs(10);
/// `WSA_OPERATION_ABORTED` / `ERROR_OPERATION_ABORTED`: the blocking receive was cancelled.
const OPERATION_ABORTED: i32 = 995;

#[link(name = "kernel32")]
extern "system" {
    fn CancelIoEx(hfile: isize, lpoverlapped: *const core::ffi::c_void) -> i32;
}

/// `running` hint from the caller's process census; 0 (default) = unknown, the thread checks.
const HINT_STOPPED: u8 = 1;
const HINT_RUNNING: u8 = 2;

/// Announcement payload; v1 omits `port`/`protocol` and everything else is nullable.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Announcement {
    alias: String,
    #[serde(default)]
    device_model: Option<String>,
    #[serde(default)]
    device_type: Option<String>,
    #[serde(default)]
    fingerprint: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    protocol: Option<String>,
}

/// Untrusted LAN text: drop control characters and cap the length.
fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Parse a datagram into a stable peer key and the peer itself.
fn parse_announcement(data: &[u8], ip: IpAddr, now: u64) -> Option<(String, LocalSendPeer)> {
    let a: Announcement = serde_json::from_slice(data).ok()?;
    let alias = clean(&a.alias);
    if alias.is_empty() {
        return None;
    }
    let key = a
        .fingerprint
        .filter(|f| !f.is_empty() && f.len() <= 256)
        .unwrap_or_else(|| ip.to_string());
    let protocol = match a.protocol.as_deref() {
        Some(p) if p.eq_ignore_ascii_case("http") => "http",
        _ => "https",
    };
    let peer = LocalSendPeer {
        alias,
        device_model: clean(a.device_model.as_deref().unwrap_or_default()),
        device_type: clean(a.device_type.as_deref().unwrap_or("desktop")),
        ip: ip.to_string(),
        port: a.port.filter(|p| *p != 0).unwrap_or(PORT),
        protocol: protocol.to_string(),
        last_seen_epoch: now,
    };
    Some((key, peer))
}

fn is_fresh(peer: &LocalSendPeer, now: u64) -> bool {
    now.saturating_sub(peer.last_seen_epoch) <= PEER_TTL_SECS
}

#[derive(Default)]
struct State {
    installed: bool,
    running: bool,
    listening: bool,
    receive_dir: String,
    peers: HashMap<String, LocalSendPeer>,
}

impl State {
    fn ingest(&mut self, data: &[u8], ip: IpAddr, local: &[Ipv4Addr], now: u64) {
        let own = match ip {
            IpAddr::V4(v4) => v4.is_loopback() || local.contains(&v4),
            IpAddr::V6(v6) => v6.is_loopback(),
        };
        if own {
            return;
        }
        if let Some((key, peer)) = parse_announcement(data, ip, now) {
            self.expire(now);
            if self.peers.len() < MAX_PEERS || self.peers.contains_key(&key) {
                self.peers.insert(key, peer);
            }
        }
    }

    fn expire(&mut self, now: u64) {
        self.peers.retain(|_, p| is_fresh(p, now));
    }

    fn snapshot(&self, now: u64) -> LocalSendSnapshot {
        let mut peers: Vec<_> = self
            .peers
            .values()
            .filter(|p| is_fresh(p, now))
            .cloned()
            .collect();
        peers.sort_by_cached_key(|p| (p.alias.to_lowercase(), p.ip.clone(), p.port));
        LocalSendSnapshot {
            installed: self.installed,
            running: self.running,
            listening: self.listening,
            peers,
            receive_dir: self.receive_dir.clone(),
        }
    }
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// UDP socket sharing the LocalSend port with the LocalSend app itself.
fn bind_shared(port: u16) -> Option<UdpSocket> {
    // SAFETY: plain Winsock setup; the socket is closed on failure or handed to UdpSocket.
    unsafe {
        let mut wsa = WSADATA::default();
        if WSAStartup(0x0202, &mut wsa) != 0 {
            return None;
        }
        let sock = WSASocketW(
            i32::from(AF_INET.0),
            SOCK_DGRAM.0,
            IPPROTO_UDP.0,
            None,
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
        .ok()?;
        let _ = setsockopt(sock, SOL_SOCKET, SO_REUSEADDR, Some(&1i32.to_ne_bytes()));
        let addr = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: port.to_be(),
            ..Default::default()
        };
        let len = std::mem::size_of::<SOCKADDR_IN>() as i32;
        if bind(sock, std::ptr::addr_of!(addr).cast(), len) != 0 {
            closesocket(sock);
            return None;
        }
        Some(UdpSocket::from_raw_socket(sock.0 as _))
    }
}

/// The receive timeout bounds every wait, so shutdown is prompt without busy polling.
fn open_socket() -> Option<UdpSocket> {
    let sock = bind_shared(PORT)?;
    sock.set_read_timeout(Some(POLL)).ok()?;
    Some(sock)
}

/// (Re)join on the default route and every LAN interface; duplicates are harmless errors.
fn join_groups(sock: &UdpSocket, local: &[Ipv4Addr]) -> bool {
    let mut joined = false;
    for iface in std::iter::once(&Ipv4Addr::UNSPECIFIED).chain(local) {
        joined |= match sock.join_multicast_v4(&GROUP, iface) {
            Ok(()) => true,
            // WSAEINVAL / WSAEADDRINUSE: already a member.
            Err(e) => matches!(e.raw_os_error(), Some(10022 | 10048)),
        };
    }
    joined
}

fn local_ipv4() -> Vec<Ipv4Addr> {
    win::up_adapters()
        .into_iter()
        .flat_map(|a| a.ipv4)
        .filter(|ip| !ip.is_loopback())
        .collect()
}

fn installed_exe(configured: &str) -> Option<PathBuf> {
    let user = dirs::data_local_dir().map(|d| d.join(r"Programs\LocalSend").join(APP_IMAGE));
    [
        Some(PathBuf::from(configured.trim())),
        Some(PathBuf::from(DEFAULT_EXE)),
        user,
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_file())
    .or_else(|| win::find_in_path(APP_IMAGE))
}

/// Destination chosen inside LocalSend, if the user overrode the default.
fn configured_destination() -> Option<PathBuf> {
    let file = dirs::config_dir()?.join(r"LocalSend\settings.json");
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let dir = PathBuf::from(json.get("flutter.ls_destination")?.as_str()?);
    dir.is_dir().then_some(dir)
}

fn receive_dir() -> Option<PathBuf> {
    configured_destination().or_else(|| {
        let downloads = dirs::download_dir()?;
        let sub = downloads.join("LocalSend");
        Some(if sub.is_dir() { sub } else { downloads })
    })
}

fn receive_dir_string() -> String {
    receive_dir().map_or_else(String::new, |p| p.to_string_lossy().into_owned())
}

/// True when the deadline passed (or was never set), rearming it.
fn due(at: &mut Option<Instant>, every: Duration) -> bool {
    let now = Instant::now();
    if at.is_some_and(|t| now < t) {
        return false;
    }
    *at = Some(now + every);
    true
}

/// Flags shared between the listener handle and its thread.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// A game is in focus: no process / adapter refreshes (receiving stays on, it is free).
    game_focused: AtomicBool,
    /// `HINT_*` from [`LocalSendListener::set_app_running`].
    running_hint: AtomicU8,
    /// Raw socket currently blocked in `recv_from` (0 = none). Cleared under the lock before the
    /// socket is closed, so `Drop` never cancels I/O on a recycled handle value.
    active_socket: Mutex<usize>,
}

fn run(state: &Mutex<State>, shared: &Shared, exe: &str) {
    let mut sock: Option<UdpSocket> = None;
    let mut local = Vec::new();
    let (mut process_at, mut network_at, mut bind_at) = (None, None, None);
    let mut buf = [0u8; 8192];
    let set_sock = |sock: &mut Option<UdpSocket>, new: Option<UdpSocket>| {
        let mut g = shared.active_socket.lock();
        *g = new.as_ref().map_or(0, |s| s.as_raw_socket() as usize);
        *sock = new;
    };

    while !shared.stop.load(Ordering::Acquire) {
        let focused = shared.game_focused.load(Ordering::Acquire);
        if !focused && due(&mut process_at, PROCESS_REFRESH) {
            let running = match shared.running_hint.load(Ordering::Acquire) {
                HINT_RUNNING => true,
                HINT_STOPPED => false,
                _ => win::process_running(APP_IMAGE),
            };
            let installed = running || installed_exe(exe).is_some();
            let mut s = state.lock();
            s.running = running;
            s.installed = installed;
            s.expire(now_epoch());
        }
        if !focused && due(&mut network_at, NETWORK_REFRESH) {
            local = local_ipv4();
            let dir = receive_dir_string();
            let joined = sock.as_ref().map(|s| join_groups(s, &local));
            let mut s = state.lock();
            s.receive_dir = dir;
            s.listening = joined.unwrap_or(false);
        }
        if sock.is_none() && due(&mut bind_at, BIND_RETRY) {
            set_sock(&mut sock, open_socket());
            if let Some(s) = &sock {
                let joined = join_groups(s, &local);
                state.lock().listening = joined;
            }
        }

        let Some(active) = &sock else {
            // Port exclusively locked: stay passive and retry later.
            std::thread::park_timeout(POLL);
            continue;
        };
        match active.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(from))) => {
                let ip = IpAddr::V4(*from.ip());
                state.lock().ingest(&buf[..n], ip, &local, now_epoch());
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            // WSAEMSGSIZE / WSAECONNRESET concern a single datagram only; aborted = stop requested.
            Err(e) if matches!(e.raw_os_error(), Some(10040 | 10054 | OPERATION_ABORTED)) => {}
            Err(_) => {
                set_sock(&mut sock, None);
                bind_at = Some(Instant::now() + BIND_RETRY);
                state.lock().listening = false;
            }
        }
    }
    set_sock(&mut sock, None);
}

/// Background LocalSend announcement listener; stops and joins its thread on drop.
pub struct LocalSendListener {
    state: Arc<Mutex<State>>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl LocalSendListener {
    /// Start listening. Never fails: an unavailable port yields `listening == false`.
    pub fn start(cfg: &Config) -> Self {
        let exe = cfg.localsend_exe.clone();
        let state = Arc::new(Mutex::new(State {
            installed: installed_exe(&exe).is_some(),
            receive_dir: receive_dir_string(),
            ..Default::default()
        }));
        let shared = Arc::new(Shared::default());
        let thread = std::thread::Builder::new()
            .name("aether-localsend".into())
            .spawn({
                let (state, shared) = (Arc::clone(&state), Arc::clone(&shared));
                move || run(&state, &shared, &exe)
            })
            .ok();
        Self {
            state,
            shared,
            thread,
        }
    }

    /// Suspends process / adapter refreshes while a game is in focus.
    pub fn set_game_focused(&self, focused: bool) {
        self.shared.game_focused.store(focused, Ordering::Release);
    }

    pub fn game_focused(&self) -> bool {
        self.shared.game_focused.load(Ordering::Acquire)
    }

    /// Feeds "LocalSend app running" from the caller's process census, replacing the thread's
    /// own process sweep.
    pub fn set_app_running(&self, running: bool) {
        self.shared.running_hint.store(if running { HINT_RUNNING } else { HINT_STOPPED }, Ordering::Release);
        let mut s = self.state.lock();
        s.running = running;
        s.installed |= running;
    }

    /// Current status; cheap enough to call every frame.
    pub fn snapshot(&self) -> LocalSendSnapshot {
        self.state.lock().snapshot(now_epoch())
    }
}

impl Drop for LocalSendListener {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let Some(t) = self.thread.take() else { return };
        // Retry briefly: the thread may be between its stop check and the next receive.
        for _ in 0..50 {
            if t.is_finished() {
                break;
            }
            {
                let raw = self.shared.active_socket.lock();
                if *raw != 0 {
                    // SAFETY: the socket is live while the lock is held (the thread clears the
                    // slot under this lock before closing it); cancelling ends the blocking receive.
                    unsafe {
                        CancelIoEx(*raw as isize, std::ptr::null());
                    }
                }
            }
            t.thread().unpark();
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = t.join();
    }
}

/// Launch (or focus) the LocalSend app.
pub fn launch_localsend(exe: &str) -> Result<(), String> {
    let path = installed_exe(exe).ok_or("LocalSend is not installed")?;
    win::shell_open(&path.to_string_lossy())
}

/// Open the folder LocalSend saves received files to.
pub fn open_receive_dir() {
    if let Some(dir) = receive_dir() {
        let _ = win::shell_open(&dir.to_string_lossy());
    }
}

/// Hand a file or folder to LocalSend's send screen.
pub fn send_file_with_localsend(exe: &str, path: &str) -> Result<(), String> {
    if !std::path::Path::new(path).exists() {
        return Err(format!("File not found: {path}"));
    }
    let app = installed_exe(exe).ok_or("LocalSend is not installed")?;
    win::hidden(&app)
        .arg(path)
        .spawn()
        .map(drop)
        .map_err(|e| format!("Could not start LocalSend: {e}"))
}

/// Hand several files or folders to LocalSend's send screen in one batch.
pub fn send_files_with_localsend(exe: &str, paths: &[String]) -> Result<(), String> {
    let valid: Vec<&String> = paths
        .iter()
        .filter(|p| !p.trim().is_empty() && std::path::Path::new(p.as_str()).exists())
        .collect();
    if valid.is_empty() {
        return Err("No valid files to send".into());
    }
    let app = installed_exe(exe).ok_or("LocalSend is not installed")?;
    win::hidden(&app)
        .args(&valid)
        .spawn()
        .map(drop)
        .map_err(|e| format!("Could not start LocalSend: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const V4: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 50);
    const IP: IpAddr = IpAddr::V4(V4);
    const V2: &[u8] = br#"{"alias":"Nice Orange","version":"2.0","deviceModel":"Samsung",
        "deviceType":"mobile","fingerprint":"abc","port":53318,"protocol":"http",
        "download":true,"announce":true}"#;

    #[test]
    fn parses_v2_announcement() {
        let (key, p) = parse_announcement(V2, IP, 100).unwrap();
        assert_eq!(key, "abc");
        assert_eq!(p.alias, "Nice Orange");
        assert_eq!(p.device_model, "Samsung");
        assert_eq!(p.device_type, "mobile");
        assert_eq!(p.ip, "192.168.1.50");
        assert_eq!((p.port, p.protocol.as_str()), (53318, "http"));
        assert_eq!(p.last_seen_epoch, 100);
    }

    #[test]
    fn defaults_and_rejects() {
        let (key, p) = parse_announcement(br#"{"alias":"A","deviceModel":null}"#, IP, 1).unwrap();
        assert_eq!(key, "192.168.1.50");
        assert_eq!((p.port, p.protocol.as_str()), (53317, "https"));
        assert_eq!(p.device_type, "desktop");
        for bad in [
            "junk",
            r#"{"port":1}"#,
            r#"{"alias":"\n "}"#,
            r#"{"alias":"A","port":70000}"#,
        ] {
            assert!(parse_announcement(bad.as_bytes(), IP, 1).is_none(), "{bad}");
        }
        let long = format!(r#"{{"alias":"{}"}}"#, "x".repeat(500));
        let (_, p) = parse_announcement(long.as_bytes(), IP, 1).unwrap();
        assert_eq!(p.alias.len(), MAX_TEXT);
    }

    #[test]
    fn ignores_self_and_expires() {
        let mut s = State::default();
        s.ingest(V2, IP, &[V4], 100);
        s.ingest(V2, IpAddr::V4(Ipv4Addr::LOCALHOST), &[], 100);
        assert!(s.peers.is_empty());

        s.ingest(V2, IP, &[], 100);
        s.ingest(V2, IP, &[], 110);
        assert_eq!(s.peers.len(), 1);
        assert_eq!(s.snapshot(200).peers.len(), 1);
        assert!(s.snapshot(201).peers.is_empty());
        s.expire(201);
        assert!(s.peers.is_empty());
    }

    #[test]
    fn caps_peer_count() {
        let mut s = State::default();
        for i in 0..200 {
            let json = format!(r#"{{"alias":"p","fingerprint":"{i}"}}"#);
            s.ingest(json.as_bytes(), IP, &[], 100);
        }
        assert_eq!(s.peers.len(), MAX_PEERS);
    }

    #[test]
    fn shared_bind_coexists_and_rejoins() {
        let first = bind_shared(0).unwrap();
        let port = first.local_addr().unwrap().port();
        assert!(bind_shared(port).is_some());
        let local = local_ipv4();
        let joined = join_groups(&first, &local);
        assert_eq!(join_groups(&first, &local), joined, "rejoin is idempotent");
    }

    #[test]
    fn listener_stops_promptly() {
        let l = LocalSendListener::start(&Config::default());
        std::thread::sleep(Duration::from_millis(500));
        eprintln!("{:#?}", l.snapshot());
        let t = Instant::now();
        drop(l);
        // The 2 s receive timeout is cancelled, not waited out.
        assert!(t.elapsed() < Duration::from_millis(1000), "{:?}", t.elapsed());
    }

    #[test]
    fn game_focus_and_census_hint() {
        let l = LocalSendListener::start(&Config::default());
        assert!(!l.game_focused());
        l.set_game_focused(true);
        assert!(l.game_focused());
        l.set_app_running(true);
        let s = l.snapshot();
        assert!(s.running && s.installed);
        l.set_app_running(false);
        assert!(!l.snapshot().running);
        let t = Instant::now();
        drop(l);
        assert!(t.elapsed() < Duration::from_millis(1000));
    }

    #[test]
    fn missing_file_is_an_error() {
        assert!(send_file_with_localsend("", r"C:\no\such\file.bin").is_err());
    }

    #[test]
    fn batch_send_rejects_empty_or_missing() {
        assert_eq!(send_files_with_localsend("", &[]), Err("No valid files to send".into()));
        let missing = vec![r"C:\no\such\a.bin".to_string(), String::new()];
        assert_eq!(send_files_with_localsend("", &missing), Err("No valid files to send".into()));
    }
}
