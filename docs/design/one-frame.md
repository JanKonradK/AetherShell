# One frame: bar, Dock, files and window switching

Status: built and installed on 2026-12-24, not committed. The live Alt+Tab test passed (10 x 40 and 200 switches). Folder tiles, the larger panel and multi-select were installed and checked live the same day.

## Intent

Snow becomes one object. The bar and a side Dock are one continuous sheet with one Snow in the corner.
Every panel grows out of that sheet and folds back into it. OLED is the default; Glass is the same shape in another material.

## What is wrong today (read from the code)

| Problem | Cause |
| --- | --- |
| Downloads is always empty | `worker::files_tick` fills `recent_downloads` only while the old Files page is open. The Dock never asks for a scan. |
| Downloads shows names only | `stacks::stack_items` sets `thumb: None` for every download. |
| The panel stays open on click-away | `on_foreground` closes it only when another app *takes* focus. Clicking the app already in front, the bar or the Dock's empty space takes no focus, so nothing closes it. A click on the desktop closes it only if the desktop was not already in front. |
| Two Snows | The bar's Launcher module and the Dock's Apps tile both call `toggle_mode(LauncherMode::Apps)`. |
| Files cannot be dropped on the bar | Only the Dock window registers an OLE drop target. |
| No Alt+Tab | A project rule forbids any global Tab binding. The router passes every Tab event. |

## Plan

### 1. One frame
- One full-width bar. No islands, no gaps, no dividers; groups are separated by space.
- A side Dock and the bar share one fill and one joint. OLED: solid black, no hairline.
- A side Dock is the icon, the 2 ring and 1 spare on each side: 38 wide at icon size 32, and it follows the icon size. Today it reserves 48.
- The inside corner where bar and Dock meet is a smooth 12 curve. Panels join the frame with the same curve. It is a rounded-rectangle cut, so the no-arc rule holds. The curve covers 12 x 12 of a maximised window's corner and lets clicks through.
- No side line: there is no room. Every ring is 2 wide and traces the icon's own outline with no gap. Open apps: white. Active app: colours that run around the icon and turn once in about 14 s, with a soft glow of the same colours that stays inside the Dock. Closed pins: none. Icons are 10 apart. The Alt+Tab selection uses the same colours, 2 wide.
- The outline comes from the icon's transparency: fill holes, close small gaps so thin or split logos get one calm shape, grow it by 2, and draw it under the icon. It is computed once per icon and size on the worker. The icon is no longer cut to a rounded square (`draw_art` clips at 30 % today). A round app icon therefore gets a round ring; this follows the app's art, and Snow's own shapes keep the no-circle rule. State this exception in `CLAUDE.md`.
- Colours sit at an angle around the icon's centre and loop without a seam. They are mixed in OKLab so no stretch turns grey. Three palettes, chosen in Settings (`dock.ring_colors`): Google (default), Gemini and Ice. The colour wheel is a precomputed 1024-entry table; a frame only looks up an offset.
- The turn recolours that small mask about 12 times a second and redraws only its rectangle. It stands still when animations are off, on battery saver, in games, and when the Dock is hidden or the screen is locked. Idle CPU stays within the 0.5 % limit; if it does not, the ring turns only for a few seconds after a switch.
- Glass: bar and Dock sample one blurred wallpaper image at one offset, so the joint has no seam. Text contrast is held at 4.5:1 by the tint.
- The finished panel motion stays: a panel starts as the pressed item, grows with a slight overshoot and folds back on close. It is attached to the frame: square where it touches, rounded where it does not.

### 2. One Snow
- Snow sits in the corner where bar and side Dock meet, centred over the Dock's icons. The Dock's own Snow tile goes away and the apps move up one place.
- Its right-click menu carries both old menus' commands, without duplicates.

| Dock | Snow |
| --- | --- |
| Left / right, visible | One, in the corner where they meet |
| Left / right, auto-hidden | One, in the bar |
| Bottom | Two: bar and Dock |
| Bar has no Snow item, or is off on this display | One, in the Dock |

### 3. Recent (replaces the Downloads and Screenshots stacks)
- One Dock tile per folder: Screenshots, Downloads and up to six more (`dock.folders`). Each has its own mark; an added folder shows its first letter. Add one with "Add folder…" (right-click a folder tile or the Dock, or "+" in the panel) or by dropping it between the pinned apps.
- One large panel (688 wide, 3 columns, cells of 208 x 132) with a tab per folder, so the bar, the hotkey and the hot corner reach every folder on a display without a Dock. The newest 60 files, scrolled by whole rows. Pictures alone carry no names; everything else has its name, age and size.
- Screenshots include the folders inside (three levels, 64 folders), because some tools keep one a month. The bar's latest screenshot and the watcher look there too; sorting old screenshots into folders announces nothing.
- Click opens. Press between the files and drag to select several; Ctrl and Shift work as in Explorer, and so do the arrow keys, Ctrl+A, Ctrl+C and Enter. Drag takes the selection anywhere, including the pill. Right-click has Copy, Show in folder and Move to Recycle Bin.
- The folder is read when the panel opens, whatever the "Watch Downloads" setting says, and again when the watcher reports a change, on the worker. It opens from the bar on displays without a Dock. The last list shows at once; the fresh one replaces it in place.
- Newest means the later of created and modified: some downloads keep an old modified date. Unfinished downloads stay out. Files that exist only in the cloud show an icon, so opening the panel never downloads them.
- The bottom-right hot corner, the bar's Captures item and the Dock tiles all open this one panel. The old Captures popup goes away.
- The tile face is a plain icon, never a picture, so a shared screen gives nothing away.

### 4. One way to close
- Every bar and Dock panel closes on: a press anywhere outside it, Esc, or its own button again. The press still reaches what is under it.
- While something is open, watch real button presses and their position, and never swallow them. The menu's current 16 ms poll (`OUTSIDE_TIMER`) can miss a short tap, so it is replaced too. Owned menus and the opening button do not count as outside. The check pauses for the whole of a file drag. Esc is routed to panels that never take focus. Hover previews keep their own timer.

### 5. Files in the pill
- Drag files to the bar: the centre pill widens and takes them. The whole bar accepts, so there is nothing to aim at.
- The pill then shows the files and a count beside whatever it already showed. Drag the files to take all of them; click them to see the list and take one. Clicking the song still opens the media panel.
- It holds references. The pill offers the source copy or link only, never move: a move would let the source app delete the original. A file is removed from the pill only when the drop reports success. A file leaves the pill after a successful drop elsewhere.
- The drop target refuses Snow's own drags today. The bar accepts one from Recent and still refuses one from the pill itself. Every bar on every display registers and revokes its own target.
- All displays show the same files. The bar never hides itself, so a drag always finds it.
- Kept across restarts in `%LOCALAPPDATA%\AetherShell\shelf.json`. Missing files disappear quietly. Limit: 50 files.
- Second step: pictures and attachments dragged from browsers and mail (`FileGroupDescriptorW`), saved to a Snow folder first, 200 MB limit.

### 6. Alt+Tab
- Live window cards in most-recent order, minimised windows last, on the display in use. Hold Alt and press Tab to move, Shift+Tab to go back, release to switch. A quick tap switches with nothing drawn: the cards come up 60 ms after Tab.
- Arrows move, Delete closes a window, Esc cancels, the mouse works.
- If Alt's release is never seen (a UAC prompt, a lock), a check of the real key state closes the cards.
- Cards are DWM thumbnails, as in the Dock's previews: nothing is captured. Minimised windows show their icon.
- The Windows button in the bar and Win+W open the same cards, stay open and filter as you type, replacing today's list.
- New setting `desktop.alt_tab`, off by default. **The rule "no global `VK_TAB` binding" changes to "none unless `desktop.alt_tab` is on"** in `CLAUDE.md`, `CONTRIBUTING.md`, `README.md` and the router tests. Win+Tab and Ctrl+Tab stay with Windows.
- Windows' own Alt+Tab takes over when a game is active, an elevated window is in front, or the switcher did not answer just before the key. That is decided before Tab is taken: a swallowed key cannot be handed back, and the hook never waits.
- The switcher has a thread of its own (`alt_tab`), so a busy bar can neither delay a switch nor lose one.

## Order

1. Alt+Tab test (approved by the owner on the condition that it is fast, reliable and works; otherwise it is left out), thrown away afterwards: quick taps, matched key releases, menu bars reacting to a lone Alt, AltGr, a refused switch, live previews on a layered window. If it fails, stop and report; the other steps do not depend on it.
2. Recent, and one way to close.
3. One frame and one Snow, OLED then Glass. Bar and Dock stay two windows and share one wallpaper sample and one edge in physical pixels.
4. Files in the pill: in and out.
5. Alt+Tab.
6. Afterwards: drags from browsers and mail, Win+W on the new cards.

Each step ends with the full test suite, renders in OLED and Glass at 100/150/200 %, and the release checks. Install happens once, on request, keeping the current version for rollback.

## Done when

- Recent lists the newest files within 300 ms of a click, including one downloaded a second earlier.
- Every panel closes for a press on the desktop, the same app, another display and the bar.
- One Snow is on screen in every row of the table above except the bottom Dock.
- A file goes Explorer → pill → another app, and Recent → pill, with the original untouched.
- 200 Alt+Tab switches in a row land on the right window; the first frame is under 50 ms. **If any switch fails, Alt+Tab does not ship.**
- Redraw p99 stays at or under 4.0 ms.

## The four checks

1. **Everything asked for.** Added: the bottom-right hot corner still opened the old Captures popup; the current separate Glass islands must be removed, not hidden.
2. **Project rules.** One conflict: the Tab rule, which needs a yes. Delete now means the Recycle Bin. Everything else fits: software drawing, no circles, no new capture, Alt+Tab off by default.
3. **What can go wrong.** Added: short taps, closing in the middle of a drag, files with old dates, cloud-only files, a lost Alt release, Snow's own drags, auto-hidden bar.
4. **What to delete.** Removed: a picture on the Recent tile, footer buttons, a shortcut-hint line and number badges on the cards, the hidden Ctrl behaviour, typing while Alt is held.

## Judges

- Design, round one: reject. The pill did not grow into its panel, panels had no edge, Glass had a seam, the Alt+Tab selection was weak. All redone. Declined: removing the tray, Windows and Show desktop buttons (the owner enabled them) and dimming unselected windows.
- Design, round two: approve with changes. All six applied.
- Engineering: approve with changes, 6/10. Applied: the Alt+Tab test comes first, no fallback after a swallowed key, copy or link only, real press detection instead of polling, Recent scans on its own, later items split off. Source review only; nothing was run.
