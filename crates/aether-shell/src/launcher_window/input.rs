//! Launcher keyboard/mouse input routing, timers, and Win32 window procedure.

use super::*;

pub fn step_selection(delta: isize, len: usize, selected: &mut usize) {
    *selected = if len == 0 { 0 } else { (*selected as isize + delta).rem_euclid(len as isize) as usize };
}

/// Moves the selection of the list view by `delta` rows (results wrap, A–Z clamps).
pub(super) fn step_rows(delta: isize) {
    let hwnd = app::windows().launcher;
    with_app(|a| {
        let l = &mut a.launcher;
        match l.view() {
            View::AllApps => {
                // Grid rows, crossing letter sections like the arrows do.
                let len = l.catalog.as_ref().map_or(0, |c| c.apps.len());
                let key = if delta < 0 { IdleKey::Up } else { IdleKey::Down };
                for _ in 0..delta.unsigned_abs() {
                    l.az_sel = l.az_layout.step_grid(l.az_sel, len, key);
                }
            }
            View::Results => step_selection(delta, l.items.len(), &mut l.selected),
            _ => return,
        }
        l.follow = true;
        kick(l, hwnd);
    });
    paint();
}

/// Arrow keys in the Deck, Pinned and All apps grids; `false` when another view handles them.
pub(super) fn step_grid(key: IdleKey) -> bool {
    let cfg = app::config();
    let hwnd = app::windows().launcher;
    let moved = with_app(|a| {
        let l = &mut a.launcher;
        match l.view() {
            View::Deck => l.step_deck(&cfg, key),
            View::Pinned => {
                let (pins, recents) = l.grid(&cfg);
                l.grid_sel = apps::step_grid(l.grid_sel, pins.len(), recents.len(), key);
            }
            View::AllApps => {
                let len = l.catalog.as_ref().map_or(0, |c| c.apps.len());
                l.az_sel = l.az_layout.step_grid(l.az_sel, len, key);
                l.follow = true;
            }
            _ => return false,
        }
        kick(l, hwnd);
        true
    });
    if moved == Some(true) {
        paint();
    }
    moved == Some(true)
}

/// `Ctrl+1` / `Ctrl+2` and the segments.
pub(super) fn set_tab(tab: AppsTab) {
    with_app(|a| {
        let l = &mut a.launcher;
        l.tab = tab;
        l.grid_sel = 0;
        l.pending_click = None;
        l.pin_press = None;
        l.pin_drag = None;
    });
    paint();
}

/// Moves pin `from` to slot `to` and writes the order to `[app_menu] pinned`.
pub(super) fn reorder_pin(from: usize, to: usize) {
    if from != to {
        app::edit_config(|c| c.app_menu.pinned = apps::reordered_refs(c, from, to));
    }
    with_app(|a| a.launcher.grid_sel = to);
    paint();
}

/// A–Z strip: jumps to letter section `i`.
pub(super) fn jump_to_section(i: usize) {
    let hwnd = app::windows().launcher;
    with_app(|a| {
        let l = &mut a.launcher;
        let Some(s) = l.az_layout.sections.get(i).copied() else { return };
        l.az_sel = s.first;
        l.scroll.scroll_to(s.y);
        kick(l, hwnd);
    });
    paint();
}

/// Applies an edit to the input; re-searches when it changed the text.
pub(super) fn edit(f: impl FnOnce(&mut TextInput) -> bool) {
    let changed = with_app(|a| {
        let changed = f(&mut a.launcher.input);
        if changed {
            a.launcher.note_edit();
        }
        changed
    });
    if changed == Some(true) {
        after_edit();
    }
}

/// Moves the caret.
pub(super) fn move_caret(f: impl FnOnce(&mut TextInput) -> bool) {
    let moved = with_app(|a| {
        let moved = f(&mut a.launcher.input);
        a.launcher.note_edit();
        moved
    });
    if moved == Some(true) {
        paint();
    }
}

pub(super) fn ctrl_key(vk: u16, shift: bool) -> bool {
    let view = with_app(|a| a.launcher.view()).unwrap_or(View::Deck);
    match vk {
        x if x == VK_A.0 => {
            with_app(|a| {
                a.launcher.input.select_all();
                a.launcher.note_edit();
            });
            paint();
        }
        x if x == VK_C.0 => {
            let text = with_app(|a| a.launcher.input.selected_text().map(str::to_string)).flatten();
            if let Some(text) = text {
                app::shared().launch(LauncherAction::CopyText(text));
            }
        }
        x if x == VK_X.0 => {
            let cut = with_app(|a| a.launcher.input.cut()).flatten();
            if let Some(text) = cut {
                app::shared().launch(LauncherAction::CopyText(text));
                with_app(|a| a.launcher.note_edit());
                after_edit();
            }
        }
        x if x == VK_V.0 => {
            if let Some(clip) = app::clipboard_text() {
                edit(|i| i.paste(&clip));
            }
        }
        x if x == VK_Z.0 && shift => edit(TextInput::redo),
        x if x == VK_Z.0 => {
            if !widgets::undo_remove() {
                edit(TextInput::undo);
            }
        }
        x if x == VK_Y.0 => edit(TextInput::redo),
        x if x == VK_K.0 => open_actions(),
        x if x == VK_L.0 => toggle_lock(),
        x if x == VK_RETURN.0 && shift => run_selected_as_admin(),
        x if (x == VK_LEFT.0 || x == VK_RIGHT.0) && shift && view == View::Pinned => {
            let cfg = app::config();
            let target = with_app(|a| {
                let l = &a.launcher;
                let pins = apps::pins(&cfg, l.catalog.as_ref()).len();
                let from = l.grid_sel;
                let to = if x == VK_LEFT.0 { from.saturating_sub(1) } else { (from + 1).min(pins.saturating_sub(1)) };
                (from < pins).then_some((from, to))
            })
            .flatten();
            if let Some((from, to)) = target {
                reorder_pin(from, to);
            }
        }
        x if (x == VK_LEFT.0 || x == VK_RIGHT.0) && shift && view == View::Deck => {
            return widgets::reorder_selected(x == VK_LEFT.0);
        }
        x if (x == VK_1.0 || x == VK_2.0) && matches!(view, View::Pinned | View::AllApps) => {
            set_tab(AppsTab::ALL[usize::from(x != VK_1.0)]);
        }
        x if (VK_1.0..=VK_5.0).contains(&x) => {
            let cfg = app::config();
            let action = with_app(|a| {
                let l = &a.launcher;
                if l.view() != View::Results {
                    return None;
                }
                let presets = detail_for(&l.items, l.answer.as_ref(), l.selected, &l.live, &cfg)?.spec?.presets;
                presets.into_iter().nth(usize::from(x - VK_1.0)).map(|p| p.action)
            })
            .flatten();
            if let Some(action) = action {
                apply_preset(action);
            }
        }
        _ => return false,
    }
    true
}

pub fn key_down(vk: u16) -> bool {
    // SAFETY: keyboard state queries.
    let (ctrl, shift, alt) = unsafe {
        (
            GetKeyState(VK_CONTROL.0 as i32) < 0,
            GetKeyState(VK_SHIFT.0 as i32) < 0,
            GetKeyState(VK_MENU.0 as i32) < 0,
        )
    };
    if alt {
        return false;
    }
    if with_app(|a| a.launcher.confirm.is_some()) == Some(true) {
        match vk {
            x if x == VK_RETURN.0 => execute_selected(),
            x if x == VK_ESCAPE.0 => {
                with_app(|a| a.launcher.confirm = None);
                paint();
            }
            _ => {}
        }
        return true;
    }
    if ctrl && ctrl_key(vk, shift) {
        return true;
    }

    let view = with_app(|a| a.launcher.view()).unwrap_or(View::Deck);
    let page = if view == View::AllApps {
        grid_page()
    } else {
        ((BODY_BOTTOM - BODY_Y) / ROW_H) as isize - 1
    };
    match vk {
        x if x == VK_ESCAPE.0 => {
            // Esc clears the query first, then hides.
            let cleared = with_app(|a| {
                let l = &mut a.launcher;
                let had = !l.input.text().is_empty() || l.clip_mode;
                if had {
                    l.input.set("");
                    l.clip_mode = false;
                    l.note_edit();
                }
                had
            });
            if cleared == Some(true) {
                after_edit();
            } else {
                signal(Signal::Escape);
                hide();
            }
        }
        // Launcher-local: Tab toggles Clipboard (never a global binding).
        x if x == VK_TAB.0 => {
            with_app(|a| {
                a.launcher.clip_mode = !a.launcher.clip_mode;
                a.launcher.reset_selection();
            });
            after_edit();
        }
        x if x == VK_APPS.0 => open_actions(),
        x if x == VK_LEFT.0 => {
            if !step_grid(IdleKey::Left) {
                move_caret(|i| i.move_left(ctrl, shift));
            }
        }
        x if x == VK_RIGHT.0 => {
            if !step_grid(IdleKey::Right) {
                move_caret(|i| i.move_right(ctrl, shift));
            }
        }
        x if x == VK_HOME.0 => move_caret(|i| i.move_home(shift)),
        x if x == VK_END.0 => move_caret(|i| i.move_end(shift)),
        x if x == VK_BACK.0 => edit(|i| if ctrl { i.backspace_word() } else { i.backspace() }),
        x if x == VK_DELETE.0 => edit(|i| i.delete_forward(ctrl)),
        x if x == VK_UP.0 => {
            if !step_grid(IdleKey::Up) {
                step_rows(-1);
            }
        }
        x if x == VK_DOWN.0 => {
            if !step_grid(IdleKey::Down) {
                step_rows(1);
            }
        }
        x if x == VK_PRIOR.0 && matches!(view, View::Results | View::AllApps) => step_rows(-page),
        x if x == VK_NEXT.0 && matches!(view, View::Results | View::AllApps) => step_rows(page),
        x if x == VK_RETURN.0 => execute_selected(),
        _ => return false,
    }
    true
}

/// Page Up / Page Down in the All apps grid: the tile rows that fit the viewport.
pub(super) fn grid_page() -> isize {
    ((all_apps::list_rect().h / (all_apps::CELL_H + all_apps::GAP_Y)).floor() as isize).max(1)
}

pub(super) fn char_input(ch_code: u16) {
    if ch_code < 0x20 || ch_code == 0x7F || with_app(|a| a.launcher.confirm.is_some()) == Some(true) {
        return;
    }
    // Typing in Apps escalates to unified results ([`view_of`]).
    edit(|i| i.push_unit(ch_code));
}

/// What a left press does at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PressKind {
    /// Caret placement and drag-selection in typed text.
    TextDrag,
    /// Shift+press on pin `i`: dragging reorders it, a release launches it.
    PinReorder(usize),
    /// Press on empty space while a confirmation is up: cancels it.
    CancelConfirm,
    /// Everything else: the window moves once the pointer passes the drag threshold, otherwise
    /// the click runs on release ([`dispatch_click`]).
    Deferred,
}

pub(super) fn press_kind(hit: Option<&LaunchHit>, text_empty: bool, shift: bool, view: View, confirming: bool) -> PressKind {
    match hit {
        Some(LaunchHit::InputBox) if !text_empty => PressKind::TextDrag,
        Some(LaunchHit::Pin(i)) if shift && view == View::Pinned => PressKind::PinReorder(*i),
        None if confirming => PressKind::CancelConfirm,
        _ => PressKind::Deferred,
    }
}

/// Arms a deferred press: remembers its click, sinks a pressed tile and (unless it is a double
/// click) arms `drag` to move the window.
pub(super) fn arm_press(l: &mut Launcher, hit: Option<LaunchHit>, at: (f32, f32), double_click: bool, drag: MoveDrag) {
    if let Some(LaunchHit::Pin(i) | LaunchHit::App(i)) = hit {
        l.tile_fx.press.press(i);
    }
    // The release runs a widget only if it still shows what was pressed.
    l.widget_armed = l.widget_data.clone().filter(|_| matches!(hit, Some(LaunchHit::Widget(_))));
    l.pending_click = hit.map(|h| (h, at, double_click));
    l.move_drag = (!double_click).then_some(drag);
}

pub(super) fn lbutton_down(hwnd: HWND, x: f32, y: f32, double_click: bool) {
    // SAFETY: keyboard state query.
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
    let Some((hit, kind)) = with_app(|a| {
        let l = &a.launcher;
        let hit = hit_test(&l.hits, (x, y));
        let kind = press_kind(hit.as_ref(), l.input.text().is_empty(), shift, l.view(), l.confirm.is_some());
        (hit, kind)
    }) else {
        return;
    };
    match kind {
        PressKind::TextDrag => {
            with_app(|a| {
                let rel_x = x - a.launcher.input_rect.x + a.launcher.scroll_x;
                let idx = a.gfx.hit_test_x(a.launcher.input.text(), Font::Input, rel_x.max(0.0));
                if double_click {
                    a.launcher.input.select_word_at(idx);
                } else {
                    a.launcher.input.set_cursor(idx, shift);
                    a.launcher.dragging_text = true;
                    // SAFETY: own window; released on button up.
                    unsafe {
                        let _ = SetCapture(hwnd);
                    }
                }
                a.launcher.note_edit();
            });
            paint();
        }
        PressKind::PinReorder(i) => {
            // Shift+drag reorders; a release without a drag launches the pin.
            with_app(|a| {
                let l = &mut a.launcher;
                l.pin_press = Some((i, (x, y)));
                l.grid_sel = i;
                l.tile_fx.press.press(i);
                if l.tile_fx.is_moving() {
                    kick(l, hwnd);
                }
            });
            // SAFETY: own window; released on button up or capture loss.
            unsafe {
                let _ = SetCapture(hwnd);
            }
            paint();
        }
        PressKind::CancelConfirm => {
            with_app(|a| a.launcher.confirm = None);
            paint();
        }
        PressKind::Deferred => {
            let cursor = cursor_pos();
            with_app(|a| {
                let l = &mut a.launcher;
                let drag = MoveDrag::arm(cursor, rest_rect(l));
                arm_press(l, hit, (x, y), double_click, drag);
                if l.tile_fx.is_moving() {
                    kick(l, hwnd);
                }
            });
            // SAFETY: own window; released on button up or capture loss.
            unsafe {
                let _ = SetCapture(hwnd);
            }
            paint();
        }
    }
}

/// Runs a press that was released without moving the window.
/// Only the caret uses the point: the hit already says what was pressed.
pub(super) fn dispatch_click(hwnd: HWND, hit: LaunchHit, x: f32, _y: f32, double_click: bool) {
    match hit {
        // Empty field: place the caret (nothing to drag-select yet).
        LaunchHit::InputBox => {
            // SAFETY: keyboard state query.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
            with_app(|a| {
                let rel_x = x - a.launcher.input_rect.x + a.launcher.scroll_x;
                let idx = a.gfx.hit_test_x(a.launcher.input.text(), Font::Input, rel_x.max(0.0));
                if double_click {
                    a.launcher.input.select_word_at(idx);
                } else {
                    a.launcher.input.set_cursor(idx, shift);
                }
                a.launcher.note_edit();
            });
            start_caret(hwnd);
            paint();
        }
        LaunchHit::Actions => open_actions(),
        LaunchHit::Lock => toggle_lock(),
        LaunchHit::Segment(tab) => set_tab(tab),
        hit @ (LaunchHit::Row(_)
        | LaunchHit::Answer
        | LaunchHit::Idle(_)
        | LaunchHit::Pin(_)
        | LaunchHit::Recent(_)
        | LaunchHit::App(_)) => {
            select_hit(&hit);
            execute_selected();
        }
        LaunchHit::Widget(id) => {
            select_hit(&hit);
            let shown = with_app(|a| a.launcher.widget_armed.take()).flatten();
            widgets::activate(id, shown, None);
        }
        LaunchHit::WidgetPage => widgets::flip(true),
        LaunchHit::Jump(i) => jump_to_section(i),
        LaunchHit::WebSearch | LaunchHit::ConfirmRun => execute_selected(),
        LaunchHit::Preset(action) => apply_preset(action),
        LaunchHit::Glance(tab) => {
            leave();
            crate::app::open_hub_tab(tab);
        }
        LaunchHit::FooterWindows => open_menu_at_cursor(footer::windows_menu()),
        LaunchHit::FooterAether => dispatch_action(LauncherAction::OpenSettings),
        LaunchHit::FooterPower => open_menu_at_cursor(footer::power_menu(power_ui::caps())),
        LaunchHit::FooterDesktop => {
            leave();
            crate::settings_window::open_section(crate::settings_window::SettingsSection::QuickSetup);
        }
        LaunchHit::ConfirmCancel => {
            with_app(|a| a.launcher.confirm = None);
            paint();
        }
    }
}

/// Button up: commits a Shift+drag pin reorder, ends a window move, else runs the deferred click.
pub(super) fn lbutton_up(hwnd: HWND) {
    with_app(|a| a.launcher.dragging_text = false);
    pin_release();
    let released = with_app(|a| {
        let l = &mut a.launcher;
        let pressed = !l.tile_fx.press.is_empty();
        l.tile_fx.press.release_all();
        if l.tile_fx.is_moving() {
            kick(l, hwnd);
        }
        pressed
    })
    .unwrap_or(false);
    let moved = end_drag();
    let pending = with_app(|a| a.launcher.pending_click.take()).flatten();
    // SAFETY: releases only our own capture.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
    match pending.filter(|_| !moved) {
        Some((hit, (px, py), dbl)) => dispatch_click(hwnd, hit, px, py, dbl),
        None if released => paint(),
        None => {}
    }
}

/// Ends a pin press: a drag commits the new order, a click launches the pin.
pub(super) fn pin_release() {
    let hwnd = app::windows().launcher;
    with_app(|a| {
        let l = &mut a.launcher;
        l.tile_fx.press.release_all();
        if l.tile_fx.is_moving() {
            kick(l, hwnd);
        }
    });
    let state = with_app(|a| (a.launcher.pin_press.take(), a.launcher.pin_drag.take())).unwrap_or_default();
    match state {
        (_, Some((from, over))) => reorder_pin(from, over),
        (Some((i, _)), None) => {
            with_app(|a| a.launcher.grid_sel = i);
            execute_selected();
        }
        (None, None) => {}
    }
}

/// Highlights what was clicked.
pub(super) fn select_hit(hit: &LaunchHit) {
    let cfg = app::config();
    with_app(|a| {
        let l = &mut a.launcher;
        match hit {
            LaunchHit::Row(idx) => l.selected = *idx,
            LaunchHit::Answer => l.selected = 0,
            LaunchHit::Idle(idx) => l.select_idle(*idx),
            LaunchHit::Widget(id) => l.select_widget(*id),
            LaunchHit::Pin(idx) => l.grid_sel = *idx,
            LaunchHit::Recent(idx) => l.grid_sel = apps::pins(&cfg, l.catalog.as_ref()).len() + idx,
            LaunchHit::App(idx) => l.az_sel = *idx,
            _ => {}
        }
    });
}

pub(super) fn rbutton_down(x: f32, y: f32) {
    let cfg = app::config();
    let state = with_app(|a| {
        let l = &a.launcher;
        (l.confirm.is_some(), hit_test(&l.hits, (x, y)), l.saved_pos.is_some(), l.pending_undo(&cfg).is_some())
    });
    let Some((false, hit, moved, undo)) = state else { return };
    let model = match hit {
        Some(
            hit @ (LaunchHit::Row(_)
            | LaunchHit::Answer
            | LaunchHit::Idle(_)
            | LaunchHit::Widget(_)
            | LaunchHit::Pin(_)
            | LaunchHit::Recent(_)
            | LaunchHit::App(_)),
        ) => {
            select_hit(&hit);
            paint();
            current_menu(&cfg).map(|(model, _)| model)
        }
        Some(LaunchHit::Actions) => return open_actions(),
        Some(LaunchHit::FooterPower) => Some(footer::power_menu(power_ui::caps())),
        Some(LaunchHit::FooterWindows) => Some(footer::windows_menu()),
        Some(LaunchHit::InputBox) => None,
        _ => Some(shell_menu(&cfg).with_widget_undo(undo).with_reset_position(moved)),
    };
    if let Some(model) = model {
        open_menu_at_cursor(model);
    }
}

pub(super) fn mouse_move(hwnd: HWND, x: f32, y: f32) {
    if with_app(|a| a.launcher.move_drag.is_some()) == Some(true) {
        // Moving the window: the frame is only re-positioned, never redrawn.
        drag_window(hwnd);
        return;
    }
    let cfg = app::config();
    with_app(|a| {
        let l = &mut a.launcher;
        l.mouse = Some((x, y));
        let over_pin = match hit_test(&l.hits, (x, y)) {
            Some(LaunchHit::Pin(i)) if l.view() == View::Pinned && l.pin_drag.is_none() => Some(i),
            Some(LaunchHit::App(i)) if l.view() == View::AllApps => Some(i),
            _ => None,
        };
        if l.tile_fx.hover(over_pin) && l.tile_fx.is_moving() {
            kick(l, hwnd);
        }
        if let Some((from, (sx, sy))) = l.pin_press {
            let far = (x - sx).abs().max((y - sy).abs()) > apps::DRAG_SLOP;
            if far || l.pin_drag.is_some() {
                let n = apps::pins(&cfg, l.catalog.as_ref()).len();
                l.pin_drag = Some((from, apps::slot_at((x, y), n)));
            }
        }
        if l.dragging_text {
            let rel_x = x - l.input_rect.x + l.scroll_x;
            let idx = a.gfx.hit_test_x(l.input.text(), Font::Input, rel_x.max(0.0));
            if l.input.set_cursor(idx, true) {
                l.note_edit();
            }
        }
    });
    paint();
}

pub(super) fn on_wheel(delta: i32) {
    let hwnd = app::windows().launcher;
    // Precision touchpads send sub-notch deltas: track them for an inertial fling on release.
    let precise = delta.abs() < 120;
    let scrolled = with_app(|a| {
        let l = &mut a.launcher;
        if !matches!(l.view(), View::Results | View::AllApps) {
            return false;
        }
        if precise {
            let now = Instant::now();
            let dt = l.wheel_at.map_or(1.0, |t| now.duration_since(t).as_secs_f32());
            l.wheel_at = Some(now);
            l.fling.push(dt, -(delta as f32 / 120.0) * WHEEL_NOTCH);
        } else {
            l.fling.reset();
        }
        l.scroll.wheel(delta, WHEEL_NOTCH);
        kick(l, hwnd);
        true
    });
    if scrolled == Some(true) {
        if precise {
            crate::frame::arm_timer(hwnd, TIMER_FLING, FLING_IDLE_MS, None);
        }
        paint();
    }
}

/// End of a precision-touchpad gesture: the list keeps going with the finger's speed and rubber
/// bands at the ends ([`SmoothScroll::fling`]).
pub(super) fn fling_end(hwnd: HWND) {
    crate::frame::disarm_timer(hwnd, TIMER_FLING);
    let moving = with_app(|a| {
        let l = &mut a.launcher;
        let v = l.fling.velocity();
        l.fling.reset();
        l.wheel_at = None;
        if !matches!(l.view(), View::Results | View::AllApps) {
            return false;
        }
        l.scroll.fling(v);
        let moving = l.scroll.is_moving();
        if moving {
            kick(l, hwnd);
        }
        moving
    });
    if moving == Some(true) {
        paint();
    }
}

pub(super) fn on_timer(hwnd: HWND, id: usize) {
    if id == TIMER_WIDGET {
        paint();
        return;
    }
    if id == TIMER_FLING {
        fling_end(hwnd);
        return;
    }
    if id == TIMER_DISMISS {
        on_dismiss(hwnd);
        return;
    }
    if id == TIMER_CARET {
        let should_paint = with_app(|a| {
            if !a.launcher.visible {
                return false;
            }
            if a.launcher.caret_last_move.is_some_and(|t| t.elapsed() < Duration::from_millis(350)) {
                a.launcher.caret_on = true;
            } else {
                a.launcher.caret_on = !a.launcher.caret_on;
            }
            true
        });
        if should_paint == Some(true) {
            paint();
        }
    }
}

pub unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let is_visible = || with_app(|a| a.launcher.visible) == Some(true);
    let dip = || {
        let (dpi, scale) = with_app(|a| (a.launcher.monitor.dpi.max(96), a.launcher.monitor.scale())).unwrap_or((96, 1.0));
        let m_dip = shadow_margin_px(dpi) as f32 / scale;
        let (x, y) = app::mouse_dip(lp, scale);
        (x - m_dip, y - m_dip)
    };
    match msg {
        WM_GETOBJECT => aether_ui::uia::get_object(hwnd, wp, lp, || {
            if is_visible() {
                paint();
            }
        })
        // SAFETY: default handling with the original parameters.
        .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) }),
        WM_AETHER_FRAME => {
            on_frame(hwnd, wp, lp);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let hit = with_app(|a| {
                let l = &a.launcher;
                if !l.visible {
                    return HTTRANSPARENT as isize;
                }
                if l.moving() {
                    return HTCLIENT as isize;
                }
                let dpi = l.monitor.dpi.max(96);
                let phys_w = appbar::scale_px(WIDTH, dpi);
                let phys_h = appbar::scale_px(HEIGHT, dpi);
                let top = l.rest.1 + appbar::scale_px(l.reveal.offset(RISE_DIP), dpi);
                let sx = i32::from((lp.0 & 0xFFFF) as i16);
                let sy = i32::from(((lp.0 >> 16) & 0xFFFF) as i16);
                if sx >= l.rest.0 && sx < l.rest.0 + phys_w && sy >= top && sy < top + phys_h {
                    HTCLIENT as isize
                } else {
                    HTTRANSPARENT as isize
                }
            })
            .unwrap_or(HTTRANSPARENT as isize);
            LRESULT(hit)
        }
        WM_PAINT => {
            app::ack_paint(hwnd);
            if is_visible() {
                paint();
            }
            LRESULT(0)
        }
        WM_APP_DISMISS => {
            on_dismiss(hwnd);
            LRESULT(0)
        }
        WM_APP_LAUNCHER_MENU => {
            pump_menu();
            LRESULT(0)
        }
        WM_APP_LAUNCHER_ICONS => {
            drain_icons();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if !is_visible() {
                return LRESULT(0);
            }
            // A held Enter runs a deck command once: in-place controls keep the launcher open, and
            // the confirm scrim must not be answered by the key that opened it.
            let repeat = lp.0 & (1 << 30) != 0;
            if repeat && wp.0 as u16 == VK_RETURN.0 && with_app(|a| a.launcher.view()) == Some(View::Deck) {
                return LRESULT(0);
            }
            if key_down(wp.0 as u16) {
                LRESULT(0)
            } else {
                // SAFETY: passes on the message this window procedure was called with.
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            }
        }
        // F10 is a system key: Shift+F10 opens the context menu.
        WM_SYSKEYDOWN if wp.0 as u16 == VK_F10.0 => {
            if is_visible() {
                open_actions();
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if is_visible() {
                char_input(wp.0 as u16);
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION => {
            let composing = msg == WM_IME_STARTCOMPOSITION;
            with_app(|a| a.launcher.ime_composing = composing);
            // SAFETY: default composition window handling of our own message.
            let result = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            if is_visible() {
                if composing {
                    paint();
                } else {
                    // After the committed characters, so the row never flashes in between.
                    app::invalidate(hwnd);
                }
            }
            result
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            if is_visible() {
                let (x, y) = dip();
                lbutton_down(hwnd, x, y, msg == WM_LBUTTONDBLCLK);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if is_visible() {
                lbutton_up(hwnd);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Capture taken away mid-gesture: keep wherever the window got to, drop a pin drag
            // and the click the press was holding.
            with_app(|a| {
                let l = &mut a.launcher;
                l.dragging_text = false;
                l.pin_press = None;
                l.pin_drag = None;
                l.pending_click = None;
                l.tile_fx.press.release_all();
                if l.visible && l.tile_fx.is_moving() {
                    kick(l, hwnd);
                }
            });
            end_drag();
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            if is_visible() {
                let (x, y) = dip();
                rbutton_down(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if is_visible() {
                let (x, y) = dip();
                mouse_move(hwnd, x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if is_visible() {
                on_wheel(i32::from((wp.0 >> 16) as i16));
            }
            LRESULT(0)
        }
        WM_TIMER => {
            on_timer(hwnd, wp.0);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // Borrow-free: this re-enters from inside `with_app` (menu show/dismiss).
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                app::post(hwnd, WM_APP_DISMISS);
            } else if is_visible() {
                start_caret(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            signal(Signal::CloseButton);
            hide();
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        // SAFETY: passes on the message this window procedure was called with.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

