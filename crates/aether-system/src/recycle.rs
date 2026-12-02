//! Recycle Bin state and actions for the dock's trash tile (`SHQueryRecycleBinW` / `IFileOperation`).
//!
//! Recycling always goes through `IFileOperation` with `FOFX_RECYCLEONDELETE` on a private STA
//! worker, so it is undoable and never deletes permanently.

use std::path::PathBuf;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IShellItem, SHChangeNotifyDeregister, SHChangeNotifyRegister,
    SHCreateItemFromParsingName, SHEmptyRecycleBinW, SHGetSpecialFolderLocation, SHQueryRecycleBinW,
    CSIDL_BITBUCKET, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    SHChangeNotifyEntry, SHCNE_ALLEVENTS, SHCNRF_NewDelivery, SHCNRF_ShellLevel, SHERB_NOCONFIRMATION,
    SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHQUERYRBINFO,
};

/// Recycle Bin contents across all drives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecycleState {
    pub items: u64,
    pub bytes: u64,
}

impl RecycleState {
    pub const fn is_empty(self) -> bool {
        self.items == 0
    }
}

/// `SHQueryRecycleBinW` over all drives; reads empty on failure.
pub fn state() -> RecycleState {
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    // SAFETY: null root = all drives; cbSize set.
    match unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) } {
        Ok(()) => RecycleState { items: info.i64NumItems.max(0) as u64, bytes: info.i64Size.max(0) as u64 },
        Err(_) => RecycleState::default(),
    }
}

/// Moves `paths` to the Recycle Bin (undoable). Never deletes permanently.
pub fn recycle(paths: &[PathBuf]) -> Result<(), String> {
    recycle_paths(paths)
}

/// Worker-STA `IFileOperation::DeleteItems` with `FOFX_RECYCLEONDELETE`; only absolute, existing
/// paths are accepted so nothing is resolved against the current directory.
pub fn recycle_paths(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    if let Some(bad) = paths.iter().find(|p| !p.is_absolute() || p.symlink_metadata().is_err()) {
        let name = bad.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Err(format!("Couldn't find \u{201C}{name}\u{201D}"));
    }
    let owned = paths.to_vec();
    std::thread::Builder::new()
        .name("aether-recycle".into())
        .spawn(move || run_sta(|| recycle_on_sta(&owned)))
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "Moving to the Recycle Bin failed".to_string())?
}

fn run_sta<R>(f: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
    // SAFETY: fresh thread; balanced with CoUninitialize when init succeeded.
    let inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    let r = f();
    if inited {
        // SAFETY: matches the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    r
}

fn recycle_on_sta(paths: &[PathBuf]) -> Result<(), String> {
    // SAFETY: COM objects live only on this STA thread.
    unsafe {
        let op: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| format!("File operation: {e}"))?;
        let flags = FOF_ALLOWUNDO.0 as u32 | FOF_NOCONFIRMATION.0 as u32 | FOF_SILENT.0 as u32 | FOF_NOERRORUI.0 as u32;
        op.SetOperationFlags(windows::Win32::UI::Shell::FILEOPERATION_FLAGS(flags | FOFX_RECYCLEONDELETE.0))
            .map_err(|e| e.to_string())?;
        for p in paths {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None::<&IBindCtx>)
                .map_err(|_| format!("Couldn't find {}", p.display()))?;
            op.DeleteItem(&item, None).map_err(|e| e.to_string())?;
        }
        op.PerformOperations().map_err(|_| "Moving to the Recycle Bin failed".to_string())?;
        if op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(false) {
            return Err("Moving to the Recycle Bin was cancelled".into());
        }
    }
    Ok(())
}

/// Empties the Recycle Bin; callers confirm first.
pub fn empty() -> Result<(), String> {
    empty_recycle_bin()
}

/// `SHEmptyRecycleBinW(SHERB_NOCONFIRMATION)`: our own confirm already ran.
pub fn empty_recycle_bin() -> Result<(), String> {
    if state().is_empty() {
        return Ok(());
    }
    // SAFETY: null owner and root = all drives.
    unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND) }
        .map_err(|_| "Couldn't empty the Recycle Bin".to_string())
}

/// Live `SHChangeNotifyRegister(CSIDL_BITBUCKET)` registration; `hwnd` receives `msg` on change.
/// Deregisters on drop.
pub struct RecycleWatch {
    id: u32,
}

impl RecycleWatch {
    /// Watches the Recycle Bin for `hwnd` (UI thread). `None` when the shell refuses.
    pub fn start(hwnd: isize, msg: u32) -> Option<Self> {
        // SAFETY: the PIDL is copied by SHChangeNotifyRegister and freed here.
        unsafe {
            let pidl: *mut ITEMIDLIST = SHGetSpecialFolderLocation(None, CSIDL_BITBUCKET as i32).ok()?;
            let entry = SHChangeNotifyEntry { pidl, fRecursive: false.into() };
            let id = SHChangeNotifyRegister(
                HWND(hwnd as *mut _),
                SHCNRF_ShellLevel | SHCNRF_NewDelivery,
                SHCNE_ALLEVENTS.0 as i32,
                msg,
                1,
                &entry,
            );
            CoTaskMemFree(Some(pidl as *const _));
            (id != 0).then_some(Self { id })
        }
    }
}

impl Drop for RecycleWatch {
    fn drop(&mut self) {
        // SAFETY: `id` came from SHChangeNotifyRegister.
        unsafe {
            let _ = SHChangeNotifyDeregister(self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Never call `empty` here: it empties the real Recycle Bin.
    #[test]
    fn refuses_unsafe_input_without_side_effects() {
        let _ = state();
        assert!(recycle(&[]).is_ok());
        assert!(recycle(&[PathBuf::from("x")]).is_err());
        assert!(recycle(&[PathBuf::from(r"C:\definitely\missing\aether-x.txt")]).is_err());
        assert!(RecycleState { items: 0, bytes: 9 }.is_empty());
    }
}
