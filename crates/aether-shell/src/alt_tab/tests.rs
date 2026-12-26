use super::*;
use aether_types::{SurfaceStyle, ThemeName};
use aether_ui::scene::Cmd;
use aether_ui::shadow::BAKED_MARGIN_DIP;
use std::io::{BufRead, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    Asked,
    Shown,
    Switched,
}

static NOTES: Mutex<Vec<(Note, Instant)>> = Mutex::new(Vec::new());

pub fn note(n: Note) {
    NOTES.lock().push((n, Instant::now()));
}

static TRACE: Mutex<Option<Vec<(Instant, String)>>> = Mutex::new(None);

/// Notes what happened, while the live test listens.
pub fn trace(what: impl FnOnce() -> String) {
    if let Some(t) = TRACE.lock().as_mut() {
        t.push((Instant::now(), what()));
    }
}

/// Somebody else used the keyboard or the mouse while the live test ran: its result says nothing.
static DISTURBED: AtomicBool = AtomicBool::new(false);

/// Says when and by what, never which key.
pub fn disturbed(by: &str) {
    if !DISTURBED.swap(true, Ordering::AcqRel) {
        trace(|| format!("disturbed by {by}"));
    }
}

/// The window the switcher last went for.
pub static AIM: AtomicIsize = AtomicIsize::new(0);
/// Every window that existed when the live test began.
static BEFORE: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Another program opened a window during the live test and took the front with it. A window that
/// was there before, or one the switcher went for, is no excuse.
pub fn seen_in_front(window: isize) {
    let before = BEFORE.lock();
    if window != 0 && !before.is_empty() && !before.contains(&window) && AIM.load(Ordering::Acquire) != window {
        disturbed("a window another program just opened");
    }
}

/// Sees every real click. The switcher's own look at the buttons uses up what a plain query reports.
fn watch_clicks() {
    unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let injected = (*(lp.0 as *const MSLLHOOKSTRUCT)).flags & LLMHF_INJECTED != 0;
        if code >= 0 && !injected && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
            disturbed("a click");
        }
        CallNextHookEx(None, code, wp, lp)
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: hook and message loop of this thread; both end with the process.
        unsafe {
            let h = SetWindowsHookExW(WH_MOUSE_LL, Some(hook), Some(GetModuleHandleW(None).unwrap().into()), 0);
            tx.send(h.is_ok()).unwrap();
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {}
        }
    });
    assert_eq!(rx.recv(), Ok(true), "no mouse hook");
}

fn all_windows() -> Vec<isize> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        (*(lp.0 as *mut Vec<isize>)).push(h.0 as isize);
        true.into()
    }
    let mut all = Vec::new();
    // SAFETY: the callback only pushes into `all`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(cb), LPARAM(&raw mut all as isize)) };
    all
}

/// Keys of the test only. What a person types is never written down.
pub fn trace_key(ev: &crate::win_key::KeyEv, route: crate::win_key::Route) {
    if !ev.injected {
        disturbed(match ev.vk {
            0xA4 | 0xA0 | 0x09 | 0x27 => "a key the test uses",
            0x10..=0x12 | 0x5B | 0x5C | 0xA1..=0xA5 => "another modifier",
            0x07 | 0x0E | 0x0F | 0x15..=0x1A | 0xAD..=0xB7 | 0xE0..=0xFF => "a key code nobody types",
            _ => "another key",
        });
        return;
    }
    trace(|| format!("key {:02x} {} ready {} alt {} -> {route:?}", ev.vk, if ev.down { "down" } else { "up" }, ev.ready, ev.mods.alt));
}

#[test]
fn keys_survive_the_message() {
    for k in SwitchKey::ALL {
        assert_eq!(SwitchKey::from_wparam(k as usize), Some(k));
    }
    assert_eq!(SwitchKey::from_wparam(0), None);
}

#[test]
fn a_window_whose_use_was_not_reported_goes_where_it_lies() {
    let w = |hwnd, rank: Option<usize>| Seen { hwnd, rank, apart: false };
    let apart = |hwnd, rank| Seen { hwnd, rank, apart: true };
    // Three windows opened in the background and used one after the other; 9 was reported.
    assert_eq!(by_use(&[w(3, None), w(2, None), w(1, None), w(9, Some(0))], 3), [3, 2, 1, 9]);
    // Used, then covered by 9 and 8: behind the one right above it.
    assert_eq!(by_use(&[w(9, Some(0)), w(5, None), w(8, Some(1))], 9), [9, 5, 8]);
    // Reported uses win over the place on screen.
    assert_eq!(by_use(&[w(7, Some(2)), w(8, Some(0)), w(9, Some(1))], 8), [8, 9, 7]);
    // A window on top of everything, or a minimised one, was not used just because of its place.
    assert_eq!(by_use(&[apart(4, None), w(9, Some(1)), w(8, Some(0)), apart(6, None)], 8), [8, 9, 4, 6]);
    assert_eq!(by_use(&[apart(4, Some(1)), w(9, Some(2)), w(8, Some(0))], 8), [8, 4, 9]);
    // Nothing of these in front (the desktop).
    assert_eq!(by_use(&[w(1, None), w(2, None)], 0), [1, 2]);
}

#[test]
fn the_first_tab_lands_on_the_previous_app() {
    assert_eq!((first_pick(4, true, false), first_pick(4, true, true)), (1, 3));
    assert_eq!(first_pick(4, false, false), 0, "nothing in front: back to the last app");
    assert_eq!((first_pick(1, true, false), first_pick(1, true, true)), (0, 0));
}

fn win(hwnd: isize, title: &str) -> Win {
    Win { hwnd, title: title.into(), minimized: false, app: DockAppItem::default() }
}

fn session(n: isize, sel: usize) -> Switcher {
    let mut s = Switcher::new(IconStore::new());
    s.session = Some(Session { wins: (0..n).map(|i| win(-1 - i, "x")).collect(), sel, front: 0, shown: None, up: 0 });
    s
}

#[test]
fn stepping_wraps_and_a_closed_window_keeps_the_selection() {
    let mut s = session(3, 2);
    let sel = |s: &Switcher| s.session.as_ref().map(|s| (s.sel, s.wins[s.sel].hwnd));
    s.select(SwitchKey::Next);
    assert_eq!(sel(&s), Some((0, -1)));
    s.select(SwitchKey::Prev);
    assert_eq!(sel(&s), Some((2, -3)));
    assert!(s.drop_windows(|w| w.hwnd == -1));
    assert_eq!(sel(&s), Some((1, -3)), "a window before it went away");
    assert!(s.drop_windows(|w| w.hwnd == -3));
    assert_eq!(sel(&s), Some((0, -2)));
    assert!(!s.drop_windows(|_| true), "nothing left to show");
}

/// The cards over a drawn landscape in OLED and Glass (`AETHER_DISPLAY_PROOFS=<dir>`).
#[test]
#[ignore = "writes pictures"]
fn native_switcher_proof() {
    use aether_ui::frost::{build, Fit, Picture};
    use aether_ui::present::RectPx;
    let gfx = Gfx::new().unwrap();
    let (w, h) = (1600u32, 900u32);
    let rgb = crate::bar_ui::tests::landscape(w, h);
    let screen = RectPx::new(0, 0, w as i32, h as i32);
    let bgra: Vec<u8> = rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    let desktop = BitmapData { key: 1, width: w, height: h, bgra: bgra.into() };
    let titles = ["Reading list \u{2013} Notes", "Budget 2026.xlsx", "Winter trip, day 3 of 9: the long way round", "main.rs", "Inbox", "Music", "Terminal"];
    for (theme, style, name) in [
        (ThemeName::Hearth, SurfaceStyle::Oled, "oled"),
        (ThemeName::Hearth, SurfaceStyle::Glass, "glass"),
        (ThemeName::Snow, SurfaceStyle::Glass, "glass-light"),
    ] {
        let mut cfg = Config { theme, ..Config::default() };
        cfg.appearance.surface_style = style;
        let tokens = aether_types::DesignTokens::from_config(&cfg);
        if style == SurfaceStyle::Glass {
            aether_ui::frost::publish(vec![build(&Picture { width: w, height: h, rgb: &rgb }, Fit::Fill, screen, screen, [0; 3]).unwrap()], &tokens);
        } else {
            aether_ui::frost::clear();
        }
        let layout = Layout::new(titles.len(), (w as f32, h as f32 - 40.0));
        let icons: Vec<CachedIcon> = (0..titles.len()).map(|i| {
            let c = [[90, 160, 240], [96, 180, 60], [230, 140, 60], [60, 90, 220], [200, 80, 160], [70, 70, 230], [120, 120, 120]][i];
            CachedIcon { id: 500 + i as u64, width: 48, height: 48, bgra: [c[0], c[1], c[2], 255].repeat(48 * 48).into() }
        }).collect();
        // The last one is minimised, one is a tall window, the rest are wide.
        let live = |i: usize, r: Rect| {
            let p = Layout::picture(r);
            (i != 6).then(|| if i == 5 { Rect::new(p.x + 72.0, p.y, 72.0, p.h) } else { p })
        };
        let cards: Vec<Card<'_>> = (0..titles.len()).map(|i| {
            let r = layout.card(i, 0).unwrap();
            Card { index: i, rect: r, title: titles[i], icon: Some(&icons[i]), live: live(i, r) }
        }).collect();
        let border = Border::new(view::CARD.0 as u32, view::CARD.1 as u32, view::CARD_R, ring::RING);
        let px = border.turned(&Wheel::new(RingColors::Google), 0);
        let shadow = BakedShadow::new(24, 96, tokens.shadow_strength);
        let v = View {
            layout: &layout,
            cards: &cards,
            selected: 1,
            hover: Some(Hit::Card(2)),
            glide: layout.card(1, 0),
            ring: Some((RING_SLOT, 1, Arc::new(BitmapData { key: 0, width: border.width, height: border.height, bgra: px.into() }))),
        };
        let c = view::build(&v, &tokens, &shadow);
        let (x, y) = ((w as f32 - layout.size.0) * 0.5 - BAKED_MARGIN_DIP, (h as f32 - layout.size.1) * 0.5 - BAKED_MARGIN_DIP);
        let mut cmds = vec![Cmd::BitmapCover { rect: Rect::new(0.0, 0.0, w as f32, h as f32), radius: 0.0, bitmap: desktop.clone() }];
        cmds.push(Cmd::PushTransform { cx: 0.0, cy: 0.0, scale: 1.0, dx: x, dy: y });
        cmds.extend(c.cmds);
        // Stand-ins for what DWM draws on top.
        for (i, r) in cards.iter().enumerate().filter_map(|(i, c)| Some((i, c.live?))) {
            let r = Rect::new(r.x + BAKED_MARGIN_DIP, r.y + BAKED_MARGIN_DIP, r.w, r.h);
            let (bg, ink) = if i % 2 == 0 { (0xF6F6F4FF, 0x9A9CA4FF) } else { (0x20232BFF, 0x6C7386FF) };
            cmds.push(Cmd::FillRect { rect: r, radius: 0.0, color: bg });
            for l in 0..7 {
                let len = [0.5, 0.8, 0.72, 0.86, 0.4, 0.78, 0.6][(l + i) % 7];
                cmds.push(Cmd::FillRect { rect: Rect::new(r.x + 12.0, r.y + 14.0 + l as f32 * 14.0, (r.w - 24.0) * len, 4.0), radius: 1.0, color: ink });
            }
        }
        cmds.push(Cmd::PopTransform);
        let cmds = aether_ui::frost::resolve(&cmds, (0, 0), 96).unwrap_or(cmds);
        crate::d2d::review_scene(&gfx, &tokens, &cmds, (w as f32, h as f32), 96, &format!("switch-{name}"));
    }
    aether_ui::frost::clear();
}

// ---- Live test: real key strokes, real windows ------------------------------------------------

const HOST: &str = "AETHER_SWITCH_HOST";
/// Process id of the test the helpers belong to.
const OWNER: &str = "AETHER_SWITCH_OWNER";

fn host_title(owner: &str, n: &str) -> windows::core::HSTRING {
    format!("Snow switch test {n} of {owner}").into()
}

/// Time to draw the cards the first time and again, on a window that is never shown.
#[test]
#[ignore = "measures"]
fn first_cards_time() {
    let hwnd = create_window().unwrap();
    STATE.with(|s| *s.borrow_mut() = Some(Switcher::new(IconStore::new())));
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    assert!(gfx().is_some());
    eprintln!("Direct2D and fonts {:.1} ms", ms(t));
    for turn in ["first", "second", "third"] {
        let t = Instant::now();
        assert_eq!(with(|s| s.open(false)), Some(true));
        let opened = ms(t);
        with(Switcher::reveal);
        paint(hwnd);
        eprintln!("{turn} cards: list {opened:.1} ms, with drawing {:.1} ms", ms(t));
        with(Switcher::finish);
    }
    // SAFETY: own window.
    let _ = unsafe { DestroyWindow(hwnd) };
    STATE.with(|s| s.borrow_mut().take());
    aether_ui::overlay::clear_thread_gfx();
}

/// Helper process of [`live_alt_tab`]: a plain window with a menu bar that reports what reaches it.
#[test]
#[ignore = "helper process"]
fn switch_host() {
    let Ok(n) = std::env::var(HOST) else { return };
    unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_ENTERMENULOOP => eprintln!("MENU"),
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP if wp.0 == 9 => eprintln!("TAB"),
            WM_DESTROY => PostQuitMessage(0),
            _ => {}
        }
        DefWindowProcW(h, msg, wp, lp)
    }
    // SAFETY: a window of this helper process.
    unsafe {
        let class = w!("SnowSwitchHost");
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: class, hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(6 as *mut _), ..Default::default() };
        RegisterClassW(&wc);
        let menu = CreateMenu().unwrap();
        AppendMenuW(menu, MF_STRING, 1, w!("&File")).unwrap();
        let i: i32 = n.parse().unwrap();
        let title = host_title(&std::env::var(OWNER).unwrap_or_default(), &n);
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), class, &title, WS_OVERLAPPEDWINDOW | WS_VISIBLE, 200 + i * 60, 160 + i * 60, 520, 320, None, Some(menu), None, None).unwrap();
        // Closed together with the test, however that ends.
        let raw = h.0 as isize;
        std::thread::spawn(move || {
            let _ = std::io::stdin().lines().count();
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        });
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            DispatchMessageW(&m);
        }
    }
}

/// Helper process of [`live_alt_tab`]: types what it reads (`+a4 -a4 .20` = press, release, wait).
/// A process of its own, so the test gets no right to the foreground that a keyboard would not give.
#[test]
#[ignore = "helper process"]
fn switch_typist() {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    if std::env::var(HOST).is_err() {
        return;
    }
    let key = |vk: u16, up: bool| {
        let flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
        let i = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } };
        // SAFETY: one initialised INPUT.
        unsafe { SendInput(&[i], std::mem::size_of::<INPUT>() as i32) };
    };
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        for t in line.split_whitespace() {
            match t.split_at(1) {
                (".", ms) => std::thread::sleep(Duration::from_millis(ms.parse().unwrap())),
                (sign, vk) => key(u16::from_str_radix(vk, 16).unwrap(), sign == "-"),
            }
        }
        eprintln!("DONE");
    }
    for vk in [0xA4, 0xA0, 0x09] {
        // SAFETY: plain key state query.
        if unsafe { GetAsyncKeyState(i32::from(vk)) } < 0 {
            key(vk, true);
        }
    }
}

/// 200 Alt+Tab switches between three windows of its own, typed by another process. Types on the
/// real desktop: run it only when nobody else is typing.
#[test]
#[ignore = "types on the real desktop"]
fn live_alt_tab() {
    use crate::win_key::{RouterOpts, WinKeyGuard};
    use std::process::{Child, Command, Stdio};
    if std::env::var("AETHER_LIVE_KEYS").is_err() {
        return;
    }
    // A second copy would type into this one.
    // SAFETY: a named mutex, held until this process ends.
    let alone = unsafe {
        let m = windows::Win32::System::Threading::CreateMutexW(None, false, w!("Local\\SnowLiveAltTab"));
        m.is_ok() && windows::Win32::Foundation::GetLastError() != windows::Win32::Foundation::ERROR_ALREADY_EXISTS
    };
    assert!(alone, "another copy of this test is running");
    // The icon workers read the settings.
    crate::app::init_shared(aether_config::ConfigStore::in_memory(Config::default()), false);
    let spawn = |test: &str, n: &str| -> Child {
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture", &format!("alt_tab::tests::{test}")])
            .env(HOST, n)
            .env(OWNER, std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut hosts: Vec<Child> = (1..=3).map(|n| spawn("switch_host", &n.to_string())).collect();
    let mut typist = spawn("switch_typist", "0");
    let (tx, heard) = std::sync::mpsc::channel::<String>();
    for c in hosts.iter_mut() {
        let (err, tx) = (c.stderr.take().unwrap(), tx.clone());
        std::thread::spawn(move || std::io::BufReader::new(err).lines().map_while(Result::ok).for_each(|l| drop(tx.send(l))));
    }
    let mut typed = std::io::BufReader::new(typist.stderr.take().unwrap()).lines().map_while(Result::ok);
    let mut keys = typist.stdin.take().unwrap();
    let mut find = |n: usize| {
        let title = host_title(&std::process::id().to_string(), &n.to_string());
        for _ in 0..200 {
            // SAFETY: lookup by title.
            if let Ok(h) = unsafe { FindWindowW(None, &title) } {
                return h.0 as isize;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("window {n} did not open");
    };
    let ids: Vec<isize> = (1..=3).map(&mut find).collect();
    let front = || {
        // SAFETY: plain query.
        unsafe { GetForegroundWindow() }.0 as isize
    };
    let wait = |want: isize| {
        let t = Instant::now();
        while front() != want && t.elapsed() < Duration::from_millis(600) {
            std::thread::sleep(Duration::from_millis(1));
        }
        (front() == want).then(|| t.elapsed())
    };

    // The windows' programs are still starting: until they handle messages, Windows itself does not
    // know that one of them was in use.
    std::thread::sleep(Duration::from_millis(700));
    // Clicks from before the test do not count.
    // SAFETY: plain key state queries.
    (1..=6).for_each(|b| _ = unsafe { GetAsyncKeyState(b) });
    *TRACE.lock() = Some(Vec::new());
    *BEFORE.lock() = all_windows();
    watch_clicks();
    sync(true);
    let guard = WinKeyGuard::start_with(HWND::default(), 0, RouterOpts { alt_tab: true, ..RouterOpts::OFF });
    // Its thread installs the hook just after the guard returns.
    let ready = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        crate::win_key::hook_installed()
    });
    assert!(ready, "no keyboard hook");
    // Until the switcher has drawn its first cards, Alt+Tab belongs to Windows.
    let t = Instant::now();
    ask();
    while !answered() && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(answered(), "the switcher did not wake up");
    eprintln!("awake after {} ms", t.elapsed().as_millis());
    let mut fails = Vec::new();
    for id in &ids {
        switch_to(*id);
        if wait(*id).is_none() {
            fails.push("could not bring the test windows forward".to_string());
        }
        // The switcher must also remember windows that were in front for a moment only.
        std::thread::sleep(Duration::from_millis(15));
    }
    std::thread::sleep(Duration::from_millis(60));
    // Newest first.
    let mut order: Vec<isize> = ids.iter().rev().copied().collect();
    // Alt+Shift changes the keyboard language unless Windows sees another key in between.
    let layouts = || -> Vec<isize> {
        // SAFETY: plain queries.
        ids.iter().map(|id| unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout(GetWindowThreadProcessId(HWND(*id as *mut _), None)) }.0 as isize).collect()
    };
    let typed_in = layouts();
    let mut took = Vec::new();
    let total = std::env::var("AETHER_SWITCHES").ok().and_then(|n| n.parse().ok()).unwrap_or(200);
    for i in 0..total {
        // SAFETY: plain key state queries.
        if (1..=6).any(|b| b != 3 && unsafe { GetAsyncKeyState(b) } != 0) {
            disturbed("a mouse button");
        }
        if !fails.is_empty() || DISTURBED.load(Ordering::Acquire) {
            break;
        }
        // Mostly quick taps at different speeds; some with two steps, back again, arrows, cards up.
        let gap = [0, 4, 9, 16, 30][i % 5];
        let (steps, script) = match i % 8 {
            2 => (1, format!("+a4 .{gap} .12 +09 -09 .5 +09 -09 .5 +a0 +09 -09 .5 -a4 -a0")),
            3 => (2, format!("+a4 .{gap} .12 +09 -09 .5 +09 -09 .8 -a4")),
            5 => (1, format!("+a4 .{gap} .12 +09 -09 .5 +09 -09 .5 +a0 +09 -09 -a0 .5 -a4")),
            6 => (1, "+a4 .30 +09 -09 .160 -a4".to_string()),
            7 => (2, "+a4 .30 +09 -09 .120 +27 -27 .40 -a4".to_string()),
            _ => (1, format!("+a4 .{gap} .12 +09 .{gap} -09 .{gap} -a4")),
        };
        if front() != order[0] {
            fails.push(format!("switch {i}: something else came to the front; stopped"));
            break;
        }
        let want = order.remove(steps);
        order.insert(0, want);
        writeln!(keys, "{script}").unwrap();
        while typed.next().is_some_and(|l| !l.contains("DONE")) {}
        match wait(want) {
            Some(t) => took.push(t),
            None => fails.push(format!("switch {i} ({script}) did not land")),
        }
        if layouts() != typed_in {
            fails.push(format!("switch {i} ({script}) changed the keyboard language"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    // Minimised windows come back too.
    if fails.is_empty() {
        for id in ids.iter().cycle().take(6) {
            // SAFETY: a window of the helper process.
            unsafe {
                let _ = ShowWindowAsync(HWND(*id as *mut _), SW_MINIMIZE);
            }
            std::thread::sleep(Duration::from_millis(250));
            // SAFETY: plain query.
            if !switch_to(*id) || wait(*id).is_none() || unsafe { IsIconic(HWND(*id as *mut _)).as_bool() } {
                fails.push("a minimised window did not come back".into());
            }
        }
    }
    // SAFETY: plain key state queries.
    let clicked = (1..=6).any(|b| b != 3 && unsafe { GetAsyncKeyState(b) } != 0);
    let disturbed = clicked || DISTURBED.load(Ordering::Acquire);
    let t = TRACE.lock().take().unwrap();
    BEFORE.lock().clear();
    let passed = |s: &str| s.starts_with("key 09") && s.ends_with("Pass");
    if let Some(at) = t.iter().position(|(_, s)| s.starts_with("disturbed")) {
        t[at.saturating_sub(14)..].iter().take(24).for_each(|(at, what)| eprintln!("{:8.1} ms  {what}", at.duration_since(t[0].0).as_secs_f64() * 1000.0));
    }
    if !disturbed && (!fails.is_empty() || t.iter().any(|(_, s)| passed(s))) {
        eprintln!("windows {ids:x?}, wanted order {order:x?}, front {:x}", front());
        let from = t.iter().position(|(_, s)| passed(s)).unwrap_or(t.len().saturating_sub(30)).saturating_sub(16);
        t[from..].iter().take(60).for_each(|(at, what)| eprintln!("{:8.1} ms  {what}", at.duration_since(t[0].0).as_secs_f64() * 1000.0));
    }
    drop(keys);
    let _ = typist.wait();
    drop(guard);
    sync(false);
    let stuck = alt_held();
    for h in &mut hosts {
        drop(h.stdin.take());
        let _ = h.wait();
    }
    drop(tx);
    let leaks: Vec<String> = heard.iter().filter(|l| l.contains("MENU") || l.contains("TAB")).collect();
    let notes = std::mem::take(&mut *NOTES.lock());
    let mut frames: Vec<Duration> = notes.windows(2).filter(|p| p[0].0 == Note::Asked && p[1].0 == Note::Shown).map(|p| p[1].1 - p[0].1).collect();
    let line = |v: &mut Vec<Duration>| {
        v.sort();
        let at = |q: f64| v.get(((v.len() as f64 - 1.0) * q) as usize).map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        format!("{} · median {:.1} ms · p99 {:.1} ms · max {:.1} ms", v.len(), at(0.5), at(0.99), at(1.0))
    };
    eprintln!("switches after Alt up: {}", line(&mut took));
    eprintln!("menu bars or Tabs that got through: {leaks:?} · Alt stuck: {stuck}");
    eprintln!("cards after Tab (waits {SHOW_AFTER_MS} ms on purpose): {}", line(&mut frames));
    if disturbed {
        let why = t.iter().find(|(_, s)| s.starts_with("disturbed"));
        eprintln!("VOID: {} at {:.0} of {:.0} ms", why.map_or("clicked at the end", |(_, s)| s), why.map_or(0.0, |(at, _)| at.duration_since(t[0].0).as_secs_f64() * 1000.0), t.last().map_or(0.0, |(at, _)| at.duration_since(t[0].0).as_secs_f64() * 1000.0));
        return;
    }
    assert!(fails.is_empty() && leaks.is_empty() && !stuck, "{fails:?}");
    assert_eq!(took.len(), total);
}
