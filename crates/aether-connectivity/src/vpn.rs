//! VPN discovery and toggling.

use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aether_types::{VpnConfig, VpnEntry, VpnKind, VpnSnapshot};
use parking_lot::Mutex;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::NetworkManagement::Rras::{
    RasEnumConnectionsW, RasEnumEntriesW, RASCONNW, RASENTRYNAMEW,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW,
    StartServiceW, ENUM_SERVICE_STATUS_PROCESSW, SC_ENUM_PROCESS_INFO, SC_HANDLE,
    SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_CONTROL_STOP, SERVICE_RUNNING,
    SERVICE_START, SERVICE_STATE_ALL, SERVICE_STATUS, SERVICE_STOP, SERVICE_WIN32,
};

use crate::win::{self, Adapter};

const DEFAULT_PROTON_EXE: &str = r"C:\Program Files\Proton\VPN\ProtonVPN.Launcher.exe";
const WG_PREFIX: &str = "WireGuardTunnel$";
const RAS_BUFFER_TOO_SMALL: u32 = 603;

/// Names of custom toggles this process connected; used when no adapter reveals their state.
static CUSTOM_ON: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn custom_on(name: &str) -> bool {
    CUSTOM_ON.lock().as_ref().is_some_and(|s| s.contains(name))
}

fn set_custom_on(name: &str, on: bool) {
    let mut guard = CUSTOM_ON.lock();
    let set = guard.get_or_insert_with(HashSet::new);
    if on {
        set.insert(name.to_string());
    } else {
        set.remove(name);
    }
}

/// Map an adapter's names onto a VPN family and display label.
fn classify_adapter(friendly: &str, description: &str) -> Option<(VpnKind, &'static str)> {
    // Branded clients first: many of them are built on WireGuard/Wintun/TAP drivers.
    const RULES: &[(&str, VpnKind, &str)] = &[
        ("protonvpn", VpnKind::Proton, "Proton VPN"),
        ("proton vpn", VpnKind::Proton, "Proton VPN"),
        ("tailscale", VpnKind::Tailscale, "Tailscale"),
        ("mullvad", VpnKind::WireGuard, "Mullvad"),
        ("nordlynx", VpnKind::WireGuard, "NordLynx"),
        ("cloudflare", VpnKind::Custom, "Cloudflare WARP"),
        ("wireguard", VpnKind::WireGuard, "WireGuard"),
        ("openvpn", VpnKind::Custom, "OpenVPN"),
        ("tap-windows", VpnKind::Custom, "OpenVPN (TAP)"),
        ("wintun", VpnKind::WireGuard, "Wintun tunnel"),
    ];
    let hay = format!("{friendly}\n{description}").to_lowercase();
    RULES
        .iter()
        .find(|(needle, _, _)| hay.contains(needle))
        .map(|&(_, kind, label)| (kind, label))
}

#[derive(Debug, Clone)]
struct Service {
    name: String,
    running: bool,
}

#[derive(Debug, Clone)]
struct TailscaleInfo {
    connected: bool,
    detail: String,
}

/// Raw facts gathered from the OS; kept separate so merging is testable.
#[derive(Debug, Default)]
struct Facts {
    adapters: Vec<Adapter>,
    services: Vec<Service>,
    proton_installed: bool,
    /// (entry name, connected)
    ras: Vec<(String, bool)>,
    tailscale: Option<TailscaleInfo>,
}

struct Hit {
    kind: VpnKind,
    label: &'static str,
    friendly: String,
    description: String,
    used: bool,
}

fn status(connected: bool) -> String {
    if connected {
        "Connected"
    } else {
        "Disconnected"
    }
    .to_string()
}

/// Claim every adapter of `kind`, returning the first one's name.
fn take(hits: &mut [Hit], kind: VpnKind) -> Option<String> {
    let mut first = None;
    for h in hits.iter_mut().filter(|h| h.kind == kind) {
        h.used = true;
        first.get_or_insert_with(|| h.friendly.clone());
    }
    first
}

fn build_snapshot(facts: &Facts, cfg: &VpnConfig) -> VpnSnapshot {
    let mut hits: Vec<Hit> = facts
        .adapters
        .iter()
        .filter_map(|a| {
            classify_adapter(&a.friendly, &a.description).map(|(kind, label)| Hit {
                kind,
                label,
                friendly: a.friendly.clone(),
                description: a.description.clone(),
                used: false,
            })
        })
        .collect();
    let mut entries = Vec::new();
    let service = |name: &str| {
        facts
            .services
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    };

    let proton_adapter = take(&mut hits, VpnKind::Proton);
    let proton_svc = service("ProtonVPN Service");
    let proton_wg = service("ProtonVPN WireGuard");
    if facts.proton_installed
        || proton_adapter.is_some()
        || proton_svc.is_some()
        || proton_wg.is_some()
    {
        let connected = proton_adapter.is_some() || proton_wg.is_some_and(|s| s.running);
        let status_text = match (connected, proton_svc) {
            (true, _) => "Connected",
            (false, Some(s)) if s.running => "Ready",
            _ => "Disconnected",
        };
        entries.push(VpnEntry {
            id: "proton".into(),
            name: "Proton VPN".into(),
            kind: VpnKind::Proton,
            connected,
            status_text: status_text.into(),
            adapter_name: proton_adapter,
        });
    }

    for (name, connected) in &facts.ras {
        entries.push(VpnEntry {
            id: format!("ras:{name}"),
            name: name.clone(),
            kind: VpnKind::WindowsRas,
            connected: *connected,
            status_text: status(*connected),
            adapter_name: connected.then(|| name.clone()),
        });
    }

    let ts_adapter = take(&mut hits, VpnKind::Tailscale);
    if facts.tailscale.is_some() || ts_adapter.is_some() || service("Tailscale").is_some() {
        // The Tailscale adapter can stay up while logged out, so the CLI wins when present.
        let (connected, status_text) = match &facts.tailscale {
            Some(t) => (t.connected, t.detail.clone()),
            None => (ts_adapter.is_some(), status(ts_adapter.is_some())),
        };
        entries.push(VpnEntry {
            id: "tailscale".into(),
            name: "Tailscale".into(),
            kind: VpnKind::Tailscale,
            connected,
            status_text,
            adapter_name: ts_adapter,
        });
    }

    for svc in &facts.services {
        let Some(tunnel) = strip_prefix_ci(&svc.name, WG_PREFIX) else {
            continue;
        };
        let mut adapter = None;
        if let Some(h) = hits
            .iter_mut()
            .find(|h| !h.used && h.friendly.eq_ignore_ascii_case(tunnel))
        {
            h.used = true;
            adapter = Some(h.friendly.clone());
        }
        entries.push(VpnEntry {
            id: format!("wg:{}", svc.name),
            name: tunnel.to_string(),
            kind: VpnKind::WireGuard,
            connected: svc.running,
            status_text: status(svc.running),
            adapter_name: adapter,
        });
    }

    for custom in &cfg.custom_toggles {
        let needle = custom.name.trim().to_lowercase();
        if needle.is_empty() {
            continue;
        }
        let mut adapter = None;
        for h in hits.iter_mut().filter(|h| !h.used) {
            let hay = format!("{}\n{}\n{}", h.friendly, h.description, h.label).to_lowercase();
            if hay.contains(&needle) {
                h.used = true;
                adapter.get_or_insert_with(|| h.friendly.clone());
            }
        }
        // Clients with their own driver names are not in the rule table; match the name directly.
        if adapter.is_none() && needle.len() >= 3 {
            adapter = facts
                .adapters
                .iter()
                .find(|a| {
                    a.friendly.to_lowercase().contains(&needle)
                        || a.description.to_lowercase().contains(&needle)
                })
                .map(|a| a.friendly.clone());
        }
        let connected = adapter.is_some() || custom_on(&custom.name);
        entries.push(VpnEntry {
            id: format!("custom:{}", custom.name),
            name: custom.name.clone(),
            kind: VpnKind::Custom,
            connected,
            status_text: status(connected),
            adapter_name: adapter,
        });
    }

    for h in hits.iter().filter(|h| !h.used) {
        entries.push(VpnEntry {
            id: format!("adapter:{}", h.friendly),
            name: h.label.to_string(),
            kind: h.kind,
            connected: true,
            status_text: "Connected".into(),
            adapter_name: Some(h.friendly.clone()),
        });
    }

    let active = entries.iter().find(|e| e.connected).map(|e| e.name.clone());
    VpnSnapshot {
        any_connected: active.is_some(),
        active_name: active,
        entries,
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
        .filter(|rest| !rest.is_empty())
}

fn proton_exe(cfg: &VpnConfig) -> Option<PathBuf> {
    [cfg.proton_exe.trim(), DEFAULT_PROTON_EXE]
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

fn tailscale_exe() -> Option<PathBuf> {
    win::find_in_path("tailscale.exe").or_else(|| {
        let p = PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe");
        p.is_file().then_some(p)
    })
}

fn parse_tailscale(json: &str) -> Option<TailscaleInfo> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let state = v.get("BackendState")?.as_str()?;
    let detail = match state {
        "Running" => "Connected",
        "Stopped" => "Disconnected",
        "NeedsLogin" => "Login required",
        other => other,
    };
    Some(TailscaleInfo {
        connected: state == "Running",
        detail: detail.to_string(),
    })
}

fn query_tailscale() -> Option<TailscaleInfo> {
    let exe = tailscale_exe()?;
    let args = ["status", "--json", "--peers=false"];
    let info = win::run_hidden(&exe, &args, Duration::from_secs(2))
        .ok()
        .and_then(|o| parse_tailscale(&o.stdout));
    Some(info.unwrap_or(TailscaleInfo {
        connected: false,
        detail: "Unavailable".into(),
    }))
}

fn ras_entries() -> Vec<String> {
    let item = RASENTRYNAMEW {
        dwSize: std::mem::size_of::<RASENTRYNAMEW>() as u32,
        ..Default::default()
    };
    let mut buf = vec![item; 1];
    for _ in 0..3 {
        let mut bytes = std::mem::size_of_val(buf.as_slice()) as u32;
        let mut count = 0u32;
        // SAFETY: `buf` provides `bytes` writable bytes and dwSize is set on the first element.
        let rc = unsafe {
            RasEnumEntriesW(
                PCWSTR::null(),
                PCWSTR::null(),
                Some(buf.as_mut_ptr()),
                &mut bytes,
                &mut count,
            )
        };
        if rc == 0 {
            buf.truncate(count as usize);
            return buf.iter().map(|e| win::from_wide(&e.szEntryName)).collect();
        }
        if rc != RAS_BUFFER_TOO_SMALL {
            break;
        }
        buf = vec![item; (bytes as usize).div_ceil(std::mem::size_of::<RASENTRYNAMEW>())];
    }
    Vec::new()
}

fn ras_active() -> Vec<String> {
    let item = RASCONNW {
        dwSize: std::mem::size_of::<RASCONNW>() as u32,
        ..Default::default()
    };
    let mut buf = vec![item; 1];
    for _ in 0..3 {
        let mut bytes = std::mem::size_of_val(buf.as_slice()) as u32;
        let mut count = 0u32;
        // SAFETY: `buf` provides `bytes` writable bytes and dwSize is set on the first element.
        let rc = unsafe { RasEnumConnectionsW(Some(buf.as_mut_ptr()), &mut bytes, &mut count) };
        if rc == 0 {
            buf.truncate(count as usize);
            return buf
                .iter()
                .map(|c| {
                    let name = c.szEntryName; // copy out of the packed struct
                    win::from_wide(&name)
                })
                .collect();
        }
        if rc != RAS_BUFFER_TOO_SMALL {
            break;
        }
        buf = vec![item; (bytes as usize).div_ceil(std::mem::size_of::<RASCONNW>())];
    }
    Vec::new()
}

/// Profiles from the user and system phonebooks plus any active connection not listed there.
fn merge_ras(profiles: Vec<String>, active: &[String]) -> Vec<(String, bool)> {
    let mut seen = HashSet::new();
    profiles
        .into_iter()
        .chain(active.iter().cloned())
        .filter(|n| !n.is_empty() && seen.insert(n.to_lowercase()))
        .map(|n| {
            let on = active.iter().any(|a| a.eq_ignore_ascii_case(&n));
            (n, on)
        })
        .collect()
}

/// Closes an SCM or service handle on drop.
struct ScHandle(SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed exactly once.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn enum_services() -> Vec<Service> {
    // SAFETY: buffers outlive the calls; returned pointers refer into `buf`.
    unsafe {
        let Ok(scm) = OpenSCManagerW(
            PCWSTR::null(),
            PCWSTR::null(),
            SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE,
        ) else {
            return Vec::new();
        };
        let scm = ScHandle(scm);
        // The API caps each call at 256 KiB, so page through with the resume handle.
        let mut buf = vec![0u64; 128 * 1024 / 8];
        let mut resume = 0u32;
        let mut out = Vec::new();
        for _ in 0..16 {
            let (mut needed, mut count) = (0u32, 0u32);
            let len = buf.len() * 8;
            let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), len);
            let done = EnumServicesStatusExW(
                scm.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                Some(bytes),
                &mut needed,
                &mut count,
                Some(&mut resume),
                PCWSTR::null(),
            )
            .is_ok();
            let items = std::slice::from_raw_parts(
                buf.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
                count as usize,
            );
            out.extend(items.iter().map(|s| Service {
                name: win::pwstr(s.lpServiceName),
                running: s.ServiceStatusProcess.dwCurrentState == SERVICE_RUNNING,
            }));
            if done || count == 0 {
                break;
            }
        }
        out
    }
}

fn control_service(name: &str, start: bool) -> Result<(), String> {
    let explain =
        |e: windows::core::Error| format!("{name}: {} (may need administrator)", e.message());
    // SAFETY: handles are closed by ScHandle and strings outlive the calls.
    unsafe {
        let scm = ScHandle(
            OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT).map_err(explain)?,
        );
        let access = if start { SERVICE_START } else { SERVICE_STOP };
        let svc = ScHandle(OpenServiceW(scm.0, &HSTRING::from(name), access).map_err(explain)?);
        if start {
            StartServiceW(svc.0, None).map_err(explain)
        } else {
            let mut st = SERVICE_STATUS::default();
            ControlService(svc.0, SERVICE_CONTROL_STOP, &mut st).map_err(explain)
        }
    }
}

/// Slow facts (services, RAS phonebook, Proton install, Tailscale CLI) are reused this long while
/// the set of up adapters is unchanged.
const SLOW_FACTS_TTL: Duration = Duration::from_secs(30);

/// Slow facts from the last full scan.
struct SlowFacts {
    at: Instant,
    adapters: u64,
    services: Vec<Service>,
    ras_profiles: Vec<String>,
    proton_installed: bool,
    tailscale: Option<TailscaleInfo>,
}

static SLOW: Mutex<Option<SlowFacts>> = Mutex::new(None);

/// Order-independent signature of the up adapters (names + addresses).
fn adapter_signature(adapters: &[Adapter]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut keys: Vec<String> = adapters
        .iter()
        .map(|a| format!("{}
{}
{:?}", a.friendly, a.description, a.ipv4))
        .collect();
    keys.sort();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    keys.hash(&mut h);
    h.finish()
}

/// The Tailscale CLI is only worth spawning while its adapter is up.
fn tailscale_adapter_up(adapters: &[Adapter]) -> bool {
    adapters
        .iter()
        .any(|a| matches!(classify_adapter(&a.friendly, &a.description), Some((VpnKind::Tailscale, _))))
}

/// Scan every known VPN source. Missing tools simply contribute no entries.
///
/// Same as [`scan_vpns_with`]`(cfg, false)`.
pub fn scan_vpns(cfg: &VpnConfig) -> VpnSnapshot {
    scan_vpns_with(cfg, false)
}

/// Scan VPN sources. Adapters and active RAS connections are always read; services, the RAS
/// phonebook and the Tailscale CLI are reused for up to 30 s unless `force` is set or the up
/// adapters changed (pair with [`crate::net_watch::IpChangeWatcher`] for event-driven refresh).
/// `tailscale.exe` is only queried while a Tailscale adapter is up.
///
/// May block for up to ~2s when the Tailscale CLI is unresponsive; call off the UI thread.
pub fn scan_vpns_with(cfg: &VpnConfig, force: bool) -> VpnSnapshot {
    let adapters = win::up_adapters();
    let sig = adapter_signature(&adapters);
    let ts_up = tailscale_adapter_up(&adapters);
    let mut slow = SLOW.lock();
    let fresh = !force && slow.as_ref().is_some_and(|c| c.adapters == sig && c.at.elapsed() < SLOW_FACTS_TTL);
    if !fresh {
        *slow = Some(SlowFacts {
            at: Instant::now(),
            adapters: sig,
            services: enum_services(),
            ras_profiles: ras_entries(),
            proton_installed: proton_exe(cfg).is_some(),
            tailscale: if ts_up { query_tailscale() } else { None },
        });
    }
    let c = slow.as_ref().expect("slow facts were just filled");
    let facts = Facts {
        ras: merge_ras(c.ras_profiles.clone(), &ras_active()),
        services: c.services.clone(),
        proton_installed: c.proton_installed,
        tailscale: if ts_up { c.tailscale.clone() } else { None },
        adapters,
    };
    drop(slow);
    build_snapshot(&facts, cfg)
}

fn run_tool(exe: &Path, args: &[&str], timeout_secs: u64, ok: String) -> Result<String, String> {
    let out = win::run_hidden(exe, args, Duration::from_secs(timeout_secs))?;
    if out.success {
        return Ok(ok);
    }
    let msg = out.message();
    Err(if msg.is_empty() {
        format!("{} failed", exe.display())
    } else {
        msg
    })
}

/// Run a user-configured command line; long-running clients are left alive.
fn run_custom(command: &str) -> Result<(), String> {
    let mut child = win::hidden(&win::system32("cmd.exe"))
        .args(["/D", "/S", "/C"])
        .raw_arg(format!("\"{command}\""))
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(format!("Command failed ({s})")),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

/// Connect or disconnect `entry` based on its last scanned state, returning a status message.
///
/// Blocks while external tools run (up to 60s for `rasdial`); call off the UI thread.
pub fn toggle_vpn(entry: &VpnEntry, cfg: &VpnConfig) -> Result<String, String> {
    let connect = !entry.connected;
    let verb = if connect { "Connected" } else { "Disconnected" };
    match entry.kind {
        // The Windows client has no connect/disconnect flags; launching focuses Quick Connect.
        VpnKind::Proton => {
            let exe = proton_exe(cfg).ok_or("Proton VPN is not installed")?;
            win::shell_open(&exe.to_string_lossy())?;
            Ok("Opened Proton VPN".into())
        }
        VpnKind::WindowsRas => {
            let exe = win::system32("rasdial.exe");
            let mut args = vec![entry.name.as_str()];
            if !connect {
                args.push("/DISCONNECT");
            }
            run_tool(&exe, &args, 60, format!("{verb} {}", entry.name))
        }
        VpnKind::Tailscale => {
            let exe = tailscale_exe().ok_or("Tailscale CLI not found")?;
            let arg = if connect { "up" } else { "down" };
            run_tool(&exe, &[arg], 20, format!("{verb} Tailscale"))
        }
        VpnKind::WireGuard => {
            let svc = entry
                .id
                .strip_prefix("wg:")
                .ok_or_else(|| format!("{} is managed by its own client", entry.name))?;
            control_service(svc, connect)?;
            Ok(format!("{verb} {}", entry.name))
        }
        VpnKind::Custom => {
            let custom = cfg
                .custom_toggles
                .iter()
                .find(|c| c.name == entry.name)
                .ok_or_else(|| format!("No command configured for {}", entry.name))?;
            let command = if connect {
                custom.connect_cmd.trim()
            } else {
                custom.disconnect_cmd.trim()
            };
            if command.is_empty() {
                return Err(format!("No command configured for {}", entry.name));
            }
            run_custom(command)?;
            set_custom_on(&custom.name, connect);
            Ok(format!("{verb} {}", entry.name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::CustomVpnCommand;

    fn adapter(friendly: &str, description: &str) -> Adapter {
        Adapter {
            friendly: friendly.into(),
            description: description.into(),
            ipv4: Vec::new(),
        }
    }

    fn svc(name: &str, running: bool) -> Service {
        Service {
            name: name.into(),
            running,
        }
    }

    #[test]
    fn classifies_adapters() {
        use VpnKind::*;
        for (friendly, desc, want) in [
            ("ProtonVPN", "WireGuard Tunnel", Some(Proton)),
            ("wg0", "WireGuard Tunnel", Some(WireGuard)),
            ("x", "Wintun Userspace Tunnel", Some(WireGuard)),
            ("Tailscale", "Tailscale Tunnel", Some(Tailscale)),
            ("Mullvad", "Mullvad Tunnel", Some(WireGuard)),
            ("NordLynx", "NordLynx Tunnel", Some(WireGuard)),
            ("WARP", "Cloudflare WARP Interface Tunnel", Some(Custom)),
            ("Eth 3", "TAP-Windows Adapter V9", Some(Custom)),
            ("a", "OpenVPN Data Channel Offload", Some(Custom)),
            ("Ethernet", "Realtek PCIe 5GbE Family Controller", None),
            ("vEthernet (WSL)", "Hyper-V Virtual Ethernet Adapter", None),
        ] {
            assert_eq!(
                classify_adapter(friendly, desc).map(|x| x.0),
                want,
                "{desc}"
            );
        }
    }

    #[test]
    fn proton_service_alone_is_not_connected() {
        let facts = Facts {
            services: vec![
                svc("ProtonVPN Service", true),
                svc("ProtonVPN WireGuard", false),
            ],
            ..Default::default()
        };
        let snap = build_snapshot(&facts, &VpnConfig::default());
        assert!(!snap.any_connected);
        assert_eq!(snap.entries[0].status_text, "Ready");

        let facts = Facts {
            services: vec![svc("ProtonVPN WireGuard", true)],
            ..Default::default()
        };
        let snap = build_snapshot(&facts, &VpnConfig::default());
        assert_eq!(snap.active_name.as_deref(), Some("Proton VPN"));
    }

    #[test]
    fn merges_services_and_adapters_without_duplicates() {
        let facts = Facts {
            adapters: vec![
                adapter("home", "WireGuard Tunnel"),
                adapter("Tailscale", "Tailscale Tunnel"),
                adapter("NordLynx", "NordLynx Tunnel"),
            ],
            services: vec![svc("WireGuardTunnel$home", true), svc("Spooler", true)],
            tailscale: Some(TailscaleInfo {
                connected: false,
                detail: "Disconnected".into(),
            }),
            ras: vec![("Work".into(), false)],
            ..Default::default()
        };
        let snap = build_snapshot(&facts, &VpnConfig::default());
        let ids: Vec<_> = snap.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "ras:Work",
                "tailscale",
                "wg:WireGuardTunnel$home",
                "adapter:NordLynx"
            ]
        );
        assert!(!snap.entries[1].connected, "CLI state overrides adapter");
        assert_eq!(snap.active_name.as_deref(), Some("home"));
    }

    #[test]
    fn custom_toggle_tracks_state() {
        let cfg = VpnConfig {
            proton_exe: String::new(),
            custom_toggles: vec![CustomVpnCommand {
                name: "unit-test-vpn".into(),
                connect_cmd: "exit 0".into(),
                disconnect_cmd: "exit 3".into(),
            }],
        };
        let scan = || build_snapshot(&Facts::default(), &cfg).entries.remove(0);
        let off = scan();
        assert!(!off.connected);
        assert!(toggle_vpn(&off, &cfg).is_ok());
        let on = scan();
        assert!(on.connected);
        assert!(toggle_vpn(&on, &cfg).is_err(), "nonzero exit is an error");
        assert!(scan().connected, "failed disconnect keeps state");
    }

    #[test]
    fn unmanaged_entries_error_cleanly() {
        let cfg = VpnConfig::default();
        for kind in [VpnKind::WireGuard, VpnKind::Custom] {
            let e = VpnEntry {
                id: "adapter:x".into(),
                name: "x".into(),
                kind,
                connected: true,
                ..Default::default()
            };
            assert!(toggle_vpn(&e, &cfg).is_err());
        }
    }

    #[test]
    fn parses_tailscale_status() {
        let t = parse_tailscale(r#"{"BackendState":"Running"}"#).unwrap();
        assert!(t.connected);
        let t = parse_tailscale(r#"{"BackendState":"NeedsLogin"}"#).unwrap();
        assert!(!t.connected);
        assert_eq!(t.detail, "Login required");
        assert!(parse_tailscale("not json").is_none());
    }

    #[test]
    fn merges_ras_profiles() {
        let merged = merge_ras(
            vec!["Work".into(), "work".into(), "Home".into()],
            &["WORK".to_string(), "Other".to_string()],
        );
        assert_eq!(
            merged,
            vec![
                ("Work".to_string(), true),
                ("Home".to_string(), false),
                ("Other".to_string(), true)
            ]
        );
    }

    #[test]
    fn tailscale_cli_only_with_adapter_and_signature_is_order_free() {
        let ts = adapter("Tailscale", "Tailscale Tunnel");
        let eth = adapter("Ethernet", "Intel(R) Ethernet");
        assert!(tailscale_adapter_up(&[eth.clone(), ts.clone()]));
        assert!(!tailscale_adapter_up(std::slice::from_ref(&eth)));
        assert_eq!(adapter_signature(&[eth.clone(), ts.clone()]), adapter_signature(&[ts.clone(), eth.clone()]));
        assert_ne!(adapter_signature(&[eth.clone()]), adapter_signature(&[eth, ts]));
    }

    #[test]
    fn live_scan_does_not_panic() {
        let cfg = VpnConfig::default();
        let a = scan_vpns_with(&cfg, true);
        let b = scan_vpns_with(&cfg, false);
        assert_eq!(a.entries.len(), b.entries.len());
        let snap = scan_vpns(&VpnConfig::default());
        eprintln!("{snap:#?}");
        assert_eq!(snap.any_connected, snap.active_name.is_some());
        assert!(!enum_services().is_empty());
    }
}
