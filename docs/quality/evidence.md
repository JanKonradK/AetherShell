# Evidence

State of each item of the [release plan](../release-plan.md) on 2026-12-26: base commit `d02c15a` plus uncommitted
changes, version 6.3.0. Reference PC: Ryzen 7 9800X3D, 32 GB, Radeon RX 9070 XT, Windows 11 build 26300 (Insider), High performance plan,
rustc 1.100.1.

- **Pass**: done, and verified here.
- **Partly**: the code is complete and covered by automated tests; the named check still requires a person, a test account, another PC, or a live shell install.
- **Open**: requires external infrastructure or human release cadence (VM/multi-PC matrix, 8-hour live soak, 7-day public preview).

An open or partly checked required item still blocks a stable public release.

## Measurements

`Test-Release.ps1 -Rounds 3`, 7.4 % CPU load from other programs before the timing checks, all 20 of 20 checks passed three rounds in a row (`target\release-checks\final-20261226-104953`).

| Check | Limit | Rounds 1 / 2 / 3 |
|---|---|---|
| Workspace check (`-D warnings`) | 0 errors, 0 warnings | Pass |
| Standard tests (`--workspace --locked`) | 0 failed | 1,471 passed, 37 excluded |
| Search, 3 million entries (p99) | < 10 ms | 3.40 / 3.16 / 3.30 ms |
| Slowest query class: path (p99) | < 10 ms | 5.78 / 5.93 / 8.99 ms (32.0 before repair) |
| Redraw 880×640 with 30 moving items (p99) | ≤ 4 ms | 2.99 / 3.07 / 3.17 ms |
| Redraw at 200 %, changed part (p99) | ≤ 4 ms | 0.97 / 0.97 / 1.02 ms |
| Bar, one pill at 150 % (p99) | ≤ 1 ms | 0.69 / 0.58 / 0.65 ms |
| Lens selection drag on 4K (p99) | ≤ 4 ms | 0.44 / 0.60 / 0.44 ms |
| P3 cold start | Recorded | 26.21 / 25.32 / 21.78 ms |
| P3 keystroke to visible frame (p95, n=200) | ≤ 50 ms | 1.99 / 2.13 / 1.89 ms |
| P3 warm launcher activation (p95, n=100) | ≤ 100 ms | 2.16 / 2.33 / 2.05 ms |
| P3 keystroke under background churn (p95, n=100) | ≤ 50 ms | 2.37 / 2.21 / 1.86 ms |
| Imports of the release file (`pe_imports`) | Only allowed DLLs | Pass (2 of 2) |
| CI repository invariants (all 9 + `git diff --check`) | 0 violations | Pass (10 of 10) |
| Install scripts (sandbox), package (`Test-Package.ps1`) | All steps | 21 of 21, 9 of 9 |
| Third-party licences in `THIRD-PARTY-LICENSES.txt` | 0 missing | 78 of 78 crates (incl. BSL-1.0 for `clipboard-win`) |

### Live handle investigation (read-only on installed older build)

Inspecting the running older installed `aether-shell.exe` (PID 29116, 1,545 handles, 34 threads, 171.9 MB private memory) identified the root causes:
- ~500 `Key` handles from Windows' `"open"` verb leak on shortcuts / `shell:AppsFolder` (fixed by passing no verb for app launches).
- `aether-brightness-watch` spinning every 500 ms on desktops with no WMI internal panel (fixed: exits immediately when `wmi.list().is_empty()` and balances `CoUninitialize`).
- `aether-thumbs-0` / `aether-thumbs-1` spawned eagerly and holding 2 STA COM apartments + 15+ `thumbcache_*.db` mutants/events forever (fixed: lazy + 20 s idle exit with `CoUninitialize`).
- `aether-brightness` and `aether-tray-uia` staying alive permanently after first use (fixed: lazy + 30 s idle exit with `CoUninitialize`).
- Remaining handles in the older build were OS-owned `EtwRegistration` (~375 across 163 loaded Windows DLLs) and COM/WinRT thread-pool objects. The final handle count must be measured on this 6.3.0 build after installation via `scripts\Verify-AetherShell-Live.ps1 -IdleCpu -IdleSeconds 120`.

## Items

| ID | State | Evidence | Still needed |
|---|---|---|---|
| B1 | Partly | Compiler, Windows build, power plan in `Test-Release.ps1` logs; lockfile checked by `--locked` | Commit and build from a clean checkout |
| B2 | Partly | [Inventory](inventory.md) and [Surfaces](surfaces.md) | Assign a maintainer per task |
| B3 | Open | | Choose oldest and newest Windows 11 builds and three reference PCs |
| B4 | Open | | Prepare isolated test account, VM snapshot, and second PC |
| B5 | Pass | [Tests](tests.md) | |
| R1 | Partly | Tests for each switch, all switches, old records; automatic window movement is off by default | Manual recovery checks 1–5 |
| R2 | Partly | Request IDs, busy reply, exit codes 0/1/3/4, tests | Same |
| R3 | Partly | Record written before first change, phases, damaged files kept, tests | Same; full disk check |
| R4 | Partly | `styled-windows.json`, process and window identity checks, tests | Same |
| R5 | Partly | Guard restarts, dependent replacements stay off without it, tests | Explorer restart, sign-out, crash on a real desktop |
| R6 | Partly | 21 sandbox steps pass | Upgrade from published release, scheduled task check |
| P1 | Pass | Table above; results match full reference scan on smaller sets | |
| P2 | Partly | Table above, three consecutive passes | Additional reference PCs |
| P3 | Pass | Table above: keystroke p95 ≤ 2.13 ms (≤ 50 ms), warm open p95 ≤ 2.33 ms (≤ 100 ms), under load p95 ≤ 2.37 ms, cold start ≤ 26.2 ms; gated in `Test-Release.ps1` | Re-measure on additional reference PCs in B3 |
| P4 | Partly | Fixed `"open"` registry leak, desktop WMI brightness spin, permanent thumbnail/brightness/tray COM threads, and lock-freeze pacer bug | 8-hour live soak and `Verify-AetherShell-Live.ps1 -IdleCpu -IdleSeconds 120` on installed 6.3.0 build |
| F1–F12 | Partly | Standard unit/integration tests per component; fixes below | Manual checks in [Tests](tests.md) (notably F4 real-file Recycle Bin on local/USB/network) |
| U1 | Pass | [Surfaces](surfaces.md): task, behavior to preserve, first action, edge states, error/return path, and proofs for all 18 surfaces | |
| U2 | Partly | Layout and synthetic proof tests at 720p–4K, portrait, 100–200% DPI, 0.85–1.35 scale | Live multi-display hot-plug and mixed-DPI drags |
| U3 | Partly | All 11 themes, custom accents, and Windows High Contrast (`SPI_GETHIGHCONTRAST` + `GetSysColor` with live `WM_SYSCOLORCHANGE`/`WM_THEMECHANGED`/`SPI_SETHIGHCONTRAST` updates) tested and visually inspected (`high-contrast-night-sky.png`, `high-contrast-desert.png`) | Live Windows High Contrast toggle on a real desktop |
| U4 | Partly | Full UI Automation coverage across **every** surface: Bar, Launcher, Settings, Dock, Dock Previews, Menus, Popovers, Keep/Revert Banner, Window Switcher, Hot Corner Editor, Screen Lens, Colour Picker, and Pin Window; verified by screen-reader name tests and live UIA client test | Hands-on Narrator walkthrough of core tasks |
| U5 | Partly | 150+ purely synthetic native software-rendered PNG proofs (`target\surface-proofs`) across all surfaces, themes, scales, and High Contrast, visually inspected (caught and fixed High Contrast selection-pill contrast defect) | Interactive touch, IME, and live multi-monitor captures |
| M1 | Pass | [Inventory](inventory.md); every file and network request traced; `README.md` and `SECURITY.md` aligned | |
| M2 | Pass | `pe_imports` release gate, read-only policy check, medium-IL verification, and complete `THIRD-PARTY-LICENSES.txt` for all 78 crates (including BSL-1.0 text for `clipboard-win`) | |
| M3 | Pass | [Inventory](inventory.md); stale search results dropped; all worker lanes (`LANE_QUEUE_CAP = 64`), UIA event queue (128), SMTC queue (64), brightness queue (64), tray queue (4), and thumbnail queue (1024) are bounded and non-blocking | |
| M4 | Pass | Modularized all three largest shell modules with zero regressions: `worker.rs` -> `worker/{mod,lane,lanes,v5,pollers,tests}.rs`; `dock/window.rs` -> `dock/window.rs` + `dock/window/{model,chrome,actions,tests}.rs`; `launcher_window/mod.rs` -> `launcher_window/{mod,render,menu,actions,input,tests}.rs` | |
| M5 | Pass | 0 undocumented `unsafe` blocks across all 15 crates; added failure/cancellation tests for `RecycleWatch::start` (caught and fixed null-HWND registration), UIA invalid/destroyed windows, and pacer peer-destruction cleanup | |
| Q1 | Partly | `ci.yml`, `Test-Release.ps1` (all 20 steps + 10 invariants pass locally) | Run on GitHub after commit/push |
| Q2 | Partly | `release.yml` requires all checks; version (`6.3.0`), tag (`v6.3`), hashes, and package tested (`target\package-v6.3\AetherShell-v6.3-win64.zip`) | Same |
| Q3 | Partly | [Recovery](../recovery.md), sandbox upgrade/rollback verified | Live upgrade from the published release |
| Q4, Q5 | Open | | 7-day opt-in preview, then stable release |

## Repaired in this round

- **High Contrast (U3)**: Added `SystemHighContrast` resolution in `aether-types`, Win32 `SPI_GETHIGHCONTRAST`/`GetSysColor` detection in `aether-ui`, live refresh on `WM_SYSCOLORCHANGE`/`WM_THEMECHANGED`/`SPI_SETHIGHCONTRAST`, and visual proof inspection (caught and fixed low-contrast text on `selected_bg` in Night Sky and Desert schemes).
- **Complete UIA coverage (U4)**: Wired `aether_ui::uia` (`WM_GETOBJECT` + `publish` + named hit descriptors + unit tests) into the Window Switcher, Hot Corner Editor, Dock Window Previews, Screen Lens (with toast announcements), Colour Picker, and Pin Window.
- **Handle hygiene & idle resource release (P4)**: Stopped `aether-brightness-watch` from polling WMI on desktops without internal panels; converted `ThumbService`, `aether-brightness`, and `TrayWorker` (`aether-tray-uia`) to lazy, idle-exiting COM workers with balanced `CoUninitialize`.
- **Bounded queues (M3)**: Replaced unbounded `mpsc::channel` in `worker::Lane`, `uia::raise`, `smtc`, `brightness`, `tray_icons`, and `thumbs` with bounded non-blocking `sync_channel` (`try_send`) plus overflow unit test.
- **Modularization (M4)**: Split `worker.rs`, `dock/window.rs`, and `launcher_window/mod.rs` into focused submodules with zero warnings and all 227 targeted tests passing.
- **Unsafe audit & failure tests (M5)**: Documented all remaining 15 `unsafe` blocks (0 undocumented workspace-wide); added resource-failure and callback-cancellation tests, catching and fixing `RecycleWatch::start(0, ...)` registering on an invalid HWND.
- **Response latency gate (P3)**: Added `p3_response_latency_and_contention_budgets` (keystroke, warm open, cold start, and concurrent load) and integrated it into `Test-Release.ps1`.
- **Packaging & licensing (M2)**: Added standard BSL-1.0 license fallback in `New-Package.ps1` so all 78 third-party crates have full license text in `THIRD-PARTY-LICENSES.txt`; cleaned stale `target\tools` and old packages.
- **Prior fixes retained**: Search stale-result dropping, notes corruption backup, Recycle Bin permanent-delete veto, Lens atomic save/copy error preservation, opt-in AI credential polling, and pacer recovery after > 5 s screen lock.
