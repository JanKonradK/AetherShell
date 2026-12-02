//! Quick launch, inline folder browser (breadcrumb, image grid), multi-select and OLE drag-and-drop.
//!
//! Ctrl+A selects every visible entry and Esc clears the selection, then leaves the browser
//! (`hub_window::escape`).

use std::path::Path;
use std::sync::OnceLock;

use super::*;
use crate::scene::{fmt_bytes, Cmd};
use aether_files::launchers;
use aether_types::FileEntry;

/// List row height without / with a detail line.
const ROW_H: f32 = 44.0;
/// Inner height of a list row's controls.
const ROW_CTRL: f32 = 28.0;

/// Whether File Pilot is installed (probed once; never a dead button).
fn file_pilot_installed() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| launchers::find_executable("FPilot.exe").is_some())
}

/// Quick-launch buttons; File Pilot only when it is installed.
fn launch_buttons(everything_running: bool, file_pilot: bool) -> Vec<(&'static str, HubAction)> {
    let mut out = vec![
        ("Terminal", HubAction::Terminal { admin: false }),
        ("Terminal (admin)", HubAction::Terminal { admin: true }),
    ];
    if file_pilot {
        out.push(("File Pilot", HubAction::Manager("FPilot.exe".into())));
    }
    out.push(("File Explorer", HubAction::Manager("explorer.exe".into())));
    if !everything_running {
        out.push(("Start Everything", HubAction::StartEverything));
    }
    out
}

/// Breadcrumb of `dir`: `(label, path)` from the root down, the last entry being `dir` itself.
fn breadcrumb(dir: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Path::new(dir)
        .ancestors()
        .filter_map(|p| {
            let path = p.to_str().filter(|s| !s.is_empty())?;
            let label = p.file_name().map_or_else(|| path.trim_end_matches(['\\', '/']).to_string(), |n| n.to_string_lossy().into_owned());
            Some((label, path.to_string()))
        })
        .collect();
    out.reverse();
    out
}

pub fn build(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    if let Some(dir) = v.browse_dir {
        return build_browser(c, v, dir, y);
    }

    let pal = c.pal;
    let f = v.files;
    let launch = launch_buttons(f.everything_running, file_pilot_installed());
    let w = (IW - GAP * (launch.len() - 1) as f32) / launch.len() as f32;
    for (i, (label, action)) in launch.into_iter().enumerate() {
        c.button(Rect::new(L + (w + GAP) * i as f32, y, w, 32.0), label, Font::Small, pal.text, false, action);
    }
    y += 32.0 + GROUP_GAP;

    let favorites = if f.favorites.is_empty() { &v.cfg.favorite_folders } else { &f.favorites };
    if !favorites.is_empty() {
        y = section(c, y, "Folders", "");
        let w = (IW - 2.0 * GAP) / 3.0;
        for (i, fav) in favorites.iter().enumerate() {
            let r = Rect::new(L + (w + GAP) * (i % 3) as f32, y + (ROW_H + GAP) * (i / 3) as f32, w, ROW_H);
            c.fill(r, 12.0, if c.hovered(&r) { pal.pill_hover } else { pal.pill_bg });
            c.text(Rect::new(r.x + 12.0, r.y, w - 24.0, r.h), &*fav.name, Font::Ui, pal.text, Align::Left);
            c.hit(r, HubAction::BrowseFolder(fav.path.clone()));
        }
        y += (ROW_H + GAP) * favorites.len().div_ceil(3) as f32 - GAP + GROUP_GAP;
    }

    let seg = |label: &'static str, x: FilesFilter| (label, v.files_filter == x, HubAction::Filter(x));
    c.segmented(
        Rect::new(L, y, IW, 32.0),
        &[seg("Downloads", FilesFilter::Downloads), seg("Recent", FilesFilter::Recent), seg("Installed", FilesFilter::Installed)],
    );
    y += 32.0 + GAP;
    y = selection_toolbar(c, v, y);

    match v.files_filter {
        FilesFilter::Downloads => entries(c, v, y, &f.recent_downloads),
        FilesFilter::Recent => entries(c, v, y, &f.recent_files),
        FilesFilter::Installed => {
            if f.recent_installs.is_empty() {
                return empty(c, y, "Nothing here yet");
            }
            for a in &f.recent_installs {
                let path = Some(a.install_location.trim().trim_matches('"')).filter(|p| !p.is_empty());
                y = row(c, v, y, &a.name, &format!("{} · {}", a.version, a.install_date), path, false);
            }
            y
        }
    }
}

fn build_browser(c: &mut C, v: &HubView, dir: &str, mut y: f32) -> f32 {
    let pal = c.pal;
    let bar = Rect::new(L, y, IW, 32.0);
    c.icon_button(Rect::new(bar.x, bar.y + 2.0, 28.0, 28.0), "\u{E72B}", pal.muted, false, HubAction::BrowseClose);
    let manager = launchers::file_manager_display_name(&v.cfg.preferred_file_manager);
    let open = format!("Open in {manager}");
    let open_w = ((v.measure)(&open, Font::Small).ceil() + 24.0).min(200.0);
    let open_r = Rect::new(R - open_w, bar.y + 2.0, open_w, 28.0);
    c.button(open_r, &open, Font::Small, pal.text, false, HubAction::OpenFolder(dir.to_string()));

    // Breadcrumb: earlier segments are links (muted), the current folder is plain text. Leading
    // segments collapse into "…" when the trail does not fit.
    let left = bar.x + 36.0;
    let room = (open_r.x - 8.0 - left).max(40.0);
    let trail = breadcrumb(dir);
    let sep_w = (v.measure)("›", Font::Small).ceil() + 8.0;
    let widths: Vec<f32> = trail.iter().map(|(l, _)| ((v.measure)(l, Font::Small).ceil() + 8.0).min(180.0)).collect();
    let mut first = 0;
    while first + 1 < trail.len() && widths[first..].iter().sum::<f32>() + sep_w * (trail.len() - first) as f32 > room {
        first += 1;
    }
    let mut x = left;
    if first > 0 {
        c.text(Rect::new(x, bar.y, 16.0, bar.h), "…", Font::Small, pal.muted, Align::Left);
        x += 16.0;
    }
    for (i, (label, path)) in trail.iter().enumerate().skip(first) {
        let last = i + 1 == trail.len();
        if i > first || first > 0 {
            c.text(Rect::new(x, bar.y, sep_w, bar.h), "›", Font::Small, pal.muted, Align::Center);
            x += sep_w;
        }
        let w = widths[i].min((left + room - x).max(0.0));
        let r = Rect::new(x, bar.y + 2.0, w, 28.0);
        if last {
            c.text(r, label.as_str(), Font::UiBold, pal.text, Align::Left);
        } else {
            if c.hovered(&r) {
                c.fill(r, 8.0, pal.pill_bg);
            }
            c.text(r, label.as_str(), Font::Small, pal.muted, Align::Center);
            c.hit(r, HubAction::BrowseFolder(path.clone()));
        }
        x += w;
    }
    y += 32.0 + GAP;

    y = selection_toolbar(c, v, y);

    if v.browse_entries.is_empty() {
        return empty(c, y, "This folder is empty");
    }

    // Separate images that have preloaded thumbnails from general files & folders.
    let mut thumbs: Vec<&FileEntry> = Vec::new();
    let mut list: Vec<&FileEntry> = Vec::new();
    for e in v.browse_entries {
        if !e.is_dir && v.shots.iter().any(|s| s.path == e.path) {
            thumbs.push(e);
        } else {
            list.push(e);
        }
    }

    if !thumbs.is_empty() {
        y = section(c, y, "Images", &thumbs.len().to_string());
        let cols = 3;
        let cw = (IW - GAP * (cols - 1) as f32) / cols as f32;
        let ch = 128.0;
        for (i, e) in thumbs.iter().enumerate() {
            let cx = L + (cw + GAP) * (i % cols) as f32;
            let cy = y + (ch + GAP) * (i / cols) as f32;
            let r = Rect::new(cx, cy, cw, ch);
            let sel = v.selected_paths.iter().any(|p| p == &e.path);
            c.fill(r, 12.0, if sel { ThemePalette::with_alpha(pal.accent, 0x30) } else { pal.pill_bg });
            let thumb = Rect::new(cx + (cw - 160.0) * 0.5, cy + 6.0, 160.0, 90.0);
            c.fill(thumb, 8.0, pal.bar_bg);
            c.push(Cmd::BitmapRounded { rect: thumb, radius: 8.0, path: e.path.clone() });
            // Two hit regions cover the whole card except the checkbox, so a click or drag
            // anywhere selects the image: the image area above (`cy..cy + 98`) and the filename
            // strip to the right of the checkbox (`cx + 28..`, `cy + 98..cy + ch`).
            c.hit(Rect::new(cx, cy, cw, 98.0), HubAction::SelectFile { path: e.path.clone(), is_dir: false });
            let chk = Rect::new(cx + 8.0, cy + 101.0, 18.0, 18.0);
            draw_checkbox(c, chk, sel, &e.path);
            c.hit(
                Rect::new(cx + 28.0, cy + 98.0, cw - 28.0, ch - 98.0),
                HubAction::SelectFile { path: e.path.clone(), is_dir: false },
            );
            c.text(Rect::new(cx + 30.0, cy + 101.0, cw - 38.0, 20.0), &*e.name, Font::Small, pal.text, Align::Left);
        }
        y += (ch + GAP) * thumbs.len().div_ceil(cols) as f32 + GROUP_GAP - GAP;
    }

    if !list.is_empty() {
        y = section(c, y, "Files and folders", "");
        for e in list {
            let detail = if e.is_dir {
                "Folder".to_string()
            } else {
                format!("{} · {} ago", fmt_bytes(e.size_bytes), age(v.now, e.modified_epoch))
            };
            y = row(c, v, y, &e.name, &detail, Some(&e.path), e.is_dir);
        }
    }
    y
}

fn draw_checkbox(c: &mut C, r: Rect, checked: bool, path: &str) {
    let pal = c.pal;
    c.fill(r, 4.0, if checked { pal.accent } else { pal.pill_hover });
    if checked {
        c.text(r, "\u{E73E}", Font::Icon, pal.panel_bg | 0xFF, Align::Center);
    }
    c.hit(r, HubAction::ToggleSelect(path.to_string()));
}

fn entries(c: &mut C, v: &HubView, mut y: f32, list: &[FileEntry]) -> f32 {
    if list.is_empty() {
        return empty(c, y, "Nothing here yet");
    }
    for e in list {
        let size = if e.is_dir { "Folder".to_string() } else { fmt_bytes(e.size_bytes) };
        let detail = format!("{size} · {} ago", age(v.now, e.modified_epoch));
        y = row(c, v, y, &e.name, &detail, Some(&e.path), e.is_dir);
    }
    y
}

/// One 44 DIP list row: checkbox, name, muted detail, trailing Browse/Reveal.
fn row(c: &mut C, v: &HubView, y: f32, name: &str, detail: &str, path: Option<&str>, is_dir: bool) -> f32 {
    let pal = c.pal;
    let sel = path.is_some_and(|p| v.selected_paths.iter().any(|s| s == p));
    let full = Rect::new(L, y, IW, ROW_H);
    if sel {
        c.fill(full, 8.0, ThemePalette::with_alpha(pal.accent, 0x24));
    } else if path.is_some() && c.hovered(&full) {
        c.fill(full, 8.0, pal.pill_bg);
    }
    let cy = y + (ROW_H - ROW_CTRL) * 0.5;
    let name_x = if path.is_some() { L + 36.0 } else { L + 12.0 };
    c.text(Rect::new(name_x, y, IW - 290.0, ROW_H), name, Font::Ui, pal.text, Align::Left);
    c.text(Rect::new(R - 236.0, y, 150.0, ROW_H), detail, Font::Small, pal.muted, Align::Right);
    if let Some(p) = path {
        let body = Rect::new(L + 32.0, y, IW - 112.0, ROW_H);
        c.hit(body, HubAction::SelectFile { path: p.to_string(), is_dir });
        draw_checkbox(c, Rect::new(L + 10.0, y + (ROW_H - 18.0) * 0.5, 18.0, 18.0), sel, p);
        let r = Rect::new(R - 76.0, cy, 72.0, ROW_CTRL);
        c.button(
            r,
            if is_dir { "Browse" } else { "Reveal" },
            Font::Small,
            pal.text,
            false,
            if is_dir { HubAction::BrowseFolder(p.to_string()) } else { HubAction::Reveal(p.to_string()) },
        );
    }
    y + ROW_H
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_pilot_button_only_when_installed() {
        let labels = |fp| launch_buttons(false, fp).into_iter().map(|(l, _)| l).collect::<Vec<_>>();
        assert!(labels(true).contains(&"File Pilot"));
        assert!(!labels(false).contains(&"File Pilot"));
        assert!(!launch_buttons(true, true).iter().any(|(l, _)| *l == "Start Everything"), "no dead toggle");
        for (l, _) in launch_buttons(false, true) {
            let first_upper = l.chars().next().is_some_and(char::is_uppercase);
            let rest_lower = l.split_whitespace().skip(1).all(|w| w == "Everything" || w == "Explorer" || w == "Pilot" || w.starts_with('(') || w.chars().all(|c| !c.is_uppercase()));
            assert!(first_upper && rest_lower, "sentence case: {l}");
        }
    }

    #[test]
    fn breadcrumb_walks_from_the_root_to_the_folder() {
        let b = breadcrumb(r"C:\Users\me\Pictures");
        let labels: Vec<_> = b.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels.last(), Some(&"Pictures"));
        assert_eq!(b.last().unwrap().1, r"C:\Users\me\Pictures");
        assert!(labels.contains(&"Users") && labels.contains(&"me"));
        assert!(b.windows(2).all(|w| w[1].1.starts_with(&w[0].1)), "each segment extends its parent");
    }
}
