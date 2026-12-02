# AetherShell

A native Windows 11 desktop shell — status bar, Control Center, Today popover, macOS-style Dock, App Menu, Spotlight launcher, Hub panels, Screen Lens, and Settings — written in Rust on Win32 + software Direct2D + DirectWrite.

No Electron, no WebView2, no GPU driver DLLs loaded into the UI process, and < 1% idle CPU.

## Highlights

- **Display-refresh-synced motion engine**: Driven by `DwmGetCompositionTimingInfo` and a high-resolution waitable timer (`0` `timeBeginPeriod`, `0` DXGI/DirectComposition, `0 Hz` when idle), with analytic springs, transform-only window reveals (`p99 < 0.3 ms`), dirty-rect partial ULW redraws (`p99 < 4.0 ms` even at 200% DPI), smooth pixel scrolling, and automatic suspension on lock, display-off, or fullscreen games.
- **Calm Top Bar**: Clean macOS-inspired layout — vector Aether mark and active app title on the left, clock and borderless live status island in the center, contextual pills (`Gaming`, `OBS`, `Captures`, `Tray peek`) that hide when idle, and a unified status cluster on the right.
- **Native Control Center & Today Popovers**:
  - **Control Center** (`344` DIP bento popover): Wi-Fi / Ethernet, Bluetooth, VPN, LocalSend, Aether Quiet mode (plus read-only Windows Do Not Disturb status), Screen Lens trigger, Sound device switcher + volume + collapsible per-app mixer, Display brightness (WMI + DDC/CI, hidden when unsupported, disabled in games) + Night Light link, real SMTC Now Playing with 64×64 album art and transport controls, system telemetry footer, battery indicator on laptops, Settings, and Power menu.
  - **Today** (`344` DIP popover from the clock): date header, upcoming schedule events, Pomodoro timer, quick notes, and direct access to Windows Notification Center (also available via right-click on the clock).
- **App Menu & Spotlight Launcher** (`720×560` unified surface):
  - **App Menu**: 6×3 Pinned apps grid (up to 18 pins, drag-to-reorder), Recent apps, A–Z All Apps list with sticky headers and packaged Microsoft Store / MSIX app discovery via `FOLDERID_AppsFolder`, clean user/Windows Settings/Aether Settings/Power footer with native Win32 power APIs and confirmation scrims.
  - **Spotlight**: instant search across apps, commands, files (Everything IPC), clipboard history (`Tab` / `Alt+Shift+V`), snippets, emoji, calculator, currency conversion, translation, and Windows `ms-settings:` deep links.
- **Dock v5**: Supports **Bottom**, **Left**, and **Right** edges with fixed-capacity ULW canvas + baked 9-slice shadow, identity-keyed slot springs, in-canvas gliding label pill, dark-icon backing plates, running indicators + `HSHELL_FLASH` attention highlights, Apps trigger, Downloads and Screenshots stacks (Screenshots auto-hides when empty), native Recycle Bin tile, pointer-capture drag-to-reorder / drag-off-to-unpin, external `IDropTarget` drops (pin `.exe`/`.lnk`, open-with, recycle on Trash), multi-window picker + scroll cycling, auto-hide edge reveal with fullscreen game concealment, and full keyboard navigation.
- **Streamlined Hub & Settings**: 6-tab ULW Hub (**Media**, **Files**, **Gaming**, **OBS**, **Schedule**, **AI**, plus **Metrics** from Control Center) and Settings with **Quick setup** presets (**Companion**, **Clean desktop**, **Gamer**), live mini Top Bar preview, Bar composer, and 8 themes (`Slate` default, `Obsidian`, `Catppuccin`, `Nord`, `TokyoNight`, `PureOled`, and more).
- **Screen Lens**: Region capture with OCR, color picker, pin-to-screen, and instant visual search running in-process inside `aether-shell.exe`.

## Safe Defaults vs. Clean Desktop Mode

On a fresh install, **every OS-level replacement is OFF by default**:

- `replace_win_key`, `replace_win_s`, `taskbar_mode`, `dock.enabled`, `hot_corners.enabled`, `win_n_button`, and `clipboard_disk_cache` all default to disabled / untouched.
- AetherShell runs strictly at **Medium integrity** (`TokenIsElevated = 0`) and never kills `explorer.exe` or modifies `Winlogon\Shell`.

When you are ready to hide the Windows taskbar and replace the Start Menu with AetherShell, open **Settings → Quick setup** and choose **Clean desktop**:

1. Reviews every exact change before applying (`taskbar_mode = Replace`, Dock on, Win key → App Menu, Win+S → Search).
2. Snapshots your real Windows taskbar state (`ABM_GETSTATE`, tray visibility) atomically to disk before changing anything.
3. Runs a **10-second Keep / Revert countdown** and automatically rolls back on the next launch if unconfirmed or interrupted.
4. Always provides **Restore Windows taskbar** in the Top Bar right-click menu, tray menu, a Start Menu recovery shortcut (`AetherShell — Restore Windows`), and the CLI flag `aether-shell.exe --restore-taskbar`.

## Requirements

- **Windows 11** (64-bit)
- **Rust stable (MSVC)** if building from source
- **Optional integrations** (all auto-detected and hidden cleanly when absent):
  - [RivaTuner Statistics Server (RTSS)](https://www.guru3d.com/download/rtss-rivatuner-statistics-server-download/) for FPS / 1% low / frametime telemetry and live caps
  - [OBS Studio](https://obsproject.com/) (WebSocket v5) for recording and replay buffer control
  - [Everything](https://www.voidtools.com/) for instant file search
  - [LocalSend](https://localsend.org/) for LAN file sharing

## Install, Build & Uninstall

### From a GitHub Release

Download `AetherShell-<version>-win64.zip`, extract it, and run:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\Install-AetherShell.ps1
```

Optional installer flags:

- `-NoAutostart` — do not add an `HKCU\...\Run` logon entry
- `-NoLaunch` — install without starting immediately
- `-Rollback` — restore the previous installed binary from `.prev`
- `-IncludeElevated -RegisterElevatedTask` (from an elevated PowerShell) — install the optional RTSS elevated helper; see [SECURITY.md](SECURITY.md)

> **Note on unsigned binaries:** Release binaries are currently unsigned, so Windows SmartScreen may show a warning on first run. Verify the SHA-256 checksums in `SHA256SUMS.txt` on the release page, or build directly from source.

### Build from Source

```powershell
cargo check --workspace --all-targets --locked
cargo test --workspace --locked
cargo build --release --workspace --locked
.\target\release\aether-shell.exe
```

Only one instance runs at a time (`Global\AetherShellSingleInstance`). Use `scripts\Install-AetherShell.ps1` after building to install to `%LOCALAPPDATA%\Programs\AetherShell`.

### Uninstall

```powershell
# Preview changes first
powershell -ExecutionPolicy Bypass -File .\scripts\Uninstall-AetherShell.ps1 -WhatIf

# Uninstall and restore Windows taskbar (keeps %APPDATA%\AetherShell config by default)
powershell -ExecutionPolicy Bypass -File .\scripts\Uninstall-AetherShell.ps1

# Optional flags: -RemoveElevated (admin), -PurgeConfig
```

## Hotkeys

| Keys | Action |
|---|---|
| `Alt+Space` | Toggle Spotlight launcher (configurable) |
| `Win` *(opt-in)* | Toggle App Menu (`replace_win_key`) |
| `Win+S` *(opt-in)* | Open Spotlight search (`replace_win_s`) |
| `Alt+Shift+V` | Open launcher in clipboard history mode |
| `Win+Alt+Left` / `Right` | Snap active window to left / right half |
| `Win+Alt+Up` / `Down` | Maximize / center active window |
| `Ctrl+Alt+M` | Move active window to the next monitor |
| `Ctrl+Alt+T` | Toggle always-on-top |
| `Ctrl+Alt+S` | Toggle Media (Captures) hub |
| `Ctrl+Alt+G` | Toggle Gaming hub |

- Global `VK_TAB` is never bound (`Alt+Tab`, `Win+Tab`, and `Alt+F4` always belong to Windows).
- AltGr combinations on international layouts are preserved.
- Any hotkey owned by another app is skipped cleanly without crashing.

## Configuration

Settings are stored in `%APPDATA%\AetherShell\config.v3.toml` using atomic, comment-preserving writes (`toml_edit`):

- Legacy `%APPDATA%\AetherShell\config.toml` is imported read-only and never overwritten.
- Before the first v5 schema write, a one-shot backup is saved to `config.v3.toml.pre-v5`.
- If `config.v3.toml` cannot be parsed, AetherShell warns you, leaves the file untouched on disk, and runs on safe defaults.
- Emergency flags: `aether-shell.exe --restore-taskbar`, `aether-shell.exe --reset-appearance`.

## Privacy & Optional Network Calls

AetherShell is local-first and makes **zero** telemetry or analytics requests. Optional features that contact external endpoints are documented transparently below:

- **Launcher currency (`FX`) & Translate**: Sends query text to public exchange-rate / translation web endpoints only when you explicitly type a currency conversion or translation query.
- **Schedule ICS feeds**: Fetches only calendar URLs you explicitly configure.
- **AI usage monitor (`aether-ai`)**: Opt-in (`ai_accounts` is empty by default). When configured, reads your local OAuth tokens and queries unofficial usage endpoints (`api.anthropic.com/api/oauth/usage`, `chatgpt.com/backend-api/wham/usage`); these unofficial endpoints may change at any time.
- **Clipboard disk cache**: Off by default (`clipboard_disk_cache = false`); clipboard history stays in memory unless you opt in.

## Optional Elevated Helper

Changing RTSS frame-rate caps writes under `Program Files (x86)`, which requires administrator privileges. The optional `aether-elevated.exe` helper exposes a strictly validated 5-operation RTSS-only named pipe so you do not see a UAC prompt on every cap change. AetherShell works completely without it. Please read [SECURITY.md](SECURITY.md) for the full threat model and same-session limitation before installing it.

## Optional Windows 11 Debloat Scripts

AetherShell never runs debloat scripts automatically. Running `> debloat` in the launcher only opens a preview (`-WhatIf`):

```powershell
# 1. Dry-run preview (no admin needed, makes zero changes)
powershell -ExecutionPolicy Bypass -File .\scripts\Debloat-Windows11.ps1 -WhatIf

# 2. Apply from an elevated PowerShell (backs up registry keys to %APPDATA%\AetherShell\backups\)
powershell -ExecutionPolicy Bypass -File .\scripts\Debloat-Windows11.ps1

# 3. Restore backed-up registry values
powershell -ExecutionPolicy Bypass -File .\scripts\Restore-Windows11.ps1 -WhatIf
powershell -ExecutionPolicy Bypass -File .\scripts\Restore-Windows11.ps1
```

Windows Defender, Windows Update, Game Mode, and Xbox services are never touched.

## Architecture

| Crate | Role |
|---|---|
| `aether-types` | Shared config model, theme palettes, metrics, and v5 contracts |
| `aether-config` | Atomic comment-preserving `config.v3.toml` store, v4→v5 migration, and presets |
| `aether-ui` | Software Direct2D / DirectWrite / ULW engine, refresh-synced pacer, springs, widgets, overlays |
| `aether-shell` | Main `aether-shell.exe`: Top Bar, Control Center, Today, Dock, App Menu, Spotlight, Hub, Settings |
| `aether-launcher` | App & `FOLDERID_AppsFolder` indexer, frecency, commands, calculator, clipboard, FX, translate |
| `aether-lens` | Screen Lens capture, OCR, color picker, pin-to-screen, and visual search |
| `aether-system` | Handle-free process census, D3DKMT GPU, RTSS SHM, brightness, power, recycle, screenshots, shell hooks |
| `aether-audio` | Core Audio device/session mixer and WinRT SMTC Now Playing watcher |
| `aether-media` | Media library indexing, thumbnails, and conversion workers |
| `aether-games` | Game discovery (Steam / Epic / HoYoPlay), frame-pacing & 1% / 0.1% lows, RTSS profiles |
| `aether-obs` | OBS Studio WebSocket v5 controller and input overlay poller |
| `aether-ai` | Opt-in multi-account AI remaining-quota monitor |
| `aether-schedule` | Shift & event schedule manager (manual + ICS) |
| `aether-connectivity` | WlanAPI Wi-Fi, WinRT Radios, VPN, Bluetooth/USB devices, and LocalSend peers |
| `aether-files` | Everything IPC search, file-manager/terminal launchers, recents, and favorites |
| `aether-elevated` | Optional elevated RTSS-only named-pipe helper (`aether-elevated.exe`) |

## Contributing & License

See [CONTRIBUTING.md](CONTRIBUTING.md) for hard architectural invariants, design rules, and PR checks.

Licensed under the [MIT License](LICENSE).
