//! Dock context menus, tile actions, folder/flash hooks, and external drops.

use super::*;

// ---- Menus -----------------------------------------------------------------------------------

pub(in crate::dock) fn with_menu<R>(f: impl FnOnce(&RefCell<ContextMenuHost>) -> R) -> R {
    f(&host().menu)
}

pub(in crate::dock) fn dismiss_menu() {
    with_menu(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            if m.is_open() {
                m.dismiss();
            }
        }
    });
}

/// Opens a Dock menu at the cursor (or at the keyboard selection).
pub(in crate::dock) fn open_menu(menu: DockMenu) {
    open_menu_at(menu, None);
}

pub(in crate::dock) fn open_menu_at(menu: DockMenu, anchor: Option<(i32, i32)>) {
    if menu.entries.is_empty() {
        return;
    }
    let hwnd = ensure_hwnd();
    let tokens = app::tokens();
    let mut pt = POINT::default();
    // SAFETY: local out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let (x, y) = anchor.unwrap_or((pt.x, pt.y));
    hide_label();
    if stacks::is_hover_opened() {
        stacks::close(true);
    }
    let state = with_dock(|s| {
        s.pressed = None;
        s.menu_open = true;
        s.policy.on(Signal::MenuOpened, Fg::OWN, Instant::now());
        let wk = s.monitor.work;
        let work = Rect::new(wk.left as f32, wk.top as f32, (wk.right - wk.left) as f32, (wk.bottom - wk.top) as f32);
        let st = MenuState::new(menu.entries.clone(), (x as f32, y as f32), work, s.monitor.dpi);
        s.menu = menu;
        st
    });
    let Some(state) = state else { return };
    app::stop_timer(hwnd, TIMER_AUTOHIDE);
    let shown = app::with_app(|a| {
        with_menu(|m| {
            m.try_borrow_mut().ok().and_then(|mut m| {
                m.set_notify(hwnd, WM_APP_DOCK_MENU);
                m.show(a.gfx.ui(), &tokens, state).ok()?;
                Some(m.hwnd().map_or(0, |h| h.0 as isize))
            })
        })
    })
    .flatten();
    match shown {
        Some(raw) => host().menu_hwnd.set(raw),
        None => menu_closed(),
    }
}

/// Pumps the Dock menu; a busy borrow re-posts so no input is lost.
pub fn pump_menu() {
    let tokens = app::tokens();
    let res = app::with_app(|a| with_menu(|m| m.try_borrow_mut().ok().map(|mut m| m.pump(a.gfx.ui(), &tokens))));
    let outcome = match res {
        Some(Some(o)) => o,
        _ => {
            let h = dock_hwnd();
            if !h.is_invalid() {
                app::post(h, WM_APP_DOCK_MENU);
            }
            return;
        }
    };
    let Some(outcome) = outcome else { return };
    let action = with_dock(|s| match outcome {
        MenuOutcome::Activated(id) => s.menu.action(id),
        MenuOutcome::Dismissed => None,
    })
    .flatten();
    menu_closed();
    if let Some(a) = action {
        run_action(a);
    }
}

pub(in crate::dock) fn menu_closed() {
    host().menu_hwnd.set(0);
    let inside = cursor_in_dock();
    let v = with_dock(|s| {
        s.menu_open = false;
        if s.holds > 0 {
            return Verdict::Stay;
        }
        s.policy.pointer_inside = inside;
        s.policy.on(Signal::MenuClosed, Fg::OWN, Instant::now())
    });
    if let Some(v) = v {
        apply_verdict(v);
    }
}

/// Other ways to open the game behind `g`: known by its windows, or by what its pin starts.
pub(in crate::dock) fn game_choices(g: &DockGroup, dock: &aether_types::DockConfig) -> Vec<(String, aether_types::LauncherAction)> {
    let spec = g.spec.as_deref().map(str::trim);
    let mut windows: Vec<&str> = g.windows.iter().map(|w| w.exe_path.as_str()).collect();
    windows.extend(spec.and_then(|s| dock.window_exes.get(s)).map(String::as_str));
    crate::worker::game_choices(app::shared(), spec, &windows)
}

/// Context menu for a tile (`None` = the Dock surface). `shift` adds Force quit (B9).
pub(in crate::dock) fn menu_for(key: Option<TileKey>, shift: bool) -> Option<DockMenu> {
    let cfg = app::config();
    let fm = cfg.preferred_file_manager.clone();
    let own = std::process::id();
    // Reads the pinned shortcut, so not while the Dock state is borrowed.
    let group = key.and_then(|k| with_dock(|s| s.group(k).cloned()).flatten());
    let game = group.map(|g| game_choices(&g, &cfg.dock)).unwrap_or_default();
    with_dock(|s| match key {
        Some(TileKey::App(_)) => s.group(key?).map(|g| menu::app_menu(g, own, shift, &fm, s.sound.get(&g.key()).copied(), game)),
        Some(TileKey::Folder(id)) => Some(menu::folder_menu(id, cfg.dock.folder_list().len() < aether_types::DockConfig::FOLDERS_MAX)),
        Some(TileKey::Trash) => Some(menu::trash_menu(s.trash_items)),
        Some(TileKey::More) => s.geom.as_ref().map(|g| menu::more_menu(&s.groups, &g.hidden)),
        Some(TileKey::Apps) | None => Some(menu::surface_menu(&cfg.dock)),
    })
    .flatten()
}

pub(in crate::dock) fn run_action(action: DockMenuAction) {
    match action {
        DockMenuAction::Activate(h) => activate_window(h),
        DockMenuAction::Launch(t) => {
            if !crate::launch_layouts::launch_pin(&t) { shell_open(t, None); }
        }
        DockMenuAction::Pin(spec) => {
            let group = with_dock(|s| s.groups.iter().find(|g| g.pin_spec().as_deref() == Some(&spec)).cloned()).flatten();
            let Some(spec) = group.map_or(Some(spec), |g| web::keep(&g, &web::shortcuts_dir())) else {
                app::set_bar_toast("Couldn't keep this app in the Dock".into(), false);
                return;
            };
            app::edit_config(|c| {
                if !c.dock.pin_apps.iter().any(|p| p.trim().eq_ignore_ascii_case(spec.trim())) {
                    c.dock.pin_apps.push(spec);
                }
            });
            refresh_config();
        }
        DockMenuAction::Unpin(spec) => {
            app::edit_config(|c| c.dock.pin_apps.retain(|p| !p.trim().eq_ignore_ascii_case(spec.trim())));
            refresh_config();
        }
        DockMenuAction::Reveal(p) => reveal(p),
        DockMenuAction::CloseWindows(list) => {
            for raw in list {
                // SAFETY: posting WM_CLOSE to a user window.
                unsafe {
                    let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        DockMenuAction::MinimizeWindows(list) => list.into_iter().for_each(minimize_window),
        DockMenuAction::RestoreWindows(list) => {
            // Bottom-up so the most recent window ends on top, then give it the focus.
            for &raw in list.iter().skip(1).rev() {
                // SAFETY: asynchronous show-state change of a user window.
                unsafe {
                    let _ = ShowWindowAsync(HWND(raw as *mut _), SW_RESTORE);
                }
            }
            if let Some(&first) = list.first() {
                activate_window(first);
            }
        }
        DockMenuAction::ForceQuitAsk(item, name) => open_menu(menu::force_quit_confirm(&item, &name)),
        DockMenuAction::ForceQuit(item) => {
            if menu::guarded_terminate(&item, item.pid) {
                request_windows();
            }
        }
        DockMenuAction::SetAutoHide(on) => {
            app::edit_config(|c| c.dock.auto_hide = on);
            app::sync_hot_corners();
            refresh_config();
        }
        DockMenuAction::SetShowLabels(on) => {
            app::edit_config(|c| c.dock.show_labels = on);
            refresh_config();
        }
        DockMenuAction::SetPureMacOs(on) => {
            app::edit_config(|c| c.dock.pure_macos = on);
            stacks::close(true);
            refresh_config();
        }
        DockMenuAction::SetMultiMonitor(on) => {
            app::edit_config(|c| c.dock.multi_monitor = on);
            refresh_config();
        }
        DockMenuAction::LockPosition(on) => {
            app::edit_config(|c| c.dock.set_locked(on));
            refresh_config();
            app::sync_hot_corners();
        }
        DockMenuAction::Position(p) => {
            app::edit_config(|c| c.dock.position = p);
            app::sync_hot_corners();
            refresh_config();
        }
        DockMenuAction::Displays => crate::settings_window::open_section("displays"),
        DockMenuAction::Settings => crate::settings_window::open_section(crate::settings_window::SettingsSection::Desktop),
        DockMenuAction::Group(i) => {
            if let Some(k) = with_dock(|s| s.groups.get(i).map(|g| g.key())).flatten() {
                click_tile(k);
            }
        }
        DockMenuAction::OpenFolder(id) => {
            if let Some(f) = crate::folders::by_id(&app::config(), id) {
                crate::folders::open(&f);
            }
        }
        DockMenuAction::AddFolder => crate::folders::choose(),
        DockMenuAction::RemoveFolder(id) => {
            if let Some(f) = crate::folders::by_id(&app::config(), id) {
                crate::folders::remove(&f);
            }
        }
        DockMenuAction::OpenTrash => app::open_recycle_bin(),
        DockMenuAction::EmptyTrashAsk(n) => open_menu(menu::empty_trash_confirm(n)),
        DockMenuAction::EmptyTrash => {
            app::shared().run(|| aether_system::recycle::empty_recycle_bin().map(|_| "Recycle Bin emptied".into()));
        }
        DockMenuAction::HideTrash => {
            app::edit_config(|c| c.dock.trash = false);
            refresh_config();
        }
        DockMenuAction::TaskManager => shell_open("taskmgr.exe".into(), None),
        DockMenuAction::ToggleMute(key) => toggle_app_mute(key),
        DockMenuAction::RunAsAdmin(t) => run_as_admin(t),
        DockMenuAction::TerminalAdmin(t) => open_terminal_admin(t),
        DockMenuAction::StartScreen(spec) => {
            hold(true);
            crate::launch_layouts::pin_menu(&spec);
            hold(false);
        }
        DockMenuAction::Layouts => {
            // Modal on this thread: keep the Dock in place while it is open.
            hold(true);
            crate::launch_layouts::menu();
            hold(false);
        }
        DockMenuAction::Game(cmd) => app::shared().run_shell(move || {
            crate::worker::run_game_command(app::shared(), &cmd).unwrap_or_else(|| Ok(String::new()))
        }),
        DockMenuAction::Cancel => {}
    }
}

// ---- Actions ---------------------------------------------------------------------------------

pub(crate) fn activate_window(raw: isize) {
    match super::super::activation::activate(HWND(raw as *mut _)) {
        Ok(()) => MRU.with(|m| m.borrow_mut().touch(raw)),
        Err(message) => {
            notify_windows_changed();
            app::set_bar_toast(message.into(), false);
        }
    }
}

pub(in crate::dock) fn minimize_window(raw: isize) {
    // SAFETY: asynchronous show-state change of a user window.
    unsafe {
        let _ = ShowWindowAsync(HWND(raw as *mut _), SW_MINIMIZE);
    }
}

pub(in crate::dock) fn close_window(raw: isize) {
    // SAFETY: posting WM_CLOSE to a user window.
    unsafe {
        let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// `ShellExecuteW` on the shell thread (exe, shortcut, folder, `shell:` target or document).
pub(in crate::dock) fn shell_open(target: String, args: Option<String>) {
    if let Some((exe, args)) = aether_system::web_app::split_command(&target).filter(|_| args.is_none()) {
        return shell_open(exe, Some(args));
    }
    if args.is_none() && crate::settings_window::open_page(&target) { return; }
    app::shared().run_shell(move || {
        if args.is_none() {
            if let Some(plan) = crate::worker::approved_game_plan(app::shared(), &target) {
                return aether_games::execute(&plan);
            }
        }
        let file = HSTRING::from(target.as_str());
        let params = args.as_deref().map(HSTRING::from);
        let verb = if aether_types::opens_without_verb(&target) { PCWSTR::null() } else { w!("open") };
        // SAFETY: valid NUL-terminated strings for the duration of the call.
        let h = unsafe {
            ShellExecuteW(None, verb, &file, params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())), PCWSTR::null(), SW_SHOWNORMAL)
        };
        if h.0 as isize > 32 {
            Ok(String::new())
        } else {
            Err(format!("Couldn't open {target}"))
        }
    });
}

/// Starts a terminal through the `runas` verb. Declining the UAC prompt is a choice, not an error.
pub(in crate::dock) fn open_terminal_admin(terminal: String) {
    app::shared().run_shell(move || {
        aether_files::open_terminal(&terminal, None, true).map(|()| String::new()).or_else(|e| if uac_declined(&e) { Ok(String::new()) } else { Err(e) })
    });
}

/// Starts a program or shortcut elevated. Declining the UAC prompt is a choice, not an error.
pub(in crate::dock) fn run_as_admin(target: String) {
    app::shared().run_shell(move || {
        let file = HSTRING::from(target.as_str());
        // SAFETY: valid NUL-terminated strings for the duration of the call.
        let (h, err) = unsafe {
            let h = ShellExecuteW(None, w!("runas"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
            (h, windows::Win32::Foundation::GetLastError())
        };
        if h.0 as isize > 32 || err == windows::Win32::Foundation::ERROR_CANCELLED {
            Ok(String::new())
        } else {
            Err(format!("Couldn't open {} as administrator", dock_icons::clean_stem_name(&target)))
        }
    });
}

/// Mutes or unmutes every sound session of an app, so they end up in one state.
pub(in crate::dock) fn toggle_app_mute(key: TileKey) {
    let Some((ids, mute)) = with_dock(|s| {
        let all = activity::sounds();
        let mine = activity::sessions_of(s.group(key)?, &s.groups, &all);
        let mute = mine.iter().any(|x| !x.muted);
        Some((mine.iter().filter(|x| x.muted != mute).map(|x| x.id.clone()).collect::<Vec<_>>(), mute))
    })
    .flatten() else {
        return;
    };
    app::shared().audio_lane.quiet(move |m, _| ids.iter().try_for_each(|id| m.toggle_session_mute(id).map(drop)));
    with_dock(|s| s.sound.insert(key, if mute { Sound::Muted } else { Sound::Playing }));
    repaint();
    poll_sound();
}

/// Ctrl+wheel on a tile: that app's volume, named in the label.
pub(in crate::dock) fn app_volume(key: TileKey, delta: i16) {
    let step = with_dock(|s| activity::notches(&mut s.wheel, delta)).unwrap_or(0) * 4;
    if step == 0 {
        return;
    }
    let Some((name, ids, pct)) = with_dock(|s| {
        let g = s.group(key)?;
        let all = activity::sounds();
        let mine = activity::sessions_of(g, &s.groups, &all);
        let pct = i32::from(mine.iter().map(|x| x.volume_pct).max()?);
        Some((g.display_name.clone(), mine.iter().map(|x| x.id.clone()).collect::<Vec<_>>(), (pct + step).clamp(0, 100) as u8))
    })
    .flatten() else {
        show_text(key, "No sound playing".into(), false);
        return;
    };
    activity::set_volume(&ids, pct);
    for id in ids {
        app::shared().set_volume(crate::worker::VolTarget::Session(id), pct);
    }
    show_text(key, format!("{name} \u{B7} {pct}%"), false);
}

pub(in crate::dock) fn uac_declined(err: &str) -> bool {
    err.ends_with("elevation cancelled")
}

pub(in crate::dock) fn reveal(path: String) {
    app::open_folder(std::path::Path::new(&path));
}

/// Launches an app once per in-flight launch (B3) with a single bounce.
pub(in crate::dock) fn launch(key: TileKey, target: String, ident: String) {
    let ok = with_dock(|s| {
        let ok = s.launching.begin(&ident, Instant::now());
        if ok {
            s.motion.kick((key, CH_BOUNCE), BOUNCE_KICK, HOP);
        }
        ok
    })
    .unwrap_or(false);
    if ok {
        // A command line is not an app the launcher could list or place.
        let command = aether_system::web_app::split_command(&target).is_some();
        if !command {
            app::shared().record_app_use(target.clone(), 2);
        }
        if command || !crate::launch_layouts::launch_pin(&target) {
            shell_open(target, None);
        }
        request_frames();
        repaint();
    }
}

/// Middle click / Shift+Enter: a new window (never a kill).
pub(in crate::dock) fn new_window(key: TileKey) {
    let Some(g) = with_dock(|s| s.group(key).cloned()).flatten() else { return };
    if let Some(t) = g.launch_target() {
        launch(key, t, g.identity());
    }
}

/// Primary click with modifiers, as on the Windows taskbar: Shift opens a new window, Ctrl+Shift
/// starts the app elevated and Ctrl steps through its windows.
pub(in crate::dock) fn click_with(key: TileKey, shift: bool, ctrl: bool) {
    let g = with_dock(|s| s.group(key).cloned()).flatten();
    match (g, shift, ctrl) {
        (Some(g), true, true) => match (g.terminal_target(), g.admin_target()) {
            (Some(t), _) => open_terminal_admin(t),
            (None, Some(t)) => run_as_admin(t),
            (None, None) => new_window(key),
        },
        (Some(_), true, false) => new_window(key),
        (Some(g), false, true) if g.windows.len() > 1 => cycle(key, true),
        _ => click_tile(key),
    }
}

/// Primary click on a tile.
pub(in crate::dock) fn click_tile(key: TileKey) {
    match key {
        TileKey::Apps => {
            stacks::close(true);
            crate::launcher_window::toggle_mode(LauncherMode::Apps);
        }
        TileKey::Trash => app::open_recycle_bin(),
        TileKey::More => {
            if let Some(m) = menu_for(Some(TileKey::More), false) {
                open_menu(m);
            }
        }
        TileKey::Folder(id) => {
            stacks::close(true);
            if let Some(spot) = spot(key) {
                crate::recent::toggle_dock(id, spot);
            }
        }
        TileKey::App(_) => click_app(key),
    }
}

/// B2: 0 windows → launch; 1 → activate, or minimize when it is already in front; several →
/// the window picker when the app is in front, else its most recent window.
pub(in crate::dock) fn click_app(key: TileKey) {
    let Some(g) = with_dock(|s| s.group(key).cloned()).flatten() else { return };
    with_dock(|s| s.cycle.reset());
    match g.windows.len() {
        0 => {
            if let Some(t) = g.launch_target() {
                launch(key, t, g.identity());
            }
        }
        1 => {
            let w = &g.windows[0];
            if w.is_active && !w.is_minimized && super::super::activation::can_minimize(HWND(w.hwnd as *mut _)) {
                minimize_window(w.hwnd);
            } else {
                activate_window(w.hwnd);
            }
        }
        _ => {
            if g.is_active() {
                stacks::toggle(key);
            } else {
                stacks::close(true);
                activate_window(g.windows[0].hwnd);
            }
        }
    }
}

/// Win+1..9 (`index` `0..=8` = the digit minus one): the n-th visible app, pins first. Not running → launch; in front → minimize (one window) or the next window (several);
/// otherwise its most recent window. Works while the Dock is hidden or off (pins + live windows).
pub fn activate_index(index: u8) {
    let cfg = app::config();
    // Without the Dock its window hooks are off, so groups and the cache go stale: enumerate.
    let live = cfg.dock.enabled && DOCK_HWND.load(Ordering::Acquire) != 0;
    let key = with_dock(|s| {
        if s.groups.is_empty() || !live {
            let cached = if live { window_cache().lock().clone() } else { None };
            let running = cached.unwrap_or_else(enumerate_windows);
            let mut groups = configured_groups(&cfg.dock, mru_sorted(running), &[]);
            apply_names(&mut groups);
            s.groups = Arc::new(groups);
        }
        match s.geom.as_ref().filter(|_| live) {
            Some(g) => {
                let tiles: Vec<Tile> = g.tiles.iter().map(|(t, _)| *t).collect();
                nth_app(&tiles, usize::from(index))
            }
            None => nth_app(&build_tiles(&s.groups, &cfg.dock, false), usize::from(index)),
        }
    })
    .flatten();
    let Some(key) = key else { return };
    let Some(g) = with_dock(|s| s.group(key).cloned()).flatten() else { return };
    match (g.windows.len(), g.is_active()) {
        (0, _) => {
            with_dock(|s| s.cycle.reset());
            if let Some(t) = g.launch_target() {
                launch(key, t, g.identity());
            }
        }
        (1, true) if !g.windows[0].is_minimized => {
            with_dock(|s| s.cycle.reset());
            minimize_window(g.windows[0].hwnd);
        }
        (n, true) if n > 1 => cycle(key, true),
        _ => {
            with_dock(|s| s.cycle.reset());
            activate_window(g.windows[0].hwnd);
        }
    }
}

/// Wheel / repeated cycling through an app's windows on the frozen 2 s ring (B2).
pub(in crate::dock) fn cycle(key: TileKey, forward: bool) {
    let next = with_dock(|s| {
        let mru: Vec<isize> = s.group(key)?.windows.iter().map(|w| w.hwnd).collect();
        if mru.len() < 2 {
            return None;
        }
        s.cycle.step(key, &mru, forward, Instant::now())
    })
    .flatten();
    if let Some(h) = next {
        activate_window(h);
    }
}

// ---- Folder / flash hooks --------------------------------------------------------------------

/// The Dock a panel hangs from: where it opens, and what keeps that Dock in view meanwhile.
pub struct PanelSpot {
    pub anchor: aether_ui::Anchor,
    dock: Rc<DockHost>,
}

impl PanelSpot {
    pub fn hold(&self, on: bool) {
        scoped(&self.dock, || hold(on));
    }
}

/// Where the panel of folder tile `key` leaves this Dock: out of the strip beside the tile, or
/// above a bottom Dock.
pub(in crate::dock) fn spot(key: TileKey) -> Option<PanelSpot> {
    let anchor = with_dock(|s| {
        let g = s.geom.as_ref().filter(|_| s.visible)?;
        let (_, m) = g.tile(key)?;
        let (tile, body) = (g.to_screen(s.origin, g.icon_rect(m, 0.0)), g.to_screen(s.origin, g.body));
        let beside = g.bar.map(|b| if b == aether_types::BarEdge::Top { Side::Top } else { Side::Bottom });
        Some(match g.pos {
            DockPosition::Bottom => aether_ui::Anchor::Above(RECT { top: body.top, ..tile }),
            DockPosition::Left => aether_ui::Anchor::Frame(Joint { from: RECT { left: body.right, right: body.right, ..tile }, side: Side::Left, beside }),
            DockPosition::Right => aether_ui::Anchor::Frame(Joint { from: RECT { left: body.left, right: body.left, ..tile }, side: Side::Right, beside }),
        })
    })
    .flatten()?;
    Some(PanelSpot { anchor, dock: host() })
}

/// The tile of folder `id` in a Dock that shows, for a panel opened by hotkey or command.
pub fn folder_spot(id: u64) -> Option<PanelSpot> {
    hosts().iter().find_map(|h| scoped(h, || spot(TileKey::Folder(id))))
}

/// Folder `id` is on show: nothing in it is new any more.
pub fn folder_seen(id: u64) {
    each(|| {
        if with_dock(|s| s.unseen.remove(&TileKey::Folder(id)).is_some()) == Some(true) {
            repaint();
        }
    });
}

/// A new file in folder `id`: unseen badge, one bounce, and the tile's screen rect as the capture
/// card's anchor while a Dock is up.
pub fn on_capture(id: u64) -> Option<RECT> {
    let key = TileKey::Folder(id);
    let unseen = crate::recent::shown() != Some(id);
    let mut anchor = None;
    for h in hosts() {
        let rect = scoped(&h, || {
            with_dock(|s| {
                if unseen {
                    *s.unseen.entry(key).or_default() += 1;
                }
            });
            if !is_visible() {
                return None;
            }
            let rect = with_dock(|s| {
                let g = s.geom.as_ref()?;
                let (_, m) = g.tile(key)?;
                s.motion.kick((key, CH_BOUNCE), BOUNCE_KICK, HOP);
                Some(g.to_screen(s.origin, g.icon_rect(m, 0.0)))
            })
            .flatten();
            request_frames();
            paint();
            rect
        });
        anchor = anchor.or(rect);
    }
    anchor
}

/// `WM_APP_SHELL_FLASH`: the app owning `target` asks for attention.
pub fn on_shell_flash(target: isize) {
    each(|| flash_local(target));
}

pub(in crate::dock) fn flash_local(target: isize) {
    let changed = with_dock(|s| {
        let key = s.groups.iter().find(|g| g.windows.iter().any(|w| w.hwnd == target) && !g.is_active()).map(|g| g.key())?;
        if !s.flash.contains(&key) {
            s.flash.push(key);
        }
        s.motion.kick((key, CH_BOUNCE), BOUNCE_KICK * 0.6, HOP);
        Some(())
    })
    .flatten();
    if changed.is_some() && is_visible() {
        request_frames();
        paint();
    }
}

pub(in crate::dock) fn request_recycle_state() {
    let hwnd = DOCK_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    app::shared().run_quiet(move || {
        let st = aether_system::recycle::state();
        // SAFETY: posting to the Dock window (a stale handle just fails).
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_DOCK_RECYCLE, WPARAM(st.items as usize), LPARAM(0));
        }
        Ok(())
    });
}

/// `WM_APP_RECYCLE_CHANGED` (`SHCNRF_NewDelivery`: the lock must be taken and released).
pub(in crate::dock) fn on_recycle_changed(wp: WPARAM, lp: LPARAM) {
    // SAFETY: NewDelivery hands a shared-memory lock owned by the shell; released right away.
    unsafe {
        let lock = SHChangeNotification_Lock(HANDLE(wp.0 as *mut _), lp.0 as u32, None, None);
        if !lock.is_invalid() {
            let _ = SHChangeNotification_Unlock(lock);
        }
    }
    request_recycle_state();
}

// ---- External drops --------------------------------------------------------------------------

/// `WM_APP_DOCK_DROP`: pin / open-with / recycle.
pub(in crate::dock) fn handle_drop(payload: crate::ole_drop::DropPayload) {
    let (x, y) = payload.pt;
    if let Some(h) = hosts().into_iter().find(|h| h.state.try_borrow().is_ok_and(|s| {
        let r = s.monitor.rect;
        s.visible && x >= r.left && x < r.right && y >= r.top && y < r.bottom
    })) {
        scoped(&h, || drop_local(payload));
    }
}

pub(in crate::dock) fn drop_local(payload: crate::ole_drop::DropPayload) {
    let target = with_dock(|s| payload.slot.and_then(|i| s.drop_targets.get(i).copied())).flatten();
    let open_with = match target {
        Some(ZoneTarget::Tile(k)) => with_dock(|s| s.group(k).and_then(|g| g.open_with_exe())).flatten(),
        _ => None,
    };
    with_dock(|s| {
        s.drop_hover = None;
        s.spring = SpringLoad::default();
    });
    match dock_drop::decide(&payload.paths, target, open_with) {
        DropAction::Pin { paths, index } => {
            app::edit_config(|c| {
                let mut at = index;
                for p in paths {
                    c.dock.pin_apps = super::super::state::pins_with(&c.dock.pin_apps, &p, at);
                    at = at.saturating_add(1);
                }
            });
            refresh_config();
        }
        DropAction::AddFolders(paths) => crate::folders::add(&paths),
        DropAction::OpenWith { exe, paths } => shell_open(exe, Some(dock_drop::quoted_args(&paths))),
        DropAction::Recycle(paths) => {
            app::shared().run(move || aether_system::recycle::recycle_paths(&paths).map(|_| "Moved to the Recycle Bin".into()));
        }
        DropAction::None => {}
    }
    repaint();
}

/// A foreign capture started (possibly a file drag): watch the OLE session while it lasts.
pub(in crate::dock) fn on_capture_start() {
    if is_visible() {
        // SAFETY: one-shot polling of the in-process OLE drop session; stops itself.
        unsafe {
            SetTimer(Some(dock_hwnd()), TIMER_DRAGWATCH, DRAGWATCH_MS, None);
        }
    }
}

pub(in crate::dock) fn on_dragwatch() {
    let hwnd = dock_hwnd();
    let session = crate::ole_drop::session();
    // SAFETY: stateless key-state query.
    let button = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) } as u16 & 0x8000 != 0;
    let now = Instant::now();
    let res = with_dock(|s| {
        let hovered = session.slot.and_then(|i| s.drop_targets.get(i).copied()).and_then(|t| match t {
            ZoneTarget::Tile(k) => Some(k),
            ZoneTarget::Gap(_) => None,
        });
        let hovered = hovered.filter(|_| session.accept);
        let changed = s.drop_hover != hovered;
        s.drop_hover = hovered;
        let fire = s.spring.hover(hovered.filter(|k| k.is_app()), now);
        let win = fire.and_then(|k| s.group(k)).and_then(|g| g.windows.first()).map(|w| w.hwnd);
        (changed, win)
    });
    let Some((changed, win)) = res else { return };
    if let Some(h) = win {
        activate_window(h);
    }
    if changed {
        paint();
    }
    if !button && !session.accept {
        app::stop_timer(hwnd, TIMER_DRAGWATCH);
        with_dock(|s| s.spring = SpringLoad::default());
    }
}

