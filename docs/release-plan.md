# AetherShell quality and release plan

The user must always have control of the desktop. Each supported task must give the correct result or a clear recovery action.
The user must be able to return to Windows without AetherShell, a network connection, or a valid configuration file.

This plan covers all 15 crates, the installation scripts, the release package, and the user instructions.
It proposes work. An empty box means that the work needs evidence. See the [evidence](quality/evidence.md) for the state of each item.

## Release decision

Keep the present stable release available. Use a separate test build for this work.
Keep the native Rust architecture, software Direct2D, retained paint, and the existing file associations.
Preserve user choices, keyboard access, and compatibility with old configuration files.

| Class | Scope | Release condition |
|---|---|---|
| Core | Bar, launcher, Settings, tray, configuration, exit, recovery | Each supported task passes on each required system. A failure stops the release. |
| Optional | Dock, search, Lens, media, calendar, connectivity, transfers, gaming, AI | Each feature passes its tests. A service failure affects only that feature. |
| Experimental | Alt+Tab, automatic window movement, advanced styling, hard lock, host suspension | Keep each feature off by default. Require a separate recovery test before promotion. |
| Deferred | New widgets, integrations, themes, effects | Start work after the release criteria pass. Keep the widget proposal separate from current behavior. |

If an optional feature fails, repair it or exclude it from the candidate. Preserve its data.
Check old profiles, presets, shortcuts, and command options for other paths to the feature.
An experimental label does not permit data loss or a failure to restore Windows.
Assess the Windows maintenance scripts separately. Do not run them as part of normal setup.

## 0. Establish the baseline

The audit covered commit `d02c15a` plus local changes. The commit alone cannot reproduce the audit.
The workspace checks and both release import tests passed. The standard suite had 1,439 passes, 35 exclusions, and no failures.
The search benchmark failed three times. The 4K Lens benchmark passed once and failed once.
The audit identified recovery risks in the source. Confirm each risk on an isolated desktop.

- [ ] **B1.** Record the candidate commit, local diff, new files, assets, lockfile, compiler, Windows build, drivers, and power mode.
  Build the candidate from a clean checkout. Compare its contents with the development build.
- [ ] **B2.** List each user task and its entry points. Include shortcuts, tray commands, presets, startup, and command options.
  Assign each task to a maintainer. Record the expected result, failure response, and test ID.
- [ ] **B3.** Select the oldest and newest supported Windows 11 builds. Record exact build numbers.
  Select a minimum system, a normal laptop, and a high-DPI system. Record the support limits before measurements.
- [ ] **B4.** Prepare an isolated account, a virtual machine snapshot, and a physical test system.
  Use synthetic data. Keep a separate recovery tool available outside the installation directory.
- [x] **B5.** Assign each excluded test to a job or a manual procedure.
  Record tests that need real input, network access, user data, or display changes. Never run all excluded tests together.

Start recovery work after B1–B4. Start performance and feature tests on the same baseline.
Complete B5 before the first release candidate. Keep unrelated refactors separate from repairs.

## 1. Make Windows recovery reliable

Start with R1. For each defect, first add a test that shows the failure. Keep the test after the repair.

- [ ] **R1. Complete the state model.** List all Windows changes in `aether-types`, `aether-config`, and `aether-shell`.
  Include Alt+Tab in capture, comparison, preview, application, verification, rollback, and the all-off test.
  Give old records safe defaults. Make automatic window movement opt-in.
  Preserve clipboard consent, the previous display, and unrelated preferences.
  Test each switch alone and all switches together. Repeat Restore twice.
- [ ] **R2. Confirm completion.** Give each restore request an identifier.
  Replace the single pending slot with ordered requests or an explicit busy result.
  Return success only after the shell verifies the desktop and saves the configuration.
  Distinguish timeout, partial recovery, configuration conflict, and success.
  Prevent a late reply from starting a second configuration write.
  Test simultaneous requests, a blocked UI thread, a stopped shell, and an external edit.
- [ ] **R3. Preserve the recovery record.** Save the previous state before the first change.
  Include Dock auto-hide and display selection. Record the intended final state and transaction phase.
  Verify each write and the saved result before removal of the record.
  Make startup recovery safe after repeated interruptions. Preserve malformed and legacy files.
  Ensure that an old pending preset cannot undo an explicit restore.
- [ ] **R4. Limit restoration to changes that the shell owns.** Record original values and the values that the shell applied.
  Check process identity, creation time, window identity, and current values before each restore.
  Preserve subsequent user and application changes. Skip an attribute if the original value is unavailable.
  Test custom window colors, opacity, frames, reused handles, closed windows, and unrelated applications.
- [ ] **R5. Verify the guard.** Check taskbar reservations, desktop icons, tray input, hooks, and host state.
  Test Explorer restart, guard loss, shell failure, exit, sign-out, and restart.
  If the guard cannot start, leave dependent replacements off.
  Check that no host remains suspended and no shortcut remains blocked after recovery.
- [ ] **R6. Repair installation and removal.** Check completion and exit codes in both installation scripts.
  Identify processes by installation path and session. Preserve recovery files and tools after failure.
  Test fresh setup, upgrade, interrupted copy, rollback, repair, removal, and a second removal.
  Verify startup entries, shortcuts, optional helper tasks, file associations, and retained user data.

**Acceptance test.** Capture the Windows state before each case. Interrupt each transaction before and after each persistent write and OS change.
Restart the shell or use the independent recovery tool. Compare the final state with the expected state.
Repeat with a full disk, denied writes, damaged files, missing Explorer, and a timeout.
Require zero false success messages, lost user files, unwanted changes, or inaccessible desktops.

## 2. Establish performance limits

Use the [project limits](../CONTRIBUTING.md) and the [live verification script](../scripts/Verify-AetherShell-Live.ps1).
Measure optimized builds outside the debugger. Stop other builds before each run.
Record the machine, data set, load, sample count, median, 95th percentile, 99th percentile (p99), and maximum.
Keep raw samples and failed runs. Separate cold starts from repeat operations.

| Measurement | Acceptance limit |
|---|---|
| Search of 3 million entries | p99 below 10 ms |
| 880 × 640 redraw and 200% DPI partial redraw | p99 at most 4 ms each |
| 4K Lens selection | p99 at most 4 ms |
| Idle CPU over 120 seconds | At most 0.5% of one logical CPU |
| Main process private memory | Target 220 MiB or less. Maximum 300 MiB. |
| Main process handles | Maximum 850 |
| UI process | Medium integrity, permitted imports, zero GPU driver DLLs |

The live script reads private bytes. Correct its working set label. Measure the complete process group separately.
The next sample sizes and interaction limits are proposals. Verify their feasibility in B3 before adoption.

- [x] **P1. Search.** Retain the original benchmark. Add at least 1,000 samples per query class.
  Measure candidate selection, scoring, path lookup, and result delivery separately.
  Include short text, common words, extensions, wildcards, paths, and no match.
  Compare the results with a complete reference search on smaller data sets.
  Reduce allocations and repeated work only after measurement. Cancel obsolete requests.
  Verify rank, scope, rename, delete, drive removal, and restart. Never show an older result over a new query.
- [ ] **P2. Paint.** Measure input, layout, paint, copy, and presentation separately.
  Compare partial frames with complete frames. Check shadows, scroll, transparency, thumbnail updates, and device loss.
  Repeat the Lens test with 4K images and several drag directions.
  Require three consecutive passes per reference system. Investigate each failure before a repeat.
- [x] **P3. Response.** Measure key press to first visible feedback and launcher shortcut to editable input.
  Proposed warm p95 limits are 50 ms and 100 ms respectively.
  Record cold startup, time to usable search, and resume separately.
  Check response during index updates, slow network access, thumbnail work, and audio device changes.
- [ ] **P4. Endurance.** Run an eight-hour session with 1,000 panel cycles and repeated sleep, lock, and display changes.
  Compare equal idle periods after warm-up. Record private bytes, handles, threads, GDI objects, and CPU.
  Investigate sustained growth. Require bounded caches, no lost input, no crash, and no idle animation loop.

## 3. Complete the feature tests

For each row, check the normal task, a mistake, cancellation, failure, retry, and restart.
Record the expected result before each test. Preserve the current selection and work where possible.

| ID and component | Required test and result |
|---|---|
| F1. Bar, tray, calendar | Change date, time zone, clock format, and primary display. Check module order, overflow, click targets, and correct dates. |
| F2. Launcher and applications | Type immediately, edit with an IME, navigate, open, and dismiss. Check duplicate names, missing targets, long paths, and exact launch arguments. |
| F3. Dock and previews | Check all edges, auto-hide, pin order, multiple windows, web apps, badges, drag cancellation, and keyboard focus. Activate only the selected window. |
| F4. Files, shelf, Recent, OLE | Disconnect drives and deny access. Distinguish unavailable files from deleted files. Preserve references. Verify copy, link, recycle, cancellation, and partial drops. |
| F5. Lens and clipboard | Check mixed-DPI capture, negative coordinates, OCR failure, pin, copy, save, and editor launch. Respect disk cache consent. Preserve existing files on failure. |
| F6. Audio and media | Disconnect the active device. Switch sessions and default roles. Verify mute, volume, media keys, stale artwork removal, and device recovery. |
| F7. Connectivity and transfers | Check absent radios, lost connections, rejected credentials, missing LocalSend, and canceled transfers. Show actual device state after each action. |
| F8. Games and helper | Check direct launch and required launcher paths. Verify game focus, suspension of optional work, helper absence, and recovery after exit. |
| F9. AI and metrics | Check no account, offline mode, stale data, rate limits, and account changes. Show freshness. Stop requests for disabled sources. |
| F10. Settings and profiles | Check old, empty, malformed, and externally modified files. Verify preview, cancel, save, restart, and unknown module preservation. |
| F11. Window control | Check forward and reverse Alt+Tab, rapid taps, missed key release, locked sessions, and a busy switcher. Preserve Windows shortcuts and game exclusions. |
| F12. System actions | Check missing permissions, cancellation, stale cleanup previews, and partial failures. Use disposable files. Report only completed actions. |

## 4. Verify the user interface

Use the [design rules](../DESIGN.md), [native UI rules](../.claude/skills/apple-craft/SKILL.md), and [display procedures](design/displays.md).
Use the [widget proposal](design/widgets.md) and [research](design/research.md) only for future launcher decisions.

- [x] **U1.** Record the task, behavior to preserve, first action, error path, and return path for each surface.
  Check empty, busy, offline, failure, long text, and maximum content states.
- [ ] **U2.** Check 1280 × 720, 1920 × 1080, 2560 × 1440, and 3840 × 2160 at applicable scales.
  Cover 100%, 125%, 150%, 175%, and 200% DPI. Include text scales 0.85 and 1.35.
  Check portrait, mixed DPI, negative coordinates, disconnection, and primary display changes.
  Verify that each gesture affects the selected display. Keep saved overrides inactive until explicit restoration.
- [ ] **U3.** Check all eleven themes. Include both Hearth modes, Glass, custom accents, high contrast, and reduced motion.
  Preserve TokyoNight and PureOled. Check text contrast, focus, clipping, target size, and animation interruption.
- [ ] **U4.** Complete each core task with keyboard only, mouse, and Narrator.
  Check UI Automation names, roles, values, actions, state changes, and focus order.
  Include right-click, Escape, focus return, touchpad scroll, and external drops where applicable.
  Check Win+Tab, Ctrl+Tab, and Ctrl+Alt+Tab with all replacement modes.
- [ ] **U5.** Save native screenshots and input records for each changed surface. Use synthetic content.
  Check all high-risk combinations. For other combinations, cover every pair of values.
  Record exclusions. Require no lost focus, hidden action, unwanted movement, or unreadable essential text.

## 5. Protect data and simplify maintenance

- [x] **M1.** Map each local file, cache, network request, and diagnostic field to a purpose and retention rule.
  Verify opt-in choices, deletion, and offline behavior. Exclude credentials, clipboard contents, and personal paths from reports.
  Check the [security policy](../SECURITY.md) against the release build.
- [x] **M2.** Review privileged operations, dependency changes, licenses, and package contents.
  Keep the shell at medium integrity. Verify normal operation without the optional helper.
  Preserve read-only policy access and Windows file associations.
- [x] **M3.** List each thread, queue, timer, hook, COM object, and window owner.
  Define cancellation, timeouts, queue limits, and shutdown order. Prevent stale callbacks after owner destruction.
  Keep file and network waits outside UI locks. Check the shelf metadata path first.
- [x] **M4.** Add behavior tests before each extraction. Separate launcher input, search, layout, and actions.
  Separate Dock state from native window operations. Split worker tasks by service.
  Keep one owner for configuration writes and one owner for desktop recovery.
  Compare behavior and timing after each small change. Revert any extraction that causes a regression.
- [x] **M5.** Review unsafe Windows calls for ownership, thread affinity, lifetime, reentry, and cleanup.
  Document each invariant at the call site. Add failure tests for resource acquisition and callback cancellation.

## 6. Qualify and publish the release

### Repeatable checks

Run these commands from the repository root on Windows. Check each exit code. Keep the complete logs.

```powershell
cargo check --workspace --all-targets --locked
cargo test --workspace --locked
cargo build --release --workspace --locked
cargo test --release -p aether-shell --test pe_imports --locked
cargo test --release -p aether-ui --locked -- --test-threads=1
cargo test --release -p aether-files --locked -- --nocapture query_latency_three_million
cargo test --release -p aether-lens --locked -- --ignored --nocapture compose_4k
```

Run the live check on the installed candidate in the isolated account.

```powershell
.\scripts\Verify-AetherShell-Live.ps1 -IdleCpu -IdleSeconds 120
```

- [ ] **Q1.** Run compilation, standard tests, import checks, and repository rules for each change.
  Run timing tests on dedicated hardware. Require a nonzero test count for each selected benchmark.
- [ ] **Q2.** Make the tag workflow require all checks for the exact release commit.
  Build once. Test the extracted archive and the installed binaries. Compare hashes before publication.
  Reconcile the Cargo version, product name, executable metadata, archive, tag, and release notes.
- [ ] **Q3.** Upgrade from the previous stable release with existing profiles.
  Restore the previous binary and profile. Verify both directions before distribution.
  Include instructions for setup, recovery without the UI, data removal, and known limitations.
- [ ] **Q4.** Use an internal candidate first. Then offer an opt-in preview for seven days.
  Collect reports by consent. Repeat affected checks after each correction.
  Restart the preview after a change to recovery, input routing, or installation.
- [ ] **Q5.** Stop distribution for data loss, desktop lockout, persistent crash, privacy failure, or failed rollback.
  Keep the last verified package and recovery instructions available. Confirm the repair on the affected configuration before resumption.

### Evidence for each decision

Copy this record for each work ID. Link evidence to the exact candidate.

| Field | Required information |
|---|---|
| Identity | Work ID, owner, reviewer, commit, package hash, date |
| Task | User goal, behavior to preserve, expected result, failure response |
| Environment | Windows build, hardware, displays, DPI, theme, input method, initial profile |
| Evidence | Steps, actual result, logs, images, measurements, recovery result |
| Decision | Pass, fail, or unverified. Include defect ID, remaining risk, and next action. |

Release only when all core tasks pass and each included feature meets its criteria.
An unverified required result blocks release. Record minor cosmetic defects with an owner and a review date.
After release, repeat the affected tests for each supported Windows update and each change to a dependency.
