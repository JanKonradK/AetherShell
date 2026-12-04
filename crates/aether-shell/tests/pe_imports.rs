//! PE-import gate (v6.0 §2.3): `aether-shell.exe` may load only the DLLs listed here at startup.
//!
//! Std-only parser of the import and delay-import directories. `windows` 0.61 links Win32 with
//! `raw-dylib`, so one call to a Media Foundation, DXGI/D3D, DirectComposition or flat WIC function
//! anywhere in the binary (role crates included) adds a load-time import to the main shell. MF and
//! AVRT go through `aether-video::mf_dyn` (`LoadLibraryExW` + `GetProcAddress`); WIC and
//! `IDesktopWallpaper` go through `CoCreateInstance` and add no import.
//!
//! A DLL missing from [`ALLOW`] fails this test until it is added here with its reason documented
//! in CONTRIBUTING. CI runs `cargo test --release -p aether-shell --test pe_imports`.

use std::fs;

/// Case-insensitive prefixes that must never be imported (GPU/video stacks and vendor drivers).
const DENY_PREFIXES: &[&str] =
    &["mf", "evr", "dxgi", "d3d", "dcomp", "opengl32", "windowscodecs", "avrt", "amd", "ati", "nv", "ig"];

/// API-set contracts resolve to system DLLs already covered here.
const ALLOW_PATTERNS: &[&str] = &["api-ms-win-"];

/// Every non-API-set DLL `aether-shell.exe` imports today (lower case, v6.0-M1-W0 release build:
/// these 30 plus 9 `api-ms-win-*` contracts). `dxva2.dll` is the pre-existing DDC/CI
/// monitor-brightness API (`GetMonitorBrightness`), not video acceleration (T1); `vcruntime140.dll`
/// is the MSVC C runtime.
const ALLOW: &[&str] = &[
    "advapi32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "combase.dll",
    "comctl32.dll",
    "d2d1.dll",
    "dwmapi.dll",
    "dwrite.dll",
    "dxva2.dll",
    "gdi32.dll",
    "iphlpapi.dll",
    "kernel32.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "pdh.dll",
    "powrprof.dll",
    "propsys.dll",
    "psapi.dll",
    "rasapi32.dll",
    "setupapi.dll",
    "shell32.dll",
    "shlwapi.dll",
    "user32.dll",
    "vcruntime140.dll",
    "version.dll",
    "winhttp.dll",
    "wlanapi.dll",
    "ws2_32.dll",
    "wtsapi32.dll",
];

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// One section header: `(virtual_address, virtual_size, raw_offset, raw_size)`.
type Section = (u32, u32, u32, u32);

fn rva_to_offset(sections: &[Section], rva: u32) -> Option<usize> {
    sections.iter().find_map(|&(va, vsize, raw, rsize)| {
        let span = vsize.max(rsize);
        (rva >= va && rva < va.checked_add(span)?).then(|| (rva - va + raw) as usize)
    })
}

fn c_str(b: &[u8], o: usize) -> Option<String> {
    let rest = b.get(o..)?;
    let end = rest.iter().position(|&c| c == 0)?;
    std::str::from_utf8(&rest[..end]).ok().map(str::to_owned)
}

/// Lower-case names of every imported and delay-imported DLL of a PE32/PE32+ image.
fn imported_dlls(b: &[u8]) -> Result<Vec<String>, String> {
    if b.get(..2) != Some(b"MZ") {
        return Err("not an MZ image".into());
    }
    let pe = u32_at(b, 0x3C).ok_or("truncated DOS header")? as usize;
    if b.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err("missing PE signature".into());
    }
    let coff = pe + 4;
    let nsections = u16_at(b, coff + 2).ok_or("truncated COFF header")? as usize;
    let opt_size = u16_at(b, coff + 16).ok_or("truncated COFF header")? as usize;
    let opt = coff + 20;
    let dirs = match u16_at(b, opt).ok_or("truncated optional header")? {
        0x20B => opt + 112,
        0x10B => opt + 96,
        m => return Err(format!("unknown optional header magic {m:#x}")),
    };
    let dir = |i: usize| -> Option<u32> { u32_at(b, dirs + i * 8) };
    let sec_table = opt + opt_size;
    let sections: Vec<Section> = (0..nsections)
        .map(|i| {
            let s = sec_table + i * 40;
            Some((u32_at(b, s + 12)?, u32_at(b, s + 8)?, u32_at(b, s + 20)?, u32_at(b, s + 16)?))
        })
        .collect::<Option<_>>()
        .ok_or("truncated section table")?;
    let mut out = Vec::new();
    // (directory index, descriptor size, offset of the name RVA in a descriptor)
    for (index, stride, name_at) in [(1usize, 20usize, 12usize), (13, 32, 4)] {
        let rva = dir(index).ok_or("truncated data directories")?;
        if rva == 0 {
            continue;
        }
        let mut d = rva_to_offset(&sections, rva).ok_or("import directory outside every section")?;
        loop {
            let desc = b.get(d..d + stride).ok_or("truncated import descriptor")?;
            if desc.iter().all(|&x| x == 0) {
                break;
            }
            let name_rva = u32_at(b, d + name_at).ok_or("truncated import descriptor")?;
            let name_off = rva_to_offset(&sections, name_rva).ok_or("DLL name outside every section")?;
            out.push(c_str(b, name_off).ok_or("unterminated DLL name")?.to_ascii_lowercase());
            d += stride;
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn denied(dll: &str) -> bool {
    DENY_PREFIXES.iter().any(|p| dll.starts_with(p))
}

fn allowed(dll: &str) -> bool {
    ALLOW.contains(&dll) || ALLOW_PATTERNS.iter().any(|p| dll.starts_with(p))
}

#[test]
fn allow_and_deny_lists_are_consistent() {
    for dll in ALLOW {
        assert_eq!(*dll, dll.to_ascii_lowercase(), "allow-list entries are lower case");
        assert!(!denied(dll), "{dll} is both allowed and denied");
    }
    for bad in ["mfplat.dll", "mfreadwrite.dll", "evr.dll", "dxgi.dll", "d3d11.dll", "d3d9.dll", "dcomp.dll", "opengl32.dll"] {
        assert!(denied(bad) && !allowed(bad), "{bad}");
    }
    for bad in ["windowscodecs.dll", "avrt.dll", "amdxx64.dll", "atidxx64.dll", "nvapi64.dll", "igdumdim64.dll"] {
        assert!(denied(bad) && !allowed(bad), "{bad}");
    }
    assert!(allowed("api-ms-win-core-synch-l1-2-0.dll"));
    assert!(imported_dlls(b"MZ").is_err() && imported_dlls(b"not a pe").is_err());
}

#[test]
fn shell_exe_imports_only_allowed_dlls() {
    let exe = env!("CARGO_BIN_EXE_aether-shell");
    let bytes = fs::read(exe).unwrap_or_else(|e| panic!("read {exe}: {e}"));
    let dlls = imported_dlls(&bytes).unwrap_or_else(|e| panic!("parse {exe}: {e}"));
    assert!(dlls.iter().any(|d| d == "kernel32.dll") && dlls.iter().any(|d| d == "d2d1.dll"), "parser sanity: {dlls:?}");
    let banned: Vec<&String> = dlls.iter().filter(|d| denied(d)).collect();
    assert!(banned.is_empty(), "banned imports {banned:?} in {exe}; all imports: {dlls:?}");
    let unknown: Vec<&String> = dlls.iter().filter(|d| !allowed(d)).collect();
    assert!(
        unknown.is_empty(),
        "imports not in the allow-set {unknown:?} (add them to ALLOW and document why in CONTRIBUTING); all imports: {dlls:?}"
    );
    println!("{} imports: {dlls:?}", dlls.len());
}
