//! Terminal and file-manager detection and launching.

use std::borrow::Cow;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::util::{quote_arg, shell_execute};

/// Terminal executables probed in preference order.
pub const TERMINAL_CANDIDATES: &[&str] =
    &["wt.exe", "pwsh.exe", "powershell.exe", "cmd.exe", "wezterm-gui.exe", "alacritty.exe"];

/// File-manager executables probed in preference order.
pub const FILE_MANAGER_CANDIDATES: &[&str] = &["explorer.exe", "FPilot.exe"];

/// `preferred_file_manager` value (also an empty one) that picks File Pilot when it is installed,
/// else File Explorer.
pub const AUTO_FILE_MANAGER: &str = "auto";

fn is_auto(manager: &str) -> bool {
    let m = manager.trim().trim_matches('"');
    m.is_empty() || m.eq_ignore_ascii_case(AUTO_FILE_MANAGER)
}

/// Human name of a file manager for menus (`Reveal in File Explorer`), never the raw exe name.
/// `auto` names the manager it resolves to.
pub fn file_manager_display_name(exe: &str) -> Cow<'_, str> {
    if is_auto(exe) {
        return Cow::Borrowed(if find_file_pilot().is_some() { "File Pilot" } else { "File Explorer" });
    }
    let file = exe_file_name(exe);
    match file.as_str() {
        "" | "explorer.exe" | "explorer" => Cow::Borrowed("File Explorer"),
        "fpilot.exe" | "fpilot" => Cow::Borrowed("File Pilot"),
        _ => {
            let path = Path::new(exe.trim().trim_matches('"'));
            let stem = path.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default();
            let clean = stem.trim().replace(['_', '-'], " ");
            let mut chars = clean.chars();
            match chars.next() {
                Some(first) => Cow::Owned(first.to_uppercase().chain(chars).collect()),
                None => Cow::Borrowed("File manager"),
            }
        }
    }
}

/// Known terminal families with distinct working-directory argument syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    WindowsTerminal,
    Pwsh,
    WindowsPowerShell,
    Cmd,
    WezTerm,
    Alacritty,
    Other,
}

impl TerminalKind {
    /// Classify a terminal by executable name or full path (case-insensitive).
    pub fn from_name(terminal: &str) -> Self {
        let file = exe_file_name(terminal);
        match file.as_str() {
            "wt.exe" | "wt" | "windowsterminal.exe" => Self::WindowsTerminal,
            "pwsh.exe" | "pwsh" => Self::Pwsh,
            "powershell.exe" | "powershell" => Self::WindowsPowerShell,
            "cmd.exe" | "cmd" => Self::Cmd,
            "wezterm-gui.exe" | "wezterm.exe" | "wezterm" => Self::WezTerm,
            "alacritty.exe" | "alacritty" => Self::Alacritty,
            _ => Self::Other,
        }
    }
}

fn exe_file_name(s: &str) -> String {
    Path::new(s.trim().trim_matches('"'))
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Escape for a single-quoted PowerShell literal. PowerShell also treats the typographic quotes
/// U+2018..=U+201B as string delimiters, so those are doubled too.
fn powershell_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out
}

/// Build the command-line parameters that open `terminal` in `cwd`.
pub fn terminal_args(terminal: &str, cwd: Option<&str>) -> String {
    let kind = TerminalKind::from_name(terminal);
    let Some(cwd) = cwd.map(str::trim).filter(|c| !c.is_empty()) else {
        return match kind {
            TerminalKind::Pwsh | TerminalKind::WindowsPowerShell => "-NoExit".into(),
            _ => String::new(),
        };
    };
    match kind {
        TerminalKind::WindowsTerminal => {
            // `;` separates wt commands even inside quotes; `\;` is the literal form.
            format!("-d {}", quote_arg(&cwd.replace(';', r"\;")))
        }
        TerminalKind::Pwsh => format!("-NoExit -WorkingDirectory {}", quote_arg(cwd)),
        TerminalKind::WindowsPowerShell => {
            let literal = powershell_literal(cwd);
            format!("-NoExit -Command \"Set-Location -LiteralPath '{literal}'\"")
        }
        TerminalKind::Cmd => format!("/K cd /d \"{cwd}\""),
        TerminalKind::WezTerm => format!("start --cwd {}", quote_arg(cwd)),
        TerminalKind::Alacritty => format!("--working-directory {}", quote_arg(cwd)),
        TerminalKind::Other => String::new(),
    }
}

/// Build the parameters for opening `path` in `manager`.
pub fn file_manager_args(manager: &str, path: &str, select_file: bool, is_file: bool) -> String {
    match exe_file_name(manager).as_str() {
        "explorer.exe" | "explorer" => {
            if select_file {
                format!("/select,\"{path}\"")
            } else {
                format!("\"{path}\"")
            }
        }
        "fpilot.exe" | "fpilot" => {
            let target = if is_file {
                Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
            } else {
                path.to_string()
            };
            quote_arg(&target)
        }
        _ => quote_arg(path),
    }
}

fn path_entry_exists(p: &Path) -> bool {
    // App-execution aliases (WindowsApps\wt.exe) are reparse points that `metadata` cannot follow.
    p.is_file() || fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir())
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = env::var_os("PATH").map(|p| env::split_paths(&p).collect()).unwrap_or_default();
    let system_root = env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let program_files = env::var_os("ProgramFiles").map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from);
    if let Some(local) = env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(local.join(r"Microsoft\WindowsApps"));
        dirs.push(local.join(r"Microsoft\WinGet\Links"));
    }
    dirs.push(system_root.join("System32"));
    dirs.push(system_root.join(r"System32\WindowsPowerShell\v1.0"));
    dirs.push(system_root.clone());
    dirs.push(program_files.join(r"PowerShell\7"));
    dirs.push(program_files.join("WezTerm"));
    dirs.push(program_files.join("Alacritty"));
    dirs
}

/// Resolve an executable name (or verify a full path) against PATH and well-known locations.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    let trimmed = name.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let direct = Path::new(trimmed);
    if direct.is_absolute() || trimmed.contains('\\') || trimmed.contains('/') {
        return path_entry_exists(direct).then(|| direct.to_path_buf());
    }
    let with_ext = if Path::new(trimmed).extension().is_some() { trimmed.to_string() } else { format!("{trimmed}.exe") };
    search_dirs()
        .into_iter()
        .map(|d| d.join(&with_ext))
        .find(|p| path_entry_exists(p))
}

/// Installed terminal executables (by file name), in preference order.
pub fn detect_terminals() -> Vec<String> {
    TERMINAL_CANDIDATES.iter().filter(|n| find_executable(n).is_some()).map(|n| n.to_string()).collect()
}

/// Installed file managers (by file name), in preference order. `explorer.exe` is always listed.
pub fn detect_file_managers() -> Vec<String> {
    FILE_MANAGER_CANDIDATES
        .iter()
        .filter(|n| n.eq_ignore_ascii_case("explorer.exe") || resolve_manager_exe(n).is_some())
        .map(|n| n.to_string())
        .collect()
}

/// Installed `FPilot.exe`, cached for the process: App Paths (HKCU, HKLM), the default per-user
/// and per-machine install folders, Uninstall entries, PATH / WinGet links, then the Start Menu
/// shortcut's target.
pub fn find_file_pilot() -> Option<PathBuf> {
    static FPILOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    FPILOT.get_or_init(probe_file_pilot).clone()
}

fn probe_file_pilot() -> Option<PathBuf> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let roots = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE];
    let app_path = r"Software\Microsoft\Windows\CurrentVersion\App Paths\FPilot.exe";
    roots
        .iter()
        .find_map(|r| reg_string(*r, app_path, "").map(PathBuf::from).filter(|p| p.is_file()))
        .or_else(|| {
            let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
            let pf = env::var_os("ProgramFiles").map(PathBuf::from);
            [local, pf].into_iter().flatten().map(|d| d.join(r"Voidstar\FilePilot\FPilot.exe")).find(|p| p.is_file())
        })
        .or_else(|| roots.iter().find_map(|r| uninstall_entry(*r)))
        .or_else(|| find_executable("FPilot.exe"))
        .or_else(start_menu_file_pilot)
}

/// `REG_SZ` value `name` of `root\path` (expanded, unquoted).
fn reg_string(root: windows::Win32::System::Registry::HKEY, path: &str, name: &str) -> Option<String> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ};
    let (key, value) = (HSTRING::from(path), HSTRING::from(name));
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: fixed UTF-16 buffer with its byte size; string values only (expanded by the API).
    let rc = unsafe {
        RegGetValueW(root, &key, &value, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
    };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]).trim().trim_matches('"').to_string();
    (rc == ERROR_SUCCESS && !s.is_empty()).then_some(s)
}

/// `FPilot.exe` from an Uninstall entry whose display name is File Pilot (`InstallLocation`, else
/// the `DisplayIcon` path).
fn uninstall_entry(root: windows::Win32::System::Registry::HKEY) -> Option<PathBuf> {
    use windows::core::{HSTRING, PWSTR};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, KEY_READ};
    const BASES: [&str; 2] = [
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ];
    for base in BASES {
        let mut hk = HKEY::default();
        // SAFETY: read-only open; the handle is closed below.
        if unsafe { RegOpenKeyExW(root, &HSTRING::from(base), None, KEY_READ, &mut hk) } != ERROR_SUCCESS {
            continue;
        }
        let mut found = None;
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: `name` and `len` describe a valid buffer.
            let rc = unsafe { RegEnumKeyExW(hk, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
            if rc != ERROR_SUCCESS {
                break;
            }
            let sub = format!(r"{base}\{}", String::from_utf16_lossy(&name[..len as usize]));
            let display = reg_string(root, &sub, "DisplayName").unwrap_or_default();
            if !display.to_ascii_lowercase().contains("file pilot") {
                continue;
            }
            let from_dir = reg_string(root, &sub, "InstallLocation").map(|d| PathBuf::from(d).join("FPilot.exe"));
            let from_icon = reg_string(root, &sub, "DisplayIcon")
                .map(|i| PathBuf::from(i.rsplit_once(',').map_or(i.as_str(), |(p, _)| p).trim_matches('"')));
            found = [from_dir, from_icon].into_iter().flatten().find(|p| p.is_file() && exe_file_name(&p.to_string_lossy()) == "fpilot.exe");
            if found.is_some() {
                break;
            }
        }
        // SAFETY: `hk` was opened above.
        unsafe {
            let _ = RegCloseKey(hk);
        }
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Target of a `File Pilot.lnk` in the per-user or all-users Start Menu.
fn start_menu_file_pilot() -> Option<PathBuf> {
    let dirs = [env::var_os("APPDATA"), env::var_os("ProgramData")];
    dirs.into_iter()
        .flatten()
        .map(|d| PathBuf::from(d).join(r"Microsoft\Windows\Start Menu\Programs"))
        .flat_map(|d| [d.join("File Pilot.lnk"), d.join(r"File Pilot\File Pilot.lnk")])
        .filter(|l| l.is_file())
        .find_map(|l| shortcut_target(&l))
        .filter(|p| p.is_file() && exe_file_name(&p.to_string_lossy()) == "fpilot.exe")
}

/// Resolves a `.lnk` with `IShellLinkW` (no UI, no network search).
fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
        STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    // SAFETY: balanced COM init on success only; every interface is released before uninit.
    unsafe {
        let inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let out = (|| {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
            let mut buf = [0u16; 1024];
            link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
        })();
        if inited {
            CoUninitialize();
        }
        out
    }
}

/// The executable `manager` launches: `auto` (or empty) picks File Pilot when installed, else
/// File Explorer; a bare `FPilot.exe` also resolves through [`find_file_pilot`]. `None` when the
/// named manager is not installed.
fn resolve_manager_exe(manager: &str) -> Option<String> {
    if is_auto(manager) {
        return Some(find_file_pilot().map_or_else(|| "explorer.exe".into(), |p| p.to_string_lossy().into_owned()));
    }
    let name = manager.trim().trim_matches('"');
    if matches!(exe_file_name(name).as_str(), "explorer.exe" | "explorer") {
        return Some("explorer.exe".into());
    }
    let found = find_executable(name).or_else(|| (exe_file_name(name) == "fpilot.exe").then(find_file_pilot).flatten());
    found.map(|p| p.to_string_lossy().into_owned())
}

fn resolve_launch_target(name: &str) -> String {
    find_executable(name).map_or_else(|| name.trim().trim_matches('"').to_string(), |p| p.to_string_lossy().into_owned())
}

/// Open a terminal, optionally in `cwd`, elevated via `runas` when `admin` is true.
pub fn open_terminal(terminal: &str, cwd: Option<&str>, admin: bool) -> Result<(), String> {
    let terminal = if terminal.trim().is_empty() { "wt.exe" } else { terminal };
    let cwd = cwd.map(str::trim).filter(|c| !c.is_empty());
    if let Some(dir) = cwd {
        if !Path::new(dir).is_dir() {
            return Err(format!("working directory does not exist: {dir}"));
        }
    }
    let file = resolve_launch_target(terminal);
    let params = terminal_args(terminal, cwd);
    let verb = if admin { "runas" } else { "open" };
    shell_execute(verb, &file, &params, cwd)
}

/// Reveal or open `path` in the given file manager (`auto` = File Pilot when installed). A manager
/// that is missing or fails to start falls back to File Explorer.
pub fn open_in_file_manager(manager: &str, path: &str, select_file: bool) -> Result<(), String> {
    let path = path.trim().trim_matches('"');
    let p = Path::new(path);
    if path.is_empty() || !p.exists() {
        return Err(format!("path does not exist: {path}"));
    }
    let explorer = || shell_execute("open", "explorer.exe", &file_manager_args("explorer.exe", path, select_file, p.is_file()), None);
    match resolve_manager_exe(manager) {
        Some(exe) if exe != "explorer.exe" => {
            let params = file_manager_args(&exe, path, select_file, p.is_file());
            shell_execute("open", &exe, &params, None).or_else(|_| explorer())
        }
        _ => explorer(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_kind_classification() {
        assert_eq!(TerminalKind::from_name("wt.exe"), TerminalKind::WindowsTerminal);
        assert_eq!(TerminalKind::from_name(r"C:\Program Files\PowerShell\7\pwsh.exe"), TerminalKind::Pwsh);
        assert_eq!(TerminalKind::from_name("PowerShell.EXE"), TerminalKind::WindowsPowerShell);
        assert_eq!(TerminalKind::from_name("cmd"), TerminalKind::Cmd);
        assert_eq!(TerminalKind::from_name("wezterm-gui.exe"), TerminalKind::WezTerm);
        assert_eq!(TerminalKind::from_name("alacritty.exe"), TerminalKind::Alacritty);
        assert_eq!(TerminalKind::from_name("foo.exe"), TerminalKind::Other);
    }

    #[test]
    fn terminal_arg_formatting() {
        let cwd = Some(r"C:\Users\me\My Docs");
        assert_eq!(terminal_args("wt.exe", cwd), r#"-d "C:\Users\me\My Docs""#);
        assert_eq!(terminal_args("pwsh.exe", cwd), r#"-NoExit -WorkingDirectory "C:\Users\me\My Docs""#);
        assert_eq!(
            terminal_args("powershell.exe", cwd),
            r#"-NoExit -Command "Set-Location -LiteralPath 'C:\Users\me\My Docs'""#
        );
        assert_eq!(terminal_args("cmd.exe", cwd), r#"/K cd /d "C:\Users\me\My Docs""#);
        assert_eq!(terminal_args("wezterm-gui.exe", cwd), r#"start --cwd "C:\Users\me\My Docs""#);
        assert_eq!(terminal_args("alacritty.exe", cwd), r#"--working-directory "C:\Users\me\My Docs""#);
    }

    #[test]
    fn terminal_args_edge_cases() {
        assert_eq!(terminal_args("wt.exe", Some(r"C:\")), r#"-d "C:\\""#);
        assert_eq!(terminal_args("cmd.exe", Some(r"C:\")), r#"/K cd /d "C:\""#);
        assert_eq!(
            terminal_args("powershell.exe", Some(r"C:\Bob's")),
            r#"-NoExit -Command "Set-Location -LiteralPath 'C:\Bob''s'""#
        );
        assert_eq!(terminal_args("wt.exe", Some(r"C:\a;calc")), r#"-d "C:\a\;calc""#);
        assert_eq!(
            terminal_args("powershell.exe", Some("C:\\a\u{2019}; calc")),
            "-NoExit -Command \"Set-Location -LiteralPath 'C:\\a\u{2019}\u{2019}; calc'\""
        );
        assert_eq!(terminal_args("wt.exe", None), "");
        assert_eq!(terminal_args("pwsh.exe", Some("  ")), "-NoExit");
    }

    #[test]
    fn file_manager_arg_formatting() {
        let f = r"C:\Users\me\Downloads\a b.zip";
        assert_eq!(file_manager_args("explorer.exe", f, true, true), r#"/select,"C:\Users\me\Downloads\a b.zip""#);
        assert_eq!(file_manager_args("explorer.exe", r"C:\Data", false, false), r#""C:\Data""#);
        assert_eq!(file_manager_args("FPilot.exe", f, true, true), r#""C:\Users\me\Downloads""#);
        assert_eq!(file_manager_args("fpilot.exe", r"D:\", false, false), r#""D:\\""#);
    }

    #[test]
    fn detection_always_includes_explorer() {
        assert!(detect_file_managers().iter().any(|m| m == "explorer.exe"));
        assert!(find_executable("").is_none());
    }

    #[test]
    fn auto_and_missing_managers_resolve_to_an_installed_one() {
        let auto = resolve_manager_exe("auto").unwrap();
        assert_eq!(resolve_manager_exe("").unwrap(), auto);
        match find_file_pilot() {
            Some(fp) => {
                assert_eq!(auto, fp.to_string_lossy());
                assert_eq!(exe_file_name(&resolve_manager_exe("FPilot.exe").unwrap()), "fpilot.exe");
                assert_eq!(file_manager_display_name("auto"), "File Pilot");
            }
            None => {
                assert_eq!(auto, "explorer.exe");
                assert_eq!(resolve_manager_exe("FPilot.exe"), None);
                assert_eq!(file_manager_display_name(" Auto "), "File Explorer");
            }
        }
        assert_eq!(resolve_manager_exe(r"C:\Windows\EXPLORER.EXE").as_deref(), Some("explorer.exe"));
        assert_eq!(resolve_manager_exe(r"Z:\aether\missing\Files.exe"), None);
    }

    #[test]
    fn file_manager_names_are_human() {
        assert_eq!(FILE_MANAGER_CANDIDATES[0], "explorer.exe");
        assert_eq!(file_manager_display_name("explorer.exe"), "File Explorer");
        assert_eq!(file_manager_display_name(r"C:\Windows\EXPLORER.EXE"), "File Explorer");
        assert_eq!(file_manager_display_name(""), file_manager_display_name("auto"));
        assert_eq!(file_manager_display_name("FPilot.exe"), "File Pilot");
        assert_eq!(file_manager_display_name(r#""C:\Apps\FPilot.exe""#), "File Pilot");
        assert_eq!(file_manager_display_name(r"C:\Tools\double_commander.exe"), "Double commander");
        assert_eq!(file_manager_display_name("files-app.exe"), "Files app");
    }
}
