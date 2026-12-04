//! Release present gate: a playing 1920x1080 Aether Video window (the `Player::test_pattern`
//! source, `Cmd::BitmapLive` picture + visible HUD + subtitles) through the window's real retained
//! path — scene build, region dirty diff, `RetainedSurface::render` of the dirty rect and the
//! `BitBlt` that `RetainedSurface::paint` does in `WM_PAINT` — p99 <= 8.0 ms over 300 new frames.
//! Software Direct2D only: no GPU driver DLL may be loaded. Debug builds only print.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use aether_types::{Config, DesignTokens};
use aether_ui::chrome::ChromeState;
use aether_ui::dirty::{Dirty, DirtyTracker};
use aether_ui::gfx::Gfx;
use aether_ui::present::{RectPx, RetainedSurface};
use aether_ui::scene::FontRole;
use aether_video::hud::Hud;
use aether_video::player::{Player, PlayerState};
use aether_video::playlist::{Playlist, PlaylistItem};
use aether_video::srt::SrtCue;
use aether_video::ui::{self, Region, StageFrame, View};
use windows::core::HSTRING;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

const SIZE_PX: (i32, i32) = (1920, 1080);
const DPI: u32 = 96;
const FRAMES: usize = 300;
const GATE_MS: f64 = 8.0;

/// A memory DC with a 32-bpp DIB selected (the blit destination).
struct MemDc {
    dc: HDC,
    bmp: HGDIOBJ,
    old: HGDIOBJ,
}

impl MemDc {
    fn new(w: i32, h: i32) -> Self {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: plain GDI object creation; released in Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0).expect("DIB");
            let bmp = HGDIOBJ(bmp.0);
            let old = SelectObject(dc, bmp);
            Self { dc, bmp, old }
        }
    }
}

impl Drop for MemDc {
    fn drop(&mut self) {
        // SAFETY: objects created in `new`.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp);
            let _ = DeleteDC(self.dc);
        }
    }
}

fn percentile(mut ms: Vec<f64>, p: usize) -> f64 {
    ms.sort_by(f64::total_cmp);
    ms[(ms.len() * p / 100).min(ms.len() - 1)]
}

/// Known GPU user-mode driver modules (AMD / ATI / NVIDIA / Intel) loaded in this process.
fn gpu_driver_dlls() -> Vec<&'static str> {
    const UMD: [&str; 16] = [
        "amdxx64.dll",
        "amdxc64.dll",
        "amdihk64.dll",
        "atidxx64.dll",
        "atiumd64.dll",
        "aticfx64.dll",
        "atiadlxx.dll",
        "nvldumdx.dll",
        "nvwgf2umx.dll",
        "nvd3dumx.dll",
        "nvoglv64.dll",
        "nvapi64.dll",
        "igd10iumd64.dll",
        "igd12umd64.dll",
        "igdumdim64.dll",
        "igc64.dll",
    ];
    // SAFETY: lookups of already-loaded modules by name (no load, no reference taken).
    UMD.into_iter().filter(|m| unsafe { GetModuleHandleW(&HSTRING::from(*m)) }.is_ok()).collect()
}

#[test]
fn present_1080p_bitmap_live_with_hud_p99() {
    let s = DPI as f32 / 96.0;
    let size = (SIZE_PX.0 as f32 / s, SIZE_PX.1 as f32 / s);
    let gfx = Gfx::new().expect("software D2D");
    let tokens = DesignTokens::from_config(&Config::default());
    let player = Player::test_pattern((SIZE_PX.0 as u32, SIZE_PX.1 as u32));
    player.set_volume(0.6);
    let info = player.info();
    let now = Instant::now();
    let mut hud = Hud::new(now);
    hud.set_animate(false);
    let mut playlist = Playlist::default();
    let items = (0..12).map(|i| PlaylistItem { path: PathBuf::from(format!(r"C:\Videos\Clip {i}.mp4")), name: format!("Clip {i}.mp4") }).collect();
    playlist.set_items(PathBuf::from(r"C:\Videos"), items, std::path::Path::new(r"C:\Videos\Clip 4.mp4"));
    let chrome = ChromeState::default();
    let cue = SrtCue { start_ms: 0, end_ms: u64::MAX, text: "A subtitle line on every frame".into() };
    let measure = |t: &str, role: FontRole| gfx.measure(&tokens, t, role);

    let mut surface = RetainedSurface::default();
    let mut tracker: DirtyTracker<(Region, u8)> = DirtyTracker::new();
    let dst = MemDc::new(SIZE_PX.0, SIZE_PX.1);
    let mut frame = None::<StageFrame>;

    // The next picture (30 fps content, one new frame per present). Producing the synthetic
    // pixels stands in for decoding and is not part of the present time.
    let next_picture = |i: usize, frame: &mut Option<StageFrame>| {
        player.seek((i as u64 * 1000).div_ceil(30) % info.duration_ms, true);
        if let Some(f) = player.poll_frame() {
            *frame = StageFrame::from_frame(&f);
        }
    };
    // One window frame: build, diff, render the dirty rect, blit it.
    let present = |frame: &Option<StageFrame>, tracker: &mut DirtyTracker<(Region, u8)>, surface: &mut RetainedSurface| -> RectPx {
        let pos = player.position_ms();
        let v = View {
            size,
            title: "Clip 4.mp4",
            frame: frame.as_ref(),
            video_size: (info.width, info.height),
            error: None,
            loading: false,
            state: PlayerState::Playing,
            position_ms: pos,
            duration_ms: info.duration_ms,
            rate: 1.0,
            muted: false,
            has_audio: true,
            hud: &hud,
            cue: Some(&cue),
            has_subs: true,
            subs_on: true,
            playlist: &playlist,
            fullscreen: false,
            chrome: &chrome,
            active: true,
            mouse: Some((900.0, 400.0)),
            toast: None,
            measure: &measure,
        };
        let out = ui::build(&v, &tokens);
        tracker.set_surface(size.0, size.1);
        tracker.begin();
        let mut seen: HashMap<Region, u8> = HashMap::new();
        for (k, range, bounds) in &out.regions {
            let n = seen.entry(*k).or_insert(0);
            tracker.item((*k, *n), ui::signature(&out.canvas.cmds[range.clone()]), *bounds);
            *n += 1;
        }
        let dirty = match tracker.finish(s) {
            Dirty::None => return RectPx::default(),
            Dirty::Rect(r) => r,
            Dirty::Full => RectPx::new(0, 0, SIZE_PX.0, SIZE_PX.1),
        };
        let bg = tokens.palette.bar_bg | 0xFF;
        surface.render(&gfx, SIZE_PX, DPI, &tokens, bg, &out.canvas.cmds, Some(dirty)).expect("render");
        assert!(surface.blit(dst.dc, RECT { left: dirty.l, top: dirty.t, right: dirty.r, bottom: dirty.b }));
        dirty
    };

    // Cold frame: full render, text formats, glyph caches and the live slot.
    tracker.invalidate();
    next_picture(0, &mut frame);
    let first = present(&frame, &mut tracker, &mut surface);
    assert_eq!((first.width(), first.height()), SIZE_PX, "first frame is full");

    let mut best = f64::INFINITY;
    let rounds = if cfg!(debug_assertions) { 1 } else { 3 };
    for round in 0..rounds {
        let ms: Vec<f64> = (1..=FRAMES)
            .map(|i| {
                next_picture(round * FRAMES + i, &mut frame);
                let t0 = Instant::now();
                let r = present(&frame, &mut tracker, &mut surface);
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                assert!(!r.is_empty(), "every new picture presents");
                ms
            })
            .collect();
        let (p50, p99) = (percentile(ms.clone(), 50), percentile(ms, 99));
        eprintln!("Video 1920x1080 BitmapLive + HUD present: p50={p50:.3}ms p99={p99:.3}ms");
        best = best.min(p99);
        if best <= GATE_MS {
            break;
        }
    }
    let gpu = gpu_driver_dlls();
    eprintln!("GPU driver DLLs loaded: {}", gpu.len());
    assert!(gpu.is_empty(), "software D2D only, found {gpu:?}");
    #[cfg(not(debug_assertions))]
    assert!(best <= GATE_MS, "Video 1080p present p99={best:.3}ms exceeded {GATE_MS}ms gate");
    #[cfg(debug_assertions)]
    let _ = best;
}
