use super::*;
use aether_types::{AudioDeviceItem, VpnEntry};

#[test]
fn only_unique_approved_launchers_redirect() {
    let mut game = DiscoveredGame {
        id: "one".into(), exe_path: "game.exe".into(), launcher_exe: "studio.exe".into(),
        requires_admin: true, kernel_anticheat: true, prefer_direct_exe: true, ..Default::default()
    };
    let mut cfg = aether_types::GamingConfig::default();
    assert!(game_target(&[game.clone()], &cfg, "studio.exe").is_none());
    cfg.elevated_game_tasks.push(aether_types::ElevatedGameTask {
        game_id: game.id.clone(), name: "One".into(), task: "one".into(), exe_path: game.exe_path.clone(),
    });
    assert!(game_target(&[game.clone()], &cfg, "STUDIO.EXE").is_some());
    assert!(game_target(&[game.clone(), game.clone()], &cfg, "studio.exe").is_none());
    game.launcher = aether_types::GameLauncherKind::PerfectWorld;
    game.install_dir = r"C:\Games".into();
    game.working_dir = r"C:\Games\Region".into();
    assert!(game_target(&[game.clone()], &cfg, r"C:\Games\Region\studio.exe").is_some());
    assert!(game_target(&[game.clone()], &cfg, r"C:\Other\studio.exe").is_none());
    game.prefer_direct_exe = false;
    assert!(game_target(&[game], &cfg, "studio.exe").is_none());
}

#[test]
fn game_menus_find_the_game_behind_a_tile() {
    let make = |id: &str, dir: &str, exe: &str, launcher: &str| DiscoveredGame {
        id: id.into(), install_dir: dir.into(), exe_path: format!(r"{dir}\{exe}"), launcher_exe: launcher.into(),
        prefer_direct_exe: true, ..Default::default()
    };
    let games = [
        make("a", r"C:\Games\A", r"Client\a.exe", r"C:\Games\A\launcher.exe"),
        make("b", r"C:\Hub\games\B", "b.exe", r"C:\Hub\launcher.exe"),
        make("c", r"C:\Hub\games\C", "c.exe", r"C:\Hub\launcher.exe"),
    ];
    let id = |exe: &str, launcher: bool| game_of(&games, exe, launcher).map(|g| g.id.as_str());
    assert_eq!(id(r"c:\games\a\CLIENT\a.exe", false), Some("a"));
    assert_eq!(id(r"C:\Games\A\Client\Win64\Sub.exe", false), Some("a"), "the window may be another program");
    assert_eq!(id(r"C:\Games\A\launcher.exe", true), Some("a"), "pinned launcher");
    assert_eq!(id(r"C:\Games\A\launcher.exe", false), None, "open launcher window");
    assert_eq!(id(r"C:\Games\A\3.1\launcher_main.exe", false), None);
    assert_eq!(id(r"C:\Hub\launcher.exe", true), None, "shared launcher");
    assert_eq!(id(r"C:\Games\AB\x.exe", false), None, "folder with the same start");
    assert_eq!((id("", true), id("a.exe", true)), (None, None));
}

#[test]
fn game_menus_offer_what_a_click_does_not_do() {
    let mut game = DiscoveredGame {
        id: "hoyoplay:hk4e_global".into(), install_dir: r"C:\Hub\games\B".into(), exe_path: r"C:\Hub\games\B\b.exe".into(),
        launcher_exe: r"C:\Hub\launcher.exe".into(), prefer_direct_exe: true, requires_admin: true, kernel_anticheat: true,
        ..Default::default()
    };
    let other = DiscoveredGame { id: "hoyoplay:nap_global".into(), exe_path: r"C:\Hub\games\C\c.exe".into(), install_dir: r"C:\Hub\games\C".into(), ..game.clone() };
    let mut cfg = aether_types::GamingConfig::default();
    let labels = |games: &[DiscoveredGame], cfg: &aether_types::GamingConfig, opened, windows: &[&str]| {
        choices_for(games, cfg, opened, windows).into_iter().map(|(l, _)| l).collect::<Vec<_>>()
    };
    let both = ["Open launcher", "Always open launcher"];
    let hub = [game.clone(), other];
    assert_eq!(labels(&hub, &cfg, (r"C:\Hub\games\B\b.exe", ""), &[]), both, "started directly");
    assert_eq!(labels(&hub, &cfg, ("", ""), &[r"C:\Hub\games\B\b.exe"]), both, "running");
    // Its shortcut opens the shared launcher already.
    assert_eq!(labels(&hub, &cfg, (r"C:\Hub\launcher.exe", "--game=hk4e_global"), &[]), ["Start without launcher"]);
    assert!(labels(&hub, &cfg, (r"C:\Hub\launcher.exe", ""), &[]).is_empty(), "the launcher itself");
    // A launcher shortcut that is redirected to the approved game starts it directly.
    game.id = "kuro:wuwa".into();
    let alone = [game.clone()];
    assert_eq!(labels(&alone, &cfg, (r"C:\Hub\launcher.exe", ""), &[]), ["Start without launcher"]);
    cfg.elevated_game_tasks.push(aether_types::ElevatedGameTask {
        game_id: game.id.clone(), name: "B".into(), task: "b".into(), exe_path: game.exe_path.clone(),
    });
    assert_eq!(labels(&alone, &cfg, (r"C:\Hub\launcher.exe", ""), &[]), both);
    assert_eq!(labels(&alone, &cfg, (r"C:\Hub\launcher.exe", "--game Aki"), &[]), ["Start without launcher"]);
    assert!(labels(&alone, &cfg, (r"C:\Windows\notepad.exe", ""), &[]).is_empty());
}

#[test]
#[ignore = "read-only check of installed games and current profile"]
fn validate_live_game_approvals() {
    let profile = aether_config::load_readonly().config;
    let shared = Shared::new(profile.clone());
    let cfg = profile.gaming;
    let games = aether_games::discover_games(&cfg);
    if let Some(paths) = std::env::var_os("SNOW_CHECK_GAME_SHORTCUTS") {
        for path in std::env::split_paths(&paths) {
            let plan = approved_game_plan(&shared, &path.to_string_lossy()).expect("shortcut has an approval");
            aether_games::launch::validate_task(&plan).unwrap();
            println!("Verified {} -> {}", path.display(), plan.name);
        }
    }
    for task in &cfg.elevated_game_tasks {
        let game = game_target(&games, &cfg, &task.exe_path).expect("approved game discovered");
        let plan = aether_games::plan_launch(game, &cfg);
        println!("{}: {} / {}", game.name, plan.describe(), game.launcher_exe);
        aether_games::launch::validate_task(&plan).unwrap();
        let cold = approved_game_plan(&shared, &task.exe_path).expect("cold pin");
        assert_eq!(cold, plan);
        if let Some(shortcut) = profile.dock.window_exes.iter().find(|(_, exe)| exe.eq_ignore_ascii_case(&task.exe_path)) {
            let shortcut_plan = approved_game_plan(&shared, shortcut.0).expect("approved shortcut");
            assert_eq!(shortcut_plan, plan);
            println!("Verified shortcut for {}", game.name);
        }
    }
}

#[test]
fn clip_thumbs_fit_320x180_without_upscaling() {
    assert_eq!(clip_thumb_dims(1920, 1080), (320, 180));
    assert_eq!(clip_thumb_dims(1080, 1920), (101, 180));
    assert_eq!(clip_thumb_dims(100, 50), (100, 50));
    assert_eq!(clip_thumb_dims(4000, 10), (320, 1));
    assert_eq!(clip_thumb_dims(0, 10), (0, 0));
}

#[test]
fn sorting_old_screenshots_into_folders_announces_nothing() {
    let dir = std::env::temp_dir().join(format!("aether-shots-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("2026-12")).unwrap();
    let (top, month) = (dir.join("a.png"), dir.join(r"2026-12\a.png"));
    std::fs::write(&top, b"picture").unwrap();
    let mut seen = Vec::new();
    assert!(is_new_shot(&top, &mut seen));
    std::fs::rename(&top, &month).unwrap();
    assert!(!is_new_shot(&month, &mut seen), "the same one, moved");
    std::fs::write(&month, b"picture with an arrow").unwrap();
    assert!(is_new_shot(&month, &mut seen), "edited");
    let old = std::fs::File::options().write(true).open(&month).unwrap();
    use std::os::windows::fs::FileTimesExt;
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    old.set_times(std::fs::FileTimes::new().set_created(long_ago)).unwrap();
    assert!(!is_new_shot(&month, &mut Vec::new()), "taken an hour ago");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn capture_text_names_downloads_and_sizes_stills() {
    let p = Path::new(r"C:\x\Screenshot 2026.png");
    assert_eq!(capture_text(DropKind::Screenshot, p, Some((2560, 1440)), 0), ("Screenshot saved".into(), "2560×1440".into()));
    let (t, m) = capture_text(DropKind::Download, Path::new(r"C:\d\setup.zip"), None, 2048);
    assert_eq!(t, "Download finished");
    assert!(m.starts_with("setup.zip · "), "{m}");
}

#[test]
fn census_cadence_follows_focus_and_metrics() {
    assert_eq!(census_every(GAME_FOCUS_NONE, false, false), CENSUS_EVERY);
    assert_eq!(census_every(GAME_FOCUS_NONE, true, false), CENSUS_METRICS_EVERY);
    assert_eq!(census_every(GAME_FOCUS_NONE + 1, true, false), CENSUS_GAME_EVERY);
    assert_eq!(census_every(GAME_FOCUS_NONE, true, true), CENSUS_PAUSED_EVERY);
    assert_eq!((CENSUS_EVERY, CENSUS_METRICS_EVERY, CENSUS_GAME_EVERY, CENSUS_PAUSED_EVERY), (
        Duration::from_secs(60),
        Duration::from_secs(2),
        Duration::from_secs(5),
        Duration::from_secs(60)
    ));
}

#[test]
fn idle_cadences_back_off() {
    let (fast, game, idle) = (Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(15));
    assert_eq!(metrics_every(GAME_FOCUS_NONE, true, false), fast);
    assert_eq!(metrics_every(GAME_FOCUS_NONE, false, false), idle);
    assert_eq!(metrics_every(GAME_FOCUS_FULLSCREEN, true, false), game);
    assert_eq!(metrics_every(GAME_FOCUS_NONE, true, true), idle, "paused");
    assert_eq!(slow_every(false, false), Duration::from_secs(30));
    assert_eq!(slow_every(true, false), Duration::from_secs(3));
    assert_eq!(slow_every(false, true), Duration::from_secs(3));
}

#[test]
fn bar_metrics_key_tracks_only_what_the_bar_draws() {
    let mut cfg = Config::default();
    for m in &mut cfg.bar_layout.modules {
        m.visible = false;
    }
    let mut snap = SystemSnapshot::default();
    snap.cpu.usage_pct = 12.2;
    let hidden = BarMetricsKey::of(&snap, &cfg);
    snap.cpu.usage_pct = 47.9;
    snap.network.rx_bytes_per_sec = 9 << 20;
    assert_eq!(BarMetricsKey::of(&snap, &cfg), hidden, "hidden modules never repaint the bar");
    snap.audio.muted = !snap.audio.muted;
    assert_ne!(BarMetricsKey::of(&snap, &cfg), hidden, "volume / mute always do");
    assert!(!bar_shows_live_metrics(&cfg, false));

    if let Some(m) = cfg.bar_layout.modules.iter_mut().find(|m| m.id == BarModuleId::Cpu) {
        m.visible = true;
        assert!(bar_shows_live_metrics(&cfg, false));
        let a = BarMetricsKey::of(&snap, &cfg);
        snap.cpu.usage_pct = 48.2;
        assert_eq!(BarMetricsKey::of(&snap, &cfg), a, "same rounded percent");
        snap.cpu.usage_pct = 49.0;
        assert_ne!(BarMetricsKey::of(&snap, &cfg), a);
    }
}

#[test]
fn config_edits_arm_the_flush_deadline_and_pomodoro_wakes_the_fast_loop() {
    let s = Shared::new(Config::default());
    let _ = s.config_store.lock().config().clone();
    assert!(!s.config_kick.load(Ordering::Acquire), "reads never arm");
    s.config_store.lock().update(|c| c.pomodoro_focus_mins = 31);
    assert!(s.config_kick.swap(false, Ordering::AcqRel));
    assert!(s.fast_kick.swap(false, Ordering::AcqRel));
    s.flush_config_now(false);
    assert!(!s.config_kick.load(Ordering::Acquire), "the fast loop's own flush never re-arms");
    let _ = s.pomodoro_snapshot();
    assert!(!s.fast_kick.load(Ordering::Acquire));
    s.pomodoro.lock().toggle_pause();
    assert!(s.fast_kick.swap(false, Ordering::AcqRel));
    assert!(s.pomodoro_snapshot().running);
    assert!(s.wait_fast(Instant::now() + Duration::from_millis(5)));
    s.kick_fast();
    let begun = Instant::now();
    assert!(s.wait_fast(Instant::now() + Duration::from_secs(30)));
    assert!(begun.elapsed() < Duration::from_secs(5), "a kick ends the wait");
    assert!(current().is_none(), "unit tests never publish the process-wide state");
}

#[test]
fn game_discovery_runs_at_start_on_gaming_and_when_stale() {
    assert!(games_due(None, false, false), "startup");
    let fresh = Some(Instant::now());
    assert!(!games_due(fresh, false, false));
    assert!(!games_due(fresh, false, true), "launcher use only rescans a stale library");
    assert!(games_due(fresh, true, false), "Gaming hub opened");
    if let Some(old) = Instant::now().checked_sub(GAMES_LAUNCHER_STALE + Duration::from_secs(1)) {
        assert!(games_due(Some(old), false, true));
        assert!(!games_due(Some(old), false, false));
    }
    if let Some(older) = Instant::now().checked_sub(GAMES_IDLE_EVERY + Duration::from_secs(1)) {
        assert!(games_due(Some(older), false, false), "idle refresh");
    }
}

#[test]
fn network_only_when_someone_looks() {
    let s = Shared::new(Config::default());
    let mut cfg = Config::default();
    for m in &mut cfg.bar_layout.modules {
        if m.id == BarModuleId::Network {
            m.visible = false;
        }
    }
    assert!(!network_wanted(&s, &cfg));
    s.set_open_hub(Some(HubTab::Network));
    assert!(network_wanted(&s, &cfg));
    s.set_open_hub(Some(HubTab::Metrics));
    assert!(network_wanted(&s, &cfg));
    s.set_open_hub(None);
    if let Some(m) = cfg.bar_layout.modules.iter_mut().find(|m| m.id == BarModuleId::Network) {
        m.visible = true;
        assert!(network_wanted(&s, &cfg));
    }
    assert_eq!(exe_file_name(r"C:\Program Files\LocalSend\localsend_app.exe"), "localsend_app.exe");
    assert_eq!(live_cap(&RtssLive { global_limit: Some(140.6), ..Default::default() }), Some(141));
    assert_eq!(live_cap(&RtssLive { global_limit: Some(0.0), ..Default::default() }), None);
}

#[test]
fn sleep_until_honours_deadline_and_shutdown() {
    let s = Shared::new(Config::default());
    assert!(s.sleep_until(Instant::now() + Duration::from_millis(5)));
    let s2 = s.clone();
    let t = std::thread::spawn(move || s2.sleep_until(Instant::now() + Duration::from_secs(30)));
    std::thread::sleep(Duration::from_millis(20));
    let begun = Instant::now();
    s.shutdown();
    assert!(!t.join().unwrap());
    assert!(begun.elapsed() < Duration::from_secs(5));
}

#[test]
fn jobs_after_shutdown_are_dropped() {
    let s = Shared::new(Config::default());
    s.shutdown();
    s.run(|| Ok("never".into()));
    assert!(s.results.lock().is_empty());
}

fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn idle_lanes_tick_only_on_demand_and_run_tasks_in_order() {
    let s = Shared::new(Config::default());
    let ticks = Arc::new(AtomicU64::new(0));
    let t = ticks.clone();
    start_lane("test", &s, &s.files_lane, |_| (), move |_, _| {
        t.fetch_add(1, Ordering::SeqCst);
        None
    });
    assert!(wait_for(|| ticks.load(Ordering::SeqCst) == 1));
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(ticks.load(Ordering::SeqCst), 1, "no polling while idle");
    s.files_lane.run(true, |_, _| Ok("a".into()));
    s.files_lane.quiet(|_, _| Ok(()));
    s.files_lane.quiet(|_, _| Err("b".into()));
    assert!(wait_for(|| s.results.lock().len() == 2));
    let r = s.results.lock();
    assert_eq!(r[0].result, Ok("a".to_string()));
    assert!(r[0].loud);
    assert_eq!(r[1].result, Err("b".to_string()));
}

#[test]
fn volume_requests_coalesce() {
    let s = Shared::new(Config::default());
    for pct in [10, 20, 30] {
        s.set_volume(VolTarget::Session("x".into()), pct);
    }
    s.set_volume(VolTarget::Session("y".into()), 5);
    let p = s.pending_volumes.lock();
    assert_eq!(*p, vec![(VolTarget::Session("x".into()), 30), (VolTarget::Session("y".into()), 5)]);
}

#[test]
fn open_hub_tracks_exactly_one_tab() {
    let s = Shared::new(Config::default());
    assert!(HubTab::ALL.iter().all(|t| !s.hub_is(*t)));
    s.set_open_hub(Some(HubTab::Audio));
    assert!(s.hub_is(HubTab::Audio) && !s.hub_is(HubTab::Metrics));
    s.set_open_hub(None);
    assert!(!s.hub_is(HubTab::Audio));
}

#[test]
fn publish_detects_changes() {
    let slot = Mutex::new(Arc::new(1));
    assert!(!publish(&slot, 1));
    assert!(publish(&slot, 2));
    assert_eq!(**slot.lock(), 2);
}

#[test]
fn launcher_offers_vpns_and_other_outputs() {
    let vpn = VpnSnapshot {
        entries: vec![VpnEntry { id: "ras:home".into(), name: "Homelab".into(), ..Default::default() }],
        ..Default::default()
    };
    let dev = |id: &str, name: &str, is_default| AudioDeviceItem {
        id: id.into(),
        name: name.into(),
        is_default,
        ..Default::default()
    };
    let mixer = AudioMixerSnapshot {
        outputs: vec![dev("1", "The Executive", false), dev("2", "Executive Desk", true)],
        ..Default::default()
    };
    let items = connected_items("homelab", &vpn, &mixer);
    assert_eq!(items[0].action, LauncherAction::VpnToggle("ras:home".into()));
    let items = connected_items("the executive", &vpn, &mixer);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].action, LauncherAction::SwitchAudioOutput("1".into()));
    assert!(connected_items("> homelab", &vpn, &mixer).is_empty());
    assert!(connected_items("h", &vpn, &mixer).is_empty());
}

#[test]
fn phase_messages() {
    assert!(phase_message(PomodoroPhase::Break).contains("break"));
    assert!(phase_message(PomodoroPhase::Idle).contains("over"));
}

#[test]
fn helper_replies_map_to_outcomes() {
    assert_eq!(helper_reply(r#"{"ok":true,"message":"Global 141"}"#), Ok("Global 141".into()));
    assert_eq!(helper_reply(r#"{"ok":false,"message":"bad"}"#), Err("bad".into()));
    assert!(helper_reply("not json").is_err());
}

#[test]
fn live_cap_comes_from_the_rtss_profile() {
    let mut live = aether_types::RtssLive::default();
    assert_eq!(live_cap(&live), None);
    live.global_limit = Some(0.0);
    assert_eq!(live_cap(&live), None, "uncapped");
    live.global_limit = Some(59.94);
    assert_eq!(live_cap(&live), Some(60));
    live.global_limit = Some(f32::NAN);
    assert_eq!(live_cap(&live), None);
}

#[test]
fn fx_fetch_falls_back_through_sources_in_order() {
    let er = r#"{"result":"success","time_last_update_unix":1800000000,"rates":{}}"#;
    let mut seen = Vec::new();
    let r = fetch_fx(|url| {
        seen.push(url.to_string());
        if url == fx::SOURCES[0] {
            Ok(er.as_bytes().to_vec())
        } else {
            Err("offline".into())
        }
    });
    assert!(r.is_err(), "too few rates is rejected");
    assert_eq!(seen, fx::SOURCES.map(str::to_string).to_vec());

    let base = FxTable::baseline();
    let rates: serde_json::Map<String, serde_json::Value> =
        base.rates.iter().map(|(k, v)| (k.to_ascii_lowercase(), serde_json::json!(v))).collect();
    let body = serde_json::json!({ "date": "2026-11-30", "usd": rates }).to_string();
    let table = fetch_fx(|url| {
        if url == fx::SOURCES[1] {
            Ok(body.clone().into_bytes())
        } else {
            Err("offline".into())
        }
    })
    .unwrap();
    assert!(!table.is_baseline());
    assert_eq!(table.rates.get("USD"), Some(&1.0));
}

#[test]
fn translation_patch_replaces_only_the_placeholder() {
    let req = translate::parse("tr hello to ja", "en").unwrap();
    let other = LauncherItem {
        title: "Hello app".into(),
        subtitle: String::new(),
        category: LauncherCategory::App,
        score: 10,
        action: LauncherAction::CopyText("x".into()),
    };
    let base = vec![translate::pending_item(&req), translate::open_item(&req), other.clone()];
    let t = translate::Translation { text: "こんにちは".into(), detected: Some("en".into()) };

    let (mut items, mut answer) = (base.clone(), Some(translate::answer(&req, None)));
    apply_translation(&mut items, &mut answer, &req, Some(&t));
    assert_eq!(items[0], translate::done_item(&req, &t));
    assert_eq!(items[1..], base[1..]);
    let a = answer.unwrap();
    assert!(!a.pending);
    assert_eq!(a.result, "こんにちは");

    let (mut items, mut answer) = (base.clone(), Some(translate::answer(&req, None)));
    apply_translation(&mut items, &mut answer, &req, None);
    assert_eq!(items, base[1..].to_vec(), "failure keeps the browser fallback row");
    assert!(answer.is_none());
}

#[test]
fn web_patches_respect_generation_and_unread_results() {
    let s = Shared::new(Config::default());
    let item = |t: &str| LauncherItem {
        title: t.into(),
        subtitle: String::new(),
        category: LauncherCategory::App,
        score: 1,
        action: LauncherAction::CopyText(String::new()),
    };
    s.search_generation.store(3, Ordering::Release);
    // Stale generation: dropped.
    s.publish_patch(2, vec![item("old")], None);
    assert!(s.search_results.lock().is_none());
    // First result already consumed: a real patch.
    s.publish_patch(3, vec![item("a")], None);
    assert!(s.search_results.lock().as_ref().is_some_and(|r| r.patch && r.generation == 3));
    // Unread full result of the same generation stays a full update.
    *s.search_results.lock() = Some(SearchResults { generation: 3, items: None, answer: None, patch: false });
    s.publish_patch(3, vec![item("b")], None);
    let r = s.search_results.lock().take().unwrap();
    assert!(!r.patch);
    assert_eq!(r.items.unwrap()[0].title, "b");
    // An unread older generation is replaced by a full update.
    *s.search_results.lock() = Some(SearchResults { generation: 2, items: None, answer: None, patch: false });
    s.publish_patch(3, vec![item("c")], None);
    assert!(!s.search_results.lock().as_ref().unwrap().patch);
}

#[test]
fn translate_debounce_drops_superseded_queries_before_fetching() {
    let s = Shared::new(Config::default());
    start_lane("test-web", &s, &s.web_lane, |_| WebCache::default(), |_, _| None);
    let req = translate::parse("tr hello to ja", "en").unwrap();
    let generation = s.search_generation.fetch_add(1, Ordering::AcqRel) + 1;
    *s.last_items.lock() = (generation, vec![translate::pending_item(&req)], Some(translate::answer(&req, None)));
    s.translate(generation, req.clone());
    // A newer keystroke lands inside the 220 ms window.
    s.search_generation.fetch_add(1, Ordering::AcqRel);
    std::thread::sleep(Duration::from_millis(translate::DEBOUNCE_MS + 120));
    assert!(s.search_results.lock().is_none(), "superseded lookup never publishes");
    assert_eq!(s.last_items.lock().1, vec![translate::pending_item(&req)]);
    s.shutdown();
}

#[test]
fn image_history_entries_become_png_and_dib_payloads() {
    assert!(image_clip_payload(&[]).is_none());
    let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 255]));
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let p = image_clip_payload(&png).unwrap();
    assert!(p.paths.is_empty() && p.self_tag);
    assert_eq!(p.png.as_deref(), Some(png.as_slice()));
    assert!(p.dibv5.is_some());
    use crate::ole_drag::ClipFormat;
    assert_eq!(p.formats(), vec![ClipFormat::DibV5, ClipFormat::Png, ClipFormat::SelfTag]);
    let junk = image_clip_payload(b"not a png").unwrap();
    assert!(junk.dibv5.is_none() && junk.png.is_some());
}

#[test]
fn wm_app_constants_are_unique() {
    let ids = [
        WM_APP_TRAY,
        WM_APP_APPBAR,
        WM_APP_METRICS,
        WM_APP_SHOTS,
        WM_APP_GAME,
        WM_APP_ENGINE,
        WM_APP_POMODORO,
        WM_APP_TASK_DONE,
        WM_APP_REDRAW,
        WM_APP_DISMISS,
        WM_APP_AI,
        WM_APP_NET,
        WM_APP_FILES,
        WM_APP_AUDIO,
        WM_APP_SEARCH,
        WM_APP_LAUNCHED,
        WM_APP_WIN_START,
        WM_APP_DOCK,
        WM_APP_CLIPBOARD,
        WM_APP_GAMES,
        WM_APP_SETTINGS,
        WM_APP_TRAY_MENU,
        WM_APP_HUB_MENU,
        WM_APP_DOCK_MENU,
        WM_APP_DOCK_ICONS,
        WM_APP_DOCK_REVEAL,
        WM_APP_LAUNCHER_MENU,
        WM_APP_SETTINGS_MENU,
        WM_APP_LAUNCHER_ICONS,
        WM_APP_DOCK_EVENT,
        WM_APP_WIN_S,
    ];
    let set: std::collections::HashSet<u32> = ids.iter().copied().collect();
    assert_eq!(set.len(), ids.len(), "duplicate WM_APP_* constant id");
}

#[test]
fn lane_queue_is_bounded_and_never_blocks_the_sender() {
    let s = Shared::new(Config::default());
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_worker = Arc::clone(&gate);
    let ran = Arc::new(AtomicU32::new(0));
    let lane: Lane<()> = Lane::default();
    lane.configure("test-bounded", &s, |_| (), |_, _| None);
    // Hold the worker thread inside its first task so queued sends accumulate deterministically.
    assert!(lane.send(move |_, _| {
        let (m, cv) = &*gate_worker;
        let mut open = m.lock();
        while !*open {
            cv.wait(&mut open);
        }
        None
    }));
    // Wait briefly for the worker to dequeue the blocking task.
    std::thread::sleep(Duration::from_millis(20));
    let start = Instant::now();
    let mut accepted = 0usize;
    let mut rejected = 0usize;
    for _ in 0..(LANE_QUEUE_CAP + 20) {
        let r = Arc::clone(&ran);
        if lane.send(move |_, _| {
            r.fetch_add(1, Ordering::Relaxed);
            None
        }) {
            accepted += 1;
        } else {
            rejected += 1;
        }
    }
    assert!(start.elapsed() < Duration::from_secs(1), "overflow send must never block");
    assert!(accepted <= LANE_QUEUE_CAP + 1, "accepted {accepted} exceeded capacity");
    assert!(rejected > 0 && lane.dropped_count() == rejected as u64);
    // Release the worker and confirm all accepted tasks finish and future sends succeed.
    {
        let (m, cv) = &*gate;
        *m.lock() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while (ran.load(Ordering::Relaxed) as usize) < accepted && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(ran.load(Ordering::Relaxed) as usize, accepted);
    assert!(lane.send(|_, _| None), "lane accepts new work after draining");
    s.shutdown();
    lane.close();
}
