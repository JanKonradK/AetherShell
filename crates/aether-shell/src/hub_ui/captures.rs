//! Media & clipboard hub: segmented filters, a full-width hero for the newest item over a grid of
//! clean 16:9 cards, inline lightbox and clipboard history.
//!
//! Thumbnails are drawn as rounded `Cmd::BitmapRounded` keyed by file path; the lightbox
//! additionally asks for [`preview_key`], the hero for a crisp [`hero_key`] over its card-size
//! bitmap and clipboard images for [`clip_key`]. Keys the window
//! cannot resolve draw nothing, so a glyph always sits underneath. Every secondary action lives in
//! the right-click menu ([`media_menu`], [`clipboard_menu`]); grid cards carry no buttons, the hero
//! shows a quick action bar (Copy · Open · Reveal · Search · ⋯) while hovered or selected.

use std::borrow::Cow;

use super::*;
use crate::scene::{fmt_bytes, fmt_mmss, Cmd};
use aether_types::{ClipboardContentKind, MediaKind};

pub const COLS: usize = 2;
const CARD_GAP: f32 = 12.0;
const CARD_W: f32 = (IW - CARD_GAP * (COLS - 1) as f32) / COLS as f32;
/// Full-bleed 16:9 thumbnail of a media card.
pub const THUMB: (f32, f32) = (CARD_W, CARD_W * 9.0 / 16.0);
const CAPTION_H: f32 = 44.0;
const CARD_H: f32 = THUMB.1 + CAPTION_H;
/// Hero thumbnail: the full column width at 16:9.
pub const HERO: (f32, f32) = (IW, IW * 9.0 / 16.0);
const HERO_CAPTION_H: f32 = 48.0;
const HERO_H: f32 = HERO.1 + HERO_CAPTION_H;
const CARD_R: f32 = 12.0;
const BADGE: f32 = 20.0;
const SEGMENT_H: f32 = 30.0;
/// Hero action bar buttons.
const BAR_BTN: f32 = 32.0;
const BAR_GAP: f32 = 4.0;
const BAR_INSET: f32 = 12.0;
/// Screenshots shown while no media library is available yet.
const MAX_SHOTS: usize = 30;
const MAX_MEDIA: usize = 60;
const CLIP_H: f32 = 64.0;
/// A screenshot this recent opens the tab on the Screenshots filter.
const RECENT_SECS: i64 = 10 * 60;
const GLYPH_IMAGE: &str = "\u{EB9F}";
const GLYPH_VIDEO: &str = "\u{E714}";
const GLYPH_FILE: &str = "\u{E8A5}";
const GLYPH_CHECK: &str = "\u{E73E}";
const GLYPH_MORE: &str = "\u{E712}";
const GLYPH_CAMERA: &str = "\u{E722}";
const GLYPH_DOWNLOAD: &str = "\u{E896}";
const GLYPH_PASTE: &str = "\u{E77F}";
const GLYPH_COPY: &str = "\u{E8C8}";
const GLYPH_OPEN: &str = "\u{E8A7}";
const GLYPH_REVEAL: &str = "\u{E838}";
const GLYPH_SEARCH: &str = "\u{E721}";

/// Bitmap key of the large lightbox image of `path`.
pub fn preview_key(path: &str) -> String {
    format!("preview:{path}")
}

/// Bitmap key of the hero-size ([`aether_system::ThumbSize::Hero`]) thumbnail of `path`.
pub fn hero_key(path: &str) -> String {
    format!("hero:{path}")
}

/// `(path, mtime)` of every item that can be the hero (one per filter, deduplicated) and has a
/// thumbnail; the worker decodes these at [`aether_system::ThumbSize::Hero`] under [`hero_key`].
pub fn hero_candidates(media: &[MediaItem], shots: &[ScreenshotItem]) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    for f in [MediaFilter::All, MediaFilter::Screenshots, MediaFilter::Recordings, MediaFilter::Downloads] {
        let first = if media.is_empty() {
            shots.first().filter(|_| in_filter(MediaKind::Screenshot, f)).map(|s| (s.path.clone(), s.modified_epoch))
        } else {
            media
                .iter()
                .find(|m| in_filter(m.kind, f))
                .filter(|m| is_image(m) || matches!(m.kind, MediaKind::ObsRecording | MediaKind::ObsReplay))
                .map(|m| (m.path.clone(), m.modified_epoch))
        };
        if let Some(p) = first.filter(|p| !out.contains(p)) {
            out.push(p);
        }
    }
    out
}

/// Bitmap key of a clipboard image thumbnail.
pub fn clip_key(id: u64) -> String {
    format!("clip:{id}")
}

pub fn build(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    if let Some(path) = v.media_preview {
        return lightbox(c, v, path, y);
    }
    y = filters(c, v, y);
    if v.media_tab == MediaFilter::Clipboard {
        return clipboard(c, v, y);
    }
    let list = items(v);
    let Some((first, rest)) = list.split_first() else {
        return empty_state(c, y, &empty_copy(v.media_tab, v.cfg));
    };
    hero(c, v, first, y);
    let grid = y + HERO_H + CARD_GAP;
    for (i, item) in rest.iter().enumerate() {
        let x = L + (CARD_W + CARD_GAP) * (i % COLS) as f32;
        card(c, v, item, x, grid + (CARD_H + CARD_GAP) * (i / COLS) as f32);
    }
    match rest.len().div_ceil(COLS) {
        0 => y + HERO_H + GAP,
        rows => grid + (CARD_H + CARD_GAP) * rows as f32 - CARD_GAP + GAP,
    }
}

/// Filter the tab should open on: Screenshots while the newest screenshot is under 10 minutes
/// old, else All. Pure; the Hub window applies it when it shows the tab.
pub fn default_filter(media: &[MediaItem], shots: &[ScreenshotItem], now: i64) -> MediaFilter {
    let library = media.iter().filter(|m| m.kind == MediaKind::Screenshot).map(|m| m.modified_epoch);
    let newest = library.chain(shots.iter().map(|s| s.modified_epoch)).filter(|t| *t > 0).max();
    match newest {
        Some(t) if now.saturating_sub(t as i64) < RECENT_SECS => MediaFilter::Screenshots,
        _ => MediaFilter::All,
    }
}

/// Empty state of a filter: glyph, title, one line of help and the action that fixes it.
#[derive(Debug, Clone, PartialEq)]
pub struct EmptyState {
    pub glyph: &'static str,
    pub title: &'static str,
    pub text: &'static str,
    pub action: Option<(&'static str, HubAction)>,
}

pub fn empty_copy(filter: MediaFilter, cfg: &Config) -> EmptyState {
    let snip = || Some(("Take a screenshot", HubAction::OpenPath("ms-screenclip:".into())));
    match filter {
        MediaFilter::All => EmptyState {
            glyph: GLYPH_IMAGE,
            title: "Nothing captured yet",
            text: "Screenshots, recordings and downloads show up here.",
            action: snip(),
        },
        MediaFilter::Screenshots => EmptyState {
            glyph: GLYPH_CAMERA,
            title: "No screenshots yet",
            text: "Press Win+Shift+S to capture your screen.",
            action: snip(),
        },
        MediaFilter::Recordings => EmptyState {
            glyph: GLYPH_VIDEO,
            title: "No recordings yet",
            text: "OBS recordings and replays show up here.",
            action: Some(("Open OBS", HubAction::ObsLaunch)),
        },
        MediaFilter::Downloads => {
            let dir = cfg.media.downloads_dir.as_deref().map(str::trim).filter(|d| !d.is_empty());
            EmptyState {
                glyph: GLYPH_DOWNLOAD,
                title: "No downloads yet",
                text: "Images and videos you download show up here.",
                action: Some(("Open Downloads", HubAction::OpenPath(dir.unwrap_or("shell:Downloads").into()))),
            }
        }
        MediaFilter::Clipboard => EmptyState {
            glyph: GLYPH_PASTE,
            title: "Clipboard history is empty",
            text: "Copied text, images and files show up here. Password managers are skipped.",
            action: None,
        },
    }
}

/// Centered 32 px glyph, title, help line and an optional action button.
fn empty_state(c: &mut C, y: f32, e: &EmptyState) -> f32 {
    let pal = c.pal;
    let icon = Rect::new(L + IW * 0.5 - 16.0, y + 24.0, 32.0, 32.0);
    // The icon font renders at body size; scale it up to 32 px around its centre.
    c.with_transform(icon, 2.0, (0.0, 0.0), |c| c.text(icon, e.glyph, Font::Icon, pal.muted, Align::Center));
    c.text(Rect::new(L, y + 66.0, IW, 22.0), e.title, Font::UiBold, pal.text, Align::Center);
    c.text(Rect::new(L, y + 90.0, IW, 18.0), e.text, Font::Small, pal.muted, Align::Center);
    match &e.action {
        Some((label, action)) => {
            let r = Rect::new(L + IW * 0.5 - 80.0, y + 120.0, 160.0, 30.0);
            c.button(r, label, Font::Small, pal.text, false, action.clone());
            r.bottom() + GAP
        }
        None => y + 108.0 + GAP,
    }
}

fn in_filter(kind: MediaKind, filter: MediaFilter) -> bool {
    match filter {
        MediaFilter::All => true,
        MediaFilter::Screenshots => kind == MediaKind::Screenshot,
        MediaFilter::Recordings => matches!(kind, MediaKind::ObsRecording | MediaKind::ObsReplay),
        MediaFilter::Downloads => kind == MediaKind::Download,
        MediaFilter::Clipboard => false,
    }
}

fn from_shot(s: &ScreenshotItem) -> MediaItem {
    MediaItem {
        id: s.path.clone(),
        path: s.path.clone(),
        name: s.name.clone(),
        kind: MediaKind::Screenshot,
        modified_epoch: s.modified_epoch,
        size_bytes: s.size_bytes,
        thumb_width: s.thumb_width,
        thumb_height: s.thumb_height,
        ..Default::default()
    }
}

/// Cards of the active filter in display order; plain screenshots stand in for a missing library.
pub fn items<'a>(v: &HubView<'a>) -> Vec<Cow<'a, MediaItem>> {
    if v.media.is_empty() {
        let shots = v.shots.iter().filter(|_| in_filter(MediaKind::Screenshot, v.media_tab));
        return shots.take(MAX_SHOTS).map(|s| Cow::Owned(from_shot(s))).collect();
    }
    v.media.iter().filter(|m| in_filter(m.kind, v.media_tab)).take(MAX_MEDIA).map(Cow::Borrowed).collect()
}

/// Paths `Select All` and range selection work on.
pub fn visible_paths(v: &HubView) -> Vec<String> {
    match v.media_preview {
        Some(p) => vec![p.to_string()],
        None => items(v).iter().map(|m| m.path.clone()).collect(),
    }
}

fn filters(c: &mut C, v: &HubView, y: f32) -> f32 {
    let seg = |label, f: MediaFilter| (label, v.media_tab == f, HubAction::MediaTab(f));
    let row = [
        seg("All", MediaFilter::All),
        seg("Screenshots", MediaFilter::Screenshots),
        seg("Recordings", MediaFilter::Recordings),
        seg("Downloads", MediaFilter::Downloads),
        seg("Clipboard", MediaFilter::Clipboard),
    ];
    c.segmented(Rect::new(L, y, IW, SEGMENT_H), &row);
    y + SEGMENT_H + 12.0
}

/// Whether still-image actions apply: copy as image and convert.
pub fn is_image(m: &MediaItem) -> bool {
    match m.kind {
        MediaKind::Screenshot | MediaKind::ClipboardImage => true,
        MediaKind::ObsRecording | MediaKind::ObsReplay => false,
        MediaKind::Download => has_image_ext(&m.path),
    }
}

fn has_image_ext(path: &str) -> bool {
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    ["png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff"].iter().any(|x| ext.eq_ignore_ascii_case(x))
}

/// Chip shown on video thumbnails only.
fn video_tag(kind: MediaKind) -> Option<&'static str> {
    match kind {
        MediaKind::ObsRecording => Some("Recording"),
        MediaKind::ObsReplay => Some("Replay"),
        _ => None,
    }
}

fn kind_label(m: &MediaItem) -> &'static str {
    match m.kind {
        MediaKind::Screenshot => "Screenshot",
        MediaKind::ObsRecording => "Recording",
        MediaKind::ObsReplay => "Replay",
        MediaKind::Download if is_image(m) => "Downloaded image",
        MediaKind::Download => "Download",
        MediaKind::ClipboardImage => "Clipboard image",
    }
}

fn duration(ms: u64) -> String {
    fmt_mmss(u32::try_from(ms / 1000).unwrap_or(u32::MAX))
}

/// `1920×1080 · 01:05`, with unknown parts left out.
fn dimensions(m: &MediaItem) -> String {
    let size = (m.width > 0 && m.height > 0).then(|| format!("{}×{}", m.width, m.height));
    let len = m.duration_ms.map(duration);
    size.into_iter().chain(len).collect::<Vec<_>>().join(" · ")
}

/// `273K · 2560×1440`.
fn meta(m: &MediaItem) -> String {
    let dims = dimensions(m);
    let size = fmt_bytes(m.size_bytes);
    if dims.is_empty() {
        size
    } else {
        format!("{size} · {dims}")
    }
}

/// Largest rect of the given aspect centered in `frame`.
fn contain(frame: Rect, w: u32, h: u32) -> Rect {
    if w == 0 || h == 0 {
        return frame;
    }
    let (w, h) = (w as f32, h as f32);
    let s = (frame.w / w).min(frame.h / h);
    let (w, h) = (w * s, h * s);
    Rect::new(frame.x + (frame.w - w) * 0.5, frame.y + (frame.h - h) * 0.5, w, h)
}

/// Small label readable on top of any picture.
fn chip(c: &mut C, r: Rect, label: &str) {
    let (bg, ink) = (ThemePalette::with_alpha(c.pal.bar_bg, 0xE0), c.pal.text);
    c.fill(r, 5.0_f32.min(r.h * 0.4), bg);
    c.text(r, label, Font::Small, ink, Align::Center);
}

/// Video chips (kind, duration) in the top-right / bottom-right corners of a thumbnail.
fn video_chips(c: &mut C, v: &HubView, m: &MediaItem, thumb: Rect) {
    let Some(tag) = video_tag(m.kind) else { return };
    let tw = (v.measure)(tag, Font::Small).ceil() + 14.0;
    chip(c, Rect::new(thumb.right() - tw - 8.0, thumb.y + 8.0, tw, 18.0), tag);
    if let Some(ms) = m.duration_ms {
        let label = duration(ms);
        let w = (v.measure)(&label, Font::Small).ceil() + 14.0;
        chip(c, Rect::new(thumb.right() - w - 8.0, thumb.bottom() - 26.0, w, 18.0), &label);
    }
}

/// Card background: a borderless level-1 fill; selection is an accent wash (no ring).
fn card_surface(c: &mut C, r: Rect, sel: bool, hovered: bool) {
    let pal = c.pal;
    let fill = if sel {
        ThemePalette::with_alpha(pal.accent, 0x24)
    } else if hovered {
        pal.pill_hover
    } else {
        pal.pill_bg
    };
    c.fill(r, CARD_R, fill);
}

/// Selection badge visuals: filled when selected, an empty well on hover.
fn select_badge(c: &mut C, badge: Rect, sel: bool, hovered: bool) {
    let pal = c.pal;
    if sel {
        c.fill(badge, 6.0, pal.accent);
        c.text(badge, GLYPH_CHECK, Font::Icon, pal.panel_bg | 0xFF, Align::Center);
    } else if hovered {
        c.fill(badge, 6.0, ThemePalette::with_alpha(pal.bar_bg, 0xC0));
    }
}

/// Hero quick actions, left to right; Search only for still images.
pub fn bar_actions(m: &MediaItem) -> Vec<(&'static str, HubAction)> {
    let p = || m.path.clone();
    let image = is_image(m);
    let mut out = vec![(GLYPH_COPY, if image { HubAction::Shot(ShotOp::Copy, p()) } else { HubAction::MediaCopyFile(p()) })];
    out.push((GLYPH_OPEN, HubAction::Shot(ShotOp::Open, p())));
    out.push((GLYPH_REVEAL, HubAction::Shot(ShotOp::Reveal, p())));
    if image {
        out.push((GLYPH_SEARCH, HubAction::Shot(ShotOp::Search, p())));
    }
    out.push((GLYPH_MORE, HubAction::MediaMenu(p())));
    out
}

/// Button rects of an `n`-button action bar in the bottom-right corner of `thumb`.
pub fn bar_rects(thumb: Rect, n: usize) -> Vec<Rect> {
    let w = n as f32 * BAR_BTN + n.saturating_sub(1) as f32 * BAR_GAP;
    let (x0, y) = (thumb.right() - BAR_INSET - w, thumb.bottom() - BAR_INSET - BAR_BTN);
    (0..n).map(|i| Rect::new(x0 + i as f32 * (BAR_BTN + BAR_GAP), y, BAR_BTN, BAR_BTN)).collect()
}

/// Hero action bar. Its buttons take input only while the pointer is over the bar, so the rest
/// of the hero stays one drag source.
fn action_bar(c: &mut C, m: &MediaItem, thumb: Rect) {
    let pal = c.pal;
    let actions = bar_actions(m);
    let rects = bar_rects(thumb, actions.len());
    let (Some(first), Some(last)) = (rects.first(), rects.last()) else { return };
    let bar = Rect::new(first.x - BAR_GAP, first.y - BAR_GAP, last.right() - first.x + 2.0 * BAR_GAP, BAR_BTN + 2.0 * BAR_GAP);
    c.fill(bar, CARD_R, ThemePalette::with_alpha(c.hi, 0xE0));
    let live = c.hovered(&bar);
    for (r, (glyph, action)) in rects.into_iter().zip(actions) {
        let hov = live && c.hovered(&r);
        if hov {
            c.fill(r, 8.0, pal.pill_hover);
        }
        c.text(r, glyph, Font::Icon, if hov { pal.text } else { pal.muted }, Align::Center);
        if live {
            c.hit(r, action);
        }
    }
}

/// Newest item: full-width thumbnail, name and "2m ago · size · dimensions" below.
fn hero(c: &mut C, v: &HubView, m: &MediaItem, y: f32) {
    let pal = c.pal;
    let r = Rect::new(L, y, IW, HERO_H);
    let sel = v.selected_paths.contains(&m.path);
    let hovered = c.hovered(&r);
    card_surface(c, r, sel, hovered);
    let thumb = Rect::new(L, y, HERO.0, HERO.1);
    let glyph = if is_image(m) { GLYPH_IMAGE } else { GLYPH_VIDEO };
    thumb_image(c, thumb, CARD_R, glyph, m.path.clone(), m.thumb_width, m.thumb_height);
    // Crisp hero-size bitmap over the card-size one; draws nothing until the worker decoded it.
    let fit = contain(thumb, m.thumb_width, m.thumb_height);
    c.push(Cmd::BitmapRounded { rect: fit, radius: CARD_R.min(0.4 * fit.w.min(fit.h)), path: hero_key(&m.path) });
    video_chips(c, v, m, thumb);
    let (cx, cw) = (L + 12.0, IW - 24.0);
    c.text(Rect::new(cx, thumb.bottom() + 5.0, cw, 20.0), &*m.name, Font::Ui, pal.text, Align::Left);
    let ago = (m.modified_epoch > 0).then(|| format!("{} ago", age(v.now, m.modified_epoch)));
    let line = ago.into_iter().chain([meta(m)]).collect::<Vec<_>>().join(" · ");
    c.text(Rect::new(cx, thumb.bottom() + 26.0, cw, 18.0), line, Font::Small, pal.muted, Align::Left);
    let badge = badge_rect(r);
    select_badge(c, badge, sel, hovered);
    // Whole hero is the drag source; the badge and the live bar are pushed after it and win.
    c.hit(r, HubAction::MediaCard(m.path.clone()));
    c.hit(badge, HubAction::ToggleSelect(m.path.clone()));
    if hovered || sel {
        action_bar(c, m, thumb);
    }
}

/// Rounded thumbnail with a glyph underneath for keys the window cannot resolve.
fn thumb_image(c: &mut C, frame: Rect, radius: f32, glyph: &str, key: String, w: u32, h: u32) {
    let pal = c.pal;
    c.fill(frame, radius, pal.bar_bg | 0xFF);
    c.text(frame, glyph, Font::Icon, pal.muted, Align::Center);
    let fit = contain(frame, w, h);
    let r = radius.min(0.4 * fit.w.min(fit.h));
    c.push(Cmd::BitmapRounded { rect: fit, radius: r, path: key });
}

/// Top and bottom of card `index` (0 = hero, then the grid) relative to the content origin.
pub fn card_span(index: usize) -> (f32, f32) {
    let top = SEGMENT_H + 12.0;
    let Some(i) = index.checked_sub(1) else { return (top, top + HERO_H) };
    let top = top + HERO_H + CARD_GAP + (i / COLS) as f32 * (CARD_H + CARD_GAP);
    (top, top + CARD_H)
}

/// Selection badge rect (top-left corner of the card).
pub fn badge_rect(card: Rect) -> Rect {
    Rect::new(card.x + 8.0, card.y + 8.0, BADGE, BADGE)
}

fn card(c: &mut C, v: &HubView, m: &MediaItem, x: f32, y: f32) {
    let pal = c.pal;
    let r = Rect::new(x, y, CARD_W, CARD_H);
    let sel = v.selected_paths.contains(&m.path);
    let hovered = c.hovered(&r);
    card_surface(c, r, sel, hovered);

    let thumb = Rect::new(x, y, THUMB.0, THUMB.1);
    let glyph = if is_image(m) { GLYPH_IMAGE } else { GLYPH_VIDEO };
    thumb_image(c, thumb, CARD_R, glyph, m.path.clone(), m.thumb_width, m.thumb_height);
    video_chips(c, v, m, thumb);

    // Caption: name, then size · dimensions with the age on the right.
    let cx = x + 10.0;
    let cw = CARD_W - 20.0;
    c.text(Rect::new(cx, thumb.bottom() + 4.0, cw, 18.0), &*m.name, Font::Ui, pal.text, Align::Left);
    let ago = if m.modified_epoch > 0 { age(v.now, m.modified_epoch) } else { String::new() };
    let aw = if ago.is_empty() { 0.0 } else { (v.measure)(&ago, Font::Small).ceil() + 4.0 };
    let line2 = thumb.bottom() + 23.0;
    c.text(Rect::new(cx, line2, cw - aw - 6.0, 17.0), meta(m), Font::Small, pal.muted, Align::Left);
    if aw > 0.0 {
        c.text(Rect::new(cx + cw - aw, line2, aw, 17.0), ago, Font::Small, pal.muted, Align::Right);
    }

    let badge = badge_rect(r);
    select_badge(c, badge, sel, hovered);
    // Whole card first; the badge is pushed last so it wins the hit test.
    c.hit(r, HubAction::MediaCard(m.path.clone()));
    c.hit(badge, HubAction::ToggleSelect(m.path.clone()));
}

/// Item behind a preview path, even when the active filter hides it.
pub fn find(v: &HubView, path: &str) -> MediaItem {
    let media = v.media.iter().find(|m| m.path == path).cloned();
    media.or_else(|| v.shots.iter().find(|s| s.path == path).map(from_shot)).unwrap_or_else(|| MediaItem {
        path: path.into(),
        name: path.rsplit(['\\', '/']).next().unwrap_or(path).into(),
        kind: if has_image_ext(path) { MediaKind::Screenshot } else { MediaKind::Download },
        ..Default::default()
    })
}

/// Inline preview that replaces the grid, so it is in view whatever the scroll position was.
fn lightbox(c: &mut C, v: &HubView, path: &str, mut y: f32) -> f32 {
    let pal = c.pal;
    let m = find(v, path);
    c.button(Rect::new(L, y, 72.0, 28.0), "← Back", Font::Small, pal.text, false, HubAction::MediaPreview(None));
    c.text(Rect::new(L + 82.0, y, IW - 82.0 - 40.0, 28.0), &*m.name, Font::UiBold, pal.text, Align::Left);
    let more = Rect::new(R - 28.0, y, 28.0, 28.0);
    c.icon_button(more, GLYPH_MORE, pal.muted, false, HubAction::MediaMenu(m.path.clone()));
    y += 28.0 + GAP;

    // 960x540 scaled to the column.
    let pane = Rect::new(L, y, IW, IW * 540.0 / 960.0);
    let aspect = if m.width > 0 && m.height > 0 { (m.width, m.height) } else { (m.thumb_width, m.thumb_height) };
    let glyph = if is_image(&m) { GLYPH_IMAGE } else { GLYPH_VIDEO };
    thumb_image(c, pane, CARD_R, glyph, m.path.clone(), aspect.0, aspect.1);
    let fit = contain(pane, aspect.0, aspect.1);
    c.push(Cmd::BitmapRounded { rect: fit, radius: CARD_R.min(0.4 * fit.w.min(fit.h)), path: preview_key(&m.path) });
    y += pane.h + GAP;

    let line = format!("{} · {}", kind_label(&m), meta(&m));
    c.text(Rect::new(L, y, IW, 18.0), line, Font::Small, pal.muted, Align::Left);
    y + 18.0 + GAP
}

fn clipboard(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let pal = c.pal;
    if v.clipboard.is_empty() {
        return empty_state(c, y, &empty_copy(MediaFilter::Clipboard, v.cfg));
    }
    // History lives in memory only (nothing is written to disk).
    let note = format!("{} items · kept in memory only · click to copy, right-click for more", v.clipboard.len());
    c.text(Rect::new(L, y, IW, 22.0), note, Font::Small, pal.muted, Align::Left);
    y += 22.0 + GAP;
    for e in v.clipboard {
        let r = Rect::new(L, y, IW, CLIP_H);
        let hovered = c.hovered(&r);
        c.fill(r, CARD_R, if hovered { pal.pill_hover } else { pal.pill_bg });
        let thumb = Rect::new(L + 8.0, y + 8.0, 85.0, CLIP_H - 16.0);
        let (tag, glyph) = match e.kind {
            ClipboardContentKind::Text => ("Text", GLYPH_FILE),
            ClipboardContentKind::Image => ("Image", GLYPH_IMAGE),
            ClipboardContentKind::Files => ("Files", "\u{E8B7}"),
        };
        let inner_r = aether_ui::scene::inner_radius(CARD_R, 8.0);
        if e.kind == ClipboardContentKind::Image {
            thumb_image(c, thumb, inner_r, glyph, clip_key(e.id), e.width, e.height);
        } else {
            c.fill(thumb, inner_r, pal.bar_bg | 0xFF);
            c.text(thumb, glyph, Font::Icon, pal.muted, Align::Center);
        }
        let x = thumb.right() + 12.0;
        let preview = clip_preview(e);
        c.text(Rect::new(x, y + 10.0, R - 12.0 - x, 20.0), preview, Font::Ui, pal.text, Align::Left);
        let source = if e.source_app.is_empty() { "Unknown app" } else { &e.source_app };
        let meta = format!("{tag} · {source} · {} · {} ago", clip_size(e.byte_size as u64), age(v.now, e.captured_epoch));
        c.text(Rect::new(x, y + 36.0, R - 12.0 - x, 18.0), meta, Font::Small, pal.muted, Align::Left);
        c.hit(r, HubAction::ClipCopy(e.id));
        y += CLIP_H + 6.0;
    }
    y
}

/// Single-line preview of an entry.
fn clip_preview(e: &ClipboardEntry) -> String {
    let name = |p: &str| p.rsplit(['\\', '/']).next().unwrap_or(p).to_string();
    let raw = match e.kind {
        _ if !e.preview.trim().is_empty() => e.preview.clone(),
        ClipboardContentKind::Text => e.text.clone().unwrap_or_default(),
        ClipboardContentKind::Image => format!("Image {}×{}", e.width, e.height),
        ClipboardContentKind::Files => e.files.iter().map(|f| name(f)).collect::<Vec<_>>().join(", "),
    };
    raw.chars().take(160).map(|ch| if ch.is_control() { ' ' } else { ch }).collect::<String>().trim().to_string()
}

/// Clipboard text is usually tiny, where the shared formatter would round to `0K`.
fn clip_size(b: u64) -> String {
    if b < 1024 {
        format!("{b} B")
    } else {
        fmt_bytes(b)
    }
}

// ---- Context menus (pure; the window maps rows onto `MenuEntry`) -----------------------------

/// One context-menu row.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuRow {
    Item {
        label: String,
        icon: Option<char>,
        shortcut: Option<&'static str>,
        action: HubAction,
        danger: bool,
        disabled: bool,
    },
    /// Read-only caption (e.g. the Discord size warning).
    Info(String),
    Separator,
}

fn item(label: impl Into<String>, icon: Option<char>, shortcut: Option<&'static str>, action: HubAction) -> MenuRow {
    MenuRow::Item { label: label.into(), icon, shortcut, action, danger: false, disabled: false }
}

const CONVERSIONS: [(&str, &str); 4] =
    [("PNG", "png"), ("JPG", "jpg"), ("JPG (white background)", "white_jpg"), ("WebP (lossless)", "webp")];

/// Size caption shown only when a file is over the configured Discord upload limit.
fn discord_info(v: &HubView, m: &MediaItem) -> Option<MenuRow> {
    let limit = v.cfg.media.discord_limit_mb;
    aether_media::exceeds_discord_limit(m.size_bytes, limit)
        .then(|| MenuRow::Info(format!("{} · over Discord {limit} MB", fmt_bytes(m.size_bytes))))
}

/// Right-click menu for the media selection `paths` (one card, or a multi-selection).
pub fn media_menu(v: &HubView, paths: &[String]) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    let reveal = reveal_label(v.cfg);
    match paths {
        [] => {}
        [one] => {
            let m = find(v, one);
            let p = || m.path.clone();
            rows.push(item("Preview", Some('\u{E8A1}'), Some("Space"), HubAction::MediaPreview(Some(p()))));
            rows.push(MenuRow::Separator);
            if is_image(&m) {
                rows.push(item("Copy image", Some('\u{E8C8}'), Some("Ctrl+C"), HubAction::MediaCopyImage(p())));
                rows.push(item("Copy file", Some('\u{E8C8}'), None, HubAction::MediaCopyFile(p())));
            } else {
                rows.push(item("Copy file", Some('\u{E8C8}'), Some("Ctrl+C"), HubAction::MediaCopyFile(p())));
            }
            rows.push(item("Copy path", Some('\u{E71B}'), Some("Ctrl+Shift+C"), HubAction::Shot(ShotOp::Path, p())));
            if is_image(&m) {
                rows.push(MenuRow::Separator);
                for (label, format) in CONVERSIONS {
                    let action = HubAction::MediaConvert { path: p(), format: format.into() };
                    rows.push(item(format!("Convert to {label}"), Some('\u{E8AB}'), None, action));
                }
            }
            rows.push(MenuRow::Separator);
            rows.push(item("Send via LocalSend", Some('\u{E725}'), None, HubAction::MediaLocalSend(p())));
            rows.push(MenuRow::Separator);
            rows.push(item("Open", Some('\u{E8A7}'), None, HubAction::Shot(ShotOp::Open, p())));
            rows.push(item(reveal.clone(), Some('\u{E838}'), None, HubAction::Shot(ShotOp::Reveal, p())));
            // Destructive: last, red, and confirmed by the window before the Recycle Bin move.
            rows.push(MenuRow::Separator);
            rows.push(MenuRow::Item {
                label: "Move to Recycle Bin…".into(),
                icon: Some('\u{E74D}'),
                shortcut: None,
                action: HubAction::Shot(ShotOp::Delete, p()),
                danger: true,
                disabled: false,
            });
            if let Some(info) = discord_info(v, &m) {
                rows.push(MenuRow::Separator);
                rows.push(info);
            }
        }
        many => {
            let n = many.len();
            rows.push(item(format!("Copy {n} files"), Some('\u{E8C8}'), Some("Ctrl+C"), HubAction::MediaCopySelection));
            let images: Vec<String> =
                many.iter().filter(|p| is_image(&find(v, p))).cloned().collect();
            if !images.is_empty() {
                rows.push(MenuRow::Separator);
                for (label, format) in CONVERSIONS {
                    let action = HubAction::MediaConvertMany { paths: images.clone(), format: format.into() };
                    rows.push(item(format!("Convert {} images to {label}", images.len()), Some('\u{E8AB}'), None, action));
                }
            }
            rows.push(MenuRow::Separator);
            rows.push(item(format!("Send {n} via LocalSend"), Some('\u{E725}'), None, HubAction::SendSelectedFiles));
            rows.push(item(reveal, Some('\u{E838}'), None, HubAction::Shot(ShotOp::Reveal, many[0].clone())));
            rows.push(MenuRow::Separator);
            rows.push(item("Clear selection", Some('\u{E711}'), Some("Esc"), HubAction::ClearSelection));
        }
    }
    rows
}

/// "Reveal in <file manager>" for the configured manager, never a raw exe name.
pub fn reveal_label(cfg: &Config) -> String {
    format!("Reveal in {}", aether_files::launchers::file_manager_display_name(&cfg.preferred_file_manager))
}

/// Right-click menu for a clipboard history row.
pub fn clipboard_menu(e: &ClipboardEntry) -> Vec<MenuRow> {
    let copy = match e.kind {
        ClipboardContentKind::Image if e.image_png.is_empty() => MenuRow::Item {
            label: "Copy".into(),
            icon: Some('\u{E8C8}'),
            shortcut: None,
            action: HubAction::ClipCopy(e.id),
            danger: false,
            disabled: true,
        },
        _ => item("Copy", Some('\u{E8C8}'), None, HubAction::ClipCopy(e.id)),
    };
    vec![
        copy,
        MenuRow::Separator,
        MenuRow::Item {
            label: "Clear history".into(),
            icon: Some('\u{E74D}'),
            shortcut: None,
            action: HubAction::ClipClear,
            danger: true,
            disabled: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_fit() {
        let m = MediaItem { width: 1920, height: 1080, duration_ms: Some(65_400), ..Default::default() };
        assert_eq!(dimensions(&m), "1920×1080 · 01:05");
        assert_eq!(dimensions(&MediaItem::default()), "");
        let frame = Rect::new(10.0, 10.0, 160.0, 90.0);
        assert_eq!(contain(frame, 320, 180), frame);
        assert_eq!(contain(frame, 100, 100), Rect::new(45.0, 10.0, 90.0, 90.0));
        assert_eq!(contain(frame, 0, 5), frame);
        assert!(has_image_ext(r"C:\a.JPG") && !has_image_ext(r"C:\a.mp4") && !has_image_ext("noext"));
        assert_eq!((clip_size(12), clip_size(4096)), ("12 B".into(), "4K".into()));
        assert_eq!(video_tag(MediaKind::Screenshot), None);
        assert_eq!(video_tag(MediaKind::ObsReplay), Some("Replay"));
    }

    #[test]
    fn clip_previews_are_one_line() {
        let e = ClipboardEntry { text: Some("a\r\nb\u{0}".into()), ..Default::default() };
        assert_eq!(clip_preview(&e), "a  b");
        let e = ClipboardEntry {
            kind: ClipboardContentKind::Files,
            files: vec![r"C:\x\one.txt".into(), "two".into()],
            ..Default::default()
        };
        assert_eq!(clip_preview(&e), "one.txt, two");
    }

    #[test]
    fn clipboard_menu_disables_copy_without_image_bytes() {
        let img = ClipboardEntry { id: 3, kind: ClipboardContentKind::Image, ..Default::default() };
        assert!(matches!(&clipboard_menu(&img)[0], MenuRow::Item { disabled: true, .. }));
        let img = ClipboardEntry { image_png: std::sync::Arc::from([1u8, 2, 3]), ..img };
        assert!(matches!(&clipboard_menu(&img)[0], MenuRow::Item { disabled: false, action: HubAction::ClipCopy(3), .. }));
        assert!(clipboard_menu(&img)
            .iter()
            .any(|r| matches!(r, MenuRow::Item { danger: true, action: HubAction::ClipClear, .. })));
    }

    #[test]
    fn empty_states_have_a_glyph_help_and_an_action() {
        let cfg = Config::default();
        for f in [MediaFilter::All, MediaFilter::Screenshots, MediaFilter::Recordings, MediaFilter::Downloads, MediaFilter::Clipboard] {
            let e = empty_copy(f, &cfg);
            assert!(!e.title.is_empty() && e.text.ends_with('.'), "{f:?}");
            assert!(!e.title.chars().skip(1).any(char::is_uppercase), "sentence case: {}", e.title);
            assert_eq!(e.action.is_some(), f != MediaFilter::Clipboard, "{f:?}");
            let mut c = C::new(cfg.theme, None);
            let bottom = empty_state(&mut c, 100.0, &e);
            assert!(bottom > 200.0);
            // 32 px glyph: the icon font scaled ×2 inside a balanced transform.
            let push = c.cmds.iter().position(|c| matches!(c, Cmd::PushTransform { scale, .. } if *scale == 2.0)).unwrap();
            assert!(matches!(c.cmds[push + 1], Cmd::Text { font: Font::Icon, .. }));
            assert!(matches!(c.cmds[push + 2], Cmd::PopTransform));
            assert!(!c.cmds.iter().any(|c| matches!(c, Cmd::Text { font: Font::Tiny, .. })), "Tiny is for keycaps");
            let hits: Vec<_> = c.hits.iter().map(|h| h.1.clone()).collect();
            assert_eq!(hits, e.action.iter().map(|a| a.1.clone()).collect::<Vec<_>>());
        }
        assert_eq!(
            empty_copy(MediaFilter::Screenshots, &cfg).action.unwrap().1,
            HubAction::OpenPath("ms-screenclip:".into())
        );
        let mut custom = cfg.clone();
        custom.media.downloads_dir = Some(r"D:\Dl".into());
        assert_eq!(empty_copy(MediaFilter::Downloads, &custom).action.unwrap().1, HubAction::OpenPath(r"D:\Dl".into()));
        assert_eq!(empty_copy(MediaFilter::Recordings, &cfg).action.unwrap().1, HubAction::ObsLaunch);
    }

    #[test]
    fn recent_screenshots_pick_the_screenshots_filter() {
        let now = 1_000_000;
        let shot = |age: i64| ScreenshotItem {
            path: String::new(),
            name: String::new(),
            modified_epoch: if age < 0 { 0 } else { (now - age) as u64 },
            size_bytes: 0,
            thumb_width: 0,
            thumb_height: 0,
            thumb_bgra: std::sync::Arc::from([]),
        };
        let media = |kind, age: i64| MediaItem { kind, modified_epoch: (now - age) as u64, ..Default::default() };
        assert_eq!(default_filter(&[], &[], now), MediaFilter::All);
        assert_eq!(default_filter(&[], &[shot(30)], now), MediaFilter::Screenshots);
        assert_eq!(default_filter(&[], &[shot(RECENT_SECS)], now), MediaFilter::All);
        assert_eq!(default_filter(&[media(MediaKind::Screenshot, 599)], &[shot(5000)], now), MediaFilter::Screenshots);
        assert_eq!(default_filter(&[media(MediaKind::ObsRecording, 5)], &[], now), MediaFilter::All, "screenshots only");
        assert_eq!(default_filter(&[], &[shot(-1)], now), MediaFilter::All, "unknown time");
    }

    #[test]
    fn hero_candidates_cover_every_filter_once() {
        let m = |path: &str, kind, t| MediaItem { path: path.into(), kind, modified_epoch: t, ..Default::default() };
        let media = [
            m(r"C:\s.png", MediaKind::Screenshot, 9),
            m(r"C:\z.zip", MediaKind::Download, 8),
            m(r"C:\r.mkv", MediaKind::ObsRecording, 7),
            m(r"C:\d.jpg", MediaKind::Download, 6),
        ];
        let got = hero_candidates(&media, &[]);
        // All and Screenshots share the newest still; a zip download never gets a hero bitmap.
        assert_eq!(got, vec![(r"C:\s.png".into(), 9), (r"C:\r.mkv".into(), 7)]);
        let shot = ScreenshotItem {
            path: r"C:\only.png".into(),
            name: String::new(),
            modified_epoch: 3,
            size_bytes: 0,
            thumb_width: 0,
            thumb_height: 0,
            thumb_bgra: std::sync::Arc::from([]),
        };
        assert_eq!(hero_candidates(&[], &[shot]), vec![(r"C:\only.png".into(), 3)], "screenshots stand in");
        assert_eq!(hero_key(r"C:\s.png"), r"hero:C:\s.png");
    }

    #[test]
    fn hero_bar_and_spans() {
        let still = MediaItem { path: r"C:\a.png".into(), kind: MediaKind::Screenshot, ..Default::default() };
        let glyphs: Vec<_> = bar_actions(&still).into_iter().map(|a| a.0).collect();
        assert_eq!(glyphs, [GLYPH_COPY, GLYPH_OPEN, GLYPH_REVEAL, GLYPH_SEARCH, GLYPH_MORE]);
        assert_eq!(bar_actions(&still)[0].1, HubAction::Shot(ShotOp::Copy, r"C:\a.png".into()));
        let video = MediaItem { path: r"C:\a.mkv".into(), kind: MediaKind::ObsRecording, ..Default::default() };
        let acts = bar_actions(&video);
        assert_eq!(acts.len(), 4, "no reverse image search for videos");
        assert_eq!(acts[0].1, HubAction::MediaCopyFile(r"C:\a.mkv".into()));
        let thumb = Rect::new(L, 100.0, HERO.0, HERO.1);
        let r = bar_rects(thumb, 5);
        assert_eq!(r.len(), 5);
        assert!(r.iter().all(|b| b.w == BAR_BTN && b.h == BAR_BTN && thumb.contains((b.x, b.y)) && b.right() <= thumb.right()));
        assert!(r.windows(2).all(|w| w[0].right() + BAR_GAP == w[1].x));
        assert!(8.0 <= 0.4 * BAR_BTN && CARD_R <= 0.4 * (BAR_BTN + 2.0 * BAR_GAP));
        assert!((HERO.0 / HERO.1 - 16.0 / 9.0).abs() < 1e-3 && HERO.0 == IW);
        // Span 0 is the hero; the grid starts below it.
        let (t0, b0) = card_span(0);
        let (t1, b1) = card_span(1);
        let (t2, _) = card_span(2);
        let (t3, _) = card_span(3);
        assert_eq!(b0 - t0, HERO_H);
        assert_eq!(t1, b0 + CARD_GAP);
        assert_eq!((t1, b1 - t1), (t2, CARD_H), "two columns per row");
        assert_eq!(t3, b1 + CARD_GAP);
        assert_eq!(video_tag(MediaKind::ObsRecording), Some("Recording"));
        let mut cfg = Config::default();
        cfg.preferred_file_manager = "FPilot.exe".into();
        assert_eq!(reveal_label(&cfg), "Reveal in File Pilot");
        cfg.preferred_file_manager = "explorer.exe".into();
        assert_eq!(reveal_label(&cfg), "Reveal in File Explorer");
    }
}
