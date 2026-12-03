//! Control Center popover: connectivity tiles, quiet modes, Screen Lens, sound, display, Now
//! Playing, a system summary and the power menu, opened from the bar's `StatusCluster`.
//!
//! A level-2 [`PopoverHost`] (344 DIP wide) built from borderless level-1 groups (`pill_bg`, r12)
//! and `aether-ui` widgets. Tiles, rows and groups the machine cannot use are hidden, never
//! disabled. Commands run off the UI thread through [`crate::worker::Shared::control_command`].
//!
//! [`pop`] holds the shared popover plumbing (message-only owner window, input in card DIPs,
//! bar-pill anchors) also used by the Today popover and the island's action popover.

use std::cell::RefCell;

use aether_types::{
    AudioFlow, AudioMixerSnapshot, ControlCenterSnapshot, ControlCommand, DesignTokens, HubTab, MediaCmd,
    PlaybackStatus, PowerAction, PowerCaps, RadioKind, RadioState, SystemSnapshot, WindowsQuiet,
};
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, ControlTile, ListRow, ListRowStyle, SectionHeader, Slider};

use self::pop::{Input, Pop};

/// Popover width in DIPs.
pub const WIDTH: f32 = 344.0;
const PAD: f32 = 16.0;
const GAP: f32 = 8.0;
const GROUP_GAP: f32 = 12.0;
const GROUP_R: f32 = 12.0;
const ROW_H: f32 = 44.0;
const ART: f32 = 64.0;
/// Inner width of the content column.
const IW: f32 = WIDTH - 2.0 * PAD;

const GLYPH_WIFI: &str = "\u{E701}";
const GLYPH_ETHERNET: &str = "\u{E839}";
const GLYPH_BLUETOOTH: &str = "\u{E702}";
const GLYPH_VPN: &str = "\u{E705}";
const GLYPH_LOCALSEND: &str = "\u{E8B7}";
const GLYPH_QUIET: &str = "\u{E708}";
const GLYPH_LENS: &str = "\u{E721}";
const GLYPH_SPEAKER: &str = "\u{E767}";
const GLYPH_MUTED: &str = "\u{E74F}";
const GLYPH_BRIGHTNESS: &str = "\u{E706}";
const GLYPH_PREV: &str = "\u{E892}";
const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_NEXT: &str = "\u{E893}";
const GLYPH_SETTINGS: &str = "\u{E713}";
const GLYPH_POWER: &str = "\u{E7E8}";
const GLYPH_MUSIC: &str = "\u{E8D6}";
const GLYPH_BATTERY: &str = "\u{E83F}";

/// Everything a click in the Control Center can do.
#[derive(Debug, Clone, PartialEq)]
pub enum CcAction {
    Radio(RadioKind, bool),
    Vpn(String),
    LocalSend,
    Quiet(bool),
    Lens,
    /// A fixed `ms-settings:` deep link.
    Open(&'static str),
    OutputPicker,
    Output(String),
    /// Master volume slider; the pointer x picks the value.
    Volume,
    Mute,
    ToggleMixer,
    SessionVolume(String),
    SessionMute(String),
    Brightness(Box<str>),
    Media(MediaCmd),
    Metrics,
    Settings,
    PowerMenu,
    Power(PowerAction),
    Confirm(PowerAction),
    CancelConfirm,
}

impl CcAction {
    /// Sliders act on press and follow the pointer while it is held.
    pub fn is_slider(&self) -> bool {
        matches!(self, Self::Volume | Self::SessionVolume(_) | Self::Brightness(_))
    }
}

/// Window-owned disclosure and drag state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CcUi {
    pub picker_open: bool,
    pub mixer_open: bool,
    pub power_open: bool,
    pub confirm: Option<PowerAction>,
    /// Slider being dragged and its live value (`0..=100`).
    pub drag: Option<(CcAction, f32)>,
}

/// Inputs of one Control Center frame.
pub struct CcView<'a> {
    pub cc: &'a ControlCenterSnapshot,
    pub mixer: &'a AudioMixerSnapshot,
    pub snap: &'a SystemSnapshot,
    pub ui: &'a CcUi,
    pub power: PowerCaps,
}

/// One connectivity / mode tile.
#[derive(Debug, Clone, PartialEq)]
pub struct TileSpec {
    pub icon: &'static str,
    pub label: &'static str,
    pub detail: Option<String>,
    pub on: bool,
    pub action: CcAction,
}

/// Tiles in display order; radios the machine lacks, VPNs that do not exist and LocalSend when it
/// is not installed are left out.
pub fn tiles(cc: &ControlCenterSnapshot) -> Vec<TileSpec> {
    let mut out = Vec::new();
    if let Some(w) = cc.wifi.as_ref().filter(|w| w.state != RadioState::Unavailable) {
        let on = w.state == RadioState::On;
        let detail = if on { w.detail.as_deref().map(str::to_owned).or_else(|| Some("Not connected".into())) } else { None };
        let action = if w.can_toggle { CcAction::Radio(RadioKind::WiFi, !on) } else { CcAction::Open("ms-settings:network-wifi") };
        out.push(TileSpec { icon: GLYPH_WIFI, label: "Wi-Fi", detail, on, action });
    }
    if cc.ethernet_connected {
        out.push(TileSpec {
            icon: GLYPH_ETHERNET,
            label: "Ethernet",
            detail: Some("Connected".into()),
            on: true,
            action: CcAction::Open("ms-settings:network-ethernet"),
        });
    }
    if let Some(b) = cc.bluetooth.as_ref().filter(|b| b.state != RadioState::Unavailable) {
        let on = b.state == RadioState::On;
        let detail = if on { b.detail.as_deref().map(str::to_owned) } else { None };
        let action = if b.can_toggle { CcAction::Radio(RadioKind::Bluetooth, !on) } else { CcAction::Open("ms-settings:bluetooth") };
        out.push(TileSpec { icon: GLYPH_BLUETOOTH, label: "Bluetooth", detail, on, action });
    }
    if let Some(v) = cc.vpns.iter().find(|v| v.connected).or_else(|| cc.vpns.first()) {
        out.push(TileSpec {
            icon: GLYPH_VPN,
            label: "VPN",
            detail: Some(if v.connected { v.name.clone() } else { "Off".into() }),
            on: v.connected,
            action: CcAction::Vpn(v.id.clone()),
        });
    }
    if cc.localsend_installed {
        out.push(TileSpec {
            icon: GLYPH_LOCALSEND,
            label: "LocalSend",
            detail: Some(if cc.localsend_receiving { "Receiving".into() } else { "Off".into() }),
            on: cc.localsend_receiving,
            action: CcAction::LocalSend,
        });
    }
    out.push(TileSpec {
        icon: GLYPH_QUIET,
        label: "Quiet",
        detail: None,
        on: cc.aether_quiet,
        action: CcAction::Quiet(!cc.aether_quiet),
    });
    out.push(TileSpec { icon: GLYPH_LENS, label: "Screen Lens", detail: Some("Copy text".into()), on: false, action: CcAction::Lens });
    out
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

fn header(c: &mut Canvas<CcAction>, y: f32, title: &str) -> f32 {
    let h = SectionHeader::height(&c.tokens);
    SectionHeader::new(title).draw(c, Rect::new(PAD, y, IW, h), None::<CcAction>);
    y + h
}

/// Slider value shown for `action`: the live drag value while it is held.
fn slider_value(ui: &CcUi, action: &CcAction, rest: f32) -> f32 {
    match &ui.drag {
        Some((a, v)) if a == action => *v,
        _ => rest,
    }
}

/// Builds the Control Center content in card-local DIPs; returns the canvas and its height.
pub fn build(v: &CcView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<CcAction>, f32) {
    let mut c: Canvas<CcAction> = Canvas::new(tokens.clone(), mouse);
    let mut y = PAD;
    y = connectivity(&mut c, v, y);
    y = sound(&mut c, v, y + GROUP_GAP);
    y = display(&mut c, v, y + GROUP_GAP);
    if v.cc.now_playing.is_some() {
        y = now_playing(&mut c, v, y + GROUP_GAP);
    }
    y = footer(&mut c, v, y + GROUP_GAP);
    if v.ui.power_open {
        y = power_menu(&mut c, v, y + GAP);
    }
    (c, (y + PAD).ceil())
}

fn connectivity(c: &mut Canvas<CcAction>, v: &CcView<'_>, mut y: f32) -> f32 {
    let list = tiles(v.cc);
    let (_, th) = ControlTile::size(&c.tokens);
    let tw = (IW - GAP) * 0.5;
    for (i, t) in list.iter().enumerate() {
        let r = Rect::new(PAD + (tw + GAP) * (i % 2) as f32, y + (th + GAP) * (i / 2) as f32, tw, th);
        let tile = ControlTile { detail: t.detail.as_deref(), ..ControlTile::new(t.icon, t.label, t.on) };
        tile.draw(c, r, Some(t.action.clone()));
    }
    y += (th + GAP) * list.len().div_ceil(2) as f32 - GAP;
    if v.cc.windows_quiet == WindowsQuiet::QuietTime {
        // Read-only: Windows owns its own Do not disturb; this only links to it.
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
    let y = header(c, y, "Sound");
    let audio = &v.snap.audio;
    let outputs: Vec<_> = v.mixer.outputs.iter().filter(|d| d.flow == AudioFlow::Render).collect();
    let sessions = &v.mixer.sessions;
    let mut rows = 2.0 + if sessions.is_empty() { 0.0 } else { 1.0 };
    if v.ui.picker_open {
        rows += outputs.len() as f32;
    }
    if v.ui.mixer_open {
        rows += sessions.len() as f32;
    }
    let g = Rect::new(PAD, y, IW, ROW_H * rows);
    group(c, g);
    let mut ry = y;
    let device = if audio.device_name.is_empty() { "Speakers" } else { audio.device_name.as_str() };
    let picker = outputs.len() > 1;
    let row = ListRow { label: device, icon: Some(GLYPH_SPEAKER), ..Default::default() };
    let chevron = if v.ui.picker_open { "⌃" } else { "⌄" };
    let style = ListRowStyle { value: picker.then_some(chevron), separator: true, ..Default::default() };
    row.draw(c, Rect::new(PAD, ry, IW, ROW_H), style, picker.then_some(CcAction::OutputPicker));
    ry += ROW_H;
    if v.ui.picker_open {
        for d in &outputs {
            let row = ListRow { label: &d.name, ..Default::default() };
            let style = ListRowStyle { selected: d.is_default, separator: true, ..Default::default() };
            row.draw(c, Rect::new(PAD, ry, IW, ROW_H), style, Some(CcAction::Output(d.id.clone())));
            ry += ROW_H;
        }
    }
    let glyph = if audio.muted { GLYPH_MUTED } else { GLYPH_SPEAKER };
    let ib = Rect::new(PAD + 6.0, ry + 6.0, 32.0, 32.0);
    icon_button(c, ib, glyph, CcAction::Mute);
    let value = slider_value(v.ui, &CcAction::Volume, f32::from(audio.volume_pct));
    let sr = Rect::new(ib.right() + GAP, ry + 8.0, PAD + IW - 12.0 - ib.right() - GAP, 28.0);
    Slider::new(value, 0.0, 100.0, 1.0, "%").draw(c, sr, Some(CcAction::Volume));
    ry += ROW_H;
    if !sessions.is_empty() {
        let label = format!("{} apps", sessions.len());
        let row = ListRow { label: "Mixer", ..Default::default() };
        let chevron = if v.ui.mixer_open { "⌃" } else { "⌄" };
        let style = ListRowStyle { value: Some(chevron), separator: v.ui.mixer_open, ..Default::default() };
        let out = row.draw(c, Rect::new(PAD, ry, IW, ROW_H), style, Some(CcAction::ToggleMixer));
        let muted = c.pal.muted;
        let count_w = 64.0;
        let count = Rect::new(out.hit.rect.right() - 12.0 - 24.0 - count_w, ry, count_w, ROW_H);
        c.text(count, label, FontRole::Small, muted, Align::Right);
        ry += ROW_H;
        if v.ui.mixer_open {
            for s in sessions {
                let name = if s.display_name.is_empty() { s.process_name.as_str() } else { s.display_name.as_str() };
                let ink = c.pal.text;
                c.text(Rect::new(PAD + 12.0, ry, 104.0, ROW_H), name, FontRole::Body, ink, Align::Left);
                let action = CcAction::SessionVolume(s.id.clone());
                let value = slider_value(v.ui, &action, f32::from(s.volume_pct));
                let ib = Rect::new(PAD + 122.0, ry + 6.0, 32.0, 32.0);
                icon_button(c, ib, if s.muted { GLYPH_MUTED } else { GLYPH_SPEAKER }, CcAction::SessionMute(s.id.clone()));
                let sr = Rect::new(ib.right() + 4.0, ry + 8.0, PAD + IW - 12.0 - ib.right() - 4.0, 28.0);
                Slider::new(value, 0.0, 100.0, 1.0, "%").draw(c, sr, Some(action));
                ry += ROW_H;
            }
        }
    }
    g.bottom()
}

fn display(c: &mut Canvas<CcAction>, v: &CcView<'_>, y: f32) -> f32 {
    let y = header(c, y, "Display");
    // Brightness rows exist only for displays that can actually change it.
    let n = v.cc.displays.len() as f32;
    let g = Rect::new(PAD, y, IW, ROW_H * (n + 1.0));
    group(c, g);
    let mut ry = y;
    let multi = v.cc.displays.len() > 1;
    for d in &v.cc.displays {
        let ink = c.pal.muted;
        c.text(Rect::new(PAD + 12.0, ry, 24.0, ROW_H), GLYPH_BRIGHTNESS, FontRole::Icon, ink, Align::Center);
        let mut x = PAD + 44.0;
        if multi {
            let text = c.pal.text;
            c.text(Rect::new(x, ry, 88.0, ROW_H), &*d.name, FontRole::Small, text, Align::Left);
            x += 92.0;
        }
        let action = CcAction::Brightness(d.monitor_key.clone());
        let value = slider_value(v.ui, &action, f32::from(d.pct));
        Slider::new(value, 0.0, 100.0, 1.0, "%").draw(c, Rect::new(x, ry + 8.0, PAD + IW - 12.0 - x, 28.0), Some(action));
        let sep = c.pal.border;
        c.line((PAD + 44.0, ry + ROW_H - 0.5), (PAD + IW, ry + ROW_H - 0.5), aether_types::ThemePalette::with_alpha(sep, 0x80), 1.0);
        ry += ROW_H;
    }
    let row = ListRow { label: "Night light", ..Default::default() };
    row.draw(c, Rect::new(PAD, ry, IW, ROW_H), ListRowStyle { value: Some("›"), ..Default::default() }, Some(CcAction::Open("ms-settings:nightlight")));
    g.bottom()
}

fn now_playing(c: &mut Canvas<CcAction>, v: &CcView<'_>, y: f32) -> f32 {
    let Some(np) = v.cc.now_playing.as_ref() else { return y };
    let g = Rect::new(PAD, y, IW, ART + 24.0);
    group(c, g);
    let art = Rect::new(PAD + 12.0, y + 12.0, ART, ART);
    let px = aether_audio::smtc::ART_PX;
    match np.art.as_ref().filter(|a| a.len() >= (px * px * 4) as usize) {
        Some(bgra) => {
            c.bitmap_rounded(art, 8.0, BitmapData { key: np.gen ^ 0xA27, width: px, height: px, bgra: bgra.clone() });
        }
        None => {
            let (fill, ink) = (c.pal.pill_hover, c.pal.muted);
            c.fill(art, 8.0, fill);
            c.text(art, GLYPH_MUSIC, FontRole::Icon, ink, Align::Center);
        }
    }
    let x = art.right() + 12.0;
    let buttons_w = 3.0 * 32.0 + 2.0 * 4.0;
    let tw = (PAD + IW - 12.0 - x).max(0.0);
    let (text, muted) = (c.pal.text, c.pal.muted);
    let title = if np.title.is_empty() { &*np.app } else { &*np.title };
    c.text(Rect::new(x, y + 12.0, tw, 20.0), title, FontRole::Body, text, Align::Left);
    let sub = if np.artist.is_empty() { &*np.app } else { &*np.artist };
    c.text(Rect::new(x, y + 32.0, tw, 18.0), sub, FontRole::Small, muted, Align::Left);
    let by = y + 12.0 + ART - 32.0;
    let mut bx = x;
    let playing = np.status == PlaybackStatus::Playing;
    use aether_types::media_caps::{NEXT, PLAY_PAUSE, PREV};
    for (cap, glyph, cmd) in [
        (PREV, GLYPH_PREV, MediaCmd::Prev),
        (PLAY_PAUSE, if playing { GLYPH_PAUSE } else { GLYPH_PLAY }, MediaCmd::PlayPause),
        (NEXT, GLYPH_NEXT, MediaCmd::Next),
    ] {
        if np.can(cap) {
            icon_button(c, Rect::new(bx, by, 32.0, 32.0), glyph, CcAction::Media(cmd));
        }
        bx += 36.0;
    }
    let _ = buttons_w;
    g.bottom()
}

fn footer(c: &mut Canvas<CcAction>, v: &CcView<'_>, y: f32) -> f32 {
    let s = v.snap;
    let h = 32.0;
    let parts = [("CPU", s.cpu.usage_pct), ("RAM", s.memory.usage_pct), ("GPU", s.gpu.load_pct)];
    let mut x = PAD;
    let summary_start = x;
    for (i, (name, pct)) in parts.iter().enumerate() {
        let text = format!("{name} {pct:.0}%");
        let w = text.chars().count() as f32 * c.tokens.small_size * 0.58 + 2.0;
        let ink = load_ink(c, *pct);
        c.text(Rect::new(x, y, w, h), text, FontRole::Small, ink, Align::Left);
        x += w;
        if i + 1 < parts.len() {
            let muted = c.pal.muted;
            c.text(Rect::new(x, y, 12.0, h), "·", FontRole::Small, muted, Align::Center);
            x += 12.0;
        }
    }
    c.hit(Rect::new(summary_start, y, x - summary_start, h), CcAction::Metrics);
    let power = Rect::new(PAD + IW - 32.0, y, 32.0, 32.0);
    let settings = Rect::new(power.x - 4.0 - 32.0, y, 32.0, 32.0);
    icon_button(c, power, GLYPH_POWER, CcAction::PowerMenu);
    icon_button(c, settings, GLYPH_SETTINGS, CcAction::Settings);
    if let Some(b) = v.cc.battery {
        let ink = if b.pct <= 10 && !b.plugged { c.pal.crit } else { c.pal.muted };
        let label = format!("{}%", b.pct);
        let bw = 52.0;
        let br = Rect::new(settings.x - 8.0 - bw, y, bw, h);
        c.text(Rect::new(br.x, y, 18.0, h), GLYPH_BATTERY, FontRole::Icon, ink, Align::Left);
        c.text(Rect::new(br.x + 20.0, y, bw - 20.0, h), label, FontRole::Small, ink, Align::Left);
    }
    y + h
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
        let row = ListRow { label, ..Default::default() };
        let style = ListRowStyle { separator: i + 1 < entries.len(), ..Default::default() };
        row.draw(c, Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H), style, Some(CcAction::Power(*a)));
    }
    g.bottom()
}

/// `0..=100` value of a slider of `action` at pointer `x`, given its hit rect.
fn slider_at(tokens: &DesignTokens, hit: Rect, x: f32) -> f32 {
    // The hit rect is the slider's track area (readout excluded); reuse the widget's geometry.
    let probe = Slider::new(0.0, 0.0, 100.0, 1.0, "%");
    let readout = probe.layout(tokens, Rect::new(0.0, 0.0, 1000.0, 28.0)).readout.w;
    let full = Rect::new(hit.x, hit.y, hit.w + readout, hit.h);
    probe.value_at(tokens, full, x).clamp(0.0, 100.0)
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<CcAction>>,
    ui: CcUi,
    /// Hit rect of the slider being dragged.
    drag_rect: Option<Rect>,
    /// Height of the last build.
    height: f32,
    /// Power actions this machine supports, read when the popover opens.
    power: PowerCaps,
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
    // Never over a focused game: it would steal the foreground.
    if crate::app::shared().game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::today::hide();
    let anchor = pop::bar_anchor(|a| *a == crate::bar_ui::STATUS_ACTION);
    let owner = pop::owner();
    let power = aether_system::power::caps();
    with_state(|s| {
        s.ui = CcUi::default();
        s.power = power;
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_CC)).show(anchor);
    });
    crate::app::shared().set_cc_open(true, owner.map(|h| (h.0 as isize, pop::MSG_CC_DATA)));
    render();
}

/// Closes it (display change, game focus, Esc).
pub fn hide() {
    let was = with_state(|s| {
        s.ui = CcUi::default();
        s.drag_rect = None;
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

pub fn is_open() -> bool {
    with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false)
}

/// v5.1 seam: toggles the Control Center under `anchor` on `page`.
#[allow(dead_code)] // TODO(seam): W2B anchors to `anchor.popover()` and opens `page`; W2A callers.
pub fn toggle_at(anchor: &crate::anchor::BarAnchor, page: aether_types::CcPage) {
    let _ = (anchor, page);
    toggle(false);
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

fn render() {
    let shared = crate::app::shared();
    let cc = shared.control.lock().clone();
    let mixer = shared.mixer.lock().clone();
    let snap = shared.snapshot.lock().clone();
    let tokens = pop::tokens();
    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        let view = CcView { cc: &cc, mixer: &mixer, snap: &snap, ui: &s.ui, power: s.power };
        let (canvas, h) = build(&view, &tokens, p.mouse);
        s.height = h;
        p.present(&tokens, canvas, (WIDTH, h));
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
            Input::Move(x, y) => {
                let changed = with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    if let (Some((a, v)), Some(r)) = (s.ui.drag.as_mut(), s.drag_rect) {
                        *v = slider_at(&tokens, r, x);
                        live_slider(a, *v);
                        return true;
                    }
                    before != p.hit_at_mouse().map(|(r, _)| r)
                });
                redraw |= changed.unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| s.pop.as_mut().map(|p| p.mouse.take().is_some()).unwrap_or(false)).unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    let Some((r, a)) = s.pop.as_ref().and_then(|p| p.hit_at((x, y))) else { return };
                    if a.is_slider() {
                        let v = slider_at(&tokens, r, x);
                        live_slider(&a, v);
                        s.ui.drag = Some((a, v));
                        s.drag_rect = Some(r);
                    }
                });
                redraw = true;
            }
            Input::Up(x, y) => {
                let action = with_state(|s| {
                    if let Some((a, v)) = s.ui.drag.take() {
                        s.drag_rect = None;
                        commit_slider(&a, v);
                        return None;
                    }
                    s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)
                })
                .flatten();
                if let Some(a) = action {
                    run.push(a);
                }
                redraw = true;
            }
            Input::Wheel(_) | Input::Key(_) => {}
        }
    }
    if dismissed {
        with_state(|s| {
            s.ui = CcUi::default();
            s.drag_rect = None;
        });
        crate::app::shared().set_cc_open(false, None);
        return;
    }
    for a in run {
        redraw |= activate(a);
    }
    if redraw && is_open() {
        render();
    }
}

/// Applies a slider value while it is dragged (volume follows live; brightness on release).
fn live_slider(action: &CcAction, v: f32) {
    let pct = v.round().clamp(0.0, 100.0) as u8;
    let shared = crate::app::shared();
    match action {
        CcAction::Volume => {
            if let Some(id) = default_output_id() {
                shared.set_volume(crate::worker::VolTarget::Device { id, flow: AudioFlow::Render }, pct);
            }
        }
        CcAction::SessionVolume(id) => shared.set_volume(crate::worker::VolTarget::Session(id.clone()), pct),
        _ => {}
    }
}

fn commit_slider(action: &CcAction, v: f32) {
    live_slider(action, v);
    if let CcAction::Brightness(key) = action {
        crate::app::shared().control_command(ControlCommand::SetBrightness { monitor_key: key.clone(), pct: v.round() as u8 });
    }
}

fn default_output_id() -> Option<String> {
    let mixer = crate::app::shared().mixer.lock().clone();
    mixer.outputs.iter().find(|d| d.is_default && d.flow == AudioFlow::Render).map(|d| d.id.clone())
}

/// Runs a click; returns whether the popover needs a redraw (it may also have closed).
fn activate(a: CcAction) -> bool {
    let shared = crate::app::shared();
    let ui = |f: &dyn Fn(&mut CcUi)| {
        with_state(|s| f(&mut s.ui));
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
        CcAction::LocalSend => {
            let exe = crate::app::config().localsend_exe.clone();
            shared.run_shell(move || aether_connectivity::launch_localsend(&exe).map(|_| "LocalSend opened".into()));
        }
        CcAction::Lens => {
            hide();
            crate::app::launch_lens("--lens");
            return false;
        }
        CcAction::OutputPicker => return ui(&|u| u.picker_open = !u.picker_open),
        CcAction::Output(id) => {
            crate::app::switch_audio(id, false);
            return ui(&|u| u.picker_open = false);
        }
        CcAction::Mute => crate::app::toggle_mute(),
        CcAction::SessionMute(id) => crate::app::toggle_mute_of(crate::worker::VolTarget::Session(id)),
        CcAction::ToggleMixer => return ui(&|u| u.mixer_open = !u.mixer_open),
        CcAction::Media(cmd) => shared.control_command(ControlCommand::Media(cmd)),
        CcAction::Metrics => {
            hide();
            crate::hub_window::show(HubTab::Metrics);
            return false;
        }
        CcAction::Settings => {
            hide();
            crate::settings_window::open();
            return false;
        }
        CcAction::PowerMenu => {
            return ui(&|u| {
                u.power_open = !u.power_open;
                u.confirm = None;
            })
        }
        CcAction::Power(p) if p.needs_confirm() => return ui(&|u| u.confirm = Some(p)),
        CcAction::Power(p) | CcAction::Confirm(p) => {
            hide();
            shared.run_shell(move || aether_system::power::execute(p).map(|_| aether_system::power::label(p).to_string()));
            return false;
        }
        CcAction::CancelConfirm => return ui(&|u| u.confirm = None),
        CcAction::Volume | CcAction::SessionVolume(_) | CcAction::Brightness(_) => {}
    }
    true
}

/// Shared popover plumbing: a message-only owner window receiving every popover's input
/// notifications on the bar thread, input mapped to card-local DIPs, and bar-pill anchors.
pub(crate) mod pop {
    use std::cell::Cell;

    use aether_types::DesignTokens;
    use aether_ui::gfx::Gfx;
    use aether_ui::scene::{Canvas, Rect};
    use aether_ui::{Anchor, OverlayEvent, PopoverHost};
    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_TIMER, WNDCLASSW,
    };

    use crate::bar_ui::HitAction;

    pub const MSG_CC: u32 = WM_APP + 0x100;
    pub const MSG_CC_DATA: u32 = WM_APP + 0x101;
    pub const MSG_TODAY: u32 = WM_APP + 0x102;
    pub const MSG_ISLAND: u32 = WM_APP + 0x103;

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
        Some(hwnd)
    }

    extern "system" fn owner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            MSG_CC => super::pump(),
            MSG_CC_DATA => super::data_changed(),
            MSG_TODAY => crate::today::pump(),
            MSG_ISLAND => crate::island::pump_popover(),
            WM_TIMER if wp.0 == crate::today::TICK_TIMER => crate::today::tick(),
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
        Leave,
        Wheel(i32),
        Key(u16),
        /// Closed by blur, Esc or a click outside the card.
        Dismissed,
    }

    /// Converts a raw (card-local physical pixel) popover event; `None` for motion bookkeeping.
    pub fn map_event(ev: OverlayEvent, scale: f32) -> Option<Input> {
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
            OverlayEvent::MouseLeave => Input::Leave,
            OverlayEvent::Wheel(d) => Input::Wheel(d),
            OverlayEvent::Key(k) => Input::Key(k),
            OverlayEvent::Dismiss => Input::Dismissed,
            OverlayEvent::Frame | OverlayEvent::TransitDone => return None,
        })
    }

    /// One popover: host window, its own software D2D core, and the last frame's hit targets.
    pub struct Pop<A> {
        host: PopoverHost,
        gfx: Option<Gfx>,
        /// Pointer in card-local DIPs.
        pub mouse: Option<(f32, f32)>,
        hits: Vec<(Rect, A)>,
        scale: f32,
        msg: u32,
        wired: bool,
    }

    impl<A: Clone> Pop<A> {
        pub fn new(msg: u32) -> Self {
            Self { host: PopoverHost::default(), gfx: None, mouse: None, hits: Vec::new(), scale: 1.0, msg, wired: false }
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

        /// Draws `canvas` (`size` DIPs) on the level-2 card and keeps its hit targets.
        pub fn present(&mut self, tokens: &DesignTokens, canvas: Canvas<A>, size: (f32, f32)) {
            if self.gfx.is_none() {
                self.gfx = Gfx::new().ok();
            }
            let Some(gfx) = self.gfx.as_ref() else { return };
            if self.host.present(gfx, tokens, &canvas, size).is_err() {
                self.gfx = None;
                return;
            }
            if let Some(r) = self.host.card_rect() {
                let w = (r.right - r.left) as f32;
                if w > 0.0 && size.0 > 0.0 {
                    self.scale = w / size.0;
                }
            }
            self.hits = canvas.hits;
        }

        /// Drains queued input in card-local DIPs.
        pub fn inputs(&mut self) -> Vec<Input> {
            let scale = self.scale;
            self.host.pump().into_iter().filter_map(|ev| map_event(ev, scale)).collect()
        }

        /// Topmost hit target at `p`.
        pub fn hit_at(&self, p: (f32, f32)) -> Option<(Rect, A)> {
            self.hits.iter().rev().find(|(r, _)| r.contains(p)).cloned()
        }

        pub fn hit_at_mouse(&self) -> Option<(Rect, A)> {
            self.mouse.and_then(|p| self.hit_at(p))
        }
    }

    pub fn tokens() -> DesignTokens {
        DesignTokens::from_config(&crate::app::config())
    }

    /// Below the first bar pill matching `pred`, else below the bar's right end.
    pub fn bar_anchor(pred: impl Fn(&HitAction) -> bool) -> Anchor {
        crate::app::with_app(|a| {
            let b = a.bar.rect;
            let s = a.bar.monitor.scale();
            match a.bar.hits.iter().find(|(_, h)| pred(h)) {
                Some((r, _)) => Anchor::Below(RECT {
                    left: b.left + (r.x * s).round() as i32,
                    top: b.top + (r.y * s).round() as i32,
                    right: b.left + (r.right() * s).round() as i32,
                    bottom: b.top + (r.bottom() * s).round() as i32,
                }),
                None => Anchor::Below(RECT { left: b.right - 2, top: b.top, right: b.right, bottom: b.bottom }),
            }
        })
        .unwrap_or(Anchor::Point(0, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{
        AudioDeviceItem, AudioSessionItem, BatteryState, BrightnessBackend, Config, DisplayBrightness, NowPlaying, RadioTile,
        VpnSummary,
    };
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn texts(c: &Canvas<CcAction>) -> Vec<String> {
        c.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(text.to_string()) } else { None }).collect()
    }

    fn has(c: &Canvas<CcAction>, a: &CcAction) -> bool {
        c.hits.iter().any(|(_, h)| h == a)
    }

    fn radio(kind: RadioKind, state: RadioState) -> RadioTile {
        RadioTile { kind, state, can_toggle: true, detail: Some("Home".into()), signal: Some(80) }
    }

    fn assert_clean(c: &Canvas<CcAction>, h: f32) {
        for cmd in &c.cmds {
            match cmd {
                Cmd::FillRect { rect, radius, .. } | Cmd::StrokeRect { rect, radius, .. } | Cmd::BitmapRounded { rect, radius, .. } => {
                    assert!(*radius <= 0.4 * rect.w.min(rect.h) + 1e-3, "circle-free: {cmd:?}");
                }
                _ => {}
            }
            if let Cmd::Text { text, .. } = cmd {
                // Acronyms (CPU, VPN, OBS) are fine; ALL-CAPS words and kickers are not.
                for w in text.split_whitespace() {
                    let letters: Vec<char> = w.chars().filter(|c| c.is_alphabetic()).collect();
                    assert!(letters.len() < 5 || letters.iter().any(|c| c.is_lowercase()), "sentence case: {text}");
                }
            }
        }
        // Glyph-level outlines (slider handle) are fine; a group-sized border is not.
        let strokes: Vec<_> =
            c.cmds.iter().filter(|c| matches!(c, Cmd::StrokeRect { rect, .. } if rect.w.max(rect.h) > 24.0)).collect();
        assert!(strokes.is_empty(), "borderless groups: {strokes:?}");
        for (r, a) in &c.hits {
            assert!(r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01, "{a:?} {r:?}");
        }
    }

    fn build_with(cc: &ControlCenterSnapshot, mixer: &AudioMixerSnapshot, ui: &CcUi) -> (Canvas<CcAction>, f32) {
        let snap = SystemSnapshot::default();
        build(&CcView { cc, mixer, snap: &snap, ui, power: PowerCaps { sleep: true, hibernate: false } }, &tokens(), None)
    }

    #[test]
    fn absent_hardware_hides_its_tiles_and_rows() {
        let bare = ControlCenterSnapshot::default();
        let labels: Vec<_> = tiles(&bare).iter().map(|t| t.label).collect();
        assert_eq!(labels, ["Quiet", "Screen Lens"], "no radios, VPN or LocalSend");
        let (c, h) = build_with(&bare, &AudioMixerSnapshot::default(), &CcUi::default());
        let t = texts(&c);
        for gone in ["Wi-Fi", "Bluetooth", "VPN", "LocalSend", "Ethernet", "Mixer"] {
            assert!(!t.iter().any(|x| x == gone), "{gone}: {t:?}");
        }
        assert!(!c.hits.iter().any(|(_, a)| matches!(a, CcAction::Brightness(_))), "no brightness without displays");
        assert!(!c.hits.iter().any(|(_, a)| matches!(a, CcAction::Media(_))), "no Now Playing without a session");
        assert!(!t.iter().any(|x| x.ends_with('%') && x.len() <= 4 && x != "0%"), "no battery on desktops: {t:?}");
        assert!(!t.iter().any(|x| x.contains("Do not disturb")));
        assert!(t.iter().any(|x| x == "Night light"));
        assert_clean(&c, h);
    }

    #[test]
    fn present_hardware_shows_tiles_rows_and_controls() {
        let cc = ControlCenterSnapshot {
            wifi: Some(radio(RadioKind::WiFi, RadioState::On)),
            bluetooth: Some(radio(RadioKind::Bluetooth, RadioState::Off)),
            vpns: vec![VpnSummary { id: "w".into(), name: "Work".into(), connected: true }],
            localsend_installed: true,
            windows_quiet: WindowsQuiet::QuietTime,
            displays: vec![DisplayBrightness { monitor_key: "m1".into(), name: "Built-in".into(), pct: 40, backend: BrightnessBackend::Wmi }],
            now_playing: Some(NowPlaying {
                app: "Spotify".into(),
                title: "Song".into(),
                artist: "Band".into(),
                status: PlaybackStatus::Playing,
                caps: 0b111,
                art: Some(vec![0u8; 64 * 64 * 4].into()),
                gen: 3,
            }),
            battery: Some(BatteryState { pct: 84, charging: false, plugged: false }),
            ..Default::default()
        };
        let mixer = AudioMixerSnapshot {
            outputs: vec![
                AudioDeviceItem { id: "a".into(), name: "Speakers".into(), is_default: true, ..Default::default() },
                AudioDeviceItem { id: "b".into(), name: "Headset".into(), ..Default::default() },
            ],
            sessions: vec![AudioSessionItem { id: "s".into(), display_name: "Browser".into(), volume_pct: 50, ..Default::default() }],
            ..Default::default()
        };
        let labels: Vec<_> = tiles(&cc).iter().map(|t| t.label).collect();
        assert_eq!(labels, ["Wi-Fi", "Bluetooth", "VPN", "LocalSend", "Quiet", "Screen Lens"]);
        let ui = CcUi { picker_open: true, mixer_open: true, ..Default::default() };
        let (c, h) = build_with(&cc, &mixer, &ui);
        let t = texts(&c);
        for want in ["Wi-Fi", "Home", "Work", "Windows: Do not disturb on", "Song", "Band", "84%", "Headset", "Browser", "Mixer"] {
            assert!(t.iter().any(|x| x == want), "{want}: {t:?}");
        }
        for a in [
            CcAction::Radio(RadioKind::WiFi, false),
            CcAction::Radio(RadioKind::Bluetooth, true),
            CcAction::Vpn("w".into()),
            CcAction::Brightness("m1".into()),
            CcAction::Media(MediaCmd::PlayPause),
            CcAction::Output("b".into()),
            CcAction::SessionVolume("s".into()),
            CcAction::Open("ms-settings:notifications"),
            CcAction::Open("ms-settings:nightlight"),
            CcAction::Metrics,
            CcAction::Settings,
            CcAction::PowerMenu,
        ] {
            assert!(has(&c, &a), "{a:?}");
        }
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::BitmapRounded { rect, .. } if rect.w == ART && rect.h == ART)));
        assert_clean(&c, h);
    }

    #[test]
    fn power_menu_confirms_destructive_actions() {
        let cc = ControlCenterSnapshot::default();
        let mixer = AudioMixerSnapshot::default();
        let (c, _) = build_with(&cc, &mixer, &CcUi { power_open: true, ..Default::default() });
        let t = texts(&c);
        for want in ["Lock", "Sleep", "Sign out…", "Restart…", "Shut down…"] {
            assert!(t.iter().any(|x| x == want), "{want}: {t:?}");
        }
        assert!(!t.iter().any(|x| x == "Hibernate"), "unsupported actions are hidden");
        let ui = CcUi { power_open: true, confirm: Some(PowerAction::Shutdown), ..Default::default() };
        let (c, h) = build_with(&cc, &mixer, &ui);
        assert!(has(&c, &CcAction::Confirm(PowerAction::Shutdown)) && has(&c, &CcAction::CancelConfirm));
        assert!(texts(&c).iter().any(|x| x == "Shut down now?"));
        assert_clean(&c, h);
    }

    #[test]
    fn load_summary_is_muted_until_it_needs_attention() {
        let cc = ControlCenterSnapshot::default();
        let mut snap = SystemSnapshot::default();
        snap.cpu.usage_pct = 40.0;
        snap.memory.usage_pct = 91.0;
        let ui = CcUi::default();
        let (c, _) = build(&CcView { cc: &cc, mixer: &AudioMixerSnapshot::default(), snap: &snap, ui: &ui, power: PowerCaps::default() }, &tokens(), None);
        let color = |want: &str| c.cmds.iter().find_map(|k| match k {
            Cmd::Text { text, color, .. } if &**text == want => Some(*color),
            _ => None,
        });
        assert_eq!(color("CPU 40%"), Some(c.pal.muted));
        assert_eq!(color("RAM 91%"), Some(c.pal.warn));
    }

    #[test]
    fn slider_drag_value_tracks_the_pointer_and_events_map_to_dips() {
        let t = tokens();
        let s = Slider::new(0.0, 0.0, 100.0, 1.0, "%");
        let rect = Rect::new(10.0, 0.0, 300.0, 28.0);
        let l = s.layout(&t, rect);
        assert!(slider_at(&t, l.hit, l.track.x) < 1.0);
        assert!(slider_at(&t, l.hit, l.track.right()) > 99.0);
        let ui = CcUi { drag: Some((CcAction::Volume, 30.0)), ..Default::default() };
        assert_eq!(slider_value(&ui, &CcAction::Volume, 80.0), 30.0);
        assert_eq!(slider_value(&ui, &CcAction::SessionVolume("x".into()), 80.0), 80.0);
        use aether_ui::OverlayEvent;
        assert_eq!(pop::map_event(OverlayEvent::LeftDown(30, 60), 1.5), Some(Input::Down(20.0, 40.0)));
        assert_eq!(pop::map_event(OverlayEvent::Frame, 1.0), None);
        assert_eq!(pop::map_event(OverlayEvent::Dismiss, 1.0), Some(Input::Dismissed));
    }
}
