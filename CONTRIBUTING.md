# Contributing to AetherShell

Thanks for helping. AetherShell is a native Windows 11 shell written in Rust on Win32 + software
Direct2D. Small, focused PRs with tests are the easiest to review.

## Workspace architecture

| Crate | Role |
|---|---|
| `aether-types` | Shared config model, theme palettes, metrics and launcher data types |
| `aether-config` | Atomic, comment-preserving `config.v3.toml` persistence, legacy import, presets |
| `aether-ui` | Direct2D / DirectWrite / ULW UI core: widgets, shadows, icons, motion, layout |
| `aether-shell` | The `aether-shell.exe` binary: bar, Control Center, Today, Dock, App Menu, launcher, hubs, Settings |
| `aether-launcher` | Launcher engine: calculator, apps, commands, files, clipboard history, FX, translate |
| `aether-lens` | Screen Lens, color picker, OCR and pin roles (in-process in `aether-shell.exe`) |
| `aether-system` | System telemetry, screenshots, productivity and window control |
| `aether-audio` | Core Audio device and per-app mixer, media session control |
| `aether-games` | Game discovery (stores, Kuro / Perfect World, Unreal / Unity / GDK / publisher heuristics), direct launch (`launch::plan_launch` / `execute`: game exe, `RunAsInvoker`, opt-in admin tasks, launcher fallback), frame-pacing stats, RTSS helpers |
| `aether-ai` | Opt-in multi-account AI usage / quota monitor |
| `aether-connectivity` | VPN, Bluetooth / USB device state, LocalSend peer discovery |
| `aether-files` | Native whole-PC file index (mmap base + live watcher overlay), terminal / file-manager launchers (File Pilot auto-detect, Explorer fallback), recents and favorites |
| `aether-wm` | Zero-injection DWM window styler, `Win+Alt` tiler and per-window actions |
| `aether-oleio` | Shared OLE file drag-out (`DoDragDrop`) and drop target (`IDropTarget`) |
| `aether-elevated` | Optional elevated RTSS helper (`aether-elevated.exe`); see [SECURITY.md](SECURITY.md) |

## Hard invariants

PRs that break any of these will not be merged. CI enforces the greppable ones.

- **Software Direct2D only** (`D2D1_RENDER_TARGET_TYPE_SOFTWARE`). The UI process loads **zero** GPU
  driver DLLs (`amd*`, `ati*`, `nv*`, `ig*`). No `timeBeginPeriod`. The release PE-import gate
  (`crates/aether-shell/tests/pe_imports.rs`) additionally bans `mf*`, `evr`, `dxgi`, `d3d*`,
  `dcomp`, `opengl32`, `windowscodecs` and `avrt` (pre-existing `dxva2.dll` for DDC/CI brightness is
  allowed; WIC and `IDesktopWallpaper` go through `CoCreateInstance` with zero flat WIC imports).
- **No circles, ellipses, arcs or ring gauges.** Every rounded rect clamps
  `radius <= 0.4 * min(w, h)`. Use squircles / rounded rects.
- **Performance:** ULW 880x640 redraw latency `p99 <= 4.0 ms` (also on the 200% DPI dirty path);
  idle CPU stays well under 1%.
- **Frozen palettes:** `TokyoNight` and `PureOled` are never changed. Use palette tokens, never
  literal colors. Exercise all eleven themes, including Hearth with and without scenery, light Snow and dark Glacier. Use the cached
  `DesignTokens` for paint and `Config::theme_palette()` for other accent-aware surfaces.
- **Display settings** — route gestures on the selected monitor and keep
  `hot_corners.saved_overrides` and `hot_corners.saved_shared` inactive until explicitly restored.
  Test persistence of `appearance.winter_scene`, custom accents, `clock_date`, `twelve_hour_clock`, `dock.pinned_only` and
  `dock.magnification_pct`. See [native display and appearance checks](docs/design/displays.md).
- **OS replacements are OFF by default:** `replace_win_key`, `replace_win_s`, `taskbar_mode`,
  `dock.enabled`, `hot_corners.enabled`, `win_n_button`, `clipboard_disk_cache`, `desktop.alt_tab`,
  `desktop.keep_in_reach`, `shell.*`, `wm.*` and `apps.*`. A fresh install must leave Windows behaving exactly as before.
- **No global `VK_TAB` bindings**, with one exception: `desktop.alt_tab` (off by default) gives Alt+Tab
  and Alt+Shift+Tab to the window switcher. Win+Tab, Ctrl+Tab and Ctrl+Alt+Tab always belong to Windows.
- **Host / taskbar guard confinement:** `NtSuspendProcess` / `NtResumeProcess` appear only in
  `crates/aether-system/src/host_freeze.rs` (`NEVER` list skips `ShellExperienceHost`, `explorer`,
  etc.), `TerminateProcess` never sits near shell host names, and `EnableWindow` is confined to
  `crates/aether-shell/src/shell_guard/`.
- **Config safety:** never overwrite legacy `%APPDATA%\AetherShell\config.toml`; never overwrite an
  unparseable `config.v3.toml` (keep it, warn, run on defaults).
- **No personal data in the repo:** no user names, home paths or machine-specific scripts.
- **No `ms-screenclip:`** anywhere in `crates/`; captures stay in-process.
- **Policy is read-only:** `aether-system/src/policy.rs` never calls `RegSet*` / `RegDelete*` /
  `RegCreateKey*`.
- **Retained painting:** `RetainedSurface`, the bar and Settings present dirty rects and never call
  `UpdateLayeredWindow*`.
- **Taskbar journal:** `%LOCALAPPDATA%\AetherShell\taskbar-journal.json` keeps its name; schema
  changes are additive only (`tray_lock` and `frozen` in v6.0), so older builds can still restore it.
- **Every OS change is undone by its owner:** a new switch joins `OsSurfaceState` (capture, compare,
  apply, all-off). The previous state is on disk before the first change. Window styles are recorded in
  `%LOCALAPPDATA%\AetherShell\styled-windows.json` and put back only where our value is still set.
- **No false success:** `--restore-windows` and `--preset` wait for an answer with their own request id
  and exit `0` only when the desktop is verified and the config is saved (`roles::exit`).
- **No built-in file explorer, photo editor or media player:** folders, Reveal and the Recycle Bin
  go to the configured file manager (`aether_files::open_in_file_manager`: `auto` = File Pilot when
  installed, else Explorer); files open with their Windows default handler (`ShellExecuteW` "open",
  path as its own argument). Shortcuts and `shell:AppsFolder` items use no verb at all
  (`aether_types::opens_without_verb`): with "open" Windows leaks registry handles on every launch. Never register default apps or write `UserChoice`.
- **Readable by assistive tools:** each surface publishes its texts and hit targets through
  `aether_ui::uia` after a paint. A new hit target needs drawn text or a name in its `describe` function
  (`*_name_for_a_screen_reader` tests). An invoke is a click, never a second code path.
- **Config tolerance:** keys of removed features stay loadable (no `deny_unknown_fields`; retired
  bar modules round-trip as `BarModuleId::Unknown`) and never make `config.v3.toml` unparseable.

UI changes must also follow [`.claude/skills/apple-craft/SKILL.md`](.claude/skills/apple-craft/SKILL.md)
(elevation levels, radii, type scale, spacing, disclosure, motion).

## Build and test

Requirements: Windows 11, Rust stable (MSVC toolchain).

```powershell
cargo check --workspace --all-targets --locked
cargo test --workspace --locked
cargo test --release -p aether-shell --test pe_imports --locked
cargo build --release --locked
.\target\release\aether-shell.exe
```

When building several worktrees in parallel, give each its own target dir:

```powershell
$env:CARGO_TARGET_DIR = "$env:USERPROFILE\.cargo-targets\my-branch"
```

Useful runtime flags: `aether-shell.exe --restore-windows` (alias `--restore-taskbar`: restore the
taskbar and turn every OS replacement off), `--preset full-shell|companion`, `--probe-tray` (dump
the tray's UIA elements), `--reset-appearance`.

The file index has a release latency gate (3 M synthetic entries, `p99 < 10 ms`) and an opt-in,
read-only measurement on the local drives (crawls into a temp folder):

```powershell
cargo test --release -p aether-files --locked -- --nocapture query_latency_three_million
cargo test --release -p aether-files --locked -- --ignored --nocapture query_classes
cargo test --release -p aether-files --locked -- --ignored --nocapture real_drives
```

Release checks and packaging (see the [test list](docs/quality/tests.md) and the [release plan](docs/release-plan.md)):

| Script | Does |
|---|---|
| `scripts\Test-Release.ps1` | Every check that needs no installed shell, timing gates three times in a row, logs in `target\release-checks` |
| `scripts\Test-InstallScripts.ps1` | Setup, upgrade, interrupted copy, rollback, repair and removal in a sandbox |
| `scripts\New-Package.ps1` / `Test-Package.ps1` | Builds the release archive / checks the extracted archive |

The workspace version in `Cargo.toml` is the only version: `crates/aether-shell/build.rs` writes it into both
executables, and the package script refuses a tag that differs.

After installing a build (`scripts\Install-AetherShell.ps1`), `scripts\Verify-AetherShell-Live.ps1`
checks integrity level, GPU DLLs, memory and handle budgets on the live process; add `-IdleCpu`
(optionally `-IdleSeconds 120`) to check average idle CPU stays `<= 0.5%` of one logical CPU.

## PR checklist

- [ ] `cargo check --workspace --all-targets --locked`: 0 errors, 0 warnings
- [ ] `cargo test --workspace --locked`: 0 failed; new logic has unit tests
- [ ] `cargo test --release -p aether-shell --test pe_imports --locked`: `aether-shell.exe` imports only allowed DLLs
- [ ] No circle / ellipse / arc APIs; radii clamped
- [ ] No new `timeBeginPeriod`, DXGI, DComp, flat WIC, or GPU render targets; no Media Foundation / AVRT
- [ ] Process suspend only in `host_freeze.rs`; `EnableWindow` only in `shell_guard/`
- [ ] New OS-level behaviour is opt-in and reversible
- [ ] No global `VK_TAB` binding besides the opt-in `desktop.alt_tab`
- [ ] No `ms-screenclip:`; no registry writes in `policy.rs`; taskbar journal changes are additive
- [ ] `cargo test -p aether-ui --release --locked -- --test-threads=1`: redraw p99 `<= 4.0 ms`
- [ ] UI follows the apple-craft rules; checked at 100/150/200% DPI and across all themes
- [ ] No personal paths, names or credentials; no new network calls without docs in the README
      privacy section
- [ ] README / CONTRIBUTING updated if behaviour, hotkeys or config keys changed

By contributing you agree that your contributions are licensed under the [MIT License](LICENSE).
