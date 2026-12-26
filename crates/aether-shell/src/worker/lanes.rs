//! Service lane ticks and game/AI/network/files handlers.

use super::*;

// ---- Lane ticks ----------------------------------------------------------------------------

/// Mixer equality ignoring the live meters, which the UI samples on its own timer.
fn without_peaks(m: &AudioMixerSnapshot) -> AudioMixerSnapshot {
    let mut m = m.clone();
    m.outputs.iter_mut().chain(&mut m.inputs).for_each(|d| d.peak = 0.0);
    m.sessions.iter_mut().for_each(|s| s.peak = 0.0);
    m
}

pub(super) fn audio_tick(mixer: &mut AudioMixer, s: &Arc<Shared>) -> Option<Duration> {
    let sound = s.sound_is_open();
    let visible = s.hub_is(HubTab::Audio) || sound;
    // The Control Center's Sound group shows devices and per-app volumes, without meters.
    let cc = s.cc_is_open();
    let mut changed = false;
    let mut peaks_moved = false;
    let summary = if visible || cc {
        let snap = mixer.snapshot();
        let summary = snap.default_output.clone();
        let mut slot = s.mixer.lock();
        changed = without_peaks(&slot) != without_peaks(&snap);
        if sound {
            peaks_moved = *slot.as_ref() != snap;
        }
        *slot = Arc::new(snap);
        summary
    } else {
        get_audio()
    };
    {
        let mut snap = s.snapshot.lock();
        let a = &snap.audio;
        if (a.volume_pct, a.muted) != (summary.volume_pct, summary.muted)
            || (a.device_name != summary.device_name && !summary.device_name.is_empty())
        {
            Arc::make_mut(&mut *snap).audio = summary;
            changed = true;
        }
    }
    if changed {
        s.post(WM_APP_AUDIO);
        if cc {
            s.notify_cc();
        }
    }
    if sound && (changed || peaks_moved) {
        s.notify_pop(POP_DATA_SOUND);
    }
    if visible {
        Some(METER_EVERY)
    } else {
        cc.then_some(CC_AUDIO_EVERY)
    }
}

/// Never infer a game's identity from its display name or a placement hint. Shared
/// launchers and shortcuts with their own arguments keep their Windows behavior.
pub(super) fn game_target<'a>(
    games: &'a [DiscoveredGame], cfg: &aether_types::GamingConfig, target: &str,
) -> Option<&'a DiscoveredGame> {
    let t = target.trim().trim_matches('"');
    if t.is_empty() {
        return None;
    }
    if let Some(game) = games.iter().find(|g| {
        g.id.eq_ignore_ascii_case(t) || g.exe_path.eq_ignore_ascii_case(t) || g.launch_uri.eq_ignore_ascii_case(t)
    }) {
        return Some(game);
    }
    only_game_of(games, t).filter(|g| g.starts_direct(cfg) && g.elevation(cfg) == aether_types::GameElevation::Task)
}

/// `exe` is the launcher of `g`.
pub(super) fn is_launcher_of(g: &DiscoveredGame, exe: &str) -> bool {
    if g.launcher_exe.is_empty() {
        return false;
    }
    if g.launcher_exe.eq_ignore_ascii_case(exe) {
        return true;
    }
    // Perfect World installs the same launcher in the root (Start menu)
    // and region directory (desktop). Only match these two exact paths.
    if g.launcher != aether_types::GameLauncherKind::PerfectWorld {
        return false;
    }
    let Some(file) = std::path::Path::new(&g.launcher_exe).file_name() else { return false };
    [&g.install_dir, &g.working_dir].iter().any(|dir| {
        !dir.is_empty() && std::path::Path::new(dir).join(file).to_string_lossy().eq_ignore_ascii_case(exe)
    })
}

/// The game started by launcher `exe`, unless that launcher serves several games.
pub(super) fn only_game_of<'a>(games: &'a [DiscoveredGame], exe: &str) -> Option<&'a DiscoveredGame> {
    let mut of = games.iter().filter(|g| is_launcher_of(g, exe));
    of.next().filter(|_| of.next().is_none())
}

/// Game behind a Dock tile or app row that stands for program `exe`: the game itself, a program
/// in its folder, or its launcher when `launcher` is set (a pin, not an open launcher window).
pub(super) fn game_of<'a>(games: &'a [DiscoveredGame], exe: &str, launcher: bool) -> Option<&'a DiscoveredGame> {
    let exe = exe.trim().trim_matches('"');
    if exe.is_empty() {
        return None;
    }
    if let Some(g) = games.iter().find(|g| g.exe_path.eq_ignore_ascii_case(exe)) {
        return Some(g);
    }
    let low = exe.to_ascii_lowercase();
    if low.rsplit('\\').next().is_some_and(|f| f.contains("launcher")) {
        return only_game_of(games, exe).filter(|_| launcher);
    }
    games.iter().find(|g| {
        let dir = g.install_dir.trim_end_matches('\\').to_ascii_lowercase();
        !dir.is_empty() && low.strip_prefix(&dir).is_some_and(|rest| rest.starts_with('\\'))
    })
}

/// Menu rows for the game behind an app row or Dock tile, empty for other apps: `opened` is the
/// path a click starts (a shortcut is looked into), `windows` the programs of its open windows.
/// Only looks at games already found.
pub(crate) fn game_choices(s: &Shared, opened: Option<&str>, windows: &[&str]) -> Vec<(String, LauncherAction)> {
    let games = s.game_state.lock().clone();
    if games.discovered.is_empty() {
        return Vec::new();
    }
    let path = opened.unwrap_or_default().trim().trim_matches('"');
    let (program, args) = if path.to_ascii_lowercase().ends_with(".lnk") {
        aether_launcher::indexer::resolve_lnk(std::path::Path::new(path)).unwrap_or_default()
    } else {
        (path.to_string(), None)
    };
    let gaming = s.config.lock().gaming.clone();
    choices_for(&games.discovered, &gaming, (&program, args.as_deref().unwrap_or_default()), windows)
}

pub(super) fn choices_for(
    games: &[DiscoveredGame], cfg: &aether_types::GamingConfig, (program, args): (&str, &str), windows: &[&str],
) -> Vec<(String, LauncherAction)> {
    // A shared launcher is told its game: `--game=hk4e_global`.
    let named = || {
        let biz = args.split_whitespace().find_map(|a| a.strip_prefix("--game="))?;
        games.iter().find(|g| is_launcher_of(g, program) && g.id.strip_prefix("hoyoplay:") == Some(biz))
    };
    let game = windows.iter().find_map(|w| game_of(games, w, false)).or_else(named).or_else(|| game_of(games, program, true));
    let Some(g) = game else { return Vec::new() };
    // A click that already opens the launcher only lacks the direct start, unless the click is
    // redirected to the approved game (see `game_target`).
    let redirected = args.trim().is_empty() && game_target(games, cfg, program).is_some();
    if is_launcher_of(g, program) && g.starts_direct(cfg) && !redirected {
        return vec![aether_launcher::direct_choice(g)];
    }
    aether_launcher::game_choices(g, cfg)
}

/// [`game_choices`] of the game a [`LauncherAction::LaunchGame`] target stands for.
pub(crate) fn game_choices_of_target(s: &Arc<Shared>, target: &str) -> Vec<(String, LauncherAction)> {
    let game = find_discovered_game(s, target);
    game.map(|g| aether_launcher::game_choices(&g, &s.config.lock().gaming)).unwrap_or_default()
}

/// Performs a [`aether_launcher::GameCommand`]; `None` when `cmd` is something else. Not for the
/// UI thread. An opened window is its own confirmation, so only notices carry text.
pub(crate) fn run_game_command(s: &Arc<Shared>, cmd: &str) -> Option<Result<String, String>> {
    use aether_launcher::GameCommand as G;
    let (cmd, id, _) = G::parse(cmd)?;
    let Some(g) = find_discovered_game(s, id) else {
        return Some(Err("That game is no longer installed".into()));
    };
    let set_default = |direct: bool| {
        crate::app::edit_config(|c| {
            c.gaming.direct_launch_overrides.insert(g.id.clone(), direct);
        });
    };
    Some(match cmd {
        G::Launcher => aether_games::open_launcher(&g).map(|()| {
            s.record_app_use(g.name.clone(), 2);
            String::new()
        }),
        G::Direct => {
            let plan = aether_games::plan_direct(&g, &s.config.lock().gaming);
            aether_games::execute(&plan).map(|m| {
                s.record_app_use(g.name.clone(), 2);
                if m.contains("opened its launcher") { m } else { String::new() }
            })
        }
        G::AlwaysLauncher => {
            set_default(false);
            Ok(match g.launcher_route() {
                Some(aether_types::GameLauncher::Program(_)) => format!("{} now opens its launcher", g.name),
                _ => format!("{} now starts with {}", g.name, g.launcher.label()),
            })
        }
        G::AlwaysDirect => {
            set_default(true);
            Ok(format!("{} now starts without its launcher", g.name))
        }
    })
}

pub(super) fn find_discovered_game(s: &Arc<Shared>, target: &str) -> Option<DiscoveredGame> {
    let games = s.game_state.lock().clone();
    let cfg = s.config.lock().clone();
    game_target(&games.discovered, &cfg.gaming, target).cloned()
}

/// Called off the UI thread by the Dock, layout runner and application search.
/// Only redirect ordinary application shortcuts to previously approved game tasks, and the
/// executable of a game the user wants opened through its launcher.
pub(crate) fn approved_game_plan(s: &Arc<Shared>, path: &str) -> Option<aether_games::LaunchPlan> {
    let cfg = s.config.lock().clone();
    let by_launcher = |g: &DiscoveredGame| cfg.gaming.direct_launch_overrides.get(&g.id) == Some(&false);
    if cfg.gaming.elevated_game_tasks.is_empty() && cfg.gaming.direct_launch_overrides.values().all(|direct| *direct) {
        return None;
    }
    let path = path.trim().trim_matches('"');
    let resolved;
    let target = if path.to_ascii_lowercase().ends_with(".lnk") {
        let (exe, args) = aether_launcher::indexer::resolve_lnk(std::path::Path::new(path))?;
        if args.is_some_and(|a| !a.trim().is_empty()) {
            return None;
        }
        resolved = exe;
        resolved.as_str()
    } else {
        path
    };
    let games = s.game_state.lock().clone();
    // A pin can be clicked before Spotlight has ever been opened. Discovery
    // normally runs on first search, so hydrate on this worker for cold starts.
    let cold;
    let library = if games.discovered.is_empty() {
        // Avoid scanning the game library for unrelated apps during a game.
        let dir = std::path::Path::new(target).parent()?;
        if !dir.is_absolute() || !cfg.gaming.elevated_game_tasks.iter().any(|task| {
            std::path::Path::new(&task.exe_path).ancestors()
                .any(|p| p.to_string_lossy().eq_ignore_ascii_case(&dir.to_string_lossy()))
        }) {
            return None;
        }
        cold = aether_games::discover_games(&cfg.gaming);
        &cold
    } else {
        &games.discovered
    };
    let game = game_target(library, &cfg.gaming, target)?;
    let plan = aether_games::plan_launch(game, &cfg.gaming);
    (plan.task.is_some() || by_launcher(game)).then_some(plan)
}

/// Starts `g` through its launch plan: the game process itself (never its developer launcher,
/// unless the game can't start, which the returned status line says).
fn launch_game_direct(s: &Arc<Shared>, g: &DiscoveredGame) -> Result<String, String> {
    let plan = aether_games::plan_launch(g, &s.config.lock().gaming);
    let res = aether_games::execute(&plan);
    if res.is_ok() {
        s.record_app_use(g.name.clone(), 2);
    }
    res
}

pub(super) fn execute_host_launcher_action(s: &Arc<Shared>, action: &LauncherAction) -> Option<Result<String, String>> {
    use aether_system as sys;
    match action {
        LauncherAction::AdjustMouseScroll(lines) => Some(
            sys::set_wheel_scroll_lines(*lines).map(|_| {
                if *lines == u32::MAX {
                    "Mouse scroll: one screen (Page)".into()
                } else {
                    format!("Mouse scroll: {lines} lines")
                }
            }),
        ),
        LauncherAction::AdjustMouseSpeed(speed) => {
            Some(sys::set_mouse_speed(*speed).map(|_| format!("Mouse speed: {speed}/20")))
        }
        LauncherAction::ToggleEnhancePointerPrecision => Some((|| {
            let next = !sys::get_enhance_pointer_precision();
            sys::set_enhance_pointer_precision(next)?;
            Ok(format!("Enhance pointer precision: {}", if next { "ON" } else { "OFF" }))
        })()),
        LauncherAction::ToggleWindowsTheme => Some((|| {
            let dark = !sys::is_windows_dark_mode();
            sys::set_windows_dark_mode(dark)?;
            Ok(format!("Windows theme: {}", if dark { "Dark" } else { "Light" }))
        })()),
        LauncherAction::SetDisplayRefresh { device, hz } => Some(
            sys::set_display_refresh((!device.is_empty()).then_some(device.as_str()), *hz)
                .map(|applied| format!("Display refresh: {applied} Hz")),
        ),
        LauncherAction::LaunchGame(target) => {
            // Discovered games start the game process itself (aether_games::launch); anything
            // else (a pinned URI or path) keeps the plain shell route.
            let Some(g) = find_discovered_game(s, target) else {
                let res = aether_games::execute(&aether_games::plan_for_target(target));
                if res.is_ok() {
                    s.record_app_use(target.clone(), 2);
                }
                return Some(res);
            };
            Some(launch_game_direct(s, &g))
        }
        // App Drawer / Start Deck rows of discovered games launch like the Spotlight game row.
        LauncherAction::OpenPath(path) => {
            let plan = approved_game_plan(s, path)?;
            Some(aether_games::execute(&plan).map(|_| String::new()))
        }
        LauncherAction::LaunchApp { path, args: None } => {
            if let Some(g) = find_discovered_game(s, path) {
                return Some(launch_game_direct(s, &g));
            }
            let plan = approved_game_plan(s, path)?;
            Some(aether_games::execute(&plan))
        }
        LauncherAction::RunCommand(cmd) if aether_launcher::GameCommand::parse(cmd).is_some() => run_game_command(s, cmd),
        LauncherAction::RunCommand(cmd) if cmd.starts_with(aether_launcher::GAME_PROMPT_FREE_PREFIX) => {
            let target = &cmd[aether_launcher::GAME_PROMPT_FREE_PREFIX.len()..];
            let Some(g) = find_discovered_game(s, target) else {
                return Some(Err("That game is no longer installed".into()));
            };
            // One UAC prompt (schtasks /create); this runs on the launch thread, never the UI thread.
            let plan = aether_games::plan_direct(&g, &s.config.lock().gaming);
            Some(aether_games::register_prompt_free(&plan).map(|task| {
                crate::app::edit_config(|c| {
                    c.gaming.elevated_game_tasks.retain(|t| t.game_id != task.game_id);
                    c.gaming.elevated_game_tasks.push(task);
                });
                format!("{} now starts without an administrator prompt", g.name)
            }))
        }
        LauncherAction::ToggleDock => {
            s.post(WM_APP_DOCK);
            Some(Ok("Toggled App Dock".into()))
        }
        _ => None,
    }
}

pub(super) fn collect_ai(c: &mut AiUsageCollector, s: &Arc<Shared>) {
    let cfg = s.config.lock().clone();
    let snap = c.collect(&cfg);
    *s.ai.lock() = Arc::new(snap);
    s.ai_busy.store(false, Ordering::Release);
    s.post(WM_APP_AI);
}

pub(super) fn new_net(s: &Arc<Shared>) -> Net {
    let cfg = s.config.lock().clone();
    let now = Instant::now();
    let pending = Arc::new(AtomicBool::new(false));
    let (weak, flag) = (Arc::downgrade(s), pending.clone());
    // Callbacks run on an IP Helper pool thread: only flag + queue, never scan there.
    let ip = IpChangeWatcher::start(move || {
        let Some(s) = weak.upgrade() else { return };
        if !flag.swap(true, Ordering::AcqRel) {
            s.net_lane.send(|n, s| {
                on_ip_change(n, s);
                None
            });
        }
    });
    Net { listener: LocalSendListener::start(&cfg), vpn_at: now, devices_at: now, ip, ip_pending: pending }
}

/// An IP interface / address changed: VPN tunnels come and go with it. Rescans VPNs now (cached
/// slow facts unless the adapters changed) and refreshes the link state and Ethernet detail.
fn on_ip_change(n: &mut Net, s: &Arc<Shared>) {
    n.ip_pending.store(false, Ordering::Release);
    if s.game_focus() != GAME_FOCUS_NONE && !s.hub_is(HubTab::Network) {
        // Picked up by the next tick once the game loses focus.
        n.vpn_at = Instant::now();
        return;
    }
    let cfg = s.config.lock().clone();
    if publish(&s.vpn, scan_vpns_with(&cfg.vpn, false)) {
        s.post(WM_APP_NET);
    }
    n.vpn_at = Instant::now() + Duration::from_secs(if s.cc_is_open() || s.hub_is(HubTab::Network) { 6 } else { VPN_SAFETY_EVERY });
    s.v5_lane.send(|v, s| {
        v.status_at = Instant::now();
        if s.cc_is_open() && s.cc_page() == CcPage::Display {
            update_detail(s, |d| d.ethernet = aether_connectivity::ethernet::details());
        }
        None
    });
}

pub(super) fn net_tick(n: &mut Net, s: &Arc<Shared>) -> Option<Duration> {
    let visible = s.hub_is(HubTab::Network) || s.cc_is_open();
    n.listener.set_game_focused(s.game_focus() != GAME_FOCUS_NONE);
    let census = s.census.lock().clone();
    if !census.is_empty() {
        let exe = s.config.lock().localsend_exe.clone();
        n.listener.set_app_running(census.has_process(exe_file_name(&exe)));
    }
    let pace = |open: u64, closed: u64| Duration::from_secs(if visible { open } else { closed });
    let mut changed = publish(&s.localsend, n.listener.snapshot());
    // A game in focus: no VPN / device scans unless the Network hub asks for them.
    if s.game_focus() != GAME_FOCUS_NONE && !visible {
        if changed {
            s.post(WM_APP_NET);
        }
        return Some(pace(2, 15));
    }
    if Instant::now() >= n.vpn_at {
        let cfg = s.config.lock().clone();
        changed |= publish(&s.vpn, scan_vpns(&cfg.vpn));
        // With the IP change watcher live, closed rescans are only a safety net.
        n.vpn_at = Instant::now() + pace(6, if n.ip.is_some() { VPN_SAFETY_EVERY } else { 45 });
    }
    if Instant::now() >= n.devices_at && visible {
        let mixer = AudioMixer::new().snapshot();
        changed |= publish(&s.devices, scan_devices(&mixer.outputs));
        if !s.hub_is(HubTab::Audio) {
            *s.mixer.lock() = Arc::new(mixer);
        }
        n.devices_at = Instant::now() + pace(8, 60);
    }
    if changed {
        s.post(WM_APP_NET);
    }
    visible.then(|| pace(2, 15))
}



pub(super) fn files_tick(_: &mut (), s: &Arc<Shared>) -> Option<Duration> {
    if !s.hub_is(HubTab::Files) {
        return None;
    }
    let cfg = s.config.lock().clone();
    if publish(&s.files, aether_files::scan_files_hub(&cfg)) {
        s.post(WM_APP_FILES);
    }
    Some(Duration::from_secs(15))
}

