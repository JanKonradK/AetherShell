//! Non-destructive edit stack.
//!
//! `ops[..cursor]` are live; undo moves the cursor back, a new op drops the redo tail. Adjust
//! and straighten slider drags collapse into one entry. [`EditStack::fold`] reduces the live ops to
//! one geometry (quarter turns + flips, straighten, crop, resize), the latest adjustments and the
//! annotations re-mapped into the final frame; [`render`] applies them in a fixed order:
//! geometry → adjustments → baked redactions (vector annotations are composited by the caller).
//!
//! Stacks persist as JSON under `%LOCALAPPDATA%\AetherShell\photos\edits\<hash>.json`, keyed by
//! the image path and its modification time, with an additive schema: unknown ops are skipped.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::adjust::{self, AdjustParams};
use crate::annotate::{self, Annotation, NRect};
use crate::{geom, ImageBuf};

/// Crop aspect constraint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Aspect {
    #[default]
    Free,
    W16H9,
    W4H3,
    Square,
    W9H16,
}

impl Aspect {
    pub const ALL: [Aspect; 5] = [Self::Free, Self::W16H9, Self::W4H3, Self::Square, Self::W9H16];

    pub fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::W16H9 => "16:9",
            Self::W4H3 => "4:3",
            Self::Square => "1:1",
            Self::W9H16 => "9:16",
        }
    }

    /// Width / height, `None` for free.
    pub fn ratio(self) -> Option<f32> {
        match self {
            Self::Free => None,
            Self::W16H9 => Some(16.0 / 9.0),
            Self::W4H3 => Some(4.0 / 3.0),
            Self::Square => Some(1.0),
            Self::W9H16 => Some(9.0 / 16.0),
        }
    }

    /// The largest centred normalised crop of a `w × h` frame with this aspect.
    pub fn max_rect(self, w: u32, h: u32) -> NRect {
        let Some(r) = self.ratio() else { return NRect::FULL };
        let frame = w as f32 / h.max(1) as f32;
        if frame > r {
            let nw = r / frame;
            NRect { x: (1.0 - nw) * 0.5, y: 0.0, w: nw, h: 1.0 }
        } else {
            let nh = frame / r;
            NRect { x: 0.0, y: (1.0 - nh) * 0.5, w: 1.0, h: nh }
        }
    }
}

/// One edit. Geometry ops are relative to the result of the ops before them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditOp {
    /// Normalised crop of the straightened frame (absolute: replaces any earlier crop).
    Crop { rect: NRect, aspect: Aspect },
    /// Quarter turns clockwise (negative = counter-clockwise).
    Rotate90(i8),
    /// Absolute straighten angle in degrees (±45).
    Straighten(f32),
    Flip { h: bool, v: bool },
    /// Absolute slider values.
    Adjust(AdjustParams),
    Annotate(Annotation),
    /// Absolute output size in pixels.
    Resize { width: u32, height: u32 },
}

impl EditOp {
    fn collapses_with(&self, other: &EditOp) -> bool {
        matches!(
            (self, other),
            (EditOp::Adjust(_), EditOp::Adjust(_)) | (EditOp::Straighten(_), EditOp::Straighten(_)) | (EditOp::Crop { .. }, EditOp::Crop { .. })
        )
    }
}

/// Everything the live ops amount to.
#[derive(Debug, Clone, PartialEq)]
pub struct Folded {
    /// Quarter turns clockwise applied to the source, then a horizontal mirror.
    pub turns: u8,
    pub mirror: bool,
    pub straighten: f32,
    /// Crop in the straightened frame.
    pub crop: NRect,
    pub aspect: Aspect,
    pub resize: Option<(u32, u32)>,
    pub adjust: AdjustParams,
    /// In the final frame (after crop).
    pub annotations: Vec<Annotation>,
}

impl Default for Folded {
    fn default() -> Self {
        Self {
            turns: 0,
            mirror: false,
            straighten: 0.0,
            crop: NRect::FULL,
            aspect: Aspect::Free,
            resize: None,
            adjust: AdjustParams::default(),
            annotations: Vec::new(),
        }
    }
}

impl Folded {
    pub fn is_identity(&self) -> bool {
        *self == Folded::default()
    }

    /// Size of the oriented (turned) source.
    pub fn oriented_size(&self, w: u32, h: u32) -> (u32, u32) {
        if self.turns % 2 == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// Output size for a `w × h` source.
    pub fn output_size(&self, w: u32, h: u32) -> (u32, u32) {
        if let Some(r) = self.resize {
            return r;
        }
        let (ow, oh) = self.oriented_size(w, h);
        let c = self.crop.px(ow, oh);
        (c.w.max(1), c.h.max(1))
    }

    /// Cache key of the geometry part (adjustments and annotations excluded).
    pub fn geometry_key(&self, with_crop: bool) -> u64 {
        let mut b = vec![self.turns, u8::from(self.mirror)];
        b.extend_from_slice(&self.straighten.to_bits().to_le_bytes());
        if with_crop {
            for v in [self.crop.x, self.crop.y, self.crop.w, self.crop.h] {
                b.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            if let Some((w, h)) = self.resize {
                b.extend_from_slice(&w.to_le_bytes());
                b.extend_from_slice(&h.to_le_bytes());
            }
        }
        crate::fnv1a(0x9e37_79b9_7f4a_7c15, &b)
    }
}

/// The edit history of one image.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EditStack {
    pub ops: Vec<EditOp>,
    pub cursor: usize,
    /// A slider drag is open: the next collapsible op replaces the last one.
    dragging: bool,
}

impl EditStack {
    pub fn live(&self) -> &[EditOp] {
        &self.ops[..self.cursor.min(self.ops.len())]
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor < self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cursor == 0
    }

    /// Adds `op`, dropping the redo tail.
    pub fn push(&mut self, op: EditOp) {
        self.ops.truncate(self.cursor);
        self.ops.push(op);
        self.cursor = self.ops.len();
        self.dragging = false;
    }

    /// Adds a slider value (adjust / straighten / crop drag). While `dragging`, consecutive values
    /// of the same kind collapse into one entry; the drag closes with [`Self::end_drag`].
    pub fn push_drag(&mut self, op: EditOp) {
        let collapse = self.dragging && self.cursor == self.ops.len() && self.live().last().is_some_and(|l| l.collapses_with(&op));
        if collapse {
            if let Some(last) = self.ops.last_mut() {
                *last = op;
            }
        } else {
            self.push(op);
        }
        self.dragging = true;
    }

    pub fn end_drag(&mut self) {
        self.dragging = false;
    }

    pub fn undo(&mut self) -> bool {
        self.dragging = false;
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        self.dragging = false;
        if self.cursor >= self.ops.len() {
            return false;
        }
        self.cursor += 1;
        true
    }

    /// Back to the original: clears the history (the saved stack is removed on the next save).
    pub fn reset(&mut self) {
        self.ops.clear();
        self.cursor = 0;
        self.dragging = false;
    }

    /// Latest live adjustments.
    pub fn adjust(&self) -> AdjustParams {
        self.live()
            .iter()
            .rev()
            .find_map(|o| if let EditOp::Adjust(p) = o { Some(*p) } else { None })
            .unwrap_or_default()
    }

    /// Reduces the live ops for a `w × h` source.
    pub fn fold(&self, w: u32, h: u32) -> Folded {
        let mut f = Folded::default();
        for op in self.live() {
            match op {
                EditOp::Rotate90(k) => {
                    let k = k.rem_euclid(4) as u8;
                    for _ in 0..k {
                        // A clockwise quarter turn after the current transform: mirror then turn
                        // = turn' then mirror with the turn direction reversed.
                        f.turns = if f.mirror { (f.turns + 3) % 4 } else { (f.turns + 1) % 4 };
                        let map = |(x, y): (f32, f32)| (1.0 - y, x);
                        f.crop = map_rect(f.crop, &map);
                        for a in &mut f.annotations {
                            a.map_points(&map);
                        }
                        if let Some((rw, rh)) = f.resize {
                            f.resize = Some((rh, rw));
                        }
                    }
                }
                EditOp::Flip { h: fh, v: fv } => {
                    if *fh {
                        f.mirror = !f.mirror;
                        f.straighten = -f.straighten;
                        let map = |(x, y): (f32, f32)| (1.0 - x, y);
                        f.crop = map_rect(f.crop, &map);
                        for a in &mut f.annotations {
                            a.map_points(&map);
                        }
                    }
                    if *fv {
                        // Vertical mirror = horizontal mirror + half turn.
                        f.mirror = !f.mirror;
                        f.turns = (f.turns + 2) % 4;
                        f.straighten = -f.straighten;
                        let map = |(x, y): (f32, f32)| (x, 1.0 - y);
                        f.crop = map_rect(f.crop, &map);
                        for a in &mut f.annotations {
                            a.map_points(&map);
                        }
                    }
                }
                EditOp::Straighten(d) => f.straighten = if d.is_finite() { d.clamp(-45.0, 45.0) } else { 0.0 },
                EditOp::Crop { rect, aspect } => {
                    // `rect` is absolute in the straightened frame, so a later crop may grow back.
                    let old = f.crop;
                    let new = rect.clamped();
                    if new.w > 1e-4 && new.h > 1e-4 {
                        let (ow, oh) = f.oriented_size(w, h);
                        let long_old = (old.w * ow as f32).max(old.h * oh as f32);
                        let long_new = (new.w * ow as f32).max(new.h * oh as f32);
                        let k = if long_new > 0.0 { long_old / long_new } else { 1.0 };
                        // Final-frame point → straightened frame → new final frame.
                        let map = |(x, y): (f32, f32)| ((old.x + x * old.w - new.x) / new.w, (old.y + y * old.h - new.y) / new.h);
                        for a in &mut f.annotations {
                            a.map_points(&map);
                            a.scale_sizes(k);
                        }
                        f.crop = new;
                        f.aspect = *aspect;
                        f.resize = None;
                    }
                }
                EditOp::Adjust(p) => f.adjust = p.sanitized(),
                EditOp::Annotate(a) => f.annotations.push(a.clone()),
                EditOp::Resize { width, height } => {
                    if *width > 0 && *height > 0 && crate::decode_fits(*width, *height) {
                        f.resize = Some((*width, *height));
                    }
                }
            }
        }
        f
    }

    /// JSON document (`{"version":1,"ops":[...],"cursor":n}`).
    pub fn to_json(&self) -> String {
        let doc = Doc { version: 1, ops: self.ops.iter().filter_map(|o| serde_json::to_value(o).ok()).collect(), cursor: self.cursor };
        serde_json::to_string_pretty(&doc).unwrap_or_default()
    }

    /// Parses a document; unknown ops are skipped and the cursor clamped.
    pub fn from_json(text: &str) -> Option<Self> {
        let doc: Doc = serde_json::from_str(text).ok()?;
        let mut ops = Vec::new();
        let mut cursor = doc.cursor;
        for (i, v) in doc.ops.into_iter().enumerate() {
            match serde_json::from_value::<EditOp>(v) {
                Ok(op) => ops.push(op),
                Err(_) if i < doc.cursor => cursor = cursor.saturating_sub(1),
                Err(_) => {}
            }
        }
        let cursor = cursor.min(ops.len());
        Some(Self { ops, cursor, dragging: false })
    }
}

#[derive(Serialize, Deserialize)]
struct Doc {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    ops: Vec<serde_json::Value>,
    #[serde(default)]
    cursor: usize,
}

fn map_rect(r: NRect, f: &dyn Fn((f32, f32)) -> (f32, f32)) -> NRect {
    NRect::from_points(f((r.x, r.y)), f((r.x + r.w, r.y + r.h)))
}

/// Applies the geometry of `f` to `src`: turns + mirror, straighten, crop (when `with_crop`),
/// resize (scaled by `scale` for proxies).
pub fn render_geometry(src: &ImageBuf, f: &Folded, with_crop: bool, scale: f32) -> ImageBuf {
    let mut img = geom::rotate90(src.clone(), f.turns);
    if f.mirror {
        geom::flip(&mut img, true, false);
    }
    if f.straighten.abs() >= 0.01 {
        img = geom::straighten(&img, f.straighten);
    }
    if !with_crop {
        return img;
    }
    if f.crop != NRect::FULL {
        img = geom::crop(&img, f.crop.px(img.width, img.height));
    }
    if let Some((rw, rh)) = f.resize {
        let k = if scale.is_finite() && scale > 0.0 { scale.min(1.0) } else { 1.0 };
        let (tw, th) = (((rw as f32 * k).round() as u32).max(1), ((rh as f32 * k).round() as u32).max(1));
        img = geom::resize(&img, tw, th);
    }
    img
}

/// Geometry, adjustments and baked redactions (vector annotations are composited by the
/// caller through [`annotate::rasterize`]). `None` when cancelled.
pub fn render(src: &ImageBuf, f: &Folded, scale: f32, cancelled: &(dyn Fn() -> bool + Sync)) -> Option<ImageBuf> {
    let mut img = render_geometry(src, f, true, scale);
    if cancelled() {
        return None;
    }
    render_pixels_after_geometry(&mut img, f, cancelled).then_some(img)
}

/// Adjustments then baked redactions on an image that already has the geometry applied.
pub fn render_pixels_after_geometry(img: &mut ImageBuf, f: &Folded, cancelled: &(dyn Fn() -> bool + Sync)) -> bool {
    if !adjust::apply(img, &f.adjust, cancelled) {
        return false;
    }
    annotate::bake_redactions(img, &f.annotations);
    true
}

/// `%LOCALAPPDATA%\AetherShell\photos\edits`.
pub fn edits_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("AetherShell").join("photos").join("edits"))
}

/// File name of the stack of `path` modified at `mtime` (FNV-64 of the lower-cased path + mtime).
pub fn edit_file_name(path: &Path, mtime_100ns: u64) -> String {
    let p = path.to_string_lossy().to_lowercase();
    let h = crate::fnv1a(crate::fnv1a(0xcbf2_9ce4_8422_2325, p.as_bytes()), &mtime_100ns.to_le_bytes());
    format!("{h:016x}.json")
}

/// Last-write time of `path` in 100 ns ticks since the Unix epoch (`0` when unknown).
pub fn mtime_of(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| (d.as_nanos() / 100) as u64)
}

/// Loads the saved stack of `path` from `dir` (empty when none).
pub fn load_from(dir: &Path, path: &Path) -> EditStack {
    let f = dir.join(edit_file_name(path, mtime_of(path)));
    std::fs::read_to_string(f).ok().and_then(|t| EditStack::from_json(&t)).unwrap_or_default()
}

/// Saves (or, for an empty history, removes) the stack of `path` in `dir`.
pub fn save_to(dir: &Path, path: &Path, stack: &EditStack) -> Result<(), String> {
    let f = dir.join(edit_file_name(path, mtime_of(path)));
    if stack.ops.is_empty() {
        let _ = std::fs::remove_file(&f);
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    crate::encode::write_atomic(&f, stack.to_json().as_bytes())
}

/// [`load_from`] in [`edits_dir`].
pub fn load(path: &Path) -> EditStack {
    edits_dir().map(|d| load_from(&d, path)).unwrap_or_default()
}

/// [`save_to`] in [`edits_dir`].
pub fn save(path: &Path, stack: &EditStack) -> Result<(), String> {
    let d = edits_dir().ok_or("No local app data folder")?;
    save_to(&d, path, stack)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> impl Fn() -> bool + Sync {
        || false
    }

    #[test]
    fn slider_drags_collapse_and_undo_redo() {
        let mut s = EditStack::default();
        for v in [0.1, 0.2, 0.3, 0.4] {
            s.push_drag(EditOp::Adjust(AdjustParams { exposure: v, ..Default::default() }));
        }
        s.end_drag();
        assert_eq!(s.ops.len(), 1, "one drag = one entry");
        assert_eq!(s.adjust().exposure, 0.4);
        s.push_drag(EditOp::Adjust(AdjustParams { exposure: 0.4, contrast: 0.5, ..Default::default() }));
        s.end_drag();
        assert_eq!(s.ops.len(), 2, "a new drag is a new entry");
        assert!(s.undo());
        assert_eq!(s.adjust().contrast, 0.0);
        assert!(s.redo());
        assert_eq!(s.adjust().contrast, 0.5);
        assert!(!s.redo());
        s.undo();
        s.push(EditOp::Rotate90(1));
        assert_eq!(s.ops.len(), 2, "redo tail dropped");
        assert!(!s.can_redo());
        // A different op kind breaks the collapse even mid-drag.
        s.push_drag(EditOp::Straighten(3.0));
        s.push_drag(EditOp::Adjust(AdjustParams::default()));
        assert_eq!(s.ops.len(), 4);
        s.reset();
        assert!(s.is_empty() && !s.can_undo());
    }

    #[test]
    fn geometry_folds_turns_flips_and_crops() {
        let mut s = EditStack::default();
        s.push(EditOp::Rotate90(1));
        s.push(EditOp::Rotate90(1));
        s.push(EditOp::Rotate90(-1));
        let f = s.fold(400, 200);
        assert_eq!((f.turns, f.mirror), (1, false));
        assert_eq!(f.output_size(400, 200), (200, 400));
        // Four turns are identity; two flips cancel.
        let mut s = EditStack::default();
        for _ in 0..4 {
            s.push(EditOp::Rotate90(1));
        }
        s.push(EditOp::Flip { h: true, v: false });
        s.push(EditOp::Flip { h: true, v: false });
        assert!(s.fold(10, 10).is_identity());
        // A later crop replaces the earlier one (it may grow back); a turn carries it along.
        let mut s = EditStack::default();
        s.push(EditOp::Crop { rect: NRect { x: 0.5, y: 0.0, w: 0.5, h: 1.0 }, aspect: Aspect::Free });
        s.push(EditOp::Crop { rect: NRect { x: 0.5, y: 0.5, w: 0.5, h: 0.5 }, aspect: Aspect::Free });
        let f = s.fold(400, 200);
        assert_eq!(f.crop, NRect { x: 0.5, y: 0.5, w: 0.5, h: 0.5 });
        assert_eq!(f.output_size(400, 200), (200, 100));
        s.push(EditOp::Rotate90(1));
        let f = s.fold(400, 200);
        assert_eq!(f.crop, NRect { x: 0.0, y: 0.5, w: 0.5, h: 0.5 });
        assert_eq!(f.output_size(400, 200), (100, 200));
    }

    #[test]
    fn folded_geometry_matches_sequential_pixels() {
        // Pixel (x, y) = [x, y, 0, 255] on a 6×4 image.
        let mut src = ImageBuf::filled(6, 4, [0, 0, 0, 255]);
        for y in 0..4u32 {
            for x in 0..6u32 {
                let i = ((y * 6 + x) * 4) as usize;
                src.bgra[i] = x as u8;
                src.bgra[i + 1] = y as u8;
            }
        }
        let seqs: Vec<Vec<EditOp>> = vec![
            vec![EditOp::Flip { h: true, v: false }, EditOp::Rotate90(1)],
            vec![EditOp::Rotate90(1), EditOp::Flip { h: false, v: true }],
            vec![EditOp::Flip { h: false, v: true }, EditOp::Rotate90(-1), EditOp::Flip { h: true, v: false }],
            vec![EditOp::Rotate90(2), EditOp::Flip { h: true, v: true }, EditOp::Rotate90(3)],
        ];
        for ops in seqs {
            let mut expect = src.clone();
            for op in &ops {
                match op {
                    EditOp::Rotate90(k) => expect = geom::rotate90(expect, k.rem_euclid(4) as u8),
                    EditOp::Flip { h, v } => geom::flip(&mut expect, *h, *v),
                    _ => unreachable!(),
                }
            }
            let mut s = EditStack::default();
            for op in ops.clone() {
                s.push(op);
            }
            let got = render_geometry(&src, &s.fold(6, 4), true, 1.0);
            assert_eq!(got, expect, "{ops:?}");
        }
    }

    #[test]
    fn annotations_follow_later_geometry() {
        let mut s = EditStack::default();
        s.push(EditOp::Annotate(Annotation::Highlight { rect: NRect { x: 0.5, y: 0.5, w: 0.5, h: 0.5 }, color: 1 }));
        s.push(EditOp::Crop { rect: NRect { x: 0.5, y: 0.5, w: 0.5, h: 0.5 }, aspect: Aspect::Free });
        let f = s.fold(100, 100);
        assert_eq!(f.annotations[0].bounds(), NRect::FULL);
        s.push(EditOp::Flip { h: true, v: false });
        let f = s.fold(100, 100);
        assert_eq!(f.annotations[0].bounds(), NRect::FULL);
    }

    #[test]
    fn render_order_geometry_adjust_redact() {
        let src = ImageBuf::filled(40, 20, [100, 100, 100, 255]);
        let mut s = EditStack::default();
        s.push(EditOp::Rotate90(1));
        s.push(EditOp::Adjust(AdjustParams { exposure: 1.0, ..Default::default() }));
        s.push(EditOp::Annotate(Annotation::Redact { rect: NRect { x: 0.0, y: 0.0, w: 0.5, h: 0.5 }, block_size: 0.0 }));
        s.push(EditOp::Resize { width: 10, height: 20 });
        let out = render(&src, &s.fold(40, 20), 1.0, &never()).unwrap();
        assert_eq!((out.width, out.height), (10, 20));
        assert_eq!(out.pixel(0, 0), annotate::REDACT_FILL, "redaction after adjust stays black");
        assert_eq!(out.pixel(9, 19), [200, 200, 200, 255]);
        // Proxy scale halves the resize target.
        let half = render(&src, &s.fold(40, 20), 0.5, &never()).unwrap();
        assert_eq!((half.width, half.height), (5, 10));
        assert!(render(&src, &s.fold(40, 20), 1.0, &|| true).is_none());
    }

    #[test]
    fn json_round_trip_is_additive() {
        let mut s = EditStack::default();
        s.push(EditOp::Crop { rect: NRect { x: 0.1, y: 0.1, w: 0.5, h: 0.5 }, aspect: Aspect::W16H9 });
        s.push(EditOp::Rotate90(-1));
        s.push(EditOp::Straighten(4.5));
        s.push(EditOp::Flip { h: true, v: false });
        s.push(EditOp::Adjust(AdjustParams { saturation: 0.3, ..Default::default() }));
        s.push(EditOp::Annotate(Annotation::Text { rect: NRect::FULL, text: "Hi".into(), size: 0.05, color: 7 }));
        s.push(EditOp::Resize { width: 640, height: 480 });
        s.undo();
        let text = s.to_json();
        let back = EditStack::from_json(&text).unwrap();
        assert_eq!(back.ops, s.ops);
        assert_eq!(back.cursor, 6);
        // Unknown future ops and fields are skipped, not fatal.
        let future = r#"{"version":9,"cursor":3,"future":1,"ops":[{"rotate90":1},{"sparkle":{"x":1}},{"flip":{"h":true,"v":false,"extra":2}}]}"#;
        let f = EditStack::from_json(future).unwrap();
        assert_eq!(f.ops, vec![EditOp::Rotate90(1), EditOp::Flip { h: true, v: false }]);
        assert_eq!(f.cursor, 2);
        assert!(EditStack::from_json("not json").is_none());
        let partial: AdjustParams = serde_json::from_str(r#"{"exposure":0.5}"#).unwrap();
        assert_eq!(partial.exposure, 0.5);
    }

    #[test]
    fn persistence_keys_by_path_and_mtime() {
        let dir = std::env::temp_dir().join(format!("aether-imaging-edits-{}", std::process::id()));
        let img = dir.join("photo.png");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&img, b"x").unwrap();
        let store = dir.join("edits");
        let mut s = EditStack::default();
        s.push(EditOp::Rotate90(1));
        save_to(&store, &img, &s).unwrap();
        assert_eq!(load_from(&store, &img), s);
        assert_ne!(edit_file_name(&img, 1), edit_file_name(&img, 2));
        assert_eq!(edit_file_name(Path::new(r"C:\A\B.png"), 5), edit_file_name(Path::new(r"c:\a\b.PNG"), 5));
        save_to(&store, &img, &EditStack::default()).unwrap();
        assert!(load_from(&store, &img).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(edits_dir().is_some_and(|d| d.ends_with(r"AetherShell\photos\edits")));
    }

    #[test]
    fn aspect_rects() {
        let r = Aspect::Square.max_rect(400, 200);
        assert_eq!(r, NRect { x: 0.25, y: 0.0, w: 0.5, h: 1.0 });
        let r = Aspect::W16H9.max_rect(100, 100);
        assert!((r.h - 0.5625).abs() < 1e-5 && r.w == 1.0);
        assert_eq!(Aspect::Free.max_rect(3, 4), NRect::FULL);
        assert_eq!(Aspect::ALL.len(), 5);
    }
}
