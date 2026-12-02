//! COM lifetime and string helpers.

use windows::core::PWSTR;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};

/// Balances a successful `CoInitializeEx`; inert on threads already in the MTA.
struct ComGuard {
    owned: bool,
}

impl ComGuard {
    fn new() -> Result<Self, String> {
        // SAFETY: plain COM init on the current thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            // S_OK and S_FALSE must both be balanced.
            Ok(Self { owned: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { owned: false })
        } else {
            Err(format!("CoInitializeEx: {hr:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful CoInitializeEx in `new`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Runs `f` with a device enumerator. `f`'s result must not hold COM interfaces:
/// they would outlive the apartment.
pub(crate) fn with_enumerator<T>(
    f: impl FnOnce(&IMMDeviceEnumerator) -> Result<T, String>,
) -> Result<T, String> {
    // Declared first, so dropped after the enumerator.
    let _com = ComGuard::new()?;
    // SAFETY: COM is initialised on this thread.
    let en: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
    f(&en)
}

/// Copies and frees a CoTaskMem string; `None` when null or empty.
///
/// # Safety
/// `p` must be null or an owned, NUL-terminated CoTaskMem allocation.
pub(crate) unsafe fn take_pwstr(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let s = String::from_utf16_lossy(p.as_wide());
    CoTaskMemFree(Some(p.0 as *const _));
    (!s.is_empty()).then_some(s)
}
