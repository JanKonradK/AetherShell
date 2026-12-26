//! Puts the workspace version into `aether-shell.exe` and `aether-elevated.exe` (file properties,
//! Task Manager). The resource is written by hand, so no resource compiler is needed.

use std::path::PathBuf;

fn wide(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn pad(v: &mut Vec<u8>) {
    v.resize(v.len().next_multiple_of(4), 0);
}

/// One `VERSIONINFO` block: length, value length, type (1 = text), key, value, children.
fn block(key: &str, value: &[u8], value_len: usize, text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend((value_len as u16).to_le_bytes());
    b.extend(u16::from(text).to_le_bytes());
    b.extend(wide(key));
    pad(&mut b);
    b.extend(value);
    for c in children {
        pad(&mut b);
        b.extend(c);
    }
    let len = b.len() as u16;
    b[..2].copy_from_slice(&len.to_le_bytes());
    b
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    if env("CARGO_CFG_TARGET_ENV") != "msvc" {
        return;
    }
    let part = |k: &str| env(k).parse::<u32>().unwrap_or(0);
    let version = env("CARGO_PKG_VERSION");
    let (major, minor, patch) = (part("CARGO_PKG_VERSION_MAJOR"), part("CARGO_PKG_VERSION_MINOR"), part("CARGO_PKG_VERSION_PATCH"));
    let exe = format!("{}.exe", env("CARGO_PKG_NAME"));
    let what = if exe == "aether-shell.exe" { "Snow (AetherShell)" } else { "Snow helper (AetherShell)" };

    let (ms, ls) = ((major << 16) | minor, patch << 16);
    // VS_FIXEDFILEINFO: signature, layout, file and product version, flags, NT_WINDOWS32, application.
    let fixed: Vec<u8> = [0xFEEF_04BD, 0x0001_0000, ms, ls, ms, ls, 0x3F, 0, 0x0004_0004, 1, 0, 0, 0]
        .iter()
        .flat_map(|v: &u32| v.to_le_bytes())
        .collect();
    let strings: Vec<Vec<u8>> = [
        ("FileDescription", what),
        ("FileVersion", version.as_str()),
        ("InternalName", exe.as_str()),
        ("LegalCopyright", "MIT License"),
        ("OriginalFilename", exe.as_str()),
        ("ProductName", "Snow"),
        ("ProductVersion", version.as_str()),
    ]
    .iter()
    .map(|(k, v)| block(k, &wide(v), v.encode_utf16().count() + 1, true, &[]))
    .collect();
    let table = block("040904B0", &[], 0, true, &strings);
    let lang = block("Translation", &[0x09, 0x04, 0xB0, 0x04], 4, false, &[]);
    let info = block(
        "VS_VERSION_INFO",
        &fixed,
        fixed.len(),
        false,
        &[block("StringFileInfo", &[], 0, true, &[table]), block("VarFileInfo", &[], 0, true, &[lang])],
    );

    // .res: an empty entry, then type 16 (version), name 1, US English.
    let entry = |size: usize, kind: u16, name: u16, flags: u16, lang: u16| -> Vec<u8> {
        let mut h: Vec<u8> = [size as u32, 32].iter().flat_map(|v| v.to_le_bytes()).collect();
        h.extend([0xFFFF, kind, 0xFFFF, name].iter().flat_map(|v: &u16| v.to_le_bytes()));
        h.extend(0u32.to_le_bytes());
        h.extend([flags, lang].iter().flat_map(|v| v.to_le_bytes()));
        h.extend([0; 8]);
        h
    };
    let mut res = entry(0, 0, 0, 0, 0);
    res.extend(entry(info.len(), 16, 1, 0x30, 0x0409));
    res.extend(info);
    pad(&mut res);

    let out = PathBuf::from(env("OUT_DIR")).join("version.res");
    std::fs::write(&out, res).expect("write version.res");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}
