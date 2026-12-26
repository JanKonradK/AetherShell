//! Freeze driver: suspends the wanted shell hosts through `aether_system::host_freeze` and rescans
//! every [`RESCAN_SECS`] (hosts restart). Each [`FrozenHost`] is journaled in
//! `taskbar-journal.json` (`frozen`) **before** it is suspended and removed after it is resumed.
//!
//! Hosts are suspended, never terminated. A resume whose pid/name/create-time no longer match
//! (exited, pid reused) drops the stale journal entry instead of touching another process.

use aether_system::host_freeze::{self as hf, HostKind};
use aether_types::FrozenHost;
use parking_lot::Mutex;

/// Rescan period for restarted hosts.
pub const RESCAN_SECS: u64 = 15;

/// Hosts this process has suspended (shared by the guard, watchdog and UI threads).
static FROZEN: Mutex<Vec<FrozenHost>> = Mutex::new(Vec::new());

fn kind_of(name: &str) -> Option<HostKind> {
    hf::allowlisted(name)
}

fn journal_frozen(list: &[FrozenHost]) -> bool {
    let list = list.to_vec();
    crate::taskbar_ctl::update_journal(move |j| j.frozen = list).is_ok()
}

/// Hosts frozen right now.
pub fn frozen_count() -> usize {
    FROZEN.lock().len()
}

/// A copy of the frozen list (diagnostics, tests).
pub fn frozen() -> Vec<FrozenHost> {
    FROZEN.lock().clone()
}

/// Brings the frozen set in line with `kinds`: freezes running hosts of `kinds` that are not frozen
/// yet and resumes frozen hosts whose kind is no longer wanted. Returns the hosts now frozen.
pub fn sync(kinds: &[HostKind]) -> Vec<FrozenHost> {
    // Resume what is no longer wanted first.
    let unwanted: Vec<FrozenHost> = FROZEN.lock().iter().filter(|f| kind_of(&f.name).is_none_or(|k| !kinds.contains(&k))).cloned().collect();
    for f in &unwanted {
        resume_one(f);
    }
    if kinds.is_empty() {
        return frozen();
    }
    let mut failed = false;
    for p in hf::scan(kinds) {
        if hf::is_never(&p.name) {
            continue;
        }
        let known = FROZEN.lock().iter().any(|f| f.pid == p.pid && f.create_time == p.create_time);
        if known {
            continue;
        }
        let entry = FrozenHost { name: p.name.clone(), pid: p.pid, create_time: p.create_time };
        // Journal first: a crash between these two lines still leaves a resumable record.
        let next = {
            let mut list = FROZEN.lock();
            list.push(entry.clone());
            list.clone()
        };
        // Not on record: a crash could not resume it, so it keeps running.
        if !journal_frozen(&next) || hf::freeze(&p, true).is_err() {
            failed = true;
            let next = {
                let mut list = FROZEN.lock();
                list.retain(|f| *f != entry);
                list.clone()
            };
            journal_frozen(&next);
        }
    }
    if failed {
        super::notify(super::EVENT_FREEZE_FAILED);
    }
    frozen()
}

/// Resumes one host and forgets it. A host that exited (or whose pid was reused) is forgotten too:
/// `host_freeze::resume` never touches a process whose identity does not match.
fn resume_one(f: &FrozenHost) {
    let _ = hf::resume(f);
    let next = {
        let mut list = FROZEN.lock();
        list.retain(|x| x != f);
        list.clone()
    };
    journal_frozen(&next);
}

/// Resumes every frozen host of `kind` (escape hatch).
pub fn resume_kind(kind: HostKind) {
    let hosts: Vec<FrozenHost> = FROZEN.lock().iter().filter(|f| kind_of(&f.name) == Some(kind)).cloned().collect();
    for f in &hosts {
        resume_one(f);
    }
}

/// Resumes every host this process froze. Callable from any thread; cheap when nothing is frozen.
pub fn resume_all() {
    let hosts: Vec<FrozenHost> = FROZEN.lock().clone();
    if hosts.is_empty() {
        return;
    }
    for f in &hosts {
        let _ = hf::resume(f);
    }
    let next = {
        let mut list = FROZEN.lock();
        list.retain(|x| !hosts.contains(x));
        list.clone()
    };
    journal_frozen(&next);
}

/// Journal replay (`restore_from_journal`, `--guard`, `--restore-windows`): resumes `entries`,
/// forgetting any this process still tracks. Returns how many resumed (stale entries just drop).
pub fn resume_journaled(entries: &[FrozenHost]) -> usize {
    let mut n = 0;
    for f in entries {
        if hf::resume(f).is_ok() {
            n += 1;
        }
    }
    FROZEN.lock().retain(|x| !entries.contains(x));
    n
}

/// Last resort when no journal can be trusted: resumes every allowlisted host by name.
pub fn resume_all_by_name() -> usize {
    FROZEN.lock().clear();
    hf::resume_all_by_name()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_frozen_by_default_and_empty_sync_is_a_noop() {
        assert_eq!(frozen_count(), 0);
        assert!(sync(&[]).is_empty());
        resume_all();
        resume_kind(HostKind::Start);
        assert_eq!(RESCAN_SECS, 15);
    }

    #[test]
    fn stale_journal_entries_are_dropped_without_touching_other_processes() {
        // pid 0 never matches a live host: resume fails and the entry is just forgotten.
        let stale = FrozenHost { name: "SearchHost.exe".into(), pid: 0, create_time: 1 };
        assert_eq!(resume_journaled(std::slice::from_ref(&stale)), 0);
        assert!(!frozen().contains(&stale));
        assert_eq!(kind_of("SearchHost.exe"), Some(HostKind::Search));
        assert_eq!(kind_of("ShellExperienceHost.exe"), None, "NEVER list");
    }
}
