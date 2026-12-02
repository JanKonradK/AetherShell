//! Undocumented `IPolicyConfig` COM interfaces for changing the default endpoint.

use std::ffi::c_void;
use windows::core::{IUnknown, Interface, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Media::Audio::{eCommunications, eConsole, eMultimedia, ERole};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

pub(crate) const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];

type SetDefaultEndpointFn = unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT;

/// One known interface revision. `slot` is the vtable index of
/// `SetDefaultEndpoint`, counted from `QueryInterface`.
struct Layout {
    name: &'static str,
    clsid: GUID,
    iid: GUID,
    slot: usize,
}

const LAYOUTS: [Layout; 2] = [
    // Windows 7+: 3 IUnknown + 10 methods (includes ResetDeviceFormat).
    Layout {
        name: "IPolicyConfig",
        clsid: GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9),
        iid: GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8),
        slot: 13,
    },
    // Vista: same without ResetDeviceFormat.
    Layout {
        name: "IPolicyConfigVista",
        clsid: GUID::from_u128(0x294935ce_f637_4e7c_a41b_ab255460b862),
        iid: GUID::from_u128(0x568b9108_44bf_40b4_9006_86afe5b5a620),
        slot: 12,
    },
];

/// Owned interface whose layout was confirmed by `QueryInterface` for its IID.
struct PolicyConfig {
    unk: IUnknown,
    set_default: SetDefaultEndpointFn,
}

impl PolicyConfig {
    fn open(layout: &Layout) -> Result<Self, String> {
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", layout.name);
        // SAFETY: the object answered QueryInterface for `iid`, so its vtable
        // holds `SetDefaultEndpoint` at `slot`. `unk` takes over the returned
        // reference and keeps the object (and its vtable) alive.
        unsafe {
            let base: IUnknown =
                CoCreateInstance(&layout.clsid, None, CLSCTX_ALL).map_err(|e| err(&e))?;
            let mut raw: *mut c_void = std::ptr::null_mut();
            base.query(&layout.iid, &mut raw).ok().map_err(|e| err(&e))?;
            if raw.is_null() {
                return Err(err(&"null interface"));
            }
            let unk = IUnknown::from_raw(raw);
            let entry = *(*(raw as *const *const *const c_void)).add(layout.slot);
            if entry.is_null() {
                return Err(err(&"null vtable entry"));
            }
            let set_default = std::mem::transmute::<*const c_void, SetDefaultEndpointFn>(entry);
            Ok(Self { unk, set_default })
        }
    }

    fn set(&self, id: &HSTRING, role: ERole) -> windows::core::Result<()> {
        // SAFETY: `set_default` belongs to `unk`'s vtable; `id` outlives the call.
        unsafe { (self.set_default)(self.unk.as_raw(), PCWSTR(id.as_ptr()), role).ok() }
    }
}

/// Applies `roles` through the first layout that accepts all of them.
pub(crate) fn set_default_roles(device_id: &str, roles: &[ERole]) -> Result<(), String> {
    let id = HSTRING::from(device_id);
    let mut errors = Vec::new();
    for layout in &LAYOUTS {
        let result = PolicyConfig::open(layout).and_then(|policy| {
            roles.iter().try_for_each(|&role| {
                policy.set(&id, role).map_err(|e| {
                    format!("{}::SetDefaultEndpoint(role {}): {e}", layout.name, role.0)
                })
            })
        });
        match result {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(e),
        }
    }
    Err(format!("cannot set default audio device: {}", errors.join("; ")))
}
