//! Persistent, read-only view of `RTSSSharedMemoryV2` (RTSS v2.21 layout, entry size `0x3080`)
//! and the per-frame feed that drains `dwStatFrameTimeBuf`.
//!
//! The mapping is opened once and kept for the life of the process; it is re-opened only when
//! the header signature stops reading `'RTSS'` (RTSS writes `0xDEAD` on exit). The view is never
//! written. Entry selection never guesses: (1) the active game's PID, (2) the header's
//! `dwLastForegroundAppProcessID` when it is not shell noise, (3) nothing.

use std::time::Instant;

use parking_lot::Mutex;
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ, MEMORY_BASIC_INFORMATION,
    MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows::Win32::System::SystemInformation::GetTickCount;

use crate::gpu::is_shell_noise;

pub const RTSS_SIG: u32 = 0x5254_5353; // 'RTSS'
/// Ring capacity of `dwStatFrameTimeBuf`.
pub const FRAME_BUF_LEN: usize = 1024;
/// Entry older than this (`now - dwTime1`) is paused / stale.
pub const RTSS_STALE_MS: u32 = 2500;
/// A forward `dwTime1` gap this large (or any backwards step) restarts the feed.
const TIME1_JUMP_MS: u32 = 3000;
const MAX_ENTRIES: usize = 256;

/// Header offsets (`RTSS_SHARED_MEMORY`).
pub mod hdr {
    pub const SIGNATURE: usize = 0x00;
    pub const VERSION: usize = 0x04;
    pub const APP_ENTRY_SIZE: usize = 0x08;
    pub const APP_ARR_OFFSET: usize = 0x0C;
    pub const APP_ARR_SIZE: usize = 0x10;
    /// v2.16+.
    pub const LAST_FOREGROUND_APP: usize = 0x40;
    /// v2.16+.
    pub const LAST_FOREGROUND_APP_PID: usize = 0x44;
    pub const LEN: usize = 0x48;
}

/// `RTSS_SHARED_MEMORY_APP_ENTRY` offsets, verified against the live v2.21 entry size `0x3080`.
pub mod ent {
    pub const PROCESS_ID: usize = 0x000;
    pub const NAME: usize = 0x004;
    pub const NAME_LEN: usize = 260;
    pub const FLAGS: usize = 0x108;
    pub const TIME0: usize = 0x10C;
    pub const TIME1: usize = 0x110;
    pub const FRAMES: usize = 0x114;
    pub const FRAME_TIME: usize = 0x118;
    pub const STAT_FLAGS: usize = 0x11C;
    pub const STAT_COUNT: usize = 0x12C;
    pub const STAT_FRAMERATE_MIN: usize = 0x130;
    pub const STAT_FRAMERATE_AVG: usize = 0x134;
    pub const STAT_FRAMERATE_MAX: usize = 0x138;
    pub const STAT_FRAMETIME_MIN: usize = 0x38C;
    pub const STAT_FRAMETIME_AVG: usize = 0x390;
    pub const STAT_FRAMETIME_MAX: usize = 0x394;
    /// `[u32; 1024]` µs ring, v2.5+.
    pub const STAT_FRAMETIME_BUF: usize = 0x39C;
    pub const STAT_FRAMETIME_BUF_POS: usize = 0x139C;
    /// fps × 10.
    pub const STAT_FRAMETIME_BUF_FRAMERATE: usize = 0x13A0;
    pub const STAT_TOTAL_TIME: usize = 0x13D0;
    /// fps × 10, v2.13+.
    pub const STAT_FRAMERATE_1_PCT_LOW: usize = 0x23D8;
    /// fps × 10, v2.13+.
    pub const STAT_FRAMERATE_01_PCT_LOW: usize = 0x23DC;
    /// Smallest entry carrying every field above.
    pub const MIN_FULL: usize = 0x23E0;
    /// Live v2.21 entry size.
    pub const V2_21_SIZE: usize = 0x3080;
    /// Head needed for listing (pid, name, flags, times, frames, frame time, stat block).
    pub const HEAD: usize = 0x13A4;
}

const VER_FRAME_BUF: u32 = 0x0002_0005;
const VER_LOWS: u32 = 0x0002_000D;
const VER_LAST_FG: u32 = 0x0002_0010;

fn rd(buf: &[u8], off: usize) -> Option<u32> {
    buf.get(off..off + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Parsed shared-memory header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtssHeader {
    pub version: u32,
    pub entry_size: usize,
    pub arr_offset: usize,
    pub arr_size: usize,
    /// `dwLastForegroundAppProcessID` (0 before v2.16).
    pub last_fg_pid: u32,
}

/// Validates the signature and layout; `None` for a foreign, dead (`0xDEAD`) or short buffer.
pub fn parse_header(buf: &[u8]) -> Option<RtssHeader> {
    if rd(buf, hdr::SIGNATURE)? != RTSS_SIG {
        return None;
    }
    let version = rd(buf, hdr::VERSION)?;
    let entry_size = rd(buf, hdr::APP_ENTRY_SIZE)? as usize;
    let arr_offset = rd(buf, hdr::APP_ARR_OFFSET)? as usize;
    let arr_size = rd(buf, hdr::APP_ARR_SIZE)? as usize;
    if version < 0x0002_0000 || entry_size < ent::STAT_FLAGS || arr_size > MAX_ENTRIES || arr_offset < hdr::APP_ARR_SIZE + 4 {
        return None;
    }
    let last_fg_pid = if version >= VER_LAST_FG { rd(buf, hdr::LAST_FOREGROUND_APP_PID).unwrap_or(0) } else { 0 };
    Some(RtssHeader { version, entry_size, arr_offset, arr_size, last_fg_pid })
}

/// RTSS-native benchmark statistics (`dwStatCount > 0`), already divided by 10.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RtssNative {
    pub avg_fps: f32,
    pub min_fps: f32,
    pub max_fps: f32,
    pub one_percent_low_fps: f32,
    pub point_one_percent_low_fps: f32,
}

/// Scalar fields of one app entry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RtssApp {
    pub pid: u32,
    /// File name only.
    pub exe: String,
    pub flags: u32,
    pub time0: u32,
    pub time1: u32,
    pub frames: u32,
    pub frame_time_us: u32,
    pub stat_count: u32,
    pub stat_fps_min10: u32,
    pub stat_fps_avg10: u32,
    pub stat_fps_max10: u32,
    /// `dwStatFrameTimeBufPos` (0 when the layout predates v2.5).
    pub buf_pos: u32,
    /// `dwStatFrameTimeBufFramerate` (fps × 10).
    pub buf_fps10: u32,
    pub low1_10: u32,
    pub low01_10: u32,
    /// Whether the frame-time ring is present in this layout.
    pub has_ring: bool,
}

impl RtssApp {
    /// Live FPS: the RTSS ring framerate when available, else frames over `time0..time1`, else
    /// the instantaneous frame time.
    pub fn live_fps(&self) -> Option<f32> {
        if self.buf_fps10 > 0 {
            return Some((self.buf_fps10 as f32 / 10.0).clamp(1.0, 2000.0));
        }
        crate::gpu::rtss_entry_rates(self.time0, self.time1, self.frames, self.frame_time_us).map(|r| r.0)
    }

    pub fn frame_time_ms(&self) -> Option<f32> {
        if self.frame_time_us > 0 {
            Some(self.frame_time_us as f32 / 1000.0)
        } else {
            self.live_fps().map(|f| 1000.0 / f)
        }
    }

    pub fn is_stale(&self, now_ms: u32) -> bool {
        now_ms.wrapping_sub(self.time1) > RTSS_STALE_MS
    }

    /// RTSS's own benchmark statistics, only while stats recording is on.
    pub fn native(&self) -> Option<RtssNative> {
        (self.stat_count > 0 && self.stat_fps_avg10 > 0).then(|| RtssNative {
            avg_fps: self.stat_fps_avg10 as f32 / 10.0,
            min_fps: self.stat_fps_min10 as f32 / 10.0,
            max_fps: self.stat_fps_max10 as f32 / 10.0,
            one_percent_low_fps: self.low1_10 as f32 / 10.0,
            point_one_percent_low_fps: self.low01_10 as f32 / 10.0,
        })
    }
}

fn entry_slice<'a>(buf: &'a [u8], h: &RtssHeader, i: usize, len: usize) -> Option<&'a [u8]> {
    let start = h.arr_offset.checked_add(i.checked_mul(h.entry_size)?)?;
    buf.get(start..start.checked_add(len.min(h.entry_size))?)
}

/// Parses one entry slice (`entry.len()` may be shorter than the entry size; fields past it are 0).
pub fn parse_app(entry: &[u8], h: &RtssHeader) -> Option<RtssApp> {
    let pid = rd(entry, ent::PROCESS_ID)?;
    let raw = entry.get(ent::NAME..ent::NAME + ent::NAME_LEN)?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let full = String::from_utf8_lossy(&raw[..end]);
    let exe = full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string();
    let has_ring = h.version >= VER_FRAME_BUF && h.entry_size >= ent::HEAD;
    let lows = h.version >= VER_LOWS && h.entry_size >= ent::MIN_FULL;
    let opt = |cond: bool, off: usize| if cond { rd(entry, off).unwrap_or(0) } else { 0 };
    Some(RtssApp {
        pid,
        exe,
        flags: rd(entry, ent::FLAGS)?,
        time0: rd(entry, ent::TIME0)?,
        time1: rd(entry, ent::TIME1)?,
        frames: rd(entry, ent::FRAMES)?,
        frame_time_us: rd(entry, ent::FRAME_TIME)?,
        stat_count: opt(h.entry_size >= ent::STAT_FRAMERATE_MAX + 4, ent::STAT_COUNT),
        stat_fps_min10: opt(h.entry_size >= ent::STAT_FRAMERATE_MAX + 4, ent::STAT_FRAMERATE_MIN),
        stat_fps_avg10: opt(h.entry_size >= ent::STAT_FRAMERATE_MAX + 4, ent::STAT_FRAMERATE_AVG),
        stat_fps_max10: opt(h.entry_size >= ent::STAT_FRAMERATE_MAX + 4, ent::STAT_FRAMERATE_MAX),
        buf_pos: opt(has_ring, ent::STAT_FRAMETIME_BUF_POS),
        buf_fps10: opt(has_ring, ent::STAT_FRAMETIME_BUF_FRAMERATE),
        low1_10: opt(lows, ent::STAT_FRAMERATE_1_PCT_LOW),
        low01_10: opt(lows, ent::STAT_FRAMERATE_01_PCT_LOW),
        has_ring,
    })
}

/// Copies the `[u32; 1024]` frame-time ring out of an entry slice.
pub fn parse_ring(entry: &[u8]) -> Option<Box<[u32; FRAME_BUF_LEN]>> {
    let raw = entry.get(ent::STAT_FRAMETIME_BUF..ent::STAT_FRAMETIME_BUF + FRAME_BUF_LEN * 4)?;
    let mut ring = Box::new([0u32; FRAME_BUF_LEN]);
    for (dst, c) in ring.iter_mut().zip(raw.chunks_exact(4)) {
        *dst = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
    }
    Some(ring)
}

/// All non-empty entries (pid != 0 with any frame data), stale ones included.
pub fn parse_apps(buf: &[u8]) -> Vec<RtssApp> {
    let Some(h) = parse_header(buf) else { return Vec::new() };
    (0..h.arr_size)
        .filter_map(|i| parse_app(entry_slice(buf, &h, i, ent::MIN_FULL)?, &h))
        .filter(|a| a.pid != 0 && (a.frames != 0 || a.frame_time_us != 0))
        .collect()
}

/// Entry choice: (1) the active game's PID, (2) the last foreground app if not shell noise,
/// (3) none. Never falls back to "most recently updated".
pub fn select_index(apps: &[RtssApp], game_pid: Option<u32>, last_fg_pid: u32) -> Option<usize> {
    if let Some(gp) = game_pid.filter(|&p| p != 0) {
        if let Some(i) = apps.iter().position(|a| a.pid == gp) {
            return Some(i);
        }
    }
    if last_fg_pid == 0 {
        return None;
    }
    apps.iter().position(|a| a.pid == last_fg_pid && !is_shell_noise(&a.exe))
}

/// Read-only, process-lifetime mapping of `RTSSSharedMemoryV2`.
pub struct RtssShm {
    map: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

// SAFETY: the mapping is a process-wide read-only view; all access is via copies under a lock.
unsafe impl Send for RtssShm {}

impl RtssShm {
    /// Opens the mapping when RTSS is running.
    pub fn open() -> Option<Self> {
        // SAFETY: read-only open; handle/view released in Drop.
        unsafe {
            let map = OpenFileMappingW(FILE_MAP_READ.0, false, w!("RTSSSharedMemoryV2")).ok()?;
            let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                let _ = CloseHandle(map);
                return None;
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let n = VirtualQuery(Some(view.Value.cast_const()), &mut info, size_of::<MEMORY_BASIC_INFORMATION>());
            if n == 0 || info.RegionSize < hdr::LEN {
                let _ = UnmapViewOfFile(view);
                let _ = CloseHandle(map);
                return None;
            }
            Some(Self { map, view, len: info.RegionSize })
        }
    }

    /// Whether the named mapping currently exists (RTSS running), without keeping it open.
    pub fn exists() -> bool {
        // SAFETY: open + immediate close.
        unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, w!("RTSSSharedMemoryV2")).map(|h| CloseHandle(h)).is_ok() }
    }

    /// Copies `len` bytes at `off` (clamped to the view).
    fn copy(&self, off: usize, len: usize) -> Vec<u8> {
        let end = off.saturating_add(len).min(self.len);
        if off >= end {
            return Vec::new();
        }
        let mut out = vec![0u8; end - off];
        // SAFETY: `off..end` lies inside the mapped region; volatile-ish copy of a racing writer
        // is fine because every consumer bounds-checks and tolerates torn values.
        unsafe { std::ptr::copy_nonoverlapping(self.view.Value.cast::<u8>().add(off), out.as_mut_ptr(), end - off) };
        out
    }

    pub fn header(&self) -> Option<RtssHeader> {
        parse_header(&self.copy(0, hdr::LEN))
    }

    /// Scalar fields of every live entry.
    pub fn apps(&self) -> (Option<RtssHeader>, Vec<RtssApp>) {
        let Some(h) = self.header() else { return (None, Vec::new()) };
        let apps = (0..h.arr_size)
            .filter_map(|i| {
                let off = h.arr_offset + i * h.entry_size;
                parse_app(&self.copy(off, ent::STAT_FRAMERATE_MAX + 4), &h)
            })
            .filter(|a| a.pid != 0 && (a.frames != 0 || a.frame_time_us != 0))
            .collect();
        (Some(h), apps)
    }

    /// Full entry (scalars + ring) for `pid`.
    pub fn entry_for(&self, h: &RtssHeader, pid: u32) -> Option<(RtssApp, Option<Box<[u32; FRAME_BUF_LEN]>>)> {
        (0..h.arr_size).find_map(|i| {
            let off = h.arr_offset + i * h.entry_size;
            if self.copy(off, 4) != pid.to_le_bytes() {
                return None;
            }
            let e = self.copy(off, h.entry_size.min(ent::MIN_FULL));
            let app = parse_app(&e, h)?;
            let ring = if app.has_ring { parse_ring(&e) } else { None };
            Some((app, ring))
        })
    }
}

impl Drop for RtssShm {
    fn drop(&mut self) {
        // SAFETY: view/handle came from a successful open and are released once.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.map);
        }
    }
}

static SHARED: Mutex<Option<RtssShm>> = Mutex::new(None);

/// Runs `f` on the process-wide mapping, (re)opening it only when missing or its signature is
/// no longer `'RTSS'`. `None` while RTSS is not running.
pub fn with_shm<R>(f: impl FnOnce(&RtssShm, RtssHeader) -> R) -> Option<R> {
    let mut g = SHARED.lock();
    let header = g.as_ref().and_then(RtssShm::header);
    let header = match header {
        Some(h) => h,
        None => {
            // Release the dead view first: our own handle would otherwise keep the old section alive.
            *g = None;
            *g = RtssShm::open();
            g.as_ref().and_then(RtssShm::header)?
        }
    };
    g.as_ref().map(|shm| f(shm, header))
}

/// `GetTickCount` clock used by RTSS's `dwTime0/1`.
pub fn now_ms() -> u32 {
    // SAFETY: plain call.
    unsafe { GetTickCount() }
}

/// What one feed poll produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FeedUpdate {
    pub pid: u32,
    pub exe: String,
    /// New frame times in µs, oldest first.
    pub frames: Vec<u32>,
    /// The feed restarted (new PID or `dwTime1` jump): consumers drop their history.
    pub reset: bool,
    /// Entry stale: keep the last stats, marked paused.
    pub paused: bool,
    pub live_fps: Option<f32>,
    pub frame_time_ms: Option<f32>,
    pub native: Option<RtssNative>,
    pub api: u16,
    pub x64: bool,
}

/// Incremental drain of one entry's `dwStatFrameTimeBuf` ring.
#[derive(Debug, Default)]
pub struct RtssFrameFeed {
    pid: u32,
    last_pos: u32,
    last_time1: u32,
    last_read: Option<Instant>,
    synced: bool,
}

impl RtssFrameFeed {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Forgets the tracked entry (e.g. RTSS closed).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Advances over `app` (+ its ring) at wall time `now` / RTSS tick `now_ms`.
    pub fn poll(&mut self, app: &RtssApp, ring: Option<&[u32; FRAME_BUF_LEN]>, now: Instant, now_ms: u32) -> FeedUpdate {
        let mut up = FeedUpdate {
            pid: app.pid,
            exe: app.exe.clone(),
            live_fps: app.live_fps(),
            frame_time_ms: app.frame_time_ms(),
            native: app.native(),
            api: (app.flags & 0xFFFF) as u16,
            x64: app.flags & 0x1_0000 != 0,
            ..Default::default()
        };
        let jumped = self.synced
            && (app.time1 < self.last_time1 || app.time1.wrapping_sub(self.last_time1) > TIME1_JUMP_MS);
        if app.is_stale(now_ms) && self.synced && self.pid == app.pid {
            up.paused = true;
            return up;
        }
        let elapsed = self.last_read.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
        let pos = app.buf_pos & (FRAME_BUF_LEN as u32 - 1);
        if !self.synced || self.pid != app.pid || jumped {
            up.reset = true;
        } else if let Some(ring) = ring {
            up.frames = drain(ring, self.last_pos, pos, app.buf_fps10, elapsed);
        }
        self.pid = app.pid;
        self.last_pos = pos;
        self.last_time1 = app.time1;
        self.last_read = Some(now);
        self.synced = true;
        up
    }
}

/// New frames between `last_pos` and `pos` (oldest first). When `buf_fps10 / 10 × elapsed`
/// reaches 1000 the ring may have wrapped, so the whole ring is taken (starting at `pos`).
pub fn drain(ring: &[u32; FRAME_BUF_LEN], last_pos: u32, pos: u32, buf_fps10: u32, elapsed_secs: f32) -> Vec<u32> {
    let mask = FRAME_BUF_LEN as u32 - 1;
    let (start, n) = if buf_fps10 as f32 / 10.0 * elapsed_secs >= 1000.0 {
        (pos & mask, FRAME_BUF_LEN as u32)
    } else {
        (last_pos & mask, pos.wrapping_sub(last_pos) & mask)
    };
    (0..n).map(|k| ring[((start + k) & mask) as usize]).filter(|&us| us > 0).collect()
}

/// RTSS entry tracker combining the shared mapping, selection and the frame feed.
#[derive(Debug, Default)]
pub struct RtssReader {
    feed: RtssFrameFeed,
    last: Option<FeedUpdate>,
    mapped: bool,
}

impl RtssReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a valid `RTSSSharedMemoryV2` mapping existed at the last [`RtssReader::tick`].
    pub fn mapped(&self) -> bool {
        self.mapped
    }

    /// One poll. `None` while RTSS is not running or no entry qualifies (selection §2.7). A stale
    /// entry returns the previous values with `paused = true`.
    pub fn tick(&mut self, game_pid: Option<u32>) -> Option<FeedUpdate> {
        let now = Instant::now();
        let now_ms = now_ms();
        let picked = with_shm(|shm, h| {
            let (_, apps) = shm.apps();
            let idx = select_index(&apps, game_pid, h.last_fg_pid)?;
            shm.entry_for(&h, apps[idx].pid)
        });
        self.mapped = picked.is_some();
        let picked = picked.flatten();
        let Some((app, ring)) = picked else {
            self.feed.clear();
            self.last = None;
            return None;
        };
        let mut up = self.feed.poll(&app, ring.as_deref(), now, now_ms);
        if up.paused {
            if let Some(prev) = &self.last {
                up.live_fps = prev.live_fps;
                up.frame_time_ms = prev.frame_time_ms;
                up.native = prev.native;
            }
        } else {
            self.last = Some(FeedUpdate { frames: Vec::new(), ..up.clone() });
        }
        Some(up)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};
    use std::time::Duration;

    /// `RTSS_SHARED_MEMORY_APP_ENTRY` v2.21 mirror. RTSS packs `LARGE_INTEGER`s on 4-byte
    /// boundaries, so 64-bit fields are `[u32; 2]` to keep `#[repr(C)]` alignment at 4.
    #[allow(dead_code)]
    #[repr(C)]
    struct AppEntryV221 {
        dw_process_id: u32,
        sz_name: [u8; 260],
        dw_flags: u32,
        dw_time0: u32,
        dw_time1: u32,
        dw_frames: u32,
        dw_frame_time: u32,
        dw_stat_flags: u32,
        dw_stat_time0: u32,
        dw_stat_time1: u32,
        dw_stat_frames: u32,
        dw_stat_count: u32,
        dw_stat_framerate_min: u32,
        dw_stat_framerate_avg: u32,
        dw_stat_framerate_max: u32,
        dw_osd_x: u32,
        dw_osd_y: u32,
        dw_osd_pixel: u32,
        dw_osd_color: u32,
        dw_osd_frame: u32,
        dw_screen_capture_flags: u32,
        sz_screen_capture_path: [u8; 260],
        dw_osd_bgnd_color: u32,
        dw_video_capture_flags: u32,
        sz_video_capture_path: [u8; 260],
        dw_video_framerate: u32,
        dw_video_framesize: u32,
        dw_video_format: u32,
        dw_video_quality: u32,
        dw_video_capture_threads: u32,
        dw_screen_capture_quality: u32,
        dw_screen_capture_threads: u32,
        dw_audio_capture_flags: u32,
        dw_video_capture_flags_ex: u32,
        dw_audio_capture_flags2: u32,
        dw_stat_frame_time_min: u32,
        dw_stat_frame_time_avg: u32,
        dw_stat_frame_time_max: u32,
        dw_stat_frame_time_count: u32,
        dw_stat_frame_time_buf: [u32; 1024],
        dw_stat_frame_time_buf_pos: u32,
        dw_stat_frame_time_buf_framerate: u32,
        qw_audio_capture_ptt_event_push: [u32; 2],
        qw_audio_capture_ptt_event_release: [u32; 2],
        qw_audio_capture_ptt_event_push2: [u32; 2],
        qw_audio_capture_ptt_event_release2: [u32; 2],
        qw_prerecord_size_limit: [u32; 2],
        dw_prerecord_time_limit: u32,
        qw_stat_total_time: [u32; 2],
        dw_stat_frame_time_low_buf: [u32; 1024],
        dw_stat_framerate_1dot0_percent_low: u32,
        dw_stat_framerate_0dot1_percent_low: u32,
        /// v2.14 – v2.21 fields AetherShell does not consume.
        tail: [u32; (0x3080 - 0x23E0) / 4],
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct HeaderV221 {
        dw_signature: u32,
        dw_version: u32,
        dw_app_entry_size: u32,
        dw_app_arr_offset: u32,
        dw_app_arr_size: u32,
        dw_osd_entry_size: u32,
        dw_osd_arr_offset: u32,
        dw_osd_arr_size: u32,
        dw_osd_frame: u32,
        dw_busy: u32,
        dw_desktop_video_capture_flags: u32,
        dw_desktop_video_capture_stat: [u32; 5],
        dw_last_foreground_app: u32,
        dw_last_foreground_app_process_id: u32,
    }

    #[test]
    fn v221_layout_matches_offsets() {
        type E = AppEntryV221;
        assert_eq!(size_of::<E>(), 0x3080);
        assert_eq!(size_of::<E>(), ent::V2_21_SIZE);
        let pairs = [
            (offset_of!(E, dw_process_id), ent::PROCESS_ID),
            (offset_of!(E, sz_name), ent::NAME),
            (offset_of!(E, dw_flags), ent::FLAGS),
            (offset_of!(E, dw_time0), ent::TIME0),
            (offset_of!(E, dw_time1), ent::TIME1),
            (offset_of!(E, dw_frames), ent::FRAMES),
            (offset_of!(E, dw_frame_time), ent::FRAME_TIME),
            (offset_of!(E, dw_stat_flags), ent::STAT_FLAGS),
            (offset_of!(E, dw_stat_count), ent::STAT_COUNT),
            (offset_of!(E, dw_stat_framerate_min), ent::STAT_FRAMERATE_MIN),
            (offset_of!(E, dw_stat_framerate_avg), ent::STAT_FRAMERATE_AVG),
            (offset_of!(E, dw_stat_framerate_max), ent::STAT_FRAMERATE_MAX),
            (offset_of!(E, dw_stat_frame_time_min), ent::STAT_FRAMETIME_MIN),
            (offset_of!(E, dw_stat_frame_time_avg), ent::STAT_FRAMETIME_AVG),
            (offset_of!(E, dw_stat_frame_time_max), ent::STAT_FRAMETIME_MAX),
            (offset_of!(E, dw_stat_frame_time_buf), ent::STAT_FRAMETIME_BUF),
            (offset_of!(E, dw_stat_frame_time_buf_pos), ent::STAT_FRAMETIME_BUF_POS),
            (offset_of!(E, dw_stat_frame_time_buf_framerate), ent::STAT_FRAMETIME_BUF_FRAMERATE),
            (offset_of!(E, qw_stat_total_time), ent::STAT_TOTAL_TIME),
            (offset_of!(E, dw_stat_framerate_1dot0_percent_low), ent::STAT_FRAMERATE_1_PCT_LOW),
            (offset_of!(E, dw_stat_framerate_0dot1_percent_low), ent::STAT_FRAMERATE_01_PCT_LOW),
            (offset_of!(E, tail), ent::MIN_FULL),
        ];
        for (i, (got, want)) in pairs.iter().enumerate() {
            assert_eq!(got, want, "field #{i}: 0x{got:X} != 0x{want:X}");
        }
        type H = HeaderV221;
        assert_eq!(offset_of!(H, dw_app_entry_size), hdr::APP_ENTRY_SIZE);
        assert_eq!(offset_of!(H, dw_app_arr_offset), hdr::APP_ARR_OFFSET);
        assert_eq!(offset_of!(H, dw_app_arr_size), hdr::APP_ARR_SIZE);
        assert_eq!(offset_of!(H, dw_last_foreground_app), hdr::LAST_FOREGROUND_APP);
        assert_eq!(offset_of!(H, dw_last_foreground_app_process_id), hdr::LAST_FOREGROUND_APP_PID);
        assert_eq!(size_of::<H>(), hdr::LEN);
    }

    fn put(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    struct Synth {
        pid: u32,
        name: &'static str,
        time1: u32,
        pos: u32,
        fps10: u32,
        ring: Vec<(usize, u32)>,
        stat_count: u32,
    }

    /// Header + 0x3080-byte entries, v2.21.
    fn shm(entries: &[Synth], last_fg_pid: u32) -> Vec<u8> {
        let (sz, arr) = (ent::V2_21_SIZE, 0x100usize);
        let mut buf = vec![0u8; arr + entries.len() * sz];
        for (off, v) in [
            (hdr::SIGNATURE, RTSS_SIG),
            (hdr::VERSION, 0x0002_0015),
            (hdr::APP_ENTRY_SIZE, sz as u32),
            (hdr::APP_ARR_OFFSET, arr as u32),
            (hdr::APP_ARR_SIZE, entries.len() as u32),
            (hdr::LAST_FOREGROUND_APP_PID, last_fg_pid),
        ] {
            put(&mut buf, off, v);
        }
        for (i, s) in entries.iter().enumerate() {
            let e = arr + i * sz;
            put(&mut buf, e + ent::PROCESS_ID, s.pid);
            buf[e + ent::NAME..e + ent::NAME + s.name.len()].copy_from_slice(s.name.as_bytes());
            for (off, v) in [
                (ent::FLAGS, 0x1_0009),
                (ent::TIME0, s.time1.saturating_sub(1000)),
                (ent::TIME1, s.time1),
                (ent::FRAMES, 120),
                (ent::FRAME_TIME, 8333),
                (ent::STAT_COUNT, s.stat_count),
                (ent::STAT_FRAMERATE_AVG, 1180),
                (ent::STAT_FRAMERATE_1_PCT_LOW, 960),
                (ent::STAT_FRAMERATE_01_PCT_LOW, 610),
                (ent::STAT_FRAMETIME_BUF_POS, s.pos),
                (ent::STAT_FRAMETIME_BUF_FRAMERATE, s.fps10),
            ] {
                put(&mut buf, e + off, v);
            }
            for &(idx, us) in &s.ring {
                put(&mut buf, e + ent::STAT_FRAMETIME_BUF + idx * 4, us);
            }
        }
        buf
    }

    fn synth(pid: u32, name: &'static str) -> Synth {
        Synth { pid, name, time1: 50_000, pos: 0, fps10: 1200, ring: Vec::new(), stat_count: 0 }
    }

    #[test]
    fn parses_synthetic_v221_entries() {
        let buf = shm(&[synth(42, r"C:\Games\GenshinImpact.exe"), synth(7, r"C:\x\aether-shell.exe")], 42);
        let h = parse_header(&buf).unwrap();
        assert_eq!((h.entry_size, h.arr_size, h.last_fg_pid), (0x3080, 2, 42));
        let apps = parse_apps(&buf);
        assert_eq!(apps.len(), 2);
        let g = &apps[0];
        assert_eq!((g.pid, g.exe.as_str(), g.buf_fps10, g.low1_10, g.low01_10), (42, "GenshinImpact.exe", 1200, 960, 610));
        assert!(g.has_ring && g.native().is_none());
        assert_eq!(g.live_fps(), Some(120.0));
        let mut dead = buf.clone();
        put(&mut dead, 0, 0xDEAD);
        assert!(parse_header(&dead).is_none() && parse_apps(&dead).is_empty());
        assert!(parse_apps(&buf[..0x40]).is_empty());
        // Native stats surface only while RTSS benchmark recording is on.
        let mut s = synth(1, "a.exe");
        s.stat_count = 5;
        let n = parse_apps(&shm(&[s], 0))[0].native().unwrap();
        assert_eq!((n.avg_fps, n.one_percent_low_fps, n.point_one_percent_low_fps), (118.0, 96.0, 61.0));
    }

    #[test]
    fn selection_priority_never_guesses() {
        let apps = parse_apps(&shm(
            &[synth(10, "Code.exe"), synth(20, "GenshinImpact.exe"), synth(30, "aether-shell.exe")],
            10,
        ));
        assert_eq!(select_index(&apps, Some(20), 10), Some(1), "active game wins");
        assert_eq!(select_index(&apps, Some(99), 10), Some(0), "else last foreground");
        assert_eq!(select_index(&apps, None, 30), None, "shell noise is never chosen");
        assert_eq!(select_index(&apps, None, 0), None, "no newest-dwTime1 fallback");
        assert_eq!(select_index(&apps, None, 77), None);
    }

    #[test]
    fn ring_drain_handles_wrap() {
        let mut ring = [0u32; FRAME_BUF_LEN];
        for (i, v) in ring.iter_mut().enumerate() {
            *v = 1000 + i as u32;
        }
        // Simple advance.
        assert_eq!(drain(&ring, 10, 13, 1200, 0.025), [1010, 1011, 1012]);
        // Wrap across the end: 1022, 1023, 0, 1.
        assert_eq!(drain(&ring, 1022, 2, 1200, 0.03), [2022, 2023, 1000, 1001]);
        // Monotonic positions mask identically.
        assert_eq!(drain(&ring, 1024 + 1022, 2048 + 2, 1200, 0.03).len(), 4);
        // Enough time for a full lap: take the whole ring oldest-first.
        let all = drain(&ring, 5, 5, 1200, 9.0);
        assert_eq!((all.len(), all[0], all[1023]), (1024, 1005, 1004));
        // No new frames.
        assert!(drain(&ring, 5, 5, 1200, 0.5).is_empty());
    }

    #[test]
    fn feed_resets_on_pid_change_and_time_jump_and_pauses_when_stale() {
        let h = |b: &[u8]| parse_header(b).unwrap();
        let entry = |s: Synth| {
            let b = shm(&[s], 0);
            let hd = h(&b);
            let e = &b[hd.arr_offset..];
            (parse_app(e, &hd).unwrap(), parse_ring(e).unwrap())
        };
        let mut feed = RtssFrameFeed::new();
        let t0 = Instant::now();
        let (a, r) = entry(Synth { pos: 100, ..synth(42, "g.exe") });
        let up = feed.poll(&a, Some(&r), t0, 50_100);
        assert!(up.reset && up.frames.is_empty());

        let mut s = Synth { pos: 103, time1: 51_000, ..synth(42, "g.exe") };
        s.ring = vec![(100, 8000), (101, 9000), (102, 120_000)];
        let (a, r) = entry(s);
        let up = feed.poll(&a, Some(&r), t0 + Duration::from_secs(1), 51_100);
        assert!(!up.reset && !up.paused);
        assert_eq!(up.frames, [8000, 9000, 120_000]);

        // Stale (now - dwTime1 > 2.5 s): paused, no frames, state kept.
        let (a, r) = entry(Synth { pos: 103, time1: 51_000, ..synth(42, "g.exe") });
        let up = feed.poll(&a, Some(&r), t0 + Duration::from_secs(5), 55_000);
        assert!(up.paused && up.frames.is_empty() && !up.reset);

        // dwTime1 jump restarts the feed.
        let (a, r) = entry(Synth { pos: 110, time1: 90_000, ..synth(42, "g.exe") });
        assert!(feed.poll(&a, Some(&r), t0 + Duration::from_secs(6), 90_050).reset);

        // PID change restarts the feed.
        let (a, r) = entry(Synth { pos: 112, time1: 90_500, ..synth(43, "h.exe") });
        let up = feed.poll(&a, Some(&r), t0 + Duration::from_secs(7), 90_600);
        assert!(up.reset && up.pid == 43 && feed.pid() == 43);
    }

    #[test]
    fn live_mapping_is_optional() {
        // Must not panic whether or not RTSS runs on the test machine.
        let mut r = RtssReader::new();
        let _ = r.tick(None);
        let _ = RtssShm::exists();
        let _ = with_shm(|s, _| s.apps().1.len());
    }
}
