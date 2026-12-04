# AetherShell Project Rules

- Full architecture, build commands and PR checklist: `CONTRIBUTING.md`.
- Read `.claude/skills/apple-craft/SKILL.md` before changing any UI, surface, radius, color, or interaction in `aether-ui` or `aether-shell`.
- Hard invariants:
  - Software Direct2D ONLY (`D2D1_RENDER_TARGET_TYPE_SOFTWARE`); 0 `amd*`/`ati*`/`nv*`/`ig*` GPU DLLs in the UI process; no `timeBeginPeriod`. Release PE import gate (`crates/aether-shell/tests/pe_imports.rs`) bans `mf*`/`evr`/`dxgi`/`d3d*`/`dcomp`/`opengl32`/`windowscodecs`/`avrt` and GPU driver prefixes (pre-existing `dxva2.dll` for DDC/CI allowed; WIC and `IDesktopWallpaper` use `CoCreateInstance`, 0 flat WIC imports).
  - Zero circles, ellipses, arcs, or ring gauges; clamp radii `<= 0.4 * min(w, h)`.
  - ULW 880x640 redraw latency `p99 <= 4.0 ms`.
  - Keep `TokyoNight` and `PureOled` palettes untouched; keep all OS replacements (`replace_win_key`, `replace_win_s`, `taskbar_mode`, `dock.enabled`, `hot_corners.enabled`, `win_n_button`, `clipboard_disk_cache`, `shell.*`, `wm.*`, `apps.*`) OFF by default.
  - Zero global `VK_TAB` bindings.
  - Never overwrite legacy `%APPDATA%\AetherShell\config.toml`; never overwrite unparseable `config.v3.toml`.
  - No personal names, home paths or machine-specific scripts in the repo (CI PII guard).
  - Zero `ms-screenclip:` URIs; `aether-system/src/policy.rs` is read-only (no `RegSet*`/`RegDelete*`/`RegCreateKey*`).
  - `NtSuspendProcess`/`NtResumeProcess` only in `crates/aether-system/src/host_freeze.rs`; 0 `TerminateProcess` near shell host names (`StartMenuExperienceHost`, `SearchHost`, `Widgets`, `WidgetService`, `ShellExperienceHost`); `EnableWindow` only under `crates/aether-shell/src/shell_guard/`.
  - `%LOCALAPPDATA%\AetherShell\taskbar-journal.json` keeps its name; schema changes are additive only.
  - Retained surfaces present via dirty rects; no `UpdateLayeredWindow` in `aether-ui/src/present.rs`, `bar_ui.rs` or `settings_ui/`.
- v5.1 seams: `aether_ui::present::RetainedSurface` + `dirty::DirtyTracker` (retained paint), `aether-shell/src/cmd_dirty.rs` (display-list diff), `aether_ui::overlay::OsdHost` (OSD), `win_key::ChordRouter` + `aether_types::ShellChord` (Full Shell chords, never `VK_TAB`), `quick_action::Engine` (`usage.json` decay scores), `dock::activate_index` (0-based, Win+1..9).
- v6.0-M1 seams: `confirm` (30 s single Keep/Revert session) + `confirm_banner` (topmost no-activate `RetainedSurface`), `shell_guard/{tray_lock,host_freeze,watchdog}`, `aether-wm` (zero-injection DWM window styler + `Win+Alt` tiler), `aether-oleio` (shared OLE drag/drop), `aether-ui::{chrome,dwm,text_input,motion::AuraBloom,widgets::{draw_luminous_aura,Breadcrumb,VirtualList,VirtualGrid}}`, `Cmd::BitmapLive` / `Cmd::GradStrokeRect`, `RetainedSurface::scroll`, 2-group System (`Win+I`) + AetherShell Settings (`settings_ui/system/`).
- Environment: Windows 11 + PowerShell 5.1 (no `&&`, no `rg`). Use isolated `CARGO_TARGET_DIR` per parallel worktree build.
- Responses: concise, factual, cite only directly observed files, symbols, and post-edit verification results.
