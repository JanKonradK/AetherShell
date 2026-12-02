//! Atomic, comment-preserving configuration persistence (`config.v3.toml`) with one-way legacy
//! import from `config.toml`, write debounce, mtime conflict checks, and cross-process locking.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use aether_types::{
    AppRef, BarDisplayMode, BarLayoutConfig, BarModuleConfig, BarModuleId, BarZone, Config, OsSurfaceState, PresetId,
    PresetPlan, TaskbarMode, BAR_LAYOUT_VERSION,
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
pub const CONFIG_VERSION: u32 = 5;
const _: () = assert!(CONFIG_VERSION == aether_types::CONFIG_VERSION);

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

/// One-shot copy of a pre-v5 `config.v3.toml`, taken before the first v5 write.
pub fn pre_v5_path() -> PathBuf {
    pre_v5_path_for(&v3_path())
}

fn pre_v5_path_for(v3: &Path) -> PathBuf {
    let name = v3.file_name().and_then(|n| n.to_str()).unwrap_or("config.v3.toml");
    v3.with_file_name(format!("{name}.pre-v5"))
}

/// Crash-safe marker of a desktop preset being applied (see [`write_pending`]).
pub fn pending_path() -> PathBuf {
    app_dir().join("preset_pending.toml")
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
    /// The file predates v5 and was migrated in memory (see [`migrate_v4_to_v5`]).
    pub migrated_to_v5: bool,
}

/// Reads configuration without writing or modifying any file on disk.
/// Never overwrites an unparseable config file.
pub fn load_readonly() -> LoadReport {
    load_readonly_from(&v3_path(), &legacy_path())
}

pub fn load_readonly_from(v3: &Path, legacy: &Path) -> LoadReport {
    if v3.exists() {
        return read_one(v3, false);
    }
    if legacy.exists() {
        return read_one(legacy, true);
    }
    LoadReport {
        config: Config::default(),
        source_path: None,
        imported_from_legacy: false,
        unparseable_file: None,
        raw_text: None,
        mtime: None,
        migrated_to_v5: false,
    }
}

fn read_one(path: &Path, is_legacy: bool) -> LoadReport {
    let mtime = file_mtime(path);
    match fs::read_to_string(path) {
        Ok(raw) => match toml::from_str::<Config>(&raw) {
            Ok(mut cfg) => {
                let doc = raw.parse::<DocumentMut>().ok();
                migrate_defaults(&mut cfg, doc.as_ref());
                let migrated_to_v5 = cfg.config_version < CONFIG_VERSION;
                if migrated_to_v5 {
                    migrate_v4_to_v5(&mut cfg, doc.as_ref());
                }
                clamp_config(&mut cfg);
                LoadReport {
                    config: cfg,
                    source_path: Some(path.to_path_buf()),
                    imported_from_legacy: is_legacy,
                    unparseable_file: None,
                    raw_text: Some(raw),
                    mtime,
                    migrated_to_v5,
                }
            }
            Err(_) => LoadReport {
                config: Config::default(),
                source_path: Some(path.to_path_buf()),
                imported_from_legacy: false,
                unparseable_file: Some(path.to_path_buf()),
                raw_text: None,
                mtime,
                migrated_to_v5: false,
            },
        },
        Err(_) => LoadReport {
            config: Config::default(),
            source_path: Some(path.to_path_buf()),
            imported_from_legacy: false,
            unparseable_file: Some(path.to_path_buf()),
            raw_text: None,
            mtime,
            migrated_to_v5: false,
        },
    }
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

/// Upgrades a pre-v5 config in memory. Pure: no I/O, never enables an OS replacement flag.
///
/// - An untouched v4 bar becomes [`BarLayoutConfig::v5_default`]; a customized one keeps every
///   module and gains `AppTitle` (after the launcher) and `StatusCluster` (before the clock).
/// - `[app_menu] pinned` is seeded from `pinned_apps` unless the file sets it explicitly.
pub fn migrate_v4_to_v5(cfg: &mut Config, doc: Option<&DocumentMut>) {
    if cfg.bar_layout.version < BAR_LAYOUT_VERSION {
        if cfg.bar_layout.modules == BarLayoutConfig::v4_default().modules {
            cfg.bar_layout = BarLayoutConfig::v5_default();
        } else {
            insert_v5_modules(&mut cfg.bar_layout);
            cfg.bar_layout.version = BAR_LAYOUT_VERSION;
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
    cfg.config_version = cfg.config_version.max(CONFIG_VERSION);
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
pub fn preset_plan(id: PresetId, cfg: &Config) -> PresetPlan {
    let before = OsSurfaceState::from_config(cfg);
    let keep = OsSurfaceState { clipboard_disk_cache: before.clipboard_disk_cache, ..OsSurfaceState::default() };
    let after = match id {
        // Every OS replacement off; the clipboard privacy choice is not a replacement.
        PresetId::Companion => keep,
        // Full shell: AetherShell replaces the taskbar, Start (Win) and Search (Win+S).
        PresetId::CleanDesktop => OsSurfaceState {
            taskbar_mode: TaskbarMode::Replace,
            dock_enabled: true,
            replace_win_key: true,
            replace_win_s: true,
            ..before.clone()
        },
        // Gamer only rearranges bar modules (Settings UI); it never touches the OS taskbar or hooks.
        PresetId::Gamer => before.clone(),
    };
    let changes = before.diff(&after);
    PresetPlan { preset: id, before, after, changes }
}

/// Atomically records `plan` as in flight; remove with [`clear_pending`] once applied.
pub fn write_pending(plan: &PresetPlan) -> Result<(), String> {
    write_pending_at(&pending_path(), plan)
}

/// The preset that was being applied when the shell last stopped, if any.
pub fn read_pending() -> Option<PresetPlan> {
    read_pending_at(&pending_path())
}

pub fn clear_pending() -> Result<(), String> {
    clear_pending_at(&pending_path())
}

pub fn write_pending_at(path: &Path, plan: &PresetPlan) -> Result<(), String> {
    let text = toml::to_string(plan).map_err(|e| format!("serialize preset plan: {e}"))?;
    toml::from_str::<PresetPlan>(&text).map_err(|e| format!("self-check preset plan: {e}"))?;
    let parent = path.parent().ok_or_else(|| "pending path has no parent".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
    let written = File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all()))
        .map_err(|e| format!("write {}: {e}", tmp.display()))
        .and_then(|_| move_file_atomic(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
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
    /// The file on disk predates v5: copy it to `*.pre-v5` before the first write.
    pre_v5_backup: bool,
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
            pre_v5_backup: false,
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
            pre_v5_backup: rep.migrated_to_v5 && v3.exists(),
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
            merge_tables(self.doc.as_table_mut(), fresh.as_table());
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
        self.pre_v5_backup |= rep.migrated_to_v5 && self.v3.exists();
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
        let _lock = ConfigFileLock::acquire();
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
        if self.pre_v5_backup {
            backup_pre_v5(&self.v3)?;
            self.pre_v5_backup = false;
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
    let _lock = ConfigFileLock::acquire();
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

/// Copies a pre-v5 `v3` once; an existing backup is never replaced.
fn backup_pre_v5(v3: &Path) -> Result<(), String> {
    let dst = pre_v5_path_for(v3);
    if !v3.exists() || dst.exists() {
        return Ok(());
    }
    fs::copy(v3, &dst).map(|_| ()).map_err(|e| format!("pre-v5 backup {}: {e}", dst.display()))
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

/// Merges generated struct values into `dst` while keeping comments, formatting, and unknown keys.
fn merge_tables(dst: &mut Table, src: &Table) {
    for (k, v) in src.iter() {
        match (dst.get_mut(k), v) {
            (Some(Item::Table(dt)), Item::Table(st)) => merge_tables(dt, st),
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
    // Remove deleted keys only if they were known config fields? No: leave unknown keys intact!
    // Wait: if an optional field became None in `src`, `toml::to_string_pretty` omits it!
    // Only remove keys that ARE present in a full default/known list? Actually for Vecs/primitives
    // toml always emits them; only `Option<T>` becomes absent. Keep unknown keys safely!
}

fn atomic_write_with_backup(target: &Path, backup: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target.parent().ok_or_else(|| "config path has no parent".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("create config dir: {e}"))?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.v3.toml");
    let tmp = parent.join(format!("{name}.{pid}.{seq}.tmp"));

    {
        let mut f = File::create(&tmp).map_err(|e| format!("create temp {}: {e}", tmp.display()))?;
        f.write_all(bytes).map_err(|e| format!("write temp: {e}"))?;
        f.sync_all().map_err(|e| format!("sync temp: {e}"))?;
    }

    let res = if target.exists() {
        replace_file_atomic(target, &tmp, backup)
    } else {
        move_file_atomic(&tmp, target)
    };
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
    use aether_types::ThemeName;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("aether-cfg-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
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
        assert_eq!(cfg.bar_layout, BarLayoutConfig::v5_default());
        assert_eq!(cfg.config_version, CONFIG_VERSION);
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
        assert_eq!(l.version, BAR_LAYOUT_VERSION);
        assert_eq!(l.modules.len(), bar.modules.len() + 2);
        assert!(bar.modules.iter().all(|m| l.modules.contains(m)), "nothing dropped or edited");
        assert_eq!(ids(l, BarZone::Left)[..3], [Unknown("from_v9".into()), Launcher, AppTitle]);
        let right = ids(l, BarZone::Right);
        let sc = right.iter().position(|i| *i == StatusCluster).unwrap();
        assert_eq!(right[sc + 1], Clock);
        // No launcher / clock: AppTitle leads the left zone, StatusCluster trails the right one.
        let mut bare = BarLayoutConfig { version: 0, modules: vec![BarModuleConfig { id: Obs, zone: BarZone::Right, order: 20, ..Default::default() }] };
        let mut c2 = Config { bar_layout: bare.clone(), config_version: 0, ..Config::default() };
        migrate_v4_to_v5(&mut c2, None);
        bare.modules = c2.bar_layout.modules.clone();
        assert_eq!(ids(&bare, BarZone::Left), [AppTitle]);
        assert_eq!(ids(&bare, BarZone::Right), [Obs, StatusCluster]);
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
        let pre = pre_v5_path_for(&v3);
        assert_eq!(store.config().config_version, CONFIG_VERSION);
        assert!(!pre.exists(), "loading alone writes nothing");
        store.update(|c| c.bar_height = 30);
        assert_eq!(store.flush(false).unwrap(), FlushStatus::Written);
        assert_eq!(fs::read_to_string(&pre).unwrap(), AUTHOR);
        let written = fs::read_to_string(&v3).unwrap();
        assert!(written.contains("config_version = 5") && written.contains("app_title"), "{written}");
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
        assert!(!pre_v5_path_for(&v3).exists());
        let _ = fs::remove_dir_all(&dir);

        // Unparseable v3: no backup, no write.
        let (dir, mut store) = store_with("prev5-bad", "theme = [broken");
        store.update(|c| c.bar_height = 30);
        assert_eq!(store.flush(false).unwrap(), FlushStatus::SkippedUnparseable);
        assert_eq!(fs::read_to_string(dir.join("config.v3.toml")).unwrap(), "theme = [broken");
        assert!(!pre_v5_path_for(&dir.join("config.v3.toml")).exists());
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
}
