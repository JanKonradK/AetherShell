//! Settings ▸ System ▸ Display backend: per-monitor resolution, refresh, orientation and primary,
//! plus the About page's OS version / hardware summary.
//!
//! Modes come from `EnumDisplaySettingsExW`; every change runs `ChangeDisplaySettingsExW` with
//! `CDS_TEST` before `CDS_UPDATEREGISTRY`. Primary moves through `CDS_SET_PRIMARY` and translates
//! every display's `DM_POSITION` so the new primary sits at (0, 0) and the layout keeps its shape
//! (no gaps or overlaps are introduced). Every apply returns a [`DisplaySnapshot`] of the previous
//! modes so the Settings `RevertGuard` (Keep/Revert) can roll back with [`restore`]. DPI scale has
//! no documented API: the page deep-links `ms-settings:display`.
//!
//! The OS version is read from `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`
//! (`CurrentBuild`, `UBR`, `DisplayVersion`), never `RtlGetVersion`.

use std::collections::HashMap;

use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, POINTL};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsExW, CDS_NORESET, CDS_SET_PRIMARY, CDS_TEST,
    CDS_TYPE, CDS_UPDATEREGISTRY, DEVMODEW, DEVMODE_DISPLAY_ORIENTATION, DISPLAY_DEVICEW,
    DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_MIRRORING_DRIVER, DISPLAY_DEVICE_PRIMARY_DEVICE, DISP_CHANGE,
    DISP_CHANGE_BADDUALVIEW, DISP_CHANGE_BADFLAGS, DISP_CHANGE_BADMODE, DISP_CHANGE_BADPARAM, DISP_CHANGE_FAILED,
    DISP_CHANGE_NOTUPDATED, DISP_CHANGE_RESTART, DISP_CHANGE_SUCCESSFUL, DMDO_180, DMDO_270, DMDO_90, DMDO_DEFAULT,
    DM_DISPLAYFREQUENCY, DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS,
    ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY};

/// Display rotation (`DMDO_*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Orientation {
    #[default]
    Landscape,
    Portrait,
    LandscapeFlipped,
    PortraitFlipped,
}

impl Orientation {
    /// Whether width and height are swapped relative to the panel's native landscape mode.
    pub const fn is_portrait(self) -> bool {
        matches!(self, Self::Portrait | Self::PortraitFlipped)
    }

    const fn to_dmdo(self) -> DEVMODE_DISPLAY_ORIENTATION {
        match self {
            Self::Landscape => DMDO_DEFAULT,
            Self::Portrait => DMDO_90,
            Self::LandscapeFlipped => DMDO_180,
            Self::PortraitFlipped => DMDO_270,
        }
    }

    fn from_dmdo(d: DEVMODE_DISPLAY_ORIENTATION) -> Self {
        match d {
            DMDO_90 => Self::Portrait,
            DMDO_180 => Self::LandscapeFlipped,
            DMDO_270 => Self::PortraitFlipped,
            _ => Self::Landscape,
        }
    }
}

/// One supported mode of one output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

/// One attached display output (`\\.\DISPLAYn`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayInfo {
    /// GDI device name, passed back to the apply functions.
    pub device: String,
    /// Friendly monitor name for the UI (never a raw device path).
    pub name: String,
    pub primary: bool,
    pub current: DisplayMode,
    pub orientation: Orientation,
    /// Desktop position of the top-left corner (`DM_POSITION`).
    pub position: (i32, i32),
    /// Distinct supported modes, largest first.
    pub modes: Vec<DisplayMode>,
}

/// One device's mode before a change; opaque to the UI, handed back to [`restore`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplaySnapshot {
    pub devices: Vec<DisplayInfo>,
}

// ---- Pure helpers ---------------------------------------------------------------------------

/// Dedupes modes (refresh 0/1 are driver placeholders) and sorts largest area, then width, then
/// refresh rate first.
fn sort_modes(mut modes: Vec<DisplayMode>) -> Vec<DisplayMode> {
    modes.retain(|m| m.width > 0 && m.height > 0 && m.refresh_hz > 1);
    modes.sort_unstable_by(|a, b| {
        let area = |m: &DisplayMode| u64::from(m.width) * u64::from(m.height);
        area(b).cmp(&area(a)).then(b.width.cmp(&a.width)).then(b.refresh_hz.cmp(&a.refresh_hz))
    });
    modes.dedup();
    modes
}

/// Pixel size after rotating from `from` to `to` (width/height swap across portrait/landscape).
fn rotated_size(w: u32, h: u32, from: Orientation, to: Orientation) -> (u32, u32) {
    if from.is_portrait() == to.is_portrait() { (w, h) } else { (h, w) }
}

/// Translates every display so `target` lands at (0, 0); relative layout is preserved.
fn reposition_for_primary(layout: &[(String, (i32, i32))], target: &str) -> Option<Vec<(String, (i32, i32))>> {
    let &(_, (tx, ty)) = layout.iter().find(|(d, _)| d.eq_ignore_ascii_case(target))?;
    Some(layout.iter().map(|(d, (x, y))| (d.clone(), (x.saturating_sub(tx), y.saturating_sub(ty)))).collect())
}

/// `Display 2` for `\\.\DISPLAY2` (fallback when no friendly name is known).
fn fallback_name(device: &str) -> String {
    let n = device.trim_start_matches(r"\\.\").trim_start_matches("DISPLAY");
    if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) { format!("Display {n}") } else { "Display".into() }
}

fn disp_change_result(code: DISP_CHANGE) -> Result<(), String> {
    let reason = match code {
        DISP_CHANGE_SUCCESSFUL => return Ok(()),
        DISP_CHANGE_RESTART => "a restart is required",
        DISP_CHANGE_BADMODE => "mode not supported",
        DISP_CHANGE_BADPARAM => "invalid parameter",
        DISP_CHANGE_BADFLAGS => "invalid flags",
        DISP_CHANGE_BADDUALVIEW => "system is DualView capable",
        DISP_CHANGE_FAILED => "display driver rejected the mode",
        DISP_CHANGE_NOTUPDATED => "could not write the registry",
        other => return Err(format!("display change failed ({})", other.0)),
    };
    Err(format!("display change failed: {reason}"))
}

// ---- Win32 plumbing ------------------------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn enum_mode(device: &str, index: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let name = wide(device);
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: NUL-terminated device name; `dm` has dmSize set with no driver extra.
    unsafe { EnumDisplaySettingsExW(PCWSTR(name.as_ptr()), index, &mut dm, ENUM_DISPLAY_SETTINGS_FLAGS(0)) }
        .as_bool()
        .then_some(dm)
}

fn position_of(dm: &DEVMODEW) -> (i32, i32) {
    // SAFETY: display DEVMODEs use the display arm of the union.
    let p = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
    (p.x, p.y)
}

fn orientation_of(dm: &DEVMODEW) -> Orientation {
    // SAFETY: display DEVMODEs use the display arm of the union.
    Orientation::from_dmdo(unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation })
}

fn set_position(dm: &mut DEVMODEW, (x, y): (i32, i32)) {
    // Writing a `Copy` union field is safe; display DEVMODEs use this arm.
    dm.Anonymous1.Anonymous2.dmPosition = POINTL { x, y };
}

fn set_orientation(dm: &mut DEVMODEW, o: Orientation) {
    dm.Anonymous1.Anonymous2.dmDisplayOrientation = o.to_dmdo();
}

fn mode_of(dm: &DEVMODEW) -> DisplayMode {
    DisplayMode { width: dm.dmPelsWidth, height: dm.dmPelsHeight, refresh_hz: dm.dmDisplayFrequency }
}

/// `(device, primary)` of every output attached to the desktop (mirroring drivers skipped).
fn attached_devices() -> Vec<(String, bool)> {
    (0u32..64)
        .map_while(|i| {
            let mut dd = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            // SAFETY: `dd.cb` is set and the struct outlives the call.
            unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool().then_some(dd)
        })
        .filter(|dd| {
            dd.StateFlags.contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
                && !dd.StateFlags.contains(DISPLAY_DEVICE_MIRRORING_DRIVER)
        })
        .map(|dd| (from_wide(&dd.DeviceName), dd.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE)))
        .collect()
}

/// GDI device name → EDID friendly monitor name, from the active `QueryDisplayConfig` paths.
fn friendly_names() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let (mut np, mut nm) = (0u32, 0u32);
    // SAFETY: counts are written by the call; arrays are sized from them below.
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) } != ERROR_SUCCESS {
        return out;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
    // SAFETY: both arrays have the element counts passed in.
    let rc = unsafe {
        QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
    };
    if rc != ERROR_SUCCESS {
        return out;
    }
    for p in paths.iter().take(np as usize) {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        src.header.adapterId = p.sourceInfo.adapterId;
        src.header.id = p.sourceInfo.id;
        let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        tgt.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        tgt.header.adapterId = p.targetInfo.adapterId;
        tgt.header.id = p.targetInfo.id;
        // SAFETY: each packet starts with a header whose type/size match the struct.
        let ok = unsafe { DisplayConfigGetDeviceInfo(&mut src.header) == 0 && DisplayConfigGetDeviceInfo(&mut tgt.header) == 0 };
        if ok {
            let name = from_wide(&tgt.monitorFriendlyDeviceName).trim().to_string();
            if !name.is_empty() {
                out.entry(from_wide(&src.viewGdiDeviceName)).or_insert(name);
            }
        }
    }
    out
}

fn supported_modes(device: &str) -> Vec<DisplayMode> {
    sort_modes((0u32..4096).map_while(|i| enum_mode(device, ENUM_DISPLAY_SETTINGS_MODE(i))).map(|m| mode_of(&m)).collect())
}

fn change(device: &str, dm: &DEVMODEW, flags: CDS_TYPE) -> Result<(), String> {
    let name = wide(device);
    // SAFETY: NUL-terminated device name and a fully initialised DEVMODEW.
    disp_change_result(unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(dm), None, flags, None) })
}

/// Applies every staged `CDS_NORESET` change at once.
fn commit_staged() -> Result<(), String> {
    // SAFETY: NULL device + NULL mode = apply the registry settings staged with CDS_NORESET.
    disp_change_result(unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) })
}

fn test_then_apply(device: &str, dm: &DEVMODEW) -> Result<(), String> {
    change(device, dm, CDS_TEST)?;
    change(device, dm, CDS_UPDATEREGISTRY)
}

fn current(device: &str) -> Result<DEVMODEW, String> {
    enum_mode(device, ENUM_CURRENT_SETTINGS).ok_or_else(|| format!("{} not found", fallback_name(device)))
}

// ---- Public API ----------------------------------------------------------------------------

/// Every attached display with its current and supported modes (primary first).
pub fn list() -> Vec<DisplayInfo> {
    let names = friendly_names();
    let mut out: Vec<DisplayInfo> = attached_devices()
        .into_iter()
        .filter_map(|(device, primary)| {
            let dm = enum_mode(&device, ENUM_CURRENT_SETTINGS)?;
            Some(DisplayInfo {
                name: names.get(&device).cloned().unwrap_or_else(|| fallback_name(&device)),
                primary,
                current: mode_of(&dm),
                orientation: orientation_of(&dm),
                position: position_of(&dm),
                modes: supported_modes(&device),
                device,
            })
        })
        .collect();
    out.sort_by_key(|d| (!d.primary, d.position.0, d.position.1));
    out
}

/// Current state of every display, for [`restore`].
pub fn snapshot() -> DisplaySnapshot {
    DisplaySnapshot { devices: list() }
}

fn find<'a>(snap: &'a DisplaySnapshot, device: &str) -> Result<&'a DisplayInfo, String> {
    snap.devices.iter().find(|d| d.device.eq_ignore_ascii_case(device)).ok_or_else(|| format!("{} not found", fallback_name(device)))
}

/// Applies `mode` to `device` (tested first); returns the snapshot to roll back to.
pub fn apply_mode(device: &str, mode: DisplayMode) -> Result<DisplaySnapshot, String> {
    let snap = snapshot();
    let info = find(&snap, device)?;
    if !info.modes.contains(&mode) {
        return Err(format!("{}×{} at {} Hz is not supported", mode.width, mode.height, mode.refresh_hz));
    }
    if info.current == mode {
        return Ok(snap);
    }
    let mut dm = current(device)?;
    dm.dmPelsWidth = mode.width;
    dm.dmPelsHeight = mode.height;
    dm.dmDisplayFrequency = mode.refresh_hz;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    test_then_apply(device, &dm)?;
    Ok(snap)
}

/// Rotates `device`; returns the snapshot to roll back to.
pub fn apply_orientation(device: &str, orientation: Orientation) -> Result<DisplaySnapshot, String> {
    let snap = snapshot();
    find(&snap, device)?;
    let mut dm = current(device)?;
    let from = orientation_of(&dm);
    if from == orientation {
        return Ok(snap);
    }
    let (w, h) = rotated_size(dm.dmPelsWidth, dm.dmPelsHeight, from, orientation);
    dm.dmPelsWidth = w;
    dm.dmPelsHeight = h;
    set_orientation(&mut dm, orientation);
    dm.dmFields = DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT;
    test_then_apply(device, &dm)?;
    Ok(snap)
}

/// Makes `device` the primary display; returns the snapshot to roll back to.
pub fn set_primary(device: &str) -> Result<DisplaySnapshot, String> {
    let snap = snapshot();
    if find(&snap, device)?.primary {
        return Ok(snap);
    }
    let layout: Vec<_> = snap.devices.iter().map(|d| (d.device.clone(), d.position)).collect();
    let moved = reposition_for_primary(&layout, device).ok_or("display not found")?;
    stage_layout(&moved, device, |_, _| {})?;
    Ok(snap)
}

/// Stages a position (and primary) for every device, tests each, then commits once.
fn stage_layout(
    layout: &[(String, (i32, i32))],
    primary: &str,
    mut edit: impl FnMut(&str, &mut DEVMODEW),
) -> Result<(), String> {
    let mut staged = Vec::with_capacity(layout.len());
    for (dev, pos) in layout {
        let Ok(mut dm) = current(dev) else { continue };
        set_position(&mut dm, *pos);
        dm.dmFields = DM_POSITION;
        edit(dev, &mut dm);
        let is_primary = dev.eq_ignore_ascii_case(primary);
        let extra = if is_primary { CDS_SET_PRIMARY } else { CDS_TYPE(0) };
        change(dev, &dm, CDS_TEST | extra)?;
        staged.push((dev.as_str(), dm, extra));
    }
    for (dev, dm, extra) in &staged {
        change(dev, dm, CDS_UPDATEREGISTRY | CDS_NORESET | *extra)?;
    }
    commit_staged()
}

/// Restores every device in `snapshot` (Revert or Keep/Revert timeout): mode, rotation,
/// position and primary. Devices that were unplugged meanwhile are skipped.
pub fn restore(snapshot: &DisplaySnapshot) -> Result<(), String> {
    let live: Vec<String> = attached_devices().into_iter().map(|(d, _)| d).collect();
    let devices: Vec<&DisplayInfo> =
        snapshot.devices.iter().filter(|d| live.iter().any(|l| l.eq_ignore_ascii_case(&d.device))).collect();
    if devices.is_empty() {
        return Err("no display from the snapshot is attached".into());
    }
    let primary = devices.iter().find(|d| d.primary).map_or("", |d| d.device.as_str());
    let layout: Vec<_> = devices.iter().map(|d| (d.device.clone(), d.position)).collect();
    stage_layout(&layout, primary, |dev, dm| {
        if let Some(info) = devices.iter().find(|d| d.device.eq_ignore_ascii_case(dev)) {
            dm.dmPelsWidth = info.current.width;
            dm.dmPelsHeight = info.current.height;
            dm.dmDisplayFrequency = info.current.refresh_hz;
            set_orientation(dm, info.orientation);
            dm.dmFields |= DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_DISPLAYORIENTATION;
        }
    })
}

// ---- About: OS version and hardware summary ------------------------------------------------

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

/// Windows version from the registry (no `RtlGetVersion`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsVersion {
    /// e.g. `Windows 11 Pro` (the registry still says "Windows 10" on 11; corrected here).
    pub product_name: String,
    /// e.g. `25H2`; empty on very old builds.
    pub display_version: String,
    pub build: u32,
    /// Update build revision (`UBR`).
    pub ubr: u32,
}

impl OsVersion {
    /// `Windows 11 Pro 25H2 (build 26300.1234)`.
    pub fn summary(&self) -> String {
        let mut s = self.product_name.clone();
        if !self.display_version.is_empty() {
            s.push(' ');
            s.push_str(&self.display_version);
        }
        format!("{s} (build {}.{})", self.build, self.ubr)
    }
}

/// `ProductName` with "Windows 10" corrected to "Windows 11" on build 22000+.
fn normalize_product_name(name: &str, build: u32) -> String {
    let name = name.trim();
    let name = if name.is_empty() { "Windows" } else { name };
    if build >= 22_000 && name.starts_with("Windows 10") {
        format!("Windows 11{}", &name["Windows 10".len()..])
    } else {
        name.to_string()
    }
}

/// Reads `ProductName`, `DisplayVersion`, `CurrentBuild` and `UBR` from HKLM.
pub fn os_version() -> OsVersion {
    let Some(k) = crate::reg::Key::open(HKEY_LOCAL_MACHINE, CURRENT_VERSION, KEY_WOW64_64KEY) else {
        return OsVersion { product_name: "Windows".into(), ..Default::default() };
    };
    let build = k
        .string("CurrentBuild")
        .or_else(|| k.string("CurrentBuildNumber"))
        .and_then(|b| b.trim().parse().ok())
        .unwrap_or(0);
    OsVersion {
        product_name: normalize_product_name(&k.string("ProductName").unwrap_or_default(), build),
        display_version: k.string("DisplayVersion").or_else(|| k.string("ReleaseId")).unwrap_or_default(),
        build,
        ubr: k.dword("UBR").unwrap_or(0),
    }
}

/// CPU / RAM / device name for the About page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardwareSummary {
    pub cpu: String,
    pub logical_cores: usize,
    pub ram_bytes: u64,
    pub device_name: String,
}

/// One-shot `sysinfo` read (no background refresh).
pub fn hardware_summary() -> HardwareSummary {
    use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
    let sys = System::new_with_specifics(
        RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing()).with_memory(MemoryRefreshKind::nothing().with_ram()),
    );
    HardwareSummary {
        cpu: sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
        logical_cores: sys.cpus().len(),
        ram_bytes: sys.total_memory(),
        device_name: System::host_name().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn m(width: u32, height: u32, refresh_hz: u32) -> DisplayMode {
        DisplayMode { width, height, refresh_hz }
    }

    #[test]
    fn orientation_roundtrip_and_rotation() {
        for o in [Orientation::Landscape, Orientation::Portrait, Orientation::LandscapeFlipped, Orientation::PortraitFlipped] {
            assert_eq!(Orientation::from_dmdo(o.to_dmdo()), o);
        }
        assert_eq!(Orientation::from_dmdo(DEVMODE_DISPLAY_ORIENTATION(99)), Orientation::Landscape);
        assert_eq!(rotated_size(2560, 1440, Orientation::Landscape, Orientation::Portrait), (1440, 2560));
        assert_eq!(rotated_size(1440, 2560, Orientation::Portrait, Orientation::PortraitFlipped), (1440, 2560));
        assert_eq!(rotated_size(2560, 1440, Orientation::Landscape, Orientation::LandscapeFlipped), (2560, 1440));
    }

    #[test]
    fn modes_sorted_largest_first_and_deduped() {
        let sorted = sort_modes(vec![m(1920, 1080, 60), m(2560, 1440, 60), m(2560, 1440, 165), m(1920, 1080, 60), m(800, 600, 1), m(0, 0, 60)]);
        assert_eq!(sorted, [m(2560, 1440, 165), m(2560, 1440, 60), m(1920, 1080, 60)]);
    }

    #[test]
    fn primary_switch_translates_layout_without_gaps() {
        let layout = vec![
            (r"\\.\DISPLAY1".to_string(), (0, 0)),
            (r"\\.\DISPLAY2".to_string(), (2560, 0)),
            (r"\\.\DISPLAY3".to_string(), (-1920, 200)),
        ];
        let moved = reposition_for_primary(&layout, r"\\.\display2").unwrap();
        assert_eq!(moved[0].1, (-2560, 0));
        assert_eq!(moved[1].1, (0, 0));
        assert_eq!(moved[2].1, (-4480, 200));
        // Relative offsets are unchanged, so adjacency (no gap / overlap) is preserved.
        for (a, b) in layout.iter().zip(&moved) {
            for (c, d) in layout.iter().zip(&moved) {
                assert_eq!((a.1 .0 - c.1 .0, a.1 .1 - c.1 .1), (b.1 .0 - d.1 .0, b.1 .1 - d.1 .1));
            }
        }
        assert!(reposition_for_primary(&layout, r"\\.\DISPLAY9").is_none());
    }

    #[test]
    fn names_and_errors() {
        assert_eq!(fallback_name(r"\\.\DISPLAY2"), "Display 2");
        assert_eq!(fallback_name("weird"), "Display");
        assert!(disp_change_result(DISP_CHANGE_SUCCESSFUL).is_ok());
        assert!(disp_change_result(DISP_CHANGE_BADMODE).unwrap_err().contains("not supported"));
    }

    #[test]
    fn product_name_normalisation() {
        assert_eq!(normalize_product_name("Windows 10 Pro", 26300), "Windows 11 Pro");
        assert_eq!(normalize_product_name("Windows 10 Pro", 19045), "Windows 10 Pro");
        assert_eq!(normalize_product_name("", 26300), "Windows");
        let v = OsVersion { product_name: "Windows 11 Pro".into(), display_version: "25H2".into(), build: 26300, ubr: 7 };
        assert_eq!(v.summary(), "Windows 11 Pro 25H2 (build 26300.7)");
    }

    #[test]
    fn live_reads_are_sane() {
        let v = os_version();
        assert!(v.build >= 10_000, "{v:?}");
        assert!(v.product_name.starts_with("Windows"));
        let hw = hardware_summary();
        assert!(hw.logical_cores >= 1 && hw.ram_bytes > 0, "{hw:?}");
        // Headless CI may have no attached display; when there is one it must be self-consistent.
        let all = list();
        assert!(all.iter().filter(|d| d.primary).count() <= 1);
        for d in &all {
            assert!(!d.name.is_empty() && !d.name.contains(r"\\?\"), "{d:?}");
            assert!(d.current.width > 0 && d.current.height > 0);
        }
        assert!(apply_mode(r"\\.\DISPLAY_MISSING", m(1, 1, 60)).is_err());
        assert!(set_primary(r"\\.\DISPLAY_MISSING").is_err());
        assert!(restore(&DisplaySnapshot::default()).is_err());
    }
}
