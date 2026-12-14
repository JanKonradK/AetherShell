//! Optional widget row of the empty Spotlight launcher (`docs/design/widgets.md`).
//!
//! Pure model: config edits, layout, card content, painting and the deck selection. The launcher
//! and the Settings preview own the windows, the clock and the commands; both use these rectangles.

use aether_types::{
    media_caps, AiAccountUsage, AiUsageSnapshot, CalendarEvent, ControlCenterSnapshot, DesignTokens, HubTab,
    LauncherWidgetItem, LauncherWidgetsConfig, MediaCmd, NowPlaying, PlaybackStatus, PomodoroPhase, PomodoroSnapshot,
    ScheduleSnapshot, ThemePalette,
};
use chrono::{Local, TimeZone};

use crate::scene::{fmt_mmss, Align, Canvas, Cmd, Font, Rect};
use crate::start_deck::{entry_rect, step_idle, Glance, IdleEntry, IdleKey, MAX_PINS};

pub const ROW_X: f32 = 16.0;
pub const ROW_Y: f32 = 66.0;
pub const ROW_W: f32 = 688.0;
pub const ROW_H: f32 = 96.0;
pub const GAP: f32 = 8.0;
pub const PAGE_BTN_W: f32 = 80.0;
pub const CARD_RADIUS: f32 = 12.0;

/// Ordinary deck positions while the row is visible.
pub const SHIFTED_PIN_LABEL_Y: f32 = 170.0;
pub const SHIFTED_PIN_Y: f32 = 190.0;
pub const SHIFTED_SUGGESTED_WITH_PINS_LABEL_Y: f32 = 288.0;
pub const SHIFTED_SUGGESTED_WITH_PINS_Y: f32 = 308.0;
pub const SHIFTED_SUGGESTED_ALONE_LABEL_Y: f32 = 170.0;
pub const SHIFTED_SUGGESTED_ALONE_Y: f32 = 190.0;

/// Lowest edge an entry may reach before the footer.
pub const BODY_BOTTOM: f32 = 508.0;
/// Actionable entries of the whole deck, widgets and the page button included.
pub const MAX_DECK_ENTRIES: usize = 12;
pub const MAX_WIDGETS: usize = 4;
/// Narrowest readable card at the default 13 DIP body size.
pub const MIN_CARD_W: f32 = 150.0;
/// Card widths that unlock the supporting detail and the context.
pub const DETAIL_W: f32 = 220.0;
pub const CONTEXT_W: f32 = 320.0;

const CARD_PAD: f32 = 12.0;
const BAR_H: f32 = 4.0;
const LINE_GAP: f32 = 2.0;
const OUTLINE_W: f32 = 2.0;
const BASE_BODY: f32 = 13.0;
/// AI data older than this is labeled with its age.
const STALE_SECS: i64 = 3600;

const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_PREV: &str = "\u{E892}";
const GLYPH_NEXT: &str = "\u{E893}";
const GLYPH_CONTROLS: &str = "\u{E9E9}";
const GLYPH_RESET: &str = "\u{E72C}";

// ---------- Types ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WidgetId {
    Schedule,
    NowPlaying,
    Focus,
    AiUsage,
}

impl WidgetId {
    pub const ALL: [WidgetId; MAX_WIDGETS] = [Self::Schedule, Self::NowPlaying, Self::Focus, Self::AiUsage];

    /// Stable key in `[launcher_widgets] items`.
    pub fn id(&self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::NowPlaying => "now_playing",
            Self::Focus => "focus",
            Self::AiUsage => "ai_usage",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.id() == id)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Schedule => "Schedule",
            Self::NowPlaying => "Now playing",
            Self::Focus => "Focus",
            Self::AiUsage => "AI usage",
        }
    }

    pub fn glyph(&self) -> &'static str {
        match self {
            Self::Schedule => "\u{E787}",
            Self::NowPlaying => "\u{E8D6}",
            Self::Focus => "\u{E916}",
            Self::AiUsage => "\u{E99A}",
        }
    }
}

/// What a card or one of its menu commands does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetAction {
    OpenHub(HubTab),
    Media(MediaCmd),
    OpenControlCenter,
    FocusStart,
    FocusPauseResume,
    FocusReset,
    ManageWidgets,
}

impl WidgetAction {
    /// In-place controls leave the launcher open; navigation follows the existing launch rules.
    pub fn keeps_launcher_open(&self) -> bool {
        matches!(self, Self::Media(_) | Self::FocusStart | Self::FocusPauseResume | Self::FocusReset)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetLayoutOp {
    MoveLeft(WidgetId),
    MoveRight(WidgetId),
    MakeLarger(WidgetId),
    MakeSmaller(WidgetId),
    Remove(WidgetId),
    HideRow,
    ManageWidgets,
    PrevPage,
    NextPage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetMenuCmd {
    Action(WidgetAction),
    Layout(WidgetLayoutOp),
}

/// One menu row. A `destructive` command must be confirmed before it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuCmdSpec {
    pub label: &'static str,
    pub shortcut: Option<&'static str>,
    pub glyph: &'static str,
    pub destructive: bool,
    pub cmd: WidgetMenuCmd,
}

// ---------- Config ----------

/// Legal weights for `count` widgets; the first entry is the equal split.
pub fn legal_ratios(count: usize) -> &'static [&'static [u8]] {
    match count {
        1 => &[&[1]],
        2 => &[&[1, 1], &[1, 2], &[2, 1], &[1, 3], &[3, 1]],
        3 => &[&[1, 1, 1], &[2, 1, 1], &[1, 2, 1], &[1, 1, 2]],
        4 => &[&[1, 1, 1, 1]],
        _ => &[],
    }
}

/// `items` with equal weights unless the current ones are a legal ratio.
fn normalized(mut items: Vec<(WidgetId, u8)>) -> Vec<(WidgetId, u8)> {
    let weights: Vec<u8> = items.iter().map(|(_, w)| *w).collect();
    if !legal_ratios(items.len()).contains(&weights.as_slice()) {
        items.iter_mut().for_each(|(_, w)| *w = 1);
    }
    items
}

/// Index in `cfg.items` of the first occurrence of each known widget.
fn known_slots(cfg: &LauncherWidgetsConfig) -> Vec<(usize, WidgetId)> {
    let mut out: Vec<(usize, WidgetId)> = Vec::new();
    for (i, item) in cfg.items.iter().enumerate() {
        if let Some(id) = WidgetId::from_id(&item.id) {
            if out.len() < MAX_WIDGETS && !out.iter().any(|(_, w)| *w == id) {
                out.push((i, id));
            }
        }
    }
    out
}

/// Widgets and weights the row shows, in saved order. Never writes the config.
pub fn visible_items(cfg: &LauncherWidgetsConfig) -> Vec<(WidgetId, u8)> {
    normalized(known_slots(cfg).into_iter().map(|(i, id)| (id, cfg.items[i].weight)).collect())
}

/// Writes `weights` to the known widgets and drops their ignored duplicates; unknown entries stay.
fn set_known_weights(cfg: &mut LauncherWidgetsConfig, weights: impl Fn(usize) -> u8) {
    let slots = known_slots(cfg);
    for (n, (i, _)) in slots.iter().enumerate() {
        cfg.items[*i].weight = weights(n);
    }
    let mut i = 0;
    cfg.items.retain(|item| {
        let keep = WidgetId::from_id(&item.id).is_none() || slots.iter().any(|(s, _)| *s == i);
        i += 1;
        keep
    });
}

fn position(cfg: &LauncherWidgetsConfig, id: WidgetId) -> Option<usize> {
    known_slots(cfg).iter().position(|(_, w)| *w == id)
}

/// Adds or removes `id` and returns to equal widths. `false` when the row is full.
pub fn toggle_widget(cfg: &mut LauncherWidgetsConfig, id: WidgetId) -> bool {
    if position(cfg, id).is_some() {
        return remove_widget(cfg, id).is_some();
    }
    if known_slots(cfg).len() >= MAX_WIDGETS {
        return false;
    }
    cfg.items.push(LauncherWidgetItem { id: id.id().into(), weight: 1 });
    set_known_weights(cfg, |_| 1);
    true
}

/// Removes `id` and returns to equal widths. The result is the previous `items`, for Undo.
pub fn remove_widget(cfg: &mut LauncherWidgetsConfig, id: WidgetId) -> Option<Vec<LauncherWidgetItem>> {
    position(cfg, id)?;
    let before = cfg.items.clone();
    cfg.items.retain(|item| item.id != id.id());
    set_known_weights(cfg, |_| 1);
    Some(before)
}

/// Whether `id` can move `delta` places among the visible widgets.
pub fn can_move(cfg: &LauncherWidgetsConfig, id: WidgetId, delta: isize) -> bool {
    let len = known_slots(cfg).len();
    delta != 0 && position(cfg, id).and_then(|p| p.checked_add_signed(delta)).is_some_and(|to| to < len)
}

/// Moves `id` by swapping it with each neighbor on the way; the width moves with the widget.
pub fn move_widget(cfg: &mut LauncherWidgetsConfig, id: WidgetId, delta: isize) -> bool {
    if !can_move(cfg, id, delta) {
        return false;
    }
    let shown = visible_items(cfg);
    set_known_weights(cfg, |n| shown[n].1);
    let slots = known_slots(cfg);
    let Some(mut at) = position(cfg, id) else { return false };
    for _ in 0..delta.unsigned_abs() {
        let to = if delta > 0 { at + 1 } else { at - 1 };
        cfg.items.swap(slots[at].0, slots[to].0);
        at = to;
    }
    true
}

/// The legal ratio with the next larger or smaller share for `id`.
fn next_ratio(cfg: &LauncherWidgetsConfig, id: WidgetId, larger: bool) -> Option<&'static [u8]> {
    let items = visible_items(cfg);
    let pos = items.iter().position(|(w, _)| *w == id)?;
    let share = |weights: &[u8]| {
        let sum: u8 = weights.iter().sum();
        f32::from(weights[pos]) / f32::from(sum)
    };
    let weights: Vec<u8> = items.iter().map(|(_, w)| *w).collect();
    let current = share(&weights);
    // Two ratios can shrink one of three equal cards: give the space to a neighbor, right first.
    let heaviest = |r: &[u8]| {
        let heavy = r.iter().enumerate().max_by_key(|(_, w)| **w).map_or(0, |(i, _)| i);
        (heavy.abs_diff(pos), heavy < pos)
    };
    legal_ratios(items.len())
        .iter()
        .copied()
        .filter(|r| if larger { share(r) > current + 1e-4 } else { share(r) < current - 1e-4 })
        .min_by(|a, b| {
            let step = |r: &[u8]| (share(r) - current).abs();
            step(a).total_cmp(&step(b)).then_with(|| heaviest(a).cmp(&heaviest(b)))
        })
}

pub fn can_resize(cfg: &LauncherWidgetsConfig, id: WidgetId, larger: bool) -> bool {
    next_ratio(cfg, id, larger).is_some()
}

/// Gives `id` the next larger or smaller share. Only rows of two or three cards have one.
pub fn resize_widget(cfg: &mut LauncherWidgetsConfig, id: WidgetId, larger: bool) -> bool {
    let Some(ratio) = next_ratio(cfg, id, larger) else { return false };
    set_known_weights(cfg, |n| ratio[n]);
    true
}

// ---------- Layout ----------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WidgetSlot {
    pub id: WidgetId,
    pub rect: Rect,
    /// Weight normalized within this page.
    pub weight: u8,
}

/// One page of the row. Paint, hit tests and the focus outline use the same rectangles.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WidgetRowLayout {
    pub page: usize,
    pub page_count: usize,
    pub max_per_page: usize,
    pub cards: Vec<WidgetSlot>,
    pub page_button: Option<Rect>,
    /// Deck entries the row uses on every page: the fullest page plus the page button.
    pub slot_count: usize,
}

impl WidgetRowLayout {
    /// Page after this one, wrapping to the first.
    pub fn next_page(&self) -> usize {
        (self.page + 1) % self.page_count.max(1)
    }

    pub fn prev_page(&self) -> usize {
        (self.page + self.page_count.max(1) - 1) % self.page_count.max(1)
    }

    pub fn page_label(&self) -> String {
        format!("{} / {}", self.page + 1, self.page_count)
    }

    pub fn page_accessible_name(&self) -> String {
        format!("Next page, page {} of {}", self.page + 1, self.page_count)
    }

    /// Page that shows `id`, for a selection that crosses a page boundary.
    pub fn page_of(&self, items: &[(WidgetId, u8)], id: WidgetId) -> usize {
        items.iter().position(|(w, _)| *w == id).map_or(0, |i| i / self.max_per_page.max(1))
    }
}

/// Minimum card width for the configured text size.
pub fn min_card_width(tokens: &DesignTokens) -> f32 {
    (MIN_CARD_W * tokens.body_size / BASE_BODY).ceil().max(MIN_CARD_W)
}

/// Heights of the topic (or detail) line and the value line.
fn line_heights(tokens: &DesignTokens) -> (f32, f32) {
    ((tokens.small_size * 1.4).ceil(), (tokens.body_size * 1.5).ceil())
}

/// Extra row height large text needs above [`ROW_H`].
pub fn row_height_extra(tokens: &DesignTokens) -> f32 {
    let (small, value) = line_heights(tokens);
    (2.0 * (CARD_PAD + small + LINE_GAP) + value + LINE_GAP + BAR_H - ROW_H).max(0.0)
}

/// Splits `width` by weight after the gaps; cumulative edges are rounded once at `scale`.
fn split(items: &[(WidgetId, u8)], width: f32, height: f32, scale: f32) -> Vec<WidgetSlot> {
    let usable = width - GAP * items.len().saturating_sub(1) as f32;
    let total: f32 = items.iter().map(|(_, w)| f32::from(*w)).sum();
    let edge = |sum: f32| (usable * sum / total * scale).round() / scale;
    let mut sum = 0.0;
    items
        .iter()
        .enumerate()
        .map(|(i, (id, weight))| {
            let left = edge(sum);
            sum += f32::from(*weight);
            let rect = Rect::new(ROW_X + left + GAP * i as f32, ROW_Y, edge(sum) - left, height);
            WidgetSlot { id: *id, rect, weight: *weight }
        })
        .collect()
}

/// Lays out `page` of `items` (from [`visible_items`]). Cards narrower than `min_card_w` add a page
/// button and use the largest page size that fits every page.
pub fn layout_widget_row(
    items: &[(WidgetId, u8)],
    page: usize,
    scale: f32,
    min_card_w: f32,
    row_height_extra: f32,
) -> WidgetRowLayout {
    let count = items.len();
    if count == 0 {
        return WidgetRowLayout::default();
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let height = ROW_H + row_height_extra.max(0.0);
    // Two rounded edges change a width by less than one device pixel.
    let fits = |cards: &[WidgetSlot]| cards.iter().all(|c| c.rect.w + 1.0 / scale > min_card_w);

    let cards = split(&normalized(items.to_vec()), ROW_W, height, scale);
    if count == 1 || fits(&cards) {
        return WidgetRowLayout { page: 0, page_count: 1, max_per_page: count, cards, page_button: None, slot_count: count };
    }
    let width = ROW_W - PAGE_BTN_W - GAP;
    let pages_of = |k: usize| -> Vec<Vec<WidgetSlot>> {
        items.chunks(k).map(|p| split(&normalized(p.to_vec()), width, height, scale)).collect()
    };
    // One card per page is the last resort, even when it is still too narrow.
    let per_page = (1..count).rev().find(|k| pages_of(*k).iter().all(|p| fits(p))).unwrap_or(1);
    let mut pages = pages_of(per_page);
    let page_count = pages.len();
    let page = page.min(page_count - 1);
    WidgetRowLayout {
        page,
        page_count,
        max_per_page: per_page,
        cards: pages.swap_remove(page),
        page_button: Some(Rect::new(ROW_X + ROW_W - PAGE_BTN_W, ROW_Y, PAGE_BTN_W, height)),
        slot_count: per_page + 1,
    }
}

fn pin_count(entries: &[IdleEntry]) -> usize {
    entries.iter().take_while(|e| e.pinned).count()
}

/// [`entry_rect`] of entry `idx` below a visible widget row.
pub fn shifted_entry_rect(entries: &[IdleEntry], idx: usize, width: f32, row_height_extra: f32) -> Rect {
    let pins = pin_count(entries);
    let (first, top) = match (idx < pins, pins > 0) {
        (true, _) => (0, SHIFTED_PIN_Y),
        (false, true) => (pins, SHIFTED_SUGGESTED_WITH_PINS_Y),
        (false, false) => (0, SHIFTED_SUGGESTED_ALONE_Y),
    };
    let r = entry_rect(entries, idx, width);
    let offset = r.y - entry_rect(entries, first, width).y;
    Rect::new(r.x, top + row_height_extra.max(0.0) + offset, r.w, r.h)
}

/// Keeps every pin and drops trailing suggestions until the deck has at most
/// [`MAX_DECK_ENTRIES`] with `widget_slots` ([`WidgetRowLayout::slot_count`]).
pub fn cap_deck_entries(mut entries: Vec<IdleEntry>, widget_slots: usize) -> Vec<IdleEntry> {
    let pins = pin_count(&entries);
    debug_assert!(pins <= MAX_PINS);
    entries.truncate(pins.max(MAX_DECK_ENTRIES.saturating_sub(widget_slots)));
    entries
}

/// Drops trailing suggestions that a taller row pushes into the footer.
pub fn trim_to_body(mut entries: Vec<IdleEntry>, width: f32, row_height_extra: f32) -> Vec<IdleEntry> {
    while entries.last().is_some_and(|e| !e.pinned)
        && shifted_entry_rect(&entries, entries.len() - 1, width, row_height_extra).bottom() > BODY_BOTTOM
    {
        entries.pop();
    }
    entries
}

// ---------- Content ----------

/// Live data of one frame, copied out of the worker's shared state.
#[derive(Debug, Clone, Copy)]
pub struct WidgetSnapshots<'a> {
    pub schedule: &'a ScheduleSnapshot,
    pub cc: &'a ControlCenterSnapshot,
    pub pomo: &'a PomodoroSnapshot,
    pub ai: &'a AiUsageSnapshot,
    /// Unix seconds.
    pub now: i64,
    /// Length of the next focus session.
    pub focus_mins: u32,
    pub has_calendars: bool,
    pub has_ai_accounts: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WidgetCard {
    pub id: WidgetId,
    pub topic: &'static str,
    pub value: String,
    /// Only from [`DETAIL_W`].
    pub detail: Option<String>,
    /// Only from [`CONTEXT_W`].
    pub context: Option<String>,
    /// Fraction in `0..=1`, drawn as a horizontal bar.
    pub progress: Option<f32>,
    /// The value needs attention.
    pub alert: bool,
    pub action: WidgetAction,
    /// Complete at every width.
    pub accessible_name: String,
    /// Commands of the widget itself, primary first; see [`widget_menu`].
    pub menu: Vec<MenuCmdSpec>,
}

/// Width-independent card content.
struct Content {
    value: String,
    /// Value of a card too narrow for `detail`.
    compact: String,
    detail: Option<String>,
    context: Option<String>,
    progress: Option<f32>,
    alert: bool,
    /// Spoken after the topic.
    spoken: String,
    menu: Vec<MenuCmdSpec>,
}

impl Content {
    fn plain(value: &str, menu: Vec<MenuCmdSpec>) -> Self {
        Self {
            value: value.into(),
            compact: value.into(),
            detail: None,
            context: None,
            progress: None,
            alert: false,
            spoken: value.into(),
            menu,
        }
    }
}

fn command(label: &'static str, glyph: &'static str, action: WidgetAction) -> MenuCmdSpec {
    MenuCmdSpec { label, shortcut: None, glyph, destructive: false, cmd: WidgetMenuCmd::Action(action) }
}

fn non_empty(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Content and primary action of `id` for a card `width` DIPs wide.
pub fn build_card(id: WidgetId, snap: &WidgetSnapshots<'_>, width: f32) -> WidgetCard {
    let (action, mut content) = match id {
        WidgetId::Schedule => schedule_content(snap),
        WidgetId::NowPlaying => media_content(snap.cc.now_playing.as_ref()),
        WidgetId::Focus => focus_content(snap),
        WidgetId::AiUsage => ai_content(snap),
    };
    if let Some(primary) = content.menu.first_mut() {
        primary.shortcut = Some("Enter");
    }
    let (detail, context) = (width >= DETAIL_W, width >= CONTEXT_W);
    WidgetCard {
        id,
        topic: id.label(),
        value: if detail { content.value } else { content.compact },
        detail: content.detail.filter(|_| detail),
        context: content.context.filter(|_| context),
        progress: content.progress.filter(|p| p.is_finite()).map(|p| p.clamp(0.0, 1.0)),
        alert: content.alert,
        action,
        accessible_name: format!("{}, {}", id.label(), content.spoken),
        menu: content.menu,
    }
}

/// `"Now"`, `"14:30"`, `"Thu 09:00"`, `"All day"` or `"Thu all day"`.
fn when(ev: &CalendarEvent, current: bool, now: i64) -> String {
    let start = Local.timestamp_opt(ev.start_epoch, 0).earliest();
    let today = Local.timestamp_opt(now, 0).earliest().map(|d| d.date_naive());
    let is_today = current || start.map(|d| d.date_naive()) == today;
    let format = |f: &str| start.map_or_else(String::new, |d| d.format(f).to_string());
    match (ev.all_day, is_today) {
        (true, true) => "All day".into(),
        (true, false) => format("%a all day"),
        (false, _) if current => "Now".into(),
        (false, true) => format("%H:%M"),
        (false, false) => format("%a %H:%M"),
    }
}

fn schedule_content(snap: &WidgetSnapshots<'_>) -> (WidgetAction, Content) {
    let open = WidgetAction::OpenHub(HubTab::Schedule);
    let menu = vec![command("Open Schedule", WidgetId::Schedule.glyph(), open)];
    let s = snap.schedule;
    let failed = !s.feed_errors.is_empty();
    let event = s.current_event.as_ref().map(|e| (e, true)).or_else(|| s.next_event.as_ref().map(|e| (e, false)));
    let Some((ev, current)) = event else {
        let value = match (snap.has_calendars, failed) {
            (false, _) => "Connect calendar",
            (true, true) => "Calendar sync failed",
            (true, false) => "No upcoming events",
        };
        return (open, Content { alert: snap.has_calendars && failed, ..Content::plain(value, menu) });
    };
    let time = when(ev, current, snap.now);
    let title = non_empty(&ev.title).unwrap_or_else(|| "Untitled event".into());
    let place = non_empty(&ev.location);
    let mut spoken = format!("{time}, {title}");
    for extra in place.iter().map(String::as_str).chain(failed.then_some("calendar sync failed")) {
        spoken.push_str(", ");
        spoken.push_str(extra);
    }
    let content = Content {
        // The time comes first, so an ellipsis can only shorten the title.
        compact: format!("{time} · {title}"),
        detail: Some(title),
        context: if failed { Some("Sync failed".into()) } else { place },
        spoken,
        ..Content::plain(&time, menu)
    };
    (open, content)
}

fn media_content(np: Option<&NowPlaying>) -> (WidgetAction, Content) {
    let sound = WidgetAction::OpenHub(HubTab::Audio);
    let controls = command("Open Sound", GLYPH_CONTROLS, sound);
    let Some(np) = np else {
        return (sound, Content::plain("Nothing playing", vec![controls]));
    };
    let status = match np.status {
        PlaybackStatus::Playing => "Playing",
        PlaybackStatus::Paused => "Paused",
        PlaybackStatus::Stopped => "Stopped",
    };
    let (verb, glyph) = if np.status == PlaybackStatus::Playing { ("Pause", GLYPH_PAUSE) } else { ("Play", GLYPH_PLAY) };
    let mut menu: Vec<MenuCmdSpec> = [
        (media_caps::PLAY_PAUSE, verb, glyph, MediaCmd::PlayPause),
        (media_caps::PREV, "Previous", GLYPH_PREV, MediaCmd::Prev),
        (media_caps::NEXT, "Next", GLYPH_NEXT, MediaCmd::Next),
    ]
    .into_iter()
    .filter(|(cap, ..)| np.can(*cap))
    .map(|(_, label, glyph, cmd)| command(label, glyph, WidgetAction::Media(cmd)))
    .collect();
    let action = if np.can(media_caps::PLAY_PAUSE) {
        menu.push(controls);
        WidgetAction::Media(MediaCmd::PlayPause)
    } else {
        // The first command is always the primary action.
        menu.insert(0, controls);
        sound
    };
    let title = non_empty(&np.title).unwrap_or_else(|| "Unknown title".into());
    let artist = non_empty(&np.artist);
    let by = artist.as_ref().map_or_else(String::new, |a| format!(", by {a}"));
    let content = Content {
        compact: format!("{status} · {title}"),
        detail: Some(status.into()),
        context: artist,
        spoken: format!("{status}, {title}{by}"),
        ..Content::plain(&title, menu)
    };
    (action, content)
}

fn focus_content(snap: &WidgetSnapshots<'_>) -> (WidgetAction, Content) {
    let p = snap.pomo;
    let idle = p.phase == PomodoroPhase::Idle;
    let time = fmt_mmss(if idle { snap.focus_mins.saturating_mul(60) } else { p.remaining_secs });
    let (short, state) = match (p.phase, p.running) {
        (PomodoroPhase::Idle, _) => ("Ready", "Ready"),
        (PomodoroPhase::Focus, true) => ("Focus", "Focus"),
        (PomodoroPhase::Break, true) => ("Break", "Break"),
        (PomodoroPhase::Focus, false) => ("Paused", "Focus paused"),
        (PomodoroPhase::Break, false) => ("Paused", "Break paused"),
    };
    let action = if idle { WidgetAction::FocusStart } else { WidgetAction::FocusPauseResume };
    let mut menu = vec![match (idle, p.running) {
        (true, _) => command("Start", GLYPH_PLAY, action),
        (false, true) => command("Pause", GLYPH_PAUSE, action),
        (false, false) => command("Resume", GLYPH_PLAY, action),
    }];
    menu.push(command("Open Today", WidgetId::Focus.glyph(), WidgetAction::OpenHub(HubTab::Productivity)));
    if !idle {
        // The ellipsis says that it asks first.
        menu.push(MenuCmdSpec { destructive: true, ..command("Reset timer…", GLYPH_RESET, WidgetAction::FocusReset) });
    }
    let content = Content {
        compact: format!("{short} · {time}"),
        detail: Some(state.into()),
        progress: (!idle && p.total_secs > 0).then(|| 1.0 - p.remaining_secs as f32 / p.total_secs as f32),
        spoken: if idle { format!("Ready, {time}") } else { format!("{state}, {time} remaining") },
        ..Content::plain(&time, menu)
    };
    (action, content)
}

fn ai_content(snap: &WidgetSnapshots<'_>) -> (WidgetAction, Content) {
    let open = WidgetAction::OpenHub(HubTab::AiUsage);
    let menu = vec![command("Open AI usage", WidgetId::AiUsage.glyph(), open)];
    // The same counts as the bar, at the time of this frame.
    let (ready, total, lefts) = crate::bar_ui::ai_ready_counts_at(snap.ai, snap.now);
    if total == 0 {
        let value = if snap.has_ai_accounts { "No usage data yet" } else { "Not configured" };
        return (open, Content::plain(value, menu));
    }
    let failed = snap.ai.accounts.iter().filter(|a| a.error.is_some()).count();
    let best = lefts.iter().flatten().copied().reduce(f32::max);
    let detail = match (ready, failed, best) {
        (0, f, _) if f == total => "Check failed".to_string(),
        (0, _, None) => "Needs refresh".to_string(),
        (0, _, Some(_)) => "No capacity left".to_string(),
        (_, 0, Some(b)) => format!("Best account {b:.0}% left"),
        (_, 0, None) => "No quota data".to_string(),
        (_, 1, _) => "1 check failed".to_string(),
        (_, f, _) => format!("{f} checks failed"),
    };
    let value = format!("{ready} of {total} ready");
    let updated = i64::try_from(snap.ai.last_updated_epoch).unwrap_or(i64::MAX);
    let age = snap.now.saturating_sub(updated);
    let stale = (updated > 0 && age > STALE_SECS).then(|| match age / 3600 {
        h @ 0..=23 => format!("Updated {h}h ago"),
        h => format!("Updated {}d ago", h / 24),
    });
    let late = stale.as_ref().map_or_else(String::new, |s| format!(", {s}"));
    let content = Content {
        compact: if failed == total { detail.clone() } else { value.clone() },
        spoken: format!("{value}, {detail}{late}"),
        detail: Some(detail),
        context: stale,
        progress: Some(ready as f32 / total as f32),
        alert: ready == 0,
        ..Content::plain(&value, menu)
    };
    (open, content)
}

/// Card with made-up data and no menu, for the Settings preview. The preview never runs `action`.
pub fn build_sample_card(id: WidgetId, width: f32) -> WidgetCard {
    let at = |h, m| Local.with_ymd_and_hms(2026, 1, 5, h, m, 0).earliest().map_or(0, |d| d.timestamp());
    let schedule = ScheduleSnapshot {
        next_event: Some(CalendarEvent {
            title: "Design review".into(),
            start_epoch: at(14, 30),
            end_epoch: at(15, 0),
            location: "Room 4".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let cc = ControlCenterSnapshot {
        now_playing: Some(NowPlaying {
            app: "Sample".into(),
            title: "Night train".into(),
            artist: "The Sleepers".into(),
            status: PlaybackStatus::Playing,
            caps: media_caps::PLAY_PAUSE | media_caps::NEXT | media_caps::PREV,
            art: None,
            gen: 0,
        }),
        ..Default::default()
    };
    let pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 1122, total_secs: 1500, running: true };
    let account = |error: Option<&str>| AiAccountUsage {
        error: error.map(str::to_string),
        windows: if error.is_some() {
            Vec::new()
        } else {
            vec![aether_types::AiWindowLimit { id: "five_hour".into(), used_percent: 24.0, window_mins: 300, ..Default::default() }]
        },
        ..Default::default()
    };
    let ai = AiUsageSnapshot { accounts: vec![account(None), account(None), account(Some("sample"))], ..Default::default() };
    let snap = WidgetSnapshots {
        schedule: &schedule,
        cc: &cc,
        pomo: &pomo,
        ai: &ai,
        now: at(14, 0),
        focus_mins: 25,
        has_calendars: true,
        has_ai_accounts: true,
    };
    let mut card = build_card(id, &snap, width);
    card.menu.clear();
    card
}

/// Layout commands of `id`. A command without an effect is left out.
pub fn layout_menu(cfg: &LauncherWidgetsConfig, id: WidgetId, page_count: usize) -> Vec<MenuCmdSpec> {
    use WidgetLayoutOp as Op;
    let paged = page_count > 1;
    [
        (can_move(cfg, id, -1), "Move left", Some("Ctrl+Shift+Left"), "\u{E72B}", Op::MoveLeft(id)),
        (can_move(cfg, id, 1), "Move right", Some("Ctrl+Shift+Right"), "\u{E72A}", Op::MoveRight(id)),
        (can_resize(cfg, id, true), "Make larger", None, "\u{E740}", Op::MakeLarger(id)),
        (can_resize(cfg, id, false), "Make smaller", None, "\u{E73F}", Op::MakeSmaller(id)),
        (paged, "Previous page", None, "\u{E76B}", Op::PrevPage),
        (paged, "Next page", None, "\u{E76C}", Op::NextPage),
        (true, "Remove widget", None, "\u{E738}", Op::Remove(id)),
        (true, "Hide widgets", None, "\u{ED1A}", Op::HideRow),
        (true, "Manage widgets", None, "\u{E713}", Op::ManageWidgets),
    ]
    .into_iter()
    .filter(|(available, ..)| *available)
    .map(|(_, label, shortcut, glyph, op)| MenuCmdSpec {
        label,
        shortcut,
        glyph,
        destructive: false,
        cmd: WidgetMenuCmd::Layout(op),
    })
    .collect()
}

/// Full context menu: the commands of the widget, then the layout.
pub fn widget_menu(card: &WidgetCard, cfg: &LauncherWidgetsConfig, page_count: usize) -> Vec<MenuCmdSpec> {
    let mut menu = card.menu.clone();
    menu.extend(layout_menu(cfg, card.id, page_count));
    menu
}

/// Footer glance without a subject that a visible widget already shows.
pub fn filter_glance(glance: Option<Glance>, visible_widgets: &[WidgetId]) -> Option<Glance> {
    glance.filter(|g| match g.tab {
        HubTab::Schedule => !visible_widgets.contains(&WidgetId::Schedule),
        HubTab::AiUsage => !visible_widgets.contains(&WidgetId::AiUsage),
        _ => true,
    })
}

// ---------- Contrast ----------

/// Straight-alpha `top` over an opaque `under`, as an opaque color.
pub fn composite(top: u32, under: u32) -> u32 {
    let a = (top & 0xFF) as f32 / 255.0;
    (1..4).fold(0xFF, |out, i| {
        let (t, u) = (((top >> (8 * i)) & 0xFF) as f32, ((under >> (8 * i)) & 0xFF) as f32);
        out | (((t * a + u * (1.0 - a)).round() as u32) << (8 * i))
    })
}

fn luminance(color: u32) -> f32 {
    let lin = |v: f32| if v <= 0.039_28 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    let (r, g, b, _) = ThemePalette::to_rgba_f32(color);
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG 2.x contrast of `fg` painted over `bg`. A translucent `bg` is flattened over black, the
/// dark-theme baseline; pass [`card_surface`] for the surface of a card.
pub fn contrast_ratio(fg: u32, bg: u32) -> f32 {
    let bg = composite(bg, 0x0000_00FF);
    let (a, b) = (luminance(composite(fg, bg)), luminance(bg));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `color` when it reads on `bg` as text, else the main ink.
fn readable(color: u32, pal: &ThemePalette, bg: u32) -> u32 {
    if contrast_ratio(color, bg) >= 4.5 {
        color
    } else {
        pal.text
    }
}

/// Secondary ink on `bg`: `muted`, or `text` where `muted` misses 4.5:1.
pub fn readable_muted(pal: &ThemePalette, bg: u32) -> u32 {
    readable(pal.muted, pal, bg)
}

/// Focus outline on `bg`: `accent`, or `text` where `accent` misses 3:1.
pub fn focus_outline_color(pal: &ThemePalette, bg: u32) -> u32 {
    if contrast_ratio(pal.accent, bg) >= 3.0 {
        pal.accent
    } else {
        pal.text
    }
}

/// Opaque color of `fill` on the launcher panel, over a black desktop.
pub fn card_surface(pal: &ThemePalette, fill: u32) -> u32 {
    composite(fill, composite(pal.panel_bg, 0x0000_00FF))
}

/// `fill`, or its opaque equivalent when a translucent panel over a white desktop would make the
/// text unreadable (Glass at low opacity).
fn legible_fill(pal: &ThemePalette, fill: u32) -> u32 {
    let bright = composite(fill, composite(pal.panel_bg, 0xFFFF_FFFF));
    if contrast_ratio(pal.text, bright) >= 4.5 {
        fill
    } else {
        composite(fill, pal.panel_bg | 0xFF)
    }
}

// ---------- Painting ----------

/// What [`draw_widget_row`] paints.
pub struct WidgetRowView<'a> {
    pub tokens: &'a DesignTokens,
    pub layout: &'a WidgetRowLayout,
    /// Cards built for the widths in `layout`, in any order.
    pub cards: &'a [WidgetCard],
    pub selected: Option<WidgetId>,
    /// Widget reached by keyboard; only this one gets the outline.
    pub focused: Option<WidgetId>,
}

fn clamped(radius: f32, r: Rect) -> f32 {
    radius.min(0.4 * r.w.min(r.h)).max(0.0)
}

/// Draws one page of the row and one hit region for each card and the page button.
pub fn draw_widget_row<A>(
    c: &mut Canvas<A>,
    v: &WidgetRowView<'_>,
    hit_card: impl Fn(WidgetId) -> A,
    hit_page: impl Fn() -> A,
) {
    let pal = v.tokens.palette;
    for slot in &v.layout.cards {
        let Some(card) = v.cards.iter().find(|w| w.id == slot.id) else { continue };
        let on = v.selected == Some(slot.id) || v.focused == Some(slot.id);
        let bg = card_base(c, &pal, slot.rect, on);
        draw_card(c, v.tokens, slot.rect, card, bg);
        if v.focused == Some(slot.id) {
            // Inside the card, so neighbors and dirty rectangles never clip it.
            let r = slot.rect.inset(OUTLINE_W * 0.5, OUTLINE_W * 0.5);
            let radius = clamped(CARD_RADIUS - OUTLINE_W * 0.5, r);
            c.push(Cmd::Stroke { rect: r, radius, color: focus_outline_color(&pal, bg), width: OUTLINE_W });
        }
        c.hit(slot.rect, hit_card(slot.id));
    }
    if let Some(r) = v.layout.page_button {
        card_base(c, &pal, r, false);
        c.text(r, v.layout.page_label(), Font::Small, pal.text, Align::Center);
        c.hit(r, hit_page());
    }
}

/// Fills a borderless card and returns its opaque surface color.
fn card_base<A>(c: &mut Canvas<A>, pal: &ThemePalette, r: Rect, on: bool) -> u32 {
    let fill = legible_fill(pal, if on || c.hovered(&r) { pal.pill_hover } else { pal.pill_bg });
    c.fill(r, clamped(CARD_RADIUS, r), fill);
    card_surface(pal, fill)
}

fn draw_card<A>(c: &mut Canvas<A>, t: &DesignTokens, r: Rect, card: &WidgetCard, bg: u32) {
    let pal = t.palette;
    let muted = readable_muted(&pal, bg);
    let warn = readable(pal.warn, &pal, bg);
    let (small_h, value_h) = line_heights(t);
    let inner = r.inset(CARD_PAD, CARD_PAD);

    let icon = Rect::new(inner.x, inner.y, small_h.min(inner.w), small_h);
    c.text(icon, card.id.glyph(), Font::Icon, muted, Align::Center);
    let topic_x = icon.right() + 6.0;
    let topic = Rect::new(topic_x, inner.y, (inner.right() - topic_x).max(0.0), small_h);
    c.text(topic, card.topic, Font::Small, muted, Align::Left);

    let value = Rect::new(inner.x, topic.bottom() + LINE_GAP, inner.w, value_h);
    let ink = if card.alert { warn } else { pal.text };
    c.text(value, card.value.as_str(), Font::UiBold, ink, Align::Left);

    let line: Vec<&str> = card.detail.iter().chain(&card.context).map(String::as_str).collect();
    if !line.is_empty() {
        let rect = Rect::new(inner.x, value.bottom() + LINE_GAP, inner.w, small_h);
        c.text(rect, line.join(" · "), Font::Small, muted, Align::Left);
    }
    if let Some(p) = card.progress {
        let track = Rect::new(inner.x, inner.bottom() - BAR_H, inner.w, BAR_H);
        c.fill(track, 0.4 * BAR_H, ThemePalette::with_alpha(pal.text, 0x26));
        let done = Rect::new(track.x, track.y, track.w * p, BAR_H);
        if done.w > 0.5 {
            c.fill(done, clamped(0.4 * BAR_H, done), if card.alert { warn } else { muted });
        }
    }
}

// ---------- Selection ----------

/// Selected object of the deck, by stable identity for widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeckSelection {
    Entry(usize),
    Widget(WidgetId),
}

/// Deck selection plus what each group remembers. `default()` is the state on open, after a query
/// is cleared and after a return from Clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeckNav {
    pub selection: DeckSelection,
    pub last_entry: usize,
    pub last_widget: Option<WidgetId>,
}

impl Default for DeckNav {
    fn default() -> Self {
        Self { selection: DeckSelection::Entry(0), last_entry: 0, last_widget: None }
    }
}

impl DeckNav {
    /// Selects an ordinary entry, for a click or a step.
    pub fn select_entry(self, idx: usize) -> Self {
        Self { selection: DeckSelection::Entry(idx), last_entry: idx, ..self }
    }

    /// Selects a widget and keeps the ordinary entry to return to.
    pub fn select_widget(self, id: WidgetId) -> Self {
        Self { selection: DeckSelection::Widget(id), last_widget: Some(id), ..self }
    }

    /// Drops references to objects that disappeared; the first entry is the fallback.
    pub fn reconcile(self, entry_count: usize, widgets: &[WidgetId]) -> Self {
        let mut nav = self;
        nav.last_widget = nav.last_widget.filter(|w| widgets.contains(w));
        if nav.last_entry >= entry_count {
            nav.last_entry = 0;
        }
        match nav.selection {
            DeckSelection::Widget(w) if !widgets.contains(&w) => nav.select_entry(0),
            DeckSelection::Entry(i) if i >= entry_count => nav.select_entry(0),
            _ => nav,
        }
    }
}

/// State after one arrow key. `widgets` lists every page in order; show the page of the new
/// selection with [`WidgetRowLayout::page_of`].
pub fn step_deck_selection(nav: DeckNav, entries: &[IdleEntry], widgets: &[WidgetId], key: IdleKey) -> DeckNav {
    let valid = nav.reconcile(entries.len(), widgets);
    if valid.selection != nav.selection {
        // The object under the key is gone: recover first, never act on a replacement.
        return valid;
    }
    match valid.selection {
        DeckSelection::Entry(i) => {
            let pins = pin_count(entries);
            let top = i < pins || (pins == 0 && i == 0);
            match valid.last_widget.or(widgets.first().copied()) {
                Some(w) if key == IdleKey::Up && top => DeckNav { last_entry: i, ..valid }.select_widget(w),
                _ => valid.select_entry(step_idle(entries, i, key)),
            }
        }
        DeckSelection::Widget(w) => {
            let at = widgets.iter().position(|x| *x == w).unwrap_or(0);
            match key {
                IdleKey::Left => valid.select_widget(widgets[at.saturating_sub(1)]),
                IdleKey::Right => valid.select_widget(widgets[(at + 1).min(widgets.len() - 1)]),
                IdleKey::Down => valid.select_entry(valid.last_entry),
                IdleKey::Up => valid.select_entry(entries.len().saturating_sub(1)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{Config, LauncherAction, SurfaceStyle, ThemeName};
    use WidgetId::{AiUsage, Focus, NowPlaying as Media, Schedule};

    const WIDTH: f32 = 720.0;
    const EPS: f32 = 0.01;

    fn cfg(items: &[(&str, u8)]) -> LauncherWidgetsConfig {
        let items = items.iter().map(|(id, weight)| LauncherWidgetItem { id: (*id).into(), weight: *weight }).collect();
        LauncherWidgetsConfig { enabled: true, items }
    }

    fn cfg_of(items: &[(WidgetId, u8)]) -> LauncherWidgetsConfig {
        cfg(&items.iter().map(|(id, w)| (id.id(), *w)).collect::<Vec<_>>())
    }

    fn raw(c: &LauncherWidgetsConfig) -> Vec<(&str, u8)> {
        c.items.iter().map(|i| (i.id.as_str(), i.weight)).collect()
    }

    fn entry(n: usize, pinned: bool) -> IdleEntry {
        IdleEntry {
            title: format!("E{n}"),
            action: LauncherAction::LaunchApp { path: format!("{n}"), args: None },
            icon: None,
            hint: String::new(),
            pinned,
            frequent: false,
        }
    }

    /// `pins` pins, then as many suggestions as `idle_entries` offers.
    fn deck(pins: usize) -> Vec<IdleEntry> {
        let rows = if pins > 0 { crate::start_deck::ROWS_WITH_PINS } else { crate::start_deck::ROWS_ALONE };
        (0..pins + rows).map(|n| entry(n, n < pins)).collect()
    }

    fn layout(items: &[(WidgetId, u8)], page: usize, min: f32) -> WidgetRowLayout {
        layout_widget_row(items, page, 1.0, min, 0.0)
    }

    fn weighted(weights: &[u8]) -> Vec<(WidgetId, u8)> {
        WidgetId::ALL.into_iter().zip(weights.iter().copied()).collect()
    }

    /// Owned data behind a [`WidgetSnapshots`].
    struct Data {
        schedule: ScheduleSnapshot,
        cc: ControlCenterSnapshot,
        pomo: PomodoroSnapshot,
        ai: AiUsageSnapshot,
        connected: bool,
    }

    impl Default for Data {
        fn default() -> Self {
            Self {
                schedule: Default::default(),
                cc: Default::default(),
                pomo: Default::default(),
                ai: Default::default(),
                connected: true,
            }
        }
    }

    impl Data {
        fn card(&self, id: WidgetId, width: f32) -> WidgetCard {
            let snap = WidgetSnapshots {
                schedule: &self.schedule,
                cc: &self.cc,
                pomo: &self.pomo,
                ai: &self.ai,
                now: at(5, 14, 0),
                focus_mins: 25,
                has_calendars: self.connected,
                has_ai_accounts: self.connected,
            };
            build_card(id, &snap, width)
        }
    }

    fn at(day: u32, h: u32, m: u32) -> i64 {
        Local.with_ymd_and_hms(2026, 1, day, h, m, 0).earliest().unwrap().timestamp()
    }

    fn event(title: &str, start: i64) -> CalendarEvent {
        CalendarEvent {
            title: title.into(),
            start_epoch: start,
            end_epoch: start + 1800,
            location: "Room 4".into(),
            ..Default::default()
        }
    }

    fn playing(status: PlaybackStatus, caps: u8) -> ControlCenterSnapshot {
        let np = NowPlaying {
            app: "Player".into(),
            title: "Night train".into(),
            artist: "The Sleepers".into(),
            status,
            caps,
            art: None,
            gen: 1,
        };
        ControlCenterSnapshot { now_playing: Some(np), ..Default::default() }
    }

    fn fleet(errors: &[bool]) -> AiUsageSnapshot {
        let account = |e: &bool| AiAccountUsage {
            error: e.then(|| "x".to_string()),
            windows: if *e {
                Vec::new()
            } else {
                vec![aether_types::AiWindowLimit { id: "five_hour".into(), used_percent: 0.0, window_mins: 300, ..Default::default() }]
            },
            ..Default::default()
        };
        AiUsageSnapshot { accounts: errors.iter().map(account).collect(), ..Default::default() }
    }

    fn labels(menu: &[MenuCmdSpec]) -> Vec<&str> {
        menu.iter().map(|m| m.label).collect()
    }

    // ---------- Types and config ----------

    #[test]
    fn ids_round_trip_and_in_place_actions_keep_the_launcher_open() {
        for id in WidgetId::ALL {
            assert_eq!(WidgetId::from_id(id.id()), Some(id));
            assert!(!id.label().is_empty() && id.glyph().chars().count() == 1);
        }
        assert_eq!(WidgetId::from_id("weather"), None);
        use WidgetAction as A;
        for a in [A::Media(MediaCmd::Next), A::FocusStart, A::FocusPauseResume, A::FocusReset] {
            assert!(a.keeps_launcher_open());
        }
        for a in [A::OpenHub(HubTab::Schedule), A::OpenControlCenter, A::ManageWidgets] {
            assert!(!a.keeps_launcher_open());
        }
    }

    #[test]
    fn visible_items_ignore_unknown_and_duplicate_entries_and_illegal_ratios() {
        let c = cfg(&[("weather", 9), ("focus", 1), ("focus", 3), ("schedule", 2)]);
        assert_eq!(visible_items(&c), [(Focus, 1), (Schedule, 2)]);
        for bad in [[0, 1], [2, 2], [1, 4]] {
            assert_eq!(visible_items(&cfg_of(&weighted(&bad))), weighted(&[1, 1]));
        }
        assert_eq!(visible_items(&cfg_of(&weighted(&[2, 1, 1, 1]))), weighted(&[1, 1, 1, 1]));
        assert_eq!(
            visible_items(&LauncherWidgetsConfig::default()),
            [(Media, 1), (Focus, 1), (Schedule, 1), (AiUsage, 1)]
        );
        assert!(visible_items(&LauncherWidgetsConfig { enabled: true, items: Vec::new() }).is_empty());
        for ratio in (1..=4).flat_map(legal_ratios) {
            assert_eq!(visible_items(&cfg_of(&weighted(ratio))), weighted(ratio));
        }
    }

    #[test]
    fn toggling_resets_known_weights_and_keeps_unknown_entries() {
        let mut c = cfg(&[("schedule", 3), ("weather", 7), ("focus", 1)]);
        assert!(toggle_widget(&mut c, AiUsage));
        assert_eq!(raw(&c), [("schedule", 1), ("weather", 7), ("focus", 1), ("ai_usage", 1)]);
        assert!(resize_widget(&mut c, Focus, true));
        assert!(toggle_widget(&mut c, Schedule));
        assert_eq!(raw(&c), [("weather", 7), ("focus", 1), ("ai_usage", 1)]);
        // Removing a duplicated widget never reveals its second copy.
        let mut dup = cfg(&[("focus", 1), ("focus", 1), ("schedule", 1)]);
        assert!(toggle_widget(&mut dup, Focus));
        assert_eq!(raw(&dup), [("schedule", 1)]);
    }

    #[test]
    fn moving_carries_the_width_and_skips_unknown_entries() {
        let mut c = cfg(&[("schedule", 3), ("weather", 7), ("focus", 1)]);
        assert!(!can_move(&c, Schedule, -1) && !can_move(&c, Focus, 1));
        assert!(!can_move(&c, AiUsage, 1) && !can_move(&c, Focus, 0));
        let before = c.clone();
        assert!(!move_widget(&mut c, Schedule, -1));
        assert_eq!(c, before);
        assert!(move_widget(&mut c, Schedule, 1));
        assert_eq!(raw(&c), [("focus", 1), ("weather", 7), ("schedule", 3)]);
        assert!(move_widget(&mut c, Schedule, -1));
        assert_eq!(c, before);

        let mut three = cfg(&[("schedule", 2), ("focus", 1), ("ai_usage", 1)]);
        assert!(move_widget(&mut three, Schedule, 2));
        assert_eq!(raw(&three), [("focus", 1), ("ai_usage", 1), ("schedule", 2)]);

        // A move saves exactly the order and widths on screen.
        let mut messy = cfg(&[("schedule", 9), ("schedule", 1), ("focus", 9)]);
        assert!(move_widget(&mut messy, Schedule, 1));
        assert_eq!(raw(&messy), [("focus", 1), ("schedule", 1)]);
    }

    #[test]
    fn resizing_walks_the_legal_ratios() {
        let mut c = cfg(&[("schedule", 1), ("weather", 7), ("focus", 3)]);
        let mut seen = vec![[1, 3]];
        while resize_widget(&mut c, Schedule, true) {
            seen.push([c.items[0].weight, c.items[2].weight]);
        }
        assert_eq!(seen, [[1, 3], [1, 2], [1, 1], [2, 1], [3, 1]]);
        assert!(!can_resize(&c, Schedule, true) && can_resize(&c, Schedule, false) && can_resize(&c, Focus, true));
        assert_eq!(c.items[1].weight, 7);

        let mut t = cfg(&[("schedule", 1), ("focus", 1), ("ai_usage", 1)]);
        assert!(resize_widget(&mut t, Focus, false));
        assert_eq!(raw(&t), [("schedule", 1), ("focus", 1), ("ai_usage", 2)]);
        assert!(!can_resize(&t, Focus, false));
        assert!(resize_widget(&mut t, Focus, true) && resize_widget(&mut t, Focus, true));
        assert_eq!(raw(&t), [("schedule", 1), ("focus", 2), ("ai_usage", 1)]);
        assert!(!can_resize(&t, Focus, true));

        for fixed in [&[1][..], &[1, 1, 1, 1]] {
            let c = cfg_of(&weighted(fixed));
            assert!(!can_resize(&c, Schedule, true) && !can_resize(&c, Schedule, false));
        }
    }

    #[test]
    fn undo_restores_the_exact_layout() {
        let mut c = cfg(&[("schedule", 2), ("weather", 7), ("focus", 1), ("ai_usage", 1)]);
        let before = c.clone();
        assert_eq!(remove_widget(&mut c, Media), None);
        assert_eq!(c, before);
        let undo = remove_widget(&mut c, Focus).unwrap();
        assert_eq!(raw(&c), [("schedule", 1), ("weather", 7), ("ai_usage", 1)]);
        c.items = undo;
        assert_eq!(c, before);
    }

    // ---------- Layout ----------

    #[test]
    fn every_ratio_pin_count_and_scale_fits_without_overlap() {
        let ratios: Vec<&[u8]> = (1..=4).flat_map(|n| legal_ratios(n).iter().copied()).collect();
        assert_eq!(ratios.len(), 11);
        for ratio in ratios {
            for pins in 0..=MAX_PINS {
                for scale in [1.0, 1.5, 2.0] {
                    let row = layout_widget_row(&weighted(ratio), 0, scale, MIN_CARD_W, 0.0);
                    assert!(row.page_button.is_none() && row.page_count == 1 && row.slot_count == ratio.len());
                    assert!((row.cards[0].rect.x - ROW_X).abs() < EPS);
                    assert!((row.cards.last().unwrap().rect.right() - (ROW_X + ROW_W)).abs() < EPS);
                    for pair in row.cards.windows(2) {
                        assert!((pair[1].rect.x - pair[0].rect.right() - GAP).abs() < EPS, "{ratio:?} @{scale}");
                    }
                    for card in &row.cards {
                        let px = card.rect.x * scale;
                        assert!((px - px.round()).abs() < EPS, "edge off the pixel grid: {px}");
                    }

                    let entries = cap_deck_entries(deck(pins), row.slot_count);
                    assert_eq!(pin_count(&entries), pins);
                    let mut rects: Vec<Rect> = row.cards.iter().map(|s| s.rect).collect();
                    rects.extend((0..entries.len()).map(|i| shifted_entry_rect(&entries, i, WIDTH, 0.0)));
                    assert!(rects.len() <= MAX_DECK_ENTRIES, "{} hits", rects.len());
                    for (i, a) in rects.iter().enumerate() {
                        // Suggestion rows keep the wider inset of the existing deck.
                        let inset = if i < row.cards.len() + pins { ROW_X } else { crate::start_deck::ROW_INSET };
                        assert!(a.x >= inset - EPS && a.right() <= WIDTH - inset + EPS, "{a:?}");
                        assert!(a.y >= ROW_Y && a.bottom() <= BODY_BOTTOM, "{a:?}");
                        for b in &rects[i + 1..] {
                            assert!(a.intersect(b).is_none_or(|o| o.w < EPS || o.h < EPS), "{a:?} {b:?}");
                        }
                    }
                }
            }
        }
        assert_eq!(layout(&[], 0, MIN_CARD_W), WidgetRowLayout::default());
        let equal = |n: usize| layout(&weighted(&vec![1; n]), 0, MIN_CARD_W).cards[0].rect.w;
        assert_eq!([equal(1), equal(2), equal(3), equal(4)], [688.0, 340.0, 224.0, 166.0]);
    }

    #[test]
    fn shifted_entries_match_the_design_and_capping_drops_tools_first() {
        let y = |pins: usize, i: usize| shifted_entry_rect(&deck(pins), i, WIDTH, 0.0);
        assert_eq!((y(7, 0).y, y(7, 6).bottom()), (SHIFTED_PIN_Y, 278.0));
        assert_eq!((y(7, 7).y, y(7, 11).bottom()), (SHIFTED_SUGGESTED_WITH_PINS_Y, 498.0));
        assert_eq!((y(0, 0).y, y(0, 7).bottom()), (SHIFTED_SUGGESTED_ALONE_Y, 494.0));

        let capped = cap_deck_entries(deck(7), 4);
        assert_eq!(capped.len(), 8);
        assert_eq!(capped[7], deck(7)[7]);
        assert_eq!(cap_deck_entries(deck(3), 0), deck(3));
        assert_eq!(cap_deck_entries(deck(7), 9).len(), 7);

        // A taller row removes trailing suggestions, never pins.
        let tall = trim_to_body(deck(7), WIDTH, 40.0);
        assert!(pin_count(&tall) == 7 && tall.len() < 12);
        assert!(shifted_entry_rect(&tall, tall.len() - 1, WIDTH, 40.0).bottom() <= BODY_BOTTOM);
        assert_eq!(trim_to_body(deck(7), WIDTH, 0.0), deck(7));
    }

    #[test]
    fn narrow_cards_paginate_with_a_stable_page_size() {
        let four = weighted(&[1, 1, 1, 1]);
        // Four cards are 166 DIP wide; next to the button, three are 195, two 296 and one 600.
        for (min, per_page, pages) in [(170.0, 3, 2), (200.0, 2, 2), (400.0, 1, 4), (9999.0, 1, 4)] {
            for page in 0..pages + 2 {
                let row = layout(&four, page, min);
                assert_eq!((row.page_count, row.max_per_page, row.slot_count), (pages, per_page, per_page + 1));
                assert_eq!(row.page, page.min(pages - 1));
                let btn = row.page_button.unwrap();
                assert_eq!(btn, Rect::new(624.0, ROW_Y, PAGE_BTN_W, ROW_H));
                assert!((row.cards.last().unwrap().rect.right() + GAP - btn.x).abs() < EPS);
                let shown: Vec<_> = row.cards.iter().map(|s| s.id).collect();
                assert_eq!(shown, WidgetId::ALL.chunks(per_page).nth(row.page).unwrap());
                for id in shown {
                    assert_eq!(row.page_of(&four, id), row.page);
                }
            }
        }
        let row = layout(&four, 0, 200.0);
        assert_eq!((row.page_label().as_str(), row.next_page(), row.prev_page()), ("1 / 2", 1, 1));
        assert_eq!(row.page_accessible_name(), "Next page, page 1 of 2");
        assert_eq!(layout(&four, 1, 200.0).next_page(), 0);

        // Weights are normalized within a page only.
        let weights = |page| -> Vec<u8> {
            layout(&weighted(&[1, 1, 2]), page, 180.0).cards.iter().map(|c| c.weight).collect()
        };
        assert_eq!((weights(0), weights(1)), (vec![1, 1], vec![1]));
        // One widget has nowhere to page to.
        assert!(layout(&weighted(&[1]), 0, 9999.0).page_button.is_none());
    }

    #[test]
    fn large_text_grows_the_row_and_the_minimum_width() {
        let mut c = Config::default();
        let base = DesignTokens::from_config(&c);
        assert_eq!((min_card_width(&base), row_height_extra(&base)), (MIN_CARD_W, 0.0));
        c.typography.ui_scale = 1.35;
        c.typography.base_font_size = 18.0;
        let big = DesignTokens::from_config(&c);
        let (min, extra) = (min_card_width(&big), row_height_extra(&big));
        assert!(min > MIN_CARD_W && extra > 0.0);
        let row = layout_widget_row(&weighted(&[1, 1, 1, 1]), 0, 1.0, min, extra);
        assert!(row.page_count > 1 && row.cards.iter().all(|s| s.rect.h == ROW_H + extra));
        let entries = trim_to_body(cap_deck_entries(deck(7), row.slot_count), WIDTH, extra);
        assert!((0..entries.len()).all(|i| {
            let r = shifted_entry_rect(&entries, i, WIDTH, extra);
            r.y >= row.cards[0].rect.bottom() && r.bottom() <= BODY_BOTTOM
        }));
    }

    // ---------- Content ----------

    #[test]
    fn schedule_prefers_the_current_event_and_keeps_the_time() {
        let mut d = Data::default();
        d.schedule.next_event = Some(event("Design review", at(5, 14, 30)));
        let small = d.card(Schedule, 166.0);
        assert_eq!((small.value.as_str(), small.detail, small.context), ("14:30 · Design review", None, None));
        assert_eq!(small.accessible_name, "Schedule, 14:30, Design review, Room 4");
        let mid = d.card(Schedule, DETAIL_W);
        assert_eq!((mid.value.as_str(), mid.detail.as_deref(), mid.context), ("14:30", Some("Design review"), None));
        assert_eq!(d.card(Schedule, CONTEXT_W).context.as_deref(), Some("Room 4"));
        assert_eq!(mid.action, WidgetAction::OpenHub(HubTab::Schedule));

        d.schedule.current_event = Some(event("Standup", at(5, 13, 45)));
        assert_eq!(d.card(Schedule, 688.0).value, "Now");
        d.schedule.current_event = Some(CalendarEvent { all_day: true, ..event("Holiday", at(4, 0, 0)) });
        assert_eq!(d.card(Schedule, 688.0).value, "All day");
        d.schedule.current_event = None;
        // Another day is always named: 6 January 2026 is a Tuesday.
        d.schedule.next_event = Some(event("Planning", at(6, 9, 0)));
        assert_eq!(d.card(Schedule, 688.0).value, "Tue 09:00");
        d.schedule.next_event = Some(CalendarEvent { all_day: true, ..event("Trip", at(6, 0, 0)) });
        assert_eq!(d.card(Schedule, 688.0).value, "Tue all day");
    }

    #[test]
    fn empty_schedule_states_are_specific() {
        let mut d = Data::default();
        assert_eq!(d.card(Schedule, 166.0).value, "No upcoming events");
        d.schedule.feed_errors = vec!["timeout".into()];
        let failed = d.card(Schedule, 166.0);
        assert!(failed.alert && failed.value == "Calendar sync failed");
        d.schedule.next_event = Some(event("Review", at(5, 15, 0)));
        let stale = d.card(Schedule, 688.0);
        assert_eq!(stale.context.as_deref(), Some("Sync failed"));
        assert!(stale.accessible_name.ends_with("calendar sync failed") && !stale.accessible_name.contains("timeout"));
        let off = Data { connected: false, ..Default::default() }.card(Schedule, 166.0);
        assert_eq!((off.value.as_str(), off.action), ("Connect calendar", WidgetAction::OpenHub(HubTab::Schedule)));
    }

    #[test]
    fn media_offers_only_supported_commands() {
        let all = media_caps::PLAY_PAUSE | media_caps::NEXT | media_caps::PREV;
        let d = Data { cc: playing(PlaybackStatus::Playing, all), ..Default::default() };
        let wide = d.card(Media, CONTEXT_W);
        assert_eq!(wide.value, "Night train");
        assert_eq!((wide.detail.as_deref(), wide.context.as_deref()), (Some("Playing"), Some("The Sleepers")));
        assert_eq!(wide.action, WidgetAction::Media(MediaCmd::PlayPause));
        assert_eq!(labels(&wide.menu), ["Pause", "Previous", "Next", "Open Sound"]);
        assert_eq!(d.card(Media, 319.0).context, None);

        let d = Data { cc: playing(PlaybackStatus::Paused, media_caps::NEXT), ..Default::default() };
        let card = d.card(Media, 166.0);
        assert_eq!((card.value.as_str(), card.action), ("Paused · Night train", WidgetAction::OpenHub(HubTab::Audio)));
        assert_eq!(labels(&card.menu), ["Open Sound", "Next"]);
        let d = Data { cc: playing(PlaybackStatus::Paused, all), ..Default::default() };
        assert_eq!(d.card(Media, 166.0).menu[0].label, "Play");

        let none = Data::default().card(Media, 688.0);
        assert_eq!((none.value.as_str(), none.action), ("Nothing playing", WidgetAction::OpenHub(HubTab::Audio)));
        assert_eq!(labels(&none.menu), ["Open Sound"]);
    }

    #[test]
    fn focus_follows_the_timer() {
        let idle = Data::default().card(Focus, DETAIL_W);
        assert_eq!((idle.value.as_str(), idle.progress, idle.action), ("25:00", None, WidgetAction::FocusStart));
        assert_eq!(labels(&idle.menu), ["Start", "Open Today"]);
        let timer = |phase, running| Data {
            pomo: PomodoroSnapshot { phase, remaining_secs: 1122, total_secs: 1500, running },
            ..Default::default()
        };
        let run = timer(PomodoroPhase::Focus, true).card(Focus, 166.0);
        assert_eq!((run.value.as_str(), run.action), ("Focus · 18:42", WidgetAction::FocusPauseResume));
        assert!((run.progress.unwrap() - 0.252).abs() < 1e-3);
        assert_eq!(labels(&run.menu), ["Pause", "Open Today", "Reset timer…"]);
        assert!(run.menu[2].destructive && run.menu.iter().filter(|m| m.destructive).count() == 1);
        let paused = timer(PomodoroPhase::Break, false);
        assert_eq!(paused.card(Focus, 166.0).value, "Paused · 18:42");
        let paused = paused.card(Focus, DETAIL_W);
        assert_eq!((paused.detail.as_deref(), paused.menu[0].label), (Some("Break paused"), "Resume"));
        assert_eq!(paused.accessible_name, "Focus, Break paused, 18:42 remaining");
    }

    #[test]
    fn ai_usage_distinguishes_its_states() {
        let card = |ai, connected, w| Data { ai, connected, ..Default::default() }.card(AiUsage, w);
        assert_eq!(card(fleet(&[]), false, 166.0).value, "Not configured");
        assert_eq!(card(fleet(&[]), true, 166.0).value, "No usage data yet");
        let some = card(fleet(&[false, false, true]), true, DETAIL_W);
        assert_eq!((some.value.as_str(), some.detail.as_deref()), ("2 of 3 ready", Some("1 check failed")));
        assert!(!some.alert && (some.progress.unwrap() - 2.0 / 3.0).abs() < 1e-4);
        assert_eq!(some.action, WidgetAction::OpenHub(HubTab::AiUsage));
        assert_eq!(card(fleet(&[false]), true, DETAIL_W).detail.as_deref(), Some("Best account 100% left"));

        let failed = card(fleet(&[true, true]), true, DETAIL_W);
        assert!(failed.alert && failed.progress == Some(0.0) && failed.detail.as_deref() == Some("Check failed"));
        assert_eq!(card(fleet(&[true]), true, 166.0).value, "Check failed");

        let mut spent = fleet(&[false]);
        spent.accounts[0].windows = vec![aether_types::AiWindowLimit { used_percent: 100.0, ..Default::default() }];
        let out = card(spent, true, DETAIL_W);
        assert_eq!((out.value.as_str(), out.detail.as_deref()), ("0 of 1 ready", Some("No capacity left")));
        assert!(out.alert);

        let mut old = fleet(&[false]);
        old.last_updated_epoch = (at(5, 14, 0) - 2 * 3600) as u64;
        assert_eq!(card(old, true, CONTEXT_W).context.as_deref(), Some("Updated 2h ago"));

        // Account with no live windows reports "Needs refresh" instead of fabricating 100% left.
        let windowless = AiUsageSnapshot {
            accounts: vec![AiAccountUsage { label: "Claude".into(), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(card(windowless, true, DETAIL_W).detail.as_deref(), Some("Needs refresh"));
    }

    #[test]
    fn samples_are_complete_and_inert() {
        let values = WidgetId::ALL.map(|id| build_sample_card(id, DETAIL_W).value);
        assert_eq!(values, ["14:30", "Night train", "18:42", "2 of 3 ready"]);
        for id in WidgetId::ALL {
            let card = build_sample_card(id, 166.0);
            assert!(card.id == id && card.menu.is_empty() && card.detail.is_none());
        }
    }

    #[test]
    fn menus_list_widget_commands_then_effective_layout_commands() {
        let c = cfg(&[("schedule", 1), ("focus", 1)]);
        let d = Data { cc: playing(PlaybackStatus::Playing, media_caps::NEXT), ..Default::default() };
        let menu = widget_menu(&d.card(Schedule, 340.0), &c, 1);
        assert_eq!(
            labels(&menu),
            ["Open Schedule", "Move right", "Make larger", "Make smaller", "Remove widget", "Hide widgets", "Manage widgets"]
        );
        assert_eq!((menu[0].shortcut, menu[1].shortcut), (Some("Enter"), Some("Ctrl+Shift+Right")));
        for id in WidgetId::ALL {
            let card = d.card(id, 340.0);
            assert_eq!(card.menu[0].cmd, WidgetMenuCmd::Action(card.action), "{id:?}");
        }
        let paged = layout_menu(&c, Focus, 2);
        assert!(labels(&paged).contains(&"Previous page") && labels(&paged).contains(&"Next page"));
    }

    #[test]
    fn the_footer_never_repeats_a_visible_widget() {
        let glance = |tab| Some(Glance { text: "x".into(), alert: false, tab });
        assert_eq!(filter_glance(glance(HubTab::Schedule), &[Schedule]), None);
        assert_eq!(filter_glance(glance(HubTab::AiUsage), &[Schedule, AiUsage]), None);
        assert_eq!(filter_glance(glance(HubTab::AiUsage), &[Schedule]), glance(HubTab::AiUsage));
        assert_eq!(filter_glance(glance(HubTab::Schedule), &[]), glance(HubTab::Schedule));
        assert_eq!(filter_glance(None, &WidgetId::ALL), None);
    }

    // ---------- Contrast and painting ----------

    #[test]
    fn text_and_outline_are_readable_in_every_theme() {
        assert!((contrast_ratio(0xFFFF_FFFF, 0x0000_00FF) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(0xFFFF_FF00, 0x1234_56FF) - 1.0).abs() < 0.01, "transparent ink is invisible");
        for theme in ThemeName::all() {
            let pal = theme.palette();
            for fill in [pal.pill_bg, pal.pill_hover] {
                for bg in [fill, card_surface(&pal, fill)] {
                    let muted = readable_muted(&pal, bg);
                    assert!(muted == pal.muted || contrast_ratio(pal.muted, bg) < 4.5);
                    for ink in [muted, pal.text, readable(pal.warn, &pal, bg)] {
                        assert!(contrast_ratio(ink, bg) >= 4.5, "{theme:?} {ink:08X} on {bg:08X}");
                    }
                    assert!(contrast_ratio(focus_outline_color(&pal, bg), bg) >= 3.0, "{theme:?}");
                }
                assert_eq!(legible_fill(&pal, fill), fill, "{theme:?} keeps its tokens");
            }
        }
        let tn = ThemeName::TokyoNight.palette();
        assert_eq!(readable_muted(&tn, card_surface(&tn, tn.pill_hover)), tn.text);
    }

    #[test]
    fn low_opacity_glass_gets_an_opaque_backing() {
        for theme in ThemeName::all() {
            let mut c = Config { theme: *theme, opacity: 0.5, ..Config::default() };
            c.appearance.surface_style = SurfaceStyle::Glass;
            let pal = DesignTokens::from_config(&c).palette;
            for token in [pal.pill_bg, pal.pill_hover] {
                let fill = legible_fill(&pal, token);
                for desktop in [0x0000_00FF, 0xFFFF_FFFF] {
                    let bg = composite(fill, composite(pal.panel_bg, desktop));
                    assert!(contrast_ratio(pal.text, bg) >= 4.5, "{theme:?}");
                }
            }
        }
    }

    type Painted = Canvas<Option<WidgetId>>;

    /// Four sample cards; a hit carries its widget, or `None` for the page button.
    fn draw(theme: ThemeName, min: f32, mouse: Option<(f32, f32)>, selected: Option<WidgetId>, keyboard: bool) -> Painted {
        let tokens = DesignTokens::from_config(&Config { theme, ..Config::default() });
        let row = layout(&weighted(&[1, 1, 1, 1]), 0, min);
        let cards: Vec<_> = row.cards.iter().map(|s| build_sample_card(s.id, s.rect.w)).collect();
        let mut c = Canvas::new(theme, mouse);
        let focused = selected.filter(|_| keyboard);
        let view = WidgetRowView { tokens: &tokens, layout: &row, cards: &cards, selected, focused };
        draw_widget_row(&mut c, &view, Some, || None);
        c
    }

    fn strokes(c: &Painted) -> Vec<(Rect, f32)> {
        let stroke = |cmd: &Cmd| match cmd {
            Cmd::Stroke { rect, width, .. } => Some((*rect, *width)),
            _ => None,
        };
        c.cmds.iter().filter_map(stroke).collect()
    }

    fn fill_of(c: &Painted, r: Rect) -> Option<u32> {
        c.cmds.iter().find_map(|cmd| match cmd {
            Cmd::Fill { rect, color, .. } if *rect == r => Some(*color),
            _ => None,
        })
    }

    #[test]
    fn the_row_is_borderless_clamped_and_outlined_only_for_the_keyboard() {
        for theme in ThemeName::all() {
            let pal = DesignTokens::from_config(&Config { theme: *theme, ..Config::default() }).palette;
            for min in [MIN_CARD_W, 200.0] {
                let rest = draw(*theme, min, None, None, false);
                assert!(strokes(&rest).is_empty());
                for cmd in &rest.cmds {
                    let (Cmd::Fill { rect, .. } | Cmd::Text { rect, .. }) = cmd else { panic!("unexpected {cmd:?}") };
                    if let Cmd::Fill { radius, .. } = cmd {
                        assert!(*radius <= 0.4 * rect.w.min(rect.h) + 1e-4, "{cmd:?}");
                    }
                    let inside = |card: &Rect| {
                        let x = rect.x >= card.x && rect.right() <= card.right() + EPS;
                        x && rect.y >= card.y && rect.bottom() <= card.bottom() + EPS
                    };
                    assert!(rest.hits.iter().any(|(card, _)| inside(card)), "{cmd:?}");
                }
            }
            let rest = draw(*theme, MIN_CARD_W, None, None, false);
            assert_eq!(rest.hits.iter().map(|h| h.1).collect::<Vec<_>>(), WidgetId::ALL.map(Some));
            let (first, second) = (rest.hits[0].0, rest.hits[1].0);
            assert_eq!(fill_of(&rest, first), Some(pal.pill_bg));

            let hover = draw(*theme, MIN_CARD_W, Some((20.0, 80.0)), Some(Media), false);
            assert!(strokes(&hover).is_empty(), "pointer selection has no outline");
            assert_eq!((fill_of(&hover, first), fill_of(&hover, second)), (Some(pal.pill_hover), Some(pal.pill_hover)));

            let focus = strokes(&draw(*theme, MIN_CARD_W, None, Some(Media), true));
            assert_eq!(focus, [(second.inset(1.0, 1.0), OUTLINE_W)]);
        }
    }

    #[test]
    fn a_paged_row_draws_its_button_where_it_is_hit() {
        let c = draw(ThemeName::Slate, 200.0, None, None, false);
        let (btn, action) = c.hits.last().unwrap();
        assert_eq!((c.hits.len(), *action, btn.w), (3, None, PAGE_BTN_W));
        let label = |cmd: &Cmd| matches!(cmd, Cmd::Text { text, rect, .. } if &**text == "1 / 2" && rect == btn);
        assert!(c.cmds.iter().any(label));
    }

    // ---------- Selection ----------

    const ROW: [WidgetId; 4] = WidgetId::ALL;

    fn walk(nav: DeckNav, pins: usize, widgets: &[WidgetId], keys: &[IdleKey]) -> DeckNav {
        keys.iter().fold(nav, |n, k| step_deck_selection(n, &deck(pins), widgets, *k))
    }

    #[test]
    fn up_enters_the_row_and_down_restores_the_entry() {
        use DeckSelection::{Entry, Widget};
        use IdleKey::{Down, Left, Right, Up};
        let start = DeckNav::default();
        assert_eq!(start.selection, Entry(0));
        let third = walk(start, 4, &ROW, &[Right, Right, Up]);
        assert_eq!((third.selection, third.last_entry), (Widget(Schedule), 2));
        assert_eq!(walk(third, 4, &ROW, &[Down]).selection, Entry(2));
        // The last widget is remembered.
        let back = walk(third, 4, &ROW, &[Right, Right, Down, Up]);
        assert_eq!(back.selection, Widget(Focus));
        // Without pins only the first row enters; other rows walk as before.
        assert_eq!(walk(start, 0, &ROW, &[Up]).selection, Widget(Schedule));
        assert_eq!(walk(start, 0, &ROW, &[Down, Down, Up]).selection, Entry(1));
        assert_eq!(walk(start, 3, &ROW, &[Down, Up]).selection, Entry(0));
        // Up leaves to the last suggestion, whose Down wraps to the first entry.
        assert_eq!(walk(third, 4, &ROW, &[Up]).selection, Entry(8));
        assert_eq!(walk(third, 4, &ROW, &[Up, Down]).selection, Entry(0));
        // No row: the existing deck, unchanged.
        for key in [Left, Right, Up, Down] {
            for i in 0..9 {
                assert_eq!(walk(start.select_entry(i), 4, &[], &[key]).selection, Entry(step_idle(&deck(4), i, key)));
            }
        }
    }

    #[test]
    fn left_and_right_stop_at_the_ends_and_cross_pages() {
        use IdleKey::{Left, Right};
        let items = weighted(&[1, 1, 1, 1]);
        let page = |nav: DeckNav| match nav.selection {
            DeckSelection::Widget(w) => layout(&items, 0, 200.0).page_of(&items, w),
            DeckSelection::Entry(_) => panic!("left the row"),
        };
        let first = DeckNav::default().select_widget(Schedule);
        assert_eq!(walk(first, 2, &ROW, &[Left]), first);
        let mut nav = first;
        let mut pages = vec![page(nav)];
        for _ in 0..4 {
            nav = walk(nav, 2, &ROW, &[Right]);
            pages.push(page(nav));
        }
        assert_eq!((nav.selection, pages), (DeckSelection::Widget(AiUsage), vec![0, 0, 1, 1, 1]));
        assert_eq!(page(walk(nav, 2, &ROW, &[Left, Left])), 0);
    }

    #[test]
    fn missing_objects_fall_back_to_the_first_entry() {
        use DeckSelection::Entry;
        const KEYS: [IdleKey; 4] = [IdleKey::Left, IdleKey::Right, IdleKey::Up, IdleKey::Down];
        let nav = DeckNav::default().select_entry(3).select_widget(Media);
        for key in KEYS {
            let gone = walk(nav, 4, &[Schedule], &[key]);
            assert_eq!((gone.selection, gone.last_widget), (Entry(0), None));
        }
        // The remembered entry disappeared while a widget was selected.
        let late = DeckNav::default().select_entry(11).select_widget(Media);
        assert_eq!(walk(late, 2, &ROW, &[IdleKey::Down]).selection, Entry(0));
        // A remembered widget that left the row is replaced by the first one.
        let nav = DeckNav { last_widget: Some(AiUsage), ..DeckNav::default() };
        assert_eq!(walk(nav, 2, &[Focus], &[IdleKey::Up]).selection, DeckSelection::Widget(Focus));
        // An empty deck never panics.
        for key in KEYS {
            assert_eq!(step_deck_selection(DeckNav::default(), &[], &[], key).selection, Entry(0));
            step_deck_selection(DeckNav::default().select_widget(Media), &[], &ROW, key);
        }
    }
}
