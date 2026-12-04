//! System ▸ Apps & startup: installed programs (`aether_files::scanner`, HKLM + HKCU + WOW6432) with
//! Uninstall behind a menu + confirm (the app's own `UninstallString` through `ShellExecuteExW`; UAC
//! is the OS's), and startup entries (`aether_system::startup`): HKCU rows toggle through
//! `Explorer\StartupApproved`, HKLM rows are read-only. `Run` values are never deleted.

use aether_files::scanner::InstalledApp;
use aether_system::startup::StartupEntry;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::jobs::Job;
use super::{bytes, card, confirm_card, note, Confirm, MenuItem, MenuKind, Pick, Row, SysAct, SysState, Trail};
use crate::settings_ui::{Act, Field, Ui};

/// Installed apps shown at once; the filter narrows the rest.
pub const MAX_APPS: usize = 40;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Data {
    pub apps: Vec<InstalledApp>,
    pub startup: Vec<StartupEntry>,
}

pub fn probe() -> Data {
    Data { apps: aether_files::scanner::scan_installed_apps(), startup: aether_system::startup::list() }
}

/// Indices of the apps matching `filter` (name or publisher, any case), in list order.
pub fn matching(apps: &[InstalledApp], filter: &str) -> Vec<usize> {
    let f = filter.trim().to_lowercase();
    apps.iter()
        .enumerate()
        .filter(|(_, a)| f.is_empty() || a.name.to_lowercase().contains(&f) || a.publisher.to_lowercase().contains(&f))
        .map(|(i, _)| i)
        .collect()
}

pub(super) fn key(sys: &SysState, i: usize) -> Option<String> {
    let a = sys.apps.as_ref()?.apps.get(i)?;
    a.can_uninstall().then(|| a.key.clone())
}

/// The confirmed app's interactive uninstaller (its quiet one only when nothing else exists).
pub(super) fn uninstall_job(sys: &SysState, key: &str) -> Option<Job> {
    let a = sys.apps.as_ref()?.apps.iter().find(|a| a.key == key)?;
    let cmd = if a.uninstall_string.trim().is_empty() { &a.quiet_uninstall_string } else { &a.uninstall_string };
    (!cmd.trim().is_empty()).then(|| Job::Uninstall(cmd.trim().to_string()))
}

pub(super) fn startup_job(sys: &SysState, i: u16) -> Option<Job> {
    let e = sys.apps.as_ref()?.startup.get(usize::from(i))?;
    e.source.user_writable().then(|| Job::Startup(Box::new(e.clone()), !e.enabled))
}

pub(super) fn menu(sys: &SysState, i: usize) -> Vec<MenuItem> {
    let Some(a) = sys.apps.as_ref().and_then(|d| d.apps.get(i)) else { return Vec::new() };
    let mut out = vec![MenuItem::info(a.name.clone())];
    if a.can_uninstall() {
        out.push(MenuItem::danger("Uninstall\u{2026}", Pick::Uninstall(i as u16)));
    }
    out
}

/// Splits an `UninstallString` into program and arguments: a quoted program, else everything up to
/// and including `.exe`, else the first word.
pub fn split_command(cmd: &str) -> (String, String) {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return (rest[..end].to_string(), rest[end + 1..].trim().to_string());
        }
    }
    let lower = cmd.to_ascii_lowercase();
    if let Some(i) = lower.find(".exe") {
        let end = i + 4;
        return (cmd[..end].to_string(), cmd[end..].trim().to_string());
    }
    match cmd.split_once(' ') {
        Some((a, b)) => (a.to_string(), b.trim().to_string()),
        None => (cmd.to_string(), String::new()),
    }
}

/// Starts the uninstaller exactly as Windows would (no elevation of our own; the OS asks).
pub(super) fn launch_uninstaller(cmd: &str) -> Result<(), String> {
    let (file, args) = split_command(cmd);
    if file.is_empty() {
        return Err("This app has no uninstaller".into());
    }
    let file = HSTRING::from(file.as_str());
    let args = HSTRING::from(args.as_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if args.is_empty() { PCWSTR::null() } else { PCWSTR(args.as_ptr()) },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the synchronous call (SEE_MASK_NOASYNC).
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| format!("Couldn't start the uninstaller: {}", e.message()))
}

fn app_detail(a: &InstalledApp) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !a.publisher.trim().is_empty() {
        parts.push(a.publisher.trim().to_string());
    }
    if let Some(b) = a.size_bytes.filter(|b| *b > 0) {
        parts.push(bytes(b));
    }
    parts.join(" \u{B7} ")
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    let st = ui.st;
    let Some(d) = st.sys.apps.as_deref() else {
        note(ui, "Reading installed apps\u{2026}");
        return;
    };
    // Startup first: short, and the usual reason to come here.
    let rows: Vec<Row<'_>> = d
        .startup
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let trail = match e.source.user_writable() {
                true => Trail::Toggle(e.enabled, Act::Sys(SysAct::Startup(i as u16))),
                false => Trail::Locked("Managed by administrator"),
            };
            let row = Row::new(e.name.clone(), trail);
            if i == 0 { row.spec("system.apps.startup") } else { row }
        })
        .collect();
    match rows.is_empty() {
        true => card(ui, "Startup", &[Row::new("Nothing starts with Windows", Trail::None).spec("system.apps.startup")]),
        false => card(ui, "Startup", &rows),
    }

    let s = ui.s();
    ui.group("Installed apps");
    let field = ui.take(ui.control_h(), 8.0 * s);
    let filter = st.sys.app_filter.clone();
    ui.input(Field::AppFilter, field, &filter, "Filter apps");
    let shown = matching(&d.apps, &filter);
    let rows: Vec<Row<'_>> = shown
        .iter()
        .take(MAX_APPS)
        .enumerate()
        .map(|(n, &i)| {
            let a = &d.apps[i];
            let trail = if a.can_uninstall() { Trail::More(MenuKind::App(i as u16)) } else { Trail::None };
            let row = Row::new(a.name.clone(), trail).detail(app_detail(a));
            if n == 0 { row.spec("system.apps.installed") } else { row }
        })
        .collect();
    if let Some(Confirm::Uninstall(key)) = &st.sys.confirm {
        if let Some(a) = d.apps.iter().find(|a| &a.key == key) {
            confirm_card(ui, &format!("Uninstall {}?", a.name), "Its own uninstaller opens next.", "Uninstall");
        }
    }
    match rows.is_empty() {
        true => card(ui, "", &[Row::new("No apps match", Trail::None).spec("system.apps.installed")]),
        false => card(ui, "", &rows),
    }
    if shown.len() > MAX_APPS {
        note(ui, &format!("Showing {MAX_APPS} of {}. Type to filter.", shown.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_ui::system::tests::sample;
    use aether_system::startup::StartupSource;

    #[test]
    fn uninstall_strings_split_like_windows() {
        assert_eq!(
            split_command(r#""C:\Program Files\App\unins000.exe" /SILENT"#),
            (r"C:\Program Files\App\unins000.exe".into(), "/SILENT".into())
        );
        assert_eq!(split_command("MsiExec.exe /X{1234}"), ("MsiExec.exe".into(), "/X{1234}".into()));
        assert_eq!(
            split_command(r"C:\Program Files\App\uninstall.exe --remove"),
            (r"C:\Program Files\App\uninstall.exe".into(), "--remove".into())
        );
        assert_eq!(split_command("rundll32 x.dll,Run"), ("rundll32".into(), "x.dll,Run".into()));
        assert_eq!(split_command("  "), (String::new(), String::new()));
    }

    #[test]
    fn filter_matches_name_or_publisher_and_hklm_rows_are_read_only() {
        let mut sys = sample();
        let d = sys.apps.as_ref().unwrap();
        assert_eq!(matching(&d.apps, ""), [0, 1]);
        assert_eq!(matching(&d.apps, "GAME"), [1]);
        assert_eq!(matching(&d.apps, "vendor").len(), 2);
        assert!(matching(&d.apps, "zzz").is_empty());
        assert!(matches!(startup_job(&sys, 0), Some(Job::Startup(e, false)) if e.source == StartupSource::HkcuRun));
        assert!(startup_job(&sys, 1).is_none(), "HKLM is managed by an administrator");
        assert!(matches!(uninstall_job(&sys, "{E1}"), Some(Job::Uninstall(c)) if c.contains("uninstall.exe")));
        sys.apps.as_mut().unwrap().apps[0].uninstall_string.clear();
        assert!(key(&sys, 0).is_none() && menu(&sys, 0).len() == 1, "nothing to uninstall with");
    }
}
