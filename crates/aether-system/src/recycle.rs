//! Recycle Bin state and actions for the dock's trash tile (`SHQueryRecycleBinW` / `IFileOperation`).
//!
//! Recycling always goes through `IFileOperation` with `FOFX_RECYCLEONDELETE` on a private STA
//! worker. Windows would delete for good where there is no Recycle Bin (network folders, some USB
//! drives) or where a file is too big for it; [`OnlyRecycle`] refuses that.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::{implement, Ref, Result as WinResult, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{E_ABORT, HWND};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem, SHChangeNotifyDeregister, SHChangeNotifyRegister,
    SHCreateItemFromParsingName, SHEmptyRecycleBinW, SHGetSpecialFolderLocation, SHQueryRecycleBinW,
    CSIDL_BITBUCKET, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    SHChangeNotifyEntry, SHCNE_ALLEVENTS, SHCNRF_NewDelivery, SHCNRF_ShellLevel, SHERB_NOCONFIRMATION,
    SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHQUERYRBINFO, TSF_DELETE_RECYCLE_IF_POSSIBLE,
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

/// Lets an item go only when it goes to the Recycle Bin.
#[implement(IFileOperationProgressSink)]
struct OnlyRecycle {
    refused: Arc<AtomicBool>,
}

#[rustfmt::skip]
impl IFileOperationProgressSink_Impl for OnlyRecycle_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Ref<'_, IShellItem>) -> WinResult<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0 {
            return Ok(());
        }
        self.refused.store(true, Ordering::Release);
        Err(E_ABORT.into())
    }
    fn StartOperations(&self) -> WinResult<()> { Ok(()) }
    fn FinishOperations(&self, _: HRESULT) -> WinResult<()> { Ok(()) }
    fn PreRenameItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> WinResult<()> { Ok(()) }
    fn PostRenameItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Ok(()) }
    fn PreMoveItem(&self, _: u32, _: Ref<'_, IShellItem>, _: Ref<'_, IShellItem>, _: &PCWSTR) -> WinResult<()> { Ok(()) }
    fn PostMoveItem(&self, _: u32, _: Ref<'_, IShellItem>, _: Ref<'_, IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Ok(()) }
    fn PreCopyItem(&self, _: u32, _: Ref<'_, IShellItem>, _: Ref<'_, IShellItem>, _: &PCWSTR) -> WinResult<()> { Ok(()) }
    fn PostCopyItem(&self, _: u32, _: Ref<'_, IShellItem>, _: Ref<'_, IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Ok(()) }
    fn PostDeleteItem(&self, _: u32, _: Ref<'_, IShellItem>, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Ok(()) }
    fn PreNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> WinResult<()> { Ok(()) }
    fn PostNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Ok(()) }
    fn UpdateProgress(&self, _: u32, _: u32) -> WinResult<()> { Ok(()) }
    fn ResetTimer(&self) -> WinResult<()> { Ok(()) }
    fn PauseTimer(&self) -> WinResult<()> { Ok(()) }
    fn ResumeTimer(&self) -> WinResult<()> { Ok(()) }
}

fn recycle_on_sta(paths: &[PathBuf]) -> Result<(), String> {
    // SAFETY: COM objects live only on this STA thread.
    unsafe {
        let op: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| format!("File operation: {e}"))?;
        let flags = FOF_ALLOWUNDO.0 as u32 | FOF_NOCONFIRMATION.0 as u32 | FOF_SILENT.0 as u32 | FOF_NOERRORUI.0 as u32;
        op.SetOperationFlags(windows::Win32::UI::Shell::FILEOPERATION_FLAGS(flags | FOFX_RECYCLEONDELETE.0))
            .map_err(|e| e.to_string())?;
        let refused = Arc::new(AtomicBool::new(false));
        let sink: IFileOperationProgressSink = OnlyRecycle { refused: refused.clone() }.into();
        op.Advise(&sink).map_err(|e| e.to_string())?;
        for p in paths {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None::<&IBindCtx>)
                .map_err(|_| format!("Couldn't find {}", p.display()))?;
            op.DeleteItem(&item, None).map_err(|e| e.to_string())?;
        }
        let done = op.PerformOperations();
        if refused.load(Ordering::Acquire) {
            return Err("Stopped: the Recycle Bin can't hold every file, and nothing is deleted for good".into());
        }
        done.map_err(|_| "Moving to the Recycle Bin failed".to_string())?;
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
    fn only_items_bound_for_the_bin_may_go() {
        let refused = Arc::new(AtomicBool::new(false));
        let sink: IFileOperationProgressSink = OnlyRecycle { refused: refused.clone() }.into();
        // SAFETY: a plain call into our own object; the item is not looked at.
        unsafe {
            assert!(sink.PreDeleteItem(TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 | 1, None).is_ok());
            assert!(!refused.load(Ordering::Acquire));
            assert!(sink.PreDeleteItem(1, None).is_err());
        }
        assert!(refused.load(Ordering::Acquire));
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
}
