//! Settings ▸ System ▸ Personalization backend: per-monitor wallpaper through `IDesktopWallpaper`
//! (CoCreate, no load-time import).
//!
//! Every call runs on a short-lived private STA thread, so the caller's COM apartment is never
//! touched. Slideshow state is read-only.

use std::path::{Path, PathBuf};

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::{
    DesktopWallpaper, IDesktopWallpaper, DESKTOP_WALLPAPER_POSITION, DSS_SLIDESHOW, DWPOS_CENTER, DWPOS_FILL,
    DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH, DWPOS_TILE,
};

/// `DESKTOP_WALLPAPER_POSITION`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum WallpaperFit {
    Center,
    Tile,
    Stretch,
    Fit,
    #[default]
    Fill,
    Span,
}

impl WallpaperFit {
    pub const ALL: [Self; 6] = [Self::Fill, Self::Fit, Self::Stretch, Self::Tile, Self::Center, Self::Span];

    const fn to_dwpos(self) -> DESKTOP_WALLPAPER_POSITION {
        match self {
            Self::Center => DWPOS_CENTER,
            Self::Tile => DWPOS_TILE,
            Self::Stretch => DWPOS_STRETCH,
            Self::Fit => DWPOS_FIT,
            Self::Fill => DWPOS_FILL,
            Self::Span => DWPOS_SPAN,
        }
    }

    fn from_dwpos(p: DESKTOP_WALLPAPER_POSITION) -> Self {
        match p {
            DWPOS_CENTER => Self::Center,
            DWPOS_TILE => Self::Tile,
            DWPOS_STRETCH => Self::Stretch,
            DWPOS_FIT => Self::Fit,
            DWPOS_SPAN => Self::Span,
            _ => Self::Fill,
        }
    }

    /// UI label (sentence case, matching the Windows Settings wording).
    pub const fn label(self) -> &'static str {
        match self {
            Self::Center => "Center",
            Self::Tile => "Tile",
            Self::Stretch => "Stretch",
            Self::Fit => "Fit",
            Self::Fill => "Fill",
            Self::Span => "Span",
        }
    }
}

/// One monitor's wallpaper.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MonitorWallpaper {
    /// `IDesktopWallpaper::GetMonitorDevicePathAt` id, passed back to [`set`].
    pub monitor_id: String,
    pub path: Option<PathBuf>,
}

/// Current wallpaper state of the desktop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WallpaperState {
    pub monitors: Vec<MonitorWallpaper>,
    pub fit: WallpaperFit,
    /// A Windows slideshow is running (read-only in AetherShell).
    pub slideshow: bool,
    /// Background colour (`COLORREF`) shown around non-filling images.
    pub background: u32,
}

/// Image extensions `IDesktopWallpaper` accepts.
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "bmp", "dib", "gif", "tif", "tiff", "jfif", "jpe", "wdp", "jxr", "heic", "avif", "webp"];

/// `Some(path)` for a non-empty wallpaper string (an empty string means "no image").
fn wallpaper_path(raw: &str) -> Option<PathBuf> {
    let t = raw.trim();
    (!t.is_empty()).then(|| PathBuf::from(t))
}

/// Accepts only absolute paths to existing image files.
fn validate_image(image: &Path) -> Result<(), String> {
    if !image.is_absolute() {
        return Err("Choose a picture by its full path".into());
    }
    let ext_ok = image.extension().is_some_and(|e| IMAGE_EXTS.iter().any(|x| e.eq_ignore_ascii_case(x)));
    if !ext_ok {
        return Err("That file isn't a picture Windows can use as a background".into());
    }
    if !image.is_file() {
        return Err("Couldn't find that picture".into());
    }
    Ok(())
}

/// Copies and frees a COM-allocated string.
fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: `p` is a NUL-terminated CoTaskMem string returned by the shell; freed exactly once.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Runs `f` with a fresh `IDesktopWallpaper` on a private STA thread.
fn with_wallpaper<R: Send + 'static>(
    f: impl FnOnce(&IDesktopWallpaper) -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
    std::thread::Builder::new()
        .name("aether-wallpaper".into())
        .spawn(move || {
            // SAFETY: fresh thread; balanced with CoUninitialize when init succeeded.
            let inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
            // SAFETY: CoCreate of the documented shell class; the interface drops before uninit.
            let r = unsafe { CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL) }
                .map_err(|e| format!("Desktop wallpaper service unavailable: {}", e.message()))
                .and_then(|dw| f(&dw));
            if inited {
                // SAFETY: matches the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            r
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "Wallpaper worker failed".to_string())?
}

/// Where a display shows which picture (physical virtual-screen pixels: left, top, right, bottom).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub rect: (i32, i32, i32, i32),
    pub path: Option<PathBuf>,
}

/// The attached displays with their pictures, the shared position and the background `[r, g, b]`.
pub fn placements() -> Result<(Vec<Placement>, WallpaperFit, [u8; 3]), String> {
    with_wallpaper(|dw| {
        // SAFETY: plain COM calls on a live interface; returned strings are freed by `take_pwstr`.
        unsafe {
            let count = dw.GetMonitorDevicePathCount().map_err(|e| e.message())?;
            let mut out = Vec::with_capacity(count as usize);
            for i in 0..count {
                let Ok(id) = dw.GetMonitorDevicePathAt(i).map(take_pwstr) else { continue };
                let hid = HSTRING::from(id.as_str());
                let Ok(r) = dw.GetMonitorRECT(&hid) else { continue };
                if id.is_empty() || r.right <= r.left || r.bottom <= r.top {
                    continue;
                }
                let path = dw.GetWallpaper(&hid).ok().map(take_pwstr).and_then(|s| wallpaper_path(&s));
                out.push(Placement { rect: (r.left, r.top, r.right, r.bottom), path });
            }
            let bg = dw.GetBackgroundColor().map(|c| c.0).unwrap_or(0);
            let fit = dw.GetPosition().map(WallpaperFit::from_dwpos).unwrap_or_default();
            Ok((out, fit, [bg as u8, (bg >> 8) as u8, (bg >> 16) as u8]))
        }
    })
}

/// Windows' own transcoded copy of the current picture. It is always a PNG or JPEG, so it stands in
/// for formats this build does not decode, and its timestamp moves with every wallpaper change.
pub fn transcoded_copy() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Themes\TranscodedWallpaper");
    p.is_file().then_some(p)
}

/// Largest picture decoded for the glass (a 16K panorama); anything bigger falls back to a fill.
const MAX_DECODE_PX: u64 = 16_384 * 8_192;

/// Decodes a picture by content, not extension, to `(width, height, rgb)`.
pub fn decode(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let open = || image::ImageReader::open(path).ok()?.with_guessed_format().ok();
    let (w, h) = open()?.into_dimensions().ok()?;
    if u64::from(w) * u64::from(h) > MAX_DECODE_PX {
        return None;
    }
    let rgb = open()?.decode().ok()?.into_rgb8();
    Some((rgb.width(), rgb.height(), rgb.into_raw()))
}

/// Reads the per-monitor wallpaper, position and slideshow state.
pub fn get() -> Result<WallpaperState, String> {
    with_wallpaper(|dw| {
        // SAFETY: plain COM calls on a live interface; returned strings are freed by `take_pwstr`.
        unsafe {
            let count = dw.GetMonitorDevicePathCount().map_err(|e| e.message())?;
            let mut monitors = Vec::with_capacity(count as usize);
            for i in 0..count {
                let Ok(id) = dw.GetMonitorDevicePathAt(i).map(take_pwstr) else { continue };
                let hid = HSTRING::from(id.as_str());
                // Detached monitors stay in the list but have no rectangle.
                if id.is_empty() || dw.GetMonitorRECT(&hid).is_err() {
                    continue;
                }
                let path = dw.GetWallpaper(&hid).ok().map(take_pwstr).and_then(|s| wallpaper_path(&s));
                monitors.push(MonitorWallpaper { monitor_id: id, path });
            }
            Ok(WallpaperState {
                monitors,
                fit: dw.GetPosition().map(WallpaperFit::from_dwpos).unwrap_or_default(),
                slideshow: dw.GetStatus().is_ok_and(|s| s.0 & DSS_SLIDESHOW.0 != 0),
                background: dw.GetBackgroundColor().map(|c| c.0).unwrap_or(0),
            })
        }
    })
}

/// Sets `image` on one monitor (`Some(id)`) or on every monitor (`None`).
pub fn set(monitor_id: Option<&str>, image: &Path) -> Result<(), String> {
    validate_image(image)?;
    let id = monitor_id.map(str::to_owned);
    let path = HSTRING::from(image.as_os_str());
    with_wallpaper(move |dw| {
        let hid = id.as_deref().map(HSTRING::from);
        let mon = hid.as_ref().map_or(PCWSTR::null(), |h| PCWSTR(h.as_ptr()));
        // SAFETY: both strings outlive the synchronous call; NULL monitor = every monitor.
        unsafe { dw.SetWallpaper(mon, &path) }.map_err(|e| format!("Couldn't set the background: {}", e.message()))
    })
}

/// Sets the wallpaper position for every monitor.
pub fn set_fit(fit: WallpaperFit) -> Result<(), String> {
    with_wallpaper(move |dw| {
        // SAFETY: plain COM call on a live interface.
        unsafe { dw.SetPosition(fit.to_dwpos()) }.map_err(|e| format!("Couldn't change the fit: {}", e.message()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_roundtrips_through_dwpos() {
        for f in WallpaperFit::ALL {
            assert_eq!(WallpaperFit::from_dwpos(f.to_dwpos()), f);
            assert!(!f.label().is_empty());
        }
        assert_eq!(WallpaperFit::from_dwpos(DESKTOP_WALLPAPER_POSITION(42)), WallpaperFit::Fill);
        assert_eq!(WallpaperFit::Span.to_dwpos(), DWPOS_SPAN);
        assert_eq!(WallpaperFit::ALL.len(), 6);
    }

    #[test]
    fn paths_and_validation() {
        assert_eq!(wallpaper_path("  "), None);
        assert_eq!(wallpaper_path(r"C:\a.jpg"), Some(PathBuf::from(r"C:\a.jpg")));
        assert!(validate_image(Path::new("relative.jpg")).is_err());
        assert!(validate_image(Path::new(r"C:\Windows\notepad.exe")).is_err());
        assert!(validate_image(Path::new(r"C:\definitely\missing\aether.png")).is_err());
        let dir = std::env::temp_dir().join(format!("aether-wp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("w.PNG");
        std::fs::write(&img, b"x").unwrap();
        assert!(validate_image(&img).is_ok());
        // `set` refuses bad input before any COM call.
        assert!(set(None, Path::new("x.jpg")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_get_is_read_only() {
        // Read-only: never calls `set`/`set_fit` on the real desktop.
        if let Ok(s) = get() {
            assert!(s.monitors.iter().all(|m| !m.monitor_id.is_empty()), "{s:?}");
        }
    }
}
