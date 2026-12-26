//! Dock window model, live group reconciliation, and pin state.

use super::*;

// ---- Window model ----------------------------------------------------------------------------

/// Installs (or removes) the persistent WinEvent hooks feeding the window model.
pub(in crate::dock) fn sync_hooks(on: bool) {
    if !primary() { return; }
    with_dock(|s| {
        if on && s.hooks.is_empty() {
            let ranges = [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_SYSTEM_CAPTURESTART, EVENT_SYSTEM_CAPTUREEND),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            ];
            for (a, b) in ranges {
                // SAFETY: out-of-context hooks delivered on this (UI) thread; removed below.
                let h = unsafe { SetWinEventHook(a, b, None, Some(win_event_proc), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
                if !h.is_invalid() {
                    s.hooks.push(h);
                }
            }
            // SAFETY: repeating timer on the own Dock window; killed below.
            unsafe {
                SetTimer(Some(s.hwnd), TIMER_SOUND, activity::POLL_MS, None);
            }
        } else if !on {
            app::stop_timer(s.hwnd, TIMER_SOUND);
            activity::clear();
            for h in s.hooks.drain(..) {
                // SAFETY: balances SetWinEventHook.
                unsafe {
                    let _ = UnhookWinEvent(h);
                }
            }
        }
    });
}

unsafe extern "system" fn win_event_proc(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _thread: u32, _time: u32) {
    let dock = DOCK_HWND.load(Ordering::Acquire);
    if dock == 0 {
        return;
    }
    let target = HWND(dock as *mut _);
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            let _ = PostMessageW(Some(target), WM_APP_DOCK_EVENT, WPARAM(EV_FOREGROUND), LPARAM(hwnd.0 as isize));
        }
        EVENT_SYSTEM_CAPTURESTART => {
            if is_visible() {
                let _ = PostMessageW(Some(target), WM_APP_DOCK_EVENT, WPARAM(EV_CAPTURE), LPARAM(0));
            }
        }
        EVENT_SYSTEM_CAPTUREEND => {}
        _ => {
            if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
                return;
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if style & WS_CHILD.0 != 0 {
                return;
            }
            // Tooltips, menus and owned popups come and go constantly and are never Dock apps.
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let app_window = ex & WS_EX_APPWINDOW.0 != 0;
            let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
            let visible_owner = !owner.is_invalid() && IsWindowVisible(owner).as_bool();
            if event != EVENT_OBJECT_DESTROY && !app_window && (ex & WS_EX_TOOLWINDOW.0 != 0 || visible_owner) {
                return;
            }
            if event == EVENT_OBJECT_NAMECHANGE && !IsWindowVisible(hwnd).as_bool() {
                return;
            }
            if !EVENT_PENDING.swap(true, Ordering::AcqRel) && PostMessageW(Some(target), WM_APP_DOCK_EVENT, WPARAM(EV_WINDOWS), LPARAM(0)).is_err() {
                EVENT_PENDING.store(false, Ordering::Release);
            }
        }
    }
}

type GetAumidFn = unsafe extern "system" fn(HANDLE, *mut u32, PWSTR) -> i32;

pub(in crate::dock) fn aumid_fn() -> Option<GetAumidFn> {
    static F: OnceLock<Option<usize>> = OnceLock::new();
    let raw = *F.get_or_init(|| {
        // SAFETY: kernel32 stays loaded for the process lifetime.
        unsafe { GetModuleHandleW(w!("kernel32.dll")).ok().and_then(|m| GetProcAddress(m, s!("GetApplicationUserModelId"))).map(|p| p as usize) }
    });
    // SAFETY: the export has exactly this signature.
    raw.map(|p| unsafe { std::mem::transmute::<usize, GetAumidFn>(p) })
}

pub(crate) fn query_exe(pid: u32) -> Option<String> {
    // SAFETY: transient handle closed before returning.
    let direct = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok().and_then(|h| {
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
        })
    };
    // Handle-free fallback (NtQuerySystemInformation(88) + QueryDosDeviceW) for anti-cheat / PPL / elevated apps.
    direct.or_else(|| aether_system::app_identity::image_path_no_handle(pid))
}

pub(in crate::dock) fn query_aumid(pid: u32) -> Option<String> {
    let f = aumid_fn()?;
    // SAFETY: transient process handle with a stack UTF-16 buffer.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 130];
        let mut len = buf.len() as u32;
        let rc = f(h, &mut len, PWSTR(buf.as_mut_ptr()));
        let _ = CloseHandle(h);
        (rc == 0 && len > 1).then(|| String::from_utf16_lossy(&buf[..(len - 1) as usize]))
    }
}

pub(in crate::dock) fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: fixed buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Classes that are never Dock apps (shell surfaces and our own windows).
pub fn is_excluded_class(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow" | "AetherShellBar" | "AetherShellHub" | "AetherShellLauncher" | "AetherShellDock"
    )
}

/// Worker-side enumeration: Alt-Tab windows (`windows_ctl` resolves the hosted app pid of
/// ApplicationFrameHost frames) with their exe and AUMID (per-window `SHGetPropertyStoreForWindow`
/// first so PWAs / Chrome profiles stay distinct, then per-process AUMID). Z-order, topmost first.
pub(in crate::dock) fn enumerate_windows() -> Vec<DockAppItem> {
    web::learn(&app::config().dock.pin_apps);
    windows_ctl::top_level_windows()
        .into_iter()
        .filter_map(|w| {
            let h = HWND(w.hwnd as *mut _);
            let cls = class_of(h);
            if is_excluded_class(&cls) || w.title.trim() == "Program Manager" {
                return None;
            }
            let exe_path = query_exe(w.pid).unwrap_or_default();
            let aumid = aether_system::app_identity::window_aumid(h)
                .map(|s| s.to_string())
                .or_else(|| query_aumid(w.pid));
            // Standalone AetherShell role windows (separate processes) get distinct Dock tiles.
            let (app_id, display_name) = match cls.as_str() {
                "AetherExplorer" => ("aether:files".to_string(), "Aether Files".to_string()),
                "AetherPhotos" => ("aether:photos".to_string(), "Aether Photos".to_string()),
                "AetherVideo" => ("aether:video".to_string(), "Aether Video".to_string()),
                _ => (String::new(), String::new()),
            };
            let mut item = DockAppItem {
                hwnd: w.hwnd,
                pid: w.pid,
                exe_path,
                aumid,
                title: w.title,
                is_active: false,
                is_minimized: w.minimized,
                is_cloaked: false,
                app_id,
                display_name,
                ..DockAppItem::default()
            };
            web::identify(&mut item);
            Some(item)
        })
        .collect()
}

/// This desktop's app groups, for native proofs.
#[cfg(test)]
pub(in crate::dock) fn live_groups(dock: &aether_types::DockConfig) -> Vec<DockGroup> {
    configured_groups(dock, mru_sorted(enumerate_windows()), &[])
}

/// Triggers a debounced Dock window re-enumeration (used by SHELLHOOK and preview close/minimize).
pub fn notify_windows_changed() {
    let dock = DOCK_HWND.load(Ordering::Acquire);
    if dock == 0 {
        return;
    }
    if !EVENT_PENDING.swap(true, Ordering::AcqRel) {
        // SAFETY: posting to own Dock window.
        if unsafe { PostMessageW(Some(HWND(dock as *mut _)), WM_APP_DOCK_EVENT, WPARAM(EV_WINDOWS), LPARAM(0)) }.is_err() {
            EVENT_PENDING.store(false, Ordering::Release);
        }
    }
}

/// A window changed its title: refresh names, unread counts and open window lists soon.
pub fn notify_titles_changed() {
    let dock = DOCK_HWND.load(Ordering::Acquire);
    if dock == 0 || TITLES_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: posting to own Dock window.
    if unsafe { PostMessageW(Some(HWND(dock as *mut _)), WM_APP_DOCK_EVENT, WPARAM(EV_TITLES), LPARAM(0)) }.is_err() {
        TITLES_PENDING.store(false, Ordering::Release);
    }
}

/// Forwards a SHELLHOOK activation event to the Dock.
pub fn notify_foreground(raw: isize) {
    let dock = DOCK_HWND.load(Ordering::Acquire);
    if dock == 0 || raw == 0 {
        return;
    }
    // SAFETY: posting to own Dock window.
    unsafe {
        let _ = PostMessageW(Some(HWND(dock as *mut _)), WM_APP_DOCK_EVENT, WPARAM(EV_FOREGROUND), LPARAM(raw));
    }
}

/// Called on `WM_APP_ENGINE`: invalidates cached stem/monogram names so Dock tiles pick up clean
/// Start Menu / app-index display names once indexing completes.
pub fn on_engine_ready() {
    dock_icons::clear_resolved_names();
    each(|| {
        with_dock(|s| s.paint_cache.full = true);
    });
    if is_visible() {
        request_windows();
    }
}

/// Queues one enumeration on the worker (coalesced with a dirty rerun latch so no event is lost).
pub(in crate::dock) fn request_windows() {
    let hwnd = DOCK_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    if WINDOWS_PENDING.swap(true, Ordering::AcqRel) {
        WINDOWS_DIRTY.store(true, Ordering::Release);
        return;
    }
    let queued = app::shared().run_quiet(move || {
        loop {
            WINDOWS_DIRTY.store(false, Ordering::Release);
            let items = enumerate_windows();
            *window_cache().lock() = Some(items);
            // SAFETY: posting to the Dock window (a stale handle just fails).
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_DOCK_WINDOWS, WPARAM(0), LPARAM(0));
            }
            if !WINDOWS_DIRTY.swap(false, Ordering::AcqRel) {
                WINDOWS_PENDING.store(false, Ordering::Release);
                // Re-check once after releasing PENDING in case a dirty signal raced right before store.
                if !WINDOWS_DIRTY.swap(false, Ordering::AcqRel) || WINDOWS_PENDING.swap(true, Ordering::AcqRel) {
                    break;
                }
            }
        }
        Ok(())
    });
    if !queued {
        WINDOWS_PENDING.store(false, Ordering::Release);
    }
}

/// Sorts `windows` most-recently-used first with the Dock's MRU (shared with the Win+W picker);
/// windows never activated keep their Z-order behind the known ones.
pub(crate) fn sort_by_mru(windows: &mut [windows_ctl::TopWindow]) {
    MRU.with(|m| m.borrow().sort(windows));
}

/// App name of `pid` for the window picker: the exe stem, never a path.
pub(crate) fn app_name_of(pid: u32) -> String {
    query_exe(pid)
        .and_then(|p| std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// Orders windows most-recently-used first and marks the foreground one active.
pub(in crate::dock) fn mru_sorted(mut items: Vec<DockAppItem>) -> Vec<DockAppItem> {
    // SAFETY: stateless query.
    let fg = unsafe { GetForegroundWindow() };
    let fg_root = if fg.is_invalid() { 0 } else { active_root(fg).0 as isize };
    MRU.with(|m| {
        let mut m = m.borrow_mut();
        let live: Vec<isize> = items.iter().map(|w| w.hwnd).collect();
        m.retain_live(&live);
        // Unknown windows enter in Z-order behind the known ones.
        for w in items.iter().rev() {
            if m.rank(w.hwnd).is_none() {
                let known: Vec<isize> = m.iter().collect();
                m.touch(w.hwnd);
                for k in known.into_iter().rev() {
                    m.touch(k);
                }
            }
        }
        items.sort_by_key(|w| m.rank(w.hwnd).unwrap_or(usize::MAX));
    });
    for w in &mut items {
        w.is_active = w.hwnd == fg.0 as isize || w.hwnd == fg_root;
    }
    items
}

pub(in crate::dock) fn apply_names(groups: &mut [DockGroup]) {
    for g in groups {
        if let Some(n) = dock_icons::resolved_name(g.ident()) {
            g.display_name = n;
        }
    }
}

pub(in crate::dock) fn on_windows_ready() {
    let Some(items) = window_cache().lock().clone() else { return };
    let cfg = app::config();
    let items = mru_sorted(items);
    let now = Instant::now();
    let changed = with_dock(|s| {
        let groups = {
            let mut g = configured_groups(&cfg.dock, items, &s.open_order);
            s.sync_open_order(&g);
            apply_names(&mut g);
            g
        };
        let seen = std::mem::replace(&mut s.web_seen, web::changes());
        let changed = groups != *s.groups || seen != s.web_seen;
        s.groups = Arc::new(groups);
        let running: Vec<String> = s.groups.iter().filter(|g| g.is_running()).map(|g| g.identity()).collect();
        let settled = s.launching.settle(|id| running.iter().any(|r| r == id), now);
        s.flash.retain(|k| s.groups.iter().any(|g| g.key() == *k && g.is_running()));
        let ring = sync_rings(s);
        let marks = sync_activity(s, cfg.dock.activity);
        (changed || settled, ring || marks)
    });
    let Some((changed, moving)) = changed else { return };
    if primary() {
        look_at_web_apps();
    }
    if !is_visible() {
        return;
    }
    if changed {
        relayout();
        paint();
        if let Some(k) = stacks::open_app() {
            stacks::refresh_windows(k);
        }
    } else if moving {
        paint();
    }
    if changed || moving {
        request_frames();
    }
}

/// Unread counts and sound marks for the current groups; `true` when one changed.
pub(in crate::dock) fn sync_activity(s: &mut DockState, on: bool) -> bool {
    let (mut unread, mut sound) = (HashMap::new(), HashMap::new());
    if on {
        let playing = activity::sounds();
        for g in s.groups.iter().filter(|g| g.is_running()) {
            let n = activity::group_unread(g);
            if n > 0 {
                unread.insert(g.key(), n);
            }
            if let Some(v) = activity::sound_of(g, &s.groups, &playing) {
                sound.insert(g.key(), v);
            }
        }
    }
    let changed = unread != s.unread || sound != s.sound;
    (s.unread, s.sound) = (unread, sound);
    changed
}

/// Whether a poll is worth its cost: a Dock is on screen and no game is running.
pub(in crate::dock) fn watched() -> bool {
    hosts().iter().any(|h| h.state.try_borrow().is_ok_and(|s| s.visible && !s.fs_hidden)) && app::shared().game.lock().active_game.is_none()
}

/// Asks which apps play sound, unless nobody could see the answer.
pub(in crate::dock) fn poll_sound() {
    if app::config().dock.activity && watched() {
        activity::poll(HWND(DOCK_HWND.load(Ordering::Acquire) as *mut _));
    }
}

pub(in crate::dock) fn open_sites(groups: &[DockGroup]) -> Vec<web::Open> {
    let one = |g: &DockGroup| {
        let w = g.windows.first()?;
        Some(web::Open { site: g.site.as_deref()?.to_string(), hwnd: w.hwnd, exe: w.exe_path.clone(), unread: activity::group_unread(g) > 0 })
    };
    groups.iter().filter_map(one).collect()
}

/// Fetches the icons open web apps show in their windows. A page sets it some time after its
/// window opens and Windows does not announce it, so this repeats while such an app is open.
pub(in crate::dock) fn look_at_web_apps() {
    if !watched() {
        return;
    }
    let windows = with_dock(|s| open_sites(&s.groups)).unwrap_or_default();
    if windows.is_empty() {
        return;
    }
    let dock = DOCK_HWND.load(Ordering::Acquire);
    app::shared().run_quiet(move || {
        if web::look(&windows) {
            app::post(HWND(dock as *mut _), WM_DOCK_WINDOWS);
        }
        Ok(())
    });
}

/// Points every app tile's ring at its state; `true` when one starts or stops turning.
pub(in crate::dock) fn sync_rings(s: &mut DockState) -> bool {
    let on: Vec<(TileKey, f32)> = s.groups.iter().map(|g| (g.key(), f32::from(u8::from(ring_state(s, g.key()).is_some_and(|r| r.1))))).collect();
    let mut moved = false;
    for (k, on) in on {
        moved |= (s.motion.get((k, CH_RING)) - on).abs() > 0.01;
        s.motion.to((k, CH_RING), on, preset::HOVER);
    }
    moved
}

/// Whether the active app's ring may turn now: somebody can see it and nothing needs the CPU more.
pub(in crate::dock) fn ring_turns(s: &DockState) -> bool {
    s.visible
        && !s.fs_hidden
        && s.motion.enabled
        && s.groups.iter().any(|g| ring_state(s, g.key()).is_some_and(|r| r.1))
        && app::shared().game.lock().active_game.is_none()
        && !aether_system::notify_state::battery_saver()
}

/// Starts or rests the turning ring; called after every paint, since each of its reasons to change
/// also repaints the Dock.
pub(in crate::dock) fn sync_ring_timer() {
    let hwnd = dock_hwnd();
    if let Some((want, on)) = with_dock(|s| {
        let want = ring_turns(s);
        let on = s.turning.is_some();
        if want != on {
            s.turning = want.then(Instant::now);
        }
        (want, on)
    }) {
        if want && !on {
            frame::arm_timer(hwnd, TIMER_RING, ring::STEP.as_millis() as u32, None);
        } else if on && !want {
            frame::disarm_timer(hwnd, TIMER_RING);
        }
    }
}

/// `TIMER_RING`: the colours move on by the time that passed.
pub(in crate::dock) fn on_ring_step() {
    let turned = with_dock(|s| {
        let now = Instant::now();
        let Some(last) = s.turning.filter(|_| ring_turns(s)) else { return false };
        // After a pause (locked screen, busy PC) it goes on from where it was.
        s.turned += (now - last).min(ring::STEP * 3);
        s.turning = Some(now);
        true
    });
    match turned {
        // Paced frames paint anyway.
        Some(true) if host().frames.get() => {}
        Some(true) if turn_ring() => {}
        Some(true) => paint(),
        Some(false) => sync_ring_timer(),
        None => {}
    }
}

/// Swaps the turning ring's pixels in the frame on screen; `false` when a full paint is due.
pub(in crate::dock) fn turn_ring() -> bool {
    let hwnd = dock_hwnd();
    app::with_app(|a| {
        with_dock(|s| {
            let Some(g) = s.geom.clone().filter(|_| !s.paint_cache.full) else { return false };
            let (pos, alpha) = (Some(s.origin), s.reveal.alpha());
            if s.split.is_none() {
                let slot = s.drawn.iter().find_map(|c| if let Cmd::BitmapLive { slot, .. } = c { Some(*slot) } else { None });
                let tokens = app::tokens();
                let frame = Frame { pos, alpha, ..Frame::new(g.phys.0, g.phys.1, g.dpi, &tokens, &s.drawn) };
                s.split = slot.zip(s.layered.split_live(a.gfx.ui(), &frame));
            }
            let Some((slot, split)) = &s.split else { return false };
            let Some(px) = s.rings.turn(*slot, ring::offset_at(s.turned)) else { return false };
            s.layered.patch(hwnd, split, &px, pos, alpha)
        })
        .unwrap_or(false)
    })
    .unwrap_or(false)
}

/// Pinned apps plus every live window: `cached` (fresh enumeration) when present, else the
/// windows the current groups already know. Pure.
#[cfg(test)]
pub(in crate::dock) fn merged_groups(pins: &[String], cached: Option<Vec<DockAppItem>>, current: &[DockGroup]) -> Vec<DockGroup> {
    let running = cached.unwrap_or_else(|| current.iter().flat_map(|g| g.windows.clone()).collect());
    build_groups(pins, running)
}

/// The app window a foreground `fg` belongs to. GA_ROOTOWNER so a modal dialog keeps its app
/// active (a re-enumeration used GA_ROOT and dropped it, so the next click activated instead of
/// minimizing).
pub(crate) fn active_root(fg: HWND) -> HWND {
    // SAFETY: stateless queries.
    unsafe {
        let ro = GetAncestor(fg, GA_ROOTOWNER);
        if !ro.is_invalid() {
            return ro;
        }
        let r = GetAncestor(fg, GA_ROOT);
        if r.is_invalid() { fg } else { r }
    }
}

/// Foreground changed: MRU, active indicators, popover (B8), fullscreen concealment (B5) and the
/// keyboard session.
pub(in crate::dock) fn on_foreground(fg: HWND) {
    if fg.is_invalid() {
        return;
    }
    let root = active_root(fg);
    let raw = root.0 as isize;
    let own = app::fg_class(fg, dock_hwnd());
    if own.class == autohide::FgClass::Foreign {
        MRU.with(|m| m.borrow_mut().touch(raw));
        if stacks::popover_open() && fg != stacks::pop_hwnd() {
            stacks::close(true);
        }
        if input::kb_active() {
            input::end_session(false);
        }
    }
    let changed = with_dock(|s| {
        let mut changed = false;
        for g in Arc::make_mut(&mut s.groups).iter_mut() {
            let mut has = false;
            for w in &mut g.windows {
                let a = w.hwnd == raw;
                changed |= w.is_active != a;
                w.is_active = a;
                has |= a;
            }
            if has {
                if let Some(i) = g.windows.iter().position(|w| w.is_active) {
                    let w = g.windows.remove(i);
                    g.windows.insert(0, w);
                }
                let k = g.key();
                s.flash.retain(|f| *f != k);
            }
        }
        let known = s.groups.iter().any(|g| g.windows.iter().any(|w| w.hwnd == raw));
        let ring = sync_rings(s);
        (changed || ring, known)
    });
    let (changed, known) = changed.unwrap_or((false, true));
    if primary() {
        let hwnd = dock_hwnd();
        if follow_target(root).is_some() {
            // SAFETY: one-shot timer on the own Dock window; a new focus change restarts it.
            unsafe {
                SetTimer(Some(hwnd), TIMER_FOLLOW, FOLLOW_MS, None);
            }
        } else {
            app::stop_timer(hwnd, TIMER_FOLLOW);
        }
    }
    if changed && is_visible() {
        paint();
        request_frames();
    }
    // A window the Dock has never seen (a new unpinned app): enumerate so its tile appears.
    if primary() && !known && own.class == autohide::FgClass::Foreign {
        request_windows();
    }
    check_fullscreen(root);
}

/// Display the visible Dock should follow `root` to. The desktop, the taskbar, our own windows and
/// fullscreen apps never pull it over.
pub(in crate::dock) fn follow_target(root: HWND) -> Option<Monitor> {
    if !placement::follows_focus(&app::config().dock)
        || !is_visible()
        || is_excluded_class(&class_of(root))
        || app::fg_class(root, dock_hwnd()).class != autohide::FgClass::Foreign
    {
        return None;
    }
    let target = monitor_for_window(root)?;
    let here = with_dock(|s| s.monitor.name == target.name).unwrap_or(true);
    (!here && !fullscreen_on(root, target.rect)).then_some(target)
}

/// Moves the Dock in one step: release the old strip, hide, then show on the new display. Waits
/// while the user works with the Dock.
pub(in crate::dock) fn on_follow_timer() {
    let hwnd = dock_hwnd();
    app::stop_timer(hwnd, TIMER_FOLLOW);
    // SAFETY: foreground window query only.
    let Some(target) = follow_target(active_root(unsafe { GetForegroundWindow() })) else { return };
    let busy = host().keyboard.get()
        || with_dock(|s| s.menu_open || s.pop.open.is_some() || s.holds != 0 || s.drag.is_some() || s.pressed.is_some()) != Some(false);
    if busy {
        // SAFETY: one-shot timer on the own Dock window.
        unsafe {
            SetTimer(Some(hwnd), TIMER_FOLLOW, FOLLOW_MS, None);
        }
        return;
    }
    hide_local();
    conceal();
    show_on(target);
}

/// B5: a fullscreen foreground app on the Dock's monitor conceals the Dock (no config change).
pub(in crate::dock) fn check_fullscreen(fg: HWND) {
    let Some((visible, mon, hidden, locked)) = with_dock(|s| (s.visible, s.monitor.clone(), s.fs_hidden, s.policy.locked)) else { return };
    if !visible {
        return;
    }
    let full = fullscreen_on(fg, mon.rect);
    if full && !locked {
        // Auto-hide has no ABN_FULLSCREENAPP to undo a concealment, and a concealed-but-visible
        // Dock blocked the edge reveal and `show` until the next foreground change. Hide for real.
        hide_local();
        conceal();
        with_dock(|s| s.fs_hidden = false);
        return;
    }
    if full != hidden {
        set_fullscreen_hidden(full);
    }
}

pub(crate) fn fullscreen_on(fg: HWND, rect: RECT) -> bool {
    let class = class_of(fg);
    let mut rc = RECT::default();
    // SAFETY: stateless window-rect query.
    let covers = !is_excluded_class(&class)
        && app::fg_class(fg, dock_hwnd()).class == autohide::FgClass::Foreign
        && unsafe { GetWindowRect(fg, &mut rc) }.is_ok()
        && rc.left <= rect.left && rc.top <= rect.top && rc.right >= rect.right && rc.bottom >= rect.bottom;
    // SAFETY: stateless style queries.
    covers && unsafe { fullscreen_frame(GetWindowLongW(fg, GWL_STYLE) as u32, IsZoomed(fg).as_bool()) }
}

/// For a window covering the monitor: fullscreen unless it is an ordinary maximized window. Those
/// spill past the monitor edge and keep a caption or a sizing frame (frameless Electron / CEF apps
/// drop only the caption), so they must not hide the Dock or block the hot corners.
pub(in crate::dock) fn fullscreen_frame(style: u32, zoomed: bool) -> bool {
    let framed = style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0;
    !(zoomed && framed)
}

pub(in crate::dock) fn set_fullscreen_hidden(on: bool) {
    let hwnd = dock_hwnd();
    let changed = with_dock(|s| {
        let c = s.fs_hidden != on && s.visible;
        s.fs_hidden = on;
        c
    })
    .unwrap_or(false);
    if !changed || hwnd.is_invalid() {
        return;
    }
    if on {
        stacks::close(true);
        dismiss_menu();
        // SAFETY: own Dock window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    } else {
        with_dock(|s| s.paint_cache.full = true);
        paint();
        // SAFETY: own Dock window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
}
