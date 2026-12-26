//! Small shared Win32 helpers (ShellExecuteW wrapper, argument quoting).

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SHOW_WINDOW_CMD, SW_SHOWNORMAL};

/// Launch `file` through `ShellExecuteW` with the given verb (`open` / `runas`).
pub(crate) fn shell_execute(verb: &str, file: &str, params: &str, dir: Option<&str>) -> Result<(), String> {
    shell_execute_show(verb, file, params, dir, SW_SHOWNORMAL)
}

/// `ShellExecuteW` wrapper with explicit show command; maps `<= 32` return codes to errors.
pub(crate) fn shell_execute_show(
    verb: &str,
    file: &str,
    params: &str,
    dir: Option<&str>,
    show: SHOW_WINDOW_CMD,
) -> Result<(), String> {
    let verb_h = HSTRING::from(verb);
    let file_h = HSTRING::from(file);
    let params_h = HSTRING::from(params);
    let dir_h = dir.filter(|d| !d.is_empty()).map(HSTRING::from);
    let params_p = if params.is_empty() { PCWSTR::null() } else { PCWSTR(params_h.as_ptr()) };
    let dir_p = dir_h.as_ref().map_or(PCWSTR::null(), |h| PCWSTR(h.as_ptr()));
    let verb_p = if verb == "open" && aether_types::opens_without_verb(file) { PCWSTR::null() } else { PCWSTR(verb_h.as_ptr()) };
    // SAFETY: all string pointers reference HSTRINGs that outlive the call.
    let code = unsafe { ShellExecuteW(None, verb_p, &file_h, params_p, dir_p, show) }.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(match code {
            2 => format!("{file}: file not found"),
            3 => format!("{file}: path not found"),
            5 => format!("{file}: access denied or elevation cancelled"),
            31 => format!("{file}: no association for verb '{verb}'"),
            other => format!("{file}: ShellExecuteW failed (code {other})"),
        })
    }
}

/// Quote an argument for `CommandLineToArgvW`-style parsers, doubling trailing backslashes
/// so `"C:\"` does not escape the closing quote.
pub(crate) fn quote_arg(s: &str) -> String {
    let trailing = s.chars().rev().take_while(|&c| c == '\\').count();
    let mut out = String::with_capacity(s.len() + trailing + 2);
    out.push('"');
    out.push_str(s);
    out.extend(std::iter::repeat_n('\\', trailing));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::quote_arg;

    #[test]
    fn quote_arg_doubles_trailing_backslashes() {
        assert_eq!(quote_arg(r"C:\Users\me"), r#""C:\Users\me""#);
        assert_eq!(quote_arg(r"C:\"), r#""C:\\""#);
        assert_eq!(quote_arg(r"D:\a b\\"), r#""D:\a b\\\\""#);
    }
}
