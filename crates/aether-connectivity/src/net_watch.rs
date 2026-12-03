//! Event-driven IP change notifications (`NotifyIpInterfaceChange` + `NotifyUnicastIpAddressChange`),
//! so VPN state is rescanned when an adapter or address changes instead of on a timer.

use std::sync::Arc;

use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, NotifyIpInterfaceChange, NotifyUnicastIpAddressChange, MIB_IPINTERFACE_ROW,
    MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW,
};
use windows::Win32::Networking::WinSock::AF_UNSPEC;

type Callback = Arc<dyn Fn() + Send + Sync>;

/// Live subscription; `cb` runs on an IP Helper thread pool thread (keep it short: post or flag).
/// Both notifications are cancelled on drop, which waits for running callbacks.
pub struct IpChangeWatcher {
    iface: HANDLE,
    addr: HANDLE,
    ctx: *mut Callback,
}

// SAFETY: the notification handles are process-wide; `ctx` is freed only after both are cancelled.
unsafe impl Send for IpChangeWatcher {}

impl IpChangeWatcher {
    /// `None` when IP Helper refuses both subscriptions.
    pub fn start(cb: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let ctx: *mut Callback = Box::into_raw(Box::new(Arc::new(cb)));
        let (mut iface, mut addr) = (HANDLE::default(), HANDLE::default());
        // SAFETY: `ctx` outlives both registrations (freed in Drop after cancelling).
        let (a, b) = unsafe {
            (
                NotifyIpInterfaceChange(AF_UNSPEC, Some(on_iface), Some(ctx as *const _), false, &mut iface),
                NotifyUnicastIpAddressChange(AF_UNSPEC, Some(on_addr), Some(ctx as *const _), false, &mut addr),
            )
        };
        if a != ERROR_SUCCESS && b != ERROR_SUCCESS {
            // SAFETY: never handed out successfully.
            drop(unsafe { Box::from_raw(ctx) });
            return None;
        }
        Some(Self {
            iface: if a == ERROR_SUCCESS { iface } else { HANDLE::default() },
            addr: if b == ERROR_SUCCESS { addr } else { HANDLE::default() },
            ctx,
        })
    }
}

impl Drop for IpChangeWatcher {
    fn drop(&mut self) {
        // SAFETY: cancelling blocks until in-flight callbacks return; only then is `ctx` freed.
        unsafe {
            for h in [self.iface, self.addr] {
                if !h.is_invalid() && !h.0.is_null() {
                    let _ = CancelMibChangeNotify2(h);
                }
            }
            drop(Box::from_raw(self.ctx));
        }
    }
}

unsafe extern "system" fn on_iface(ctx: *const core::ffi::c_void, _: *const MIB_IPINTERFACE_ROW, _: MIB_NOTIFICATION_TYPE) {
    if !ctx.is_null() {
        // SAFETY: `ctx` is the boxed callback owned by the watcher.
        unsafe { (*(ctx as *const Callback))() };
    }
}

unsafe extern "system" fn on_addr(ctx: *const core::ffi::c_void, _: *const MIB_UNICASTIPADDRESS_ROW, _: MIB_NOTIFICATION_TYPE) {
    if !ctx.is_null() {
        // SAFETY: `ctx` is the boxed callback owned by the watcher.
        unsafe { (*(ctx as *const Callback))() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_and_stops_cleanly() {
        let w = IpChangeWatcher::start(|| {});
        assert!(w.is_some(), "IP Helper notifications should be available");
        drop(w);
    }
}
