//! Dock layout, paced frames, painting, hover labels, and auto-hide.

use super::*;

// ---- Layout ----------------------------------------------------------------------------------

pub(in crate::dock) fn geometry(s: &DockState, cfg: &aether_types::Config) -> DockGeom {
    let dock = &cfg.dock;
    let pos = dock.position;
    let bar = app::bar_on(s.monitor.rect);
    // One Snow: a side Dock leaves it to the bar. A bottom Dock is its own piece and keeps one.
    let snow = layout::is_vertical(pos) && bar.is_some() && app::bar_has_snow(cfg);
    let tiles: Vec<Tile> = build_tiles(&s.groups, dock, snow);
    let label_h = if dock.show_labels && !dock.pure_macos { layout::label_strip(DesignTokens::from_config(cfg).small_size) } else { 0.0 };
    let screen = Screen { work: effective_work(&s.monitor, s.reserved, pos), dpi: s.monitor.dpi.max(96), seam: has_seam(&s.monitor, pos) };
    let g = layout::compute_with_labels(&tiles, screen, pos, dock.icon_size, s.cap, label_h, placement::flush_side(dock));
    DockGeom { bar: bar.filter(|_| g.flush), ..g }
}

/// Recomputes tiles and geometry from the groups, places slot springs and publishes drop zones.
pub(in crate::dock) fn relayout() {
    let cfg = app::config();
    let zones = with_dock(|s| {
        let pos = cfg.dock.position;
        let g = geometry(s, &cfg);
        s.folders = crate::folders::all(&cfg);
        s.cap = g.cap;
        s.pos = Some(pos);
        if s.geom.as_ref().is_none_or(|o| o.phys != g.phys || o.dpi != g.dpi || o.pos != g.pos) {
            s.paint_cache.full = true;
        }
        let live: Vec<TileKey> = g.tiles.iter().map(|(t, _)| t.key).collect();
        s.slots.retain(|k| live.contains(k));
        s.motion.retain(|(k, _)| live.contains(k));
        if let Some(d) = &s.drag {
            if !live.contains(&d.key) {
                s.drag = None;
            }
        }
        match &s.drag {
            Some(d) => {
                let preview = d.preview(&g);
                for (k, m) in preview {
                    s.slots.place(k, m);
                }
            }
            None => {
                for (t, m) in &g.tiles {
                    s.slots.place(t.key, *m);
                }
            }
        }
        for (t, _) in &g.tiles {
            let on = ring_state(s, t.key).is_some_and(|r| r.1);
            s.motion.to((t.key, CH_RING), f32::from(u8::from(on)), preset::HOVER);
        }
        if s.hover.is_some_and(|h| !live.contains(&h)) {
            s.hover = None;
        }
        let origin = g.reveal_origin(s.reveal.offset(g.travel));
        s.origin = origin;
        let groups = &s.groups;
        let (zones, targets) = dock_drop::zones(&g, g.origin, |k| {
            groups.iter().find(|x| x.key() == k).is_some_and(|x| x.is_running() || x.open_with_exe().is_some())
        });
        s.drop_targets = targets;
        s.geom = Some(Arc::new(g));
        zones
    });
    if let Some(z) = zones {
        crate::ole_drop::set_zones(&z);
    }
    publish_strip();
    // Apps opening or closing can change the fitted icon, so the reserved strip follows it.
    // `reserve` returns early when the strip is unchanged.
    if with_dock(|s| s.visible && s.appbar) == Some(true) {
        reserve();
    }
}

/// Ring of an app tile: its ink, and whether its colours turn. `None` for a closed app.
pub(in crate::dock) fn ring_state(s: &DockState, key: TileKey) -> Option<(u32, bool)> {
    let g = s.group(key)?;
    let pal = app::tokens().palette;
    let light = |a| ThemePalette::with_alpha(ring_ink(&pal), a);
    if s.flash.contains(&key) {
        return Some((pal.warn | 0xFF, false));
    }
    if !g.is_running() {
        return s.launching.is_launching(g.ident(), Instant::now()).then_some((light(RING_QUIET), false));
    }
    let hidden = g.windows.iter().all(|w| w.is_minimized);
    Some((light(if hidden { RING_QUIET } else { RING_OPEN }), g.is_active()))
}

/// Still rings are white on a dark Dock, whatever tint the theme gives its text, and the text
/// colour on a light one.
pub(in crate::dock) fn ring_ink(pal: &ThemePalette) -> u32 {
    if is_dark(pal) { aether_ui::scene::mix(pal.text, 0xFFFF_FFFF, 0.7) } else { pal.text }
}

/// Opacity of a still ring: an open app, and one that only has minimised windows or is starting.
pub(super) const RING_OPEN: u8 = 0xDC;
pub(super) const RING_QUIET: u8 = 0x70;
/// A tile without a ring of its own gets this one under the pointer.
pub(super) const RING_HOVER: f32 = 144.0;

/// Ink and turning share of a tile's ring this frame; `None` draws no ring.
pub(in crate::dock) fn ring_look(state: Option<(u32, bool)>, turning: f32, hover: f32, selected: bool, pal: &ThemePalette) -> Option<(u32, f32)> {
    if selected {
        return Some((pal.accent | 0xFF, 0.0));
    }
    // Sixteen steps: every shade is one cached bitmap.
    let step = (hover.clamp(0.0, 1.0) * 16.0).round() / 16.0;
    match state {
        Some((ink, _)) => {
            let a = (ink & 0xFF) as f32;
            Some((ThemePalette::with_alpha(ink, (a + (255.0 - a) * step) as u8), turning))
        }
        None => (step > 0.0).then(|| (ThemePalette::with_alpha(ring_ink(pal), (RING_HOVER * step) as u8), 0.0)),
    }
}

// ---- Frames ----------------------------------------------------------------------------------

/// Starts paced frames (animations on) until everything settles.
pub(in crate::dock) fn request_frames() {
    if !animate() {
        return;
    }
    host().frames.set(true);
    if !FRAMES_ON.swap(true, Ordering::AcqRel) {
        frame::request(Client::Dock, RateCap::Monitor);
    }
}

pub(in crate::dock) fn release_frames() {
    host().frames.set(false);
    if !hosts().iter().any(|h| h.frames.get()) && FRAMES_ON.swap(false, Ordering::AcqRel) {
        frame::release(Client::Dock);
    }
}

/// `WM_AETHER_FRAME` for the Dock.
pub fn on_frame(info: FrameInfo) {
    for h in hosts() {
        if h.frames.get() {
            scoped(&h, || step_frame(info));
        }
    }
}

pub(in crate::dock) fn step_frame(info: FrameInfo) {
    let dt = if info.dt.is_finite() { info.dt.clamp(0.0, MAX_DT) } else { MAX_DT };
    let res = with_dock(|s| {
        let reveal = s.reveal.step(dt);
        let mut content = s.motion.step(dt);
        content |= s.slots.step(dt);
        content |= s.label.pill.step(dt);
        content |= s.label.fade.step(dt);
        let done = !s.visible && s.reveal.is_hidden();
        (reveal, content, done)
    });
    let Some((reveal, content, done)) = res else { return };
    let pop = stacks::step(dt);
    if pop {
        stacks::paint();
    }
    if done {
        conceal();
        return;
    }
    if content {
        paint();
    } else if reveal {
        transform_only();
    }
    if !(reveal || content || pop) {
        release_frames();
    }
}

/// Reveal-only frame: move / fade the committed canvas without redrawing.
pub(in crate::dock) fn transform_only() {
    let hwnd = dock_hwnd();
    let ok = with_dock(|s| {
        let Some(g) = s.geom.as_ref() else { return true };
        let pos = g.reveal_origin(s.reveal.offset(g.travel));
        s.origin = pos;
        s.fs_hidden || s.layered.transform(hwnd, Some(pos), s.reveal.alpha())
    })
    .unwrap_or(true);
    if !ok {
        paint();
    }
}

// ---- Paint -----------------------------------------------------------------------------------

pub fn repaint() {
    if is_visible() {
        paint();
    }
}

pub(in crate::dock) fn monogram_color(pal: &ThemePalette, hue: u32) -> u32 {
    match hue % 3 {
        0 => pal.accent,
        1 => pal.ok,
        _ => pal.muted,
    }
}

pub(in crate::dock) fn is_dark(pal: &ThemePalette) -> bool {
    let (r, g, b, _) = ThemePalette::to_rgba_f32(pal.panel_bg);
    0.2126 * r + 0.7152 * g + 0.0722 * b < 0.5
}

/// Art of an app tile; `true` when a timed placeholder needs a repaint later.
pub(in crate::dock) fn app_art(s: &mut DockState, g: &DockGroup, px: u32, pal: &ThemePalette, now: Instant) -> (TileArt, bool, bool) {
    let ident = g.ident();
    let dark_plate = |ident: &str| is_dark(pal) && dock_icons::icon_luma(ident).is_some_and(|l| l < 0.2);
    let monogram = || {
        let seed = dock_icons::monogram_seed(&g.display_name);
        TileArt::Monogram { initial: seed.initial, color: monogram_color(pal, seed.hue) }
    };
    if let Some(site) = g.site.as_deref() {
        // The site's own icon, else its letter: the browser's icon would name the wrong app.
        let Some(icon) = web::site_icon(site) else { return (monogram(), false, false) };
        let art = s.icons.ready(&format!("site:{site}:{:x}", icon.key), px, &icon.raw);
        return (TileArt::Icon(art), is_dark(pal) && icon.luma < 0.2, false);
    }
    match s.icons.slot(ident, px).cloned() {
        Some(Slot::Ready(icon)) => (TileArt::Icon(icon), dark_plate(ident), false),
        Some(Slot::Pending) => {
            let since = match s.icon_since.get(ident) {
                Some(t) => *t,
                None => *s.icon_since.entry(ident.to_string()).or_insert(now),
            };
            if now.saturating_duration_since(since) >= ICON_TIMEOUT {
                (monogram(), false, false)
            } else {
                (TileArt::Placeholder, false, true)
            }
        }
        Some(Slot::Failed(at)) if at.elapsed() < FAILED_RETRY => (monogram(), false, false),
        _ => {
            let job = dock_icons::app_icon_job(ident.to_string(), g.spec.clone(), g.windows.first().cloned());
            match s.icons.request(ident, px, job) {
                Some(icon) => (TileArt::Icon(icon), dark_plate(ident), false),
                None => {
                    s.icon_since.insert(ident.to_string(), now);
                    (TileArt::Placeholder, false, true)
                }
            }
        }
    }
}

/// A name for under a tile.
pub(in crate::dock) fn short_label(name: &str) -> Arc<str> {
    let name = name.trim();
    if name.chars().count() <= 10 {
        return name.into();
    }
    let mut out: String = name.chars().take(9).collect();
    out.push('\u{2026}');
    out.into()
}

pub(in crate::dock) fn label_text(s: &DockState, key: TileKey) -> Option<String> {
    if let Some(d) = &s.drag {
        return (d.key == key && d.removing).then(|| "Remove".to_string());
    }
    Some(match key {
        TileKey::Apps => "Apps".into(),
        TileKey::App(_) => s.group(key)?.label(),
        TileKey::Folder(id) => s.folder(id)?.title(),
        TileKey::Trash => "Recycle Bin".into(),
        TileKey::More => "More apps".into(),
    })
}

/// Paints the Dock canvas (dirty rects when only tiles / the label changed).
pub(in crate::dock) fn paint() {
    let hwnd = dock_hwnd();
    if hwnd.is_invalid() {
        return;
    }
    let tokens = app::tokens();
    let pal = tokens.palette;
    let (zoom, colors) = {
        let cfg = app::config();
        (cfg.dock.magnification_pct.min(15) as f32 * 0.01, cfg.dock.ring_colors)
    };
    let now = Instant::now();
    let pending_icon = app::with_app(|a| {
        with_dock(|s| {
            if !s.visible && s.reveal.is_hidden() {
                return false;
            }
            // Snapshots: `Arc` clones, never the geometry, the tiles or the groups.
            let Some(g) = s.geom.clone() else { return false };
            let groups = s.groups.clone();
            let scale = g.scale();
            let px = ui_icons::px_bucket((g.icon * scale).round() as u32);
            let mut waiting = false;
            let mut views: Vec<TileView> = Vec::with_capacity(g.tiles.len());
            let drop_hover = s.drop_hover;
            let kb_sel = s.kb.as_ref().map(|k| k.sel);
            let dragged = s.drag.as_ref().map(|d| d.key);
            // Hover amounts feed the scale-only magnification (off with animations off).
            let shown: Vec<Tile> = if s.numbers { g.tiles.iter().map(|(t, _)| *t).collect() } else { Vec::new() };
            let mut hover_amt = std::mem::take(&mut s.paint_cache.hover);
            hover_amt.clear();
            hover_amt.extend(g.tiles.iter().map(|(t, _)| {
                let k = t.key;
                if !s.motion.enabled || dragged.is_some() || s.pop.open.is_some() || s.menu_open {
                    0.0
                } else {
                    s.motion.get((k, CH_HOVER))
                }
            }));
            for (i, &(t, rest)) in g.tiles.iter().enumerate() {
                let k = t.key;
                let hover = s.motion.get((k, CH_HOVER)).max(if drop_hover == Some(k) { 1.0 } else { 0.0 });
                let press = s.motion.get((k, CH_PRESS));
                let bounce = s.motion.get((k, CH_BOUNCE));
                let (mut lift, mut alpha) = (g.lift() * hover + bounce.max(-2.0), 1.0);
                let mut main = s.slots.get(k).unwrap_or(rest);
                let peak = render::magnification(&hover_amt, i);
                let wash = ((peak - 1.) / (render::MAG_PEAK - 1.)).clamp(0., 1.);
                let mut magnify = (1. + wash * zoom).min(g.zoom_max());
                if let Some(d) = s.drag.as_ref().filter(|d| d.key == k) {
                    (lift, alpha) = d.look();
                    main = d.main;
                    magnify = 1.0;
                }
                let (art, plate, inline_label) = match k {
                    TileKey::App(_) => {
                        let grp = t.group.and_then(|gi| groups.get(gi)).filter(|x| x.key() == k).or_else(|| groups.iter().find(|x| x.key() == k));
                        match grp {
                            Some(grp) => {
                                let (art, plate, w) = app_art(s, grp, px, &pal, now);
                                waiting |= w;
                                let lbl = g.show_labels().then(|| short_label(&grp.display_name));
                                (art, plate, lbl)
                            }
                            None => (TileArt::Placeholder, false, None),
                        }
                    }
                    TileKey::Apps => (TileArt::Glyph { glyph: GLYPH_APPS, ink: pal.text }, false, g.show_labels().then(|| Arc::from("Apps"))),
                    TileKey::More => (TileArt::Glyph { glyph: GLYPH_MORE, ink: pal.text }, false, g.show_labels().then(|| Arc::from("More"))),
                    TileKey::Trash => (TileArt::Glyph { glyph: GLYPH_TRASH, ink: if s.trash_items > 0 { pal.text } else { pal.muted } }, false, g.show_labels().then(|| Arc::from("Trash"))),
                    TileKey::Folder(id) => {
                        let f = s.folder(id);
                        let label = g.show_labels().then(|| short_label(&f.map(Folder::title).unwrap_or_default()));
                        (f.map_or(TileArt::Placeholder, |f| TileArt::Folder(f.mark())), false, label)
                    }
                };
                let state = ring_state(s, k);
                let ring = ring_look(state, s.motion.get((k, CH_RING)), hover, kb_sel == Some(k), &pal).map(|(ink, active)| {
                    let look = Look { ink, active, colors, offset: ring::offset_at(s.turned) };
                    let shown = (g.icon * scale).round() as u32;
                    s.rings.view(render::traced(&art, plate), shown, render::icon_radius(&g), scale, look)
                });
                let badge = match k {
                    TileKey::Folder(_) => s.unseen.get(&k).copied().unwrap_or(0),
                    _ => s.unread.get(&k).copied().unwrap_or(0),
                };
                views.push(TileView {
                    key: k,
                    main,
                    rest,
                    lift,
                    scale: 1.0 - render::PRESS_SQUISH * press,
                    magnify,
                    alpha,
                    art,
                    plate,
                    ring,
                    running: state.is_some(),
                    inline_label,
                    badge,
                    sound: s.sound.get(&k).copied(),
                    digit: digit_of(&shown, k),
                });
            }
            s.paint_cache.hover = hover_amt;
            let label = s.label.pill.rect().filter(|_| s.label.fade.value() > 0.01 && !s.label.text.is_empty()).map(|rect| LabelView {
                rect,
                text: s.label.text.clone(),
                alpha: s.label.fade.value().clamp(0.0, 1.0),
            });
            // Baked shadow for the body (rebuilt on radius / DPI changes only; its commands on
            // body moves only).
            let r = render::surface_radius(&tokens, &g);
            let radius_px = (r * scale).round() as i32;
            if s.shadow.as_ref().is_none_or(|(rp, dpi, _)| *rp != radius_px || *dpi != g.dpi) {
                s.shadow = Some((radius_px, g.dpi, BakedShadow::new(radius_px, g.dpi, tokens.shadow_strength)));
                s.paint_cache.shadow_cmds = None;
            }
            let body_key = |b: Rect| ((b.x * 64.0) as i32, (b.y * 64.0) as i32, (b.w * 64.0) as i32, (b.h * 64.0) as i32);
            let shadow: Arc<[Cmd]> = match &s.paint_cache.shadow_cmds {
                Some((bk, rp, dpi, cmds)) if *bk == body_key(g.body) && *rp == radius_px && *dpi == g.dpi => cmds.clone(),
                _ => {
                    let cmds: Arc<[Cmd]> = s.shadow.as_ref().map(|(_, _, b)| b.cmds(g.body)).unwrap_or_default().into();
                    s.paint_cache.shadow_cmds = Some((body_key(g.body), radius_px, g.dpi, cmds.clone()));
                    cmds
                }
            };
            let canvas = render::build(&tokens, &g, &views, dragged, label.as_ref(), &shadow);

            // Dirty region: static layer signature, then per-tile and label signatures.
            let statics = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (g.phys, g.dpi, g.cap, g.seps.len(), g.bar.map(|b| b as u8)).hash(&mut h);
                for v in [g.body.x, g.body.y, g.body.w, g.body.h] {
                    ((v * 64.0).round() as i32).hash(&mut h);
                }
                for sep in &g.seps {
                    ((sep * 64.0).round() as i32).hash(&mut h);
                }
                (pal.panel_bg, pal.border, pal.text, tokens.surface_hi).hash(&mut h);
                (aether_ui::frost::wanted(&tokens), aether_ui::frost::generation()).hash(&mut h);
                h.finish()
            };
            aether_ui::uia::publish(hwnd, || {
                let sel = s.kb.as_ref().map(|k| k.sel);
                aether_ui::uia::canvas_tree("Dock", &canvas, ((0, 0), scale), |k| {
                    let focused = sel == Some(*k);
                    Some(aether_ui::uia::Info { name: label_text(s, *k), focused, ..Default::default() })
                })
            });
            let cache = &mut s.paint_cache;
            let mut full = cache.full || cache.statics != statics;
            let mut dirty: Option<Rect> = None;
            let mut grow = |r: Rect| {
                dirty = Some(match dirty {
                    Some(d) => {
                        let (x0, y0) = (d.x.min(r.x), d.y.min(r.y));
                        let (x1, y1) = (d.right().max(r.right()), d.bottom().max(r.bottom()));
                        Rect::new(x0, y0, x1 - x0, y1 - y0)
                    }
                    None => r,
                })
            };
            let mut next_tiles = std::mem::take(&mut cache.next);
            next_tiles.clear();
            for v in &views {
                let sig = v.sig();
                let b = v.bounds(&g);
                match cache.tiles.get(&v.key) {
                    Some((old, ob)) if *old == sig => {
                        let _ = ob;
                    }
                    Some((_, ob)) => {
                        grow(*ob);
                        grow(b);
                    }
                    None => full = true,
                }
                next_tiles.insert(v.key, (sig, b));
            }
            if cache.tiles.keys().any(|k| !next_tiles.contains_key(k)) {
                full = true;
            }
            let next_label = label.as_ref().map(|l| (l.sig(), l.rect.inset(-2.0, -2.0)));
            if next_label.map(|l| l.0) != cache.label.map(|l| l.0) {
                if let Some((_, r)) = cache.label {
                    grow(r);
                }
                if let Some((_, r)) = next_label {
                    grow(r);
                }
            }
            cache.next = std::mem::replace(&mut cache.tiles, next_tiles);
            cache.label = next_label;
            cache.statics = statics;
            cache.full = false;
            let dirty_px = if full {
                None
            } else {
                Some(dirty.map_or(RectPx::new(0, 0, 0, 0), |d| {
                    let r = RectPx::from_dip(d, g.dpi);
                    RectPx::new((r.l - 1).max(0), (r.t - 1).max(0), (r.r + 1).min(g.phys.0), (r.b + 1).min(g.phys.1))
                }))
            };
            let pos = g.reveal_origin(s.reveal.offset(g.travel));
            s.origin = pos;
            if s.fs_hidden {
                s.hits = canvas.hits;
                return waiting;
            }
            let frame = Frame { pos: Some(pos), alpha: s.reveal.alpha(), dirty: dirty_px, ..Frame::new(g.phys.0, g.phys.1, g.dpi, &tokens, &canvas.cmds) };
            if s.layered.present(a.gfx.ui(), hwnd, &frame).is_err() {
                s.paint_cache.full = true;
            }
            s.hits = canvas.hits;
            (s.drawn, s.split) = (canvas.cmds, None);
            waiting
        })
        .unwrap_or(false)
    })
    .unwrap_or(false);
    if pending_icon {
        // SAFETY: one-shot placeholder → monogram repaint on the own window.
        unsafe {
            SetTimer(Some(hwnd), TIMER_ICON, ICON_TIMEOUT.as_millis() as u32 + 10, None);
        }
    }
    sync_ring_timer();
}

// ---- Hover / label ---------------------------------------------------------------------------

/// The hover card shows live windows, so one is enough.
pub(in crate::dock) fn preview_worthy(windows: usize) -> bool {
    windows > 0
}

pub(in crate::dock) fn label_delay(inline_labels: bool) -> u32 {
    if inline_labels { LABEL_DELAY_INLINE_MS } else { LABEL_DELAY_MS }
}

/// A hover window list just closed while the pointer rests on another tile: name that tile.
pub(in crate::dock) fn resume_label() {
    let k = with_dock(|s| s.hover.filter(|_| s.visible && !s.menu_open && s.pressed.is_none() && s.drag.is_none())).flatten();
    if let Some(k) = k {
        show_label(k, true);
    }
}

/// Pointer hover moved to `key`: lift springs, hover Window Preview Cards (`!pure_macos`),
/// and the gliding label pill.
pub(in crate::dock) fn set_hover(key: Option<TileKey>) {
    let hwnd = dock_hwnd();
    let cfg = app::config();
    let now = Instant::now();
    let hints = app::hover_hints_allowed();
    let allow_preview = hints && !cfg.dock.pure_macos;

    enum PreviewPlan {
        None,
        Immediate(TileKey),
        Delay,
        ScheduleClose,
    }

    let (warm_or_cold, preview_plan) = with_dock(|s| {
        if s.hover == key {
            return (None, PreviewPlan::None);
        }
        if let Some(old) = s.hover {
            s.motion.to((old, CH_HOVER), 0.0, HOVER_OUT);
        }
        s.hover = key;
        if let Some(k) = key {
            s.motion.to((k, CH_HOVER), 1.0, preset::HOVER);
        }
        let drag_or_menu = s.menu_open || (s.drag.is_some() && !s.drag.as_ref().is_some_and(|d| d.removing));
        let win_pop_open = s.pop.open.is_some();
        let has_choice = key.is_some_and(|k| s.group(k).is_some_and(|g| preview_worthy(g.windows.len())));

        let preview = if allow_preview && !drag_or_menu && (!win_pop_open || s.pop.hover_opened) {
            match key {
                Some(k) if has_choice => {
                    if win_pop_open {
                        s.preview_pending = None;
                        PreviewPlan::Immediate(k)
                    } else {
                        s.preview_pending = Some(k);
                        PreviewPlan::Delay
                    }
                }
                _ => {
                    s.preview_pending = None;
                    if win_pop_open && s.pop.hover_opened {
                        PreviewPlan::ScheduleClose
                    } else {
                        PreviewPlan::None
                    }
                }
            }
        } else {
            s.preview_pending = None;
            PreviewPlan::None
        };

        // Suppress floating label pill when a popover is open (especially Window Preview Cards).
        let label_blocked = !hints || s.pop.open.is_some() || drag_or_menu || matches!(preview, PreviewPlan::Immediate(_));
        let label = match key.filter(|_| !label_blocked) {
            Some(k) => {
                let warm = s.label.fade.value() > 0.05 || s.label.last_shown.is_some_and(|t| now.saturating_duration_since(t) < LABEL_WARM);
                if warm {
                    s.label.pending = None;
                    Some(Some((k, true)))
                } else {
                    s.label.pending = Some(k);
                    Some(Some((k, false)))
                }
            }
            None => {
                if s.label.fade.value() > 0.01 {
                    s.label.last_shown = Some(now);
                }
                s.label.pending = None;
                s.label.key = None;
                fade_label(s, 0.0);
                Some(None)
            }
        };
        (label, preview)
    })
    .unwrap_or((None, PreviewPlan::None));

    match preview_plan {
        PreviewPlan::Immediate(k) => {
            app::stop_timer(hwnd, TIMER_PREVIEW);
            hide_label();
            stacks::open_windows_hover(k);
        }
        PreviewPlan::Delay => {
            stacks::cancel_hover_close();
            // SAFETY: one-shot hover preview timer on own window.
            unsafe {
                SetTimer(Some(hwnd), TIMER_PREVIEW, PREVIEW_DELAY_MS, None);
            }
        }
        PreviewPlan::ScheduleClose => {
            app::stop_timer(hwnd, TIMER_PREVIEW);
            stacks::schedule_hover_close();
        }
        PreviewPlan::None => {
            app::stop_timer(hwnd, TIMER_PREVIEW);
        }
    }

    match warm_or_cold {
        Some(Some((k, true))) => show_label(k, false),
        Some(Some((_, false))) => {
            let inline = with_dock(|s| s.geom.as_ref().is_some_and(|g| g.show_labels())).unwrap_or(false);
            // SAFETY: one-shot label delay on the own window.
            unsafe {
                SetTimer(Some(hwnd), TIMER_LABEL, label_delay(inline), None);
            }
        }
        _ => {}
    }
    request_frames();
    paint();
}

/// Label opacity target (snaps with animations off, so no frame is needed).
pub(in crate::dock) fn fade_label(s: &mut DockState, v: f32) {
    if s.motion.enabled {
        s.label.fade.set(v);
    } else {
        s.label.fade.snap(v);
    }
}

/// Shows (or retargets) the label pill over `key`; `snap` = cold appearance.
pub(in crate::dock) fn show_label(key: TileKey, snap: bool) {
    if !app::hover_hints_allowed() { return; }
    if let Some(text) = with_dock(|s| label_text(s, key)).flatten() {
        show_text(key, text, snap);
    }
}

/// The label pill over `key` with `text` in it.
pub(in crate::dock) fn show_text(key: TileKey, text: String, snap: bool) {
    let tokens = app::tokens();
    let width = app::with_app(|a| a.gfx.ui().measure(&tokens, &text, FontRole::Body)).unwrap_or(text.chars().count() as f32 * 7.0);
    with_dock(|s| {
        let Some(g) = s.geom.as_ref() else { return };
        let Some((_, m)) = g.tile(key) else { return };
        let main = s.slots.get(key).unwrap_or(m);
        let center = main + g.slot() * 0.5;
        let rect = g.label_rect(center, (width + 2.0 * LABEL_PAD_X).max(LABEL_H));
        let animate = s.motion.enabled;
        if snap || s.label.fade.value() < 0.05 {
            s.label.pill.clear();
        }
        s.label.pill.set_animate(animate);
        s.label.pill.to(rect);
        s.label.key = Some(key);
        s.label.text = text.into();
        s.label.pending = None;
        fade_label(s, 1.0);
        s.label.last_shown = Some(Instant::now());
    });
    request_frames();
    paint();
}

pub(in crate::dock) fn drop_hints(s: &mut DockState) {
    s.preview_pending = None;
    if s.label.fade.value() > 0.01 {
        s.label.last_shown = Some(Instant::now());
    }
    s.label.key = None;
    s.label.pending = None;
    fade_label(s, 0.0);
}

/// Drops every hover hint: the label and a window list still waiting to open.
pub(in crate::dock) fn hide_label() {
    with_dock(drop_hints);
    request_frames();
    if !animate() {
        repaint();
    }
}

// ---- Auto-hide -------------------------------------------------------------------------------

pub(in crate::dock) fn apply_verdict(v: Verdict) {
    let hwnd = dock_hwnd();
    match v {
        Verdict::Stay | Verdict::Focus => app::stop_timer(hwnd, TIMER_AUTOHIDE),
        Verdict::HideAfter(d) => {
            let ms = d.as_millis().clamp(10, 60_000) as u32;
            // SAFETY: own window; re-arming replaces the pending one-shot.
            unsafe {
                SetTimer(Some(hwnd), TIMER_AUTOHIDE, ms, None);
            }
        }
        Verdict::Hide => hide_local(),
    }
}

/// Pointer inside the Dock body (+16 DIP hysteresis on the inner side), the popover or the menu.
pub(in crate::dock) fn cursor_in_dock() -> bool {
    let mut pt = POINT::default();
    // SAFETY: stateless cursor query.
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return false;
    }
    let in_pop = {
        let p = stacks::pop_hwnd();
        let mut rc = RECT::default();
        // SAFETY: stateless queries on the own popover.
        !p.is_invalid() && stacks::popover_open() && unsafe { GetWindowRect(p, &mut rc) }.is_ok() && pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
    };
    let menu_raw = host().menu_hwnd.get();
    // SAFETY: stateless foreground query.
    let menu_fg = menu_raw != 0 && unsafe { GetForegroundWindow() }.0 as isize == menu_raw;
    in_pop
        || menu_fg
        || with_dock(|s| {
            let Some(g) = s.geom.as_ref() else { return false };
            let body = g.to_screen(g.origin, g.body);
            let hyst = (autohide::DOCK_HOLD_DIP * g.scale()).round() as i32;
            let edge = match g.pos {
                DockPosition::Bottom => 0,
                DockPosition::Left => 1,
                DockPosition::Right => 2,
            };
            let m = s.monitor.rect;
            let z = autohide::dock_hold_zone((body.left, body.top, body.right, body.bottom), (m.left, m.top, m.right, m.bottom), edge, hyst);
            autohide::in_zone((pt.x, pt.y), z)
        })
        .unwrap_or(false)
}

pub(in crate::dock) fn on_autohide_timer() {
    app::stop_timer(dock_hwnd(), TIMER_AUTOHIDE);
    let inside = cursor_in_dock();
    let v = with_dock(|s| s.policy.on(Signal::Timer { pointer_inside: inside }, Fg::OWN, Instant::now()));
    if let Some(v) = v {
        apply_verdict(v);
    }
}

/// A Dock menu is on screen.
pub(in crate::dock) fn menu_shown() -> bool {
    with_dock(|s| s.menu_open).unwrap_or(false)
}

/// Keeps the Dock up while a popover / menu / drag / keyboard session needs it.
pub(in crate::dock) fn hold(on: bool) {
    let v = with_dock(|s| {
        if on {
            s.holds += 1;
            s.policy.on(Signal::MenuOpened, Fg::OWN, Instant::now())
        } else {
            s.holds = s.holds.saturating_sub(1);
            if s.holds > 0 || s.menu_open {
                return Verdict::Stay;
            }
            s.policy.pointer_inside = false;
            s.policy.on(Signal::MenuClosed, Fg::OWN, Instant::now())
        }
    });
    if let Some(v) = v {
        let v = if matches!(v, Verdict::HideAfter(_)) && cursor_in_dock() { Verdict::Stay } else { v };
        apply_verdict(v);
    }
}

