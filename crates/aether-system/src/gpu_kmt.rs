//! GPU load and resident VRAM straight from the kernel graphics statistics (`D3DKMT*`, gdi32).
//!
//! `D3DKMTEnumAdapters2` runs once; each tick issues one `D3DKMTQueryStatistics` per node
//! (`RunningTime`, busiest node delta / wall time, like Task Manager) and per segment
//! (non-aperture `BytesResident`). No user-mode driver, PDH or vendor DLL is loaded, so the
//! "0 `amd*`/`ati*` modules" invariant holds.

use std::time::Instant;

use windows::Wdk::Graphics::Direct3D::{
    D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTQueryStatistics, D3DKMT_ADAPTERINFO, D3DKMT_CLOSEADAPTER,
    D3DKMT_ENUMADAPTERS2, D3DKMT_QUERYSTATISTICS, D3DKMT_QUERYSTATISTICS_0, D3DKMT_QUERYSTATISTICS_ADAPTER,
    D3DKMT_QUERYSTATISTICS_NODE, D3DKMT_QUERYSTATISTICS_QUERY_NODE, D3DKMT_QUERYSTATISTICS_QUERY_SEGMENT,
    D3DKMT_QUERYSTATISTICS_SEGMENT, D3DKMT_QUERYSTATISTICS_TYPE,
};
use windows::Win32::Foundation::LUID;

/// Safety bounds against corrupt driver answers.
const MAX_ADAPTERS: u32 = 16;
const MAX_NODES: u32 = 64;
const MAX_SEGMENTS: u32 = 64;

struct Adapter {
    luid: LUID,
    segments: u32,
    /// Last `RunningTime` per node (100 ns).
    running: Vec<i64>,
}

/// One kernel GPU sample.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct KmtSample {
    /// Busiest engine across adapters, `0..=100`.
    pub load_pct: f32,
    /// Resident bytes in non-aperture (dedicated) segments, summed across adapters.
    pub vram_bytes: u64,
}

/// Kernel-statistics GPU sampler.
pub struct KmtGpu {
    adapters: Vec<Adapter>,
    last: Instant,
}

fn query(luid: LUID, ty: D3DKMT_QUERYSTATISTICS_TYPE, sel: D3DKMT_QUERYSTATISTICS_0) -> Option<D3DKMT_QUERYSTATISTICS> {
    let mut q = D3DKMT_QUERYSTATISTICS { Type: ty, AdapterLuid: luid, Anonymous: sel, ..Default::default() };
    // SAFETY: fully initialised in/out struct; system-wide query (no process handle).
    let st = unsafe { D3DKMTQueryStatistics(&mut q) };
    (st.0 >= 0).then_some(q)
}

fn node_running(luid: LUID, node: u32) -> Option<i64> {
    let sel = D3DKMT_QUERYSTATISTICS_0 { QueryNode: D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: node } };
    let q = query(luid, D3DKMT_QUERYSTATISTICS_NODE, sel)?;
    // SAFETY: NODE queries fill `NodeInformation`.
    Some(unsafe { q.QueryResult.NodeInformation.GlobalInformation.RunningTime })
}

/// `(bytes_resident, is_aperture)` for one segment.
fn segment(luid: LUID, id: u32) -> Option<(u64, bool)> {
    let sel = D3DKMT_QUERYSTATISTICS_0 { QuerySegment: D3DKMT_QUERYSTATISTICS_QUERY_SEGMENT { SegmentId: id } };
    let q = query(luid, D3DKMT_QUERYSTATISTICS_SEGMENT, sel)?;
    // SAFETY: SEGMENT queries fill `SegmentInformation`.
    let info = unsafe { q.QueryResult.SegmentInformation };
    Some((info.BytesResident, info.Aperture != 0))
}

impl KmtGpu {
    /// Enumerates adapters once; `None` when no adapter answers statistics queries.
    pub fn open() -> Option<Self> {
        let mut e = D3DKMT_ENUMADAPTERS2::default();
        // SAFETY: first call with a null array only reports the count.
        if unsafe { D3DKMTEnumAdapters2(&mut e) }.0 < 0 || e.NumAdapters == 0 {
            return None;
        }
        let mut infos = vec![D3DKMT_ADAPTERINFO::default(); e.NumAdapters.min(MAX_ADAPTERS) as usize];
        e.NumAdapters = infos.len() as u32;
        e.pAdapters = infos.as_mut_ptr();
        // SAFETY: `pAdapters` holds `NumAdapters` writable entries.
        let ok = unsafe { D3DKMTEnumAdapters2(&mut e) }.0 >= 0;
        infos.truncate(e.NumAdapters.min(infos.len() as u32) as usize);
        let mut adapters = Vec::new();
        for info in &infos {
            // SAFETY: each enumerated adapter handle is closed exactly once; only the LUID is kept.
            unsafe {
                let _ = D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: info.hAdapter });
            }
            if !ok {
                continue;
            }
            let Some(q) = query(info.AdapterLuid, D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_0::default()) else {
                continue;
            };
            // SAFETY: ADAPTER queries fill `AdapterInformation`.
            let a = unsafe { q.QueryResult.AdapterInformation };
            let nodes = a.NodeCount.min(MAX_NODES);
            if nodes == 0 {
                continue;
            }
            let running = (0..nodes).map(|n| node_running(info.AdapterLuid, n).unwrap_or(0)).collect();
            adapters.push(Adapter { luid: info.AdapterLuid, segments: a.NbSegments.min(MAX_SEGMENTS), running });
        }
        (!adapters.is_empty()).then(|| Self { adapters, last: Instant::now() })
    }

    pub fn adapter_count(&self) -> usize {
        self.adapters.len()
    }

    /// Load since the previous call plus current resident dedicated VRAM.
    pub fn sample(&mut self) -> KmtSample {
        let now = Instant::now();
        let wall_100ns = (now.saturating_duration_since(self.last).as_nanos() / 100) as i64;
        self.last = now;
        let mut busiest = 0i64;
        let mut vram = 0u64;
        for a in &mut self.adapters {
            for (node, prev) in a.running.iter_mut().enumerate() {
                if let Some(t) = node_running(a.luid, node as u32) {
                    busiest = busiest.max(t.saturating_sub(*prev));
                    *prev = t;
                }
            }
            vram += (0..a.segments)
                .filter_map(|s| segment(a.luid, s))
                .filter(|&(_, aperture)| !aperture)
                .map(|(bytes, _)| bytes)
                .sum::<u64>();
        }
        KmtSample { load_pct: load_pct(busiest, wall_100ns), vram_bytes: vram }
    }
}

/// Busy share of the busiest node, `0..=100`.
pub fn load_pct(busy_100ns: i64, wall_100ns: i64) -> f32 {
    if wall_100ns <= 0 || busy_100ns <= 0 {
        return 0.0;
    }
    (busy_100ns as f64 / wall_100ns as f64 * 100.0).clamp(0.0, 100.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleBaseNameW};
    use windows::Win32::System::Threading::GetCurrentProcess;

    fn loaded_modules() -> Vec<String> {
        let mut mods = vec![windows::Win32::Foundation::HMODULE::default(); 1024];
        let mut needed = 0u32;
        // SAFETY: buffer sized in bytes; pseudo-handle of the current process.
        unsafe {
            let proc = GetCurrentProcess();
            K32EnumProcessModules(proc, mods.as_mut_ptr(), (mods.len() * size_of::<windows::Win32::Foundation::HMODULE>()) as u32, &mut needed)
                .ok()
                .unwrap();
            mods.truncate(needed as usize / size_of::<windows::Win32::Foundation::HMODULE>());
            mods.iter()
                .map(|&m| {
                    let mut buf = [0u16; 260];
                    let n = K32GetModuleBaseNameW(proc, Some(m), &mut buf);
                    String::from_utf16_lossy(&buf[..n as usize]).to_ascii_lowercase()
                })
                .collect()
        }
    }

    #[test]
    fn kmt_sampling_loads_no_vendor_dlls() {
        if let Some(mut g) = KmtGpu::open() {
            assert!(g.adapter_count() > 0);
            for _ in 0..3 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                let s = g.sample();
                assert!((0.0..=100.0).contains(&s.load_pct));
                eprintln!("kmt: {} adapter(s), load {:.1}%, vram {} MiB", g.adapter_count(), s.load_pct, s.vram_bytes >> 20);
            }
        }
        let vendor: Vec<String> = loaded_modules()
            .into_iter()
            .filter(|m| m.ends_with(".dll") && (m.starts_with("amd") || m.starts_with("ati")))
            .collect();
        assert!(vendor.is_empty(), "vendor GPU DLLs loaded: {vendor:?}");
    }

    #[test]
    fn load_math() {
        assert_eq!(load_pct(5_000_000, 10_000_000), 50.0);
        assert_eq!(load_pct(20_000_000, 10_000_000), 100.0);
        assert_eq!(load_pct(-5, 10), 0.0);
        assert_eq!(load_pct(5, 0), 0.0);
    }
}
