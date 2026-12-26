---
name: apple-craft
description: AetherShell UI rules. Use before adding or changing any surface, widget, layout, color, radius, copy or interaction in aether-ui or aether-shell.
---
# Apple-craft rules
Test: one glance answers "what is this, what do I do next?". If not, remove before restyling.

## Hard limits
Software D2D only. No circles, arcs or ring gauges. `radius <= 0.4 * min(w, h)`. ULW 880x640 p99 <= 4.0 ms.
Palette tokens only, never literal colors. `TokyoNight` is frozen. OS replacements default OFF.

## Elevation (max 3 levels; a level is a fill step, not a border)
0 window `panel_bg` · 1 group `pill_bg`, NO stroke · 2 popover `surface_hi` + 1px border + shadow.
Never a bordered box inside a bordered box. Separators: 1 device px, `border` @50%, inset to text x.

## Radius
`window = min(1.5 * corner_radius, 22)` · `card = 12` · `control = 8`. Nested: `max(2, outer - inset)`. One radius per level.
Use G2 squircles on fill/stroke/grad rects and `Cmd::BitmapRounded` for rounded images (never `PushLayer`).

## Type (body B)
Title `1.38*B` bold, one per screen · Body `B` · Body bold for selection/emphasis only · Small `.88*B` muted.
Sentence case. No ALL-CAPS kickers. Tiny only for keycaps. Max 2 sizes per row.

## Space
4 · 8 · 12 · 16 · 20 · 32. Group padding 16, between groups 20, label->group 8. Row 44 (54 with detail).
Content column <= 680, centred. Controls take intrinsic width, never a % of the row.

## Color
One accent use per region (selection OR primary). Semantic colors only for state needing action.
"Muted", "VPN off", "dock off" are normal: muted ink. Max 1 primary button per window.

## Disclosure
Primary: <= 7 choices at rest. Secondary: right-click, mirrored by Ctrl+K or a menu key.
Tertiary: a collapsed disclosure. Rows with no effect are hidden, not disabled.
Never show raw paths, exe names or config text by default. Destructive: menu + confirm, never at rest.

## Auto-hide + lock
Every floating surface hides on blur/leave. Trailing 28px lock (`\u{E718}` / `\u{E840}`) keeps it.
Locked: blur ignored, Esc and hotkey still close. Launcher/Hub lock = session; Dock = `!dock.auto_hide`.
Popovers (Control Center, Today, menus) have no 28px lock: they always dismiss on blur.
Opening our own menu is not a blur.

## Motion
Reveal and glide only, interruptible, off when animations are off. Never animate layout size.
Reveal = position + alpha only; never scale the root.
Panels of the bar and a side Dock are the exception: they grow out of the frame at the pressed item (`overlay/unfold.rs`, `overlay/joint.rs`), stay attached to it with the same inside curve, and fold back.
Only the outline moves; content is laid out once at its final size, then uncovered row by row. A track or page change glides the outline.

## Before done
Keyboard path · right-click path · empty/long/error text · scale 0.85 and 1.35 · 100/150/200% DPI · 200% DPI dirty-path p99 <= 4.0 ms ·
all 8 themes · contrast >= 4.5 text, 3 glyphs · remove one more thing.
