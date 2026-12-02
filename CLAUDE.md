# AetherShell Project Rules

- Full architecture, build commands and PR checklist: `CONTRIBUTING.md`.
- Read `.claude/skills/apple-craft/SKILL.md` before changing any UI, surface, radius, color, or interaction in `aether-ui` or `aether-shell`.
- Hard invariants:
  - Software Direct2D ONLY (`D2D1_RENDER_TARGET_TYPE_SOFTWARE`); 0 `amd*`/`ati*`/`nv*`/`ig*` GPU DLLs in the UI process; no `timeBeginPeriod`.
  - Zero circles, ellipses, arcs, or ring gauges; clamp radii `<= 0.4 * min(w, h)`.
  - ULW 880x640 redraw latency `p99 <= 4.0 ms`.
  - Keep `TokyoNight` and `PureOled` palettes untouched; keep all OS replacements (`replace_win_key`, `replace_win_s`, `taskbar_mode`, `dock.enabled`, `hot_corners.enabled`, `win_n_button`, `clipboard_disk_cache`) OFF by default.
  - Zero global `VK_TAB` bindings.
  - Never overwrite legacy `%APPDATA%\AetherShell\config.toml`; never overwrite unparseable `config.v3.toml`.
  - No personal names, home paths or machine-specific scripts in the repo (CI PII guard).
- Environment: Windows 11 + PowerShell 5.1 (no `&&`, no `rg`). Use isolated `CARGO_TARGET_DIR` per parallel worktree build.
- Responses: concise, factual, cite only directly observed files, symbols, and post-edit verification results.
