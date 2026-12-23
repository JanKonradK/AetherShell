//! Dock model (pure, no Win32): tiles keyed by identity, pinned + running groups, stacks, trash,
//! the launch debounce (B3) and the stable 2 s MRU cycle ring (B2).
//!
//! Every motion track and slot spring is keyed by [`TileKey`], never by a slot index (B6), so a
//! tile keeps its lift / press / bounce / position while other tiles appear or disappear.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aether_system::folder_watch::DropKind;
use aether_types::{DockAppItem, DockConfig};

use super::icons as dock_icons;
use super::web::{self, Link, Links};

/// A launch blocks further launches of the same app until a window shows up or this passes.
pub const LAUNCH_HOLD: Duration = Duration::from_secs(8);
/// Wheel / click cycling keeps its frozen window order for this long after the last step.
pub const CYCLE_TTL: Duration = Duration::from_secs(2);

/// Capture stacks shown before the Trash tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StackKind {
    Downloads,
    Screenshots,
}

impl StackKind {

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Screenshots => "Screenshots",
            Self::Downloads => "Downloads",
        }
    }

    /// The stack a folder-watch drop belongs to.
    pub fn from_drop(kind: DropKind) -> Option<Self> {
        match kind {
            DropKind::Screenshot => Some(Self::Screenshots),
            DropKind::Download => Some(Self::Downloads),
        }
    }

    pub fn empty_text(self) -> &'static str {
        match self {
            Self::Screenshots => "No screenshots yet",
            Self::Downloads => "No downloads yet",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::Screenshots => "\u{E722}",
            Self::Downloads => "\u{E896}",
        }
    }
}

/// Identity of a Dock tile. `App` carries the 64-bit FNV-1a hash of [`DockGroup::identity`]
/// (a `Copy` key, as `Motion` / `SlotSprings` require).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileKey {
    Apps,
    App(u64),
    Stack(StackKind),
    Trash,
    More,
}

impl TileKey {
    pub fn is_app(self) -> bool {
        matches!(self, Self::App(_))
    }
}

/// FNV-1a 64-bit.
pub fn fnv64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Per-stack state: the newest capture reported by the watcher and the unseen count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DockStack {
    pub latest: Option<String>,
    pub unseen: u32,
}

/// One Dock app tile: every window of one app plus its pin.
#[derive(Debug, Clone, PartialEq)]
pub struct DockGroup {
    pub app_id: String,
    /// Clean app name (index name / FileDescription / exe stem), never a window title.
    pub display_name: String,
    /// Pinned spec as stored in `dock.pin_apps`.
    pub spec: Option<String>,
    /// Running windows, most recently used first.
    pub windows: Vec<DockAppItem>,
    pub pinned: bool,
    /// Web app (lower case) whose tile shows the icon its window carries.
    pub site: Option<std::sync::Arc<str>>,
    /// [`Self::identity`], computed once when the group is built (paint reads it every frame).
    ident: std::sync::Arc<str>,
    /// [`Self::key`], computed once with `ident`.
    tile: TileKey,
}

impl DockGroup {
    pub fn new(app_id: String, display_name: String, spec: Option<String>, windows: Vec<DockAppItem>, pinned: bool) -> Self {
        let ident: std::sync::Arc<str> = match &spec {
            Some(s) => format!("pin:{}", s.trim().to_ascii_lowercase()).into(),
            None => app_id.as_str().into(),
        };
        let tile = TileKey::App(fnv64(&ident));
        Self { app_id, display_name, spec, windows, pinned, site: None, ident, tile }
    }

    /// Icon / name cache identity (stable across launches).
    pub fn identity(&self) -> String {
        self.ident.to_string()
    }

    /// [`Self::identity`] without allocating.
    pub fn ident(&self) -> &str {
        &self.ident
    }

    pub fn key(&self) -> TileKey {
        self.tile
    }

    pub fn is_running(&self) -> bool {
        !self.windows.is_empty()
    }

    pub fn is_active(&self) -> bool {
        self.windows.iter().any(|w| w.is_active)
    }

    /// Label pill text: `Name` or `Name · 3 windows`.
    pub fn label(&self) -> String {
        match self.windows.len() {
            0 | 1 => self.display_name.clone(),
            n => format!("{} \u{B7} {n} windows", self.display_name),
        }
    }

    /// What a launch (or "New window") opens.
    pub fn launch_target(&self) -> Option<String> {
        if let Some(spec) = &self.spec {
            return Some(match spec.trim().strip_prefix("aumid:") {
                Some(a) => format!(r"shell:AppsFolder\{}", a.trim()),
                None => spec.trim().to_string(),
            });
        }
        let w = self.windows.first()?;
        if !w.relaunch.is_empty() {
            return Some(w.relaunch.clone());
        }
        match w.aumid.as_deref().filter(|a| !a.is_empty()) {
            Some(a) if dock_icons::is_packaged(w) => Some(format!(r"shell:AppsFolder\{a}")),
            _ => (!w.exe_path.is_empty()).then(|| w.exe_path.clone()),
        }
    }

    /// An `.exe` the Dock can hand dropped files to (`None` for packaged apps and shortcuts).
    pub fn open_with_exe(&self) -> Option<String> {
        let t = self.launch_target()?;
        (is_absolute(&t) && t.to_ascii_lowercase().ends_with(".exe")).then_some(t)
    }

    /// Stable spec written by "Keep in Dock": `aumid:{AUMID}` for packaged apps, else the exe path.
    /// A web app gives its command line, which [`web::keep`] turns into a shortcut.
    pub fn pin_spec(&self) -> Option<String> {
        if let Some(s) = &self.spec {
            return Some(s.clone());
        }
        let w = self.windows.first()?;
        if !w.relaunch.is_empty() {
            return Some(w.relaunch.clone());
        }
        match w.aumid.as_deref().filter(|a| !a.is_empty()) {
            Some(a) if dock_icons::is_packaged(w) => Some(format!("aumid:{a}")),
            _ => (!w.exe_path.is_empty()).then(|| w.exe_path.clone()),
        }
    }

    /// Terminal to start elevated from "Open as administrator"; `None` for every other app.
    pub fn terminal_target(&self) -> Option<String> {
        use aether_files::launchers::TerminalKind;
        let t = self.launch_target()?;
        let exe = self.windows.first().map_or("", |w| w.exe_path.as_str());
        let packaged = t.to_ascii_lowercase().contains("microsoft.windowsterminal_");
        if packaged || [t.as_str(), exe].iter().any(|n| TerminalKind::from_name(n) == TerminalKind::WindowsTerminal) {
            return Some("wt.exe".into());
        }
        (TerminalKind::from_name(&t) != TerminalKind::Other).then_some(t)
    }

    /// Program or shortcut that can start elevated (`None` for packaged apps and links).
    pub fn admin_target(&self) -> Option<String> {
        let t = self.launch_target()?;
        let l = t.to_ascii_lowercase();
        (is_absolute(&t) && (l.ends_with(".exe") || l.ends_with(".lnk"))).then_some(t)
    }

    /// Absolute path for "Show in {file manager}".
    pub fn reveal_path(&self) -> Option<String> {
        // The browser behind a web app is not the app: show its shortcut, if it has one.
        let hosted = self.windows.first().is_some_and(|w| !w.relaunch.is_empty());
        let p = match (&self.spec, self.windows.first()) {
            (Some(s), Some(_)) if hosted => s.clone(),
            (None, Some(w)) if hosted => w.relaunch.clone(),
            (_, Some(w)) => w.exe_path.clone(),
            (s, None) => s.clone().unwrap_or_default(),
        };
        let p = p.trim();
        (is_absolute(p) && !p.starts_with("aumid:")).then(|| p.to_string())
    }
}

fn is_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Grouping key of a running window: `app_id` ‖ AUMID (packaged) ‖ exe path ‖ AUMID ‖ HWND.
pub fn running_app_id(item: &DockAppItem) -> String {
    if !item.app_id.trim().is_empty() {
        return item.app_id.trim().to_ascii_lowercase();
    }
    let exe = item.exe_path.trim();
    let aumid = item.aumid.as_deref().map(str::trim).filter(|a| !a.is_empty());
    match aumid {
        Some(a) if dock_icons::is_packaged(item) => a.to_ascii_lowercase(),
        _ if !exe.is_empty() => exe.to_ascii_lowercase(),
        Some(a) => a.to_ascii_lowercase(),
        None => format!("hwnd:{:x}", item.hwnd),
    }
}

/// Whether pinned `spec` (`aumid:…`, bare AUMID, URI alias, path or bare exe name) names `item`'s app.
pub fn pin_matches(spec: &str, item: &DockAppItem) -> bool {
    let s = spec.trim();
    if s.is_empty() {
        return false;
    }
    let sl = s.to_ascii_lowercase();
    let exe = item.exe_path.trim();
    let exe_base = dock_icons::basename_lower(exe);
    let item_aumid = item.aumid.as_deref().map(|a| a.trim().to_ascii_lowercase());

    // Canonical Windows shell / alias pins that spawn a different host executable.
    if sl.starts_with("ms-settings:") {
        return exe_base == "systemsettings.exe"
            || item_aumid.as_deref().is_some_and(|a| a.contains("immersivecontrolpanel"));
    }
    if sl == "wt.exe" || sl == "wt" {
        return exe_base == "windowsterminal.exe"
            || exe_base == "wt.exe"
            || item_aumid.as_deref().is_some_and(|a| a.starts_with("microsoft.windowsterminal_"));
    }

    let aumid = s
        .strip_prefix("aumid:")
        .map(str::trim)
        .or_else(|| (s.contains('!') && !s.contains(['\\', '/', ':'])).then_some(s));
    if let Some(a) = aumid {
        return item.aumid.as_deref().is_some_and(|x| x.trim().eq_ignore_ascii_case(a));
    }
    // A web app is not its browser.
    if web::site_of(item).is_some() {
        return false;
    }
    // Absolute pins distinguish browsers and game launchers that share a filename. A helper
    // process names its app (see `web::identify`).
    if is_absolute(s) { return exe.eq_ignore_ascii_case(s) || item.relaunch.eq_ignore_ascii_case(s); }
    !exe.is_empty() && exe_base == dock_icons::basename_lower(s)
}

/// Clean default name for a group (never a window title).
fn default_name(spec: Option<&str>, windows: &[DockAppItem], link: Option<&Link>) -> String {
    // A web app pin is called what its shortcut is called, open or not.
    if let (Some(s), Some(Link::Web { .. })) = (spec, link) {
        if let Some(n) = std::path::Path::new(s.trim()).file_stem() {
            return n.to_string_lossy().into_owned();
        }
    }
    if let Some(n) = windows.iter().map(|w| w.display_name.trim()).find(|n| !n.is_empty()) {
        return n.to_string();
    }
    if let Some(s) = spec {
        let sl = s.trim().to_ascii_lowercase();
        if sl.starts_with("ms-settings:") {
            return "Settings".into();
        }
        if sl == "wt.exe" || sl == "wt" {
            return "Terminal".into();
        }
        if sl == "explorer.exe" {
            return "File Explorer".into();
        }
    }
    let src = windows
        .first()
        .map(|w| if w.exe_path.trim().is_empty() { w.aumid.clone().unwrap_or_default() } else { w.exe_path.clone() })
        .or_else(|| spec.map(|s| s.trim().trim_start_matches("aumid:").to_string()))
        .unwrap_or_default();
    let name = dock_icons::clean_stem_name(&src);
    if name.trim().is_empty() {
        "App".into()
    } else {
        name
    }
}

/// Builds app groups: pinned specs in order (absorbing every window of their app), then unpinned
/// running apps in first-seen order, one group per `app_id`. Window order is preserved (callers
/// pass windows most-recent first).
#[cfg(test)]
pub fn build_groups(pinned: &[String], running: Vec<DockAppItem>) -> Vec<DockGroup> {
    build_groups_ordered(pinned, running, &[])
}

/// Like [`build_groups`], but keeps unpinned running apps in their stable `open_order` (launch /
/// first-seen order) so switching windows never shuffles Dock tiles horizontally. Inside each
/// group, `windows` keeps the caller's MRU order.
#[cfg(test)]
pub fn build_groups_ordered(pinned: &[String], running: Vec<DockAppItem>, open_order: &[String]) -> Vec<DockGroup> {
    group_windows(pinned, running, open_order, &Default::default(), &Links::new())
}

pub fn configured_groups(dock: &DockConfig, running: Vec<DockAppItem>, order: &[String]) -> Vec<DockGroup> {
    group_windows(&dock.pin_apps, running, order, &dock.window_exes, &web::links())
}

fn group_windows(pinned: &[String], running: Vec<DockAppItem>, open_order: &[String],
                 aliases: &std::collections::BTreeMap<String, String>, links: &Links) -> Vec<DockGroup> {
    let ids: Vec<String> = running.iter().map(running_app_id).collect();
    let mut used = vec![false; running.len()];
    let mut groups: Vec<DockGroup> = Vec::new();
    for spec in pinned {
        let spec_t = spec.trim();
        if spec_t.is_empty() || groups.iter().any(|g| g.spec.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case(spec_t))) {
            continue;
        }
        let link = links.get(&spec_t.to_ascii_lowercase());
        // A configured program wins, except for a web app: its program is the whole browser.
        let matches = |item: &DockAppItem| match (link, aliases.get(spec_t)) {
            (Some(l @ Link::Web { .. }), _) | (Some(l), None) => l.matches(item),
            (_, host) => pin_matches(host.map_or(spec_t, String::as_str), item),
        };
        let first = (0..running.len()).find(|&i| !used[i] && matches(&running[i]));
        let mut windows = Vec::new();
        let app_id = match first {
            Some(i) => {
                let id = ids[i].clone();
                for j in 0..running.len() {
                    if !used[j] && (ids[j] == id || matches(&running[j])) {
                        used[j] = true;
                        windows.push(running[j].clone());
                    }
                }
                id
            }
            None => spec_t.to_ascii_lowercase(),
        };
        let display_name = default_name(Some(spec_t), &windows, link);
        let mut group = DockGroup::new(app_id, display_name, Some(spec.clone()), windows, true);
        if let Some(Link::Web { id, own_icon: false, .. }) = link {
            group.site = Some(id.to_ascii_lowercase().into());
        }
        groups.push(group);
    }
    let mut unpinned: Vec<DockGroup> = Vec::new();
    for (i, item) in running.into_iter().enumerate() {
        if used[i] {
            continue;
        }
        if let Some(g) = unpinned.iter_mut().find(|g| g.app_id == ids[i]) {
            g.windows.push(item);
        } else {
            let display_name = default_name(None, std::slice::from_ref(&item), None);
            let site = web::site_of(&item).filter(|_| item.icon_path.is_empty()).map(|s| s.to_ascii_lowercase().into());
            let mut group = DockGroup::new(ids[i].clone(), display_name, None, vec![item], false);
            group.site = site;
            unpinned.push(group);
        }
    }
    if !open_order.is_empty() {
        // Stable sort: known open apps keep their launch order; brand-new apps append at the end.
        unpinned.sort_by_key(|g| open_order.iter().position(|id| id == &g.app_id).unwrap_or(usize::MAX));
    }
    groups.extend(unpinned);
    groups
}

/// Dock section of a tile; separators sit between non-empty neighbouring sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    /// Open apps, pinned or not.
    Running,
    /// Pinned apps that are not open.
    Pinned,
    /// Stacks and Trash.
    Utility,
}

/// One Dock tile in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    pub key: TileKey,
    pub section: Section,
    /// Index into the group list for app tiles.
    pub group: Option<usize>,
    /// Kept in the Dock.
    pub pinned: bool,
}

/// Tile order: `[Apps] [open…] │ [pinned, not open…] │ [Downloads] [Screenshots] [Trash]`.
///
/// Open apps keep one order: pinned ones as they are pinned, then the others as they were opened.
/// The Apps tile leads the first group.
///
/// B7: stacks and Trash follow `dock.stacks` / `dock.trash`; the Screenshots stack appears only
/// while its folder holds captures, so a fresh install shows `[Downloads]` (Trash is opt-in).
pub fn build_tiles(groups: &[DockGroup], cfg: &DockConfig, screenshots_nonempty: bool) -> Vec<Tile> {
    let app = |i: usize, g: &DockGroup, section| Tile { key: g.key(), section, group: Some(i), pinned: g.pinned };
    let other = |key, section| Tile { key, section, group: None, pinned: false };
    let mut out: Vec<Tile> = Vec::with_capacity(groups.len() + 4);
    // `groups` lists the pins first, so both parts follow it.
    out.extend(groups.iter().enumerate().filter(|(_, g)| g.is_running() && (g.pinned || !cfg.pinned_only)).map(|(i, g)| app(i, g, Section::Running)));
    out.extend(groups.iter().enumerate().filter(|(_, g)| !g.is_running() && g.pinned).map(|(i, g)| app(i, g, Section::Pinned)));
    out.insert(0, other(TileKey::Apps, out.first().map_or(Section::Pinned, |t| t.section)));
    if cfg.stacks {
        out.push(other(TileKey::Stack(StackKind::Downloads), Section::Utility));
        if screenshots_nonempty {
            out.push(other(TileKey::Stack(StackKind::Screenshots), Section::Utility));
        }
    }
    if cfg.trash {
        out.push(other(TileKey::Trash, Section::Utility));
    }
    out
}

/// Win+1..9 target: the `index`-th (`0`-based) visible app, pins first and in their own order. An
/// app so keeps its number when it opens and moves to the open group. The Apps tile, stacks and
/// Trash are not counted.
pub fn nth_app(tiles: &[Tile], index: usize) -> Option<TileKey> {
    tiles.iter().find(|t| digit_of(tiles, t.key) == u8::try_from(index + 1).ok()).map(|t| t.key)
}

/// Digit (`1..=9`) that opens app tile `key` while Win is held.
pub fn digit_of(tiles: &[Tile], key: TileKey) -> Option<u8> {
    let own = tiles.iter().find(|t| t.key == key && key.is_app())?.group?;
    let before = tiles.iter().filter(|t| t.key.is_app() && t.group.is_some_and(|g| g < own)).count();
    u8::try_from(before + 1).ok().filter(|d| *d <= 9)
}

/// B3: double-click debounce. One launch per app until its window appears (or [`LAUNCH_HOLD`]).
#[derive(Debug, Clone, Default)]
pub struct Launching {
    pub map: HashMap<String, Instant>,
}

impl Launching {
    /// `true`: launch now (and kick one bounce). `false`: a launch is already in flight.
    pub fn begin(&mut self, id: &str, now: Instant) -> bool {
        self.prune(now);
        if self.map.contains_key(id) {
            return false;
        }
        self.map.insert(id.to_string(), now);
        true
    }

    pub fn is_launching(&self, id: &str, now: Instant) -> bool {
        self.map.get(id).is_some_and(|t| now.saturating_duration_since(*t) < LAUNCH_HOLD)
    }

    /// Drops launches whose app now has a window, and expired ones; `true` when anything changed.
    pub fn settle(&mut self, running: impl Fn(&str) -> bool, now: Instant) -> bool {
        let before = self.map.len();
        self.map.retain(|id, t| !running(id) && now.saturating_duration_since(*t) < LAUNCH_HOLD);
        before != self.map.len()
    }

    pub fn prune(&mut self, now: Instant) {
        self.map.retain(|_, t| now.saturating_duration_since(*t) < LAUNCH_HOLD);
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// B2: a frozen window ring for wheel / repeated cycling. Activating a window reorders the MRU
/// list, so without the ring a 3-window app would ping-pong between its two newest windows.
#[derive(Debug, Clone, Default)]
pub struct CycleRing {
    key: Option<TileKey>,
    ring: Vec<isize>,
    pos: usize,
    at: Option<Instant>,
}

impl CycleRing {
    /// Next window of `key` (`mru` = its windows most recent first) in direction `forward`.
    pub fn step(&mut self, key: TileKey, mru: &[isize], forward: bool, now: Instant) -> Option<isize> {
        if mru.is_empty() {
            *self = Self::default();
            return None;
        }
        let warm = self.key == Some(key) && self.at.is_some_and(|t| now.saturating_duration_since(t) < CYCLE_TTL);
        if warm {
            let current = self.ring.get(self.pos).copied();
            self.ring.retain(|h| mru.contains(h));
            for h in mru {
                if !self.ring.contains(h) {
                    self.ring.push(*h);
                }
            }
            self.pos = current.and_then(|c| self.ring.iter().position(|h| *h == c)).unwrap_or(0);
        } else {
            self.key = Some(key);
            self.ring = mru.to_vec();
            self.pos = 0;
        }
        let n = self.ring.len();
        self.pos = if forward { (self.pos + 1) % n } else { (self.pos + n - 1) % n };
        self.at = Some(now);
        self.ring.get(self.pos).copied()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Pin list with `spec` (pinned or not) placed at `index` among the other pins.
pub fn pins_with(pins: &[String], spec: &str, index: usize) -> Vec<String> {
    let mut out: Vec<String> = pins.iter().filter(|p| !p.trim().eq_ignore_ascii_case(spec.trim())).cloned().collect();
    let at = index.min(out.len());
    out.insert(at, spec.to_string());
    out
}

/// Pin list without `spec`.
pub fn pins_without(pins: &[String], spec: &str) -> Vec<String> {
    pins.iter().filter(|p| !p.trim().eq_ignore_ascii_case(spec.trim())).cloned().collect()
}

/// Whether a dropped path can be kept in the Dock as an app.
pub fn is_pinnable_path(path: &str) -> bool {
    let l = path.trim().to_ascii_lowercase();
    is_absolute(&l) && [".exe", ".lnk", ".url", ".appref-ms"].iter().any(|e| l.ends_with(e))
}

#[cfg(test)]
pub(crate) fn win(hwnd: isize, pid: u32, exe: &str, title: &str, aumid: Option<&str>) -> DockAppItem {
    DockAppItem {
        hwnd,
        pid,
        title: title.into(),
        exe_path: exe.into(),
        aumid: aumid.map(Into::into),
        is_active: false,
        is_minimized: false,
        is_cloaked: false,
        ..DockAppItem::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_filename_and_shared_game_launcher_keep_distinct_tiles() {
        let mut dock = DockConfig::default();
        dock.pin_apps = vec![r"C:\A\launcher.exe".into(), r"C:\B\launcher.exe".into(), r"C:\Games\Story.lnk".into()];
        dock.window_exes.insert(dock.pin_apps[2].clone(), r"D:\Games\Story.exe".into());
        let groups = configured_groups(&dock, vec![
            win(1, 1, r"C:\B\launcher.exe", "", None),
            win(2, 2, r"D:\Games\Story.exe", "", None),
        ], &[]);
        assert_eq!(groups.len(), 3);
        assert!(groups[0].windows.is_empty());
        assert_eq!(groups[1].windows[0].hwnd, 1);
        assert_eq!(groups[2].windows[0].hwnd, 2);
        assert_eq!(groups[2].launch_target().unwrap(), dock.pin_apps[2]);
    }

    #[test]
    fn groups_by_app_and_matches_pins_without_titles() {
        let running = vec![
            win(1, 10, r"C:\Program Files\obs-studio\bin\64bit\obs64.exe", "Scene - OBS 30", None),
            win(2, 11, r"C:\Windows\System32\notepad.exe", "notes.txt - Notepad", None),
            win(3, 11, r"C:\Windows\System32\notepad.exe", "todo.txt - Notepad", None),
            win(
                4,
                12,
                r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.0_x64__8wekyb3d8bbwe\WindowsTerminal.exe",
                "pwsh",
                Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
            ),
            win(5, 13, r"C:\Apps\FPilot.exe", "Downloads", None),
        ];
        let pinned = vec![
            "aumid:Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".to_string(),
            "obs64.exe".to_string(),
            r"C:\Tools\localsend_app.exe".to_string(),
            "OBS64.EXE".to_string(),
        ];
        let g = build_groups(&pinned, running);
        let shape: Vec<_> = g.iter().map(|g| (g.pinned, g.windows.len())).collect();
        assert_eq!(shape, vec![(true, 1), (true, 1), (true, 0), (false, 2), (false, 1)], "duplicate pin dropped");
        assert_eq!(g[0].windows[0].hwnd, 4);
        assert_eq!(g[3].app_id, r"c:\windows\system32\notepad.exe");
        for grp in &g {
            for w in &grp.windows {
                assert_ne!(grp.display_name, w.title, "window title used as a name");
            }
        }
        assert_eq!(g[3].label(), format!("{} \u{B7} 2 windows", g[3].display_name));
        assert_eq!(g[2].launch_target().as_deref(), Some(r"C:\Tools\localsend_app.exe"));
        assert_eq!(g[2].open_with_exe().as_deref(), Some(r"C:\Tools\localsend_app.exe"));
        assert_eq!(g[0].launch_target().as_deref(), Some(r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"));
        assert_eq!(g[0].open_with_exe(), None, "packaged apps take no open-with drops");
        let uwp = build_groups(&[], vec![win(9, 20, r"C:\Program Files\WindowsApps\X_1.0_x64__abc\X.exe", "X", Some("X_abc!App"))]);
        assert_eq!(uwp[0].pin_spec().as_deref(), Some("aumid:X_abc!App"));
        assert!(pin_matches("notepad.exe", &win(1, 1, r"C:\x\NOTEPAD.EXE", "", None)));
        assert!(!pin_matches("aumid:A!B", &win(1, 1, r"C:\x\a.exe", "", Some("C!D"))));
    }

    fn cfg(stacks: bool, trash: bool) -> DockConfig {
        DockConfig { stacks, trash, ..DockConfig::default() }
    }

    #[test]
    fn b7_tile_order_honours_stacks_trash_and_empty_screenshots() {
        let groups = build_groups(&["a.exe".into()], vec![win(7, 1, r"C:\b\b.exe", "b", None)]);
        let keys = |t: &[Tile]| t.iter().map(|t| t.key).collect::<Vec<_>>();
        let fresh = build_tiles(&groups, &cfg(true, true), false);
        assert_eq!(
            keys(&fresh),
            vec![TileKey::Apps, groups[1].key(), groups[0].key(), TileKey::Stack(StackKind::Downloads), TileKey::Trash],
            "fresh install: [Downloads] [Trash], no empty Screenshots stack"
        );
        let shots = build_tiles(&groups, &cfg(true, true), true);
        assert_eq!(keys(&shots)[3..], [TileKey::Stack(StackKind::Downloads), TileKey::Stack(StackKind::Screenshots), TileKey::Trash]);
        let none = build_tiles(&groups, &cfg(false, false), true);
        assert_eq!(keys(&none), vec![TileKey::Apps, groups[1].key(), groups[0].key()]);
        let trash_only = build_tiles(&groups, &cfg(false, true), true);
        assert_eq!(*keys(&trash_only).last().unwrap(), TileKey::Trash);
        assert!(!keys(&trash_only).iter().any(|k| matches!(k, TileKey::Stack(_))));
        assert_eq!([0, 1, 2, 3].map(|i| fresh[i].section), [Section::Running, Section::Running, Section::Pinned, Section::Utility]);
        // Nothing open: the Apps tile leads the pinned apps.
        let idle = build_tiles(&build_groups(&["a.exe".into()], vec![]), &cfg(false, false), false);
        assert_eq!([idle[0].section, idle[1].section], [Section::Pinned; 2]);
    }

    #[test]
    fn open_apps_come_first_and_each_app_keeps_its_place_and_number() {
        let pins: Vec<String> = ["a.exe", "b.exe", "c.exe", "d.exe"].map(String::from).to_vec();
        let run = |names: &[&str]| -> Vec<DockAppItem> { names.iter().enumerate().map(|(i, n)| win(i as isize + 1, i as u32 + 1, &format!(r"C:\x\{n}.exe"), n, None)).collect() };
        let look = |names: &[&str]| {
            let groups = build_groups(&pins, run(names));
            let tiles = build_tiles(&groups, &cfg(false, false), false);
            let mut out = String::new();
            for w in tiles.windows(2) {
                if w[0].section != w[1].section {
                    out.push('|');
                }
                let name = groups[w[1].group.unwrap()].launch_target().unwrap();
                out.push_str(name.rsplit('\\').next().unwrap().trim_end_matches(".exe"));
                out.push_str(&digit_of(&tiles, w[1].key).unwrap().to_string());
            }
            out
        };
        assert_eq!(look(&[]), "a1b2c3d4");
        assert_eq!(look(&["c"]), "c3|a1b2d4");
        // Pinned apps in pin order whatever was used last, then the rest.
        assert_eq!(look(&["x", "d", "a"]), "a1d4x5|b2c3");
        assert_eq!(look(&["x", "d", "c", "b", "a"]), "a1b2c3d4x5");
    }

    #[test]
    fn web_apps_get_their_own_tile_and_join_their_pin() {
        let web = r"C:\Web\web.exe";
        let window = |id: isize, aumid: &str| {
            let mut w = win(id, 7, web, "title", Some(aumid));
            web::identify(&mut w);
            w
        };
        let windows = || vec![window(1, "Web"), window(2, "Web.chat.example.com_/app"), window(3, "Web.mail.example.com_/")];
        let g = build_groups(&[web.into()], windows());
        assert_eq!(g.iter().map(|g| g.windows.len()).collect::<Vec<_>>(), [1, 1, 1], "the browser keeps only its own windows");
        assert_eq!((g[1].display_name.as_str(), g[1].site.as_deref()), ("Example Chat", Some("chat.example.com_/app")));
        assert_eq!(g[1].launch_target().unwrap(), r#""C:\Web\web.exe" --app=https://chat.example.com/app"#, "a new window of the app, not of the browser");
        assert_eq!((g[1].reveal_path(), g[1].admin_target(), g[1].open_with_exe()), (None, None, None));
        // Its pin takes the window over, under the name of the shortcut.
        let pin = r"C:\Pins\Team chat.lnk";
        let links = Links::from([(pin.to_ascii_lowercase(), Link::Web { dir: r"c:\web".into(), id: "chat.example.com_/app".into(), own_icon: false })]);
        // Even when the whole browser is set as the pin's program.
        let aliases = [(pin.to_string(), web.to_string())].into();
        for open in [true, false] {
            let g = group_windows(&[pin.into(), web.into()], if open { windows() } else { vec![] }, &[], &aliases, &links);
            assert_eq!((g[0].display_name.as_str(), g[0].site.as_deref()), ("Team chat", Some("chat.example.com_/app")));
            assert_eq!(g[0].windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(), if open { vec![2] } else { vec![] });
            assert_eq!(g[0].launch_target().as_deref(), Some(pin));
            assert_eq!(g.len(), if open { 3 } else { 2 });
        }
    }

    #[test]
    fn pinned_mode_keeps_running_pins_and_utilities_in_keyboard_order() {
        let groups = build_groups(&["a.exe".into()], vec![
            win(7, 1, r"C:\b\b.exe", "b", None), win(8, 2, r"C:\a\a.exe", "a", None),
        ]);
        let pins = build_tiles(&groups, &DockConfig { pinned_only: true, ..cfg(true, true) }, false);
        assert_eq!(pins[1].section, Section::Running);
        assert_eq!(nth_app(&pins, 0), Some(groups[0].key()));
        assert_eq!(nth_app(&pins, 1), None);
        assert_eq!(pins[2].key, TileKey::Stack(StackKind::Downloads));
        assert_eq!(pins[3].key, TileKey::Trash);
    }

    #[test]
    fn win_digit_targets_the_nth_app_tile_only() {
        let groups = build_groups(&["a.exe".into()], vec![win(7, 1, r"C:\b\b.exe", "b", None), win(8, 2, r"C:\c\c.exe", "c", None)]);
        let tiles = build_tiles(&groups, &cfg(true, true), true);
        assert_eq!(nth_app(&tiles, 0), Some(groups[0].key()), "Win+1 = first pinned app, never the Apps tile");
        assert_eq!(nth_app(&tiles, 1), Some(groups[1].key()));
        assert_eq!(nth_app(&tiles, 2), Some(groups[2].key()));
        assert_eq!(nth_app(&tiles, 3), None, "stacks and Trash are not counted");
        assert_eq!(nth_app(&[], 0), None);
    }

    #[test]
    fn group_identity_and_key_are_computed_once_and_stable() {
        let g = build_groups(&["  OBS64.exe ".into()], vec![win(1, 10, r"C:\x\obs64.exe", "Scene", None)]);
        assert_eq!(g[0].ident(), "pin:obs64.exe");
        assert_eq!(g[0].identity(), g[0].ident());
        assert_eq!(g[0].key(), TileKey::App(fnv64("pin:obs64.exe")));
        let mut renamed = g[0].clone();
        renamed.display_name = "OBS Studio".into();
        assert_eq!(renamed.key(), g[0].key(), "a resolved name never changes the tile key");
    }

    #[test]
    fn b3_double_click_launches_once() {
        let t0 = Instant::now();
        let mut l = Launching::default();
        let mut launches = 0;
        let mut kicks = 0;
        for dt in [0, 180, 420] {
            if l.begin("pin:a.exe", t0 + Duration::from_millis(dt)) {
                launches += 1;
                kicks += 1;
            }
        }
        assert_eq!((launches, kicks), (1, 1), "one launch, one bounce kick");
        assert!(l.is_launching("pin:a.exe", t0 + Duration::from_secs(1)));
        // The window appears: launching ends, the next click is a normal activation.
        assert!(l.settle(|id| id == "pin:a.exe", t0 + Duration::from_secs(1)));
        assert!(l.is_empty());
        // A launch that never shows a window expires.
        assert!(l.begin("pin:b.exe", t0));
        assert!(!l.begin("pin:b.exe", t0 + Duration::from_secs(3)));
        assert!(l.begin("pin:b.exe", t0 + LAUNCH_HOLD));
    }

    #[test]
    fn b2_three_window_cycle_is_stable() {
        let t0 = Instant::now();
        let key = TileKey::App(fnv64("x"));
        let mut ring = CycleRing::default();
        let ms = |n| t0 + Duration::from_millis(n);
        // MRU [A, B, C]; activating a window moves it to the front of the MRU list.
        let mut mru = vec![1isize, 2, 3];
        let mut seen = Vec::new();
        for i in 0..4u64 {
            let next = ring.step(key, &mru, true, ms(300 * i)).unwrap();
            seen.push(next);
            mru.retain(|h| *h != next);
            mru.insert(0, next);
        }
        assert_eq!(seen, vec![2, 3, 1, 2], "visits every window in a stable ring, never ping-pongs");
        // Backwards from a cold start goes to the oldest window.
        let mut back = CycleRing::default();
        assert_eq!(back.step(key, &[1, 2, 3], false, t0), Some(3));
        assert_eq!(back.step(key, &[3, 1, 2], false, ms(100)), Some(2));
        // After 2 s idle the ring is rebuilt from the current MRU order.
        assert_eq!(back.step(key, &[2, 3, 1], true, ms(100) + CYCLE_TTL), Some(3));
        // A closed window drops out; another app's key starts a new ring.
        let mut r = CycleRing::default();
        assert_eq!(r.step(key, &[1, 2, 3], true, t0), Some(2));
        assert_eq!(r.step(key, &[2, 1], true, ms(50)), Some(1));
        assert_eq!(r.step(TileKey::App(9), &[5, 6], true, ms(60)), Some(6));
        assert_eq!(r.step(key, &[], true, ms(70)), None);
    }

    #[test]
    fn b6_keys_follow_identity_not_position() {
        let a = build_groups(&["a.exe".into(), "b.exe".into()], vec![]);
        let b = build_groups(&["z.exe".into(), "a.exe".into(), "b.exe".into()], vec![]);
        assert_eq!(a[0].key(), b[1].key());
        assert_eq!(a[1].key(), b[2].key());
        assert_ne!(b[0].key(), a[0].key());
        // Pinning a running app keeps its identity stable once pinned.
        assert_eq!(build_groups(&["a.exe".into()], vec![win(1, 1, r"C:\x\a.exe", "", None)])[0].key(), a[0].key());
    }

    #[test]
    fn canonical_pins_and_stable_open_order() {
        let wt_win = win(
            1,
            10,
            r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.21_x64__8wekyb3d8bbwe\WindowsTerminal.exe",
            "PowerShell",
            Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
        );
        let settings_win = win(
            2,
            11,
            r"C:\Windows\ImmersiveControlPanel\SystemSettings.exe",
            "Settings",
            Some("windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel"),
        );
        assert!(pin_matches("wt.exe", &wt_win));
        assert!(pin_matches("ms-settings:", &settings_win));

        let g = build_groups(&["wt.exe".into(), "ms-settings:".into()], vec![wt_win, settings_win]);
        assert_eq!(g.len(), 2, "canonical default pins absorb running windows without duplicating");
        assert!(g[0].is_running() && g[1].is_running());

        // Stable open-app ordering keeps unpinned apps from shuffling when MRU order changes.
        let a = win(10, 100, r"C:\Apps\alpha.exe", "Alpha", None);
        let b = win(20, 200, r"C:\Apps\beta.exe", "Beta", None);
        let c = win(30, 300, r"C:\Apps\gamma.exe", "Gamma", None);
        let open_order = vec![r"c:\apps\alpha.exe".to_string(), r"c:\apps\beta.exe".to_string()];
        // Suppose Beta became most recently used (first in `running`), and Gamma just launched.
        let ordered = build_groups_ordered(&[], vec![b, c, a], &open_order);
        let ids: Vec<&str> = ordered.iter().map(|g| g.app_id.as_str()).collect();
        assert_eq!(ids, vec![r"c:\apps\alpha.exe", r"c:\apps\beta.exe", r"c:\apps\gamma.exe"]);
    }

    #[test]
    fn pin_list_edits() {
        let pins: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(pins_with(&pins, "c", 0), ["c", "a", "b"]);
        assert_eq!(pins_with(&pins, "A", 2), ["b", "c", "A"]);
        assert_eq!(pins_with(&pins, "d", 9), ["a", "b", "c", "d"]);
        assert_eq!(pins_without(&pins, "B"), ["a", "c"]);
        assert!(is_pinnable_path(r"C:\x\App.LNK") && is_pinnable_path(r"C:\x\a.url"));
        assert!(!is_pinnable_path(r"C:\x\notes.txt") && !is_pinnable_path("a.exe"));
    }
}
