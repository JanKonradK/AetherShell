use super::*;

#[test]
fn hover_hints_name_the_app_first_then_show_its_windows() {
    assert!(!preview_worthy(0) && preview_worthy(1) && preview_worthy(2));
    assert!(label_delay(false) < label_delay(true), "inline labels already name the tile");
    assert!(label_delay(false) >= 300 && PREVIEW_DELAY_MS >= label_delay(false));
    // A press, menu or drag drops a window list that has not opened yet.
    with_dock(|s| {
        s.preview_pending = Some(TileKey::App(1));
        s.label.pending = Some(TileKey::App(1));
        drop_hints(s);
        assert!(s.preview_pending.is_none() && s.label.pending.is_none());
    })
    .unwrap();
}

#[test]
fn hover_clears_fast_and_hops_do_not_ring() {
    let mut out = HOVER_OUT.spring(1.0);
    out.set(0.0);
    (0..6).for_each(|_| { out.step(1.0 / 60.0); });
    assert!(out.value() < 0.1, "released within 100 ms: {}", out.value());
    let mut hop = HOP.spring(0.0);
    hop.v = BOUNCE_KICK;
    let (mut hi, mut lo) = (0.0f32, 0.0f32);
    for _ in 0..120 {
        hop.step(1.0 / 120.0);
        (hi, lo) = (hi.max(hop.value()), lo.min(hop.value()));
    }
    assert!(hi > 3.0 && -lo < hi * 0.12, "one hop: {hi} / {lo}");
}

#[test]
fn declined_uac_is_silent_but_failures_are_not() {
    assert!(uac_declined("wt.exe: access denied or elevation cancelled"));
    assert!(!uac_declined("wt.exe: file not found"));
}

#[test]
fn paced_frames_release_once_hover_label_and_magnification_settle() {
    with_dock(|s| {
        s.visible = true;
        s.motion.enabled = true;
        s.slots.set_animate(true);
        s.label.pill.set_animate(true);
        // Hover lift + magnification, a press, the label fade and pill glide all in flight.
        s.motion.to((TileKey::Apps, CH_HOVER), 1.0, preset::HOVER);
        s.motion.to((TileKey::Trash, CH_PRESS), 1.0, preset::PRESS);
        s.label.fade.set(1.0);
        s.label.pill.to(Rect::new(0.0, 0.0, 80.0, 28.0));
        s.label.pill.to(Rect::new(60.0, 0.0, 80.0, 28.0));
        // Another app takes over the turning ring.
        s.motion.to((TileKey::Trash, CH_RING), 1.0, preset::HOVER);
    });
    host().frames.set(true);
    FRAMES_ON.store(true, Ordering::Release);
    frame::request(Client::Dock, RateCap::Monitor);
    let mut n = 0;
    while FRAMES_ON.load(Ordering::Acquire) {
        on_frame(FrameInfo { dt: 1.0 / 60.0, hz: 60.0, frame: n });
        n += 1;
        assert!(n < 120, "settles within 2 s");
    }
    crate::control_center::pop::test_util::assert_zero_subscribers();
}

fn mon(l: i32, t: i32, r: i32, b: i32) -> Monitor {
    Monitor { rect: RECT { left: l, top: t, right: r, bottom: b }, work: RECT { left: l, top: t, right: r, bottom: b - 48 }, dpi: 96, ..Monitor::default() }
}

#[test]
fn edge_visit_can_transfer_an_idle_dock_but_preserves_active_input() {
    let dock = Rc::<DockHost>::default();
    EXTRA.with(|list| list.borrow_mut().push(dock.clone()));
    scoped(&dock, || {
        with_dock(|s| {
            s.visible = true;
            s.monitor = mon(-1920, 0, 0, 1080);
        });
        assert!(edge_occupied((-1, 1079)));
        assert!(!edge_occupied((0, 1079)));
        dock.keyboard.set(true);
        assert!(edge_occupied((900, 1079)));
        dock.keyboard.set(false);
        with_dock(|s| s.menu_open = true);
        assert!(edge_occupied((900, 1079)));
    });
    assert!(edge_occupied((900, 1079)), "a menu on an extra host protects it");
    EXTRA.with(|list| list.borrow_mut().clear());
}

#[test]
fn automatic_follow_can_move_a_locked_dock_but_pinned_hosts_stay_put() {
    let mut dock = aether_types::DockConfig { enabled: true, multi_monitor: true, auto_hide: false, ..Default::default() };
    assert!(follows_request(&dock));
    dock.displays.push("right".into());
    assert!(!follows_request(&dock));
    dock.displays.clear();
    dock.multi_monitor = false;
    assert!(!follows_request(&dock));
    dock.auto_hide = true;
    assert!(follows_request(&dock));
    (dock.auto_hide, dock.lock_position) = (false, true);
    assert!(follows_request(&dock), "a lock uses one host, shown where it is locked");
}

#[test]
fn independent_dock_windows_route_nested_callbacks() {
    let first = host();
    let other = Rc::<DockHost>::default();
    first.hwnd.set(HWND(101 as *mut _));
    other.hwnd.set(HWND(102 as *mut _));
    other.pop.set(HWND(103 as *mut _));
    EXTRA.with(|v| v.borrow_mut().push(other.clone()));
    with_dock(|s| s.trash_items = 1);
    for_window(other.pop.get(), || {
        with_dock(|s| {
            s.trash_items = 2;
            for_window(first.hwnd.get(), || assert_eq!(with_dock(|s| s.trash_items), Some(1)));
            assert_eq!(dock_hwnd(), other.hwnd.get());
        });
    });
    assert_eq!(dock_hwnd(), first.hwnd.get());
    assert_eq!(for_window(other.hwnd.get(), || with_dock(|s| s.trash_items)), Some(2));
    EXTRA.with(|v| v.borrow_mut().clear());
    first.hwnd.set(HWND::default());
}

#[test]
fn title_and_window_refreshes_use_their_own_timers() {
    let ids = [TIMER_REFRESH, TIMER_AUTOHIDE, TIMER_LABEL, TIMER_ICON, TIMER_DRAGWATCH, TIMER_PREVIEW, TIMER_FOLLOW, TIMER_TITLES, TIMER_SOUND, TIMER_NUMBERS];
    assert!((1..ids.len()).all(|i| !ids[i..].contains(&ids[i - 1])));
    assert!(TITLES_MS > REFRESH_MS, "an animated title never re-reads every window at its own pace");
}

/// Read the real topology and test native dispatch without showing windows,
/// reserving work areas or loading the interactive user's configuration.
#[test]
#[ignore = "requires an interactive extended Windows desktop"]
fn native_dual_display_routing() {
    let screens = appbar::enumerate_info();
    let ids = appbar::all_indices(&screens);
    assert!(ids.len() >= 2, "connect two extended displays");
    let ids: Vec<_> = ids.iter().take(2).map(|&i| screens[i].id().to_owned()).collect();
    let targets = selected_monitors(&screens, &ids, false);
    assert_eq!(targets.len(), 2);
    let mut cfg = aether_types::Config::default();
    cfg.animations_enabled = false;
    app::init_shared(aether_config::ConfigStore::in_memory(cfg), false);
    EXTRA.with(|v| v.borrow_mut().push(Rc::default()));
    let list = hosts();
    let mut handles = Vec::new();
    for (h, target) in list.iter().zip(&targets) {
        scoped(h, || {
            let hwnd = create().unwrap();
            handles.push(hwnd);
            with_dock(|s| s.monitor = target.clone());
            relayout();
            let g = with_dock(|s| s.geom.clone()).flatten().unwrap();
            let (x, y) = g.origin;
            let r = g.to_screen(g.origin, g.body);
            assert!(r.left >= target.rect.left && r.right <= target.rect.right);
            assert!(r.top >= target.rect.top && r.bottom <= target.rect.bottom);
            with_dock(|s| s.origin = (x, y));
            // SAFETY: position our own hidden tool window only.
            unsafe {
                SetWindowPos(hwnd, None, x, y, g.phys.0, g.phys.1, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
                assert!(!IsWindowVisible(hwnd).as_bool());
            }
        });
    }
    assert_ne!(handles[0], handles[1]);
    for (idx, &hwnd) in handles.iter().enumerate() {
        let r = scoped(&list[idx], || with_dock(|s| {
            let g = s.geom.as_ref().unwrap();
            g.to_screen(g.origin, g.body)
        }).unwrap());
        let point = |x: i32, y: i32| LPARAM(((y as u16 as usize) << 16 | x as u16 as usize) as isize);
        // SAFETY: synchronous hit testing of a window created by this test thread.
        let hit = unsafe { SendMessageW(hwnd, WM_NCHITTEST, None, Some(point((r.left+r.right)/2, (r.top+r.bottom)/2))) };
        assert_eq!(hit.0, HTCLIENT as isize);
    }
    teardown();
    for hwnd in handles {
        // SAFETY: test reads liveness only.
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
    }
}

#[test]
fn reserved_strip_is_added_back_to_the_work_area_on_every_edge() {
    let m = mon(0, 0, 1920, 1080);
    assert_eq!(effective_work(&m, None, DockPosition::Bottom), m.work);
    let mut left = m.clone();
    left.work.left = 84;
    let strip = RECT { left: 0, top: 0, right: 84, bottom: 1032 };
    assert_eq!(effective_work(&left, Some(strip), DockPosition::Left).left, 0);
    let mut right = m.clone();
    right.work.right = 1836;
    let strip = RECT { left: 1836, top: 0, right: 1920, bottom: 1032 };
    assert_eq!(effective_work(&right, Some(strip), DockPosition::Right).right, 1920);
    let strip = RECT { left: 0, top: 948, right: 1920, bottom: 1032 };
    let mut bottom = m.clone();
    bottom.work.bottom = 948;
    assert_eq!(effective_work(&bottom, Some(strip), DockPosition::Bottom).bottom, 1032);
    // Releasing the strip restores the work area at once.
    with_dock(|s| (s.monitor, s.reserved, s.pos) = (bottom, Some(strip), Some(DockPosition::Bottom)));
    unreserve();
    assert_eq!(with_dock(|s| (s.monitor.work.bottom, s.reserved)), Some((1032, None)));
}

#[test]
#[ignore = "draws this PC's own Dock (settings, open windows, icons) into AETHER_DISPLAY_PROOFS"]
fn native_own_dock_proof() {
    // SAFETY: test-thread COM for the window property stores.
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    let cfg = aether_config::load_readonly().config;
    app::init_shared(aether_config::ConfigStore::in_memory(cfg.clone()), false);
    let groups = configured_groups(&cfg.dock, mru_sorted(enumerate_windows()), &[]);
    // Open web apps show their site's icon once it stayed the same for two looks.
    let sites = open_sites(&groups);
    for _ in 0..if sites.is_empty() { 0 } else { 3 } {
        web::look(&sites);
        std::thread::sleep(Duration::from_millis(2100));
    }
    for g in groups.iter().filter(|g| g.site.is_some() && !g.windows.is_empty()) {
        println!("web app {} ({:?}): icon {}", g.display_name, g.site, g.site.as_deref().and_then(web::site_icon).is_some());
    }
    let gfx = aether_ui::gfx::Gfx::new().unwrap();
    let mut s = DockState { groups: Arc::new(groups), ..Default::default() };
    for (theme, pos, dpi) in [
        (cfg.theme, DockPosition::Left, 96),
        (cfg.theme, DockPosition::Left, 144),
        (cfg.theme, DockPosition::Left, 192),
        (cfg.theme, DockPosition::Bottom, 144),
        (aether_types::ThemeName::Snow, DockPosition::Bottom, 144),
        (aether_types::ThemeName::TokyoNight, DockPosition::Right, 144),
    ] {
        let tokens = DesignTokens::from_config(&aether_types::Config { theme, ..cfg.clone() });
        let work = RECT { left: 0, top: 40, right: 2560, bottom: 1000 };
        let (g, cmds) = draw_own(&mut s, &cfg.dock, &tokens, Screen { work, dpi, seam: false }, pos, Some(cfg.edge));
        crate::d2d::review_scene(&gfx, &tokens, &cmds, g.canvas, dpi, &format!("own-dock-{}-{}-{dpi}", tokens.theme.label().to_lowercase(), if g.flush { "strip" } else { "float" }));
    }
}

/// This PC's own Dock as a strip on the left of `work`: its picture, its width and its Screenshots tile.
pub(crate) fn own_strip(tokens: &DesignTokens, work: RECT, dpi: u32, bar: Option<aether_types::BarEdge>) -> (Vec<Cmd>, f32, Option<Rect>) {
    // SAFETY: test-thread COM for the window property stores.
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    let cfg = aether_config::load_readonly().config;
    app::init_shared(aether_config::ConfigStore::in_memory(cfg.clone()), false);
    let groups = configured_groups(&cfg.dock, mru_sorted(enumerate_windows()), &[]);
    let mut s = DockState { groups: Arc::new(groups), ..Default::default() };
    let (g, cmds) = draw_own(&mut s, &cfg.dock, tokens, Screen { work, dpi, seam: false }, DockPosition::Left, bar);
    (cmds, g.thick, g.tile(TileKey::Folder(Folder::Screenshots.id())).map(|(_, m)| g.icon_rect(m, 0.0)))
}

/// The Dock at rest, the second open app in front, a badge and a sound mark on the first two.
fn draw_own(s: &mut DockState, dock: &aether_types::DockConfig, tokens: &DesignTokens, screen: Screen, pos: DockPosition, bar: Option<aether_types::BarEdge>) -> (DockGeom, Vec<Cmd>) {
    let flush = layout::is_vertical(pos);
    let pal = tokens.palette;
    let tiles = build_tiles(&s.groups, dock, flush && bar.is_some());
    let g = layout::compute_with_labels(&tiles, screen, pos, dock.icon_size, 0, 0.0, flush);
    let g = DockGeom { bar: bar.filter(|_| flush), ..g };
    let px = ui_icons::px_bucket((g.icon * g.scale()).round() as u32);
    let groups = s.groups.clone();
    let until = Instant::now() + Duration::from_secs(8);
    for g in groups.iter() {
        app_art(s, g, px, &pal, Instant::now());
    }
    while s.icons.pending_count() > 0 && Instant::now() < until {
        s.icons.drain();
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut n = 0;
    let shown: Vec<Tile> = g.tiles.iter().map(|(t, _)| *t).collect();
    let views: Vec<TileView> = g.tiles.iter().map(|(t, m)| {
        let grp = t.group.map(|i| &groups[i]);
        let (art, plate) = match (grp, t.key) {
            (Some(x), _) => { let (a, p, _) = app_art(s, x, px, &pal, Instant::now()); (a, p) }
            (_, TileKey::Apps) => (TileArt::Glyph { glyph: GLYPH_APPS, ink: pal.text }, false),
            (_, TileKey::More) => (TileArt::Glyph { glyph: GLYPH_MORE, ink: pal.text }, false),
            (_, TileKey::Folder(id)) => (crate::folders::by_id(&aether_types::Config { dock: dock.clone(), ..Default::default() }, id).map_or(TileArt::Placeholder, |f| TileArt::Folder(f.mark())), false),
            _ => (TileArt::Glyph { glyph: GLYPH_TRASH, ink: pal.muted }, false),
        };
        let windows = grp.map_or(0, |x| x.windows.len() as u8);
        n += usize::from(windows > 0);
        let active = windows > 0 && n == 2;
        let ring = (windows > 0).then(|| {
            let look = Look { ink: ThemePalette::with_alpha(ring_ink(&pal), RING_OPEN), active: f32::from(u8::from(active)), colors: dock.ring_colors, offset: 0 };
            s.rings.view(render::traced(&art, plate), (g.icon * g.scale()).round() as u32, render::icon_radius(&g), g.scale(), look)
        });
        TileView {
            key: t.key, main: *m, rest: *m, lift: 0.0, scale: 1.0, magnify: 1.0, alpha: 1.0, art, plate,
            ring, running: windows > 0, inline_label: None, badge: if n == 1 && windows > 0 { 3 } else { 0 },
            sound: active.then_some(Sound::Playing), digit: if tokens.theme == aether_types::ThemeName::Snow { digit_of(&shown, t.key) } else { None },
        }
    }).collect();
    let shadow = BakedShadow::new((render::surface_radius(tokens, &g) * g.scale()) as i32, g.dpi, tokens.shadow_strength).cmds(g.body);
    let cmds = render::build(tokens, &g, &views, None, None, &shadow).cmds;
    (g, cmds)
}

/// What the turning ring costs while nothing else happens: recolour, redraw, commit.
#[test]
#[ignore = "timing (release)"]
fn turning_ring_cpu() {
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let cpu = || {
        let mut t = [windows::Win32::Foundation::FILETIME::default(); 4];
        let [a, b, k, u] = &mut t;
        // SAFETY: four out-pointers to locals.
        unsafe { GetThreadTimes(GetCurrentThread(), a, b, k, u).unwrap() };
        let v = |f: windows::Win32::Foundation::FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        Duration::from_nanos((v(t[2]) + v(t[3])) * 100)
    };
    let dock = aether_types::DockConfig::default();
    let tokens = DesignTokens::from_config(&aether_types::Config::default());
    let gfx = aether_ui::gfx::Gfx::new().unwrap();
    for dpi in [96, 144, 192] {
        let pins: Vec<String> = (0..12).map(|i| format!(r"C:\Apps\app{i}.exe")).collect();
        let live = (0..6).map(|i| item(10 + i, &format!("app{i}"), i == 1)).collect();
        let mut s = DockState { groups: Arc::new(merged_groups(&pins, Some(live), &[])), ..Default::default() };
        let work = RECT { left: 0, top: 40, right: 2560, bottom: 1400 };
        let screen = Screen { work, dpi, seam: false };
        let (g, cmds) = draw_own(&mut s, &dock, &tokens, screen, DockPosition::Left, Some(aether_types::BarEdge::Top));
        // SAFETY: a hidden window of this test.
        let hwnd = unsafe { CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("STATIC"), None, WS_POPUP, -30000, 0, 8, 8, None, None, None, None).unwrap() };
        let at = cmds.iter().position(|c| matches!(c, Cmd::BitmapLive { .. })).expect("the active ring");
        let Cmd::BitmapLive { rect, .. } = cmds[at] else { unreachable!() };
        let r = RectPx::from_dip(rect, dpi);
        let mut surface = LayeredSurface::default();
        let steps = 3000;
        let mut from = Duration::ZERO;
        let frame = |cmds| Frame { pos: Some((0, 0)), ..Frame::new(g.phys.0, g.phys.1, dpi, &tokens, cmds) };
        surface.present(&gfx, hwnd, &frame(&cmds)).unwrap();
        let Cmd::BitmapLive { slot, .. } = cmds[at] else { unreachable!() };
        let split = surface.split_live(&gfx, &frame(&cmds)).expect("the ring lies on whole pixels");
        let t = cpu();
        for i in 0..steps {
            let px = s.rings.turn(slot, i * 7 % ring::WHEEL).unwrap();
            assert!(surface.patch(hwnd, &split, &px, Some((0, 0)), 255));
        }
        let each = (cpu() - t).as_secs_f64() * 1000.0 / steps as f64;
        eprintln!("{dpi} dpi: {each:.3} ms per swap = {:.2} % of one logical CPU", each / ring::STEP.as_secs_f64() / 10.0);
        for i in 0..=steps {
            if i == 1 {
                from = cpu();
            }
            let look = Look { ink: 0xFFFF_FFD9, active: 1.0, colors: dock.ring_colors, offset: i * 7 % ring::WHEEL };
            let ring::RingView::Turning { gen: now, bitmap: px, .. } = s.rings.view(None, (g.icon * g.scale()).round() as u32, render::icon_radius(&g), g.scale(), look) else { panic!("still") };
            let mut frame = cmds.clone();
            if let Cmd::BitmapLive { gen, bitmap, .. } = &mut frame[at] {
                (*gen, *bitmap) = (now, px);
            }
            let dirty = (i > 0).then_some(r);
            surface.present(&gfx, hwnd, &Frame { pos: Some((0, 0)), dirty, ..Frame::new(g.phys.0, g.phys.1, dpi, &tokens, &frame) }).unwrap();
        }
        let each = (cpu() - from).as_secs_f64() * 1000.0 / steps as f64;
        eprintln!("{dpi} dpi: {each:.3} ms per drawn step = {:.2} % of one logical CPU", each / ring::STEP.as_secs_f64() / 10.0);
        // SAFETY: created above.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

#[test]
fn shell_surfaces_are_never_dock_apps() {
    for c in ["Progman", "WorkerW", "Shell_TrayWnd", "AetherShellDock", "Windows.UI.Core.CoreWindow"] {
        assert!(is_excluded_class(c), "{c}");
    }
    assert!(!is_excluded_class("Chrome_WidgetWin_1"));
    assert!(!is_excluded_class("ApplicationFrameWindow"));
}

fn item(hwnd: isize, exe: &str, active: bool) -> DockAppItem {
    DockAppItem { hwnd, pid: hwnd as u32, title: exe.into(), exe_path: format!(r"C:\Apps\{exe}.exe"), is_active: active, ..DockAppItem::default() }
}

#[test]
fn pinned_and_unpinned_running_apps_both_show() {
    let pins = vec![r"C:\Apps\editor.exe".to_string(), r"C:\Apps\mail.exe".to_string()];
    // A pins-only Dock (built before the first enumeration) gains the live windows on merge.
    let first = merged_groups(&pins, Some(Vec::new()), &[]);
    assert_eq!(first.len(), 2);
    assert!(first.iter().all(|g| !g.is_running()));
    let live = vec![item(10, "editor", false), item(20, "browser", true), item(30, "terminal", false)];
    let merged = merged_groups(&pins, Some(live), &first);
    assert_eq!(merged.len(), 4, "2 pins (one running) + 2 unpinned running apps: {merged:?}");
    assert!(merged.iter().filter(|g| g.is_running()).count() == 3);
    assert!(merged.iter().any(|g| g.spec.is_none() && g.windows.iter().any(|w| w.hwnd == 20)));
    assert!(merged.iter().any(|g| g.spec.is_some() && g.windows.iter().any(|w| w.hwnd == 10)));
    // No fresh enumeration: the known windows survive a re-merge.
    let again = merged_groups(&pins, None, &merged);
    assert_eq!(again, merged);
}

#[test]
fn rings_follow_the_app_in_front() {
    app::init_shared(aether_config::ConfigStore::in_memory(aether_types::Config::default()), false);
    let pins = vec![r"C:\Apps\editor.exe".to_string(), r"C:\Apps\closed.exe".to_string()];
    let mut groups = build_groups(&pins, vec![item(10, "editor", false), item(20, "browser", true)]);
    let mut s = DockState { groups: Arc::new(groups.clone()), ..Default::default() };
    s.motion.enabled = true;
    let turning = |s: &DockState| s.groups.iter().filter(|g| ring_state(s, g.key()).is_some_and(|r| r.1)).count();
    assert!(sync_rings(&mut s), "the ring of the app in front starts to turn");
    assert_eq!(turning(&s), 1);
    while s.motion.step(1.0 / 60.0) {}
    assert!(!sync_rings(&mut s), "steady state changes nothing");
    let closed = groups.iter().find(|g| !g.is_running()).unwrap().key();
    assert_eq!(ring_state(&s, closed), None, "a closed pin has no ring");
    // The other app comes to the front, then asks for attention from behind.
    for w in groups.iter_mut().flat_map(|g| &mut g.windows) {
        w.is_active = w.hwnd == 10;
    }
    let browser = groups.iter().find(|g| g.windows.iter().any(|w| w.hwnd == 20)).unwrap().key();
    s.groups = Arc::new(groups);
    assert!(sync_rings(&mut s));
    assert_eq!(turning(&s), 1);
    s.flash.push(browser);
    assert_eq!(ring_state(&s, browser), Some((app::tokens().palette.warn | 0xFF, false)));
    // Nobody sees a hidden Dock.
    assert!(!ring_turns(&s));
}

#[test]
fn hover_and_keyboard_rings() {
    app::init_shared(aether_config::ConfigStore::in_memory(aether_types::Config::default()), false);
    let pal = app::tokens().palette;
    assert_eq!(ring_look(None, 0.0, 0.0, false, &pal), None);
    let hover = ring_look(None, 0.0, 1.0, false, &pal).unwrap();
    assert_eq!(hover.0 & 0xFF, RING_HOVER as u32);
    let open = Some((ThemePalette::with_alpha(pal.text, RING_OPEN), false));
    assert_eq!(ring_look(open, 0.0, 1.0, false, &pal).unwrap().0 & 0xFF, 0xFF, "brighter under the pointer");
    assert_eq!(ring_look(open, 1.0, 0.0, true, &pal), Some((pal.accent | 0xFF, 0.0)));
}

#[test]
fn dock_channels_are_distinct() {
    let all = [CH_HOVER, CH_PRESS, CH_BOUNCE, CH_RING];
    for (i, a) in all.iter().enumerate() {
        assert!(all[i + 1..].iter().all(|b| b != a));
    }
    assert!(LABEL_DELAY_MS == 400 && LABEL_WARM.as_millis() == 500);

}

#[test]
fn maximized_framed_windows_are_not_fullscreen() {
    let popup = WS_POPUP.0 | WS_VISIBLE.0;
    assert!(fullscreen_frame(popup, false), "borderless fullscreen");
    assert!(fullscreen_frame(popup, true), "maximized borderless game");
    assert!(!fullscreen_frame(WS_OVERLAPPEDWINDOW.0, true), "maximized captioned app");
    assert!(!fullscreen_frame(WS_POPUP.0 | WS_THICKFRAME.0, true), "maximized frameless Electron/CEF app");
    assert!(fullscreen_frame(WS_POPUP.0 | WS_THICKFRAME.0, false), "covering, not maximized");
}

#[test]
fn concealed_or_offscreen_docks_never_occupy_the_edge() {
    let mut s = DockState::default();
    s.monitor.rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    assert!(!occupies(&s, false, (960, 1079)), "hidden");
    s.visible = true;
    assert!(occupies(&s, false, (960, 1079)));
    assert!(!occupies(&s, false, (2500, 1079)), "another screen's edge stays free");
    assert!(occupies(&s, true, (2500, 1079)), "a keyboard session keeps its window");
    s.fs_hidden = true;
    assert!(!occupies(&s, true, (960, 1079)), "fullscreen-concealed Dock must not swallow the reveal");
}
