//! Additional Snow System actions. Hold stable target IDs for the lifetime of each menu.
use super::{app, show_menu, with_win, ActionId, MenuEntry, MenuOutcome, HWND};
use windows::core::w;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{
    Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
};

const STORAGE: usize = usize::MAX - 61;
const PICTURE: usize = usize::MAX - 62;
const ABOUT: usize = usize::MAX - 63;
fn row(i: u32, label: impl Into<String>) -> MenuEntry {
    MenuEntry::action(ActionId(i), label.into())
}
fn gib(n: u64) -> String {
    format!("{:.1} GiB", n as f64 / 1073741824.)
}

pub(super) fn open(h: HWND, id: &str) {
    let mut list = Vec::new();
    let mut targets = Vec::new();
    let (spec, advanced) = match id {
        "win.picture" => {
            list.push(row(1, "Choose picture for all displays…"));
            let mut screens = crate::appbar::enumerate_info();
            screens.sort_by_key(|s| s.rect.left);
            for (i, s) in screens.iter().enumerate() {
                if let Some(path) = &s.device_path {
                    targets.push(path.clone());
                    let label = if s.primary { "Primary" } else { "Extended" };
                    list.push(row(
                        1 + targets.len() as u32,
                        format!("Display {} · {} · {}", i + 1, label, s.friendly),
                    ));
                }
            }
            (PICTURE, "Slideshow settings in Windows")
        }
        "win.storage" => {
            for d in aether_system::storage::drives() {
                list.push(row(
                    1 + targets.len() as u32,
                    format!(
                        "{}  {} free of {}",
                        d.root,
                        gib(d.free_bytes),
                        gib(d.total_bytes)
                    ),
                ));
                targets.push(d.root);
            }
            (STORAGE, "Storage Sense in Windows")
        }
        "win.about" => {
            let snap = app::shared().snapshot.lock().clone();
            for label in [
                snap.cpu.brand.clone(),
                format!("{} logical processors", snap.cpu.cores_logical),
                format!("{} memory", gib(snap.memory.total_bytes)),
                format!("Snow {}", env!("CARGO_PKG_VERSION")),
            ] {
                if !label.is_empty() {
                    list.push(MenuEntry::Action {
                        id: ActionId(99),
                        label,
                        shortcut: None,
                        icon: None,
                        danger: false,
                        disabled: true,
                    });
                }
            }
            (ABOUT, "Windows edition and device name")
        }
        _ => return,
    };
    if !list.is_empty() {
        list.push(MenuEntry::Separator);
    }
    list.push(row(0, advanced));
    with_win(|w| w.system_targets = targets);
    show_menu(h, list, spec, (224., 76.));
}

pub(super) fn handle(spec: usize, outcome: Option<&MenuOutcome>) -> bool {
    let advanced = match spec {
        PICTURE => "ms-settings:personalization-background",
        STORAGE => "ms-settings:storagesense",
        ABOUT => "ms-settings:about",
        _ => return false,
    };
    let Some(MenuOutcome::Activated(ActionId(id))) = outcome else {
        return true;
    };
    let get = |idx: usize| with_win(|w| w.system_targets.get(idx).cloned()).flatten();
    match (spec, *id) {
        (_, 0) => app::open_target(advanced.into()),
        (STORAGE, n) => {
            if let Some(path) = get((n - 1) as usize) {
                app::open_in_manager(None, path, false);
            }
        }
        (PICTURE, n) => {
            let target = if n == 1 {
                None
            } else if let Some(path) = get((n - 2) as usize) {
                Some(path)
            } else {
                return true;
            };
            let owner = super::hwnd().0 as isize;
            app::shared().run_shell(move || {
                let Some(path) = pick(HWND(owner as *mut _)).map_err(|e| e.message())? else {
                    return Ok(String::new());
                };
                aether_system::wallpaper::set(target.as_deref(), &path)?;
                Ok("Wallpaper updated".into())
            });
        }
        _ => {}
    }
    true
}

fn pick(owner: HWND) -> windows::core::Result<Option<std::path::PathBuf>> {
    // SAFETY: run_shell initializes this worker as an STA. The shell owns the picker,
    // borrows the owner HWND only during Show and transfers the path for us to free.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(w!("Choose desktop picture"))?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: w!("Pictures"),
            pszSpec: w!("*.png;*.jpg;*.jpeg;*.bmp;*.webp;*.tif;*.avif;*.heic"),
        }])?;
        if let Err(e) = dialog.Show(Some(owner)) {
            if e.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e);
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let value = std::ffi::OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Ok(Some(value.into()))
    }
}
use std::os::windows::ffi::OsStringExt;
