# Displays, hot corners and shell appearance

## Task and interaction

Let someone keep the top bar on a work screen, put a dock on two screens and use a different action in each corner. The same person should be able to undo a change in place and find the controls again with every bar hidden.

Separate lists under Top bar, Dock and Hot corners would require matching the same hardware across three pages. The Displays page puts both switches beside the screen name. The miniature screen shows its orientation and the occupied edges. Selecting the name changes which four corners are being edited. Each corner stays in its physical position. The on-screen editor covers only the chosen display. Its list opens inward, wraps into columns on short screens and hides the centre panel when it would overlap.

Open the page from Settings, the bar or dock menu, or the Spotlight command `displays`. Use Tab and Shift+Tab to reach controls, Space or Enter to activate, arrows or Home and End inside a picker, and Escape to dismiss it. The Placement menu includes a shortcut to edit the shared corner actions. Spotlight exposes its existing Ctrl+K menu through the Actions button.

## Design choices

The new controls put frequent tasks within one click. The optional Workspace layout puts the window picker beside the active app and gives Spotlight, quick notes and Show desktop their own buttons. The clock opens a six-week calendar. Notes and focus remain available under it. A quick note opens with the calendar folded and the input focused.

The design draws on [macOS hot corners](https://support.apple.com/en-bw/guide/mac-help/mchlp3000/mac) for spatial assignment, [the Mac menu bar and Dock](https://support.apple.com/guide/mac-help/desktop-menu-bar-and-dock-mchlws12345m2/mac) for the separation between status and app launching, [Ubuntu’s desktop overview](https://help.ubuntu.com/stable/ubuntu-help/shell-introduction.html.en) for access to running windows and favourites, and [Windows taskbar controls](https://support.microsoft.com/en-us/windows/experience/personalization/customize-the-taskbar-in-windows) for per-display placement and Show desktop. These are native Windows features of AetherShell.

The light Snow and dark Glacier themes use blue-grey surfaces, high-contrast type and subtle changes in elevation. Colour choices use one set of resolved tokens throughout the shell. A custom accent can shift in lightness for readability. The Settings preview uses the same adjustment. The overlay fades in using compositor opacity, drops its frame subscription at rest and skips the fade when motion is disabled.

## Behavior to keep

- Start with the primary top bar. Keep the dock, hot corners and Windows replacements opt-in. Preserve existing primary, secondary, index, device and all-display bar configurations, automatic dock placement and Full Shell rollback.
- Match explicit choices by Windows device path where available. Use a display name as a fallback on systems without a path. A name alone can change when Windows renumbers monitors. Mirrored displays sharing a desktop rectangle get one row.
- A disconnected selection stays saved. A display moved to another port is the same choice when it is the only connected screen of its model. No unselected monitor takes its place, with one exception: while the Windows taskbar is hidden, the bar and Dock borrow the primary display until a chosen one returns, so a screen is never left without a taskbar. An empty bar selection still means no bar. With zero bars the hidden controller still owns the tray, shortcuts and display notifications. Removing the last dock selection disables the dock.
- Keep separate native windows, menus and input state for always-visible docks, with shared window discovery, pinned apps, recent activity and frame pacing. Auto-hide uses one dock and honors the selected outer edges. A keyboard session, drag or menu keeps the dock on its current screen.
- From off, selecting one corner activates only that binding. Preserve inactive custom sets in `hot_corners.saved_overrides` and `hot_corners.saved_shared`. Only **Restore corners** on the selected screen activates a saved set. Existing enabled configurations retain their other three actions on a local edit. **Use shared** removes that override. Delay and size apply across monitors.
- The full-screen editor supports arrows, Enter or Space, Delete and Escape. A pointer press and release must match. The bracket and outermost pixel of a corner have the same target as its card. If an assigned dock is disabled, **Enable Dock** or D enables it on that display. This requires an explicit action.
- Trigger once per visit, avoid accidental actions during a drag and suppress gestures over a fullscreen foreground app on that screen. Monitor seams support corner actions and remain free of ordinary edge reveals. While editing, the runtime suppresses both gestures and waits for a new edge visit after the editor closes.
- A locked dock stays on its chosen display. An automatically following dock releases its old reservation before moving on a corner request. Pinned-only mode retains running indicators and utility tiles. Configurable zoom changes artwork without moving hit targets or scaling text.
- Reuse the native retained Settings surface, theme palettes, toggles, menus, selection springs and paced animation. Switches, hover feedback and the selected row respond to interrupted input. A reduced-motion selection takes effect on its first paint.

## Reliability work

A maximized window that keeps a caption or sizing frame can cover the monitor. Treating every such window as fullscreen suppressed both gestures. Auto-hide also used to leave a concealed dock marked visible after fullscreen, so its edge stayed occupied. Auto-hide now hides the host completely. A foreground application on another monitor no longer blocks the local panel request.

A monitor or DPI change, resume or Explorer restart schedules bounded checks for stable device paths. Cursor samples outside all known screens refresh stale bounds, at most once every two seconds. A direct dock command with no enabled or connected target opens Displays. Missing always-visible hosts are rebuilt on demand, even if a different screen still has a working dock. Keyboard commands enumerate windows afresh when dock event hooks are disabled.

## Verification

The workspace run passed 1,285 tests with 21 ignored by default. Both release import checks and all 205 release UI tests passed. These commands exercise compilation, functional regressions, the release executable, its DLL allowlist and the software renderer.

```powershell
cargo check --workspace --all-targets --locked
cargo test --workspace --locked
cargo build --release --locked
cargo test --release -p aether-shell --test pe_imports --locked
cargo test --release -p aether-ui --locked -- --test-threads=1 --nocapture
```

The tests cover saving, reopening and clearing selections, restoring a preset, negative screen origins, renumbering, removing and reconnecting a selected panel, an empty topology, corner dwell, seam crossing, pointer hit targets, picker focus, rapid reversal and motion settling. The palette contrast tests run across all eleven themes.

The separate extended-desktop check passed on two connected displays. It uses an in-memory configuration and two hidden native dock windows. It checks placement, sends a hit test to each window and checks cleanup. It leaves the running shell and its work areas alone.

```powershell
cargo test --locked -p aether-shell --bin aether-shell native_dual_display_routing -- --ignored --nocapture
```

The release renderer recorded p99 redraw times of 1.156 ms for a Settings row at 200% DPI, 0.723 to 1.013 ms for a bar pill at 150%, and 3.543 ms for an 880 × 640 layered window with 30 transformed items. These are renderer benchmarks. They exclude monitor discovery and end-to-end input latency.

## Native render checks

Run the following from the repository root to reproduce the native images in `target/winter-proofs`. The tests use the software renderer with sample display names, a landscape primary and a portrait secondary. The display layout matrix exercises all eleven themes. The long-name and Spotlight examples use one theme each.

```powershell
$env:AETHER_DISPLAY_PROOFS = (New-Item -ItemType Directory -Force target/winter-proofs).FullName
cargo test --locked -p aether-shell --bin aether-shell native_
Remove-Item Env:AETHER_DISPLAY_PROOFS
```

| Image | Window in DIPs | Windows scaling | UI scale | Interaction |
| --- | --- | --- | --- | --- |
| laptop.png | 720 × 640 | 100% | 100% | Both docks enabled, one bar |
| pointer.png | 880 × 640 | 100% | 100% | Pointer on second display |
| portrait.png, landscape.png | 820 × 1180, 1180 × 820 | 100% | 100% | Resize and hit targets |
| compact.png | 720 × 480 | 150% | 85% | Minimum window, scrollable content |
| keyboard.png | 1280 × 720 | 150% | 100% | Focus in the top-left picker |
| large.png | 1440 × 900 | 200% | 135% | Large text and controls |
| narrow.png | 720 × 480 | 100% | 135% | Long name, custom actions and reset |
| spotlight.png | 720 × 560 | 100% | 100% | Search result and keyboard hints |
| corners-overview.png, corners-choose.png | 720 × 480 | 100% | 85% | Bottom-right pointer and compact action menu |
| corner-editor-0.png, corner-editor-1.png | 2560 × 1440, 1152 × 2048 | 150%, 125% | 100%, 135% | Landscape and portrait editor |
| appearance-snow-custom-compact.png, appearance-glacier-ice-large.png | 720 × 640, 1280 × 900 | 100%, 200% | 85%, 135% | Custom colour and Ice accent |
| settings-bar-narrow.png, settings-desktop-standard.png | 720 × 480, 720 × 640 | 150%, 100% | 135%, 100% | Responsive layout picker and dock controls |
| bar-compact.png, bar-standard.png, bar-large.png | 720, 1120, 1440 wide | 100%, 100%, 200% | 85%, 100%, 135% | Workspace clock and shortcut hit targets |
| today-snow.png, today-glacier.png, today-compact.png, today-large.png | 344 wide | 100%, 150%, 200% | 85% to 135% | Date selection, keyboard navigation and note entry |
| dock-pointer.png, dock-keyboard.png, dock-vertical.png | Content sized | 100%, 150% | 100% | Hover, keyboard focus and the left edge with sample app initials |

Settings has a 720 × 480 DIP desktop minimum. Smaller phone and split layouts do not apply. The test images show the client area.

## Still to verify interactively

Use an isolated Windows session for visible AppBar reservations and restoration, real cable changes, moving the UI between displays at different DPI, fullscreen transitions, external file drops, lock and resume, and pointer and keyboard input across visible docks. Touch, Narrator and right-to-left labels also need hands-on verification. The tests above do not install a build, restart the running shell or change the live display configuration.
