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
| `aether-media` | Media library: screenshots, OBS recordings/replays, downloads, conversion |
| `aether-games` | Game discovery (Steam / Epic / HoYoPlay), frame-pacing stats, RTSS helpers |
| `aether-obs` | OBS Studio WebSocket v5 controller and input overlay poller |
| `aether-ai` | Opt-in multi-account AI usage / quota monitor |
| `aether-schedule` | Shift schedule manager (manual entries and ICS feeds) |
| `aether-connectivity` | VPN, Bluetooth / USB device state, LocalSend peer discovery |
| `aether-files` | Everything IPC search, terminal / file-manager launchers, recents and favorites |
| `aether-explorer` | Aether Files (`--files`): multi-tab native explorer, Everything / `walkdir` search, `IFileOperation` ops with undo, preview |
| `aether-imaging` | UI-free imaging backend: WIC decode (via `CoCreateInstance`), EXIF, mip pyramid, non-destructive edits, metadata-free encoders |
| `aether-photos` | Aether Photos (`--photos <path> [--edit]`): viewer and editor on top of `aether-imaging` |
| `aether-video` | Aether Video (`--video <file>`, one process per window): Media Foundation Source Reader + WASAPI player; MF and AVRT load only at runtime (`mf_dyn`) |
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
- **Media Foundation / AVRT only through `mf_dyn` (v6.0-M3):** `mfplat`, `mfreadwrite` and `avrt`
  are loaded at runtime by `crates/aether-video/src/mf_dyn.rs`. CI fails on any `MF*(`,
  `AvSetMmThreadCharacteristics*(` or `AvRevertMmThreadCharacteristics(` call outside that file;
  everything else uses the `aether_video::player` facade, so `aether-shell.exe` imports none of them.
- **No circles, ellipses, arcs or ring gauges.** Every rounded rect clamps
  `radius <= 0.4 * min(w, h)`. Use squircles / rounded rects.
- **Performance:** ULW 880x640 redraw latency `p99 <= 4.0 ms` (also on the 200% DPI dirty path);
  Aether Video's 1920x1080 picture + HUD present `p99 <= 8.0 ms`; idle CPU stays well under 1%
  (a paused video with its HUD hidden runs at 0 Hz).
- **Frozen palettes:** `TokyoNight` and `PureOled` are never changed. Use palette tokens, never
  literal colors.
- **OS replacements are OFF by default:** `replace_win_key`, `replace_win_s`, `taskbar_mode`,
  `dock.enabled`, `hot_corners.enabled`, `win_n_button`, `clipboard_disk_cache`, `shell.*`, `wm.*`
  and `apps.*`. A fresh install must leave Windows behaving exactly as before.
- **No global `VK_TAB` bindings.** Alt+Tab, Win+Tab and Alt+F4 always belong to Windows.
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
- **App roles (v6.0-M2/M3):** `--files` / `--photos` / `--video` run as separate `aether-shell.exe` processes in a
  memory-capped job (the `JobHandle` must live until exit), forward to a running host with
  `WM_COPYDATA`, and take paths as separate OS arguments (`launch_role`, never a shell string).
  Aether Video is one process per window (no forwarding). AetherShell routes folders, the Recycle
  Bin, images and videos to them only with `apps.files_internal`
  and `Win+E` only with `apps.files_win_e` (both off by default; Full Shell turns them on).
  Default-app registration (`aether_system::assoc`) is HKCU-only, opt-in and never writes `UserChoice`.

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
the tray's UIA elements), `--reset-appearance`, `--files [path] [--select <file>] [--recycle-bin]`,
`--photos <image> [--edit]`, `--video <file>`.

M2/M3 performance and golden-export gates run in release (the Aether Video bench renders a
1920x1080 `Player::test_pattern` picture with HUD and subtitles through the real retained path and
fails above `p99 = 8.0 ms` or if any GPU driver DLL is loaded):

```powershell
cargo test --release -p aether-explorer -p aether-imaging -p aether-photos --locked -- --nocapture
cargo test --release -p aether-video --locked -- --nocapture
```

After installing a build (`scripts\Install-AetherShell.ps1`), `scripts\Verify-AetherShell-Live.ps1`
checks integrity level, GPU DLLs, memory and handle budgets on the live process; add `-IdleCpu`
(optionally `-IdleSeconds 120`) to check average idle CPU stays `<= 0.5%` of one logical CPU.

## PR checklist

- [ ] `cargo check --workspace --all-targets --locked`: 0 errors, 0 warnings
- [ ] `cargo test --workspace --locked`: 0 failed; new logic has unit tests
- [ ] `cargo test --release -p aether-shell --test pe_imports --locked`: `aether-shell.exe` imports only allowed DLLs
- [ ] No circle / ellipse / arc APIs; radii clamped
- [ ] No new `timeBeginPeriod`, DXGI, DComp, flat WIC, or GPU render targets; MF / AVRT only via `aether_video::mf_dyn`
- [ ] Process suspend only in `host_freeze.rs`; `EnableWindow` only in `shell_guard/`
- [ ] New OS-level behaviour is opt-in and reversible
- [ ] No global `VK_TAB` binding
- [ ] No `ms-screenclip:`; no registry writes in `policy.rs`; taskbar journal changes are additive
- [ ] `cargo test -p aether-ui --release --locked -- --test-threads=1`: redraw p99 `<= 4.0 ms`
- [ ] `cargo test --release -p aether-video --locked -- --nocapture`: 1080p present p99 `<= 8.0 ms`
- [ ] UI follows the apple-craft rules; checked at 100/150/200% DPI and across all themes
- [ ] No personal paths, names or credentials; no new network calls without docs in the README
      privacy section
- [ ] README / CONTRIBUTING updated if behaviour, hotkeys or config keys changed

By contributing you agree that your contributions are licensed under the [MIT License](LICENSE).
