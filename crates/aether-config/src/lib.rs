//! Atomic, comment-preserving configuration persistence (`config.v3.toml`) with one-way legacy
//! import from `config.toml`, write debounce, mtime conflict checks, and cross-process locking.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use aether_types::{
    AppRef, BarDisplayMode, BarLayoutConfig, BarModuleConfig, BarModuleId, BarZone, Config, MonitorTarget, OsSurfaceState,
    PresetId, PresetPlan, TaskbarMode, BAR_LAYOUT_VERSION,
};
use toml_edit::{DocumentMut, Item, Table, Value};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, ReplaceFileW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    REPLACEFILE_IGNORE_MERGE_ERRORS, REPLACEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

/// Schema version written by this build (`Config::config_version`).
pub const CONFIG_VERSION: u32 = aether_types::CONFIG_VERSION;
const _: () = assert!(CONFIG_VERSION == 7 && BAR_LAYOUT_VERSION == 6);

const DEBOUNCE: Duration = Duration::from_millis(400);
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn app_dir() -> PathBuf {
    Config::app_dir()
}

pub fn v3_path() -> PathBuf {
    app_dir().join("config.v3.toml")
}

pub fn legacy_path() -> PathBuf {
    app_dir().join("config.toml")
}

pub fn bak_path() -> PathBuf {
    app_dir().join("config.v3.toml.bak")
}

/// One-shot copy of a pre-v5 `config.v3.toml`, taken before the first v5.1 write.
pub fn pre_v5_path() -> PathBuf {
    backup_path_for(&v3_path(), PRE_V5)
}

/// One-shot copy of a v5.0 `config.v3.toml`, taken before the first v5.1 write.
pub fn pre_v51_path() -> PathBuf {
    backup_path_for(&v3_path(), PRE_V51)
}

/// One-shot copy of a v5.1 `config.v3.toml`, taken before the first v6.0 write.
pub fn pre_v6_path() -> PathBuf {
    backup_path_for(&v3_path(), PRE_V6)
}

const PRE_V5: &str = ".pre-v5";
const PRE_V51: &str = ".pre-v5.1";
const PRE_V6: &str = ".pre-v6";

/// Which one-shot backup a file migrated from `src` gets: `.pre-v5` for pre-v5 files, `.pre-v5.1`
/// for v5.0 files, `.pre-v6` for v5.1 files, none for current ones.
pub fn pre_migration_backup(src: u32) -> Option<&'static str> {
    match src {
        s if s < 5 => Some(PRE_V5),
        5 => Some(PRE_V51),
        6 => Some(PRE_V6),
        _ => None,
    }
}

fn backup_path_for(v3: &Path, suffix: &str) -> PathBuf {
    let name = v3.file_name().and_then(|n| n.to_str()).unwrap_or("config.v3.toml");
    v3.with_file_name(format!("{name}{suffix}"))
}

/// Crash-safe marker of a desktop preset being applied (see [`write_pending`]).
pub fn pending_path() -> PathBuf {
    app_dir().join("preset_pending.toml")
}

/// Quick Action usage scores (`aether-shell` `quick_action.rs`). Never stored in `config.v3.toml`.
pub fn usage_path() -> PathBuf {
    app_dir().join("usage.json")
}

/// Best path to show/open for editing in external editors.
pub fn active_config_path() -> PathBuf {
    let v3 = v3_path();
    if v3.exists() {
        v3
    } else if legacy_path().exists() {
        legacy_path()
    } else {
        v3
    }
}

#[derive(Debug, Clone)]
pub struct LoadReport {
    pub config: Config,
    pub source_path: Option<PathBuf>,
    pub imported_from_legacy: bool,
    pub unparseable_file: Option<PathBuf>,
    pub raw_text: Option<String>,
    pub mtime: Option<SystemTime>,
    /// `config_version` of a file older than [`CONFIG_VERSION`] that was migrated in memory
    /// (`0` = pre-v5, `5` = v5.0, `6` = v5.1); `None` for current files and defaults.
    pub migrated_from: Option<u32>,
}

/// Reads configuration without writing or modifying any file on disk.
/// Never overwrites an unparseable config file.
pub fn load_readonly() -> LoadReport {
    load_readonly_from(&v3_path(), &legacy_path())
}

pub fn load_readonly_from(v3: &Path, legacy: &Path) -> LoadReport {
    let exists_or_inaccessible = |p: &Path| match fs::metadata(p) {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    };
    if exists_or_inaccessible(v3) {
        return read_one(v3, false);
    }
    if exists_or_inaccessible(legacy) {
        return read_one(legacy, true);
    }
    LoadReport {
        config: Config::default(),
        source_path: None,
        imported_from_legacy: false,
        unparseable_file: None,
        raw_text: None,
        mtime: None,
        migrated_from: None,
    }
}

fn read_one(path: &Path, is_legacy: bool) -> LoadReport {
    let mtime = file_mtime(path);
    let unparseable = || LoadReport {
        config: Config::default(),
        source_path: Some(path.to_path_buf()),
        imported_from_legacy: false,
        unparseable_file: Some(path.to_path_buf()),
        raw_text: None,
        mtime,
        migrated_from: None,
    };
    let Ok(raw) = fs::read_to_string(path) else { return unparseable() };
    let Ok(mut cfg) = toml::from_str::<Config>(&raw) else { return unparseable() };
    let doc = raw.parse::<DocumentMut>().ok();
    migrate_defaults(&mut cfg, doc.as_ref());
    let migrated_from = migrate(&mut cfg, doc.as_ref());
    clamp_config(&mut cfg);
    LoadReport {
        config: cfg,
        source_path: Some(path.to_path_buf()),
        imported_from_legacy: is_legacy,
        unparseable_file: None,
        raw_text: Some(raw),
        mtime,
        migrated_from,
    }
}

/// Runs every schema step a parsed file needs, in memory. Returns the source `config_version` when
/// the file was older than [`CONFIG_VERSION`].
///
/// T1: the v4 -> v5 step is gated on the literal `5`, never on [`CONFIG_VERSION`], so a v5.0 file
/// never re-seeds pins or takes the v4 bar path. The v5.1 bar step stays gated on `< 6`. Schema
/// 6 -> 7 (v6.0) is additive (`[shell]`, `[wm]`, `[apps]` default off) and has no step function.
pub fn migrate(cfg: &mut Config, doc: Option<&DocumentMut>) -> Option<u32> {
    let src = cfg.config_version;
    if src < 5 {
        migrate_v4_to_v5(cfg, doc);
    }
    if cfg.bar_layout.version < 6 {
        migrate_bar_v51(&mut cfg.bar_layout);
    }
    cfg.config_version = CONFIG_VERSION;
    (src < CONFIG_VERSION).then_some(src)
}

/// Moves old defaults to the current ones, once: `[appearance] corner_smoothing` marks a file that was
/// already written with them. Only untouched default pairs move, so custom values always survive.
fn migrate_defaults(cfg: &mut Config, doc: Option<&DocumentMut>) {
    let Some(doc) = doc else { return };
    let appearance = doc.get("appearance").and_then(Item::as_table_like);
    if appearance.is_some_and(|a| a.contains_key("corner_smoothing")) {
        return;
    }
    if (cfg.appearance.corner_radius, cfg.appearance.pill_radius) == (8.0, 6.0) {
        (cfg.appearance.corner_radius, cfg.appearance.pill_radius) = (12.0, 8.0);
    }
    if (cfg.dock.icon_size, cfg.dock.show_labels) == (36.0, true) {
        (cfg.dock.icon_size, cfg.dock.show_labels) = (48.0, false);
    }
}

/// Upgrades a pre-v5 config to the frozen v5.0 shape in memory. Pure: no I/O, never enables an OS
/// replacement flag. Every version check inside uses the literal `5` (T1); [`migrate_bar_v51`]
/// takes the result to v5.1.
///
/// - An untouched v4 bar (same module set, any list order) becomes
///   [`BarLayoutConfig::v5_0_default`]; a customized one keeps every module and gains `AppTitle`
///   (after the launcher) and `StatusCluster` (before the clock).
/// - `[app_menu] pinned` is seeded from `pinned_apps` unless the file sets it explicitly.
pub fn migrate_v4_to_v5(cfg: &mut Config, doc: Option<&DocumentMut>) {
    if cfg.bar_layout.version < 5u8 {
        if same_modules(&cfg.bar_layout.modules, &BarLayoutConfig::v4_default().modules) {
            cfg.bar_layout = BarLayoutConfig { quick_action: cfg.bar_layout.quick_action.clone(), ..BarLayoutConfig::v5_0_default() };
        } else {
            insert_v5_modules(&mut cfg.bar_layout);
            cfg.bar_layout.version = 5u8;
        }
    }
    let explicit_pins = doc
        .and_then(|d| d.get("app_menu"))
        .and_then(Item::as_table_like)
        .is_some_and(|t| t.contains_key("pinned"));
    if cfg.app_menu.pinned.is_empty() && !explicit_pins {
        for s in cfg.pinned_apps.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let app = AppRef::from_legacy(s);
            if !cfg.app_menu.pinned.contains(&app) {
                cfg.app_menu.pinned.push(app);
            }
        }
    }
    cfg.config_version = cfg.config_version.max(5u32);
}

/// Whether two module lists hold the same modules (every field), ignoring list order.
fn same_modules(a: &[BarModuleConfig], b: &[BarModuleConfig]) -> bool {
    fn sorted(v: &[BarModuleConfig]) -> Vec<&BarModuleConfig> {
        let mut out: Vec<_> = v.iter().collect();
        out.sort_by(|x, y| {
            let key = |m: &BarModuleConfig| (format!("{:?}", m.id), m.zone as u8, m.order);
            key(x).cmp(&key(y))
        });
        out
    }
    a.len() == b.len() && sorted(a) == sorted(b)
}

/// Shape of a pre-v5.1 bar, judged by module sets (never list order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarShape {
    /// Same set as the v4, v5.0 or v5.1 default: replaced by [`BarLayoutConfig::v51_default`].
    Pristine,
    /// Center holds only Schedule / Focus / Island and the clock is on the right or missing
    /// (v4, v5.0 custom from `insert_v5_modules`).
    V4Center,
    /// Center holds only a visible Clock, the Island and a hidden Schedule (v5.0 with left/right edits).
    V50Center,
    /// Anything else: the center is the user's and stays untouched.
    CustomCenter,
}

/// The retired Schedule pill, which old configs still list (it loads as an unknown module id).
fn is_schedule(id: &BarModuleId) -> bool {
    matches!(id, BarModuleId::Unknown(k) if k == "schedule")
}

/// Classifies `layout` for [`migrate_bar_v51`]. Pure.
pub fn classify_bar(layout: &BarLayoutConfig) -> BarShape {
    use BarModuleId::{Clock, Focus, Island};
    let pristine = [BarLayoutConfig::v4_default(), BarLayoutConfig::v5_0_default(), BarLayoutConfig::v51_default()];
    if pristine.iter().any(|p| same_modules(&layout.modules, &p.modules)) {
        return BarShape::Pristine;
    }
    let center: Vec<&BarModuleConfig> = layout.modules.iter().filter(|m| m.zone == BarZone::Center).collect();
    // The v4 clock lives on the right; a clock the user moved elsewhere marks a custom layout.
    let clock_right_or_missing = layout.modules.iter().filter(|m| m.id == Clock).all(|m| m.zone == BarZone::Right);
    if clock_right_or_missing && center.iter().all(|m| matches!(m.id, Focus | Island) || is_schedule(&m.id)) {
        return BarShape::V4Center;
    }
    let clock_visible = center.iter().any(|m| m.id == Clock && m.visible);
    let v50 = center.iter().all(|m| match m.id {
        Clock | Island => true,
        ref id if is_schedule(id) => !m.visible,
        _ => false,
    });
    if clock_visible && v50 {
        BarShape::V50Center
    } else {
        BarShape::CustomCenter
    }
}

/// Upgrades a v5.0 (or freshly v4-migrated) bar to v5.1 in memory. Pure and idempotent.
///
/// Only the center changes: the clock moves to the middle with the Quick Action pill, Schedule and
/// Focus are hidden there, and the island anchor follows. Left and Right ids, zones, orders,
/// visibility, labels and icons are never edited; `TrayPeek` and `QuickAction` are only appended.
/// A custom center is left alone and only gains a hidden `QuickAction`.
pub fn migrate_bar_v51(layout: &mut BarLayoutConfig) {
    use BarModuleId::{Clock, Focus, Island, QuickAction, StatusCluster, TrayPeek};
    if layout.version >= 6 {
        return;
    }
    let shape = classify_bar(layout);
    let module = |id, zone, order, visible, display_mode, priority| BarModuleConfig {
        id,
        zone,
        order,
        visible,
        display_mode,
        icon: None,
        label: None,
        priority,
    };
    let has = |l: &BarLayoutConfig, id: &BarModuleId| l.modules.iter().any(|m| m.id == *id);
    let insert_tray_peek = |l: &mut BarLayoutConfig| {
        if has(l, &TrayPeek) {
            return;
        }
        let sc = l.modules.iter().position(|m| m.id == StatusCluster && m.zone == BarZone::Right);
        let (at, order) = match sc {
            Some(i) => (i, l.modules[i].order),
            None => {
                let last = l.modules.iter().filter(|m| m.zone == BarZone::Right).map(|m| m.order).max();
                (l.modules.len(), last.map_or(10, |o| o.saturating_add(10)))
            }
        };
        l.modules.insert(at, module(TrayPeek, BarZone::Right, order, true, BarDisplayMode::IconOnly, 60));
    };
    match shape {
        BarShape::Pristine => {
            *layout = BarLayoutConfig { quick_action: layout.quick_action.clone(), ..BarLayoutConfig::v51_default() };
            return;
        }
        BarShape::V4Center => {
            match layout.modules.iter_mut().find(|m| m.id == Clock) {
                Some(clock) => (clock.zone, clock.order) = (BarZone::Center, 20),
                None => layout.modules.push(module(Clock, BarZone::Center, 20, true, BarDisplayMode::TextOnly, 0)),
            }
            for m in layout.modules.iter_mut().filter(|m| m.zone == BarZone::Center) {
                match m.id {
                    Focus => (m.visible, m.order) = (false, 100),
                    ref id if is_schedule(id) => (m.visible, m.order) = (false, 110),
                    Island => m.order = 40,
                    _ => {}
                }
            }
            if !has(layout, &Island) {
                layout.modules.push(module(Island, BarZone::Center, 40, true, BarDisplayMode::TextOnly, 1));
            }
            if !has(layout, &QuickAction) {
                layout.modules.push(module(QuickAction, BarZone::Center, 30, true, BarDisplayMode::IconOnly, 3));
            }
            insert_tray_peek(layout);
        }
        BarShape::V50Center => {
            for m in layout.modules.iter_mut().filter(|m| m.zone == BarZone::Center) {
                match m.id {
                    Clock => m.order = 20,
                    Island => m.order = 40,
                    _ => {}
                }
            }
            if !has(layout, &QuickAction) {
                layout.modules.push(module(QuickAction, BarZone::Center, 30, true, BarDisplayMode::IconOnly, 3));
            }
        }
        BarShape::CustomCenter => {
            if !has(layout, &QuickAction) {
                let max = layout.modules.iter().filter(|m| m.zone == BarZone::Center).map(|m| m.order).max();
                let order = max.map_or(10, |o| o.saturating_add(10));
                layout.modules.push(module(QuickAction, BarZone::Center, order, false, BarDisplayMode::IconOnly, 3));
            }
            insert_tray_peek(layout);
        }
    }
    layout.version = 6;
}

/// Adds the v5 modules a custom layout lacks without moving or dropping anything already there.
/// Ties in `order` sort by list position, so inserting next to an anchor with its order places the
/// new module right beside it.
fn insert_v5_modules(layout: &mut BarLayoutConfig) {
    let module = |id, zone, order, display_mode, priority| BarModuleConfig {
        id,
        zone,
        order,
        visible: true,
        display_mode,
        icon: None,
        label: None,
        priority,
    };
    let has = |l: &BarLayoutConfig, id: &BarModuleId| l.modules.iter().any(|m| m.id == *id);
    if !has(layout, &BarModuleId::AppTitle) {
        let anchor = layout.modules.iter().position(|m| m.id == BarModuleId::Launcher && m.zone == BarZone::Left);
        let (at, order) = match anchor {
            Some(i) => (i + 1, layout.modules[i].order),
            None => {
                let first = layout.modules.iter().filter(|m| m.zone == BarZone::Left).map(|m| m.order).min();
                (0, first.unwrap_or(0))
            }
        };
        layout.modules.insert(at, module(BarModuleId::AppTitle, BarZone::Left, order, BarDisplayMode::TextOnly, 30));
    }
    if !has(layout, &BarModuleId::StatusCluster) {
        let clock = layout.modules.iter().position(|m| m.id == BarModuleId::Clock && m.zone == BarZone::Right);
        let (at, order) = match clock {
            Some(i) => (i, layout.modules[i].order),
            None => {
                let last = layout.modules.iter().filter(|m| m.zone == BarZone::Right).map(|m| m.order).max();
                (layout.modules.len(), last.map_or(0, |o| o.saturating_add(10)))
            }
        };
        layout.modules.insert(at, module(BarModuleId::StatusCluster, BarZone::Right, order, BarDisplayMode::IconOnly, 2));
    }
}

/// What applying `id` to `cfg` would change. Presets never touch `clipboard_disk_cache`: that is a
/// privacy choice, not desktop shape.
///
/// Leaving a Full Shell (`monitor = "all"`) state through Companion or Gamer puts the bar back on
/// `desktop.restore_monitor` (or Primary); [`OsSurfaceState::apply_to`] keeps that memory (T4).
pub fn preset_plan(id: PresetId, cfg: &Config) -> PresetPlan {
    let before = OsSurfaceState::from_config(cfg);
    let single_monitor = match before.bar_monitor {
        MonitorTarget::All => cfg.desktop.restore_monitor.clone().filter(|m| *m != MonitorTarget::All).unwrap_or_default(),
        ref m => m.clone(),
    };
    let after = match id {
        // Every OS replacement off; the clipboard privacy choice is not a replacement.
        PresetId::Companion => OsSurfaceState {
            clipboard_disk_cache: before.clipboard_disk_cache,
            bar_monitor: single_monitor,
            ..OsSurfaceState::default()
        },
        // Deprecated v5.0 preset, unchanged: AetherShell replaces the taskbar, Start and Search.
        PresetId::CleanDesktop => OsSurfaceState {
            taskbar_mode: TaskbarMode::Replace,
            dock_enabled: true,
            replace_win_key: true,
            replace_win_s: true,
            ..before.clone()
        },
        // Gamer only rearranges bar modules (Settings UI); it never touches the OS taskbar or hooks.
        PresetId::Gamer => OsSurfaceState { bar_monitor: single_monitor, ..before.clone() },
        // Hide Windows: taskbar, Start, Search, chords, OSD and desktop icons, one bar per monitor.
        // v6.0: plus the hard lock, frozen Start/Search/Widgets hosts and Win+I; v6.0-M2: Win+E and
        // AetherShell's own folder / image opens go to Aether Files and Aether Photos. The window
        // styler (`wm_*`) is cosmetic and separately opt-in.
        PresetId::FullShell => OsSurfaceState {
            taskbar_mode: TaskbarMode::Replace,
            dock_enabled: true,
            replace_win_key: true,
            replace_win_s: true,
            shell_chords: true,
            replace_osd: true,
            hide_desktop_icons: true,
            bar_monitor: MonitorTarget::All,
            hard_lock: true,
            freeze_start: true,
            freeze_search: true,
            freeze_widgets: true,
            settings_win_i: true,
            ..before.clone()
        },
    };
    let changes = before.diff(&after);
    PresetPlan { preset: id, before, after, changes, ..PresetPlan::default() }
}

/// Atomically records `plan` as in flight; remove with [`clear_pending`] once applied.
pub fn write_pending(plan: &PresetPlan) -> Result<(), String> {
    write_pending_at(&pending_path(), plan)
}

/// The preset that was being applied when the shell last stopped, if any. A record that does not
/// parse is moved to `preset_pending.bad.toml`, so the next preset never writes over it.
pub fn read_pending() -> Option<PresetPlan> {
    take_pending_at(&pending_path())
}

fn take_pending_at(path: &Path) -> Option<PresetPlan> {
    let plan = read_pending_at(path);
    if plan.is_none() && path.exists() {
        let _ = move_file_atomic(path, &path.with_extension("bad.toml"));
    }
    plan
}

pub fn clear_pending() -> Result<(), String> {
    clear_pending_at(&pending_path())
}

pub fn write_pending_at(path: &Path, plan: &PresetPlan) -> Result<(), String> {
    let text = toml::to_string(plan).map_err(|e| format!("serialize preset plan: {e}"))?;
    toml::from_str::<PresetPlan>(&text).map_err(|e| format!("self-check preset plan: {e}"))?;
    write_state_atomic(path, text.as_bytes())
}

/// Atomically replaces a small state file (`preset_pending.toml`, `usage.json`): writes
/// `{name}.{pid}.{seq}.tmp` next to it, `sync_all`s it, then moves it over `path`. A failed write
/// leaves the old file and no temp file behind.
pub fn write_state_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = write_temp(path, bytes)?;
    let moved = move_file_atomic(&tmp, path);
    if moved.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    moved
}

/// Creates the parent directory and a synced `{name}.{pid}.{seq}.tmp` beside `target`.
fn write_temp(target: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let parent = target.parent().ok_or_else(|| format!("{} has no parent", target.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    let tmp = parent.join(format!("{name}.{pid}.{seq}.tmp"));
    let written = File::create(&tmp).and_then(|mut f| f.write_all(bytes).and_then(|_| f.sync_all()));
    match written {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(format!("write {}: {e}", tmp.display()))
        }
    }
}

pub fn read_pending_at(path: &Path) -> Option<PresetPlan> {
    toml::from_str(&fs::read_to_string(path).ok()?).ok()
}

pub fn clear_pending_at(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove {}: {e}", path.display())),
        _ => Ok(()),
    }
}

fn clamp_config(cfg: &mut Config) {
    cfg.bar_height = cfg.bar_height.clamp(24, 56);
    cfg.opacity = cfg.opacity.clamp(0.4, 1.0);
    cfg.wm.gap_dip = cfg.wm.gap_dip.min(32);
    cfg.dock.icon_size = aether_types::DockConfig::clamp_icon(cfg.dock.icon_size);
    let mut seen = std::collections::HashSet::new();
    let exes = std::mem::take(&mut cfg.wm.exclude_exes);
    cfg.wm.exclude_exes = exes
        .into_iter()
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty() && seen.insert(e.clone()))
        .collect();
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushStatus {
    Clean,
    Written,
    ConflictExternalEdit,
    SkippedUnparseable,
}

/// Thread-confined debounced config store preserving TOML comments & unknown keys via `toml_edit`.
pub struct ConfigStore {
    v3: PathBuf,
    legacy: PathBuf,
    bak: PathBuf,
    config: Config,
    doc: DocumentMut,
    last_mtime: Option<SystemTime>,
    dirty: bool,
    pending_since: Option<Instant>,
    unparseable_file: Option<PathBuf>,
    imported_from_legacy: bool,
    conflict: bool,
    /// The file on disk predates this schema: copy it to `*{suffix}` before the first write
    /// (see [`pre_migration_backup`]). Never set for unparseable or legacy files.
    pre_migration_backup: Option<&'static str>,
}

impl ConfigStore {
    pub fn load() -> Self {
        Self::load_at(v3_path(), legacy_path(), bak_path())
    }

    pub fn in_memory(config: Config) -> Self {
        let doc = serialize_to_doc(&config).unwrap_or_default();
        let tmp = std::env::temp_dir().join(format!("aether-test-cfg-{}.toml", std::process::id()));
        Self {
            v3: tmp.clone(),
            legacy: tmp.with_extension("legacy.toml"),
            bak: tmp.with_extension("bak"),
            config,
            doc,
            last_mtime: None,
            dirty: false,
            pending_since: None,
            unparseable_file: None,
            imported_from_legacy: false,
            conflict: false,
            pre_migration_backup: None,
        }
    }

    pub fn load_at(v3: PathBuf, legacy: PathBuf, bak: PathBuf) -> Self {
        let rep = load_readonly_from(&v3, &legacy);
        let doc = rep
            .raw_text
            .as_deref()
            .and_then(|r| r.parse::<DocumentMut>().ok())
            .unwrap_or_else(|| serialize_to_doc(&rep.config).unwrap_or_default());

        let mut store = Self {
            v3: v3.clone(),
            legacy,
            bak,
            config: rep.config,
            doc,
            last_mtime: if v3.exists() { rep.mtime } else { None },
            dirty: false,
            pending_since: None,
            unparseable_file: rep.unparseable_file,
            imported_from_legacy: rep.imported_from_legacy,
            conflict: false,
            pre_migration_backup: rep.migrated_from.filter(|_| v3.exists()).and_then(pre_migration_backup),
        };
        // Persist initial v3 snapshot ONLY if v3 didn't exist and there was no parse error on legacy.
        if !v3.exists() && store.unparseable_file.is_none() {
            store.merge_config();
            let _ = store.write_atomic_inner();
        }
        store
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn unparseable_file(&self) -> Option<&Path> {
        self.unparseable_file.as_deref()
    }

    pub fn imported_from_legacy(&self) -> bool {
        self.imported_from_legacy
    }

    pub fn has_conflict(&self) -> bool {
        self.conflict
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn flush_due(&self) -> bool {
        self.dirty && self.pending_since.is_some_and(|t| t.elapsed() >= DEBOUNCE)
    }

    /// Mutates config in memory and merges struct changes into the comment-preserving `toml_edit::DocumentMut`.
    pub fn update(&mut self, mutate: impl FnOnce(&mut Config)) {
        mutate(&mut self.config);
        clamp_config(&mut self.config);
        self.merge_config();
        self.dirty = true;
        self.pending_since = Some(Instant::now());
    }

    fn merge_config(&mut self) {
        if let Ok(fresh) = serialize_to_doc(&self.config) {
            merge_tables(self.doc.as_table_mut(), fresh.as_table(), &mut Vec::new());
        }
    }

    /// Reloads from disk (discarding conflict if file is valid). Returns whether loaded cleanly.
    pub fn reload_from_disk(&mut self) -> bool {
        let rep = load_readonly_from(&self.v3, &self.legacy);
        if let Some(bad) = rep.unparseable_file {
            self.unparseable_file = Some(bad);
            return false;
        }
        if let Some(raw) = rep.raw_text.as_deref() {
            if let Ok(doc) = raw.parse::<DocumentMut>() {
                self.doc = doc;
            }
        }
        self.config = rep.config;
        if self.v3.exists() {
            self.pre_migration_backup = self.pre_migration_backup.or(rep.migrated_from.and_then(pre_migration_backup));
        }
        self.last_mtime = if self.v3.exists() { rep.mtime } else { None };
        self.dirty = false;
        self.pending_since = None;
        self.unparseable_file = None;
        self.conflict = false;
        true
    }

    /// Explicitly re-imports legacy `config.toml` into `config.v3.toml`.
    pub fn reimport_legacy(&mut self) -> Result<bool, String> {
        if !self.legacy.exists() {
            return Ok(false);
        }
        let rep = read_one(&self.legacy, true);
        if let Some(bad) = rep.unparseable_file {
            return Err(format!("Legacy config {} is invalid TOML", bad.display()));
        }
        self.config = rep.config;
        if let Some(raw) = rep.raw_text.as_deref() {
            if let Ok(doc) = raw.parse::<DocumentMut>() {
                self.doc = doc;
            }
        }
        self.merge_config();
        self.unparseable_file = None;
        self.conflict = false;
        self.dirty = true;
        self.flush(true)?;
        Ok(true)
    }

    /// Flushes pending edits atomically with external-edit protection.
    pub fn flush(&mut self, force_overwrite_conflict: bool) -> Result<FlushStatus, String> {
        if !self.dirty {
            return Ok(FlushStatus::Clean);
        }
        if self.unparseable_file.is_some() && !force_overwrite_conflict {
            return Ok(FlushStatus::SkippedUnparseable);
        }
        let _lock = ConfigFileLock::acquire().ok_or("config.v3.toml is in use by another AetherShell process")?;
        let disk_mtime = file_mtime(&self.v3);
        if !force_overwrite_conflict && self.last_mtime.is_some() && disk_mtime != self.last_mtime {
            self.conflict = true;
            return Ok(FlushStatus::ConflictExternalEdit);
        }
        self.write_atomic_inner()?;
        self.dirty = false;
        self.pending_since = None;
        self.conflict = false;
        Ok(FlushStatus::Written)
    }

    fn write_atomic_inner(&mut self) -> Result<(), String> {
        let serialized = self.doc.to_string();
        // Verify round-trip parsing before touching disk.
        toml::from_str::<Config>(&serialized).map_err(|e| format!("self-check TOML failed: {e}"))?;
        if let Some(suffix) = self.pre_migration_backup {
            backup_once(&self.v3, suffix)?;
            self.pre_migration_backup = None;
        }
        atomic_write_with_backup(&self.v3, &self.bak, serialized.as_bytes())?;
        self.last_mtime = file_mtime(&self.v3);
        Ok(())
    }
}

/// Patches one top-level string field atomically under cross-process lock (for standalone `--lens`).
/// Never overwrites an unparseable file.
pub fn patch_string_key(key: &str, value: &str) -> Result<(), String> {
    patch_string_key_at(&v3_path(), &legacy_path(), &bak_path(), key, value)
}

pub fn patch_string_key_at(v3: &Path, legacy: &Path, bak: &Path, key: &str, value: &str) -> Result<(), String> {
    let _lock = ConfigFileLock::acquire().ok_or("config.v3.toml is in use by another AetherShell process")?;
    let rep = load_readonly_from(v3, legacy);
    if let Some(bad) = rep.unparseable_file {
        return Err(format!("Refusing to overwrite invalid config {}", bad.display()));
    }
    let mut doc = rep
        .raw_text
        .as_deref()
        .and_then(|r| r.parse::<DocumentMut>().ok())
        .unwrap_or_else(|| serialize_to_doc(&rep.config).unwrap_or_default());
    doc[key] = toml_edit::value(value);
    let text = doc.to_string();
    toml::from_str::<Config>(&text).map_err(|e| format!("verify patched TOML: {e}"))?;
    atomic_write_with_backup(v3, bak, text.as_bytes())
}

/// Copies `v3` to `v3{suffix}` once; an existing backup is never replaced.
fn backup_once(v3: &Path, suffix: &str) -> Result<(), String> {
    let dst = backup_path_for(v3, suffix);
    if !v3.exists() || dst.exists() {
        return Ok(());
    }
    fs::copy(v3, &dst).map(|_| ()).map_err(|e| format!("{suffix} backup {}: {e}", dst.display()))
}

fn serialize_to_doc(cfg: &Config) -> Result<DocumentMut, String> {
    let raw = toml::to_string_pretty(cfg).map_err(|e| format!("serialize config: {e}"))?;
    let mut doc = raw
        .parse::<DocumentMut>()
        .map_err(|e| format!("parse DocumentMut: {e}"))?;
    clean_table(doc.as_table_mut());
    Ok(doc)
}

/// Shortest decimal for a float that `toml` widened from `f32`, e.g. `0.94` for
/// `0.9399999976158142`. Anything that is not exactly an `f32` is returned as is.
fn clean_f32(v: f64) -> f64 {
    let f = v as f32;
    if !v.is_finite() || f64::from(f) != v {
        return v;
    }
    f.to_string()
        .parse::<f64>()
        .ok()
        .filter(|c| (*c as f32).to_bits() == f.to_bits())
        .unwrap_or(v)
}

/// Cleans every float of a freshly serialized config, which holds only our own fields. Must never run
/// on a user's document: their unknown keys are not ours to round.
fn clean_table(table: &mut Table) {
    for (_, item) in table.iter_mut() {
        match item {
            Item::Value(v) => clean_value(v),
            Item::Table(t) => clean_table(t),
            Item::ArrayOfTables(a) => a.iter_mut().for_each(clean_table),
            Item::None => {}
        }
    }
}

fn clean_value(value: &mut Value) {
    match value {
        Value::Float(f) => {
            let clean = clean_f32(*f.value());
            if clean.to_bits() != f.value().to_bits() {
                let decor = f.decor().clone();
                *value = Value::from(clean);
                *value.decor_mut() = decor;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(clean_value),
        Value::InlineTable(t) => t.iter_mut().for_each(|(_, v)| clean_value(v)),
        _ => {}
    }
}

/// `Option<T>` config fields that sit directly in a table (path, key). `toml` omits a `None` field,
/// so [`merge_tables`] removes these keys from the document when the fresh serialization lacks them.
/// Options inside arrays of tables (`bar_layout.modules`) are replaced
/// wholesale and need no entry. The `nullable_keys_are_complete` test keeps this list exhaustive.
pub const NULLABLE_KEYS: &[(&[&str], &str)] = &[
    (&["desktop"], "restore_monitor"),
    (&["hot_corners"], "saved_shared"),
    (&["media"], "downloads_dir"),
    (&["gaming"], "default_fps_cap"),
];

/// Merges generated struct values into `dst` while keeping comments, formatting, and unknown keys.
///
/// `path` is the table path of `dst` (empty at the root). A key listed in [`NULLABLE_KEYS`] for this
/// path that is absent from `src` was set to `None` and is removed; any other key missing from `src`
/// (an unknown user key) is kept.
fn merge_tables(dst: &mut Table, src: &Table, path: &mut Vec<String>) {
    for (k, v) in src.iter() {
        match (dst.get_mut(k), v) {
            // Externally tagged monitor targets contain exactly one variant. Recursing
            // would leave the old device/index alongside the new selection.
            (Some(existing), new) if (path.is_empty() && k == "monitor"
                || path.as_slice() == ["desktop"] && k == "restore_monitor")
                && existing.is_table() && new.is_table() =>
            {
                *existing = new.clone();
            }
            (Some(Item::Table(dt)), Item::Table(st)) => {
                path.push(k.to_owned());
                merge_tables(dt, st, path);
                path.pop();
            }
            (Some(existing), new_item) => {
                // Preserve leading/trailing decor on scalar/array replacements where possible.
                let mut replacement = new_item.clone();
                if let (Some(dv), Some(rv)) = (existing.as_value(), replacement.as_value_mut()) {
                    *rv.decor_mut() = dv.decor().clone();
                }
                *existing = replacement;
            }
            (None, new_item) => {
                dst.insert(k, new_item.clone());
            }
        }
    }
    for (table, key) in NULLABLE_KEYS {
        if table.iter().copied().eq(path.iter().map(String::as_str)) && !src.contains_key(key) {
            dst.remove(key);
        }
    }
}

fn atomic_write_with_backup(target: &Path, backup: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = write_temp(target, bytes)?;
    let res = if target.exists() {
        replace_file_atomic(target, &tmp, backup)
    } else {
        move_file_atomic(&tmp, target)
    };
    // `ReplaceFileW` can fail after it moved the target to the backup: finish the swap then, so
    // the config never goes missing.
    let res = if res.is_err() && !target.exists() { move_file_atomic(&tmp, target) } else { res };
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn replace_file_atomic(target: &Path, replacement: &Path, backup: &Path) -> Result<(), String> {
    let w_target = HSTRING::from(target.as_os_str());
    let w_repl = HSTRING::from(replacement.as_os_str());
    let w_bak = HSTRING::from(backup.as_os_str());
    // SAFETY: NUL-terminated HSTRING paths live across the Win32 call.
    unsafe {
        ReplaceFileW(
            &w_target,
            &w_repl,
            PCWSTR(w_bak.as_ptr()),
            REPLACEFILE_WRITE_THROUGH | REPLACEFILE_IGNORE_MERGE_ERRORS,
            None,
            None,
        )
        .map_err(|e| format!("ReplaceFileW {}: {e}", target.display()))
    }
}

fn move_file_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    let w_src = HSTRING::from(src.as_os_str());
    let w_dst = HSTRING::from(dst.as_os_str());
    // SAFETY: NUL-terminated HSTRING paths live across the Win32 call.
    unsafe {
        MoveFileExW(&w_src, &w_dst, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)
            .map_err(|e| format!("MoveFileExW {}: {e}", dst.display()))
    }
}

struct ConfigFileLock(windows::Win32::Foundation::HANDLE);

impl ConfigFileLock {
    fn acquire() -> Option<Self> {
        // SAFETY: acquires a session-local named mutex guarding config file writes.
        unsafe {
            let h = CreateMutexW(None, false, w!("Local\\AetherShellConfigLock")).ok()?;
            let w = WaitForSingleObject(h, 2500);
            if w == WAIT_OBJECT_0 || w == WAIT_ABANDONED {
                Some(Self(h))
            } else {
                let _ = CloseHandle(h);
                None
            }
        }
    }
}

impl Drop for ConfigFileLock {
    fn drop(&mut self) {
        // SAFETY: owned mutex handle.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::PlanPhase;
    use aether_types::{OsChange, ThemeName};

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("aether-cfg-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn appearance_theme_and_accent_save_and_reload_keeping_comments() {
        use aether_types::AccentChoice;
        let dir = temp_dir("accent");
        let v3 = dir.join("config.v3.toml");
        fs::write(&v3, "# my look\ntheme = \"slate\"\n[appearance]\n# keep me\ncorner_radius = 10.0\n").unwrap();
        let paths = || (v3.clone(), dir.join("config.toml"), dir.join("config.v3.toml.bak"));
        let mut store = ConfigStore::load_at(paths().0, paths().1, paths().2);
        assert_eq!(store.config().theme, ThemeName::Slate, "saved theme must win over the new default");
        assert!(store.config().appearance.winter_scene);
        store.update(|c| {
            c.appearance.winter_scene = false;
            c.theme = ThemeName::Snow;
            c.appearance.accent = AccentChoice::Custom;
            c.appearance.custom_accent = "#E0457B".into();
        });
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        let txt = fs::read_to_string(&v3).unwrap();
        assert!(txt.contains("# my look") && txt.contains("# keep me") && txt.contains("corner_radius = 10.0"), "{txt}");
        let back = ConfigStore::load_at(paths().0, paths().1, paths().2);
        let a = &back.config().appearance;
        assert!(!a.winter_scene);
        assert_eq!((back.config().theme, a.accent, a.custom_accent.as_str()), (ThemeName::Snow, AccentChoice::Custom, "#E0457B"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_legacy_without_touching_it_and_never_overwrites_invalid() {
        let dir = temp_dir("legacy");
        let v3 = dir.join("config.v3.toml");
        let leg = dir.join("config.toml");
        let bak = dir.join("config.v3.toml.bak");

        let legacy_raw = "# User comment preserved\ntheme = \"nord\"\nunknown_v2_key = 42\n";
        fs::write(&leg, legacy_raw).unwrap();

        let mut store = ConfigStore::load_at(v3.clone(), leg.clone(), bak.clone());
        assert!(store.imported_from_legacy());
        assert_eq!(store.config().theme, ThemeName::Nord);
        assert_eq!(fs::read_to_string(&leg).unwrap(), legacy_raw, "legacy untouched");
        assert!(v3.exists());

        store.update(|c| c.bar_height = 36);
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        let v3_txt = fs::read_to_string(&v3).unwrap();
        assert!(v3_txt.contains("# User comment preserved"));
        assert!(v3_txt.contains("unknown_v2_key = 42"));
        assert!(v3_txt.contains("bar_height = 36"));

        // Invalid TOML must never be overwritten!
        let bad_dir = temp_dir("invalid");
        let bad_v3 = bad_dir.join("config.v3.toml");
        let bad_leg = bad_dir.join("config.toml");
        let bad_bak = bad_dir.join("config.v3.toml.bak");
        fs::write(&bad_leg, "theme = [broken").unwrap();
        let bad_store = ConfigStore::load_at(bad_v3.clone(), bad_leg.clone(), bad_bak);
        assert!(bad_store.unparseable_file().is_some());
        assert!(!bad_v3.exists());
        assert_eq!(fs::read_to_string(&bad_leg).unwrap(), "theme = [broken");
        assert!(patch_string_key_at(&bad_v3, &bad_leg, &bad_dir.join("x.bak"), "theme", "slate").is_err());
        assert_eq!(fs::read_to_string(&bad_leg).unwrap(), "theme = [broken");

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&bad_dir);
    }

    #[test]
    fn atomic_replace_100_cycles_leaves_valid_config_and_zero_temp_files() {
        let dir = temp_dir("stress100");
        let v3 = dir.join("config.v3.toml");
        let leg = dir.join("config.toml");
        let bak = dir.join("config.v3.toml.bak");
        let mut store = ConfigStore::load_at(v3.clone(), leg, bak.clone());

        for i in 0..100 {
            let h = 24 + (i % 20);
            store.update(|c| c.bar_height = h);
            assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
            let raw = fs::read_to_string(&v3).unwrap();
            let parsed: Config = toml::from_str(&raw).unwrap();
            assert_eq!(parsed.bar_height, h);
        }
        assert!(bak.exists());
        let left_tmps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left_tmps.is_empty(), "temp files leaked: {left_tmps:?}");

        // Simulate external edit mtime conflict detection
        let mut s2 = ConfigStore::load_at(v3.clone(), dir.join("config.toml"), bak.clone());
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&v3, fs::read_to_string(&v3).unwrap() + "\n# external\n").unwrap();
        s2.update(|c| c.show_seconds = false);
        assert_eq!(s2.flush(false).unwrap(), FlushStatus::ConflictExternalEdit);
        assert!(s2.has_conflict());

        let _ = fs::remove_dir_all(&dir);
    }

    fn store_with(tag: &str, v3_text: &str) -> (PathBuf, ConfigStore) {
        let dir = temp_dir(tag);
        let v3 = dir.join("config.v3.toml");
        fs::write(&v3, v3_text).unwrap();
        let store = ConfigStore::load_at(v3, dir.join("config.toml"), dir.join("x.bak"));
        (dir, store)
    }

    #[test]
    fn widened_floats_are_written_short_and_unknown_keys_are_untouched() {
        let (dir, mut store) = store_with(
            "floats",
            "opacity = 0.9399999976158142\nx = 0.9399999976158142\n[mine]\ny = [0.8999999761581421]\n",
        );
        store.update(|c| {
            c.opacity = 0.94;
            c.typography.ui_scale = 1.15;
        });
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        let text = fs::read_to_string(dir.join("config.v3.toml")).unwrap();
        assert!(text.contains("opacity = 0.94\n"), "{text}");
        assert!(text.contains("ui_scale = 1.15"), "{text}");
        assert!(text.contains("\nx = 0.9399999976158142\n"), "{text}");
        assert!(text.contains("y = [0.8999999761581421]"), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleaning_is_bit_exact_and_leaves_real_doubles_alone() {
        for step in 0..=2000 {
            let f = step as f32 / 100.0;
            let clean = clean_f32(f64::from(f));
            assert_eq!((clean as f32).to_bits(), f.to_bits());
            assert!(clean.to_string().len() <= 10, "{clean}");
        }
        for v in [0.1f64, std::f64::consts::PI, f64::INFINITY, 1e300] {
            assert_eq!(clean_f32(v).to_bits(), v.to_bits());
        }
        assert!(clean_f32(f64::NAN).is_nan());
        assert_eq!(clean_f32(-0.0).to_bits(), (-0.0f64).to_bits());
    }

    #[test]
    fn every_container_is_cleaned() {
        let w = f64::from(0.94f32);
        let mut doc: DocumentMut = format!("a = [{w}, [{w}]]\nb = {{ c = {w} }}\n[t.u]\nv = {w}\n[[r]]\ns = {w} # note\n")
            .parse()
            .unwrap();
        clean_table(doc.as_table_mut());
        let text = doc.to_string();
        assert_eq!(text, "a = [0.94, [0.94]]\nb = { c = 0.94 }\n[t.u]\nv = 0.94\n[[r]]\ns = 0.94 # note\n");
    }

    #[test]
    fn every_config_float_is_written_without_widening_noise() {
        let mut cfg = Config::default();
        cfg.opacity = 0.87;
        cfg.typography.ui_scale = 1.05;
        cfg.appearance.shadow_strength = 0.7;
        let doc = serialize_to_doc(&cfg).unwrap();
        for line in doc.to_string().lines().filter(|l| !l.contains(['"', '\x27'])) {
            let Some((_, v)) = line.split_once(" = ") else { continue };
            assert!(!v.contains('.') || v.len() <= 10, "{line}");
        }
        let back: Config = toml::from_str(&doc.to_string()).unwrap();
        assert_eq!(format!("{back:?}"), format!("{cfg:?}"));
    }

    #[test]
    fn first_import_and_reimport_write_clean_floats_and_keep_legacy_untouched() {
        let dir = temp_dir("reimport");
        let (v3, leg) = (dir.join("config.v3.toml"), dir.join("config.toml"));
        let raw = "# mine\nopacity = 0.9399999976158142\nzz = 0.9399999976158142\n";
        fs::write(&leg, raw).unwrap();
        let check = || {
            let text = fs::read_to_string(&v3).unwrap();
            assert!(text.contains("opacity = 0.94\n") && text.contains("zz = 0.9399999976158142"), "{text}");
            assert!(text.contains("# mine") && text.contains("corner_smoothing = 0.6"), "{text}");
            assert_eq!(fs::read_to_string(&leg).unwrap(), raw);
        };
        let mut store = ConfigStore::load_at(v3.clone(), leg.clone(), dir.join("x.bak"));
        check();
        store.update(|c| c.opacity = 0.5);
        store.flush(false).unwrap();
        assert!(store.reimport_legacy().unwrap());
        check();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_defaults_migrate_once_and_custom_values_survive() {
        let radii = |c: &Config| (c.appearance.corner_radius, c.appearance.pill_radius);
        let dock = |c: &Config| (c.dock.icon_size, c.dock.show_labels);
        let (dir, mut store) = store_with(
            "migrate",
            "[appearance]\ncorner_radius = 8.0\npill_radius = 6.0\n[dock]\nicon_size = 36.0\nshow_labels = true\n",
        );
        assert_eq!(radii(store.config()), (12.0, 8.0));
        assert_eq!(dock(store.config()), (48.0, false));
        assert!(!store.is_dirty(), "in memory until the next edit");
        // The next edit writes the marker; choosing the old values again then sticks.
        store.update(|c| {
            (c.appearance.corner_radius, c.appearance.pill_radius) = (8.0, 6.0);
            (c.dock.icon_size, c.dock.show_labels) = (36.0, true);
        });
        store.flush(false).unwrap();
        assert!(store.reload_from_disk());
        assert_eq!(radii(store.config()), (8.0, 6.0));
        assert_eq!(dock(store.config()), (36.0, true));
        let _ = fs::remove_dir_all(&dir);

        for (tag, text, want_radii, want_dock) in [
            ("custom", "[appearance]\ncorner_radius = 10.0\npill_radius = 6.0\n[dock]\nicon_size = 36.0\nshow_labels = false\n", (10.0, 6.0), (36.0, false)),
            ("marked", "[appearance]\ncorner_radius = 8.0\npill_radius = 6.0\ncorner_smoothing = 0.6\n[dock]\nicon_size = 36.0\nshow_labels = true\n", (8.0, 6.0), (36.0, true)),
            ("inline", "appearance = { corner_radius = 8.0, pill_radius = 6.0, corner_smoothing = 0.2 }\n", (8.0, 6.0), (48.0, false)),
            ("empty", "bar_height = 30\n", (12.0, 8.0), (48.0, false)),
        ] {
            let (dir, store) = store_with(tag, text);
            assert_eq!((radii(store.config()), dock(store.config())), (want_radii, want_dock), "{tag}");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    const AUTHOR: &str = include_str!("../../aether-types/tests/fixtures/author_shape.toml");

    fn ids(l: &BarLayoutConfig, zone: BarZone) -> Vec<BarModuleId> {
        let mut v: Vec<usize> = (0..l.modules.len()).filter(|i| l.modules[*i].zone == zone).collect();
        v.sort_by_key(|i| (l.modules[*i].order, *i));
        v.into_iter().map(|i| l.modules[i].id.clone()).collect()
    }

    #[test]
    fn untouched_v4_bar_upgrades_and_os_flags_never_change() {
        let mut cfg: Config = toml::from_str(AUTHOR).unwrap();
        let doc: DocumentMut = AUTHOR.parse().unwrap();
        let os_before = OsSurfaceState::from_config(&cfg);
        migrate_v4_to_v5(&mut cfg, Some(&doc));
        assert_eq!(cfg.bar_layout, BarLayoutConfig::v5_0_default());
        assert_eq!(cfg.config_version, 5, "the v4 step stops at v5.0 (T1)");
        assert_eq!(OsSurfaceState::from_config(&cfg), os_before, "dock stays as the user set it");
        assert_eq!(cfg.app_menu.pinned[0], AppRef::Exe("FPilot.exe".into()));
        assert_eq!(cfg.app_menu.pinned.len(), 4);
        // Idempotent.
        let once = format!("{cfg:?}");
        migrate_v4_to_v5(&mut cfg, Some(&doc));
        assert_eq!(format!("{cfg:?}"), once);
        // All-off configs stay all-off.
        let mut fresh: Config = toml::from_str("").unwrap();
        fresh.config_version = 0;
        fresh.bar_layout = BarLayoutConfig::v4_default();
        migrate_v4_to_v5(&mut fresh, None);
        assert!(OsSurfaceState::from_config(&fresh).all_off());
    }

    #[test]
    fn custom_v4_bar_keeps_modules_and_gains_v5_slots() {
        use BarModuleId::*;
        let mut cfg = Config::default();
        cfg.config_version = 0;
        let mut bar = BarLayoutConfig::v4_default();
        bar.modules.retain(|m| m.id != Keyboard);
        bar.modules.push(BarModuleConfig { id: Custom("weather".into()), zone: BarZone::Right, order: 90, ..Default::default() });
        bar.modules.push(BarModuleConfig { id: Unknown("from_v9".into()), zone: BarZone::Left, order: 5, ..Default::default() });
        cfg.bar_layout = bar.clone();
        migrate_v4_to_v5(&mut cfg, None);
        let l = &cfg.bar_layout;
        assert_eq!(l.version, 5);
        assert_eq!(l.modules.len(), bar.modules.len() + 2);
        assert!(bar.modules.iter().all(|m| l.modules.contains(m)), "nothing dropped or edited");
        assert_eq!(ids(l, BarZone::Left)[..3], [Unknown("from_v9".into()), Launcher, AppTitle]);
        let right = ids(l, BarZone::Right);
        let sc = right.iter().position(|i| *i == StatusCluster).unwrap();
        assert_eq!(right[sc + 1], Clock);
        // No launcher / clock: AppTitle leads the left zone, StatusCluster trails the right one.
        let mut bare = BarLayoutConfig { version: 0, modules: vec![BarModuleConfig { id: Unknown("obs".into()), zone: BarZone::Right, order: 20, ..Default::default() }], ..Default::default() };
        let mut c2 = Config { bar_layout: bare.clone(), config_version: 0, ..Config::default() };
        migrate_v4_to_v5(&mut c2, None);
        bare.modules = c2.bar_layout.modules.clone();
        assert_eq!(ids(&bare, BarZone::Left), [AppTitle]);
        assert_eq!(ids(&bare, BarZone::Right), [Unknown("obs".into()), StatusCluster]);
    }

    #[test]
    fn explicit_empty_app_menu_is_not_reseeded() {
        let text = "pinned_apps = [\"wt.exe\"]\n[app_menu]\npinned = []\n";
        let mut cfg: Config = toml::from_str(text).unwrap();
        migrate_v4_to_v5(&mut cfg, Some(&text.parse().unwrap()));
        assert!(cfg.app_menu.pinned.is_empty());
        let mut cfg: Config = toml::from_str("pinned_apps = [\"wt.exe\", \"wt.exe\", \" \"]\n").unwrap();
        migrate_v4_to_v5(&mut cfg, None);
        assert_eq!(cfg.app_menu.pinned, [AppRef::Exe("wt.exe".into())]);
    }

    #[test]
    fn pre_v5_backup_is_taken_once_and_legacy_and_invalid_files_are_untouched() {
        let (dir, mut store) = store_with("prev5", AUTHOR);
        let v3 = dir.join("config.v3.toml");
        let pre = backup_path_for(&v3, PRE_V5);
        assert_eq!(store.config().config_version, CONFIG_VERSION);
        assert!(!pre.exists(), "loading alone writes nothing");
        store.update(|c| c.bar_height = 30);
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        assert_eq!(fs::read_to_string(&pre).unwrap(), AUTHOR);
        let written = fs::read_to_string(&v3).unwrap();
        assert!(written.contains("config_version = 7") && written.contains("app_title"), "{written}");
        assert!(written.contains("quick_action"), "{written}");
        assert!(!backup_path_for(&v3, PRE_V51).exists(), "pre-v5 files get only .pre-v5");
        store.update(|c| c.bar_height = 31);
        store.flush(false).unwrap();
        assert_eq!(fs::read_to_string(&pre).unwrap(), AUTHOR, "never replaced");
        let _ = fs::remove_dir_all(&dir);

        // Legacy import: config.toml is never touched and needs no pre-v5 copy.
        let dir = temp_dir("prev5-legacy");
        let (v3, leg) = (dir.join("config.v3.toml"), dir.join("config.toml"));
        fs::write(&leg, AUTHOR).unwrap();
        let mut store = ConfigStore::load_at(v3.clone(), leg.clone(), dir.join("x.bak"));
        store.update(|c| c.bar_height = 30);
        store.flush(false).unwrap();
        assert_eq!(fs::read_to_string(&leg).unwrap(), AUTHOR);
        assert!(!backup_path_for(&v3, PRE_V5).exists());
        let _ = fs::remove_dir_all(&dir);

        // Unparseable v3: no backup, no write.
        let (dir, mut store) = store_with("prev5-bad", "theme = [broken");
        store.update(|c| c.bar_height = 30);
        assert_eq!(store.flush(false).unwrap(), FlushStatus::SkippedUnparseable);
        assert_eq!(fs::read_to_string(dir.join("config.v3.toml")).unwrap(), "theme = [broken");
        assert!(!backup_path_for(&dir.join("config.v3.toml"), PRE_V5).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    fn text(c: &Config) -> String {
        toml::to_string(c).unwrap()
    }

    /// Every replacement, one at a time and all together: Restore ends with all of them off, twice in
    /// a row, and leaves everything else alone.
    #[test]
    fn companion_turns_every_replacement_off_alone_and_together() {
        let mut everything = Config::default();
        everything.monitor = MonitorTarget::Secondary;
        everything.dock.magnification_pct = 40;
        everything.media.clipboard_disk_cache = true;
        everything.wm.gap_dip = 9;
        let quiet = everything.clone();
        let all = OsSurfaceState {
            replace_win_key: true,
            replace_win_s: true,
            taskbar_mode: TaskbarMode::Replace,
            dock_enabled: true,
            hot_corners_enabled: true,
            win_n_button: true,
            clipboard_disk_cache: true,
            shell_chords: true,
            replace_osd: true,
            hide_desktop_icons: true,
            bar_monitor: MonitorTarget::All,
            hard_lock: true,
            freeze_start: true,
            freeze_search: true,
            freeze_widgets: true,
            settings_win_i: true,
            wm_enabled: true,
            wm_tiling_chords: true,
            alt_tab: true,
            keep_in_reach: true,
        };
        let off = OsSurfaceState::from_config(&quiet);
        let single: Vec<OsSurfaceState> = off
            .diff(&all)
            .into_iter()
            .map(|c| {
                // One switch of `all` on top of `off`, through the same serde names a record uses.
                let (from, to) = (toml::Table::try_from(&off).unwrap(), toml::Table::try_from(&all).unwrap());
                let mut one = from.clone();
                let key = to.keys().find(|k| {
                    let mut t = from.clone();
                    t.insert((*k).clone(), to[*k].clone());
                    off.diff(&t.try_into().unwrap()) == [c]
                });
                let key = key.unwrap_or_else(|| panic!("no switch for {c:?}"));
                one.insert(key.clone(), to[key].clone());
                one.try_into().unwrap()
            })
            .collect();
        assert_eq!(single.len(), toml::Table::try_from(&all).unwrap().len() - 1, "every field but the clipboard choice");
        for on in single.into_iter().chain([all]) {
            let mut cfg = quiet.clone();
            on.apply_to(&mut cfg);
            assert!(!OsSurfaceState::from_config(&cfg).windows_untouched(), "{on:?}");
            for _ in 0..2 {
                preset_plan(PresetId::Companion, &cfg).after.apply_to(&mut cfg);
                assert_eq!(text(&cfg), text(&quiet), "{on:?}");
            }
            assert!(preset_plan(PresetId::Companion, &cfg).is_noop());
        }
    }

    #[test]
    fn an_interrupted_plan_ends_where_its_phase_says() {
        let mut cfg = Config::default();
        cfg.monitor = MonitorTarget::Secondary;
        let start = cfg.clone();
        let plan = PresetPlan { dock_auto_hide: Some(true), ..preset_plan(PresetId::FullShell, &cfg) };
        let after = {
            let mut c = cfg.clone();
            plan.after.apply_to(&mut c);
            c.dock.auto_hide = false;
            c
        };
        // Cut short before, in the middle of and after the changes; recovery itself cut short too.
        let mut half = cfg.clone();
        half.replace_win_key = true;
        half.dock.auto_hide = false;
        for state in [start.clone(), half, after.clone()] {
            for (phase, want) in [(PlanPhase::Unconfirmed, &start), (PlanPhase::Kept, &after)] {
                let plan = PresetPlan { phase, ..plan.clone() };
                let mut c = state.clone();
                plan.settle(&mut c);
                assert_eq!(text(&c), text(want), "{phase:?}");
                plan.settle(&mut c);
                assert_eq!(text(&c), text(want), "{phase:?} twice");
            }
        }
        // A record of an older build: no phase, no Dock, no v6.3 switches. It means "go back".
        let dir = temp_dir("old-pending");
        let path = dir.join("preset_pending.toml");
        fs::write(&path, "preset = \"full_shell\"\nchanges = [{ dock = true }]\n[before]\n[after]\ndock_enabled = true\n").unwrap();
        let old = read_pending_at(&path).expect("older records still load");
        assert_eq!((old.phase, old.dock_auto_hide), (PlanPhase::Unconfirmed, None));
        assert!(old.before.all_off());
        // A damaged record is set aside, not written over.
        fs::write(&path, "before = [broken").unwrap();
        assert_eq!(take_pending_at(&path), None);
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(path.with_extension("bad.toml")).unwrap(), "before = [broken");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn presets_plan_and_pending_roundtrip() {
        let cfg = Config::default();
        assert!(preset_plan(PresetId::Companion, &cfg).is_noop());
        let clean = preset_plan(PresetId::CleanDesktop, &cfg);
        assert_eq!(clean.after.taskbar_mode, TaskbarMode::Replace);
        assert!(clean.after.dock_enabled && clean.after.replace_win_key && clean.after.replace_win_s);
        assert!(!clean.after.hot_corners_enabled && !clean.after.win_n_button && !clean.after.clipboard_disk_cache);
        assert_eq!(clean.changes.len(), 4);
        let gamer = preset_plan(PresetId::Gamer, &cfg);
        assert!(gamer.is_noop() && gamer.after == gamer.before);
        let mut privacy = cfg.clone();
        privacy.media.clipboard_disk_cache = true;
        privacy.hot_corners.enabled = true;
        assert!(preset_plan(PresetId::Companion, &privacy).after.clipboard_disk_cache);
        assert!(!preset_plan(PresetId::Companion, &privacy).after.hot_corners_enabled);
        let clean_kept = preset_plan(PresetId::CleanDesktop, &privacy);
        assert!(clean_kept.after.clipboard_disk_cache && clean_kept.after.hot_corners_enabled);
        privacy.dock.enabled = true;
        assert!(preset_plan(PresetId::Gamer, &privacy).is_noop());

        let dir = temp_dir("pending");
        let path = dir.join("preset_pending.toml");
        assert!(read_pending_at(&path).is_none());
        write_pending_at(&path, &clean).unwrap();
        assert_eq!(read_pending_at(&path).unwrap(), clean);
        write_pending_at(&path, &gamer).unwrap();
        assert_eq!(read_pending_at(&path).unwrap(), gamer);
        clear_pending_at(&path).unwrap();
        clear_pending_at(&path).unwrap();
        assert!(read_pending_at(&path).is_none());
        let leftovers = fs::read_dir(&dir).unwrap().count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    // ---------------------------------------------------------------------------------------------
    // v5.1 (schema 6): defaults, presets, migration matrix
    // ---------------------------------------------------------------------------------------------

    const V4_TWEAKED: &str = include_str!("../../aether-types/tests/fixtures/v4_tweaked.toml");
    const V50_DEFAULT: &str = include_str!("../../aether-types/tests/fixtures/v50_default.toml");
    const V51_CUSTOM: &str = include_str!("../../aether-types/tests/fixtures/v51_custom.toml");

    /// Everything a migration must never touch.
    fn invariants(c: &Config) -> String {
        format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{}|{}|{:?}",
            OsSurfaceState::from_config(c),
            c.theme,
            c.monitor,
            c.edge,
            c.dock,
            c.launcher_hotkey,
            c.lens_hotkey,
            c.pinned_apps
        )
    }

    fn parse(text: &str) -> (Config, DocumentMut) {
        (toml::from_str(text).unwrap(), text.parse().unwrap())
    }

    /// Runs [`migrate`] twice and checks idempotency plus the never-touch list.
    fn migrated(text: &str) -> (Config, Option<u32>) {
        let (mut cfg, doc) = parse(text);
        let before = invariants(&cfg);
        let from = migrate(&mut cfg, Some(&doc));
        assert_eq!(invariants(&cfg), before, "migration touched a protected field");
        let once = format!("{cfg:?}");
        assert_eq!(migrate(&mut cfg, Some(&doc)), None, "second run is a no-op");
        assert_eq!(format!("{cfg:?}"), once, "idempotent");
        (cfg, from)
    }

    fn visible(l: &BarLayoutConfig, zone: BarZone) -> Vec<BarModuleId> {
        let mut v: Vec<usize> = (0..l.modules.len()).filter(|i| l.modules[*i].zone == zone && l.modules[*i].visible).collect();
        v.sort_by_key(|i| (l.modules[*i].order, *i));
        v.into_iter().map(|i| l.modules[i].id.clone()).collect()
    }

    fn zone_set(l: &BarLayoutConfig, zone: BarZone) -> Vec<BarModuleConfig> {
        let mut v: Vec<_> = l.modules.iter().filter(|m| m.zone == zone).cloned().collect();
        v.sort_by_key(|m| format!("{:?}", m.id));
        v
    }

    fn find(l: &BarLayoutConfig, id: BarModuleId) -> &BarModuleConfig {
        l.modules.iter().find(|m| m.id == id).unwrap_or_else(|| panic!("{id:?} missing"))
    }

    fn files_named(dir: &Path, suffix: &str) -> usize {
        fs::read_dir(dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(suffix)).count()
    }

    #[test]
    fn default_config_is_all_off_on_primary_with_v51_bar() {
        let c = Config::default();
        assert!(OsSurfaceState::from_config(&c).all_off());
        assert_eq!(c.monitor, MonitorTarget::Primary);
        let d = &c.desktop;
        assert!(!d.hide_desktop_icons && !d.shell_chords && !d.replace_osd && !d.pass_media_keys && !d.win_n_button);
        assert!(!c.replace_win_key && !d.replace_win_s && d.taskbar_mode == TaskbarMode::Untouched);
        assert!(!c.dock.enabled && !c.hot_corners.enabled && !c.media.clipboard_disk_cache);
        assert_eq!(d.restore_monitor, None);
        assert!(!c.show_seconds);
        assert_eq!((c.config_version, c.bar_layout.clone()), (7, BarLayoutConfig::v51_default()));
        assert!(preset_plan(PresetId::Companion, &c).is_noop());
    }

    #[test]
    fn default_config_has_every_v60_flag_off() {
        let c = Config::default();
        let s = OsSurfaceState::from_config(&c);
        assert!(s.all_off());
        assert!(![
            s.hard_lock,
            s.freeze_start,
            s.freeze_search,
            s.freeze_widgets,
            s.settings_win_i,
            s.wm_enabled,
            s.wm_tiling_chords,
        ]
        .contains(&true));
        assert_eq!(c.shell, aether_types::ShellConfig::default());
        assert_eq!(c.apps, aether_types::AppsConfig::default());
        assert!(!c.wm.enabled && !c.wm.focus_border && !c.wm.caption_tint && !c.wm.dark_titlebars && !c.wm.tiling_chords);
        assert_eq!(c.wm.gap_dip, 8);
    }

    #[test]
    fn clamp_config_bounds_wm_gap_and_dedupes_excludes() {
        let mut c = Config::default();
        c.wm.gap_dip = 500;
        c.wm.exclude_exes = vec!["Game.EXE".into(), " game.exe ".into(), String::new(), "obs64.exe".into(), "OBS64.exe".into()];
        clamp_config(&mut c);
        assert_eq!(c.wm.gap_dip, 32);
        assert_eq!(c.wm.exclude_exes, ["game.exe", "obs64.exe"]);
        c.wm.gap_dip = 0;
        clamp_config(&mut c);
        assert_eq!(c.wm.gap_dip, 0);
        for (size, want) in [(4.0, 20.0), (20.0, 20.0), (44.0, 44.0), (60.0, 60.0), (200.0, 60.0), (f32::NAN, 48.0)] {
            c.dock.icon_size = size;
            clamp_config(&mut c);
            assert_eq!(c.dock.icon_size, want);
        }
    }

    /// Walks objects (not arrays) and collects the path of every `null` leaf.
    fn null_paths(v: &serde_json::Value, path: &mut Vec<String>, out: &mut Vec<(Vec<String>, String)>) {
        if let serde_json::Value::Object(map) = v {
            for (k, child) in map {
                if child.is_null() {
                    out.push((path.clone(), k.clone()));
                } else {
                    path.push(k.clone());
                    null_paths(child, path, out);
                    path.pop();
                }
            }
        }
    }

    #[test]
    fn nullable_keys_are_complete() {
        let json = serde_json::to_value(Config::default()).unwrap();
        let mut found = Vec::new();
        null_paths(&json, &mut Vec::new(), &mut found);
        found.sort();
        let mut listed: Vec<(Vec<String>, String)> = NULLABLE_KEYS
            .iter()
            .map(|(p, k)| (p.iter().map(|s| (*s).to_owned()).collect(), (*k).to_owned()))
            .collect();
        listed.sort();
        assert_eq!(found, listed, "every Option field defaulting to None must be listed in NULLABLE_KEYS");
    }

    #[test]
    fn display_membership_survives_reload_preset_and_clear() {
        use aether_types::{DisplayCorners, CornerAction};
        let (dir, mut store) = store_with("display-membership", "config_version = 7\nkeep = 1\n[monitor]\ndevice = 'old'\n");
        let selected = MonitorTarget::Selected(vec!["panel-b".into(), "panel-a".into()]);
        store.update(|c| {
            c.monitor = selected.clone();
            c.dock.displays = vec!["panel-b".into()];
            c.dock.pinned_only = true;
            c.dock.magnification_pct = 7;
            c.dock.icon_size = 37.0;
            c.dock.lock_position = true;
            c.dock.lock_display = "panel-b".into();
            c.hot_corners.saved_overrides = vec![DisplayCorners { display: "panel-c".into(), actions: [CornerAction::QuickNote; 4] }];
            c.hot_corners.saved_shared = Some([CornerAction::Sound; 4]);
            c.hot_corners.overrides = vec![DisplayCorners { display: "panel-a".into(), actions: [CornerAction::Today; 4] }];
        });
        let reload = |store: &mut ConfigStore| {
            assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
            let text = fs::read_to_string(dir.join("config.v3.toml")).unwrap();
            assert!(text.contains("keep = 1"));
            toml::from_str::<Config>(&text).unwrap()
        };
        let cfg = reload(&mut store);
        assert_eq!(cfg.monitor, selected);
        assert_eq!(cfg.dock.displays, ["panel-b"]);
        assert!(cfg.dock.pinned_only && cfg.dock.magnification_pct == 7);
        assert!(cfg.dock.icon_size == 37.0 && cfg.dock.lock_position && cfg.dock.lock_display == "panel-b");
        assert_eq!(cfg.hot_corners.saved_overrides[0].display, "panel-c");
        assert_eq!(cfg.hot_corners.saved_shared, Some([CornerAction::Sound; 4]));
        assert_eq!(cfg.hot_corners.overrides[0].actions, [CornerAction::Today; 4]);
        let all = preset_plan(PresetId::FullShell, &cfg);
        store.update(|c| all.after.apply_to(c));
        let cfg = reload(&mut store);
        let restore = preset_plan(PresetId::Companion, &cfg);
        store.update(|c| restore.after.apply_to(c));
        assert_eq!(reload(&mut store).monitor, selected);
        store.update(|c| {
            c.monitor = MonitorTarget::Selected(vec![]);
            c.dock.displays.clear();
            c.hot_corners.overrides.clear();
            c.hot_corners.saved_overrides.clear();
            c.hot_corners.saved_shared = None;
        });
        let cfg = reload(&mut store);
        assert_eq!(cfg.monitor, MonitorTarget::Selected(vec![]));
        assert!(cfg.hot_corners.overrides.is_empty() && cfg.dock.displays.is_empty());
        assert!(cfg.hot_corners.saved_overrides.is_empty() && cfg.hot_corners.saved_shared.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_removes_cleared_nullable_keys_but_never_unknown_keys() {
        let (dir, mut store) = store_with(
            "nullable",
            "config_version = 7\nmy_key = 1\n[desktop]\nrestore_monitor = \"secondary\"\nmine = true\n[media]\ndownloads_dir = \"D:/dl\"\n[gaming]\ndefault_fps_cap = 141\n",
        );
        assert_eq!(store.config().desktop.restore_monitor, Some(MonitorTarget::Secondary));
        store.update(|c| {
            c.desktop.restore_monitor = None;
            c.media.downloads_dir = None;
            c.gaming.default_fps_cap = None;
        });
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        let text = fs::read_to_string(dir.join("config.v3.toml")).unwrap();
        assert!(!text.contains("restore_monitor") && !text.contains("downloads_dir") && !text.contains("default_fps_cap"), "{text}");
        assert!(text.contains("my_key = 1") && text.contains("mine = true"), "unknown keys survive: {text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_shell_then_companion_removes_restore_monitor_from_disk() {
        let (dir, mut store) = store_with("restore-monitor", "config_version = 7\nmonitor = \"secondary\"\n");
        let v3 = dir.join("config.v3.toml");
        let full = preset_plan(PresetId::FullShell, store.config());
        store.update(|c| full.after.apply_to(c));
        store.flush(false).unwrap();
        let text = fs::read_to_string(&v3).unwrap();
        assert!(text.contains("restore_monitor"), "{text}");
        assert!(store.reload_from_disk());
        assert_eq!(store.config().desktop.restore_monitor, Some(MonitorTarget::Secondary));
        let companion = preset_plan(PresetId::Companion, store.config());
        store.update(|c| companion.after.apply_to(c));
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        let text = fs::read_to_string(&v3).unwrap();
        assert!(!text.contains("restore_monitor"), "{text}");
        assert!(store.reload_from_disk());
        assert_eq!(store.config().desktop.restore_monitor, None);
        assert_eq!(store.config().monitor, MonitorTarget::Secondary);
        assert!(OsSurfaceState::from_config(store.config()).all_off());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_shell_plan_then_companion_restores_the_previous_monitor() {
        let mut cfg = Config::default();
        cfg.monitor = MonitorTarget::Secondary;
        cfg.media.clipboard_disk_cache = true;
        cfg.hot_corners.enabled = true;
        let full = preset_plan(PresetId::FullShell, &cfg);
        let a = &full.after;
        assert_eq!(a.taskbar_mode, TaskbarMode::Replace);
        assert!(a.dock_enabled && a.replace_win_key && a.replace_win_s && a.shell_chords && a.replace_osd && a.hide_desktop_icons);
        assert_eq!(a.bar_monitor, MonitorTarget::All);
        assert!(a.clipboard_disk_cache && a.hot_corners_enabled, "privacy and corners unchanged");
        assert!(!a.win_n_button);
        assert!(a.hard_lock && a.freeze_start && a.freeze_search && a.freeze_widgets && a.settings_win_i);
        assert!(!a.wm_enabled && !a.wm_tiling_chords, "the styler is separately opt-in");
        assert_eq!(
            full.changes,
            vec![
                OsChange::ReplaceWinKey(true),
                OsChange::ReplaceWinS(true),
                OsChange::ShellChords(true),
                OsChange::ReplaceOsd(true),
                OsChange::SettingsWinI(true),
                OsChange::Dock(true),
                OsChange::HideDesktopIcons(true),
                OsChange::BarAllMonitors(true),
                OsChange::TaskbarMode(TaskbarMode::Replace),
                OsChange::HardLock(true),
                OsChange::FreezeStart(true),
                OsChange::FreezeSearch(true),
                OsChange::FreezeWidgets(true),
            ]
        );
        // Apply + Keep: the pending plan is gone, but the old monitor is remembered in config (T4).
        full.after.apply_to(&mut cfg);
        assert_eq!(cfg.desktop.restore_monitor, Some(MonitorTarget::Secondary));
        assert!(preset_plan(PresetId::FullShell, &cfg).is_noop());
        let text = toml::to_string(&cfg).unwrap();
        let mut cfg: Config = toml::from_str(&text).unwrap();
        let companion = preset_plan(PresetId::Companion, &cfg);
        assert_eq!(companion.after.bar_monitor, MonitorTarget::Secondary);
        assert!(companion.changes.contains(&OsChange::BarAllMonitors(false)));
        assert!(!companion.after.hot_corners_enabled && companion.after.clipboard_disk_cache);
        assert_eq!(&companion.changes[..4], &[OsChange::HardLock(false), OsChange::FreezeStart(false), OsChange::FreezeSearch(false), OsChange::FreezeWidgets(false)]);
        companion.after.apply_to(&mut cfg);
        assert_eq!((&cfg.monitor, &cfg.desktop.restore_monitor), (&MonitorTarget::Secondary, &None));
        let mut off = OsSurfaceState::from_config(&cfg);
        off.clipboard_disk_cache = false;
        assert!(off.all_off());

        // Gamer from Full Shell keeps the OS switches but restores the monitor; no memory -> Primary.
        let mut all = Config::default();
        all.monitor = MonitorTarget::All;
        let gamer = preset_plan(PresetId::Gamer, &all);
        assert_eq!(gamer.changes, vec![OsChange::BarAllMonitors(false)]);
        assert_eq!(gamer.after.bar_monitor, MonitorTarget::Primary);
        all.desktop.restore_monitor = Some(MonitorTarget::Index(2));
        assert_eq!(preset_plan(PresetId::Companion, &all).after.bar_monitor, MonitorTarget::Index(2));
        // Companion/Gamer never move a single-monitor bar.
        let mut dev = Config::default();
        dev.monitor = MonitorTarget::Device("DISPLAY2".into());
        assert!(preset_plan(PresetId::Companion, &dev).is_noop() && preset_plan(PresetId::Gamer, &dev).is_noop());

        // Pending files hold every monitor shape.
        let dir = temp_dir("pending-v6");
        let path = dir.join("preset_pending.toml");
        let mut plan = preset_plan(PresetId::FullShell, &dev);
        write_pending_at(&path, &plan).unwrap();
        assert_eq!(read_pending_at(&path).unwrap(), plan);
        plan.before.bar_monitor = MonitorTarget::Index(1);
        write_pending_at(&path, &plan).unwrap();
        assert_eq!(read_pending_at(&path).unwrap(), plan);
        // A v5.0 pending file (no v6 fields) still parses with the new fields off.
        fs::write(&path, "preset = \"clean_desktop\"\nchanges = [{ dock = true }]\n[before]\n[after]\ndock_enabled = true\n").unwrap();
        let old = read_pending_at(&path).unwrap();
        assert_eq!(old.preset, PresetId::CleanDesktop);
        assert!(old.before.all_off() && old.after.bar_monitor == MonitorTarget::Primary);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_desktop_plan_is_unchanged_from_v50() {
        let mut cfg = Config::default();
        cfg.monitor = MonitorTarget::Secondary;
        let clean = preset_plan(PresetId::CleanDesktop, &cfg);
        assert_eq!(
            clean.changes,
            vec![OsChange::ReplaceWinKey(true), OsChange::ReplaceWinS(true), OsChange::Dock(true), OsChange::TaskbarMode(TaskbarMode::Replace)]
        );
        assert_eq!(clean.after.bar_monitor, MonitorTarget::Secondary);
        assert!(!clean.after.shell_chords && !clean.after.hide_desktop_icons);
    }

    #[test]
    fn write_state_atomic_replaces_and_leaves_no_temp_files() {
        let dir = temp_dir("state");
        let path = dir.join("nested").join("usage.json");
        write_state_atomic(&path, b"{\"v\":1}").unwrap();
        write_state_atomic(&path, b"{\"v\":2}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"v\":2}");
        assert_eq!(files_named(&dir.join("nested"), ".tmp"), 0);
        assert!(usage_path().ends_with("usage.json") && usage_path() != v3_path());
        assert_eq!((pre_migration_backup(0), pre_migration_backup(5), pre_migration_backup(6)), (Some(PRE_V5), Some(PRE_V51), Some(PRE_V6)));
        assert_eq!(pre_migration_backup(7), None);
        assert!(pre_v6_path().to_string_lossy().ends_with("config.v3.toml.pre-v6"));
        let _ = fs::remove_dir_all(&dir);
    }

    // Matrix 1: no file.
    #[test]
    fn matrix_fresh_install() {
        let dir = temp_dir("m1");
        let v3 = dir.join("config.v3.toml");
        let store = ConfigStore::load_at(v3.clone(), dir.join("config.toml"), dir.join("x.bak"));
        assert_eq!(store.config().bar_layout, BarLayoutConfig::v51_default());
        assert_eq!(store.config().config_version, 7);
        assert!(OsSurfaceState::from_config(store.config()).all_off());
        let written: Config = toml::from_str(&fs::read_to_string(&v3).unwrap()).unwrap();
        assert_eq!((written.config_version, written.bar_layout.version), (7, 6));
        assert_eq!(files_named(&dir, ".pre-v5") + files_named(&dir, ".pre-v5.1") + files_named(&dir, ".pre-v6"), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    // Matrix 2: untouched v4.
    #[test]
    fn matrix_v4_exact() {
        let (cfg, from) = migrated(AUTHOR);
        assert_eq!(from, Some(0));
        assert_eq!(cfg.bar_layout, BarLayoutConfig::v51_default());
        assert_eq!(cfg.app_menu.pinned.len(), 4, "pins seeded once");
    }

    // Matrix 3: v4 with the user's kind of tweaks.
    #[test]
    fn matrix_v4_tweaked() {
        use BarModuleId::*;
        let (raw, _) = parse(V4_TWEAKED);
        assert_eq!((raw.config_version, raw.bar_layout.version), (0, 0));
        assert_eq!(classify_bar(&raw.bar_layout), BarShape::V4Center);
        let (cfg, from) = migrated(V4_TWEAKED);
        assert_eq!(from, Some(0));
        let l = &cfg.bar_layout;
        assert_eq!(l.version, 6);
        // Left: the input plus AppTitle. Right: the input minus Clock plus StatusCluster and TrayPeek.
        let mut left_in = zone_set(&raw.bar_layout, BarZone::Left);
        let left_out = zone_set(l, BarZone::Left);
        assert!(left_in.iter().all(|m| left_out.contains(m)));
        left_in.push(find(l, AppTitle).clone());
        assert_eq!(left_out.len(), left_in.len());
        let right_in: Vec<_> = zone_set(&raw.bar_layout, BarZone::Right).into_iter().filter(|m| m.id != Clock).collect();
        let right_out = zone_set(l, BarZone::Right);
        assert!(right_in.iter().all(|m| right_out.contains(m)));
        let added: Vec<_> = right_out.iter().filter(|m| !right_in.contains(m)).map(|m| m.id.clone()).collect();
        assert_eq!(added, [StatusCluster, TrayPeek]);
        assert_eq!(visible(l, BarZone::Center), [Clock, QuickAction, Island]);
        assert!(!find(l, Unknown("schedule".into())).visible && !find(l, Focus).visible);
        let clock = find(l, Clock);
        assert_eq!((clock.zone, clock.order, clock.display_mode), (BarZone::Center, 20, BarDisplayMode::IconAndText));
        assert!(!find(l, Network).visible, "hidden stays hidden");
        assert_eq!(visible(l, BarZone::Left), [Launcher, AppTitle, Cpu, Gpu, Ram, Keyboard]);

        // Through the store: `.pre-v5` once, on the first flush only.
        let (dir, mut store) = store_with("m3", V4_TWEAKED);
        let v3 = dir.join("config.v3.toml");
        assert_eq!(store.config().bar_layout, cfg.bar_layout);
        assert!(!backup_path_for(&v3, PRE_V5).exists(), "loading writes nothing");
        assert_eq!(fs::read_to_string(&v3).unwrap(), V4_TWEAKED);
        store.update(|c| c.bar_height = 31);
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        assert_eq!(fs::read_to_string(backup_path_for(&v3, PRE_V5)).unwrap(), V4_TWEAKED);
        assert!(!backup_path_for(&v3, PRE_V51).exists());
        store.update(|c| c.bar_height = 32);
        store.flush(false).unwrap();
        assert_eq!(fs::read_to_string(backup_path_for(&v3, PRE_V5)).unwrap(), V4_TWEAKED);
        // Reloading the written v6 file is stable.
        assert!(store.reload_from_disk());
        assert_eq!(store.config().bar_layout, cfg.bar_layout);
        assert_eq!(store.config().theme, aether_types::ThemeName::PureOled);
        assert_eq!(store.config().monitor, MonitorTarget::Secondary);
        assert!(store.config().dock.enabled);
        let _ = fs::remove_dir_all(&dir);
    }

    // Matrix 4: v4 with a custom center.
    #[test]
    fn matrix_v4_custom_center() {
        use BarModuleId::*;
        let mut cfg = Config { config_version: 0, ..Config::default() };
        let mut bar = BarLayoutConfig::v4_default();
        bar.modules.iter_mut().find(|m| m.id == Cpu).unwrap().zone = BarZone::Center;
        cfg.bar_layout = bar.clone();
        let text = toml::to_string(&cfg).unwrap();
        let (out, _) = migrated(&text);
        let l = &out.bar_layout;
        assert_eq!(find(l, Clock).zone, BarZone::Right, "clock stays right");
        let qa = find(l, QuickAction);
        assert!(!qa.visible && qa.zone == BarZone::Center && qa.order == 30);
        assert_eq!(visible(l, BarZone::Center), [Unknown("schedule".into()), Cpu, Focus]);
        // Nothing else moved: every v4 module is still there unchanged.
        assert!(bar.modules.iter().all(|m| l.modules.contains(m)));
    }

    // Matrix 5: v5.0 default (and T1).
    #[test]
    fn matrix_v50_default_and_t1_regression() {
        let (raw, _) = parse(V50_DEFAULT);
        assert!(same_modules(&raw.bar_layout.modules, &BarLayoutConfig::v5_0_default().modules));
        let (cfg, from) = migrated(V50_DEFAULT);
        assert_eq!(from, Some(5));
        assert_eq!(cfg.bar_layout, BarLayoutConfig::v51_default());
        assert!(cfg.app_menu.pinned.is_empty(), "T1: a v5 file never re-seeds pins");
        assert!(cfg.show_seconds, "explicit values survive");

        let (dir, mut store) = store_with("m5", V50_DEFAULT);
        let v3 = dir.join("config.v3.toml");
        assert!(store.config().app_menu.pinned.is_empty());
        store.update(|c| c.bar_height = 30);
        store.flush(false).unwrap();
        assert_eq!(fs::read_to_string(backup_path_for(&v3, PRE_V51)).unwrap(), V50_DEFAULT);
        assert!(!backup_path_for(&v3, PRE_V5).exists(), "T1: no .pre-v5 for a v5 file");
        store.update(|c| c.bar_height = 31);
        store.flush(false).unwrap();
        assert_eq!(fs::read_to_string(backup_path_for(&v3, PRE_V51)).unwrap(), V50_DEFAULT, "copy once");
        let _ = fs::remove_dir_all(&dir);
    }

    // Matrix 6: v5.0 with left/right tweaks, center untouched.
    #[test]
    fn matrix_v50_side_tweaks() {
        use BarModuleId::*;
        let mut cfg = Config { config_version: 5, ..Config::default() };
        let mut bar = BarLayoutConfig::v5_0_default();
        bar.modules.iter_mut().find(|m| m.id == Cpu).unwrap().visible = true;
        bar.modules.iter_mut().find(|m| m.id == Unknown("obs".into())).unwrap().visible = false;
        bar.modules.push(BarModuleConfig { id: Custom("weather".into()), zone: BarZone::Right, order: 45, ..Default::default() });
        cfg.bar_layout = bar.clone();
        let (out, _) = migrated(&toml::to_string(&cfg).unwrap());
        let l = &out.bar_layout;
        assert_eq!(classify_bar(&bar), BarShape::V50Center);
        assert_eq!(visible(l, BarZone::Center), [Clock, QuickAction, Island]);
        assert_eq!((find(l, Clock).order, find(l, QuickAction).order, find(l, Island).order), (20, 30, 40));
        assert_eq!(zone_set(l, BarZone::Left), zone_set(&bar, BarZone::Left));
        assert_eq!(zone_set(l, BarZone::Right), zone_set(&bar, BarZone::Right));
    }

    // Matrix 7: v5.0 with a custom center.
    #[test]
    fn matrix_v50_custom_center() {
        use BarModuleId::*;
        let mut cfg = Config { config_version: 5, ..Config::default() };
        let mut bar = BarLayoutConfig::v5_0_default();
        let clock = bar.modules.iter_mut().find(|m| m.id == Clock).unwrap();
        (clock.zone, clock.order) = (BarZone::Left, 5);
        bar.modules.iter_mut().find(|m| m.id == Unknown("schedule".into())).unwrap().visible = true;
        cfg.bar_layout = bar.clone();
        let (out, _) = migrated(&toml::to_string(&cfg).unwrap());
        let l = &out.bar_layout;
        assert_eq!(classify_bar(&bar), BarShape::CustomCenter);
        assert_eq!(l.modules.len(), bar.modules.len() + 1);
        assert!(bar.modules.iter().all(|m| l.modules.contains(m)), "untouched");
        let qa = find(l, QuickAction);
        assert!(!qa.visible && qa.zone == BarZone::Center && qa.order == 110);
        // Schedule visible next to the clock is custom too.
        let mut next = BarLayoutConfig::v5_0_default();
        next.modules.iter_mut().find(|m| m.id == Unknown("schedule".into())).unwrap().visible = true;
        assert_eq!(classify_bar(&next), BarShape::CustomCenter);
    }

    // Matrix 8: v5.1 file (schema 6 -> 7 is additive).
    #[test]
    fn matrix_v51_custom_loads_unchanged_and_writes_nothing() {
        let (raw, _) = parse(V51_CUSTOM);
        let (cfg, from) = migrated(V51_CUSTOM);
        assert_eq!(from, Some(6));
        assert_eq!(cfg.bar_layout, raw.bar_layout);
        assert_eq!(format!("{cfg:?}"), format!("{:?}", Config { config_version: 7, ..raw.clone() }));
        assert_eq!(cfg.bar_layout.quick_action, aether_types::QuickActionPref::Lens);
        assert!(!cfg.desktop.tray_uia);
        let (dir, store) = store_with("m8", V51_CUSTOM);
        assert!(!store.is_dirty());
        assert_eq!(fs::read_to_string(dir.join("config.v3.toml")).unwrap(), V51_CUSTOM);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no backups, no temp files");
        let _ = fs::remove_dir_all(&dir);

        // The first v6.0 write takes a one-time `.pre-v6` copy.
        let (dir, mut store) = store_with("m8-write", V51_CUSTOM);
        let v3 = dir.join("config.v3.toml");
        store.update(|c| c.bar_height = 30);
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        assert_eq!(fs::read_to_string(backup_path_for(&v3, PRE_V6)).unwrap(), V51_CUSTOM);
        assert!(fs::read_to_string(&v3).unwrap().contains("config_version = 7"));
        store.update(|c| c.bar_height = 31);
        store.flush(false).unwrap();
        assert_eq!(fs::read_to_string(backup_path_for(&v3, PRE_V6)).unwrap(), V51_CUSTOM, "copy once");
        assert_eq!(files_named(&dir, PRE_V5) + files_named(&dir, PRE_V51), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    // Matrix 9: unparseable v3.
    #[test]
    fn matrix_unparseable_v3_is_never_written_or_backed_up() {
        let bad = "config_version = 5\ntheme = [broken";
        let (dir, mut store) = store_with("m9", bad);
        assert!(store.unparseable_file().is_some());
        assert_eq!(store.config().bar_layout, BarLayoutConfig::v51_default());
        store.update(|c| c.bar_height = 30);
        assert_eq!(store.flush(false).unwrap(), FlushStatus::SkippedUnparseable);
        assert_eq!(fs::read_to_string(dir.join("config.v3.toml")).unwrap(), bad);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    // Matrix 10: legacy-only.
    #[test]
    fn matrix_legacy_only_is_imported_and_never_written() {
        let dir = temp_dir("m10");
        let (v3, leg) = (dir.join("config.v3.toml"), dir.join("config.toml"));
        fs::write(&leg, V4_TWEAKED).unwrap();
        let mut store = ConfigStore::load_at(v3.clone(), leg.clone(), dir.join("x.bak"));
        assert!(v3.exists());
        store.update(|c| c.bar_height = 30);
        store.flush(false).unwrap();
        assert_eq!(fs::read_to_string(&leg).unwrap(), V4_TWEAKED);
        assert_eq!(files_named(&dir, PRE_V5) + files_named(&dir, PRE_V51), 0);
        let written: Config = toml::from_str(&fs::read_to_string(&v3).unwrap()).unwrap();
        assert_eq!((written.config_version, written.bar_layout.version), (7, 6));
        let _ = fs::remove_dir_all(&dir);
    }

    // Matrix 11: unknown quick action value.
    #[test]
    fn matrix_unknown_quick_action_roundtrips_verbatim() {
        use aether_types::QuickActionPref;
        let text = V51_CUSTOM.replace("quick_action = \"lens\"", "quick_action = \"sparkles\"");
        let (cfg, _) = migrated(&text);
        assert_eq!(cfg.bar_layout.quick_action, QuickActionPref::Unknown("sparkles".into()));
        assert!(cfg.bar_layout.quick_action.is_auto());
        let (dir, mut store) = store_with("m11", &text);
        store.update(|c| c.bar_height = 30);
        store.flush(false).unwrap();
        let written = fs::read_to_string(dir.join("config.v3.toml")).unwrap();
        assert!(written.contains("quick_action = \"sparkles\""), "{written}");
        // A v5.0 pristine bar keeps the pref while it becomes v5.1.
        let v50 = V50_DEFAULT.replace("[bar_layout]", "[bar_layout]\nquick_action = \"notes\"");
        assert_eq!(migrated(&v50).0.bar_layout.quick_action, QuickActionPref::Notes);
        let _ = fs::remove_dir_all(&dir);
    }

    // Matrix 12: unknown and custom ids survive every path.
    #[test]
    fn matrix_unknown_and_custom_ids_survive() {
        use BarModuleId::*;
        let extra = [
            BarModuleConfig { id: Custom("weather".into()), zone: BarZone::Right, order: 90, ..Default::default() },
            BarModuleConfig { id: Unknown("from_v9".into()), zone: BarZone::Left, order: 5, ..Default::default() },
            BarModuleConfig { id: Unknown("center_v9".into()), zone: BarZone::Center, order: 50, visible: false, ..Default::default() },
        ];
        for (version, base) in [(0, BarLayoutConfig::v4_default()), (5, BarLayoutConfig::v5_0_default()), (6, BarLayoutConfig::v51_default())] {
            let mut cfg = Config { config_version: version, ..Config::default() };
            cfg.bar_layout = base;
            cfg.bar_layout.modules.extend(extra.iter().cloned());
            let (out, _) = migrated(&toml::to_string(&cfg).unwrap());
            for m in &extra {
                assert!(out.bar_layout.modules.contains(m), "v{version}: {:?}", m.id);
            }
            assert_eq!(out.bar_layout.version, 6);
            assert_eq!(out.bar_layout.modules.iter().filter(|m| m.id == QuickAction).count(), 1, "v{version}");
        }
    }

    #[test]
    fn set_equality_ignores_list_order_but_not_fields() {
        let v4 = BarLayoutConfig::v4_default();
        let mut shuffled = v4.clone();
        shuffled.modules.reverse();
        assert_eq!(classify_bar(&shuffled), BarShape::Pristine);
        let mut cfg = Config { config_version: 0, bar_layout: shuffled, ..Config::default() };
        migrate(&mut cfg, None);
        assert_eq!(cfg.bar_layout, BarLayoutConfig::v51_default());
        let mut edited = v4.clone();
        edited.modules[3].priority = 99;
        assert_ne!(classify_bar(&edited), BarShape::Pristine);
        let mut dup = v4.clone();
        dup.modules[0] = dup.modules[1].clone();
        assert!(!same_modules(&dup.modules, &v4.modules));
    }
}
