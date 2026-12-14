# AetherShell design and widget plan

**Status · proposal.** This plan changes no executable behavior.
[Design bible](../../DESIGN.md) · [Research](research.md) · [Project rules](../../CONTRIBUTING.md) · [Native UI skill](../../.claude/skills/apple-craft/SKILL.md)

The [interaction study](launcher-study.html) uses sample data. Try Up, Right, Enter, a query and Escape.
It demonstrates the keyboard path, playback feedback, themes and row visibility. It does not start applications or control a real player.
The study omits pins and adapts to a narrow document viewer. Use the native dimensions below for implementation.

## Product decision

A user can check the next event or pause a track without a search. A user who starts a search pays no extra keystroke.
Use one optional row below the search field in the empty Spotlight launcher. The first ordinary entry keeps the default action.
The row has no separate window, automatic focus, introduction or global shortcut.

Compare two models on the same task. A separate dashboard needs a second entry point and duplicates the Hub.
A permanent row takes space from results. The empty launcher already has attention and has no query to display.
Use that space only while the user has no query.

### What changes across the shell

| Area | Keep | Change in the first relevant release | Check |
| --- | --- | --- | --- |
| Spotlight | Search field, stable first action, pinned order, footer and local Tab | Add the optional row and one set of widget commands | The same query opens the same result with the same keys. |
| Settings | Existing Launcher section, tokens and config store | One Widgets group, preview and reversible edits | The preview and launcher return the same rectangles. |
| Hub, Today and Control Center | Existing source data, detailed views and commands | Share command availability and labels with the row | A timer or media change appears in both places. |
| Bar and desktop Dock | Existing sizes, auto-hide, lock and opt-in behavior | Apply shared state and tooltip rules when these controls change | No new global shortcut, additional permanent band or idle animation. |
| Files, Photos and Video | Content area, platform actions and current render limits | Check one toolbar and one context menu at a time after the launcher pilot | Compare selection, focus return and errors across apps. |

Keep all Windows replacements off by default. The portable phone dock rule has no effect on the Windows Dock.
Keep the launcher size, the user font, all themes and existing shortcut ownership. A broad visual rewrite would make regressions hard to isolate.

## Existing contracts

- [Launcher](../../crates/aether-shell/src/launcher_window/mod.rs) · `view_of` selects `View::Deck` for idle Spotlight.
  `is_idle` trims whitespace. `Tab` switches Clipboard locally. `after_edit` resets the selection.
- [Start Deck](../../crates/aether-shell/src/start_deck.rs) · `idle_entries` supplies pins, application suggestions and tools.
  `entry_rect`, `step_idle` and `build_into` share the entry order. The current tests limit the deck to 12 hits.
- [Footer](../../crates/aether-shell/src/launcher_window/footer.rs) · `glance` can show a current or imminent event, or exhausted AI capacity.
- [Data types](../../crates/aether-types/src/lib.rs) and [media types](../../crates/aether-types/src/v5.rs) already describe the data.
  [Worker](../../crates/aether-shell/src/worker.rs) · `Shared` owns the snapshots and commands.
- [Settings](../../crates/aether-shell/src/settings_ui/schema.rs) already has a Launcher section.
  [ConfigStore](../../crates/aether-config/src/lib.rs) merges changes with the TOML document and checks for save conflicts.
- [Palette tests](../../crates/aether-types/src/palette.rs) allow 3 to 1 for muted ink. TokyoNight has a known muted hover exception.
  A passing palette test alone cannot establish text contrast on a widget.

## Proposed layout

Show the row only in `View::Deck` when the user enables at least one widget and the row.
The **raw** query must be empty. Text composition must be inactive.
A single space hides the row even if `is_idle` still selects Deck. The ordinary entries return to their original coordinates immediately.
On text input, clear widget hits, menus and old widget pixels before the next paint. Keep the caret and window still.
With no row, use the existing deck without any offset or reserved area.

| Region | Logical coordinates for the 720 × 560 window | Behavior |
| --- | --- | --- |
| Search | Existing header above body y = 64 | Keep text focus here. |
| Widgets | x = 16 to 704, y = 66 to 162 | One 96 DIP row. Use 8 DIP gaps. |
| Pinned, if present | Label y = 170, tiles y = 190 to 278 | Keep the seven available pin positions and the old order. |
| Suggested, with pins | Label y = 288, rows from y = 308 | Up to five existing 38 DIP rows end at y = 498. |
| Suggested, without pins | Label y = 170, rows from y = 190 | Up to eight existing rows end at y = 494. |
| Footer | Body ends at 508. Footer starts at 516. | Keep toast priority. Omit only the duplicate subject from the glance. |

Limit the combined deck to 12 actionable entries. Keep the existing primary pin group at seven or fewer.
Count each card as one secondary entry. Its additional commands stay in the menu.
Let `p` be the pin count. Let `n` be the maximum cards per page plus one if the row has a page button.
Use the same `n` on all pages, including the last page. Keep the first `min(old_suggestion_count, 12 - p - n)` suggestions.
Apply this limit after `idle_entries` completes the list. Applications precede Screen Lens and Color Picker.
At seven pins and four cards, one suggestion remains. The two tools can leave the list. Keep omitted commands searchable.

The proposed row uses the following ratios. Reverse a ratio or move its larger share to a different position as needed.

| Count | Choices | Equal width at the base size |
| --- | --- | --- |
| 1 | Full | 688 DIP |
| 2 | 1 + 1, 1 + 2, 1 + 3 | 340 DIP |
| 3 | 1 + 1 + 1, 2 + 1 + 1 | 224 DIP |
| 4 | 1 + 1 + 1 + 1 | 166 DIP |

Subtract all gaps before division. Allocate the remaining width by weight. Round cumulative edges once at the monitor scale.
Use the same edges for paint, hit tests and the focus outline.
Below 220 DIP, keep the topic and essential value. From 220 DIP, add one supporting detail if it fits.
From 320 DIP, show context such as the artist or location. Do not add a second action target inside the card.

Measure actual text before paint. Remove artwork, then secondary detail, before a title needs an ellipsis.
Keep time, state, units and the accessible name complete. Calculate the minimum width from localized templates and font metrics.
Use the longest supported time and state samples. A new song or meeting title must never change the page count.

If a minimum width fails, reserve 80 DIP and an 8 DIP gap for one page button.
Try smaller page sizes in descending order. Use the first size that fits every page.
Keep the saved order. Normalize the weights within each page. Never save a change for pagination alone.
Label the button “1 / 2” with the actual page numbers. Give it the accessible name “Next page, page 1 of 2”.
Click or tap to advance and return to page one after the last page. Offer Previous page and Next page in the menu.
Use the same geometry for the button and its hit area. Arrow keys move directly between cards across pages.
At large text sizes, use a second line for a required value. Keep the user’s type size.
If necessary, increase the row height and remove trailing suggestions within the same body bounds.

## Widget catalog

Start with two sources. Add the other two after the keyboard path and update behavior pass.

| Widget | Small example | Primary action | Other states and commands |
| --- | --- | --- | --- |
| Schedule | Design review · 14:30 | Open `HubTab::Schedule` | Prefer a current event, then the next event. Show “All day” for an all-day event. Show “No upcoming events” for a valid empty result. |
| Now playing | Night train · Pause | Send `ControlCommand::Media(MediaCmd::PlayPause)` if available | Check `NowPlaying::can`. Offer only supported Previous and Next actions. Without a session or playback control, show “Open Control Center” as the action. |
| Focus | Focus · 18:42 | Start, pause or resume the existing timer | Reuse the [Today timer](../../crates/aether-shell/src/today.rs) operations. Show the phase. Keep Reset in the menu with confirmation. |
| AI usage | 2 of 3 ready | Open `HubTab::AiUsage` | Reuse the same account counts as the bar. Distinguish stale data, a failed check and exhausted capacity. Require the existing opt-in. |

Offer a simple label and value before any chart. For a fraction, use a short horizontal bar with the numeric value.
For a list, add paging only when an additional item has a useful action. A list is a later scope.
Defer weather, location access, new network services and external widget code. The pilot uses existing sources only.
The [Raycast API](https://developers.raycast.com/api-reference/widget) guides the experience. The native pilot has no Raycast runtime dependency.

## Input and recovery

Keep a separate logical selection for the deck while the search field owns text input.
Use a stable identity such as `Entry(id)` or `Widget(id)`. Never dispatch by the position of a previous frame.

| Input or event | Result |
| --- | --- |
| Open, clear query or return from Clipboard | Select the same ordinary entry as the existing deck. No widget runs by default. |
| Up from the pin strip or first unpinned row with no pins | Enter the widget row at the last valid widget, initially the first. Remember the ordinary entry. |
| Left or Right in the row | Move one card. Stop at either end. Cross a page boundary if necessary. |
| Down from a widget | Restore the previous ordinary entry. If it disappeared, select the first ordinary entry. |
| Up from a widget | Go to the last suggestion. Down from the last suggestion still returns to the first ordinary entry. |
| Enter or click | Run the same available action exactly once. Keep in-place controls open. Use the existing launch and lock rules for navigation. |
| Ctrl+K, Menu key, Shift+F10 or right-click | Open the same menu at the selected card. List its commands before layout commands. Right-click selects its own card first. |
| Ctrl+Shift+Left or Right on a widget | Move that widget one position. Keep its identity selected. Provide Move left and Move right in the menu. |
| Type, paste, Space or text composition | Give text priority. A composition cannot launch a widget. After cancellation, restore the row if the raw query is empty. |
| Escape | Close the top menu first. Then clear a query or Clipboard mode. With an empty launcher, retain the existing close behavior. |
| Widget disappears or becomes invalid | Cancel any pending press. Return to the ordinary entry. Announce the change once. |
| Refresh between press and release | Verify the source, item, command and current capability. If any target changed, cancel the action and update the label. |

Do not copy Raycast’s numeric shortcuts. `ctrl_key` uses digits for presets and Apps tabs.
Do not use Ctrl+Alt for reorder. `key_down` returns early for Alt and some keyboards use AltGr for text.
Add a `View::Deck` branch to `ctrl_key` for widget reorder only. Keep the existing Apps pin shortcut and text selection.
Keep the current local Tab behavior. Never register global `VK_TAB`. Leave Space available for text, including `WM_CHAR`.
A menu opened by the launcher must not trigger its blur dismissal.

## Manage and persist

1. Open **Manage widgets** from search or **Settings → Launcher → Widgets**.
2. Show an inert preview above a list of sources. Use sample data if the source lacks permission.
3. Add or remove a source with a checkbox. Keep each choice under the pointer until the user closes the list.
4. At four choices, show “Remove a widget to add another.” Keep the four removal actions available.
5. Offer Move left, Move right, Make larger and Make smaller where possible. Preview a legal ratio for every change.
6. Apply a drag only on release. Show the destination. Escape cancels the drag. Use the same operations for keyboard changes.
7. Save the draft on Done. Cancel restores the original layout. On a save conflict, retain the draft and show the recovery options.

A membership change resets widths to equal shares. A move carries the width with the widget.
Hide widgets retains all IDs, widths and order. Show widgets restores them.
A disabled source leaves the visible row but keeps its slot. Normalize visible widths without a config write.
A temporary failure keeps the card in place. A direct Remove command offers Undo with the original order and widths.
Removal changes the layout only. It never deletes a meeting, account or source.

Proposed additive keys for `config.v3.toml` follow. This sample describes a configured row. Fresh defaults are `enabled = false` and `items = []`.

```toml
[launcher_widgets]
enabled = true
items = [{ id = "schedule", weight = 1 }, { id = "now_playing", weight = 1 }]
```

Keep unknown IDs on disk. Ignore unknown and duplicate entries in the view. Validate count and ratios on read.
Use `ConfigStore::update` and its normal save path. Preserve comments, legacy settings and unparseable files.
Persist layout only. Keep titles, artwork, account details and other live data out of configuration and logs.

## Implementation sequence

1. **Record the baseline.** Capture the empty launcher, a query, Clipboard and the Apps tabs. Record the initial Enter target and redraw cost.
2. **Build a pure model.** Add a proposed `DeckModel` with visible IDs, rectangles, selection, labels and typed actions.
   Use `idle_entries` as the ordinary input. Keep the widget layout separate from the pin count.
   Give `current`, `current_menu`, `step_grid`, `execute_selected`, pointer dispatch and paint the same model.
   Prevent the admin shortcut from reaching widget commands.
3. **Prove two cards.** Add Schedule and Now playing behind the off switch. Test with fixtures and live snapshots.
   Use [Control Center](../../crates/aether-shell/src/control_center.rs) for media capabilities and artwork.
   Extract a shared typed action for playback. Do not encode media commands as executable strings.
4. **Deliver management with the pilot.** Add the searchable command, preview, keyboard operations, hide, undo and persistence.
   Check focus recovery and screen reader names, roles, state and actions. With no visible row, the baseline must still pass.
5. **Add Focus and AI usage.** Reuse the timer and account state. Test four cards, large type, source shutdown and stale data.
   Extend the shared display rules to one related shell surface at a time. Record each difference in the component tests.
6. **Release only after verification.** Update the user guide and shortcut list with shipped behavior. Keep the feature opt-in.
   For rollback, hide the row and stop widget updates. Preserve the layout for a later enable.

### Rendering and data rules

- Use `DesignTokens::from_config`. Map canvas to `panel_bg`, group to `pill_bg`, hover to `pill_hover` and overlay to `surface_hi`.
- Keep the user’s type scale. At the default size, body is 13 DIP. Use the derived small size and at most two sizes per row.
- Use the existing G2 rectangles. Set card radius to 12 and control radius to 8. Clamp every radius to `0.4 × min(width, height)`.
- Use no circles, ellipses, arcs or ring gauges. Keep the row free of extra glow, glass effects and individual shadows.
- Use one selection treatment. Add a visible keyboard outline. If `muted` fails 4.5 to 1, use `text`. Check the final background.
- Preserve TokyoNight and PureOled. Use an existing suitable opaque token or backing when transparency prevents access.
- Reuse [motion](../../crates/aether-ui/src/motion.rs) · `SurfaceReveal` for the launcher and `SelectionPill` for adjacent moves.
  Snap across groups. Disable movement when animations are off. Keep query changes immediate. Never scale the root or animate layout size.
- Reuse [CmdDirty](../../crates/aether-shell/src/cmd_dirty.rs) and the existing retained surface. Keep software Direct2D and the current frame pacer.
- Keep `BodyCache::idle_key` for ordinary entries. Its config and input generation do not identify a live widget update.
  Track widget content revisions separately. Copy shared snapshots one lock at a time. Release each lock before layout and paint.
- Sample the existing data on open. Request a media refresh through the worker if needed. Avoid extra polling and work on the paint thread.
- Preserve the last valid value during a refresh. Mark the age on failure. If no value exists, show a specific empty state and recovery action.
- Recheck permissions before display and action. Clear private data and old frame copies on lock, sign-out or loss of access.
- Update a countdown only when its visible value changes. Stop widget subscriptions on hide. Keep the underlying timer independent.

## Release tests

| Test | Required result |
| --- | --- |
| Off, hidden, empty, whitespace, IME, Clipboard, Apps and window picker | No widget action or retained pixels in an ineligible view. Existing launch tests still pass. |
| 0–7 pins, 0–4 widgets, all ratios, each page | No overlap. At most 12 deck hits. Correct inset and gaps. No footer collision. |
| Rapid Up, Enter, query, Escape, Tab and menu changes | The command belongs to the visible object. Typing never selects or launches a hidden card. |
| Touch or pointer drag, keyboard reorder, cancellation, Undo and restart | Identical order and widths. The preview has no side effects. |
| Offline, stale feed, unsupported media command, source removed during press | The affected card has an accurate state. No action reaches a replacement item. |
| 8 themes, UI scales 0.85 and 1.35, 100/150/200% DPI, bright and dark backgrounds | Text at least 4.5 to 1. Necessary glyphs and focus at least 3 to 1. No frozen palette change. |
| Long text, right-to-left labels, keyboard, Narrator and animations off | Complete accessible names. Predictable return path. No clipped required value or motion dependency. |
| One changed title, paused timer, hidden row, lock and reopen | Only the changed region repaints, apart from independent shell updates. No stale action. Zero animation frames at rest. |
| Release benchmarks and import tests | Keep the 880 × 640 redraw p99 at or below 4.0 ms, including the 200% DPI dirty path. Measure the launcher separately. |

Use the [project checks](../../CONTRIBUTING.md#build-and-test) and extend the Deck fixtures.
Retain the existing no-widget assertions about one fill and the old body bounds.
Add separate widget fixtures for new bounds and fills. Record measurements before and after each release step.
