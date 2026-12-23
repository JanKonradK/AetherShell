# Hearth

A Windows user should be able to read the time, choose the correct display and change the shell's appearance at a glance. The visual brief was a winter night with a sparse star field, falling snow, true black, cream and pastel orange. Keep the desktop usable at the edges, including negative monitor origins, keyboard selection and the smallest Settings window.

## Visual decisions

The 60/30/10 brief describes the relative visual weight of the colours. Black carries the work area, cream carries text, calendar dates and the search field, and apricot calls out the action or selection. The ratio varies with window size, content, user accents and control states. The three starting colours are `#000000`, `#FFF8ED` and `#FFAA70`. On cream, the ink and focus colours switch to near-black and deep orange for contrast.

The long and short parts of a golden section are approximately 0.618 and 0.382. Their product sets the Settings panorama height as a fraction of the available height. Bounds keep the title and Placement button usable. The calendar panorama uses the shorter fraction of its width. In the full-screen corner editor the instruction panel sits 38.2% along the available space, clear of the controls. Hit areas remain anchored to the real screen corners.

The sky stays in place during section transitions. Settings uses the existing frame loop for a 1.65-second snowfall on entry, then stops. Motion preferences snap it to the last frame. **Appearance → Surface → Winter scenery** hides the art without changing the colours. The renderer generates the star field once in memory. Depth affects flake size, brightness and fall speed. Two wind components vary the drift without changing hit areas. No runtime network access, new dependency or wallpaper service is involved.

## Behaviour to preserve

- An explicit theme in the file wins. A fresh configuration or appearance reset uses Hearth. A custom accent remains a user choice. Tokyo Night and Pure OLED keep their frozen values.
- Keep Windows replacement defaults, explicit app pins, custom layouts, display identifiers and the configured hot-corner dwell threshold.
- Scenery has no hit targets. Navigation, display toggles, keyboard focus, the preview link, the Today calendar and the corner editor all retain their actions. The Dock hover treatment follows the existing movement without moving hit slots.
- With scenery off, opening Settings uses the ordinary heading, and the calendar and the monitor editor omit their star fields.

## Reproducing the native views

From the repository root in PowerShell, use the software Direct2D renderer.

```powershell
$env:AETHER_DISPLAY_PROOFS = (New-Item -ItemType Directory -Force target/hearth-proofs).FullName
cargo test --locked -p aether-shell --bin aether-shell native_
```

| View | Output under `target/hearth-proofs` | Input or condition |
| --- | --- | --- |
| Quick setup | `hearth-quick-standard.png`, `hearth-quick-narrow.png` | 720 × 640 at 100%, 720 × 480 at 150% with keyboard focus and 1.35× UI |
| Appearance | `appearance-hearth-compact.png`, `appearance-hearth-pointer.png`, `appearance-hearth-large.png` | 0.85×, 1× and 1.35× UI at 100%, 150% and 200% |
| Displays | `hearth-laptop.png`, `hearth-keyboard.png`, `hearth-pointer.png` | Independent bar and Dock toggles, keyboard focus, pointer |
| Hot corners | `corners-overview.png`, `corners-choose.png`, `hearth-corner-editor-0.png`, `hearth-corner-editor-1.png` | 720 × 480, 4K landscape and 1440 × 2560 portrait |
| Daily controls | `bar-hearth.png`, `dock-hearth.png`, `dock-hearth-keyboard.png`, `spotlight.png`, `today-hearth.png` | Clock date, Dock hover and focus, typed search and calendar |

## Dock and bar interactions

A user should be able to check where a game opens before launching it. A per-pin command avoids navigating the full group editor for a one-app change. Groups keep the placement of each member independent of single-app rules. A new pin rule is saved only after a screen is chosen. Opening the picker and pressing Escape leaves the file alone.

| Input | Response |
| --- | --- |
| Cross the screen edge on the way to a corner | Reset the 120 ms reveal timer after more than 16 pixels of travel. Preserve the larger drag target. |
| Hover an icon | Highlight immediately. Wait 400 ms for its name, or 600 ms with inline labels. Show live window previews after 850 ms over a running app. |
| Press, scroll or open a menu | Cancel pending hover content. Keep the Dock present while editing. |
| Select a pinned app | Preserve focus, minimize, window cycling and launch debounce. Apply screen rules to launches. |
| Right-click the Apps tile | Open Task Manager or edit groups. Administration is an explicit terminal command with Windows consent. |
| Click an app with Shift, Ctrl+Shift or Ctrl | Open a new window, open as administrator or step through its windows. Middle-click also opens a new window. |
| Open or close an app | Its pin moves between the open group and the pinned group behind the separator. Its Win+number stays the same. |
| Open a site as an app window | It gets its own tile with the site's name and icon, never the browser's. A letter stands in until the page has loaded its icon, which is then kept for the closed pin. |
| Scroll the Dock | Step through an app's windows. Ctrl+scroll sets that app's volume. Scrolling the empty part sets the main volume. |
| Use a window preview | Click to switch, middle-click to close or right-click for window commands. Show titles in a list when more than 10 windows are open or the previews do not fit. |
| Hold Win for 450 ms | Number the first nine apps. The number replaces the unread count and sound mark until Win is released. |
| Press Win+T | Move keyboard focus to the Dock, then to the next app. |
| Navigate the Workspace bar | Search and switch windows on the left. Capture and write notes in the centre. Check status and time on the right. |
| Move across bar gaps | Extend the closest target by up to 6 DIP. Leave open space inactive. Wait 450 ms for a hint and keep hints warm for 500 ms. |

## Windows verification

The workspace check, native Settings and Dock renders and the bar pixel tests passed. The opt-in tests `native_layout_placement` and `native_dual_display_routing` passed using hidden windows on two extended displays, including negative screen coordinates. The placement check compares real window rectangles with the expected half and quarter work areas. It leaves the desktop undisturbed.

The artwork and interaction checks use software-rendered fixtures. They do not measure perceived OLED brightness, physical hover feel, UAC, actual game launches, exclusive fullscreen behaviour or reconnection during a launch.

The serial workspace run passed 1,313 tests with 22 opt-in or release-only tests skipped. Both two-display checks passed separately. The initial concurrent run missed the 0.3 ms transform target during compilation. The isolated test passed, and the 205 release UI tests measured 0.218 ms p99 for transform and 0.831 ms for a retained Settings row at 200% DPI. Run `cargo test --release -p aether-ui --locked -- --test-threads=1 --nocapture` to reproduce.
Both release PE import checks passed.
