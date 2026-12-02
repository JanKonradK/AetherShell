//! Companion script launcher.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, PartialEq, Eq)]
enum Runner {
    PowerShell,
    Cmd,
    Direct,
}

fn runner_for(path: &Path) -> Result<Runner, String> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "ps1" => Ok(Runner::PowerShell),
        "bat" | "cmd" => Ok(Runner::Cmd),
        "exe" => Ok(Runner::Direct),
        _ => Err("Unsupported script type; expected .ps1, .bat, .cmd or .exe".into()),
    }
}

fn system32(rel: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32").join(rel)
}

/// Start a `.ps1`/`.bat`/`.cmd`/`.exe` companion script, hidden and without waiting for it.
pub fn run_companion_script(script_path: &str) -> Result<(), String> {
    let raw = script_path.trim().trim_matches('"');
    let path = std::path::absolute(raw).map_err(|_| "Invalid script path".to_string())?;
    let runner = runner_for(&path)?;
    if !path.is_file() {
        return Err(format!("Script not found: {}", path.display()));
    }
    let mut cmd = match runner {
        Runner::PowerShell => {
            let mut c = Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"));
            c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&path);
            c
        }
        Runner::Cmd => {
            let text = path.to_string_lossy();
            if text.contains(['"', '%']) {
                return Err("Script path contains characters cmd.exe cannot quote".into());
            }
            let mut c = Command::new(system32("cmd.exe"));
            // /S strips only the outer quotes, so spaces and '&' in the path stay literal.
            c.raw_arg(format!("/D /S /C \"\"{text}\"\""));
            c
        }
        Runner::Direct => Command::new(&path),
    };
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(drop)
        .map_err(|e| format!("Failed to start script: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn runner_by_extension() {
        for (f, r) in [
            ("a.PS1", Runner::PowerShell),
            ("a.bat", Runner::Cmd),
            ("a.CMD", Runner::Cmd),
            ("a.exe", Runner::Direct),
        ] {
            assert_eq!(runner_for(Path::new(f)), Ok(r));
        }
        assert!(runner_for(Path::new("a.vbs")).is_err());
        assert!(run_companion_script(r"C:\definitely\missing.bat").is_err());
    }

    #[test]
    fn scripts_run_from_awkward_paths() {
        let dir = std::env::temp_dir().join(format!("aether obs & s {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (file, body) in [
            ("run me.cmd", "@echo ok>cmd.out\r\n"),
            ("run me.ps1", "Set-Content ps.out ok\r\n"),
        ] {
            std::fs::write(dir.join(file), body).unwrap();
            run_companion_script(&dir.join(file).to_string_lossy()).unwrap();
        }
        let done = || dir.join("cmd.out").is_file() && dir.join("ps.out").is_file();
        let end = Instant::now() + Duration::from_secs(20);
        while !done() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        let ok = done();
        std::thread::sleep(Duration::from_millis(500));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok);
    }
}
