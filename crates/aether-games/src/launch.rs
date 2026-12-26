//! Direct game launches: start the game process itself (never its launcher or store page) with
//! the right working directory, arguments and rights, and fall back to the developer launcher
//! with a reason when the game can't start.
//!
//! Elevation routes ([`GameElevation`]):
//! - `Invoker`: `CreateProcessW` (via `std::process::Command`, separate arguments, no shell).
//! - `RunAsInvoker`: same, with `__COMPAT_LAYER=RunAsInvoker` set in the child's environment
//!   block only, for games whose manifest asks for admin rights they don't need.
//! - `Task`: a user-approved `\AetherShell\Games\<task>` scheduled task (registered once through
//!   one UAC prompt, see SECURITY.md). It runs only after its action is checked to still be the
//!   exact executable the game resolves to.
//! - `Prompt`: `ShellExecuteExW` `runas` on the game executable itself: one standard UAC prompt.
//!
//! No UAC bypass of any kind is used.
//!
//! [`open_launcher`] opens the launcher or store page of a game on request, for updates.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use aether_types::{DiscoveredGame, ElevatedGameTask, GameElevation, GameLauncher, GamingConfig};
use windows::core::{BSTR, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_CANCELLED, HANDLE, HLOCAL, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA, OPEN_EXISTING,
    WRITE_DAC, WRITE_OWNER,
};

/// Task Scheduler folder holding the opt-in prompt-free game tasks.
pub const TASK_FOLDER: &str = r"\AetherShell\Games";
/// `ERROR_ELEVATION_REQUIRED`: `CreateProcessW` refused an executable that demands admin rights.
const ERROR_ELEVATION_REQUIRED: i32 = 740;

/// One concrete way to start something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchRoute {
    /// An executable with separate arguments.
    Exe { program: String, args: Vec<String>, cwd: Option<String>, elevation: GameElevation },
    /// A store URI (`steam://rungameid/..`, `com.epicgames.launcher://..`, `shell:AppsFolder\..`).
    Uri(String),
}

/// What launching a game will do, decided without touching the process table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub game_id: String,
    pub name: String,
    pub route: LaunchRoute,
    /// Developer launcher / store route used when `route` can't start the game.
    pub fallback: Option<LaunchRoute>,
    /// Set when `route` already *is* the fallback (the game executable is missing).
    pub reason: Option<String>,
    /// Elevated task to try first when `route` uses [`GameElevation::Task`].
    pub task: Option<ElevatedGameTask>,
}

impl LaunchPlan {
    /// The route starts the game process itself (not a store or developer launcher).
    pub fn is_direct(&self) -> bool {
        self.reason.is_none() && matches!(self.route, LaunchRoute::Exe { .. })
    }

    /// One-line description for dry runs and diagnostics.
    pub fn describe(&self) -> String {
        let route = |r: &LaunchRoute| match r {
            LaunchRoute::Exe { program, args, elevation, .. } => {
                let args = if args.is_empty() { String::new() } else { format!(" {}", quote_args(args)) };
                format!("{program}{args} [{}]", elevation_label(*elevation))
            }
            LaunchRoute::Uri(u) => format!("{u} [store]"),
        };
        let mut s = route(&self.route);
        if let Some(reason) = &self.reason {
            s.push_str(&format!(" (fallback: {reason})"));
        }
        s
    }
}

pub fn elevation_label(e: GameElevation) -> &'static str {
    match e {
        GameElevation::Invoker => "as invoker",
        GameElevation::RunAsInvoker => "RunAsInvoker, no prompt",
        GameElevation::Task => "prompt-free admin task",
        GameElevation::Prompt => "admin: one UAC prompt",
    }
}

fn is_uri(target: &str) -> bool {
    target.contains("://") || target.to_ascii_lowercase().starts_with("shell:")
}

/// Splits a stored argument string (`-a "b c" -d`) into separate arguments.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut has = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Joins arguments with `CommandLineToArgvW` quoting (for `ShellExecuteExW` and task actions).
pub fn quote_args(args: &[String]) -> String {
    args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ")
}

fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
                continue;
            }
            _ => {}
        }
        if c != '\\' {
            out.extend(std::iter::repeat_n('\\', slashes));
            slashes = 0;
            out.push(c);
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// Decides how `game` starts under `cfg` (per-game overrides, args overrides, elevation, tasks).
pub fn plan_launch(game: &DiscoveredGame, cfg: &GamingConfig) -> LaunchPlan {
    let launcher = (!game.launcher_exe.is_empty()).then(|| launcher_program(game));
    let store = (!game.launch_uri.trim().is_empty() && !game.launch_uri.eq_ignore_ascii_case(&game.exe_path)).then(|| {
        if is_uri(&game.launch_uri) {
            LaunchRoute::Uri(game.launch_uri.clone())
        } else {
            // A lightweight client CLI (Riot Client `--launch-product=..`).
            LaunchRoute::Exe {
                program: game.launch_uri.clone(),
                args: if game.exe_path.is_empty() || !game.prefer_direct_exe { split_args(&game.launch_args) } else { Vec::new() },
                cwd: Path::new(&game.launch_uri).parent().map(|p| p.to_string_lossy().into_owned()),
                elevation: GameElevation::Invoker,
            }
        }
    });
    let mut plan = LaunchPlan {
        game_id: game.id.clone(),
        name: game.name.clone(),
        route: LaunchRoute::Uri(String::new()),
        fallback: None,
        reason: None,
        task: None,
    };
    let exe = game.exe_path.trim();
    if game.starts_direct(cfg) {
        let args = cfg
            .launch_args_overrides
            .get(&game.id)
            .map_or_else(|| split_args(&game.launch_args), |a| split_args(a));
        let cwd = if game.working_dir.trim().is_empty() {
            Path::new(exe).parent().map(|p| p.to_string_lossy().into_owned())
        } else {
            Some(game.working_dir.clone())
        };
        let elevation = game.elevation(cfg);
        if elevation == GameElevation::Task {
            plan.task = cfg.elevated_game_tasks.iter().find(|t| {
                t.game_id == game.id && !t.task.is_empty() && t.exe_path.eq_ignore_ascii_case(exe)
            }).cloned();
        }
        plan.route = LaunchRoute::Exe { program: exe.to_string(), args, cwd, elevation };
        plan.fallback = launcher.or(store);
        if !matches!(elevation, GameElevation::Task | GameElevation::RunAsInvoker) && !Path::new(exe).is_file() {
            if let Some(fb) = plan.fallback.take() {
                plan.route = fb;
                plan.reason = Some("game files not found (update pending or moved?)".into());
            }
        }
        return plan;
    }
    match store.or_else(|| launcher.clone()) {
        Some(route) => {
            plan.route = route;
            plan.fallback = launcher.filter(|l| *l != plan.route);
        }
        None if !exe.is_empty() => {
            plan.route = LaunchRoute::Exe {
                program: exe.to_string(),
                args: split_args(&game.launch_args),
                cwd: Path::new(exe).parent().map(|p| p.to_string_lossy().into_owned()),
                elevation: game.elevation(cfg),
            };
        }
        None => {}
    }
    plan
}

/// [`plan_launch`] for one direct start, whatever the user's default for `game` is.
pub fn plan_direct(game: &DiscoveredGame, cfg: &GamingConfig) -> LaunchPlan {
    let mut cfg = cfg.clone();
    cfg.direct_launch_overrides.insert(game.id.clone(), true);
    plan_launch(game, &cfg)
}

/// The developer launcher of `game`. HoYoPlay serves several games and is told which one to show.
fn launcher_program(game: &DiscoveredGame) -> LaunchRoute {
    let biz = game.id.strip_prefix("hoyoplay:").filter(|b| b.contains('_') && b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
    LaunchRoute::Exe {
        program: game.launcher_exe.clone(),
        args: biz.map(|b| format!("--game={b}")).into_iter().collect(),
        cwd: Path::new(&game.launcher_exe).parent().map(|p| p.to_string_lossy().into_owned()),
        elevation: GameElevation::Invoker,
    }
}

/// What [`open_launcher`] opens for `game`.
pub fn launcher_route(game: &DiscoveredGame) -> Option<LaunchRoute> {
    Some(match game.launcher_route()? {
        GameLauncher::Program(_) => launcher_program(game),
        GameLauncher::SteamPage(id) => LaunchRoute::Uri(format!("steam://nav/games/details/{id}")),
        GameLauncher::Store(uri) => LaunchRoute::Uri(uri.to_string()),
    })
}

/// Opens the launcher or store page of `game`, where it updates. Call it off the UI thread.
pub fn open_launcher(game: &DiscoveredGame) -> Result<(), String> {
    let route = launcher_route(game).ok_or_else(|| format!("{} has no launcher", game.name))?;
    start(&route, None).map_err(|e| format!("Couldn't open the launcher of {}: {e}", game.name))
}

/// Plan for a bare launch target that isn't a discovered game (a pinned store URI or `.exe`).
pub fn plan_for_target(target: &str) -> LaunchPlan {
    let t = target.trim().to_string();
    let route = if is_uri(&t) {
        LaunchRoute::Uri(t.clone())
    } else {
        let cwd = Path::new(&t).parent().map(|p| p.to_string_lossy().into_owned());
        LaunchRoute::Exe { program: t.clone(), args: Vec::new(), cwd, elevation: GameElevation::Invoker }
    };
    LaunchPlan { game_id: String::new(), name: file_label(&t), route, fallback: None, reason: None, task: None }
}

/// Starts `plan` and returns the status line for the UI. Never blocks on the game; may block
/// on a UAC prompt for [`GameElevation::Prompt`], so call it off the UI thread.
pub fn execute(plan: &LaunchPlan) -> Result<String, String> {
    let name = &plan.name;
    if let Some(reason) = &plan.reason {
        start(&plan.route, None).map_err(|e| format!("Couldn't launch {name}: {e}"))?;
        return Ok(format!("{name}: {reason}, opened its launcher"));
    }
    // A saved approval covers one exact action. Never retry through runas or a launcher.
    if matches!(plan.route, LaunchRoute::Exe { elevation: GameElevation::Task, .. }) {
        checked_task(plan, true)
            .map_err(|why| format!("{name}: check prompt-free setup in Gaming ({why})"))?;
        return Ok(format!("Launched {name}"));
    }
    let mut note = "";
    let first = start(&plan.route, None);
    match first {
        Ok(()) => {
            let admin = matches!(&plan.route, LaunchRoute::Exe { elevation: GameElevation::Prompt, .. });
            let via = match &plan.route {
                LaunchRoute::Uri(u) => format!(" via {}", store_label(u)),
                _ => String::new(),
            };
            if admin {
                note = " (needs admin: enable prompt-free launch from its actions)";
            }
            Ok(format!("Launched {name}{via}{note}"))
        }
        Err(LaunchError::Cancelled) => Err(format!("{name}: the administrator prompt was cancelled")),
        Err(LaunchError::Failed(e)) if matches!(plan.route, LaunchRoute::Exe { elevation: GameElevation::RunAsInvoker, .. }) => {
            Err(format!("{name}: couldn't start without a prompt ({e})"))
        }
        Err(LaunchError::Failed(e)) => match &plan.fallback {
            Some(fb) => {
                start(fb, None).map_err(|e2| format!("Couldn't launch {name}: {e}; launcher also failed: {e2}"))?;
                Ok(format!("{name}: couldn't start the game ({e}), opened its launcher"))
            }
            None => Err(format!("Couldn't launch {name}: {e}")),
        },
    }
}

fn store_label(uri: &str) -> &'static str {
    let l = uri.to_ascii_lowercase();
    if l.starts_with("steam:") {
        "Steam"
    } else if l.starts_with("com.epicgames") {
        "Epic Games"
    } else if l.starts_with("shell:appsfolder") {
        "Microsoft Store"
    } else if l.starts_with("uplay:") {
        "Ubisoft Connect"
    } else {
        "its store"
    }
}

#[derive(Debug)]
enum LaunchError {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::Failed(e) => f.write_str(e),
        }
    }
}

/// Builds the direct-launch command: separate arguments, working directory, and the
/// `RunAsInvoker` compatibility layer in the child's own environment block when asked.
pub fn direct_command(program: &str, args: &[String], cwd: Option<&str>, run_as_invoker: bool) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(dir) = cwd.filter(|d| Path::new(d).is_dir()) {
        cmd.current_dir(dir);
    }
    if run_as_invoker {
        cmd.env("__COMPAT_LAYER", "RunAsInvoker");
    }
    cmd
}

fn start(route: &LaunchRoute, _: Option<()>) -> Result<(), LaunchError> {
    match route {
        LaunchRoute::Uri(uri) if uri.is_empty() => Err(LaunchError::Failed("nothing to launch".into())),
        LaunchRoute::Uri(uri) => shell_execute(uri, "", None, false),
        LaunchRoute::Exe { program, args, cwd, elevation } => {
            if !Path::new(program).is_file() {
                return Err(LaunchError::Failed(format!("{} not found", file_label(program))));
            }
            match elevation {
                GameElevation::Task => Err(LaunchError::Failed("missing approved task".into())),
                GameElevation::Prompt => {
                    shell_execute(program, &quote_args(args), cwd.as_deref(), true)
                }
                GameElevation::Invoker | GameElevation::RunAsInvoker => {
                    let compat = *elevation == GameElevation::RunAsInvoker;
                    match direct_command(program, args, cwd.as_deref(), compat).spawn() {
                        Ok(_child) => Ok(()),
                        // The manifest asked for admin after all: one standard prompt, still the game itself.
                        Err(e) if !compat && e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
                            shell_execute(program, &quote_args(args), cwd.as_deref(), true)
                        }
                        Err(e) => Err(LaunchError::Failed(e.to_string())),
                    }
                }
            }
        }
    }
}

fn file_label(p: &str) -> String {
    Path::new(p).file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().into_owned())
}

/// `ShellExecuteExW` (`open`, or `runas` for one UAC prompt); no error dialogs.
fn shell_execute(file: &str, params: &str, cwd: Option<&str>, elevate: bool) -> Result<(), LaunchError> {
    use windows::core::w;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let file_w = HSTRING::from(file);
    let params_w = HSTRING::from(params);
    let cwd_w = cwd.map(HSTRING::from);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: if elevate { w!("runas") } else { w!("open") },
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: if params.is_empty() { PCWSTR::null() } else { PCWSTR(params_w.as_ptr()) },
        lpDirectory: cwd_w.as_ref().map_or(PCWSTR::null(), |c| PCWSTR(c.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| {
        if e.code() == ERROR_CANCELLED.to_hresult() {
            LaunchError::Cancelled
        } else {
            LaunchError::Failed(e.message())
        }
    })
}

// ---- Opt-in prompt-free admin launches (scheduled task) ------------------------------------

/// Task name for `game_id`: ASCII letters, digits and `-` only, at most 48 characters.
pub fn task_name(game_id: &str) -> String {
    let mut s: String = game_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    s.truncate(48);
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "game".into() } else { s }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Task definition: runs `program` with highest rights for `user_sid`, on demand only (no
/// triggers), at normal priority, no time limit; only admins / SYSTEM may change it and the user
/// may only read and run it.
pub fn task_xml(user_sid: &str, program: &str, args: &[String], cwd: Option<&str>) -> String {
    let sid = xml_escape(user_sid);
    let args = if args.is_empty() { String::new() } else { format!("\n      <Arguments>{}</Arguments>", xml_escape(&quote_args(args))) };
    let cwd = cwd.map_or_else(String::new, |c| format!("\n      <WorkingDirectory>{}</WorkingDirectory>", xml_escape(c)));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>AetherShell</Author>
    <Description>AetherShell prompt-free game launch (opt-in). Remove it in AetherShell Settings.</Description>
    <SecurityDescriptor>D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;GRGX;;;{sid})</SecurityDescriptor>
  </RegistrationInfo>
  <Triggers />
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{}</Command>{args}{cwd}
    </Exec>
  </Actions>
</Task>
"#,
        xml_escape(program)
    )
}

/// `true` when the current (unelevated) user can modify `path`: write or replace the file, or
/// add / delete entries in the folder, or change its permissions. Opens handles for the check
/// only (nothing is written).
pub fn user_can_modify(path: &Path) -> bool {
    let is_dir = path.is_dir();
    let masks: &[u32] = if is_dir {
        &[FILE_ADD_FILE.0, FILE_ADD_SUBDIRECTORY.0, FILE_DELETE_CHILD.0, DELETE.0, WRITE_DAC.0, WRITE_OWNER.0]
    } else {
        &[FILE_WRITE_DATA.0, DELETE.0, WRITE_DAC.0, WRITE_OWNER.0]
    };
    let name = HSTRING::from(path.as_os_str());
    let flags = if is_dir { FILE_FLAG_BACKUP_SEMANTICS } else { FILE_FLAGS_AND_ATTRIBUTES(0) };
    masks.iter().any(|&mask| {
        // SAFETY: valid path; the handle is closed right away.
        match unsafe {
            CreateFileW(&name, mask, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, flags, None)
        } {
            Ok(h) => {
                // SAFETY: handle from CreateFileW.
                unsafe {
                    let _ = CloseHandle(h);
                }
                true
            }
            Err(_) => false,
        }
    })
}

/// Why `program` must not get a prompt-free elevated task, if it mustn't: it has to be an
/// existing absolute `.exe` that neither it nor its folder can be modified without admin rights
/// (otherwise any program running as the user could swap it and gain admin silently).
pub fn task_refusal(program: &str) -> Option<String> {
    let p = Path::new(program);
    if !p.is_absolute() || !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) || !p.is_file() {
        return Some("the game executable wasn't found".into());
    }
    let dir = p.parent()?;
    if user_can_modify(p) || user_can_modify(dir) {
        return Some(format!(
            "{} is in a folder your account can change, so a prompt-free admin launch could be abused; install the game under Program Files instead",
            file_label(program)
        ));
    }
    None
}

/// Registers the prompt-free task for `plan` (must be a direct launch that needs admin rights):
/// validates the executable, then asks Windows for **one** UAC prompt to run `schtasks.exe
/// /create`. Blocks until the prompt is answered; call off the UI thread.
pub fn register_prompt_free(plan: &LaunchPlan) -> Result<ElevatedGameTask, String> {
    let LaunchRoute::Exe { program, args, cwd, elevation } = &plan.route else {
        return Err(format!("{} doesn't start directly", plan.name));
    };
    if plan.reason.is_some() || !matches!(elevation, GameElevation::Prompt | GameElevation::Task) {
        return Err(format!("{} starts without an administrator prompt already", plan.name));
    }
    if let Some(why) = task_refusal(program) {
        return Err(format!("Can't make {} prompt-free: {why}", plan.name));
    }
    let sid = current_user_sid().ok_or("couldn't read the current user's SID")?;
    let task = task_name(&plan.game_id);
    let xml = task_xml(&sid, program, args, cwd.as_deref());
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or("LOCALAPPDATA is not set")?
        .join(r"AetherShell\tasks");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("{task}.xml"));
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
    let params = quote_args(&[
        "/create".into(),
        "/tn".into(),
        format!(r"{TASK_FOLDER}\{task}"),
        "/xml".into(),
        file.to_string_lossy().into_owned(),
        "/f".into(),
    ]);
    let result = run_schtasks_elevated(&params);
    let _ = std::fs::remove_file(&file);
    result.map_err(|e| format!("Couldn't enable prompt-free launch for {}: {e}", plan.name))?;
    Ok(ElevatedGameTask { game_id: plan.game_id.clone(), name: plan.name.clone(), task, exe_path: program.clone() })
}

/// Deletes a prompt-free task (one UAC prompt: the task is admin-owned).
pub fn unregister_prompt_free(task: &ElevatedGameTask) -> Result<(), String> {
    let params = quote_args(&["/delete".into(), "/tn".into(), format!(r"{TASK_FOLDER}\{}", task_name(&task.task)), "/f".into()]);
    run_schtasks_elevated(&params)
}

/// `schtasks.exe <params>` through `runas` (one UAC prompt), waiting up to a minute for it.
fn run_schtasks_elevated(params: &str) -> Result<(), String> {
    use windows::core::w;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let exe = HSTRING::from(system.join(r"System32\schtasks.exe").as_os_str());
    let params_w = HSTRING::from(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` and its strings outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| {
        if e.code() == ERROR_CANCELLED.to_hresult() { "the administrator prompt was cancelled".to_string() } else { e.message() }
    })?;
    let process = info.hProcess;
    if process.is_invalid() {
        return Err("schtasks didn't start".into());
    }
    // SAFETY: process handle owned here and closed below.
    let waited = unsafe { WaitForSingleObject(process, 60_000) };
    let mut code = 1u32;
    // SAFETY: as above.
    let ok = unsafe { GetExitCodeProcess(process, &mut code) }.is_ok();
    // SAFETY: as above.
    unsafe {
        let _ = CloseHandle(process);
    }
    if waited != WAIT_OBJECT_0 || !ok || code != 0 {
        return Err(format!("schtasks failed (exit {code})"));
    }
    Ok(())
}

/// Checks the saved action against the game without running it.
pub fn validate_task(plan: &LaunchPlan) -> Result<(), String> {
    checked_task(plan, false)
}

fn checked_task(plan: &LaunchPlan, run: bool) -> Result<(), String> {
    let LaunchRoute::Exe { program, args, elevation: GameElevation::Task, .. } = &plan.route else {
        return Err("not a task launch".into());
    };
    let task = plan.task.as_ref().ok_or("missing approval")?;
    use windows::core::Interface;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::TaskScheduler::{IExecAction, ITaskService, TaskScheduler};
    use windows::Win32::System::Variant::VARIANT;

    if !task.exe_path.eq_ignore_ascii_case(program) || task_refusal(program).is_some() {
        return Err("task no longer matches the game".into());
    }
    // SAFETY: balanced with CoUninitialize when this call initialised COM.
    let inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let result = (|| -> windows::core::Result<Result<(), String>> {
        // SAFETY: plain COM calls on interfaces owned by this closure.
        unsafe {
            let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let folder = service.GetFolder(&BSTR::from(TASK_FOLDER))?;
            let registered = folder.GetTask(&BSTR::from(task_name(&task.task)))?;
            let actions = registered.Definition()?.Actions()?;
            let mut count = 0;
            actions.Count(&mut count)?;
            if count != 1 {
                return Ok(Err("unexpected task actions".into()));
            }
            let exec: IExecAction = actions.get_Item(1)?.cast()?;
            let (mut path, mut task_args) = (BSTR::new(), BSTR::new());
            exec.Path(&mut path)?;
            exec.Arguments(&mut task_args)?;
            let path = path.to_string();
            if !path.trim().trim_matches('"').eq_ignore_ascii_case(program) || task_args != quote_args(args).as_str() {
                return Ok(Err("task no longer matches the game".into()));
            }
            if run {
                registered.Run(&empty)?;
            }
            Ok(Ok(()))
        }
    })();
    if inited {
        // SAFETY: paired with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    result.map_err(|e| e.message())?
}

/// String SID of the user running this process.
fn current_user_sid() -> Option<String> {
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = HANDLE::default();
    // SAFETY: pseudo-handle for this process; token closed below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    let mut buf = vec![0u8; 256];
    let mut len = 0u32;
    // SAFETY: buffer size passed; TOKEN_USER is written at its start.
    let got = unsafe { GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), buf.len() as u32, &mut len) };
    // SAFETY: token from OpenProcessToken.
    unsafe {
        let _ = CloseHandle(token);
    }
    got.ok()?;
    // SAFETY: `buf` holds a TOKEN_USER (alignment: Vec<u8> from the allocator is 8+ aligned in practice;
    // read unaligned to be safe).
    let user: TOKEN_USER = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
    let mut s = PWSTR::null();
    // SAFETY: SID points into `buf`; `s` is freed with LocalFree.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut s) }.ok()?;
    // SAFETY: NUL-terminated string from ConvertSidToStringSidW.
    let out = unsafe { s.to_string() }.ok();
    // SAFETY: allocated by ConvertSidToStringSidW.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::GameLauncherKind;

    fn game(dir: &Path) -> DiscoveredGame {
        let exe = dir.join(r"Game\Binaries\Win64\Game-Win64-Shipping.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"x").unwrap();
        std::fs::write(dir.join("launcher.exe"), b"x").unwrap();
        DiscoveredGame {
            id: "kuro:wuwa".into(),
            name: "Wuthering Waves".into(),
            exe_path: exe.to_string_lossy().into_owned(),
            working_dir: exe.parent().unwrap().to_string_lossy().into_owned(),
            launch_args: "-krqlv=hd".into(),
            install_dir: dir.to_string_lossy().into_owned(),
            launcher_exe: dir.join("launcher.exe").to_string_lossy().into_owned(),
            launcher: GameLauncherKind::Kuro,
            prefer_direct_exe: true,
            ..Default::default()
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("aether-games-launch-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn args_split_and_quote_round_trip() {
        assert_eq!(split_args(r#"-a "b c"  -d="e f" "#), ["-a", "b c", "-d=e f"]);
        assert_eq!(split_args(r#""""#), [""]);
        assert!(split_args("   ").is_empty());
        let args: Vec<String> = ["-x", "two words", r"C:\a b\", r#"q"t"#, ""].map(String::from).to_vec();
        assert_eq!(quote_args(&args), r#"-x "two words" "C:\a b\\" "q\"t" """#);
    }

    #[test]
    fn direct_plan_uses_game_exe_args_cwd_and_launcher_fallback() {
        let dir = temp("plan");
        let g = game(&dir);
        let cfg = GamingConfig::default();
        let plan = plan_launch(&g, &cfg);
        assert!(plan.is_direct());
        let LaunchRoute::Exe { program, args, cwd, elevation } = &plan.route else { panic!() };
        assert!(program.ends_with("Game-Win64-Shipping.exe"));
        assert_eq!(args, &["-krqlv=hd"]);
        assert!(cwd.as_deref().unwrap().ends_with(r"Binaries\Win64"));
        assert_eq!(*elevation, GameElevation::Invoker);
        assert!(matches!(&plan.fallback, Some(LaunchRoute::Exe { program, .. }) if program.ends_with("launcher.exe")));

        // Per-game args override replaces the detected defaults.
        let mut cfg2 = cfg.clone();
        cfg2.launch_args_overrides.insert(g.id.clone(), "-dx11 \"-name=a b\"".into());
        let LaunchRoute::Exe { args, .. } = plan_launch(&g, &cfg2).route else { panic!() };
        assert_eq!(args, ["-dx11", "-name=a b"]);

        // Missing game exe: the launcher with a reason, never silently.
        let mut gone = g.clone();
        gone.exe_path = dir.join("missing.exe").to_string_lossy().into_owned();
        let plan = plan_launch(&gone, &cfg);
        assert!(!plan.is_direct());
        assert!(plan.reason.as_deref().unwrap().contains("not found"));
        assert!(matches!(&plan.route, LaunchRoute::Exe { program, .. } if program.ends_with("launcher.exe")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_opens_its_launcher_on_request_or_by_default() {
        let dir = temp("launcher");
        let mut g = game(&dir);
        let mut cfg = GamingConfig::default();
        let program = |r: &LaunchRoute| match r {
            LaunchRoute::Exe { program, args, .. } => (file_label(program), args.join(" ")),
            LaunchRoute::Uri(u) => (u.clone(), String::new()),
        };
        assert_eq!(program(&launcher_route(&g).unwrap()), ("launcher.exe".into(), String::new()));
        assert_eq!(program(&plan_launch(&g, &cfg).route).0, "Game-Win64-Shipping.exe", "still direct by default");

        // Made the default: the launcher opens, one direct start stays possible with its approval.
        g.requires_admin = true;
        g.kernel_anticheat = true;
        cfg.elevated_game_tasks.push(ElevatedGameTask {
            game_id: g.id.clone(), name: g.name.clone(), task: task_name(&g.id), exe_path: g.exe_path.clone(),
        });
        cfg.direct_launch_overrides.insert(g.id.clone(), false);
        let plan = plan_launch(&g, &cfg);
        assert_eq!(program(&plan.route).0, "launcher.exe");
        assert!(plan.task.is_none() && plan.reason.is_none());
        let direct = plan_direct(&g, &cfg);
        assert_eq!(program(&direct.route).0, "Game-Win64-Shipping.exe");
        assert!(direct.task.is_some());

        // One launcher for several games is told which one to show.
        g.id = "hoyoplay:hk4e_global".into();
        assert_eq!(program(&launcher_route(&g).unwrap()).1, "--game=hk4e_global");
        for id in ["hoyoplay:hk4e", "hoyoplay:a_b --x"] {
            g.id = id.into();
            assert_eq!(program(&launcher_route(&g).unwrap()).1, "", "{id}");
        }
        // Steam shows the library page, even for a game that ships its own launcher.
        g.launcher = GameLauncherKind::Steam;
        g.id = "steam:42".into();
        assert_eq!(program(&launcher_route(&g).unwrap()).0, "steam://nav/games/details/42");
        g.id = "steam:42/../7".into();
        assert!(launcher_route(&g).is_none());
        let bare = DiscoveredGame { exe_path: "game.exe".into(), launch_uri: "game.exe".into(), ..Default::default() };
        assert!(open_launcher(&bare).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn elevation_routes() {
        let dir = temp("elev");
        let mut g = game(&dir);
        let mut cfg = GamingConfig::default();
        let elevation = |g: &DiscoveredGame, cfg: &GamingConfig| match plan_launch(g, cfg).route {
            LaunchRoute::Exe { elevation, .. } => elevation,
            LaunchRoute::Uri(_) => panic!(),
        };
        g.requires_admin = true;
        assert_eq!(elevation(&g, &cfg), GameElevation::RunAsInvoker);
        cfg.run_as_invoker = false;
        assert_eq!(elevation(&g, &cfg), GameElevation::Prompt);
        cfg.run_as_invoker = true;
        g.kernel_anticheat = true;
        assert_eq!(elevation(&g, &cfg), GameElevation::Prompt);
        cfg.elevated_game_tasks.push(ElevatedGameTask {
            game_id: g.id.clone(),
            name: g.name.clone(),
            task: task_name(&g.id),
            exe_path: g.exe_path.clone(),
        });
        let plan = plan_launch(&g, &cfg);
        assert_eq!(plan.task.as_ref().unwrap().task, "kuro-wuwa");
        assert!(matches!(plan.route, LaunchRoute::Exe { elevation: GameElevation::Task, .. }));
        // A task recorded for another executable is ignored.
        cfg.elevated_game_tasks[0].exe_path = r"C:\elsewhere\game.exe".into();
        assert_eq!(elevation(&g, &cfg), GameElevation::Prompt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_prompt_free_game_never_opens_its_launcher() {
        let dir = temp("missing-quiet");
        let mut g = game(&dir);
        g.requires_admin = true;
        std::fs::remove_file(&g.exe_path).unwrap();
        let mut cfg = GamingConfig { run_as_invoker: true, ..Default::default() };
        assert!(execute(&plan_launch(&g, &cfg)).unwrap_err().contains("without a prompt"));
        g.kernel_anticheat = true;
        cfg.elevated_game_tasks.push(ElevatedGameTask {
            game_id: g.id.clone(), name: g.name.clone(), task: task_name(&g.id), exe_path: g.exe_path.clone(),
        });
        let mut plan = plan_launch(&g, &cfg);
        assert!(execute(&plan).unwrap_err().contains("prompt-free setup"));
        plan.task = None;
        assert!(execute(&plan).unwrap_err().contains("missing approval"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn run_as_invoker_is_only_in_the_child_environment() {
        let cmd = direct_command(r"C:\Games\x.exe", &["-a".into(), "b c".into()], None, true);
        let envs: Vec<_> = cmd.get_envs().collect();
        assert_eq!(envs, [(std::ffi::OsStr::new("__COMPAT_LAYER"), Some(std::ffi::OsStr::new("RunAsInvoker")))]);
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["-a", "b c"]);
        assert!(std::env::var_os("__COMPAT_LAYER").is_none_or(|v| v != "RunAsInvoker"));
        let plain = direct_command(r"C:\Games\x.exe", &[], Some(r"Z:\missing-dir"), false);
        assert_eq!(plain.get_envs().count(), 0);
        assert_eq!(plain.get_current_dir(), None);
    }

    #[test]
    fn bare_targets_plan_without_a_shell_string() {
        let p = plan_for_target(" steam://rungameid/10 ");
        assert_eq!(p.route, LaunchRoute::Uri("steam://rungameid/10".into()));
        let p = plan_for_target(r"D:\G\game.exe");
        assert_eq!(p.name, "game.exe");
        assert!(matches!(p.route, LaunchRoute::Exe { ref cwd, elevation: GameElevation::Invoker, .. } if cwd.as_deref() == Some(r"D:\G")));
        assert!(execute(&plan_for_target(r"Z:\aether-missing\game.exe")).unwrap_err().contains("not found"));
        assert!(execute(&plan_for_target("")).is_err());
    }

    #[test]
    fn store_routes_and_overrides() {
        let steam = DiscoveredGame {
            id: "steam:1245620".into(),
            name: "ELDEN RING".into(),
            exe_path: r"C:\S\eldenring.exe".into(),
            launch_uri: "steam://rungameid/1245620".into(),
            launcher: GameLauncherKind::Steam,
            prefer_direct_exe: false,
            needs_store_client: true,
            ..Default::default()
        };
        let plan = plan_launch(&steam, &GamingConfig::default());
        assert_eq!(plan.route, LaunchRoute::Uri("steam://rungameid/1245620".into()));
        assert!(!plan.is_direct());
        let mut cfg = GamingConfig::default();
        cfg.direct_launch_overrides.insert(steam.id.clone(), true);
        // Forced direct but the exe is missing: falls back to the store URI with a reason.
        let plan = plan_launch(&steam, &cfg);
        assert_eq!(plan.route, LaunchRoute::Uri("steam://rungameid/1245620".into()));
        assert!(plan.reason.is_some());
        assert_eq!(store_label("steam://rungameid/1"), "Steam");
        assert_eq!(store_label(r"shell:AppsFolder\A_b!Game"), "Microsoft Store");
    }

    #[test]
    fn task_definition_is_exact_and_locked_down() {
        assert_eq!(task_name("kuro:wuwa"), "kuro-wuwa");
        assert_eq!(task_name("perfectworld:NTEGlobal"), "perfectworld-nteglobal");
        assert_eq!(task_name("::"), "game");
        let xml = task_xml("S-1-5-21-1-2-3-1001", r"C:\Program Files\G & G\game.exe", &["-a".into(), "b c".into()], Some(r"C:\Program Files\G & G"));
        assert!(xml.contains(r"<Command>C:\Program Files\G &amp; G\game.exe</Command>"));
        assert!(xml.contains(r#"<Arguments>-a &quot;b c&quot;</Arguments>"#));
        assert!(xml.contains("<WorkingDirectory>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<Triggers />"));
        assert!(xml.contains("(A;;GRGX;;;S-1-5-21-1-2-3-1001)"));
        assert!(xml.contains("<Priority>4</Priority>"));
        assert!(current_user_sid().is_some_and(|s| s.starts_with("S-1-5-")));
    }

    #[test]
    fn prompt_free_refuses_user_writable_games() {
        // A temp folder belongs to the user: never eligible for an elevated task.
        let dir = temp("writable");
        let exe = dir.join("game.exe");
        std::fs::write(&exe, b"x").unwrap();
        assert!(user_can_modify(&exe) && user_can_modify(&dir));
        assert!(task_refusal(&exe.to_string_lossy()).unwrap().contains("can change"));
        assert!(task_refusal(r"C:\definitely\missing.exe").is_some());
        assert!(task_refusal("relative.exe").is_some());
        let _ = std::fs::remove_dir_all(&dir);
        // System binaries are admin-only for a standard (unelevated) token.
        let notepad = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()) + r"\System32\notepad.exe";
        if !is_elevated() {
            assert!(!user_can_modify(Path::new(&notepad)));
        }
    }

    fn is_elevated() -> bool {
        use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut token = HANDLE::default();
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0;
        // SAFETY: reads this process's token elevation into a local out-struct and always closes the handle.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let ok = GetTokenInformation(token, TokenElevation, Some((&mut e as *mut TOKEN_ELEVATION).cast()), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len);
            let _ = CloseHandle(token);
            ok.is_ok() && e.TokenIsElevated != 0
        }
    }
}
