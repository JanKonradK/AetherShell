//! Performance gates (release builds enforce them; debug builds only print):
//! - a 10k-row list scrolled through the real retained path (scene build, dirty diff,
//!   `RetainedSurface::scroll`, strip render, blit) at 1920x1360 @200% DPI: p99 <= 4.0 ms;
//! - a streamed 10k-entry listing: first batch <= 100 ms, complete and sorted <= 500 ms.

use std::path::PathBuf;
use std::time::Instant;

use aether_files::listing::{self, Entry, Filter, ListRequest, ListingEvent};
use aether_types::{Config, DesignTokens};
use aether_ui::chrome::ChromeState;
use aether_ui::gfx::Gfx;
use aether_ui::scene::FontRole;
use aether_ui::text_input::TextInput;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HGDIOBJ,
};

use crate::folder::FolderData;
use crate::model::{Location, Tab};
use crate::paint::Painter;
use crate::ui::{self, sidebar_items, View};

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

#[test]
fn list_10k_scroll_1920x1360_at_200_p99() {
    const DPI: u32 = 192;
    const SIZE_PX: (i32, i32) = (1920, 1360);
    let s = DPI as f32 / 96.0;
    let size = (SIZE_PX.0 as f32 / s, SIZE_PX.1 as f32 / s);
    let gfx = Gfx::new().expect("software D2D");
    let tokens = DesignTokens::from_config(&Config::default());
    let dir = PathBuf::from(r"C:\Synthetic");
    let mut folder = FolderData::default();
    folder.add_batch(
        (0..10_000).map(|i| Entry::new(&dir, &format!("Document {i:05} final revision.txt"), i % 9 == 0, i as u64 * 4096, 133_400_000_000_000_000 + i as u64)).collect(),
    );
    folder.finish(None);
    assert_eq!(folder.len(), 10_000);
    let chrome = ChromeState { caption_dip: ui::CAPTION_H, ..ChromeState::default() };
    let known = vec![("Home".to_string(), ui::GLYPH_HOME, dir.clone())];
    let sidebar = sidebar_items(&known, &[], &[]);
    let search = TextInput::default();
    let tabs = vec!["Synthetic".to_string(), "Downloads".to_string()];
    let mut tab = Tab::new(Location::Folder(dir));
    tab.selection.insert(3);
    let measure = |t: &str, role: FontRole| gfx.measure(&tokens, t, role);
    let thumb = |_: &Entry, _: u32| None;

    let mut painter = Painter::default();
    let dst = MemDc::new(SIZE_PX.0, SIZE_PX.1);
    let frame = |tab: &Tab, painter: &mut Painter| {
        let v = View {
            size,
            tokens: &tokens,
            mouse: Some((700.0, 400.0)),
            chrome: &chrome,
            active_window: true,
            tabs: &tabs,
            active_tab: 0,
            tab,
            folder: &folder,
            drives: &[],
            sidebar: &sidebar,
            path_edit: None,
            search: &search,
            search_focused: false,
            rename: None,
            caret_on: true,
            preview: None,
            status: "",
            drop_hover: None,
            cut: &[],
            measure: &measure,
            thumb: &thumb,
            scale: s,
        };
        let scene = ui::build(&v);
        let scroll_px = (tab.scroll * s).round() as i32;
        let r = painter.paint(&gfx, &tokens, SIZE_PX, DPI, &scene, scroll_px);
        let rc = RECT { left: r.l, top: r.t, right: r.r, bottom: r.b };
        assert!(painter.surface.blit(dst.dc, rc));
        r
    };
    // Cold frame: full render, text formats and glyph caches.
    let full = frame(&tab, &mut painter);
    assert_eq!((full.r - full.l, full.b - full.t), SIZE_PX, "first frame is full");

    let mut best = f64::INFINITY;
    let rounds = if cfg!(debug_assertions) { 1 } else { 3 };
    for round in 0..rounds {
        let ms: Vec<f64> = (0..300)
            .map(|i| {
                // Smooth-scroll sized steps down through the list (one row, sometimes three).
                tab.scroll += if i % 5 == 0 { ui::ROW_H * 3.0 } else { ui::ROW_H };
                let t0 = Instant::now();
                let r = frame(&tab, &mut painter);
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                assert!(!r.is_empty(), "a scroll presents the view");
                assert!(r.b - r.t < SIZE_PX.1, "scroll frames are partial (round {round}, frame {i})");
                ms
            })
            .collect();
        let (p50, p99) = (percentile(ms.clone(), 50), percentile(ms, 99));
        eprintln!("Files 10k list scroll 1920x1360 @200%: p50={p50:.3}ms p99={p99:.3}ms");
        best = best.min(p99);
        if best <= 4.0 {
            break;
        }
    }
    // An idle frame changes nothing.
    let idle = frame(&tab, &mut painter);
    assert!(idle.is_empty(), "idle frame presented {idle:?}");
    #[cfg(not(debug_assertions))]
    assert!(best <= 4.0, "Files list scroll p99={best:.3}ms exceeded 4.0ms gate");
    #[cfg(debug_assertions)]
    let _ = best;
}

#[test]
fn streaming_10k_listing_first_batch_and_total() {
    let dir = std::env::temp_dir().join(format!("aether-files-perf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..10_000 {
        std::fs::File::create(dir.join(format!("item {i}.dat"))).unwrap();
    }
    let mut best = (f64::INFINITY, f64::INFINITY);
    for _ in 0..3 {
        let t0 = Instant::now();
        let l = listing::start(ListRequest { dir: dir.clone(), gen: 1, filter: Filter::default(), notify: None });
        let mut folder = FolderData::default();
        folder.reset(1);
        let mut first = None;
        loop {
            match l.rx.recv().expect("listing ended without Done") {
                ListingEvent::Batch { rows, .. } => {
                    folder.add_batch(rows);
                    first.get_or_insert_with(|| t0.elapsed().as_secs_f64() * 1000.0);
                }
                ListingEvent::Done { error, .. } => {
                    assert_eq!(error, None);
                    folder.finish(None);
                    break;
                }
            }
        }
        let total = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(folder.len(), 10_000);
        assert_eq!(folder.row(0).unwrap().name, "item 0.dat");
        assert_eq!(folder.row(2).unwrap().name, "item 2.dat", "natural order");
        let first = first.unwrap();
        eprintln!("Files 10k listing: first batch={first:.1}ms complete={total:.1}ms");
        best = (best.0.min(first), best.1.min(total));
        if best.0 <= 100.0 && best.1 <= 500.0 {
            break;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    #[cfg(not(debug_assertions))]
    {
        assert!(best.0 <= 100.0, "first batch {:.1}ms > 100ms", best.0);
        assert!(best.1 <= 500.0, "full listing {:.1}ms > 500ms", best.1);
    }
}
