//! End-to-end pipeline tests on a real file: a 2 s 320x240 30 fps H.264 + AAC MP4 is written
//! with the Media Foundation Sink Writer (through `mf_dyn`), then decoded by `MfSource` and
//! played by `Player`. Every frame is a flat grey whose level encodes its index, so seeks and
//! steps can be checked by pixel value. Machines without Media Foundation or its H.264 / AAC
//! encoders skip (never fake); machines without an audio device play on the system clock.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aether_video::mf_dyn::{self, MfSession};
use aether_video::source::{ComApartment, MfSource};
use aether_video::{OpenError, Player, PlayerState};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, MFAudioFormat_AAC, MFAudioFormat_PCM, MFMediaType_Audio, MFMediaType_Video, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
};

const W: u32 = 320;
const H: u32 = 240;
const FPS: u64 = 30;
const FRAMES: u64 = 60;
const SR: u32 = 48_000;

/// Luma of frame `i` (video range).
fn luma(i: u64) -> u8 {
    (16 + i * 3) as u8
}

/// Expected decoded grey of frame `i` (BT.601 video range to full range).
fn grey(i: u64) -> f64 {
    (f64::from(luma(i)) - 16.0) * 255.0 / 219.0
}

fn video_type(subtype: &windows::core::GUID) -> windows::core::Result<IMFMediaType> {
    let t = mf_dyn::create_media_type()?;
    // SAFETY: COM calls on a live media type.
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(W) << 32) | u64::from(H))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (FPS << 32) | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    }
    Ok(t)
}

fn audio_type(subtype: &windows::core::GUID, avg_bytes: u32) -> windows::core::Result<IMFMediaType> {
    let t = mf_dyn::create_media_type()?;
    // SAFETY: COM calls on a live media type.
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SR)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes)?;
        if *subtype == MFAudioFormat_PCM {
            t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        }
    }
    Ok(t)
}

fn sample(bytes: &[u8], time_hns: i64, dur_hns: i64) -> windows::core::Result<windows::Win32::Media::MediaFoundation::IMFSample> {
    let buf = mf_dyn::create_memory_buffer(bytes.len() as u32)?;
    let s = mf_dyn::create_sample()?;
    // SAFETY: the buffer holds `bytes.len()` writable bytes between Lock and Unlock.
    unsafe {
        let mut p = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        buf.Unlock()?;
        buf.SetCurrentLength(bytes.len() as u32)?;
        s.AddBuffer(&buf)?;
        s.SetSampleTime(time_hns)?;
        s.SetSampleDuration(dur_hns)?;
    }
    Ok(s)
}

/// Writes the test clip; `Err` when this machine lacks the encoders.
fn write_clip(path: &Path) -> windows::core::Result<()> {
    let _com = ComApartment::mta();
    let _mf = MfSession::startup()?;
    let writer = mf_dyn::create_sink_writer_from_url(path.as_os_str(), None)?;
    let vout = video_type(&MFVideoFormat_H264)?;
    let vin = video_type(&MFVideoFormat_NV12)?;
    let aout = audio_type(&MFAudioFormat_AAC, 16_000)?;
    let ain = audio_type(&MFAudioFormat_PCM, SR * 4)?;
    let frame_hns = 10_000_000 / FPS as i64;
    // SAFETY: COM calls on the writer and media types created above, on this thread.
    unsafe {
        vout.SetUINT32(&MF_MT_AVG_BITRATE, 1_000_000)?;
        vin.SetUINT32(&MF_MT_DEFAULT_STRIDE, W)?;
        let vs = writer.AddStream(&vout)?;
        writer.SetInputMediaType(vs, &vin, None)?;
        let a_s = writer.AddStream(&aout)?;
        writer.SetInputMediaType(a_s, &ain, None)?;
        writer.BeginWriting()?;
        let (wu, hu) = (W as usize, H as usize);
        let per_frame = (SR as u64 / FPS) as usize;
        for i in 0..FRAMES {
            let mut nv12 = vec![luma(i); wu * hu];
            nv12.extend(std::iter::repeat_n(128u8, wu * hu / 2));
            writer.WriteSample(vs, &sample(&nv12, i as i64 * frame_hns, frame_hns)?)?;
            let mut pcm = Vec::with_capacity(per_frame * 4);
            for k in 0..per_frame {
                let n = i as usize * per_frame + k;
                let v = (0.3 * (2.0 * std::f64::consts::PI * 440.0 * n as f64 / f64::from(SR)).sin() * 32767.0) as i16;
                pcm.extend_from_slice(&v.to_le_bytes());
                pcm.extend_from_slice(&v.to_le_bytes());
            }
            writer.WriteSample(a_s, &sample(&pcm, i as i64 * frame_hns, frame_hns)?)?;
        }
        writer.Finalize()?;
    }
    Ok(())
}

struct Clip(PathBuf);

impl Drop for Clip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn clip(tag: &str) -> Option<Clip> {
    if !mf_dyn::mf_available() {
        eprintln!("{tag}: Media Foundation is not installed; skipped");
        return None;
    }
    let path = std::env::temp_dir().join(format!("aether-video-pipeline-{tag}-{}.mp4", std::process::id()));
    let c = Clip(path);
    match write_clip(&c.0) {
        Ok(()) => Some(c),
        Err(e) => {
            eprintln!("{tag}: no H.264 / AAC encoder ({e}); skipped");
            None
        }
    }
}

fn mean_grey(bgra: &[u8]) -> f64 {
    let px = bgra.chunks_exact(4);
    let n = px.len() as f64;
    px.map(|p| f64::from(p[1])).sum::<f64>() / n
}

fn wait_until(ms: u64, f: impl Fn() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(ms) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    f()
}

#[test]
fn bad_files_fail_with_plain_messages() {
    let dir = std::env::temp_dir();
    assert_eq!(Player::open(&dir.join("aether-video-no-such-file.mp4"), (640, 360)).unwrap_err(), OpenError::not_found());
    assert_eq!(Player::open(&dir, (640, 360)).unwrap_err(), OpenError::not_found());
    let bogus = dir.join(format!("aether-video-bogus-{}.mp4", std::process::id()));
    std::fs::write(&bogus, b"\0\0\0\x18ftypisomnot a real movie at all").unwrap();
    let t = Instant::now();
    let e = Player::open(&bogus, (640, 360)).unwrap_err();
    let _ = std::fs::remove_file(&bogus);
    assert!(t.elapsed() < Duration::from_secs(10));
    assert!(!e.message.contains("0x") && !e.message.contains("HRESULT") && e.message.ends_with('.'), "{e}");
    let _com = ComApartment::mta();
    assert_eq!(MfSource::open(&dir.join("aether-video-no-such-file.mkv"), (0, 0)).unwrap_err(), OpenError::not_found());
}

#[test]
fn source_decodes_scaled_bgra_audio_and_seeks() {
    let Some(c) = clip("source") else { return };
    let _com = ComApartment::mta();
    let mut src = MfSource::open(&c.0, (160, 160)).expect("open");
    let info = src.info().clone();
    assert_eq!(info.native, (W, H));
    assert_eq!(info.codec_name, "H.264");
    assert!((info.fps - 30.0).abs() < 0.1, "{}", info.fps);
    assert!((1_900..=2_100).contains(&info.duration_ms), "{}", info.duration_ms);
    let a = info.audio.expect("AAC decodes to float");
    assert_eq!((a.sample_rate, a.channels), (SR, 2));
    assert_eq!(src.output_size(), (160, 120), "min(native, client), aspect kept");

    let f = src.read_video().unwrap().expect("frame 0");
    assert_eq!((f.width, f.height, f.bgra.len()), (160, 120, 160 * 120 * 4));
    assert!(f.pts_ms.abs() < 1.0);
    assert!(f.bgra.chunks_exact(4).all(|p| p[3] == 0xFF), "opaque");
    assert!((mean_grey(&f.bgra) - grey(0)).abs() < 12.0, "{}", mean_grey(&f.bgra));
    let mut count = 1;
    let mut last = f.pts_ms;
    while let Some(f) = src.read_video().unwrap() {
        assert!(f.pts_ms > last, "increasing pts");
        last = f.pts_ms;
        count += 1;
    }
    assert_eq!(count, FRAMES);
    let p = src.read_audio().unwrap().expect("audio");
    assert!(!p.data.is_empty() && p.data.len() % 2 == 0 && p.data.iter().all(|v| v.is_finite() && v.abs() <= 1.0));

    src.seek(1_000).unwrap();
    let f = src.read_video().unwrap().expect("after seek");
    assert!(f.pts_ms <= 1_000.5, "lands on a keyframe at or before the target: {}", f.pts_ms);
    assert!(src.set_client_size((4_000, 4_000)));
    assert_eq!(src.output_size(), (W, H), "never upscaled");
    let f = src.read_video().unwrap().expect("frame at the new size");
    assert_eq!((f.width, f.height), (W, H));
    let i = (f.pts_ms / (1000.0 / FPS as f64)).round() as u64;
    assert!((mean_grey(&f.bgra) - grey(i)).abs() < 12.0);
}

#[test]
fn player_preroll_seek_step_play_rate_and_end() {
    let Some(c) = clip("player") else { return };
    let t = Instant::now();
    let p = Player::open(&c.0, (320, 240)).expect("open");
    assert!(t.elapsed() < Duration::from_secs(5), "open is quick");
    let info = p.info();
    assert_eq!((info.width, info.height, info.has_audio, info.codec_name.as_str()), (W, H, true, "H.264"));
    assert_eq!(p.state(), PlayerState::Paused, "paused on the first frame");
    let f0 = p.poll_frame().expect("frame 0 is ready when open returns");
    assert_eq!((f0.width, f0.height, f0.stride, f0.pts_ms), (W, H, W * 4, 0));
    assert!(p.poll_frame().is_none(), "handed out once");
    assert_eq!(p.latest_frame().unwrap().gen, f0.gen);
    assert_eq!(p.position_ms(), 0);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(p.position_ms(), 0, "paused holds");

    // Accurate seek lands on the frame containing the target.
    p.seek(1_010, true);
    assert_eq!(p.position_ms(), 1_010);
    assert!(wait_until(3_000, || p.latest_frame().is_some_and(|f| f.pts_ms == 1_000)), "frame 30");
    let f = p.latest_frame().unwrap();
    assert!((mean_grey(&f.bgra) - grey(30)).abs() < 12.0, "{} vs {}", mean_grey(&f.bgra), grey(30));
    assert_eq!(p.state(), PlayerState::Paused);

    // Frame step forward and back.
    p.step(1);
    assert!(wait_until(3_000, || p.latest_frame().is_some_and(|f| f.pts_ms == 1_033)), "step +1");
    p.step(-1);
    assert!(wait_until(3_000, || p.latest_frame().is_some_and(|f| f.pts_ms == 1_000)), "step -1");
    assert_eq!(p.state(), PlayerState::Paused, "stepping pauses");

    // Keyframe seek lands at or before the target.
    p.seek(1_500, false);
    assert!(wait_until(3_000, || p.latest_frame().is_some_and(|f| f.pts_ms != 1_000)));
    assert!(p.latest_frame().unwrap().pts_ms <= 1_500);

    // Play: the clock and frames advance; pause holds.
    p.seek(0, true);
    assert!(wait_until(3_000, || p.latest_frame().is_some_and(|f| f.pts_ms == 0)));
    let g0 = p.latest_frame().unwrap().gen;
    p.play();
    assert_eq!(p.state(), PlayerState::Playing);
    std::thread::sleep(Duration::from_millis(600));
    let pos = p.position_ms();
    assert!((300..=900).contains(&pos), "position after 600 ms: {pos}");
    let f = p.latest_frame().unwrap();
    assert!(f.gen > g0 && f.pts_ms > 200, "frames advance: {}", f.pts_ms);
    assert!((f.pts_ms as i64 - p.position_ms() as i64).abs() < 120, "A/V in step");
    p.pause();
    let held = p.position_ms();
    std::thread::sleep(Duration::from_millis(200));
    assert!(p.position_ms().abs_diff(held) <= 1, "paused holds");

    // 2x to the end.
    p.set_rate(2.0);
    assert_eq!(p.rate(), 2.0);
    p.set_volume(0.0);
    p.set_muted(true);
    p.play();
    assert!(wait_until(4_000, || p.state() == PlayerState::Ended), "reaches the end at 2x");
    assert_eq!(p.position_ms(), info.duration_ms);
    let last = p.latest_frame().unwrap();
    assert!(last.pts_ms >= 1_900, "the last frame stays on screen: {}", last.pts_ms);
    p.play();
    assert_eq!(p.state(), PlayerState::Playing);
    assert!(wait_until(2_000, || p.latest_frame().is_some_and(|f| f.pts_ms < 500)), "play at the end restarts");
    p.pause();

    // Resize: re-targeted after the debounce, never upscaled.
    p.set_client_size(100, 100);
    std::thread::sleep(Duration::from_millis(300));
    let small = (0..8).any(|_| {
        p.step(1);
        wait_until(1_000, || p.latest_frame().is_some_and(|f| f.width == 100 && f.height <= 75))
    });
    assert!(small, "frames shrink to the client: {:?}", p.latest_frame());

    let t = Instant::now();
    drop(p);
    assert!(t.elapsed() < Duration::from_secs(2), "teardown never hangs");
}
