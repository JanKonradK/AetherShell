//! Widget row of the Spotlight Start Deck: eligibility, live snapshots, selection and commands.
//!
//! [`crate::launcher_widgets`] is the pure model. Keys, menus, clicks and paint all use one [`Row`],
//! and [`WidgetData::resolve`] drops a command whose target changed after the user saw it.

use std::sync::Arc;

use aether_types::{
    AiUsageSnapshot, Config, ControlCenterSnapshot, ControlCommand, DesignTokens, LauncherAction, LauncherWidgetItem,
    LauncherWidgetsConfig, PomodoroPhase, PomodoroSnapshot, ScheduleSnapshot,
};
use windows::Win32::Foundation::HWND;

use super::{
    clamp_radius, dispatch_action, leave, paint, request, LaunchHit, Launcher, LauncherView, MenuCmd, MenuModel, View,
    TIMER_WIDGET, WIDTH,
};
use crate::app::{self, with_app, Toast};
use crate::launcher_widgets::{
    build_card, cap_deck_entries, card_surface, draw_widget_row, filter_glance, focus_outline_color, layout_widget_row,
    min_card_width, move_widget, remove_widget, resize_widget, row_height_extra, step_deck_selection, trim_to_body,
    visible_items, widget_menu, DeckNav, DeckSelection, MenuCmdSpec, WidgetAction, WidgetCard, WidgetId,
    WidgetLayoutOp, WidgetMenuCmd, WidgetRowLayout, WidgetRowView, WidgetSnapshots, CARD_RADIUS,
};
use crate::scene::{Canvas, Cmd, Rect};
use crate::start_deck::{glance, idle_entries, step_idle, Glance, IdleEntry, IdleKey};

/// `RunCommand` id that resets the focus timer once the confirm scrim agreed.
pub const FOCUS_RESET: &str = "aether:focus-reset";
const TICK_MS: u32 = 1000;
const OUTLINE_W: f32 = 2.0;

// ---------- Model ----------

/// Widgets the row shows. Takes the raw query: a single space hides the row.
pub fn eligible(cfg: &Config, view: View, raw_query: &str, composing: bool) -> Vec<(WidgetId, u8)> {
    if view == View::Deck && cfg.launcher_widgets.enabled && raw_query.is_empty() && !composing {
        visible_items(&cfg.launcher_widgets)
    } else {
        Vec::new()
    }
}

/// The visible row: every widget in saved order and the rectangles of one page.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub items: Vec<(WidgetId, u8)>,
    pub layout: WidgetRowLayout,
    /// Height above the base row that large text needs.
    pub extra: f32,
}

impl Row {
    /// `None` without widgets. The page of a `selected` widget wins over `page`.
    pub fn new(
        items: Vec<(WidgetId, u8)>,
        page: usize,
        selected: Option<WidgetId>,
        scale: f32,
        tokens: &DesignTokens,
    ) -> Option<Self> {
        if items.is_empty() {
            return None;
        }
        let extra = row_height_extra(tokens);
        let lay = |page| layout_widget_row(&items, page, scale, min_card_width(tokens), extra);
        let mut layout = lay(page);
        if let Some(id) = selected {
            let want = layout.page_of(&items, id);
            if want != layout.page {
                layout = lay(want);
            }
        }
        Some(Self { items, layout, extra })
    }

    /// Widgets of every page.
    pub fn ids(&self) -> Vec<WidgetId> {
        self.items.iter().map(|(id, _)| *id).collect()
    }

    /// Widgets on the current page.
    pub fn shown(&self) -> Vec<WidgetId> {
        self.layout.cards.iter().map(|s| s.id).collect()
    }

    pub fn rect_of(&self, id: WidgetId) -> Option<Rect> {
        self.layout.cards.iter().find(|s| s.id == id).map(|s| s.rect)
    }

    /// Ordinary entries that fit below the row; pins always stay.
    pub fn fit(&self, entries: Vec<IdleEntry>) -> Vec<IdleEntry> {
        trim_to_body(cap_deck_entries(entries, self.layout.slot_count), WIDTH, self.extra)
    }
}

/// Live data behind the cards of one frame.
#[derive(Debug, Clone, Default)]
pub struct WidgetData {
    pub schedule: Arc<ScheduleSnapshot>,
    pub cc: Arc<ControlCenterSnapshot>,
    pub pomo: PomodoroSnapshot,
    pub ai: Arc<AiUsageSnapshot>,
    /// Unix seconds.
    pub now: i64,
    pub focus_mins: u32,
    pub has_calendars: bool,
    pub has_ai_accounts: bool,
}

impl WidgetData {
    /// Copies the shared snapshots, one lock at a time.
    pub fn read(cfg: &Config) -> Self {
        let sh = app::shared();
        let schedule = sh.schedule.lock().clone();
        let cc = sh.control.lock().clone();
        let pomo = sh.pomodoro_snapshot();
        let ai = sh.ai.lock().clone();
        Self {
            schedule,
            cc,
            pomo,
            ai,
            now: chrono::Utc::now().timestamp(),
            focus_mins: cfg.pomodoro_focus_mins.max(1),
            has_calendars: !cfg.calendar_feeds.is_empty(),
            has_ai_accounts: !cfg.ai_accounts.is_empty(),
        }
    }

    pub fn card(&self, id: WidgetId, width: f32) -> WidgetCard {
        let snap = WidgetSnapshots {
            schedule: &self.schedule,
            cc: &self.cc,
            pomo: &self.pomo,
            ai: &self.ai,
            now: self.now,
            focus_mins: self.focus_mins,
            has_calendars: self.has_calendars,
            has_ai_accounts: self.has_ai_accounts,
        };
        build_card(id, &snap, width)
    }

    pub fn cards(&self, row: &Row) -> Vec<WidgetCard> {
        row.layout.cards.iter().map(|s| self.card(s.id, s.rect.w)).collect()
    }

    /// Footer glance without what a card of this page already says.
    pub fn glance(&self, row: &Row) -> Option<Glance> {
        filter_glance(glance(&self.schedule, &self.ai, self.now), &row.shown())
    }

    /// A visible countdown moves.
    pub fn ticks(&self, row: &Row) -> bool {
        self.pomo.running && self.pomo.phase != PomodoroPhase::Idle && row.shown().contains(&WidgetId::Focus)
    }

    /// Verb of `action` and the track it applies to; `None` when `id` does not offer it.
    fn target(&self, id: WidgetId, action: WidgetAction) -> Option<(&'static str, Option<(&str, &str)>)> {
        let menu = self.card(id, 0.0).menu;
        let verb = menu.iter().find(|m| m.cmd == WidgetMenuCmd::Action(action))?.label;
        let np = self.cc.now_playing.as_ref().filter(|_| id == WidgetId::NowPlaying);
        Some((verb, np.map(|n| (&*n.title, &*n.artist))))
    }

    /// `action` of `id` (`None`: the primary one) as `self` showed it, unless its verb, capability
    /// or track is different in `now`.
    pub fn resolve(&self, now: &Self, id: WidgetId, action: Option<WidgetAction>) -> Option<WidgetAction> {
        let action = action.unwrap_or_else(|| self.card(id, 0.0).action);
        (self.target(id, action)? == now.target(id, action)?).then_some(action)
    }
}

// ---------- Painting ----------

/// Widget input of [`LauncherView`].
pub struct WidgetsView<'a> {
    pub row: &'a Row,
    pub cards: &'a [WidgetCard],
    pub selected: Option<WidgetId>,
    /// Reached by keyboard: the selected card gets an outline.
    pub keyboard: bool,
}

pub(super) fn draw(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, w: &WidgetsView<'_>) {
    let focused = w.selected.filter(|_| w.keyboard);
    // While the selection pill moves between cards, the outline moves with it.
    let gliding = focused.and_then(|id| w.row.rect_of(id)).zip(v.pill).and_then(|(rest, pill)| {
        let off = (rest.x - pill.x).abs().max((rest.w - pill.w).abs());
        (off > 0.5).then_some(pill)
    });
    let view = WidgetRowView {
        tokens: v.tokens,
        layout: &w.row.layout,
        cards: w.cards,
        selected: w.selected,
        focused: focused.filter(|_| gliding.is_none()),
    };
    draw_widget_row(c, &view, LaunchHit::Widget, || LaunchHit::WidgetPage);
    if let Some(r) = gliding.map(|r| r.inset(OUTLINE_W * 0.5, OUTLINE_W * 0.5)) {
        let color = focus_outline_color(&c.pal, card_surface(&c.pal, c.pal.pill_hover));
        let radius = clamp_radius(CARD_RADIUS - OUTLINE_W * 0.5, r);
        c.push(Cmd::Stroke { rect: r, radius, color, width: OUTLINE_W });
    }
}

// ---------- Launcher state ----------

impl Launcher {
    pub(super) fn widget_items(&self, cfg: &Config) -> Vec<(WidgetId, u8)> {
        eligible(cfg, self.view(), self.input.text(), self.ime_composing)
    }

    /// The selected widget, while its row is visible.
    pub(super) fn selected_widget(&self, cfg: &Config) -> Option<WidgetId> {
        let DeckSelection::Widget(id) = self.deck_nav.selection else { return None };
        self.widget_items(cfg).iter().any(|(w, _)| *w == id).then_some(id)
    }

    pub(super) fn widget_row(&self, cfg: &Config) -> Option<Row> {
        let items = self.widget_items(cfg);
        if items.is_empty() {
            return None;
        }
        let tokens = DesignTokens::from_config(cfg);
        Row::new(items, self.widget_page, self.selected_widget(cfg), self.monitor.scale(), &tokens)
    }

    /// Ordinary entries on screen and the row above them.
    pub(super) fn deck(&self, cfg: &Config) -> (Vec<IdleEntry>, Option<Row>) {
        let entries = idle_entries(cfg, &self.home);
        match self.widget_row(cfg) {
            Some(row) => (row.fit(entries), Some(row)),
            None => (entries, None),
        }
    }

    /// Navigation state; `idle_selected` owns the ordinary entry.
    fn nav(&self) -> DeckNav {
        match self.deck_nav.selection {
            DeckSelection::Entry(_) => self.deck_nav.select_entry(self.idle_selected),
            DeckSelection::Widget(_) => self.deck_nav,
        }
    }

    fn set_nav(&mut self, nav: DeckNav, keyboard: bool) {
        let on_widget = |n: &DeckNav| matches!(n.selection, DeckSelection::Widget(_));
        if on_widget(&self.deck_nav) != on_widget(&nav) {
            // Highlights glide between peers and snap across groups.
            self.pill.clear();
        }
        if let DeckSelection::Entry(i) = nav.selection {
            self.idle_selected = i;
        }
        self.widget_keyboard_focus = keyboard && on_widget(&nav);
        self.deck_nav = nav;
    }

    pub(super) fn select_idle(&mut self, idx: usize) {
        self.set_nav(self.nav().select_entry(idx), false);
    }

    /// Pointer selection: no outline.
    pub(super) fn select_widget(&mut self, id: WidgetId) {
        self.pill.clear();
        self.set_nav(self.nav().select_widget(id), false);
    }

    /// The first ordinary entry and the first page: on open, on a query edit and after Clipboard.
    pub(super) fn reset_deck(&mut self) {
        self.set_nav(DeckNav::default(), false);
        self.widget_page = 0;
    }

    /// Forgets the live data and pending commands of the row (hidden launcher).
    pub(super) fn release_widgets(&mut self) {
        self.widget_data = None;
        self.widget_armed = None;
        self.widget_undo = None;
        self.ime_composing = false;
    }

    /// Recovers from entries or widgets that disappeared since the last frame.
    pub(super) fn reconcile_deck(&mut self, entry_count: usize, row: Option<&Row>) {
        let nav = self.nav();
        if row.is_none() && matches!(nav.selection, DeckSelection::Entry(_)) {
            self.idle_selected = self.idle_selected.min(entry_count.saturating_sub(1));
            return;
        }
        let ids = row.map_or_else(Vec::new, Row::ids);
        self.set_nav(nav.reconcile(entry_count, &ids), self.widget_keyboard_focus);
        if let Some(row) = row {
            self.widget_page = row.layout.page;
        }
    }

    /// One arrow key in the deck.
    pub(super) fn step_deck(&mut self, cfg: &Config, key: IdleKey) {
        let (entries, row) = self.deck(cfg);
        let Some(row) = row else {
            self.select_idle(step_idle(&entries, self.idle_selected, key));
            return;
        };
        let next = step_deck_selection(self.nav(), &entries, &row.ids(), key);
        self.set_nav(next, true);
        if let DeckSelection::Widget(id) = next.selection {
            let page = row.layout.page_of(&row.items, id);
            if page != row.layout.page {
                self.pill.clear();
            }
            self.widget_page = page;
        }
    }

    /// Next or previous page. A selected widget gives way to the first one of the new page, so the
    /// selection is always on screen.
    pub(super) fn flip_page(&mut self, cfg: &Config, forward: bool) {
        let Some(row) = self.widget_row(cfg) else { return };
        let page = if forward { row.layout.next_page() } else { row.layout.prev_page() };
        self.widget_page = page;
        if self.selected_widget(cfg).is_some() {
            if let Some((id, _)) = row.items.get(page * row.layout.max_per_page) {
                self.pill.clear();
                self.set_nav(self.nav().select_widget(*id), self.widget_keyboard_focus);
            }
        }
    }

    /// Layout before the last direct Remove, while nothing else changed it and no query is typed.
    pub(super) fn pending_undo(&self, cfg: &Config) -> Option<Vec<LauncherWidgetItem>> {
        let before = self.widget_undo.as_ref()?;
        let now = &cfg.launcher_widgets;
        let removed_one = WidgetId::ALL.into_iter().any(|id| {
            let mut w = LauncherWidgetsConfig { enabled: true, items: before.clone() };
            remove_widget(&mut w, id).is_some() && w.items == now.items
        });
        let on = now.enabled && self.view() == View::Deck && self.input.text().is_empty() && !self.ime_composing;
        (on && removed_one).then(|| before.clone())
    }

    /// 1 Hz repaint while a visible countdown runs, else no timer at all.
    pub(super) fn sync_widget_tick(&mut self, hwnd: HWND, on: bool) {
        if std::mem::replace(&mut self.widget_tick, on) == on {
            return;
        }
        if on {
            crate::frame::arm_timer(hwnd, TIMER_WIDGET, TICK_MS, None);
        } else {
            crate::frame::disarm_timer(hwnd, TIMER_WIDGET);
        }
    }
}

// ---------- Menu ----------

/// Commands of the widget, then its layout commands.
pub(super) fn menu_model(specs: Vec<MenuCmdSpec>) -> MenuModel {
    let mut m = MenuModel::default();
    let mut layout = false;
    for s in specs {
        if matches!(s.cmd, WidgetMenuCmd::Layout(_)) && !std::mem::replace(&mut layout, true) {
            m.separator();
        }
        m.push(s.label, s.shortcut, s.glyph, s.destructive, MenuCmd::Widget(s.cmd));
    }
    m
}

/// Menu and card rectangle of the selected widget; the data behind it is kept for the command.
pub(super) fn selected_menu(l: &mut Launcher, cfg: &Config) -> Option<(MenuModel, Rect)> {
    let id = l.selected_widget(cfg)?;
    let row = l.widget_row(cfg)?;
    let rect = row.rect_of(id)?;
    let data = WidgetData::read(cfg);
    let specs = widget_menu(&data.card(id, rect.w), &cfg.launcher_widgets, row.layout.page_count);
    l.widget_armed = Some(data);
    Some((menu_model(specs), rect))
}

// ---------- Commands ----------

/// Data of a visible row changed: repaint it (no-op otherwise).
pub fn data_changed() {
    let cfg = app::config();
    if with_app(|a| a.launcher.visible && !a.launcher.widget_items(&cfg).is_empty()) == Some(true) {
        app::invalidate(app::windows().launcher);
    }
}

/// Reads the player once, on the worker, when the launcher opens with Now playing.
pub(super) fn refresh_media_on_open() {
    let cfg = app::config();
    let shown = with_app(|a| a.launcher.widget_items(&cfg).iter().any(|(id, _)| *id == WidgetId::NowPlaying));
    if shown == Some(true) {
        app::shared().refresh_media();
    }
}

/// Runs `action` of `id` (`None`: the primary one) if the row is still visible and the command
/// still means what `shown` said. Otherwise only the label is updated.
pub(super) fn activate(id: WidgetId, shown: Option<WidgetData>, action: Option<WidgetAction>) {
    let cfg = app::config();
    let visible = with_app(|a| a.launcher.widget_items(&cfg).iter().any(|(w, _)| *w == id)) == Some(true);
    let current = shown.filter(|_| visible).and_then(|s| s.resolve(&WidgetData::read(&cfg), id, action));
    match current {
        None => paint(),
        Some(WidgetAction::OpenHub(tab)) => dispatch_action(LauncherAction::OpenHub(tab)),
        Some(WidgetAction::ManageWidgets) => dispatch_action(LauncherAction::ManageWidgets),
        Some(WidgetAction::OpenControlCenter) => {
            leave();
            crate::control_center::toggle(true);
        }
        Some(WidgetAction::Media(cmd)) => {
            // The player reports its new state through `data_changed`.
            app::shared().control_command(ControlCommand::Media(cmd));
            paint();
        }
        Some(WidgetAction::FocusStart) => timer(|p| p.start_focus(cfg.pomodoro_focus_mins.max(1))),
        Some(WidgetAction::FocusPauseResume) => timer(|p| p.toggle_pause()),
        Some(WidgetAction::FocusReset) => request("Reset timer", LauncherAction::RunCommand(FOCUS_RESET.into())),
    }
}

/// Enter on the selected widget.
pub(super) fn activate_selected(id: WidgetId) {
    let shown = with_app(|a| a.launcher.widget_data.clone()).flatten();
    activate(id, shown, None);
}

fn timer(f: impl FnOnce(&mut aether_system::PomodoroTimer)) {
    f(&mut app::shared().pomodoro.lock());
    app::arm_clock();
    app::invalidate_bars();
    paint();
}

/// The confirmed Reset.
pub(super) fn reset_timer() {
    timer(|p| p.reset());
}

/// Runs a command of the selected widget's menu.
pub(super) fn run_menu(cmd: WidgetMenuCmd) {
    let cfg = app::config();
    match cmd {
        WidgetMenuCmd::Action(action) => {
            let state = with_app(|a| (a.launcher.selected_widget(&cfg), a.launcher.widget_armed.take()));
            match state {
                Some((Some(id), shown)) => activate(id, shown, Some(action)),
                _ => paint(),
            }
        }
        WidgetMenuCmd::Layout(op) => run_layout(op),
    }
}

/// Saves the edit only when it changes something.
fn edit_layout(f: impl FnOnce(&mut LauncherWidgetsConfig) -> bool) {
    let mut next = app::config().launcher_widgets.clone();
    if f(&mut next) {
        app::edit_config(|c| c.launcher_widgets = next);
        // The card changed its place or size: the outline follows at once.
        with_app(|a| a.launcher.pill.clear());
    }
    paint();
}

fn run_layout(op: WidgetLayoutOp) {
    use WidgetLayoutOp as Op;
    match op {
        Op::MoveLeft(id) => edit_layout(|w| move_widget(w, id, -1)),
        Op::MoveRight(id) => edit_layout(|w| move_widget(w, id, 1)),
        Op::MakeLarger(id) => edit_layout(|w| resize_widget(w, id, true)),
        Op::MakeSmaller(id) => edit_layout(|w| resize_widget(w, id, false)),
        Op::HideRow => edit_layout(|w| std::mem::replace(&mut w.enabled, false)),
        Op::Remove(id) => edit_layout(|w| {
            let before = remove_widget(w, id);
            let removed = before.is_some();
            if removed {
                with_app(|a| {
                    a.launcher.widget_undo = before;
                    a.launcher.toast = Some(Toast::new(Ok("Widget removed".into())));
                });
            }
            removed
        }),
        Op::ManageWidgets => dispatch_action(LauncherAction::ManageWidgets),
        Op::PrevPage | Op::NextPage => flip(op == Op::NextPage),
    }
}

/// The page button and the page commands of the menu.
pub(super) fn flip(forward: bool) {
    let cfg = app::config();
    with_app(|a| a.launcher.flip_page(&cfg, forward));
    paint();
}

/// `Ctrl+Shift+Left / Right`: moves the selected widget; `false` when none is selected.
pub(super) fn reorder_selected(left: bool) -> bool {
    let cfg = app::config();
    let Some(id) = with_app(|a| a.launcher.selected_widget(&cfg)).flatten() else { return false };
    run_layout(if left { WidgetLayoutOp::MoveLeft(id) } else { WidgetLayoutOp::MoveRight(id) });
    true
}

/// Restores the order and widths from before the last Remove.
pub(super) fn undo_remove() -> bool {
    let cfg = app::config();
    let Some(items) = with_app(|a| a.launcher.pending_undo(&cfg)).flatten() else { return false };
    with_app(|a| {
        a.launcher.widget_undo = None;
        a.launcher.toast = None;
    });
    edit_layout(|w| {
        w.items = items;
        true
    });
    true
}
