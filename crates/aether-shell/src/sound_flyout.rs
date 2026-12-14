//! Dedicated Sound & Media popover anchored below the top bar's Sound (`91%`) pill.
//!
//! Answers what clicking Sound should immediately show:
//! 1. **Now Playing** (when media is active): 64×64 aspect-preserved album art (`BitmapCover`),
//!    wrapped title + artist with zero overlap, and Prev / Play-Pause / Next controls.
//! 2. **Output & Master Volume**: real default output device name (expandable picker when >1
//!    outputs exist), mute toggle, smooth master volume slider, and live VU peak meter.
//! 3. **App Volumes** (always visible immediately, never hidden behind "More"): every active audio
//!    session with full app name, live VU meter, mute toggle, and wide slider.
//! 4. **Microphone** (when a capture device is present): real default input name, expandable
//!    picker when >1 inputs exist, mute toggle, slider, and live input peak meter.

use std::cell::RefCell;

use aether_types::{
    AudioFlow, AudioMixerSnapshot, ControlCenterSnapshot, ControlCommand, DesignTokens, MediaCmd, PlaybackStatus,
    SystemSnapshot, ThemePalette,
};
use aether_ui::motion::ValueSpring;
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::widgets::{focus_ring, Button, ButtonStyle, ListRow, ListRowStyle, SectionHeader, Slider};

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 368.0;
const PAD: f32 = 16.0;
const IW: f32 = WIDTH - 2.0 * PAD;
const GAP: f32 = 8.0;
const GROUP_GAP: f32 = 16.0;
const GROUP_R: f32 = 12.0;
const ROW_H: f32 = 44.0;
const SESSION_H: f32 = 58.0;
const ART: f32 = 64.0;

const GLYPH_SPEAKER: &str = "\u{E767}";
const GLYPH_MUTED: &str = "\u{E74F}";
const GLYPH_MIC: &str = "\u{E720}";
const GLYPH_MIC_OFF: &str = "\u{EC54}";
const GLYPH_MUSIC: &str = "\u{E8D6}";
const GLYPH_PREV: &str = "\u{E892}";
const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_NEXT: &str = "\u{E893}";

#[derive(Debug, Clone, PartialEq)]
pub enum SoundAction {
    Media(MediaCmd),
    ToggleOutputPicker,
    Output(String),
    MasterMute,
    MasterVolume,
    SessionMute(String),
    SessionVolume(String),
    ToggleInputPicker,
    Input(String),
    InputMute(bool),
    InputVolume,
}

impl SoundAction {
    pub fn is_slider(&self) -> bool {
        matches!(self, Self::MasterVolume | Self::SessionVolume(_) | Self::InputVolume)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SoundUi {
    pub outputs_open: bool,
    pub inputs_open: bool,
    pub drag: Option<(SoundAction, f32)>,
    pub scroll: f32,
    pub focused: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct SoundFx {
    pub values: Vec<(SoundAction, ValueSpring)>,
    animate: bool,
}

impl SoundFx {
    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        for (_, s) in &mut self.values {
            s.set_animate(on);
        }
    }

    pub fn value(&self, a: &SoundAction) -> Option<f32> {
        self.values.iter().find(|(k, _)| k == a).map(|(_, s)| s.drawn())
    }

    pub fn sync_values(&mut self, rests: &[(SoundAction, f32)]) {
        for (a, v) in rests {
            match self.values.iter_mut().find(|(k, _)| k == a) {
                Some((_, s)) => s.set_external(*v),
                None => {
                    let mut s = ValueSpring::new(*v);
                    s.set_animate(self.animate);
                    self.values.push((a.clone(), s));
                }
            }
        }
        self.values.retain(|(k, _)| rests.iter().any(|(a, _)| a == k));
    }

    pub fn track(&mut self, a: &SoundAction, v: f32) {
        match self.values.iter_mut().find(|(k, _)| k == a) {
            Some((_, s)) => s.track(v),
            None => {
                let mut s = ValueSpring::new(v);
                s.set_animate(self.animate);
                s.track(v);
                self.values.push((a.clone(), s));
            }
        }
    }

    pub fn end_track(&mut self) {
        for (_, s) in &mut self.values {
            s.end_track();
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let mut m = false;
        for (_, s) in &mut self.values {
            m |= s.step(dt);
        }
        m
    }

    pub fn is_moving(&self) -> bool {
        self.values.iter().any(|(_, s)| s.is_moving())
    }
}

pub struct SoundView<'a> {
    pub cc: &'a ControlCenterSnapshot,
    pub mixer: &'a AudioMixerSnapshot,
    pub snap: &'a SystemSnapshot,
    pub ui: &'a SoundUi,
    pub fx: &'a SoundFx,
}

/// Real default output name: prefers the live Core Audio endpoint name over `"Default Output"`.
pub fn active_output_name<'a>(mixer: &'a AudioMixerSnapshot, snap: &'a SystemSnapshot) -> &'a str {
    if let Some(d) = mixer.outputs.iter().find(|d| d.is_default && d.flow == AudioFlow::Render && !d.name.is_empty()) {
        return d.name.as_str();
    }
    if !mixer.default_output.device_name.is_empty() && mixer.default_output.device_name != "Default Output" {
        return mixer.default_output.device_name.as_str();
    }
    if !snap.audio.device_name.is_empty() && snap.audio.device_name != "Default Output" {
        return snap.audio.device_name.as_str();
    }
    "Speakers"
}

fn slider_value(v: &SoundView<'_>, action: &SoundAction, rest: f32) -> f32 {
    match &v.ui.drag {
        Some((a, x)) if a == action => v.fx.value(action).unwrap_or(*x),
        _ => v.fx.value(action).unwrap_or(rest),
    }
}

fn slider_rests(mixer: &AudioMixerSnapshot, snap: &SystemSnapshot) -> Vec<(SoundAction, f32)> {
    let mut out = vec![(SoundAction::MasterVolume, f32::from(snap.audio.volume_pct))];
    if let Some(d) = mixer.inputs.iter().find(|d| d.is_default) {
        out.push((SoundAction::InputVolume, f32::from(d.volume_pct)));
    }
    for s in &mixer.sessions {
        out.push((SoundAction::SessionVolume(s.id.clone()), f32::from(s.volume_pct)));
    }
    out
}

fn draw_vu(c: &mut Canvas<SoundAction>, rect: Rect, peak: f32) {
    let p = c.pal;
    let level = peak.clamp(0.0, 1.0);
    c.fill(rect, 1.0, ThemePalette::with_alpha(p.border, 0x55));
    if level > 0.01 {
        let color = if level >= 0.92 {
            p.crit
        } else if level >= 0.78 {
            p.warn
        } else {
            p.accent
        };
        let fw = (rect.w * level).max(3.0).min(rect.w);
        c.fill(Rect::new(rect.x, rect.y, fw, rect.h), 1.0, color);
    }
}

fn icon_button(c: &mut Canvas<SoundAction>, rect: Rect, glyph: &str, action: SoundAction) {
    Button::new("", ButtonStyle::Ghost).icon(glyph).draw(c, rect, Some(action));
}

fn clean_session_name(display: &str, process: &str) -> String {
    let raw = if !display.trim().is_empty() { display.trim() } else { process.trim() };
    let stripped = raw.strip_suffix(".exe").or_else(|| raw.strip_suffix(".EXE")).unwrap_or(raw);
    if stripped.is_empty() { "App".into() } else { stripped.to_string() }
}

/// Builds the Sound & Media popover canvas in card-local DIPs; returns `(canvas, total_height)`.
pub fn build(v: &SoundView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<SoundAction>, f32) {
    let mut c: Canvas<SoundAction> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let muted_card = p.readable_muted(p.pill_bg);
    let mut y = PAD - v.ui.scroll;
    let mut focus_idx = 0usize;

    let mut draw_focus = |c: &mut Canvas<SoundAction>, r: Rect, radius: f32| {
        let idx = focus_idx;
        focus_idx += 1;
        if v.ui.focused == Some(idx) {
            focus_ring(c, r.inset(1.0, 1.0), radius, p.accent);
        }
    };

    // 1. Now Playing card (top, when a media session is active).
    if let Some(np) = v.cc.now_playing.as_ref() {
        let card_h = 104.0;
        let g = Rect::new(PAD, y, IW, card_h);
        c.fill(g, GROUP_R, p.pill_bg);

        let art = Rect::new(PAD + 12.0, y + (card_h - ART) * 0.5, ART, ART);
        let px = aether_audio::smtc::ART_PX;
        match np.art.as_ref().filter(|a| a.len() >= (px * px * 4) as usize) {
            Some(bgra) => {
                c.bitmap_cover(art, 8.0, BitmapData { key: np.gen ^ 0xA27, width: px, height: px, bgra: bgra.clone() });
            }
            None => {
                c.fill(art, 8.0, p.pill_hover);
                c.text(art, GLYPH_MUSIC, FontRole::Icon, muted_card, Align::Center);
            }
        }
        let tx = art.right() + 12.0;
        let tw = (PAD + IW - 12.0 - tx).max(0.0);
        let title = if np.title.is_empty() { &*np.app } else { &*np.title };
        let sub = match (np.artist.is_empty(), np.app.is_empty()) {
            (false, false) if !np.artist.eq_ignore_ascii_case(&np.app) => format!("{} · {}", np.artist, np.app),
            (false, _) => np.artist.to_string(),
            (true, false) => np.app.to_string(),
            (true, true) => String::new(),
        };
        // Two-line wrapped title, clean 1-line subtitle, and dedicated transport row with zero overlap.
        c.text_wrap(Rect::new(tx, y + 10.0, tw, 34.0), title, FontRole::BodyBold, p.text, Align::Left);
        if !sub.is_empty() {
            c.text(Rect::new(tx, y + 46.0, tw, 16.0), sub, FontRole::Small, muted_card, Align::Left);
        }
        let by = y + card_h - 36.0;
        let mut bx = tx;
        let playing = np.status == PlaybackStatus::Playing;
        use aether_types::media_caps::{NEXT, PLAY_PAUSE, PREV};
        for (cap, glyph, cmd) in [
            (PREV, GLYPH_PREV, MediaCmd::Prev),
            (PLAY_PAUSE, if playing { GLYPH_PAUSE } else { GLYPH_PLAY }, MediaCmd::PlayPause),
            (NEXT, GLYPH_NEXT, MediaCmd::Next),
        ] {
            if np.can(cap) {
                let br = Rect::new(bx, by, 32.0, 28.0);
                icon_button(&mut c, br, glyph, SoundAction::Media(cmd));
                draw_focus(&mut c, br, 8.0);
                bx += 36.0;
            }
        }
        y = g.bottom() + GROUP_GAP;
    }

    // 2. Output & Master Volume.
    let outputs: Vec<_> = v.mixer.outputs.iter().filter(|d| d.flow == AudioFlow::Render).collect();
    let multi_out = outputs.len() > 1;
    let hh = SectionHeader::height(tokens);
    let out_action = multi_out.then_some((if v.ui.outputs_open { "Done" } else { "Switch" }, SoundAction::ToggleOutputPicker));
    match out_action {
        Some((lbl, act)) => {
            SectionHeader { title: "Output", action: Some(lbl) }.draw(&mut c, Rect::new(PAD, y, IW, hh), Some(act));
        }
        None => {
            SectionHeader::new("Output").draw(&mut c, Rect::new(PAD, y, IW, hh), None::<SoundAction>);
        }
    }
    y += hh;

    let out_rows = if v.ui.outputs_open && multi_out { outputs.len() } else { 1 };
    let master_h = 52.0;
    let out_card_h = ROW_H * out_rows as f32 + master_h;
    let g_out = Rect::new(PAD, y, IW, out_card_h);
    c.fill(g_out, GROUP_R, p.pill_bg);
    let mut ry = y;

    if v.ui.outputs_open && multi_out {
        for d in &outputs {
            let r = Rect::new(PAD, ry, IW, ROW_H);
            let row = ListRow { label: &d.name, icon: Some(GLYPH_SPEAKER), ..Default::default() };
            let style = ListRowStyle { selected: d.is_default, separator: true, ..Default::default() };
            row.draw(&mut c, r, style, Some(SoundAction::Output(d.id.clone())));
            draw_focus(&mut c, r, 8.0);
            ry += ROW_H;
        }
    } else {
        let r = Rect::new(PAD, ry, IW, ROW_H);
        let dev_name = active_output_name(v.mixer, v.snap);
        let row = ListRow { label: dev_name, icon: Some(GLYPH_SPEAKER), ..Default::default() };
        let style = ListRowStyle { value: multi_out.then_some("›"), separator: true, ..Default::default() };
        row.draw(&mut c, r, style, multi_out.then_some(SoundAction::ToggleOutputPicker));
        if multi_out {
            draw_focus(&mut c, r, 8.0);
        }
        ry += ROW_H;
    }

    // Master mute + volume slider + VU bar.
    let audio = &v.snap.audio;
    let ib = Rect::new(PAD + 8.0, ry + 6.0, 32.0, 32.0);
    icon_button(&mut c, ib, if audio.muted { GLYPH_MUTED } else { GLYPH_SPEAKER }, SoundAction::MasterMute);
    let master_val = slider_value(v, &SoundAction::MasterVolume, f32::from(audio.volume_pct));
    let sr = Rect::new(ib.right() + GAP, ry + 8.0, PAD + IW - 12.0 - ib.right() - GAP, 28.0);
    Slider::new(master_val, 0.0, 100.0, 1.0, "%").draw(&mut c, sr, Some(SoundAction::MasterVolume));
    let master_peak = v.mixer.outputs.iter().find(|d| d.is_default).map_or(0.0, |d| d.peak);
    draw_vu(&mut c, Rect::new(sr.x, ry + 42.0, (sr.w - 44.0).max(40.0), 3.0), if audio.muted { 0.0 } else { master_peak });
    draw_focus(&mut c, Rect::new(PAD, ry, IW, master_h), 8.0);
    y = g_out.bottom() + GROUP_GAP;

    // 3. App Volumes (immediately visible, full-width app name + wide slider).
    SectionHeader::new("App volumes").draw(&mut c, Rect::new(PAD, y, IW, hh), None::<SoundAction>);
    y += hh;

    if v.mixer.sessions.is_empty() {
        let g = Rect::new(PAD, y, IW, ROW_H);
        c.fill(g, GROUP_R, p.pill_bg);
        c.text(Rect::new(PAD + 12.0, y, IW - 24.0, ROW_H), "No apps playing audio", FontRole::Body, muted_card, Align::Left);
        y = g.bottom();
    } else {
        let g = Rect::new(PAD, y, IW, SESSION_H * v.mixer.sessions.len() as f32);
        c.fill(g, GROUP_R, p.pill_bg);
        let mut sy = y;
        for (i, s) in v.mixer.sessions.iter().enumerate() {
            let row_r = Rect::new(PAD, sy, IW, SESSION_H);
            let name = clean_session_name(&s.display_name, &s.process_name);
            let peak_w = 56.0;
            c.text(
                Rect::new(PAD + 12.0, sy + 6.0, IW - 24.0 - peak_w - 8.0, 18.0),
                name,
                FontRole::Body,
                if s.muted { muted_card } else { p.text },
                Align::Left,
            );
            draw_vu(&mut c, Rect::new(PAD + IW - 12.0 - peak_w, sy + 14.0, peak_w, 3.0), if s.muted { 0.0 } else { s.peak });

            let mbtn = Rect::new(PAD + 8.0, sy + 24.0, 28.0, 28.0);
            icon_button(&mut c, mbtn, if s.muted { GLYPH_MUTED } else { GLYPH_SPEAKER }, SoundAction::SessionMute(s.id.clone()));
            let action = SoundAction::SessionVolume(s.id.clone());
            let val = slider_value(v, &action, f32::from(s.volume_pct));
            let ssr = Rect::new(mbtn.right() + 6.0, sy + 24.0, PAD + IW - 12.0 - mbtn.right() - 6.0, 28.0);
            Slider::new(val, 0.0, 100.0, 1.0, "%").draw(&mut c, ssr, Some(action));
            draw_focus(&mut c, row_r, 8.0);

            if i + 1 < v.mixer.sessions.len() {
                let sep = ThemePalette::with_alpha(p.border, 0x80);
                c.line((PAD + 12.0, sy + SESSION_H - 0.5), (PAD + IW, sy + SESSION_H - 0.5), sep, 1.0);
            }
            sy += SESSION_H;
        }
        y = g.bottom();
    }

    // 4. Microphone / Input (when present).
    let inputs: Vec<_> = v.mixer.inputs.iter().filter(|d| d.flow == AudioFlow::Capture).collect();
    if let Some(def) = inputs.iter().find(|d| d.is_default) {
        y += GROUP_GAP;
        let multi_in = inputs.len() > 1;
        let in_action = multi_in.then_some((if v.ui.inputs_open { "Done" } else { "Switch" }, SoundAction::ToggleInputPicker));
        match in_action {
            Some((lbl, act)) => {
                SectionHeader { title: "Microphone", action: Some(lbl) }.draw(&mut c, Rect::new(PAD, y, IW, hh), Some(act));
            }
            None => {
                SectionHeader::new("Microphone").draw(&mut c, Rect::new(PAD, y, IW, hh), None::<SoundAction>);
            }
        }
        y += hh;

        let in_rows = if v.ui.inputs_open && multi_in { inputs.len() } else { 1 };
        let g_in = Rect::new(PAD, y, IW, ROW_H * in_rows as f32 + master_h);
        c.fill(g_in, GROUP_R, p.pill_bg);
        let mut iy = y;
        if v.ui.inputs_open && multi_in {
            for d in &inputs {
                let r = Rect::new(PAD, iy, IW, ROW_H);
                let row = ListRow { label: &d.name, icon: Some(GLYPH_MIC), ..Default::default() };
                let style = ListRowStyle { selected: d.is_default, separator: true, ..Default::default() };
                row.draw(&mut c, r, style, Some(SoundAction::Input(d.id.clone())));
                draw_focus(&mut c, r, 8.0);
                iy += ROW_H;
            }
        } else {
            let r = Rect::new(PAD, iy, IW, ROW_H);
            let row = ListRow { label: &def.name, icon: Some(GLYPH_MIC), ..Default::default() };
            let style = ListRowStyle { value: multi_in.then_some("›"), separator: true, ..Default::default() };
            row.draw(&mut c, r, style, multi_in.then_some(SoundAction::ToggleInputPicker));
            if multi_in {
                draw_focus(&mut c, r, 8.0);
            }
            iy += ROW_H;
        }
        let mbtn = Rect::new(PAD + 8.0, iy + 6.0, 32.0, 32.0);
        icon_button(&mut c, mbtn, if def.muted { GLYPH_MIC_OFF } else { GLYPH_MIC }, SoundAction::InputMute(!def.muted));
        let in_val = slider_value(v, &SoundAction::InputVolume, f32::from(def.volume_pct));
        let isr = Rect::new(mbtn.right() + GAP, iy + 8.0, PAD + IW - 12.0 - mbtn.right() - GAP, 28.0);
        Slider::new(in_val, 0.0, 100.0, 1.0, "%").draw(&mut c, isr, Some(SoundAction::InputVolume));
        draw_vu(&mut c, Rect::new(isr.x, iy + 42.0, (isr.w - 44.0).max(40.0), 3.0), if def.muted { 0.0 } else { def.peak });
        draw_focus(&mut c, Rect::new(PAD, iy, IW, master_h), 8.0);
        y = g_in.bottom();
    }

    (c, (y + v.ui.scroll + PAD).ceil())
}

fn slider_at(tokens: &DesignTokens, hit: Rect, x: f32) -> f32 {
    let probe = Slider::new(0.0, 0.0, 100.0, 1.0, "%");
    let readout = probe.layout(tokens, Rect::new(0.0, 0.0, 1000.0, 28.0)).readout.w;
    let full = Rect::new(hit.x, hit.y, hit.w + readout, hit.h);
    probe.value_at(tokens, full, x).clamp(0.0, 100.0)
}

/// Ordered focus targets matching the `draw_focus` sequence in [`build`].
fn focus_targets(cc: &ControlCenterSnapshot, mixer: &AudioMixerSnapshot, ui: &SoundUi) -> Vec<SoundAction> {
    let mut out = Vec::new();
    if let Some(np) = cc.now_playing.as_ref() {
        use aether_types::media_caps::{NEXT, PLAY_PAUSE, PREV};
        for (cap, cmd) in [(PREV, MediaCmd::Prev), (PLAY_PAUSE, MediaCmd::PlayPause), (NEXT, MediaCmd::Next)] {
            if np.can(cap) {
                out.push(SoundAction::Media(cmd));
            }
        }
    }
    let outputs: Vec<_> = mixer.outputs.iter().filter(|d| d.flow == AudioFlow::Render).collect();
    if outputs.len() > 1 {
        if ui.outputs_open {
            for d in &outputs {
                out.push(SoundAction::Output(d.id.clone()));
            }
        } else {
            out.push(SoundAction::ToggleOutputPicker);
        }
    }
    out.push(SoundAction::MasterVolume);
    for s in &mixer.sessions {
        out.push(SoundAction::SessionVolume(s.id.clone()));
    }
    let inputs: Vec<_> = mixer.inputs.iter().filter(|d| d.flow == AudioFlow::Capture).collect();
    if inputs.iter().any(|d| d.is_default) {
        if inputs.len() > 1 {
            if ui.inputs_open {
                for d in &inputs {
                    out.push(SoundAction::Input(d.id.clone()));
                }
            } else {
                out.push(SoundAction::ToggleInputPicker);
            }
        }
        out.push(SoundAction::InputVolume);
    }
    out
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<SoundAction>>,
    ui: SoundUi,
    fx: SoundFx,
    drag_rect: Option<Rect>,
    content_h: f32,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

pub fn is_open() -> bool {
    with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false)
}

pub fn toggle() {
    if is_open() {
        hide();
        return;
    }
    let anchor = pop::bar_anchor(|a| *a == crate::bar_ui::HitAction::Sound);
    open_at(anchor);
}

pub fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        hide();
        return;
    }
    open_at(anchor.popover());
}

fn open_at(anchor: aether_ui::Anchor) {
    let shared = crate::app::shared();
    if shared.game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::control_center::hide();
    crate::keyboard_flyout::hide();
    crate::today::hide();
    crate::quick_captures::hide();
    crate::background_apps::hide();
    crate::gaming_flyout::hide();
    crate::ai_flyout::hide();

    let animate = crate::app::animations();
    with_state(|s| {
        s.ui = SoundUi::default();
        s.fx = SoundFx::default();
        s.fx.set_animate(animate);
        s.drag_rect = None;
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_SOUND)).show(anchor);
    });
    shared.set_sound_open(true);
    render();
}

pub fn hide() {
    let was = with_state(|s| {
        s.ui = SoundUi::default();
        s.drag_rect = None;
        s.fx.end_track();
        s.pop.as_mut().is_some_and(|p| {
            let v = p.is_visible();
            p.set_frames(false);
            p.hide();
            v
        })
    });
    if was == Some(true) {
        crate::app::shared().set_sound_open(false);
    }
}

/// Drops popover UI state before OLE / COM teardown on process exit.
pub fn teardown() {
    with_state(|s| *s = State::default());
}

pub fn refresh() {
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
        s.fx.sync_values(&slider_rests(&mixer, &snap));
        let max_h = p.max_height_dip().unwrap_or(620.0).max(240.0);
        let view = SoundView { cc: &cc, mixer: &mixer, snap: &snap, ui: &s.ui, fx: &s.fx };
        let (canvas, total_h) = build(&view, &tokens, p.mouse);
        s.content_h = total_h;
        let max_scroll = (total_h - max_h).max(0.0);
        if s.ui.scroll > max_scroll {
            s.ui.scroll = max_scroll;
            let view = SoundView { cc: &cc, mixer: &mixer, snap: &snap, ui: &s.ui, fx: &s.fx };
            let (canvas, _) = build(&view, &tokens, p.mouse);
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        } else {
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        }
        p.set_frames(s.fx.is_moving());
    });
}

fn default_output_id() -> Option<String> {
    let mixer = crate::app::shared().mixer.lock().clone();
    mixer.outputs.iter().find(|d| d.is_default && d.flow == AudioFlow::Render).map(|d| d.id.clone())
}

fn apply_slider(action: &SoundAction, v: f32) {
    let pct = v.round().clamp(0.0, 100.0) as u8;
    let shared = crate::app::shared();
    match action {
        SoundAction::MasterVolume => {
            if let Some(id) = default_output_id() {
                shared.set_volume(crate::worker::VolTarget::Device { id, flow: AudioFlow::Render }, pct);
            } else {
                let _ = aether_system::set_volume(pct);
            }
        }
        SoundAction::InputVolume => shared.control_command(ControlCommand::InputVolume(pct)),
        SoundAction::SessionVolume(id) => shared.set_volume(crate::worker::VolTarget::Session(id.clone()), pct),
        _ => {}
    }
}

fn activate(a: SoundAction) -> bool {
    let shared = crate::app::shared();
    match a {
        SoundAction::Media(cmd) => shared.control_command(ControlCommand::Media(cmd)),
        SoundAction::ToggleOutputPicker => {
            with_state(|s| s.ui.outputs_open = !s.ui.outputs_open);
        }
        SoundAction::ToggleInputPicker => {
            with_state(|s| s.ui.inputs_open = !s.ui.inputs_open);
        }
        SoundAction::Output(id) => {
            crate::app::switch_audio(id, false);
            with_state(|s| s.ui.outputs_open = false);
        }
        SoundAction::Input(id) => {
            shared.control_command(ControlCommand::SetDefaultInput(id.into()));
            with_state(|s| s.ui.inputs_open = false);
        }
        SoundAction::MasterMute => crate::app::toggle_mute(),
        SoundAction::InputMute(want) => shared.control_command(ControlCommand::InputMute(want)),
        SoundAction::SessionMute(id) => crate::app::toggle_mute_of(crate::worker::VolTarget::Session(id)),
        SoundAction::MasterVolume | SoundAction::SessionVolume(_) | SoundAction::InputVolume => {}
    }
    true
}

pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let tokens = pop::tokens();
    let mut redraw = false;
    let mut run = Vec::new();
    for ev in inputs {
        match ev {
            Input::Dismissed => {
                with_state(|s| {
                    s.ui = SoundUi::default();
                    s.drag_rect = None;
                    s.fx.end_track();
                    if let Some(p) = s.pop.as_mut() {
                        p.set_frames(false);
                    }
                });
                crate::app::shared().set_sound_open(false);
                return;
            }
            Input::Frame(dt) => {
                let moving = with_state(|s| s.fx.step(dt)).unwrap_or(false);
                redraw = true;
                if !moving {
                    with_state(|s| s.pop.as_mut().map(|p| p.set_frames(false)));
                }
            }
            Input::Move(x, y) => {
                redraw |= with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    if let (Some((a, v)), Some(r)) = (s.ui.drag.as_mut(), s.drag_rect) {
                        *v = slider_at(&tokens, r, x);
                        apply_slider(a, *v);
                        let (a, v) = (a.clone(), *v);
                        s.fx.track(&a, v);
                        return true;
                    }
                    before != p.hit_at_mouse().map(|(r, _)| r)
                })
                .unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some())).unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    let Some((r, a)) = s.pop.as_ref().and_then(|p| p.hit_at((x, y))) else { return };
                    if a.is_slider() {
                        let v = slider_at(&tokens, r, x);
                        apply_slider(&a, v);
                        s.fx.track(&a, v);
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
                        s.fx.end_track();
                        apply_slider(&a, v);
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
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(620.0);
                    let max_scroll = (s.content_h - max_h).max(0.0);
                    if max_scroll <= 0.0 {
                        return false;
                    }
                    let next = (s.ui.scroll - (delta as f32 / 120.0) * ROW_H).clamp(0.0, max_scroll);
                    let changed = (next - s.ui.scroll).abs() > 0.5;
                    s.ui.scroll = next;
                    changed
                })
                .unwrap_or(false);
            }
            Input::Key(vk) => {
                const VK_UP: u16 = 0x26;
                const VK_DOWN: u16 = 0x28;
                const VK_LEFT: u16 = 0x25;
                const VK_RIGHT: u16 = 0x27;
                const VK_RETURN: u16 = 0x0D;
                const VK_SPACE: u16 = 0x20;
                const VK_M: u16 = 0x4D;
                let shared = crate::app::shared();
                let cc = shared.control.lock().clone();
                let mixer = shared.mixer.lock().clone();
                let snap = shared.snapshot.lock().clone();
                match vk {
                    VK_UP | VK_DOWN => {
                        redraw |= with_state(|s| {
                            let targets = focus_targets(&cc, &mixer, &s.ui);
                            if targets.is_empty() {
                                return false;
                            }
                            let n = targets.len();
                            s.ui.focused = Some(match (s.ui.focused, vk == VK_UP) {
                                (None, false) => 0,
                                (None, true) => n - 1,
                                (Some(i), false) => (i + 1) % n,
                                (Some(i), true) => (i + n - 1) % n,
                            });
                            true
                        })
                        .unwrap_or(false);
                    }
                    VK_LEFT | VK_RIGHT => {
                        let step = if vk == VK_RIGHT { 5.0 } else { -5.0 };
                        with_state(|s| {
                            let targets = focus_targets(&cc, &mixer, &s.ui);
                            let Some(act) = s.ui.focused.and_then(|i| targets.get(i)).cloned() else { return };
                            if !act.is_slider() {
                                return;
                            }
                            let cur = match &act {
                                SoundAction::MasterVolume => f32::from(snap.audio.volume_pct),
                                SoundAction::InputVolume => mixer.inputs.iter().find(|d| d.is_default).map_or(0.0, |d| f32::from(d.volume_pct)),
                                SoundAction::SessionVolume(id) => mixer.sessions.iter().find(|x| &x.id == id).map_or(0.0, |x| f32::from(x.volume_pct)),
                                _ => return,
                            };
                            let next = (cur + step).clamp(0.0, 100.0);
                            apply_slider(&act, next);
                            s.fx.track(&act, next);
                            s.fx.end_track();
                        });
                        redraw = true;
                    }
                    VK_M | VK_RETURN | VK_SPACE => {
                        if let Some(act) = with_state(|s| {
                            let targets = focus_targets(&cc, &mixer, &s.ui);
                            let target = s.ui.focused.and_then(|i| targets.get(i)).cloned()?;
                            match target {
                                SoundAction::MasterVolume => Some(SoundAction::MasterMute),
                                SoundAction::SessionVolume(id) => Some(SoundAction::SessionMute(id)),
                                SoundAction::InputVolume => {
                                    let muted = mixer.inputs.iter().find(|d| d.is_default).is_some_and(|d| d.muted);
                                    Some(SoundAction::InputMute(!muted))
                                }
                                other if vk != VK_M => Some(other),
                                _ => None,
                            }
                        })
                        .flatten()
                        {
                            run.push(act);
                        }
                        redraw = true;
                    }
                    _ => {}
                }
            }
            Input::RightUp(..) | Input::Back => {}
        }
    }
    for a in run {
        redraw |= activate(a);
    }
    let moving = with_state(|s| s.fx.is_moving()).unwrap_or(false);
    if (redraw || moving) && is_open() {
        render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_center::pop::test_util::assert_clamped;
    use aether_types::{AudioDeviceItem, AudioSessionItem, Config, NowPlaying};
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn texts(c: &Canvas<SoundAction>) -> Vec<String> {
        c.cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Text { text, .. } | Cmd::TextWrap { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn shows_now_playing_real_device_name_and_immediate_app_volumes() {
        let cc = ControlCenterSnapshot {
            now_playing: Some(NowPlaying {
                app: "Spotify".into(),
                title: "A Very Long Track Title That Wraps Cleanly".into(),
                artist: "Artist".into(),
                status: PlaybackStatus::Playing,
                caps: 0b111,
                art: Some(vec![0u8; 64 * 64 * 4].into()),
                gen: 1,
            }),
            ..Default::default()
        };
        let mixer = AudioMixerSnapshot {
            outputs: vec![
                AudioDeviceItem { id: "out1".into(), name: "Headphones (DAC)".into(), flow: AudioFlow::Render, is_default: true, peak: 0.4, ..Default::default() },
                AudioDeviceItem { id: "out2".into(), name: "HDMI Monitor".into(), flow: AudioFlow::Render, ..Default::default() },
            ],
            inputs: vec![AudioDeviceItem {
                id: "in1".into(),
                name: "USB Condenser".into(),
                flow: AudioFlow::Capture,
                is_default: true,
                volume_pct: 80,
                peak: 0.2,
                ..Default::default()
            }],
            sessions: vec![
                AudioSessionItem { id: "s1".into(), display_name: "Firefox".into(), process_name: "firefox.exe".into(), volume_pct: 65, peak: 0.5, ..Default::default() },
                AudioSessionItem { id: "s2".into(), display_name: "".into(), process_name: "Discord.exe".into(), volume_pct: 90, ..Default::default() },
            ],
            ..Default::default()
        };
        let mut snap = SystemSnapshot::default();
        snap.audio.device_name = "Default Output".into();
        snap.audio.volume_pct = 75;

        let ui = SoundUi::default();
        let fx = SoundFx::default();
        let v = SoundView { cc: &cc, mixer: &mixer, snap: &snap, ui: &ui, fx: &fx };
        let (c, h) = build(&v, &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "Headphones (DAC)"), "shows real device name, not Default Output: {t:?}");
        assert!(!t.iter().any(|x| x == "Default Output"));
        assert!(t.iter().any(|x| x == "Firefox") && t.iter().any(|x| x == "Discord"));
        assert!(t.iter().any(|x| x == "USB Condenser"));
        assert!(c.hits.iter().any(|(_, a)| *a == SoundAction::MasterVolume));
        assert!(c.hits.iter().any(|(_, a)| *a == SoundAction::SessionVolume("s1".into())));
        assert!(c.hits.iter().any(|(_, a)| *a == SoundAction::Media(MediaCmd::PlayPause)));
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::BitmapCover { .. })), "uses aspect-preserving cover art");
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }
}
