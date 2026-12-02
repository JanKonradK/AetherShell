//! Terminal and file-manager detection and launching.

use std::borrow::Cow;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::util::{quote_arg, shell_execute};

/// Terminal executables probed in preference order.
pub const TERMINAL_CANDIDATES: &[&str] =
    &["wt.exe", "pwsh.exe", "powershell.exe", "cmd.exe", "wezterm-gui.exe", "alacritty.exe"];

/// File-manager executables probed in preference order.
pub const FILE_MANAGER_CANDIDATES: &[&str] = &["explorer.exe", "FPilot.exe"];

/// Human name of a file manager for menus (`Reveal in File Explorer`), never the raw exe name.
pub fn file_manager_display_name(exe: &str) -> Cow<'_, str> {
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
        .filter(|n| n.eq_ignore_ascii_case("explorer.exe") || find_executable(n).is_some())
        .map(|n| n.to_string())
        .collect()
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

/// Reveal or open `path` in the given file manager.
pub fn open_in_file_manager(manager: &str, path: &str, select_file: bool) -> Result<(), String> {
    let path = path.trim().trim_matches('"');
    let p = Path::new(path);
    if path.is_empty() || !p.exists() {
        return Err(format!("path does not exist: {path}"));
    }
    let manager = if manager.trim().is_empty() { "explorer.exe" } else { manager };
    let params = file_manager_args(manager, path, select_file, p.is_file());
    let file = resolve_launch_target(manager);
    shell_execute("open", &file, &params, None)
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
    fn file_manager_names_are_human() {
        assert_eq!(FILE_MANAGER_CANDIDATES[0], "explorer.exe");
        assert_eq!(file_manager_display_name("explorer.exe"), "File Explorer");
        assert_eq!(file_manager_display_name(r"C:\Windows\EXPLORER.EXE"), "File Explorer");
        assert_eq!(file_manager_display_name(""), "File Explorer");
        assert_eq!(file_manager_display_name("FPilot.exe"), "File Pilot");
        assert_eq!(file_manager_display_name(r#""C:\Apps\FPilot.exe""#), "File Pilot");
        assert_eq!(file_manager_display_name(r"C:\Tools\double_commander.exe"), "Double commander");
        assert_eq!(file_manager_display_name("files-app.exe"), "Files app");
    }
}
