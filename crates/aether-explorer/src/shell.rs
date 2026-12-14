//! Native shell helpers: "More options…" (`IContextMenu` + `TrackPopupMenuEx`), verbs such as
//! Properties, clipboard file lists (`CF_HDROP` + `Preferred DropEffect`), Recycle Bin listing and
//! confirmations. These load third-party shell extensions, which is why Aether Files runs out of
//! the shell process.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use aether_files::listing::Entry;
use windows::core::{Interface, HSTRING, PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IContextMenu, IContextMenu3, IEnumShellItems, IShellFolder, IShellItem, ILFree, SHBindToParent, SHGetKnownFolderItem, SHObjectProperties,
    SHParseDisplayName, BHID_EnumItems, CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, CMIC_MASK_PTINVOKE, FOLDERID_RecycleBinFolder,
    KF_FLAG_DEFAULT, SHOP_FILEPATH, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, MessageBoxW, TrackPopupMenuEx, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, SW_SHOWNORMAL, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};

const CF_HDROP: u32 = 15;
const CF_UNICODETEXT: u32 = 13;
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
const DROPEFFECT_MOVE: u32 = 2;
const ID_FIRST: u32 = 1;
const ID_LAST: u32 = 0x7FFF;

thread_local! {
    /// The native menu being tracked: owner-drawn submenus (Send to, Open with) need it.
    static ACTIVE_MENU: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

/// Releases any cached native shell context menu before COM teardown.
pub fn clear_active_menu() {
    let _ = ACTIVE_MENU.try_with(|m| {
        if let Ok(mut g) = m.try_borrow_mut() {
            g.take();
        }
    });
}

/// Forwards owner-draw / submenu messages to the native menu while it is open.
pub fn forward_menu_msg(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if !matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    ACTIVE_MENU.with(|m| {
        let m = m.borrow();
        let cm = m.as_ref()?;
        let mut out = LRESULT(0);
        // SAFETY: the menu object is alive for the duration of TrackPopupMenuEx.
        unsafe { cm.HandleMenuMsg2(msg, wp, lp, Some(&mut out)) }.ok()?;
        Some(out)
    })
}

/// Absolute PIDLs freed on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for p in self.0.drain(..) {
            // SAFETY: each PIDL came from SHParseDisplayName and is freed once.
            unsafe { ILFree(Some(p)) };
        }
    }
}

/// `IContextMenu` of `paths` (all in one folder) via `SHBindToParent` + `GetUIObjectOf`.
unsafe fn context_menu(hwnd: HWND, paths: &[PathBuf]) -> Result<(IContextMenu, Pidls), String> {
    let mut abs = Pidls(Vec::new());
    for p in paths {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(p.as_os_str()), None::<&IBindCtx>, &mut pidl, 0, None).map_err(|e| e.message().to_string())?;
        abs.0.push(pidl);
    }
    let mut folder: Option<IShellFolder> = None;
    let mut children: Vec<*const ITEMIDLIST> = Vec::new();
    for &pidl in &abs.0 {
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        let f: IShellFolder = SHBindToParent(pidl, Some(&mut child)).map_err(|e| e.message().to_string())?;
        children.push(child);
        folder.get_or_insert(f);
    }
    let folder = folder.ok_or("Nothing selected")?;
    let cm: IContextMenu = folder.GetUIObjectOf(hwnd, &children, None).map_err(|e| e.message().to_string())?;
    Ok((cm, abs))
}

/// "More options…": the native shell context menu at `pt` (screen pixels).
pub fn more_options(hwnd: HWND, paths: &[PathBuf], pt: (i32, i32)) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    // SAFETY: COM on this STA; the menu, PIDLs and HMENU are released before returning.
    unsafe {
        let (cm, _pidls) = context_menu(hwnd, paths)?;
        let menu = CreatePopupMenu().map_err(|e| e.message().to_string())?;
        let hr = cm.QueryContextMenu(menu, 0, ID_FIRST, ID_LAST, CMF_NORMAL | CMF_EXPLORE);
        if hr.is_err() {
            let _ = DestroyMenu(menu);
            return Err(hr.message().to_string());
        }
        ACTIVE_MENU.with(|m| *m.borrow_mut() = cm.cast::<IContextMenu3>().ok());
        let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.0, pt.1, hwnd, None).0 as u32;
        ACTIVE_MENU.with(|m| *m.borrow_mut() = None);
        let result = if cmd >= ID_FIRST {
            let id = (cmd - ID_FIRST) as usize;
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                hwnd,
                lpVerb: PCSTR(id as *const u8),
                lpVerbW: PCWSTR(id as *const u16),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: POINT { x: pt.0, y: pt.1 },
                ..Default::default()
            };
            cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO).map_err(|e| e.message().to_string())
        } else {
            Ok(())
        };
        let _ = DestroyMenu(menu);
        result
    }
}

/// Invokes a canonical verb (`"properties"`, `"delete"`, …) on `paths`.
pub fn invoke_verb(hwnd: HWND, paths: &[PathBuf], verb: &str) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let a: Vec<u8> = verb.bytes().chain(Some(0)).collect();
    let w: Vec<u16> = verb.encode_utf16().chain(Some(0)).collect();
    // SAFETY: COM on this STA; the verb strings outlive the call.
    unsafe {
        let (cm, _pidls) = context_menu(hwnd, paths)?;
        let menu = CreatePopupMenu().map_err(|e| e.message().to_string())?;
        let _ = cm.QueryContextMenu(menu, 0, ID_FIRST, ID_LAST, CMF_NORMAL);
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE,
            hwnd,
            lpVerb: PCSTR(a.as_ptr()),
            lpVerbW: PCWSTR(w.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let r = cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO).map_err(|e| e.message().to_string());
        let _ = DestroyMenu(menu);
        r
    }
}

/// The shell Properties sheet (one item: `SHObjectProperties`; several: the `properties` verb).
pub fn properties(hwnd: HWND, paths: &[PathBuf]) -> Result<(), String> {
    match paths {
        [] => Ok(()),
        [one] => {
            // SAFETY: NUL-terminated path; the sheet is modeless and owned by `hwnd`.
            let ok = unsafe { SHObjectProperties(Some(hwnd), SHOP_FILEPATH, &HSTRING::from(one.as_os_str()), PCWSTR::null()) };
            if ok.as_bool() {
                Ok(())
            } else {
                invoke_verb(hwnd, paths, "properties")
            }
        }
        many => invoke_verb(hwnd, many, "properties"),
    }
}

/// Yes / No confirmation owned by `hwnd` (No is the default).
pub fn confirm(hwnd: HWND, title: &str, text: &str) -> bool {
    // SAFETY: modal message box with NUL-terminated strings.
    unsafe { MessageBoxW(Some(hwnd), &HSTRING::from(text), &HSTRING::from(title), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES }
}

/// RAII clipboard session.
struct Clip;

impl Clip {
    fn open(hwnd: HWND) -> Option<Self> {
        for _ in 0..5 {
            // SAFETY: balanced by Drop.
            if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
                return Some(Clip);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }

    fn bytes(&self, format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open; the HGLOBAL is only read while locked.
        unsafe {
            let h = GetClipboardData(format).ok()?;
            let g = HGLOBAL(h.0);
            let size = GlobalSize(g);
            let p = GlobalLock(g);
            if p.is_null() {
                return None;
            }
            let out = std::slice::from_raw_parts(p as *const u8, size).to_vec();
            let _ = GlobalUnlock(g);
            Some(out)
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        // SAFETY: matches the successful OpenClipboard.
        let _ = unsafe { CloseClipboard() };
    }
}

fn drop_effect_format() -> u32 {
    // SAFETY: NUL-terminated literal.
    unsafe { RegisterClipboardFormatW(&HSTRING::from("Preferred DropEffect")) }
}

/// Files on the clipboard and whether they were cut (`Preferred DropEffect` = move).
pub fn clipboard_files(hwnd: HWND) -> Option<(Vec<PathBuf>, bool)> {
    // SAFETY: plain availability query.
    if unsafe { IsClipboardFormatAvailable(CF_HDROP) }.is_err() {
        return None;
    }
    let clip = Clip::open(hwnd)?;
    let paths = aether_oleio::drop::parse_hdrop_bytes(&clip.bytes(CF_HDROP)?);
    let cut = clip.bytes(drop_effect_format()).and_then(|b| b.get(..4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))).is_some_and(|e| e & DROPEFFECT_MOVE != 0);
    (!paths.is_empty()).then_some((paths, cut))
}

/// Puts `paths` on the clipboard; `cut` marks them for a move on paste.
pub fn set_clipboard_files(hwnd: HWND, paths: &[PathBuf], cut: bool) -> Result<(), String> {
    let strings: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let payload = if cut { aether_oleio::drag::ClipPayload::files(strings, false) } else { aether_oleio::drag::build_clip_payload(&strings) };
    aether_oleio::drag::write_clipboard(Some(hwnd), &payload)?;
    if cut {
        let _clip = Clip::open(hwnd).ok_or("The clipboard is busy")?;
        // SAFETY: we own the clipboard (write_clipboard emptied it for `hwnd`); on success the
        // system takes the HGLOBAL.
        unsafe {
            let g = GlobalAlloc(GMEM_MOVEABLE, 4).map_err(|e| e.message().to_string())?;
            let p = GlobalLock(g) as *mut u32;
            if !p.is_null() {
                *p = DROPEFFECT_MOVE;
                let _ = GlobalUnlock(g);
            }
            SetClipboardData(drop_effect_format(), Some(HANDLE(g.0))).map_err(|e| e.message().to_string())?;
        }
    }
    Ok(())
}

/// Empties the clipboard (after a cut-and-paste).
pub fn clear_clipboard(hwnd: HWND) {
    if let Some(_c) = Clip::open(hwnd) {
        // SAFETY: the clipboard is open.
        let _ = unsafe { EmptyClipboard() };
    }
}

/// Text on the clipboard (`CF_UNICODETEXT`), for the text fields.
pub fn clipboard_text(hwnd: HWND) -> Option<String> {
    // SAFETY: plain availability query.
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
        return None;
    }
    let clip = Clip::open(hwnd)?;
    let b = clip.bytes(CF_UNICODETEXT)?;
    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    Some(String::from_utf16_lossy(&units))
}

unsafe fn take_pwstr(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

/// Items in the Recycle Bin: original name for display, the `$R…` file for operations.
/// Needs COM on this thread.
pub fn list_recycle_bin() -> Result<Vec<Entry>, String> {
    use std::os::windows::fs::MetadataExt;
    let mut out = Vec::new();
    // SAFETY: COM calls on this thread; every returned string is freed by `take_pwstr`.
    unsafe {
        let bin: IShellItem = SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None).map_err(|e| e.message().to_string())?;
        let items: IEnumShellItems = bin.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems).map_err(|e| e.message().to_string())?;
        loop {
            let mut batch: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else { break };
            let Ok(fs) = item.GetDisplayName(SIGDN_FILESYSPATH).map(|p| take_pwstr(p)) else { continue };
            let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).map(|p| take_pwstr(p)).unwrap_or_default();
            let fs = PathBuf::from(fs);
            let Some(dir) = fs.parent() else { continue };
            let md = std::fs::symlink_metadata(&fs).ok();
            let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
            let shown = if name.is_empty() { crate::model::display_name(&fs) } else { name };
            let mut e = Entry::new(dir, &shown, is_dir, md.as_ref().map_or(0, |m| m.file_size()), md.as_ref().map_or(0, |m| m.last_write_time()));
            e.path = fs;
            out.push(e);
            if out.len() >= 50_000 {
                break;
            }
        }
    }
    Ok(out)
}

/// Opens a file with its default handler.
pub fn open_default(path: &Path) -> Result<(), String> {
    aether_system::open_file(&path.to_string_lossy())
}
