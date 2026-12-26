# Snow

Snow keeps the AetherShell executable and profile paths so existing shortcuts, pins and layouts continue to work. See [Snow desktop controls and verification](docs/design/snow.md).

A native Windows 11 desktop shell — status bar, Control Center, Today popover, macOS-style Dock, App Menu, Spotlight launcher, Hub panels, Screen Lens, and Settings — written in Rust on Win32 + software Direct2D + DirectWrite.

No Electron, no WebView2, no GPU driver DLLs loaded into the UI process, and < 1% idle CPU.

## Highlights

- **Display-refresh-synced motion engine**: Driven by `DwmGetCompositionTimingInfo` and a high-resolution waitable timer (`0` `timeBeginPeriod`, `0` DXGI/DirectComposition, `0 Hz` when idle), with analytic springs, transform-only window reveals (`p99 < 0.3 ms`), dirty-rect partial ULW redraws (`p99 < 4.0 ms` even at 200% DPI), smooth pixel scrolling, and automatic suspension on lock, display-off, or fullscreen games.
- **Calm Top Bar**: Clean macOS-inspired layout — one unbroken bar with the snowflake and active app title on the left, clock and live status pill in the center, contextual pills (`Gaming`, `Captures`, `Tray peek`) that hide when idle, and a unified status cluster on the right.
  - **Multi-monitor** — [Settings → Displays](#displays-and-hot-corners) lets you choose which screens get a top bar, an App Dock and custom corner actions. Each bar has its own DPI and retained surface.
  - **Workspace** adds Switch windows, Spotlight, Quick note and Show desktop and moves the clock to the right. Use **Settings → Top bar → …** to add or remove any one of these shortcuts on your current layout. The clock supports a 12-hour or 24-hour format, optional seconds, and a date that can be automatic, always visible or hidden.
  - **Centerpiece + Adaptive Quick Action**: the center pill offers the one action you use most (Captures, Clipboard, Lens, Media, Notes…), or a fixed one you choose in **Settings → Top bar → Center action**. It changes at most once per 10 minutes and never under the pointer.
  - **One frame**: an always-shown side Dock joins the bar with a smooth inside corner and shares its snowflake; panels grow out of the same shape. It is as thin as its icons allow (38 px at icon size 32). A bottom Dock stays on its own.
  - **Rings**: open apps have a white ring that follows the icon's outline; the active app's ring turns slowly in Google, Gemini or Ice colors (**Settings → Dock & desktop**).
  - **Files in the pill**: drop files or folders on the center pill to hold them, then drag them out to any app or folder. They are only ever copied or linked, never moved, and the list survives a restart.
  - **Folders**: a Dock icon each for Screenshots, Downloads and any folder you add, opening one large panel with your newest files as real previews. Drag across an empty spot to select several, then drag them out, copy them or move them to the Recycle Bin. Every bar and Dock panel closes when you click outside it.
  - **Retained painting**: the bar and Settings paint only the dirty rect (`BeginPaint → render(rcPaint) → BitBlt → EndPaint`); `AETHER_OPAQUE_BAR=1` falls back to the previous full-frame path.
- **Native Control Center & Today Popovers**:
  - **Control Center** (`344` DIP bento popover): Wi-Fi / Ethernet, Bluetooth, VPN, LocalSend, Aether Quiet mode (plus read-only Windows Do Not Disturb status), Screen Lens trigger, Sound device switcher + volume + collapsible per-app mixer, Display brightness (WMI + DDC/CI, hidden when unsupported, disabled in games) + Night Light link, real SMTC Now Playing with 64×64 album art and transport controls, system telemetry footer, battery indicator on laptops, Settings, and Power menu.
  - **Today** (`344` DIP popover from the clock): browse months, copy the selected date, start a focus timer or add notes. Use the arrow keys to move by day or week, Page Up and Page Down to change month, Home to return to today, and Enter to copy a date as `YYYY-MM-DD`. Tab switches between the calendar and the note field. Right-click the clock for Windows notifications.
- **App Menu, Spotlight & Window picker** (`720×560` unified surface with luminous boot & typing aura):
  - **App Menu**: opens on an App Drawer–style 5-column All apps icon grid (A–Z sticky headers, jump strip, 2D arrow keys), 6×3 Pinned apps grid (up to 18 pins, Shift+drag to reorder), Recent apps, drag anywhere to move the window, packaged Microsoft Store / MSIX app discovery via `FOLDERID_AppsFolder`, clean user/Windows Settings/Aether Settings/Power footer with native Win32 power APIs, confirmation scrims, and a **Windows Start…** escape hatch when Start is frozen.
  - **Spotlight**: instant search across apps, commands, every file and folder on your PC (native live index, see [File search](#configuration)), clipboard history (`Tab` / `Alt+Shift+V`), snippets, emoji, calculator, currency conversion, translation, and Windows `ms-settings:` deep links.
  - **Games in Spotlight**: installed apps and games rank above commands, settings, folders, files and web rows (frecency orders each tier). Kept on top on purpose: calculator / currency answers, explicit prefixes (`>`, `#`, `f `, `:`, `;`, `@`, `tr`) and commands or settings typed by their exact name (`dock`, `sound`, `theme`). A matching game's **direct-launch row** comes first, half a match class above apps (an app named exactly like the query still beats a game that only starts with it); its Start Menu / App Paths / launcher shortcuts collapse into that row. Games are found from store manifests (Steam, Epic, HoYoPlay, Kuro, Perfect World, Gryphline, GOG, Xbox, Riot, Battle.net, EA, Ubisoft) and heuristics (Unreal / Unity / GDK layouts, game-publisher Uninstall entries, anti-cheat folders), cached and scanned off the UI thread only after Spotlight or the Gaming hub is used.
  - **Direct game launch**: Enter starts the game process itself (e.g. Wuthering Waves' `Client-Win64-Shipping.exe` with the launcher's default `-krqlv=hd`, Neverness to Everness' `NTEGlobal\NTEGlobalGame.exe`), never the developer launcher or a store page, with its own working directory and separate arguments. Games whose manifest asks for admin rights they don't need start with `__COMPAT_LAYER=RunAsInvoker` in their own environment (no UAC prompt). Games with kernel anti-cheat that genuinely need admin rights show **Asks for admin**: Windows' standard prompt appears once per launch, unless you opt in to **Launch without admin prompt (one-time setup)** from the row's actions (one UAC prompt; see [SECURITY.md](SECURITY.md)). Titles that need their store client (Steam DRM / anti-cheat, Epic ownership tokens, Microsoft Store packages, Riot) start through the store's direct run route (`steam://rungameid/…`, `com.epicgames.launcher://…?action=launch&silent=true`, `shell:AppsFolder\…`). For prompt-free games, Snow stops and reports a failed launch without retrying as administrator. Other games can fall back to their launcher. Snow also recognizes argument-free shortcuts to a unique approved game launcher in application search, Dock pins and launch layouts.
  - **Game launchers**: open the launcher instead when a game needs an update. In Spotlight, `wuwa` lists **Wuthering Waves launcher** as its second result, and `wuwa launcher` or `wuwa update` puts it first. Right-click a game in Spotlight, the App Menu or the Dock for **Open launcher** and **Always open launcher**. Games in the Gaming panel have the same right-click menu and a **Launcher** button. Steam games open their Steam library page.
- Right-click a pin and choose **Open on screen…** to review its next launch. Choose a display, then **Position** for halves, quarters, centre, maximize or the current size. **Use app default** removes the rule. Clicking an already-running window still activates it normally.
- Right-click **Apps → Edit layouts** to combine up to eight apps per group. Review each screen and position, then choose **Launch group**. Groups can use different destinations from individual pins. Screens are numbered left to right, then top to bottom. Disconnected destinations use the primary screen.
- Layouts live in `%LOCALAPPDATA%\AetherShell\launch-layouts.json`. For launchers, map a pin to its game executable under `[dock.window_exes]` or set the entry’s `match_exe`. Prefer the full path when apps share a filename. The default wait is 20 seconds. Set `timeout_s` up to 120 for a slow game. Windows places the window after it appears. Elevated apps and exclusive fullscreen games may resist placement. Try windowed or borderless mode.

  - **Window picker** (`Win+W` in Full Shell): every open window, most recently used first (the Dock's MRU), filtered as you type with per-window actions (**Topmost**, **Center**, **Opacity**, **Borderless** — experimental controls omitted for games); `Enter` brings it forward. No `Tab` binding involved.
- **Dock**: Supports **Bottom**, **Left**, and **Right** edges with fixed-capacity ULW canvas + baked 9-slice shadow, open apps first and pinned apps that are closed in their own group after a separator (both in pin order; drag a pin within its group, or drop an open app among the pins to keep it), web apps opened in a browser window of their own (`--app=` or an installed site) as separate apps with the site's name and icon, identity-keyed slot springs, in-canvas gliding label pill, dark-icon backing plates, running indicators + `HSHELL_FLASH` attention highlights, live window previews on hover (switch, close or right-click a window), unread counts read from window titles, a playing / muted mark with per-app mute and `Ctrl`+scroll volume (`dock.activity`), prismatic squircle **luminous aura** on launching/active tiles (settling to `0 Hz` when idle), Apps trigger, **folder tiles** for Screenshots, Downloads and up to six more (open, multi-select, drag out, copy, recycle; right-click or drop a folder to add it), optional native Recycle Bin tile (off by default), pointer-capture drag-to-reorder / drag-off-to-unpin, external `IDropTarget` drops (pin `.exe`/`.lnk`, open-with, recycle on Trash), scroll cycling between windows, scroll on the empty Dock for the main volume, `Shift`+click for a new window, `Ctrl+Shift`+click to open as administrator, subtle scale-only hover magnification (icons only, ≤ 1.15, no neighbour spread), `Win+1..9` for the n-th app (numbers follow the pin order, so they stay put when apps open and close) and `Win+T` for keyboard focus (Full Shell; hold `Win` to see the numbers), auto-hide edge reveal with fullscreen game concealment, and full keyboard navigation.
- **Hub and native Settings** — Hub panels for **Captures**, **Files**, **Gaming**, **AI** and **Metrics**. Search across **Quick setup**, **Top bar**, **Displays**, **Dock & desktop**, **Spotlight & files**, **Appearance** and **Gaming, AI & system**. Preview the bar and choose from eleven themes.
- **Zero-Injection OS Window Styler & Tiler (`aether-wm`)**: Opt-in DWM focus border highlight, caption tint, dark titlebars, corner style (`Round`, `RoundSmall`, `Square`), `Win+Alt` window tiling chords with DPI-scaled gaps, and automatic pause while a fullscreen game has focus — all reversible on exit or `--restore-windows` with zero DLL injection.
- **Screen Lens**: Region capture with OCR, color picker, pin-to-screen, instant visual search, and **Edit** (saves a lossless PNG to your Screenshots folder and opens it in your Windows image editor) running in-process inside `aether-shell.exe`.
- **Your apps for files and media**: folders, **Reveal**, the Recycle Bin, Downloads / Screenshots and *Open containing folder* open in your file manager (`preferred_file_manager`: **Automatic** picks [File Pilot](https://filepilot.tech/) when installed, else File Explorer; choose in **Settings → Spotlight & files**). Images, videos, audio and documents open with their Windows default app.

### Personalize the shell

**Hearth** is the default when you have no saved theme. For an existing installation, open **Settings → Appearance → Hearth**. The design pairs a black night sky with cream reading surfaces and apricot highlights. Choose **Theme** in the accent row for the original colours.

- In **Appearance → Surface**, turn off **Winter scenery** to keep the palette without the star field and snow. Turn off **Animations** to keep the view with still snow. The [design and checks](docs/design/hearth.md) cover the layout, controls and native render tests.

- In **Appearance**, try **Snow** for a cool light surface or **Glacier** for deep blue. Pick a built-in accent or select the pencil and enter a hex colour such as `#6FA8DC`. The app adjusts lightness for contrast. **Fine-tune → Reset appearance** gives you 15 seconds to keep or revert the change. It preserves your bar layout.
- In **Dock & desktop**, use **Pinned apps only** to keep an uncluttered dock with your chosen utilities. Adjust **Hover zoom** from 0 to 15% with animations on. Right-click a running app to minimize its windows or restore them when all are minimized. Right-click the dock or the Apps tile for **Task Manager** and **Edit layouts**. Right-click a terminal for **Open as administrator** (one UAC prompt).

## Companion (default) vs. Full Shell

On a fresh install AetherShell is a **Companion**: **every OS-level replacement is OFF**.

- `replace_win_key`, `replace_win_s`, `taskbar_mode`, `dock.enabled`, `hot_corners.enabled`, `win_n_button`, `clipboard_disk_cache`, `shell.*` (`hard_lock`, `freeze_*`), `wm.*`, and `apps.settings_win_i` all default to disabled / untouched; `Win+E` always stays File Explorer.
- AetherShell runs strictly at **Medium integrity** (`TokenIsElevated = 0`) and never kills `explorer.exe`, terminates shell hosts, injects into processes, or modifies `Winlogon\Shell`.
- The launcher footer shows a muted **Desktop: Companion ›** link that opens Quick setup.

When you want AetherShell to be your desktop, open **Settings → Quick setup** and press **Hide Windows** on the **Full Shell** card (or run `aether-shell.exe --preset full-shell`). Full Shell hides the taskbar, desktop icons and Windows pop-ups, locks Explorer's tray (`hard_lock`) and pauses Start / Search / Widgets hosts (`NtSuspendProcess` + working-set trim guarded by a 2 s hang watchdog), turns on the Dock, shell chords (`Win+A/N/V/W/X/D/1..9`, `Win+Shift+S`, `Win+I`), the Win-key mask (even on long holds or untagged remapper presses) and the unified OSD, and puts a bar on every monitor:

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
  - [File Pilot](https://filepilot.tech/) as the file manager (auto-detected; File Explorer otherwise)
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
- `-Rollback` — restore the previous installed binary from `.prev`; add `-RestoreConfig` for the settings of that time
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

If the desktop is stuck, follow [Get Windows back](docs/recovery.md) (also in every release archive as `RECOVERY.md`).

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
| `Alt+Shift+V` | Open launcher in clipboard history mode |
| `Win+Alt+Left` / `Right` | Snap active window to left / right half (also via `wm.tiling_chords` with configurable DPI gaps) |
| `Win+Alt+Up` / `Down` / `C` / `F` | Tile top / bottom half, center, or maximize active window (opt-in `wm.tiling_chords`; `Up`/`Down` fall back to maximize/center when off) |
| `Ctrl+Alt+M` | Move active window to the next monitor |
| `Ctrl+Alt+T` | Toggle always-on-top |
| `Win+Alt+Q` | Screen Lens (configurable) |
| `Win+Alt+D` | Toggle Dock (configurable) |
| `Ctrl+Alt+S` | Toggle Captures hub |
| `Ctrl+Alt+G` | Toggle Gaming hub |
| `Ctrl+Alt+C` | Toggle Today |
| `Ctrl+Alt+F` / `N` / `V` / `A` | Toggle Files / Network / Audio / AI usage hub |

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
| `Win+1` … `Win+9` | Launch / switch to the n-th Dock app (hold `Win` to number them) |
| `Win+T` | Keyboard focus on the Dock, then the next app |
| Volume / media keys | AetherShell OSD (with `desktop.replace_osd`; `pass_media_keys` leaves media keys to Windows) |

- `Alt+Tab` belongs to Windows unless you turn on **Settings → Dock & desktop → Alt+Tab** (`desktop.alt_tab`, off by default). Snow then shows live cards of your windows, most recently used first; a quick tap switches without showing them. `Win+Tab`, `Ctrl+Tab` and `Ctrl+Alt+Tab` always go to Windows.
- **Settings → Dock & desktop → More replacements → Keep title bars in reach** (`desktop.keep_in_reach`, off by default) moves a window back down when its title bar is under the bar or above the screen and you switch to it or drop it.
- AltGr combinations on international layouts are preserved.
- Any hotkey owned by another app is skipped cleanly without crashing.

## Displays and hot corners

Open **Settings → Displays** or press `Alt+Space`, type `displays` and press `Enter`. In Spotlight, **Actions** and `Ctrl+K` open the same result menu.

- Switch **Top bar** and **App Dock** independently on each screen. You can turn every bar off and still reach Settings through Spotlight or the tray. Turning off the last selected dock disables it.
- Turn **Lock dock position** on to keep the dock on one display and edge, with or without auto-hide. If that display is disconnected, the dock uses another one until it returns.
- Turn **Auto-hide dock** off to keep a dock on each selected display. With auto-hide on, one dock follows the pointer to an eligible outer edge. Edges shared by two screens stay clear for crossing between them. Use `Win+Alt+D` to reach the dock from the keyboard.
- Select a display by name. Click a corner in the diagram or choose **Edit on screen** and click the actual corner. Pick from 19 actions or leave it off. Starting from off activates only the corner you choose. To use the App Dock on a screen where it is disabled, choose **Enable Dock** in the editor.
- In the full-screen editor, use the arrows to select a corner, Enter to open or choose, Delete to clear a corner and Escape to close the list or editor. Changes take effect immediately. **Turn off** clears the selected display. Delay and corner size apply across screens.
- Existing shared actions stay in effect until changed. **Use shared** reconnects a display to those defaults. **Restore corners** recovers previously disabled bindings on an inactive screen. The **Forget** button removes corner bindings for disconnected screens.
- Use **Placement** to put the bar on the primary display or all displays, return to automatic dock placement, edit shared corner actions or open Windows display settings.

The app remembers explicit choices when you disconnect a display. It uses the Windows monitor device path when available and falls back to the display name. A display plugged into another port keeps its bar and Dock unless a second screen of the same model is connected. While the Windows taskbar is hidden and none of the chosen displays is connected, the bar and Dock use the primary display. Automatic placement keeps the existing primary and follow-the-active-app options. New installations start with the primary bar, dock off and hot corners off.

## Configuration

Settings are stored in `%APPDATA%\AetherShell\config.v3.toml` using atomic, comment-preserving writes (`toml_edit`):

- Legacy `%APPDATA%\AetherShell\config.toml` is imported read-only and never overwritten.
- **Personalization** — use `theme = "hearth"`, `"snow"` or `"glacier"`, `clock_date = "auto"`, `"always"` or `"never"` and `twelve_hour_clock = true` at the root. Under `[appearance]`, `winter_scene = false` hides the night sky and `accent = "custom"` uses `custom_accent = "#6FA8DC"`. Under `[dock]`, `pinned_only` defaults to false and `magnification_pct` to 15.
- **Display choices** — `monitor.selected` stores the list for the bar. An empty list hides every bar. An empty `dock.displays` list means automatic placement, and `dock.enabled` controls whether the dock runs. Each `hot_corners.overrides` entry contains a display ID and four actions ordered top left, top right, bottom left, bottom right. See the [design and test notes](docs/design/displays.md).
- Before the first v5 / v6 schema write, a one-shot backup is saved (`config.v3.toml.pre-v5` or `config.v3.toml.pre-v6`).
- If `config.v3.toml` cannot be parsed, AetherShell warns you, leaves the file untouched on disk, and runs on safe defaults.
- **Downgrade note:** schema 7 (`[shell]`, `[wm]`, `[apps]`) and `monitor = "all"` require newer builds. Older builds may also be unable to read Snow, Glacier or newer corner actions. A build that cannot parse the file leaves it untouched and runs on defaults.
- Command line:
  - `aether-shell.exe --preset full-shell|companion` applies a Quick setup preset (forwarded to the running instance).
  - `aether-shell.exe --restore-windows` (alias `--restore-taskbar`) puts the taskbar, Start, Search and desktop icons back. Exit codes: `0` done and saved, `1` something is still replaced, `3` the running shell did not answer in time, `4` the desktop is back but the settings file is damaged or was edited meanwhile. See [Get Windows back](docs/recovery.md).
  - `aether-shell.exe --probe-tray` prints the tray's UI Automation structure (control types, class names, automation ids and rects only; never names or tooltips) for diagnosing Background apps.
  - `aether-shell.exe --reset-appearance` resets the theme to Hearth and restores the default accent, scenery, sizes, surfaces and bar layout.

**File manager (`preferred_file_manager`):** `"auto"` (default: File Pilot when installed, else File Explorer), `"FPilot.exe"`, `"explorer.exe"`, or any other manager's exe name or path; a manager that is not installed falls back to File Explorer.

**Retired keys:** settings of removed features (`[obs]`, `calendar_feeds`, `apps.files_win_e`, `apps.files_internal`, `media.watch_obs`, `media.replay_toast_*`, the `obs` / `schedule` bar modules and the `schedule` widget) are ignored on load and never make the file invalid. Older builds' HKCU *Register Aether Photos / Video* entries are removed at startup (Windows' `UserChoice` is never touched).

**File search (`[file_index]`):** Spotlight searches a native index of every file and folder on every internal drive: any depth, any extension, hidden files, AppData, dot-folders, Unicode and long paths (junctions / symlinks are listed but never followed). Removable and USB drives present at crawl time are indexed too (`removable_drives = true`) but never watched, so they stay ejectable; hits on an unplugged drive are hidden. The only built-in skips are system noise (`skip_system_noise = true`): `System Volume Information`, `$Recycle.Bin`, `$Extend`, `pagefile.sys` / `hiberfil.sys` / `swapfile.sys` and `Windows\WinSxS` / `Windows\Installer`. `exclude = ["D:\\Scratch", "node_modules"]` adds folders (absolute paths, or a bare name matched at any depth). New, renamed, moved and deleted files show up within about a second while AetherShell runs (one kernel-blocking `ReadDirectoryChangesW` watcher per internal drive, 0 % idle CPU); changes made while it was not running are found by a background catch-up a few seconds after start that re-lists only folders whose timestamp moved. The index lives in `%LOCALAPPDATA%\AetherShell\file-index.v3.<n>.bin` (memory-mapped; a full re-crawl runs weekly at background priority). Query syntax: several words (all must match, in the name or the folder path), `"exact phrase"`, `ext:pdf;docx`, `*.pdf` / `.pdf`, `*` wildcards, path fragments (`docs\rep`, `C:\Users\me\Documents\` lists a folder); `f <query>` or `/<query>` searches files only. **Settings → Spotlight & files → File search → Rebuild index** re-crawls on demand.

**Games (`[gaming]`):** `run_as_invoker = true` (start admin-manifest games without kernel anti-cheat unelevated), `launch_args_overrides = { "<game id>" = "-args" }` (replace detected launch arguments), `direct_launch_overrides = { "<game id>" = false }` (use the store / launcher route, the same as **Always open launcher**), `extra_game_dirs` (more folders to scan) and `elevated_game_tasks` (the opt-in prompt-free games, listed and removable under **Settings → Gaming → Games that start without an admin prompt**). Dry run on your machine (lists what each game resolves to, launches nothing): `cargo test -p aether-games --lib -- --ignored --nocapture print_live_discovery`.

## Privacy & Optional Network Calls

AetherShell is local-first and makes **zero** telemetry or analytics requests. Optional features that contact external endpoints are documented transparently below:

- **Launcher currency (`FX`) & Translate**: Sends query text to public exchange-rate / translation web endpoints only when you explicitly type a currency conversion or translation query.
- **AI usage monitor (`aether-ai`)**: Nothing is requested in the background until you add an account (`ai_accounts` is empty by default). Pressing **Refresh** also uses the Claude Code and Codex logins found on this PC; **Settings → Find AI accounts** (`auto_discover_t3_caches = false`) turns that off. It reads those OAuth tokens and queries unofficial usage endpoints (`api.anthropic.com/api/oauth/usage`, `chatgpt.com/backend-api/wham/usage`); these unofficial endpoints may change at any time. An expired token is refreshed at the vendor (`console.anthropic.com`, `auth.openai.com`) and the new one is written back to the vendor tool's own credentials file, so that tool stays signed in.
- **Screen Lens visual search**: Only when you choose a search engine, the selected part of the screen is uploaded through your browser to that engine (Google Lens, Bing, Yandex, TinEye or SauceNAO). Searching for recognized text opens Google with that text. Text recognition itself runs on your PC.
- **LocalSend**: Snow only listens for LocalSend devices on the local network and announces nothing. Files are sent by the LocalSend app.
- **Clipboard disk cache**: Off by default (`clipboard_disk_cache = false`); clipboard history stays in memory. The switch is reserved: this version writes no clipboard history to disk either way.
- **Adaptive Quick Action (`usage.json`)**: Never leaves your machine. `%APPDATA%\AetherShell\usage.json` holds only one decaying score per action category (half-life 5 days) plus the current pick: **no file paths, window titles, timestamps of individual uses or history**. It is written atomically at most every 10 minutes, and **Settings → Top bar → Usage history → Clear usage history** deletes it.
- **File index**: Never leaves your machine. File and folder names, sizes and times are stored only in `%LOCALAPPDATA%\AetherShell\file-index.v3.*.bin`; nothing is uploaded and file contents are never read.
- **Wi-Fi passwords** typed in the Control Center live in a wiped-on-drop buffer and go straight to the WLAN profile API; they are never logged or stored by AetherShell.

## Optional Elevated Helper

Changing RTSS frame-rate caps writes under `Program Files (x86)`, which requires administrator privileges. The optional `aether-elevated.exe` helper exposes a strictly validated 5-operation RTSS-only named pipe so you do not see a UAC prompt on every cap change. AetherShell works completely without it. Please read [SECURITY.md](SECURITY.md) for the full threat model and same-session limitation before installing it.

Prompt-free game launches are separate and also opt-in: per game, one UAC prompt registers a `\AetherShell\Games\<game>` scheduled task that runs exactly that game executable with highest rights; games in folders your account can modify are refused. See [SECURITY.md](SECURITY.md).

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
| `aether-shell` | Main `aether-shell.exe`: Top Bar, Control Center, Today, Dock, App Menu, Spotlight, Settings, Recent |
| `aether-launcher` | App & `FOLDERID_AppsFolder` indexer, frecency, commands, calculator, clipboard, FX, translate |
| `aether-lens` | Screen Lens capture, OCR, color picker, pin-to-screen, and visual search |
| `aether-system` | Handle-free process census, D3DKMT GPU, RTSS SHM, brightness, power, recycle, screenshots, shell hooks |
| `aether-audio` | Core Audio device/session mixer and WinRT SMTC Now Playing watcher |
| `aether-games` | Game discovery (stores + Unreal / Unity / GDK / publisher heuristics), direct launch planning (`RunAsInvoker`, opt-in admin tasks), frame-pacing & 1% / 0.1% lows, RTSS profiles |
| `aether-ai` | Opt-in multi-account AI remaining-quota monitor |
| `aether-connectivity` | WlanAPI Wi-Fi, WinRT Radios, VPN, Bluetooth/USB devices, and LocalSend peers |
| `aether-files` | Native whole-PC file index (memory-mapped base + live `ReadDirectoryChangesW` overlay), file-manager/terminal launchers, recents, and favorites |
| `aether-wm` | Zero-injection DWM window styler, `Win+Alt` tiler, and per-window actions |
| `aether-oleio` | Shared OLE file drag-out (`DoDragDrop`) and drop target (`IDropTarget`) |
| `aether-elevated` | Optional elevated RTSS-only named-pipe helper (`aether-elevated.exe`) |

## Not yet

Honest limits of v6.3, so nothing here surprises you:

- **Native notifications**: Windows notifications are not mirrored into Today. `UserNotificationListener` requires package identity (a signed sparse MSIX), which AetherShell does not ship yet; `Win+N` / clock right-click open the Windows notification center.
- **Night Light**: only a link to Windows Settings. Its state lives in an undocumented CloudStore blob, and gamma-ramp "warmth" is not implemented.
- **Bluetooth pairing of new devices**: connecting known devices works; pairing a new one opens Windows' *Add device*.
- **Per-app audio output routing** (`IAudioPolicyConfig`) is not offered; per-app volume and mute are.
- **Virtual desktops**: no desktop pill or switcher.
- **Elevated windows (UIPI)**: while an administrator window is in front, Windows hides its keys from AetherShell's medium-integrity hook, so chords pause (the bar says so once). No `uiAccess` or elevated hook is used.
- **No Explorer replacement or injection**: Explorer keeps running underneath (it or File Pilot opens folders), and AetherShell hides Explorer's surfaces and pauses opt-in companion hosts cleanly, never terminates them or injects into Explorer.
- 802.1X enterprise Wi-Fi setup and native tray right-click menus without a brief tray peek are not available.

## Contributing & License

See [CONTRIBUTING.md](CONTRIBUTING.md) for hard architectural invariants, design rules, and PR checks.

Licensed under the [MIT License](LICENSE).
