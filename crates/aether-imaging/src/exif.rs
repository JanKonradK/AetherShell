//! Minimal TIFF IFD reader over raw EXIF bytes (no crate): camera, lens, capture time, exposure,
//! aperture, ISO, focal length and orientation.

/// Decoded EXIF fields shown in the info HUD.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExifInfo {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub date_time: Option<String>,
    /// Exposure time as `(numerator, denominator)` seconds.
    pub exposure: Option<(u32, u32)>,
    pub f_number: Option<f32>,
    pub iso: Option<u32>,
    pub focal_mm: Option<f32>,
    /// EXIF orientation `1..=8`.
    pub orientation: Option<u8>,
}

const TAG_MAKE: u16 = 0x010F;
const TAG_MODEL: u16 = 0x0110;
const TAG_ORIENTATION: u16 = 0x0112;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_EXPOSURE: u16 = 0x829A;
const TAG_FNUMBER: u16 = 0x829D;
const TAG_ISO: u16 = 0x8827;
const TAG_DATE_ORIGINAL: u16 = 0x9003;
const TAG_FOCAL: u16 = 0x920A;
const TAG_LENS_MODEL: u16 = 0xA434;

/// Largest IFD entry count accepted (corrupt data guard).
const MAX_ENTRIES: u16 = 512;

struct Tiff<'a> {
    b: &'a [u8],
    le: bool,
}

impl Tiff<'_> {
    fn u16(&self, at: usize) -> Option<u16> {
        let s = self.b.get(at..at + 2)?;
        Some(if self.le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let s = self.b.get(at..at + 4)?;
        let a = [s[0], s[1], s[2], s[3]];
        Some(if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
    }

    /// `(tag, type, count, value-or-offset position)` of each entry of the IFD at `off`.
    fn entries(&self, off: usize) -> Vec<(u16, u16, u32, usize)> {
        let Some(n) = self.u16(off).filter(|n| *n <= MAX_ENTRIES) else { return Vec::new() };
        (0..n as usize)
            .filter_map(|i| {
                let e = off + 2 + i * 12;
                Some((self.u16(e)?, self.u16(e + 2)?, self.u32(e + 4)?, e + 8))
            })
            .collect()
    }

    /// Byte position of an entry's data (inline when it fits in 4 bytes).
    fn data_at(&self, ty: u16, count: u32, pos: usize) -> Option<usize> {
        let size = type_size(ty)?.checked_mul(count as usize)?;
        if size <= 4 {
            Some(pos)
        } else {
            let off = self.u32(pos)? as usize;
            (off.checked_add(size)? <= self.b.len()).then_some(off)
        }
    }

    fn ascii(&self, ty: u16, count: u32, pos: usize) -> Option<String> {
        if ty != 2 || count == 0 || count > 4096 {
            return None;
        }
        let at = self.data_at(ty, count, pos)?;
        let raw = self.b.get(at..at + count as usize)?;
        let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
        let s = String::from_utf8_lossy(&raw[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    fn rational(&self, ty: u16, count: u32, pos: usize) -> Option<(u32, u32)> {
        if !(ty == 5 || ty == 10) || count == 0 {
            return None;
        }
        let at = self.data_at(ty, 1, pos)?;
        Some((self.u32(at)?, self.u32(at + 4)?))
    }

    fn uint(&self, ty: u16, count: u32, pos: usize) -> Option<u32> {
        if count == 0 {
            return None;
        }
        match ty {
            3 => self.u16(pos).map(u32::from),
            4 => self.u32(pos),
            1 => self.b.get(pos).map(|v| u32::from(*v)),
            _ => None,
        }
    }
}

fn type_size(ty: u16) -> Option<usize> {
    Some(match ty {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 => 8,
        _ => return None,
    })
}

/// Strips an `Exif\0\0` prefix (JPEG APP1 / HEIF item layout) when present.
fn tiff_start(raw: &[u8]) -> &[u8] {
    if raw.starts_with(b"Exif\0\0") {
        &raw[6..]
    } else {
        raw
    }
}

/// Parses raw EXIF (a TIFF header with IFD0, optionally behind `Exif\0\0`). `None` when the
/// bytes are not a TIFF structure.
pub fn parse(raw: &[u8]) -> Option<ExifInfo> {
    let b = tiff_start(raw);
    let le = match b.get(..4)? {
        [b'I', b'I', 42, 0] => true,
        [b'M', b'M', 0, 42] => false,
        _ => return None,
    };
    let t = Tiff { b, le };
    let ifd0 = t.u32(4)? as usize;
    let mut info = ExifInfo::default();
    let mut exif_ifd = None;
    for (tag, ty, count, pos) in t.entries(ifd0) {
        match tag {
            TAG_MAKE => info.make = t.ascii(ty, count, pos),
            TAG_MODEL => info.model = t.ascii(ty, count, pos),
            TAG_ORIENTATION => info.orientation = t.uint(ty, count, pos).and_then(|v| u8::try_from(v).ok()).filter(|v| (1..=8).contains(v)),
            TAG_EXIF_IFD => exif_ifd = t.uint(ty, count, pos).map(|v| v as usize),
            _ => {}
        }
    }
    if let Some(off) = exif_ifd.filter(|o| *o != ifd0 && *o < b.len()) {
        for (tag, ty, count, pos) in t.entries(off) {
            match tag {
                TAG_EXPOSURE => info.exposure = t.rational(ty, count, pos).filter(|r| r.1 != 0),
                TAG_FNUMBER => info.f_number = t.rational(ty, count, pos).filter(|r| r.1 != 0).map(|(n, d)| n as f32 / d as f32),
                TAG_ISO => info.iso = t.uint(ty, count, pos),
                TAG_DATE_ORIGINAL => info.date_time = t.ascii(ty, count, pos),
                TAG_FOCAL => info.focal_mm = t.rational(ty, count, pos).filter(|r| r.1 != 0).map(|(n, d)| n as f32 / d as f32),
                TAG_LENS_MODEL => info.lens = t.ascii(ty, count, pos),
                _ => {}
            }
        }
    }
    Some(info)
}

/// Finds a TIFF-style EXIF block inside a container (HEIF, PNG `eXIf`, WebP `EXIF`) by its
/// `Exif\0\0` marker, or the file itself when it is a TIFF.
pub fn find_in_container(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Some(bytes);
    }
    let i = bytes.windows(6).position(|w| w == b"Exif\0\0")?;
    Some(&bytes[i..])
}

/// `1/250 s`, `0.5 s`, `2 s`.
pub fn format_exposure((n, d): (u32, u32)) -> String {
    if d == 0 {
        return String::new();
    }
    if n >= d {
        let s = n as f32 / d as f32;
        if (s - s.round()).abs() < 0.05 {
            format!("{} s", s.round() as u32)
        } else {
            format!("{s:.1} s")
        }
    } else if n == 1 {
        format!("1/{d} s")
    } else {
        let inv = d as f32 / n as f32;
        if inv >= 2.0 {
            format!("1/{} s", inv.round() as u32)
        } else {
            format!("{:.1} s", n as f32 / d as f32)
        }
    }
}

impl ExifInfo {
    pub fn is_empty(&self) -> bool {
        self.make.is_none()
            && self.model.is_none()
            && self.lens.is_none()
            && self.date_time.is_none()
            && self.exposure.is_none()
            && self.f_number.is_none()
            && self.iso.is_none()
            && self.focal_mm.is_none()
    }

    /// Camera line: model, prefixed by the make unless the model already names it.
    pub fn camera(&self) -> Option<String> {
        match (&self.make, &self.model) {
            (Some(m), Some(md)) if md.to_lowercase().starts_with(&m.to_lowercase()) => Some(md.clone()),
            (Some(m), Some(md)) => Some(format!("{m} {md}")),
            (Some(m), None) => Some(m.clone()),
            (None, Some(md)) => Some(md.clone()),
            (None, None) => None,
        }
    }

    /// Exposure summary: `f/2.8 · 1/250 s · ISO 100 · 35 mm`.
    pub fn exposure_line(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(f) = self.f_number {
            parts.push(format!("f/{}", trim_float(f)));
        }
        if let Some(e) = self.exposure {
            parts.push(format_exposure(e));
        }
        if let Some(i) = self.iso {
            parts.push(format!("ISO {i}"));
        }
        if let Some(fl) = self.focal_mm {
            parts.push(format!("{} mm", trim_float(fl)));
        }
        (!parts.is_empty()).then(|| parts.join(" \u{00B7} "))
    }

    /// `(label, value)` rows for the HUD, skipping missing fields.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let mut r = Vec::new();
        if let Some(c) = self.camera() {
            r.push(("Camera", c));
        }
        if let Some(l) = &self.lens {
            r.push(("Lens", l.clone()));
        }
        if let Some(e) = self.exposure_line() {
            r.push(("Exposure", e));
        }
        if let Some(d) = &self.date_time {
            r.push(("Taken", pretty_date(d)));
        }
        r
    }
}

fn trim_float(v: f32) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// `2024:05:17 14:03:22` → `2024-05-17 14:03`.
fn pretty_date(d: &str) -> String {
    let b = d.as_bytes();
    if b.len() >= 16 && b[4] == b':' && b[7] == b':' {
        format!("{}-{}-{} {}", &d[0..4], &d[5..7], &d[8..10], &d[11..16])
    } else {
        d.to_string()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a TIFF with IFD0 (Make, Model, Orientation, ExifIFD) and an Exif IFD.
    pub(crate) fn synthetic_tiff(le: bool, orientation: u16) -> Vec<u8> {
        let p16 = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let p32 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut b: Vec<u8> = if le { b"II".to_vec() } else { b"MM".to_vec() };
        b.extend_from_slice(&p16(42));
        b.extend_from_slice(&p32(8));
        // Layout: IFD0 @8 (4 entries) = 2 + 48 + 4 = 54 → data @62.
        let ifd0_n = 4u16;
        let exif_off = 8 + 2 + 12 * ifd0_n as u32 + 4;
        let exif_n = 6u16;
        let data0 = exif_off + 2 + 12 * exif_n as u32 + 4;
        let make = b"Aether\0";
        let model = b"Aether Cam X100\0";
        let date = b"2024:05:17 14:03:22\0";
        let lens = b"35mm F1.4\0";
        let mut data: Vec<u8> = Vec::new();
        let mut put = |d: &[u8]| {
            let off = data0 + data.len() as u32;
            data.extend_from_slice(d);
            off
        };
        let make_off = put(make);
        let model_off = put(model);
        let date_off = put(date);
        let lens_off = put(lens);
        let mut rat = |n: u32, d: u32| {
            let mut v = Vec::new();
            v.extend_from_slice(&p32(n));
            v.extend_from_slice(&p32(d));
            put(&v)
        };
        let exp_off = rat(1, 250);
        let fn_off = rat(28, 10);
        let fl_off = rat(35, 1);
        let entry = |b: &mut Vec<u8>, tag: u16, ty: u16, count: u32, val: [u8; 4]| {
            b.extend_from_slice(&p16(tag));
            b.extend_from_slice(&p16(ty));
            b.extend_from_slice(&p32(count));
            b.extend_from_slice(&val);
        };
        let short = |v: u16| {
            let s = p16(v);
            [s[0], s[1], 0, 0]
        };
        b.extend_from_slice(&p16(ifd0_n));
        entry(&mut b, TAG_MAKE, 2, make.len() as u32, p32(make_off));
        entry(&mut b, TAG_MODEL, 2, model.len() as u32, p32(model_off));
        entry(&mut b, TAG_ORIENTATION, 3, 1, short(orientation));
        entry(&mut b, TAG_EXIF_IFD, 4, 1, p32(exif_off));
        b.extend_from_slice(&p32(0));
        assert_eq!(b.len() as u32, exif_off);
        b.extend_from_slice(&p16(exif_n));
        entry(&mut b, TAG_EXPOSURE, 5, 1, p32(exp_off));
        entry(&mut b, TAG_FNUMBER, 5, 1, p32(fn_off));
        entry(&mut b, TAG_ISO, 3, 1, short(400));
        entry(&mut b, TAG_DATE_ORIGINAL, 2, date.len() as u32, p32(date_off));
        entry(&mut b, TAG_FOCAL, 5, 1, p32(fl_off));
        entry(&mut b, TAG_LENS_MODEL, 2, lens.len() as u32, p32(lens_off));
        b.extend_from_slice(&p32(0));
        assert_eq!(b.len() as u32, data0);
        b.extend_from_slice(&data);
        b
    }

    #[test]
    fn parses_little_and_big_endian() {
        for le in [true, false] {
            let raw = synthetic_tiff(le, 6);
            let i = parse(&raw).expect("tiff");
            assert_eq!(i.make.as_deref(), Some("Aether"));
            assert_eq!(i.model.as_deref(), Some("Aether Cam X100"));
            assert_eq!(i.lens.as_deref(), Some("35mm F1.4"));
            assert_eq!(i.date_time.as_deref(), Some("2024:05:17 14:03:22"));
            assert_eq!(i.exposure, Some((1, 250)));
            assert_eq!(i.f_number, Some(2.8));
            assert_eq!(i.iso, Some(400));
            assert_eq!(i.focal_mm, Some(35.0));
            assert_eq!(i.orientation, Some(6));
            assert_eq!(i.camera().as_deref(), Some("Aether Cam X100"));
            assert_eq!(i.exposure_line().as_deref(), Some("f/2.8 \u{00B7} 1/250 s \u{00B7} ISO 400 \u{00B7} 35 mm"));
            assert_eq!(i.rows().len(), 4);
            assert_eq!(i.rows()[3].1, "2024-05-17 14:03");
        }
    }

    #[test]
    fn exif_prefix_and_container_scan() {
        let mut raw = b"Exif\0\0".to_vec();
        raw.extend(synthetic_tiff(true, 3));
        assert_eq!(parse(&raw).unwrap().orientation, Some(3));
        let mut container = b"....ftypheic....junk".to_vec();
        container.extend_from_slice(&raw);
        let found = find_in_container(&container).unwrap();
        assert_eq!(parse(found).unwrap().iso, Some(400));
        let tiff = synthetic_tiff(false, 1);
        assert_eq!(find_in_container(&tiff).unwrap().len(), tiff.len());
    }

    #[test]
    fn rejects_garbage_and_bad_orientation() {
        assert!(parse(b"").is_none());
        assert!(parse(b"GIF89a").is_none());
        let mut raw = synthetic_tiff(true, 9);
        assert_eq!(parse(&raw).unwrap().orientation, None);
        // Truncated: IFD0 offset past the end yields an empty record, never a panic.
        raw.truncate(20);
        let i = parse(&raw).unwrap();
        assert!(i.is_empty());
        let mut huge = b"II*\0".to_vec();
        huge.extend_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        assert!(parse(&huge).unwrap().is_empty());
    }

    #[test]
    fn exposure_formatting() {
        assert_eq!(format_exposure((1, 250)), "1/250 s");
        assert_eq!(format_exposure((10, 2500)), "1/250 s");
        assert_eq!(format_exposure((2, 1)), "2 s");
        assert_eq!(format_exposure((3, 2)), "1.5 s");
        assert_eq!(format_exposure((7, 10)), "0.7 s");
        assert_eq!(format_exposure((1, 0)), "");
    }
}
