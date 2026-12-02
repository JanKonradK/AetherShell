//! Native Windows WinRT OCR (`Windows.Media.Ocr.OcrEngine`) supporting `en`, `pl`, `ru`.

use std::path::Path;

use windows::core::h;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

fn create_engine() -> Result<OcrEngine, String> {
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }
    let lang = Language::CreateLanguage(h!("en-US")).map_err(|e| format!("OCR language: {e}"))?;
    OcrEngine::TryCreateFromLanguage(&lang).map_err(|e| format!("WinRT OcrEngine unavailable: {e}"))
}

/// Extracts recognized text lines from a top-down `BGRA8` buffer using WinRT OCR.
pub fn ocr_bgra(bgra: &[u8], w: u32, h: u32) -> Result<String, String> {
    if w == 0 || h == 0 {
        return Err("Empty image for OCR".into());
    }
    let needed = (w as usize) * (h as usize) * 4;
    if bgra.len() < needed {
        return Err("Truncated image buffer for OCR".into());
    }
    if w > 16384 || h > 16384 {
        return Err("Image exceeds WinRT OCR dimension limit".into());
    }

    let engine = create_engine()?;
    let writer = DataWriter::new().map_err(|e| format!("DataWriter: {e}"))?;
    writer.WriteBytes(&bgra[..needed]).map_err(|e| format!("WriteBytes: {e}"))?;
    let buffer = writer.DetachBuffer().map_err(|e| format!("DetachBuffer: {e}"))?;
    let bmp = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
    )
    .map_err(|e| format!("SoftwareBitmap: {e}"))?;

    let result = engine
        .RecognizeAsync(&bmp)
        .map_err(|e| format!("RecognizeAsync: {e}"))?
        .get()
        .map_err(|e| format!("OCR wait: {e}"))?;

    let lines = result.Lines().map_err(|e| format!("OCR lines: {e}"))?;
    let count = lines.Size().map_err(|e| format!("OCR line count: {e}"))?;
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Ok(line) = lines.GetAt(i) {
            if let Ok(text) = line.Text() {
                let s = text.to_string();
                if !s.is_empty() {
                    out.push(s);
                }
            }
        }
    }
    if out.is_empty() {
        let full = result.Text().map(|t| t.to_string()).unwrap_or_default();
        return Ok(full.trim().to_string());
    }
    Ok(out.join("\n"))
}

/// Loads an image from disk and runs WinRT OCR on it.
pub fn ocr_file(path: &Path) -> Result<String, String> {
    let dyn_img = image::open(path).map_err(|e| format!("Open {}: {e}", path.display()))?;
    let rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw = rgba.into_raw();
    let mut bgra = Vec::with_capacity(raw.len());
    for px in raw.as_chunks::<4>().0 {
        // Premultiply alpha against opaque or force 0xFF if alpha=0 on screenshots
        bgra.extend_from_slice(&[px[2], px[1], px[0], if px[3] == 0 { 255 } else { px[3] }]);
    }
    ocr_bgra(&bgra, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_dimensions() {
        assert!(ocr_bgra(&[], 0, 10).is_err());
        assert!(ocr_bgra(&[0, 0, 0], 1, 1).is_err());
    }
}
