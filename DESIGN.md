# Design bible

**Give the user one clear next step. Keep the work in place when the user takes it.**

Use Linear’s information hierarchy and keyboard control. Use Apple’s direct feedback, spatial continuity and respect for platform conventions.
An expert must be able to repeat the task quickly. A new user must be able to find it without a shortcut.

This file stands alone. Copy it into a project as `DESIGN.md`. Add the following instruction to the project’s agent instructions.

> Before a UI change, read DESIGN.md. Identify the user task, existing components, applicable project rules and tests. Do a test of the complete interaction. Report evidence and any exceptions.

## 1. Make the decision before the screen

For a new feature, complete this short record. For a small correction, identify the defect in the existing flow.

| Question | Example for a launcher |
| --- | --- |
| Who uses it, when and how often? | A keyboard user checks the next meeting between tasks, many times a day. |
| What must the user see first? | The start time and title. |
| What must stay easy? | Type a query immediately. Press Enter to open the first result. |
| What can disappear? | The meeting can leave the screen as soon as the query starts. |
| Which behavior do we want to encourage? | Check the next event and return to work. Put the full agenda one action away. |
| What alternative did we test? | A second window needs another shortcut. A permanent panel takes space from results. |
| What result proves the choice? | The user can read the time without a key. The search needs no extra key or wait. |

1. Identify the smallest change that solves the problem. Include the option to remove a step.
2. For a new flow, compare two structures with the same realistic content. Keep the colors constant.
3. Use the actual input device for the frequent path, a mistake and the return path.
4. Keep a familiar action at its usual location. Change its location only for an identified problem.
5. Use the smallest set of shared components that supports the selected flow.

**Order of decisions.** Obey the product brief, platform requirements, access needs and project constraints.
Use the existing design system for an existing product. The values below supply defaults where the project has none.
If a local rule prevents access, report the conflict. Find a treatment within the project limits that gives access.
Record a necessary exception once, with its scope, reason and test. Do not copy exceptions between projects.

## 2. Compose around the work

- Start with one main object. Use a list for comparison, a document for reading, or a canvas for direct manipulation.
- Keep the object name at the leading edge. Keep its actions at the trailing edge. Align repeated values on a common axis.
- Use one clear title. If the selected object already identifies the view, omit the duplicate heading.
- Show the value before its explanation. Keep units beside the value. Align times and changing quantities with tabular digits.
- Show frequent actions directly. Put occasional actions in a labeled menu. Show a configured option where the user can change it.
- Size an input for the expected answer. A short update can start with two lines. Let the field expand for longer text.
- Reserve playful feedback for a pause after completion. Let the user continue immediately.
- Use one primary action per active view at most. A view for reading can have none.
- Use rows for items with the same fields. Use a card only when the contents form one independent object or action.
- Use a gap first, then a different fill, then a rule if the groups still merge. Avoid a frame inside another frame.
- For emphasis, first change position or space. Then try weight, size and color, in that order. Stop when the distinction is clear.

**Product identity.** Select one detail that depends on the work. A clipboard can show a color sample beside its exact value.
A calendar can align the next event with the time column. A launcher can remove all optional content on the first keystroke.
Keep utility controls familiar. Avoid decorative badges, arbitrary numbers, gradients on headings and repeated introductions.

**Product pages.** Demonstrate one complete task with its actual result. A large image or a short sequence can introduce that task.
Keep the next link in view without motion. Keep normal scroll, text selection and browser navigation.
Keep this extra space and visual emphasis off frequently used work screens.

## 3. Adapt to space and input

Use the available window after system insets. Measure the content area again after a resize, zoom, keyboard change or rotation.
Use logical units. Use CSS pixels on the web, points on Apple platforms, dp on Android and DIPs on Windows.
Apply the phone and short-height rules first. The width table gives initial choices for the remaining space.
The content must fit at the current text size.

| Available width | Initial structure | When space decreases |
| --- | --- | --- |
| Below 600 | One pane. Open detail in the same space. | Back returns to the same item and scroll position. |
| 600–839 | One pane with a 64-unit navigation rail if useful. | Use a temporary panel for detail if both panes cannot fit. |
| 840–1199 | A rail and list with detail if all three fit. | Use a rail and one work area if the detail cannot fit. |
| 1200 and above | A 240-unit sidebar and a flexible work area. Add a 320-unit inspector only for comparison or frequent edits. | Remove the inspector first. Then reduce the sidebar to a rail. |

Reserve at least 280 for a list and 440 for its detail by default. Include gaps and padding in the fit calculation.
For example, a 64 rail, 280 list, 440 detail, two 16 gaps and two 24 margins need 864 units.
With a 240 sidebar, 320 inspector, three 16 gaps and two 32 margins, the same list and detail need 1392 units.
Use the actual minimum widths if labels need more space. A wide screen alone does not require more panes.

### Phone

- Keep a bottom dock for primary destinations in portrait and landscape. Use three to five stable destinations when the product has that many.
- Keep a single pane on a phone. At 844 × 390, keep the dock below the content. Do not add a rail.
- Give each destination a short label and a familiar symbol. Use a shape or weight change and the selected state for assistive tools.
- Keep the order fixed. Keep the position, filters and navigation history of each destination. Put extra destinations under More.
- Use a 56-unit dock plus the bottom safe area. Reserve that full height below the last scroll item.
- Put frequent commands near the thumb, above the dock or beside the object. Keep commands separate from destinations.
- In a short landscape window, remove extra header rows first. Use an inline icon and label if they fit. Keep touch targets intact.
- During text entry, hide the dock if the software keyboard covers it or lifts it above the keys.
- Keep the field, its error and the completion action visible. Restore the dock on dismissal.
- Let long labels and large text increase height. Check both hands. Give swipe and long-press actions a visible menu equivalent.

### Tablet

- Use the available pane width at every rotation and split position. A narrow tablet pane can use the phone layout.
- At 540 × 900, use a dock. At 820 × 1180, use a rail and one pane.
- At 1180 × 820, use a rail with two panes if they fit.
- Below 500 units of usable height, use one work pane. Keep the selected detail when the keyboard opens.
- When two panes fit, keep the selected row visible beside its detail. Use a sidebar for repeated changes of section.
- Keep the same destinations when the dock becomes a rail. Show one navigation control for each destination.
- Keep the draft, caret, selected ID, scroll anchor and open detail. If the list disappears, Back must restore it.
- Support touch, keyboard, pen and pointer together. A paired keyboard must not reduce the touch area.

### Desktop and laptop

- Use horizontal space for comparison. Keep the main toolbar to one row of 44 units by default.
- For a touch laptop, increase the toolbar and rows to at least 48. Keep pointer and keyboard support active.
- Put filters beside their results. Move low-use commands to a menu before a second toolbar becomes necessary.
- Below 500 units of usable height, remove optional summaries and large titles. Keep the active row and its next action visible.
- In a narrow window, collapse panels before the content. Keep keyboard access. A small desktop window can keep desktop navigation.
- Limit prose to about 60–75 characters per line. Give tables and editors the width they need. Keep row actions near their data.

## 4. Set type and geometry

Use the platform text styles where available. On Apple platforms, use system styles and Dynamic Type.
On Windows, start with Segoe UI Variable Text and a Segoe UI fallback. On Android, use the system family and scalable text.
On the web, start with `system-ui, sans-serif`. Use an existing brand family if it supports the required scripts and weights.
Use one UI family. Reserve a second family for code or a deliberate editorial role.

| Role | Desktop size / line height | Touch size / line height | Weight and purpose |
| --- | --- | --- | --- |
| Supporting text | 12 / 16 | 14 / 20 | 400 for time, location or source |
| Body | 14 / 20 | 17 / 24 | 400 for content |
| Control label | 14 / 20 | 16 / 22 | 500 for an action |
| Section | 16 / 22 | 20 / 26 | 600 for a group |
| View title | 20 / 26 | 24 / 30 | 600 for orientation |
| Display | 32 / 38 | 30 / 36 | 600 for an introduction or a single key value |

- Keep the default letter spacing for body text. Use optical sizing if the font supports it. Avoid artificial bold and thin body text.
- Use sentence case. Limit a row to two text sizes. Keep critical data at body size.
- Align text on baselines. Center symbols on the letters. Examine arrows and play symbols at actual size.
- Correct a glyph offset in the shared icon once. Keep the hit area centered. Use one icon family and stroke weight per size.
- Wrap instructions and errors. If space limits a title, keep the part that identifies the item. Show the full text on focus and touch.
- Test long translations, right-to-left text, mixed scripts, missing fonts, tabular digits and 200% text. Mirror directional controls when the action reverses.

| Geometry | Default | Reason |
| --- | --- | --- |
| Space | 4, 8, 12, 16, 20, 24, 32, 48 | Start at 8 inside a group and 16 between groups. |
| Outer margin | 16 compact, 24 regular, 32 wide | Keep the leading edge common to titles, data and footer actions. |
| Row | 32 dense pointer, 44 regular, 56 with detail | Increase height for touch and text. Keep targets separate. |
| Radius | 8 control, 12 group, 16 overlay | For concentric edges, subtract the inset from the outer radius. Use zero if the result is negative. |
| Rule | One device pixel | Align to the pixel grid. Inset a row separator to the text edge. |
| Icon | 16 pointer, 20 touch | Use shape and position to identify function. Keep the hit area independent. |

## 5. Use color for meaning

A token is a named design value. Give each value a role. Components use roles. Themes supply values.
For a new product, start with the following opaque sRGB pairs. Use the host palette in an existing product.
If the brand changes, derive a new set of roles from the three theme inputs below. Keep overrides out of individual components.

| Role | Light | Dark | Use |
| --- | --- | --- | --- |
| `canvas` | `#F6F7F9` | `#14161A` | Work area |
| `group` | `#ECEFF3` | `#1A1D24` | Related content or secondary control |
| `overlay` | `#FFFFFF` | `#242833` | Menu or temporary panel |
| `hover` | `#E3E7ED` | `#252A34` | Pointer location |
| `selected` | `#DBE8FD` | `#233A58` | Current item, with a mark or a weight change |
| `ink` | `#181C23` | `#FAFAFA` | Main text and active icons |
| `secondaryInk` | `#4C5666` | `#ADB6C5` | Supporting text |
| `edge` | `#6A7586` | `#8794A9` | Required boundary or state mark |
| `accent` | `#2C55AC` | `#8CBEFF` | Primary action, links and focus |
| `accentHover` | `#254B9F` | `#A3CCFF` | Primary hover |
| `accentPress` | `#1A397F` | `#73B0FE` | Primary press |
| `onAccent` | `#FFFFFF` | `#0F1B2B` | Label on all three accent fills |
| `success` | `#176641` | `#79DBA8` | Confirmed completion |
| `warning` | `#804900` | `#F4C477` | Attention before a problem |
| `danger` | `#A42C38` | `#FF949B` | Failure or destructive action |

### Change the palette

1. Select the background, accent and contrast target. Keep the neutral surfaces close in hue and low in chroma.
2. Use OKLCH to adjust lightness, chroma and hue independently. Lightness sets hierarchy. Chroma controls emphasis. Hue identifies a category.
3. Start with neutral chroma near 0.01. Adjust lightness by 0.02–0.04 per surface as a trial. Evaluate both themes separately.
4. If a color exceeds the display gamut, decrease chroma first. Measure the final sRGB values after conversion and compositing.
5. Use one strong accent per region. Keep focus visible even when the primary action already uses the accent.
6. Use a label or symbol with each status. An idle, muted or disconnected optional feature can be neutral.
7. For a scale, change lightness in one direction. For a signed value, use two hues around a labeled midpoint.
8. For separate categories, use distinct hues and direct labels. Include the value, unit, period and missing data in charts.

Measure text against each surface it touches. Use at least **4.5 to 1** for text and **3 to 1** for necessary icons, boundaries and focus.
Use the final composite, including hover, selection and the image behind a translucent layer. Never round a failure up.
If secondary text fails, use main ink. If both fail, change the surface. Keep system colors in high-contrast mode.
For example, dark `secondaryInk` on `selected` gives approximately 5.65 to 1. Dark `onAccent` on `accent` gives 9.01 to 1.
Do not assume that white text works on a light accent.

### Shade by depth

| Level | Treatment | Reason |
| --- | --- | --- |
| 0 · Work area | Canvas. No internal shadow. | The work is stationary. |
| 1 · Group | A single fill step. No shadow or perimeter by default. | The items belong together. |
| 2 · Overlay | Overlay fill, one fine edge and a shadow. | The object covers work and can close independently. |

Use a consistent light source above the view. Start a light-theme overlay with black shadows at 12% and 10%.
Use offsets of 1 and 8 vertically, zero horizontally, and blur radii of 2 and 24 respectively.
In dark mode, raise surface lightness first. Use a subtle top highlight only if the edge disappears.
A decorative separator can use `edge` at 20%. A necessary control boundary uses full contrast.
Use a translucent material only where it preserves context for navigation or controls.
For reduced transparency, high contrast or unpredictable backgrounds, use a solid fill. Keep text, charts and scrolling lists opaque.

## 6. Standardize the controls

Use one button component. Its inputs are purpose, emphasis, size, label, optional icon and state.
Keep the color, spacing and motion rules inside the component. Use a named variant for a repeated exception.
Before you add a variant, compare two actual uses. If only the position differs, change the parent layout.
Use a button for an action. Use a link for navigation.
Use a switch for an immediate binary setting. Use a checkbox for membership.
Use tabs for related views. Keep a visible label on every form field.

| Size | Minimum height | Horizontal padding | Icon and gap | Use |
| --- | --- | --- | --- | --- |
| Compact | 28 | 10 | 16 and 6 | Dense pointer toolbar |
| Regular | 32 | 12 | 16 and 6 | Desktop command or dialog |
| Touch | 48 | 16 | 20 and 8 | Phone, tablet or hybrid control |

- Use intrinsic width. Use a full row only for a deliberate main action on a narrow screen. Keep peer controls the same height.
- On iOS and iPadOS, use a hit area of at least 44 × 44 pt. On Android, use at least 48 × 48 dp.
- For other touch targets, use at least 48 × 48 logical units.
- If a visible control is smaller, expand its hit area. If targets overlap, increase the row height or change the layout.
- Use `accent` and `onAccent` for the primary command. Use `group` and `ink` for a secondary command.
- Use a transparent control for a repeated local command. Add a fill on hover. Give an icon-only control a name and a tooltip.
- Use danger ink and a specific verb for destructive choices. Offer Undo for reversible changes. Confirm an irreversible action with its object and consequence.
- Name the result. Use “Save changes”, “Copy link” or “Remove widget”. Keep the same verb in the menu and feedback.

| State | Visible behavior | Input behavior |
| --- | --- | --- |
| Rest | Stable label and dimensions | Show a usable action or a clear prerequisite. |
| Hover | Use the hover fill. Keep a selection mark. | Require no hover for access. |
| Press | Use the pressed accent or a stronger neutral edge. | Show feedback on press. Activate once on release inside. Cancel on release outside. |
| Selected | Use the selected fill and a check, bar or weight change. | Expose the selected state. Keep the item in place. |
| Focus | Use a 2-unit outline with a 2-unit gap. Keep selection. | Show keyboard focus above every state. Scroll it clear of fixed controls. |
| Busy | Keep the label width. Replace the icon with progress or add short status text. | Prevent duplicate submission. Announce the result once. |
| Unavailable | Keep the reason readable. Hide commands that cannot apply. | If the user can fix the cause, show how. |
| Error | Show the problem and a recovery action beside the object. | Keep the draft and the failed selection. |

**Example.** A desktop “Save changes” button has height 32, radius 8, padding 12, a 16 icon and a 6 gap.
The button keeps its width during the save. After success, show “Changes saved” near the form.
On failure, keep the draft. Show “Could not save changes. Try again.” Keep keyboard access to Retry.

## 7. Make interactions predictable

- Give each command one ID, label, availability rule and handler. Use it for buttons, menus, shortcuts and assistive actions.
- For a repeated task, compare the key count with the previous version. Keep the previous path unless it caused the problem.
- For frequent work, expose shortcuts beside the actions. For occasional work, put the next step in view.
- Keep Tab order consistent with reading order. In a composite control, use one Tab stop and arrow keys between peers.
- Keep native text editing, composition, clipboard and system shortcuts intact. Use Enter for the identified default. Use Space for a focused button.
- Escape closes the top temporary layer first. Return focus to the trigger. If it no longer exists, use the nearest valid item.
- In a picker, focus the filter on keyboard entry. On touch, show the choices until the user taps the filter.
- Group selected items on entry. Update checks immediately. Sort again only on reopen.
- Place a menu within the available space before the first frame. Protect diagonal pointer travel from the parent item to the submenu.
- For drag, show the destination before release. Include Move up and Move down or equivalent commands. Escape cancels without a change.
- Keep a draft through an error, a resize and a temporary interruption. Show the difference between no data, no matches and unavailable data.
- Use a small visible status for background work. For agent work, show the task, pending input, changes, source and review action.
- Identify summaries and filtered counts. Give access to the full set. Keep a human decision available before an irreversible change.

## 8. Give each delay a reason

Start with no animation. Add movement only to explain a change of state, origin or destination.
These are house defaults for custom controls. Use the native behavior of system controls.
Use elapsed time for animation. Start the state change immediately. Do not delay input until an animation ends.

| Event | Time | What changes and why |
| --- | --- | --- |
| Keystroke, checkbox, focus, direct drag | 0 ms delay | Show the new state on the next frame. Keep the feedback with the input. |
| Press and release | Immediate press, 80 ms release | Change the fill. Keep the target and text still. |
| Hover | Immediate entry, 100 ms exit | Identify the target now. Clear the old fill immediately between dense rows. |
| Selection between peers | 120 ms | Move one highlight. Snap on a long jump or a view change. |
| Menu or popover | 140 ms in, 100 ms out | Move at most 4 units toward the opening direction. If the menu flips, change its origin. Reverse on close. |
| Panel or sheet | 220 ms in, 180 ms out | Enter from its attached edge. Follow direct manipulation without delay. |
| Tooltip | 600 ms first, 200 ms for an unfamiliar symbol | Once a hint opens, show adjacent hints immediately for 500 ms after exit. Dismiss on Escape. |
| Data request | Immediate feedback, progress after 200 ms | Keep valid data in place. Avoid a flash for fast results. Show a recovery path on failure. |

Use `cubic-bezier(0.2, 0, 0, 1)` for entry and feedback. Use `cubic-bezier(0.4, 0, 1, 1)` for exit.
When the direction changes, start from the current position. Keep the velocity for a spring. Cancel old completion callbacks.
Keep layout and hit targets stable. Do not animate typing, every list item, window size or a routine data refresh.
With reduced motion, apply the final state immediately. Keep focus, confirmation and error text. Stop animation work at rest.

**Local response.** Read available data from the device. Apply reversible edits locally. Synchronize in the background.
For example, a user can pin a note and immediately open it. Keep the pin in place if synchronization needs a retry.
If the server rejects the edit, restore the previous state. Show the cause. Keep the proposed change where possible.
Use explicit Save for a group of changes that must take effect together. Keep an irreversible operation pending until confirmation.

**Performance.** Keep local input independent of the network. A frame lasts about 16.7 ms at 60 Hz and 8.3 ms at 120 Hz.
Measure input to visible response separately from draw time. Record device, load, sample count and slow frames.
Show the age of cached data if an old value can change a decision. Wait for confirmation before a success message.

## 9. Verify the complete task

Use checks that apply to the product. Record the results. Mark a test that you could not run as unverified.

| Test | Pass condition |
| --- | --- |
| First look | A new user can identify the object, its state and the next step. |
| Repeat | The second task needs no extra dismissal, scroll or wait. |
| Correction | A second click can reverse a toggle in place. Escape restores context. Undo restores the object and its position. |
| Input | Keyboard, pointer, touch and assistive tools can reach the same actions. No hover-only or drag-only command exists. |
| Size | Use 390 × 844 and 820 × 1180 in both orientations. Add 540 × 900 split, 1280 × 720 and 1440 × 900. Keep state at each change. |
| Access | Check large type, long labels, right-to-left text, safe areas, keyboard occlusion, contrast and reduced motion. |
| Data | Check first use, empty, long, stale, offline, busy, error, retry, lost permission and successful return. |
| Motion | Interrupt open with close. Reverse direction rapidly. The final input wins. Nothing moves at rest. |
| Consistency | Compare the same action on two screens. Match the label, shortcut, component and result. |

**Agent handoff.** State the task and the behavior you protected. Identify reused components and any exception.
Include the checks you ran, evidence of the result and the checks that remain. Use a recording for a timing defect.
If a defect affects several screens, correct the shared component and add a test there.
