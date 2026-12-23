//! Windows whose program does not say what they are: web apps opened in a browser, apps run by a
//! shared host such as `electron.exe`, and helper processes that show the window of their app.
//!
//! - [`identify`]: gives such a window its own identity, name and way to reopen it.
//! - [`Links`]: what the pinned `.lnk` files open, so a running app joins its pin.
//! - [`site_icon`]: a web app window carries its site's icon. It is kept in
//!   `%LOCALAPPDATA%\AetherShell\web-icons`, so a pin looks the same while the app is closed.
//! - [`keep`]: writes the shortcut behind "Keep in Dock" for a web app.
//!
//! Reading shortcuts and window icons happens on workers. Nothing here uses the network.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use aether_system::app_identity::{self, Shortcut};
use aether_system::web_app;
use aether_types::DockAppItem;
use aether_ui::icons::RawIcon;
use parking_lot::Mutex;
use windows::Win32::Foundation::HWND;

use super::icons::{alpha_weighted_luma, basename_lower};
use super::state::{fnv64, pin_matches, DockGroup};

/// A loading page shows the browser's own icon, then a grey globe, then its own. The first never
/// counts ([`Print::is_like`]); others count once they stayed the same this long.
const SETTLE: Duration = Duration::from_secs(2);
/// The same for a grey icon, which may be the globe, and for replacing an icon already shown.
const SETTLE_DOUBTFUL: Duration = Duration::from_secs(20);

// ---- Identity --------------------------------------------------------------------------------

/// Web app shown by a window, `None` for everything else.
pub fn site_of(item: &DockAppItem) -> Option<&str> {
    item.aumid.as_deref().and_then(web_app::id_of)
}

/// Fills in what the program of a web app or hosted app does not say. Worker only.
pub fn identify(item: &mut DockAppItem) {
    if let Some(id) = site_of(item).map(str::to_string) {
        let aumid = item.aumid.clone().unwrap_or_default();
        item.app_id = aumid.to_ascii_lowercase();
        item.relaunch = web_app::command(&item.exe_path, &id, &aumid).unwrap_or_default();
        if let Some(name) = web_app::site_name(&id) {
            item.display_name = name;
        } else {
            let asked = app_identity::window_relaunch(HWND(item.hwnd as *mut _));
            item.display_name = asked.name.unwrap_or_default();
            item.icon_path = asked.icon.unwrap_or_default();
            if let Some(c) = asked.command.filter(|c| web_app::split_command(c).is_some()) {
                item.relaunch = c;
            }
        }
    } else if basename_lower(&item.exe_path) == "electron.exe" {
        // An app run from its project folder: only its Start menu shortcut knows its name and icon.
        if let Some(lnk) = app_identity::lnk_for_exe(&item.exe_path) {
            item.display_name = Path::new(&lnk).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            item.icon_path = lnk.clone();
            item.relaunch = lnk;
        }
    } else if item.aumid.is_some() && !super::icons::is_packaged(item) {
        let asked = app_identity::window_relaunch(HWND(item.hwnd as *mut _));
        let app = asked.command.as_deref().and_then(|c| owner_of(c, &item.exe_path)).filter(|a| Path::new(a).is_file());
        if let Some(app) = app {
            item.display_name = asked.name.unwrap_or_else(|| std::mem::take(&mut item.display_name));
            item.icon_path = app.clone();
            item.relaunch = app;
        }
    }
}

/// Program started by the plain relaunch command of a window, when the window's own program
/// `helper` lies in a folder below it. Steam shows its windows from `bin\cef\..\steamwebhelper.exe`.
fn owner_of(command: &str, helper: &str) -> Option<String> {
    let exe = match web_app::split_command(command) {
        Some((exe, args)) if args.is_empty() => exe,
        Some(_) => return None,
        None => command.trim().to_string(),
    };
    let dir = folder_of(&exe);
    let below = folder_of(helper).strip_prefix(&dir).is_some_and(|rest| rest.starts_with('\\'));
    (!dir.is_empty() && below && exe.to_ascii_lowercase().ends_with(".exe")).then_some(exe)
}

// ---- Pinned shortcuts ------------------------------------------------------------------------

/// What a pinned `.lnk` opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// A program: full path, or a bare name when a launcher starts it.
    App(String),
    /// A web app in the browser of folder `dir`. `own_icon`: the shortcut names an icon file.
    Web { dir: String, id: String, own_icon: bool },
}

/// [`Link`]s by lower-case pin.
pub type Links = HashMap<String, Link>;

fn folder_of(path: &str) -> String {
    path.trim().rsplit_once(['\\', '/']).map_or("", |(d, _)| d).to_ascii_lowercase()
}

/// Reads `sc`; `None` when its window cannot be told from the program and arguments.
pub fn link_of(sc: &Shortcut) -> Option<Link> {
    let icon = sc.icon.trim().to_ascii_lowercase();
    if let Some(id) = web_app::id_from_args(&sc.args) {
        return Some(Link::Web { dir: folder_of(&sc.target), id, own_icon: !icon.is_empty() && !icon.ends_with(".exe") });
    }
    let target = basename_lower(&sc.target);
    if !target.ends_with(".exe") {
        return None;
    }
    // `Update.exe --processStart App.exe` is how self-updating apps start.
    if let Some((_, app)) = sc.args.split_once("--processStart") {
        let app = app.trim_start_matches(['=', ' ', '"']).split(['"', ' ']).next().unwrap_or_default();
        return app.to_ascii_lowercase().ends_with(".exe").then(|| Link::App(app.to_string()));
    }
    // Other arguments pick a game or a script of a shared program, whose window may be anything.
    let plain = sc.args.split_whitespace().all(|a| {
        a.starts_with("--source-shortcut-location") || matches!(a, "--profile-directory=Default" | "--profile-directory=\"Default\"")
    });
    (plain || target == "electron.exe").then(|| Link::App(sc.target.clone()))
}

impl Link {
    pub fn matches(&self, item: &DockAppItem) -> bool {
        match self {
            Self::App(exe) => pin_matches(exe, item),
            Self::Web { dir, id, .. } => site_of(item).is_some_and(|s| s.eq_ignore_ascii_case(id)) && folder_of(&item.exe_path) == *dir,
        }
    }
}

#[derive(Default)]
struct LinkCache {
    /// Shortcut time stamps already read.
    seen: HashMap<String, Option<SystemTime>>,
    links: Arc<Links>,
}

fn link_cache() -> &'static Mutex<LinkCache> {
    static C: OnceLock<Mutex<LinkCache>> = OnceLock::new();
    C.get_or_init(Mutex::default)
}

/// Links read so far (cheap clone).
pub fn links() -> Arc<Links> {
    link_cache().lock().links.clone()
}

/// Reads the pinned shortcuts that are new or changed, and the saved icons of their web apps.
pub fn learn(pins: &[String]) {
    for pin in pins.iter().map(|p| p.trim()) {
        let key = pin.to_ascii_lowercase();
        if !key.ends_with(".lnk") {
            continue;
        }
        let stamp = std::fs::metadata(pin).and_then(|m| m.modified()).ok();
        if link_cache().lock().seen.get(&key) == Some(&stamp) {
            continue;
        }
        let link = app_identity::read_shortcut(Path::new(pin)).as_ref().and_then(link_of);
        if let Some(Link::Web { id, own_icon: false, .. }) = &link {
            restore(&id.to_ascii_lowercase());
        }
        let mut c = link_cache().lock();
        let map = Arc::make_mut(&mut c.links);
        match link {
            Some(l) => map.insert(key.clone(), l),
            None => map.remove(&key),
        };
        c.seen.insert(key, stamp);
        CHANGES.fetch_add(1, Ordering::AcqRel);
    }
}

// ---- Site icons ------------------------------------------------------------------------------

/// Icon of a web app, as its window last showed it.
#[derive(Debug, Clone)]
pub struct SiteIcon {
    /// Changes with the picture.
    pub key: u64,
    pub raw: Arc<RawIcon>,
    pub luma: f32,
}

impl SiteIcon {
    fn new(raw: RawIcon) -> Self {
        Self { key: picture_key(&raw), luma: alpha_weighted_luma(&raw.2), raw: Arc::new(raw) }
    }
}

fn picture_key((w, h, px): &RawIcon) -> u64 {
    let start = 0xcbf2_9ce4_8422_2325u64 ^ (u64::from(*w) << 32 | u64::from(*h));
    px.iter().fold(start, |k, b| (k ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// Coarse left half of a picture. The right half is left out: browsers put the profile's badge
/// there.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Print([f32; Print::ROWS * Print::COLS * 3]);

impl Print {
    const ROWS: usize = 8;
    const COLS: usize = 4;
    /// Mean difference per channel (of 255) up to which two pictures are the same one, scaled
    /// differently.
    const SAME: f32 = 14.0;

    fn of((w, h, px): &RawIcon) -> Self {
        let (w, h) = (*w as usize, *h as usize);
        let mut sum = [0.0f32; Self::ROWS * Self::COLS * 3];
        let mut count = [0u32; Self::ROWS * Self::COLS];
        for (i, p) in px.chunks_exact(4).enumerate().take(w * h) {
            let (col, row) = (i % w * Self::COLS * 2 / w, i / w * Self::ROWS / h);
            if col < Self::COLS {
                let cell = row * Self::COLS + col;
                count[cell] += 1;
                (0..3).for_each(|c| sum[cell * 3 + c] += f32::from(p[c]));
            }
        }
        for (i, v) in sum.iter_mut().enumerate() {
            *v /= count[i / 3].max(1) as f32;
        }
        Self(sum)
    }

    fn is_like(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).map(|(a, b)| (a - b).abs()).sum::<f32>() / self.0.len() as f32 <= Self::SAME
    }
}

/// Icon of the browser itself, read once per program.
fn browser_print(exe: &str) -> Option<Print> {
    static P: OnceLock<Mutex<HashMap<String, Print>>> = OnceLock::new();
    let cache = P.get_or_init(Mutex::default);
    if let Some(p) = cache.lock().get(exe) {
        return Some(*p);
    }
    let p = Print::of(&aether_ui::icons::extract_icon_bgra(exe)?);
    cache.lock().insert(exe.to_string(), p);
    Some(p)
}

fn is_grey((_, _, px): &RawIcon) -> bool {
    px.chunks_exact(4).all(|p| p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap() < 16)
}

/// An open web app to look at.
#[derive(Debug, Clone)]
pub struct Open {
    /// Lower-case web app id.
    pub site: String,
    pub hwnd: isize,
    /// Its browser.
    pub exe: String,
    /// The icon may carry an unread mark: show it, but do not save it.
    pub unread: bool,
}

#[derive(Debug, Default)]
struct Entry {
    shown: Option<SiteIcon>,
    /// Newer picture and when it first appeared.
    next: Option<(u64, Instant)>,
    /// The saved icon was looked for.
    restored: bool,
}

impl Entry {
    /// Takes in what the window shows now; `true` when the tile changes.
    fn observe(&mut self, raw: RawIcon, now: Instant) -> bool {
        let key = picture_key(&raw);
        if self.shown.as_ref().is_some_and(|s| s.key == key) {
            self.next = None;
            return false;
        }
        match self.next {
            Some((k, since)) if k == key => {
                let doubtful = is_grey(&raw) || self.shown.as_ref().is_some_and(|s| !is_grey(&s.raw));
                if now.saturating_duration_since(since) < if doubtful { SETTLE_DOUBTFUL } else { SETTLE } {
                    return false;
                }
                self.shown = Some(SiteIcon::new(raw));
                self.next = None;
                true
            }
            _ => {
                self.next = Some((key, now));
                false
            }
        }
    }
}

static CHANGES: AtomicU64 = AtomicU64::new(0);

/// Goes up whenever a link or a site icon changed.
pub fn changes() -> u64 {
    CHANGES.load(Ordering::Acquire)
}

fn icons() -> &'static Mutex<HashMap<String, Entry>> {
    static I: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    I.get_or_init(Mutex::default)
}

/// Icon to draw for web app `id` (lower case); `None` until its window showed one.
pub fn site_icon(id: &str) -> Option<SiteIcon> {
    icons().lock().get(id).and_then(|e| e.shown.clone())
}

fn restore(id: &str) {
    if icons().lock().get(id).is_some_and(|e| e.restored) {
        return;
    }
    let saved = folder().and_then(|d| load(&d, id)).map(SiteIcon::new);
    let mut map = icons().lock();
    let e = map.entry(id.to_string()).or_default();
    e.restored = true;
    if e.shown.is_none() && saved.is_some() {
        e.shown = saved;
        CHANGES.fetch_add(1, Ordering::AcqRel);
    }
}

/// Looks at the windows again; `true` when an icon changed. Worker only.
pub fn look(windows: &[Open]) -> bool {
    let mut changed = false;
    for Open { site: id, hwnd, exe, unread } in windows {
        restore(id);
        let Some(raw) = aether_ui::icons::extract_hwnd_icon_bgra(*hwnd) else { continue };
        if browser_print(exe).is_none_or(|b| b.is_like(&Print::of(&raw))) {
            continue;
        }
        let new = {
            let mut map = icons().lock();
            let e = map.entry(id.clone()).or_default();
            if !e.observe(raw, Instant::now()) {
                continue;
            }
            e.shown.clone()
        };
        changed = true;
        CHANGES.fetch_add(1, Ordering::AcqRel);
        if let (Some(icon), Some(dir), false) = (new, folder(), *unread) {
            // Without a saved copy the pin shows a letter until the app opens again.
            let _ = save(&dir, id, &icon.raw);
        }
    }
    changed
}

const MAGIC: &[u8; 4] = b"AWI1";

fn folder() -> Option<PathBuf> {
    if cfg!(test) {
        return std::env::var_os("AETHER_WEB_ICONS").map(PathBuf::from);
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("AetherShell").join("web-icons"))
}

fn file_of(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{:016x}.bin", fnv64(&id.to_ascii_lowercase())))
}

fn save(dir: &Path, id: &str, (w, h, px): &RawIcon) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(px);
    std::fs::write(file_of(dir, id), out)
}

fn load(dir: &Path, id: &str) -> Option<RawIcon> {
    let b = std::fs::read(file_of(dir, id)).ok()?;
    let word = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?));
    let (w, h) = (word(4)?, word(8)?);
    let sound = b.starts_with(MAGIC) && (8..=256).contains(&w) && (8..=256).contains(&h) && b.len() == 12 + (w * h * 4) as usize;
    sound.then(|| (w, h, b[12..].to_vec()))
}

// ---- Keep in Dock ----------------------------------------------------------------------------

fn file_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { ' ' } else { c }).collect();
    let s = s.trim().trim_end_matches('.').trim_end();
    if s.is_empty() { "Web app".into() } else { s.chars().take(60).collect() }
}

/// Pin for `g`. A web app has no program of its own, so it gets a shortcut in `dir`.
pub fn keep(g: &DockGroup, dir: &Path) -> Option<String> {
    let spec = g.pin_spec()?;
    let Some((target, args)) = web_app::split_command(&spec) else { return Some(spec) };
    let icon = g.windows.first().map(|w| w.icon_path.clone()).unwrap_or_default();
    std::fs::create_dir_all(dir).ok()?;
    let base = file_name(&g.display_name);
    for n in 1..10 {
        let path = dir.join(if n == 1 { format!("{base}.lnk") } else { format!("{base} {n}.lnk") });
        let text = path.to_string_lossy().into_owned();
        match app_identity::read_shortcut(&path) {
            Some(old) if old.target.eq_ignore_ascii_case(&target) && old.args == args => {}
            _ if path.exists() => continue,
            _ => app_identity::write_shortcut(&path, &Shortcut { target: target.clone(), args: args.clone(), icon: icon.clone() }).ok()?,
        }
        learn(std::slice::from_ref(&text));
        return Some(text);
    }
    None
}

/// Where [`keep`] puts its shortcuts.
pub fn shortcuts_dir() -> PathBuf {
    aether_types::Config::app_dir().join("Web apps")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::state::{build_groups, win};

    fn sc(target: &str, args: &str, icon: &str) -> Shortcut {
        Shortcut { target: target.into(), args: args.into(), icon: icon.into() }
    }

    #[test]
    fn shortcuts_find_the_window_they_open() {
        let web = r"C:\Web\web.exe";
        let chat = win(1, 1, web, "Chat", Some("Web.chat.example.com_/app"));
        let page = win(2, 1, web, "News - Web", Some("Web"));
        let link = link_of(&sc(web, "--app=https://chat.example.com/app", "")).unwrap();
        assert!(link.matches(&chat) && !link.matches(&page));
        assert!(!link.matches(&win(3, 1, r"C:\Other\web.exe", "Chat", Some("Other.chat.example.com_/app"))), "another browser");
        // The browser's own pin leaves its web apps alone.
        let browser = link_of(&sc(web, "--source-shortcut-location=start-menu", web)).unwrap();
        assert!(browser.matches(&page) && !browser.matches(&chat));
        // An installed site starts through a helper next to the browser and names its icon.
        let site = link_of(&sc(r"C:\Web\proxy.exe", "--profile-directory=Default --app-id=abc", r"C:\Data\Site.ico")).unwrap();
        assert_eq!(site, Link::Web { dir: r"c:\web".into(), id: "_crx_abc".into(), own_icon: true });
        assert!(site.matches(&win(4, 1, web, "", Some("Web._crx_abc"))));

        assert_eq!(link_of(&sc(r"C:\Chat\Update.exe", "--processStart Chat.exe", "")), Some(Link::App("Chat.exe".into())));
        assert_eq!(link_of(&sc(r"C:\Hub\launcher.exe", "--game=story", "")), None, "a launcher's window is not the game's");
        assert_eq!(link_of(&sc(r"C:\Docs\guide.pdf", "", "")), None);
        let dev = r"C:\Work\node_modules\electron\dist\electron.exe";
        assert_eq!(link_of(&sc(dev, r"C:\Work", r"C:\Work\app.ico")), Some(Link::App(dev.into())));
    }

    #[test]
    fn a_helper_window_belongs_to_the_app_it_names() {
        let app = r"C:\Hub\hub.exe";
        let helper = r"C:\Hub\bin\web\hubhelper.exe";
        assert_eq!(owner_of(app, helper).as_deref(), Some(app));
        assert_eq!(owner_of(r#""C:\Hub\hub.exe""#, helper).as_deref(), Some(app));
        assert_eq!(owner_of(r#""C:\Hub\hub.exe" --profile=2"#, helper), None, "opens something particular");
        assert_eq!(owner_of(app, app), None, "its own window");
        assert_eq!(owner_of(app, r"C:\Hubble\x\other.exe"), None);
        assert_eq!(owner_of("hub.exe", helper), None);
        // The window joins its pin, reopens it and is pinned as it.
        let mut w = win(1, 1, helper, "Hub", Some("Hub.Client"));
        assert_eq!(build_groups(&[app.to_string()], vec![w.clone()]).len(), 2);
        w.relaunch = app.into();
        let g = build_groups(&[app.to_string()], vec![w.clone()]);
        assert_eq!((g.len(), g[0].windows.len()), (1, 1));
        assert!(link_of(&sc(app, "", "")).unwrap().matches(&w));
        assert_eq!(build_groups(&[], vec![w]).remove(0).pin_spec().as_deref(), Some(app));
    }

    #[test]
    fn a_site_icon_counts_once_the_page_has_settled() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let icon = |b: u8, g: u8| (8, 8, [b, g, 90, 255].repeat(64));
        let (globe, site, newer) = (icon(90, 90), icon(200, 40), icon(20, 160));
        let shown = |e: &Entry| e.shown.as_ref().map(|s| s.key);
        let mut e = Entry::default();
        assert!(!e.observe(globe.clone(), at(0)) && !e.observe(globe.clone(), at(5)), "slow page");
        assert!(!e.observe(site.clone(), at(6)), "just loaded");
        assert_eq!(shown(&e), None);
        assert!(e.observe(site.clone(), at(9)));
        assert_eq!(shown(&e), Some(picture_key(&site)));
        assert!(!e.observe(site.clone(), at(11)), "nothing new");
        // A reload flashes the globe: the tile keeps its icon.
        assert!(!e.observe(globe.clone(), at(12)) && !e.observe(globe.clone(), at(20)) && !e.observe(site.clone(), at(21)));
        assert!(!e.observe(globe.clone(), at(23)) && !e.observe(globe.clone(), at(33)), "the wait starts over");
        assert_eq!(shown(&e), Some(picture_key(&site)));
        // A site that changed its icon, and one whose icon is grey, get there in the end.
        assert!(!e.observe(newer.clone(), at(40)) && !e.observe(newer.clone(), at(50)) && e.observe(newer.clone(), at(60)));
        let mut grey = Entry::default();
        assert!(!grey.observe(globe.clone(), at(0)) && grey.observe(globe.clone(), at(20)));
        assert!(!grey.observe(site.clone(), at(21)) && grey.observe(site.clone(), at(23)), "a globe gives way at once");
    }

    #[test]
    fn the_browsers_own_icon_never_stands_for_a_site() {
        // A white tile with a dark middle, at two sizes, with and without a badge on the right.
        let draw = |n: u32, badge: bool, ink: [u8; 4]| -> RawIcon {
            let px = (0..n * n).flat_map(|i| {
                let (x, y) = (i % n * 32 / n, i / n * 32 / n);
                match (x, y) {
                    (18.., 0..14) if badge => [30, 160, 90, 255],
                    (8..24, 8..24) => ink,
                    _ => [255; 4],
                }
            });
            (n, n, px.collect())
        };
        let own = Print::of(&draw(32, false, [40, 10, 10, 255]));
        assert!(own.is_like(&Print::of(&draw(48, true, [40, 10, 10, 255]))), "scaled, with a badge");
        assert!(!own.is_like(&Print::of(&draw(48, false, [240, 100, 90, 255]))), "a site on a white tile too");
        assert!(!own.is_like(&Print::of(&(32, 32, [240, 100, 90, 255].repeat(1024)))));
        assert!(!own.is_like(&Print::of(&(32, 32, vec![0; 4096]))));
    }

    #[test]
    fn saved_icons_survive_a_restart_and_reject_damage() {
        let dir = std::env::temp_dir().join(format!("aether-web-icons-{}", std::process::id()));
        let icon: RawIcon = (8, 9, (0..288).map(|i| i as u8).collect());
        save(&dir, "Chat.example.com_/app", &icon).unwrap();
        assert_eq!(load(&dir, "chat.example.com_/app"), Some(icon));
        assert_eq!(load(&dir, "other_/"), None);
        let f = file_of(&dir, "chat.example.com_/app");
        let mut b = std::fs::read(&f).unwrap();
        b.pop();
        std::fs::write(&f, b).unwrap();
        assert_eq!(load(&dir, "chat.example.com_/app"), None, "cut short");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keeping_a_web_app_writes_a_shortcut_that_finds_it_again() {
        let dir = std::env::temp_dir().join(format!("aether-web-pins-{}", std::process::id()));
        let web = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let group = |path: &str| {
            let mut w = win(1, 1, &web, "Chat", Some(&format!("Web.chat.example.com_/{path}")));
            identify(&mut w);
            build_groups(&[], vec![w]).remove(0)
        };
        let g = group("app");
        assert_eq!((g.display_name.as_str(), g.site.as_deref()), ("Example Chat", Some("chat.example.com_/app")));
        let pin = keep(&g, &dir).unwrap();
        assert!(pin.ends_with(r"\Example Chat.lnk"), "{pin}");
        assert_eq!(keep(&g, &dir).unwrap(), pin, "pinning again reuses it");
        assert!(keep(&group("work"), &dir).unwrap().ends_with(r"\Example Chat 2.lnk"), "another page of the site");
        assert!(links()[&pin.to_ascii_lowercase()].matches(&g.windows[0]));
        // Ordinary apps are pinned by program, as before.
        let plain = build_groups(&[], vec![win(2, 2, r"C:\x\a.exe", "", None)]).remove(0);
        assert_eq!(keep(&plain, &dir).as_deref(), Some(r"C:\x\a.exe"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(file_name("A: b?"), "A  b");
    }
}
