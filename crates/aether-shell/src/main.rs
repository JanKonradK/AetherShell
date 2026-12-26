//! AetherShell: native Win32 + Direct2D status bar, hubs and launcher.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai_flyout;
mod anchor;
mod app;
mod appbar;
mod autohide;
mod background_apps;
mod bar_ui;
mod clipboard_watch;
mod cmd_dirty;
mod confirm;
mod confirm_banner;
mod control_center;
mod d2d;
mod deelevate;
mod desktop_preset;
mod dock;
mod folders;
mod frame;
mod gaming_flyout;
mod glass;
mod guard_role;
mod hearth;
mod hot_corners;
mod hotkeys;
mod input;
mod island;
mod keyboard_flyout;
mod launch_layouts;
pub mod launcher_widgets;
mod launcher_window;
mod msg;
mod ole_drag;
mod ole_drop;
mod osd;
mod power_ui;
mod power_user_menu;
mod quick_action;
mod reach;
mod recent;
mod shelf;
mod roles;
mod scene;
mod settings_ui;
mod settings_window;
mod shell_guard;
mod sound_flyout;
mod start_deck;
mod taskbar_ctl;
mod today;
mod tray;
mod alt_tab;
mod win_key;
mod window_move;
mod worker;

use aether_system as sys;
use aether_types::HubTab;
use windows::core::w;
use windows::Win32::Foundation::{
    GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Power::{RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::SystemServices::GUID_ACTIVE_POWERSCHEME;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Accessibility::UnhookWinEvent;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Shell::{ABN_FULLSCREENAPP, ABN_POSCHANGED, NIN_SELECT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{with_app, App, Bar, Windows};
use crate::hotkeys::{Hotkey, REARM_TIMER_BASE};
use crate::msg::*;
use crate::worker::CaptureNotification;

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const NIN_KEYSELECT_MSG: u32 = NIN_SELECT + 1;

fn is_auxiliary_role(args: &[String]) -> bool {
    args.iter().skip(1).any(|a| {
        matches!(
            a.as_str(),
            "--lens"
                | "--pick"
                | "--ocr"
                | "--pin-host"
                | "--guard"
                | "--restore-taskbar"
                | "--restore-windows"
                | "--probe-tray"
                | "--reset-appearance"
        )
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = roles::try_run_role(&args) {
        std::process::exit(code);
    }
    let running_elevated = if is_auxiliary_role(&args) {
        false
    } else {
        match deelevate::ensure_medium_il(&args) {
            deelevate::DeElevateStatus::RelaunchedExit => return,
            deelevate::DeElevateStatus::Continue { running_elevated } => running_elevated,
        }
    };

    // SAFETY: process-wide setup before any window exists. The mutex handle intentionally lives
    // until process exit; retry briefly so a de-elevated child waits for its parent to exit.
    unsafe {
        let mut acquired = None;
        let attempts = if args.iter().any(|a| a == deelevate::NO_DEELEVATE_ARG) { 20 } else { 1 };
        for i in 0..attempts {
            match CreateMutexW(None, true, w!("Global\\AetherShellSingleInstance")) {
                Ok(h) if GetLastError() == ERROR_ALREADY_EXISTS => {
                    let _ = windows::Win32::Foundation::CloseHandle(h);
                }
                Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {}
                Ok(h) => {
                    acquired = Some(h);
                    break;
                }
                Err(_) => break,
            }
            if i + 1 < attempts {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        if acquired.is_none() {
            // Another instance runs: hand it the `--preset` request.
            if let Some(Ok(req)) = roles::preset_arg(&args) {
                let _ = roles::send_ipc(req);
            }
            return;
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let ole = match OleInitialize(None) {
            Ok(()) => true,
            Err(e) => {
                // Drag-and-drop and rich clipboard formats degrade; everything else keeps working.
                eprintln!("AetherShell: OleInitialize failed: {e} ({:#010x})", e.code().0);
                false
            }
        };
        if let Err(e) = run(running_elevated) {
            let text = windows::core::HSTRING::from(format!("Snow could not start: {e}"));
            MessageBoxW(None, &text, w!("Snow"), MB_ICONERROR);
        }
        app::uninstall();
        if ole {
            OleUninitialize();
        }
    }
}

fn run(running_elevated: bool) -> windows::core::Result<()> {
    let _ = taskbar_ctl::restore_from_journal();
    aether_wm::restore_recorded();
    let store = app::load_config_store();
    let unparseable = store.unparseable_file().map(|p| p.to_path_buf());
    let shared = app::init_shared(store, running_elevated);
    let gfx = d2d::Gfx::new()?;
    let bar = app::create_window(
        w!("AetherShellBar"),
        w!("AetherShell"),
        WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
        Some(bar_proc),
    )?;
    d2d::apply_dwm_style(bar, false);
    let windows = Windows {
        bar,
        launcher: launcher_window::create()?,
    };
    let (init_win_key, init_win_s) = {
        let cfg = shared.config.lock();
        let no_game = shared.game.lock().active_game.is_none();
        (cfg.replace_win_key && no_game, cfg.desktop.replace_win_s && no_game)
    };
    let capture_card = aether_ui::overlay::capture_card::CaptureCardHost::default();
    capture_card.set_notify(bar, app::WM_APP_CARD);
    app::install(
        App {
            gfx,
            tray: tray::Tray::add(bar),
            tray_menu: Default::default(),
            hub_tooltip: Default::default(),
            bindings: Vec::new(),
            win_key: win_key::WinKeyGuard::start(bar, WM_APP_WIN_START, init_win_key, init_win_s),
            hot_corners: hot_corners::HotCornerTracker::new(),
            taskbar: taskbar_ctl::TaskbarController::new(),
            capture_card,
            quiet_captures: Vec::new(),
            bar: Bar::new(bar),
            launcher: Default::default(),
            notes: sys::NotesStore::load(),
        },
        windows,
    );
    // SAFETY: registers a system-wide message name, adds UIPI filter for elevated fallback, and enables event-driven clipboard.
    unsafe {
        let tc = RegisterWindowMessageW(w!("TaskbarCreated"));
        TASKBAR_CREATED.set(tc);
        if tc != 0 {
            let _ = ChangeWindowMessageFilterEx(bar, tc, MSGFLT_ALLOW, None);
        }
        let _ = AddClipboardFormatListener(bar);
        // `--preset` / `--restore-windows` requests from a second instance (strictly validated).
        let _ = ChangeWindowMessageFilterEx(bar, WM_COPYDATA, MSGFLT_ALLOW, None);
    }
    shared.set_bar(bar);
    shell_guard::set_notify(bar);
    // Session lock / display-off pause the frame pacer from the very first frame.
    frame::install(bar);
    frame::on_pause_change(app::on_bar_pause);
    // Window flashes (HSHELL_FLASH) for the Dock's attention indicator.
    SHELL_HOOK.set(sys::shell_hook::register(bar.0 as isize).unwrap_or(0));
    // Launcher power commands use the native backend.
    power_ui::install_backend();
    // Drops the HKCU "Open with" registration of the retired Aether Photos / Video roles, so
    // images and videos fall back to their Windows handlers. Never touches `UserChoice`.
    std::thread::spawn(|| {
        let _ = sys::assoc::remove_legacy_registration();
    });
    // Before any OS surface syncs: roll back a preset apply that was cut short.
    desktop_preset::startup_recover();
    app::reposition_bar();
    shelf::load();
    app::register_hotkeys();
    app::arm_clock();
    glass::sync(true);
    app::sync_hot_corners();
    // Start background worker lanes BEFORE syncing the Dock so initial window enumeration and
    // Recycle Bin state jobs are never dropped before `shared.jobs` opens.
    worker::start(&shared);
    app::sync_dock();
    app::sync_taskbar();
    // v6.0: hard lock / frozen hosts (only under Replace + Win key) and the window styler.
    app::sync_shell_guard();
    app::sync_wm();
    if let Some(ref bad) = unparseable {
        app::warn_config_unparseable(bad);
    }
    // Game focus pacing and power-plan changes, both delivered to this thread.
    let focus_hooks = app::install_focus_hooks();
    // SAFETY: own window handle; the notification is unregistered after the loop.
    let power = unsafe {
        RegisterPowerSettingNotification(HANDLE(bar.0), &GUID_ACTIVE_POWERSCHEME, DEVICE_NOTIFY_WINDOW_HANDLE).ok()
    };
    // SAFETY: plain query.
    app::refresh_game_focus(unsafe { GetForegroundWindow() });
    match roles::preset_arg(&std::env::args().collect::<Vec<_>>()) {
        Some(Ok(req)) => {
            roles::run_request(req);
        }
        _ => app::maybe_discovery_hint(),
    }

    let mut msg = MSG::default();
    // SAFETY: standard message loop; GetMessageW returns -1 on error, which also ends it.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        for hook in focus_hooks.into_iter().filter(|h| !h.is_invalid()) {
            let _ = UnhookWinEvent(hook);
        }
        if let Some(p) = power {
            let _ = UnregisterPowerSettingNotification(p);
        }
    }
    sys::shell_hook::deregister(bar.0 as isize);
    shared.shutdown();
    Ok(())
}

thread_local! {
    static DISPLAY_RETRY: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TASKBAR_CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// Registered `SHELLHOOK` message id (0 when unavailable).
    static SHELL_HOOK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// `SHELLHOOK` message: window creation, destruction, activation and flashes go to the Dock.
fn on_shell_hook(wp: WPARAM, lp: LPARAM) {
    match sys::shell_hook::decode(wp.0, lp.0) {
        Some(sys::shell_hook::ShellEvent::Flash(h)) => dock::on_shell_flash(h),
        Some(sys::shell_hook::ShellEvent::Created(_) | sys::shell_hook::ShellEvent::Destroyed(_)) => {
            dock::notify_windows_changed();
        }
        Some(sys::shell_hook::ShellEvent::Activated(h)) => dock::notify_foreground(h),
        Some(sys::shell_hook::ShellEvent::Redraw(_)) => dock::notify_titles_changed(),
        None => {}
    }
}

fn on_hotkey(hwnd: HWND, id: i32) {
    let key = with_app(|a| {
        let b = a.bindings.iter().find(|b| b.id == id)?;
        (!hotkeys::pass_through_altgr(hwnd, b)).then_some(b.key)
    })
    .flatten();
    let Some(key) = key else { return };
    match key {
        Hotkey::Launcher => launcher_window::toggle(),
        Hotkey::Clipboard => {
            launcher_window::show(launcher_window::CLIP_PREFIX);
            app::record_quick(aether_types::QuickActionKind::Clipboard);
        }
        Hotkey::SnapLeft => report_window_op(sys::snap_active_left(), "snap"),
        Hotkey::SnapRight => report_window_op(sys::snap_active_right(), "snap"),
        Hotkey::SnapMax => report_window_op(sys::snap_active_max(), "maximize"),
        Hotkey::SnapCenter => report_window_op(sys::snap_active_center(), "center"),
        Hotkey::OtherMonitor => report_window_op(sys::move_active_to_other_monitor(), "move"),
        Hotkey::Topmost => report_window_op(sys::toggle_active_topmost(), "pin"),
        Hotkey::AiUsage => app::open_hub_tab(HubTab::AiUsage),
        Hotkey::Audio => sound_flyout::toggle(),
        Hotkey::Gaming => app::open_hub_tab(HubTab::Gaming),
        Hotkey::Files => app::open_hub_tab(HubTab::Files),
        Hotkey::Today => app::open_hub_tab(HubTab::Schedule),
        Hotkey::Network => app::open_hub_tab(HubTab::Network),
        Hotkey::Captures => app::open_hub_tab(HubTab::Captures),
        Hotkey::Lens => app::launch_lens("--lens"),
        Hotkey::ColorPick => app::launch_lens("--pick"),
        Hotkey::Dock => app::toggle_dock(),
    }
}

/// Window hotkeys report failures instead of dropping them.
fn report_window_op(ok: bool, verb: &str) {
    if !ok {
        app::set_bar_toast(format!("Couldn't {verb} this window"), false);
    }
}

const DISPLAY_DELAYS_MS: [u32; 3] = [400, 1200, 3200];

fn schedule_display_recheck() {
    arm_display_sync(0);
}

fn arm_display_sync(attempt: usize) {
    let Some(&delay) = DISPLAY_DELAYS_MS.get(attempt) else { return };
    let hwnd = app::windows().bar;
    if !hwnd.is_invalid() {
        DISPLAY_RETRY.set(attempt);
        frame::arm_timer(hwnd, app::TIMER_DISPLAY_SYNC, delay, None);
    }
}

fn on_timer(hwnd: HWND, id: usize) {
    app::record_timer_fire(id);
    if id == app::TIMER_HOT_CORNERS {
        // KillTimer cannot retract a WM_TIMER already on the queue.
        if frame::is_paused() {
            with_app(|a| a.hot_corners.pause(hwnd, id));
            return;
        }
        let cfg = app::config();
        let (action, reveal) = with_app(|a| a.hot_corners.poll(&cfg.hot_corners, &cfg.dock))
        .unwrap_or((None, false));
        if reveal {
            app::post(hwnd, WM_APP_DOCK_REVEAL);
        }
        if let Some(act) = action {
            app::dispatch_corner_action(act);
        }
        return;
    }
    // Every other bar timer is one-shot.
    app::stop_timer(hwnd, id);
    match id {
        app::TIMER_CLOCK => app::clock_tick(),
        app::TIMER_LAYOUT => app::refresh_layout(),
        app::TIMER_REPOSITION => app::reposition_bar(),
        app::TIMER_REACH => reach::on_timer(),
        app::TIMER_DISPLAY_SYNC if !frame::is_paused() => {
            let next = DISPLAY_RETRY.get() + 1;
            app::reposition_bar();
            let ready = app::sync_corner_routes();
            dock::refresh_config();
            // The foreground may have changed without a WinEvent while the display slept.
            // SAFETY: foreground query only.
            let fg = unsafe { GetForegroundWindow() };
            app::refresh_game_focus(fg);
            dock::notify_foreground(fg.0 as isize);
            settings_window::displays_changed();
            if !ready {
                arm_display_sync(next);
            }
        }
        app::TIMER_BAR_TIP => app::sync_bar_tip(),
        app::TIMER_CARD => app::tick_capture_card(),
        app::TIMER_COALESCE => app::invalidate_bars(),
        id if id > REARM_TIMER_BASE => {
            with_app(|a| {
                if let Some(b) = a.bindings.iter().find(|b| REARM_TIMER_BASE + b.id as usize == id) {
                    hotkeys::rearm(hwnd, b);
                }
            });
        }
        _ => {}
    }
}

fn on_appbar(hwnd: HWND, event: u32, lp: LPARAM) {
    match event {
        ABN_POSCHANGED => app::schedule_reposition(),
        ABN_FULLSCREENAPP => {
            // Step behind fullscreen apps on this slot's monitor and come back afterwards. Only
            // act on a change: our own z-order move makes the shell re-evaluate and notify again.
            let on = lp.0 != 0;
            let changed = with_app(|a| a.bar.slot_mut(hwnd).map(|s| std::mem::replace(&mut s.fullscreen, on) != on)).flatten();
            if changed != Some(true) {
                return;
            }
            // SAFETY: plain query.
            let fg = unsafe { GetForegroundWindow() };
            app::refresh_game_focus(fg);
            dock::notify_foreground(fg.0 as isize);
            let after = if on { HWND_BOTTOM } else { HWND_TOPMOST };
            // SAFETY: own window, nothing borrowed.
            unsafe {
                let _ = SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            app::sync_hot_corners();
            if !on {
                app::maybe_flush_quiet();
            }
        }
        _ => {}
    }
}

/// `WM_SETTINGCHANGE` with `lParam` naming the `TraySettings` section (Explorer's taskbar
/// settings changed). Bounded scan: never reads past 64 UTF-16 units.
fn setting_is_tray_settings(lp: LPARAM) -> bool {
    if lp.0 == 0 {
        return false;
    }
    const MAX: usize = 64;
    let p = lp.0 as *const u16;
    let mut buf = [0u16; MAX];
    let mut n = 0;
    while n < MAX {
        // SAFETY: the sender passes a NUL-terminated UTF-16 string; reading stops at its NUL.
        let c = unsafe { p.add(n).read_unaligned() };
        if c == 0 {
            return is_tray_settings(&buf[..n]);
        }
        buf[n] = c;
        n += 1;
    }
    false
}

/// Case-insensitive `"TraySettings"`.
fn is_tray_settings(units: &[u16]) -> bool {
    String::from_utf16(units).is_ok_and(|s| s.eq_ignore_ascii_case("TraySettings"))
}

/// `ABM_REMOVE` for every registered slot.
fn unregister_bars() {
    let registered = with_app(|a| {
        a.bar.slots.iter_mut().filter_map(|s| std::mem::replace(&mut s.registered, false).then_some(s.hwnd)).collect::<Vec<_>>()
    })
    .unwrap_or_default();
    registered.into_iter().for_each(appbar::remove);
}

fn is_controller(hwnd: HWND) -> bool {
    hwnd == app::windows().bar
}

/// Messages every bar slot handles (paint, input, AppBar). `None` = not a slot message.
unsafe fn slot_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_GETOBJECT => aether_ui::uia::get_object(hwnd, wp, lp, || app::invalidate(hwnd)),
        WM_PAINT => {
            app::paint_bar(hwnd);
            Some(LRESULT(0))
        }
        WM_APP_REDRAW => {
            app::invalidate(hwnd);
            if is_controller(hwnd) {
                roles::run_pending();
                app::drain_quick_signals();
            }
            Some(LRESULT(0))
        }
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
        WM_MOUSEMOVE => {
            if with_app(|a| a.bar_mouse_move(hwnd, lp)) == Some(true) {
                app::track_leave(hwnd);
            }
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            with_app(|a| a.bar_leave(hwnd));
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => {
            with_app(|a| a.bar_press(hwnd, lp));
            // Held files can be dragged: that has to be told from a click while the button is down.
            if let Some(anchor) = with_app(|a| a.bar_files_at(hwnd, lp)).flatten() {
                shelf::pressed(hwnd, &anchor);
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            if let Some((action, anchor)) = with_app(|a| a.bar_click(hwnd, lp)).flatten() {
                app::bar_action_at(action, &anchor);
            } else {
                app::hide_all_popovers();
            }
            Some(LRESULT(0))
        }
        WM_RBUTTONUP => {
            app::bar_secondary(with_app(|a| a.bar_hit(hwnd, lp)).flatten());
            Some(LRESULT(0))
        }
        WM_MBUTTONUP => {
            app::bar_middle(with_app(|a| a.bar_hit(hwnd, lp)).flatten());
            Some(LRESULT(0))
        }
        WM_MOUSEWHEEL => {
            app::wheel_volume(hwnd, (wp.0 >> 16) as u16 as i16);
            Some(LRESULT(0))
        }
        WM_APP_APPBAR => {
            on_appbar(hwnd, wp.0 as u32, lp);
            Some(LRESULT(0))
        }
        WM_DPICHANGED => {
            schedule_display_recheck();
            Some(LRESULT(0))
        }
        WM_WINDOWPOSCHANGED => {
            // Pure z-order changes are not reported, see on_appbar.
            let pos = lp.0 as *const WINDOWPOS;
            let still = SWP_NOMOVE | SWP_NOSIZE;
            let moved = !pos.is_null() && (*pos).flags & still != still;
            if moved && with_app(|a| a.bar.slot_mut(hwnd).is_some_and(|s| s.registered)) == Some(true) {
                appbar::notify_moved(hwnd);
            }
            None
        }
        WM_COPYDATA => Some(LRESULT(roles::on_copydata(lp))),
        _ => None,
    }
}

extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure; all handles are our own.
    unsafe {
        if let Some(r) = slot_proc(hwnd, msg, wp, lp) {
            return r;
        }
        if !is_controller(hwnd) {
            // Extra slots: Explorer restarts re-register them through the controller's reposition.
            if msg != 0 && msg == TASKBAR_CREATED.get() {
                appbar::remove(hwnd);
                with_app(|a| {
                    if let Some(s) = a.bar.slot_mut(hwnd) {
                        s.registered = false;
                    }
                });
            }
            if msg == WM_CLOSE {
                return LRESULT(0);
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        match msg {
            WM_HOTKEY => on_hotkey(hwnd, wp.0 as i32),
            WM_TIMER => on_timer(hwnd, wp.0),
            WM_COMMAND => {
                if let Some(cmd) = tray::command(wp.0 & 0xFFFF) {
                    app::tray_command(cmd);
                }
                return LRESULT(0);
            }
            WM_APP_TRAY => match lp.0 as u32 & 0xFFFF {
                WM_RBUTTONUP | WM_CONTEXTMENU => tray::show_menu(hwnd),
                WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT_MSG => launcher_window::toggle(),
                _ => {}
            },
            WM_CLIPBOARDUPDATE => {
                app::shared().wake_clipboard();
                return LRESULT(0);
            }
            WM_APP_CHORD => app::on_chord(wp.0),
            WM_APP_DOCK_HINTS => dock::show_numbers(wp.0 != 0),
            WM_APP_OSD => osd::on_message(wp.0),
            osd::WM_APP_OSD_PUMP => osd::pump(),
            WM_APP_VOLUME_EXT => {
                // Hardware keys or another app changed the volume. `osd::show` drops external
                // changes unless `desktop.replace_osd` is on.
                app::invalidate_bars();
                control_center::refresh();
                sound_flyout::refresh();
                osd::on_message(wp.0);
            }
            WM_APP_METRICS => {
                app::invalidate_bars();
                control_center::refresh();
                today::refresh();
                app::drain_quick_signals();
            }
            // Tray UIA snapshot ready: the Background apps popover (no-op while closed).
            WM_APP_TRAY_STATE => background_apps::refresh(),
            // Wi-Fi / Bluetooth results: the Control Center drill-downs (no-op while closed).
            WM_APP_WIFI | WM_APP_BT => control_center::refresh(),
            WM_APP_AI => {
                app::invalidate_bars();
                ai_flyout::refresh();
                launcher_window::widget_data_changed();
            }
            WM_APP_NET => {
                app::invalidate_bars();
                control_center::refresh();
                island::media_changed();
                sound_flyout::refresh();
                launcher_window::widget_data_changed();
            }
            WM_APP_FILES => {}
            WM_APP_AUDIO => {
                app::invalidate_bars();
                control_center::refresh();
                sound_flyout::refresh();
            }
            WM_APP_SEARCH => launcher_window::search_ready(),
            WM_APP_LAUNCHED => launcher_window::launched(),
            WM_APP_SHOTS => {
                recent::refresh();
                app::drain_quick_signals();
            }
            WM_APP_CLIPBOARD => {}
            WM_APP_GAMES => {
                app::invalidate_bars();
                gaming_flyout::refresh();
            }
            WM_APP_SETTINGS => crate::settings_window::refresh_config(),
            WM_APP_TRAY_MENU => app::pump_tray_menu(),
            WM_APP_CAPTURE => {
                if lp.0 != 0 {
                    // SAFETY: the watcher posts `Box::into_raw(Box<CaptureNotification>)` and gives up
                    // ownership; each message is delivered exactly once.
                    let ev = Box::from_raw(lp.0 as *mut CaptureNotification);
                    app::on_capture(*ev);
                }
                return LRESULT(0);
            }
            WM_APP_CARD => app::pump_capture_card(),
            WM_AETHER_FRAME => {
                frame::on_frame(hwnd, wp, lp);
                return LRESULT(0);
            }
            WM_APP_DOCK_DROP => {
                dock::on_drop(hwnd, wp, lp);
                return LRESULT(0);
            }
            WM_APP_SHELL_FLASH => dock::on_shell_flash(lp.0),
            WM_APP_CONTROL_CENTER => control_center::toggle(wp.0 != 0),
            WM_APP_TODAY => today::toggle(),
            WM_APP_APP_MENU => launcher_window::toggle_mode(aether_types::LauncherMode::Apps),
            WM_POWERBROADCAST => {
                match wp.0 as u32 {
                    PBT_POWERSETTINGCHANGE => sys::gaming::invalidate_power_plan_cache(),
                    // Sleep resume: Explorer re-evaluates its taskbar on wake.
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                        schedule_display_recheck();
                        taskbar_ctl::reassert();
                    }
                    _ => {}
                }
                return LRESULT(1);
            }
            WM_SETTINGCHANGE => {
                if wp.0 as u32 == SPI_SETWORKAREA.0 {
                    reach::schedule();
                }
                if wp.0 as u32 == SPI_SETWORKAREA.0 || setting_is_tray_settings(lp) {
                    shell_guard::request_sync();
                }
                if wp.0 as u32 == SPI_SETDESKWALLPAPER.0 {
                    glass::sync(true);
                }
                if wp.0 as u32 == SPI_SETHIGHCONTRAST.0 {
                    app::invalidate_tokens();
                    app::invalidate_bars();
                    dock::repaint();
                    app::invalidate(settings_window::hwnd());
                }
            }
            WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                app::invalidate_tokens();
                app::invalidate_bars();
                dock::repaint();
                app::invalidate(settings_window::hwnd());
            }
            WM_APP_GLASS => glass::on_ready(wp.0),
            WM_APP_DOCK => app::toggle_dock(),
            WM_APP_DOCK_REVEAL if !frame::is_paused() && !settings_window::editing_corners() => dock::show(),
            WM_APP_HUB_MENU => {}
            WM_APP_DOCK_MENU => dock::pump_menu(),
            WM_APP_DOCK_ICONS => dock::drain_icons(),
            WM_APP_LAUNCHER_MENU => launcher_window::pump_menu(),
            WM_APP_LAUNCHER_ICONS => launcher_window::drain_icons(),
            // The Settings window pumps its menu on its own HWND; nothing to do on the bar.
            WM_APP_SETTINGS_MENU => {}
            WM_APP_GAME => {
                let was_game = app::shared().game.lock().active_game.is_some();
                app::refresh_game_focus(GetForegroundWindow());
                if was_game && app::shared().game.lock().active_game.is_none() {
                    // Game exit: Explorer often shows its taskbar when a fullscreen app leaves.
                    taskbar_ctl::reassert();
                }
                app::sync_win_key();
                app::sync_hot_corners();
                app::invalidate_bars();
                gaming_flyout::refresh();
            }
            WM_APP_WIN_START => {
                if wp.0 == win_key::NOTIFY_LAUNCHER_SEARCH {
                    // Win+S -> Spotlight.
                    launcher_window::show("");
                } else {
                    // Bare Win -> App Menu.
                    launcher_window::toggle_mode(aether_types::LauncherMode::Apps);
                }
            }
            WM_APP_ENGINE => {
                launcher_window::engine_updated();
                dock::on_engine_ready();
            }
            WM_APP_POMODORO => app::pomodoro_phase_changed(),
            WM_APP_TASK_DONE => app::drain_results(),
            WM_DISPLAYCHANGE => {
                app::shared().display_changed();
                launcher_window::hide_now();
                dock::hide();
                app::hide_all_popovers();
                with_app(|a| {
                    a.tray_menu.dismiss();
                    a.capture_card.hide_now();
                    a.hub_tooltip.hide();
                });
                osd::hide();
                app::stop_timer(hwnd, app::TIMER_CARD);
                // One slot per display (`MonitorTarget::All`), re-homed / created / destroyed.
                app::reposition_bar();
                glass::sync(true);
                schedule_display_recheck();
                app::refresh_game_focus(GetForegroundWindow());
                app::sync_hot_corners();
                taskbar_ctl::reassert();
                if let Some(m) = sys::shell_hook::register(hwnd.0 as isize) {
                    SHELL_HOOK.set(m);
                }
                dock::on_display_change();
                settings_window::displays_changed();
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            // A frozen host must never block shutdown ("This app is preventing shutdown"): resume
            // before Windows asks every window, not only once the session really ends.
            WM_QUERYENDSESSION => {
                shell_guard::resume_now();
                return LRESULT(1);
            }
            WM_APP_GUARD_EVENT => {
                if let Some((text, ok)) = shell_guard::event_text(wp.0) {
                    app::set_bar_toast(text.into(), ok);
                }
                if wp.0 == shell_guard::EVENT_WATCHDOG {
                    settings_window::refresh_config();
                }
            }
            WM_ENDSESSION if wp.0 != 0 => {
                shell_guard::stop_and_resume();
                app::stop_wm();
                with_app(|a| {
                    a.taskbar.restore_on_exit();
                });
                app::shared().flush_config_now(false);
                with_app(|a| {
                    let _ = a.bar.shared.quick.flush();
                });
                unregister_bars();
            }
            WM_DESTROY => {
                let _ = RemoveClipboardFormatListener(hwnd);
                app::shared().flush_config_now(false);
                unregister_bars();
                osd::hide();
                alt_tab::sync(false);
            shelf::teardown();
                // Extra slot windows go with the controller.
                let extra = with_app(|a| {
                    let _ = a.bar.shared.quick.flush();
                    a.bar.slots.drain(1..).map(|s| s.hwnd).collect::<Vec<_>>()
                })
                .unwrap_or_default();
                for h in extra {
                    let _ = DestroyWindow(h);
                }
                shell_guard::stop_and_resume();
                app::stop_wm();
                confirm_banner::hide();
                with_app(|a| {
                    a.taskbar.restore_on_exit();
                    a.tray_menu.dismiss();
                    a.capture_card.hide_now();
                    a.hub_tooltip.hide();
                    a.hot_corners.pause(hwnd, app::TIMER_HOT_CORNERS);
                    hotkeys::unregister_all(hwnd, &a.bindings);
                    a.tray.remove(hwnd);
                });
                dock::hide();
                #[cfg(debug_assertions)]
                eprintln!(
                    "AetherShell bar: frames {} · clock {} · coalesced {}",
                    frame::stats().frames,
                    app::timer_fires(app::TIMER_CLOCK),
                    app::timer_fires(app::TIMER_COALESCE),
                );
                PostQuitMessage(0);
                return LRESULT(0);
            }
            m if m != 0 && m == SHELL_HOOK.get() => on_shell_hook(wp, lp),
            m if m != 0 && m == TASKBAR_CREATED.get() => {
                // Explorer restarted (or tray mod rebroadcast): remove every slot's prior AppBar
                // registration before ABM_NEW.
                let slots = app::bar_windows();
                slots.iter().for_each(|h| appbar::remove(*h));
                with_app(|a| {
                    a.bar.slots.iter_mut().for_each(|s| s.registered = false);
                    a.tray.show(hwnd);
                });
                schedule_display_recheck();
                // A mode that never applied (logon race: no tray yet) is applied now, not only
                // re-asserted (which does nothing while the controller is still untouched).
                let drifted = with_app(|a| a.taskbar.current_mode()).is_some_and(|m| m != app::config().desktop.taskbar_mode);
                if drifted {
                    app::sync_taskbar();
                    app::sync_shell_guard();
                } else {
                    taskbar_ctl::reassert();
                }
                if let Some(m) = sys::shell_hook::register(hwnd.0 as isize) {
                    SHELL_HOOK.set(m);
                }
                dock::on_display_change();
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_settings_change_is_matched_case_insensitively_and_bounded() {
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        for (text, want) in [("TraySettings", true), ("traysettings", true), ("Policy", false), ("", false)] {
            let w = wide(text);
            assert_eq!(setting_is_tray_settings(LPARAM(w.as_ptr() as isize)), want, "{text}");
        }
        assert!(!setting_is_tray_settings(LPARAM(0)));
        // Longer than the 64-unit bound: never matched, never read past it.
        let long = wide(&"x".repeat(80));
        assert!(!setting_is_tray_settings(LPARAM(long.as_ptr() as isize)));
        assert!(!is_tray_settings(&[0xD800]), "lone surrogate");
    }
}
