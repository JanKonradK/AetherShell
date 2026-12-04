//! Release-mode budgets: a 24 MP JPEG reaches its first pyramid frame within 250 ms.

use std::sync::Arc;
use std::time::Instant;

use aether_imaging::pyramid::{fit_zoom, Pyramid, ViewXf};
use aether_ui::scene::Rect;
use image::codecs::jpeg::JpegEncoder;
use image::ExtendedColorType;

fn synthetic_jpeg(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 3) as usize;
            rgb[i] = (x * 255 / w) as u8;
            rgb[i + 1] = (y * 255 / h) as u8;
            rgb[i + 2] = ((x ^ y) & 0xFF) as u8;
        }
    }
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 85).encode(&rgb, w, h, ExtendedColorType::Rgb8).unwrap();
    out
}

#[test]
#[cfg_attr(debug_assertions, ignore = "timing budget is checked in --release")]
fn jpeg_24mp_first_frame_within_250ms() {
    let (w, h) = (6000u32, 4000u32);
    let dir = std::env::temp_dir().join(format!("aether-imaging-perf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("24mp.jpg");
    std::fs::write(&path, synthetic_jpeg(w, h)).unwrap();
    let view = Rect::new(0.0, 0.0, 1600.0, 1000.0);
    let mut best = f64::MAX;
    for i in 0..3 {
        let t = Instant::now();
        let d = aether_imaging::decode_file(&path).expect("decode");
        assert_eq!((d.image.width, d.image.height), (w, h));
        let p = Pyramid::new(i, Arc::new(d.image));
        let z = fit_zoom(w, h, view);
        let frame = p.frame(ViewXf { zoom: z, ox: 0.0, oy: 0.0 }, view, 1.0);
        assert!(!frame.is_empty());
        let ms = t.elapsed().as_secs_f64() * 1e3;
        eprintln!("24 MP decode + first pyramid frame: {ms:.1} ms (level {})", frame[0].0.level);
        best = best.min(ms);
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(best <= 250.0, "{best:.1} ms");
}
