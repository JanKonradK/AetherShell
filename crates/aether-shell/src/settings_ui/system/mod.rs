//! Settings ▸ System: Display, Sound, Network & Bluetooth, Personalization, Apps & startup,
//! Power & storage and About & defaults.
//!
//! Like the rest of `settings_ui`, drawing is pure: every page reads the last probe result kept in
//! [`SysState`] and emits hit targets ([`SysAct`]). Live reads and writes of Windows state run on
//! worker threads ([`jobs`]) and land through the window's `job_done`, never on the UI thread.
//! Pickers open a native context menu ([`menu`]); destructive actions go menu -> inline confirm.

pub mod about;
pub mod apps;
pub mod display;
pub mod jobs;
pub mod network;
pub mod personalization;
pub mod power;
pub mod sound;

use std::time::Instant;

use aether_types::{AudioMixerSnapshot, ThemePalette};
use aether_ui::scene::{Align, FontRole, Rect};
use aether_ui::widgets::{Badge, Button, ButtonStyle, Dropdown, Slider, Toggle, Tone};

use super::{Act, Field, SettingsState, Ui, GROUP_GAP, ROW_PAD};
use display::DisplayGuard;
use jobs::{Done, Job};

/// One System page (a `system_*` section).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Display,
    Sound,
    Network,
    Personalization,
    Apps,
    Power,
    About,
}

impl Page {
    #[cfg(test)]
    pub const ALL: [Page; 7] =
        [Page::Display, Page::Sound, Page::Network, Page::Personalization, Page::Apps, Page::Power, Page::About];

    /// Page of a `schema::SECTIONS` id; `None` for the AetherShell sections.
    pub fn of(section: &str) -> Option<Page> {
        Some(match section {
            "system_display" => Page::Display,
            "system_sound" => Page::Sound,
            "system_network" => Page::Network,
            "system_personalization" => Page::Personalization,
            "system_apps" => Page::Apps,
            "system_power" => Page::Power,
            "system_about" => Page::About,
            _ => return None,
        })
    }

    #[cfg(test)]
    pub const fn section(self) -> &'static str {
        match self {
            Page::Display => "system_display",
            Page::Sound => "system_sound",
            Page::Network => "system_network",
            Page::Personalization => "system_personalization",
            Page::Apps => "system_apps",
            Page::Power => "system_power",
            Page::About => "system_about",
        }
    }

    const fn bit(self) -> u16 {
        1 << self as u16
    }
}

/// Native-menu pickers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuKind {
    Monitor,
    Resolution,
    Refresh,
    Orientation,
    Output,
    Input,
    Fit,
    Plan,
    Mode,
    Timeout(Timeout),
    /// Actions of one Wi-Fi network (index into `network::Data::networks`).
    Wifi(u16),
    /// Actions of one installed app (index into `apps::Data::apps`).
    App(u16),
    /// The storage "\u{2026}" menu (cleanup).
    Storage,
}

/// AC/DC screen and sleep timeouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Timeout {
    ScreenAc,
    ScreenDc,
    SleepAc,
    SleepDc,
}

impl Timeout {
    pub const ALL: [Timeout; 4] = [Timeout::ScreenAc, Timeout::ScreenDc, Timeout::SleepAc, Timeout::SleepDc];

    pub const fn on_battery(self) -> bool {
        matches!(self, Timeout::ScreenDc | Timeout::SleepDc)
    }
}

/// A choice made in a [`MenuKind`] menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pick {
    Monitor(u8),
    Resolution(u16),
    Refresh(u16),
    Orientation(u8),
    Output(u16),
    Input(u16),
    Fit(u8),
    Plan(u16),
    Mode(u8),
    Timeout(Timeout, u8),
    WifiConnect(u16),
    WifiDisconnect,
    WifiForget(u16),
    Uninstall(u16),
    Clean,
}

/// Percent sliders of the System pages (applied on release, like setting sliders).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SysSlider {
    Brightness(u8),
    Master,
    Mic,
    Session(u16),
}

/// Windows Settings deep links (tertiary exits; never an undocumented API).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Link {
    Scale,
    DefaultApps,
    Bluetooth,
    WifiSettings,
}

impl Link {
    pub const fn uri(self) -> &'static str {
        match self {
            Link::Scale => "ms-settings:display",
            Link::DefaultApps => "ms-settings:defaultapps?registeredAppUser=AetherShell",
            Link::Bluetooth => "ms-settings:bluetooth",
            Link::WifiSettings => "ms-settings:network-wifi",
        }
    }
}

/// Hit target of a System page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SysAct {
    Menu(MenuKind),
    Pick(Pick),
    Slider(SysSlider),
    Link(Link),
    DisplayKeep,
    DisplayRevert,
    MakePrimary,
    WifiScan,
    /// Connects with the typed key.
    WifiSubmit,
    WifiCancel,
    Vpn(u16),
    Bt(u16),
    Browse,
    Startup(u16),
    /// About & defaults: register / unregister Aether Photos.
    PhotosDefault,
    /// About & defaults: register / unregister Aether Video.
    VideoDefault,
    ConfirmYes,
    ConfirmNo,
}

/// A destructive action waiting for its inline confirmation (by stable id, not index).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirm {
    Forget(Box<str>),
    /// Registry key of the app.
    Uninstall(String),
    Clean,
}

/// System slider drag in progress (value applied on release).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SysDrag {
    pub slider: SysSlider,
    pub track: Rect,
    pub value: f32,
}

impl SysDrag {
    pub fn follow(&mut self, x: f32) -> bool {
        let v = aether_ui::widgets::value_at_x(self.track, 0.0, 100.0, 1.0, x);
        std::mem::replace(&mut self.value, v) != v
    }
}

/// Last probe results and transient UI state of the System pages.
#[derive(Default)]
pub struct SysState {
    pub display: Option<Box<display::Data>>,
    pub sound: Option<Box<AudioMixerSnapshot>>,
    pub network: Option<Box<network::Data>>,
    pub wallpaper: Option<Box<personalization::Data>>,
    pub apps: Option<Box<apps::Data>>,
    pub power: Option<Box<power::Data>>,
    pub about: Option<Box<about::Data>>,
    /// Display page: selected monitor.
    pub monitor: usize,
    /// Display page: 15 s Keep/Revert of a mode change (restores the `DEVMODEW` snapshot).
    pub guard: DisplayGuard,
    /// Wi-Fi network waiting for its key.
    pub key_for: Option<Box<str>>,
    pub confirm: Option<Confirm>,
    /// Installed apps filter (kept while the field is not focused).
    pub app_filter: String,
    pub drag: Option<SysDrag>,
    /// A Wi-Fi scan was started and has not been re-read yet.
    pub scanning: bool,
}

impl SysState {
    /// Leaving a page drops its half-finished interactions (never the display guard).
    pub fn leave(&mut self) {
        self.key_for = None;
        self.confirm = None;
        self.drag = None;
    }

    /// Stores a probe result or a finished job.
    pub fn apply(&mut self, done: Done, now: Instant) -> Option<(String, bool)> {
        match done {
            Done::Data(d) => {
                self.store(d);
                None
            }
            Done::Job(out) => {
                if out.page == Page::Network {
                    self.scanning &= !out.scan_done;
                }
                if let Some(snap) = out.snapshot {
                    self.guard.arm(snap, now);
                }
                out.status
            }
        }
    }

    fn store(&mut self, d: jobs::Data) {
        use jobs::Data as D;
        match d {
            D::Display(x) => {
                self.monitor = self.monitor.min(x.displays.len().saturating_sub(1));
                self.display = Some(x);
            }
            D::Sound(x) => self.sound = Some(x),
            D::Network(x) => self.network = Some(x),
            D::Personalization(x) => self.wallpaper = Some(x),
            D::Apps(x) => self.apps = Some(x),
            D::Power(x) => self.power = Some(x),
            D::About(x) => self.about = Some(x),
        }
    }

    /// Current value of a slider (0..=100).
    pub fn slider_value(&self, s: SysSlider) -> Option<f32> {
        let v = match s {
            SysSlider::Brightness(i) => self.display.as_ref()?.brightness.get(usize::from(i))?.pct,
            SysSlider::Master => self.sound.as_ref()?.default_output.volume_pct,
            SysSlider::Mic => self.sound.as_ref()?.default_input.volume_pct,
            SysSlider::Session(i) => self.sound.as_ref()?.sessions.get(usize::from(i))?.volume_pct,
        };
        Some(f32::from(v))
    }
}

/// What the window does for a [`SysAct`].
pub enum Step {
    /// State changed in place; repaint.
    Redraw,
    Menu(MenuKind),
    Job(Job),
    /// Focus a text field (the Wi-Fi key).
    Focus(Field),
    /// Opens a `ms-settings:` page.
    Open(&'static str),
    /// Restore the display snapshot now (Revert).
    RestoreDisplay,
    /// Wallpaper file picker (needs the window as owner).
    Browse,
    Status(String, bool),
}

/// Resolves a click on a System target against the last probe results.
pub fn plan(st: &mut SettingsState, a: SysAct) -> Step {
    let sys = &mut st.sys;
    match a {
        SysAct::Menu(kind) => Step::Menu(kind),
        SysAct::Slider(_) => Step::Redraw,
        SysAct::Link(l) => Step::Open(l.uri()),
        SysAct::DisplayKeep => {
            sys.guard.keep();
            Step::Redraw
        }
        SysAct::DisplayRevert => Step::RestoreDisplay,
        SysAct::MakePrimary => display::make_primary(sys).map_or(Step::Redraw, Step::Job),
        SysAct::WifiScan => {
            sys.scanning = true;
            Step::Job(Job::WifiScan)
        }
        SysAct::WifiSubmit => {
            let Some(ssid) = sys.key_for.take() else { return Step::Redraw };
            let key = st.edit.text().to_string();
            st.edit.set("");
            st.focus = None;
            if key.is_empty() {
                st.sys.key_for = Some(ssid);
                return Step::Status("Type the network key first".into(), false);
            }
            let secret = aether_types::SecretString::from_str(&key);
            drop(key);
            Step::Job(Job::WifiConnect(ssid, Some(secret)))
        }
        SysAct::WifiCancel => {
            sys.key_for = None;
            st.edit.set("");
            st.focus = None;
            Step::Redraw
        }
        SysAct::Vpn(i) => network::vpn_job(sys, i).map_or(Step::Redraw, Step::Job),
        SysAct::Bt(i) => network::bt_job(sys, i).map_or(Step::Redraw, Step::Job),
        SysAct::Browse => Step::Browse,
        SysAct::Startup(i) => apps::startup_job(sys, i).map_or(Step::Redraw, Step::Job),
        SysAct::PhotosDefault => about::photos_job(sys).map_or(Step::Redraw, Step::Job),
        SysAct::VideoDefault => about::video_job(sys).map_or(Step::Redraw, Step::Job),
        SysAct::ConfirmNo => {
            sys.confirm = None;
            Step::Redraw
        }
        SysAct::ConfirmYes => match sys.confirm.take() {
            Some(Confirm::Forget(ssid)) => Step::Job(Job::WifiForget(ssid)),
            Some(Confirm::Uninstall(key)) => apps::uninstall_job(sys, &key).map_or(Step::Redraw, Step::Job),
            Some(Confirm::Clean) => Step::Job(Job::Clean),
            None => Step::Redraw,
        },
        SysAct::Pick(p) => pick(st, p),
    }
}

fn pick(st: &mut SettingsState, p: Pick) -> Step {
    let sys = &mut st.sys;
    let job = match p {
        Pick::Monitor(i) => {
            sys.monitor = usize::from(i);
            return Step::Redraw;
        }
        Pick::Resolution(i) => display::resolution_job(sys, usize::from(i)),
        Pick::Refresh(i) => display::refresh_job(sys, usize::from(i)),
        Pick::Orientation(i) => display::orientation_job(sys, usize::from(i)),
        Pick::Output(i) => sound::default_job(sys, aether_types::AudioFlow::Render, usize::from(i)),
        Pick::Input(i) => sound::default_job(sys, aether_types::AudioFlow::Capture, usize::from(i)),
        Pick::Fit(i) => personalization::fit_job(usize::from(i)),
        Pick::Plan(i) => power::plan_job(sys, usize::from(i)),
        Pick::Mode(i) => power::mode_job(usize::from(i)),
        Pick::Timeout(t, i) => power::timeout_job(t, usize::from(i)),
        Pick::WifiConnect(i) => match network::connect(sys, usize::from(i)) {
            network::Connect::Job(j) => Some(j),
            network::Connect::NeedsKey(ssid) => {
                sys.key_for = Some(ssid);
                st.edit.set("");
                return Step::Focus(Field::WifiKey);
            }
            network::Connect::Settings => return Step::Open(Link::WifiSettings.uri()),
            network::Connect::Nothing => None,
        },
        Pick::WifiDisconnect => Some(Job::WifiDisconnect),
        Pick::WifiForget(i) => {
            sys.confirm = network::ssid(sys, usize::from(i)).map(Confirm::Forget);
            return Step::Redraw;
        }
        Pick::Uninstall(i) => {
            sys.confirm = apps::key(sys, usize::from(i)).map(Confirm::Uninstall);
            return Step::Redraw;
        }
        Pick::Clean => {
            sys.confirm = Some(Confirm::Clean);
            return Step::Redraw;
        }
    };
    job.map_or(Step::Redraw, Step::Job)
}

/// Job for a released slider.
pub fn slider_job(sys: &SysState, s: SysSlider, value: f32) -> Option<Job> {
    let pct = value.round().clamp(0.0, 100.0) as u8;
    if sys.slider_value(s).is_some_and(|v| v.round() as u8 == pct) {
        return None;
    }
    match s {
        SysSlider::Brightness(i) => {
            let key = sys.display.as_ref()?.brightness.get(usize::from(i))?.monitor_key.clone();
            Some(Job::Brightness(key, pct))
        }
        SysSlider::Master => Some(Job::Volume(jobs::VolumeTarget::Master, pct)),
        SysSlider::Mic => Some(Job::Volume(jobs::VolumeTarget::Mic, pct)),
        SysSlider::Session(i) => {
            let id = sys.sound.as_ref()?.sessions.get(usize::from(i))?.id.clone();
            Some(Job::Volume(jobs::VolumeTarget::Session(id), pct))
        }
    }
}

/// One entry of a picker menu; `pick: None` is a non-clickable header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub label: String,
    pub pick: Option<Pick>,
    pub checked: bool,
    pub danger: bool,
}

impl MenuItem {
    fn info(label: impl Into<String>) -> Self {
        Self { label: label.into(), pick: None, checked: false, danger: false }
    }

    fn choice(label: impl Into<String>, pick: Pick, checked: bool) -> Self {
        Self { label: label.into(), pick: Some(pick), checked, danger: false }
    }

    fn danger(label: impl Into<String>, pick: Pick) -> Self {
        Self { label: label.into(), pick: Some(pick), checked: false, danger: true }
    }
}

/// Entries of a picker menu (empty: nothing to offer).
pub fn menu(sys: &SysState, kind: MenuKind) -> Vec<MenuItem> {
    match kind {
        MenuKind::Monitor | MenuKind::Resolution | MenuKind::Refresh | MenuKind::Orientation => {
            display::menu(sys, kind)
        }
        MenuKind::Output | MenuKind::Input => sound::menu(sys, kind),
        MenuKind::Fit => personalization::menu(sys),
        MenuKind::Plan | MenuKind::Mode | MenuKind::Timeout(_) | MenuKind::Storage => power::menu(sys, kind),
        MenuKind::Wifi(i) => network::menu(sys, usize::from(i)),
        MenuKind::App(i) => apps::menu(sys, usize::from(i)),
    }
}

/// Draws the System page of the visible section.
pub(super) fn draw(ui: &mut Ui<'_>, page: Page) {
    match page {
        Page::Display => display::draw(ui),
        Page::Sound => sound::draw(ui),
        Page::Network => network::draw(ui),
        Page::Personalization => personalization::draw(ui),
        Page::Apps => apps::draw(ui),
        Page::Power => power::draw(ui),
        Page::About => about::draw(ui),
    }
}

// ---- Rows ----------------------------------------------------------------------------------

/// Trailing control of a System row.
pub(super) enum Trail<'a> {
    None,
    /// Muted value text.
    Value(String),
    Button(&'a str, ButtonStyle, Act),
    /// Picker trigger opening a native menu.
    Picker(String, MenuKind),
    Toggle(bool, Act),
    Badge(&'a str, Tone),
    /// Read-only row: lock glyph and a neutral badge (e.g. "Managed by administrator").
    Locked(&'a str),
    Slider(SysSlider),
    /// "\u{2026}" menu (secondary actions; destructive ones confirm).
    More(MenuKind),
    /// Usage bar, `0..=1`; `warn` when nearly full.
    Bar(f32, bool),
}

pub(super) struct Row<'a> {
    /// Setting spec the row stands for (search, right-click).
    pub spec: Option<&'static str>,
    pub icon: Option<&'static str>,
    pub title: String,
    pub detail: String,
    pub trail: Trail<'a>,
}

impl<'a> Row<'a> {
    pub fn new(title: impl Into<String>, trail: Trail<'a>) -> Self {
        Self { spec: None, icon: None, title: title.into(), detail: String::new(), trail }
    }

    pub fn spec(mut self, id: &'static str) -> Self {
        self.spec = Some(id);
        self
    }

    pub fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = d.into();
        self
    }

    pub fn icon(mut self, glyph: &'static str) -> Self {
        self.icon = Some(glyph);
        self
    }
}

const GLYPH_MORE: &str = "\u{E712}";
const GLYPH_LOCK: &str = "\u{E72E}";

/// Grouped inset card of rows (`label` empty: no header). Nothing at all without rows.
pub(super) fn card(ui: &mut Ui<'_>, label: &str, rows: &[Row<'_>]) {
    if rows.is_empty() {
        return;
    }
    match label {
        "" => ui.y += GROUP_GAP * ui.s(),
        _ => ui.group(label),
    }
    let heights: Vec<f32> = rows.iter().map(|r| ui.row_h(!r.detail.is_empty())).collect();
    let card = ui.take(heights.iter().sum(), 0.0);
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    ui.c.fill(card, radius, pal.pill_bg);
    let hairline = ThemePalette::with_alpha(pal.border, (pal.border & 0xFF) as u8 / 2);
    let mut y = card.y;
    for (n, (row, h)) in rows.iter().zip(heights).enumerate() {
        let r = Rect::new(card.x, y, card.w, h);
        if n > 0 {
            let x = r.x + ROW_PAD * ui.s();
            ui.c.fill(Rect::new(x, y.round(), r.right() - x, 1.0), 0.0, hairline);
        }
        draw_row(ui, row, r);
        y += h;
    }
}

/// A muted one-line note inside the content column (empty / loading / error text).
pub(super) fn note(ui: &mut Ui<'_>, text: &str) {
    ui.y += 8.0 * ui.s();
    ui.note(text);
}

fn trail_w(ui: &Ui<'_>, t: &Trail<'_>, avail: f32) -> f32 {
    let s = ui.s();
    let body = |t: &str| (ui.measure)(t, FontRole::Body);
    let w = match t {
        Trail::None => 0.0,
        Trail::Value(v) => body(v).min(avail * 0.5),
        Trail::Button(label, ..) => body(label) + 28.0 * s,
        Trail::Picker(label, _) => (body(label) + 52.0 * s).clamp(120.0 * s, 260.0 * s),
        Trail::Toggle(..) => Toggle::size(&ui.c.tokens).0,
        Trail::Badge(text, _) => Badge::size(&ui.c.tokens, (ui.measure)(text, Badge::ROLE)).0,
        Trail::Locked(text) => {
            Badge::size(&ui.c.tokens, (ui.measure)(text, Badge::ROLE)).0 + ui.c.tokens.body_size * 1.5
        }
        Trail::Slider(_) => 220.0 * s,
        Trail::More(_) => ui.control_h(),
        Trail::Bar(..) => 160.0 * s,
    };
    w.min(avail * 0.6)
}

fn draw_row(ui: &mut Ui<'_>, row: &Row<'_>, r: Rect) {
    if let Some(i) = row.spec.and_then(super::schema::index_of) {
        ui.c.hit(r, Act::Row(i));
    }
    let (s, pal) = (ui.s(), ui.c.pal);
    let (body, small) = (ui.c.tokens.body_size, ui.c.tokens.small_size);
    let mut inner = r.inset(ROW_PAD * s, 0.0);
    if let Some(glyph) = row.icon {
        let side = body * 1.5;
        ui.c.text(Rect::new(inner.x, r.y, side, r.h), glyph, FontRole::Icon, pal.muted, Align::Left);
        inner.x += side + 8.0 * s;
        inner.w -= side + 8.0 * s;
    }
    let w = trail_w(ui, &row.trail, inner.w);
    let h = ui.control_h().min(r.h - 4.0);
    let control = Rect::new(inner.right() - w, r.y + (r.h - h) * 0.5, w, h);
    let text_w = (control.x - inner.x - if w > 0.0 { 12.0 * s } else { 0.0 }).max(0.0);
    let text_h = body * 1.5 + if row.detail.is_empty() { 0.0 } else { small * 1.5 };
    let title = Rect::new(inner.x, r.y + (r.h - text_h) * 0.5, text_w, body * 1.5);
    ui.c.text(title, row.title.clone(), FontRole::Body, pal.text, Align::Left);
    if !row.detail.is_empty() {
        let line = Rect::new(inner.x, title.bottom(), text_w, small * 1.5);
        ui.c.text(line, row.detail.clone(), FontRole::Small, pal.muted, Align::Left);
    }
    trail(ui, &row.trail, control);
}

fn trail(ui: &mut Ui<'_>, t: &Trail<'_>, r: Rect) {
    let pal = ui.c.pal;
    match t {
        Trail::None => {}
        Trail::Value(v) => ui.c.text(r, v.clone(), FontRole::Body, pal.muted, Align::Right),
        Trail::Button(label, style, act) => {
            Button::new(label, *style).draw(&mut ui.c, r, Some(*act));
        }
        Trail::Picker(label, kind) => {
            let items = [label.as_str()];
            let dd = Dropdown { items: &items, selected: Some(0), placeholder: "", open: false };
            dd.draw_trigger(&mut ui.c, r, Some(Act::Sys(SysAct::Menu(*kind))));
        }
        Trail::Toggle(on, act) => {
            let (w, h) = Toggle::size(&ui.c.tokens);
            let tr = Rect::new(r.right() - w, r.y + (r.h - h) * 0.5, w, h);
            ui.toggle(*on, tr, *act);
        }
        Trail::Badge(text, tone) => {
            let (bw, bh) = Badge::size(&ui.c.tokens, (ui.measure)(text, Badge::ROLE));
            let b = Rect::new(r.right() - bw, r.y + (r.h - bh) * 0.5, bw, bh);
            Badge::new(text, *tone).draw(&mut ui.c, b);
        }
        Trail::Locked(text) => {
            let (bw, bh) = Badge::size(&ui.c.tokens, (ui.measure)(text, Badge::ROLE));
            let b = Rect::new(r.right() - bw, r.y + (r.h - bh) * 0.5, bw, bh);
            Badge::new(text, Tone::Neutral).draw(&mut ui.c, b);
            let side = ui.c.tokens.body_size * 1.5;
            let lock = Rect::new(b.x - side, r.y, side, r.h);
            ui.c.text(lock, GLYPH_LOCK, FontRole::Icon, pal.muted, Align::Center);
        }
        Trail::Slider(k) => {
            let drag = ui.st.sys.drag.filter(|d| d.slider == *k);
            let stored = ui.st.sys.slider_value(*k).unwrap_or(0.0);
            let mut slider = Slider::new(drag.map_or(stored, |d| d.value), 0.0, 100.0, 1.0, "%");
            slider.active = drag.is_some();
            ui.sys_sliders.push((*k, slider.layout(&ui.c.tokens, r).track));
            slider.draw(&mut ui.c, r, Some(Act::Sys(SysAct::Slider(*k))));
        }
        Trail::More(kind) => {
            Button::new("", ButtonStyle::Ghost).icon(GLYPH_MORE).draw(
                &mut ui.c,
                r,
                Some(Act::Sys(SysAct::Menu(*kind))),
            );
        }
        Trail::Bar(frac, warn) => {
            let h = (6.0 * ui.s()).round().max(2.0);
            let track = Rect::new(r.x, r.y + (r.h - h) * 0.5, r.w, h);
            ui.c.fill(track, 0.4 * h, pal.pill_hover);
            let fill = Rect { w: (track.w * frac.clamp(0.0, 1.0)).max(h), ..track };
            ui.c.fill(fill, 0.4 * h, if *warn { pal.warn } else { pal.accent });
        }
    }
}

/// Inline confirmation of a destructive action: what happens, then Cancel and the danger button.
pub(super) fn confirm_card(ui: &mut Ui<'_>, text: &str, detail: &str, verb: &str) {
    let s = ui.s();
    ui.y += 12.0 * s;
    let h = ui.row_h(!detail.is_empty()) + 8.0 * s;
    let r = ui.take(h, 0.0);
    let (pal, radius, surface) = (ui.c.pal, ui.c.tokens.corner_radius, ui.c.tokens.surface_hi);
    ui.c.fill(r, radius, surface);
    let pad = ROW_PAD * s;
    let bh = ui.control_h().min(r.h - 4.0);
    let y = r.y + (r.h - bh) * 0.5;
    let yes_w = (ui.measure)(verb, FontRole::Body) + 28.0 * s;
    let no_w = (ui.measure)("Cancel", FontRole::Body) + 28.0 * s;
    let yes = Rect::new(r.right() - pad - yes_w, y, yes_w, bh);
    let no = Rect::new(yes.x - 8.0 * s - no_w, y, no_w, bh);
    Button::new(verb, ButtonStyle::Danger).draw(&mut ui.c, yes, Some(Act::Sys(SysAct::ConfirmYes)));
    Button::new("Cancel", ButtonStyle::Secondary).draw(&mut ui.c, no, Some(Act::Sys(SysAct::ConfirmNo)));
    let (body, small) = (ui.c.tokens.body_size, ui.c.tokens.small_size);
    let tw = (no.x - r.x - pad - 12.0 * s).max(0.0);
    let th = body * 1.5 + if detail.is_empty() { 0.0 } else { small * 1.5 };
    let title = Rect::new(r.x + pad, r.y + (r.h - th) * 0.5, tw, body * 1.5);
    ui.c.text(title, text.to_string(), FontRole::Body, pal.text, Align::Left);
    if !detail.is_empty() {
        let line = Rect::new(title.x, title.bottom(), tw, small * 1.5);
        ui.c.text(line, detail.to_string(), FontRole::Small, pal.muted, Align::Left);
    }
}

/// `1,234,567`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// `1.2 GB`, `340 MB`, `12 KB`.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    match u {
        0 => format!("{n} bytes"),
        _ if v >= 100.0 => format!("{v:.0} {}", UNITS[u]),
        _ => format!("{v:.1} {}", UNITS[u]),
    }
}

/// Bits of every page with a probe in flight (one probe per page at a time).
pub(super) const fn page_bit(p: Page) -> u16 {
    p.bit()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use aether_system::display::{DisplayInfo, DisplayMode, Orientation};
    use aether_types::{
        AudioDeviceItem, AudioFlow, AudioSessionItem, AudioSnapshot, BrightnessBackend, BtDevice, BtKind,
        DisplayBrightness, Guid128, PowerMode, PowerPlan, VpnEntry, VpnKind, VpnSnapshot, WifiListState,
        WifiNetwork, WifiSecurity, WinKeysPolicy,
    };

    /// Representative probe results for every page (two displays, saved and open networks, ...).
    pub(crate) fn sample() -> SysState {
        let mode = |w, h, hz| DisplayMode { width: w, height: h, refresh_hz: hz };
        let modes = vec![mode(2560, 1440, 144), mode(2560, 1440, 60), mode(1920, 1080, 144), mode(1920, 1080, 60)];
        let displays = vec![
            DisplayInfo {
                device: r"\\.\DISPLAY1".into(),
                name: "Studio Display".into(),
                primary: false,
                current: mode(2560, 1440, 144),
                orientation: Orientation::Landscape,
                position: (0, 0),
                modes: modes.clone(),
            },
            DisplayInfo {
                device: r"\\.\DISPLAY2".into(),
                name: "Laptop panel".into(),
                primary: true,
                current: mode(1920, 1080, 60),
                orientation: Orientation::Landscape,
                position: (2560, 0),
                modes,
            },
        ];
        let brightness = vec![DisplayBrightness {
            monitor_key: "panel".into(),
            name: "Laptop panel".into(),
            pct: 70,
            backend: BrightnessBackend::Wmi,
        }];
        let dev = |id: &str, flow, default| AudioDeviceItem {
            id: id.into(),
            name: format!("{id} device"),
            flow,
            is_default: default,
            volume_pct: 50,
            muted: false,
            peak: 0.0,
        };
        let sound = AudioMixerSnapshot {
            default_output: AudioSnapshot { volume_pct: 40, muted: false, device_name: "Speakers".into() },
            default_input: AudioSnapshot { volume_pct: 80, muted: false, device_name: "Mic".into() },
            outputs: vec![dev("spk", AudioFlow::Render, true), dev("hp", AudioFlow::Render, false)],
            inputs: vec![dev("mic", AudioFlow::Capture, true)],
            sessions: vec![AudioSessionItem {
                id: "s1".into(),
                pid: 42,
                process_name: "player.exe".into(),
                display_name: "Player".into(),
                volume_pct: 60,
                muted: false,
                peak: 0.0,
            }],
        };
        let net = |ssid: &str, signal, security, known, connected| WifiNetwork {
            ssid: ssid.into(),
            signal,
            security,
            known,
            connected,
        };
        let network = network::Data {
            wifi_state: WifiListState::Ok,
            networks: vec![
                net("Home", 90, WifiSecurity::Wpa2Psk, true, true),
                net("Cafe", 50, WifiSecurity::Open, false, false),
                net("Neighbour", 30, WifiSecurity::Wpa3Sae, false, false),
            ],
            ethernet: None,
            vpn: VpnSnapshot {
                any_connected: false,
                active_name: None,
                entries: vec![VpnEntry {
                    id: "w".into(),
                    name: "Work".into(),
                    kind: VpnKind::default(),
                    connected: false,
                    status_text: String::new(),
                    adapter_name: None,
                }],
            },
            bt: vec![BtDevice {
                id: "bt1".into(),
                name: "Headphones".into(),
                kind: BtKind::Audio,
                connected: false,
                battery: Some(80),
                can_connect: true,
            }],
        };
        let wallpaper = personalization::Data::Ok(aether_system::wallpaper::WallpaperState {
            monitors: vec![aether_system::wallpaper::MonitorWallpaper {
                monitor_id: "m1".into(),
                path: Some(r"C:\Pictures\lake.jpg".into()),
            }],
            ..Default::default()
        });
        let app = |name: &str, key: &str| aether_files::scanner::InstalledApp {
            key: key.into(),
            name: name.into(),
            publisher: "Vendor".into(),
            uninstall_string: format!(r#""C:\Program Files\{name}\uninstall.exe" /S"#),
            size_bytes: Some(1 << 30),
            ..Default::default()
        };
        let startup = |name: &str, source, enabled| aether_system::startup::StartupEntry {
            name: name.into(),
            source,
            target: None,
            enabled,
        };
        let apps = apps::Data {
            apps: vec![app("Editor", "{E1}"), app("Game launcher", "{G1}")],
            startup: vec![
                startup("Chat", aether_system::startup::StartupSource::HkcuRun, true),
                startup("Driver tray", aether_system::startup::StartupSource::HklmRun, true),
            ],
        };
        let plan = |n: u128, name: &str, active| PowerPlan { guid: Guid128(n), name: name.into(), active };
        let power = power::Data {
            plans: vec![plan(1, "Balanced", true), plan(2, "Power saver", false)],
            mode: Some(PowerMode::Balanced),
            timeouts: [Some(600), Some(300), Some(1800), None],
            battery: true,
            drives: vec![aether_system::storage::DriveInfo {
                root: r"C:\".into(),
                label: "Windows".into(),
                total_bytes: 512 << 30,
                free_bytes: 32 << 30,
            }],
            cleanup: Some(aether_system::storage::CleanupPlan {
                temp_bytes: 123_456_789,
                temp_files: 42,
                recycle_bytes: 1_000_000,
            }),
        };
        let about = about::Data {
            os: aether_system::display::OsVersion {
                product_name: "Windows 11 Pro".into(),
                display_version: "25H2".into(),
                build: 26300,
                ubr: 1,
            },
            hw: aether_system::display::HardwareSummary {
                cpu: "Test CPU".into(),
                logical_cores: 16,
                ram_bytes: 32 << 30,
                device_name: "DESK".into(),
            },
            policy: WinKeysPolicy { hkcu_no_win_keys: true, ..Default::default() },
            photos: aether_system::assoc::AssocStatus::default(),
            video: aether_system::assoc::AssocStatus::default(),
        };
        SysState {
            display: Some(Box::new(display::Data { displays, brightness })),
            sound: Some(Box::new(sound)),
            network: Some(Box::new(network)),
            wallpaper: Some(Box::new(wallpaper)),
            apps: Some(Box::new(apps)),
            power: Some(Box::new(power)),
            about: Some(Box::new(about)),
            ..SysState::default()
        }
    }

    #[test]
    fn pages_map_to_their_sections_both_ways() {
        for p in Page::ALL {
            assert_eq!(Page::of(p.section()), Some(p));
            assert!(super::super::schema::section_index(p.section()).is_some(), "{p:?}");
        }
        assert_eq!(Page::of("quick"), None);
        let bits: u16 = Page::ALL.iter().map(|p| page_bit(*p)).fold(0, |a, b| {
            assert_eq!(a & b, 0);
            a | b
        });
        assert_eq!(bits.count_ones(), 7);
    }

    #[test]
    fn number_formats_are_exact_and_short() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(bytes(12), "12 bytes");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(512 << 30), "512 GB");
    }

    #[test]
    fn deep_links_are_documented_ms_settings_pages() {
        for l in [Link::Scale, Link::DefaultApps, Link::Bluetooth, Link::WifiSettings] {
            assert!(l.uri().starts_with("ms-settings:"), "{l:?}");
        }
        assert_eq!(Link::DefaultApps.uri(), "ms-settings:defaultapps?registeredAppUser=AetherShell");
    }

    #[test]
    fn destructive_picks_only_ask_and_confirm_runs_once() {
        let mut st = SettingsState { sys: sample(), ..SettingsState::default() };
        assert!(matches!(plan(&mut st, SysAct::Pick(Pick::WifiForget(0))), Step::Redraw));
        assert_eq!(st.sys.confirm, Some(Confirm::Forget("Home".into())));
        assert!(matches!(plan(&mut st, SysAct::ConfirmYes), Step::Job(Job::WifiForget(_))));
        assert!(st.sys.confirm.is_none());
        assert!(matches!(plan(&mut st, SysAct::ConfirmYes), Step::Redraw), "nothing left to confirm");
        assert!(matches!(plan(&mut st, SysAct::Pick(Pick::Clean)), Step::Redraw));
        assert!(matches!(plan(&mut st, SysAct::ConfirmNo), Step::Redraw) && st.sys.confirm.is_none());
        assert!(matches!(plan(&mut st, SysAct::Pick(Pick::Uninstall(1))), Step::Redraw));
        assert_eq!(st.sys.confirm, Some(Confirm::Uninstall("{G1}".into())));
        assert!(matches!(plan(&mut st, SysAct::ConfirmYes), Step::Job(Job::Uninstall(_))));
    }

    #[test]
    fn secured_wifi_asks_for_a_key_and_wipes_it_after_submit() {
        let mut st = SettingsState { sys: sample(), ..SettingsState::default() };
        assert!(matches!(plan(&mut st, SysAct::Pick(Pick::WifiConnect(2))), Step::Focus(Field::WifiKey)));
        assert_eq!(st.sys.key_for.as_deref(), Some("Neighbour"));
        assert!(matches!(plan(&mut st, SysAct::WifiSubmit), Step::Status(..)), "empty key");
        st.edit.set("hunter22");
        assert!(matches!(plan(&mut st, SysAct::WifiSubmit), Step::Job(Job::WifiConnect(_, Some(_)))));
        assert_eq!(st.edit.text(), "", "the key never stays in the editor");
        assert!(st.sys.key_for.is_none());
        // Open networks connect at once.
        assert!(matches!(plan(&mut st, SysAct::Pick(Pick::WifiConnect(1))), Step::Job(Job::WifiConnect(_, None))));
    }

    #[test]
    fn sliders_only_write_real_changes() {
        let sys = sample();
        assert!(slider_job(&sys, SysSlider::Master, 40.2).is_none());
        assert!(matches!(slider_job(&sys, SysSlider::Master, 55.0), Some(Job::Volume(jobs::VolumeTarget::Master, 55))));
        assert!(matches!(slider_job(&sys, SysSlider::Brightness(0), 20.0), Some(Job::Brightness(_, 20))));
        assert!(slider_job(&sys, SysSlider::Brightness(9), 20.0).is_none());
        let mut d = SysDrag { slider: SysSlider::Mic, track: Rect::new(0.0, 0.0, 100.0, 4.0), value: 0.0 };
        assert!(d.follow(500.0) && d.value == 100.0 && !d.follow(900.0));
    }

    #[test]
    fn leaving_a_page_drops_half_done_interactions_but_not_the_display_guard() {
        let mut sys = sample();
        sys.key_for = Some("Home".into());
        sys.confirm = Some(Confirm::Clean);
        sys.guard.arm(Box::default(), Instant::now());
        sys.leave();
        assert!(sys.key_for.is_none() && sys.confirm.is_none());
        assert!(sys.guard.is_active());
    }
}
