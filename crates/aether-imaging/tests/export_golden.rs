//! End-to-end export: edit stack → pixels (golden hash) → shared annotation renderer → PNG /
//! JPEG / lossless WebP through atomic saves, with metadata stripped.

use aether_imaging::adjust::AdjustParams;
use aether_imaging::annotate::{self, Annotation, NRect};
use aether_imaging::edit::{self, Aspect, EditOp, EditStack};
use aether_imaging::encode::{self, ExportFormat};
use aether_imaging::wic::ComScope;
use aether_imaging::{decode, ImageBuf};
use aether_types::{Config, DesignTokens};
use aether_ui::gfx::Gfx;

/// Golden hash of the pixel pipeline (geometry → adjustments → baked redaction) below.
const GOLDEN_PIXELS: u64 = 0x1505_94ab_6ec8_053e;

fn source() -> ImageBuf {
    let (w, h) = (320u32, 240u32);
    let mut b = ImageBuf::filled(w, h, [0, 0, 0, 255]);
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            b.bgra[i] = (x * 255 / w) as u8;
            b.bgra[i + 1] = (y * 255 / h) as u8;
            b.bgra[i + 2] = (((x / 16) + (y / 16)) % 2 * 200) as u8;
        }
    }
    b
}

fn stack() -> EditStack {
    let mut s = EditStack::default();
    s.push(EditOp::Rotate90(1));
    s.push(EditOp::Straighten(5.0));
    s.push(EditOp::Crop { rect: NRect { x: 0.1, y: 0.1, w: 0.8, h: 0.7 }, aspect: Aspect::Free });
    s.push_drag(EditOp::Adjust(AdjustParams { exposure: 0.2, ..Default::default() }));
    s.push_drag(EditOp::Adjust(AdjustParams { exposure: 0.3, contrast: 0.2, saturation: 0.4, blur: 5.0, ..Default::default() }));
    s.end_drag();
    s.push(EditOp::Annotate(Annotation::Redact { rect: NRect { x: 0.6, y: 0.6, w: 0.3, h: 0.2 }, block_size: 0.0 }));
    s.push(EditOp::Annotate(Annotation::Arrow { a: (0.1, 0.1), b: (0.5, 0.4), width: 0.012, color: 0xF7_76_8E_FF }));
    s.push(EditOp::Annotate(Annotation::RoundRect { rect: NRect { x: 0.2, y: 0.5, w: 0.3, h: 0.2 }, radius: 0.04, width: 0.01, color: 0x7A_A2_F7_FF }));
    s.push(EditOp::Annotate(Annotation::Highlight { rect: NRect { x: 0.05, y: 0.8, w: 0.4, h: 0.08 }, color: 0xE0_AF_68_66 }));
    s
}

#[test]
fn export_matches_golden_and_preview() {
    let _com = ComScope::mta();
    let src = source();
    let s = stack();
    assert_eq!(s.ops.len(), 8, "the adjust drag collapsed into one entry");
    let f = s.fold(src.width, src.height);
    let px = edit::render(&src, &f, 1.0, &|| false).expect("render");
    let h = px.hash64();
    eprintln!("pixel pipeline hash: {h:#018x} ({}x{})", px.width, px.height);
    assert_eq!(h, GOLDEN_PIXELS, "pixel pipeline drifted");
    // Determinism (parallel strips never change results).
    assert_eq!(edit::render(&src, &f, 1.0, &|| false).unwrap().hash64(), h);
    // Redaction is in the pixels, before any overlay.
    let r = NRect { x: 0.6, y: 0.6, w: 0.3, h: 0.2 }.px(px.width, px.height);
    assert_eq!(px.pixel(r.x + r.w / 2, r.y + r.h / 2), annotate::REDACT_FILL);

    // One renderer: the preview overlay equals the export overlay at the same size.
    let gfx = Gfx::new().expect("d2d");
    let tokens = DesignTokens::from_config(&Config::default());
    let preview = annotate::rasterize(&gfx, &tokens, &f.annotations, px.width, px.height).unwrap().unwrap();
    let mut finished = px.clone();
    annotate::render_final(&gfx, &tokens, &mut finished, &f.annotations).unwrap();
    let mut by_hand = px.clone();
    annotate::composite_over(&mut by_hand, &preview.image, i64::from(preview.x), i64::from(preview.y));
    assert_eq!(finished.hash64(), by_hand.hash64(), "export = pixels + preview overlay");
    assert_ne!(finished.hash64(), h, "vector annotations drawn");

    let dir = std::env::temp_dir().join(format!("aether-imaging-golden-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let original = dir.join("photo.jpg");
    std::fs::write(&original, b"original bytes").unwrap();
    for fmt in [ExportFormat::Png, ExportFormat::Jpeg { quality: 90 }, ExportFormat::WebpLossless] {
        let dest = encode::copy_name(&original, fmt);
        let rep = encode::export(&finished, fmt, &dest).unwrap();
        assert!(!rep.metadata_written && rep.bytes > 0);
        let bytes = std::fs::read(&dest).unwrap();
        assert!(!bytes.windows(4).any(|w| w == b"Exif" || w == b"eXIf" || w == b"EXIF"));
        let back = decode::decode_bytes(&bytes).unwrap();
        assert_eq!((back.image.width, back.image.height), (finished.width, finished.height));
        if fmt != (ExportFormat::Jpeg { quality: 90 }) {
            assert_eq!(back.image.hash64(), finished.hash64(), "{fmt:?} is lossless");
        }
    }
    assert_eq!(std::fs::read(&original).unwrap(), b"original bytes", "Save copy never touches the original");
    let leftovers = std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".aether-tmp")).count();
    assert_eq!(leftovers, 0);
    let _ = std::fs::remove_dir_all(&dir);
}
