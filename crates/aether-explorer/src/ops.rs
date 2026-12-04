//! File operations through `IFileOperation` on one dedicated STA worker thread, plus the Ctrl+Z
//! undo journal for renames and moves.
//!
//! Copy, move, rename, new folder and delete-to-Recycle-Bin use `FOF_ALLOWUNDO` (and
//! `FOFX_RECYCLEONDELETE` for deletes), so Windows shows its own progress, conflict and elevation
//! dialogs, owned by the requesting window. A permanent delete runs only after the caller
//! confirmed (Shift+Delete). Results come back over a channel and wake the UI with `PostMessageW`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, IBindCtx, CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName, FILEOPERATION_FLAGS, FOFX_RECYCLEONDELETE,
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Most undo steps kept.
pub const UNDO_CAP: usize = 50;

/// One file operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Copy { items: Vec<PathBuf>, dest: PathBuf },
    Move { items: Vec<PathBuf>, dest: PathBuf },
    /// Moves each `(current, original)` back (undo of a move).
    MoveBack { items: Vec<(PathBuf, PathBuf)> },
    Rename { path: PathBuf, new_name: String },
    NewFolder { dir: PathBuf, name: String },
    Recycle { items: Vec<PathBuf> },
    /// Permanent delete (confirmed by the caller).
    Delete { items: Vec<PathBuf> },
}

impl Op {
    /// Paths this op is expected to produce (selected after the folder refreshes).
    pub fn produced(&self) -> Vec<PathBuf> {
        match self {
            Op::Copy { items, dest } | Op::Move { items, dest } => {
                items.iter().filter_map(|p| p.file_name().map(|n| dest.join(n))).collect()
            }
            Op::MoveBack { items } => items.iter().map(|(_, to)| to.clone()).collect(),
            Op::Rename { path, new_name } => path.parent().map(|d| vec![d.join(new_name)]).unwrap_or_default(),
            Op::NewFolder { dir, name } => vec![dir.join(name)],
            Op::Recycle { .. } | Op::Delete { .. } => Vec::new(),
        }
    }

    /// Short past-tense status line.
    pub fn done_text(&self) -> String {
        let n = |v: usize| if v == 1 { "1 item".to_string() } else { format!("{v} items") };
        match self {
            Op::Copy { items, .. } => format!("Copied {}", n(items.len())),
            Op::Move { items, .. } => format!("Moved {}", n(items.len())),
            Op::MoveBack { items } => format!("Moved back {}", n(items.len())),
            Op::Rename { new_name, .. } => format!("Renamed to \u{201C}{new_name}\u{201D}"),
            Op::NewFolder { name, .. } => format!("Created \u{201C}{name}\u{201D}"),
            Op::Recycle { items } => format!("Moved {} to the Recycle Bin", n(items.len())),
            Op::Delete { items } => format!("Deleted {}", n(items.len())),
        }
    }
}

/// A reversible step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoEntry {
    Rename { from: PathBuf, to: PathBuf },
    Move { moves: Vec<(PathBuf, PathBuf)> },
}

impl UndoEntry {
    /// The op that reverses this step.
    pub fn inverse(&self) -> Option<Op> {
        match self {
            UndoEntry::Rename { from, to } => {
                Some(Op::Rename { path: to.clone(), new_name: from.file_name()?.to_string_lossy().into_owned() })
            }
            UndoEntry::Move { moves } => {
                (!moves.is_empty()).then(|| Op::MoveBack { items: moves.iter().map(|(from, to)| (to.clone(), from.clone())).collect() })
            }
        }
    }
}

/// Ctrl+Z journal: renames and moves only.
#[derive(Debug, Clone, Default)]
pub struct UndoJournal {
    steps: Vec<UndoEntry>,
}

impl UndoJournal {
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Records a finished op; `exists` checks the file system (injectable for tests).
    pub fn record_with(&mut self, op: &Op, exists: impl Fn(&Path) -> bool) {
        let entry = match op {
            Op::Rename { path, new_name } => {
                let Some(to) = path.parent().map(|d| d.join(new_name)) else { return };
                if !exists(&to) || exists(path) && !same_ci(path, &to) {
                    return;
                }
                UndoEntry::Rename { from: path.clone(), to }
            }
            Op::Move { items, dest } => {
                let moves: Vec<(PathBuf, PathBuf)> = items
                    .iter()
                    .filter_map(|p| Some((p.clone(), dest.join(p.file_name()?))))
                    .filter(|(from, to)| exists(to) && !exists(from))
                    .collect();
                if moves.is_empty() {
                    return;
                }
                UndoEntry::Move { moves }
            }
            _ => return,
        };
        self.steps.push(entry);
        if self.steps.len() > UNDO_CAP {
            self.steps.remove(0);
        }
    }

    pub fn record(&mut self, op: &Op) {
        self.record_with(op, |p| p.symlink_metadata().is_ok());
    }

    /// Pops the latest step and returns the op that undoes it.
    pub fn pop(&mut self) -> Option<Op> {
        while let Some(e) = self.steps.pop() {
            if let Some(op) = e.inverse() {
                return Some(op);
            }
        }
        None
    }
}

fn same_ci(a: &Path, b: &Path) -> bool {
    crate::session::same_path(a, b)
}

/// Why a name can't be used for a file or folder, or `None` when it's fine.
pub fn invalid_name(name: &str) -> Option<&'static str> {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
        "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if name.trim().is_empty() {
        return Some("Type a name");
    }
    if name.chars().any(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) < 32) {
        return Some("A name can't contain \\ / : * ? \" < > |");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("A name can't end with a dot or a space");
    }
    if name == "." || name == ".." {
        return Some("That name is reserved");
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return Some("That name is reserved by Windows");
    }
    if name.chars().count() > 255 {
        return Some("That name is too long");
    }
    None
}

/// `base`, else `base (2)`, `base (3)`, … that doesn't exist in `dir`.
pub fn unique_name(dir: &Path, base: &str) -> String {
    unique_name_with(base, |n| dir.join(n).symlink_metadata().is_ok())
}

pub fn unique_name_with(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..10_000).map(|i| format!("{base} ({i})")).find(|n| !taken(n)).unwrap_or_else(|| base.to_string())
}

/// A finished job.
#[derive(Debug, Clone)]
pub struct OpDone {
    pub id: u64,
    pub op: Op,
    /// The op came from Ctrl+Z (never journaled again).
    pub undo: bool,
    pub result: Result<(), String>,
    /// The user cancelled part of it in a native dialog.
    pub aborted: bool,
}

struct Job {
    id: u64,
    owner: isize,
    op: Op,
    undo: bool,
}

/// The STA worker. Dropping it closes the queue; the thread ends after its current job.
pub struct OpWorker {
    tx: Option<Sender<Job>>,
    pub rx: Receiver<OpDone>,
    next: u64,
}

impl OpWorker {
    /// Starts the worker; `notify = (raw HWND, msg)` is posted after every finished job.
    pub fn start(notify: Option<(isize, u32)>) -> Self {
        let (tx, jobs) = mpsc::channel::<Job>();
        let (done_tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new().name("aether-files-ops".into()).spawn(move || worker(jobs, done_tx, notify));
        Self { tx: Some(tx), rx, next: 1 }
    }

    /// Queues `op` (owned by window `owner` for native dialogs); returns the job id.
    pub fn submit(&mut self, owner: HWND, op: Op, undo: bool) -> u64 {
        let id = self.next;
        self.next += 1;
        if let Some(tx) = &self.tx {
            let _ = tx.send(Job { id, owner: owner.0 as isize, op, undo });
        }
        id
    }
}

impl Drop for OpWorker {
    fn drop(&mut self) {
        self.tx = None;
    }
}

fn worker(jobs: Receiver<Job>, done: Sender<OpDone>, notify: Option<(isize, u32)>) {
    // SAFETY: fresh thread; balanced below when the init succeeded.
    let inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    for job in jobs {
        // SAFETY: COM objects are created and used only on this STA thread.
        let r = unsafe { perform(&job.op, HWND(job.owner as *mut _)) };
        let (result, aborted) = match r {
            Ok(aborted) => (Ok(()), aborted),
            Err(e) => (Err(e), false),
        };
        let _ = done.send(OpDone { id: job.id, op: job.op, undo: job.undo, result, aborted });
        if let Some((hwnd, msg)) = notify {
            // SAFETY: posting to a window that may already be gone only fails.
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        }
    }
    if inited {
        // SAFETY: matches the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}

unsafe fn item(p: &Path) -> Result<IShellItem, String> {
    SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None::<&IBindCtx>).map_err(|_| format!("Couldn't find \u{201C}{}\u{201D}", crate::model::display_name(p)))
}

/// Runs one op; `Ok(aborted)`.
unsafe fn perform(op: &Op, owner: HWND) -> Result<bool, String> {
    let fo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| format!("File operation: {e}"))?;
    let base = FOF_ALLOWUNDO.0 | FOF_NOCONFIRMMKDIR.0;
    let flags = match op {
        Op::Recycle { .. } => base | FOFX_RECYCLEONDELETE.0,
        Op::Delete { .. } => FOF_NOCONFIRMATION.0,
        _ => base,
    };
    fo.SetOperationFlags(FILEOPERATION_FLAGS(flags)).map_err(|e| e.to_string())?;
    if !owner.is_invalid() {
        let _ = fo.SetOwnerWindow(owner);
    }
    match op {
        Op::Copy { items, dest } => {
            let d = item(dest)?;
            for p in items {
                fo.CopyItem(&item(p)?, &d, None, None).map_err(|e| e.to_string())?;
            }
        }
        Op::Move { items, dest } => {
            let d = item(dest)?;
            for p in items {
                fo.MoveItem(&item(p)?, &d, None, None).map_err(|e| e.to_string())?;
            }
        }
        Op::MoveBack { items } => {
            for (from, to) in items {
                let (Some(dir), Some(name)) = (to.parent(), to.file_name()) else { continue };
                fo.MoveItem(&item(from)?, &item(dir)?, &HSTRING::from(name), None).map_err(|e| e.to_string())?;
            }
        }
        Op::Rename { path, new_name } => {
            if let Some(why) = invalid_name(new_name) {
                return Err(why.into());
            }
            fo.RenameItem(&item(path)?, &HSTRING::from(new_name.as_str()), None).map_err(|e| e.to_string())?;
        }
        Op::NewFolder { dir, name } => {
            if let Some(why) = invalid_name(name) {
                return Err(why.into());
            }
            const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
            fo.NewItem(&item(dir)?, FILE_ATTRIBUTE_DIRECTORY, &HSTRING::from(name.as_str()), None, None).map_err(|e| e.to_string())?;
        }
        Op::Recycle { items } | Op::Delete { items } => {
            for p in items {
                fo.DeleteItem(&item(p)?, None).map_err(|e| e.to_string())?;
            }
        }
    }
    fo.PerformOperations().map_err(|e| match op {
        Op::Recycle { .. } => "Moving to the Recycle Bin failed".to_string(),
        _ => e.message().to_string(),
    })?;
    Ok(fo.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn journal_records_and_inverts_rename_and_move() {
        let mut j = UndoJournal::default();
        let fs: HashSet<PathBuf> = [p(r"C:\d\new.txt"), p(r"C:\e\a.txt"), p(r"C:\e\b.txt")].into();
        let exists = |q: &Path| fs.contains(q);
        j.record_with(&Op::Rename { path: p(r"C:\d\old.txt"), new_name: "new.txt".into() }, exists);
        j.record_with(&Op::Move { items: vec![p(r"C:\d\a.txt"), p(r"C:\d\b.txt"), p(r"C:\d\gone.txt")], dest: p(r"C:\e") }, exists);
        j.record_with(&Op::Copy { items: vec![p(r"C:\d\x")], dest: p(r"C:\e") }, exists);
        j.record_with(&Op::Rename { path: p(r"C:\d\q"), new_name: "missing".into() }, exists);
        assert_eq!(j.len(), 2, "copies and failed renames aren't journaled");
        assert_eq!(
            j.pop(),
            Some(Op::MoveBack { items: vec![(p(r"C:\e\a.txt"), p(r"C:\d\a.txt")), (p(r"C:\e\b.txt"), p(r"C:\d\b.txt"))] })
        );
        assert_eq!(j.pop(), Some(Op::Rename { path: p(r"C:\d\new.txt"), new_name: "old.txt".into() }));
        assert_eq!(j.pop(), None);
        for i in 0..UNDO_CAP + 10 {
            j.record_with(&Op::Rename { path: p(&format!(r"C:\d\{i}")), new_name: "new.txt".into() }, exists);
        }
        assert_eq!(j.len(), UNDO_CAP);
    }

    #[test]
    fn case_only_rename_is_journaled() {
        let mut j = UndoJournal::default();
        j.record_with(&Op::Rename { path: p(r"C:\d\readme.md"), new_name: "README.md".into() }, |_| true);
        assert_eq!(j.pop(), Some(Op::Rename { path: p(r"C:\d\README.md"), new_name: "readme.md".into() }));
    }

    #[test]
    fn names_are_validated_and_made_unique() {
        assert_eq!(invalid_name("ok name.txt"), None);
        assert!(invalid_name("").is_some());
        assert!(invalid_name("a/b").is_some());
        assert!(invalid_name("trailing.").is_some());
        assert!(invalid_name("con.txt").is_some());
        assert!(invalid_name("console.txt").is_none());
        let taken: HashSet<&str> = ["New folder", "New folder (2)"].into();
        assert_eq!(unique_name_with("New folder", |n| taken.contains(n)), "New folder (3)");
        assert_eq!(unique_name_with("Fresh", |n| taken.contains(n)), "Fresh");
        assert_eq!(Op::Move { items: vec![p(r"C:\a\x.txt")], dest: p(r"D:\b") }.produced(), vec![p(r"D:\b\x.txt")]);
    }

    #[test]
    fn worker_renames_moves_and_undoes_on_sta() {
        let dir = std::env::temp_dir().join(format!("aether-explorer-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        let mut w = OpWorker::start(None);
        let wait = |w: &OpWorker| w.rx.recv_timeout(Duration::from_secs(20)).expect("op finished");
        let mut j = UndoJournal::default();
        let rename = Op::Rename { path: dir.join("a.txt"), new_name: "b.txt".into() };
        w.submit(HWND::default(), rename, false);
        let done = wait(&w);
        assert_eq!(done.result, Ok(()), "{done:?}");
        j.record(&done.op);
        assert!(dir.join("b.txt").exists() && !dir.join("a.txt").exists());
        w.submit(HWND::default(), Op::Move { items: vec![dir.join("b.txt")], dest: dir.join("sub") }, false);
        let done = wait(&w);
        assert_eq!(done.result, Ok(()));
        j.record(&done.op);
        assert!(dir.join("sub").join("b.txt").exists());
        w.submit(HWND::default(), Op::NewFolder { dir: dir.clone(), name: unique_name(&dir, "New folder") }, false);
        assert_eq!(wait(&w).result, Ok(()));
        assert!(dir.join("New folder").is_dir());
        // Ctrl+Z twice: move back, then rename back.
        let t0 = Instant::now();
        while let Some(op) = j.pop() {
            w.submit(HWND::default(), op, true);
            assert_eq!(wait(&w).result, Ok(()));
        }
        assert!(dir.join("a.txt").exists(), "undo restored the original name and folder");
        assert!(t0.elapsed() < Duration::from_secs(20));
        w.submit(HWND::default(), Op::Delete { items: vec![dir.join("New folder")] }, false);
        assert_eq!(wait(&w).result, Ok(()));
        assert!(!dir.join("New folder").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
