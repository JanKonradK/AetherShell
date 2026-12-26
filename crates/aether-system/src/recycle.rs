//! Recycle Bin state and actions for the dock's trash tile (`SHQueryRecycleBinW` / `ITransferSource`).
//!
//! Recycling goes through `ITransferSource::RecycleItem` targeting `FOLDERID_RecycleBinFolder` on
//! a private STA worker. Unlike `IFileOperation::DeleteItem` with `FOF_NOCONFIRMATION` (which
//! silently falls back to permanent deletion when a file exceeds the Recycle Bin quota or sits on
//! a drive/share without a Recycle Bin), `ITransferSource::RecycleItem` only ever moves an item
//! into the Recycle Bin and returns `COPYENGINE_E_RECYCLE_*` without deleting anything when
//! recycling is not possible.

use std::path::PathBuf;

use windows::core::{HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_Transfer, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_FORCE_NUKE,
    COPYENGINE_E_RECYCLE_PATH_TOO_LONG, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_RECYCLE_UNKNOWN_ERROR,
    CSIDL_BITBUCKET, FOLDERID_RecycleBinFolder, IShellItem, ITransferSource, KF_FLAG_DEFAULT,
    SHChangeNotify, SHChangeNotifyDeregister, SHChangeNotifyEntry, SHChangeNotifyRegister,
    SHCreateItemFromParsingName, SHEmptyRecycleBinW, SHGetKnownFolderItem, SHGetSpecialFolderLocation,
    SHQueryRecycleBinW, SHCNE_ALLEVENTS, SHCNE_DELETE, SHCNE_UPDATEDIR, SHCNF_IDLIST, SHCNF_PATHW,
    SHCNRF_NewDelivery, SHCNRF_ShellLevel, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHQUERYRBINFO,
    TSF_NORMAL,
};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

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

/// User-facing explanation for a refusal or failure from `ITransferSource::RecycleItem`.
fn recycle_error_message(hr: HRESULT) -> String {
    match hr {
        COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
        | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
        | COPYENGINE_E_RECYCLE_FORCE_NUKE
        | COPYENGINE_E_RECYCLE_PATH_TOO_LONG
        | COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => {
            "Stopped: the Recycle Bin can't hold every file, and nothing is deleted for good".into()
        }
        _ => "Moving to the Recycle Bin failed".into(),
    }
}

fn recycle_on_sta(paths: &[PathBuf]) -> Result<(), String> {
    // SAFETY: COM objects live only on this STA thread.
    unsafe {
        let recycle_bin: IShellItem = SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None)
            .map_err(|_| "Couldn't open the Recycle Bin".to_string())?;
        // Resolve every path up front so a missing entry fails before moving anything.
        let mut items = Vec::with_capacity(paths.len());
        for p in paths {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None::<&IBindCtx>)
                .map_err(|_| format!("Couldn't find {}", p.display()))?;
            let parent: IShellItem = item
                .GetParent()
                .map_err(|_| "Stopped: the Recycle Bin can't hold every file, and nothing is deleted for good".to_string())?;
            let transfer: ITransferSource = parent
                .BindToHandler(None::<&IBindCtx>, &BHID_Transfer)
                .map_err(|_| "Stopped: the Recycle Bin can't hold every file, and nothing is deleted for good".to_string())?;
            items.push((p, item, transfer));
        }
        let mut moved_any = false;
        for (p, item, transfer) in items {
            match transfer.RecycleItem(&item, &recycle_bin, TSF_NORMAL.0 as u32) {
                Ok(_recycled) => {
                    moved_any = true;
                    let wide = HSTRING::from(p.as_os_str());
                    SHChangeNotify(SHCNE_DELETE, SHCNF_PATHW, Some(wide.as_ptr().cast()), None);
                }
                Err(e) => {
                    if moved_any {
                        notify_recycle_bin_updated();
                    }
                    return Err(recycle_error_message(e.code()));
                }
            }
        }
        if moved_any {
            notify_recycle_bin_updated();
        }
    }
    Ok(())
}

/// Tells Explorer and our own [`RecycleWatch`] that the Recycle Bin contents changed.
///
/// # Safety
/// Caller must have initialized COM on the current thread so `CoTaskMemFree` pairs with
/// `SHGetSpecialFolderLocation`.
unsafe fn notify_recycle_bin_updated() {
    if let Ok(pidl) = SHGetSpecialFolderLocation(None, CSIDL_BITBUCKET as i32) {
        SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_IDLIST, Some(pidl.cast()), None);
        CoTaskMemFree(Some(pidl.cast()));
    }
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
    /// Watches the Recycle Bin for `hwnd` (UI thread). `None` when `hwnd` is invalid or the shell refuses.
    pub fn start(hwnd: isize, msg: u32) -> Option<Self> {
        let target = HWND(hwnd as *mut _);
        // SAFETY: read-only window validity check before registering a shell notification.
        if hwnd == 0 || !unsafe { IsWindow(Some(target)).as_bool() } {
            return None;
        }
        // SAFETY: the PIDL is copied by SHChangeNotifyRegister and freed here.
        unsafe {
            let pidl: *mut ITEMIDLIST = SHGetSpecialFolderLocation(None, CSIDL_BITBUCKET as i32).ok()?;
            let entry = SHChangeNotifyEntry { pidl, fRecursive: false.into() };
            let id = SHChangeNotifyRegister(
                target,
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

    #[test]
    fn permanent_delete_refusal_hresults_report_no_permanent_delete() {
        for hr in [
            COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
            COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
            COPYENGINE_E_RECYCLE_FORCE_NUKE,
            COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
            COPYENGINE_E_RECYCLE_UNKNOWN_ERROR,
        ] {
            let msg = recycle_error_message(hr);
            assert!(msg.contains("nothing is deleted for good"), "{hr:?}: {msg}");
        }
        assert_eq!(recycle_error_message(HRESULT(0x80070005u32 as i32)), "Moving to the Recycle Bin failed");
    }

    // Never call `empty` here: it empties the real Recycle Bin.
    #[test]
    fn refuses_unsafe_input_without_side_effects() {
        let _ = state();
        assert!(recycle(&[]).is_ok());
        assert!(recycle(&[PathBuf::from("x")]).is_err());
        assert!(recycle(&[PathBuf::from(r"C:\definitely\missing\aether-x.txt")]).is_err());
        assert!(RecycleState { items: 0, bytes: 9 }.is_empty());
        // Invalid HWND fails acquisition cleanly without leaking PIDL or COM state.
        assert!(RecycleWatch::start(0, 0x8001).is_none());
    }

    /// Moves one newly created throwaway file in `%TEMP%` to the Windows Recycle Bin via the real
    /// `IFileOperation` + `OnlyRecycle` sink (`AETHER_LIVE_RECYCLE=1`).
    #[test]
    #[ignore = "moves a disposable temp file to the Recycle Bin"]
    fn live_recycle_throwaway_file() {
        if std::env::var("AETHER_LIVE_RECYCLE").is_err() {
            return;
        }
        let dir = std::env::temp_dir();
        let name = format!("aether-f4-throwaway-{}.txt", std::process::id());
        let path = dir.join(&name);
        std::fs::write(&path, b"aether-shell throwaway recycle test\n").expect("create throwaway temp file");
        assert!(path.exists());

        let before = state();
        recycle(&[path.clone()]).expect("recycle throwaway file on local NTFS drive");
        assert!(!path.exists(), "throwaway file should have moved out of %TEMP%");
        let after = state();
        assert!(
            after.items >= before.items.saturating_add(1),
            "Recycle Bin item count should increase: before={} after={}",
            before.items,
            after.items
        );
        eprintln!("Recycled {} -> Recycle Bin items {} -> {}", path.display(), before.items, after.items);
    }

    /// Creates a 0-byte-on-disk sparse file larger than any Recycle Bin quota (2 TiB logical size)
    /// and verifies the real `IFileOperation` + `OnlyRecycle` COM sink refuses permanent deletion
    /// and leaves the file intact on disk (`AETHER_LIVE_RECYCLE=1`).
    #[test]
    #[ignore = "creates a 0-byte sparse file too large for the Recycle Bin and verifies OnlyRecycle refuses permanent delete"]
    fn live_refuses_permanent_delete_on_oversized_sparse_file() {
        if std::env::var("AETHER_LIVE_RECYCLE").is_err() {
            return;
        }
        let path = std::env::temp_dir().join(format!("aether-f4-oversized-{}.bin", std::process::id()));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _guard = Cleanup(path.clone());
        {
            let file = std::fs::File::create(&path).expect("create temp sparse file");
            drop(file);
            let ok = std::process::Command::new("fsutil")
                .args(["sparse", "setflag"])
                .arg(&path)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            assert!(ok, "fsutil sparse setflag failed on {}", path.display());
            let file = std::fs::OpenOptions::new().write(true).open(&path).expect("reopen sparse file");
            file.set_len(2u64 * 1024 * 1024 * 1024 * 1024).expect("set 2 TiB logical sparse length");
        }

        let err = recycle(&[path.clone()]).expect_err("OnlyRecycle must refuse permanent delete when file exceeds Recycle Bin");
        assert!(
            err.contains("nothing is deleted for good"),
            "expected OnlyRecycle refusal message, got: {err}"
        );
        assert!(path.exists(), "refused file must still exist intact on disk");
        eprintln!("Refused permanent delete cleanly (file intact): {err}");
    }
}
