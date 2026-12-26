use super::*;
use aether_types::{TaskbarMode, ThemeName};

const USER: &str = "Sam Doe";

fn measure(s: &str, f: Font) -> f32 {
    let per = match f {
        Font::MonoBig => 13.0,
        Font::Small => 6.2,
        _ => 7.0,
    };
    s.chars().count() as f32 * per
}

fn measure_prefix(s: &str, idx: usize, f: Font) -> f32 {
    measure(&s.chars().take(idx).collect::<String>(), f)
}

fn make_item(title: &str, cat: LauncherCategory, action: LauncherAction) -> LauncherItem {
    LauncherItem { title: title.into(), subtitle: "sub".into(), category: cat, score: 10, action }
}

fn app_item(title: &str, path: &str) -> LauncherItem {
    let action = LauncherAction::LaunchApp { path: path.into(), args: None };
    LauncherItem { subtitle: path.into(), ..make_item(title, LauncherCategory::App, action) }
}

fn apps(n: usize) -> Vec<LauncherItem> {
    (0..n).map(|i| app_item(&format!("App {i}"), &format!(r"C:\Apps\{i}.exe"))).collect()
}

fn copy(text: &str) -> LauncherAction {
    LauncherAction::CopyText(text.into())
}

fn answer(kind: AnswerKind) -> LauncherAnswer {
    let (source, source_label, result, result_label, note) = match kind {
        AnswerKind::Calculation => ("2+2*8", "", "18", "", ""),
        AnswerKind::Currency => ("100", "USD", "92.13", "EUR", "ER-API · 1 Dec"),
        AnswerKind::Translation => ("hello", "English", "cześć", "Polski", "Google Translate"),
    };
    LauncherAnswer {
        kind,
        source: source.into(),
        source_label: source_label.into(),
        result: result.into(),
        result_label: result_label.into(),
        note: note.into(),
        pending: false,
        stale: false,
    }
}

fn answer_items(a: &LauncherAnswer, rows: usize) -> Vec<LauncherItem> {
    let text = if a.pending { "" } else { a.result.as_str() };
    let mut items = vec![make_item("answer", LauncherCategory::Currency, copy(text))];
    items.extend(apps(rows));
    items
}

fn pin_tiles(n: usize) -> Vec<PinTile> {
    (0..n)
        .map(|i| {
            let path = format!(r"C:\Pins\Tool {i}.lnk");
            let action = LauncherAction::LaunchApp { path: path.clone(), args: None };
            PinTile { title: format!("Tool {i}"), action, icon: Some(path) }
        })
        .collect()
}

fn recent_tiles(n: usize) -> Vec<RecentTile> {
    (0..n)
        .map(|i| {
            let path = format!(r"C:\Recent\Tool {i}.lnk");
            let action = LauncherAction::LaunchApp { path: path.clone(), args: None };
            RecentTile { title: format!("Recent {i}"), action, icon: Some(path), when: "5 min ago".into(), frequent: false }
        })
        .collect()
}

/// `n` apps spread over the alphabet, already A–Z.
fn catalog_apps(n: usize) -> Vec<CatalogApp> {
    let mut out: Vec<CatalogApp> = (0..n)
        .map(|i| {
            let name = format!("{}app {i:02}", (b'A' + (i % 26) as u8) as char);
            CatalogApp { target: format!(r"C:\Start\{name}.lnk"), name, packaged: false, last_used: None, uses: 0 }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[derive(Default)]
struct Fixture {
    cfg: Config,
    mode: LauncherMode,
    tab: AppsTab,
    query: &'static str,
    items: Vec<LauncherItem>,
    answer: Option<LauncherAnswer>,
    selected: usize,
    glance: Option<Glance>,
    locked: bool,
    icons: IconMap,
    live: LiveControl,
    confirm: Option<LauncherItem>,
    toast: Option<(&'static str, bool)>,
    pins: Vec<PinTile>,
    recents: Vec<RecentTile>,
    az: Vec<CatalogApp>,
    grid_sel: usize,
    az_sel: usize,
    fade_old: Vec<Cmd>,
    /// `(out_alpha, in_alpha, in_offset)`.
    fade: Option<(f32, f32, f32)>,
    /// Blink phase: the caret is hidden.
    caret_off: bool,
    /// Every OS replacement off (footer "Desktop: Companion ›").
    companion: bool,
    /// Selection pill in view space.
    pill: Option<Rect>,
    /// Pixel scroll of the list.
    scroll: Option<f32>,
    /// Window rim and search field aura frames.
    aura: AuraFrame,
    search_aura: AuraFrame,
    /// Live data of the widget row (shown when `cfg` and `query` allow it).
    widgets: WidgetData,
    widget_sel: Option<WidgetId>,
    composing: bool,
}

impl Fixture {
    fn selecting(items: Vec<LauncherItem>, selected: usize) -> Self {
        let live = live_for(&items[selected].action);
        Self { query: "query", items, selected, live, ..Default::default() }
    }

    fn answering(a: LauncherAnswer, rows: usize, selected: usize) -> Self {
        Self { answer: Some(a.clone()), ..Self::selecting(answer_items(&a, rows), selected) }
    }

    fn apps_mode(tab: AppsTab) -> Self {
        Self {
            mode: LauncherMode::Apps,
            tab,
            pins: pin_tiles(8),
            recents: recent_tiles(3),
            az: catalog_apps(40),
            ..Default::default()
        }
    }

    fn row(&self) -> Option<Row> {
        let items = widgets::eligible(&self.cfg, view_of(self.mode, self.tab, self.query, false), self.query, self.composing);
        Row::new(items, 0, self.widget_sel, 1.0, &DesignTokens::from_config(&self.cfg))
    }

    fn build(&self) -> (Canvas<LaunchHit>, Rect) {
        self.build_measured(&measure, &measure_prefix)
    }

    fn build_measured(
        &self,
        measure: &dyn Fn(&str, Font) -> f32,
        measure_prefix: &dyn Fn(&str, usize, Font) -> f32,
    ) -> (Canvas<LaunchHit>, Rect) {
        let tokens = DesignTokens::from_config(&self.cfg);
        let row = self.row();
        let entries = idle_entries(&self.cfg, &self.items);
        let idle = row.as_ref().map_or(entries.clone(), |r| r.fit(entries));
        let cards = row.as_ref().map(|r| self.widgets.cards(r)).unwrap_or_default();
        let az_layout = all_apps::layout(&self.az);
        let mut view = LauncherView {
            cfg: &self.cfg,
            mode: self.mode,
            tab: self.tab,
            query: self.query,
            cursor: self.query.len(),
            selection: None,
            caret_on: !self.caret_off,
            scroll_x: 0.0,
            clip_mode: false,
            items: &self.items,
            answer: self.answer.as_ref(),
            fresh: true,
            selected: self.selected,
            scroll: 0.0,
            pill: None,
            idle: &idle,
            idle_selected: 0,
            widgets: row.as_ref().map(|row| WidgetsView {
                row,
                cards: &cards,
                selected: self.widget_sel,
                keyboard: self.widget_sel.is_some(),
            }),
            pins: &self.pins,
            recents: &self.recents,
            grid_sel: self.grid_sel,
            drag: None,
            az: &self.az,
            az_layout: &az_layout,
            az_sel: self.az_sel,
            glance: self.glance.as_ref(),
            locked: self.locked,
            confirm: self.confirm.as_ref(),
            toast: self.toast,
            user: USER,
            measure,
            measure_prefix,
            tokens: &tokens,
            icons: &self.icons,
            live: &self.live,
            hair: 1.0,
            fade: self.fade.map(|(out_alpha, in_alpha, in_offset)| FadeView {
                old: &self.fade_old,
                out_alpha,
                in_alpha,
                in_offset,
            }),
            tiles: None,
            segment: None,
            companion: self.companion,
        };
        let target = content_pill(&view);
        if let Some((list, h)) = scroll_frame(&view) {
            let mut s = SmoothScroll::default();
            s.set_max((h - list.h).max(0.0));
            if let Some(r) = target {
                s.ensure_visible((r.y - list.y - spotlight::HEADER_H).max(0.0), r.bottom() - list.y, list.h, 0.0);
            }
            s.jump_to(s.target());
            view.scroll = s.offset();
        }
        view.pill = target.map(|r| Rect { y: r.y - view.scroll, ..r });
        if let Some(p) = self.pill {
            view.pill = Some(p);
        }
        if let Some(y) = self.scroll {
            view.scroll = y;
        }
        build(&view, None)
    }

    /// The committed display list (icons spliced in), as `paint` presents it.
    fn ui_cmds(&self) -> Vec<UiCmd> {
        let mut cmds = compose_ui_cmds(&self.build().0.cmds, &self.icons);
        cmds.extend(aura_cmds(&DesignTokens::from_config(&self.cfg), self.aura, self.search_aura));
        cmds
    }
}

unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: default handling for a test window.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Hidden layered popup sized like the launcher at `dpi`, destroyed on drop.
struct TestLayered(HWND);

impl TestLayered {
    fn new(dpi: u32) -> Self {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, RegisterClassExW, WNDCLASSEXW, WS_POPUP};
        // SAFETY: idempotent class registration and a hidden window owned by the test.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(test_wndproc),
                hInstance: hinst.into(),
                lpszClassName: w!("AetherLauncherTestLayered"),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                w!("AetherLauncherTestLayered"),
                w!("AetherLauncherTest"),
                WS_POPUP,
                0,
                0,
                appbar::scale_px(WIDTH, dpi),
                appbar::scale_px(HEIGHT, dpi),
                None,
                None,
                Some(hinst.into()),
                None,
            );
            Self(hwnd.unwrap())
        }
    }
}

impl Drop for TestLayered {
    fn drop(&mut self) {
        // SAFETY: own window on this thread.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
        }
    }
}

#[test]
fn caret_blink_presents_a_dirty_rect_never_a_full_frame() {
    use aether_ui::dirty::Dirty;
    let mut f = Fixture { query: "notes", ..Default::default() };
    let on = f.ui_cmds();
    f.caret_off = true;
    let off = f.ui_cmds();
    let full_px = i64::from(appbar::scale_px(WIDTH, 144)) * i64::from(appbar::scale_px(HEIGHT, 144));
    let mut diff = crate::cmd_dirty::CmdDirty::default();
    assert_eq!(diff.diff(&on, (WIDTH, HEIGHT), 1.5), Dirty::Full, "first frame");
    assert_eq!(diff.diff(&on, (WIDTH, HEIGHT), 1.5), Dirty::None, "idle repaint renders nothing");
    let Dirty::Rect(r) = diff.diff(&off, (WIDTH, HEIGHT), 1.5) else { panic!("blink must be a dirty rect") };
    assert!(r.area() * 100 < full_px, "caret only: {r:?}");

    // Real commits through `UpdateLayeredWindowIndirect`: blinks are never full 720x560 frames.
    let tokens = DesignTokens::from_config(&f.cfg);
    let gfx = aether_ui::gfx::Gfx::new().unwrap();
    let window = TestLayered::new(144);
    let (w, h) = (appbar::scale_px(WIDTH, 144), appbar::scale_px(HEIGHT, 144));
    let mut surface = LayeredSurface::default();
    let mut diff = crate::cmd_dirty::CmdDirty::default();
    let mut present = |cmds: &[UiCmd]| {
        let dirty = diff.diff(cmds, (WIDTH, HEIGHT), 1.5).as_present();
        let frame = aether_ui::present::Frame { dirty, alpha: 255, ..aether_ui::present::Frame::new(w, h, 144, &tokens, cmds) };
        surface.present(&gfx, window.0, &frame).unwrap()
    };
    assert_eq!(present(&on), Presented::Full);
    for i in 0..6 {
        let out = present(if i % 2 == 0 { &off } else { &on });
        match out {
            Presented::Dirty(r) => assert!(r.area() * 100 < full_px, "blink {i}: {r:?}"),
            Presented::Full => panic!("blink {i} committed a full frame"),
        }
    }
}

#[test]
fn typing_pulse_redraws_only_the_search_band_and_auras_rest_at_zero() {
    use aether_ui::dirty::Dirty;
    let mut a = AuraBloom::default();
    a.pulse();
    let mut f = Fixture { query: "no", ..Default::default() };
    let full_px = i64::from(appbar::scale_px(WIDTH, 96)) * i64::from(appbar::scale_px(HEIGHT, 96));
    let mut diff = crate::cmd_dirty::CmdDirty::default();
    diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0);
    let mut steps = 0;
    while a.step(1.0 / 60.0) {
        f.search_aura = a.frame();
        match diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0) {
            Dirty::Rect(r) => {
                assert!(r.b <= (SEARCH_H + 14.0) as i32, "pulse {steps} leaves the search band: {r:?}");
                assert!(r.area() * 4 < full_px, "pulse {steps}: {r:?}");
            }
            Dirty::None => {}
            Dirty::Full => panic!("pulse {steps} redrew the whole launcher"),
        }
        steps += 1;
    }
    assert!(steps > 10);
    // Settled: no aura command at all, and the caret blink stays a dirty rect.
    f.search_aura = a.frame();
    assert_eq!(a.frame().intensity, 0.0);
    assert!(aura_cmds(&DesignTokens::from_config(&f.cfg), AuraFrame::default(), a.frame()).is_empty());
    diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0);
    f.caret_off = true;
    assert!(matches!(diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0), Dirty::Rect(_)));
    // The boot sweep draws clamped rounded strokes only (zero circles).
    let boot = aura_cmds(&DesignTokens::from_config(&f.cfg), AuraFrame { intensity: 1.0, angle_deg: 30.0, bloom: 1.0 }, AuraFrame { intensity: 1.0, angle_deg: 0.0, bloom: 0.5 });
    assert_eq!(boot.len(), 6);
    for c in &boot {
        let UiCmd::GradStrokeRect { rect, radius, .. } = c else { panic!("unexpected {c:?}") };
        assert!(*radius <= 0.4 * rect.w.min(rect.h) + 1e-3);
    }
}

#[test]
fn window_picker_menu_offers_wm_actions_but_never_experimental_ones_for_games() {
    use aether_wm::WinAction as W;
    let all = window_actions(false);
    assert!(all.iter().any(|(_, _, a)| *a == W::ToggleTopmost) && all.iter().any(|(_, _, a)| *a == W::Center));
    assert!(all.iter().any(|(_, _, a)| matches!(a, W::Opacity(_))) && all.iter().any(|(_, _, a)| *a == W::ToggleBorderless));
    let game = window_actions(true);
    assert!(game.iter().all(|(_, _, a)| matches!(a, W::ToggleTopmost | W::Center)), "{game:?}");
    let item = window_items(&[PickerWindow { hwnd: 77, app: "notes".into(), title: "Notes".into() }], "")[0].clone();
    let m = row_menu(&item, &Config::default(), &[]);
    assert!(m.cmds.iter().any(|c| matches!(c, MenuCmd::Window(77, W::Center))));
    assert!(m.cmds.iter().any(|c| matches!(c, MenuCmd::Window(77, W::ToggleTopmost))));
}

#[test]
fn pill_glide_and_list_scroll_stay_inside_their_regions() {
    use aether_ui::dirty::Dirty;
    let items: Vec<LauncherItem> = apps(30);
    let mut f = Fixture::selecting(items, 0);
    let list = results_rect(None, f.build().0.hits.iter().any(|_| false));
    let row = |y: f32| Rect::new(list.x, y, list.w, ROW_H);
    f.pill = Some(row(list.y + 30.0));
    let mut diff = crate::cmd_dirty::CmdDirty::default();
    diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0);
    // A glide step moves the pill by a few DIPs: only around the pill is redrawn.
    f.pill = Some(row(list.y + 36.0));
    let Dirty::Rect(r) = diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0) else { panic!("pill step must be dirty") };
    // The pill's old and new place, plus at most the one row drawn right after it.
    assert!(r.height() <= (2.0 * ROW_H) as i32 && r.t >= list.y as i32 && r.b <= (list.y + 36.0 + ROW_H + 2.0) as i32, "{r:?}");
    // Scrolling the list never dirties the search bar or the footer.
    f.scroll = Some(20.0);
    match diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0) {
        Dirty::Rect(r) => assert!(r.t >= (BODY_Y - 2.0) as i32 && r.b <= (FOOTER_Y + 2.0) as i32, "{r:?}"),
        Dirty::Full => {}
        Dirty::None => panic!("scroll must redraw the list"),
    }
}

fn texts(c: &Canvas<LaunchHit>) -> Vec<&str> {
    c.cmds
        .iter()
        .filter_map(|cmd| match cmd {
            Cmd::Text { text, .. } => Some(&**text),
            _ => None,
        })
        .collect()
}

fn text_cmd<'a>(c: &'a Canvas<LaunchHit>, want: &str) -> (Rect, Font, u32) {
    let found = c.cmds.iter().find_map(|cmd: &'a Cmd| match cmd {
        Cmd::Text { text, rect, font, color, .. } if &**text == want => Some((*rect, *font, *color)),
        _ => None,
    });
    found.unwrap_or_else(|| panic!("no text {want:?}"))
}

fn strokes(c: &Canvas<LaunchHit>) -> Vec<f32> {
    c.cmds.iter().filter_map(|cmd| if let Cmd::Stroke { radius, .. } = cmd { Some(*radius) } else { None }).collect()
}

fn is_chrome(h: &LaunchHit) -> bool {
    matches!(
        h,
        LaunchHit::InputBox
            | LaunchHit::Actions
            | LaunchHit::Lock
            | LaunchHit::Segment(_)
            | LaunchHit::Glance(_)
            | LaunchHit::FooterWindows
            | LaunchHit::FooterAether
            | LaunchHit::FooterPower
            | LaunchHit::FooterDesktop
    )
}

fn assert_clean_hits(c: &Canvas<LaunchHit>) {
    for (i, (r1, h1)) in c.hits.iter().enumerate() {
        assert!(r1.x >= 0.0 && r1.right() <= WIDTH + 0.5, "{h1:?} {r1:?}");
        assert!(r1.y >= 0.0 && r1.bottom() <= HEIGHT + 0.5, "{h1:?} {r1:?}");
        for (r2, h2) in &c.hits[i + 1..] {
            let overlap = r1.intersect(r2).is_some_and(|o| o.w > 0.5 && o.h > 0.5);
            assert!(!overlap, "{h1:?} {r1:?} overlaps {h2:?} {r2:?}");
        }
    }
}

/// Every rounded shape keeps `radius <= 0.4 * min(w, h)`; transforms never scale.
fn assert_geometry(c: &Canvas<LaunchHit>) {
    for cmd in &c.cmds {
        match cmd {
            Cmd::Fill { rect, radius, .. }
            | Cmd::Stroke { rect, radius, .. }
            | Cmd::BitmapRounded { rect, radius, .. } => {
                assert!(*radius <= 0.4 * rect.w.min(rect.h) + 0.01, "radius {radius} on {rect:?}");
            }
            Cmd::PushTransform { scale, .. } => assert_eq!(*scale, 1.0, "no root scale"),
            _ => {}
        }
    }
}

// ---------- Modes, views, toggling ----------

#[test]
fn mode_hotkeys_open_switch_or_hide() {
    use LauncherMode::{Apps, Spotlight};
    assert_eq!(toggle_step(false, Spotlight, Apps), ToggleStep::Open);
    assert_eq!(toggle_step(false, Apps, Apps), ToggleStep::Open);
    assert_eq!(toggle_step(true, Apps, Apps), ToggleStep::SameMode);
    assert_eq!(toggle_step(true, Spotlight, Apps), ToggleStep::Switch);
    assert_eq!(toggle_step(true, Apps, Spotlight), ToggleStep::Switch);
}

#[test]
fn typing_escalates_to_results_in_either_mode() {
    use LauncherMode::{Apps, Spotlight};
    assert_eq!(view_of(Spotlight, AppsTab::AllApps, "", false), View::Deck);
    assert_eq!(view_of(Apps, AppsTab::Pinned, "", false), View::Pinned);
    assert_eq!(view_of(Apps, AppsTab::AllApps, "  ", false), View::AllApps);
    assert_eq!(view_of(Apps, AppsTab::Pinned, "c", false), View::Results);
    assert_eq!(view_of(Apps, AppsTab::AllApps, "", true), View::Results);
    assert_eq!(view_of(Spotlight, AppsTab::Pinned, "x", false), View::Results);
}

#[test]
fn both_modes_share_one_fixed_size() {
    let mut l = Launcher { rest: (100, 100), ..Default::default() };
    l.monitor.dpi = 96;
    for mode in [LauncherMode::Apps, LauncherMode::Spotlight] {
        l.mode = mode;
        let r = rest_rect(&l);
        assert_eq!((r.right - r.left, r.bottom - r.top), (720, 560));
    }
    let pinned = Fixture::apps_mode(AppsTab::Pinned).build().0;
    let deck = Fixture { items: apps(9), ..Default::default() }.build().0;
    for c in [pinned, deck] {
        let Cmd::Fill { rect, .. } = &c.cmds[0] else { panic!("root first") };
        assert_eq!(*rect, Rect::new(0.0, 0.0, WIDTH, HEIGHT));
    }
}

#[test]
fn placeholders_follow_the_mode() {
    let (c, _) = Fixture::apps_mode(AppsTab::Pinned).build();
    assert!(texts(&c).contains(&"Search apps"));
    let (c, _) = Fixture { items: apps(3), ..Default::default() }.build();
    assert!(texts(&c).contains(&"Search apps, files, commands…"));
}

#[test]
fn every_view_in_every_theme_is_calm() {
    for theme in ThemeName::all() {
        let cfg = Config { theme: *theme, ..Default::default() };
        let fixtures = [
            Fixture { cfg: cfg.clone(), items: apps(9), ..Default::default() },
            Fixture { cfg: cfg.clone(), ..Fixture::apps_mode(AppsTab::Pinned) },
            Fixture { cfg: cfg.clone(), az_sel: 30, ..Fixture::apps_mode(AppsTab::AllApps) },
            Fixture { cfg: cfg.clone(), ..Fixture::selecting(apps(14), 3) },
            Fixture { cfg: cfg.clone(), ..Fixture::answering(answer(AnswerKind::Currency), 6, 2) },
        ];
        for f in fixtures {
            let (c, _) = f.build();
            let chrome = c.hits.iter().filter(|(_, h)| is_chrome(h)).count();
            assert!(chrome <= 7, "{theme:?}: {chrome} primary controls at rest");
            assert!(strokes(&c).is_empty(), "{theme:?}: no strokes at rest");
            assert_geometry(&c);
            assert_clean_hits(&c);
            for cmd in &c.cmds {
                if let Cmd::Text { text, font, .. } = cmd {
                    let caps = text.chars().count() > 3 && text.chars().all(|ch| ch.is_ascii_uppercase());
                    assert!(!caps, "ALL-CAPS {text:?}");
                    if f.answer.is_none() && f.row().is_none() {
                        assert_ne!(*font, Font::UiBold, "{theme:?}: bold {text:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn every_target_has_a_name_for_a_screen_reader() {
    let views = [
        (View::Deck, Fixture { items: apps(9), ..Default::default() }),
        (View::Results, Fixture::selecting(apps(14), 3)),
        (View::Results, Fixture::answering(answer(AnswerKind::Currency), 6, 2)),
        (View::Pinned, Fixture::apps_mode(AppsTab::Pinned)),
        (View::AllApps, Fixture::apps_mode(AppsTab::AllApps)),
    ];
    for (view, f) in views {
        let (c, _) = f.build();
        let l = Launcher { items: f.items.clone(), selected: 2, ..Default::default() };
        let tree = elements(&l, view, &c, ((0, 0), 1.0));
        let named: Vec<_> = tree.nodes.iter().filter(|n| n.at.is_some()).map(|n| n.name()).collect();
        println!("{view:?}: {}", named.join(" | "));
        let guessed: Vec<_> = tree.nodes.iter().filter(|n| n.guessed).map(|n| n.name()).collect();
        assert!(guessed.is_empty(), "{view:?}: {guessed:?}");
        assert!(tree.nodes.iter().filter(|n| n.info.focused).count() <= 1, "{view:?}: one focus");
        assert!(tree.nodes.iter().any(|n| n.info.role == aether_ui::uia::Role::Edit && n.name() == "Search"));
    }
}

// ---------- Apps mode ----------

#[test]
fn pinned_view_has_segments_pins_and_recents() {
    let (c, _) = Fixture::apps_mode(AppsTab::Pinned).build();
    let hits: Vec<&LaunchHit> = c.hits.iter().map(|(_, h)| h).collect();
    assert_eq!(hits.iter().filter(|h| matches!(h, LaunchHit::Pin(_))).count(), 8);
    assert_eq!(hits.iter().filter(|h| matches!(h, LaunchHit::Recent(_))).count(), 3);
    assert!(hits.contains(&&LaunchHit::Segment(AppsTab::Pinned)));
    assert!(hits.contains(&&LaunchHit::Segment(AppsTab::AllApps)));
    let all = texts(&c);
    assert!(all.contains(&"Pinned") && all.contains(&"All apps") && all.contains(&"Recent"));
    assert_eq!(text_cmd(&c, "Pinned").2, c.pal.text, "active segment");
    assert_eq!(text_cmd(&c, "All apps").2, c.pal.muted);
    // The pill sits on the selected pin.
    let pin = apps::pin_rect(0);
    assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, color, .. } if *rect == pin && *color == c.pal.pill_hover)));
}

#[test]
fn all_apps_lists_letters_and_follows_the_selection() {
    let mut f = Fixture::apps_mode(AppsTab::AllApps);
    let (c, _) = f.build();
    let layout = all_apps::layout(&f.az);
    let jumps = c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Jump(_))).count();
    assert_eq!(jumps, layout.sections.len());
    f.az_sel = 39;
    let (c, _) = f.build();
    let list = all_apps::list_rect();
    let row = c.hits.iter().find(|(_, h)| *h == LaunchHit::App(39)).expect("last app scrolled into view").0;
    assert!(row.y >= list.y && row.bottom() <= list.bottom() + 0.5, "{row:?}");
    assert!(c.hits.iter().all(|(_, h)| *h != LaunchHit::App(0)), "first app scrolled away");
}

#[test]
fn apps_mode_opens_on_the_all_apps_grid() {
    assert_eq!(AppsTab::default(), AppsTab::AllApps);
    assert_eq!(AppsTab::ALL, [AppsTab::AllApps, AppsTab::Pinned]);
    assert_eq!(AppsTab::ALL.map(AppsTab::label), ["All apps", "Pinned"]);
    assert!(segment_rect(AppsTab::AllApps).x < segment_rect(AppsTab::Pinned).x, "segments follow ALL");
    assert_eq!(view_of(LauncherMode::Apps, AppsTab::default(), "", false), View::AllApps);
    let (c, _) = Fixture::apps_mode(AppsTab::default()).build();
    assert_eq!(text_cmd(&c, "All apps").2, c.pal.text, "active segment");
    assert_eq!(text_cmd(&c, "Pinned").2, c.pal.muted);
    // A grid of tiles: five per row, each with a 44 DIP icon slot.
    let tiles: Vec<Rect> = c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::App(_))).map(|(r, _)| *r).collect();
    assert!(tiles.len() >= all_apps::GRID_COLS, "{}", tiles.len());
    let first_row = tiles.iter().filter(|r| (r.y - tiles[0].y).abs() < 0.5).count();
    assert!(first_row <= all_apps::GRID_COLS);
    assert!(tiles.iter().all(|r| r.w > all_apps::GRID_ICON && r.h <= all_apps::CELL_H + 0.5));
    // Icons still loading sit on a squircle well, never bare.
    let well = |r: &Rect, radius: f32| (r.w - all_apps::GRID_ICON).abs() < 0.01 && radius > 0.0;
    assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, radius, color } if well(rect, *radius) && *color == c.pal.pill_bg)));
}

#[test]
fn grid_pill_tracks_the_selected_tile_and_icons_preload_by_row() {
    let f = Fixture { az_sel: 7, ..Fixture::apps_mode(AppsTab::AllApps) };
    let layout = all_apps::layout(&f.az);
    let cell = layout.cell_rect(7).unwrap();
    let (c, _) = f.build();
    let tile = c.hits.iter().find(|(_, h)| *h == LaunchHit::App(7)).expect("selected tile drawn").0;
    assert!((tile.x - cell.x).abs() < 0.01 && (tile.w - cell.w).abs() < 0.01);
    // The selection pill is the tile itself.
    let near = |a: &Rect| (a.x - tile.x).abs() + (a.y - tile.y).abs() + (a.w - tile.w).abs() + (a.h - tile.h).abs() < 0.01;
    assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, color, .. } if near(rect) && *color == c.pal.pill_hover)));
    let mut l = Launcher { catalog: Some(AppsCatalog { apps: f.az.clone(), generation: 1 }), az_layout: layout, az_sel: 3, ..Default::default() };
    l.tab = AppsTab::AllApps;
    l.mode = LauncherMode::Apps;
    let wanted = wanted_icons(&l, View::AllApps, &[], &[], &[]);
    assert!(!wanted.is_empty() && wanted.iter().all(|(_, dip)| *dip == all_apps::GRID_ICON));
    assert_eq!(wanted[0].0, f.az[3].target, "selection first");
    // Only rows near the viewport (one row of slack) are requested.
    let list = all_apps::list_rect();
    for (path, _) in &wanted {
        let i = f.az.iter().position(|a| &a.target == path).unwrap();
        let r = l.az_layout.cell_rect(i).unwrap();
        assert!(r.y <= list.h + all_apps::CELL_H && r.bottom() >= -all_apps::CELL_H, "{i} {r:?}");
    }
    assert!(wanted.len() < f.az.len());
}

// ---------- Pointer: drag anywhere ----------

fn armed(hit: Option<LaunchHit>, double_click: bool) -> Launcher {
    let mut l = Launcher { rest: (100, 100), ..Default::default() };
    let drag = MoveDrag::with_threshold(POINT { x: 500, y: 500 }, rest_rect(&l), (4, 4));
    arm_press(&mut l, hit, (40.0, 300.0), double_click, drag);
    l
}

#[test]
fn presses_defer_their_click_except_text_and_shift_pin_drags() {
    use LaunchHit as H;
    let kind = |hit: Option<H>, text_empty, shift, view, confirming| press_kind(hit.as_ref(), text_empty, shift, view, confirming);
    assert_eq!(kind(Some(H::InputBox), false, false, View::Results, false), PressKind::TextDrag);
    assert_eq!(kind(Some(H::InputBox), true, false, View::AllApps, false), PressKind::Deferred);
    assert_eq!(kind(Some(H::Pin(2)), true, true, View::Pinned, false), PressKind::PinReorder(2));
    assert_eq!(kind(Some(H::Pin(2)), true, false, View::Pinned, false), PressKind::Deferred);
    assert_eq!(kind(None, true, false, View::Pinned, true), PressKind::CancelConfirm);
    assert_eq!(kind(None, true, false, View::Pinned, false), PressKind::Deferred);
    for hit in [
        H::Segment(AppsTab::Pinned),
        H::Lock,
        H::App(4),
        H::Recent(0),
        H::Row(1),
        H::Answer,
        H::Idle(0),
        H::Jump(2),
        H::WebSearch,
        H::FooterWindows,
        H::FooterAether,
        H::FooterPower,
        H::FooterDesktop,
    ] {
        assert_eq!(kind(Some(hit.clone()), true, false, View::AllApps, false), PressKind::Deferred, "{hit:?}");
        assert_eq!(kind(Some(hit.clone()), false, true, View::Results, false), PressKind::Deferred, "{hit:?}");
    }
}

#[test]
fn a_press_anywhere_arms_both_a_move_and_its_click() {
    use LaunchHit as H;
    for hit in [H::App(3), H::Pin(1), H::Segment(AppsTab::Pinned), H::FooterAether, H::InputBox] {
        let l = armed(Some(hit.clone()), false);
        assert!(l.move_drag.is_some_and(|d| !d.is_moving()), "{hit:?}");
        assert_eq!(l.pending_click, Some((hit.clone(), (40.0, 300.0), false)));
        let tile = matches!(hit, H::App(_) | H::Pin(_));
        assert_eq!(!l.tile_fx.press.is_empty(), tile, "press feedback only on tiles: {hit:?}");
    }
    // Empty space: a move, no click.
    let l = armed(None, false);
    assert!(l.move_drag.is_some() && l.pending_click.is_none());
    // A double click never moves the window; it stays a click.
    let l = armed(Some(H::App(3)), true);
    assert!(l.move_drag.is_none());
    assert_eq!(l.pending_click, Some((H::App(3), (40.0, 300.0), true)));
}

#[test]
fn dragging_past_the_threshold_moves_instead_of_clicking() {
    let mut l = armed(Some(LaunchHit::App(3)), false);
    // Jitter inside the drag rectangle keeps the click.
    assert_eq!(move_step(&mut l, POINT { x: 502, y: 499 }, |r| r), Some(MoveStep::Pending));
    assert!(l.pending_click.is_some() && !l.moving());
    assert_eq!(l.rest, (100, 100));
    // Past it the press is a move: the click is dropped and the window follows.
    let Some(MoveStep::Moved(r)) = move_step(&mut l, POINT { x: 540, y: 520 }, |r| r) else { panic!("must move") };
    assert_eq!((r.left, r.top), (140, 120));
    assert!(l.pending_click.is_none() && l.moving());
    assert_eq!(l.rest, (140, 120));
    // Coming back near the grab point is still a move.
    assert!(matches!(move_step(&mut l, POINT { x: 500, y: 500 }, |r| r), Some(MoveStep::Moved(_))));
    assert!(l.pending_click.is_none());
    // Without an armed move nothing happens (text and Shift+pin drags).
    let mut idle = Launcher::default();
    assert_eq!(move_step(&mut idle, POINT { x: 900, y: 900 }, |r| r), None);
}

// ---------- Results ----------

#[test]
fn selection_wraps() {
    let mut sel = 0;
    step_selection(-1, 5, &mut sel);
    assert_eq!(sel, 4);
    step_selection(1, 5, &mut sel);
    assert_eq!(sel, 0);
    step_selection(1, 0, &mut sel);
    assert_eq!(sel, 0);
}

#[test]
fn results_viewport_sits_below_any_answer() {
    let cases = [
        (None, 64.0),
        (Some(AnswerKind::Calculation), 156.0),
        (Some(AnswerKind::Currency), 156.0),
        (Some(AnswerKind::Translation), 180.0),
    ];
    for (kind, top) in cases {
        let a = kind.map(answer);
        let r = results_rect(a.as_ref(), false);
        assert_eq!((r.y, r.bottom()), (top, BODY_BOTTOM));
        assert!(results_rect(a.as_ref(), true).right() < DIVIDER_X);
    }
}

#[test]
fn rows_are_one_calm_column_under_sentence_case_headers() {
    let f = Fixture::selecting(apps(12), 0);
    let (c, text_r) = f.build();
    assert_eq!((text_r.x, text_r.y), (48.0, 8.0));
    let rows: Vec<_> = c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Row(_))).collect();
    assert!(rows.len() >= 9, "{}", rows.len());
    assert!(rows.iter().all(|(r, _)| r.w == WIDTH - 16.0 && r.h <= ROW_H));
    let all = texts(&c);
    assert_eq!(all.iter().filter(|t| **t == "Applications").count(), 1);
    // No per-row category column, no path in any app row, no strokes.
    assert!(!all.contains(&"Application"));
    assert!(all.iter().all(|t| !t.contains(r":\")));
    assert!(strokes(&c).is_empty());
    assert_clean_hits(&c);
}

#[test]
fn native_display_search_actions() {
    let mut items = aether_launcher::commands::search_with_home("displays", false, "");
    items.sort_by_key(|i| std::cmp::Reverse(i.score));
    assert_eq!(items[0].action, LauncherAction::DisplaySettings);
    let f = Fixture { query: "displays", ..Fixture::selecting(items, 0) };
    let gfx = aether_ui::gfx::Gfx::new().unwrap();
    let tokens = DesignTokens::from_config(&f.cfg);
    let (c, _) = f.build_measured(
        &|s, font| gfx.measure(&tokens, s, d2d::map_font(font)),
        &|s, idx, font| gfx.measure_prefix(&tokens, s, idx, d2d::map_font(font)),
    );
    assert_clean_hits(&c);
    assert!(texts(&c).contains(&"Actions"));
    assert!(texts(&c).contains(&"Open"));
    if let Some(dir) = std::env::var_os("AETHER_DISPLAY_PROOFS") {
        let mut surf = aether_ui::present::RetainedSurface::default();
        let cmds = compose_ui_cmds(&c.cmds, &f.icons);
        let px = (WIDTH as i32, HEIGHT as i32);
        surf.render(&gfx, px, 96, &tokens, tokens.palette.panel_bg, &cmds, None).unwrap();
        d2d::save_review_image(&surf, px, std::path::Path::new(&dir).join("spotlight.png"));
    }
}

#[test]
fn search_offers_the_same_actions_as_the_keyboard() {
    let (c, _) = Fixture::selecting(apps(8), 0).build();
    assert_clean_hits(&c);
    assert!(texts(&c).contains(&"Ctrl K"));
    assert!(c.hits.iter().any(|h| h.1 == LaunchHit::Actions));
    assert!(!Fixture::default().build().0.hits.iter().any(|h| h.1 == LaunchHit::Actions));
}

#[test]
fn selection_is_a_fill_never_bold() {
    for selected in [0, 3, 7] {
        let (c, _) = Fixture::selecting(apps(12), selected).build();
        for i in 0..8 {
            assert_eq!(text_cmd(&c, &format!("App {i}")).1, Font::Ui, "row {i} with {selected} selected");
        }
        let row = c.hits.iter().find(|(_, h)| *h == LaunchHit::Row(selected)).unwrap().0;
        let filled = c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, color, .. } if *rect == row && *color == c.pal.pill_hover));
        assert!(filled, "pill on row {selected}");
    }
}

#[test]
fn grouped_results_get_one_header_per_section() {
    let mut items = apps(2);
    let display = LauncherAction::OpenSystemSetting("ms-settings:display".into());
    items.insert(1, make_item("Display", LauncherCategory::Settings, display));
    items.push(make_item("clip", LauncherCategory::Clipboard, copy("text")));
    let mut l = Launcher::default();
    l.input.set("d");
    l.apply_results(items, None, false);
    let titles: Vec<&str> = l.items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["App 0", "App 1", "Display", "clip"]);
    let (c, _) = Fixture { items: l.items.clone(), query: "d", ..Default::default() }.build();
    let all = texts(&c);
    for header in ["Applications", "System settings", "Clipboard"] {
        assert_eq!(all.iter().filter(|t| **t == header).count(), 1, "{header}");
    }
}

#[test]
fn rows_below_an_answer_start_under_their_header() {
    let (c, _) = Fixture::answering(answer(AnswerKind::Currency), 6, 2).build();
    let row = c.hits.iter().find(|(_, h)| *h == LaunchHit::Row(1)).unwrap().0;
    assert_eq!(row.y, 156.0 + spotlight::HEADER_H);
}

#[test]
fn destructive_and_power_actions_need_confirmation() {
    assert!(needs_confirmation(&LauncherAction::KillProcess(1234)));
    assert!(needs_confirmation(&LauncherAction::RunDebloat));
    assert!(!needs_confirmation(&LauncherAction::LensCapture));
    for p in [PowerAction::SignOut, PowerAction::Restart, PowerAction::Shutdown] {
        assert!(needs_confirmation(&power_ui::launcher_action(p)), "{p:?}");
    }
    for p in [PowerAction::Lock, PowerAction::Sleep, PowerAction::Hibernate] {
        assert!(!needs_confirmation(&power_ui::launcher_action(p)), "{p:?}");
    }
}

#[test]
fn shell_owned_actions_never_reach_the_engine() {
    assert!(shell_owned(&LauncherAction::ToggleWinKey));
    assert!(shell_owned(&LauncherAction::OpenHub(HubTab::Metrics)));
    assert!(shell_owned(&LauncherAction::OpenSettings));
    assert!(shell_owned(&LauncherAction::DisplaySettings));
    assert!(shell_owned(&LauncherAction::ToggleDock));
    assert!(!shell_owned(&LauncherAction::OpenUrl("https://example.com".into())));
    for item in control_items().iter() {
        assert!(!shell_owned(&item.action), "{:?}", item.action);
        assert!(!needs_confirmation(&item.action), "{:?}", item.action);
    }
}

fn control_items() -> Vec<LauncherItem> {
    use LauncherAction as A;
    [
        A::AdjustMouseScroll(6),
        A::AdjustMouseScroll(u32::MAX),
        A::AdjustMouseSpeed(12),
        A::ToggleEnhancePointerPrecision,
        A::ToggleWindowsTheme,
        A::SetDisplayRefresh { device: r"\\.\DISPLAY2".into(), hz: 144 },
    ]
    .map(|a| make_item("Control", LauncherCategory::Settings, a))
    .into()
}

/// One item per dedicated preview plus generic ones.
fn all_items() -> Vec<LauncherItem> {
    let mut items = control_items();
    items.extend([
        make_item("Settings", LauncherCategory::Settings, LauncherAction::OpenSettings),
        make_item("Wi-Fi", LauncherCategory::Settings, LauncherAction::OpenSystemSetting("ms-settings:network-wifi".into())),
        make_item("Quest", LauncherCategory::Game, LauncherAction::LaunchGame("steam://rungameid/1".into())),
        make_item("Dock", LauncherCategory::Command, LauncherAction::ToggleDock),
        make_item("42", LauncherCategory::Calculator, copy("42")),
        make_item("😀 grin", LauncherCategory::Emoji, copy("😀")),
        make_item("clip", LauncherCategory::Clipboard, copy("text")),
        app_item("Notepad", r"C:\Windows\notepad.exe"),
    ]);
    items
}

fn live_for(action: &LauncherAction) -> LiveControl {
    match action {
        LauncherAction::AdjustMouseScroll(_) => LiveControl::Scroll(3),
        LauncherAction::AdjustMouseSpeed(_) => LiveControl::Speed(10),
        LauncherAction::ToggleEnhancePointerPrecision => LiveControl::Precision(true),
        LauncherAction::ToggleWindowsTheme => LiveControl::DarkTheme(true),
        LauncherAction::SetDisplayRefresh { .. } => {
            LiveControl::Refresh { current: 120, rates: vec![240, 165, 144, 120, 100, 60] }
        }
        _ => LiveControl::Unknown,
    }
}

#[test]
fn detail_pane_opens_only_for_controls_and_text() {
    let items = all_items();
    for selected in 0..items.len() {
        let (c, _) = Fixture::selecting(items.clone(), selected).build();
        let divided = c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, .. } if rect.x == DIVIDER_X && rect.w == 1.0));
        let it = &items[selected];
        let want = preview_spec(it, &LiveControl::Unknown, &Config::default()).is_some()
            || matches!(it.category, LauncherCategory::Clipboard | LauncherCategory::Snippet);
        assert_eq!(divided, want, "{:?}", it.category);
        assert_clean_hits(&c);
        assert_geometry(&c);
        // Rows half-scrolled at the viewport edge are clipped to the body.
        let mut clips: Vec<Rect> = Vec::new();
        for cmd in &c.cmds {
            match cmd {
                Cmd::PushClip(r) => clips.push(*r),
                Cmd::PopClip => drop(clips.pop()),
                _ => {}
            }
            let Cmd::Text { rect, text, .. } = cmd else { continue };
            let bottom = clips.iter().fold(rect.bottom(), |b, clip| b.min(clip.bottom()));
            assert!(rect.right() <= WIDTH || rect.y < SEARCH_H, "{text:?} {rect:?}");
            assert!(bottom <= FOOTER_Y || rect.y >= FOOTER_Y, "{text:?} {rect:?} crosses the footer");
            if divided && rect.y > SEARCH_H && rect.y < FOOTER_Y {
                assert!(rect.right() <= DIVIDER_X || rect.x >= DETAIL.x, "{text:?} crosses the divider");
            }
        }
    }
}

#[test]
fn subtitles_hide_apps_and_shorten_paths() {
    let sub = |cat, subtitle: &str| {
        display_subtitle(&LauncherItem { subtitle: subtitle.into(), ..make_item("x", cat, copy("x")) })
    };
    assert_eq!(sub(LauncherCategory::App, r"C:\Apps\a.exe"), "");
    assert_eq!(sub(LauncherCategory::File, r"C:\Users\me\Work\Reports"), r"…\Work\Reports");
    assert_eq!(sub(LauncherCategory::Folder, r"D:\Shots"), r"…\Shots");
    assert_eq!(sub(LauncherCategory::Folder, r"C:\"), "");
    assert_eq!(sub(LauncherCategory::Game, r"D:\Games\Elden Ring"), r"…\Games\Elden Ring");
    assert_eq!(sub(LauncherCategory::Command, "Terminate all processes"), "Terminate all processes");
}

#[test]
fn lock_is_muted_at_rest_and_accent_when_locked() {
    for &theme in aether_types::ThemeName::all() {
        for locked in [false, true] {
            let mut f = Fixture { locked, ..Fixture::selecting(apps(1), 0) };
            f.cfg.theme = theme;
            let (c, _) = f.build();
            let p = if theme == aether_types::ThemeName::Hearth { aether_types::HEARTH_PAPER } else { c.pal };
            let (glyph, ink) = if locked { ("\u{E840}", p.accent) } else { ("\u{E718}", p.muted) };
            let (rect, _, color) = text_cmd(&c, glyph);
            assert_eq!((rect, color), (Rect::new(676.0, 14.0, 28.0, 28.0), ink));
            assert!(c.hits.iter().any(|(r, h)| *h == LaunchHit::Lock && *r == rect));
        }
    }
}

#[test]
fn calculation_and_currency_cards_show_two_halves() {
    let (c, _) = Fixture::answering(answer(AnswerKind::Currency), 12, 0).build();
    let card = c.hits.iter().find(|(_, h)| *h == LaunchHit::Answer).unwrap().0;
    assert_eq!(card, Rect::new(8.0, 64.0, 704.0, 84.0));
    assert_eq!(text_cmd(&c, "100").1, Font::MonoBig);
    assert!(text_cmd(&c, "92.13").0.x > WIDTH * 0.5);
    assert_eq!(text_cmd(&c, "EUR · ER-API · 1 Dec").2, c.pal.muted);
    assert!(c.hits.iter().any(|(_, h)| matches!(h, LaunchHit::Row(_))));
    assert!(!c.hits.iter().any(|(_, h)| *h == LaunchHit::Row(0)), "items[0] is the card");
    assert_clean_hits(&c);

    let stale = LauncherAnswer { stale: true, ..answer(AnswerKind::Currency) };
    let (c, _) = Fixture::answering(stale, 2, 1).build();
    assert_eq!(text_cmd(&c, "EUR · ER-API · 1 Dec").2, c.pal.warn);

    let long = LauncherAnswer { result: "9".repeat(40), ..answer(AnswerKind::Calculation) };
    let (c, _) = Fixture::answering(long, 0, 0).build();
    assert_eq!(text_cmd(&c, &"9".repeat(40)).1, Font::UiBold);
    assert!(texts(&c).contains(&"\u{E72A}"));
}

#[test]
fn translation_card_never_moves_the_rows() {
    let row_tops = |a: LauncherAnswer| {
        let (c, _) = Fixture::answering(a, 12, 0).build();
        assert_clean_hits(&c);
        let rows: Vec<f32> =
            c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Row(_))).map(|(r, _)| r.y).collect();
        rows
    };
    let done = answer(AnswerKind::Translation);
    let pending = LauncherAnswer { pending: true, result: String::new(), ..done.clone() };
    let long = LauncherAnswer { result: "bardzo długie zdanie ".repeat(40), ..done.clone() };
    let tops = row_tops(pending.clone());
    assert_eq!(tops[0], 180.0 + spotlight::HEADER_H);
    assert_eq!(row_tops(done), tops);
    assert_eq!(row_tops(long.clone()), tops);

    let (c, _) = Fixture::answering(pending, 3, 0).build();
    assert!(texts(&c).contains(&"..."));
    assert!(texts(&c).contains(&"English → Polski"));
    let (c, _) = Fixture::answering(long, 3, 0).build();
    let lines: Vec<_> = c
        .cmds
        .iter()
        .filter(|cmd| matches!(cmd, Cmd::Text { rect, font: Font::UiBold, .. } if rect.y < 172.0 && rect.y > 64.0))
        .collect();
    assert_eq!(lines.len(), ANSWER_LINES);
    let card = answer_rect(AnswerKind::Translation);
    for l in lines {
        let Cmd::Text { rect, text, .. } = l else { unreachable!() };
        assert!(rect.bottom() <= card.bottom() && measure(text, Font::UiBold) <= rect.w);
    }
}

#[test]
fn wrapping_respects_width_words_and_line_cap() {
    let w = |text: &str, width: f32, n: usize| wrap(text, Font::Ui, width, n, &measure);
    assert_eq!(w("one two three", 7.0 * 7.0, 3), ["one two", "three"]);
    assert_eq!(w("  a \n b ", 700.0, 3), ["a b"]);
    assert_eq!(w("日本語日本語日本語", 7.0 * 4.0, 3), ["日本語日", "本語日本", "語"]);
    assert_eq!(w("aaaaaaaaaa", 7.0 * 4.0, 2), ["aaaa", "aaa…"]);
    assert!(w("", 100.0, 3).is_empty());
    assert_eq!(w("abc", 0.0, 2).len(), 2);
}

#[test]
fn a_patch_keeps_the_selection() {
    let a = LauncherAnswer { pending: true, ..answer(AnswerKind::Translation) };
    let mut l = Launcher::default();
    l.input.set("tr hello to pl");
    l.apply_results(answer_items(&a, 10), Some(a.clone()), false);
    assert!(l.pending_selected(), "Enter is a no-op while pending");
    l.selected = 8;
    let done = LauncherAnswer { pending: false, ..a };
    l.apply_results(answer_items(&done, 10), Some(done.clone()), true);
    assert_eq!(l.selected, 8);
    assert_eq!(l.answer.as_ref(), Some(&done));
    assert!(!l.pending_selected());

    l.apply_results(apps(3), None, false);
    assert_eq!(l.selected, 0);
    assert_eq!(l.answer, None);
    l.selected = 2;
    l.apply_results(apps(1), None, true);
    assert_eq!(l.selected, 0, "clamped, never dangling");
    l.apply_results(Vec::new(), Some(done), false);
    assert_eq!(l.answer, None, "an answer always describes items[0]");
}

#[test]
fn enter_runs_the_highlighted_visible_entry() {
    let mut cfg = Config::default();
    cfg.app_menu.pinned = vec![start_deck::key_ref("aether:settings")];
    // Results of an older query are still around but not on screen.
    let mut l = Launcher { items: apps(5), home: apps(9), ..Default::default() };
    assert_eq!(l.current(&cfg).unwrap().action, LauncherAction::OpenSettings);
    let entries = idle_entries(&cfg, &l.home);
    for (i, e) in entries.iter().enumerate() {
        l.idle_selected = i;
        assert_eq!(l.current(&cfg).unwrap().action, e.action);
    }
    l.idle_selected = entries.len();
    assert_eq!(l.current(&cfg), None);
    l.input.set("app");
    assert_eq!(l.current(&cfg), Some(apps(5)[0].clone()));

    // Apps mode: the pins, then the A–Z grid.
    l.input.set("");
    l.mode = LauncherMode::Apps;
    l.tab = AppsTab::Pinned;
    assert_eq!(l.current(&cfg).unwrap().action, LauncherAction::OpenSettings);
    l.tab = AppsTab::AllApps;
    let listed = catalog_apps(3);
    l.az_layout = all_apps::layout(&listed);
    l.catalog = Some(AppsCatalog { apps: listed.clone(), generation: 1 });
    l.az_sel = 2;
    assert_eq!(l.current(&cfg).unwrap().action, all_apps::action_of(&listed[2]));
}

#[test]
fn empty_results_offer_a_web_search_once_final() {
    let cfg = Config::default();
    let mut l = Launcher::default();
    l.input.set("zzzz");
    assert_eq!(l.current(&cfg), None, "still searching");
    l.apply_results(Vec::new(), None, false);
    assert!(matches!(l.current(&cfg).unwrap().action, LauncherAction::OpenUrl(u) if u.ends_with("q=zzzz")));
    l.input.set("f zzzz");
    assert_eq!(l.current(&cfg), None, "prefixed modes stay local");
    assert_eq!(web_fallback("secret", true), None);

    let (c, _) = Fixture { query: "zzzz", ..Default::default() }.build();
    assert!(texts(&c).contains(&"No results"));
    assert!(c.hits.iter().any(|(_, h)| *h == LaunchHit::WebSearch));
    assert_clean_hits(&c);
}

#[test]
fn footer_has_avatar_name_and_three_menus() {
    let mut f = Fixture { items: apps(9), ..Default::default() };
    let (c, _) = f.build();
    let all = texts(&c);
    assert!(all.contains(&"SD") && all.contains(&USER));
    assert!(all.contains(&"System") && all.contains(&"Snow") && all.contains(&"Power"));
    for want in [LaunchHit::FooterWindows, LaunchHit::FooterAether, LaunchHit::FooterPower] {
        assert!(c.hits.iter().any(|(r, h)| *h == want && r.y >= FOOTER_Y), "{want:?}");
    }
    f.glance = Some(Glance { text: "Review · in 10 min".into(), alert: false, tab: HubTab::Schedule });
    let (c, _) = f.build();
    assert!(c.hits.iter().any(|(r, h)| *h == LaunchHit::Glance(HubTab::Schedule) && r.y >= FOOTER_Y));
    assert_clean_hits(&c);
    f.toast = Some(("Copied", true));
    let (c, _) = f.build();
    assert!(texts(&c).contains(&"Copied") && !c.hits.iter().any(|(_, h)| matches!(h, LaunchHit::Glance(_))));
    assert!(!texts(&c).contains(&USER), "the toast takes the name's place");
}

#[test]
fn companion_row_shows_only_with_every_replacement_off() {
    let mut f = Fixture::default();
    assert!(aether_types::OsSurfaceState::from_config(&Config::default()).all_off(), "fresh defaults are Companion");
    f.companion = true;
    let (c, _) = f.build();
    assert!(texts(&c).contains(&footer::COMPANION_LABEL));
    assert!(c.hits.iter().any(|(r, h)| *h == LaunchHit::FooterDesktop && r.y >= FOOTER_Y));
    assert_clean_hits(&c);
    f.companion = false;
    let (c, _) = f.build();
    assert!(!texts(&c).contains(&footer::COMPANION_LABEL) && !c.hits.iter().any(|(_, h)| *h == LaunchHit::FooterDesktop));
    // A toast takes the footer over.
    f.companion = true;
    f.toast = Some(("Copied", true));
    assert!(!texts(&f.build().0).contains(&footer::COMPANION_LABEL));
}

#[test]
fn window_picker_lists_every_window_and_filters_by_title_or_app() {
    let wins = vec![
        PickerWindow { hwnd: 11, title: "notes.txt - Notepad".into(), app: "notepad".into() },
        PickerWindow { hwnd: 12, title: "Inbox".into(), app: "olk".into() },
        PickerWindow { hwnd: 13, title: "Scene".into(), app: "obs64".into() },
    ];
    let all = window_items(&wins, "");
    assert_eq!(all.iter().map(|i| i.action.clone()).collect::<Vec<_>>(), (11..=13).map(LauncherAction::FocusWindow).collect::<Vec<_>>(), "MRU order kept");
    assert!(all.iter().all(|i| i.category == LauncherCategory::WindowAction && shell_owned(&i.action)));
    assert_eq!(window_items(&wins, "NOTE")[0].action, LauncherAction::FocusWindow(11));
    assert_eq!(window_items(&wins, "obs")[0].action, LauncherAction::FocusWindow(13), "app name matches");
    assert!(window_items(&wins, "zzz").is_empty());
    assert_eq!(view_of(LauncherMode::Windows, AppsTab::Pinned, "", false), View::Results, "listed before typing");
    assert_eq!(primary_verb(&LauncherAction::FocusWindow(1)), "Switch to");
    // Never persisted: the variant is skipped by serde.
    assert!(serde_json::to_string(&LauncherAction::FocusWindow(1)).is_err());
}

#[test]
fn window_picker_shows_its_own_empty_state_and_no_web_search() {
    let f = Fixture { mode: LauncherMode::Windows, ..Default::default() };
    let (c, _) = f.build();
    assert!(texts(&c).contains(&"No open windows"));
    assert!(!c.hits.iter().any(|(_, h)| *h == LaunchHit::WebSearch));
    let f = Fixture { mode: LauncherMode::Windows, query: "zzz", ..Default::default() };
    let (c, _) = f.build();
    assert!(texts(&c).contains(&"No matching windows") && !c.hits.iter().any(|(_, h)| *h == LaunchHit::WebSearch));
}

#[test]
fn launcher_springs_settle_and_release_paced_frames() {
    let mut l = Launcher::default();
    l.set_animate(true);
    l.reveal.show();
    l.pill.to(UiRect::new(8.0, 64.0, 700.0, 44.0));
    l.pill.to(UiRect::new(8.0, 152.0, 700.0, 44.0));
    l.seg_pill.to(UiRect::new(0.0, 0.0, 90.0, 24.0));
    l.seg_pill.to(UiRect::new(90.0, 0.0, 90.0, 24.0));
    l.scroll.set_max(400.0);
    l.scroll.fling(1800.0);
    l.fade.start();
    l.tile_fx.hover(Some(2));
    l.tile_fx.press.press(2);
    l.tile_fx.press.release_all();
    l.frames = Some(pacer::subscribe(HWND::default(), RateCap::Monitor));
    let mut n = 0;
    loop {
        let reveal = l.reveal.step(1.0 / 60.0);
        let body = l.step_body(1.0 / 60.0);
        if !(reveal || body) {
            l.frames = None;
            break;
        }
        n += 1;
        assert!(n < 180, "settles within 3 s (fling + rubber band included)");
    }
    crate::control_center::pop::test_util::assert_zero_subscribers();
}

#[test]
fn previews_describe_target_and_enter_verb() {
    let cfg = Config::default();
    let spec = |item: &LauncherItem| preview_spec(item, &live_for(&item.action), &cfg).expect("dedicated preview");
    let row = |s: &PreviewSpec, label: &str| s.rows.iter().find(|(l, _)| *l == label).map(|(_, v)| v.clone());

    let controls = control_items();
    for (item, current, target) in [
        (&controls[0], "3 lines", "6 lines"),
        (&controls[1], "3 lines", "One screen (Page)"),
        (&controls[2], "10", "12"),
        (&controls[3], "On", "Off"),
        (&controls[4], "Dark", "Light"),
        (&controls[5], "120 Hz", "144 Hz"),
    ] {
        let s = spec(item);
        assert_eq!(s.note, INSTANT);
        assert_eq!(row(&s, "Current").as_deref(), Some(current));
        assert_eq!(row(&s, "Set to").as_deref(), Some(target));
        assert!(!s.presets.is_empty() && s.presets.len() <= MAX_PRESETS);
    }
    assert!(row(&spec(&controls[5]), "Parameter").is_some_and(|p| p.ends_with("DISPLAY2")));

    for (item, enter, label, value) in [
        (7, "Open", "Target", "ms-settings:network-wifi"),
        (8, "Launch", "Launch URI", "steam://rungameid/1"),
        (9, "Toggle", "Hotkey", "Win+Alt+D"),
    ] {
        let s = spec(&all_items()[item]);
        assert_eq!(s.enter, enter);
        assert_eq!(row(&s, label).as_deref(), Some(value));
    }
    assert!(preview_spec(&all_items()[10], &LiveControl::Unknown, &cfg).is_none());
}

#[test]
fn unknown_live_state_never_claims_a_value() {
    for item in control_items() {
        let s = preview_spec(&item, &LiveControl::Unknown, &Config::default()).unwrap();
        assert!(s.rows.contains(&("Current", "Unknown".into())));
        assert!(s.presets.iter().all(|p| !p.current));
    }
}

#[test]
fn presets_are_clickable_and_mark_the_live_value() {
    let (c, _) = Fixture::selecting(control_items(), 0).build();
    let presets: Vec<_> =
        c.hits.iter().filter_map(|(_, h)| if let LaunchHit::Preset(a) = h { Some(a.clone()) } else { None }).collect();
    assert_eq!(presets, [1, 3, 6, 10, u32::MAX].map(LauncherAction::AdjustMouseScroll));
    let s = preview_spec(&control_items()[0], &LiveControl::Scroll(3), &Config::default()).unwrap();
    assert_eq!(s.presets.iter().filter(|p| p.current).map(|p| p.label.as_str()).collect::<Vec<_>>(), ["3"]);
    assert!(texts(&c).contains(&INSTANT));
}

#[test]
fn refresh_presets_offer_only_reported_rates_on_the_same_display() {
    let item = &control_items()[5];
    let s = preview_spec(item, &live_for(&item.action), &Config::default()).unwrap();
    assert_eq!(s.presets.len(), MAX_PRESETS);
    for p in &s.presets {
        assert!(matches!(&p.action, LauncherAction::SetDisplayRefresh { device, .. } if device == r"\\.\DISPLAY2"));
    }
}

#[test]
fn confirmation_blocks_everything_beneath() {
    let mut f = Fixture::selecting(all_items(), 0);
    f.confirm = Some(make_item("Kill", LauncherCategory::Command, LauncherAction::KillProcess(4)));
    let (c, _) = f.build();
    let hits: Vec<_> = c.hits.iter().map(|(_, h)| h.clone()).collect();
    assert_eq!(hits, [LaunchHit::ConfirmRun, LaunchHit::ConfirmCancel]);
    assert_clean_hits(&c);
}

#[test]
fn power_confirmation_names_the_action() {
    let mut f = Fixture::apps_mode(AppsTab::Pinned);
    let restart = power_ui::launcher_action(PowerAction::Restart);
    f.confirm = Some(plain_item("Restart…", LauncherCategory::Command, restart));
    let (c, _) = f.build();
    let all = texts(&c);
    assert!(all.contains(&power_ui::confirm_title(PowerAction::Restart)));
    assert!(all.contains(&power_ui::confirm_body(PowerAction::Restart)));
    assert_eq!(c.hits.len(), 2, "only Confirm and Cancel");
}

#[test]
fn deck_is_calm_and_inside_the_window() {
    let f = Fixture { items: apps(20), ..Default::default() };
    let (c, _) = f.build();
    assert_clean_hits(&c);
    assert!(c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Idle(_))).count() <= 12);
    let all = texts(&c);
    for gone in ["Muted", "VPN OFF", "SHELL TOOLS", "LIVE GLANCE", "PINNED & FREQUENT"] {
        assert!(!all.iter().any(|t| t.contains(gone)), "{gone}");
    }
    assert!(all.contains(&"Suggested"));
    assert!(all.iter().all(|t| !t.contains(r":\") && !t.contains(".lnk")));
}

// ---------- Widget row ----------

/// The row with `ids` at equal widths, above seven pins.
fn widget_cfg(ids: &[WidgetId]) -> Config {
    let items = ids.iter().map(|id| LauncherWidgetItem { id: id.id().into(), weight: 1 }).collect();
    let launcher_widgets = aether_types::LauncherWidgetsConfig { enabled: true, items };
    let mut cfg = Config { launcher_widgets, ..Default::default() };
    cfg.app_menu.pinned = (0..7).map(|i| start_deck::key_ref(&format!(r"C:\Pins\Tool {i}.lnk"))).collect();
    cfg
}

fn widget_launcher(cfg: &Config) -> Launcher {
    let mut l = Launcher { home: apps(9), ..Default::default() };
    l.monitor.dpi = 96;
    l.reset_deck();
    assert!(l.widget_row(cfg).is_some());
    l
}

fn widget_hits(c: &Canvas<LaunchHit>) -> Vec<WidgetId> {
    c.hits.iter().filter_map(|(_, h)| if let LaunchHit::Widget(id) = h { Some(*id) } else { None }).collect()
}

fn fills(c: &Canvas<LaunchHit>, want: u32) -> Vec<Rect> {
    c.cmds.iter().filter_map(|x| if let Cmd::Fill { rect, color, .. } = x { (*color == want).then_some(*rect) } else { None }).collect()
}

#[test]
fn widget_row_shows_only_for_a_raw_empty_query_without_composition() {
    let ids = [WidgetId::NowPlaying, WidgetId::Focus];
    let mut f = Fixture { cfg: widget_cfg(&ids), items: apps(9), ..Default::default() };
    assert_eq!(widget_hits(&f.build().0), ids);
    // What the plain deck draws, with no trace of the row.
    let mut off = Fixture { cfg: widget_cfg(&ids), items: apps(9), ..Default::default() };
    off.cfg.launcher_widgets.enabled = false;
    let plain = off.build().0;
    assert!(widget_hits(&plain).is_empty());
    let idle_rects = |c: &Canvas<LaunchHit>| {
        c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Idle(_))).map(|(r, _)| *r).collect::<Vec<_>>()
    };
    f.query = " ";
    let c = f.build().0;
    assert!(widget_hits(&c).is_empty(), "one space hides the row");
    assert_eq!(idle_rects(&c), idle_rects(&plain));
    f.query = "";
    f.composing = true;
    let c = f.build().0;
    assert!(widget_hits(&c).is_empty(), "composition hides the row");
    assert_eq!(idle_rects(&c), idle_rects(&plain));
    f.composing = false;
    f.cfg.launcher_widgets.items.clear();
    assert!(f.row().is_none(), "enabled without items is no row");
    for view in [View::Pinned, View::AllApps, View::Results] {
        assert!(widgets::eligible(&widget_cfg(&ids), view, "", false).is_empty(), "{view:?}");
    }
}

#[test]
fn widgets_and_seven_pins_stay_calm_and_inside_the_body() {
    for n in 1..=WidgetId::ALL.len() {
        let ids = &WidgetId::ALL[..n];
        for sel in [None, Some(ids[n - 1])] {
            let f = Fixture { cfg: widget_cfg(ids), items: apps(20), widget_sel: sel, ..Default::default() };
            let (c, _) = f.build();
            assert_clean_hits(&c);
            assert_geometry(&c);
            let deck: Vec<_> = c
                .hits
                .iter()
                .filter(|(_, h)| matches!(h, LaunchHit::Idle(_) | LaunchHit::Widget(_) | LaunchHit::WidgetPage))
                .collect();
            assert!(deck.len() <= 12, "{n} widgets: {} hits", deck.len());
            assert!(deck.iter().all(|(r, _)| r.y >= SEARCH_H && r.bottom() <= BODY_BOTTOM + 0.5), "{deck:?}");
            let pins = idle_entries(&f.cfg, &f.items).iter().filter(|e| e.pinned).count();
            let idle = deck.iter().filter(|(_, h)| matches!(h, LaunchHit::Idle(_))).count();
            assert!(pins == 7 && idle >= pins, "pins always stay: {idle}");
        }
    }
}

#[test]
fn a_selected_widget_is_the_only_highlight() {
    let ids = [WidgetId::NowPlaying, WidgetId::Focus];
    let mut f = Fixture { cfg: widget_cfg(&ids), items: apps(9), ..Default::default() };
    assert!(strokes(&f.build().0).is_empty(), "no outline at rest");
    f.widget_sel = Some(WidgetId::Focus);
    let row = f.row().unwrap();
    let rect = row.rect_of(WidgetId::Focus).unwrap();
    let (c, _) = f.build();
    assert_eq!(strokes(&c).len(), 1, "keyboard outline");
    assert_eq!(fills(&c, c.pal.pill_hover), [rect], "the card and no ordinary entry");
    // Between two cards the outline moves with the pill.
    let from = row.rect_of(WidgetId::NowPlaying).unwrap();
    f.pill = Some(Rect { x: (from.x + rect.x) * 0.5, ..rect });
    let (c, _) = f.build();
    assert_eq!(strokes(&c).len(), 1);
    assert_geometry(&c);
}

#[test]
fn glance_never_repeats_a_visible_card() {
    let spent = aether_types::AiAccountUsage { error: Some("limit".into()), ..Default::default() };
    let ai = aether_types::AiUsageSnapshot { accounts: vec![spent], ..Default::default() };
    let data = WidgetData { ai: ai.into(), now: 1_700_000_000, has_ai_accounts: true, ..Default::default() };
    let footer = |ids: &[WidgetId]| {
        let mut f = Fixture { cfg: widget_cfg(ids), items: apps(9), widgets: data.clone(), ..Default::default() };
        f.glance = data.glance(&f.row().unwrap());
        f.build().0.hits.iter().any(|(_, h)| matches!(h, LaunchHit::Glance(HubTab::AiUsage)))
    };
    assert!(!footer(&[WidgetId::AiUsage, WidgetId::Focus]));
    assert!(footer(&[WidgetId::Focus]), "kept while no card shows the fleet");
}

#[test]
fn enter_on_open_runs_the_first_entry_never_a_widget() {
    let cfg = widget_cfg(&WidgetId::ALL);
    let mut l = widget_launcher(&cfg);
    let first = entry_item(idle_entries(&cfg, &l.home).remove(0));
    assert_eq!(l.selected_widget(&cfg), None);
    assert_eq!(l.current(&cfg).map(|i| i.action), Some(first.action.clone()));
    // A widget never reaches the launch path (Enter and Ctrl+Shift+Enter).
    l.step_deck(&cfg, IdleKey::Up);
    assert_eq!(l.selected_widget(&cfg), Some(WidgetId::ALL[0]));
    assert!(l.widget_keyboard_focus && l.current(&cfg).is_none());
    // A query edit starts over at the first entry.
    l.input.set(" ");
    assert_eq!(l.selected_widget(&cfg), None, "hidden row, no widget");
    l.input.set("");
    l.reset_deck();
    assert_eq!((l.idle_selected, l.widget_page, l.widget_keyboard_focus), (0, 0, false));
    assert_eq!(l.current(&cfg).map(|i| i.action), Some(first.action));
}

#[test]
fn arrows_walk_the_row_and_return_to_the_same_pin() {
    let cfg = widget_cfg(&WidgetId::ALL);
    let mut l = widget_launcher(&cfg);
    l.step_deck(&cfg, IdleKey::Right);
    l.step_deck(&cfg, IdleKey::Right);
    assert_eq!(l.idle_selected, 2);
    l.step_deck(&cfg, IdleKey::Up);
    for id in &WidgetId::ALL[1..] {
        l.step_deck(&cfg, IdleKey::Right);
        assert_eq!(l.selected_widget(&cfg), Some(*id));
        let row = l.widget_row(&cfg).unwrap();
        assert!(row.rect_of(*id).is_some() && row.layout.page == l.widget_page, "always on the shown page");
    }
    l.step_deck(&cfg, IdleKey::Down);
    assert_eq!((l.selected_widget(&cfg), l.idle_selected), (None, 2));
    assert!(!l.widget_keyboard_focus);
    // A click selects without the keyboard outline.
    l.select_widget(WidgetId::Focus);
    assert!(l.selected_widget(&cfg) == Some(WidgetId::Focus) && !l.widget_keyboard_focus);
}

#[test]
fn a_flipped_page_never_leaves_the_selection_off_screen() {
    let mut cfg = widget_cfg(&WidgetId::ALL);
    (cfg.typography.base_font_size, cfg.typography.ui_scale) = (18.0, 1.35);
    let mut l = widget_launcher(&cfg);
    let row = l.widget_row(&cfg).unwrap();
    assert!(row.layout.page_count > 1, "large text pages the row: {:?}", row.layout);
    l.flip_page(&cfg, true);
    assert_eq!((l.widget_page, l.selected_widget(&cfg)), (1, None), "the entry selection stays");
    l.flip_page(&cfg, false);
    l.select_widget(WidgetId::ALL[0]);
    l.flip_page(&cfg, true);
    let row = l.widget_row(&cfg).unwrap();
    assert_eq!(row.layout.page, 1);
    assert_eq!(l.selected_widget(&cfg), Some(row.shown()[0]));
}

#[test]
fn a_removed_widget_falls_back_to_an_entry_and_can_be_undone() {
    let mut cfg = widget_cfg(&WidgetId::ALL);
    let mut l = widget_launcher(&cfg);
    l.select_widget(WidgetId::Focus);
    let before = cfg.launcher_widgets.items.clone();
    l.widget_undo = lw::remove_widget(&mut cfg.launcher_widgets, WidgetId::Focus);
    let (entries, row) = l.deck(&cfg);
    l.reconcile_deck(entries.len(), row.as_ref());
    assert_eq!((l.selected_widget(&cfg), l.idle_selected), (None, 0));
    assert_eq!(l.pending_undo(&cfg), Some(before));
    // Typed text owns Ctrl+Z, and a later layout edit is never overwritten.
    l.input.set("a");
    assert_eq!(l.pending_undo(&cfg), None);
    l.input.set("");
    cfg.launcher_widgets.items.reverse();
    assert_eq!(l.pending_undo(&cfg), None);
}

#[test]
fn stale_widget_commands_never_run() {
    use aether_types::{ControlCenterSnapshot, MediaCmd, NowPlaying, PlaybackStatus, PomodoroPhase, PomodoroSnapshot};
    use lw::WidgetAction as A;
    let playing = |title: &str, status| {
        let caps = aether_types::media_caps::PLAY_PAUSE | aether_types::media_caps::NEXT;
        let np = NowPlaying { app: "Player".into(), title: title.into(), artist: "Band".into(), status, caps, art: None, gen: 1 };
        WidgetData { cc: ControlCenterSnapshot { now_playing: Some(np), ..Default::default() }.into(), ..Default::default() }
    };
    let id = WidgetId::NowPlaying;
    let a = playing("One", PlaybackStatus::Playing);
    assert_eq!(a.resolve(&a, id, Some(A::Media(MediaCmd::Next))), Some(A::Media(MediaCmd::Next)));
    assert!(a.resolve(&a, id, None).is_some());
    for other in [playing("Two", PlaybackStatus::Playing), playing("One", PlaybackStatus::Paused), WidgetData::default()] {
        assert_eq!(a.resolve(&other, id, None), None, "another track, verb or no player");
    }
    let focus = |running| {
        let pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 60, total_secs: 1500, running };
        WidgetData { pomo, ..Default::default() }
    };
    assert_eq!(focus(true).resolve(&focus(true), WidgetId::Focus, None), Some(A::FocusPauseResume));
    assert_eq!(focus(true).resolve(&focus(false), WidgetId::Focus, None), None, "Pause never resumes");
    assert_eq!(focus(true).resolve(&WidgetData::default(), WidgetId::Focus, Some(A::FocusReset)), None);
    // 1 Hz only while the countdown runs on screen.
    let row = |ids: &[WidgetId]| Fixture { cfg: widget_cfg(ids), ..Default::default() }.row().unwrap();
    assert!(focus(true).ticks(&row(&[WidgetId::Focus])));
    assert!(!focus(false).ticks(&row(&[WidgetId::Focus])) && !focus(true).ticks(&row(&[WidgetId::AiUsage])));
}

#[test]
fn focus_reset_is_confirmed_and_widget_menus_split_actions_from_layout() {
    let reset = LauncherAction::RunCommand(widgets::FOCUS_RESET.into());
    assert!(needs_confirmation(&reset));
    assert_eq!(confirm_copy(&plain_item("Reset timer", LauncherCategory::Command, reset)).0, "Reset the focus timer?");
    let cfg = widget_cfg(&WidgetId::ALL);
    let card = WidgetData::default().card(WidgetId::Focus, 200.0);
    let actions = card.menu.len();
    let m = widgets::menu_model(lw::widget_menu(&card, &cfg.launcher_widgets, 1));
    assert!(matches!(m.entries[actions], MenuEntry::Separator));
    assert_eq!(m.entries.iter().filter(|e| matches!(e, MenuEntry::Separator)).count(), 1);
    assert!(m.cmds.iter().all(|c| matches!(c, MenuCmd::Widget(_))));
    let undo = MenuModel::default().with_widget_undo(true);
    assert_eq!(undo.cmds, [MenuCmd::WidgetUndo]);
    assert!(MenuModel::default().with_widget_undo(false).cmds.is_empty());
}

#[test]
fn only_the_modal_popover_has_a_border() {
    let mut f = Fixture::selecting(all_items(), 0);
    f.cfg.appearance.corner_radius = 12.0;
    f.cfg.appearance.pill_radius = 5.0;
    assert!(strokes(&f.build().0).is_empty(), "no strokes at rest");
    f.confirm = Some(make_item("Kill", LauncherCategory::Command, LauncherAction::KillProcess(4)));
    assert_eq!(strokes(&f.build().0), [12.0], "modal popover only");
    f.cfg.appearance.surface_style = SurfaceStyle::Oled;
    let (c, _) = f.build();
    assert_eq!(c.pal, DesignTokens::from_config(&f.cfg).palette);
    assert_eq!(shadow_radius(&DesignTokens::from_config(&f.cfg), 144), 27);
}

#[test]
fn root_is_opaque_except_for_glass() {
    for theme in ThemeName::all() {
        for style in [SurfaceStyle::Matte, SurfaceStyle::Elevated, SurfaceStyle::Oled, SurfaceStyle::Glass] {
            let mut f = Fixture { cfg: Config { theme: *theme, ..Default::default() }, ..Default::default() };
            f.cfg.appearance.surface_style = style;
            let (c, _) = f.build();
            let (Cmd::Fill { rect, color, .. } | Cmd::Frost { rect, fallback: color, .. }) = &c.cmds[0] else { panic!("root first") };
            assert_eq!(matches!(c.cmds[0], Cmd::Frost { .. }), style == SurfaceStyle::Glass);
            assert_eq!(*rect, Rect::new(0.0, 0.0, 720.0, 560.0));
            let want = if style == SurfaceStyle::Glass { c.pal.panel_bg } else { c.pal.panel_bg | 0xFF };
            assert_eq!(*color, want);
        }
    }
}

#[test]
fn mode_switch_fades_through_without_scaling() {
    assert_eq!(fade_color(0x1122_33FF, 0.4), 0x1122_3366);
    assert_eq!(fade_color(0x1122_3380, 0.0), 0x1122_3300);
    let old = vec![Cmd::Fill { rect: Rect::new(20.0, 120.0, 40.0, 40.0), radius: 8.0, color: 0x1122_33FF }];
    let f = Fixture { fade_old: old, fade: Some((0.4, 0.5, 4.0)), ..Fixture::apps_mode(AppsTab::Pinned) };
    let (c, _) = f.build();
    assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { color: 0x1122_3366, .. })), "old body at out alpha");
    let rises = c.cmds.iter().any(|cmd| matches!(cmd, Cmd::PushTransform { scale, dy, .. } if *scale == 1.0 && *dy == 4.0));
    assert!(rises, "new body rises, translate only");
    assert_geometry(&c);
    // Hits stay at rest geometry and belong to the new body only.
    assert_eq!(c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Pin(_))).count(), 8);
}

// ---------- Menus ----------

fn labels(m: &MenuModel) -> Vec<String> {
    m.entries
        .iter()
        .map(|e| match e {
            MenuEntry::Action { label, .. } => label.clone(),
            MenuEntry::Separator => "-".into(),
        })
        .collect()
}

fn assert_menu_ids(m: &MenuModel) {
    let ids: Vec<u32> = m
        .entries
        .iter()
        .filter_map(|e| if let MenuEntry::Action { id, .. } = e { Some(id.0) } else { None })
        .collect();
    assert_eq!(ids, (0..m.cmds.len() as u32).collect::<Vec<_>>());
    assert!(!matches!(m.entries.last(), Some(MenuEntry::Separator)));
}

#[test]
fn app_menu_offers_the_full_win32_set() {
    let mut cfg = Config { preferred_file_manager: "explorer.exe".into(), ..Config::default() };
    let item = app_item("Foo", r"C:\Start\Foo.lnk");
    let m = row_menu(&item, &cfg, &[]);
    assert_menu_ids(&m);
    assert_eq!(labels(&m), ["Open", "Run as administrator", "Pin", "Add to Dock", "Open file location", "-", "Uninstall"]);
    let admin = LauncherAction::LaunchAppAdmin { path: r"C:\Start\Foo.lnk".into() };
    assert!(m.cmds.contains(&MenuCmd::Run { title: "Foo".into(), action: admin }));
    let uninstall = matches!(m.cmds.last(), Some(MenuCmd::Run { action: LauncherAction::OpenSystemSetting(u), .. }) if u == "ms-settings:appsfeatures");
    assert!(uninstall);

    cfg.app_menu.pinned.push(start_deck::key_ref(r"C:\Start\Foo.lnk"));
    cfg.dock.pin_apps.push(r"c:\start\foo.LNK".into());
    cfg.preferred_file_manager = r"C:\Tools\Files.exe".into();
    let l = labels(&row_menu(&item, &cfg, &[]));
    assert_eq!(l[2..5], ["Unpin", "Remove from Dock", "Open in Files"]);

    // A full grid has no room, so pinning would have no visible effect.
    cfg.app_menu.pinned = (0..apps::MAX_PINS).map(|i| start_deck::key_ref(&format!("aether:{i}"))).collect();
    assert!(!labels(&row_menu(&item, &cfg, &[])).contains(&"Pin".to_string()));
}

#[test]
fn games_offer_their_launcher_right_below_open() {
    let game = aether_types::DiscoveredGame {
        id: "kuro:wuwa".into(), name: "Quest".into(), exe_path: r"C:\Q\q.exe".into(), launcher_exe: r"C:\Q\launcher.exe".into(),
        prefer_direct_exe: true, ..Default::default()
    };
    let cfg = Config::default();
    let rows = aether_launcher::game_choices(&game, &cfg.gaming);
    let spotlight = make_item("Quest", LauncherCategory::Game, LauncherAction::LaunchGame(game.exe_path.clone()));
    for item in [spotlight, app_item("Quest", &game.exe_path)] {
        let m = row_menu(&item, &cfg, &rows);
        assert_menu_ids(&m);
        assert_eq!(labels(&m)[..3], ["Open", "Open launcher", "Always open launcher"]);
    }
    // The launcher row carries the launcher's icon.
    assert_eq!(start_deck::icon_path(&rows[0].1), Some(r"C:\Q\launcher.exe"));
}

#[test]
fn packaged_apps_hide_rows_without_effect() {
    let cfg = Config::default();
    let item = app_item("Calculator", r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
    let m = row_menu(&item, &cfg, &[]);
    assert_menu_ids(&m);
    assert_eq!(labels(&m), ["Open", "Pin", "-", "Uninstall"]);
}

#[test]
fn destructive_rows_come_last_in_danger_ink() {
    let item = make_item("chrome.exe", LauncherCategory::Command, LauncherAction::KillProcess(7));
    let m = row_menu(&item, &Config::default(), &[]);
    assert_menu_ids(&m);
    let Some(MenuEntry::Action { label, danger, .. }) = m.entries.last() else { panic!() };
    assert!(*danger && label == "End process");
    assert!(matches!(m.cmds.last(), Some(MenuCmd::Run { action, .. }) if needs_confirmation(action)));
}

#[test]
fn answer_menu_copies_and_swaps() {
    let cfg = Config::default();
    let item = |t: &str| make_item("answer", LauncherCategory::Currency, copy(t));
    let a = answer(AnswerKind::Currency);
    let m = answer_menu(&item("92.13"), &a);
    assert_menu_ids(&m);
    assert_eq!(labels(&m), ["Copy result", "Copy \"source = result\"", "-", "Swap"]);
    assert!(matches!(&m.cmds[1], MenuCmd::Run { action, .. } if *action == copy("100 USD = 92.13 EUR")));
    let MenuCmd::Query(q) = &m.cmds[2] else { panic!() };
    assert_eq!(aether_launcher::web_mode(q, &cfg), Some(LauncherCategory::Currency), "{q}");

    let a = answer(AnswerKind::Translation);
    let q = swapped_query(&a).unwrap();
    assert_eq!(q, "tr:en cześć");
    assert_eq!(aether_launcher::web_mode(&q, &cfg), Some(LauncherCategory::Translation));
    let auto = LauncherAnswer { source_label: "Auto-detect".into(), ..a.clone() };
    assert_eq!(swapped_query(&auto), None);
    let pending = LauncherAnswer { pending: true, ..a };
    assert!(answer_menu(&item(""), &pending).cmds.is_empty(), "nothing to copy yet");
    assert_eq!(labels(&answer_menu(&item("18"), &answer(AnswerKind::Calculation))).len(), 2);
    assert_eq!(lang_code_of("中文(繁體)").and_then(|c| translate::lang_code(&c)), Some("zh-TW"));
}

#[test]
fn shell_menu_reuses_the_tray_and_adds_lock_pc() {
    let m = shell_menu(&Config::default());
    assert_menu_ids(&m);
    let l = labels(&m);
    let lock = l.iter().position(|x| x == "Lock PC").unwrap();
    assert_eq!(l[lock + 1], "-");
    assert!(l.last().unwrap().starts_with("Exit"));
    assert!(!m.cmds.contains(&MenuCmd::Tray(TrayCommand::Launcher)));
    assert!(!m.cmds.contains(&MenuCmd::TrayExtra(TrayExtra::AppMenu)), "opening itself does nothing");
    assert!(!m.cmds.contains(&MenuCmd::TrayExtra(TrayExtra::RestoreTaskbar)));
    for tab in HubTab::ALL {
        assert!(m.cmds.contains(&MenuCmd::Tray(TrayCommand::Hub(*tab))), "{tab:?}");
    }
    assert!(m.cmds.contains(&MenuCmd::LockPc));

    let mut cfg = Config::default();
    cfg.desktop.taskbar_mode = TaskbarMode::AutoHide;
    let m = shell_menu(&cfg);
    assert_menu_ids(&m);
    assert!(m.cmds.contains(&MenuCmd::TrayExtra(TrayExtra::RestoreTaskbar)));
}

#[test]
fn footer_power_rows_are_gated_like_the_confirm_scrim() {
    let m = footer::power_menu(aether_types::PowerCaps { sleep: true, hibernate: false });
    let actions = m.entries.iter().filter(|e| matches!(e, MenuEntry::Action { .. }));
    for (e, cmd) in actions.zip(&m.cmds) {
        let (MenuEntry::Action { danger, .. }, MenuCmd::Power(p)) = (e, cmd) else { panic!("{cmd:?}") };
        assert_eq!(*danger, p.needs_confirm(), "{p:?}");
        let confirm = power_ui::gate(*p) == power_ui::Gate::Confirm;
        assert_eq!(confirm, needs_confirmation(&power_ui::launcher_action(*p)), "{p:?}");
    }
}

// ---------- Auto-hide ----------

#[test]
fn locked_blur_keeps_unlocked_hides_and_menus_never_hide() {
    let now = Instant::now();
    let away = Fg::foreign(0x77);
    let mut l = Launcher::default();
    assert_eq!(l.policy.0.kind, Kind::Launcher);
    assert_eq!(l.policy.0.clone().on(Signal::Deactivated, away, now), Verdict::Hide);

    l.policy.0.on(Signal::MenuOpened, Fg::SELF, now);
    assert_eq!(l.policy.0.on(Signal::Deactivated, Fg::MENU, now), Verdict::Stay);
    assert_eq!(l.policy.0.on(Signal::MenuClosed, Fg::SELF, now), Verdict::Stay);

    l.policy.0.on(Signal::LockToggled, Fg::SELF, now);
    assert_eq!(l.policy.0.on(Signal::Deactivated, away, now), Verdict::Stay);
    assert_eq!(l.policy.0.on(Signal::HotkeyToggle, away, now), Verdict::Focus);
    assert_eq!(l.policy.0.on(Signal::RunExclusive, away, now), Verdict::Hide);
    assert_eq!(l.policy.0.on(Signal::Escape, Fg::SELF, now), Verdict::Hide);
    assert!(!l.policy.0.locked);
}

// ---------- Icons ----------

fn bitmap(key: u64) -> BitmapData {
    BitmapData { key, width: 2, height: 2, bgra: vec![0xFFu8; 16].into() }
}

#[test]
fn icons_are_spliced_zero_copy_beneath_overlays() {
    let path = r"C:\Windows\notepad.exe";
    let mut f = Fixture::selecting(vec![app_item("Notepad", path)], 0);
    f.icons.insert(path.into(), bitmap(ICON_KEY | 1));
    f.confirm = Some(make_item("Kill", LauncherCategory::Command, LauncherAction::KillProcess(4)));
    let (c, _) = f.build();
    let scrim = ThemePalette::with_alpha(c.pal.panel_bg, 0xB8);
    let ui = compose_ui_cmds(&c.cmds, &f.icons);
    let drawn: Vec<usize> =
        ui.iter().enumerate().filter(|(_, u)| matches!(u, UiCmd::Bitmap { .. })).map(|(i, _)| i).collect();
    assert_eq!(drawn.len(), 1);
    for i in &drawn {
        let UiCmd::Bitmap { bitmap, .. } = &ui[*i] else { unreachable!() };
        assert!(std::sync::Arc::ptr_eq(&bitmap.bgra, &f.icons[path].bgra));
    }
    let modal = ui.iter().position(|u| matches!(u, UiCmd::FillRect { color, .. } if *color == scrim)).unwrap();
    assert!(drawn.iter().all(|i| *i < modal));
    let depth = |want: fn(&UiCmd) -> bool| ui.iter().filter(|u| want(u)).count();
    assert_eq!(depth(|u| matches!(u, UiCmd::PushClip(_))), depth(|u| matches!(u, UiCmd::PopClip)));
}

#[test]
fn bitmap_key_spaces_are_disjoint() {
    let icon = CachedIcon { id: 0x000A_0001, width: 1, height: 1, bgra: vec![0u8; 4].into() };
    assert_eq!(icon_bitmap(&icon).key & ICON_KEY, ICON_KEY);
}

#[test]
fn icon_requests_put_the_selection_first_and_dedupe() {
    let items = vec![app_item("a", r"C:\a.exe"), app_item("wt", "wt.exe"), app_item("b", r"C:\b.exe")];
    let layout = spotlight::layout(&items, 0);
    assert_eq!(row_icon_paths(&items, &layout, 0.0, 400.0, 2), [r"C:\b.exe", r"C:\a.exe"]);
    assert!(row_icon_paths(&[], &spotlight::layout(&[], 0), 0.0, 400.0, 0).is_empty());
}

// ---------- Window ----------

#[test]
fn rest_is_centred_on_the_cursor_monitor_or_the_remembered_fraction() {
    let work = RECT { left: -1920, top: 0, right: 0, bottom: 1040 };
    let mon = Monitor { name: r"\\.\DISPLAY2".into(), rect: RECT { bottom: 1080, ..work }, work, primary: false, dpi: 96 };
    assert_eq!(rest_for(&mon, (720, 560), None), (-1920 + 600, 240));
    // Saved on another monitor: the same relative spot here.
    let size = (720, 440);
    let saved = SavedPos { monitor: r"\\.\DISPLAY1".into(), fx: 0.25, fy: 0.5 };
    assert_eq!(rest_for(&mon, size, Some(&saved)), (-1920 + 480, 520));
    // Mostly off-screen there: back to the centre.
    let off = SavedPos { fx: 0.95, ..saved };
    assert_eq!(rest_for(&mon, size, Some(&off)), (-1920 + 600, 300));
}

#[test]
fn empty_space_press_arms_a_move_but_text_and_rows_keep_their_gestures() {
    let mut l = Launcher::default();
    l.rest = (100, 100);
    l.monitor.dpi = 96;
    let r = rest_rect(&l);
    assert_eq!((r.right - r.left, r.bottom - r.top), (720, 560));
    let mut d = MoveDrag::with_threshold(POINT { x: 300, y: 300 }, r, (4, 4));
    assert_eq!(d.update(POINT { x: 301, y: 301 }), MoveStep::Pending, "a click is still a click");
    l.move_drag = Some(d);
    assert!(!l.moving(), "below the threshold blur still dismisses");
    assert!(matches!(d.update(POINT { x: 340, y: 300 }), MoveStep::Moved(m) if m.left == 140));
    l.move_drag = Some(d);
    assert!(l.moving());
    let f = Fixture::selecting(apps(3), 0);
    let (c, text) = f.build();
    assert_eq!(hit_test(&c.hits, (text.x + 4.0, text.y + 4.0)), Some(LaunchHit::InputBox));
    assert!(c.hits.iter().any(|h| matches!(h.1, LaunchHit::Row(_))));
    assert_eq!(hit_test(&c.hits, (WIDTH - 4.0, HEIGHT * 0.6)), None, "margin beside rows is empty space");
}

#[test]
fn ctrl_k_offers_reset_position_only_after_a_move() {
    let names = |m: &MenuModel| {
        m.entries
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Action { label, .. } => Some(label.clone()),
                MenuEntry::Separator => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(names(&MenuModel::default().with_reset_position(false)).is_empty());
    let m = MenuModel::default().with_reset_position(true);
    assert_eq!(names(&m), ["Reset position"]);
    assert_eq!(m.cmds, [MenuCmd::ResetPosition]);
}

/// P3 response budget: keystroke -> state + layout + software D2D present stays <= 50 ms at p95,
/// warm launcher activation -> first editable frame stays <= 100 ms at p95, and concurrent
/// background Shared/search activity never blocks UI response.
#[test]
#[ignore = "release-only P3 response benchmark: cargo test --release -p aether-shell --bin aether-shell -- --ignored --nocapture p3_response"]
fn p3_response_latency_and_contention_budgets() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    let cold_t0 = Instant::now();
    let cfg = Config::default();
    let tokens = DesignTokens::from_config(&cfg);
    let gfx = aether_ui::gfx::Gfx::new().unwrap();
    let dpi = 144u32;
    let scale = dpi as f32 / 96.0;
    let (w, h) = (appbar::scale_px(WIDTH, dpi), appbar::scale_px(HEIGHT, dpi));
    let window = TestLayered::new(dpi);
    let mut surface = LayeredSurface::default();
    let mut diff = crate::cmd_dirty::CmdDirty::default();
    let initial_f = Fixture { cfg: cfg.clone(), ..Default::default() };
    let initial_cmds = initial_f.ui_cmds();
    let dirty = diff.diff(&initial_cmds, (WIDTH, HEIGHT), scale).as_present();
    surface.present(&gfx, window.0, &aether_ui::present::Frame { dirty, alpha: 255, ..aether_ui::present::Frame::new(w, h, dpi, &tokens, &initial_cmds) }).unwrap();
    let cold_ms = cold_t0.elapsed().as_secs_f64() * 1e3;

    // 1. Keystroke to visible feedback (200 samples across realistic typing + filtering).
    let queries = ["", "n", "no", "not", "note", "notes", "c", "ca", "cal", "calc", "2+2", "s", "se", "set", "sett", "settings"];
    let catalog = apps(24);
    let mut key_ms = Vec::with_capacity(200);
    for step in 0..200 {
        let q = queries[step % queries.len()];
        let t0 = Instant::now();
        let filtered: Vec<LauncherItem> = if q.is_empty() {
            Vec::new()
        } else {
            catalog.iter().filter(|it| it.title.to_ascii_lowercase().contains(&q.to_ascii_lowercase()) || q.len() <= 2).take(8).cloned().collect()
        };
        let f = Fixture {
            cfg: cfg.clone(),
            query: q,
            items: filtered,
            selected: 0,
            ..Default::default()
        };
        let cmds = f.ui_cmds();
        let dirty = diff.diff(&cmds, (WIDTH, HEIGHT), scale).as_present();
        let frame = aether_ui::present::Frame { dirty, alpha: 255, ..aether_ui::present::Frame::new(w, h, dpi, &tokens, &cmds) };
        surface.present(&gfx, window.0, &frame).unwrap();
        key_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }

    // 2. Warm launcher activation (100 samples: fresh dirty full frame ready for input).
    let mut open_ms = Vec::with_capacity(100);
    for _ in 0..100 {
        let t0 = Instant::now();
        diff.invalidate();
        let f = Fixture { cfg: cfg.clone(), ..Default::default() };
        let cmds = f.ui_cmds();
        let dirty = diff.diff(&cmds, (WIDTH, HEIGHT), scale).as_present();
        let frame = aether_ui::present::Frame { dirty, alpha: 255, ..aether_ui::present::Frame::new(w, h, dpi, &tokens, &cmds) };
        surface.present(&gfx, window.0, &frame).unwrap();
        open_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }

    // 3. Keystroke to visible feedback under concurrent background Shared snapshot churn (100 samples).
    let shared = crate::worker::Shared::new(cfg.clone());
    let stop = Arc::new(AtomicBool::new(false));
    let mut bg = Vec::new();
    for tid in 0..2 {
        let (s, flag) = (Arc::clone(&shared), Arc::clone(&stop));
        bg.push(std::thread::spawn(move || {
            let mut n = 0u64;
            while !flag.load(Ordering::Relaxed) {
                n = n.wrapping_add(1);
                let _ = s.config.lock().theme;
                s.search_generation.fetch_add(1, Ordering::Relaxed);
                if tid == 0 && n % 16 == 0 {
                    let mut snap = s.snapshot.lock();
                    Arc::make_mut(&mut *snap).uptime_secs = n;
                }
                std::thread::yield_now();
            }
        }));
    }
    let mut load_ms = Vec::with_capacity(100);
    for step in 0..100 {
        let q = queries[step % queries.len()];
        let t0 = Instant::now();
        let live_cfg = shared.config.lock().clone();
        let f = Fixture {
            cfg: (*live_cfg).clone(),
            query: q,
            items: catalog.iter().take(6).cloned().collect(),
            selected: step % 6,
            ..Default::default()
        };
        let cmds = f.ui_cmds();
        let dirty = diff.diff(&cmds, (WIDTH, HEIGHT), scale).as_present();
        let frame = aether_ui::present::Frame { dirty, alpha: 255, ..aether_ui::present::Frame::new(w, h, dpi, &tokens, &cmds) };
        surface.present(&gfx, window.0, &frame).unwrap();
        load_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    stop.store(true, Ordering::Relaxed);
    for h in bg {
        let _ = h.join();
    }
    shared.shutdown();

    let stats = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        let pct = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        (pct(0.50), pct(0.95), pct(0.99), v[v.len() - 1])
    };
    let (k50, k95, k99, kmax) = stats(key_ms);
    let (o50, o95, o99, omax) = stats(open_ms);
    let (l50, l95, l99, lmax) = stats(load_ms);
    println!("p3_cold_start: {cold_ms:.2} ms");
    println!("p3_key_to_frame (n=200): p50={k50:.3} ms p95={k95:.3} ms p99={k99:.3} ms max={kmax:.3} ms (limit p95 <= 50 ms)");
    println!("p3_warm_open    (n=100): p50={o50:.3} ms p95={o95:.3} ms p99={o99:.3} ms max={omax:.3} ms (limit p95 <= 100 ms)");
    println!("p3_under_load   (n=100): p50={l50:.3} ms p95={l95:.3} ms p99={l99:.3} ms max={lmax:.3} ms (limit p95 <= 50 ms)");
    assert!(k95 <= 50.0, "key-to-frame p95 {k95:.3} ms > 50 ms");
    assert!(o95 <= 100.0, "warm activation p95 {o95:.3} ms > 100 ms");
    assert!(l95 <= 50.0, "key-to-frame under load p95 {l95:.3} ms > 50 ms");
}
