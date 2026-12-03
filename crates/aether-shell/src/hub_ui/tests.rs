use super::*;
use crate::scene::Cmd;
use aether_types::*;

struct Fixture {
    cfg: Config,
    snap: SystemSnapshot,
    shots: Vec<ScreenshotItem>,
    media: Vec<MediaItem>,
    clipboard: Vec<ClipboardEntry>,
    game: GameStatus,
    game_state: GameState,
    pomo: PomodoroSnapshot,
    ai: AiUsageSnapshot,
    schedule: ScheduleSnapshot,
    obs: ObsSnapshot,
    collections: Vec<String>,
    vpn: VpnSnapshot,
    devices: DevicesSnapshot,
    localsend: LocalSendSnapshot,
    files: FilesHubSnapshot,
    filter: FilesFilter,
    browse_dir: Option<String>,
    browse_entries: Vec<FileEntry>,
    selected_paths: Vec<String>,
    mixer: AudioMixerSnapshot,
    notes: Vec<QuickNote>,
    drag: Option<(VolTarget, u8)>,
    media_tab: MediaFilter,
    media_preview: Option<String>,
    locked: bool,
}

const NOW: i64 = 1_796_000_000;

fn measure(s: &str, _: Font) -> f32 {
    s.chars().count() as f32 * 6.0
}

fn event(title: &str, start: i64, end: i64) -> CalendarEvent {
    CalendarEvent {
        id: title.into(),
        title: title.into(),
        calendar_name: "Dayforce".into(),
        kind: CalendarKind::Dayforce,
        color_hex: 0x56CCF2FF,
        start_epoch: start,
        end_epoch: end,
        ..Default::default()
    }
}

fn device(id: &str, flow: AudioFlow, is_default: bool) -> AudioDeviceItem {
    AudioDeviceItem { id: id.into(), name: id.into(), flow, is_default, volume_pct: 40, ..Default::default() }
}

fn game(id: &str, name: &str, exe: &str, uri: &str, launcher: GameLauncherKind) -> DiscoveredGame {
    DiscoveredGame {
        id: id.into(),
        name: name.into(),
        exe_name: exe.into(),
        launch_uri: uri.into(),
        launcher,
        ..Default::default()
    }
}

impl Fixture {
    fn empty() -> Self {
        Self {
            cfg: Config { bar_layout: BarLayoutConfig::v4_default(), ..Config::default() },
            snap: SystemSnapshot::default(),
            shots: vec![],
            media: vec![],
            clipboard: vec![],
            game: GameStatus::default(),
            game_state: GameState::default(),
            pomo: PomodoroSnapshot::default(),
            ai: AiUsageSnapshot::default(),
            schedule: ScheduleSnapshot::default(),
            obs: ObsSnapshot::default(),
            collections: vec![],
            vpn: VpnSnapshot::default(),
            devices: DevicesSnapshot::default(),
            localsend: LocalSendSnapshot::default(),
            files: FilesHubSnapshot::default(),
            filter: FilesFilter::Downloads,
            browse_dir: None,
            browse_entries: vec![],
            selected_paths: vec![],
            mixer: AudioMixerSnapshot::default(),
            notes: vec![],
            drag: None,
            media_tab: MediaFilter::All,
            media_preview: None,
            locked: false,
        }
    }

    fn full() -> Self {
        let mut f = Self::empty();
        f.snap = SystemSnapshot {
            cpu: CpuSnapshot { per_core: vec![50.0; 24], ..Default::default() },
            disks: vec![DiskSnapshot::default(); 3],
            top_processes: (0..6)
                .map(|i| ProcessEntry { pid: 100 + i, name: format!("p{i}.exe"), ..Default::default() })
                .collect(),
            cpu_history: vec![10.0; 60],
            ram_history: vec![10.0; 60],
            ..Default::default()
        };
        f.shots = (0..8)
            .map(|i| ScreenshotItem {
                path: format!("C:\\s{i}.png"),
                name: format!("s{i}.png"),
                modified_epoch: 0,
                size_bytes: 1,
                thumb_width: 160,
                thumb_height: 90,
                thumb_bgra: std::sync::Arc::from([]),
            })
            .collect();
        let window = |label: &str, pct| AiWindowLimit { label: label.into(), used_percent: pct, ..Default::default() };
        f.ai.accounts = ["Claude 1", "Claude 2", "Claude 3", "Codex", "Codex 2"]
            .into_iter()
            .map(|label| AiAccountUsage {
                label: label.into(),
                plan_label: "Max 20x".into(),
                status: "ok".into(),
                windows: vec![window("5h", 12.0), window("7d", 95.0), window("Opus", 70.0)],
                reset_credits: 2,
                error: Some("stale".into()),
                ..Default::default()
            })
            .collect();
        // Remaining-% model: every window labelled only, so `min_left` falls back to all of them.
        f.ai.min_left_pct = 5.0;
        f.ai.tightest_label = "Claude 1 · Weekly".into();
        f.ai.best_left_pct = None;
        f.schedule.current_event = Some(event("Opening shift", NOW - 600, NOW + 600));
        f.schedule.next_event = Some(event("Next", NOW + 4000, NOW + 8000));
        f.schedule.today = vec![event("Opening shift", NOW - 600, NOW + 600), event("Next", NOW + 4000, NOW + 8000)];
        f.schedule.upcoming_7d =
            vec![event("Next", NOW + 4000, NOW + 8000), event("Later", NOW + 200_000, NOW + 210_000)];
        f.schedule.feed_errors = vec!["x: failed".into()];
        f.obs = ObsSnapshot {
            running: true,
            ws_connected: true,
            current_profile: "Genshin_Replay".into(),
            profiles: vec!["Game_Replay_30s".into(), "Genshin_Replay".into()],
            scenes: (0..14).map(|i| format!("Scene number {i}")).collect(),
            current_scene: "Scene number 0".into(),
            active_game_profile: Some("Genshin Impact Replay".into()),
            ..Default::default()
        };
        f.collections = vec!["Game_Replay_30s".into(), "Genshin_Replay".into()];
        f.cfg.obs.game_profiles[0].pre_script = Some("C:\\a.ps1".into());
        f.vpn.entries = vec![
            VpnEntry { id: "p".into(), name: "Proton VPN".into(), kind: VpnKind::Proton, ..Default::default() },
            VpnEntry {
                id: "t".into(),
                name: "Tailscale".into(),
                kind: VpnKind::Tailscale,
                connected: true,
                ..Default::default()
            },
        ];
        f.devices.devices = vec![
            ConnectedDevice {
                name: "The Executive".into(),
                kind: DeviceKind::Headphones,
                connected: true,
                battery_pct: Some(87),
                audio_device_id: Some("exec".into()),
                ..Default::default()
            },
            ConnectedDevice {
                name: "S23 Ultra".into(),
                kind: DeviceKind::Phone,
                connected: true,
                storage_path: Some("shell:x".into()),
                audio_device_id: Some("phone".into()),
                ..Default::default()
            },
        ];
        f.localsend.peers = vec![LocalSendPeer { alias: "Phone".into(), ..Default::default() }];
        let entry = |n: &str| FileEntry { name: n.into(), path: format!("C:\\{n}"), ..Default::default() };
        f.files = FilesHubSnapshot {
            favorites: default_favorite_folders(),
            recent_downloads: vec![entry("a"), entry("b")],
            recent_files: vec![entry("c")],
            recent_installs: vec![
                InstalledAppEntry { name: "App".into(), install_location: "C:\\App".into(), ..Default::default() },
                InstalledAppEntry { name: "NoPath".into(), ..Default::default() },
            ],
            available_terminals: vec!["wt.exe".into(), "pwsh.exe".into(), "cmd.exe".into()],
            available_file_managers: vec!["FPilot.exe".into(), "explorer.exe".into()],
            ..Default::default()
        };
        f.mixer = AudioMixerSnapshot {
            outputs: vec![device("spk", AudioFlow::Render, true), device("exec", AudioFlow::Render, false)],
            inputs: vec![device("mic", AudioFlow::Capture, true)],
            sessions: (0..4)
                .map(|i| AudioSessionItem {
                    id: format!("s{i}"),
                    process_name: format!("a{i}.exe"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        f.game_state = GameState {
            discovered: vec![
                game("1", "Hades II", "Hades2.exe", "steam://rungameid/1145350", GameLauncherKind::Steam),
                game("2", "Alan Wake 2", "AlanWake2.exe", "com.epicgames.launcher://x", GameLauncherKind::Epic),
                game("3", "Genshin Impact", "GenshinImpact.exe", "hyp://genshin", GameLauncherKind::HoYoPlay),
                game("4", "Loose", "loose.exe", "", GameLauncherKind::Custom),
            ],
            pacing: FramePacingStats {
                avg_fps: 140.6,
                one_percent_low_fps: 117.2,
                p99_frame_ms: 8.53,
                stutter_count: 3,
                sample_count: 600,
                target_cap_fps: Some(141),
                cap_holding_pct: 97.0,
                ..Default::default()
            },
            display_refresh_hz: 144,
            recommended_cap_fps: 141,
            ..Default::default()
        };
        let mb = 1024 * 1024;
        let item = |name: &str, kind, size_mb: u64, duration_ms| MediaItem {
            id: name.into(),
            path: format!("C:\\m\\{name}"),
            name: name.into(),
            kind,
            size_bytes: size_mb * mb,
            width: 1920,
            height: 1080,
            duration_ms,
            thumb_width: 320,
            thumb_height: 180,
            ..Default::default()
        };
        f.media = vec![
            item("shot.png", MediaKind::Screenshot, 2, None),
            item("rec.mkv", MediaKind::ObsRecording, 900, Some(3_725_000)),
            item("replay.mp4", MediaKind::ObsReplay, 40, Some(30_000)),
            item("dl.jpg", MediaKind::Download, 10, None),
            item("dl.mp4", MediaKind::Download, 11, Some(5_000)),
        ];
        f.clipboard = vec![
            ClipboardEntry {
                id: 7,
                preview: "hello".into(),
                source_app: "Code.exe".into(),
                byte_size: 5,
                captured_epoch: NOW as u64 - 120,
                ..Default::default()
            },
            ClipboardEntry { id: 8, kind: ClipboardContentKind::Image, width: 640, height: 480, ..Default::default() },
            ClipboardEntry {
                id: 9,
                kind: ClipboardContentKind::Files,
                files: vec!["C:\\x\\a.txt".into()],
                ..Default::default()
            },
        ];
        f.notes =
            (1..=3).map(|id| QuickNote { id, text: format!("n{id}"), done: id == 2, created_epoch: 0 }).collect();
        f
    }

    fn view(&self, tab: HubTab) -> HubView<'_> {
        HubView {
            tab,
            cfg: &self.cfg,
            snapshot: &self.snap,
            shots: &self.shots,
            media: &self.media,
            clipboard: &self.clipboard,
            game: &self.game,
            game_state: &self.game_state,
            media_tab: self.media_tab,
            media_preview: self.media_preview.as_deref(),
            pomodoro: &self.pomo,
            ai: &self.ai,
            ai_busy: false,
            schedule: &self.schedule,
            schedule_busy: false,
            obs: &self.obs,
            obs_collections: &self.collections,
            obs_pick: (None, None),
            overlay_on: false,
            vpn: &self.vpn,
            devices: &self.devices,
            localsend: &self.localsend,
            files: &self.files,
            files_filter: self.filter,
            browse_dir: self.browse_dir.as_deref(),
            browse_entries: &self.browse_entries,
            selected_paths: &self.selected_paths,
            locked: self.locked,
            mixer: &self.mixer,
            drag: self.drag.as_ref().map(|(t, p)| (t, *p)),
            vu: &|_| 0.5,
            notes: &self.notes,
            input: "",
            input_focused: false,
            armed_kill: None,
            toast: None,
            bar_off_primary: Some("DISPLAY1"),
            now: NOW,
            measure: &measure,
        }
    }

    /// Builds the tab in a viewport tall enough for all of its content.
    fn tall(&self, tab: HubTab) -> C {
        build(&self.view(tab), 6000.0, 0.0, None).0
    }
}

fn actions(c: &C) -> Vec<HubAction> {
    c.hits.iter().map(|(_, a)| a.clone()).collect()
}

fn texts(c: &C) -> Vec<String> {
    c.cmds
        .iter()
        .filter_map(|c| match c {
            Cmd::Text { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

fn assert_disjoint(c: &C, h: f32, case: &str) {
    for (i, (a, act)) in c.hits.iter().enumerate() {
        assert!(a.x >= 0.0 && a.y >= 0.0 && a.right() <= WIDTH && a.bottom() <= h + 0.01, "{case} {act:?} {a:?}");
        for (b, other) in &c.hits[i + 1..] {
            // A media card's selection badge sits on top of (and is pushed after) its card.
            if matches!((act, other), (HubAction::MediaCard(p), HubAction::ToggleSelect(q)) if p == q) {
                assert!(a.contains((b.x, b.y)) && a.contains((b.right() - 0.01, b.bottom() - 0.01)), "{case}: badge outside card");
                continue;
            }
            let overlap = a.intersect(b).filter(|r| r.w > 0.01 && r.h > 0.01);
            assert!(overlap.is_none(), "{case}: {act:?} overlaps {other:?}");
        }
    }
}

/// Every state worth checking for overlaps and stray geometry.
fn scenes() -> Vec<(HubTab, Fixture)> {
    let mut out: Vec<_> = HubTab::ALL.iter().map(|t| (*t, Fixture::full())).collect();
    let mut variant = |tab, edit: &dyn Fn(&mut Fixture)| {
        let mut f = Fixture::full();
        edit(&mut f);
        out.push((tab, f));
    };
    for t in [MediaFilter::Screenshots, MediaFilter::Recordings, MediaFilter::Downloads, MediaFilter::Clipboard] {
        variant(HubTab::Captures, &|f| f.media_tab = t);
    }
    variant(HubTab::Captures, &|f| f.media.clear());
    variant(HubTab::Captures, &|f| f.selected_paths = vec!["C:\\m\\shot.png".into()]);
    variant(HubTab::Captures, &|f| f.media_preview = Some("C:\\m\\shot.png".into()));
    variant(HubTab::Captures, &|f| f.media_preview = Some("C:\\m\\rec.mkv".into()));
    variant(HubTab::Gaming, &|f| f.game.rtss_running = true);
    variant(HubTab::Gaming, &|f| f.game.active_game = Some("C:\\g\\GenshinImpact.exe".into()));
    variant(HubTab::Gaming, &|f| f.game_state.recommended_cap_fps = 60);
    out
}

#[test]
fn all_hits_are_inside_the_panel_and_disjoint_at_any_scroll() {
    for (tab, f) in scenes() {
        for (h, scroll) in [(240.0, 0.0), (HEIGHT, 0.0), (HEIGHT, 137.0), (6000.0, 0.0)] {
            let (c, _) = build(&f.view(tab), h, scroll, Some((300.0, 300.0)));
            assert_disjoint(&c, h, &format!("{tab:?} at {h}"));
        }
    }
}

#[test]
fn no_rectangle_is_rounded_into_a_circle() {
    for (tab, f) in scenes() {
        for c in build(&f.view(tab), 6000.0, 0.0, Some((300.0, 300.0))).0.cmds {
            let (rect, radius) = match c {
                Cmd::Fill { rect, radius, .. }
                | Cmd::Stroke { rect, radius, .. }
                | Cmd::VuMeter { rect, radius, .. } => (rect, radius),
                _ => continue,
            };
            assert!(radius <= rect.w.min(rect.h) * 0.4 + 0.001, "{tab:?}: {rect:?} r={radius}");
        }
    }
}

#[test]
fn left_rail_lists_every_tab_and_content_stays_beside_it() {
    assert_eq!((WIDTH, HEIGHT), (780.0, 620.0));
    for (tab, f) in scenes() {
        for h in [240.0, HEIGHT] {
            let (c, _) = build(&f.view(tab), h, 0.0, None);
            let mut bottom = 0.0;
            for t in RAIL_TABS {
                let hits: Vec<_> = c.hits.iter().filter(|(_, a)| *a == HubAction::Tab(*t)).collect();
                assert_eq!(hits.len(), 1);
                let r = hits[0].0;
                assert!(r.right() <= RAIL_W && r.y >= bottom && r.bottom() <= h && r.h >= 18.0, "{t:?} {r:?}");
                bottom = r.bottom();
            }
            for (r, a) in c.hits.iter().filter(|(_, a)| !matches!(a, HubAction::Tab(_))) {
                assert!(r.x >= L - 0.01 && r.right() <= R + 0.01, "{tab:?} {a:?} {r:?}");
            }
        }
        // Nothing painted inside the scrolling viewport leaves the content column.
        let (c, _) = build(&f.view(tab), 6000.0, 0.0, None);
        let start = c.cmds.iter().position(|c| matches!(c, Cmd::PushClip(_))).unwrap();
        let end = c.cmds.iter().position(|c| matches!(c, Cmd::PopClip)).unwrap();
        for cmd in &c.cmds[start + 1..end] {
            if let Cmd::Fill { rect, .. }
            | Cmd::Stroke { rect, .. }
            | Cmd::Text { rect, .. }
            | Cmd::Bitmap { rect, .. }
            | Cmd::BitmapRounded { rect, .. } = cmd
            {
                assert!(rect.x >= L - 0.01 && rect.right() <= R + 0.01 && rect.w >= 0.0, "{tab:?} {cmd:?}");
            }
        }
    }
    assert_eq!(viewport_height(HEIGHT), HEIGHT - TOP - 8.0);
    assert_eq!(max_scroll(viewport_height(HEIGHT) + 30.0, HEIGHT), 30.0);
}

#[test]
fn header_opens_settings() {
    let mut f = Fixture::empty();
    for tab in HubTab::ALL {
        let (c, _) = build(&f.view(*tab), HEIGHT, 0.0, None);
        for want in [HubAction::OpenSettings, HubAction::ToggleLock, HubAction::Close] {
            let hits: Vec<_> = c.hits.iter().filter(|(r, a)| *a == want && r.bottom() < TOP).collect();
            assert_eq!(hits.len(), 1, "{tab:?} {want:?}");
            let r = hits[0].0;
            assert_eq!((r.w, r.h), (HEADER_ICON, HEADER_ICON), "icon-only 28x28 buttons");
        }
        let t = texts(&c);
        assert!(!t.iter().any(|x| x == "Settings"), "no text Settings button");
        assert!(t.iter().any(|x| x == "\u{E718}") && !t.iter().any(|x| x == "\u{E840}"));
    }
    f.locked = true;
    let t = texts(&build(&f.view(HubTab::Captures), HEIGHT, 0.0, None).0);
    assert!(t.iter().any(|x| x == "\u{E840}"), "locked glyph");
    // Long statuses are ellipsized before the icon cluster.
    let long = "x".repeat(400);
    let mut v = f.view(HubTab::Metrics);
    v.toast = Some((&long, true));
    let (c, _) = build(&v, HEIGHT, 0.0, None);
    let [settings, _, _] = header_buttons();
    let note = c
        .cmds
        .iter()
        .find_map(|c| match c {
            Cmd::Text { rect, text, .. } if text.starts_with('x') => Some((*rect, text.clone())),
            _ => None,
        })
        .unwrap();
    assert!(note.1.ends_with('…') && note.0.right() <= settings.x - 11.9 && measure(&note.1, Font::Small) <= note.0.w);
}

#[test]
fn every_tab_is_reachable_from_every_tab() {
    let f = Fixture::empty();
    for tab in HubTab::ALL {
        let a = actions(&f.tall(*tab));
        for t in RAIL_TABS {
            assert!(a.contains(&HubAction::Tab(*t)));
        }
        for t in HubTab::ALL.iter().filter(|t| !RAIL_TABS.contains(t)) {
            assert!(!a.contains(&HubAction::Tab(*t)), "{t:?} is off the rail");
        }
        assert!(a.contains(&HubAction::Close));
    }
}

#[test]
fn hub_is_borderless_with_sentence_case_copy() {
    for (tab, f) in scenes() {
        let c = f.tall(tab);
        assert!(!c.cmds.iter().any(|c| matches!(c, Cmd::Stroke { .. })), "{tab:?}: no strokes");
        // No 2-3 DIP accent ticks beside labels.
        let ticks = c.cmds.iter().filter(|c| matches!(c, Cmd::Fill { rect, .. } if rect.w <= 3.0 && rect.h >= 8.0 && rect.h <= 90.0 && rect.x > RAIL_W)).count();
        assert_eq!(ticks, 0, "{tab:?}: accent ticks");
        for t in texts(&c) {
            assert!(!["Open Settings", "Open Ext", "AetherShell", "DEFAULT", "NOW", "NEXT", "REC", "REPLAY"].contains(&t.as_str()), "{tab:?}: {t}");
        }
    }
}

#[test]
fn metrics_is_reachable_but_off_the_rail() {
    let f = Fixture::full();
    let (c, _) = build_with(&f.view(HubTab::Metrics), HEIGHT, 0.0, None, &HubFx::default());
    let wash = c.cmds.iter().filter(|c| matches!(c, Cmd::Fill { rect, .. } if rect.right() <= RAIL_W && rect.x >= 8.0 && rect.h > 18.0 && rect.h < 60.0)).count();
    assert_eq!(wash, 0, "no rail selection for an off-rail tab");
    assert!(texts(&c).iter().any(|t| t == "GPU and frames"));
}

#[test]
fn tab_switch_fades_content_through_the_window_fill() {
    let f = Fixture::full();
    let fx = HubFx { content_alpha: 0.25, content_dy: 6.0, ..HubFx::default() };
    let (rest, a) = build_with(&f.view(HubTab::Files), HEIGHT, 0.0, None, &HubFx::default());
    let (mid, b) = build_with(&f.view(HubTab::Files), HEIGHT, 0.0, None, &fx);
    assert!((a - b).abs() < 0.01, "fade never changes layout");
    let veil = |c: &C| c.cmds.iter().any(|c| matches!(c, Cmd::Fill { rect, .. } if *rect == viewport_rect(HEIGHT)));
    assert!(!veil(&rest) && veil(&mid));
    assert!(!mid.cmds.iter().any(|c| matches!(c, Cmd::PushTransform { .. })), "no transform");
}

#[test]
fn empty_data_does_not_panic_and_clips_balance() {
    let f = Fixture::empty();
    for tab in HubTab::ALL {
        let (c, content) = build(&f.view(*tab), HEIGHT, 0.0, Some((5.0, 5.0)));
        assert!(content > 20.0);
        let push = c.cmds.iter().filter(|c| matches!(c, Cmd::PushClip(_))).count();
        let pop = c.cmds.iter().filter(|c| matches!(c, Cmd::PopClip)).count();
        assert_eq!((push, pop), (1, 1));
    }
}

#[test]
fn content_height_does_not_depend_on_scroll() {
    let f = Fixture::full();
    for tab in HubTab::ALL {
        let (_, a) = build(&f.view(*tab), HEIGHT, 0.0, None);
        let (_, b) = build(&f.view(*tab), HEIGHT, 250.0, None);
        assert!((a - b).abs() < 0.01, "{tab:?}");
    }
    assert_eq!(max_scroll(10.0, HEIGHT), 0.0);
    assert!(max_scroll(5000.0, HEIGHT) > 4000.0);
}

#[test]
fn metrics_has_dials_core_bars_sparklines_and_kill_buttons() {
    let f = Fixture::full();
    let c = f.tall(HubTab::Metrics);
    assert!(texts(&c).iter().any(|t| t == "GPU and frames"));
    // CPU + RAM always; the GPU spark appears once `gpu_history` has samples.
    assert!(c.cmds.iter().filter(|c| matches!(c, Cmd::Spark { .. })).count() >= 2);
    assert_eq!(c.hits.iter().filter(|(_, a)| matches!(a, HubAction::Kill { .. })).count(), 6);
    // 24 cores at 50% fill half of a 30 DIP slot.
    let bars = c
        .cmds
        .iter()
        .filter(|c| matches!(c, Cmd::Fill { radius, rect, .. } if *radius == 1.5 && rect.h == 15.0))
        .count();
    assert_eq!(bars, 24);
}

#[test]
fn ai_cards_show_every_account_and_window() {
    let f = Fixture::full();
    let c = f.tall(HubTab::AiUsage);
    let t = texts(&c);
    for want in ["AI Fleet", "Claude 1", "Claude 2", "Claude 3", "Codex", "Codex 2", "◆ 2 reset credits", "stale", "Max 20x"] {
        assert!(t.iter().any(|x| x == want), "missing {want}");
    }
    for gone in ["GEMINI", "ANTIGRAVITY", "Gemini", "Antigravity"] {
        assert!(!t.iter().any(|x| x.contains(gone)), "{gone} is no longer tracked: {t:?}");
    }
    let a = actions(&c);
    assert!(a.contains(&HubAction::AiRefresh) && a.contains(&HubAction::AiEdit));
}

#[test]
fn audio_has_sliders_meters_and_default_switching() {
    let mut f = Fixture::full();
    let c = f.tall(HubTab::Audio);
    let a = actions(&c);
    assert_eq!(a.iter().filter(|a| matches!(a, HubAction::Volume(_))).count(), 7);
    assert_eq!(a.iter().filter(|a| matches!(a, HubAction::Mute(_))).count(), 7);
    assert_eq!(c.cmds.iter().filter(|c| matches!(c, Cmd::VuMeter { .. })).count(), 7);
    assert!(a.contains(&HubAction::SetDefault("exec".into())));
    assert!(!a.contains(&HubAction::SetDefault("spk".into())), "already the default");
    assert!(texts(&c).iter().any(|t| t == "40%"));
    // The live drag value wins over the last snapshot.
    f.drag = Some((VolTarget::Session("s0".into()), 77));
    assert_eq!(texts(&f.tall(HubTab::Audio)).iter().filter(|t| *t == "77%").count(), 1);
    assert_eq!(
        secondary(&HubAction::Volume(VolTarget::Session("s0".into()))),
        Some(HubAction::Mute(VolTarget::Session("s0".into())))
    );
}

#[test]
fn obs_controls_chips_and_scripts() {
    let f = Fixture::full();
    let a = actions(&f.tall(HubTab::Obs));
    for want in [
        HubAction::ObsLaunch,
        HubAction::ObsStop,
        HubAction::ObsRecord,
        HubAction::ObsStream,
        HubAction::ObsReplay,
        HubAction::ObsSaveReplay,
        HubAction::Overlay,
        HubAction::ObsProfile("Genshin_Replay".into()),
        HubAction::ObsCollection("Game_Replay_30s".into()),
        HubAction::ObsScene("Scene number 13".into()),
        HubAction::RunScript("C:\\a.ps1".into()),
    ] {
        assert!(a.contains(&want), "{want:?}");
    }
    assert_eq!(a.iter().filter(|a| matches!(a, HubAction::RunScript(_))).count(), 1, "only with a script");
    for gone in [
        HubAction::GameMode,
        HubAction::PlanBalanced,
        HubAction::PlanHighPerf,
        HubAction::TrimRam,
        HubAction::LaunchRtss,
    ] {
        assert!(!a.contains(&gone), "{gone:?} lives in the gaming hub");
    }
}

#[test]
fn gaming_switches_pacing_caps_and_library() {
    let mut f = Fixture::full();
    f.game_state.rtss.installed = true;
    f.game_state.pacing.point_one_percent_low_fps = 96.4;
    f.game_state.pacing.window_secs = 30.0;
    f.game_state.pacing.max_frame_ms = 150.0;
    f.game_state.pacing.hitch_count = 1;
    let mut strip = vec![70u16; aether_games::pacing::STRIP_LEN];
    strip[20] = 1500;
    f.game_state.pacing.strip = strip.into();
    let c = f.tall(HubTab::Gaming);
    let (a, t) = (actions(&c), texts(&c));
    for want in [
        HubAction::GameMode,
        HubAction::PlanBalanced,
        HubAction::PlanHighPerf,
        HubAction::TrimRam,
        HubAction::LaunchRtss,
        HubAction::LaunchGame("steam://rungameid/1145350".into()),
        HubAction::LaunchGame("hyp://genshin".into()),
    ] {
        assert!(a.contains(&want), "{want:?}");
    }
    let caps = |a: &[HubAction]| -> Vec<u32> {
        a.iter()
            .filter_map(|a| match a {
                HubAction::SetRtssCap(f) => Some(*f),
                _ => None,
            })
            .collect()
    };
    assert_eq!(caps(&a), vec![141, 60, 120, 144, 0]);
    assert_eq!(a.iter().filter(|a| matches!(a, HubAction::LaunchGame(_))).count(), 3, "nothing to launch without a URI");
    for want in [
        "No game running", "Standby", "Average", "1% low", "0.1% low", "Frame time", "141", "117", "96",
        "7.1 / 8.5 ms", "Worst 150 ms · 1 hitch in 30 s", "97%", "Holding the 141 FPS cap", "141 · VRR", "Off",
        "Steam", "Epic Games", "HoYoPlay", "Custom", "Hades II", "Launch RTSS",
    ] {
        assert!(t.iter().any(|x| x == want), "missing {want}: {t:?}");
    }
    for gone in ["Stutters", "Refresh", "8.5 ms"] {
        assert!(!t.iter().any(|x| x == gone), "{gone} cell is gone");
    }
    // Frame-time strip: one flat bar per frame, the hitch in crit ink.
    let crit = f.cfg.theme.palette().crit;
    let bars = c.cmds.iter().filter(|cmd| matches!(cmd, Cmd::Fill { rect, radius, .. } if rect.w == 2.0 && *radius == 0.0)).count();
    assert_eq!(bars, aether_games::pacing::STRIP_LEN);
    assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, radius, color } if rect.w == 2.0 && *radius == 0.0 && *color == crit)));
    assert!(!t.iter().any(|x| x == "Hades2.exe" || x == "STEAM"), "no raw exe names or ALL-CAPS badges");

    f.game.rtss_running = true;
    f.game_state.rtss.running = true;
    f.game.active_game = Some("C:\\g\\GenshinImpact.exe".into());
    let c = f.tall(HubTab::Gaming);
    assert!(!actions(&c).contains(&HubAction::LaunchRtss));
    assert!(!actions(&c).contains(&HubAction::LaunchGame("hyp://genshin".into())), "already running");
    assert!(texts(&c).iter().any(|x| x == "Playing"));

    // The cap derives from the refresh rate until one is published; a preset is never listed twice.
    f.game_state.recommended_cap_fps = 0;
    assert_eq!(caps(&actions(&f.tall(HubTab::Gaming)))[0], 144 - f.cfg.gaming.auto_cap_margin_hz);
    f.game_state.recommended_cap_fps = 120;
    assert_eq!(caps(&actions(&f.tall(HubTab::Gaming))), vec![120, 60, 144, 0]);
    let idle = Fixture::empty();
    assert_eq!(caps(&actions(&idle.tall(HubTab::Gaming))), vec![60, 120, 144, 0]);
}

#[test]
fn schedule_lists_each_event_once() {
    let f = Fixture::full();
    let c = f.tall(HubTab::Schedule);
    let t = texts(&c);
    assert_eq!(t.iter().filter(|x| *x == "Next").count(), 1);
    assert_eq!(t.iter().filter(|x| *x == "Later").count(), 1);
    assert_eq!(t.iter().filter(|x| *x == "Opening shift").count(), 2, "hero and agenda");
    assert!(t.iter().any(|x| x == "10:00"), "time left");
    let a = actions(&c);
    for want in [HubAction::CalendarRefresh, HubAction::CalendarFolder, HubAction::OpenConfig] {
        assert!(a.contains(&want));
    }
}

#[test]
fn network_offers_device_and_vpn_actions() {
    let f = Fixture::full();
    let c = f.tall(HubTab::Network);
    let a = actions(&c);
    for want in [
        HubAction::VpnToggle("p".into()),
        HubAction::VpnToggle("t".into()),
        HubAction::UseAudio("exec".into()),
        HubAction::OpenStorage("shell:x".into()),
        HubAction::BluetoothSettings,
        HubAction::OpenLocalSend,
        HubAction::ReceiveFolder,
    ] {
        assert!(a.contains(&want), "{want:?}");
    }
    let t = texts(&c);
    for want in ["Open Proton", "Disconnect", "87%"] {
        assert!(t.iter().any(|x| x == want), "{want}");
    }
}

#[test]
fn files_filters_switch_lists_and_reveal_on_secondary_click() {
    let mut f = Fixture::full();
    let a = actions(&f.tall(HubTab::Files));
    assert!(a.contains(&HubAction::SelectFile { path: "C:\\a".into(), is_dir: false }));
    assert!(a.contains(&HubAction::ToggleSelect("C:\\a".into())));
    assert!(a.contains(&HubAction::Reveal("C:\\a".into())));
    assert_eq!(a.iter().filter(|a| **a == HubAction::OpenSettings).count(), 1, "header only: no Open Settings row");
    assert!(a.contains(&HubAction::Terminal { admin: true }) && a.contains(&HubAction::StartEverything));
    let folders = a.iter().filter(|a| matches!(a, HubAction::BrowseFolder(_))).count();
    assert_eq!(folders, default_favorite_folders().len());
    f.filter = FilesFilter::Recent;
    assert!(actions(&f.tall(HubTab::Files)).contains(&HubAction::SelectFile { path: "C:\\c".into(), is_dir: false }));
    f.filter = FilesFilter::Installed;
    let a = actions(&f.tall(HubTab::Files));
    assert_eq!(
        a.iter().filter(|a| matches!(a, HubAction::SelectFile { .. })).count(),
        1,
        "only apps with a location"
    );
    assert_eq!(secondary(&HubAction::OpenPath("x".into())), Some(HubAction::Reveal("x".into())));
    assert_eq!(
        secondary(&HubAction::SelectFile { path: "x".into(), is_dir: false }),
        Some(HubAction::Reveal("x".into()))
    );
    assert_eq!(secondary(&HubAction::BrowseFolder("C:\\tmp".into())), Some(HubAction::OpenFolder("C:\\tmp".into())));
    assert_eq!(secondary(&HubAction::Close), None);
}

#[test]
fn files_inline_browser_multi_select_and_visual_order() {
    let mut f = Fixture::full();
    f.browse_dir = Some("C:\\Shots".into());
    f.browse_entries = vec![
        FileEntry { name: "notes.txt".into(), path: "C:\\notes.txt".into(), is_dir: false, size_bytes: 42, ..Default::default() },
        FileEntry { name: "s0.png".into(), path: "C:\\s0.png".into(), is_dir: false, size_bytes: 1024, ..Default::default() },
        FileEntry { name: "sub".into(), path: "C:\\sub".into(), is_dir: true, ..Default::default() },
        FileEntry { name: "s1.png".into(), path: "C:\\s1.png".into(), is_dir: false, size_bytes: 2048, ..Default::default() },
    ];
    f.selected_paths = vec!["C:\\s0.png".into(), "C:\\notes.txt".into()];

    let view = f.view(HubTab::Files);
    let ordered = visible_selectable_paths(&view);
    assert_eq!(ordered, vec!["C:\\s0.png", "C:\\s1.png", "C:\\notes.txt", "C:\\sub"]);

    let c = f.tall(HubTab::Files);
    let a = actions(&c);
    for want in [
        HubAction::DragSelected,
        HubAction::CopySelectedFiles,
        HubAction::SendSelectedFiles,
        HubAction::ClearSelection,
        HubAction::BrowseClose,
        HubAction::OpenFolder(r"C:\Shots".into()),
        HubAction::BrowseFolder("C:\\".into()),
    ] {
        assert!(a.contains(&want), "missing {want:?}");
    }
    // Ctrl+A selects all (no button); "Open Ext" became "Open in <file manager>".
    assert!(!a.contains(&HubAction::SelectAllVisible));
    let t = texts(&c);
    assert!(t.iter().any(|x| x == "Open in File Explorer") && !t.iter().any(|x| x == "Open Ext"), "{t:?}");
    assert!(t.iter().any(|x| x == "Shots"), "breadcrumb ends at the folder");
    for (i, (r1, act1)) in c.hits.iter().enumerate() {
        for (r2, act2) in &c.hits[i + 1..] {
            let overlap = r1.intersect(r2).filter(|r| r.w > 0.01 && r.h > 0.01);
            assert!(overlap.is_none(), "inline browser overlap: {act1:?} ({r1:?}) vs {act2:?} ({r2:?})");
        }
    }
}

fn bitmaps(c: &C) -> Vec<(Rect, String)> {
    c.cmds
        .iter()
        .filter_map(|c| match c {
            Cmd::Bitmap { rect, path } | Cmd::BitmapRounded { rect, path, .. } => Some((*rect, path.clone())),
            _ => None,
        })
        .collect()
}

fn card_paths(c: &C) -> Vec<String> {
    c.hits
        .iter()
        .filter_map(|(_, a)| match a {
            HubAction::MediaCard(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn media_cards_are_clean_with_one_card_hit_and_a_winning_badge() {
    let f = Fixture::full();
    let c = f.tall(HubTab::Captures);
    let (a, t) = (actions(&c), texts(&c));
    let b = bitmaps(&c);
    // Five card-size thumbnails plus the crisp hero-size bitmap over the hero.
    assert_eq!(b.len(), 6);
    let heroes: Vec<_> = b.iter().filter(|(_, p)| p.starts_with("hero:")).collect();
    assert_eq!(heroes.len(), 1, "one hero key");
    let under = b.iter().find(|(_, p)| format!("hero:{p}") == heroes[0].1).expect("hero sits over its card bitmap");
    assert_eq!(under.0, heroes[0].0, "same rect");
    assert_eq!(heroes[0].1, hero_key(&under.1));
    assert!(c.cmds.iter().all(|c| !matches!(c, Cmd::Bitmap { .. })), "thumbnails are rounded bitmaps");
    for (r, path) in &b {
        assert!((r.w / r.h - 16.0 / 9.0).abs() < 0.01 && r.w > 270.0, "{path} {r:?}");
    }
    for want in ["Recording", "Replay", "62:05", "00:30", "2M · 1920×1080", "shot.png"] {
        assert!(t.iter().any(|x| x == want), "missing {want}");
    }
    for gone in ["DISCORD OK", "OVER 10 MB", "Copy File", "Copy Img", "LocalSend", "SHOT", "DL", "Discord upload limit", "✓"] {
        assert!(!t.iter().any(|x| x == gone), "{gone} is gone from the cards");
    }
    assert_eq!(t.iter().filter(|x| *x == "Recording").count(), 1, "chips on videos only");
    assert!(!a.iter().any(|a| matches!(
        a,
        HubAction::MediaCopyFile(_)
            | HubAction::MediaCopyImage(_)
            | HubAction::MediaConvert { .. }
            | HubAction::MediaLocalSend(_)
            | HubAction::SelectFile { .. }
            | HubAction::DragSelected
            | HubAction::CopySelectedFiles
            | HubAction::MediaPreview(_)
    )));
    let p = |n: &str| format!("C:\\m\\{n}");
    for name in ["shot.png", "rec.mkv", "replay.mp4", "dl.jpg", "dl.mp4"] {
        let path = p(name);
        let cards: Vec<_> = c.hits.iter().enumerate().filter(|(_, (_, a))| *a == HubAction::MediaCard(path.clone())).collect();
        assert_eq!(cards.len(), 1, "{name}");
        let (ci, (card, _)) = cards[0];
        let (bi, (badge, _)) = c
            .hits
            .iter()
            .enumerate()
            .find(|(_, (_, a))| *a == HubAction::ToggleSelect(path.clone()))
            .expect("badge");
        assert!(bi > ci, "badge pushed after the card");
        let thumb = b.iter().find(|(_, k)| *k == path).unwrap().0;
        assert!(card.contains((thumb.x + 0.1, thumb.y + 0.1)) && card.bottom() > thumb.bottom() + 30.0, "card spans thumbnail and caption");
        let center = |r: &Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        assert_eq!(crate::scene::hit_test(&c.hits, center(badge)), Some(HubAction::ToggleSelect(path.clone())));
        assert_eq!(crate::scene::hit_test(&c.hits, center(&thumb)), Some(HubAction::MediaCard(path.clone())));
        assert_eq!((badge.w, badge.h), (20.0, 20.0));
    }
    assert!(a.contains(&HubAction::MediaTab(MediaFilter::Clipboard)));
    assert_eq!(secondary(&HubAction::MediaPreview(Some("x".into()))), Some(HubAction::Reveal("x".into())));
    assert_eq!(secondary(&HubAction::MediaPreview(None)), None);

    // Selection: accent wash (no ring), filled badge and the count in the header.
    let mut f = Fixture::full();
    f.selected_paths = vec![p("shot.png")];
    let c = f.tall(HubTab::Captures);
    assert!(!c.cmds.iter().any(|c| matches!(c, Cmd::Stroke { .. })), "borderless cards");
    assert!(texts(&c).iter().any(|t| t == "1 selected"));
    assert!(!actions(&c).contains(&HubAction::DragSelected), "no selection toolbar on Media");
}

#[test]
fn media_menu_rows_follow_the_selection() {
    let f = Fixture::full();
    let v = f.view(HubTab::Captures);
    let p = |n: &str| format!("C:\\m\\{n}");
    let labels = |rows: &[MenuRow]| -> Vec<String> {
        rows.iter()
            .filter_map(|r| match r {
                MenuRow::Item { label, .. } => Some(label.clone()),
                MenuRow::Info(t) => Some(format!("info:{t}")),
                MenuRow::Separator => None,
            })
            .collect()
    };
    let still = media_menu(&v, &[p("shot.png")]);
    let l = labels(&still);
    for want in ["Preview", "Copy image", "Copy file", "Copy path", "Convert to PNG", "Convert to JPG", "Convert to JPG (white background)", "Convert to WebP (lossless)", "Send via LocalSend", "Open", "Reveal in File Explorer"] {
        assert!(l.iter().any(|x| x == want), "{want}");
    }
    assert!(!l.iter().any(|x| x.starts_with("info:")), "under the Discord limit: no caption");
    assert!(still.iter().any(|r| matches!(r, MenuRow::Item { action: HubAction::MediaConvert { format, .. }, .. } if format == "webp")));

    let video = labels(&media_menu(&v, &[p("dl.mp4")]));
    assert!(!video.iter().any(|x| x.starts_with("Convert") || x == "Copy image"));
    assert!(video.iter().any(|x| x == "info:11M · over Discord 10 MB"), "{video:?}");

    let multi = media_menu(&v, &[p("shot.png"), p("rec.mkv"), p("dl.jpg")]);
    let l = labels(&multi);
    assert!(l.iter().any(|x| x == "Copy 3 files") && l.iter().any(|x| x == "Send 3 via LocalSend"));
    assert!(l.iter().any(|x| x == "Convert 2 images to PNG"), "{l:?}");
    assert!(multi.iter().any(|r| matches!(r, MenuRow::Item { action: HubAction::MediaCopySelection, .. })));
    assert!(multi.iter().any(|r| matches!(r, MenuRow::Item { action: HubAction::ClearSelection, .. })));
    assert!(media_menu(&v, &[]).is_empty());
}

#[test]
fn media_filters_segmented_and_fallback() {
    let mut f = Fixture::full();
    let a = actions(&f.tall(HubTab::Captures));
    let segs: Vec<_> = a.iter().filter(|a| matches!(a, HubAction::MediaTab(_))).collect();
    assert_eq!(segs.len(), 5);

    for (tab, n) in [
        (MediaFilter::All, 5),
        (MediaFilter::Screenshots, 1),
        (MediaFilter::Recordings, 2),
        (MediaFilter::Downloads, 2),
        (MediaFilter::Clipboard, 0),
    ] {
        f.media_tab = tab;
        let shown = visible_selectable_paths(&f.view(HubTab::Captures));
        let drawn = card_paths(&f.tall(HubTab::Captures));
        assert_eq!(shown.len(), n, "{tab:?}");
        assert_eq!(shown, drawn, "selection order matches the grid");
    }

    f.media.clear();
    f.media_tab = MediaFilter::All;
    assert_eq!(bitmaps(&f.tall(HubTab::Captures)).len(), 9, "screenshots stand in (+ hero key)");
    f.media_tab = MediaFilter::Recordings;
    assert!(bitmaps(&f.tall(HubTab::Captures)).is_empty());
}

#[test]
fn media_lightbox_fits_the_panel_and_closes() {
    let mut f = Fixture::full();
    f.media_preview = Some("C:\\m\\shot.png".into());
    let view = f.view(HubTab::Captures);
    let (c, content) = build(&view, HEIGHT, 0.0, None);
    assert_eq!(max_scroll(content, HEIGHT), 0.0, "visible without scrolling");
    let b = bitmaps(&c);
    assert_eq!(b.iter().map(|(_, p)| p.as_str()).collect::<Vec<_>>(), ["C:\\m\\shot.png", "preview:C:\\m\\shot.png"]);
    let r = b[0].0;
    assert!((r.w / r.h - 16.0 / 9.0).abs() < 0.02 && r.w > 590.0 && r.x >= L && r.right() <= R);
    let a = actions(&c);
    let p = "C:\\m\\shot.png".to_string();
    assert!(a.contains(&HubAction::MediaPreview(None)));
    assert!(a.contains(&HubAction::MediaMenu(p.clone())), "one More button opens the menu");
    assert!(!a.iter().any(|a| matches!(a, HubAction::MediaCopyFile(_) | HubAction::MediaConvert { .. } | HubAction::MediaLocalSend(_))));
    assert!(!texts(&c).iter().any(|t| t.contains("DISCORD")));
    assert_eq!(visible_selectable_paths(&view), vec![p]);
    // A vanished file still offers a way back.
    f.media_preview = Some("C:\\gone.png".into());
    assert!(actions(&f.tall(HubTab::Captures)).contains(&HubAction::MediaPreview(None)));
}

#[test]
fn clipboard_lists_text_images_and_files() {
    let mut f = Fixture::full();
    f.media_tab = MediaFilter::Clipboard;
    let c = f.tall(HubTab::Captures);
    let (a, t) = (actions(&c), texts(&c));
    for id in [7, 8, 9] {
        assert_eq!(a.iter().filter(|x| **x == HubAction::ClipCopy(id)).count(), 1, "whole row copies");
    }
    assert!(!a.contains(&HubAction::ClipClear), "Clear history lives in the right-click menu");
    assert!(!t.iter().any(|x| x == "Copy" || x == "Clear History"));
    for want in ["hello", "a.txt", "Image 640×480", "Text · Code.exe · 5 B · 2m ago"] {
        assert!(t.iter().any(|x| x == want), "missing {want}");
    }
    assert_eq!(bitmaps(&c).iter().map(|(_, p)| p.as_str()).collect::<Vec<_>>(), ["clip:8"]);
    assert!(clipboard_menu(&f.clipboard[0])
        .iter()
        .any(|r| matches!(r, MenuRow::Item { action: HubAction::ClipClear, danger: true, .. })));
    f.clipboard.clear();
    assert!(!actions(&f.tall(HubTab::Captures)).iter().any(|a| matches!(a, HubAction::ClipCopy(_))));
}

#[test]
fn productivity_notes_and_timer_without_theme_picker() {
    let f = Fixture::full();
    let a = actions(&f.tall(HubTab::Productivity));
    let ids: Vec<u64> = a
        .iter()
        .filter_map(|a| match a {
            HubAction::ToggleNote(id) => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(ids, vec![3, 2, 1], "newest first");
    let t = texts(&f.tall(HubTab::Productivity));
    assert!(!t.iter().any(|x| x == "Theme"), "theme lives in Settings › Appearance");
    for want in [HubAction::Focus(25), HubAction::Break(5), HubAction::PauseResume, HubAction::ResetTimer, HubAction::CycleLayout] {
        assert!(a.contains(&want), "{want:?}");
    }
}

#[test]
fn ages() {
    assert_eq!(age(100, 70), "30s");
    assert_eq!(age(10_000, 0), "2h");
    assert_eq!(age(0, 500), "0s");
}

#[test]
fn tail_keeps_the_end() {
    assert_eq!(tail("abc", 5), "abc");
    assert_eq!(tail("żółćabc", 4), "…abc");
}

// ---- Bar + island (shared fixtures with the hubs) -------------------------------------------

fn bar_canvas(f: &Fixture, island: &crate::island::IslandState, w: f32) -> crate::scene::Canvas<crate::bar_ui::HitAction> {
    let measure = |s: &str, _: Font| s.chars().count() as f32 * 6.5;
    let data = crate::bar_ui::BarData {
        cfg: &f.cfg,
        snap: &f.snap,
        ai: &f.ai,
        schedule: &f.schedule,
        vpn: &f.vpn,
        devices: &f.devices,
        localsend: &f.localsend,
        obs: &f.obs,
        game: &f.game,
        pacing: &f.game_state.pacing,
        pomo: &f.pomo,
        island,
        hitch_ms: None,
        rec_alpha: 0xB0,
        shots: crate::bar_ui::ShotsPill { latest: Some("C:\\s0.png"), unseen: 2, scale: 1.0 },
        win_key_active: false,
        overlay_on: false,
        now: NOW,
        hover: None,
        glow: &|_| 0.0,
        measure: &measure,
    };
    crate::bar_ui::build(&data, w, 32.0, None)
}

fn live_island(f: &Fixture) -> crate::island::IslandState {
    let pal = f.cfg.theme.palette();
    let inp = crate::island::IslandInputs {
        snap: &f.snap,
        game: &f.game,
        obs: &f.obs,
        pomo: &f.pomo,
        schedule: &f.schedule,
        overlay_on: false,
        toast: None,
        now: NOW,
    };
    let measure = |s: &str, _: Font| s.chars().count() as f32 * 7.0;
    let mut anim = crate::island::IslandAnim::default();
    anim.step(&inp, &pal, 0xD4AF37FF, &measure, 0.0, false, false);
    anim.state
}

fn bar_texts(c: &crate::scene::Canvas<crate::bar_ui::HitAction>) -> Vec<String> {
    c.cmds
        .iter()
        .filter_map(|c| match c {
            Cmd::Text { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn bar_ai_pill_and_hub_agree_on_remaining_percent() {
    let f = Fixture::full();
    let (ready, total, lefts) = crate::bar_ui::ai_ready_counts(&f.ai);
    // 12 / 95 / 70 % used → the tightest window has 5% left, and stale accounts are not ready.
    assert_eq!((ready, total), (0, 5));
    assert_eq!(lefts, vec![5.0; 5], "values are % left, not % used");
    assert!(texts(&f.tall(HubTab::AiUsage)).iter().any(|t| t == "0/5 accounts ready"));
    let c = bar_canvas(&f, &crate::island::IslandState::default(), 2560.0);
    let t = bar_texts(&c);
    assert!(t.iter().any(|x| x == "5% left"), "{t:?}");
    assert!(!t.iter().any(|x| x == "0/5" || x.contains("Gemini") || x.contains("Antigravity")), "{t:?}");
}

#[test]
fn bar_shows_one_obs_element_while_recording_and_stays_circle_free() {
    use crate::bar_ui::HitAction;
    let mut f = Fixture::full();
    f.obs.recording = true;
    f.obs.record_timecode = "00:04:12.400".into();
    f.schedule = ScheduleSnapshot::default();
    let island = live_island(&f);
    assert!(matches!(island.activity.kind, crate::island::IslandKind::Recording { .. }));
    assert_eq!(island.activity.compact_label, "Rec 04:12");
    for w in [2560.0, 1280.0, 900.0] {
        let c = bar_canvas(&f, &island, w);
        assert!(!c.hits.iter().any(|(_, a)| *a == HitAction::IslandPrimary), "{w}: no duplicate strip");
        assert_eq!(c.hits.iter().filter(|(_, a)| *a == HitAction::Hub(HubTab::Obs)).count(), 1, "{w}");
        let t = bar_texts(&c);
        // Narrow bars may show the OBS pill as its square only, never twice.
        assert!(t.iter().filter(|x| x.contains("04:12")).count() <= 1, "{w}: {t:?}");
        if w >= 2560.0 {
            assert!(t.iter().any(|x| x == "Rec 04:12"), "{t:?}");
        }
        for cmd in &c.cmds {
            if let Cmd::Fill { rect, radius, .. } | Cmd::Stroke { rect, radius, .. } | Cmd::BitmapRounded { rect, radius, .. } = cmd {
                assert!(*radius <= rect.w.min(rect.h) * 0.4 + 0.001, "{w}: {cmd:?}");
            }
        }
        // The breathing square carries the pulse alpha; the glyph is gone.
        assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, radius, color } if rect.w == 8.0 && rect.h == 8.0 && *radius == 2.0 && color & 0xFF == 0xB0)));
    }
}

#[test]
fn bar_gaming_pill_replaces_the_game_strip_and_gpu_drops_fps() {
    use crate::bar_ui::HitAction;
    let mut f = Fixture::full();
    f.schedule = ScheduleSnapshot::default();
    f.obs = ObsSnapshot { running: true, replay_active: true, ..Default::default() };
    f.game.active_game = Some("GenshinImpact.exe".into());
    f.game_state.pacing = FramePacingStats { live_fps: 118.0, avg_fps: 118.0, one_percent_low_fps: 96.0, ..Default::default() };
    f.snap.gpu = GpuTelemetry { active: true, load_pct: 91.0, fps: Some(118.0), frame_time_ms: Some(8.4), ..Default::default() };
    let island = live_island(&f);
    assert_eq!(island.activity.compact_label, "Genshin · Replay");
    let c = bar_canvas(&f, &island, 2560.0);
    assert!(!c.hits.iter().any(|(_, a)| *a == HitAction::IslandPrimary));
    let t = bar_texts(&c);
    assert!(t.iter().any(|x| x == "118 fps · 1% 96"), "{t:?}");
    assert!(t.iter().any(|x| x == "Replay"), "OBS pill shows the armed buffer: {t:?}");
    assert!(!t.iter().any(|x| x.contains("FPS")), "GPU pill must not repeat FPS: {t:?}");
    assert!(t.iter().any(|x| x == "2"), "Shots unseen badge: {t:?}");
}

#[test]
fn bar_hides_clickless_custom_modules_and_uses_sentence_case() {
    use crate::bar_ui::HitAction;
    let mut f = Fixture::full();
    f.cfg.bar_layout.modules.push(BarModuleConfig {
        id: BarModuleId::Custom("weather".into()),
        zone: BarZone::Left,
        display_mode: BarDisplayMode::IconAndText,
        ..Default::default()
    });
    f.snap.audio.muted = true;
    let c = bar_canvas(&f, &crate::island::IslandState::default(), 2560.0);
    let t = bar_texts(&c);
    assert!(!t.iter().any(|x| x == "weather"), "{t:?}");
    assert!(t.iter().any(|x| x == "Muted"), "{t:?}");
    for caps in ["MUTE", "REC", "ARMED", "FOCUS", "NO VPN"] {
        assert!(!t.iter().any(|x| x.contains(caps)), "{caps}: {t:?}");
    }
    assert!(c.hits.iter().all(|(_, a)| !matches!(a, HitAction::IslandPrimary)));
}
