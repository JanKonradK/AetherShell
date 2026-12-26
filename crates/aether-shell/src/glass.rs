//! Feeds the wallpaper glass ([`aether_ui::frost`]): reads the wallpaper on a short-lived worker
//! whenever it, the displays or the surface style change, and publishes the result on the UI
//! thread. Nothing runs, and nothing is held in memory, unless the Glass surface is chosen.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use aether_system::wallpaper::{self, WallpaperFit};
use aether_ui::frost::{self, Backdrop, Fit, Picture};
use aether_ui::present::RectPx;
use parking_lot::Mutex;

use crate::app;

/// Slideshows and other apps change the wallpaper without telling anyone; its cached copy's
/// timestamp is looked at no more often than this.
const CHECK_EVERY: Duration = Duration::from_secs(5);

static READY: Mutex<Option<Vec<Backdrop>>> = Mutex::new(None);
static LOADING: AtomicBool = AtomicBool::new(false);
/// Bumped by forced requests, so one that arrives during a load runs again afterwards.
static WANT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static STAMP: Cell<Option<SystemTime>> = const { Cell::new(None) };
    static CHECKED: Cell<Option<Instant>> = const { Cell::new(None) };
    static LOADED: Cell<bool> = const { Cell::new(false) };
}

/// Brings the glass in line with the config and the desktop. Cheap when nothing changed.
/// `force` reloads the wallpaper (display change, wallpaper broadcast).
pub fn sync(force: bool) {
    let tokens = app::tokens();
    if !frost::wanted(&tokens) {
        if LOADED.replace(false) {
            frost::clear();
        }
        CHECKED.set(None);
        return;
    }
    frost::retone(&tokens);
    let now = Instant::now();
    if !force && CHECKED.get().is_some_and(|t| now.saturating_duration_since(t) < CHECK_EVERY) {
        return;
    }
    CHECKED.set(Some(now));
    let stamp = wallpaper::transcoded_copy().and_then(|p| p.metadata().ok()?.modified().ok());
    let changed = STAMP.replace(stamp) != stamp;
    if force || changed || !LOADED.get() {
        LOADED.set(true);
        WANT.fetch_add(1, Ordering::AcqRel);
        start();
    }
}

fn start() {
    if LOADING.swap(true, Ordering::AcqRel) {
        return;
    }
    let seen = WANT.load(Ordering::Acquire);
    let bar = app::windows().bar.0 as isize;
    let spawned = std::thread::Builder::new().name("aether-glass".into()).spawn(move || {
        *READY.lock() = Some(load());
        LOADING.store(false, Ordering::Release);
        // SAFETY: posting to our own window; a stale handle only fails.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(windows::Win32::Foundation::HWND(bar as *mut _)),
                crate::msg::WM_APP_GLASS,
                windows::Win32::Foundation::WPARAM(seen as usize),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    });
    if spawned.is_err() {
        LOADING.store(false, Ordering::Release);
    }
}

/// `WM_APP_GLASS`: a load finished for request `seen`.
pub fn on_ready(seen: usize) {
    let Some(sources) = READY.lock().take() else { return };
    let tokens = app::tokens();
    if !frost::wanted(&tokens) {
        return;
    }
    frost::publish(sources, &tokens);
    app::repaint_all();
    if WANT.load(Ordering::Acquire) != seen as u64 {
        start();
    }
}

/// Every display's backdrop. A display whose picture cannot be read shows the desktop colour.
fn load() -> Vec<Backdrop> {
    let Ok((displays, fit, background)) = wallpaper::placements() else { return Vec::new() };
    let rects: Vec<RectPx> = displays.iter().map(|d| RectPx::new(d.rect.0, d.rect.1, d.rect.2, d.rect.3)).collect();
    let all = rects.iter().copied().reduce(|a, b| RectPx::new(a.l.min(b.l), a.t.min(b.t), a.r.max(b.r), a.b.max(b.b)));
    let mut out = Vec::with_capacity(rects.len());
    let mut last: Option<(std::path::PathBuf, Option<(u32, u32, Vec<u8>)>)> = None;
    for (d, rect) in displays.iter().zip(&rects) {
        let pic = d.path.as_ref().and_then(|p| {
            // Displays usually share one picture; keep a single decoded one alive.
            if last.as_ref().is_none_or(|(q, _)| q != p) {
                let pixels = wallpaper::decode(p).or_else(|| wallpaper::decode(&wallpaper::transcoded_copy()?));
                last = Some((p.clone(), pixels));
            }
            last.as_ref()?.1.as_ref()
        });
        let area = if fit == WallpaperFit::Span { all.unwrap_or(*rect) } else { *rect };
        let picture = pic.map_or(Picture { width: 1, height: 1, rgb: &background }, |(w, h, rgb)| Picture { width: *w, height: *h, rgb });
        let fit = if pic.is_some() { map_fit(fit) } else { Fit::Stretch };
        out.extend(frost::build(&picture, fit, *rect, area, background));
    }
    out
}

fn map_fit(fit: WallpaperFit) -> Fit {
    match fit {
        WallpaperFit::Center => Fit::Center,
        WallpaperFit::Tile => Fit::Tile,
        WallpaperFit::Stretch => Fit::Stretch,
        WallpaperFit::Fit => Fit::Fit,
        // A spanned picture fills the whole virtual desktop.
        WallpaperFit::Fill | WallpaperFit::Span => Fit::Fill,
    }
}
