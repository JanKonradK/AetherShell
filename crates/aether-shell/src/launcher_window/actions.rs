//! Launcher search orchestration, menu runtime, window drag, and action dispatch.

use super::*;

pub fn run_search() {
    // The window picker filters its snapshot locally: no engine round trip, no stale results.
    let picked = with_app(|a| {
        let l = &mut a.launcher;
        if l.mode != LauncherMode::Windows {
            return false;
        }
        l.blank = false;
        l.generation = u64::MAX;
        let items = window_items(&l.picker, l.input.text());
        l.apply_results(items, None, false);
        true
    });
    if picked == Some(true) {
        return;
    }
    let query = with_app(|a| {
        let l = &mut a.launcher;
        l.blank = is_idle(l.input.text(), l.clip_mode);
        l.fresh = false;
        let raw = l.input.text().to_string();
        if l.clip_mode && !raw.trim_start().starts_with(">clip") {
            format!("{CLIP_PREFIX}{raw}")
        } else {
            raw
        }
    })
    .unwrap_or_default();
    let gen = app::shared().search(query);
    with_app(|a| {
        a.launcher.generation = gen;
        a.launcher.selected = 0;
    });
}

/// Re-runs the search after the query changed.
pub(super) fn after_edit() {
    with_app(|a| {
        a.launcher.reset_deck();
        a.launcher.reset_selection();
    });
    run_search();
    paint();
}

/// Replaces the query (mode discovery commands, Swap); `CLIP_PREFIX` enters Clipboard mode.
pub(super) fn set_query(query: &str) {
    with_app(|a| {
        let l = &mut a.launcher;
        l.clip_mode = query == CLIP_PREFIX;
        l.input.set(if l.clip_mode { "" } else { query });
        l.scroll_x = 0.0;
        l.note_edit();
    });
    after_edit();
}

pub fn search_ready() {
    let Some(res) = app::shared().search_results.lock().take() else { return };
    let updated = with_app(|a| {
        let l = &mut a.launcher;
        if l.generation != res.generation {
            return false;
        }
        if let Some(items) = res.items {
            if l.blank {
                l.home = items.clone();
                l.inputs_gen += 1;
            }
            l.apply_results(items, res.answer, res.patch);
        }
        l.visible
    });
    if updated == Some(true) {
        paint();
    }
}

/// Opens `model` at a physical screen point.
pub(super) fn open_menu(model: MenuModel, anchor: (f32, f32), keyboard: bool) {
    if model.cmds.is_empty() {
        return;
    }
    let hwnd = app::windows().launcher;
    let tokens = app::tokens();
    with_app(|a| {
        let l = &mut a.launcher;
        let work = l.monitor.work;
        let area = UiRect::new(
            work.left as f32,
            work.top as f32,
            (work.right - work.left) as f32,
            (work.bottom - work.top) as f32,
        );
        let mut state = MenuState::new(model.entries, anchor, area, l.monitor.dpi.max(96));
        if keyboard {
            state.move_next();
        }
        l.menu_cmds = model.cmds;
        l.menu.set_notify(hwnd, WM_APP_LAUNCHER_MENU);
        l.policy.0.on(Signal::MenuOpened, Fg::SELF, Instant::now());
        let _ = l.menu.show(a.gfx.ui(), &tokens, state);
        if !l.menu.is_open() {
            l.policy.0.on(Signal::MenuClosed, Fg::SELF, Instant::now());
        }
    });
}

/// Opens `model` at the pointer.
pub(super) fn open_menu_at_cursor(model: MenuModel) {
    let pt = cursor_pos();
    open_menu(model, (pt.x as f32, pt.y as f32), false);
}

/// Menu and anchor rect (window DIPs) of the highlighted entry, answer or row.
pub(super) fn current_menu(cfg: &Config) -> Option<(MenuModel, Rect)> {
    with_app(|a| {
        if let Some(menu) = widgets::selected_menu(&mut a.launcher, cfg) {
            return Some(menu);
        }
        let l = &a.launcher;
        let item = l.current(cfg)?;
        let rect = match l.view() {
            View::Deck => {
                let (entries, row) = l.deck(cfg);
                deck_rect(&entries, l.idle_selected, row.as_ref())
            }
            View::Pinned => apps::grid_rect(l.grid_sel, apps::pins(cfg, l.catalog.as_ref()).len()),
            View::AllApps => {
                let list = all_apps::list_rect();
                let cell = l.az_layout.cell_rect(l.az_sel).unwrap_or(Rect::new(list.x, 0.0, list.w, all_apps::CELL_H));
                let y = (list.y + cell.y - l.scroll.offset()).clamp(list.y, list.bottom() - cell.h);
                Rect::new(cell.x, y, cell.w, cell.h)
            }
            View::Results => {
                if let Some(answer) = l.answer.as_ref().filter(|_| l.selected == 0) {
                    return Some((answer_menu(&item, answer), answer_rect(answer.kind)));
                }
                let list = results_rect(l.answer.as_ref(), false);
                let top = spotlight::layout(&l.items, base_of(l.answer.as_ref())).row_top(l.selected).unwrap_or(0.0);
                let y = (list.y + top - l.scroll.offset()).clamp(list.y, list.bottom() - ROW_H);
                Rect::new(list.x, y, list.w, ROW_H)
            }
        };
        Some((row_menu(&item, cfg, &game_rows(&item)), rect))
    })
    .flatten()
}

/// Ctrl+K / Menu / Shift+F10: the menu hangs below the highlighted item (or the search bar).
pub(super) fn open_actions() {
    let cfg = app::config();
    let Some((rest, scale, moved, undo)) = with_app(|a| {
        let l = &a.launcher;
        (l.rest, l.monitor.scale(), l.saved_pos.is_some(), l.pending_undo(&cfg).is_some())
    }) else {
        return;
    };
    let (model, r) = current_menu(&cfg)
        .unwrap_or_else(|| (MenuModel::default(), Rect::new(ROW_INSET, 0.0, WIDTH - 2.0 * ROW_INSET, SEARCH_H)));
    let x = rest.0 as f32 + (r.x + ROW_TEXT_X.min(r.w * 0.5)) * scale;
    let y = rest.1 as f32 + r.bottom() * scale;
    open_menu(model.with_widget_undo(undo).with_reset_position(moved), (x, y), true);
}

/// Forgets the remembered position and returns to the default spot on the current monitor.
pub(super) fn reset_position() {
    let mut state = WindowState::load();
    if state.launcher.take().is_some() {
        let _ = state.save();
    }
    let hwnd = app::windows().launcher;
    let tokens = app::tokens();
    with_app(|a| {
        let l = &mut a.launcher;
        l.saved_pos = None;
        let dpi = l.monitor.dpi.max(96);
        let size = (appbar::scale_px(WIDTH, dpi), appbar::scale_px(HEIGHT, dpi));
        l.rest = rest_for(&l.monitor, size, None);
        place_cached(l, hwnd, &tokens);
    });
}

/// Moves the last frame to `rest` (plus the reveal offset) without redrawing; the baked shadow
/// moves atomically inside the single layered HWND.
pub(super) fn place_cached(l: &mut Launcher, hwnd: HWND, _tokens: &DesignTokens) {
    let dpi = l.monitor.dpi.max(96);
    let mp = shadow_margin_px(dpi);
    let (left, top) = (l.rest.0 - mp, l.rest.1 + appbar::scale_px(l.reveal.offset(RISE_DIP), dpi) - mp);
    let alpha = l.reveal.alpha();
    let _ = l.layered.transform(hwnd, Some((left, top)), alpha);
}

/// Physical window rect at rest (the same for both modes).
pub(super) fn rest_rect(l: &Launcher) -> RECT {
    let dpi = l.monitor.dpi.max(96);
    let (w, h) = (appbar::scale_px(WIDTH, dpi), appbar::scale_px(HEIGHT, dpi));
    RECT { left: l.rest.0, top: l.rest.1, right: l.rest.0 + w, bottom: l.rest.1 + h }
}

pub(super) fn cursor_pos() -> POINT {
    let mut pt = POINT::default();
    // SAFETY: local POINT out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

/// Feeds `cursor` to an armed window move. Once past the threshold the press is a move: its
/// deferred click and tile press are dropped and `rest` follows the window.
pub(super) fn move_step(l: &mut Launcher, cursor: POINT, clamp: impl FnOnce(RECT) -> RECT) -> Option<MoveStep> {
    let step = l.move_drag.as_mut()?.update_with(cursor, clamp);
    if let MoveStep::Moved(r) = step {
        l.pending_click = None;
        l.tile_fx.press.release_all();
        l.rest = (r.left, r.top);
    }
    Some(step)
}

/// Follows the pointer while a window move is armed; `true` when the gesture is a move.
pub(super) fn drag_window(hwnd: HWND) -> bool {
    let tokens = app::tokens();
    let cursor = cursor_pos();
    let moved = with_app(|a| {
        let l = &mut a.launcher;
        match move_step(l, cursor, window_move::clamp)? {
            MoveStep::Pending => Some(false),
            MoveStep::Moved(_) => {
                if l.tile_fx.is_moving() {
                    kick(l, hwnd);
                }
                place_cached(l, hwnd, &tokens);
                Some(true)
            }
        }
    })
    .flatten();
    if moved == Some(true) {
        // SAFETY: stock cursor; shown only while actually moving.
        unsafe {
            if let Ok(c) = LoadCursorW(None, IDC_SIZEALL) {
                SetCursor(Some(c));
            }
        }
    }
    moved.is_some()
}

/// Ends a window move; a real move is remembered and the window adopts its new monitor's DPI.
pub(super) fn end_drag() -> bool {
    let Some((moved, rect)) = with_app(|a| {
        let l = &mut a.launcher;
        let drag = l.move_drag.take()?;
        Some((drag.is_moving(), rest_rect(l)))
    })
    .flatten() else {
        return false;
    };
    if !moved {
        return false;
    }
    let monitors = appbar::enumerate();
    let pos = SavedPos::capture(rect, &monitors);
    let mut state = WindowState::load();
    state.launcher = pos.clone();
    let _ = state.save();
    let (cx, cy) = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
    let host = monitors.into_iter().find(|m| {
        let r = m.rect;
        cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom
    });
    let redraw = with_app(|a| {
        let l = &mut a.launcher;
        l.saved_pos = pos;
        match host {
            Some(m) if m.dpi != l.monitor.dpi => {
                l.monitor = m;
                true
            }
            Some(m) => {
                l.monitor = m;
                false
            }
            None => false,
        }
    });
    if redraw == Some(true) {
        paint();
    }
    true
}

/// Pumps the launcher's context menu and runs the chosen command with nothing borrowed.
pub fn pump_menu() {
    let hwnd = app::windows().launcher;
    let tokens = app::tokens();
    let pumped = with_app(|a| {
        let l = &mut a.launcher;
        let cmd = match l.menu.pump(a.gfx.ui(), &tokens) {
            Some(MenuOutcome::Activated(id)) => l.menu_cmds.get(id.0 as usize).cloned(),
            _ => None,
        };
        let closed = l.policy.0.menu_open && !l.menu.is_open();
        if closed {
            l.menu_cmds.clear();
        }
        (cmd, closed)
    });
    let Some((cmd, closed)) = pumped else {
        // State is borrowed: try again later, queued menu input must not strand.
        app::post(hwnd, WM_APP_LAUNCHER_MENU);
        return;
    };
    if !closed {
        return;
    }
    // SAFETY: foreground query.
    let fg = unsafe { GetForegroundWindow() };
    let verdict = if fg.0.is_null() {
        // Focus is in transit; the posted dismiss decides.
        app::post(hwnd, WM_APP_DISMISS);
        with_app(|a| a.launcher.policy.0.on(Signal::MenuClosed, Fg::SELF, Instant::now()))
    } else {
        signal(Signal::MenuClosed)
    };
    if let Some(cmd) = cmd {
        run_menu_cmd(cmd);
    }
    if verdict == Some(Verdict::Hide) {
        hide();
    }
}

pub(super) fn run_menu_cmd(cmd: MenuCmd) {
    match cmd {
        MenuCmd::Run { title, action } => request(&title, action),
        MenuCmd::Pin(key) => {
            app::edit_config(|c| {
                if !start_deck::pin_keys(c).iter().any(|p| p.eq_ignore_ascii_case(&key)) {
                    c.app_menu.pinned.push(start_deck::key_ref(&key));
                }
            });
            paint();
        }
        MenuCmd::Unpin(action) => {
            app::edit_config(|c| c.app_menu.pinned = start_deck::without_pin(c, &action));
            paint();
        }
        MenuCmd::DockAdd(path) => {
            app::edit_config(|c| {
                if !c.dock.pin_apps.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
                    c.dock.pin_apps.push(path);
                }
            });
            crate::dock::refresh_config();
        }
        MenuCmd::DockRemove(path) => {
            app::edit_config(|c| c.dock.pin_apps.retain(|p| !p.eq_ignore_ascii_case(&path)));
            crate::dock::refresh_config();
        }
        MenuCmd::Query(query) => set_query(&query),
        MenuCmd::Power(p) => match power_ui::gate(p) {
            power_ui::Gate::Run => {
                leave();
                power_ui::run(p);
            }
            power_ui::Gate::Confirm => request(power_ui::label(p), power_ui::launcher_action(p)),
        },
        MenuCmd::LockPc => {
            leave();
            power_ui::run(PowerAction::Lock);
        }
        MenuCmd::ResetPosition => reset_position(),
        MenuCmd::WindowsStart => {
            leave();
            open_windows_start();
        }
        MenuCmd::Window(raw, action) => {
            leave();
            app::wm_window_action(raw, action);
        }
        MenuCmd::Widget(cmd) => widgets::run_menu(cmd),
        MenuCmd::WidgetUndo => {
            widgets::undo_remove();
        }
        MenuCmd::TrayExtra(x) => {
            leave();
            tray::run_extra(x);
        }
        MenuCmd::Tray(cmd) => {
            match cmd {
                TrayCommand::Lens | TrayCommand::ColorPick => leave_exclusive(),
                TrayCommand::Settings
                | TrayCommand::Hub(_)
                | TrayCommand::Dock
                | TrayCommand::OpenConfig
                | TrayCommand::DebloatFolder => leave(),
                _ => {}
            }
            app::tray_command(cmd);
        }
    }
}

/// Moves finished icon loads into the cache and repaints.
pub fn drain_icons() {
    match with_app(|a| (a.launcher.icons.drain(), a.launcher.visible)) {
        Some((true, true)) => paint(),
        Some(_) => {}
        // The store posts once per drain cycle, so a skipped drain would silence it.
        None => app::post(app::windows().launcher, WM_APP_LAUNCHER_ICONS),
    }
}

pub fn launched() {
    let Some(res) = app::shared().launched.lock().take() else { return };
    let (msg, ok) = match res {
        Ok(m) => (m, true),
        Err(e) => (e, false),
    };
    if with_app(|a| a.launcher.visible) == Some(true) {
        with_app(|a| {
            // Whatever ran may have changed the previewed OS value.
            a.launcher.live_for = None;
            a.launcher.toast = (!msg.is_empty()).then(|| Toast::new(if ok { Ok(msg.clone()) } else { Err(msg.clone()) }));
        });
        paint();
    } else if !msg.is_empty() {
        app::set_bar_toast(msg, ok);
    }
}

/// The engine re-indexed (or a rescan finished): new catalog, fresh results.
pub fn engine_updated() {
    refresh_catalog();
    if with_app(|a| a.launcher.visible) == Some(true) {
        run_search();
        paint();
    }
}

/// Re-reads the previewed OS value when the selection moves to another control.
pub(super) fn refresh_live() {
    let stale = with_app(|a| {
        let l = &a.launcher;
        let selected = l.items.get(l.selected).filter(|_| l.view() == View::Results).map(|i| &i.action);
        (l.visible && selected != l.live_for.as_ref()).then(|| selected.cloned())
    })
    .flatten();
    if let Some(action) = stale {
        let live = action.as_ref().map(read_live).unwrap_or_default();
        with_app(|a| {
            a.launcher.live = live;
            a.launcher.live_for = action;
        });
    }
}

/// Icon paths (with their DIP size) of everything on screen, selection first.

pub fn execute_selected() {
    let cfg = app::config();
    let widget = with_app(|a| a.launcher.selected_widget(&cfg).filter(|_| a.launcher.confirm.is_none())).flatten();
    if let Some(id) = widget {
        widgets::activate_selected(id);
        return;
    }
    let item = with_app(|a| {
        let l = &mut a.launcher;
        if let Some(item) = l.confirm.take() {
            return Some((item, true));
        }
        let item = l.current(&cfg).filter(|_| !l.pending_selected())?;
        Some((item, false))
    })
    .flatten();
    match item {
        Some((item, true)) => dispatch_action(item.action),
        Some((item, false)) => request(&item.title, item.action),
        None => paint(),
    }
}

/// `Ctrl+Shift+Enter`: the highlighted Win32 app as administrator.
pub(super) fn run_selected_as_admin() {
    let cfg = app::config();
    let target = with_app(|a| a.launcher.current(&cfg)).flatten().and_then(|item| match item.action {
        LauncherAction::LaunchApp { path, args: None } if !aether_launcher::is_packaged_target(&path) => {
            Some((item.title, path))
        }
        _ => None,
    });
    if let Some((title, path)) = target {
        request(&title, LauncherAction::LaunchAppAdmin { path });
    }
}

/// Runs `action`, asking first when it is destructive.
pub(super) fn request(title: &str, action: LauncherAction) {
    if needs_confirmation(&action) {
        with_app(|a| a.launcher.confirm = Some(plain_item(title, LauncherCategory::Command, action)));
        paint();
    } else {
        dispatch_action(action);
    }
}

pub(super) fn dispatch_action(action: LauncherAction) {
    if let LauncherAction::FocusWindow(raw) = action {
        focus_window(raw);
        return;
    }
    if let LauncherAction::RunCommand(id) = &action {
        // Mode discovery: insert the mode's prefix instead of running anything.
        if let Some(prefix) = id.strip_prefix(QUERY_PREFIX) {
            set_query(prefix);
            return;
        }
    }
    if is_focus_reset(&action) {
        widgets::reset_timer();
        return;
    }
    if let Some(p) = power_ui::of_launcher_action(&action) {
        leave();
        power_ui::run(p);
        return;
    }
    match &action {
        // A pending answer: copying it would clear the clipboard.
        LauncherAction::CopyText(text) if text.is_empty() => return,
        LauncherAction::CopyText(_) => {}
        LauncherAction::LensCapture | LauncherAction::LensColorPick => leave_exclusive(),
        _ => leave(),
    }
    if shell_owned(&action) {
        run_shell_action(action);
    } else {
        app::shared().launch(action);
    }
}

/// Runs a preview preset. Controls stay adjustable, so the launcher only closes for shell surfaces.
pub(super) fn apply_preset(action: LauncherAction) {
    if shell_owned(&action) || needs_confirmation(&action) {
        dispatch_action(action);
    } else {
        app::shared().launch(action);
    }
}

/// Reset of the Focus widget's timer, which keeps the launcher open.
pub(super) fn is_focus_reset(a: &LauncherAction) -> bool {
    matches!(a, LauncherAction::RunCommand(id) if id == widgets::FOCUS_RESET)
}

/// Destructive actions go through the confirm scrim (Enter confirms, Esc cancels).
pub(super) fn needs_confirmation(a: &LauncherAction) -> bool {
    matches!(a, LauncherAction::KillProcess(_) | LauncherAction::RunDebloat)
        || is_focus_reset(a)
        || power_ui::of_launcher_action(a).is_some_and(|p| p.needs_confirm())
}

pub fn run_shell_action(action: LauncherAction) {
    match action {
        LauncherAction::OpenHub(tab) => crate::app::open_hub_tab(tab),
        LauncherAction::OpenConfig => app::open_config(),
        LauncherAction::OpenSystemSetting(uri) => { crate::settings_window::open_page(&uri); }
        LauncherAction::OpenSettings => crate::settings_window::open(),
        LauncherAction::DisplaySettings => crate::settings_window::open_section("displays"),
        LauncherAction::ManageWidgets => crate::settings_window::open_section("launcher"),
        LauncherAction::ReloadConfig => app::reload_config(),
        LauncherAction::RunDebloat => app::run_debloat_preview(),
        LauncherAction::OpenTerminal { terminal, cwd, admin } => {
            let cfg = app::config();
            let term = terminal.unwrap_or_else(|| cfg.preferred_terminal.clone());
            app::shared().record_app_use(term.clone(), 2);
            app::shared().run_shell(move || {
                aether_files::open_terminal(&term, cwd.as_deref(), admin).map(|_| "Terminal opened".into())
            });
        }
        LauncherAction::OpenFileManager { manager, path } => {
            if let Some(m) = &manager {
                app::shared().record_app_use(m.clone(), 2);
            }
            app::open_in_manager(manager, path, false);
        }
        LauncherAction::ToggleWinKey => {
            app::toggle_win_key();
            // Honest state: wanted, but no hook took the key.
            let cfg = app::config();
            let status = crate::win_key::honest_status(cfg.replace_win_key, crate::win_key::hook_installed());
            if status == crate::win_key::WinKeyStatus::Unavailable {
                app::set_bar_toast(crate::win_key::FAILURE_TEXT.into(), false);
            }
        }
        LauncherAction::LensCapture => app::launch_lens("--lens"),
        LauncherAction::LensColorPick => app::launch_lens("--pick"),
        LauncherAction::VpnToggle(id) => app::toggle_vpn(id, true),
        LauncherAction::LaunchLocalSend => {
            let exe = app::config().localsend_exe.clone();
            app::shared().record_app_use(exe.clone(), 2);
            app::shared().run_shell(move || aether_connectivity::launch_localsend(&exe).map(|_| "LocalSend opened".into()));
        }
        LauncherAction::RefreshAiUsage => app::shared().refresh_ai(),
        LauncherAction::SwitchAudioOutput(id) => app::switch_audio(id, true),
        LauncherAction::StartEverything => {
            app::shared().request_file_reindex();
            app::set_bar_toast("Rebuilding native file index…".into(), true);
        }
        // Applied by the worker's launch lane.
        other => app::shared().launch(other),
    }
}
