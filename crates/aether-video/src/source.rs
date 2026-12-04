//! Media Foundation Source Reader, software only.
//!
//! The reader is created with `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS = 0`, no
//! `MF_SOURCE_READER_D3D_MANAGER`, and `MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING = 1`,
//! so the software video processor converts and scales: video comes out as `RGB32` at
//! min(native display size, client px) (even dimensions), which this module repacks as top-down
//! BGRA with alpha 255 and a `width * 4` stride whatever the source stride sign. Audio comes out
//! as interleaved float PCM at the native rate and channel count. Only the first video and the
//! first audio stream are selected. Every flat MF call goes through [`crate::mf_dyn`].
//!
//! The reader is not thread-safe in `windows-rs` terms (`!Send`): create and use an
//! [`MfSource`] on one thread (the player's decode thread) inside a [`ComApartment`].

use std::marker::PhantomData;
use std::path::Path;
use std::sync::Arc;

use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Foundation::{E_FAIL, E_UNEXPECTED};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFMediaType, IMFSample, IMFSourceReader, MFAudioFormat_Float, MFMediaType_Audio, MFMediaType_Video,
    MFVideoFormat_MPEG2, MFVideoFormat_RGB32, MFVideoInterlace_Progressive, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_PD_DURATION, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VT_I8, VT_UI8};

use crate::audio::AudioFormat;
use crate::mf_dyn::{self, MfSession};
use crate::player::{output_size, OpenError};

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const FIRST_AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const MEDIASOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;

/// `CoInitializeEx(COINIT_MULTITHREADED)` for the calling thread, balanced on drop (only when it
/// succeeded). Thread-affine.
#[derive(Debug)]
pub struct ComApartment {
    initialized: bool,
    _thread_bound: PhantomData<*const ()>,
}

impl ComApartment {
    pub fn mta() -> Self {
        // SAFETY: balanced by `Drop` on this (non-Send) guard's thread when it succeeded.
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        Self { initialized, _thread_bound: PhantomData }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: balances the successful CoInitializeEx above on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Container and stream facts.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceInfo {
    /// Coded size in pixels.
    pub native: (u32, u32),
    /// Size with the pixel aspect ratio applied (what [`output_size`] fits).
    pub display: (u32, u32),
    /// `0` when unknown.
    pub duration_ms: u64,
    pub fps: f32,
    /// Display name of the video codec (`H.264`, `HEVC`, ...).
    pub codec_name: String,
    /// The FourCC of the video subtype when it is one (`H264`, `HEVC`, ...).
    pub fourcc: Option<String>,
    /// Decoded audio format when the first audio stream decodes.
    pub audio: Option<AudioFormat>,
}

/// One decoded video frame: top-down BGRA, alpha 255, `width * 4` stride.
#[derive(Clone)]
pub struct VideoFrame {
    pub pts_ms: f64,
    pub dur_ms: f64,
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
}

impl std::fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoFrame")
            .field("pts_ms", &self.pts_ms)
            .field("dur_ms", &self.dur_ms)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

/// One decoded audio buffer (interleaved `f32`).
#[derive(Debug, Clone)]
pub struct AudioPacket {
    pub pts_ms: f64,
    pub data: Vec<f32>,
}

/// FourCC text of a `{XXXXXXXX-0000-0010-8000-00AA00389B71}` subtype.
pub fn fourcc(subtype: &GUID) -> Option<String> {
    const TAIL: [u8; 8] = [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71];
    if subtype.data2 != 0 || subtype.data3 != 0x0010 || subtype.data4 != TAIL {
        return None;
    }
    let b = subtype.data1.to_le_bytes();
    b.iter().all(|c| c.is_ascii_graphic() || *c == b' ').then(|| String::from_utf8_lossy(&b).trim().to_string())
}

/// Display name of a video subtype.
pub fn codec_name(subtype: &GUID) -> String {
    if *subtype == MFVideoFormat_MPEG2 {
        return "MPEG-2".into();
    }
    let Some(cc) = fourcc(subtype) else {
        // D3DFORMAT-style subtypes (RGB24, RGB32, ...) carry a small number instead of a FourCC.
        return if subtype.data1 < 0x100 { "Uncompressed".into() } else { "Unknown".into() };
    };
    match cc.to_ascii_uppercase().as_str() {
        "H264" | "AVC1" | "X264" => "H.264",
        "HEVC" | "H265" | "HVC1" | "HEV1" | "HEVS" => "HEVC",
        "AV01" => "AV1",
        "VP90" | "VP09" => "VP9",
        "VP80" | "VP08" => "VP8",
        "WVC1" => "VC-1",
        "WMV3" => "Windows Media Video 9",
        "WMV1" | "WMV2" => "Windows Media Video",
        "MP4V" | "M4S2" | "MP43" | "DIVX" | "XVID" | "FMP4" | "DX50" => "MPEG-4 Part 2",
        "MJPG" => "Motion JPEG",
        "MPG1" => "MPEG-1",
        "NV12" | "YUY2" | "I420" | "IYUV" | "YV12" | "UYVY" | "P010" | "AYUV" => "Uncompressed",
        _ => return cc,
    }
    .into()
}

/// Packs `h` rows of `w` RGB32 pixels into `dst` (top-down, alpha 255, `w * 4` stride).
/// `first` is the offset in `src` of the top row and `pitch` the signed distance between rows.
pub fn pack_bgra(dst: &mut [u8], src: &[u8], first: usize, pitch: isize, w: usize, h: usize) -> bool {
    let row = w * 4;
    if dst.len() < row * h {
        return false;
    }
    for y in 0..h {
        let Some(start) = (first as isize).checked_add(pitch * y as isize).filter(|s| *s >= 0).map(|s| s as usize) else {
            return false;
        };
        let Some(s) = src.get(start..start + row) else { return false };
        for (d, s) in dst[y * row..(y + 1) * row].chunks_exact_mut(4).zip(s.chunks_exact(4)) {
            d[..3].copy_from_slice(&s[..3]);
            d[3] = 0xFF;
        }
    }
    true
}

fn hi_lo(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

fn plain(hr: HRESULT, codec: Option<&str>) -> OpenError {
    OpenError::from_hresult(hr, codec)
}

/// A software Media Foundation source.
pub struct MfSource {
    // Field order matters: the reader is released before Media Foundation shuts down.
    reader: IMFSourceReader,
    info: SourceInfo,
    out: (u32, u32),
    stride: i32,
    _mf: MfSession,
}

impl std::fmt::Debug for MfSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MfSource").field("info", &self.info).field("out", &self.out).finish()
    }
}

impl MfSource {
    /// Opens `path` with frames at min(native, `client`) pixels. Call on a COM thread.
    pub fn open(path: &Path, client: (u32, u32)) -> Result<Self, OpenError> {
        match std::fs::metadata(path) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(OpenError::not_found()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Err(OpenError::unreadable()),
            Err(_) => return Err(OpenError::not_found()),
        }
        if !mf_dyn::mf_available() {
            return Err(OpenError::other(
                "Video playback isn't installed on this PC. Add the Media Feature Pack in Optional features.",
            ));
        }
        let mf = MfSession::startup().map_err(|e| plain(e.code(), None))?;
        let attrs = mf_dyn::create_attributes(2).map_err(|e| plain(e.code(), None))?;
        // SAFETY: COM calls on a live attribute store.
        unsafe {
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0).map_err(|e| plain(e.code(), None))?;
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).map_err(|e| plain(e.code(), None))?;
        }
        let reader = mf_dyn::create_source_reader_from_url(path.as_os_str(), Some(&attrs)).map_err(|e| plain(e.code(), None))?;
        // SAFETY (all blocks below): COM calls on the reader created above, on this thread.
        let native = unsafe {
            let _ = reader.SetStreamSelection(ALL_STREAMS, false);
            if reader.SetStreamSelection(FIRST_VIDEO, true).is_err() {
                return Err(OpenError::other("This file has no video."));
            }
            reader.GetNativeMediaType(FIRST_VIDEO, 0).map_err(|e| plain(e.code(), None))?
        };
        let subtype = unsafe { native.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        let codec = codec_name(&subtype);
        let (w, h) = hi_lo(unsafe { native.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(0));
        let fps = match hi_lo(unsafe { native.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(0)) {
            (n, d) if n > 0 && d > 0 => (f64::from(n) / f64::from(d)) as f32,
            _ => 0.0,
        };
        let (pn, pd) = match hi_lo(unsafe { native.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO) }.unwrap_or(0)) {
            (n, d) if n > 0 && d > 0 => (n, d),
            _ => (1, 1),
        };
        let display = ((((u64::from(w) * u64::from(pn)) as f64 / f64::from(pd)).round() as u32).max(1), h.max(1));
        let duration_ms = unsafe { reader.GetPresentationAttribute(MEDIASOURCE, &MF_PD_DURATION) }
            .ok()
            .and_then(|pv| {
                // SAFETY: reading the tagged union by its tag; VT_UI8 owns no memory.
                unsafe {
                    let v = &pv.Anonymous.Anonymous;
                    (v.vt == VT_UI8).then(|| v.Anonymous.uhVal / 10_000)
                }
            })
            .unwrap_or(0);
        let mut src = Self {
            reader,
            info: SourceInfo {
                native: (w, h),
                display,
                duration_ms,
                fps,
                codec_name: codec.clone(),
                fourcc: fourcc(&subtype),
                audio: None,
            },
            out: (0, 0),
            stride: 0,
            _mf: mf,
        };
        if w == 0 || h == 0 {
            return Err(OpenError::unsupported_format());
        }
        let target = src.target_size(client);
        if let Err(hr) = src.set_video_type(target) {
            if target == display || src.set_video_type((w, h)).is_err() {
                return Err(plain(hr, Some(&codec)));
            }
        }
        src.info.audio = src.select_audio();
        Ok(src)
    }

    pub fn info(&self) -> &SourceInfo {
        &self.info
    }

    /// Current frame size.
    pub fn output_size(&self) -> (u32, u32) {
        self.out
    }

    /// The frame size for a client area: [`output_size`] of the display size, even dimensions.
    pub fn target_size(&self, client: (u32, u32)) -> (u32, u32) {
        let (w, h) = output_size(self.info.display, client);
        ((w & !1).max(2), (h & !1).max(2))
    }

    /// Re-targets the video processor for a new client size. `true` when the size changed.
    pub fn set_client_size(&mut self, client: (u32, u32)) -> bool {
        let t = self.target_size(client);
        t != self.out && self.set_video_type(t).is_ok()
    }

    fn set_video_type(&mut self, (w, h): (u32, u32)) -> Result<(), HRESULT> {
        let mt: IMFMediaType = mf_dyn::create_media_type().map_err(|e| e.code())?;
        // SAFETY: COM calls on live objects on this thread.
        unsafe {
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.code())?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|e| e.code())?;
            mt.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(w) << 32) | u64::from(h)).map_err(|e| e.code())?;
            mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1).map_err(|e| e.code())?;
            mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| e.code())?;
            self.reader.SetCurrentMediaType(FIRST_VIDEO, None, &mt).map_err(|e| e.code())?;
        }
        self.refresh_video()
    }

    fn refresh_video(&mut self) -> Result<(), HRESULT> {
        // SAFETY: COM calls on the reader on this thread.
        let cur = unsafe { self.reader.GetCurrentMediaType(FIRST_VIDEO) }.map_err(|e| e.code())?;
        let (w, h) = hi_lo(unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE) }.map_err(|e| e.code())?);
        if w == 0 || h == 0 {
            return Err(E_UNEXPECTED);
        }
        self.out = (w, h);
        self.stride = unsafe { cur.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.map_or((w * 4) as i32, |s| s as i32);
        Ok(())
    }

    fn select_audio(&mut self) -> Option<AudioFormat> {
        // SAFETY: COM calls on the reader on this thread.
        unsafe {
            self.reader.SetStreamSelection(FIRST_AUDIO, true).ok()?;
            let r = (|| {
                let mt = mf_dyn::create_media_type().ok()?;
                mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ok()?;
                mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).ok()?;
                self.reader.SetCurrentMediaType(FIRST_AUDIO, None, &mt).ok()?;
                let cur = self.reader.GetCurrentMediaType(FIRST_AUDIO).ok()?;
                let sample_rate = cur.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok()?;
                let channels = cur.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok()?;
                (sample_rate > 0 && (1..=32).contains(&channels))
                    .then_some(AudioFormat { sample_rate, channels: channels as u16 })
            })();
            if r.is_none() {
                // No decoder for this audio codec: play the video silently.
                let _ = self.reader.SetStreamSelection(FIRST_AUDIO, false);
            }
            r
        }
    }

    /// Deselects the audio stream (no output device), so the reader stops buffering it.
    pub fn disable_audio(&mut self) {
        if self.info.audio.take().is_some() {
            // SAFETY: COM call on the reader on this thread.
            let _ = unsafe { self.reader.SetStreamSelection(FIRST_AUDIO, false) };
        }
    }

    /// Next sample of `stream`; `Ok(None)` at the end of the stream.
    fn read(&mut self, stream: u32) -> Result<Option<(i64, IMFSample)>, HRESULT> {
        loop {
            let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
            // SAFETY: COM call on the reader on this thread; valid out-pointers.
            unsafe { self.reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)) }
                .map_err(|e| e.code())?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(E_FAIL);
            }
            if stream == FIRST_VIDEO && flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.refresh_video()?;
            }
            if let Some(s) = sample {
                return Ok(Some((ts, s)));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            // A stream tick (gap) or an empty read: read again.
        }
    }

    /// Next video frame; `Ok(None)` at the end of the stream.
    pub fn read_video(&mut self) -> Result<Option<VideoFrame>, HRESULT> {
        let Some((ts, sample)) = self.read(FIRST_VIDEO)? else { return Ok(None) };
        let (w, h) = self.out;
        let (wu, hu) = (w as usize, h as usize);
        let fd = crate::sync::frame_ms(self.info.fps);
        // SAFETY: COM calls on the sample and its buffer on this thread; locked memory is only
        // read between Lock and Unlock, within the reported length.
        let bgra = unsafe {
            let dur = sample.GetSampleDuration().map_or(fd, |d| if d > 0 { d as f64 / 10_000.0 } else { fd });
            let buf = sample.ConvertToContiguousBuffer().map_err(|e| e.code())?;
            let mut dst: Arc<[u8]> = std::iter::repeat_n(0u8, wu * hu * 4).collect();
            let d = Arc::get_mut(&mut dst).ok_or(E_UNEXPECTED)?;
            let row = wu * 4;
            let mut done = None;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                let mut scan0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                if b2.Lock2D(&mut scan0, &mut pitch).is_ok() {
                    // `scan0` is the top row as presented; `pitch` is negative for bottom-up.
                    let abs = pitch.unsigned_abs() as usize;
                    let ok = !scan0.is_null() && abs >= row && {
                        let above = abs * hu.saturating_sub(1);
                        let (base, first) = if pitch < 0 { (scan0.sub(above).cast_const(), above) } else { (scan0.cast_const(), 0) };
                        let src = std::slice::from_raw_parts(base, above + row);
                        pack_bgra(d, src, first, pitch as isize, wu, hu)
                    };
                    let _ = b2.Unlock2D();
                    done = Some(ok);
                }
            }
            let ok = match done {
                Some(ok) => ok,
                None => {
                    let mut p = std::ptr::null_mut();
                    let mut len = 0u32;
                    buf.Lock(&mut p, None, Some(&mut len)).map_err(|e| e.code())?;
                    let src = std::slice::from_raw_parts(p, len as usize);
                    let s = self.stride as isize;
                    let first = if s < 0 { s.unsigned_abs() * hu.saturating_sub(1) } else { 0 };
                    let ok = pack_bgra(d, src, first, s, wu, hu);
                    let _ = buf.Unlock();
                    ok
                }
            };
            if !ok {
                return Err(E_UNEXPECTED);
            }
            (dst, dur)
        };
        let (bgra, dur_ms) = bgra;
        Ok(Some(VideoFrame { pts_ms: ts as f64 / 10_000.0, dur_ms, width: w, height: h, bgra }))
    }

    /// Next audio buffer; `Ok(None)` at the end of the stream or without audio.
    pub fn read_audio(&mut self) -> Result<Option<AudioPacket>, HRESULT> {
        if self.info.audio.is_none() {
            return Ok(None);
        }
        let Some((ts, sample)) = self.read(FIRST_AUDIO)? else { return Ok(None) };
        // SAFETY: COM calls on this thread; locked memory read within its length.
        let data = unsafe {
            let buf = sample.ConvertToContiguousBuffer().map_err(|e| e.code())?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut p, None, Some(&mut len)).map_err(|e| e.code())?;
            let bytes = std::slice::from_raw_parts(p, len as usize);
            let v: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            let _ = buf.Unlock();
            v
        };
        Ok(Some(AudioPacket { pts_ms: ts as f64 / 10_000.0, data }))
    }

    /// `SetCurrentPosition(GUID_NULL, VT_I8 100 ns)`: lands on the keyframe at or before `ms`.
    pub fn seek(&mut self, ms: u64) -> Result<(), HRESULT> {
        let mut pv = PROPVARIANT::default();
        // SAFETY: writes the VT_I8 member of a zeroed PROPVARIANT; COM call on this thread.
        unsafe {
            let v = &mut *pv.Anonymous.Anonymous;
            v.vt = VT_I8;
            v.Anonymous.hVal = (ms.min(i64::MAX as u64 / 10_000) as i64) * 10_000;
            self.reader.SetCurrentPosition(&GUID::zeroed(), &pv).map_err(|e| e.code())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::MediaFoundation::{MFAudioFormat_PCM, MFVideoFormat_H264, MFVideoFormat_RGB24};

    #[test]
    fn codec_names_and_fourcc() {
        assert_eq!(fourcc(&MFVideoFormat_H264).as_deref(), Some("H264"));
        assert_eq!(codec_name(&MFVideoFormat_H264), "H.264");
        assert_eq!(codec_name(&MFVideoFormat_MPEG2), "MPEG-2");
        assert_eq!(codec_name(&MFVideoFormat_RGB24), "Uncompressed");
        assert_eq!(fourcc(&MFVideoFormat_RGB24), None);
        let cc = |s: &[u8; 4]| GUID::from_values(u32::from_le_bytes(*s), 0, 0x10, [0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
        assert_eq!(codec_name(&cc(b"HEVC")), "HEVC");
        assert_eq!(codec_name(&cc(b"hvc1")), "HEVC");
        assert_eq!(codec_name(&cc(b"AV01")), "AV1");
        assert_eq!(codec_name(&cc(b"VP90")), "VP9");
        assert_eq!(codec_name(&cc(b"RV40")), "RV40");
        assert_eq!(codec_name(&GUID::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0)), "Unknown");
        let _ = MFAudioFormat_PCM;
        // The codec name drives the plain error and its Store link.
        let e = OpenError::from_hresult(E_FAIL, Some(&codec_name(&cc(b"HEVC"))));
        assert_eq!(e.store_pid, Some(crate::player::store_pid::HEVC));
    }

    #[test]
    fn packs_top_down_and_bottom_up_with_opaque_alpha() {
        // 2x2 image, source pitch 12 (4 bytes padding), alpha bytes 0.
        let mut src = vec![0u8; 24];
        for (i, px) in [[1, 2, 3], [4, 5, 6], [7, 8, 9], [10, 11, 12]].iter().enumerate() {
            let (y, x) = (i / 2, i % 2);
            src[y * 12 + x * 4..y * 12 + x * 4 + 3].copy_from_slice(px);
        }
        let mut dst = vec![0u8; 16];
        assert!(pack_bgra(&mut dst, &src, 0, 12, 2, 2));
        assert_eq!(dst, [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
        // Bottom-up: the top row is stored last.
        assert!(pack_bgra(&mut dst, &src, 12, -12, 2, 2));
        assert_eq!(dst, [7, 8, 9, 255, 10, 11, 12, 255, 1, 2, 3, 255, 4, 5, 6, 255]);
        // Out-of-range sources are rejected, never read past the end.
        assert!(!pack_bgra(&mut dst, &src, 0, 24, 2, 2));
        assert!(!pack_bgra(&mut dst, &src, 0, -12, 2, 2));
        assert!(!pack_bgra(&mut dst[..8], &src, 0, 12, 2, 2));
    }

    #[test]
    fn com_apartment_balances() {
        std::thread::spawn(|| {
            let a = ComApartment::mta();
            let b = ComApartment::mta();
            assert!(a.initialized && b.initialized);
        })
        .join()
        .unwrap();
    }
}
