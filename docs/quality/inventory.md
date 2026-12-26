# Inventory

What Snow does, stores, sends and runs. Update it in the pull request that changes one of these.

## Tasks and entry points

"Undo" is what a person does after a mistake or a failure. Test names are searched with `cargo test <name>`.

| Task | Class | Entry points | Undo |
|---|---|---|---|
| Restore Windows | Core | Tray → Restore Windows desktop, Settings → Quick setup, Start menu entry, `--restore-windows`, uninstaller | [Recovery](../recovery.md) |
| Switch preset | Core | Settings → Quick setup, `--preset full-shell\|companion` | Revert in the 30 s banner; reverts by itself |
| Bar, tray, calendar | Core | Always visible; tray hub | Settings → Top bar |
| Launcher and apps | Core | Bar button, `Alt+Space`; `Win` and `Win+S` are opt-in | Escape |
| Change settings | Core | Bar and tray menus, launcher | Each switch is its own undo; `config.v3.toml.bak` |
| Start and exit | Core | Logon entry, Start menu, tray → Exit | The guard restores after a crash |
| Dock, previews | Optional | `dock.enabled`, tray, bar menu, hot corner | Same switch |
| File search | Optional | Launcher, `f <query>` | Settings → Rebuild index |
| Recent, shelf, drag | Optional | Dock folder tile, bar pill, drop on the pill | Shelf holds links and copies, never the only file |
| Lens, colour, OCR, pin | Optional | `--lens`, `--pick`, `--ocr`, hotkeys, launcher | Escape |
| Audio, media | Optional | Bar, Control Center, media keys | Same control |
| Network, Bluetooth, LocalSend | Optional | Control Center, Network hub | Same control |
| Games, frame cap | Optional | Launcher, Gaming hub | Per game: Always open launcher |
| AI usage | Optional | Bar module, `Ctrl+Alt+A` | Remove the account; Find AI accounts off |
| Notes, focus timer | Optional | Clock panel | `notes.json` |
| System actions | Optional | Launcher commands, power menu | Confirmed first; cleanup shows a preview |
| Alt+Tab, Keep title bars in reach, window styler, tiler, hard lock, pausing Windows hosts | Experimental | Settings, off by default | Same switch, Restore Windows |

## Data on this PC

| File | Purpose | Kept until |
|---|---|---|
| `%APPDATA%\AetherShell\config.v3.toml`, `.bak`, `.pre-v5`, `.pre-v6` | Settings, last good copy, copies before a schema change | `-PurgeConfig` |
| `config.toml` | Settings of old versions, only read | Never touched |
| `preset_pending.toml`, `.bad.toml` | Undo record of a running preset change | Change is kept or undone |
| `notes.json`, `notes.bad*.json` | Notes; damaged file set aside | Deleted by the user |
| `usage.json` | One score per kind of quick action | Settings → Clear usage history |
| `frecency.json` | Launch counts for launcher ranking | `-PurgeConfig` |
| `ai_accounts.toml` | Extra AI accounts (paths, no secrets needed) | Deleted by the user |
| `backups\` | Registry values saved by the Windows maintenance script | Deleted by the user |
| `%LOCALAPPDATA%\AetherShell\taskbar-journal.json`, `styled-windows.json` | Undo records for taskbar and window styles | Restored |
| `file-index.v3.*.bin` | Names, sizes and times of files | Replaced by the next crawl |
| `shelf.json`, `launch-layouts.json`, `state.toml` | Shelf links, saved layouts, small UI state | Removed in the UI or with the folder |
| `fx-cache.json`, `web-icons\` | Exchange rates; icons of web apps | Refreshed |
| `tasks\*.xml` | Task definition for an opt-in admin game | Overwritten by the next one |
| `diag.log` | Counters only; written with `AETHER_DIAG=1` | Deleted by the user |
| `%TEMP%\AetherLens_*.png`, `aether_lens_search_*.html` | Hand-over of a selection to another app or the browser | Cleaned up by a later capture |

Clipboard history stays in memory (40 entries by default, at most 200). Wi-Fi passwords are wiped after use.

## Network

Every request Snow makes. There is no telemetry and no update check. Requests carry only `AetherShell/1.0` as client name.

| Request | When | Offline |
|---|---|---|
| `open.er-api.com`, then `cdn.jsdelivr.net`, `latest.currency-api.pages.dev` | A currency query, rates older than 6 h. The query is not sent. | Last or built-in rates, marked as old |
| `translate.googleapis.com` | A translation query; sends its text | Link to open in the browser |
| `api.anthropic.com`, `chatgpt.com`, `console.anthropic.com`, `auth.openai.com` | Added AI accounts, or Refresh | Last values, with an error after a failure |
| An `https://` address of a custom AI account | Added by the user | Same |
| Lens engines, web search, quick links | On choice, through the default browser | Browser shows it |
| `224.0.0.167:53317` | Listens for LocalSend, sends nothing | No peers |

## Threads, hooks and timers

| Owner | Runs | Ends |
|---|---|---|
| UI thread | Every window except the switcher and Lens; foreground hooks; window timers | `WM_QUIT` |
| `aether-winkey` | Keyboard hook, chord router | `WM_QUIT`, then unhook and join |
| `aether-switcher` | Alt+Tab window; only with `desktop.alt_tab` | Switch off, exit |
| `aether-shellguard`, `aether-guard-watchdog` | Tray lock, host pausing, 2 s hang check | Restores first, then ends |
| `--guard` process | Waits for the shell process, restores after a crash | Shell ends |
| `aether-wm` | Window styles and tiler; only when on | Restores styles, join |
| `aether-uia` | Focus and change events for assistive tools; only after one asked | Process end |
| `aether-pacer` | Frame ticks | Parks without subscribers, wakes on the next one |
| Worker lanes `jobs, clip, search, web, audio, ai, net, files, v5` | One bounded queue (cap 64, non-blocking `try_send`) each, started on demand | End when idle (20 s); closed at exit |
| `aether-fast`, `aether-slow` | Metrics loops | Stop flag |
| `aether-file-crawl`, `aether-file-watch` | Index | Stop flag, cancelled I/O |
| `aether-icons`, `aether-thumbs-*` | Icons (lazy, queue 64, 15 s idle exit), thumbnails (lazy, queue 1024, 20 s idle exit) | Idle timeout or channel closed |
| `aether-smtc`, `aether-volume-watch`, `aether-brightness`, `aether-brightness-watch`, `aether-tray-uia`, `aether-folder-watch`, `aether-localsend` | Windows notifications & on-demand queries (`aether-brightness` / `aether-tray-uia` idle-exit after 30 s; `aether-brightness-watch` exits immediately when no WMI panel exists; SMTC queue bounded to 64) | Idle timeout or dropped by owner |
| `aether-shelf`, `aether-recent`, `aether-recycle`, `aether-settings-*` | One file or tray task each, never on the UI thread | Task done |

Rules: results carry a generation or the window they belong to, and an old one is dropped. Worker queues are bounded and non-blocking from the UI thread. File and network waits
never happen under a lock the UI thread takes. The config is written
only by `ConfigStore`; Windows is restored only by `desktop_preset`, `shell_guard` and `guard_role`.
