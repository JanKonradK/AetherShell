# AetherShell

A native Windows 11 desktop shell — status bar, Control Center, Today popover, macOS-style Dock, App Menu, Spotlight launcher, Hub panels, Screen Lens, and Settings — written in Rust on Win32 + software Direct2D + DirectWrite.

No Electron, no WebView2, no GPU driver DLLs loaded into the UI process, and < 1% idle CPU.

## Highlights

- **Display-refresh-synced motion engine**: Driven by `DwmGetCompositionTimingInfo` and a high-resolution waitable timer (`0` `timeBeginPeriod`, `0` DXGI/DirectComposition, `0 Hz` when idle), with analytic springs, transform-only window reveals (`p99 < 0.3 ms`), dirty-rect partial ULW redraws (`p99 < 4.0 ms` even at 200% DPI), smooth pixel scrolling, and automatic suspension on lock, display-off, or fullscreen games.
- **Calm Top Bar**: Clean macOS-inspired layout — vector Aether mark and active app title on the left, clock and borderless live status island in the center, contextual pills (`Gaming`, `OBS`, `Captures`, `Tray peek`) that hide when idle, and a unified status cluster on the right.
  - **Multi-monitor**: `monitor = "all"` puts one bar on every display (each with its own DPI and retained surface); hot-plug, DPI changes and Explorer restarts reconcile the bars in place.
  - **Centerpiece + Adaptive Quick Action**: the center pill offers the one action you use most (Captures, Clipboard, Lens, Media, Notes…), or a fixed one you choose in **Settings → Top bar → Center action**. It changes at most once per 10 minutes and never under the pointer.
  - **Retained painting**: the bar and Settings paint only the dirty rect (`BeginPaint → render(rcPaint) → BitBlt → EndPaint`); `AETHER_OPAQUE_BAR=1` falls back to the previous full-frame path.
- **Native Control Center & Today Popovers**:
  - **Control Center** (`344` DIP bento popover): Wi-Fi / Ethernet, Bluetooth, VPN, LocalSend, Aether Quiet mode (plus read-only Windows Do Not Disturb status), Screen Lens trigger, Sound device switcher + volume + collapsible per-app mixer, Display brightness (WMI + DDC/CI, hidden when unsupported, disabled in games) + Night Light link, real SMTC Now Playing with 64×64 album art and transport controls, system telemetry footer, battery indicator on laptops, Settings, and Power menu.
  - **Today** (`344` DIP popover from the clock): date header, upcoming schedule events, Pomodoro timer, quick notes, and direct access to Windows Notification Center (also available via right-click on the clock).
- **App Menu, Spotlight & Window picker** (`720×560` unified surface with luminous boot & typing aura):
  - **App Menu**: opens on an App Drawer–style 5-column All apps icon grid (A–Z sticky headers, jump strip, 2D arrow keys), 6×3 Pinned apps grid (up to 18 pins, Shift+drag to reorder), Recent apps, drag anywhere to move the window, packaged Microsoft Store / MSIX app discovery via `FOLDERID_AppsFolder`, clean user/Windows Settings/Aether Settings/Power footer with native Win32 power APIs, confirmation scrims, and a **Windows Start…** escape hatch when Start is frozen.
  - **Spotlight**: instant search across apps, commands, files (Everything IPC), clipboard history (`Tab` / `Alt+Shift+V`), snippets, emoji, calculator, currency conversion, translation, and Windows `ms-settings:` deep links.
  - **Window picker** (`Win+W` in Full Shell): every open window, most recently used first (the Dock's MRU), filtered as you type with per-window actions (**Topmost**, **Center**, **Opacity**, **Borderless** — experimental controls omitted for games); `Enter` brings it forward. No `Tab` binding involved.
- **Dock**: Supports **Bottom**, **Left**, and **Right** edges with fixed-capacity ULW canvas + baked 9-slice shadow, merged pinned + active window tracking, identity-keyed slot springs, in-canvas gliding label pill, dark-icon backing plates, running indicators + `HSHELL_FLASH` attention highlights, prismatic squircle **luminous aura** on launching/active tiles (settling to `0 Hz` when idle), Apps trigger, Downloads and Screenshots stacks (Screenshots auto-hides when empty), native Recycle Bin tile, pointer-capture drag-to-reorder / drag-off-to-unpin, external `IDropTarget` drops (pin `.exe`/`.lnk`, open-with, recycle on Trash), multi-window picker + scroll cycling, subtle scale-only hover magnification (icons only, ≤ 1.15, no neighbour spread), `Win+1..9` for the n-th app (Full Shell), auto-hide edge reveal with fullscreen game concealment, and full keyboard navigation.
- **Streamlined Hub & Expanded Native Settings**: 6-tab ULW Hub (**Media**, **Files**, **Gaming**, **OBS**, **Schedule**, **AI**, plus **Metrics** from Control Center) and two-group Settings (`Win+I` opt-in): **System** (**Display** with live mode/refresh switching & 15 s Keep/Revert guard, **Sound**, **Network & Bluetooth**, **Personalization** with `IDesktopWallpaper` picker & Window Styler controls, **Apps & startup**, **Power & storage**, **About & defaults**) alongside **AetherShell** pages (**Quick setup**, **Desktop**, **Top bar**, **Center**, **Appearance**, **Dock**, **Startup**, **Config**), unified search, live mini Top Bar preview, and 8 themes.
- **Zero-Injection OS Window Styler & Tiler (`aether-wm`)**: Opt-in DWM focus border highlight, caption tint, dark titlebars, corner style (`Round`, `RoundSmall`, `Square`), `Win+Alt` window tiling chords with DPI-scaled gaps, and automatic pause while a fullscreen game has focus — all reversible on exit or `--restore-windows` with zero DLL injection.
- **Screen Lens**: Region capture with OCR, color picker, pin-to-screen, instant visual search, and **Edit** (saves a lossless PNG to your Screenshots folder and opens it in the Aether Photos editor) running in-process inside `aether-shell.exe`.
- **Aether Files** (`aether-shell.exe --files [path]`, `Win+E` with `apps.files_win_e`): a native multi-tab, multi-window explorer in one host process — sidebar, breadcrumb path bar, list / grid views over a virtualized 10k-item list, recursive search through Everything (with a bounded `walkdir` fallback), copy / move / rename / delete through `IFileOperation` with `Ctrl+Z` undo, OLE drag and drop, preview pane, Recycle Bin view (`--recycle-bin`), and session restore.
- **Aether Photos** (`aether-shell.exe --photos <image> [--edit]`): a viewer with 10%–1600% zoom and pan over a mip pyramid, folder navigation with filmstrip, and an EXIF info panel, plus a non-destructive editor (**Crop**, **Adjust**, **Markup**, **Resize**). Exports are PNG, JPEG or lossless WebP, and always strip EXIF / GPS / XMP / ICC metadata.
- **Aether Video** (`aether-shell.exe --video <file>`): a native player on Media Foundation (loaded at runtime only) and WASAPI, one window per video, drawn with software Direct2D — see [Aether Video](#aether-video).

## Aether Video

`aether-shell.exe --video <file>` opens one borderless, Snap-friendly window per video (`.mp4`, `.m4v`, `.mov`, `.mkv`, `.webm`, `.avi`, `.wmv`, `.asf`, `.ts`, `.m2ts`). Drop a video on the window to play it there.

- **HUD**: elapsed / remaining time, a scrub bar (hover shows the time; dragging previews keyframes up to 10 times a second and lands exactly on release), play / pause, back / forward 10 s, previous / next, volume and mute, speed (0.25×–2×), A-B loop, captions, capture, playlist and full screen. It hides after 2 s without input while playing, along with the pointer.
- **Subtitles**: a sidecar `.srt` with the same name as the video is picked up automatically (UTF-8, UTF-16 or ANSI; formatting tags are stripped) and shown as a pill above the HUD.
- **Playlist**: the drawer lists the other videos in the same folder in natural order (`Clip 2` before `Clip 10`); previous / next walk it.
- **Capture**: `C` saves the current frame as a PNG to your Screenshots folder; `Shift+C` also opens it in Aether Photos.
- **Media keys and the Windows media flyout**: play / pause / stop / previous / next work through System Media Transport Controls, with the video's title shown.
- **Power**: the display stays on only while a video plays; a paused window with its HUD hidden redraws nothing (0 Hz).
- **Codecs**: Aether Video plays what Media Foundation can decode on your PC. HEVC (H.265), AV1, VP9, MPEG-2 and Vorbis / Opus need their Microsoft Store extensions (*HEVC Video Extensions*, *AV1 Video Extension*, *VP9 Video Extensions*, *MPEG-2 Video Extension*, *Web Media Extensions*); when one is missing the window says so and offers a **Get it from Microsoft Store** button instead of a black picture.
- **Register Aether Video** (Settings → System → About & defaults) lets Windows *offer* Aether Video for those file types (HKCU only); you pick it on Windows' Default apps page, because Windows owns the `UserChoice` hash. AetherShell's own video opens (Hub, Quick Captures, Dock, Aether Files) use Aether Video only with `apps.files_internal` (Full Shell); otherwise they open in your Windows player.

| Keys (in the video window) | Action |
|---|---|
| `Space` / `K` | Play / pause (also a click on the picture) |
| `J` / `L` | Back / forward 10 s; pressed again quickly they step the speed |
| `Left` / `Right` | Back / forward 5 s |
| `Home` / `End` | Start / end |
| `,` / `.` | Previous / next frame |
| `[` / `]` | Slower / faster |
| `Up` / `Down`, mouse wheel | Volume |
| `M` | Mute |
| `A` / `B` | Set A-B loop start / end |
| `S` | Subtitles on / off |
| `P` | Playlist drawer |
| `C` / `Shift+C` | Capture frame / capture and open in Aether Photos |
| `F`, double-click | Full screen |
| `Esc` | Leave full screen / close the drawer |

These keys belong to the video window only: no global hotkey is registered and `Tab` is never bound.

## Companion (default) vs. Full Shell

On a fresh install AetherShell is a **Companion**: **every OS-level replacement is OFF**.

- `replace_win_key`, `replace_win_s`, `taskbar_mode`, `dock.enabled`, `hot_corners.enabled`, `win_n_button`, `clipboard_disk_cache`, `shell.*` (`hard_lock`, `freeze_*`), `wm.*`, and `apps.*` (`settings_win_i`, `files_win_e`, `files_internal`) all default to disabled / untouched: `Win+E` stays File Explorer and folders open where they always did.
- AetherShell runs strictly at **Medium integrity** (`TokenIsElevated = 0`) and never kills `explorer.exe`, terminates shell hosts, injects into processes, or modifies `Winlogon\Shell`.
- The launcher footer shows a muted **Desktop: Companion ›** link that opens Quick setup.

When you want AetherShell to be your desktop, open **Settings → Quick setup** and press **Hide Windows** on the **Full Shell** card (or run `aether-shell.exe --preset full-shell`). Full Shell hides the taskbar, desktop icons and Windows pop-ups, locks Explorer's tray (`hard_lock`) and pauses Start / Search / Widgets hosts (`NtSuspendProcess` + working-set trim guarded by a 2 s hang watchdog), turns on the Dock, shell chords (`Win+A/N/V/W/X/D/1..9`, `Win+Shift+S`, `Win+I`), the Win-key mask (even on long holds or untagged remapper presses) and the unified OSD, routes `Win+E` to Aether Files (`apps.files_win_e`) and AetherShell's own folder, Recycle Bin, image and video opens (Hub, Quick Captures, Dock, Spotlight) to Aether Files / Aether Photos / Aether Video (`apps.files_internal`), and puts a bar on every monitor:

1. Every exact change is listed before it applies.
2. Your real taskbar state, lock state, frozen hosts and icon visibility are journaled to `%LOCALAPPDATA%\AetherShell\taskbar-journal.json` **before** anything changes; an out-of-process `--guard` watchdog (plus `WM_QUERYENDSESSION`) resumes frozen hosts, unlocks and restores them on exit, shutdown or crash. The file name is unchanged since v5.0 (new fields are additive), so older builds still restore it.
3. A **30-second topmost floating Keep / Revert banner** (mirrored in Settings and as the first tray row) rolls back automatically if unconfirmed or interrupted; closing Settings alone never reverts a preset.
4. **Restore Windows** is always one step away: the Companion card, the Top Bar and tray menus, the Start Menu recovery shortcut, and `aether-shell.exe --restore-windows` (alias `--restore-taskbar`). Going back to Companion also restores the bar monitor you had before (for example `secondary`).

**`NoWinKeys` policy:** if `HKCU\…\Policies\Explorer\NoWinKeys = 1` is set, Windows ignores synthetic Win key presses. AetherShell only **reads** this policy (it never writes or deletes policy values): Settings → Dock & desktop shows a read-only notice with a *Copy path* button, and `Win+N` opens the notification center via `ms-actioncenter:` instead.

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
| `Win+I` *(opt-in)* | Open native System Settings (`apps.settings_win_i`, enabled by Full Shell) |
| `Win+E` *(opt-in)* | Open Aether Files (`apps.files_win_e`, enabled by Full Shell) |
| `Alt+Shift+V` | Open launcher in clipboard history mode |
| `Win+Alt+Left` / `Right` | Snap active window to left / right half (also via `wm.tiling_chords` with configurable DPI gaps) |
| `Win+Alt+Up` / `Down` / `C` / `F` | Tile top / bottom half, center, or maximize active window (opt-in `wm.tiling_chords`; `Up`/`Down` fall back to maximize/center when off) |
| `Ctrl+Alt+M` | Move active window to the next monitor |
| `Ctrl+Alt+T` | Toggle always-on-top |
| `Ctrl+Alt+S` | Toggle Media (Captures) hub |
| `Ctrl+Alt+G` | Toggle Gaming hub |

**Full Shell chords** (only with `desktop.shell_chords`, set by the Full Shell preset):

| Keys | Action |
|---|---|
| `Win+A` | Control Center |
| `Win+N` | Today |
| `Win+V` | Clipboard history |
| `Win+W` | Window picker |
| `Win+X` | Power user menu |
| `Win+D` | Show desktop |
| `Win+Shift+S` | Screen Lens capture (never the Snipping Tool) |
| `Win+1` … `Win+9` | Launch / switch to the n-th Dock app |
| Volume / media keys | AetherShell OSD (with `desktop.replace_osd`; `pass_media_keys` leaves media keys to Windows) |

- Global `VK_TAB` is never bound (`Alt+Tab`, `Win+Tab`, and `Alt+F4` always belong to Windows); the chord router passes every Tab event through untouched.
- AltGr combinations on international layouts are preserved.
- Any hotkey owned by another app is skipped cleanly without crashing.

## Configuration

Settings are stored in `%APPDATA%\AetherShell\config.v3.toml` using atomic, comment-preserving writes (`toml_edit`):

- Legacy `%APPDATA%\AetherShell\config.toml` is imported read-only and never overwritten.
- Before the first v5 / v6 schema write, a one-shot backup is saved (`config.v3.toml.pre-v5` or `config.v3.toml.pre-v6`).
- If `config.v3.toml` cannot be parsed, AetherShell warns you, leaves the file untouched on disk, and runs on safe defaults.
- **Downgrade note:** schema 7 (`[shell]`, `[wm]`, `[apps]`) and `monitor = "all"` require newer builds. Older builds that fail to parse newer keys leave your config file untouched on disk and fall back to defaults.
- Command line:
  - `aether-shell.exe --preset full-shell|companion` applies a Quick setup preset (forwarded to the running instance).
  - `aether-shell.exe --restore-windows` (alias `--restore-taskbar`) puts the taskbar, Start, Search and desktop icons back.
  - `aether-shell.exe --probe-tray` prints the tray's UI Automation structure (control types, class names, automation ids and rects only; never names or tooltips) for diagnosing Background apps.
  - `aether-shell.exe --reset-appearance` resets theme and layout.
  - `aether-shell.exe --files [path] [--select <file>] [--recycle-bin]` opens Aether Files (a running window host takes the request).
  - `aether-shell.exe --photos <image> [--edit]` opens Aether Photos (the editor with `--edit`).

**Default apps:** **Settings → System → About & defaults → Register Aether Photos** lets Windows *offer* Aether Photos for `.png .jpg .jpeg .webp .bmp .gif .tif .tiff .ico .heic .avif .jxr`. It writes only AetherShell's own HKCU entries (removed again by turning it off or by `Uninstall-AetherShell.ps1`) and never touches Windows' `UserChoice`; pick Aether Photos yourself on Windows' Default apps page (**Open Windows default apps ›**).

## Privacy & Optional Network Calls

AetherShell is local-first and makes **zero** telemetry or analytics requests. Optional features that contact external endpoints are documented transparently below:

- **Launcher currency (`FX`) & Translate**: Sends query text to public exchange-rate / translation web endpoints only when you explicitly type a currency conversion or translation query.
- **Schedule ICS feeds**: Fetches only calendar URLs you explicitly configure.
- **AI usage monitor (`aether-ai`)**: Opt-in (`ai_accounts` is empty by default). When configured, reads your local OAuth tokens and queries unofficial usage endpoints (`api.anthropic.com/api/oauth/usage`, `chatgpt.com/backend-api/wham/usage`); these unofficial endpoints may change at any time.
- **Clipboard disk cache**: Off by default (`clipboard_disk_cache = false`); clipboard history stays in memory unless you opt in.
- **Adaptive Quick Action (`usage.json`)**: Never leaves your machine. `%APPDATA%\AetherShell\usage.json` holds only one decaying score per action category (half-life 5 days) plus the current pick: **no file paths, window titles, timestamps of individual uses or history**. It is written atomically at most every 10 minutes, and **Settings → Top bar → Usage history → Clear usage history** deletes it.
- **Wi-Fi passwords** typed in the Control Center live in a wiped-on-drop buffer and go straight to the WLAN profile API; they are never logged or stored by AetherShell.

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
| `aether-explorer` | Aether Files (`--files`): multi-tab explorer, Everything / `walkdir` search, `IFileOperation` with undo, preview |
| `aether-imaging` | UI-free imaging: WIC decode, EXIF, mip pyramid, non-destructive edit stack, metadata-free encoders |
| `aether-photos` | Aether Photos (`--photos`): viewer (zoom, filmstrip, EXIF) and editor (crop, adjust, markup, resize) |
| `aether-video` | Aether Video (`--video`): runtime-loaded Media Foundation + WASAPI player, HUD, subtitles, playlist, SMTC |
| `aether-wm` | Zero-injection DWM window styler, `Win+Alt` tiler, and per-window actions |
| `aether-oleio` | Shared OLE file drag-out (`DoDragDrop`) and drop target (`IDropTarget`) |
| `aether-elevated` | Optional elevated RTSS-only named-pipe helper (`aether-elevated.exe`) |

## Not yet

Honest limits of v6.0, so nothing here surprises you:

- **Default apps**: Windows owns the `UserChoice` hash, so AetherShell can only *offer* Aether Photos and Aether Video; you pick them on Windows' Default apps page.
- **Aether Video**: no hardware (GPU) video decoding or GPU presentation — the UI process stays software-only — so very high resolutions and frame rates cost CPU; HEVC / AV1 and some other formats need the Store codec extensions; only sidecar `.srt` subtitles (no embedded subtitle tracks or other subtitle formats).
- **Native notifications**: Windows notifications are not mirrored into Today. `UserNotificationListener` requires package identity (a signed sparse MSIX), which AetherShell does not ship yet; `Win+N` / clock right-click open the Windows notification center.
- **Night Light**: only a link to Windows Settings. Its state lives in an undocumented CloudStore blob, and gamma-ramp "warmth" is not implemented.
- **Bluetooth pairing of new devices**: connecting known devices works; pairing a new one opens Windows' *Add device*.
- **Per-app audio output routing** (`IAudioPolicyConfig`) is not offered; per-app volume and mute are.
- **Virtual desktops**: no desktop pill or switcher.
- **Elevated windows (UIPI)**: while an administrator window is in front, Windows hides its keys from AetherShell's medium-integrity hook, so chords pause (the bar says so once). No `uiAccess` or elevated hook is used.
- **No Explorer replacement or injection**: Explorer keeps running underneath; Aether Files is a separate app that `Win+E` can open (opt-in), and AetherShell hides Explorer's surfaces and pauses opt-in companion hosts cleanly, never terminates them or injects into Explorer.
- 802.1X enterprise Wi-Fi setup and native tray right-click menus without a brief tray peek are not available.

## Contributing & License

See [CONTRIBUTING.md](CONTRIBUTING.md) for hard architectural invariants, design rules, and PR checks.

Licensed under the [MIT License](LICENSE).
