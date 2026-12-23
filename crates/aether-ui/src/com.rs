//! RAII single-threaded-apartment COM init for UI threads ([`ComApartment`]).

use std::marker::PhantomData;

use windows::core::HRESULT;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};

/// Outcome of [`ComApartment::sta`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComInit {
    /// `S_OK`: this guard initialised COM.
    Initialized,
    /// `S_FALSE`: already an STA on this thread; still balanced with `CoUninitialize`.
    AlreadyInitialized,
    /// `RPC_E_CHANGED_MODE`: the thread is MTA; COM is usable but not ours to uninitialise.
    ChangedMode,
    Failed(HRESULT),
}

/// RAII single-threaded apartment (`COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE`).
/// Thread-bound (`!Send`): it must drop on the thread that created it.
#[derive(Debug)]
pub struct ComApartment {
    init: ComInit,
    _thread_bound: PhantomData<*const ()>,
}

impl ComApartment {
    pub fn sta() -> Self {
        // SAFETY: per-thread COM init; balanced in Drop exactly when it succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let init = if hr.0 == 0 {
            ComInit::Initialized
        } else if hr.0 == 1 {
            ComInit::AlreadyInitialized
        } else if hr == RPC_E_CHANGED_MODE {
            ComInit::ChangedMode
        } else {
            ComInit::Failed(hr)
        };
        Self { init, _thread_bound: PhantomData }
    }

    pub fn init(&self) -> ComInit {
        self.init
    }

    /// COM is usable on this thread (in some apartment).
    pub fn is_usable(&self) -> bool {
        !matches!(self.init, ComInit::Failed(_))
    }

    fn owns_init(&self) -> bool {
        matches!(self.init, ComInit::Initialized | ComInit::AlreadyInitialized)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // Release any thread-local Direct2D / DirectWrite factory before leaving COM.
        crate::overlay::clear_thread_gfx();
        if self.owns_init() {
            // SAFETY: balances the successful (S_OK / S_FALSE) CoInitializeEx on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_apartment_balances_on_drop() {
        std::thread::spawn(|| {
            let a = ComApartment::sta();
            assert_eq!(a.init(), ComInit::Initialized);
            let b = ComApartment::sta();
            assert_eq!(b.init(), ComInit::AlreadyInitialized);
            assert!(a.is_usable() && b.is_usable());
            drop(b);
            drop(a);
            // Fully uninitialised: a fresh guard initialises again.
            assert_eq!(ComApartment::sta().init(), ComInit::Initialized);
        })
        .join()
        .unwrap();
        std::thread::spawn(|| {
            // SAFETY: MTA init on this test thread, balanced below.
            unsafe { CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) }.unwrap();
            let sta = ComApartment::sta();
            assert_eq!(sta.init(), ComInit::ChangedMode);
            assert!(sta.is_usable());
            drop(sta);
            // SAFETY: balances the MTA init above (the ChangedMode guard did not uninitialise).
            unsafe { CoUninitialize() };
        })
        .join()
        .unwrap();
    }
}
