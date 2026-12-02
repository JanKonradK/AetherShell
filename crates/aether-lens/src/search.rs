//! Browser-native visual reverse-image search upload bridge (Google Lens, Bing Visual, Yandex, TinEye, SauceNAO).

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use image::codecs::jpeg::JpegEncoder;
use image::{imageops::FilterType, DynamicImage, RgbImage};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::UI::Shell::{AssocQueryStringW, ShellExecuteW, ASSOCF_IS_PROTOCOL, ASSOCSTR_EXECUTABLE};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY, SW_SHOWNORMAL};

use crate::capture;

/// Loopback upload bridge (`src/bridge.rs`), owned by the search module.
#[path = "bridge.rs"]
mod bridge;

pub fn engine_label(engine: &str) -> &'static str {
    match engine.trim().to_ascii_lowercase().as_str() {
        "" | "google" | "lens" | "google_lens" => "Google Lens",
        "bing" => "Bing Visual",
        "yandex" => "Yandex",
        "tineye" => "TinEye",
        "saucenao" => "SauceNAO",
        _ => "Image Search",
    }
}

/// Cycles through the built-in reverse-image search presets.
pub fn cycle_engine(current: &str) -> &'static str {
    match current.trim().to_ascii_lowercase().as_str() {
        "" | "google" | "lens" | "google_lens" => "bing",
        "bing" => "yandex",
        "yandex" => "tineye",
        "tineye" => "saucenao",
        _ => "google",
    }
}

/// Encodes `bytes` as compact RFC 4648 base64.
pub fn base64_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        out.push(LUT[b0 >> 2] as char);
        out.push(LUT[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        out.push(if chunk.len() > 1 { LUT[((b1 & 0x0F) << 2) | (b2 >> 6)] as char } else { '=' });
        out.push(if chunk.len() > 2 { LUT[b2 & 0x3F] as char } else { '=' });
    }
    out
}

/// Converts top-down BGRA crop into JPEG (capping max dimension to 1600px) and returns `(w, h, b64)`.
pub fn encode_jpeg_base64(bgra: &[u8], w: u32, h: u32) -> Result<(u32, u32, String), String> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return Err("Empty selection image".into());
    }
    let mut rgb_raw = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in bgra[..(w as usize) * (h as usize) * 4].as_chunks::<4>().0 {
        rgb_raw.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let img = RgbImage::from_raw(w, h, rgb_raw).ok_or_else(|| "Invalid crop dimensions".to_string())?;
    let scaled = if w > 1600 || h > 1600 {
        DynamicImage::ImageRgb8(img)
            .resize(1600, 1600, FilterType::Triangle)
            .into_rgb8()
    } else {
        img
    };
    let (ow, oh) = scaled.dimensions();
    let mut jpg = Vec::with_capacity(64 * 1024);
    let enc = JpegEncoder::new_with_quality(Cursor::new(&mut jpg), 88);
    scaled.write_with_encoder(enc).map_err(|e| format!("Encode JPEG: {e}"))?;
    Ok((ow, oh, base64_encode(&jpg)))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Generates a minimal self-submitting multipart POST bridge page opened in the default browser.
pub fn build_upload_bridge_html(engine: &str, w: u32, h: u32, b64: &str, now_ms: u128) -> String {
    let key = engine.trim().to_ascii_lowercase();
    let label = engine_label(&key);
    let (action, file_field, extra_inputs, use_file_input) = match key.as_str() {
        "" | "google" | "lens" | "google_lens" => (
            format!("https://lens.google.com/v3/upload?hl=en&st={now_ms}&vpw=1440&vph=900"),
            "encoded_image",
            format!(r#"<input type="hidden" name="processed_image_dimensions" value="{w},{h}">"#),
            true,
        ),
        "bing" => (
            "https://www.bing.com/images/search?view=detailv2&iss=sbiupload&FORM=SBIHMP".to_string(),
            "image",
            format!(
                r#"<input type="hidden" name="cbir" value="sbi"><input type="hidden" name="imgurl" value=""><input type="hidden" name="imageBin" value="{b64}">"#
            ),
            false,
        ),
        "yandex" => (
            "https://yandex.com/images/search?rpt=imageview".to_string(),
            "upfile",
            String::new(),
            true,
        ),
        "tineye" => ("https://tineye.com/search".to_string(), "image", String::new(), true),
        "saucenao" => ("https://saucenao.com/search.php".to_string(), "file", String::new(), true),
        _ => (engine.trim().to_string(), "image", String::new(), true),
    };

    let safe_action = html_escape(&action);
    let enctype = if use_file_input {
        r#"enctype="multipart/form-data""#
    } else {
        r#"enctype="application/x-www-form-urlencoded""#
    };
    let file_input = if use_file_input {
        format!(r#"<input type="file" name="{file_field}" id="f" hidden>"#)
    } else {
        String::new()
    };

    let script = if use_file_input {
        format!(
            r#"<script>
window.addEventListener('DOMContentLoaded', () => {{
  const b64 = "{b64}";
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  const dt = new DataTransfer();
  dt.items.add(new File([bytes], 'selection.jpg', {{ type: 'image/jpeg' }}));
  document.getElementById('f').files = dt.files;
  document.getElementById('u').submit();
}});
</script>"#
        )
    } else {
        "<script>window.addEventListener('DOMContentLoaded', () => document.getElementById('u').submit());</script>"
            .to_string()
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Uploading to {label}...</title>
<style>
  body {{ background:#101114; color:#FAFAFA; font-family:'Segoe UI',sans-serif; display:grid; place-items:center; height:100vh; margin:0; }}
  .box {{ background:#14161A; border:1px solid #2D3340; border-radius:6px; padding:24px 32px; text-align:center; }}
  p {{ color:#9BA3B0; font-size:13px; margin:8px 0 18px; }}
  button {{ background:#60A5FA; color:#0B0E14; border:none; border-radius:4px; padding:8px 16px; font-weight:600; cursor:pointer; }}
</style>
</head>
<body>
<div class="box">
  <div>Sending selection to <strong>{label}</strong></div>
  <p>Your cropped selection will open in search results momentarily.</p>
  <form id="u" method="POST" action="{safe_action}" {enctype}>
    {file_input}
    {extra_inputs}
    <button type="submit">Continue to {label}</button>
  </form>
</div>
{script}
</body>
</html>"#
    )
}

fn cleanup_old_bridges() {
    let dir = std::env::temp_dir();
    let Ok(rd) = fs::read_dir(&dir) else { return };
    let now = SystemTime::now();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("aether_lens_search_") || !name.ends_with(".html") {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).unwrap_or_default() > Duration::from_secs(300));
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Engine landing page used by Fallback B (the crop is already on the clipboard for Ctrl+V).
pub fn engine_home(engine: &str) -> &'static str {
    match engine.trim().to_ascii_lowercase().as_str() {
        "bing" => "https://www.bing.com/visualsearch",
        "yandex" => "https://yandex.com/images/",
        "tineye" => "https://tineye.com/",
        "saucenao" => "https://saucenao.com/",
        _ => "https://lens.google.com/",
    }
}

fn shell_open(file: &str, params: Option<&str>) -> Result<(), String> {
    let file_w = HSTRING::from(file);
    let params_w = params.map(HSTRING::from);
    let params_p = params_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
    // SAFETY: NUL-terminated wide strings outlive the synchronous ShellExecuteW dispatch.
    let rc = unsafe { ShellExecuteW(None, w!("open"), &file_w, params_p, PCWSTR::null(), SW_SHOWNORMAL) };
    if rc.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("Browser launch failed ({})", rc.0 as isize))
    }
}

/// Default browser executable for the `https` protocol (not the `.html` file association).
fn default_browser_exe() -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: output buffer and its length in WCHARs are live locals.
    let hr = unsafe {
        AssocQueryStringW(ASSOCF_IS_PROTOCOL, ASSOCSTR_EXECUTABLE, w!("https"), w!("open"), Some(PWSTR(buf.as_mut_ptr())), &mut len)
    };
    if hr.is_err() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end])).filter(|s| s.to_ascii_lowercase().ends_with(".exe"))
}

/// `file:///C:/...` URL for a local path.
fn file_url(path: &std::path::Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    let enc: String = p
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => (b as char).to_string(),
            other => format!("%{other:02X}"),
        })
        .collect();
    format!("file:///{enc}")
}

/// Fallback A: temp `file://` page launched with the default browser exe; deleted after 60 s.
fn open_via_file_bridge(html: &str, now_ms: u128) -> Result<(), String> {
    let exe = default_browser_exe().ok_or("No default browser registered for https")?;
    let path: PathBuf = std::env::temp_dir().join(format!("aether_lens_search_{now_ms}.html"));
    fs::write(&path, html).map_err(|e| format!("Write upload bridge: {e}"))?;
    let arg = format!("\"{}\"", file_url(&path));
    let res = shell_open(&exe, Some(&arg));
    if res.is_ok() {
        std::thread::sleep(FILE_BRIDGE_TTL);
    }
    let _ = fs::remove_file(&path);
    res
}

const FIRST_SERVE_TIMEOUT: Duration = Duration::from_secs(15);
const AFTER_SERVE_GRACE: Duration = Duration::from_secs(2);
const FILE_BRIDGE_TTL: Duration = Duration::from_secs(60);

/// Uploads the selected region through the browser (see [`open_image_search_bgra`]) and also
/// leaves the crop on the clipboard, which the lens selection is expected to do.
pub fn open_image_search(bgra: &[u8], w: u32, h: u32, engine: &str) -> Result<(), String> {
    open_image_search_bgra(bgra, w, h, engine, true)
}

/// Uploads a BGRA image through the browser: loopback bridge (primary), then the `file://`
/// bridge via the default browser exe (A), then the engine homepage (B, where Ctrl+V works
/// only when `copy` put the image on the clipboard). `copy = false` never touches the user's
/// clipboard. Blocks until the page is served (+2 s) or a fallback ran; call it only after
/// any overlay window is destroyed so the new tab is not hidden behind it.
pub fn open_image_search_bgra(bgra: &[u8], w: u32, h: u32, engine: &str, copy: bool) -> Result<(), String> {
    if copy {
        let _ = capture::copy_image_clipboard(bgra, w, h);
    }
    let (ow, oh, b64) = encode_jpeg_base64(bgra, w, h)?;
    upload_via_browser(engine, ow, oh, &b64)
}

/// Reverse-image search for a screenshot file (PNG/JPEG/WebP) without overwriting the
/// clipboard. The file is decoded and re-encoded as a capped JPEG like a lens crop.
#[allow(dead_code)] // v4.2 contract: consumed by the capture wave (WM_APP_CAPTURE flows).
pub fn open_image_search_file(path: &std::path::Path, engine: &str) -> Result<(), String> {
    let (w, h, bgra) = load_bgra(path)?;
    open_image_search_bgra(&bgra, w, h, engine, false)
}

/// Decode an image file into top-down opaque BGRA bytes.
fn load_bgra(path: &std::path::Path) -> Result<(u32, u32, Vec<u8>), String> {
    let img = image::open(path).map_err(|e| format!("Open {}: {e}", path.display()))?.into_rgba8();
    let (w, h) = img.dimensions();
    let mut bgra = img.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 0xFF;
    }
    Ok((w, h, bgra))
}

fn upload_via_browser(engine: &str, ow: u32, oh: u32, b64: &str) -> Result<(), String> {
    cleanup_old_bridges();
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let html = build_upload_bridge_html(engine, ow, oh, b64, now_ms);

    if let Ok(bridge) = bridge::Bridge::bind() {
        let url = bridge.url();
        let served = bridge.spawn(html.clone().into_bytes());
        // SAFETY: plain user32 call; lets the browser take the foreground for the new tab.
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        if shell_open(&url, None).is_ok() && served.recv_timeout(FIRST_SERVE_TIMEOUT).is_ok() {
            std::thread::sleep(AFTER_SERVE_GRACE);
            return Ok(());
        }
    }
    open_via_file_bridge(&html, now_ms).or_else(|_| shell_open(engine_home(engine), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_jpeg_base64_and_bridge_html() {
        let bgra = [240u8, 120, 40, 255].repeat(32 * 24);
        let (w, h, b64) = encode_jpeg_base64(&bgra, 32, 24).unwrap();
        assert_eq!((w, h), (32, 24));
        assert!(!b64.is_empty());

        let g_html = build_upload_bridge_html("google", w, h, &b64, 123456);
        assert!(g_html.contains("https://lens.google.com/v3/upload"));
        assert!(g_html.contains(r#"name="encoded_image""#));
        assert!(g_html.contains("32,24"));

        let b_html = build_upload_bridge_html("bing", w, h, &b64, 123456);
        assert!(b_html.contains("iss=sbiupload"));
        assert!(b_html.contains(r#"name="imageBin""#));

        assert_eq!(engine_label("yandex"), "Yandex");
        assert_eq!(engine_label("tineye"), "TinEye");
    }

    #[test]
    fn bridge_html_for_every_engine_preset() {
        let b64 = "QUJD";
        let lens = build_upload_bridge_html("lens", 10, 20, b64, 7);
        assert!(lens.contains("https://lens.google.com/v3/upload"));
        assert!(lens.contains("st=7"));
        assert!(lens.contains("10,20"));
        assert!(lens.contains("Google Lens"));
        assert!(lens.contains("multipart/form-data"));

        let bing = build_upload_bridge_html("Bing", 10, 20, b64, 7);
        assert!(bing.contains("www.bing.com/images/search"));
        assert!(bing.contains("application/x-www-form-urlencoded"));
        assert!(bing.contains(r#"value="QUJD""#));
        assert!(!bing.contains(r#"type="file""#));

        let yandex = build_upload_bridge_html("yandex", 10, 20, b64, 7);
        assert!(yandex.contains("https://yandex.com/images/search?rpt=imageview"));
        assert!(yandex.contains(r#"name="upfile""#));

        let tineye = build_upload_bridge_html("tineye", 10, 20, b64, 7);
        assert!(tineye.contains("https://tineye.com/search"));
        assert!(tineye.contains(r#"name="image""#));
        assert!(tineye.contains("TinEye"));

        let sauce = build_upload_bridge_html("saucenao", 10, 20, b64, 7);
        assert!(sauce.contains("https://saucenao.com/search.php"));
        assert!(sauce.contains(r#"name="file""#));
        assert!(sauce.contains("SauceNAO"));
        assert!(sauce.contains("multipart/form-data"));

        let custom = build_upload_bridge_html("https://example.com/up?a=1&b=2", 10, 20, b64, 7);
        assert!(custom.contains(r#"action="https://example.com/up?a=1&amp;b=2""#));
        assert!(custom.contains(r#"name="image""#));
        assert!(custom.contains("Image Search"));
    }

    #[test]
    fn fallback_urls() {
        assert_eq!(engine_home("google"), "https://lens.google.com/");
        assert_eq!(engine_home("BING"), "https://www.bing.com/visualsearch");
        assert_eq!(engine_home("https://custom"), "https://lens.google.com/");
        assert_eq!(
            file_url(std::path::Path::new(r"C:\Users\A B\Temp\aether_lens_search_1.html")),
            "file:///C:/Users/A%20B/Temp/aether_lens_search_1.html"
        );
    }

    #[test]
    fn file_search_decodes_without_clipboard() {
        let dir = std::env::temp_dir().join(format!("aether-lens-search-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        image::RgbaImage::from_pixel(5, 3, image::Rgba([10, 20, 30, 0])).save(&path).unwrap();
        let (w, h, bgra) = load_bgra(&path).unwrap();
        assert_eq!((w, h, &bgra[..4]), (5, 3, &[30u8, 20, 10, 255][..]));
        assert!(load_bgra(&dir.join("missing.png")).is_err());
        let _ = fs::remove_dir_all(&dir);
        // The file path never takes the clipboard branch.
        let src = include_str!("search.rs");
        let body = &src[src.find("pub fn open_image_search_file").unwrap()..src.find("fn load_bgra").unwrap()];
        assert!(body.contains(", false)") && !body.contains("clipboard("));
    }

    #[test]
    fn engine_labels_and_cycle() {
        assert_eq!(engine_label(""), "Google Lens");
        assert_eq!(engine_label("google_lens"), "Google Lens");
        assert_eq!(engine_label("bing"), "Bing Visual");
        assert_eq!(engine_label("SauceNAO"), "SauceNAO");
        assert_eq!(engine_label("http://x.test"), "Image Search");

        assert_eq!(cycle_engine("google"), "bing");
        assert_eq!(cycle_engine("lens"), "bing");
        assert_eq!(cycle_engine(""), "bing");
        assert_eq!(cycle_engine("google_lens"), "bing");
        assert_eq!(cycle_engine("bing"), "yandex");
        assert_eq!(cycle_engine("yandex"), "tineye");
        assert_eq!(cycle_engine("tineye"), "saucenao");
        assert_eq!(cycle_engine("saucenao"), "google");
        assert_eq!(cycle_engine("https://custom"), "google");
    }
}
