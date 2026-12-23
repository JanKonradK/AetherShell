//! Shared Win32 helpers. Every call degrades to an empty/false result on failure.

use std::io::Read;
use std::net::Ipv4Addr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiGetDeviceInstanceIdW, HDEVINFO, SP_DEVINFO_DATA,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, GET_ADAPTERS_ADDRESSES_FLAGS, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const AF_UNSPEC: u32 = 0;

/// Operational network adapter.
#[derive(Debug, Clone, Default)]
pub(crate) struct Adapter {
    pub friendly: String,
    pub description: String,
    pub ipv4: Vec<Ipv4Addr>,
}

/// Decode a fixed-size, NUL-terminated UTF-16 buffer.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Owned SetupAPI device information set, destroyed on drop.
pub(crate) struct DevInfo(pub(crate) HDEVINFO);

impl Drop for DevInfo {
    fn drop(&mut self) {
        // SAFETY: created by SetupDiGetClassDevsW and destroyed exactly once.
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

/// Reads the PnP instance id of `data` from `set`.
pub(crate) fn device_instance_id(set: &DevInfo, data: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buf = [0u16; 512];
    // SAFETY: `set` and `data` are live; buffer length is passed by the slice.
    unsafe { SetupDiGetDeviceInstanceIdW(set.0, data, Some(&mut buf), None).ok()? };
    Some(from_wide(&buf))
}

/// Extracts the last non-zero 12-hex-digit Bluetooth MAC from a PnP instance id or WinRT device id
/// (ignoring `{GUID}` groups and `:` separators).
pub(crate) fn bluetooth_mac(id: &str) -> Option<String> {
    let mut in_guid = false;
    let mut stripped = String::with_capacity(id.len());
    for c in id.chars() {
        match c {
            '{' => {
                in_guid = true;
                stripped.push('_');
            }
            '}' => {
                in_guid = false;
                stripped.push('_');
            }
            ':' if !in_guid => {}
            _ if !in_guid => stripped.push(c.to_ascii_uppercase()),
            _ => stripped.push('_'),
        }
    }
    stripped
        .split(|c: char| !c.is_ascii_alphanumeric())
        .rfind(|t| t.len() == 12 && t.chars().all(|c| c.is_ascii_hexdigit()) && t.chars().any(|c| c != '0'))
        .map(str::to_string)
}

/// # Safety
/// `p` must be null or point at a NUL-terminated UTF-16 string.
pub(crate) unsafe fn pwstr(p: PWSTR) -> String {
    if p.is_null() {
        String::new()
    } else {
        String::from_utf16_lossy(p.as_wide())
    }
}

/// Calls `f` for every adapter `GetAdaptersAddresses(flags)` reports; nothing on failure.
pub(crate) fn for_each_adapter(flags: GET_ADAPTERS_ADDRESSES_FLAGS, mut f: impl FnMut(&IP_ADAPTER_ADDRESSES_LH)) {
    let mut size: u32 = 16 * 1024;
    // u64 storage keeps the returned structures 8-byte aligned.
    let mut buf: Vec<u64> = Vec::new();
    let mut status = ERROR_BUFFER_OVERFLOW.0;
    for _ in 0..4 {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        size = (buf.len() * 8) as u32;
        let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `head` points at `size` writable, aligned bytes.
        status = unsafe { GetAdaptersAddresses(AF_UNSPEC, flags, None, Some(head), &mut size) };
        if status != ERROR_BUFFER_OVERFLOW.0 {
            break;
        }
    }
    if status != ERROR_SUCCESS.0 {
        return;
    }
    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: the list was produced by GetAdaptersAddresses and lives inside `buf`.
    unsafe {
        while !cur.is_null() {
            let a = &*cur;
            f(a);
            cur = a.Next;
        }
    }
}

/// All adapters whose operational status is `IfOperStatusUp`.
pub(crate) fn up_adapters() -> Vec<Adapter> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut out = Vec::new();
    for_each_adapter(flags, |a| {
        if a.OperStatus != IfOperStatusUp {
            return;
        }
        let ipv4 = ipv4_of(a);
        // SAFETY: the strings belong to the adapter record being visited.
        unsafe {
            out.push(Adapter { friendly: pwstr(a.FriendlyName), description: pwstr(a.Description), ipv4 });
        }
    });
    out
}

/// Unicast IPv4 addresses of an adapter record.
pub(crate) fn ipv4_of(a: &IP_ADAPTER_ADDRESSES_LH) -> Vec<Ipv4Addr> {
    let mut ipv4 = Vec::new();
    // SAFETY: the unicast list belongs to the adapter record being visited.
    unsafe {
        let mut uni = a.FirstUnicastAddress;
        while !uni.is_null() {
            let sa = (*uni).Address.lpSockaddr;
            if !sa.is_null() && (*sa).sa_family == AF_INET {
                let sin = std::ptr::read_unaligned(sa.cast::<SOCKADDR_IN>());
                // S_addr is stored in network byte order.
                ipv4.push(Ipv4Addr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes()));
            }
            uni = (*uni).Next;
        }
    }
    ipv4
}

/// `IF_TYPE_ETHERNET_CSMACD`.
pub(crate) const IF_TYPE_ETHERNET: u32 = 6;

/// Tunnel / VPN drivers that present themselves as Ethernet.
pub(crate) fn is_tunnel_description(desc: &str) -> bool {
    let d = desc.to_ascii_lowercase();
    ["tap-windows", "wintun", "wireguard", "vpn", "tunnel", "zerotier", "tailscale", "openvpn", "loopback"]
        .iter()
        .any(|k| d.contains(k))
}

/// Whether a physical (or bridged) Ethernet adapter is up with a default gateway.
pub(crate) fn wired_link_up() -> bool {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut up = false;
    for_each_adapter(flags, |a| {
        if up || a.IfType != IF_TYPE_ETHERNET || a.OperStatus != IfOperStatusUp {
            return;
        }
        if a.PhysicalAddressLength == 0 || a.FirstGatewayAddress.is_null() {
            return;
        }
        // SAFETY: description is a NUL-terminated string inside the adapter record.
        let desc = unsafe { pwstr(a.Description) };
        up = !is_tunnel_description(&desc);
    });
    up
}

/// Whether a process with this image name exists (toolhelp snapshot, no console).
pub(crate) fn process_running(image: &str) -> bool {
    // SAFETY: the snapshot handle is closed below and `entry.dwSize` is initialised.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            if from_wide(&entry.szExeFile).eq_ignore_ascii_case(image) {
                found = true;
                break;
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// `ShellExecuteW("open")`.
pub(crate) fn shell_open(target: &str) -> Result<(), String> {
    let target_w = HSTRING::from(target);
    let verb = HSTRING::from("open");
    // SAFETY: all strings outlive the call.
    let rc = unsafe {
        ShellExecuteW(
            None,
            &verb,
            &target_w,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = rc.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("Could not open {target} (shell error {code})"))
    }
}

/// Absolute path to a `System32` tool.
pub(crate) fn system32(exe: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join(exe)
}

/// Locate an executable on `PATH` without spawning anything.
pub(crate) fn find_in_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
}

/// Windowless command for `exe`.
pub(crate) fn hidden(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    c.creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

pub(crate) struct CmdOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    /// Most useful single-string error text.
    pub fn message(&self) -> String {
        let text = if self.stderr.trim().is_empty() {
            &self.stdout
        } else {
            &self.stderr
        };
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

fn drain<R: Read + Send + 'static>(src: Option<R>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut r) = src {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = r.read_to_end(&mut bytes);
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
    }
    rx
}

/// Run a windowless command, killing it after `timeout`.
pub(crate) fn run_hidden(
    exe: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<CmdOutput, String> {
    let mut child = hidden(exe)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} timed out", exe.display()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    // Bounded: a grandchild may still hold the pipe open.
    let grace = Duration::from_millis(500);
    Ok(CmdOutput {
        success: status.success(),
        stdout: out.recv_timeout(grace).unwrap_or_default(),
        stderr: err.recv_timeout(grace).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_command_times_out_and_captures() {
        let cmd = system32("cmd.exe");
        let ok = run_hidden(&cmd, &["/C", "echo hi"], Duration::from_secs(10)).unwrap();
        assert!(ok.success);
        assert_eq!(ok.stdout.trim(), "hi");
        let ping = system32("ping.exe");
        let slow = run_hidden(
            &ping,
            &["-n", "30", "127.0.0.1"],
            Duration::from_millis(200),
        );
        assert!(slow.is_err());
    }

    #[test]
    fn tunnels_are_not_ethernet() {
        assert!(is_tunnel_description("TAP-Windows Adapter V9"));
        assert!(is_tunnel_description("WireGuard Tunnel"));
        assert!(!is_tunnel_description("Intel(R) Ethernet Controller I225-V"));
        assert!(!is_tunnel_description("Hyper-V Virtual Ethernet Adapter"));
        let _ = wired_link_up();
    }

    #[test]
    fn live_queries_do_not_panic() {
        let _ = up_adapters();
        assert!(!process_running("definitely-not-a-process-xyz.exe"));
    }
}
