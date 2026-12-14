# Evidence for the design decisions

[Design bible](../../DESIGN.md) · [AetherShell plan](widgets.md)

The demonstration and interview below supply the examples. The right column gives our design decisions.
The measurements in the design bible are project defaults. They are not measurements of Linear or Apple software.

## Raycast widgets

[Introducing Raycast Widgets](https://www.youtube.com/watch?v=AR6bvYJFRnE) · 5 min 35 s

| Time | What the video shows or describes | Decision for a launcher |
| --- | --- | --- |
| [00:00](https://www.youtube.com/watch?v=AR6bvYJFRnE&t=0s) | A stable search window survived several releases. Extensions already put useful data in commands. | Keep the search field and the usual first command in place. |
| [01:08](https://www.youtube.com/watch?v=AR6bvYJFRnE&t=68s) | A compact window shows a calendar and forecast below search. | Show an answer before the first keystroke. Give search priority on input. |
| [01:46](https://www.youtube.com/watch?v=AR6bvYJFRnE&t=106s) | Media, calendar, credits and flights have very different data. The host controls the layout. | Let each source supply data. Let the launcher set type, size, focus and actions. |
| [02:21](https://www.youtube.com/watch?v=AR6bvYJFRnE&t=141s) | The media menu puts playback commands before layout commands. | Put the frequent action on Enter. Keep configuration one level deeper. |
| [02:35](https://www.youtube.com/watch?v=AR6bvYJFRnE&t=155s) | A query replaces the entire row. Up enters it above results. Down enters it in compact mode. | Use the arrow that points toward the row. Preserve normal text input. |
| [03:09](https://www.youtube.com/watch?v=AR6bvYJFRnE&t=189s) | The keyboard can change pages, move cards, change widths and select numbered items. | Give each drag operation a keyboard equivalent. Check existing shortcuts first. |
| [03:49](https://www.youtube.com/watch?v=AR6bvYJFRnE&t=229s) | A preview shows up to four choices. Installed extensions contribute to the catalog. | Preview real widths. Keep installation separate from the decision to display private data. |
| [04:39](https://www.youtube.com/watch?v=AR6bvYJFRnE&t=279s) | The presenter values immediate access and familiar keyboard control. | Compare the time and key count for an existing search before and after the change. |

The [user manual](https://manual.raycast.com/widgets) adds details to the demonstration.
One to four widgets share the available width. A change in count resets the widths.
Hide retains order and sizes. Remove changes membership. A wider widget can show more data.
A disabled source usually leaves the row until the user enables it again. Flight Tracker is an exception.

The [API reference](https://developers.raycast.com/api-reference/widget) defines seven templates.
Charts show change. Gauges show a fraction. Lists show items. Media controls playback.
Stats compare values. Status reports one condition. Timer shows elapsed or remaining time.
The [first widget guide](https://developers.raycast.com/widgets/create-your-first-widget) separates registration, sample content and live data.

The [lifecycle guide](https://developers.raycast.com/widgets/lifecycle) separates a complete display from a live action.
Raycast can retain a card on disk. A refresh can run in the background. An old action can expire.
Setup and sign-in need a user action. A preview must have no side effects.
AetherShell can use the same separation with existing memory snapshots. It needs no new disk cache for the first release.

## Linear design interview

[Behind the Scenes of Linear’s Design](https://www.youtube.com/watch?v=icRjQePEa_A&t=2s) · 32 min 56 s

| Time | Evidence | Rule to apply |
| --- | --- | --- |
| [00:00](https://www.youtube.com/watch?v=icRjQePEa_A&t=0s) | The team demonstrates pointer travel and the origin of menus before it discusses the product. | Review the path into a control and the path back. A still image omits both. |
| [02:04](https://www.youtube.com/watch?v=icRjQePEa_A&t=124s) | Due dates require an extra step. Each issue has one owner. A small field encourages a short update. A health indicator supports a quick scan. | Make the usual choice easy. Show an optional value after the user sets it. Size the field for the expected answer. |
| [05:18](https://www.youtube.com/watch?v=icRjQePEa_A&t=318s) | The people who do the work use the tool repeatedly. A habit tracker can reward repetition. A work queue needs restraint. | Choose feedback by frequency. Reserve a playful detail for a natural pause after completion. |
| [08:58](https://www.youtube.com/watch?v=icRjQePEa_A&t=538s) | A triangular area protects diagonal pointer travel to a submenu. The menu opens toward its final position. | Resolve screen edges first. Keep the parent active while the pointer moves toward the child. |
| [09:47](https://www.youtube.com/watch?v=icRjQePEa_A&t=587s) | The sidebar control reflects panel state. A resize hint also teaches the shortcut. | Show what changed at the control. Give the same operation a direct and a keyboard path. |
| [10:50](https://www.youtube.com/watch?v=icRjQePEa_A&t=650s) | A label picker starts in the filter. It groups selected items on entry. A check changes in place until the next open. | Preserve the row under the pointer. The next click in the same place must reverse the change. |
| [11:40](https://www.youtube.com/watch?v=icRjQePEa_A&t=700s) | The first hint waits. Nearby hints appear immediately. An unfamiliar symbol can need help sooner. | Model the intent to inspect adjacent controls. Give the delay, transfer window and exit their own rules. |
| [12:35](https://www.youtube.com/watch?v=icRjQePEa_A&t=755s) | A list in a document becomes work items in context. The team treats small defects as regular work. | Keep the source, selection and next task together. Add a regression test for the smallest repeatable fault. |
| [14:56](https://www.youtube.com/watch?v=icRjQePEa_A&t=896s) | The interview connects speed to local data, background synchronization and shared actions. | Show known data first. Expose pending changes, conflicts and recovery. Keep commands consistent across input methods. |
| [17:24](https://www.youtube.com/watch?v=icRjQePEa_A&t=1044s) | A drop target explains where an item will go. A small set of theme inputs determines many related colors. | Show the destination. Keep the rest still. Derive roles from the background, accent and contrast target. |
| [18:56](https://www.youtube.com/watch?v=icRjQePEa_A&t=1136s) | The sponsor describes a latency budget for dictation. | Set a budget for each task. The dictation figure does not specify Linear animation times. |
| [21:21](https://www.youtube.com/watch?v=icRjQePEa_A&t=1281s) | Repeated use exposed a need to resume video after a short recording. Regular quality sessions trained the team to find small faults. | Use a real task twice. Look for an unnecessary recovery step on the second pass. |
| [24:47](https://www.youtube.com/watch?v=icRjQePEa_A&t=1487s) | The team tried several locations for agent sessions. Concurrent work needs visible status and a way to inspect changes. | Keep the work visible. Distinguish progress, a request for input and a result ready for review. |
| [26:55](https://www.youtube.com/watch?v=icRjQePEa_A&t=1615s) | Several working review layouts exposed the limits of a fixed sequence. The reviewer can start at different points. | Compare full tasks with the same data. Permit reverse and partial paths. |
| [29:06](https://www.youtube.com/watch?v=icRjQePEa_A&t=1746s) | Guided review groups changes by intent. A filtered count needs a visible explanation and access to the full change. | Show the reason, effect and source together. Mark a subset as a subset. Give it a “Show all” action. |

## Other sources and limits

| Source | Design consequence |
| --- | --- |
| [Linear · Design is more than code](https://linear.app/now/design-is-more-than-code) | First identify the problem and the people who face it. Compare different ways to represent the work. Use a prototype to test the choice. Reopen the question if the task fails. |
| [Medium · Decoding Linear UI](https://medium.com/@shreysampat/linear-and-the-architecture-of-feels-right-cbfff9922e6c) | This is an independent interpretation. It connects data speed, component limits, hierarchy and team habits. Test a complete workflow before a component becomes a standard. Give an occasional user more visible help. |
| [Design reset](https://linear.app/now/a-design-reset) and [UI redesign](https://linear.app/now/how-we-redesigned-the-linear-ui) | Separate navigation changes from visual corrections. Check the same header and themes in lists, details and split views. |
| [2026 interface refresh](https://linear.app/now/behind-the-latest-design-refresh) and [context menus](https://linear.app/now/invisible-details) | Reduce the emphasis of the sidebar and dividers. Keep actions in predictable locations. Show shortcuts next to menu actions. |
| [Linear on StyleX](https://linear.app/now/styling-linear-for-the-future-stylex) | Give each component a small set of public variants. Check actual output after a migration. A token name alone cannot prove visual equivalence. |
| [Linear](https://linear.app/), [2026 release](https://linear.app/releases/2026) and [Workbench](https://linear.app/workbench) | Follow one example from the request through the preview to the review. Retain the selected object across views. Keep the release narrative out of everyday controls. |
| [Orbit keynote](https://www.youtube.com/watch?v=OrNyBV2QYpE&t=253s) · supplementary | The keynote asks how a team can tell whether a change helps. Signals retains links to original feedback. Workbench and Reviews connect the change to that evidence. |
| [T3 Code](https://t3.codes/) | The product view demonstrates orchestration across providers. Use a real task to explain a complex tool. Keep provider choice secondary to the work. |
| [Copy Haste](https://www.copyhaste.app/) | A swatch, code fragment or file group identifies content before a label can. Keep the same search and paste behavior across types. |
| [Exosat](https://www.exosat.com/) and [Awwwards UI gallery](https://www.awwwards.com/websites/ui-design/) | Study scale, pacing and a single subject on an introduction page. Keep standard scrolling, keyboard access and a static alternative. Gallery selection supplies ideas, not usability evidence. |
| Apple [layout](https://developer.apple.com/design/human-interface-guidelines/layout), [tab bars](https://developer.apple.com/design/human-interface-guidelines/tab-bars) and [buttons](https://developer.apple.com/design/human-interface-guidelines/buttons) | Separate destinations from actions. Retain the position in each section. Use a generous hit area around a small symbol. The phone dock is our product choice. |
| Apple [typography](https://developer.apple.com/design/human-interface-guidelines/typography), [color](https://developer.apple.com/design/human-interface-guidelines/color), [materials](https://developer.apple.com/design/human-interface-guidelines/materials) and [motion](https://developer.apple.com/design/human-interface-guidelines/motion) | Use platform text styles, adaptive colors and optional movement. Separate navigation from content. Keep a solid alternative for transparent controls. |
| Android [window classes](https://developer.android.com/develop/ui/compose/layouts/adaptive/use-window-size-classes) and [touch targets](https://developer.android.com/guide/topics/ui/accessibility/apps) | Recheck available space when the window changes. Allow a 48 dp touch target on Android. |
| W3C [text contrast](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html), [non-text contrast](https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast.html), [target size](https://www.w3.org/WAI/WCAG22/Understanding/target-size-minimum.html) and [toolbar navigation](https://www.w3.org/WAI/ARIA/apg/patterns/toolbar/) | The house rules use 4.5 to 1 for all text. WCAG AA has exceptions for large text and small targets. A grouped toolbar can use one Tab stop and arrow keys. |
| [CSS Color 4](https://www.w3.org/TR/css-color-4/) and [Anthropic frontend-design](https://github.com/anthropics/skills/tree/c82f95bc9d46711013adb11f692bcd915f559ce0/skills/frontend-design) | Use perceptual color coordinates to make variants. Review the result with actual content. Discard decoration that another product could use without a change. |

## Council decisions

| Review | Recommendation | Decision after review |
| --- | --- | --- |
| Claude 2 · Opus 5.5 | Standardize emphasis, use perceptual color and keep reversible edits local. | Separate focus from selection. Use tested text pairs instead of universal opacity changes. Start with no motion. |
| Claude 3 · Opus 5.5 | Protect the first command, existing shortcuts and native redraw cost. Limit the row to three for large type. | Keep four when they fit. Calculate capacity from templates and text metrics. Keep pages stable on data changes. Place the row above ordinary entries for direct Up access. |
| Gemini 3 · Neon | Use the available size and input capabilities. Consider a rail on short phones. | Keep the requested bottom dock in landscape. Remove secondary headers. Include margins in pane calculations. Do not open the software keyboard on a touch picker by default. |

These are design choices. A timed task and an accessibility test can justify a change.

## Checks on this draft

- For each theme, compare eight ink roles with all five surfaces. Add the three primary button pairs.
  The lowest text ratio across 86 pairs was 5.15 to 1 or more. The lowest boundary or focus ratio across 20 pairs exceeded 3.75 to 1.
  These results apply to the opaque sample colors in the design bible.
- For the proposed launcher, 11 width arrangements, eight pin counts and three display scales give 264 cases.
  The base layout kept the gaps, right edge, body limit and hit count in each case.
- The [interaction study](launcher-study.html) passed 24 scripted checks at widths of 320, 390, 440, 575 and 728 CSS pixels.
  The checks included the first action, selection, text input, composition, playback feedback, context menus and focus return.
- The native widget release tests remain open. The study cannot establish Direct2D redraw time, screen reader behavior or actual device access.

## Source record

Research date · 2026-12-12. The two requested videos have English automatic captions.
The additional Orbit keynote has a US English caption track. It starts at 01:13.
The local `transcripts/` directory contains the original WebVTT tracks and text copies with approximate time marks.
The text copies omit repeated caption lines. Automatic captions can contain errors in names, numbers and speaker changes.
The video review used sampled frames and captions. It did not measure transition times.
The repository excludes the local caption copies. The links above work without them.
