//! Control Center popover: connectivity tiles, quiet modes, Screen Lens, sound, display, Now
//! Playing, a system summary and power, opened from the bar's `StatusCluster`.
//!
//! A level-2 [`aether_ui::PopoverHost`] (344 DIP wide) built from borderless level-1 groups
//! (`pill_bg`, r12) and `aether-ui` widgets. Tiles, rows and groups the machine cannot use are
//! hidden, never disabled. Commands run off the UI thread through
//! [`crate::worker::Shared::control_command`].
//!
//! v5.1 drill-down pages ([`CcPage`]): Wi-Fi, Bluetooth, Sound, Display (+ Ethernet) and Power,
//! inside the same 344 DIP card. A tile's icon toggles; its label / chevron opens the page. Pages
//! swap with a [`ContentSwap`] cross-fade; the card height snaps at the swap midpoint (never
//! morphs). `‹` and Esc go back to the main page. Motion: [`PressFeedback`] on tiles (fills and
//! icons only, never text), [`ToggleThumb`] tile blends, [`ValueSpring`] slider fills, an open
//! [`Stagger`] on groups; content frames are requested only while something moves.
//!
//! [`pop`] holds the shared popover plumbing (message-only owner window, input in card DIPs,
//! right clicks, bar-pill anchors) also used by Today, Recent, Background apps and the
//! island's action popover.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};

use aether_types::{
    AudioFlow, AudioMixerSnapshot, BtKind, CcPage, ControlCenterSnapshot, ControlCommand, DesignTokens, Guid128, HubTab,
    MediaCmd, PlaybackStatus, PowerAction, PowerCaps, PowerMode, RadioKind, RadioState, SecretString, SystemSnapshot,
    WifiListState, WifiNetwork, WifiSecurity, WindowsQuiet,
};
use aether_ui::motion::{ContentSwap, PressFeedback, Stagger, ToggleThumb};
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::widgets::{
    Button, ButtonStyle, ControlTile, ListRow, ListRowStyle, SectionHeader, Segmented, Slider, Toggle,
};

use self::pop::{Input, Pop};
use crate::worker::CcDetail;

/// Popover width in DIPs.
pub const WIDTH: f32 = 368.0;
const PAD: f32 = 16.0;
const GAP: f32 = 8.0;
const GROUP_GAP: f32 = 16.0;
const GROUP_R: f32 = 16.0;
const ROW_H: f32 = 44.0;
const ART: f32 = 64.0;
/// Inner width of the content column.
const IW: f32 = WIDTH - 2.0 * PAD;
/// Networks listed at most on the Wi-Fi page.
const MAX_NETWORKS: usize = 8;
/// Longest Wi-Fi key accepted (WPA2/WPA3 passphrases are 8..=63 characters).
const MAX_KEY_UNITS: usize = 63;

const GLYPH_WIFI: &str = "\u{E701}";
const GLYPH_WIFI_1: &str = "\u{E872}";
const GLYPH_WIFI_2: &str = "\u{E873}";
const GLYPH_WIFI_3: &str = "\u{E874}";
const GLYPH_LOCK: &str = "\u{E72E}";
const GLYPH_ETHERNET: &str = "\u{E839}";
const GLYPH_BLUETOOTH: &str = "\u{E702}";
const GLYPH_HEADPHONE: &str = "\u{E7F6}";
const GLYPH_KEYBOARD: &str = "\u{E765}";
const GLYPH_VPN: &str = "\u{E705}";
const GLYPH_LOCALSEND: &str = "\u{E8B7}";
const GLYPH_QUIET: &str = "\u{E708}";
const GLYPH_LENS: &str = "\u{E721}";
const GLYPH_SPEAKER: &str = "\u{E767}";
const GLYPH_MUTED: &str = "\u{E74F}";
const GLYPH_MIC: &str = "\u{E720}";
const GLYPH_MIC_OFF: &str = "\u{EC54}";
const GLYPH_BRIGHTNESS: &str = "\u{E706}";
const GLYPH_PREV: &str = "\u{E892}";
const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_NEXT: &str = "\u{E893}";
const GLYPH_SETTINGS: &str = "\u{E713}";
const GLYPH_POWER: &str = "\u{E7E8}";
const GLYPH_MUSIC: &str = "\u{E8D6}";
const GLYPH_BATTERY: &str = "\u{E83F}";
const GLYPH_BACK: &str = "\u{E76B}";
const GLYPH_REFRESH: &str = "\u{E72C}";

/// Everything a click in the Control Center can do.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CcAction {
    Radio(RadioKind, bool),
    Vpn(String),
    LocalSend,
    Quiet(bool),
    Lens,
    /// A fixed `ms-settings:` deep link (tertiary rows only).
    Open(&'static str),
    /// Drill into a page (`Main` = back).
    Page(CcPage),
    Output(String),
    /// Default capture device.
    Input(String),
    /// Master volume slider; the pointer x picks the value.
    Volume,
    DeviceVolume(String, bool),
    Mute,
    DeviceMute(String, bool),
    SessionVolume(String),
    SessionMute(String),
    AllBrightness,
    Brightness(Box<str>),
    Media(MediaCmd),
    Metrics,
    Settings,
    Power(PowerAction),
    Confirm(PowerAction),
    CancelConfirm,
    PowerPlan(Guid128),
    PowerMode(PowerMode),
    WifiScan,
    /// Row click: connect a known / open network, or expand the row.
    WifiSelect(Box<str>),
    /// Connect with the typed key (if any).
    WifiConnect(Box<str>),
    WifiDisconnect,
    /// Ask before forgetting.
    WifiForgetAsk(Box<str>),
    WifiForget(Box<str>),
    WifiCancel,
    FocusPassword,
    BtConnect(Box<str>),
    BtDisconnect(Box<str>),
}

impl CcAction {
    /// Sliders act on press and follow the pointer while it is held.
    pub fn is_slider(&self) -> bool {
        matches!(self, Self::Volume | Self::DeviceVolume(..) | Self::SessionVolume(_) | Self::AllBrightness | Self::Brightness(_))
    }

    /// Stable key for per-action motion (press, thumbs).
    pub fn key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{self:?}").hash(&mut h);
        h.finish()
    }
}

/// Window-owned disclosure, page and drag state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CcUi {
    pub page: CcPage,
    pub confirm: Option<PowerAction>,
    /// Slider being dragged and its live value (`0..=100`).
    pub drag: Option<(CcAction, f32)>,
    /// Expanded Wi-Fi row.
    pub wifi_sel: Option<Box<str>>,
    /// Forget confirmation for this SSID.
    pub forget: Option<Box<str>>,
    /// Number of key units typed (the key itself never enters the view).
    pub key_len: usize,
    pub key_focused: bool,
    /// Vertical scroll offset in card DIPs when content exceeds the monitor work area.
    pub scroll: f32,
}

/// Per-surface motion: everything here is OR-ed into [`CcFx::is_moving`] (no settle leaks).
#[derive(Debug, Clone, Default)]
pub struct CcFx {
    pub press: PressFeedback<u64>,
    /// On/off blend of tiles, keyed by [`tile_key`].
    pub thumbs: Vec<(u64, ToggleThumb)>,
    /// Drawn slider values.
    pub(crate) values: pop::SpringMap<CcAction>,
    pub stagger: Stagger,
    pub swap: ContentSwap,
}

impl CcFx {
    fn value(&self, a: &CcAction) -> Option<f32> {
        self.values.value(a)
    }

    fn thumb(&self, k: u64) -> Option<f32> {
        self.thumbs.iter().find(|(key, _)| *key == k).map(|(_, t)| t.t().clamp(0.0, 1.0))
    }

    /// Retargets tile blends to `on` states (new tiles start at rest).
    pub fn sync_thumbs(&mut self, tiles: &[(u64, bool)]) {
        for &(k, on) in tiles {
            match self.thumbs.iter_mut().find(|(key, _)| *key == k) {
                Some((_, t)) => t.set(on),
                None => self.thumbs.push((k, ToggleThumb::new(on))),
            }
        }
        self.thumbs.retain(|(k, _)| tiles.iter().any(|(t, _)| t == k));
    }

    /// Glides drawn slider values to the system values (new sliders start at rest).
    pub fn sync_values(&mut self, rests: &[(CcAction, f32)]) {
        self.values.sync(rests);
    }

    pub fn track(&mut self, a: &CcAction, v: f32) {
        self.values.track(a, v);
    }

    pub fn end_track(&mut self) {
        self.values.end_track();
    }

    pub fn set_animate(&mut self, on: bool) {
        self.press.set_animate(on);
        self.thumbs.iter_mut().for_each(|(_, t)| t.set_animate(on));
        self.values.set_animate(on);
        self.stagger.set_animate(on);
        self.swap.set_animate(on);
    }

    /// Advances every spring; returns whether anything still moves.
    pub fn step(&mut self, dt: f32) -> bool {
        let mut m = self.press.step(dt);
        for (_, t) in &mut self.thumbs {
            m |= t.step(dt);
        }
        m |= self.values.step(dt);
        m |= self.stagger.step(dt);
        m |= self.swap.step(dt);
        m
    }

    pub fn is_moving(&self) -> bool {
        self.press.is_moving()
            || self.thumbs.iter().any(|(_, t)| {
                let mut probe = *t;
                probe.step(0.0)
            })
            || self.values.is_moving()
            || self.stagger.is_moving()
            || self.swap.is_moving()
    }
}

/// Inputs of one Control Center frame.
pub struct CcView<'a> {
    pub cc: &'a ControlCenterSnapshot,
    pub mixer: &'a AudioMixerSnapshot,
    pub snap: &'a SystemSnapshot,
    pub detail: &'a CcDetail,
    pub ui: &'a CcUi,
    pub fx: &'a CcFx,
    pub power: PowerCaps,
}

/// One connectivity / mode tile.
#[derive(Debug, Clone, PartialEq)]
pub struct TileSpec {
    pub icon: &'static str,
    pub label: &'static str,
    pub detail: Option<String>,
    pub on: bool,
    /// What the icon does (toggle).
    pub action: CcAction,
    /// What the label / chevron opens; `None` = the whole tile runs `action`.
    pub page: Option<CcPage>,
}

/// Motion key of a tile (stable across on/off).
pub fn tile_key(t: &TileSpec) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.label.hash(&mut h);
    h.finish()
}

/// Tiles in display order; radios the machine lacks, VPNs that do not exist and LocalSend when it
/// is not installed are left out.
pub fn tiles(cc: &ControlCenterSnapshot) -> Vec<TileSpec> {
    let mut out = Vec::new();
    if let Some(w) = cc.wifi.as_ref().filter(|w| w.state != RadioState::Unavailable) {
        let on = w.state == RadioState::On;
        let detail = if on { w.detail.as_deref().map(str::to_owned).or_else(|| Some("Not connected".into())) } else { None };
        let action = if w.can_toggle { CcAction::Radio(RadioKind::WiFi, !on) } else { CcAction::Page(CcPage::WiFi) };
        out.push(TileSpec { icon: GLYPH_WIFI, label: "Wi-Fi", detail, on, action, page: Some(CcPage::WiFi) });
    }
    if let Some(b) = cc.bluetooth.as_ref().filter(|b| b.state != RadioState::Unavailable) {
        let on = b.state == RadioState::On;
        let detail = if on { b.detail.as_deref().map(str::to_owned) } else { None };
        let action = if b.can_toggle { CcAction::Radio(RadioKind::Bluetooth, !on) } else { CcAction::Page(CcPage::Bluetooth) };
        out.push(TileSpec { icon: GLYPH_BLUETOOTH, label: "Bluetooth", detail, on, action, page: Some(CcPage::Bluetooth) });
    }
    if let Some(v) = cc.vpns.iter().find(|v| v.connected).or_else(|| cc.vpns.first()) {
        out.push(TileSpec {
            icon: GLYPH_VPN,
            label: "VPN",
            detail: Some(if v.connected { v.name.clone() } else { "Off".into() }),
            on: v.connected,
            action: CcAction::Vpn(v.id.clone()),
            page: None,
        });
    }
    if cc.localsend_installed {
        out.push(TileSpec {
            icon: GLYPH_LOCALSEND,
            label: "LocalSend",
            detail: Some(if cc.localsend_receiving { "Receiving".into() } else { "Off".into() }),
            on: cc.localsend_receiving,
            action: CcAction::LocalSend,
            page: None,
        });
    }
    out.push(TileSpec {
        icon: GLYPH_QUIET,
        label: "Quiet",
        detail: None,
        on: cc.aether_quiet,
        action: CcAction::Quiet(!cc.aether_quiet),
        page: None,
    });
    out.push(TileSpec {
        icon: GLYPH_LENS,
        label: "Screen Lens",
        detail: Some("Copy text".into()),
        on: false,
        action: CcAction::Lens,
        page: None,
    });
    out
}

/// Segoe Fluent signal glyph for a quality `0..=100` (glyphs, never drawn arcs).
pub fn signal_glyph(signal: u8) -> &'static str {
    match signal {
        0..=24 => GLYPH_WIFI_1,
        25..=49 => GLYPH_WIFI_2,
        50..=74 => GLYPH_WIFI_3,
        _ => GLYPH_WIFI,
    }
}

/// Ink for a load percentage: muted until it needs attention (`>= 85%`).
fn load_ink(c: &Canvas<CcAction>, pct: f32) -> u32 {
    if pct >= 95.0 {
        c.pal.crit
    } else if pct >= 85.0 {
        c.pal.warn
    } else {
        c.pal.muted
    }
}

/// Borderless 32×32 icon button (r8); hover lifts the fill one step.
fn icon_button(c: &mut Canvas<CcAction>, rect: Rect, glyph: &str, action: CcAction) {
    Button::new("", ButtonStyle::Ghost).icon(glyph).draw(c, rect, Some(action));
}

fn group(c: &mut Canvas<CcAction>, rect: Rect) {
    let fill = c.pal.pill_bg;
    c.fill(rect, GROUP_R, fill);
}

fn header(c: &mut Canvas<CcAction>, y: f32, title: &str, action: Option<(&str, CcAction)>) -> f32 {
    let h = SectionHeader::height(&c.tokens);
    let r = Rect::new(PAD, y, IW, h);
    match action {
        Some((label, a)) => {
            SectionHeader { title, action: Some(label) }.draw(c, r, Some(a));
        }
        None => {
            SectionHeader::new(title).draw(c, r, None::<CcAction>);
        }
    }
    y + h
}

/// Slider value shown for `action`: the live drag value while it is held, else the drawn spring.
fn slider_value(v: &CcView<'_>, action: &CcAction, rest: f32) -> f32 {
    match &v.ui.drag {
        Some((a, x)) if a == action => v.fx.value(action).unwrap_or(*x),
        _ => v.fx.value(action).unwrap_or(rest),
    }
}

/// The system values sliders glide to (keyed like their actions).
pub fn slider_rests(cc: &ControlCenterSnapshot, mixer: &AudioMixerSnapshot, snap: &SystemSnapshot) -> Vec<(CcAction, f32)> {
    let mut out = vec![(CcAction::Volume, f32::from(snap.audio.volume_pct))];
    for d in mixer.outputs.iter().chain(&mixer.inputs) {
        out.push((CcAction::DeviceVolume(d.id.clone(), d.flow == AudioFlow::Capture), f32::from(d.volume_pct)));
    }
    out.extend(mixer.sessions.iter().map(|s| (CcAction::SessionVolume(s.id.clone()), f32::from(s.volume_pct))));
    if cc.displays.len() > 1 {
        out.push((CcAction::AllBrightness, mean_brightness(cc)));
    }
    out.extend(cc.displays.iter().map(|d| (CcAction::Brightness(d.monitor_key.clone()), f32::from(d.pct))));
    out
}

/// Builds the Control Center content in card-local DIPs; returns the canvas and its total height.
pub fn build(v: &CcView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<CcAction>, f32) {
    let mut c: Canvas<CcAction> = Canvas::new(tokens.clone(), mouse);
    let y = match v.ui.page {
        CcPage::Main => main_page(&mut c, v),
        CcPage::WiFi => wifi_page(&mut c, v),
        CcPage::Bluetooth => bt_page(&mut c, v),
        CcPage::Sound => sound_page(&mut c, v),
        CcPage::Display => display_page(&mut c, v),
        CcPage::Power => power_page(&mut c, v),
    };
    (c, (y + v.ui.scroll + PAD).ceil())
}

/// Draws group `i` of the open stagger (alpha + 4 DIP rise; hit regions stay at rest).
fn staggered<R>(c: &mut Canvas<CcAction>, v: &CcView<'_>, i: usize, f: impl FnOnce(&mut Canvas<CcAction>) -> R) -> R {
    if !v.fx.stagger.is_moving() {
        return f(c);
    }
    let (a, rise) = (v.fx.stagger.alpha(i), v.fx.stagger.rise(i));
    let area = Rect::new(0.0, 0.0, WIDTH, 1.0);
    c.with_opacity(a, |c| c.with_transform(area, 1.0, (0.0, rise), f))
}

fn main_page(c: &mut Canvas<CcAction>, v: &CcView<'_>) -> f32 {
    let mut y = PAD - v.ui.scroll;
    y = staggered(c, v, 0, |c| connectivity(c, v, y));
    y = staggered(c, v, 1, |c| sound(c, v, y + GROUP_GAP));
    y = staggered(c, v, 2, |c| display(c, v, y + GROUP_GAP));
    let mut i = 3;
    if v.cc.now_playing.is_some() {
        y = staggered(c, v, i, |c| now_playing(c, v, y + GROUP_GAP));
        i += 1;
    }
    staggered(c, v, i, |c| footer(c, v, y + GROUP_GAP))
}

/// Draws one tile: fills and the icon scale with press, text never does.
fn tile(c: &mut Canvas<CcAction>, v: &CcView<'_>, t: &TileSpec, r: Rect) {
    let key = tile_key(t);
    let whole = t.page.map_or_else(|| t.action.clone(), CcAction::Page);
    let blend = v.fx.thumb(key).unwrap_or(if t.on { 1.0 } else { 0.0 });
    // Match both synthetic `tile_key` presses and live pointer presses on `whole` / `t.action`.
    let press = v.fx.press.scale(key).min(v.fx.press.scale(whole.key())).min(v.fx.press.scale(t.action.key()));
    let tint = v.fx.press.tint(key).max(v.fx.press.tint(whole.key())).max(v.fx.press.tint(t.action.key()));
    let hovered = c.hovered(&r);
    let glow = if hovered { 1.0 } else { 0.0 };
    // The widget draws fills + icon only (empty texts); the labels are drawn unscaled below.
    let body = ControlTile { detail: Some(""), blend: Some(blend), glow: Some((glow + tint * 0.6).min(1.0)), ..ControlTile::new(t.icon, "", t.on) };
    c.with_transform(r, press, (0.0, 0.0), |c| {
        body.draw(c, r, Some(whole));
    });
    let l = ControlTile::layout(&c.tokens, r);
    // `ControlTile::layout` already reserves right inset; only trim space for the chevron glyph itself.
    let chevron_w = if t.page.is_some() { 10.0 } else { 0.0 };
    let text = c.pal.text;
    let muted = c.pal.readable_muted(c.pal.pill_bg);
    c.text(Rect { w: (l.title.w - chevron_w).max(0.0), ..l.title }, t.label, FontRole::Body, text, Align::Left);
    let state = t.detail.as_deref().unwrap_or(if t.on { "On" } else { "Off" });
    c.text(Rect { w: (l.state.w - chevron_w).max(0.0), ..l.state }, state.to_string(), FontRole::Small, muted, Align::Left);
    if t.page.is_some() {
        c.text(Rect::new(r.right() - 18.0, r.y, 12.0, r.h), "›", FontRole::Body, muted, Align::Center);
        // The icon toggles; the rest of the tile drills down (topmost hit wins).
        let icon_hit = Rect::new(r.x, r.y, l.icon.right() + 6.0 - r.x, r.h);
        c.hit(icon_hit, t.action.clone());
    }
}

fn connectivity(c: &mut Canvas<CcAction>, v: &CcView<'_>, mut y: f32) -> f32 {
    let list = tiles(v.cc);
    let (_, th) = ControlTile::size(&c.tokens);
    // A single column keeps full names and separate switch targets at large type.
    let cols = if c.tokens.body_size > 15. { 1 } else { 2 };
    let tw = if cols == 1 { IW } else { (IW - GAP) * 0.5 };
    for (i, t) in list.iter().enumerate() {
        let width = if i + 1 == list.len() && i % cols == 0 { IW } else { tw };
        let r = Rect::new(PAD + (tw + GAP) * (i % cols) as f32, y + (th + GAP) * (i / cols) as f32, width, th);
        tile(c, v, t, r);
    }
    y += (th + GAP) * list.len().div_ceil(cols) as f32 - GAP;
    if v.cc.windows_quiet == WindowsQuiet::QuietTime {
        // Read-only: Windows owns its own Do not disturb; this only links to it (tertiary).
        y += GAP;
        let row = ListRow { label: "Windows: Do not disturb on", ..Default::default() };
        let r = Rect::new(PAD, y, IW, row.height(&c.tokens));
        group(c, r);
        row.draw(c, r, ListRowStyle { value: Some("›"), ..Default::default() }, Some(CcAction::Open("ms-settings:notifications")));
        y = r.bottom();
    }
    y
}

fn sound(c: &mut Canvas<CcAction>, v: &CcView<'_>, y: f32) -> f32 {
    let y = header(c, y, "Sound", None);
    let audio = &v.snap.audio;
    let g = Rect::new(PAD, y, IW, ROW_H * 2.0);
    group(c, g);
    let device = crate::sound_flyout::active_output_name(v.mixer, v.snap);
    // Keep driver suffixes on the full output picker.
    let short = device.split_once(" (").filter(|(name, _)| !name.is_empty()).map_or(device, |(name, _)| name);
    let row = ListRow { label: short, icon: Some(GLYPH_SPEAKER), ..Default::default() };
    let style = ListRowStyle { value: Some("›"), separator: true, ..Default::default() };
    row.draw(c, Rect::new(PAD, y, IW, ROW_H), style, Some(CcAction::Page(CcPage::Sound)));
    let ry = y + ROW_H;
    slider_row(c, v, ry, if audio.muted { GLYPH_MUTED } else { GLYPH_SPEAKER }, CcAction::Mute, CcAction::Volume, f32::from(audio.volume_pct));
    g.bottom()
}

/// Mute icon button + slider in one 44 DIP row.
fn slider_row(c: &mut Canvas<CcAction>, v: &CcView<'_>, ry: f32, glyph: &str, icon: CcAction, slider: CcAction, rest: f32) {
    let ib = Rect::new(PAD + 6.0, ry + 6.0, 32.0, 32.0);
    let key = icon.key();
    let scale = v.fx.press.scale(key);
    c.with_transform(ib, scale, (0.0, 0.0), |c| icon_button(c, ib, glyph, icon));
    let value = slider_value(v, &slider, rest);
    let sr = Rect::new(ib.right() + GAP, ry + 8.0, PAD + IW - 12.0 - ib.right() - GAP, 28.0);
    Slider::new(value, 0.0, 100.0, 1.0, "%").draw(c, sr, Some(slider));
}

fn mean_brightness(cc: &ControlCenterSnapshot) -> f32 {
    cc.displays.iter().map(|d| f32::from(d.pct)).sum::<f32>() / cc.displays.len().max(1) as f32
}

fn brightness_rows(c: &mut Canvas<CcAction>, v: &CcView<'_>, mut ry: f32, sep_last: bool) -> f32 {
    let n = v.cc.displays.len();
    let multi = n > 1;
    for (i, d) in v.cc.displays.iter().enumerate() {
        let ink = c.pal.muted;
        c.text(Rect::new(PAD + 12.0, ry, 24.0, ROW_H), GLYPH_BRIGHTNESS, FontRole::Icon, ink, Align::Center);
        let mut x = PAD + 44.0;
        if multi {
            let text = c.pal.text;
            c.text(Rect::new(x, ry, 88.0, ROW_H), &*d.name, FontRole::Small, text, Align::Left);
            x += 92.0;
        }
        let action = CcAction::Brightness(d.monitor_key.clone());
        let value = slider_value(v, &action, f32::from(d.pct));
        Slider::new(value, 0.0, 100.0, 1.0, "%").draw(c, Rect::new(x, ry + 8.0, PAD + IW - 12.0 - x, 28.0), Some(action));
        if sep_last || i + 1 < n {
            let sep = aether_types::ThemePalette::with_alpha(c.pal.border, 0x80);
            c.line((PAD + 44.0, ry + ROW_H - 0.5), (PAD + IW, ry + ROW_H - 0.5), sep, 1.0);
        }
        ry += ROW_H;
    }
    ry
}

fn display(c: &mut Canvas<CcAction>, v: &CcView<'_>, y: f32) -> f32 {
    let page = CcAction::Page(CcPage::Display);
    if v.cc.displays.is_empty() {
        let r = Rect::new(PAD, y, IW, ROW_H);
        group(c, r);
        let row = ListRow { label: "Display & network", icon: Some(GLYPH_ETHERNET), ..Default::default() };
        row.draw(c, r, ListRowStyle { value: Some("›"), ..Default::default() }, Some(page));
        return r.bottom();
    }
    let link = if v.cc.displays.len() > 1 { "All displays ›" } else { "Network ›" };
    let y = header(c, y, "Brightness", Some((link, page)));
    let g = Rect::new(PAD, y, IW, ROW_H * v.cc.displays.len() as f32);
    group(c, g);
    brightness_rows(c, v, y, false);
    g.bottom()
}

fn now_playing(c: &mut Canvas<CcAction>, v: &CcView<'_>, y: f32) -> f32 {
    let Some(np) = v.cc.now_playing.as_ref() else { return y };
    let card_h = 92.0;
    let g = Rect::new(PAD, y, IW, card_h);
    group(c, g);
    let art = Rect::new(PAD + 12.0, y + (card_h - ART) * 0.5, ART, ART);
    let px = aether_audio::smtc::ART_PX;
    match np.art.as_ref().filter(|a| a.len() >= (px * px * 4) as usize) {
        Some(bgra) => {
            c.bitmap_cover(art, 8.0, BitmapData { key: np.gen ^ 0xA27, width: px, height: px, bgra: bgra.clone() });
        }
        None => {
            let (fill, ink) = (c.pal.pill_hover, c.pal.readable_muted(c.pal.pill_hover));
            c.fill(art, 8.0, fill);
            c.text(art, GLYPH_MUSIC, FontRole::Icon, ink, Align::Center);
        }
    }
    let x = art.right() + 12.0;
    let tw = (PAD + IW - 12.0 - x).max(0.0);
    let text = c.pal.text;
    let muted = c.pal.readable_muted(c.pal.pill_bg);
    let title = if np.title.is_empty() { &*np.app } else { &*np.title };
    c.text(Rect::new(x, y + 10.0, tw, 20.0), title, FontRole::BodyBold, text, Align::Left);
    let sub = if np.artist.is_empty() { &*np.app } else { &*np.artist };
    c.text(Rect::new(x, y + 30.0, tw, 18.0), sub, FontRole::Small, muted, Align::Left);
    let by = y + card_h - 36.0;
    let mut bx = x;
    let playing = np.status == PlaybackStatus::Playing;
    use aether_types::media_caps::{NEXT, PLAY_PAUSE, PREV};
    for (cap, glyph, cmd) in [
        (PREV, GLYPH_PREV, MediaCmd::Prev),
        (PLAY_PAUSE, if playing { GLYPH_PAUSE } else { GLYPH_PLAY }, MediaCmd::PlayPause),
        (NEXT, GLYPH_NEXT, MediaCmd::Next),
    ] {
        if np.can(cap) {
            let r = Rect::new(bx, by, 32.0, 28.0);
            let a = CcAction::Media(cmd);
            let s = v.fx.press.scale(a.key());
            c.with_transform(r, s, (0.0, 0.0), |c| icon_button(c, r, glyph, a));
        }
        bx += 36.0;
    }
    g.bottom()
}

fn measure_small(tokens: &DesignTokens, text: &str) -> f32 {
    if let Ok(gfx) = aether_ui::overlay::thread_gfx() {
        return gfx.measure(tokens, text, FontRole::Small).ceil() + 4.0;
    }
    (text.chars().count() as f32 * tokens.small_size * 0.68).ceil() + 6.0
}

fn footer(c: &mut Canvas<CcAction>, v: &CcView<'_>, y: f32) -> f32 {
    let s = v.snap;
    let h = 32.0;
    let power = Rect::new(PAD + IW - 32.0, y, 32.0, 32.0);
    let settings = Rect::new(power.x - 4.0 - 32.0, y, 32.0, 32.0);
    icon_button(c, power, GLYPH_POWER, CcAction::Page(CcPage::Power));
    icon_button(c, settings, GLYPH_SETTINGS, CcAction::Settings);
    let mut right_edge = settings.x - 8.0;
    if let Some(b) = v.cc.battery {
        let ink = if b.pct <= 10 && !b.plugged { c.pal.crit } else { c.pal.readable_muted(c.pal.panel_bg) };
        let label = format!("{}%", b.pct);
        let lw = measure_small(&c.tokens, &label);
        let bw = 20.0 + lw;
        let br = Rect::new(right_edge - bw, y, bw, h);
        c.text(Rect::new(br.x, y, 18.0, h), GLYPH_BATTERY, FontRole::Icon, ink, Align::Left);
        c.text(Rect::new(br.x + 20.0, y, lw, h), label, FontRole::Small, ink, Align::Left);
        right_edge = br.x - 8.0;
    }
    let parts = [("CPU", s.cpu.usage_pct), ("RAM", s.memory.usage_pct), ("GPU", s.gpu.load_pct)];
    let mut x = PAD;
    let summary_start = x;
    let muted_dot = c.pal.readable_muted(c.pal.panel_bg);
    for (i, (name, pct)) in parts.iter().enumerate() {
        let text = format!("{name} {pct:.0}%");
        let w = measure_small(&c.tokens, &text);
        let gap = if i == 0 { 0. } else { 10. };
        if x + gap + w > right_edge { break; }
        if i > 0 {
            c.text(Rect::new(x, y, gap, h), "·", FontRole::Small, muted_dot, Align::Center);
            x += gap;
        }
        let ink = load_ink(c, *pct);
        c.text(Rect::new(x, y, w, h), text, FontRole::Small, ink, Align::Left);
        x += w;
    }
    c.hit(Rect::new(summary_start, y, (x - summary_start).max(1.0), h), CcAction::Metrics);
    y + h
}

// ---- Pages -----------------------------------------------------------------------------------

/// `‹` back button, page title and an optional trailing control; returns the y below it.
fn page_header(c: &mut Canvas<CcAction>, scroll: f32, title: &str, trailing: impl FnOnce(&mut Canvas<CcAction>, Rect)) -> f32 {
    let top = PAD - scroll;
    let back = Rect::new(PAD - 4.0, top, 32.0, 32.0);
    icon_button(c, back, GLYPH_BACK, CcAction::Page(CcPage::Main));
    let text = c.pal.text;
    c.text(Rect::new(back.right() + 4.0, top, IW - 120.0, 32.0), title, FontRole::Title, text, Align::Left);
    trailing(c, Rect::new(PAD + IW - 112.0, top, 112.0, 32.0));
    top + 32.0
}

/// Radio switch right-aligned in `slot`.
fn radio_switch(c: &mut Canvas<CcAction>, v: &CcView<'_>, slot: Rect, kind: RadioKind, on: bool, can: bool) {
    if !can {
        return;
    }
    let (w, h) = Toggle::size(&c.tokens);
    let r = Rect::new(slot.right() - w, slot.y + (slot.h - h) * 0.5, w, h);
    let key = CcAction::Radio(kind, true).key();
    let t = Toggle { position: v.fx.thumb(key), ..Toggle::new(on) };
    t.draw(c, r, Some(CcAction::Radio(kind, !on)));
}

fn muted_row(c: &mut Canvas<CcAction>, y: f32, text: &str) -> f32 {
    let r = Rect::new(PAD, y, IW, ROW_H);
    group(c, r);
    let muted = c.pal.muted;
    c.text(Rect::new(PAD + 12.0, y, IW - 24.0, ROW_H), text.to_string(), FontRole::Body, muted, Align::Left);
    r.bottom()
}

/// Tertiary `ms-settings:` link row.
fn link_row(c: &mut Canvas<CcAction>, y: f32, label: &str, uri: &'static str) -> f32 {
    let r = Rect::new(PAD, y, IW, ROW_H);
    ListRow { label, ..Default::default() }.draw(c, r, ListRowStyle { value: Some("›"), ..Default::default() }, Some(CcAction::Open(uri)));
    r.bottom()
}

fn wifi_page(c: &mut Canvas<CcAction>, v: &CcView<'_>) -> f32 {
    let radio = v.cc.wifi.as_ref();
    let on = radio.is_some_and(|w| w.state == RadioState::On);
    let can = radio.is_some_and(|w| w.can_toggle);
    let d = v.detail;
    let mut y = page_header(c, v.ui.scroll, "Wi-Fi", |c, slot| {
        radio_switch(c, v, slot, RadioKind::WiFi, on, can);
        if on {
            let scan = Rect::new(slot.right() - Toggle::size(&c.tokens).0 - 8.0 - 32.0, slot.y, 32.0, 32.0);
            let glyph = GLYPH_REFRESH;
            icon_button(c, scan, glyph, CcAction::WifiScan);
        }
    });
    y += GROUP_GAP;
    match d.wifi_state {
        WifiListState::RadioOff => return muted_row(c, y, "Wi-Fi is off"),
        WifiListState::Unavailable if d.wifi_loaded => return muted_row(c, y, "Wi-Fi isn't available"),
        WifiListState::LocationDenied => {
            // 24H2 location gate: known profiles still connect; listing needs location access.
            let r = Rect::new(PAD, y, IW, 54.0);
            group(c, r);
            let row = ListRow { label: "Allow location to list networks", detail: "Windows asks for location access", icon: Some(GLYPH_LOCK) };
            row.draw(c, r, ListRowStyle { value: Some("›"), ..Default::default() }, Some(CcAction::Open("ms-settings:privacy-location")));
            y = r.bottom() + GROUP_GAP;
        }
        _ => {}
    }
    let nets: Vec<&WifiNetwork> = d.networks.iter().take(MAX_NETWORKS).collect();
    if nets.is_empty() {
        let text = if d.wifi_scanning || !d.wifi_loaded { "Searching…" } else { "No networks found" };
        return muted_row(c, y, text);
    }
    let net_detail = |n: &WifiNetwork| -> &'static str {
        if d.wifi_connecting.as_deref() == Some(&*n.ssid) {
            "Connecting…"
        } else if n.connected {
            "Connected"
        } else if n.known {
            "Saved"
        } else {
            ""
        }
    };
    let net_row_h = |n: &WifiNetwork| if net_detail(n).is_empty() { ROW_H } else { 54.0 };
    let rows: f32 = nets
        .iter()
        .map(|n| {
            let rh = net_row_h(n);
            if v.ui.wifi_sel.as_deref() == Some(&*n.ssid) { rh + expand_h(n, v.ui) } else { rh }
        })
        .sum();
    let g = Rect::new(PAD, y, IW, rows);
    group(c, g);
    for (i, n) in nets.iter().enumerate() {
        let selected = v.ui.wifi_sel.as_deref() == Some(&*n.ssid);
        let detail = net_detail(n);
        let rh = net_row_h(n);
        let row = ListRow { label: &n.ssid, detail, icon: Some(signal_glyph(n.signal)) };
        let r = Rect::new(PAD, y, IW, rh);
        let last = i + 1 == nets.len() && !selected;
        let secured = n.security != WifiSecurity::Open;
        let style = ListRowStyle { value: secured.then_some(GLYPH_LOCK), separator: !last && !selected, selected: n.connected, ..Default::default() };
        // The value glyph needs the icon font: draw it ourselves instead of as body text.
        let style = ListRowStyle { value: None, trailing_w: if secured { 20.0 } else { 0.0 }, ..style };
        let out = row.draw(c, r, style, Some(CcAction::WifiSelect(n.ssid.clone())));
        if secured {
            let muted = c.pal.muted;
            c.text(out.trailing, GLYPH_LOCK, FontRole::Icon, muted, Align::Center);
        }
        y += rh;
        if selected {
            y = wifi_expanded(c, v, n, y, i + 1 == nets.len());
        }
    }
    g.bottom()
}

/// Height of an expanded network row's inline controls.
fn expand_h(n: &WifiNetwork, ui: &CcUi) -> f32 {
    if ui.forget.as_deref() == Some(&*n.ssid) {
        return 48.0;
    }
    match (n.connected, n.known, n.security) {
        (false, false, WifiSecurity::Enterprise) => ROW_H,
        (false, false, s) if s.needs_key() => 48.0 + 44.0,
        _ => 48.0,
    }
}

fn wifi_expanded(c: &mut Canvas<CcAction>, v: &CcView<'_>, n: &WifiNetwork, y: f32, last: bool) -> f32 {
    let ssid = n.ssid.clone();
    let mut y = y;
    if v.ui.forget.as_deref() == Some(&*n.ssid) {
        let text = c.pal.text;
        c.text(Rect::new(PAD + 12.0, y, IW - 190.0, 48.0), "Forget this network?", FontRole::Body, text, Align::Left);
        let go = Rect::new(PAD + IW - 8.0 - 84.0, y + 8.0, 84.0, 32.0);
        let cancel = Rect::new(go.x - 8.0 - 80.0, y + 8.0, 80.0, 32.0);
        Button::new("Cancel", ButtonStyle::Secondary).draw(c, cancel, Some(CcAction::WifiCancel));
        Button::new("Forget", ButtonStyle::Danger).draw(c, go, Some(CcAction::WifiForget(ssid)));
        return sep_after(c, y + 48.0, last);
    }
    if !n.connected && !n.known && n.security == WifiSecurity::Enterprise {
        // 802.1X is set up in Windows (tertiary exit).
        link_row(c, y, "Set up in Windows", "ms-settings:network-wifi");
        return sep_after(c, y + ROW_H, last);
    }
    if !n.connected && !n.known && n.security.needs_key() {
        let field = Rect::new(PAD + 12.0, y + 6.0, IW - 24.0, 32.0);
        let p = c.pal;
        let fill = if v.ui.key_focused { p.pill_hover } else { aether_types::ThemePalette::with_alpha(p.pill_hover, 0x80) };
        c.fill(field, 8.0, fill);
        let (label, ink) = match (v.ui.key_len, v.ui.key_focused) {
            (0, false) => ("Password".to_string(), p.muted),
            (n, focused) => {
                let dots = "•".repeat(n.min(32));
                (if focused { format!("{dots}\u{258F}") } else { dots }, p.text)
            }
        };
        c.text(field.inset(10.0, 0.0), label, FontRole::Body, ink, Align::Left);
        c.hit(field, CcAction::FocusPassword);
        y += 44.0;
    }
    let right = PAD + IW - 8.0;
    let primary = Rect::new(right - 104.0, y + 8.0, 104.0, 32.0);
    if n.connected {
        Button::new("Disconnect", ButtonStyle::Secondary).draw(c, primary, Some(CcAction::WifiDisconnect));
    } else {
        let ready = !n.security.needs_key() || n.known || v.ui.key_len >= 8;
        Button::new("Connect", ButtonStyle::Primary).draw(c, primary, ready.then(|| CcAction::WifiConnect(ssid.clone())));
    }
    if n.known || n.connected {
        let forget = Rect::new(primary.x - 8.0 - 92.0, y + 8.0, 92.0, 32.0);
        Button::new("Forget…", ButtonStyle::Ghost).draw(c, forget, Some(CcAction::WifiForgetAsk(ssid)));
    }
    sep_after(c, y + 48.0, last)
}

fn sep_after(c: &mut Canvas<CcAction>, y: f32, last: bool) -> f32 {
    if !last {
        let sep = aether_types::ThemePalette::with_alpha(c.pal.border, 0x80);
        c.line((PAD + 12.0, y - 0.5), (PAD + IW, y - 0.5), sep, 1.0);
    }
    y
}

fn bt_page(c: &mut Canvas<CcAction>, v: &CcView<'_>) -> f32 {
    let radio = v.cc.bluetooth.as_ref();
    let on = radio.is_some_and(|b| b.state == RadioState::On);
    let can = radio.is_some_and(|b| b.can_toggle);
    let d = v.detail;
    let mut y = page_header(c, v.ui.scroll, "Bluetooth", |c, slot| radio_switch(c, v, slot, RadioKind::Bluetooth, on, can));
    y += GROUP_GAP;
    if radio.is_some() && !on {
        y = muted_row(c, y, "Bluetooth is off");
    } else if !d.bt_loaded {
        y = muted_row(c, y, "Loading devices…");
    } else if d.bt.is_empty() {
        y = muted_row(c, y, "No paired devices");
    } else {
        let g = Rect::new(PAD, y, IW, 54.0 * d.bt.len() as f32);
        group(c, g);
        for (i, dev) in d.bt.iter().enumerate() {
            let icon = match dev.kind {
                BtKind::Audio => GLYPH_HEADPHONE,
                BtKind::Input => GLYPH_KEYBOARD,
                BtKind::Other => GLYPH_BLUETOOTH,
            };
            let busy = d.bt_busy.as_deref() == Some(&*dev.id);
            let state = match (busy, dev.connected, dev.battery) {
                (true, _, _) => "Working…".to_string(),
                (false, true, Some(b)) => format!("Connected · {b}%"),
                (false, true, None) => "Connected".to_string(),
                (false, false, Some(b)) => format!("Not connected · {b}%"),
                (false, false, None) => "Not connected".to_string(),
            };
            let r = Rect::new(PAD, y, IW, 54.0);
            let row = ListRow { label: &dev.name, detail: &state, icon: Some(icon) };
            let style = ListRowStyle { trailing_w: if dev.can_connect { 104.0 } else { 0.0 }, separator: i + 1 < d.bt.len(), ..Default::default() };
            let out = row.draw(c, r, style, None::<CcAction>);
            // Connect is offered only where it works (audio endpoints); otherwise hidden.
            if dev.can_connect && !busy {
                let b = Rect::new(out.trailing.x, out.trailing.y + (out.trailing.h - 32.0) * 0.5, out.trailing.w, 32.0);
                let (label, a) = if dev.connected {
                    ("Disconnect", CcAction::BtDisconnect(dev.id.clone()))
                } else {
                    ("Connect", CcAction::BtConnect(dev.id.clone()))
                };
                Button::new(label, ButtonStyle::Secondary).draw(c, b, Some(a));
            }
            y += 54.0;
        }
        y = g.bottom();
    }
    // Pairing a new device stays in Windows (tertiary).
    y += GROUP_GAP;
    let r = Rect::new(PAD, y, IW, ROW_H);
    group(c, r);
    link_row(c, y, "Add device…", "ms-settings:bluetooth")
}

fn sound_page(c: &mut Canvas<CcAction>, v: &CcView<'_>) -> f32 {
    let mut y = page_header(c, v.ui.scroll, "Sound", |_, _| {});
    // Each slider stays bound to its endpoint even when the default changes mid-drag.
    for (title, devices, input) in [("Output", &v.mixer.outputs, false), ("Input", &v.mixer.inputs, true)] {
        if devices.is_empty() { continue; }
        y = header(c, y + GROUP_GAP, title, None);
        for d in devices {
            let g = Rect::new(PAD, y, IW, ROW_H * 2.);
            group(c, g);
            let row = ListRow { label: &d.name, ..Default::default() };
            let style = ListRowStyle { value: d.is_default.then_some("Default"), ..Default::default() };
            let select = if input { CcAction::Input(d.id.clone()) } else { CcAction::Output(d.id.clone()) };
            row.draw(c, Rect::new(PAD, y, IW, ROW_H), style, Some(select));
            let glyph = match (input,d.muted) {
                (true,true) => GLYPH_MIC_OFF, (true,false) => GLYPH_MIC,
                (false,true) => GLYPH_MUTED, (false,false) => GLYPH_SPEAKER,
            };
            slider_row(c, v, y + ROW_H, glyph, CcAction::DeviceMute(d.id.clone(),input),
                CcAction::DeviceVolume(d.id.clone(),input), f32::from(d.volume_pct));
            y = g.bottom() + 4.;
        }
    }
    // Per-app mixer.
    let sessions = &v.mixer.sessions;
    if !sessions.is_empty() {
        y = header(c, y + GROUP_GAP, "Apps", None);
        let g = Rect::new(PAD, y, IW, ROW_H * sessions.len() as f32);
        group(c, g);
        let mut ry = y;
        for s in sessions {
            let name = if s.display_name.is_empty() { s.process_name.as_str() } else { s.display_name.as_str() };
            let ink = c.pal.text;
            c.text(Rect::new(PAD + 12.0, ry, 104.0, ROW_H), name, FontRole::Body, ink, Align::Left);
            let action = CcAction::SessionVolume(s.id.clone());
            let value = slider_value(v, &action, f32::from(s.volume_pct));
            let ib = Rect::new(PAD + 122.0, ry + 6.0, 32.0, 32.0);
            icon_button(c, ib, if s.muted { GLYPH_MUTED } else { GLYPH_SPEAKER }, CcAction::SessionMute(s.id.clone()));
            let sr = Rect::new(ib.right() + 4.0, ry + 8.0, PAD + IW - 12.0 - ib.right() - 4.0, 28.0);
            Slider::new(value, 0.0, 100.0, 1.0, "%").draw(c, sr, Some(action));
            ry += ROW_H;
        }
        y = g.bottom();
    }
    y
}

fn display_page(c: &mut Canvas<CcAction>, v: &CcView<'_>) -> f32 {
    let mut y = page_header(c, v.ui.scroll, "Display", |_, _| {});
    if !v.cc.displays.is_empty() {
        y = header(c, y + GROUP_GAP, "Brightness", None);
        if v.cc.displays.len() > 1 {
            let r = Rect::new(PAD,y,IW,ROW_H);
            group(c,r);
            c.text(Rect::new(PAD+12.,y,100.,ROW_H),"All displays",FontRole::Body,c.pal.text,Align::Left);
            let value = slider_value(v,&CcAction::AllBrightness,mean_brightness(v.cc));
            Slider::new(value,0.,100.,1.,"%").draw(c,Rect::new(PAD+120.,y+8.,IW-132.,28.),Some(CcAction::AllBrightness));
            y += ROW_H+4.;
        }
        let g = Rect::new(PAD, y, IW, ROW_H * v.cc.displays.len() as f32);
        group(c, g);
        brightness_rows(c, v, y, false);
        y = g.bottom();
    }
    if let Some(e) = v.detail.ethernet.as_ref() {
        y = header(c, y + GROUP_GAP, "Ethernet", None);
        let ip = e.ipv4.map(|a| a.to_string());
        let speed = e.speed_label();
        let rows: Vec<(&str, &str)> = [Some(("Adapter", &*e.adapter)), ip.as_deref().map(|i| ("IPv4", i)), speed.as_deref().map(|s| ("Speed", s))]
            .into_iter()
            .flatten()
            .collect();
        let g = Rect::new(PAD, y, IW, ROW_H * rows.len() as f32);
        group(c, g);
        for (i, (label, value)) in rows.iter().enumerate() {
            let row = ListRow { label, ..Default::default() };
            let style = ListRowStyle { value: Some(value), separator: i + 1 < rows.len(), ..Default::default() };
            row.draw(c, Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H), style, None::<CcAction>);
        }
        y = g.bottom();
    }
    // Night light and the rest stay in Windows (tertiary).
    y += GROUP_GAP;
    let r = Rect::new(PAD, y, IW, ROW_H);
    group(c, r);
    link_row(c, y, "More display settings", "ms-settings:nightlight")
}

/// Labels of the power mode segments.
const MODE_LABELS: [&str; 3] = ["Efficiency", "Balanced", "Performance"];
const MODES: [PowerMode; 3] = [PowerMode::BestEfficiency, PowerMode::Balanced, PowerMode::BestPerformance];

fn power_page(c: &mut Canvas<CcAction>, v: &CcView<'_>) -> f32 {
    let mut y = page_header(c, v.ui.scroll, "Power", |_, _| {});
    // Power mode overlay: hidden when the machine does not support it.
    if let Some(mode) = v.detail.power_mode {
        y = header(c, y + GROUP_GAP, "Power mode", None);
        let seg = Segmented { items: &MODE_LABELS, selected: MODES.iter().position(|m| *m == mode) };
        let r = Rect::new(PAD, y, IW, 36.0);
        seg.draw(c, r, |i| CcAction::PowerMode(MODES[i.min(2)]));
        y = r.bottom();
    }
    if v.detail.plans.len() > 1 {
        y = header(c, y + GROUP_GAP, "Power plan", None);
        let g = Rect::new(PAD, y, IW, ROW_H * v.detail.plans.len() as f32);
        group(c, g);
        for (i, p) in v.detail.plans.iter().enumerate() {
            let row = ListRow { label: &p.name, ..Default::default() };
            let style = ListRowStyle { selected: p.active, separator: i + 1 < v.detail.plans.len(), ..Default::default() };
            row.draw(c, Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H), style, Some(CcAction::PowerPlan(p.guid)));
        }
        y = g.bottom();
    }
    power_menu(c, v, y + GROUP_GAP)
}

fn power_menu(c: &mut Canvas<CcAction>, v: &CcView<'_>, y: f32) -> f32 {
    if let Some(action) = v.ui.confirm {
        let g = Rect::new(PAD, y, IW, ROW_H + 8.0);
        group(c, g);
        let text = c.pal.text;
        let label = format!("{} now?", aether_system::power::label(action));
        c.text(Rect::new(PAD + 12.0, y, IW - 190.0, g.h), label, FontRole::Body, text, Align::Left);
        let go = Rect::new(PAD + IW - 8.0 - 92.0, y + 10.0, 92.0, 32.0);
        let cancel = Rect::new(go.x - 8.0 - 80.0, y + 10.0, 80.0, 32.0);
        Button::new("Cancel", ButtonStyle::Secondary).draw(c, cancel, Some(CcAction::CancelConfirm));
        Button::new(aether_system::power::label(action), ButtonStyle::Danger).draw(c, go, Some(CcAction::Confirm(action)));
        return g.bottom();
    }
    let entries = crate::power_ui::entries(v.power);
    let g = Rect::new(PAD, y, IW, ROW_H * entries.len() as f32);
    group(c, g);
    let labels: Vec<String> = entries
        .iter()
        .map(|a| {
            let l = aether_system::power::label(*a);
            if a.needs_confirm() { format!("{l}…") } else { l.to_string() }
        })
        .collect();
    for (i, (a, label)) in entries.iter().zip(&labels).enumerate() {
        let row = ListRow { label, icon: Some(crate::power_ui::glyph(*a)), ..Default::default() };
        let style = ListRowStyle { separator: i + 1 < entries.len(), ..Default::default() };
        row.draw(c, Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H), style, Some(CcAction::Power(*a)));
    }
    g.bottom()
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<CcAction>>,
    ui: CcUi,
    fx: CcFx,
    /// The Wi-Fi key being typed; lives only here and in `ControlCommand::WifiConnect`.
    key: SecretString,
    /// Hit rect of the slider being dragged.
    drag_rect: Option<Rect>,
    /// Height presented (snaps to the new page's height at the swap midpoint).
    height: f32,
    /// Power actions this machine supports, read when the popover opens.
    power: PowerCaps,
    /// Pending dirty rect for the next hover-only frame (`None` = full card).
    dirty: Option<Rect>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

/// `WM_APP_CONTROL_CENTER`: `show` forces it open, otherwise it toggles.
pub fn toggle(show: bool) {
    let open = with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false);
    if open && !show {
        hide();
        return;
    }
    let anchor = pop::bar_anchor(|a| *a == crate::bar_ui::STATUS_ACTION);
    open_at(anchor, None);
}

/// v5.1: toggles the Control Center under `anchor` (its bar / monitor) on `page`. Open on another
/// page, it switches pages instead of closing.
pub fn toggle_at(anchor: &crate::anchor::BarAnchor, page: CcPage) {
    let current = with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible).then_some(s.ui.page)).flatten();
    match current {
        Some(p) if p == page => hide(),
        Some(_) => go_page(page),
        None => open_at(anchor.popover(), Some(page)),
    }
}

fn open_at(anchor: aether_ui::Anchor, page: Option<CcPage>) {
    // Suppress the panel on the display hosting the focused game.
    if crate::app::game_on_panel_monitor(anchor) {
        return;
    }
    pop::hide_all_except("control_center");
    let owner = pop::owner();
    let power = aether_system::power::caps();
    let page = page.unwrap_or_default();
    let animate = crate::app::animations();
    with_state(|s| {
        s.ui = CcUi { page, ..CcUi::default() };
        s.key = SecretString::default();
        s.power = power;
        s.fx = CcFx::default();
        s.fx.set_animate(animate);
        s.fx.stagger.start();
        s.dirty = None;
        let p = s.pop.get_or_insert_with(|| Pop::new(pop::MSG_CC));
        p.show(anchor);
        p.set_esc_back(page != CcPage::Main);
    });
    let shared = crate::app::shared();
    shared.set_cc_page(page);
    shared.set_cc_open(true, owner.map(|h| (h.0 as isize, pop::MSG_CC_DATA)));
    render();
}

/// Closes it (display change, game focus, Esc).
pub fn hide() {
    let was = with_state(|s| {
        reset_session(s);
        s.pop.as_mut().is_some_and(|p| {
            let v = p.is_visible();
            p.hide();
            v
        })
    });
    if was == Some(true) {
        crate::app::shared().set_cc_open(false, None);
    }
}

/// Drops Control Center popover state and destroys the shared popover message owner before OLE / COM teardown.
pub fn teardown() {
    with_state(|s| *s = State::default());
    pop::teardown_owner();
}

/// Drops transient state: drag, typed key (wiped), lock.
fn reset_session(s: &mut State) {
    s.ui = CcUi::default();
    s.key = SecretString::default();
    s.drag_rect = None;
    s.fx.end_track();
    if let Some(p) = s.pop.as_mut() {
        p.set_locked(false);
        p.set_esc_back(false);
    }
}

pub fn is_open() -> bool {
    with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false)
}

/// Repaints after a data change (no-op while closed).
pub fn refresh() {
    data_changed();
}

/// Worker data changed while open.
fn data_changed() {
    if is_open() {
        render();
    }
}

/// Switches to `page` with a cross-fade (height snaps at the midpoint). Leaving the Wi-Fi page
/// clears and unlocks the key field.
fn go_page(page: CcPage) {
    let changed = with_state(|s| {
        if s.ui.page == page {
            return false;
        }
        let old = s.pop.as_ref().map(|p| p.last_cmds().to_vec()).unwrap_or_default();
        s.fx.swap.begin(old);
        s.ui = CcUi { page, ..CcUi::default() };
        s.key = SecretString::default();
        s.dirty = None;
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(false);
            p.set_esc_back(page != CcPage::Main);
            p.mouse = None;
        }
        true
    })
    .unwrap_or(false);
    if changed {
        crate::app::shared().set_cc_page(page);
        render();
    }
}

fn render() {
    let shared = crate::app::shared();
    let cc = shared.control.lock().clone();
    let mixer = shared.mixer.lock().clone();
    let snap = shared.snapshot.lock().clone();
    let detail = shared.cc_detail.lock().clone();
    let tokens = pop::tokens();
    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        let list = tiles(&cc);
        let mut thumbs: Vec<(u64, bool)> = list.iter().map(|t| (tile_key(t), t.on)).collect();
        for (kind, radio) in [(RadioKind::WiFi, cc.wifi.as_ref()), (RadioKind::Bluetooth, cc.bluetooth.as_ref())] {
            if let Some(r) = radio {
                thumbs.push((CcAction::Radio(kind, true).key(), r.state == RadioState::On));
            }
        }
        s.fx.sync_thumbs(&thumbs);
        s.fx.sync_values(&slider_rests(&cc, &mixer, &snap));
        let max_h = p.max_height_dip().unwrap_or(720.0).max(240.0);
        let view = CcView { cc: &cc, mixer: &mixer, snap: &snap, detail: &detail, ui: &s.ui, fx: &s.fx, power: s.power };
        let (mut content, h) = build(&view, &tokens, p.mouse);
        let max_scroll = (h - max_h).max(0.0);
        if s.ui.scroll > max_scroll {
            s.ui.scroll = max_scroll;
            let view = CcView { cc: &cc, mixer: &mixer, snap: &snap, detail: &detail, ui: &s.ui, fx: &s.fx, power: s.power };
            content = build(&view, &tokens, p.mouse).0;
        }
        let visible_h = h.min(max_h);
        // Cross-fade between pages; the card keeps its height until the old content is gone.
        let canvas = if s.fx.swap.is_moving() {
            let mut c: Canvas<CcAction> = Canvas::new((*tokens).clone(), p.mouse);
            let area = Rect::new(0.0, 0.0, WIDTH, visible_h.max(s.height));
            s.fx.swap.draw(&mut c, area, |c| {
                c.cmds.extend(content.cmds);
                c.hits.extend(content.hits);
            });
            c
        } else {
            content
        };
        if !s.fx.swap.is_moving() || s.fx.swap.past_midpoint() || s.height <= 0.0 {
            s.height = visible_h;
        }
        let dirty = s.dirty.take();
        p.present_dirty(&tokens, canvas, (WIDTH, s.height), dirty);
        let moving = s.fx.is_moving();
        p.set_frames(moving);
    });
}

/// Drains popover input (posted to the owner window).
fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let tokens = pop::tokens();
    let mut redraw = false;
    let mut run: Vec<CcAction> = Vec::new();
    let mut dismissed = false;
    for ev in inputs {
        match ev {
            Input::Dismissed => dismissed = true,
            Input::Frame(dt) => {
                let moving = with_state(|s| s.fx.step(dt)).unwrap_or(false);
                redraw = true;
                if !moving {
                    with_state(|s| s.pop.as_mut().map(|p| p.set_frames(false)));
                }
            }
            Input::Move(x, y) => {
                let changed = with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    if let (Some((a, v)), Some(r)) = (s.ui.drag.as_mut(), s.drag_rect) {
                        *v = pop::slider_at(&tokens, r, x);
                        live_slider(a, *v);
                        let (a, v) = (a.clone(), *v);
                        s.fx.track(&a, v);
                        s.dirty = Some(Rect::new(0.0, r.y - 8.0, WIDTH, r.h + 16.0));
                        return true;
                    }
                    let after = p.hit_at_mouse().map(|(r, _)| r);
                    if before != after {
                        s.dirty = pop::pad_union(before, after, 2.0);
                        return true;
                    }
                    false
                });
                redraw |= changed.unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    if p.mouse.take().is_none() {
                        return false;
                    }
                    s.dirty = pop::pad_union(before, None, 2.0);
                    true
                })
                .unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    let Some((r, a)) = s.pop.as_ref().and_then(|p| p.hit_at((x, y))) else { return };
                    if a.is_slider() {
                        let v = pop::slider_at(&tokens, r, x);
                        live_slider(&a, v);
                        s.fx.track(&a, v);
                        s.ui.drag = Some((a, v));
                        s.drag_rect = Some(r);
                    } else {
                        s.fx.press.press(a.key());
                    }
                });
                redraw = true;
            }
            Input::Up(x, y) => {
                let action = with_state(|s| {
                    s.fx.press.release_all();
                    if let Some((a, v)) = s.ui.drag.take() {
                        s.drag_rect = None;
                        s.fx.end_track();
                        commit_slider(&a, v);
                        return None;
                    }
                    let hit = s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a);
                    // A click outside the key field ends typing (and the lock).
                    if s.ui.key_focused && hit != Some(CcAction::FocusPassword) && !matches!(hit, Some(CcAction::WifiConnect(_))) {
                        s.ui.key_focused = false;
                        if let Some(p) = s.pop.as_mut() {
                            p.set_locked(false);
                            p.set_esc_back(s.ui.page != CcPage::Main);
                        }
                    }
                    hit
                })
                .flatten();
                if let Some(a) = action {
                    run.push(a);
                }
                redraw = true;
            }
            Input::Back => {
                let page = with_state(|s| {
                    if s.ui.key_focused {
                        s.ui.key_focused = false;
                        s.key = SecretString::default();
                        s.ui.key_len = 0;
                        if let Some(p) = s.pop.as_mut() {
                            p.set_locked(false);
                            p.set_esc_back(s.ui.page != CcPage::Main);
                        }
                        None
                    } else {
                        Some(s.ui.page)
                    }
                })
                .flatten();
                match page {
                    Some(CcPage::Main) | None => redraw = true,
                    Some(_) => go_page(CcPage::Main),
                }
            }
            Input::Key(vk) => {
                if let Some(a) = key_input(vk) {
                    run.push(a);
                }
                redraw = true;
            }
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(720.0);
                    // Only scroll when the card is tall enough to clip.
                    let step = -(delta as f32 / 120.0) * ROW_H;
                    let next = (s.ui.scroll + step).max(0.0);
                    let changed = (next - s.ui.scroll).abs() > 0.5 && (s.height >= max_h - 1.0 || s.ui.scroll > 0.0);
                    if changed {
                        s.ui.scroll = next;
                        s.dirty = None;
                    }
                    changed
                })
                .unwrap_or(false);
            }
            Input::RightUp(..) => {}
        }
    }
    if dismissed {
        with_state(reset_session);
        crate::app::shared().set_cc_open(false, None);
        return;
    }
    for a in run {
        redraw |= activate(a);
    }
    let moving = with_state(|s| s.fx.is_moving()).unwrap_or(false);
    if (redraw || moving) && is_open() {
        render();
    }
}

/// A key while the Wi-Fi key field has focus: typing, Backspace, Ctrl+V, Enter submits.
fn key_input(vk: u16) -> Option<CcAction> {
    let ctrl = pop::ctrl_down();
    let ch = if ctrl { None } else { crate::today::typed_char(vk) };
    with_state(|s| {
        if !s.ui.key_focused {
            return None;
        }
        match vk {
            pop::VK_RETURN => {
                let ssid = s.ui.wifi_sel.clone()?;
                return Some(CcAction::WifiConnect(ssid));
            }
            pop::VK_BACK => s.key.pop_char(),
            pop::VK_V if ctrl => pop::paste_secret(&mut s.key, MAX_KEY_UNITS),
            _ => {
                if let Some(c) = ch.filter(|_| s.key.len() < MAX_KEY_UNITS) {
                    s.key.push_char(c);
                }
            }
        }
        s.ui.key_len = s.key.len();
        None
    })
    .flatten()
}

/// Applies a slider value while it is dragged (volume follows live; brightness on release).
fn device_target(id: String, input: bool) -> crate::worker::VolTarget {
    crate::worker::VolTarget::Device { id, flow: if input { AudioFlow::Capture } else { AudioFlow::Render } }
}

fn live_slider(action: &CcAction, v: f32) {
    let pct = v.round().clamp(0.0, 100.0) as u8;
    let shared = crate::app::shared();
    match action {
        CcAction::Volume => {
            if let Some(id) = default_output_id() {
                shared.set_volume(crate::worker::VolTarget::Device { id, flow: AudioFlow::Render }, pct);
            }
        }
        CcAction::DeviceVolume(id,input) => shared.set_volume(device_target(id.clone(), *input), pct),
        CcAction::SessionVolume(id) => shared.set_volume(crate::worker::VolTarget::Session(id.clone()), pct),
        _ => {}
    }
}

fn commit_slider(action: &CcAction, v: f32) {
    live_slider(action, v);
    if matches!(action,CcAction::AllBrightness) {
        let shared = crate::app::shared();
        let displays = shared.control.lock().displays.clone();
        for d in displays {
            shared.control_command(ControlCommand::SetBrightness { monitor_key: d.monitor_key, pct: v.round() as u8 });
        }
    }
    if let CcAction::Brightness(key) = action {
        crate::app::shared().control_command(ControlCommand::SetBrightness { monitor_key: key.clone(), pct: v.round() as u8 });
    }
}

fn default_output_id() -> Option<String> {
    let mixer = crate::app::shared().mixer.lock().clone();
    mixer.outputs.iter().find(|d| d.is_default && d.flow == AudioFlow::Render).map(|d| d.id.clone())
}

/// Focus / lock bookkeeping of the key field.
fn set_key_focus(s: &mut State, on: bool) {
    s.ui.key_focused = on;
    if let Some(p) = s.pop.as_mut() {
        // Locked while typing: the user can switch to a password manager and paste.
        p.set_locked(on);
        p.set_esc_back(on || s.ui.page != CcPage::Main);
    }
}

/// Runs a click; returns whether the popover needs a redraw (it may also have closed).
fn activate(a: CcAction) -> bool {
    let shared = crate::app::shared();
    let ui = |f: &dyn Fn(&mut State)| {
        with_state(|s| f(s));
        true
    };
    match a {
        CcAction::Radio(kind, on) => shared.control_command(ControlCommand::SetRadio(kind, on)),
        CcAction::Vpn(id) => shared.control_command(ControlCommand::ToggleVpn(id)),
        CcAction::Quiet(on) => shared.control_command(ControlCommand::SetAetherQuiet(on)),
        CcAction::Open(uri) => {
            hide();
            shared.control_command(ControlCommand::OpenUri(uri));
            return false;
        }
        CcAction::Page(page) => {
            go_page(page);
            return false;
        }
        CcAction::LocalSend => {
            let exe = crate::app::config().localsend_exe.clone();
            shared.run_shell(move || aether_connectivity::launch_localsend(&exe).map(|_| "LocalSend opened".into()));
        }
        CcAction::Lens => {
            hide();
            crate::app::launch_lens("--lens");
            return false;
        }
        CcAction::Output(id) => crate::app::switch_audio(id, false),
        CcAction::Input(id) => shared.control_command(ControlCommand::SetDefaultInput(id.into())),
        CcAction::Mute => crate::app::toggle_mute(),
        CcAction::DeviceMute(id,input) => crate::app::toggle_mute_of(device_target(id,input)),
        CcAction::SessionMute(id) => crate::app::toggle_mute_of(crate::worker::VolTarget::Session(id)),
        CcAction::Media(cmd) => shared.control_command(ControlCommand::Media(cmd)),
        CcAction::Metrics => {
            hide();
            crate::app::open_hub_tab(HubTab::Metrics);
            return false;
        }
        CcAction::Settings => {
            hide();
            crate::settings_window::open_section("top_bar");
            return false;
        }
        CcAction::Power(p) if p.needs_confirm() => return ui(&|s| s.ui.confirm = Some(p)),
        CcAction::Power(p) | CcAction::Confirm(p) => {
            hide();
            shared.run_shell(move || aether_system::power::execute(p).map(|_| aether_system::power::label(p).to_string()));
            return false;
        }
        CcAction::CancelConfirm => return ui(&|s| s.ui.confirm = None),
        CcAction::PowerPlan(g) => shared.control_command(ControlCommand::SetPowerPlan(g)),
        CcAction::PowerMode(m) => shared.control_command(ControlCommand::SetPowerMode(m)),
        CcAction::WifiScan => shared.control_command(ControlCommand::WifiScan),
        CcAction::WifiSelect(ssid) => {
            let detail = shared.cc_detail.lock().clone();
            let net = detail.networks.iter().find(|n| n.ssid == ssid).cloned();
            let quick = net.as_ref().is_some_and(|n| !n.connected && (n.known || n.security == WifiSecurity::Open));
            if quick {
                shared.control_command(ControlCommand::WifiConnect { ssid, key: None });
                return ui(&|s| s.ui.wifi_sel = None);
            }
            let needs_key = net.as_ref().is_some_and(|n| !n.connected && !n.known && n.security.needs_key());
            with_state(|s| {
                let same = s.ui.wifi_sel.as_deref() == Some(&*ssid);
                s.ui.wifi_sel = (!same).then(|| ssid.clone());
                s.ui.forget = None;
                s.key = SecretString::default();
                s.ui.key_len = 0;
                set_key_focus(s, !same && needs_key);
            });
        }
        CcAction::FocusPassword => return ui(&|s| set_key_focus(s, true)),
        CcAction::WifiConnect(ssid) => {
            let key = with_state(|s| {
                let k = std::mem::take(&mut s.key);
                s.ui.key_len = 0;
                s.ui.wifi_sel = None;
                set_key_focus(s, false);
                k
            })
            .unwrap_or_default();
            let key = (!key.is_empty()).then_some(key);
            shared.control_command(ControlCommand::WifiConnect { ssid, key });
        }
        CcAction::WifiDisconnect => {
            shared.control_command(ControlCommand::WifiDisconnect);
            return ui(&|s| s.ui.wifi_sel = None);
        }
        CcAction::WifiForgetAsk(ssid) => return ui(&|s| s.ui.forget = Some(ssid.clone())),
        CcAction::WifiForget(ssid) => {
            shared.control_command(ControlCommand::WifiForget(ssid));
            return ui(&|s| {
                s.ui.forget = None;
                s.ui.wifi_sel = None;
            });
        }
        CcAction::WifiCancel => {
            return ui(&|s| {
                s.ui.forget = None;
                s.ui.wifi_sel = None;
                s.key = SecretString::default();
                s.ui.key_len = 0;
                set_key_focus(s, false);
            })
        }
        CcAction::BtConnect(id) => shared.control_command(ControlCommand::BtConnect(id)),
        CcAction::BtDisconnect(id) => shared.control_command(ControlCommand::BtDisconnect(id)),
        CcAction::Volume | CcAction::DeviceVolume(..) | CcAction::SessionVolume(_) | CcAction::AllBrightness | CcAction::Brightness(_) => {}
    }
    true
}

/// Shared popover plumbing: a message-only owner window receiving every popover's input
/// notifications on the bar thread, input mapped to card-local DIPs (plus right clicks and an
/// Esc-as-back hook), and bar-pill anchors. All popovers on the thread share one `Gfx`
/// ([`aether_ui::overlay::thread_gfx`]).
pub(crate) mod pop {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::hash::Hash;
    use std::sync::Arc;

    use aether_types::{DesignTokens, SecretString};
    use aether_ui::motion::ValueSpring;
    use aether_ui::scene::{Canvas, Cmd, Rect};
    use aether_ui::widgets::Slider;
    use aether_ui::{Anchor, OverlayEvent, PopoverHost};
    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_TIMER,
        WNDCLASSW,
    };

    use crate::bar_ui::HitAction;

    pub const MSG_CC: u32 = WM_APP + 0x100;
    pub const MSG_CC_DATA: u32 = WM_APP + 0x101;
    pub const MSG_TODAY: u32 = WM_APP + 0x102;
    pub const MSG_ISLAND: u32 = WM_APP + 0x103;
    /// Recent panel input.
    pub const MSG_RECENT: u32 = WM_APP + 0x104;
    /// Background apps popover input.
    pub const MSG_TRAY: u32 = WM_APP + 0x105;
    /// Worker data for popovers (`wParam` = `worker::POP_DATA_*`).
    pub const MSG_DATA: u32 = WM_APP + 0x106;
    /// Recent panel context menu input.
    pub const MSG_RECENT_MENU: u32 = WM_APP + 0x107;
    /// Dedicated Sound & Media popover input.
    pub const MSG_SOUND: u32 = WM_APP + 0x108;
    /// Dedicated Keyboard Layout switcher popover input.
    pub const MSG_KB: u32 = WM_APP + 0x109;
    /// Dedicated Gaming (+ conditional OBS) popover input.
    pub const MSG_GAMING: u32 = WM_APP + 0x10A;
    /// Context menu of a game in the Gaming popover.
    pub const MSG_GAMING_MENU: u32 = WM_APP + 0x10C;
    /// Dedicated AI Usage popover input.
    pub const MSG_AI: u32 = WM_APP + 0x10B;

    /// A Recent thumbnail is ready.
    pub const MSG_RECENT_THUMB: u32 = WM_APP + 0x10D;
    /// List of the files held in the bar: input.
    pub const MSG_SHELF: u32 = WM_APP + 0x10E;
    /// A picture of a held file is ready.
    pub const MSG_SHELF_THUMB: u32 = WM_APP + 0x10F;
    /// Files are dragged over a bar, or left it.
    pub const MSG_SHELF_AIM: u32 = WM_APP + 0x110;
    /// Motion of the panel shown meanwhile.
    pub const MSG_SHELF_AIM_INPUT: u32 = WM_APP + 0x111;
    /// Files were dropped on a bar (`lParam` owns an `aether_oleio::drop::DropPayload`).
    pub const MSG_SHELF_DROP: u32 = WM_APP + 0x112;

    thread_local! {
        static OWNER: Cell<isize> = const { Cell::new(0) };
    }

    /// The message-only owner window (created on first use on the calling UI thread).
    pub fn owner() -> Option<HWND> {
        let raw = OWNER.with(Cell::get);
        if raw != 0 {
            return Some(HWND(raw as *mut _));
        }
        // SAFETY: registers a private class and creates a message-only window on this thread.
        let hwnd = unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let class = w!("AetherShellPopoverOwner");
            let wc = WNDCLASSW { lpfnWndProc: Some(owner_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(inst.into()),
                None,
            )
            .ok()?
        };
        OWNER.with(|o| o.set(hwnd.0 as isize));
        if let Some(s) = crate::worker::current() {
            s.set_pop_owner(Some((hwnd.0 as isize, MSG_DATA)));
        }
        Some(hwnd)
    }

    /// Destroys the shared message-only popover owner window on shell teardown.
    pub fn teardown_owner() {
        let raw = OWNER.with(|o| o.replace(0));
        if raw != 0 {
            if let Some(s) = crate::worker::current() {
                s.set_pop_owner(None);
            }
            // SAFETY: message-only window created on this UI thread.
            unsafe {
                let _ = DestroyWindow(HWND(raw as *mut _));
            }
        }
    }

    extern "system" fn owner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            MSG_CC => super::pump(),
            MSG_CC_DATA => super::data_changed(),
            MSG_TODAY => crate::today::pump(),
            MSG_ISLAND => crate::island::pump_popover(),
            MSG_RECENT => crate::recent::pump(),
            MSG_RECENT_MENU => crate::recent::pump_menu(),
            MSG_RECENT_THUMB => crate::recent::thumbs_ready(),
            MSG_SHELF => crate::shelf::pump(),
            MSG_SHELF_THUMB => crate::shelf::thumbs_ready(),
            MSG_SHELF_AIM => crate::shelf::aim(),
            MSG_SHELF_AIM_INPUT => crate::shelf::pump_aim(),
            MSG_SHELF_DROP => crate::shelf::dropped(wp, lp),
            MSG_TRAY => crate::background_apps::pump(),
            MSG_SOUND => crate::sound_flyout::pump(),
            MSG_KB => crate::keyboard_flyout::pump(),
            MSG_GAMING => crate::gaming_flyout::pump(),
            MSG_GAMING_MENU => crate::gaming_flyout::pump_menu(),
            MSG_AI => crate::ai_flyout::pump(),
            MSG_DATA => match wp.0 {
                crate::worker::POP_DATA_RECENT => crate::recent::scanned(),
                crate::worker::POP_DATA_FOLDER => crate::folders::chosen(),
                crate::worker::POP_DATA_SHELF => crate::shelf::data_ready(),
                crate::worker::POP_DATA_TRAY => crate::background_apps::refresh(),
                crate::worker::POP_DATA_SOUND => crate::sound_flyout::refresh(),
                crate::background_apps::DATA_PEEK => crate::background_apps::peek(),
                _ => {}
            },
            WM_TIMER if wp.0 == crate::today::TICK_TIMER => crate::today::tick(),
            WM_TIMER if wp.0 == crate::island::TICK_TIMER => crate::island::tick(),
            WM_TIMER if wp.0 == crate::background_apps::REHIDE_TIMER => crate::background_apps::rehide(),
            // SAFETY: default handling for everything else.
            _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
        LRESULT(0)
    }

    /// Popover input in card-local DIPs.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum Input {
        Move(f32, f32),
        Down(f32, f32),
        Up(f32, f32),
        /// Right button released over the card.
        RightUp(f32, f32),
        Leave,
        Wheel(i32),
        Key(u16),
        /// A paced content frame (`dt` seconds) while content frames are requested.
        Frame(f32),
        /// Esc while the owner asked for Esc-as-back ([`Pop::set_esc_back`]).
        Back,
        /// Closed by blur, Esc or a click outside the card.
        Dismissed,
    }

        /// Converts a raw (card-local physical pixel) popover event; `None` for motion bookkeeping.
    pub fn map_event(ev: OverlayEvent, scale: f32, dt: f32) -> Option<Input> {
        let s = if scale.is_finite() && scale > 0.25 { scale } else { 1.0 };
        let p = |x: i32, y: i32| (x as f32 / s, y as f32 / s);
        Some(match ev {
            OverlayEvent::MouseMove(x, y) => {
                let (x, y) = p(x, y);
                Input::Move(x, y)
            }
            OverlayEvent::LeftDown(x, y) => {
                let (x, y) = p(x, y);
                Input::Down(x, y)
            }
            OverlayEvent::LeftUp(x, y) => {
                let (x, y) = p(x, y);
                Input::Up(x, y)
            }
            OverlayEvent::RightUp(x, y) => {
                let (x, y) = p(x, y);
                Input::RightUp(x, y)
            }
            OverlayEvent::RightDown(_, _) | OverlayEvent::Char(_) | OverlayEvent::TransitDone => return None,
            OverlayEvent::MouseLeave => Input::Leave,
            OverlayEvent::Wheel(d) => Input::Wheel(d),
            OverlayEvent::Key(k) => Input::Key(k),
            OverlayEvent::Dismiss => Input::Dismissed,
            OverlayEvent::Frame => Input::Frame(if dt.is_finite() { dt.clamp(0.0, 0.05) } else { 0.05 }),
        })
    }

    pub(crate) const VK_BACK: u16 = 0x08;
    pub(crate) const VK_TAB: u16 = 0x09;
    pub(crate) const VK_RETURN: u16 = 0x0D;
    pub(crate) const VK_ESCAPE: u16 = 0x1B;
    pub(crate) const VK_SPACE: u16 = 0x20;
    pub(crate) const VK_LEFT: u16 = 0x25;
    pub(crate) const VK_UP: u16 = 0x26;
    pub(crate) const VK_RIGHT: u16 = 0x27;
    pub(crate) const VK_DOWN: u16 = 0x28;
    pub(crate) const VK_C: u16 = 0x43;
    pub(crate) const VK_M: u16 = 0x4D;
    pub(crate) const VK_V: u16 = 0x56;
    pub(crate) const VK_APPS: u16 = 0x5D;
    pub(crate) const VK_F10: u16 = 0x79;

    /// Hides every bar flyout except `keep`.
    pub(crate) fn hide_all_except(keep: &'static str) {
        let hide: [(&'static str, fn()); 10] = [
            ("island", crate::island::hide_popover),
            ("control_center", crate::control_center::hide),
            ("sound_flyout", crate::sound_flyout::hide),
            ("today", crate::today::hide),
            ("recent", crate::recent::hide),
            ("shelf", crate::shelf::hide),
            ("background_apps", crate::background_apps::hide),
            ("gaming_flyout", crate::gaming_flyout::hide),
            ("ai_flyout", crate::ai_flyout::hide),
            ("keyboard_flyout", crate::keyboard_flyout::hide),
        ];
        for (name, f) in hide {
            if name != keep {
                f();
            }
        }
    }

    /// Union of two optional rects, each padded by `pad` DIPs (`None` when both are absent).
    pub(crate) fn pad_union(a: Option<Rect>, b: Option<Rect>, pad: f32) -> Option<Rect> {
        let expand = |r: Rect| Rect::new(r.x - pad, r.y - pad, r.w + 2.0 * pad, r.h + 2.0 * pad);
        match (a.map(expand), b.map(expand)) {
            (Some(a), Some(b)) => {
                let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                Some(Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y))
            }
            (a, b) => a.or(b),
        }
    }

    /// `0..=100` value of a percentage slider at pointer `x`, given its track hit rect.
    pub(crate) fn slider_at(tokens: &DesignTokens, hit: Rect, x: f32) -> f32 {
        let probe = Slider::new(0.0, 0.0, 100.0, 1.0, "%");
        let readout = probe.layout(tokens, Rect::new(0.0, 0.0, 1000.0, 28.0)).readout.w;
        probe.value_at(tokens, Rect::new(hit.x, hit.y, hit.w + readout, hit.h), x).clamp(0.0, 100.0)
    }

    /// Wraps a linear keyboard focus index across `0..count`.
    pub(crate) fn step_focus(focused: Option<usize>, count: usize, up: bool) -> Option<usize> {
        if count == 0 {
            return None;
        }
        Some(match (focused, up) {
            (None, false) => 0,
            (None, true) => count - 1,
            (Some(i), false) => (i + 1) % count,
            (Some(i), true) => (i + count - 1) % count,
        })
    }

    /// Applies one mouse-wheel step to `scroll`; returns whether the offset changed noticeably.
    pub(crate) fn wheel_scroll(scroll: &mut f32, delta: i32, step: f32, content_h: f32, max_h: f32) -> bool {
        let max_scroll = (content_h - max_h).max(0.0);
        if max_scroll <= 0.0 {
            return false;
        }
        let next = (*scroll - (delta as f32 / 120.0) * step).clamp(0.0, max_scroll);
        let changed = (next - *scroll).abs() > 0.5;
        *scroll = next;
        changed
    }

    /// Keyed map of [`ValueSpring`]s for slider glide and pointer drag tracking.
    #[derive(Debug, Clone)]
    pub(crate) struct SpringMap<K> {
        map: HashMap<K, ValueSpring>,
        animate: bool,
    }

    impl<K> Default for SpringMap<K> {
        fn default() -> Self {
            Self { map: HashMap::new(), animate: true }
        }
    }

    impl<K: Eq + Hash + Clone> SpringMap<K> {
        pub(crate) fn value(&self, k: &K) -> Option<f32> {
            self.map.get(k).map(ValueSpring::drawn)
        }

        pub(crate) fn sync(&mut self, rests: &[(K, f32)]) {
            for (k, v) in rests {
                match self.map.get_mut(k) {
                    Some(s) => s.set_external(*v),
                    None => {
                        let mut s = ValueSpring::new(*v);
                        s.set_animate(self.animate);
                        self.map.insert(k.clone(), s);
                    }
                }
            }
            self.map.retain(|k, _| rests.iter().any(|(a, _)| a == k));
        }

        pub(crate) fn track(&mut self, k: &K, v: f32) {
            match self.map.get_mut(k) {
                Some(s) => s.track(v),
                None => {
                    let mut s = ValueSpring::new(v);
                    s.set_animate(self.animate);
                    s.track(v);
                    self.map.insert(k.clone(), s);
                }
            }
        }

        pub(crate) fn end_track(&mut self) {
            self.map.values_mut().for_each(ValueSpring::end_track);
        }

        pub(crate) fn set_animate(&mut self, on: bool) {
            self.animate = on;
            self.map.values_mut().for_each(|s| s.set_animate(on));
        }

        pub(crate) fn step(&mut self, dt: f32) -> bool {
            self.map.values_mut().fold(false, |m, s| m | s.step(dt))
        }

        pub(crate) fn is_moving(&self) -> bool {
            self.map.values().any(ValueSpring::is_moving)
        }
    }

    /// Whether Ctrl is held right now.
    pub fn ctrl_down() -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
        // SAFETY: plain key state query.
        unsafe { GetKeyState(i32::from(VK_CONTROL.0)) < 0 }
    }

    /// Appends clipboard text to `key` without an intermediate `String` (`CF_UNICODETEXT` units go
    /// straight into the `SecretString`; control characters stop the paste).
    pub fn paste_secret(key: &mut SecretString, max_units: usize) {
        use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
        use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        const CF_UNICODETEXT: u32 = 13;
        // SAFETY: clipboard opened and closed on this thread; the locked buffer is read within
        // its `GlobalSize` and unlocked before closing.
        unsafe {
            if OpenClipboard(None).is_err() {
                return;
            }
            if let Ok(h) = GetClipboardData(CF_UNICODETEXT) {
                let g = windows::Win32::Foundation::HGLOBAL(h.0);
                let p = GlobalLock(g) as *const u16;
                if !p.is_null() {
                    let units = GlobalSize(g) / 2;
                    let slice = std::slice::from_raw_parts(p, units);
                    let end = slice.iter().position(|&u| u == 0).unwrap_or(units);
                    for ch in char::decode_utf16(slice[..end].iter().copied()) {
                        let Ok(ch) = ch else { break };
                        if ch.is_control() || key.len() >= max_units {
                            break;
                        }
                        key.push_char(ch);
                    }
                    let _ = GlobalUnlock(g);
                }
            }
            let _ = CloseClipboard();
        }
    }

    /// One popover: host window (sharing the thread's `Gfx`) and the last frame's hit targets.
    pub struct Pop<A> {
        host: PopoverHost,
        /// Pointer in card-local DIPs.
        pub mouse: Option<(f32, f32)>,
        hits: Vec<(Rect, A)>,
        /// Last presented content commands (old snapshot of a [`aether_ui::motion::ContentSwap`]).
        last: Vec<Cmd>,
        scale: f32,
        msg: u32,
        wired: bool,
        esc_back: bool,
    }

    impl<A: Clone + std::fmt::Debug + PartialEq> Pop<A> {
        pub fn new(msg: u32) -> Self {
            Self { host: PopoverHost::default(), mouse: None, hits: Vec::new(), last: Vec::new(), scale: 1.0, msg, wired: false, esc_back: false }
        }

        pub fn show(&mut self, anchor: Anchor) {
            if !self.wired {
                if let Some(o) = owner() {
                    self.host.set_notify(o, self.msg);
                    self.wired = true;
                }
            }
            self.mouse = None;
            self.host.show(anchor);
        }

        pub fn hide(&mut self) {
            self.mouse = None;
            self.host.hide();
        }

        pub fn is_visible(&self) -> bool {
            self.host.is_visible()
        }

        pub fn hwnd(&self) -> Option<HWND> {
            self.host.hwnd()
        }

        /// Lock: blur keeps it open (Esc still closes).
        pub fn set_locked(&mut self, on: bool) {
            self.host.set_locked(on);
        }

        /// Shows without taking the foreground; only the owner closes it.
        pub fn set_passive(&mut self, on: bool) {
            self.host.set_passive(on);
        }

        /// Esc reports [`Input::Back`] instead of closing (sub-pages, focused fields).
        pub fn set_esc_back(&mut self, on: bool) {
            self.esc_back = on;
            self.host.set_esc_closes(!on);
        }

        /// Paced content frames while `on` (release as soon as everything settles: 0 Hz).
        pub fn set_frames(&mut self, on: bool) {
            if self.host.content_frames() != on {
                self.host.request_content_frames(on);
            }
        }

        #[cfg(test)]
        pub fn frames_on(&self) -> bool {
            self.host.content_frames()
        }

        /// Content commands of the last presented frame.
        pub fn last_cmds(&self) -> &[Cmd] {
            &self.last
        }

        /// Draws `canvas` (`size` DIPs) on the level-2 card and keeps its hit targets.
        pub fn present(&mut self, tokens: &DesignTokens, canvas: Canvas<A>, size: (f32, f32)) {
            self.present_inner(tokens, canvas, size, None);
        }

        /// Like [`Self::present`], re-rendering only `dirty` (card DIPs; `None` = whole card).
        pub fn present_dirty(&mut self, tokens: &DesignTokens, canvas: Canvas<A>, size: (f32, f32), dirty: Option<Rect>) {
            self.present_inner(tokens, canvas, size, Some(dirty));
        }

        fn present_inner(&mut self, tokens: &DesignTokens, canvas: Canvas<A>, size: (f32, f32), dirty: Option<Option<Rect>>) {
            let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
            let r = match dirty {
                Some(d) => self.host.present_dirty(&gfx, tokens, &canvas, size, d),
                None => self.host.present(&gfx, tokens, &canvas, size),
            };
            if r.is_err() {
                return;
            }
            // Use the monitor's true DPI scale (never `card_w / size.0`, which drifts when clamped).
            self.scale = self.host.scale();
            self.host.publish(&canvas, |a| {
                let action = format!("{a:?}");
                let head = action.split(['(', ' ']).next().unwrap_or_default();
                let slider = head.ends_with("Volume") || head.ends_with("Brightness");
                let role = if slider { aether_ui::uia::Role::Slider } else { aether_ui::uia::Role::Button };
                Some(aether_ui::uia::Info { role, ..Default::default() })
            });
            self.hits = canvas.hits;
            self.last = canvas.cmds;
        }

        /// Maximum height in DIPs available on the current anchor's monitor work area.
        #[allow(dead_code)]
        pub fn max_height_dip(&self) -> Option<f32> {
            self.host.max_height_dip()
        }

        /// Drains queued input in card-local DIPs (preserving exact chronological order).
        pub fn inputs(&mut self) -> Vec<Input> {
            let scale = self.scale;
            let dt = self.host.frame_dt();
            let esc_back = self.esc_back;
            let events = self.host.pump();
            events
                .into_iter()
                .filter_map(|ev| match ev {
                    OverlayEvent::Key(VK_ESCAPE) if esc_back => Some(Input::Back),
                    other => map_event(other, scale, dt),
                })
                .collect()
        }

        /// Topmost hit target at `p`.
        pub fn hit_at(&self, p: (f32, f32)) -> Option<(Rect, A)> {
            self.hits.iter().rev().find(|(r, _)| r.contains(p)).cloned()
        }

        pub fn hit_at_mouse(&self) -> Option<(Rect, A)> {
            self.mouse.and_then(|p| self.hit_at(p))
        }

        pub fn hit_count(&self) -> usize {
            self.hits.len()
        }

        pub fn hit_rect_at_index(&self, i: usize) -> Option<(Rect, A)> {
            self.hits.get(i).cloned()
        }

        pub fn hit_action_at_index(&self, i: usize) -> Option<A> {
            self.hits.get(i).map(|(_, a)| a.clone())
        }

        /// Card-local DIP rect to screen pixels.
        pub fn to_screen(&self, r: Rect) -> Option<RECT> {
            let card = self.host.card_rect()?;
            let s = self.scale;
            Some(RECT {
                left: card.left + (r.x * s).round() as i32,
                top: card.top + (r.y * s).round() as i32,
                right: card.left + (r.right() * s).round() as i32,
                bottom: card.top + (r.bottom() * s).round() as i32,
            })
        }
    }

    /// Work area and DPI of the display under `pt`.
    pub fn monitor_work(pt: (i32, i32)) -> (Rect, u32) {
        let monitors = aether_ui::overlay::toast::enum_monitors();
        let mon = aether_ui::overlay::toast::monitor_index_at(&monitors, pt).and_then(|i| monitors.get(i));
        mon.map_or((Rect::new(0.0, 0.0, 1920.0, 1040.0), 96), |m| (m.rect(), m.dpi))
    }

    /// Cached design tokens (`app::tokens`); clone when a `Canvas` needs an owned copy.
    pub fn tokens() -> Arc<DesignTokens> {
        crate::app::tokens()
    }

    /// The first bar pill matching `pred`, else the bar's right end.
    pub fn bar_anchor(pred: impl Fn(&HitAction) -> bool) -> Anchor {
        let edge = crate::app::config().edge;
        crate::app::with_app(|a| {
            let slot = &a.bar;
            let b = slot.rect;
            let pill = slot.hits.iter().find(|(_, h)| pred(h)).and_then(|(_, h)| slot.pill_screen_rect(*h));
            slot.anchor_at(pill.unwrap_or(RECT { left: b.right - 2, top: b.top, right: b.right, bottom: b.bottom }), edge).popover()
        })
        .unwrap_or(Anchor::Point(0, 0))
    }

    /// Test helpers shared by the popover modules.
    #[cfg(test)]
    pub mod test_util {
        use aether_ui::scene::Cmd;

        /// No circles: every radius `<= 0.4 * min(w, h)`.
        pub fn assert_clamped(cmds: &[Cmd]) {
            for cmd in cmds {
                match cmd {
                    Cmd::FillRect { rect, radius, .. }
                    | Cmd::StrokeRect { rect, radius, .. }
                    | Cmd::GradRect { rect, radius, .. }
                    | Cmd::FillRectLive { rect, radius, .. }
                    | Cmd::StrokeRectLive { rect, radius, .. }
                    | Cmd::GradRectLive { rect, radius, .. }
                    | Cmd::BitmapRounded { rect, radius, .. }
                    | Cmd::BitmapCover { rect, radius, .. } => {
                        assert!(*radius <= 0.4 * rect.w.min(rect.h) + 1e-3, "circle-free: {cmd:?}");
                    }
                    _ => {}
                }
            }
        }

        /// Steps `step(dt)` at 60 Hz until it settles (bounded at 2 s).
        pub fn settle(mut step: impl FnMut(f32) -> bool) -> usize {
            let mut n = 0;
            while step(1.0 / 60.0) {
                n += 1;
                assert!(n < 120, "settles within 2 s");
            }
            n
        }

        /// Waits (<= 2 s) for the pacer to have no subscriptions; other tests may hold one briefly.
        pub fn assert_zero_subscribers() {
            let t = std::time::Instant::now();
            while aether_ui::pacer::subscribers() != 0 && t.elapsed() < std::time::Duration::from_secs(2) {
                std::thread::yield_now();
            }
            assert_eq!(aether_ui::pacer::subscribers(), 0, "0 Hz after settle");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pop::test_util::*;
    use super::*;
    use aether_types::{
        AudioDeviceItem, AudioSessionItem, BatteryState, BrightnessBackend, Config, DisplayBrightness, NowPlaying,
        RadioTile, VpnSummary,
    };
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn texts(c: &Canvas<CcAction>) -> Vec<String> {
        c.cmds.iter().filter_map(|c| match c { Cmd::Text { text, .. } => Some(text.to_string()), _ => None }).collect()
    }

    fn has(c: &Canvas<CcAction>, a: &CcAction) -> bool {
        c.hits.iter().any(|(_, h)| h == a)
    }

    fn assert_texts(c: &Canvas<CcAction>, wants: &[&str]) {
        let t = texts(c);
        for w in wants {
            assert!(t.iter().any(|x| x == w), "{w}: {t:?}");
        }
    }

    fn assert_hits(c: &Canvas<CcAction>, wants: &[CcAction]) {
        for a in wants {
            assert!(has(c, a), "{a:?}");
        }
    }

    fn radio(kind: RadioKind, state: RadioState) -> RadioTile {
        RadioTile { kind, state, can_toggle: true, detail: Some("Home".into()), signal: Some(80) }
    }

    fn assert_clean(c: &Canvas<CcAction>, h: f32) {
        assert_clamped(&c.cmds);
        for cmd in &c.cmds {
            if let Cmd::Text { text, .. } = cmd {
                for w in text.split_whitespace() {
                    let letters: Vec<char> = w.chars().filter(|c| c.is_alphabetic()).collect();
                    assert!(letters.len() < 5 || letters.iter().any(|c| c.is_lowercase()), "sentence case: {text}");
                }
                assert!(!text.contains("screenclip"));
            }
        }
        assert!(
            !c.cmds.iter().any(|cmd| matches!(cmd, Cmd::StrokeRect { rect, .. } if rect.w.max(rect.h) > 24.0 * c.tokens.ui_scale.max(1.))),
            "borderless groups"
        );
        assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }

    struct Fixture {
        cc: ControlCenterSnapshot,
        mixer: AudioMixerSnapshot,
        snap: SystemSnapshot,
        detail: CcDetail,
        fx: CcFx,
    }

    impl Fixture {
        fn bare() -> Self {
            Self { cc: Default::default(), mixer: Default::default(), snap: Default::default(), detail: Default::default(), fx: Default::default() }
        }

        fn build(&self, ui: &CcUi) -> (Canvas<CcAction>, f32) {
            let v = CcView { cc: &self.cc, mixer: &self.mixer, snap: &self.snap, detail: &self.detail, ui, fx: &self.fx, power: PowerCaps { sleep: true, hibernate: false } };
            build(&v, &tokens(), None)
        }
    }

    fn rich() -> Fixture {
        let mut f = Fixture::bare();
        f.cc = ControlCenterSnapshot {
            wifi: Some(radio(RadioKind::WiFi, RadioState::On)),
            bluetooth: Some(radio(RadioKind::Bluetooth, RadioState::Off)),
            vpns: vec![VpnSummary { id: "w".into(), name: "Work".into(), connected: true }],
            localsend_installed: true,
            windows_quiet: WindowsQuiet::QuietTime,
            displays: vec![DisplayBrightness { monitor_key: "m1".into(), name: "Built-in".into(), pct: 40, backend: BrightnessBackend::Wmi }],
            now_playing: Some(NowPlaying { app: "Spotify".into(), title: "Song".into(), artist: "Band".into(), status: PlaybackStatus::Playing, caps: 0b111, art: Some(vec![0u8; 64 * 64 * 4].into()), gen: 3 }),
            battery: Some(BatteryState { pct: 84, charging: false, plugged: false }),
            ..Default::default()
        };
        f.mixer = AudioMixerSnapshot {
            outputs: vec![
                AudioDeviceItem { id: "a".into(), name: "Speakers".into(), is_default: true, ..Default::default() },
                AudioDeviceItem { id: "b".into(), name: "Headset".into(), ..Default::default() },
            ],
            inputs: vec![
                AudioDeviceItem { id: "m1".into(), name: "Mic".into(), flow: AudioFlow::Capture, is_default: true, volume_pct: 70, ..Default::default() },
                AudioDeviceItem { id: "m2".into(), name: "Webcam".into(), flow: AudioFlow::Capture, ..Default::default() },
            ],
            sessions: vec![AudioSessionItem { id: "s".into(), display_name: "Browser".into(), volume_pct: 50, ..Default::default() }],
            ..Default::default()
        };
        f
    }

    #[test]
    fn native_snow_controls() {
        let mut f = rich();
        f.cc.ethernet_connected = true;
        f.cc.now_playing = None;
        f.cc.windows_quiet = Default::default();
        f.cc.displays.push(DisplayBrightness { monitor_key: "m2".into(), name: "Display 2".into(), pct: 80, backend: BrightnessBackend::Wmi });
        f.mixer.outputs[0].name = "Speakers (Realtek High Definition Audio)".into();
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let ui = CcUi::default();
        let v = CcView { cc: &f.cc, mixer: &f.mixer, snap: &f.snap, detail: &f.detail, ui: &ui, fx: &f.fx, power: PowerCaps { sleep: true, hibernate: false } };
        for (dpi, scale) in [(96, 1.), (144, 0.85), (192, 1.35)] {
            let mut cfg = Config::default();
            cfg.typography.ui_scale = scale;
            let t = DesignTokens::from_config(&cfg);
            let (c, h) = build(&v, &t, Some((60., 55.)));
            assert_clean(&c, h);
            assert_hits(&c, &[CcAction::Page(CcPage::Display), CcAction::Brightness("m2".into()), CcAction::Volume]);
            assert_texts(&c, &["Speakers", "All displays ›"]);
            crate::d2d::review_scene(&gfx, &t, &c.cmds, (WIDTH, h), dpi, &format!("controls-{dpi}"));
            for (page,name) in [(CcPage::Sound,"audio"),(CcPage::Display,"brightness")] {
                let ui = CcUi { page, ..Default::default() };
                let (c,h) = build(&CcView {ui:&ui,..v},&t,None);
                assert_clean(&c,h);
                if page==CcPage::Display {assert_hits(&c,&[CcAction::AllBrightness]);}
                crate::d2d::review_scene(&gfx,&t,&c.cmds,(WIDTH,h),dpi,&format!("{name}-{dpi}"));
            }
        }
    }

    #[test]
    fn main_page_hardware_gating_split_tiles_and_load_colors() {
        let mut bare = Fixture::bare();
        assert_eq!(tiles(&bare.cc).iter().map(|t| t.label).collect::<Vec<_>>(), ["Quiet", "Screen Lens"]);
        (bare.snap.cpu.usage_pct, bare.snap.memory.usage_pct) = (40.0, 91.0);
        let (c, h) = bare.build(&CcUi::default());
        let t = texts(&c);
        assert!(["Wi-Fi", "Bluetooth", "VPN", "LocalSend", "Ethernet"].iter().all(|g| !t.iter().any(|x| x == g)));
        assert!(!c.hits.iter().any(|(_, a)| matches!(a, CcAction::Brightness(_) | CcAction::Media(_))));
        assert!(!t.iter().any(|x| x.contains("Do not disturb") || (x.ends_with('%') && x.len() <= 4 && x != "0%")));
        assert_hits(&c, &[CcAction::Page(CcPage::Display), CcAction::Page(CcPage::Sound)]);
        let color = |want: &str| c.cmds.iter().find_map(|k| match k { Cmd::Text { text, color, .. } if &**text == want => Some(*color), _ => None });
        assert_eq!((color("CPU 40%"), color("RAM 91%")), (Some(c.pal.muted), Some(c.pal.warn)));
        assert_clean(&c, h);

        let f = rich();
        assert_eq!(tiles(&f.cc).iter().map(|t| t.label).collect::<Vec<_>>(), ["Wi-Fi", "Bluetooth", "VPN", "LocalSend", "Quiet", "Screen Lens"]);
        let (c, h) = f.build(&CcUi::default());
        assert_texts(&c, &["Wi-Fi", "Home", "Work", "Windows: Do not disturb on", "Song", "Band", "84%", "Speakers"]);
        assert_hits(&c, &[
            CcAction::Radio(RadioKind::WiFi, false), CcAction::Radio(RadioKind::Bluetooth, true),
            CcAction::Page(CcPage::WiFi), CcAction::Page(CcPage::Bluetooth), CcAction::Page(CcPage::Power),
            CcAction::Vpn("w".into()), CcAction::Brightness("m1".into()), CcAction::Media(MediaCmd::PlayPause),
            CcAction::Open("ms-settings:notifications"), CcAction::Metrics, CcAction::Settings,
        ]);
        let wifi = tiles(&f.cc).into_iter().next().unwrap();
        let r = c.hits.iter().find(|(_, a)| *a == CcAction::Page(CcPage::WiFi)).unwrap().0;
        let l = ControlTile::layout(&tokens(), r);
        let at = |p: (f32, f32)| c.hits.iter().rev().find(|(r, _)| r.contains(p)).map(|(_, a)| a.clone());
        assert_eq!(at((l.icon.x + 4.0, l.icon.y + 4.0)), Some(wifi.action));
        assert_eq!(at((r.right() - 10.0, r.y + 10.0)), Some(CcAction::Page(CcPage::WiFi)));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::BitmapRounded { rect, .. } | Cmd::BitmapCover { rect, .. } if rect.w == ART && rect.h == ART)));
        assert_clean(&c, h);
    }

    #[test]
    fn drill_down_pages_render_clean_and_gate_actions() {
        let mut f = rich();
        // Wi-Fi page: list, password gate, forget confirm, 802.1X exit, 24H2 location gate.
        f.detail.wifi_loaded = true;
        f.detail.networks = vec![
            WifiNetwork { ssid: "Home".into(), signal: 90, security: WifiSecurity::Wpa2Psk, known: true, connected: true },
            WifiNetwork { ssid: "Cafe".into(), signal: 30, security: WifiSecurity::Open, known: false, connected: false },
            WifiNetwork { ssid: "Neighbour".into(), signal: 10, security: WifiSecurity::Wpa3Sae, known: false, connected: false },
            WifiNetwork { ssid: "Corp".into(), signal: 60, security: WifiSecurity::Enterprise, known: false, connected: false },
        ];
        let (c, h) = f.build(&CcUi { page: CcPage::WiFi, ..Default::default() });
        assert_texts(&c, &["Wi-Fi", "Home", "Connected", "Cafe", "Neighbour", GLYPH_WIFI, GLYPH_WIFI_1, GLYPH_LOCK]);
        assert_hits(&c, &[CcAction::Page(CcPage::Main), CcAction::WifiScan, CcAction::WifiSelect("Cafe".into())]);
        assert_clean(&c, h);
        let ui = CcUi { page: CcPage::WiFi, wifi_sel: Some("Neighbour".into()), key_focused: true, key_len: 3, ..Default::default() };
        let (c, h) = f.build(&ui);
        assert!(has(&c, &CcAction::FocusPassword) && !has(&c, &CcAction::WifiConnect("Neighbour".into())) && texts(&c).iter().any(|x| x.starts_with("•••")));
        assert_clean(&c, h);
        assert!(has(&f.build(&CcUi { key_len: 12, ..ui }).0, &CcAction::WifiConnect("Neighbour".into())));
        let home = CcUi { page: CcPage::WiFi, wifi_sel: Some("Home".into()), ..Default::default() };
        let (c, _) = f.build(&home);
        assert!(has(&c, &CcAction::WifiDisconnect) && has(&c, &CcAction::WifiForgetAsk("Home".into())) && !has(&c, &CcAction::WifiForget("Home".into())));
        assert!(has(&f.build(&CcUi { forget: Some("Home".into()), ..home }).0, &CcAction::WifiForget("Home".into())));
        assert!(has(&f.build(&CcUi { page: CcPage::WiFi, wifi_sel: Some("Corp".into()), ..Default::default() }).0, &CcAction::Open("ms-settings:network-wifi")));
        f.detail.wifi_state = WifiListState::LocationDenied;
        f.detail.networks.clear();
        assert!(has(&f.build(&CcUi { page: CcPage::WiFi, ..Default::default() }).0, &CcAction::Open("ms-settings:privacy-location")));

        // Bluetooth, Sound, Display, Power pages.
        f.cc.bluetooth = Some(radio(RadioKind::Bluetooth, RadioState::On));
        f.detail.bt_loaded = true;
        f.detail.bt = vec![
            aether_types::BtDevice { id: "h".into(), name: "Buds".into(), kind: BtKind::Audio, connected: true, battery: Some(80), can_connect: true },
            aether_types::BtDevice { id: "k".into(), name: "Keys".into(), kind: BtKind::Input, connected: false, battery: None, can_connect: false },
        ];
        let (c, h) = f.build(&CcUi { page: CcPage::Bluetooth, ..Default::default() });
        assert_texts(&c, &["Connected · 80%", "Keys"]);
        assert_hits(&c, &[CcAction::BtDisconnect("h".into()), CcAction::Open("ms-settings:bluetooth")]);
        assert!(!c.hits.iter().any(|(_, a)| matches!(a, CcAction::BtConnect(id) if &**id == "k")));
        assert_clean(&c, h);

        let (c, h) = f.build(&CcUi { page: CcPage::Sound, ..Default::default() });
        assert_hits(&c, &[CcAction::Output("b".into()), CcAction::Input("m2".into()), CcAction::SessionVolume("s".into())]);
        assert_clean(&c, h);

        for (id,input) in [("a",false),("b",false),("m1",true),("m2",true)] {
            assert_hits(&c, &[CcAction::DeviceVolume(id.into(),input), CcAction::DeviceMute(id.into(),input)]);
        }
        f.detail.ethernet = Some(aether_connectivity::EthernetInfo { adapter: "Ethernet".into(), ipv4: Some(std::net::Ipv4Addr::new(192, 168, 1, 20)), link_speed_bps: 1_000_000_000 });
        let (c, h) = f.build(&CcUi { page: CcPage::Display, ..Default::default() });
        assert_texts(&c, &["192.168.1.20", "1 Gbps"]);
        assert_hits(&c, &[CcAction::Brightness("m1".into()), CcAction::Open("ms-settings:nightlight")]);
        assert_clean(&c, h);

        assert!(!has(&f.build(&CcUi { page: CcPage::Power, ..Default::default() }).0, &CcAction::PowerMode(PowerMode::Balanced)));
        f.detail.power_mode = Some(PowerMode::Balanced);
        f.detail.plans = vec![
            aether_types::PowerPlan { guid: Guid128(1), name: "Balanced".into(), active: true },
            aether_types::PowerPlan { guid: Guid128(2), name: "High performance".into(), active: false },
        ];
        let (c, h) = f.build(&CcUi { page: CcPage::Power, ..Default::default() });
        assert_hits(&c, &[CcAction::PowerMode(PowerMode::BestPerformance), CcAction::PowerPlan(Guid128(2))]);
        assert_texts(&c, &["Lock", "Sleep", "Sign out…", "Restart…", "Shut down…"]);
        assert!(!texts(&c).iter().any(|x| x == "Hibernate"));
        assert_clean(&c, h);
        let (c, _) = f.build(&CcUi { page: CcPage::Power, confirm: Some(PowerAction::Shutdown), ..Default::default() });
        assert_hits(&c, &[CcAction::Confirm(PowerAction::Shutdown), CcAction::CancelConfirm]);
        assert_texts(&c, &["Shut down now?"]);
    }

    #[test]
    fn press_sliders_events_and_swap_motion_settle_cleanly() {
        let mut f = rich();
        let wifi = tiles(&f.cc).into_iter().next().unwrap();
        f.fx.press.press(tile_key(&wifi));
        settle(|dt| f.fx.press.step(dt) && f.fx.press.scale(tile_key(&wifi)) > 0.961);
        let (c, _) = f.build(&CcUi::default());
        let mut depth = 0;
        for k in &c.cmds {
            match k {
                Cmd::PushTransform { scale, .. } => { assert!(*scale >= aether_ui::motion::PRESS_MIN_SCALE - 1e-3); depth += 1; }
                Cmd::PopTransform => depth -= 1,
                Cmd::Text { text, .. } if depth > 0 => assert!(text.is_empty() || text.chars().all(|c| c > '\u{E000}'), "text scaled: {text}"),
                _ => {}
            }
        }
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::PushTransform { .. })));

        let t = tokens();
        let l = Slider::new(0.0, 0.0, 100.0, 1.0, "%").layout(&t, Rect::new(10.0, 0.0, 300.0, 28.0));
        assert!(pop::slider_at(&t, l.hit, l.track.x) < 1.0 && pop::slider_at(&t, l.hit, l.track.right()) > 99.0);
        use aether_ui::OverlayEvent;
        for (ev, scale, dt, want) in [
            (OverlayEvent::LeftDown(30, 60), 1.5, 0.0, Some(Input::Down(20.0, 40.0))),
            (OverlayEvent::Frame, 1.0, 0.016, Some(Input::Frame(0.016))),
            (OverlayEvent::TransitDone, 1.0, 0.0, None),
            (OverlayEvent::Dismiss, 1.0, 0.0, Some(Input::Dismissed)),
        ] {
            assert_eq!(pop::map_event(ev, scale, dt), want);
        }
        let mut fx = CcFx::default();
        fx.sync_values(&[(CcAction::Volume, 20.0)]);
        assert_eq!(fx.value(&CcAction::Volume), Some(20.0));
        fx.sync_values(&[(CcAction::Volume, 80.0)]);
        assert!(fx.is_moving());
        fx.track(&CcAction::Volume, 30.0);
        fx.sync_values(&[(CcAction::Volume, 90.0)]);
        settle(|dt| fx.step(dt));
        assert!((fx.value(&CcAction::Volume).unwrap() - 30.0).abs() < 0.1);

        // Page swap snaps height at midpoint without morphing.
        let mut fx = CcFx::default();
        fx.stagger.start();
        let (old, h_main) = f.build(&CcUi::default());
        fx.swap.begin(old.cmds.clone());
        let (_, h_power) = f.build(&CcUi { page: CcPage::Power, ..Default::default() });
        assert!(fx.is_moving() && h_main != h_power);
        let (mut shown, mut snapped) = (h_main, false);
        settle(|dt| {
            let m = fx.step(dt);
            if !fx.swap.is_moving() || fx.swap.past_midpoint() {
                snapped |= shown != h_power;
                shown = h_power;
            } else {
                assert_eq!(shown, h_main, "no height morph");
            }
            m
        });
        assert!(snapped && !fx.is_moving() && shown == h_power);
    }

    #[test]
    fn popover_releases_content_frames_when_settled() {
        let t = std::sync::Arc::new(tokens());
        let f = rich();
        let mut p: Pop<CcAction> = Pop::new(pop::MSG_CC);
        p.show(aether_ui::Anchor::Point(200, 200));
        let (c, h) = f.build(&CcUi::default());
        p.present(&t, c, (WIDTH, h));
        let mut fx = CcFx::default();
        fx.stagger.start();
        p.set_frames(fx.is_moving());
        assert!(p.frames_on());
        settle(|dt| fx.step(dt));
        p.set_frames(fx.is_moving());
        assert!(!p.frames_on());
        p.hide();
        if let Some(hwnd) = p.hwnd() {
            for _ in 0..90 {
                let (wp, lp) = aether_ui::pacer::FrameInfo { dt: 1.0 / 60.0, hz: 60.0, frame: 1 }.pack();
                // SAFETY: same-thread message to our own popover window.
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        hwnd, aether_ui::pacer::WM_AETHER_FRAME,
                        Some(windows::Win32::Foundation::WPARAM(wp)),
                        Some(windows::Win32::Foundation::LPARAM(lp)),
                    );
                }
                let _ = p.inputs();
            }
        }
        assert!(!p.frames_on() && !p.is_visible());
        assert_zero_subscribers();
    }
}

#[test]
#[ignore = "read-only hardware census on a Windows desktop"]
fn native_device_census() {
    let m = aether_audio::AudioMixer::new().snapshot();
    let b = aether_system::brightness::list();
    println!("Outputs {} inputs {} brightness {} monitors {}",m.outputs.len(),m.inputs.len(),b.len(),crate::appbar::enumerate_info().len());
}
