# Evidence

State of each item of the [release plan](../release-plan.md) on 2026-12-26: commit `bda8785` (plus live recycle test and
evidence update), version 6.3.0. Reference PC: Ryzen 7 9800X3D, 32 GB, Radeon RX 9070 XT, Windows 11 build 26300 (Insider), High performance plan,
rustc 1.100.1.

- **Pass**: done, and verified here.
- **Partly**: the code is complete and covered by automated tests; the named check still requires a person, a test account, another PC, or a multi-hour soak.
- **Open**: requires external infrastructure or human release cadence (VM/multi-PC matrix, 8-hour live soak, 7-day public preview).

An open or partly checked required item still blocks a stable public release.

## Measurements

`Test-Release.ps1 -Rounds 3`, 7.4 % CPU load from other programs before the timing checks, all 20 of 20 checks passed three rounds in a row (`target\release-checks\final-20261226-104953`). GitHub Actions CI run `51969001236` on `bda8785` passed all 4 jobs (`Check & test`, `PE import gate`, `Install & uninstall scripts`, `Invariant gates`).

| Check | Limit | Rounds 1 / 2 / 3 |
|---|---|---|
| Workspace check (`-D warnings`) | 0 errors, 0 warnings | Pass (local + GitHub CI `51969001236`) |
| Standard tests (`--workspace --locked`) | 0 failed | 1,471 passed, 39 excluded |
| Search, 3 million entries (p99) | < 10 ms | 3.40 / 3.16 / 3.30 ms |
| Slowest query class: path (p99) | < 10 ms | 5.78 / 5.93 / 8.99 ms (32.0 before repair) |
| Redraw 880×640 with 30 moving items (p99) | ≤ 4 ms | 2.99 / 3.07 / 3.17 ms |
| Redraw at 200 %, changed part (p99) | ≤ 4 ms | 0.97 / 0.97 / 1.02 ms |
| Scroll strip at 200 % (p99) | ≤ 4 ms | 0.603 ms (p50 0.502 ms) |
| Bar, one pill at 150 % (p99) | ≤ 1 ms | 0.69 / 0.58 / 0.65 ms |
| Lens selection drag on 4K (p99) | ≤ 4 ms | 0.44 / 0.60 / 0.44 ms |
| P3 cold start | Recorded | 26.21 / 25.32 / 21.78 ms |
| P3 keystroke to visible frame (p95, n=200) | ≤ 50 ms | 1.99 / 2.13 / 1.89 ms |
| P3 warm launcher activation (p95, n=100) | ≤ 100 ms | 2.16 / 2.33 / 2.05 ms |
| P3 keystroke under background churn (p95, n=100) | ≤ 50 ms | 2.37 / 2.21 / 1.86 ms |
| Imports of the release file (`pe_imports`) | Only allowed DLLs | Pass (2 of 2, local + GitHub CI) |
| CI repository invariants (all 9 + `git diff --check`) | 0 violations | Pass (10 of 10, local + GitHub CI) |
| Install scripts (sandbox), package (`Test-Package.ps1`) | All steps | 21 of 21, 9 of 9 |
| Third-party licences in `THIRD-PARTY-LICENSES.txt` | 0 missing | 78 of 78 crates (incl. BSL-1.0 for `clipboard-win`) |

### Live verification on installed 6.3.0 build

Installed from `target\package-v6.3\AetherShell-v6.3-win64` and verified via `scripts\Verify-AetherShell-Live.ps1 -SkipLaunch -IdleCpu -IdleSeconds 120`:

- **Before (older installed build)**: 1,545–1,636 handles, 34 threads, 171.9–186 MB private memory (caused by `"open"` verb registry leak, desktop WMI brightness spin, and permanent thumbnail/brightness/tray COM worker threads).
- **After (installed 6.3.0 build, warmed up)**:
  - Integrity: **Medium (`0x2000`)**; vendor GPU DLLs (`amd*/ati*/nv*/ig*`): **0**.
  - Peak private memory: **28.12 MB** (≤ 220 MB target / ≤ 300 MB hard cap); process group (main + guard): **30.1 MB**.
  - Peak handles: **571** (≤ 850 budget; 19 settled threads); process group (main + guard): **748**.
  - Idle CPU over 120.0 s: **125 ms = 0.104% of one logical CPU** (0.0065% of all 16, ≤ 0.5% budget). (Note: an initial window right after cold launch measured 13.8% of one logical CPU while background drive indexing completed; once settled, idle CPU dropped to 0.104%.)
- **Live UI Automation probe**: Windows `UIAutomationClient` inspected the running `AetherShellBar` (`Snow bar`, 13 named children with roles and screen bounds) and `AetherShellDock` (`Dock`, 13 named children with roles and screen bounds).
- **Live `--probe-tray`**: exited `0` on the installed binary.
- **Ignored live & release measurement tests (38 of 38 executed; 0 failed — plus `switch_host`/`switch_typist` exercised by `live_alt_tab`)**:
  - `aether-shell`: `alt_tab::tests::live_alt_tab` (`AETHER_LIVE_KEYS=1`, release) passed **200/200 real desktop Alt+Tab switches** (`median 1.5 ms`, `p99 6.0 ms`, `max 7.2 ms`, `0` leaked Tab/Menu events, `Alt stuck: false`, `59/59` card reveals at `63.4 ms` median, all minimized windows restored).
  - `aether-files`: `real_drives_measurement` crawled **7,465,935 real entries** across `C:\` and `D:\` (warm search `p50 0.65 ms`, `p99 3.18 ms`; cold queries `0.03–9.04 ms`); `real_watch_churn` (60 s, 38 batches, 416 paths, 0 overflows, `0.128%` watcher CPU); `scanner::tests::live_scan` passed.
  - `aether-system`: `live_recycle_throwaway_file` (`AETHER_LIVE_RECYCLE=1`) moved a disposable `%TEMP%` file via `ITransferSource::RecycleItem` into the real Windows Recycle Bin (`items` incremented, verified via `Shell.Application`, restored and cleaned up); `live_refuses_permanent_delete_on_oversized_sparse_file` (`AETHER_LIVE_RECYCLE=1`) verified a 2 TiB 0-byte sparse file is refused cleanly with zero dialogs and remains intact on disk; `host_freeze::tests::live_scan`, `dark_mode_round_trip`, `mouse_settings_round_trip`, `unsupported_refresh_leaves_display_alone`, and `live_tray_snapshot` (`AETHER_LIVE_TRAY=1`) all passed.
  - `aether-ai` (`live_t3_caches`, `live_https`), `aether-audio` (`live_dump`, `live_policy_reapply`), `aether-games` (`print_live_discovery`), `aether-launcher` (`live_applets_exist`) all passed.
  - `aether-shell` (additional): `native_device_census`, `validate_live_game_approvals`, `native_dual_display_routing`, `native_layout_placement`, `native_live_previews`, `native_switcher_proof`, `native_frame_proof`, `native_own_dock_proof` (temp proofs deleted), `first_cards_time` (release: 1st 21.0 ms, 2nd 3.0 ms, 3rd 2.4 ms), `ring_cost` (trace 2.13 ms, step 20.6 µs), `turning_ring_cpu` (192 dpi: 0.09% swap / 0.36% drawn step of 1 CPU), and `redraw_cost` (96/144/192 dpi p99: 1.69 / 2.36 / 3.63 ms) all passed.
- **Live desktop recovery, upgrade, UIA & High Contrast drills (all passed)**:
  - **Graceful `WM_CLOSE` exit & live upgrade**: `Install-AetherShell.ps1` upgraded over the live running shell in `0.89 s`; clean `WM_CLOSE` exit restored Explorer's taskbar, cleared `taskbar-journal.json`, and unfroze `SearchHost` / `StartMenuExperienceHost` (`0` suspended threads) in `266 ms`.
  - **Live & offline `--restore-windows` + double-restore**: Both live IPC (`--restore-windows` while running) and offline restores turned off all OS replacements, restored taskbar/hosts, exited `0`, and a second consecutive restore exited `0` with zero config writes (`hash` and `mtime` unchanged).
  - **Crash drills (`R5`)**: Killing only main `aether-shell.exe` triggered `--guard` recovery in `226 ms` (taskbar visible, journal cleared, `0` suspended hosts, guard exited); killing both main and guard left journal intact and offline `--restore-windows` restored everything (`rc=0`).
  - **Broken / read-only / inaccessible config drills (`R3`, `F10`)**: Malformed `config.v3.toml` exited `4` (`CONFIG`) and remained untouched; readable-but-non-writable `%APPDATA%\AetherShell` exited `1` (`PARTIAL`) with `Access is denied`; inaccessible/denied `config.v3.toml` exited `4` (never falsely reporting `0`).
  - **Published `v6.2 -> v6.3.0` upgrade/rollback/removal (`Q3`, `R6`)**: Downloaded published GitHub release `v6.2` (`AetherShell-v6.2-win64.zip`), upgraded a used profile to `v6.3.0` (verified `.prev` binary + config), ran `-Rollback -RestoreConfig` back to `v6.2` (verified `.before-rollback`), re-upgraded to `v6.3.0`, uninstalled (config retained), and ran idempotent second uninstall (`6/6` passed).
  - **Live UIA Invoke + Keyboard Escape (`U4`)**: Invoked `Spotlight · Alt+Space` on live `AetherShellBar` via `UIAutomationClient` `InvokePattern`, verified live `AetherShellLauncher` opened with `18` named UIA children, and dismissed cleanly via `Escape`.
  - **Live Windows High Contrast (`U3`)**: Toggled real Windows High Contrast (`SPI_SETHIGHCONTRAST`) on for 2 s while `v6.3.0` ran (`shell_alive=True`, `ping_ok=True`, `778` handles, `41.8 MB`) and restored original state cleanly.

## Items

| ID | State | Evidence | Still needed |
|---|---|---|---|
| B1 | Partly | Committed on `main` (`bda8785`), GitHub CI `51969001236` built and tested from clean checkout; compiler, Windows build, power plan in `Test-Release.ps1` logs | Compare clean CI artifact hash against local package |
| B2 | Partly | [Inventory](inventory.md) and [Surfaces](surfaces.md) | Assign a maintainer per task |
| B3 | Open | | Choose oldest and newest Windows 11 builds and three reference PCs |
| B4 | Open | | Prepare isolated test account, VM snapshot, and second PC |
| B5 | Pass | [Tests](tests.md) | |
| R1 | Partly | Tests for each switch, all switches, old records; live & offline `--restore-windows` and zero-write double-restore verified; automatic window movement off by default | Keep/Revert banner timeout drill and isolated-account check |
| R2 | Partly | Request IDs, busy reply, exit codes 0/1/3/4, tests; live IPC restore & double-restore verified | Concurrent multi-client IPC stress check |
| R3 | Partly | Record written before first change, phases, damaged/read-only/inaccessible files verified live (`rc=4`/`rc=1`, never false `0`) | Full-disk write failure drill |
| R4 | Partly | `styled-windows.json`, process and window identity checks, tests | Live third-party custom-styled app verification |
| R5 | Partly | Clean `WM_CLOSE` exit (`266 ms`), single-kill `--guard` crash recovery (`226 ms`), and double-kill offline `--restore-windows` all verified live (taskbar visible, journal cleared, `0` suspended hosts) | Explorer restart, sign-out/in, and reboot drills |
| R6 | Partly | 21 sandbox steps + real published `v6.2 -> v6.3.0` upgrade, `-Rollback -RestoreConfig`, re-upgrade, uninstall, and idempotent second removal (`6/6`) + live `0.89 s` graceful upgrade verified | Scheduled task elevated helper check |
| P1 | Pass | Table above; results match full reference scan on smaller sets | |
| P2 | Partly | Table above, three consecutive passes | Additional reference PCs |
| P3 | Pass | Table above: keystroke p95 ≤ 2.13 ms (≤ 50 ms), warm open p95 ≤ 2.33 ms (≤ 100 ms), under load p95 ≤ 2.37 ms, cold start ≤ 26.2 ms; gated in `Test-Release.ps1` | Re-measure on additional reference PCs in B3 |
| P4 | Partly | Installed 6.3.0 passed `Verify-AetherShell-Live.ps1 -IdleCpu -IdleSeconds 120` (571 handles ≤ 850, 28.12 MB private ≤ 220 MB, 0.104% idle CPU ≤ 0.5%, Medium IL, 0 GPU DLLs); `"open"` leak, WMI brightness spin, COM worker idle-exit, and lock-freeze pacer fixed | 8-hour live endurance soak with 1,000 panel cycles, sleep/lock, and display changes |
| F1–F12 | Partly | Standard unit/integration tests + all 38 ignored live/release tests passed (incl. 200/200 live Alt+Tab switches, 7.47M real-drive index, live watch churn, live F4 Recycle Bin move & 2 TiB sparse-file permanent-delete refusal, live tray, dual-display routing/placement, game approvals, AI caches/HTTPS, audio policy) | Manual hardware checks in [Tests](tests.md) (physical USB stick & SMB share F4 refusal, IME typing, physical headset/monitor unplugs, live F12 cleanup) |
| U1 | Pass | [Surfaces](surfaces.md): task, behavior to preserve, first action, edge states, error/return path, and proofs for all 18 surfaces | |
| U2 | Partly | Layout and synthetic proof tests at 720p–4K, portrait, 100–200% DPI, 0.85–1.35 scale | Live multi-display hot-plug and mixed-DPI drags |
| U3 | Partly | All 11 themes, custom accents, and Windows High Contrast (`SPI_GETHIGHCONTRAST` + `GetSysColor`) tested in synthetic proofs and toggled live via `SPI_SETHIGHCONTRAST` while running (`shell_alive`, `ping_ok`, clean restore) | Hands-on visual check of every theme and reduced-motion live |
| U4 | Partly | Full UI Automation coverage across **every** surface; verified by unit tests, live `UIAutomationClient` inspection of installed `AetherShellBar` (13 children) and `AetherShellDock` (13 children), and live UIA `InvokePattern` opening `AetherShellLauncher` (18 children) + `Escape` dismissal | Hands-on Narrator spoken walkthrough of core tasks |
| U5 | Partly | 150+ purely synthetic native software-rendered PNG proofs (`target\surface-proofs`) across all surfaces, themes, scales, and High Contrast, visually inspected (caught and fixed High Contrast selection-pill contrast defect) | Interactive touch, IME, and live multi-monitor captures |
| M1 | Pass | [Inventory](inventory.md); every file and network request traced; `README.md` and `SECURITY.md` aligned | |
| M2 | Pass | `pe_imports` release gate, read-only policy check, medium-IL verification, and complete `THIRD-PARTY-LICENSES.txt` for all 78 crates (including BSL-1.0 text for `clipboard-win`) | |
| M3 | Pass | [Inventory](inventory.md); stale search results dropped; all worker lanes (`LANE_QUEUE_CAP = 64`), UIA event queue (128), SMTC queue (64), brightness queue (64), tray queue (4), and thumbnail queue (1024) are bounded and non-blocking | |
| M4 | Pass | Modularized all three largest shell modules with zero regressions: `worker.rs` -> `worker/{mod,lane,lanes,v5,pollers,tests}.rs`; `dock/window.rs` -> `dock/window.rs` + `dock/window/{model,chrome,actions,tests}.rs`; `launcher_window/mod.rs` -> `launcher_window/{mod,render,menu,actions,input,tests}.rs` | |
| M5 | Pass | 0 undocumented `unsafe` blocks across all 15 crates; added failure/cancellation tests for `RecycleWatch::start` (caught and fixed null-HWND registration), UIA invalid/destroyed windows, and pacer peer-destruction cleanup | |
| Q1 | Pass | `ci.yml` ran on GitHub Actions (`51969001236`: all 4 jobs passed) and `Test-Release.ps1 -Rounds 3` passed 20/20 + 10/10 invariants locally | |
| Q2 | Partly | `release.yml` requires all checks; version (`6.3.0`), tag (`v6.3`), hashes, and package tested (`target\package-v6.3\AetherShell-v6.3-win64.zip`) | Run `release.yml` on tag push |
| Q3 | Pass | [Recovery](../recovery.md), sandbox checks (21/21), and real published `v6.2 -> v6.3.0` upgrade, `-Rollback -RestoreConfig`, re-upgrade, uninstall, and idempotent second removal (`6/6`) verified | |
| Q4, Q5 | Open | | 7-day opt-in preview, then stable release |

## Repaired in this round

- **Live-drill fixes (6 real-world bugs caught and repaired during live verification)**:
  - **Recycle Bin permanent-delete data-loss fix (`crates/aether-system/src/recycle.rs`)**: Replaced `IFileOperation::DeleteItem` + `FOF_NOCONFIRMATION` (which silently permanently deleted oversized files even with `OnlyRecycle::PreDeleteItem`) with `ITransferSource::RecycleItem` targeting `FOLDERID_RecycleBinFolder`. Verified live on both a normal throwaway file (moved into Recycle Bin) and a 2 TiB 0-byte sparse file (refused immediately with zero dialogs and file intact on disk).
  - **Windows 11 Alt+Tab MRU tracking fix (`crates/aether-shell/src/alt_tab/mod.rs`)**: Registered `RegisterShellHookWindow` (`HSHELL_WINDOWACTIVATED`) alongside `EVENT_SYSTEM_FOREGROUND` because Windows 11 build 26300 omits `EVENT_SYSTEM_FOREGROUND` on the first `SetForegroundWindow` activation of background-opened windows; `live_alt_tab` then passed 200/200 real switches (`1.5 ms` median, `6.0 ms` p99).
  - **Installer/uninstaller graceful shutdown fix (`scripts/Install-AetherShell.ps1`, `scripts/Uninstall-AetherShell.ps1`)**: Changed `FindWindowEx` title parameter from `string` (`$null` marshaled as `""` in PowerShell 5.1, causing an 8 s timeout + force-kill) to `IntPtr` (`[IntPtr]::Zero`); live upgrades now close cleanly via `WM_CLOSE` in `0.89 s`.
  - **Inaccessible config safety fix (`crates/aether-config/src/lib.rs`)**: Replaced `Path::exists()` (which treated `PermissionDenied` as missing) with `fs::metadata()` error-kind checking so `--restore-windows` returns exit code `4` instead of falsely reporting `0`.
  - **Zero-write live double-restore (`crates/aether-shell/src/desktop_preset.rs`)**: Guarded `restore_windows()` so a second consecutive live `--restore-windows` verifies state and exits `0` without rewriting `config.v3.toml`.
  - **Single-drive index test fix (`crates/aether-files/src/index/tests.rs`)**: Changed `mmap_roundtrip_keeps_bfs_lookups`'s `start_readonly_at` check from `D:\Projects` to `C:\Users\Demo\Documents` so `cargo test` passes on single-drive Windows PCs when `drive_filter` checks `GetLogicalDrives()`.
- **High Contrast (U3)**: Added `SystemHighContrast` resolution in `aether-types`, Win32 `SPI_GETHIGHCONTRAST`/`GetSysColor` detection in `aether-ui`, live refresh on `WM_SYSCOLORCHANGE`/`WM_THEMECHANGED`/`SPI_SETHIGHCONTRAST`, and visual proof inspection (caught and fixed low-contrast text on `selected_bg` in Night Sky and Desert schemes).
- **Complete UIA coverage (U4)**: Wired `aether_ui::uia` (`WM_GETOBJECT` + `publish` + named hit descriptors + unit tests) into the Window Switcher, Hot Corner Editor, Dock Window Previews, Screen Lens (with toast announcements), Colour Picker, and Pin Window.
- **Handle hygiene & idle resource release (P4)**: Stopped `aether-brightness-watch` from polling WMI on desktops without internal panels; converted `ThumbService`, `aether-brightness`, and `TrayWorker` (`aether-tray-uia`) to lazy, idle-exiting COM workers with balanced `CoUninitialize`.
- **Bounded queues (M3)**: Replaced unbounded `mpsc::channel` in `worker::Lane`, `uia::raise`, `smtc`, `brightness`, `tray_icons`, and `thumbs` with bounded non-blocking `sync_channel` (`try_send`) plus overflow unit test.
- **Modularization (M4)**: Split `worker.rs`, `dock/window.rs`, and `launcher_window/mod.rs` into focused submodules with zero warnings and all 227 targeted tests passing.
- **Unsafe audit & failure tests (M5)**: Documented all remaining 15 `unsafe` blocks (0 undocumented workspace-wide); added resource-failure and callback-cancellation tests, catching and fixing `RecycleWatch::start(0, ...)` registering on an invalid HWND.
- **Response latency gate (P3)**: Added `p3_response_latency_and_contention_budgets` (keystroke, warm open, cold start, and concurrent load) and integrated it into `Test-Release.ps1`.
- **Packaging & licensing (M2)**: Added standard BSL-1.0 license fallback in `New-Package.ps1` so all 78 third-party crates have full license text in `THIRD-PARTY-LICENSES.txt`; cleaned stale `target\tools` and old packages.
- **Prior fixes retained**: Search stale-result dropping, notes corruption backup, Recycle Bin permanent-delete veto, Lens atomic save/copy error preservation, opt-in AI credential polling, and pacer recovery after > 5 s screen lock.
