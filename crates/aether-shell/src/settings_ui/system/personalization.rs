//! System ▸ Personalization: desktop background and fit (`aether_system::wallpaper`, i.e.
//! `IDesktopWallpaper` through CoCreate), the AetherShell theme (the existing palettes, untouched)
//! and the window styler / tiling settings (`[wm]`).

use std::path::PathBuf;

use aether_system::wallpaper::{WallpaperFit, WallpaperState};
use aether_ui::widgets::ButtonStyle;
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};

use super::jobs::Job;
use super::{card, note, MenuItem, MenuKind, Pick, Row, SysAct, SysState, Trail};
use crate::settings_ui::{Act, Disclosure, Item, Ui};

pub type Data = Result<WallpaperState, String>;

pub fn probe() -> Data {
    aether_system::wallpaper::get()
}

pub(super) fn fit_job(i: usize) -> Option<Job> {
    WallpaperFit::ALL.get(i).map(|f| Job::Fit(*f))
}

pub(super) fn menu(sys: &SysState) -> Vec<MenuItem> {
    let current = sys.wallpaper.as_deref().and_then(|d| d.as_ref().ok()).map(|w| w.fit);
    WallpaperFit::ALL
        .iter()
        .enumerate()
        .map(|(i, f)| MenuItem::choice(f.label(), Pick::Fit(i as u8), Some(*f) == current))
        .collect()
}

/// What the background row says: the picture's name, never its path.
fn background_summary(w: &WallpaperState) -> String {
    if w.slideshow {
        return "Slideshow (change it in Windows)".into();
    }
    let names: Vec<String> = w
        .monitors
        .iter()
        .filter_map(|m| m.path.as_ref()?.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    match names.first() {
        None => "Solid color".into(),
        Some(first) if names.iter().all(|n| n == first) => first.clone(),
        Some(_) => format!("{} pictures", names.len()),
    }
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    let st = ui.st;
    match st.sys.wallpaper.as_deref() {
        None => note(ui, "Reading your desktop background\u{2026}"),
        Some(Err(e)) => note(ui, &format!("Couldn't read the desktop background: {e}")),
        Some(Ok(w)) => {
            let rows = [
                Row::new("Background", Trail::Button("Browse\u{2026}", ButtonStyle::Secondary, Act::Sys(SysAct::Browse)))
                    .detail(background_summary(w))
                    .spec("system.personalization.wallpaper"),
                Row::new("Fit", Trail::Picker(w.fit.label().into(), MenuKind::Fit)),
            ];
            card(ui, "Desktop background", &rows);
        }
    }
    ui.card("AetherShell theme", &[Item::Spec("theme")]);
    ui.card(
        "Window styling",
        &[
            Item::Spec("wm.enabled"),
            Item::Spec("wm.focus_border"),
            Item::Spec("wm.caption_tint"),
            Item::Spec("wm.corners"),
            Item::Spec("wm.dark_titlebars"),
        ],
    );
    ui.card(
        "Window tiling",
        &[
            Item::Spec("wm.tiling_chords"),
            Item::Spec("wm.gap_dip"),
            Item::More(Disclosure::WmExclude, "Excluded apps", &[Item::Spec("wm.exclude_exes")]),
        ],
    );
}

/// Opens the picture picker (owned by the Settings window) on this STA thread and sets the choice on
/// every monitor. Cancel is silent.
pub(super) fn browse(owner: isize) -> Option<(String, bool)> {
    // SAFETY: STA for the dialog on this worker thread; balanced below.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    let picked = pick_image(HWND(owner as *mut _));
    if init {
        // SAFETY: matches the successful CoInitializeEx; the dialog is released.
        unsafe { CoUninitialize() };
    }
    let path = picked?;
    Some(match aether_system::wallpaper::set(None, &path) {
        Ok(()) => ("Desktop background changed".into(), true),
        Err(e) => (e, false),
    })
}

fn pick_image(owner: HWND) -> Option<PathBuf> {
    // SAFETY: COM is initialised (STA) on this thread; the returned string is freed.
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filters = [
            COMDLG_FILTERSPEC { pszName: w!("Pictures"), pszSpec: w!("*.jpg;*.jpeg;*.png;*.bmp;*.gif;*.webp;*.jfif") },
            COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
        ];
        dlg.SetFileTypes(&filters).ok()?;
        let title = HSTRING::from("Choose a desktop background");
        let _ = dlg.SetTitle(&title);
        let opts = dlg.GetOptions().ok()?;
        dlg.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM).ok()?;
        let owner = (!owner.is_invalid()).then_some(owner);
        dlg.Show(owner).ok()?;
        let item = dlg.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        path.map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_system::wallpaper::MonitorWallpaper;

    #[test]
    fn background_is_named_by_picture_never_by_path() {
        let mon = |p: Option<&str>| MonitorWallpaper { monitor_id: "m".into(), path: p.map(PathBuf::from) };
        let mut w = WallpaperState { monitors: vec![mon(Some(r"C:\Pics\lake.jpg"))], ..Default::default() };
        assert_eq!(background_summary(&w), "lake");
        w.monitors.push(mon(Some(r"D:\x\city.png")));
        assert_eq!(background_summary(&w), "2 pictures");
        w.monitors = vec![mon(None)];
        assert_eq!(background_summary(&w), "Solid color");
        w.slideshow = true;
        assert!(background_summary(&w).starts_with("Slideshow"));
    }

    #[test]
    fn fit_menu_checks_the_current_fit() {
        let sys = crate::settings_ui::system::tests::sample();
        let m = menu(&sys);
        assert_eq!(m.len(), WallpaperFit::ALL.len());
        assert_eq!(m.iter().filter(|x| x.checked).count(), 1);
        assert!(matches!(fit_job(1), Some(Job::Fit(WallpaperFit::Fit))));
        assert!(fit_job(99).is_none());
    }
}
