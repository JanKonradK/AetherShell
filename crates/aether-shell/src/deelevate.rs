//! Post-role-dispatch de-elevation via Explorer desktop shell COM (`IShellWindows` -> `IShellDispatch2`).

use std::mem::ManuallyDrop;

use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Security::{
    GetTokenInformation, TokenElevationType, TokenElevationTypeFull, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IServiceProvider, CLSCTX_LOCAL_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Variant::{
    VariantClear, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BSTR, VT_I4,
};
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser,
    ShellWindows, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub const NO_DEELEVATE_ARG: &str = "--no-deelevate";

pub enum DeElevateStatus {
    /// Already medium/standard or UAC-off / built-in admin (`TokenElevationType != Full`).
    Continue { running_elevated: bool },
    /// Successfully relaunched medium-IL child through Explorer; caller should exit before acquiring mutex.
    RelaunchedExit,
}

/// Checks token elevation ONLY for the main shell role; relaunches via Explorer if `TokenElevationTypeFull`.
pub fn ensure_medium_il(args: &[String]) -> DeElevateStatus {
    let skip = args.iter().any(|a| a == NO_DEELEVATE_ARG);
    let Some(elev_type) = query_elevation_type() else {
        return DeElevateStatus::Continue { running_elevated: false };
    };
    let is_full_uac = elev_type == TokenElevationTypeFull;
    if !is_full_uac || skip {
        return DeElevateStatus::Continue { running_elevated: is_full_uac };
    }

    if relaunch_via_explorer(args).is_ok() {
        DeElevateStatus::RelaunchedExit
    } else {
        // Explorer unavailable or COM failed: fall back gracefully with admin indicator rather than exiting.
        DeElevateStatus::Continue { running_elevated: true }
    }
}

fn query_elevation_type() -> Option<TOKEN_ELEVATION_TYPE> {
    // SAFETY: process token query into properly sized stack variable.
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut elev = TOKEN_ELEVATION_TYPE::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevationType,
            Some((&raw mut elev).cast()),
            std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok.then_some(elev)
    }
}

struct OwnedVariant(VARIANT);

impl OwnedVariant {
    fn empty() -> Self {
        Self(VARIANT::default())
    }

    fn bstr(s: &str) -> Self {
        let mut v = VARIANT::default();
        v.Anonymous = VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BSTR,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { bstrVal: ManuallyDrop::new(BSTR::from(s)) },
            }),
        };
        Self(v)
    }

    fn i4(val: i32) -> Self {
        let mut v = VARIANT::default();
        v.Anonymous = VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { lVal: val },
            }),
        };
        Self(v)
    }
}

impl Drop for OwnedVariant {
    fn drop(&mut self) {
        // SAFETY: frees owned BSTR/variant storage.
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

fn relaunch_via_explorer(args: &[String]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut forward_args: Vec<String> = args.iter().skip(1).cloned().collect();
    if !forward_args.iter().any(|a| a == NO_DEELEVATE_ARG) {
        forward_args.push(NO_DEELEVATE_ARG.to_string());
    }
    let arg_str = forward_args
        .iter()
        .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ");

    // SAFETY: COM Apartment initialization + ShellWindows dispatch chain on local Explorer desktop.
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = (|| -> Result<(), String> {
            let sw: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)
                .map_err(|e| format!("ShellWindows: {e}"))?;
            let empty = OwnedVariant::empty();
            let mut hwnd = 0i32;
            let disp = sw
                .FindWindowSW(&empty.0, &empty.0, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
                .map_err(|e| format!("FindWindowSW: {e}"))?;
            let sp: IServiceProvider = disp.cast().map_err(|e| format!("IServiceProvider: {e}"))?;
            let sb: IShellBrowser = sp
                .QueryService(&SID_STopLevelBrowser)
                .map_err(|e| format!("QueryService(IShellBrowser): {e}"))?;
            let view = sb.QueryActiveShellView().map_err(|e| format!("QueryActiveShellView: {e}"))?;
            let folder_disp = view
                .GetItemObject::<IShellFolderViewDual>(SVGIO_BACKGROUND)
                .map_err(|e| format!("GetItemObject: {e}"))?;
            let app_disp = folder_disp.Application().map_err(|e| format!("Application: {e}"))?;
            let shell_disp: IShellDispatch2 = app_disp.cast().map_err(|e| format!("IShellDispatch2: {e}"))?;

            let file = BSTR::from(exe.to_string_lossy().as_ref());
            let v_args = OwnedVariant::bstr(&arg_str);
            let v_dir = OwnedVariant::empty();
            let v_op = OwnedVariant::bstr("open");
            let v_show = OwnedVariant::i4(SW_SHOWNORMAL.0);
            shell_disp
                .ShellExecute(&file, &v_args.0, &v_dir.0, &v_op.0, &v_show.0)
                .map_err(|e| format!("ShellExecute: {e}"))?;
            Ok(())
        })();
        if com {
            CoUninitialize();
        }
        res
    }
}
