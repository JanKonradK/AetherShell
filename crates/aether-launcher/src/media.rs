//! Recent media results: copy by default, `convert <name> [to <format>]` for images.

use std::path::Path;

use aether_types::{LauncherAction, LauncherCategory, LauncherItem, MediaItem, MediaKind};

use crate::fuzzy::score_match;

/// Minimum query length before media is consulted.
const MIN_QUERY: usize = 3;
/// Cap on media hits blended into a regular search.
const MAX_HITS: usize = 4;
/// Score of hits matched only through their kind (`screenshot`, `replay`).
const KIND_SCORE: i32 = 110;
/// Score of `convert` hits.
const CONVERT_SCORE: i32 = 1500;
const CONVERT_FORMATS: [&str; 3] = ["png", "jpg", "webp"];
/// Convertible image sources.
const IMAGE_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// Formats the image at `path` can be converted to; empty for non-images.
pub fn convert_formats(path: &str) -> impl Iterator<Item = &'static str> {
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let is_image = IMAGE_EXTENSIONS.contains(&ext.as_str());
    let own = if ext == "jpeg" { "jpg".to_string() } else { ext };
    CONVERT_FORMATS.into_iter().filter(move |f| is_image && *f != own)
}

const fn kind_label(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Screenshot => "Screenshot",
        MediaKind::ObsRecording => "OBS recording",
        MediaKind::ObsReplay => "OBS replay",
        MediaKind::Download => "Download",
        MediaKind::ClipboardImage => "Clipboard image",
    }
}

fn subtitle(m: &MediaItem, hint: &str) -> String {
    let label = kind_label(m.kind);
    if m.width > 0 && m.height > 0 {
        format!("{label}  ·  {}×{}  ·  {hint}", m.width, m.height)
    } else {
        format!("{label}  ·  {hint}")
    }
}

/// Hits for `query` in `media` (newest first). Items without a backing file are skipped.
pub fn search(query: &str, media: &[MediaItem]) -> Vec<LauncherItem> {
    let query = query.trim().to_lowercase();
    let files = media.iter().filter(|m| !m.path.is_empty());
    if let Some(rest) = query.strip_prefix("convert").filter(|r| r.is_empty() || r.starts_with(' ')) {
        return convert_items(rest, files);
    }
    if query.chars().count() < MIN_QUERY {
        return Vec::new();
    }
    let mut items: Vec<_> = files
        .filter_map(|m| {
            // File names are long, so scattered fuzzy hits would be noise: require a substring.
            let by_name = m.name.to_lowercase().contains(&query).then(|| score_match(&query, &m.name)).flatten();
            let by_kind = kind_label(m.kind).to_lowercase().contains(&query).then_some(KIND_SCORE);
            Some(LauncherItem {
                title: m.name.clone(),
                subtitle: subtitle(m, "Enter to copy"),
                category: LauncherCategory::Media,
                score: by_name.max(by_kind)?,
                action: LauncherAction::CopyMediaFile(m.path.clone()),
            })
        })
        .collect();
    // Stable: equal scores stay newest first.
    items.sort_by_key(|i| std::cmp::Reverse(i.score));
    items.truncate(MAX_HITS);
    items
}

/// `rest` is the query after `convert`, with its leading space if any.
fn convert_items<'a>(rest: &str, files: impl Iterator<Item = &'a MediaItem>) -> Vec<LauncherItem> {
    let (filter, format) = match rest.rsplit_once(" to ") {
        Some((name, "jpeg")) => (name, Some("jpg")),
        Some((name, format)) => (name, Some(format)),
        None => (rest, None),
    };
    let filter = filter.trim();
    files
        .filter(|m| m.name.to_lowercase().contains(filter))
        .flat_map(|m| convert_formats(&m.path).map(move |f| (m, f)))
        .filter(|(_, f)| format.is_none_or(|want| want.trim() == *f))
        .take(crate::MAX_RESULTS)
        .enumerate()
        .map(|(i, (m, f))| LauncherItem {
            title: format!("Convert {} to {}", m.name, f.to_uppercase()),
            subtitle: subtitle(m, "Enter to convert"),
            category: LauncherCategory::Media,
            score: CONVERT_SCORE - i as i32,
            action: LauncherAction::ConvertMedia { path: m.path.clone(), format: f.into() },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, kind: MediaKind) -> MediaItem {
        MediaItem { name: name.into(), path: format!(r"D:\{name}"), kind, ..MediaItem::default() }
    }

    fn library() -> Vec<MediaItem> {
        vec![
            item("raid.png", MediaKind::Screenshot),
            item("raid.mkv", MediaKind::ObsReplay),
            item("goto town.jpeg", MediaKind::Download),
            MediaItem { path: String::new(), ..item("raid-pathless.png", MediaKind::ClipboardImage) },
        ]
    }

    fn titles(query: &str) -> Vec<String> {
        search(query, &library()).into_iter().map(|i| i.title).collect()
    }

    #[test]
    fn matches_names_and_kinds() {
        assert_eq!(titles("raid"), ["raid.png", "raid.mkv"]);
        assert_eq!(titles("replay"), ["raid.mkv"]);
        assert!(titles("ra").is_empty());
        assert!(titles("rdpng").is_empty());
    }

    #[test]
    fn convert_offers_other_image_formats_only() {
        assert_eq!(titles("convert raid"), ["Convert raid.png to JPG", "Convert raid.png to WEBP"]);
        assert_eq!(titles("convert raid.png to jpeg"), ["Convert raid.png to JPG"]);
        assert_eq!(titles("convert goto town"), ["Convert goto town.jpeg to PNG", "Convert goto town.jpeg to WEBP"]);
        assert_eq!(titles("convert to png"), ["Convert goto town.jpeg to PNG"]);
        assert!(titles("convert raid to mp4").is_empty());
        assert_eq!(convert_formats(r"D:\a.mkv").count(), 0);
    }
}
