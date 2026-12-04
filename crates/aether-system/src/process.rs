//! Spawning `aether-shell.exe` app roles (`--files`, `--photos`, `--video`).

use std::ffi::{OsStr, OsString};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use aether_types::AppRole;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `exe <role flag> <extra_args...>`: every argument is a separate OS argument (quoted by
/// `Command`, never shell-concatenated), so paths with spaces or quotes stay intact.
pub fn role_command(exe: &Path, role: AppRole, extra_args: &[OsString]) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg(role.flag())
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Starts this executable in `role` and returns the child PID (the child is not waited on).
pub fn spawn_self_role(role: AppRole, extra_args: &[OsString]) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Couldn't locate aether-shell.exe: {e}"))?;
    let child = role_command(&exe, role, extra_args)
        .spawn()
        .map_err(|e| format!("Couldn't start {}: {e}", role.flag()))?;
    Ok(child.id())
}

/// Arguments [`role_command`] passes, in order (for logs and tests).
pub fn role_args(role: AppRole, extra_args: &[OsString]) -> Vec<OsString> {
    std::iter::once(OsStr::new(role.flag()).to_os_string()).chain(extra_args.iter().cloned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_arguments_stay_separate() {
        let extra = [OsString::from(r"C:\My Photos\a b.jpg"), OsString::from("--edit"), OsString::from("x\" & calc")];
        let cmd = role_command(Path::new(r"C:\apps\aether-shell.exe"), AppRole::Photos, &extra);
        assert_eq!(cmd.get_program(), OsStr::new(r"C:\apps\aether-shell.exe"));
        let args: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(args, [OsStr::new("--photos"), extra[0].as_os_str(), extra[1].as_os_str(), extra[2].as_os_str()]);
        assert_eq!(role_args(AppRole::Photos, &extra), [OsString::from("--photos"), extra[0].clone(), extra[1].clone(), extra[2].clone()]);
        let files = role_command(Path::new("a.exe"), AppRole::Files, &[]);
        assert_eq!(files.get_args().collect::<Vec<_>>(), [OsStr::new("--files")]);
        assert_eq!(role_args(AppRole::Video, &[]), [OsString::from("--video")]);
    }
}
