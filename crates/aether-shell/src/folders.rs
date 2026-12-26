//! Folders with a tile in the Dock and a tab in Recent: Screenshots, Downloads and any the user
//! adds (`dock.folders`).

use std::path::{Path, PathBuf};

use aether_types::{Config, DockConfig, FileEntry};
use parking_lot::Mutex;

/// Files read of one folder, newest first.
pub const LISTED: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Folder {
    Screenshots,
    Downloads,
    Other(PathBuf),
}

/// What tells a folder apart on its tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mark {
    Picture,
    Arrow,
    Letter(char),
}

/// Identity of an entry of `dock.folders`.
pub fn id_of(entry: &str) -> u64 {
    crate::dock::fnv64(&entry.trim().to_ascii_lowercase())
}

impl Folder {
    /// The folder an entry of `dock.folders` stands for.
    pub fn parse(entry: &str) -> Self {
        match entry.trim() {
            e if e.eq_ignore_ascii_case(DockConfig::SCREENSHOTS) => Self::Screenshots,
            e if e.eq_ignore_ascii_case(DockConfig::DOWNLOADS) => Self::Downloads,
            e => Self::Other(PathBuf::from(e)),
        }
    }

    pub fn entry(&self) -> String {
        match self {
            Self::Screenshots => DockConfig::SCREENSHOTS.into(),
            Self::Downloads => DockConfig::DOWNLOADS.into(),
            Self::Other(p) => p.to_string_lossy().into_owned(),
        }
    }

    pub fn id(&self) -> u64 {
        id_of(&self.entry())
    }

    pub fn title(&self) -> String {
        match self {
            Self::Screenshots => "Screenshots".into(),
            Self::Downloads => "Downloads".into(),
            Self::Other(p) => p.file_name().map_or_else(|| p.to_string_lossy().trim_end_matches('\\').to_string(), |n| n.to_string_lossy().into_owned()),
        }
    }

    pub fn mark(&self) -> Mark {
        match self {
            Self::Screenshots => Mark::Picture,
            Self::Downloads => Mark::Arrow,
            Self::Other(_) => Mark::Letter(self.title().chars().find(|c| c.is_alphanumeric()).and_then(|c| c.to_uppercase().next()).unwrap_or('#')),
        }
    }

    pub const fn empty(&self) -> &'static str {
        match self {
            Self::Screenshots => "No screenshots yet",
            Self::Downloads => "No downloads yet",
            Self::Other(_) => "This folder is empty",
        }
    }

    pub fn path(&self, cfg: &Config) -> Option<PathBuf> {
        let set = |d: &str| Some(d.trim()).filter(|d| !d.is_empty()).map(PathBuf::from);
        match self {
            Self::Screenshots => set(&cfg.screenshots_dir).or_else(aether_system::resolve_screenshots_dir),
            Self::Downloads => cfg.media.downloads_dir.as_deref().and_then(set).or_else(dirs::download_dir),
            Self::Other(p) => Some(p.clone()),
        }
    }

    /// The newest items; `None` when the folder cannot be read. Screenshots include the folders
    /// inside, because some tools keep one a month.
    pub fn list(&self, cfg: &Config) -> Option<Vec<FileEntry>> {
        use aether_files::scanner::{list_folder, list_media_tree, list_recent_files};
        let dir = self.path(cfg).filter(|d| std::fs::read_dir(d).is_ok())?;
        Some(match self {
            Self::Screenshots => list_media_tree(&dir, LISTED),
            Self::Downloads => list_recent_files(&dir, LISTED),
            Self::Other(_) => list_folder(&dir, LISTED),
        })
    }
}

/// The folders in their order; never none, so Recent always has something to show.
pub fn all(cfg: &Config) -> Vec<Folder> {
    let list: Vec<Folder> = cfg.dock.folder_list().into_iter().map(Folder::parse).collect();
    if list.is_empty() { vec![Folder::Screenshots, Folder::Downloads] } else { list }
}

pub fn by_id(cfg: &Config, id: u64) -> Option<Folder> {
    all(cfg).into_iter().find(|f| f.id() == id)
}

/// The entry for a chosen path: Screenshots and Downloads keep following the system.
fn entry_for(path: &Path, cfg: &Config) -> String {
    let text = path.to_string_lossy();
    let same = |f: &Folder| f.path(cfg).is_some_and(|p| p.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(text.trim_end_matches('\\')));
    [Folder::Screenshots, Folder::Downloads].into_iter().find(same).unwrap_or_else(|| Folder::Other(path.into())).entry()
}

/// Gives folders a tile and says what happened.
pub fn add(paths: &[PathBuf]) {
    let mut added = Vec::new();
    crate::app::edit_config(|c| {
        if !std::mem::replace(&mut c.dock.stacks, true) && c.dock.folders == DockConfig::default_folders() {
            // The tiles were off: only what is added now should appear.
            c.dock.folders.clear();
        }
        for p in paths {
            let entry = entry_for(p, c);
            if c.dock.add_folder(&entry) {
                added.push(Folder::parse(&entry).title());
            }
        }
        if c.dock.folder_list().is_empty() {
            c.dock.folders = DockConfig::default_folders();
        }
    });
    crate::dock::refresh_config();
    match added.as_slice() {
        [] if crate::app::config().dock.folder_list().len() >= DockConfig::FOLDERS_MAX => {
            crate::app::set_bar_toast(format!("There is room for {} folders", DockConfig::FOLDERS_MAX), false);
        }
        [] => crate::app::set_bar_toast("This folder is already there".into(), true),
        [one] => crate::app::set_bar_toast(format!("Added {}", crate::recent::fit_name(one, 28)), true),
        many => crate::app::set_bar_toast(format!("Added {} folders", many.len()), true),
    }
}

/// Takes the folder's tile and tab away; the folder itself is not touched.
pub fn remove(folder: &Folder) {
    crate::app::edit_config(|c| c.dock.remove_folder(&folder.entry()));
    crate::dock::refresh_config();
}

pub fn open(folder: &Folder) {
    match folder.path(&crate::app::config()) {
        Some(d) => crate::app::open_folder(&d),
        None => crate::app::set_bar_toast(format!("Couldn't find the {} folder", folder.title()), false),
    }
}

// ---- Choosing one ----------------------------------------------------------------------------

/// Chosen in the dialog, on its way to the UI thread.
static PICKED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Asks for folders to add. The dialog runs on a thread of its own.
pub fn choose() {
    // The answer comes back through this window.
    if crate::control_center::pop::owner().is_none() {
        return;
    }
    crate::app::shared().run_shell(|| {
        let picked = pick().map_err(|e| e.message())?;
        if !picked.is_empty() {
            *PICKED.lock() = picked;
            crate::app::shared().notify_pop(crate::worker::POP_DATA_FOLDER);
        }
        Ok(String::new())
    });
}

/// The dialog was answered ([`crate::worker::POP_DATA_FOLDER`]).
pub fn chosen() {
    let paths = std::mem::take(&mut *PICKED.lock());
    if !paths.is_empty() {
        add(&paths);
    }
}

fn pick() -> windows::core::Result<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::w;
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    // SAFETY: `run_shell` made this thread an STA. The shell owns the dialog and hands over each
    // path, which is freed here.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_ALLOWMULTISELECT)?;
        dialog.SetTitle(w!("Add folders to the Dock"))?;
        dialog.SetOkButtonLabel(w!("Add"))?;
        if let Err(e) = dialog.Show(None) {
            return if e.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() { Ok(Vec::new()) } else { Err(e) };
        }
        let items = dialog.GetResults()?;
        let mut out = Vec::new();
        for i in 0..items.GetCount()? {
            let path = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            out.push(PathBuf::from(std::ffi::OsString::from_wide(path.as_wide())));
            CoTaskMemFree(Some(path.0.cast()));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_have_a_name_a_mark_and_an_identity() {
        let work = Folder::parse(r" D:\Projects\invoices ");
        assert_eq!((work.title().as_str(), work.mark()), ("invoices", Mark::Letter('I')));
        assert_eq!((Folder::parse(r"D:\").title().as_str(), Folder::parse(r"D:\").mark()), ("D:", Mark::Letter('D')));
        assert_eq!(Folder::parse(r"D:\...").mark(), Mark::Letter('#'));
        for e in ["Screenshots", "downloads", r"D:\Work"] {
            assert_eq!(Folder::parse(e).id(), id_of(&e.to_uppercase()), "{e}");
        }
        let mut cfg = Config { screenshots_dir: r"C:\Shots".into(), ..Config::default() };
        assert_eq!(all(&cfg), [Folder::Screenshots, Folder::Downloads]);
        cfg.dock.folders = vec![r"D:\Work".into(), "downloads".into()];
        assert_eq!(all(&cfg), [Folder::Other(r"D:\Work".into()), Folder::Downloads]);
        assert_eq!(by_id(&cfg, id_of(r"d:\work")), Some(Folder::Other(r"D:\Work".into())));
        assert_eq!(by_id(&cfg, Folder::Screenshots.id()), None);
        // Choosing the screenshots folder by hand is the same as Screenshots.
        assert_eq!(entry_for(Path::new(r"c:\shots\"), &cfg), "screenshots");
        assert_eq!(entry_for(Path::new(r"C:\Shots\2026-12"), &cfg), r"C:\Shots\2026-12");
        cfg.dock.folders.clear();
        assert_eq!(all(&cfg).len(), 2, "Recent is never without a folder");
    }

    #[test]
    fn a_folder_that_is_gone_is_not_an_empty_one() {
        let dir = std::env::temp_dir().join(format!("aether-folders-{}", std::process::id()));
        let f = Folder::Other(dir.clone());
        assert_eq!(f.list(&Config::default()), None);
        std::fs::create_dir_all(dir.join("inside")).unwrap();
        let l = f.list(&Config::default()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(l.iter().map(|e| (e.name.as_str(), e.is_dir)).collect::<Vec<_>>(), [("inside", true)]);
    }
}
