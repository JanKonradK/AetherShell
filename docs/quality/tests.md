# Tests and gates

`cargo test` runs everything that is safe on any PC. The rest is listed here. Never run all ignored tests together:
some type on the real desktop, move windows or change Windows settings for a moment.

## Automatic

| Gate | Where |
|---|---|
| Build, standard tests, repository rules, imports, install scripts | CI on every change (`ci.yml`) |
| All of these plus package content, for the exact tag | `release.yml` |
| Timing gates, three times in a row | `scripts\Test-Release.ps1` on a quiet PC |

GitHub runners are shared, so timing gates never run there. A failed timing gate on a busy PC (over 10 % CPU before the
start; the script records it) proves nothing: repeat it on a quiet one, never raise the limit.

| Timing gate | Limit |
|---|---|
| `query_latency_three_million`, `query_classes` (8 kinds of query, 1,000 samples each) | p99 < 10 ms |
| `bench_transformed_880x640_p99`, the 200 % DPI partial redraw | p99 ≤ 4 ms |
| `retained_bar_pill_dirty_p99` | p99 ≤ 1 ms |
| `compose_4k` (Lens drag) | p99 ≤ 4 ms |
| `p3_response_latency_and_contention_budgets` (keystroke, warm open, under load) | keystroke & under load p95 ≤ 50 ms; warm open p95 ≤ 100 ms |

## Ignored tests

Run one at a time: `cargo test -p <crate> -- --ignored --nocapture <name>`.

| Test | Crate | Kind | Run it when |
|---|---|---|---|
| `query_classes`, `compose_4k`, `p3_response_latency_and_contention_budgets` | files, lens, shell | Release benchmark | `Test-Release.ps1` |
| `real_drives`, `real_watch_churn` | files | Reads all drives, minutes | The index changed |
| `live_scan`, `live_applets_exist` | files, system, launcher | Reads this PC | App or host detection changed |
| `print_live_discovery`, `validate_live_game_approvals` | games, shell | Reads installed games | Game discovery changed |
| `live_t3_caches` | ai | Reads AI caches | AI parsing changed |
| `live_https` | ai | Network, no account | HTTP code changed |
| `live_dump` | audio | Reads the mixer | Audio code changed |
| `live_policy_reapply` | audio | Writes the current default device again | Same, no call running |
| `mouse_settings_round_trip`, `dark_mode_round_trip`, `unsupported_refresh_leaves_display_alone` | system | Writes current Windows settings again | `input_spi` changed |
| `live_tray_snapshot` | system | Needs `AETHER_LIVE_TRAY=1` and Explorer | Tray code changed |
| `live_recycle_throwaway_file`, `live_refuses_permanent_delete_on_oversized_sparse_file` | system | Needs `AETHER_LIVE_RECYCLE=1`; tests real Recycle Bin move and 2 TiB 0-byte sparse-file refusal | `recycle` changed |
| `native_device_census` | shell | Reads hardware | Connectivity changed |
| `native_switcher_proof`, `native_frame_proof`, `native_own_dock_proof` | shell | Pictures into `AETHER_DISPLAY_PROOFS`; the last two show the PC's own apps, never publish them | That surface changed |
| `native_live_previews` | shell | Shows a window shortly | Previews changed |
| `native_dual_display_routing`, `native_layout_placement` | shell | Two displays, extended desktop | Display code changed |
| `first_cards_time`, `ring_cost`, `turning_ring_cpu`, `redraw_cost` | shell | Measurement without a gate, release build | That surface changed |
| `live_alt_tab` | shell | **Types on the real desktop.** Nobody may use the PC | `alt_tab` or `win_key` changed |
| `switch_host`, `switch_typist` | shell | Helper processes of `live_alt_tab` | Never alone |

## By hand

Use a test account or a virtual machine with a snapshot, made-up files and no real sign-ins. Write down the Windows build, displays,
scale, theme, input, steps and result. Each line is one check; a check without a record counts as not done.

### Recovery (stops a release)

1. Turn on Full Shell and let the banner run out: Windows is back, the config is as before.
2. Repeat, and end `aether-shell.exe` in Task Manager at 5 s, then both processes. After the first the guard restores; after the second the next start or `--restore-windows` does.
3. Full Shell kept: restart Explorer; sign out and in; restart the PC. The taskbar stays hidden only while Snow runs.
4. Follow every section of [recovery.md](../recovery.md) with the taskbar hidden, using only the text.
5. Restore twice in a row. The second changes nothing and exits with 0.
6. Upgrade from the last release with a used profile, then `-Rollback -RestoreConfig`, then remove.
7. Full disk and a read-only `%APPDATA%\AetherShell`: every failure is shown, none claims success.

### Features

| ID | Check by hand |
|---|---|
| F1 | Change date, time zone, 12/24 h and primary display while Snow runs. |
| F2 | Type with an IME (Japanese) in the launcher; start an app whose target was deleted. |
| F3 | Dock on all four edges with auto-hide; two windows of one app; drop outside; Escape during a drag. |
| F4 | Unplug a USB drive with shelf files on it and plug it in again. Recycle one **throwaway** file from Recent and find it in the Recycle Bin; try the same on a USB stick and a network share: Snow must refuse when Windows would delete for good. |
| F5 | Capture across two displays with different scale, one left of the primary. Copy while another app holds the clipboard. |
| F6 | Unplug the headset during playback; switch the default device; mute with the key. |
| F7 | Airplane mode; wrong Wi-Fi password; cancel in LocalSend. |
| F8 | One direct-launch game with an overlay-free fullscreen; exit; Dock, bar and hosts are back. |
| F9 | No network, wrong token, Find AI accounts off. |
| F10 | Break `config.v3.toml` with an editor while Snow runs and while it does not. |
| F11 | Alt+Tab: quick tap, hold, Shift, release over a game, lock with Alt held. `Win+Tab`, `Ctrl+Tab`, `Ctrl+Alt+Tab` stay with Windows. |
| F12 | Storage cleanup: change a file between preview and confirmation. |

### Interface

1. 1280×720, 1920×1080, 2560×1440 and 3840×2160; 100, 125, 150, 175 and 200 %; portrait; unplug a display while a panel is open on it.
2. All eleven themes, both Hearth modes, Glass, high contrast, animations off.
3. Restore Windows, the launcher, Settings and exit with the keyboard only, then with Narrator: name, role, value, state and focus are spoken.
4. Eight hours with 1,000 panel openings, sleep, lock and display changes. Compare `Verify-AetherShell-Live.ps1` after warm-up and at the end.
