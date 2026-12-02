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
| `aether-elevated` | Optional elevated RTSS helper (`aether-elevated.exe`); see [SECURITY.md](SECURITY.md) |

## Hard invariants

PRs that break any of these will not be merged. CI enforces the greppable ones.

- **Software Direct2D only** (`D2D1_RENDER_TARGET_TYPE_SOFTWARE`). The UI process loads **zero** GPU
  driver DLLs (`amd*`, `ati*`, `nv*`, `ig*`). No DXGI, no DirectComposition, no `timeBeginPeriod`.
- **No circles, ellipses, arcs or ring gauges.** Every rounded rect clamps
  `radius <= 0.4 * min(w, h)`. Use squircles / rounded rects.
- **Performance:** ULW 880x640 redraw latency `p99 <= 4.0 ms` (also on the 200% DPI dirty path);
  idle CPU stays well under 1%.
- **Frozen palettes:** `TokyoNight` and `PureOled` are never changed. Use palette tokens, never
  literal colors.
- **OS replacements are OFF by default:** `replace_win_key`, `replace_win_s`, `taskbar_mode`,
  `dock.enabled`, `hot_corners.enabled`, `win_n_button`, `clipboard_disk_cache`. A fresh install must
  leave Windows behaving exactly as before.
- **No global `VK_TAB` bindings.** Alt+Tab, Win+Tab and Alt+F4 always belong to Windows.
- **Config safety:** never overwrite legacy `%APPDATA%\AetherShell\config.toml`; never overwrite an
  unparseable `config.v3.toml` (keep it, warn, run on defaults).
- **No personal data in the repo:** no user names, home paths or machine-specific scripts.

UI changes must also follow [`.claude/skills/apple-craft/SKILL.md`](.claude/skills/apple-craft/SKILL.md)
(elevation levels, radii, type scale, spacing, disclosure, motion).

## Build and test

Requirements: Windows 11, Rust stable (MSVC toolchain).

```powershell
cargo check --workspace --all-targets --locked
cargo test --workspace --locked
cargo build --release --locked
.\target\release\aether-shell.exe
```

When building several worktrees in parallel, give each its own target dir:

```powershell
$env:CARGO_TARGET_DIR = "$env:USERPROFILE\.cargo-targets\my-branch"
```

Useful runtime flags: `aether-shell.exe --restore-taskbar` (emergency taskbar recovery),
`--reset-appearance`.

After installing a build (`scripts\Install-AetherShell.ps1`), `scripts\Verify-AetherShell-Live.ps1`
checks integrity level, GPU DLLs, memory and handle budgets on the live process.

## PR checklist

- [ ] `cargo check --workspace --all-targets --locked`: 0 errors, 0 warnings
- [ ] `cargo test --workspace --locked`: 0 failed; new logic has unit tests
- [ ] No circle / ellipse / arc APIs; radii clamped
- [ ] No new `timeBeginPeriod`, DXGI, DComp or GPU render targets
- [ ] New OS-level behaviour is opt-in and reversible
- [ ] No global `VK_TAB` binding
- [ ] UI follows the apple-craft rules; checked at 100/150/200% DPI and across all themes
- [ ] No personal paths, names or credentials; no new network calls without docs in the README
      privacy section
- [ ] README / CONTRIBUTING updated if behaviour, hotkeys or config keys changed

By contributing you agree that your contributions are licensed under the [MIT License](LICENSE).
