//! Pre-mutex auxiliary CLI role dispatcher for single-binary `aether-shell.exe`.
//!
//! Dispatches `--lens`, `--pick`, `--ocr`, `--pin-host`, `--guard`, `--restore-windows` (alias
//! `--restore-taskbar`), `--probe-tray` and `--reset-appearance` before mutex acquisition, and
//! validates `--preset full-shell|companion` (forwarded to a running instance with `WM_COPYDATA`,
//! else applied after startup).
//!
//! `--restore-windows` asks the running shell and waits for its answer. A request carries an id; the
//! shell queues it, runs it, and answers `status#<id>` with the result, so "restored" is printed only
//! after the desktop was checked and the config is on disk. While a shell window exists this process
//! never writes the config itself: there is one writer.

use aether_games as _;
use aether_types::{Config, PresetId};
use windows::core::w;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA};

use crate::msg::WM_APP_PRESET_IPC;

/// A request a second `aether-shell.exe` hands to the running one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcRequest {
    Preset(PresetId),
    /// Every OS replacement off and kept (`--restore-windows`).
    Restore,
}

impl IpcRequest {
    /// The `WM_COPYDATA` payload.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Preset(PresetId::FullShell) => "full_shell",
            Self::Preset(_) => "companion",
            Self::Restore => "restore",
        }
    }

    /// Strict payload parser (anything else is ignored).
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        match bytes {
            b"full_shell" => Some(Self::Preset(PresetId::FullShell)),
            b"companion" => Some(Self::Preset(PresetId::Companion)),
            b"restore" => Some(Self::Restore),
            _ => None,
        }
    }
}

/// `--preset <name>`: `None` without the flag, `Some(Err)` for a missing / unknown name.
pub fn preset_arg(args: &[String]) -> Option<Result<IpcRequest, String>> {
    let i = args.iter().position(|a| a == "--preset")?;
    Some(match args.get(i + 1).map(|v| v.trim().to_ascii_lowercase().replace('_', "-")).as_deref() {
        Some("full-shell") => Ok(IpcRequest::Preset(PresetId::FullShell)),
        Some("companion") => Ok(IpcRequest::Preset(PresetId::Companion)),
        Some(other) => Err(format!("Unknown preset '{other}' (expected full-shell or companion)")),
        None => Err("Usage: aether-shell --preset full-shell|companion".into()),
    })
}

/// What the payload of a `WM_COPYDATA` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// `<key>` (older senders) or `<key>#<id>`.
    Run(IpcRequest, u64),
    /// `status#<id>`: how request `id` went.
    Status(u64),
}

impl Ask {
    fn payload(self) -> String {
        match self {
            Self::Run(r, id) => format!("{}#{id:x}", r.key()),
            Self::Status(id) => format!("status#{id:x}"),
        }
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let Some(at) = bytes.iter().position(|b| *b == b'#') else {
            return IpcRequest::parse(bytes).map(|r| Self::Run(r, 0));
        };
        let (key, id) = (&bytes[..at], std::str::from_utf8(&bytes[at + 1..]).ok()?);
        if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let id = u64::from_str_radix(id, 16).ok().filter(|id| *id != 0)?;
        if key == b"status" {
            return Some(Self::Status(id));
        }
        IpcRequest::parse(key).map(|r| Self::Run(r, id))
    }
}

/// The shell's answers to [`Ask`]. `Accepted` is what older shells answer to a request without an id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(isize)]
pub enum Reply {
    Accepted = 1,
    /// Too many requests wait already; nothing was queued.
    Busy = 2,
    Waiting = 10,
    Done = 11,
    /// Something could not be restored.
    Partial = 12,
    /// The desktop is back, the config on disk was edited meanwhile.
    Conflict = 13,
}

impl Reply {
    fn from_raw(v: usize) -> Option<Self> {
        [Self::Accepted, Self::Busy, Self::Waiting, Self::Done, Self::Partial, Self::Conflict].into_iter().find(|r| *r as usize == v)
    }
}

/// Requests waiting for the UI thread, oldest first, and how the last ones went.
#[derive(Debug, Default)]
struct Desk {
    waiting: std::collections::VecDeque<(IpcRequest, u64)>,
    running: Option<u64>,
    done: std::collections::VecDeque<(u64, Reply)>,
}

impl Desk {
    const WAITING: usize = 8;
    const DONE: usize = 16;

    /// The answer to `ask`; `None` for an id this shell never saw.
    fn take(&mut self, ask: Ask) -> Option<Reply> {
        match ask {
            Ask::Run(_, id) if id != 0 && self.status(id).is_some() => Some(Reply::Accepted),
            Ask::Run(..) if self.waiting.len() >= Self::WAITING => Some(Reply::Busy),
            Ask::Run(r, id) => {
                self.waiting.push_back((r, id));
                Some(Reply::Accepted)
            }
            Ask::Status(id) => self.status(id),
        }
    }

    fn status(&self, id: u64) -> Option<Reply> {
        if self.running == Some(id) || self.waiting.iter().any(|w| w.1 == id) {
            return Some(Reply::Waiting);
        }
        self.done.iter().find(|d| d.0 == id).map(|d| d.1)
    }

    /// The next request, unless one is still running (a nested message loop got here).
    fn next(&mut self) -> Option<(IpcRequest, u64)> {
        if self.running.is_some() {
            return None;
        }
        let next = self.waiting.pop_front()?;
        self.running = Some(next.1);
        Some(next)
    }

    fn finish(&mut self, reply: Reply) {
        let Some(id) = self.running.take().filter(|id| *id != 0) else { return };
        if self.done.len() >= Self::DONE {
            self.done.pop_front();
        }
        self.done.push_back((id, reply));
    }
}

/// How a request to the running shell ended, seen from the asking process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// No shell window: this process may change the config itself.
    NoShell,
    /// A shell runs and did not answer in time (or is too old to tell).
    TimedOut,
    Got(Reply),
}

/// One blocking question to the bar window: `None` without a window, `Some(None)` without an answer.
fn ask(ask: Ask, wait_ms: u32) -> Option<Option<Reply>> {
    let payload = ask.payload();
    // SAFETY: `payload` outlives the synchronous send; the receiver only reads it.
    unsafe {
        let bar = FindWindowW(w!("AetherShellBar"), None).ok().filter(|b| !b.is_invalid())?;
        let cds = COPYDATASTRUCT { dwData: WM_APP_PRESET_IPC, cbData: payload.len() as u32, lpData: payload.as_ptr() as *mut _ };
        let mut result = 0usize;
        let sent = SendMessageTimeoutW(
            bar,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            wait_ms,
            Some(&mut result),
        );
        Some((sent.0 != 0).then(|| Reply::from_raw(result)).flatten())
    }
}

/// Hands `req` to the running instance and waits until it is done.
fn request(req: IpcRequest) -> Answer {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let id = (stamp ^ u64::from(std::process::id()) << 40).max(1);
    wait_for(req, id, WAIT, POLL, &mut |a| ask(a, 3000))
}

/// Longest wait for the running shell: Explorer calls alone may take seconds.
const WAIT: std::time::Duration = std::time::Duration::from_secs(15);
const POLL: std::time::Duration = std::time::Duration::from_millis(100);

fn wait_for(
    req: IpcRequest,
    id: u64,
    wait: std::time::Duration,
    poll: std::time::Duration,
    ask: &mut dyn FnMut(Ask) -> Option<Option<Reply>>,
) -> Answer {
    let until = std::time::Instant::now() + wait;
    let mut queued = false;
    loop {
        // Asking again with the same id never runs it twice.
        let reply = ask(if queued { Ask::Status(id) } else { Ask::Run(req, id) });
        match reply {
            // The shell went away before it finished: nobody else holds the config now.
            None => return Answer::NoShell,
            Some(Some(Reply::Accepted)) => queued = true,
            Some(Some(r @ (Reply::Done | Reply::Partial | Reply::Conflict))) => return Answer::Got(r),
            Some(Some(Reply::Busy | Reply::Waiting) | None) => {}
        }
        if std::time::Instant::now() >= until {
            return Answer::TimedOut;
        }
        std::thread::sleep(poll);
    }
}

/// Hands a `--preset` request to the running instance; `false` when it did not take effect.
pub fn send_ipc(req: IpcRequest) -> bool {
    request(req) == Answer::Got(Reply::Done)
}

/// `WM_COPYDATA` on a bar window: queues a valid request or answers for one. `0` = not understood.
///
/// # Safety
/// `lp` must be the `COPYDATASTRUCT` pointer of a `WM_COPYDATA` being handled.
pub unsafe fn on_copydata(lp: LPARAM) -> isize {
    let cds = lp.0 as *const COPYDATASTRUCT;
    if cds.is_null() || (*cds).dwData != WM_APP_PRESET_IPC || (*cds).lpData.is_null() || (*cds).cbData > 64 {
        return 0;
    }
    let bytes = std::slice::from_raw_parts((*cds).lpData as *const u8, (*cds).cbData as usize);
    let Some(ask) = Ask::parse(bytes) else { return 0 };
    let reply = DESK.with(|d| d.borrow_mut().take(ask));
    if matches!(ask, Ask::Run(..)) {
        // Out of the sender's synchronous call: apply from the queue.
        crate::app::post(crate::app::windows().bar, crate::msg::WM_APP_REDRAW);
    }
    reply.map_or(0, |r| r as isize)
}

thread_local! {
    static DESK: std::cell::RefCell<Desk> = std::cell::RefCell::default();
}

/// Runs the requests queued by [`on_copydata`] in order (called from the bar's `WM_APP_REDRAW`).
pub fn run_pending() {
    while let Some((req, _)) = DESK.with(|d| d.borrow_mut().next()) {
        let reply = run_request(req);
        DESK.with(|d| d.borrow_mut().finish(reply));
    }
}

/// Applies `req` in this (running) instance. An explicit CLI request is consent: it is kept.
pub fn run_request(req: IpcRequest) -> Reply {
    use crate::desktop_preset::{self, RestoreError};
    let done = match req {
        IpcRequest::Restore | IpcRequest::Preset(PresetId::Companion) => desktop_preset::restore_windows().map(|()| "Windows desktop restored"),
        IpcRequest::Preset(p) => desktop_preset::apply(p).map_err(RestoreError::Partial).map(|()| {
            desktop_preset::keep();
            "Snow is your desktop"
        }),
    };
    crate::settings_window::refresh_config();
    match done {
        Ok(text) => {
            crate::app::set_bar_toast(text.into(), true);
            Reply::Done
        }
        Err(RestoreError::Conflict) => {
            crate::app::set_bar_toast(desktop_preset::CONFLICT_TEXT.into(), false);
            Reply::Conflict
        }
        Err(RestoreError::Partial(e)) => {
            crate::app::set_bar_toast(e, false);
            Reply::Partial
        }
    }
}

/// If `args` specifies an auxiliary sub-role, execute it and return its exit code.
pub fn try_run_role(args: &[String]) -> Option<i32> {
    if let Some(code) = aether_lens::run_role_args(args) {
        return Some(code);
    }
    if let Some(Err(e)) = preset_arg(args) {
        attach_parent_console();
        eprintln!("{e}");
        return Some(2);
    }
    let role = args.get(1).map(String::as_str)?;
    match role {
        "--guard" => Some(crate::guard_role::run_guard_role(args)),
        "--restore-windows" | "--restore-taskbar" => Some(run_restore_windows_role()),
        "--probe-tray" => Some(run_probe_tray_role()),
        "--reset-appearance" => Some(run_reset_appearance_role()),
        _ => None,
    }
}

fn attach_parent_console() {
    // SAFETY: best-effort console attachment when invoked from a terminal.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// Exit codes of `--restore-windows` (`2` is a wrong command line). The uninstaller reads them.
pub mod exit {
    pub const DONE: i32 = 0;
    /// Something is still replaced, or could not be saved.
    pub const PARTIAL: i32 = 1;
    /// The running shell did not finish in time. The restore is on record for its next start.
    pub const TIMEOUT: i32 = 3;
    /// The desktop is back; the config file was edited meanwhile or does not parse.
    pub const CONFIG: i32 = 4;
}

/// `--restore-windows`: every OS replacement off. A running shell does it itself and is waited for;
/// asking it first matters, because its guard would hide the taskbar again behind our back. Without
/// a shell, or when it does not manage, the taskbar is restored from here.
fn run_restore_windows_role() -> i32 {
    attach_parent_console();
    match request(IpcRequest::Restore) {
        Answer::Got(Reply::Done) => {
            println!("Restored the Windows desktop in the running AetherShell.");
            exit::DONE
        }
        Answer::Got(Reply::Conflict) => {
            eprintln!("Restored the Windows desktop. The config was changed by another program: AetherShell finishes at its next start.");
            exit::CONFIG
        }
        Answer::NoShell => restore_offline(),
        answer => {
            let _ = crate::guard_role::restore_taskbar_role();
            // Never the config itself, the shell may still write it. Its next start reads this.
            let noted = note_restore();
            if answer == Answer::TimedOut {
                eprintln!("AetherShell did not answer. Close it (Task Manager if needed) and run this again.");
                return exit::TIMEOUT;
            }
            eprintln!("Some of the Windows desktop could not be restored{}.", if noted.is_ok() { "; AetherShell tries again at its next start" } else { "" });
            exit::PARTIAL
        }
    }
}

/// Leaves the restore on record for the next start of the shell.
fn note_restore() -> Result<(), String> {
    let cfg = aether_config::load_readonly().config;
    let plan = aether_config::preset_plan(PresetId::Companion, &cfg);
    aether_config::write_pending(&aether_types::PresetPlan { phase: aether_types::PlanPhase::Kept, ..plan })
}

fn restore_offline() -> i32 {
    let taskbar = crate::guard_role::restore_taskbar_role();
    let code = match switch_off_in_config(&aether_config::v3_path(), &aether_config::legacy_path(), &aether_config::bak_path(), &aether_config::pending_path()) {
        Ok(()) => exit::DONE,
        Err((code, e)) => {
            eprintln!("{e}");
            code
        }
    };
    if code == exit::DONE && taskbar == 0 {
        println!("Restored the Windows desktop.");
        return exit::DONE;
    }
    if taskbar != 0 {
        eprintln!("The Windows taskbar could not be restored completely. Restart Explorer or sign out, then run this again.");
        return exit::PARTIAL;
    }
    code
}

/// Every OS replacement off in the config on disk, and no half-applied preset left to undo that.
fn switch_off_in_config(v3: &std::path::Path, legacy: &std::path::Path, bak: &std::path::Path, pending: &std::path::Path) -> Result<(), (i32, String)> {
    let mut store = aether_config::ConfigStore::load_at(v3.into(), legacy.into(), bak.into());
    if let Some(bad) = store.unparseable_file() {
        return Err((exit::CONFIG, format!("Config not changed: {} does not parse.", bad.display())));
    }
    // An interrupted preset may have opened the Dock for good: its record knows.
    if let Some(p) = aether_config::read_pending_at(pending).filter(|p| p.phase == aether_types::PlanPhase::Unconfirmed) {
        store.update(|c| p.settle(c));
    }
    let plan = aether_config::preset_plan(PresetId::Companion, store.config());
    if !plan.is_noop() {
        store.update(|c| plan.after.apply_to(c));
    }
    match store.flush(false) {
        Ok(aether_config::FlushStatus::Written | aether_config::FlushStatus::Clean) => {}
        Ok(_) => return Err((exit::CONFIG, "Config not changed: another program edited it just now. Run this again.".into())),
        Err(e) => return Err((exit::PARTIAL, format!("Failed to save config: {e}"))),
    }
    aether_config::clear_pending_at(pending).map_err(|e| (exit::PARTIAL, e))
}

/// `--probe-tray`: the tray's UIA elements (control type, class, automation id, rect only).
fn run_probe_tray_role() -> i32 {
    attach_parent_console();
    let Some(worker) = aether_system::tray_icons::TrayWorker::spawn() else {
        eprintln!("Couldn't start the tray probe");
        return 1;
    };
    let rows = worker.probe(std::time::Duration::from_secs(5));
    if rows.is_empty() {
        eprintln!("No tray elements found");
        return 1;
    }
    for r in rows {
        let rc = r.rect;
        println!("{}\t{}\t{}\t{},{},{},{}", r.control_type, r.class_name, r.automation_id, rc.left, rc.top, rc.right, rc.bottom);
    }
    0
}

fn run_reset_appearance_role() -> i32 {
    attach_parent_console();
    let mut store = aether_config::ConfigStore::load();
    let def = Config::default();
    store.update(|c| {
        c.theme = def.theme;
        c.opacity = def.opacity;
        c.bar_height = def.bar_height;
        c.typography = def.typography.clone();
        c.appearance = def.appearance.clone();
        c.bar_layout = def.bar_layout.clone();
    });
    match store.flush(true) {
        Ok(_) => {
            println!("Reset AetherShell appearance settings to defaults.");
            0
        }
        Err(e) => {
            eprintln!("Failed to reset appearance: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn roles_validate_args_and_pass_through_normal_launch() {
        assert_eq!(try_run_role(&[s("aether-shell.exe")]), None);
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--unknown")]), None);
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--guard"), s("0")]), Some(2));
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--preset"), s("gamer")]), Some(2));
        assert_eq!(try_run_role(&[s("aether-shell.exe"), s("--preset")]), Some(2));
    }

    #[test]
    fn preset_args_and_ipc_payloads_are_strict() {
        let args = |v: &[&str]| v.iter().map(|x| s(x)).collect::<Vec<_>>();
        assert_eq!(preset_arg(&args(&["exe"])), None);
        assert_eq!(preset_arg(&args(&["exe", "--preset", "full-shell"])), Some(Ok(IpcRequest::Preset(PresetId::FullShell))));
        assert_eq!(preset_arg(&args(&["exe", "--preset", "Companion"])), Some(Ok(IpcRequest::Preset(PresetId::Companion))));
        assert!(matches!(preset_arg(&args(&["exe", "--preset", "clean-desktop"])), Some(Err(_))));
        for req in [IpcRequest::Preset(PresetId::FullShell), IpcRequest::Preset(PresetId::Companion), IpcRequest::Restore] {
            assert_eq!(IpcRequest::parse(req.key().as_bytes()), Some(req));
        }
        for ask in [Ask::Run(IpcRequest::Restore, 0xBEEF), Ask::Status(7)] {
            assert_eq!(Ask::parse(ask.payload().as_bytes()), Some(ask));
            assert!(ask.payload().len() <= 64);
        }
        // Requests of older builds carry no id.
        assert_eq!(Ask::parse(b"restore"), Some(Ask::Run(IpcRequest::Restore, 0)));
        for bad in [&b"restore#"[..], b"restore#0", b"restore#x", b"restore#+1", b"gamer#1", b"status", b"#1", b"status#1ffffffffffffffff"] {
            assert_eq!(Ask::parse(bad), None, "{bad:?}");
        }
        assert_eq!(IpcRequest::parse(b"full_shell "), None);
        assert_eq!(IpcRequest::parse(b"gamer"), None);
        assert_eq!(IpcRequest::parse(b""), None);
    }

    #[test]
    fn requests_run_in_order_and_answer_by_id() {
        let mut d = Desk::default();
        let (full, back) = (IpcRequest::Preset(PresetId::FullShell), IpcRequest::Restore);
        assert_eq!(d.take(Ask::Status(5)), None);
        assert_eq!(d.take(Ask::Run(full, 5)), Some(Reply::Accepted));
        assert_eq!(d.take(Ask::Run(back, 6)), Some(Reply::Accepted));
        assert_eq!(d.take(Ask::Run(back, 6)), Some(Reply::Accepted), "asked twice, queued once");
        assert_eq!(d.waiting.len(), 2);
        assert_eq!(d.next(), Some((full, 5)));
        assert_eq!(d.next(), None, "one at a time");
        assert_eq!((d.take(Ask::Status(5)), d.take(Ask::Status(6))), (Some(Reply::Waiting), Some(Reply::Waiting)));
        d.finish(Reply::Done);
        assert_eq!(d.take(Ask::Status(5)), Some(Reply::Done));
        assert_eq!(d.take(Ask::Run(full, 5)), Some(Reply::Accepted), "a finished request never runs again");
        assert_eq!(d.next(), Some((back, 6)));
        d.finish(Reply::Partial);
        assert_eq!(d.take(Ask::Status(6)), Some(Reply::Partial));
        for id in 100..100 + Desk::WAITING as u64 {
            assert_eq!(d.take(Ask::Run(back, id)), Some(Reply::Accepted));
        }
        assert_eq!(d.take(Ask::Run(back, 200)), Some(Reply::Busy));
        while d.next().is_some() {
            d.finish(Reply::Done);
        }
        for id in 300..340 {
            d.take(Ask::Run(back, id));
            d.next();
            d.finish(Reply::Done);
        }
        assert_eq!(d.done.len(), Desk::DONE, "bounded");
    }

    /// Success is reported only for a finished restore; silence, a late shell and a shell that went
    /// away are told apart.
    #[test]
    fn the_asking_side_waits_for_the_result() {
        let zero = std::time::Duration::ZERO;
        let long = std::time::Duration::from_secs(5);
        let run = |wait, script: Vec<Option<Option<Reply>>>| {
            let mut asked = Vec::new();
            let mut it = script.into_iter();
            let got = wait_for(IpcRequest::Restore, 9, wait, zero, &mut |a| {
                asked.push(a);
                it.next().unwrap_or(Some(None))
            });
            (got, asked)
        };
        let say = |r| Some(Some(r));
        let (got, asked) = run(long, vec![say(Reply::Accepted), say(Reply::Waiting), say(Reply::Done)]);
        assert_eq!(got, Answer::Got(Reply::Done));
        assert_eq!(asked, [Ask::Run(IpcRequest::Restore, 9), Ask::Status(9), Ask::Status(9)]);
        assert_eq!(run(long, vec![say(Reply::Accepted), say(Reply::Partial)]).0, Answer::Got(Reply::Partial));
        assert_eq!(run(long, vec![say(Reply::Accepted), say(Reply::Conflict)]).0, Answer::Got(Reply::Conflict));
        assert_eq!(run(long, vec![None]).0, Answer::NoShell);
        assert_eq!(run(long, vec![say(Reply::Accepted), None]).0, Answer::NoShell);
        assert_eq!(run(zero, vec![say(Reply::Accepted)]).0, Answer::TimedOut, "accepted is not done");
        assert_eq!(run(zero, vec![Some(None)]).0, Answer::TimedOut, "a hung shell");
        let (got, asked) = run(long, vec![say(Reply::Busy), say(Reply::Accepted), say(Reply::Done)]);
        assert_eq!((got, asked.len()), (Answer::Got(Reply::Done), 3));
        assert_eq!(asked[1], Ask::Run(IpcRequest::Restore, 9), "busy: asked to run again");
    }

    #[test]
    fn offline_restore_clears_a_half_applied_preset_and_repeats_cleanly() {
        use aether_types::{OsSurfaceState, PresetPlan};
        let dir = std::env::temp_dir().join(format!("aether-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (v3, legacy, bak, pending) = (dir.join("config.v3.toml"), dir.join("config.toml"), dir.join("bak"), dir.join("preset_pending.toml"));
        // Full Shell cut short on a desktop that had Alt+Tab replaced and the clipboard cache on.
        let mut cfg = Config::default();
        cfg.desktop.alt_tab = true;
        cfg.media.clipboard_disk_cache = true;
        cfg.monitor = aether_types::MonitorTarget::Secondary;
        let plan = PresetPlan { dock_auto_hide: Some(true), ..aether_config::preset_plan(PresetId::FullShell, &cfg) };
        plan.after.apply_to(&mut cfg);
        cfg.dock.auto_hide = false;
        let mut store = aether_config::ConfigStore::load_at(v3.clone(), legacy.clone(), bak.clone());
        store.update(|c| *c = cfg);
        store.flush(false).unwrap();
        aether_config::write_pending_at(&pending, &plan).unwrap();
        for round in 0..2 {
            assert_eq!(switch_off_in_config(&v3, &legacy, &bak, &pending), Ok(()), "round {round}");
            let on_disk = aether_config::load_readonly_from(&v3, &legacy).config;
            assert!(OsSurfaceState::from_config(&on_disk).windows_untouched());
            assert!(on_disk.media.clipboard_disk_cache, "a privacy choice, not a replacement");
            assert_eq!(on_disk.monitor, aether_types::MonitorTarget::Secondary);
            assert!(on_disk.dock.auto_hide);
            assert!(!pending.exists(), "nothing left that could undo the restore");
        }
        // A file that does not parse stays as it is and is never called a success.
        std::fs::write(&v3, "theme = [broken").unwrap();
        assert_eq!(switch_off_in_config(&v3, &legacy, &bak, &pending).unwrap_err().0, exit::CONFIG);
        assert_eq!(std::fs::read_to_string(&v3).unwrap(), "theme = [broken");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
