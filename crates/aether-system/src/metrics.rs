//! Native Win32 CPU / memory / disk / network telemetry (zero `sysinfo` overhead); processes from [`Census`].

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use aether_types::{
    AudioSnapshot, CpuSnapshot, DiskSnapshot, MemorySnapshot, NetworkSnapshot, ProcInfo,
    ProcessEntry, SystemSnapshot,
};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, REG_SAM_FLAGS};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformation, GetSystemInfo, GetTickCount64, GlobalMemoryStatusEx,
    RelationProcessorCore, MEMORYSTATUSEX, SYSTEM_INFO, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
};
use windows::Win32::System::Threading::{
    GetSystemTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::census::Census;
use crate::gpu::GpuCollector;
use crate::reg::Key;
use crate::rtss_shm::FeedUpdate;

/// Number of samples kept for the CPU / RAM sparkline histories.
pub const HISTORY_LEN: usize = 60;
/// Number of processes reported in `top_processes`.
pub const TOP_PROCESSES: usize = 6;
/// Disks are refreshed at most this often (and only when requested).
const DISK_REFRESH_EVERY: Duration = Duration::from_secs(30);

/// What one [`MetricsCollector::collect_census`] tick should gather.
#[derive(Debug, Clone, Copy, Default)]
pub struct CollectOpts<'a> {
    pub active_game: Option<&'a str>,
    pub network: bool,
    pub disks: bool,
    pub top_processes: bool,
    pub presentmon_fallback: bool,
}

fn ft_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_system_times() -> (u64, u64, u64) {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: valid out-pointers (with `dwLength` set where the call asks for it).
    if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_ok() {
        (ft_u64(idle), ft_u64(kernel), ft_u64(user))
    } else {
        (0, 0, 0)
    }
}

pub(crate) fn cpu_static_info() -> (String, u64, usize, usize) {
    let mut si = SYSTEM_INFO::default();
    // SAFETY: valid out-pointers (with `dwLength` set where the call asks for it).
    unsafe { GetSystemInfo(&mut si) };
    let logical = si.dwNumberOfProcessors.max(1) as usize;
    let physical = physical_core_count().unwrap_or(logical);
    let (brand, mhz) = Key::open(HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", REG_SAM_FLAGS(0))
        .map(|k| {
            let b = k.string("ProcessorNameString").unwrap_or_default().trim().to_string();
            let m = u64::from(k.dword("~MHz").unwrap_or(0));
            (b, m)
        })
        .unwrap_or_default();
    (brand, mhz, physical, logical)
}

fn physical_core_count() -> Option<usize> {
    let mut len = 0u32;
    // SAFETY: asks for the size only.
    let _ = unsafe { GetLogicalProcessorInformation(None, &mut len) };
    let count = (len as usize) / size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
    if count == 0 {
        return None;
    }
    let mut buf = vec![SYSTEM_LOGICAL_PROCESSOR_INFORMATION::default(); count];
    // SAFETY: `buf` holds the `len` bytes asked for just above.
    unsafe { GetLogicalProcessorInformation(Some(buf.as_mut_ptr()), &mut len) }.ok()?;
    let n = (len as usize) / size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
    let cores = buf[..n].iter().filter(|i| i.Relationship == RelationProcessorCore).count();
    (cores > 0).then_some(cores)
}

pub(crate) fn read_memory_status() -> MemorySnapshot {
    let mut ms = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: valid out-pointers (with `dwLength` set where the call asks for it).
    if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_err() {
        return MemorySnapshot::default();
    }
    let total = ms.ullTotalPhys;
    let used = total.saturating_sub(ms.ullAvailPhys);
    let swap_total = ms.ullTotalPageFile.saturating_sub(total);
    let commit_used = ms.ullTotalPageFile.saturating_sub(ms.ullAvailPageFile);
    let swap_used = commit_used.saturating_sub(used).min(swap_total);
    MemorySnapshot {
        used_bytes: used,
        total_bytes: total,
        usage_pct: pct(used, total),
        swap_used_bytes: swap_used,
        swap_total_bytes: swap_total,
    }
}

fn read_disks() -> Vec<DiskSnapshot> {
    let mut out = Vec::new();
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let mount = format!("{}:\\", (b'A' + i as u8) as char);
        let w: Vec<u16> = mount.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `w` is NUL-terminated and outlives the call; the out-pointers are valid.
        let dtype = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        if dtype != 3 && dtype != 2 {
            continue;
        }
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: `w` is NUL-terminated and outlives the call; the out-pointers are valid.
        if unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut avail), Some(&mut total), Some(&mut free)) }
            .is_err()
        {
            continue;
        }
        let mut fs_buf = [0u16; 32];
        // SAFETY: `w` is NUL-terminated and outlives the call; the out-pointers are valid.
        let fs = if unsafe {
            GetVolumeInformationW(PCWSTR(w.as_ptr()), None, None, None, None, Some(&mut fs_buf))
        }
        .is_ok()
        {
            let end = fs_buf.iter().position(|&c| c == 0).unwrap_or(fs_buf.len());
            String::from_utf16_lossy(&fs_buf[..end])
        } else {
            String::new()
        };
        out.push(DiskSnapshot { mount, available_bytes: avail, total_bytes: total, fs });
    }
    out
}

fn sample_net_counters() -> HashMap<u64, (String, u64, u64)> {
    let mut map = HashMap::new();
    let mut ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: `ptr` is a valid out-pointer; the table is freed below.
    if unsafe { GetIfTable2(&mut ptr) }.is_err() || ptr.is_null() {
        return map;
    }
    // SAFETY: the table came from GetIfTable2 with `NumEntries` rows and is freed once, after the last use.
    unsafe {
        let count = (*ptr).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*ptr).Table.as_ptr(), count);
        for r in rows {
            if r.OperStatus != IfOperStatusUp || r.Type == 24 {
                continue; // skip down & loopback (IF_TYPE_SOFTWARE_LOOPBACK = 24)
            }
            let len = r.Alias.iter().position(|&c| c == 0).unwrap_or(r.Alias.len());
            let name = String::from_utf16_lossy(&r.Alias[..len]);
            let luid = r.InterfaceLuid.Value;
            let _: &MIB_IF_ROW2 = r;
            map.insert(luid, (name, r.InOctets, r.OutOctets));
        }
        FreeMibTable(ptr.cast());
    }
    map
}

pub struct MetricsCollector {
    prev_times: (u64, u64, u64),
    prev_net: HashMap<u64, (u64, u64)>,
    cached_disks: Vec<DiskSnapshot>,
    gpu: GpuCollector,
    cpu_history: VecDeque<f32>,
    ram_history: VecDeque<f32>,
    gpu_history: VecDeque<f32>,
    last_net: Option<Instant>,
    last_disk: Option<Instant>,
    cpu_brand: String,
    cpu_mhz: u64,
    cores_physical: usize,
    cores_logical: usize,
    proc_cpu: ProcCpuTracker,
}

impl Default for MetricsCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsCollector {
    pub fn new() -> Self {
        let (cpu_brand, cpu_mhz, cores_physical, cores_logical) = cpu_static_info();
        Self {
            prev_times: read_system_times(),
            prev_net: HashMap::new(),
            cached_disks: Vec::new(),
            gpu: GpuCollector::new(),
            cpu_history: VecDeque::with_capacity(HISTORY_LEN),
            ram_history: VecDeque::with_capacity(HISTORY_LEN),
            gpu_history: VecDeque::with_capacity(HISTORY_LEN),
            last_net: None,
            last_disk: None,
            cpu_brand,
            cpu_mhz,
            cores_physical,
            cores_logical,
            proc_cpu: ProcCpuTracker::default(),
        }
    }

    pub fn collect(&mut self, audio: AudioSnapshot, keyboard_layout: String) -> SystemSnapshot {
        self.collect_with_game(audio, keyboard_layout, None)
    }

    /// Legacy entry point: takes its own census and gathers everything (disks capped to 30 s).
    pub fn collect_with_game(
        &mut self,
        audio: AudioSnapshot,
        keyboard_layout: String,
        active_game: Option<&str>,
    ) -> SystemSnapshot {
        let census = Census::capture();
        let opts = CollectOpts { active_game, network: true, disks: true, top_processes: true, presentmon_fallback: false };
        self.collect_census(audio, keyboard_layout, &census, opts)
    }

    pub fn gpu_mut(&mut self) -> &mut GpuCollector {
        &mut self.gpu
    }

    pub fn take_rtss_feed(&mut self) -> Option<FeedUpdate> {
        self.gpu.take_feed()
    }

    /// One telemetry tick from an existing census; network and disks only when requested.
    pub fn collect_census(
        &mut self,
        audio: AudioSnapshot,
        keyboard_layout: String,
        census: &Census,
        opts: CollectOpts<'_>,
    ) -> SystemSnapshot {
        // CPU via GetSystemTimes delta (zero heap allocation).
        let now_t = read_system_times();
        let d_idle = now_t.0.saturating_sub(self.prev_times.0);
        let d_kern = now_t.1.saturating_sub(self.prev_times.1);
        let d_user = now_t.2.saturating_sub(self.prev_times.2);
        self.prev_times = now_t;
        let total_sys = d_kern.saturating_add(d_user);
        let usage_pct = if total_sys == 0 {
            0.0
        } else {
            ((total_sys.saturating_sub(d_idle) as f64 / total_sys as f64) * 100.0).clamp(0.0, 100.0) as f32
        };

        let cpu = CpuSnapshot {
            usage_pct,
            per_core: Vec::new(),
            freq_mhz: self.cpu_mhz,
            cores_physical: self.cores_physical,
            cores_logical: self.cores_logical,
            brand: self.cpu_brand.clone(),
        };

        let memory = read_memory_status();
        push_history(&mut self.cpu_history, cpu.usage_pct);
        push_history(&mut self.ram_history, memory.usage_pct);

        // Disks: ONLY sampled & returned when `opts.disks` is requested.
        let disks = if opts.disks {
            if self.last_disk.is_none_or(|t| t.elapsed() >= DISK_REFRESH_EVERY) {
                self.cached_disks = read_disks();
                self.last_disk = Some(Instant::now());
            }
            self.cached_disks.clone()
        } else {
            Vec::new()
        };

        // Network: ONLY sampled when `opts.network` is requested.
        let mut network = NetworkSnapshot::default();
        if opts.network {
            let cur = sample_net_counters();
            let now = Instant::now();
            if let Some(prev_at) = self.last_net {
                let elapsed = now.duration_since(prev_at).as_secs_f64().max(0.001);
                let mut best = 0u64;
                for (&luid, (name, rx, tx)) in &cur {
                    if let Some(&(prx, ptx)) = self.prev_net.get(&luid) {
                        let drx = rx.saturating_sub(prx);
                        let dtx = tx.saturating_sub(ptx);
                        if network.interface_name.is_empty() || drx + dtx > best {
                            best = drx + dtx;
                            network = NetworkSnapshot {
                                rx_bytes_per_sec: (drx as f64 / elapsed) as u64,
                                tx_bytes_per_sec: (dtx as f64 / elapsed) as u64,
                                interface_name: name.clone(),
                            };
                        }
                    }
                }
            }
            self.prev_net.clear();
            for (luid, (_, rx, tx)) in cur {
                self.prev_net.insert(luid, (rx, tx));
            }
            self.last_net = Some(now);
        }

        let top_processes = if opts.top_processes {
            let mut top: Vec<ProcessEntry> = top_census_by_memory(census.procs(), TOP_PROCESSES)
                .into_iter()
                .map(|p| ProcessEntry { pid: p.pid, name: p.name.to_string(), memory_bytes: p.working_set, cpu_pct: 0.0 })
                .collect();
            self.proc_cpu.fill(&mut top, census, self.cores_logical);
            top
        } else {
            self.proc_cpu.reset();
            Vec::new()
        };

        let gpu = self.gpu.collect_with(census, opts.active_game, opts.presentmon_fallback);
        push_history(&mut self.gpu_history, gpu.load_pct);

        SystemSnapshot {
            cpu,
            memory,
            disks,
            network,
            top_processes,
            // SAFETY: no arguments.
            uptime_secs: unsafe { GetTickCount64() } / 1000,
            audio,
            keyboard_layout,
            cpu_history: self.cpu_history.iter().copied().collect(),
            ram_history: self.ram_history.iter().copied().collect(),
            gpu,
            gpu_history: self.gpu_history.iter().copied().collect(),
        }
    }
}

fn pct(used: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (used as f64 / total as f64 * 100.0) as f32
    }
}

pub(crate) fn push_history(h: &mut VecDeque<f32>, v: f32) {
    while h.len() >= HISTORY_LEN {
        h.pop_front();
    }
    h.push_back(v);
}

/// The `n` largest census entries by working set (ties by pid), without copying any name.
pub(crate) fn top_census_by_memory(procs: &[crate::census::ProcLite], n: usize) -> Vec<&crate::census::ProcLite> {
    let order = |a: &&crate::census::ProcLite, b: &&crate::census::ProcLite| {
        b.working_set.cmp(&a.working_set).then(a.pid.cmp(&b.pid))
    };
    let mut v: Vec<&crate::census::ProcLite> = procs.iter().collect();
    if n == 0 {
        return Vec::new();
    }
    if v.len() > n {
        v.select_nth_unstable_by(n - 1, order);
        v.truncate(n);
    }
    v.sort_by(order);
    v
}

#[cfg(test)]
pub(crate) fn top_by_memory(mut v: Vec<ProcessEntry>, n: usize) -> Vec<ProcessEntry> {
    v.sort_by(|a, b| b.memory_bytes.cmp(&a.memory_bytes).then(a.pid.cmp(&b.pid)));
    v.truncate(n);
    v
}

/// Terminate a process by PID. Refuses System Idle / System / self.
pub fn kill_process(pid: u32) -> Result<(), String> {
    if pid == 0 || pid == 4 {
        return Err(format!("refusing to terminate protected system process (pid {pid})"));
    }
    if pid == std::process::id() {
        return Err("refusing to terminate AetherShell itself".into());
    }
    use windows::Win32::System::Threading::{TerminateProcess, PROCESS_TERMINATE};
    // SAFETY: handle is checked and closed; TerminateProcess only acts on that handle.
    let native: Result<(), String> = unsafe {
        match OpenProcess(PROCESS_TERMINATE, false, pid) {
            Ok(h) => {
                let r = TerminateProcess(h, 1);
                let _ = CloseHandle(h);
                r.map_err(|e| format!("TerminateProcess(pid {pid}) failed: {e}"))
            }
            Err(e) => Err(format!("OpenProcess(pid {pid}) failed: {e}")),
        }
    };
    let native_err = match native {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    // Fallback: taskkill.
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .creation_flags(crate::CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("{native_err}; taskkill could not start: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{native_err}; taskkill: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Closes the wrapped handle on drop.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful open and is closed exactly once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_limited(pid: u32) -> Option<OwnedHandle> {
    // SAFETY: plain open; ownership moves straight into the guard.
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok().map(OwnedHandle)
}

/// Full image path, or empty when unavailable. `buf` is scratch space.
fn image_path(h: &OwnedHandle, buf: &mut [u16]) -> String {
    let mut len = buf.len() as u32;
    // SAFETY: `len` is the buffer capacity in UTF-16 units; on success it is the length written.
    unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }
        .map(|()| String::from_utf16_lossy(&buf[..len as usize]))
        .unwrap_or_default()
}

/// Working-set size, or 0 when access is denied.
fn working_set(h: &OwnedHandle) -> u64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: the struct and its size match.
    unsafe { GetProcessMemoryInfo(h.0, &mut pmc, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) }
        .map_or(0, |()| pmc.WorkingSetSize as u64)
}

/// Snapshot running processes (excluding the idle pseudo-process) without retaining handles.
///
/// Each process is opened only while it is being read. Protected processes are still listed, with
/// an empty path and/or zero memory.
pub fn snapshot_processes() -> Vec<ProcInfo> {
    // SAFETY: plain call; ownership moves straight into the guard.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }).map(OwnedHandle) else {
        return Vec::new();
    };
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut path_buf = vec![0u16; 32_768];
    let mut out = Vec::with_capacity(384);
    // SAFETY: `snap` is a live snapshot and `entry.dwSize` is set.
    let mut more = unsafe { Process32FirstW(snap.0, &mut entry) }.is_ok();
    while more {
        let pid = entry.th32ProcessID;
        if pid != 0 {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let (exe_path, memory_bytes) = open_limited(pid)
                .map(|h| (image_path(&h, &mut path_buf), working_set(&h)))
                .unwrap_or_default();
            out.push(ProcInfo {
                pid,
                name: String::from_utf16_lossy(&entry.szExeFile[..len]),
                exe_path,
                memory_bytes,
            });
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snap.0, &mut entry) }.is_ok();
    }
    out
}

/// CPU usage of the listed top processes from census deltas keyed by `(pid, create_time)`.
#[derive(Default)]
struct ProcCpuTracker {
    /// pid -> last sample; only the previous call's processes are remembered.
    prev: HashMap<u32, CpuTimes>,
}

#[derive(Clone, Copy)]
struct CpuTimes {
    /// Creation time, to tell a reused pid from the original process.
    created: u64,
    /// Kernel + user time in 100 ns units.
    busy: u64,
    at: Instant,
}

impl ProcCpuTracker {
    /// Sets `cpu_pct` (share of all logical cores); a process seen for the first time reads 0.
    /// Forgets previous samples (the gate closed), so a reopened view never averages over the gap.
    fn reset(&mut self) {
        if !self.prev.is_empty() {
            self.prev = HashMap::new();
        }
    }

    fn fill(&mut self, procs: &mut [ProcessEntry], census: &Census, logical_cores: usize) {
        let at = census.taken_at();
        let mut next = HashMap::with_capacity(procs.len());
        for p in procs {
            let Some(c) = census.get(p.pid) else { continue };
            let now = CpuTimes { created: c.create_time, busy: c.cpu_100ns, at };
            p.cpu_pct = self.prev.get(&p.pid).map_or(0.0, |prev| cpu_share(*prev, now, logical_cores));
            next.insert(p.pid, now);
        }
        self.prev = next;
    }
}

fn cpu_share(prev: CpuTimes, now: CpuTimes, logical_cores: usize) -> f32 {
    let wall = now.at.saturating_duration_since(prev.at).as_secs_f64();
    if prev.created != now.created || wall <= 0.0 {
        return 0.0;
    }
    let busy = now.busy.saturating_sub(prev.busy) as f64 / 1e7;
    (busy / wall / logical_cores.max(1) as f64 * 100.0).clamp(0.0, 100.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_capped_at_60() {
        let mut h = VecDeque::new();
        for i in 0..100 {
            push_history(&mut h, i as f32);
        }
        assert_eq!(h.len(), HISTORY_LEN);
        assert_eq!(h.front().copied(), Some(40.0));
        assert_eq!(h.back().copied(), Some(99.0));
    }

    #[test]
    fn census_top_matches_owned_top_without_copies() {
        use crate::census::ProcLite;
        let procs: Vec<ProcLite> = (0..40u32)
            .map(|i| ProcLite {
                pid: i,
                ppid: 0,
                name: format!("p{i}.exe").into(),
                working_set: u64::from((i * 7919) % 13),
                cpu_100ns: 0,
                create_time: 0,
            })
            .collect();
        let refs: Vec<u32> = top_census_by_memory(&procs, TOP_PROCESSES).iter().map(|p| p.pid).collect();
        let owned = procs
            .iter()
            .map(|p| ProcessEntry { pid: p.pid, name: p.name.to_string(), memory_bytes: p.working_set, cpu_pct: 0.0 })
            .collect();
        let owned: Vec<u32> = top_by_memory(owned, TOP_PROCESSES).iter().map(|p| p.pid).collect();
        assert_eq!(refs, owned);
        assert!(top_census_by_memory(&procs, 0).is_empty());
        assert_eq!(top_census_by_memory(&procs[..3], TOP_PROCESSES).len(), 3);
    }

    #[test]
    fn top_processes_sorted_by_memory_desc() {
        let v: Vec<ProcessEntry> = (0..10u32)
            .map(|i| ProcessEntry {
                pid: i,
                name: format!("p{i}"),
                memory_bytes: ((i * 7) % 10) as u64 * 1000,
                cpu_pct: 0.0,
            })
            .collect();
        let top = top_by_memory(v, TOP_PROCESSES);
        assert_eq!(top.len(), 6);
        assert!(top.windows(2).all(|w| w[0].memory_bytes >= w[1].memory_bytes));
        assert_eq!(top[0].memory_bytes, 9000);
    }

    #[test]
    fn collect_produces_sane_snapshot() {
        let mut m = MetricsCollector::new();
        let a = m.collect(AudioSnapshot::default(), "US".into());
        let b = m.collect(AudioSnapshot::default(), "US".into());
        assert!(b.memory.total_bytes > 0);
        assert!(b.memory.usage_pct >= 0.0 && b.memory.usage_pct <= 100.0);
        assert!(b.cpu.cores_logical > 0);
        assert!(!b.top_processes.is_empty() && b.top_processes.len() <= TOP_PROCESSES);
        assert_eq!(a.cpu_history.len(), 1);
        assert_eq!(b.cpu_history.len(), 2);
        assert_eq!(b.ram_history.len(), 2);
        assert_eq!(b.keyboard_layout, "US");
    }

    #[test]
    fn snapshot_lists_this_process() {
        let procs = snapshot_processes();
        let me = procs.iter().find(|p| p.pid == std::process::id()).expect("own process listed");
        let exe = std::env::current_exe().unwrap();
        assert!(exe.file_name().unwrap().eq_ignore_ascii_case(&me.name));
        assert!(me.exe_path.to_lowercase().ends_with(&me.name.to_lowercase()));
        assert!(me.memory_bytes > 0);
        assert!(procs.iter().all(|p| p.pid != 0 && !p.name.is_empty()));
    }

    #[test]
    fn snapshots_do_not_leak_handles() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let count = || {
            let mut n = 0u32;
            // SAFETY: queries current process handle count into local `n`.
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            n
        };
        let before = count();
        let mut opened = 0;
        for _ in 0..40 {
            opened += snapshot_processes().iter().filter(|p| !p.exe_path.is_empty()).count() as u32;
        }
        let grown = count().saturating_sub(before);
        // Parallel tests open some handles of their own; a leak would be one per opened process.
        assert!(opened > 0 && grown < (opened / 2).max(40), "grew {grown} after {opened} opens");
    }

    #[test]
    fn cpu_share_uses_deltas_and_rejects_pid_reuse() {
        let t0 = Instant::now();
        let at = |created, busy, secs| CpuTimes { created, busy, at: t0 + std::time::Duration::from_secs(secs) };
        // 2 s of CPU over 1 s on 8 cores.
        assert!((cpu_share(at(1, 0, 0), at(1, 20_000_000, 1), 8) - 25.0).abs() < 0.01);
        assert_eq!(cpu_share(at(1, 0, 0), at(2, 20_000_000, 1), 8), 0.0);
        assert_eq!(cpu_share(at(1, 0, 0), at(1, 10, 0), 8), 0.0);
        assert_eq!(cpu_share(at(1, 0, 0), at(1, u64::MAX, 1), 8), 100.0);
    }

    #[test]
    fn census_collect_respects_gates() {
        let mut m = MetricsCollector::new();
        let census = Census::capture();
        let off = CollectOpts::default();
        let a = m.collect_census(AudioSnapshot::default(), "US".into(), &census, off);
        assert!(a.top_processes.is_empty() && a.network.interface_name.is_empty());
        let on = CollectOpts { top_processes: true, network: true, ..off };
        let b = m.collect_census(AudioSnapshot::default(), "US".into(), &Census::capture(), on);
        assert!(!b.top_processes.is_empty() && b.top_processes.len() <= TOP_PROCESSES);
        assert!(b.top_processes.windows(2).all(|w| w[0].memory_bytes >= w[1].memory_bytes));
        assert!(b.top_processes.iter().all(|p| (0.0..=100.0).contains(&p.cpu_pct)));
    }

    #[test]
    fn census_cpu_tracker_rejects_pid_reuse() {
        use crate::census::ProcLite;
        let mk = |create, cpu| Census::from_procs(vec![ProcLite { pid: 9, name: "x.exe".into(), working_set: 1, cpu_100ns: cpu, create_time: create, ..Default::default() }]);
        let mut t = ProcCpuTracker::default();
        let mut procs = vec![ProcessEntry { pid: 9, name: "x.exe".into(), memory_bytes: 1, cpu_pct: 0.0 }];
        t.fill(&mut procs, &mk(1, 0), 4);
        assert_eq!(procs[0].cpu_pct, 0.0);
        std::thread::sleep(std::time::Duration::from_millis(20));
        t.fill(&mut procs, &mk(2, 1_000_000), 4);
        assert_eq!(procs[0].cpu_pct, 0.0, "new create_time = new process");
        std::thread::sleep(std::time::Duration::from_millis(20));
        t.fill(&mut procs, &mk(2, 1_100_000), 4);
        assert!(procs[0].cpu_pct > 0.0);
    }

    #[test]
    fn kill_refuses_protected() {
        assert!(kill_process(0).is_err());
        assert!(kill_process(4).is_err());
        assert!(kill_process(std::process::id()).is_err());
    }
}
