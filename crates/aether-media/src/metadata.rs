//! Fast media metadata: image header dimensions and Shell property-store video properties.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantClear, PropVariantToUInt32, PropVariantToUInt64, PROPVARIANT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IBindCtx, COINIT_MULTITHREADED};
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};

/// Dimensions (0 when unknown) and optional duration of a media file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaMeta {
    pub width: u32,
    pub height: u32,
    pub duration_ms: Option<u64>,
}

/// `PKEY_Media_Duration` (VT_UI8, 100 ns units).
const PKEY_MEDIA_DURATION: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x64440490_4c8b_11d1_8b70_080036b11a03),
    pid: 3,
};
/// `PKEY_Video_FrameWidth` (VT_UI4).
const PKEY_VIDEO_FRAME_WIDTH: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x64440491_4c8b_11d1_8b70_080036b11a03),
    pid: 3,
};
/// `PKEY_Video_FrameHeight` (VT_UI4).
const PKEY_VIDEO_FRAME_HEIGHT: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x64440491_4c8b_11d1_8b70_080036b11a03),
    pid: 4,
};

/// Probe `path`: image headers for images, Shell properties for videos. Never fails; unknown
/// values stay 0 / `None`.
pub fn probe_media(path: &Path, is_video: bool) -> MediaMeta {
    if is_video {
        return video_meta(path).unwrap_or_default();
    }
    image::image_dimensions(path)
        .map(|(width, height)| MediaMeta {
            width,
            height,
            duration_ms: None,
        })
        .unwrap_or_default()
}

/// Balanced COM initialisation for the current thread.
struct ComApartment {
    owns_init: bool,
}

impl ComApartment {
    fn enter() -> Option<Self> {
        // SAFETY: plain COM initialisation; balanced in Drop when it succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Some(Self { owns_init: true }) // S_OK or S_FALSE: both must be balanced.
        } else if hr == RPC_E_CHANGED_MODE {
            Some(Self { owns_init: false }) // Thread is already an STA; COM is usable.
        } else {
            None
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.owns_init {
            // SAFETY: balances the successful CoInitializeEx in `enter`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Owned PROPVARIANT, cleared on drop.
struct PropVar(PROPVARIANT);

impl Drop for PropVar {
    fn drop(&mut self) {
        // SAFETY: the variant was filled by the property system and is cleared exactly once.
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

fn get_prop(item: &IShellItem2, key: &PROPERTYKEY) -> Option<PropVar> {
    // SAFETY: `key` is a valid PROPERTYKEY; the returned variant is owned by the guard.
    unsafe { item.GetProperty(key) }.ok().map(PropVar)
}

fn prop_u32(item: &IShellItem2, key: &PROPERTYKEY) -> Option<u32> {
    let pv = get_prop(item, key)?;
    // SAFETY: `pv.0` is a valid, initialised PROPVARIANT.
    unsafe { PropVariantToUInt32(&pv.0) }
        .ok()
        .filter(|v| *v > 0)
}

fn prop_u64(item: &IShellItem2, key: &PROPERTYKEY) -> Option<u64> {
    let pv = get_prop(item, key)?;
    // SAFETY: `pv.0` is a valid, initialised PROPVARIANT.
    unsafe { PropVariantToUInt64(&pv.0) }
        .ok()
        .filter(|v| *v > 0)
}

/// Duration and frame size from the Windows property system. `None` when COM is unavailable,
/// the file is missing, or the shell has no video properties for it.
fn video_meta(path: &Path) -> Option<MediaMeta> {
    if !path.is_file() {
        return None;
    }
    let _com = ComApartment::enter()?;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let item: IShellItem2 =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>) }.ok()?;
    let duration_ms = prop_u64(&item, &PKEY_MEDIA_DURATION).map(|hns| hns / 10_000);
    let width = prop_u32(&item, &PKEY_VIDEO_FRAME_WIDTH).unwrap_or(0);
    let height = prop_u32(&item, &PKEY_VIDEO_FRAME_HEIGHT).unwrap_or(0);
    // `item` (and its COM references) drops before `_com` uninitialises.
    drop(item);
    (duration_ms.is_some() || width > 0).then_some(MediaMeta {
        width,
        height,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::temp_dir;

    #[test]
    fn image_dimensions_from_header() {
        let dir = temp_dir("meta");
        let p = dir.join("a.png");
        image::RgbaImage::new(37, 21).save(&p).unwrap();
        let m = probe_media(&p, false);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            m,
            MediaMeta {
                width: 37,
                height: 21,
                duration_ms: None
            }
        );
    }

    #[test]
    fn missing_or_bogus_video_is_none() {
        let dir = temp_dir("meta-vid");
        let bogus = dir.join("clip.mp4");
        std::fs::write(&bogus, b"not a video").unwrap();
        let missing = probe_media(&dir.join("nope.mkv"), true);
        let bogus_meta = probe_media(&bogus, true);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(missing, MediaMeta::default());
        assert_eq!(bogus_meta.duration_ms, None);
    }

    #[test]
    fn com_apartment_nests() {
        let a = ComApartment::enter();
        let b = ComApartment::enter();
        assert!(a.is_some() && b.is_some());
    }
}
