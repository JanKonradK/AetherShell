//! Launcher scene building, results/answer/detail/preview/confirm rendering.

use super::*;

#[cfg(test)]
pub(crate) const SEARCH_AURA_RECT: Rect = Rect::new(10.0, 8.0, WIDTH - 20.0, SEARCH_H - 16.0);

/// Aura commands tested in isolation; runtime launcher stays calm (no decorative glows).
#[cfg(test)]
pub(super) fn aura_cmds(tokens: &DesignTokens, frame: AuraFrame, search: AuraFrame) -> Vec<UiCmd> {
    if frame.intensity <= 0.0 && search.intensity <= 0.0 {
        return Vec::new();
    }
    let mut c: aether_ui::scene::Canvas<()> = aether_ui::scene::Canvas::new(tokens.clone(), None);
    let ui = |r: Rect| UiRect::new(r.x, r.y, r.w, r.h);
    let s = SEARCH_AURA_RECT;
    aether_ui::widgets::draw_luminous_aura(&mut c, ui(s), clamp_radius(tokens.pill_radius, s), search, search.bloom > 0.0);
    let root = Rect::new(0.0, 0.0, WIDTH, HEIGHT).inset(1.5, 1.5);
    aether_ui::widgets::draw_luminous_aura(&mut c, ui(root), clamp_radius(tokens.window_radius - 1.5, root), frame, frame.bloom > 0.0);
    c.cmds
}

pub(super) fn clamp_radius(radius: f32, r: Rect) -> f32 {
    radius.min(0.4 * r.w.min(r.h)).max(0.0)
}

/// Window fill: opaque except for Glass.
pub(super) fn root_fill(pal: &ThemePalette, t: &DesignTokens) -> u32 {
    if t.surface_style == SurfaceStyle::Glass {
        pal.panel_bg
    } else {
        pal.panel_bg | 0xFF
    }
}

/// Paints the window surface over `r`: wallpaper glass, or [`root_fill`].
pub(super) fn fill_root<A>(c: &mut Canvas<A>, r: Rect, radius: f32, t: &DesignTokens) {
    let color = root_fill(&c.pal, t);
    if aether_ui::frost::wanted(t) {
        c.push(Cmd::Frost { rect: r, radius, fallback: color });
    } else {
        c.fill(r, radius, color);
    }
}

/// Outgoing body of a mode switch.
#[derive(Debug, Clone, Copy)]
pub struct FadeView<'a> {
    pub old: &'a [Cmd],
    pub out_alpha: f32,
    pub in_alpha: f32,
    pub in_offset: f32,
}

/// Pure view input for rendering and unit-testing the launcher layout without Win32 state.
pub struct LauncherView<'a> {
    pub cfg: &'a Config,
    pub mode: LauncherMode,
    pub tab: AppsTab,
    pub query: &'a str,
    pub cursor: usize,
    pub selection: Option<(usize, usize)>,
    pub caret_on: bool,
    pub scroll_x: f32,
    pub clip_mode: bool,
    pub items: &'a [LauncherItem],
    pub answer: Option<&'a LauncherAnswer>,
    /// `items` are final for `query`.
    pub fresh: bool,
    pub selected: usize,
    /// Pixel scroll of the scrolling view (results or A–Z).
    pub scroll: f32,
    /// Selection pill in view space; `None` draws none.
    pub pill: Option<Rect>,
    pub idle: &'a [IdleEntry],
    pub idle_selected: usize,
    /// Widget row above the deck; `None` draws the plain deck.
    pub widgets: Option<WidgetsView<'a>>,
    pub pins: &'a [PinTile],
    pub recents: &'a [RecentTile],
    pub grid_sel: usize,
    /// Pin being dragged and the slot it would land in.
    pub drag: Option<(usize, usize)>,
    pub az: &'a [CatalogApp],
    pub az_layout: &'a AzLayout,
    pub az_sel: usize,
    pub glance: Option<&'a Glance>,
    pub locked: bool,
    pub confirm: Option<&'a LauncherItem>,
    pub toast: Option<(&'a str, bool)>,
    /// Windows user name for the footer.
    pub user: &'a str,
    pub measure: &'a dyn Fn(&str, Font) -> f32,
    pub measure_prefix: &'a dyn Fn(&str, usize, Font) -> f32,
    pub tokens: &'a DesignTokens,
    pub icons: &'a IconMap,
    pub live: &'a LiveControl,
    /// One device pixel in DIPs.
    pub hair: f32,
    pub fade: Option<FadeView<'a>>,
    /// Pin tile motion (hover lift, press); `None` draws them at rest.
    pub tiles: Option<&'a apps::TileFx>,
    /// Raised segment rect while it glides; `None` = at the active tab.
    pub segment: Option<Rect>,
    /// Every OS replacement is off: the footer offers "Desktop: Companion ›".
    pub companion: bool,
}

impl LauncherView<'_> {
    pub(super) fn view(&self) -> View {
        view_of(self.mode, self.tab, self.query, self.clip_mode)
    }
}

/// Current OS value behind a Direct Control action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LiveControl {
    #[default]
    Unknown,
    Scroll(u32),
    Speed(u32),
    Precision(bool),
    DarkTheme(bool),
    /// Active rate and the supported ones, highest first.
    Refresh { current: u32, rates: Vec<u32> },
}

/// Reads (never writes) the state `action` would change.
pub(super) fn read_live(action: &LauncherAction) -> LiveControl {
    match action {
        LauncherAction::AdjustMouseScroll(_) => LiveControl::Scroll(aether_system::get_wheel_scroll_lines()),
        LauncherAction::AdjustMouseSpeed(_) => LiveControl::Speed(aether_system::get_mouse_speed()),
        LauncherAction::ToggleEnhancePointerPrecision => {
            LiveControl::Precision(aether_system::get_enhance_pointer_precision())
        }
        LauncherAction::ToggleWindowsTheme => LiveControl::DarkTheme(aether_system::is_windows_dark_mode()),
        LauncherAction::SetDisplayRefresh { device, .. } => {
            let device = (!device.is_empty()).then_some(device.as_str());
            let mut rates = aether_system::list_refresh_rates(device);
            rates.reverse();
            LiveControl::Refresh { current: aether_system::current_refresh_hz(device), rates }
        }
        _ => LiveControl::Unknown,
    }
}

pub fn shell_owned(action: &LauncherAction) -> bool {
    if let LauncherAction::OpenSystemSetting(uri) = action {
        return crate::settings_window::system_page(uri).is_some();
    }
    matches!(
        action,
        LauncherAction::OpenHub(_)
            | LauncherAction::ReloadConfig
            | LauncherAction::OpenConfig
            | LauncherAction::RunDebloat
            | LauncherAction::OpenTerminal { .. }
            | LauncherAction::OpenFileManager { .. }
            | LauncherAction::StartEverything
            | LauncherAction::VpnToggle(_)
            | LauncherAction::LaunchLocalSend
            | LauncherAction::RefreshAiUsage
            | LauncherAction::SwitchAudioOutput(_)
            | LauncherAction::ToggleWinKey
            | LauncherAction::LensCapture
            | LauncherAction::LensColorPick
            | LauncherAction::DisplaySettings
            | LauncherAction::OpenSettings
            | LauncherAction::ManageWidgets
            | LauncherAction::ToggleDock
            | LauncherAction::FocusWindow(_)
    )
}

/// Last two folders of a path, never the drive.
pub(super) fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split(['\\', '/']).filter(|s| !s.is_empty() && !s.ends_with(':')).collect();
    match &parts[parts.len().saturating_sub(2)..] {
        [] => String::new(),
        tail => format!("…\\{}", tail.join("\\")),
    }
}

/// Muted text after a row's title: nothing for apps, a shortened folder for files.
pub fn display_subtitle(item: &LauncherItem) -> String {
    match item.category {
        LauncherCategory::App => String::new(),
        LauncherCategory::File | LauncherCategory::Folder => short_path(&item.subtitle),
        _ if looks_like_path(&item.subtitle) => short_path(&item.subtitle),
        _ => item.subtitle.clone(),
    }
}

/// Verb of the primary menu row.
pub(super) fn primary_verb(action: &LauncherAction) -> &'static str {
    use LauncherAction as A;
    match action {
        A::FocusWindow(_) => "Switch to",
        A::CopyText(_) => "Copy",
        A::KillProcess(_) => "End process",
        A::RunCommand(cmd) if aether_launcher::GameCommand::parse(cmd).is_some() => "Open",
        A::RunCommand(_) | A::RunDebloat => "Run",
        A::AdjustMouseScroll(_) | A::AdjustMouseSpeed(_) | A::SetDisplayRefresh { .. } => "Apply",
        A::ToggleEnhancePointerPrecision
        | A::ToggleWindowsTheme
        | A::ToggleDock
        | A::ToggleWinKey
        | A::VpnToggle(_) => "Toggle",
        _ => "Open",
    }
}

/// Greedy wrap of `text` into at most `max_lines` lines of `width`; the last one is ellipsized.
pub(super) fn wrap(text: &str, font: Font, width: f32, max_lines: usize, measure: &dyn Fn(&str, Font) -> f32) -> Vec<String> {
    /// Characters considered per line, which bounds the measuring work.
    const WINDOW: usize = 160;
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let mut lines = Vec::new();
    let mut at = 0;
    while at < chars.len() && lines.len() < max_lines {
        let rest = &chars[at..chars.len().min(at + WINDOW)];
        let fits = |n: usize| measure(&rest[..n].iter().collect::<String>(), font) <= width;
        let (mut lo, mut hi) = (1, rest.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let last_line = lines.len() + 1 == max_lines;
        let more = at + lo < chars.len();
        if more && last_line {
            let keep = lo.saturating_sub(1).max(1);
            lines.push(rest[..keep].iter().collect::<String>().trim_end().to_string() + "…");
            break;
        }
        // Break at a space; scripts without spaces break anywhere.
        let end = if more && chars[at + lo] != ' ' {
            rest[..lo].iter().rposition(|c| *c == ' ').filter(|i| *i > 0).unwrap_or(lo)
        } else {
            lo
        };
        lines.push(rest[..end].iter().collect::<String>().trim_end().to_string());
        at += end;
        while chars.get(at) == Some(&' ') {
            at += 1;
        }
    }
    lines
}

pub(super) fn hairline(pal: &ThemePalette) -> u32 {
    ThemePalette::with_alpha(pal.border, 0x80)
}

/// `color` (RGBA) with its alpha scaled by `a`.
pub(super) fn fade_color(color: u32, a: f32) -> u32 {
    let alpha = ((color & 0xFF) as f32 * a.clamp(0.0, 1.0)).round() as u32;
    (color & !0xFF) | alpha
}

/// `cmds` at opacity `a`. Bitmaps (no per-command opacity) show only past the midpoint.
pub(super) fn faded(cmds: &[Cmd], a: f32) -> Vec<Cmd> {
    let mut out = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        let mut cmd = cmd.clone();
        match &mut cmd {
            Cmd::Fill { color, .. } | Cmd::Stroke { color, .. } | Cmd::Text { color, .. } | Cmd::Line { color, .. } => {
                *color = fade_color(*color, a);
            }
            Cmd::Spark { color, fill, .. } => {
                *color = fade_color(*color, a);
                *fill = fade_color(*fill, a);
            }
            Cmd::VuMeter { .. } | Cmd::Bitmap { .. } | Cmd::BitmapRounded { .. } if a < 0.5 => continue,
            _ => {}
        }
        out.push(cmd);
    }
    out
}

/// Rectangle of ordinary deck entry `idx`, below `row` when it is visible.
pub(super) fn deck_rect(entries: &[IdleEntry], idx: usize, row: Option<&Row>) -> Rect {
    match row {
        Some(row) => lw::shifted_entry_rect(entries, idx, WIDTH, row.extra),
        None => start_deck::entry_rect(entries, idx, WIDTH),
    }
}

/// Content-space selection target of the current view (`None`: nothing highlighted by the pill).
pub(super) fn content_pill(v: &LauncherView<'_>) -> Option<Rect> {
    match v.view() {
        View::Deck => match &v.widgets {
            Some(WidgetsView { row, selected: Some(id), .. }) => row.rect_of(*id),
            w => (!v.idle.is_empty()).then(|| deck_rect(v.idle, v.idle_selected, w.as_ref().map(|w| w.row))),
        },
        View::Pinned => (v.grid_sel < v.pins.len() + v.recents.len()).then(|| apps::grid_rect(v.grid_sel, v.pins.len())),
        View::AllApps => {
            let list = all_apps::list_rect();
            let cell = v.az_layout.cell_rect(v.az_sel)?;
            Some(Rect::new(cell.x, list.y + cell.y, cell.w, cell.h))
        }
        View::Results => {
            let base = base_of(v.answer);
            if v.selected < base || v.items.is_empty() {
                return None;
            }
            let list = results_rect(v.answer, detail_of(v).is_some());
            let top = spotlight::layout(v.items, base).row_top(v.selected)?;
            Some(Rect::new(list.x, list.y + top, list.w, ROW_H))
        }
    }
}

/// Viewport and content height of the scrolling view.
pub(super) fn scroll_frame(v: &LauncherView<'_>) -> Option<(Rect, f32)> {
    match v.view() {
        View::Results if !v.items.is_empty() => {
            let list = results_rect(v.answer, detail_of(v).is_some());
            Some((list, spotlight::layout(v.items, base_of(v.answer)).height))
        }
        View::AllApps => Some((all_apps::list_rect(), v.az_layout.height)),
        _ => None,
    }
}

/// Builds the full launcher display list (`720 × 560`) and returns `(Canvas, text_rect)`.
#[cfg(test)]
pub fn build(v: &LauncherView<'_>, mouse: Option<(f32, f32)>) -> (Canvas<LaunchHit>, Rect) {
    let (c, text_rect, _) = build_full(v, mouse);
    (c, text_rect)
}

/// [`build`] plus the un-faded body commands (kept for a later mode switch).
pub(super) fn build_full(v: &LauncherView<'_>, mouse: Option<(f32, f32)>) -> (Canvas<LaunchHit>, Rect, Vec<Cmd>) {
    let t = v.tokens;
    let mut c: Canvas<LaunchHit> = token_canvas(v.cfg, t, mouse);
    let pal = c.pal;

    // Level 0: one flat fill, no stroke at rest; the shadow separates it from the desktop.
    let root = Rect::new(0.0, 0.0, WIDTH, HEIGHT);
    fill_root(&mut c, root, clamp_radius(t.window_radius, root), t);

    let text_rect = draw_search_bar(&mut c, v);
    c.fill(Rect::new(0.0, SEARCH_H, WIDTH, v.hair), 0.0, hairline(&pal));

    let start = c.cmds.len();
    match v.view() {
        View::Deck => {
            let deck = StartDeckView {
                tokens: t,
                icons: v.icons,
                entries: v.idle,
                selected: v.idle_selected,
                highlight: v.pill,
            };
            match &v.widgets {
                Some(w) => {
                    widgets::draw(&mut c, v, w);
                    // One selection at a time: a selected widget leaves every entry plain.
                    let selected = if w.selected.is_some() { usize::MAX } else { deck.selected };
                    build_into_shifted(&mut c, &StartDeckView { selected, ..deck }, WIDTH, w.row.extra, LaunchHit::Idle);
                }
                None => build_into(&mut c, &deck, WIDTH, LaunchHit::Idle),
            }
        }
        View::Pinned => {
            draw_segments(&mut c, v);
            apps::draw(&mut c, v);
        }
        View::AllApps => {
            draw_segments(&mut c, v);
            all_apps::draw(&mut c, v);
        }
        View::Results if v.items.is_empty() => draw_no_results(&mut c, v),
        View::Results => draw_results(&mut c, v),
    }
    let body: Vec<Cmd> = c.cmds[start..].to_vec();
    if let Some(f) = &v.fade {
        // Fade-through: the old body fades out, the new one fades in rising into place
        // (translate only, rounded to whole DIPs).
        c.cmds.truncate(start);
        c.cmds.extend(faded(f.old, f.out_alpha));
        c.cmds.push(Cmd::PushTransform { cx: 0.0, cy: 0.0, scale: 1.0, dx: 0.0, dy: f.in_offset.round() });
        c.cmds.extend(faded(&body, f.in_alpha));
        c.cmds.push(Cmd::PopTransform);
    }

    footer::draw(&mut c, v);
    if let Some(item) = v.confirm {
        draw_confirm_modal(&mut c, t, item);
    }
    (c, text_rect, body)
}

/// Glyph, borderless input, mode chip and the trailing 28 DIP lock. Returns the text area.
pub(super) fn draw_search_bar(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) -> Rect {
    let t = v.tokens;
    let pal = if t.theme == aether_types::ThemeName::Hearth {
        let paper = aether_types::HEARTH_PAPER;
        let field = Rect::new(8., 7., WIDTH - 16., SEARCH_H - 14.);
        c.fill(field, clamp_radius(t.corner_radius, field), paper.panel_bg);
        paper
    } else { c.pal };
    c.text(Rect::new(18.0, 0.0, 20.0, SEARCH_H), "\u{E721}", Font::Icon, pal.muted, Align::Center);

    let lock = Rect::new(676.0, 14.0, 28.0, 28.0);
    if c.hovered(&lock) {
        c.fill(lock, clamp_radius(t.pill_radius, lock), pal.pill_hover);
    }
    let (glyph, ink) = if v.locked { ("\u{E840}", pal.accent) } else { ("\u{E718}", pal.muted) };
    c.text(lock, glyph, Font::Icon, ink, Align::Center);
    c.hit(lock, LaunchHit::Lock);

    let mut right = lock.x - 8.0;
    if v.view() == View::Results && v.fresh && v.items.get(v.selected).is_some() {
        let key_w = (v.measure)("Ctrl K", Font::Tiny).ceil() + 14.0;
        let name_w = (v.measure)("Actions", Font::Small).ceil() + 2.0;
        let w = name_w + key_w + 26.0;
        let button = Rect::new(right - w, 12.0, w, 32.0);
        let hot = c.hovered(&button);
        if hot {
            c.fill(button, 8.0, pal.pill_hover);
        }
        let label = Rect::new(button.x + 8.0, button.y, name_w, button.h);
        c.text(label, "Actions", Font::Small, if hot { pal.text } else { pal.muted }, Align::Left);
        let key = Rect::new(label.right() + 8.0, button.y + 6.0, key_w, 20.0);
        c.fill(key, 5.0, if hot { pal.bar_bg } else { pal.pill_bg });
        c.text(key, "Ctrl K", Font::Tiny, pal.text, Align::Center);
        c.hit(button, LaunchHit::Actions);
        right = button.x - 8.0;
    }
    if let Some(label) = spotlight::mode_chip(v.query, v.clip_mode, v.cfg) {
        let w = ((v.measure)(&label, Font::Small).ceil() + 16.0).clamp(28.0, 120.0);
        let chip = Rect::new(right - w, 17.0, w, 22.0);
        c.fill(chip, clamp_radius(t.pill_radius, chip), pal.pill_bg);
        c.text(chip, label, Font::Small, pal.muted, Align::Center);
        right = chip.x - 8.0;
    }

    let text_rect = Rect::new(48.0, 8.0, right - 48.0, SEARCH_H - 16.0);
    c.hit(text_rect, LaunchHit::InputBox);
    c.begin_clip(text_rect);
    if v.query.is_empty() {
        let placeholder = match v.mode {
            LauncherMode::Apps => "Search apps",
            LauncherMode::Spotlight => "Search apps, files, commands…",
            LauncherMode::Windows => "Search open windows",
        };
        c.text(text_rect, placeholder, Font::Input, pal.muted, Align::Left);
    } else {
        if let Some((sa, sb)) = v.selection {
            let xa = text_rect.x - v.scroll_x + (v.measure_prefix)(v.query, sa, Font::Input);
            let xb = text_rect.x - v.scroll_x + (v.measure_prefix)(v.query, sb, Font::Input);
            if xb > xa + 0.5 {
                let r = Rect::new(xa, text_rect.y + 6.0, xb - xa, text_rect.h - 12.0);
                c.fill(r, clamp_radius(2.0, r), ThemePalette::with_alpha(pal.accent, 0x55));
            }
        }
        let scrolled = Rect::new(text_rect.x - v.scroll_x, text_rect.y, text_rect.w + v.scroll_x + 400.0, text_rect.h);
        c.text(scrolled, v.query, Font::Input, pal.text, Align::Left);
    }
    if v.caret_on {
        let cx = text_rect.x - v.scroll_x + (v.measure_prefix)(v.query, v.cursor.min(v.query.len()), Font::Input);
        if cx >= text_rect.x - 1.0 && cx <= text_rect.right() + 1.0 {
            let caret = Rect::new(cx, text_rect.y + 8.0, 1.75, text_rect.h - 16.0);
            c.fill(caret, clamp_radius(0.5, caret), pal.accent);
        }
    }
    c.end_clip();
    text_rect
}

/// `Pinned` · `All apps`: a level-1 track with the active segment raised; no strokes.
pub(super) fn draw_segments(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    let pal = c.pal;
    c.fill(SEGMENTS, clamp_radius(v.tokens.pill_radius.max(8.0), SEGMENTS), pal.pill_bg);
    // The raised segment glides between tabs (`SelectionPill`) instead of jumping.
    let raised_at = v.segment.unwrap_or_else(|| segment_rect(v.tab).inset(3.0, 3.0));
    c.fill(raised_at, clamp_radius(6.0, raised_at), c.hi | 0xFF);
    for tab in AppsTab::ALL {
        let r = segment_rect(tab);
        let on = v.tab == tab;
        let inner = r.inset(3.0, 3.0);
        if !on && c.hovered(&r) && raised_at.intersect(&inner).is_none() {
            c.fill(inner, clamp_radius(6.0, inner), pal.pill_hover);
        }
        c.text(r, tab.label(), Font::Small, if on { pal.text } else { pal.muted }, Align::Center);
        c.hit(r, LaunchHit::Segment(tab));
    }
}

pub(super) fn draw_no_results(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    if !v.fresh {
        return;
    }
    let pal = c.pal;
    let text = match (v.mode, v.query.trim().is_empty()) {
        (LauncherMode::Windows, true) => "No open windows",
        (LauncherMode::Windows, false) => "No matching windows",
        _ => "No results",
    };
    c.text(Rect::new(M, 228.0, WIDTH - 2.0 * M, 24.0), text, Font::Ui, pal.text, Align::Center);
    if v.mode != LauncherMode::Windows && web_fallback(v.query, v.clip_mode).is_some() {
        let r = Rect::new(M + 120.0, 256.0, WIDTH - 2.0 * M - 240.0, 32.0);
        if c.hovered(&r) {
            let fill = hover_fill(&pal);
            c.fill(r, clamp_radius(v.tokens.pill_radius, r), fill);
        }
        c.text(r, format!("Search the web for “{}”", v.query.trim()), Font::Small, pal.muted, Align::Center);
        c.hit(r, LaunchHit::WebSearch);
    }
}

pub(super) fn draw_results(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    let pal = c.pal;
    if let Some(answer) = v.answer {
        draw_answer(c, v, answer);
    }
    let detail = detail_of(v);
    let list = results_rect(v.answer, detail.is_some());
    let layout = spotlight::layout(v.items, base_of(v.answer));
    spotlight::draw_list(c, v, list, &layout);

    if let Some(detail) = detail {
        c.fill(Rect::new(DIVIDER_X, SEARCH_H + 1.0, v.hair, FOOTER_Y - SEARCH_H - 1.0), 0.0, hairline(&pal));
        match &detail.spec {
            Some(spec) => draw_spec(c, v, DETAIL, detail.item, spec),
            None => draw_text_detail(c, v, DETAIL, detail.item),
        }
    }
}

/// Calculation, currency or translation, drawn in place of the first row.
pub(super) fn draw_answer(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, a: &LauncherAnswer) {
    let (pal, t) = (c.pal, v.tokens);
    let r = answer_rect(a.kind);
    let hi = c.hi | 0xFF;
    let fill = if v.selected == 0 { mix(hi, pal.accent | 0xFF, 0.12) } else { hi };
    c.fill(r, clamp_radius(t.corner_radius, r), fill);
    c.hit(r, LaunchHit::Answer);

    if a.kind == AnswerKind::Translation {
        const LANG_W: f32 = 220.0;
        let (x, w) = (r.x + M, r.w - 2.0 * M);
        let lang_r = Rect::new(r.right() - M - LANG_W, r.y + 10.0, LANG_W, 18.0);
        c.text(Rect::new(x, r.y + 10.0, w - LANG_W - 12.0, 18.0), &*a.source, Font::Small, pal.muted, Align::Left);
        c.text(lang_r, format!("{} → {}", a.source_label, a.result_label), Font::Small, pal.muted, Align::Right);
        let lines = match (a.pending, a.result.is_empty()) {
            (true, _) => vec!["...".to_string()],
            (false, true) => vec!["No translation".to_string()],
            _ => wrap(&a.result, Font::UiBold, w, ANSWER_LINES, v.measure),
        };
        for (i, line) in lines.into_iter().enumerate() {
            let line_r = Rect::new(x, r.y + 36.0 + i as f32 * 20.0, w, 20.0);
            c.text(line_r, line, Font::UiBold, pal.text, Align::Left);
        }
        return;
    }

    let half = r.w * 0.5 - 16.0 - M;
    let note = match (a.result_label.as_str(), a.note.as_str()) {
        ("", note) => note.to_string(),
        (label, "") => label.to_string(),
        (label, note) => format!("{label} · {note}"),
    };
    let captions = !(a.source_label.is_empty() && note.is_empty());
    let note_ink = if a.stale { pal.warn } else { pal.muted };
    let sides = [
        (r.x + M, a.source.as_str(), a.source_label.as_str(), pal.muted),
        (r.right() - M - half, a.result.as_str(), note.as_str(), note_ink),
    ];
    for (x, value, caption, ink) in sides {
        // Long values step down before they are ever cut off.
        let fits = (v.measure)(value, Font::MonoBig) <= half;
        let value_r = Rect::new(x, r.y + if captions { 14.0 } else { 24.0 }, half, 36.0);
        c.text(value_r, value, if fits { Font::MonoBig } else { Font::UiBold }, pal.text, Align::Left);
        if !caption.is_empty() {
            c.text(Rect::new(x, r.y + 52.0, half, 18.0), caption, Font::Small, ink, Align::Left);
        }
    }
    let arrow = Rect::new(r.x + r.w * 0.5 - 16.0, r.y, 32.0, r.h);
    c.text(arrow, "\u{E72A}", Font::Icon, pal.muted, Align::Center);
}

/// The selected item has something to adjust or read.
pub(super) struct Detail<'a> {
    pub(super) item: &'a LauncherItem,
    /// `None` for clipboard and snippet text.
    pub(super) spec: Option<PreviewSpec>,
}

pub(super) fn detail_for<'a>(
    items: &'a [LauncherItem],
    answer: Option<&LauncherAnswer>,
    selected: usize,
    live: &LiveControl,
    cfg: &Config,
) -> Option<Detail<'a>> {
    // The Answer Card needs the full width.
    let item = items.get(selected).filter(|_| answer.is_none())?;
    let spec = preview_spec(item, live, cfg);
    let text = matches!(item.category, LauncherCategory::Clipboard | LauncherCategory::Snippet);
    (spec.is_some() || text).then_some(Detail { item, spec })
}

pub(super) fn detail_of<'a>(v: &LauncherView<'a>) -> Option<Detail<'a>> {
    if v.view() != View::Results {
        return None;
    }
    detail_for(v.items, v.answer, v.selected, v.live, v.cfg)
}

/// One quick-apply button of a preview.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Preset {
    pub(super) label: String,
    pub(super) action: LauncherAction,
    /// Matches the live OS value.
    pub(super) current: bool,
}

/// Structured preview of a control, game, media or settings action.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PreviewSpec {
    pub(super) rows: Vec<(&'static str, String)>,
    /// Whether it takes effect immediately.
    pub(super) note: &'static str,
    /// Verb of the Enter hint.
    pub(super) enter: &'static str,
    pub(super) presets: Vec<Preset>,
}

pub(super) const INSTANT: &str = "Applies instantly, no restart";

pub(super) fn lines_label(lines: u32) -> String {
    match lines {
        u32::MAX => "One screen (Page)".into(),
        1 => "1 line".into(),
        n => format!("{n} lines"),
    }
}

pub(super) fn file_rows(path: &str) -> Vec<(&'static str, String)> {
    let p = Path::new(path);
    let part = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned());
    let mut rows = vec![("File", part(p.file_name()).unwrap_or_else(|| path.into()))];
    if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
        rows.push(("Folder", short_path(&dir.to_string_lossy())));
    }
    rows
}

/// `None` for actions without a dedicated preview.
pub(super) fn preview_spec(item: &LauncherItem, live: &LiveControl, cfg: &Config) -> Option<PreviewSpec> {
    use LauncherAction as A;
    let on_off = |on: bool| if on { "On" } else { "Off" };
    let spec = match &item.action {
        A::OpenSettings => PreviewSpec {
            rows: vec![("Target", "Snow Settings".into()), ("Scope", "Appearance, bar, dock, media".into())],
            note: "Opens the Settings window",
            enter: "Open",
            presets: Vec::new(),
        },
        A::OpenSystemSetting(uri) => {
            let snow = crate::settings_window::system_page(uri).is_some();
            let kind = match uri.rsplit_once('.') {
                _ if snow => "Snow Settings",
                Some((_, "cpl")) => "Control Panel applet",
                Some((_, "msc")) => "Management console",
                _ => "Windows Settings page",
            };
            PreviewSpec {
                rows: vec![("Target", uri.clone()), ("Type", kind.into())],
                note: if snow { "Opens in Snow" } else { "Opens in Windows, changes nothing" },
                enter: "Open",
                presets: Vec::new(),
            }
        }
        A::AdjustMouseScroll(lines) => {
            let now = if let LiveControl::Scroll(n) = live { Some(*n) } else { None };
            let label = |n: u32| if n == u32::MAX { "Page".into() } else { n.to_string() };
            PreviewSpec {
                rows: vec![
                    ("Parameter", "Mouse wheel scroll".into()),
                    ("Current", now.map_or_else(|| "Unknown".into(), lines_label)),
                    ("Set to", lines_label(*lines)),
                ],
                note: INSTANT,
                enter: "Apply",
                presets: [1, 3, 6, 10, u32::MAX]
                    .map(|n| Preset { label: label(n), action: A::AdjustMouseScroll(n), current: now == Some(n) })
                    .into(),
            }
        }
        A::AdjustMouseSpeed(speed) => {
            let now = if let LiveControl::Speed(n) = live { Some(*n) } else { None };
            PreviewSpec {
                rows: vec![
                    ("Parameter", "Pointer speed (1-20)".into()),
                    ("Current", now.map_or_else(|| "Unknown".into(), |n| n.to_string())),
                    ("Set to", speed.to_string()),
                ],
                note: INSTANT,
                enter: "Apply",
                presets: [4, 8, 10, 14, 18]
                    .map(|n| Preset { label: n.to_string(), action: A::AdjustMouseSpeed(n), current: now == Some(n) })
                    .into(),
            }
        }
        A::ToggleEnhancePointerPrecision => {
            let now = if let LiveControl::Precision(on) = live { Some(*on) } else { None };
            PreviewSpec {
                rows: vec![
                    ("Parameter", "Enhance pointer precision".into()),
                    ("Current", now.map_or("Unknown", on_off).into()),
                    ("Set to", now.map_or("The other state", |on| on_off(!on)).into()),
                ],
                note: INSTANT,
                enter: "Toggle",
                presets: vec![Preset {
                    label: now.map_or_else(|| "Toggle".into(), |on| format!("Turn {}", on_off(!on))),
                    action: A::ToggleEnhancePointerPrecision,
                    current: false,
                }],
            }
        }
        A::ToggleWindowsTheme => {
            let name = |dark: bool| if dark { "Dark" } else { "Light" };
            let now = if let LiveControl::DarkTheme(dark) = live { Some(*dark) } else { None };
            PreviewSpec {
                rows: vec![
                    ("Parameter", "Windows theme".into()),
                    ("Current", now.map_or("Unknown", name).into()),
                    ("Set to", now.map_or("The other theme", |dark| name(!dark)).into()),
                ],
                note: INSTANT,
                enter: "Toggle",
                presets: vec![Preset {
                    label: now.map_or_else(|| "Toggle".into(), |dark| format!("Switch to {}", name(!dark))),
                    action: A::ToggleWindowsTheme,
                    current: false,
                }],
            }
        }
        A::SetDisplayRefresh { device, hz } => {
            let (now, rates): (u32, &[u32]) =
                if let LiveControl::Refresh { current, rates } = live { (*current, rates) } else { (0, &[]) };
            let display = match device.trim_start_matches(r"\\.\") {
                "" => "Primary display",
                name => name,
            };
            // Only rates the driver reports: anything else would be rejected.
            let presets = rates
                .iter()
                .take(MAX_PRESETS)
                .map(|&r| Preset {
                    label: r.to_string(),
                    action: A::SetDisplayRefresh { device: device.clone(), hz: r },
                    current: r == now,
                })
                .collect();
            PreviewSpec {
                rows: vec![
                    ("Parameter", format!("Refresh rate (Hz), {display}")),
                    ("Current", if now == 0 { "Unknown".into() } else { format!("{now} Hz") }),
                    ("Set to", format!("{hz} Hz")),
                ],
                note: INSTANT,
                enter: "Apply",
                presets,
            }
        }
        A::LaunchGame(target) => {
            let rows = if target.contains("://") { vec![("Launch URI", target.clone())] } else { file_rows(target) };
            PreviewSpec { rows, note: "Starts the game", enter: "Launch", presets: Vec::new() }
        }
        A::ToggleDock => PreviewSpec {
            rows: vec![
                ("Hotkey", cfg.dock.hotkey.clone()),
                ("Enabled", on_off(cfg.dock.enabled).into()),
                (
                    "Position",
                    match cfg.dock.position {
                        DockPosition::Bottom => "Bottom",
                        DockPosition::Left => "Left",
                        DockPosition::Right => "Right",
                    }
                    .into(),
                ),
                ("Pinned", format!("{} apps", cfg.dock.pin_apps.len())),
            ],
            note: "Shows or hides the dock",
            enter: "Toggle",
            presets: vec![Preset { label: "Toggle Dock".into(), action: A::ToggleDock, current: false }],
        },
        _ => return None,
    };
    Some(spec)
}

/// Title, parameters, presets and thumbnail stacked directly on the panel.
pub(super) fn draw_spec(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, r: Rect, item: &LauncherItem, spec: &PreviewSpec) {
    const ROW: f32 = 24.0;
    let (pal, t) = (c.pal, v.tokens);
    c.text(Rect::new(r.x, r.y, r.w, 26.0), &*item.title, Font::Title, pal.text, Align::Left);
    c.text(Rect::new(r.x, r.y + 28.0, r.w, 18.0), display_subtitle(item), Font::Small, pal.muted, Align::Left);
    let mut y = r.y + 56.0;

    for (label, value) in &spec.rows {
        let target = matches!(*label, "Set to" | "Convert to");
        c.text(Rect::new(r.x, y, 84.0, ROW), *label, Font::Small, pal.muted, Align::Left);
        let font = if target { Font::UiBold } else { Font::Small };
        c.text(Rect::new(r.x + 88.0, y, r.w - 88.0, ROW), &**value, font, pal.text, Align::Left);
        y += ROW;
    }
    y += 8.0;
    c.text(Rect::new(r.x, y, r.w, 20.0), spec.note, Font::Small, pal.muted, Align::Left);
    y += 32.0;

    let presets = &spec.presets[..spec.presets.len().min(MAX_PRESETS)];
    if !presets.is_empty() {
        c.text(Rect::new(r.x, y, 120.0, 16.0), "Quick apply", Font::Small, pal.muted, Align::Left);
        let keys = match presets.len() {
            1 => "Ctrl+1".into(),
            n => format!("Ctrl+1 – Ctrl+{n}"),
        };
        c.text(Rect::new(r.right() - 140.0, y, 140.0, 16.0), keys, Font::Tiny, pal.muted, Align::Right);
        y += 22.0;
        let gap = 4.0;
        let bw = (r.w - gap * (presets.len() - 1) as f32) / presets.len() as f32;
        for (i, p) in presets.iter().enumerate() {
            let br = Rect::new(r.x + i as f32 * (bw + gap), y, bw, 30.0);
            button(c, t, br, &p.label, Font::Small, pal.text, p.current, LaunchHit::Preset(p.action.clone()));
        }
    }
}

/// Full text of a clipboard entry or snippet.
pub(super) fn draw_text_detail(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, r: Rect, item: &LauncherItem) {
    let pal = c.pal;
    c.text(Rect::new(r.x, r.y, r.w, 22.0), &*item.title, Font::UiBold, pal.text, Align::Left);
    let text = match &item.action {
        LauncherAction::CopyText(text) => text.as_str(),
        _ => item.subtitle.as_str(),
    };
    let cols = (r.w / (v.measure)("0", Font::Mono).max(1.0)) as usize;
    render_wrapped_lines(c, Rect::new(r.x, r.y + 32.0, r.w, r.h - 32.0), text, cols.max(8), pal.muted);
}

pub(super) fn render_wrapped_lines(c: &mut Canvas<LaunchHit>, r: Rect, text: &str, cols: usize, color: u32) {
    let mut y = r.y;
    for raw_line in text.lines() {
        let mut rest = raw_line;
        loop {
            if y + 18.0 > r.bottom() {
                return;
            }
            let end = rest.char_indices().nth(cols).map_or(rest.len(), |(i, _)| i);
            c.text(Rect::new(r.x, y, r.w, 18.0), &rest[..end], Font::Mono, color, Align::Left);
            y += 18.0;
            if end >= rest.len() {
                break;
            }
            rest = &rest[end..];
        }
    }
}

/// Title and body of the confirm scrim for `action`.
pub(super) fn confirm_copy(item: &LauncherItem) -> (String, &'static str) {
    if is_focus_reset(&item.action) {
        return ("Reset the focus timer?".into(), "The current session ends and its progress is lost.");
    }
    match power_ui::of_launcher_action(&item.action) {
        Some(p) => (power_ui::confirm_title(p).to_string(), power_ui::confirm_body(p)),
        None => (format!("Confirm: {}", item.title), "This ends a running process or changes system state."),
    }
}

/// Explicit verb for the destructive confirm button.
pub(super) fn confirm_verb(item: &LauncherItem) -> &'static str {
    if is_focus_reset(&item.action) {
        return "Reset timer";
    }
    if let Some(p) = power_ui::of_launcher_action(&item.action) {
        return match p {
            PowerAction::Shutdown => "Shut down",
            PowerAction::Restart => "Restart",
            PowerAction::SignOut => "Sign out",
            _ => "Confirm",
        };
    }
    match item.action {
        LauncherAction::KillProcess(_) => "End process",
        LauncherAction::RunDebloat => "Run",
        _ => "Confirm",
    }
}

pub(super) fn draw_confirm_modal(c: &mut Canvas<LaunchHit>, t: &DesignTokens, item: &LauncherItem) {
    let pal = c.pal;
    // A click on anything but the two buttons must never count as confirmation.
    c.hits.clear();
    let scrim = ThemePalette::with_alpha(pal.panel_bg, 0xB8);
    let root = Rect::new(0.0, 0.0, WIDTH, HEIGHT);
    c.fill(root, clamp_radius(t.window_radius, root), scrim);
    let r = Rect::new((WIDTH - 380.0) * 0.5, (HEIGHT - 148.0) * 0.5, 380.0, 148.0);
    let bg = c.hi | 0xFF;
    surface(c, r, clamp_radius(t.corner_radius, r), bg, pal.border, 1.0);
    let w = r.w - 2.0 * M;
    let (title, body) = confirm_copy(item);
    c.text(Rect::new(r.x + M, r.y + 16.0, w, 26.0), title, Font::Title, pal.text, Align::Left);
    c.text(Rect::new(r.x + M, r.y + 46.0, w, 22.0), body, Font::Small, pal.muted, Align::Left);
    // Right-aligned intrinsic buttons: secondary Cancel on the left, explicit destructive verb on the right.
    let verb = confirm_verb(item);
    let run_w = (verb.chars().count() as f32 * 8.0 + 36.0).clamp(96.0, 168.0);
    let cancel_w = 88.0;
    let btn_y = r.bottom() - 48.0;
    let run = Rect::new(r.right() - M - run_w, btn_y, run_w, 32.0);
    let cancel = Rect::new(run.x - 8.0 - cancel_w, btn_y, cancel_w, 32.0);
    let run_bg = if c.hovered(&run) { mix(pal.crit | 0xFF, 0xFFFF_FFFF, 0.12) } else { pal.crit | 0xFF };
    let run_ink = if lw::contrast_ratio(t.on_accent, run_bg) >= 4.5 { t.on_accent } else { pal.text };
    c.fill(run, clamp_radius(t.pill_radius, run), run_bg);
    c.text(run, verb, Font::Ui, run_ink, Align::Center);
    c.hit(run, LaunchHit::ConfirmRun);
    button(c, t, cancel, "Cancel", Font::Ui, pal.text, false, LaunchHit::ConfirmCancel);
}

