//! Isolated SFNT/TTC font collection (`FontSet`) with strict pre-validation and `harfrust` +
//! `skrifa` text shaping / outline extraction. Zero host OS font access.

pub(crate) mod layout;

use std::sync::Arc;

use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};

use crate::limits::SvgError;
use crate::path_stroke::{PathBuf, PathBuilder};

/// Maximum font blobs accepted by one [`FontSet`].
pub const MAX_SVG_FONT_BLOBS: usize = 64;
/// Maximum combined byte size across all font blobs (64 MiB).
pub const MAX_SVG_FONT_BYTES: usize = 64 << 20;
/// Maximum faces inside one TrueType/OpenType Collection (`.ttc`/`.otc`).
const MAX_SVG_TTC_FACES: u32 = 64;

#[derive(Clone)]
pub(crate) struct LoadedFace {
    pub(crate) data: Arc<[u8]>,
    pub(crate) index: u32,
    pub(crate) families: Vec<Box<str>>,
    pub(crate) weight: u16,
    pub(crate) italic: bool,
}

/// Validated, isolated in-memory font set for SVG `<text>` rendering (zero host OS fonts).
#[derive(Clone, Default)]
pub struct FontSet {
    faces: Vec<LoadedFace>,
    fallback_family: Option<Box<str>>,
    total_bytes: usize,
}

impl std::fmt::Debug for FontSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontSet")
            .field("faces", &self.faces.len())
            .field("fallback_family", &self.fallback_family)
            .finish()
    }
}

impl FontSet {
    /// Creates an empty isolated [`FontSet`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates and adds an SFNT (`.ttf`/`.otf`) or TTC (`.ttc`/`.otc`) font blob.
    pub fn add_font_bytes(&mut self, bytes: impl Into<Arc<[u8]>>) -> Result<(), SvgError> {
        let blob: Arc<[u8]> = bytes.into();
        if self.faces.len() >= MAX_SVG_FONT_BLOBS {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum font count of {MAX_SVG_FONT_BLOBS}"
            )));
        }
        if blob.is_empty() {
            return Err(SvgError::new("SVG font data is empty"));
        }
        let next_total_bytes = self
            .total_bytes
            .checked_add(blob.len())
            .filter(|&n| n <= MAX_SVG_FONT_BYTES)
            .ok_or_else(|| {
                SvgError::new(format!(
                    "SVG font data exceeds maximum budget of {MAX_SVG_FONT_BYTES} bytes"
                ))
            })?;

        let face_count = validate_font_blob(&blob).ok_or_else(|| {
            SvgError::new("SVG font data contains incomplete or malformed font tables")
        })?;

        let mut pending_faces: Vec<LoadedFace> = Vec::new();
        for idx in 0..face_count {
            let Ok(font) = FontRef::from_index(&blob, idx) else {
                continue;
            };
            let mut families: Vec<Box<str>> = Vec::new();
            for sid in [
                skrifa::string::StringId::TYPOGRAPHIC_FAMILY_NAME,
                skrifa::string::StringId::FAMILY_NAME,
            ] {
                for s in font.localized_strings(sid) {
                    let name: String = s.chars().collect();
                    let trimmed = name.trim();
                    if !trimmed.is_empty()
                        && !families.iter().any(|f| f.eq_ignore_ascii_case(trimmed))
                    {
                        families.push(trimmed.into());
                    }
                }
            }
            let attrs = font.attributes();
            let weight = attrs.weight.value().round().clamp(100.0, 900.0) as u16;
            let italic = attrs.style != skrifa::attribute::Style::Normal;
            pending_faces.push(LoadedFace {
                data: Arc::clone(&blob),
                index: idx,
                families,
                weight,
                italic,
            });
        }
        if pending_faces.is_empty() {
            return Err(SvgError::new("SVG font data contains no valid font faces"));
        }
        if self.faces.len().saturating_add(pending_faces.len()) > MAX_SVG_FONT_BLOBS {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum font count of {MAX_SVG_FONT_BLOBS}"
            )));
        }
        self.faces.extend(pending_faces);
        self.total_bytes = next_total_bytes;
        Ok(())
    }

    /// Sets the fallback family used for generic families (`sans-serif`, `serif`, `monospace`,
    /// `cursive`, `fantasy`), omitted `font-family`, and unknown family names.
    pub fn set_fallback_family(&mut self, family: impl AsRef<str>) {
        let trimmed = family.as_ref().trim();
        if !trimmed.is_empty() {
            self.fallback_family = Some(trimmed.into());
        }
    }

    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    /// Resolves the best matching loaded face for a CSS `font-family` list, `weight`, and `italic`.
    pub(crate) fn select_face(&self, family_list: &str, weight: u16, italic: bool) -> Option<&LoadedFace> {
        if self.faces.is_empty() {
            return None;
        }
        let fallback_name = self.fallback_family.as_deref().or_else(|| {
            self.faces
                .first()
                .and_then(|f| f.families.first())
                .map(|s| s.as_ref())
        });

        for raw in family_list.split(',') {
            let name = raw
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim();
            if name.is_empty() {
                continue;
            }
            let target = if is_generic_family(name) {
                fallback_name
            } else {
                Some(name)
            };
            if let Some(t) = target
                && let Some(face) = self.best_face_for_family(t, weight, italic)
            {
                return Some(face);
            }
        }
        if let Some(fb) = fallback_name
            && let Some(face) = self.best_face_for_family(fb, weight, italic)
        {
            return Some(face);
        }
        self.faces.first()
    }

    fn best_face_for_family(&self, family: &str, weight: u16, italic: bool) -> Option<&LoadedFace> {
        let mut best: Option<(&LoadedFace, (u8, u16))> = None;
        for face in &self.faces {
            if !face.families.iter().any(|f| f.eq_ignore_ascii_case(family)) {
                continue;
            }
            let style_pen = u8::from(face.italic != italic);
            let weight_pen = face.weight.abs_diff(weight);
            let score = (style_pen, weight_pen);
            if best.is_none_or(|(_, b_score)| score < b_score) {
                best = Some((face, score));
            }
        }
        best.map(|(f, _)| f)
    }
}

fn is_generic_family(name: &str) -> bool {
    name.eq_ignore_ascii_case("serif")
        || name.eq_ignore_ascii_case("sans-serif")
        || name.eq_ignore_ascii_case("monospace")
        || name.eq_ignore_ascii_case("cursive")
        || name.eq_ignore_ascii_case("fantasy")
        || name.eq_ignore_ascii_case("system-ui")
}

/// Shapes `text` with `harfrust` and extracts glyph outlines via `skrifa`, returning
/// `(outline_path, total_advance_x, ascent, descent)`.
pub(crate) fn shape_run_to_path(
    face: &LoadedFace,
    text: &str,
    font_size: f32,
    letter_spacing: f32,
    origin_x: f32,
    baseline_y: f32,
) -> Option<(Option<PathBuf>, f32, f32, f32)> {
    let sk_font = FontRef::from_index(&face.data, face.index).ok()?;
    let hf_font = harfrust::FontRef::from_index(&face.data, face.index).ok()?;
    let metrics = sk_font.metrics(Size::new(font_size), LocationRef::default());
    let upem = f32::from(metrics.units_per_em).max(1.0);
    let scale = font_size / upem;

    let shaper_data = harfrust::ShaperData::new(&hf_font);
    let shaper = shaper_data.shaper(&hf_font).build();
    let mut buf = harfrust::UnicodeBuffer::new();
    buf.push_str(text);
    buf.guess_segment_properties();
    let glyph_buf = shaper.shape(buf, harfrust::ShapeOptions::default());

    let outlines = sk_font.outline_glyphs();
    let size = Size::new(font_size);
    let mut pb = PathBuilder::new();
    let mut pen_x = origin_x;
    let infos = glyph_buf.glyph_infos();
    let positions = glyph_buf.glyph_positions();

    for (idx, (info, pos)) in infos.iter().zip(positions.iter()).enumerate() {
        let gx = pen_x + pos.x_offset as f32 * scale;
        let gy = baseline_y - pos.y_offset as f32 * scale;
        if let Some(og) = outlines.get(GlyphId::new(info.glyph_id)) {
            let mut glyph_pb = PathBuilder::new();
            let mut pen = SvgOutlinePen {
                pb: &mut glyph_pb,
                ox: gx,
                oy: gy,
            };
            let settings = DrawSettings::unhinted(size, LocationRef::default());
            if og.draw(settings, &mut pen).is_ok() {
                pb.push_path_builder(&glyph_pb);
            }
        }
        pen_x += pos.x_advance as f32 * scale;
        if idx + 1 < infos.len() {
            pen_x += letter_spacing;
        }
    }

    Some((pb.finish(), pen_x - origin_x, metrics.ascent, metrics.descent))
}

struct SvgOutlinePen<'a> {
    pb: &'a mut PathBuilder,
    ox: f32,
    oy: f32,
}

impl OutlinePen for SvgOutlinePen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(self.ox + x, self.oy - y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.pb.line_to(self.ox + x, self.oy - y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.pb
            .quad_to(self.ox + cx0, self.oy - cy0, self.ox + x, self.oy - y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.pb.cubic_to(
            self.ox + cx0,
            self.oy - cy0,
            self.ox + cx1,
            self.oy - cy1,
            self.ox + x,
            self.oy - y,
        );
    }

    fn close(&mut self) {
        self.pb.close();
    }
}

// --- Strict SFNT / TTC pre-validator (matches rune-image's security contract) ---

fn read_be_u16(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes: [u8; 2] = data.get(offset..end)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn read_be_u32(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes: [u8; 4] = data.get(offset..end)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// Validates an SFNT or TTC blob upfront, returning the validated face count on success.
fn validate_font_blob(data: &[u8]) -> Option<u32> {
    if data.get(0..4) == Some(b"ttcf") {
        if data.len() < 12 {
            return None;
        }
        let version = read_be_u32(data, 4)?;
        if version != 0x0001_0000 && version != 0x0002_0000 {
            return None;
        }
        let num_fonts = read_be_u32(data, 8)?;
        if num_fonts == 0 || num_fonts > MAX_SVG_TTC_FACES {
            return None;
        }
        let table_end = (num_fonts as usize)
            .checked_mul(4)
            .and_then(|n| 12usize.checked_add(n))?;
        if table_end > data.len() {
            return None;
        }
        for i in 0..num_fonts as usize {
            let face_offset = read_be_u32(data, 12 + i * 4)?;
            if !validate_sfnt_face_at(data, face_offset as usize) {
                return None;
            }
        }
        return Some(num_fonts);
    }
    validate_sfnt_face_at(data, 0).then_some(1)
}

fn validate_sfnt_face_at(data: &[u8], sfnt_offset: usize) -> bool {
    let Some(sfnt_ver) = sfnt_offset
        .checked_add(4)
        .and_then(|end| data.get(sfnt_offset..end))
    else {
        return false;
    };
    if !matches!(sfnt_ver, b"\x00\x01\x00\x00" | b"OTTO" | b"true") {
        return false;
    }
    let Some(num_tables) = read_be_u16(data, sfnt_offset + 4) else {
        return false;
    };
    if num_tables == 0 {
        return false;
    }
    let Some(dir_start) = sfnt_offset.checked_add(12) else {
        return false;
    };
    let Some(dir_end) = usize::from(num_tables)
        .checked_mul(16)
        .and_then(|n| dir_start.checked_add(n))
    else {
        return false;
    };
    if dir_end > data.len() {
        return false;
    }

    let (mut head, mut maxp, mut hhea, mut hmtx, mut cmap, mut glyf, mut loca, mut cff, mut cff2) =
        (None, None, None, None, None, None, None, None, None);

    for i in 0..usize::from(num_tables) {
        let rec = dir_start + i * 16;
        let tag = &data[rec..rec + 4];
        let Some(offset) = read_be_u32(data, rec + 8) else {
            return false;
        };
        let Some(length) = read_be_u32(data, rec + 12) else {
            return false;
        };
        let Some(end) = (offset as usize).checked_add(length as usize) else {
            return false;
        };
        if end > data.len() {
            return false;
        }
        let table = &data[offset as usize..end];
        match tag {
            b"head" => head = Some(table),
            b"maxp" => maxp = Some(table),
            b"hhea" => hhea = Some(table),
            b"hmtx" => hmtx = Some(table),
            b"cmap" => cmap = Some(table),
            b"glyf" => glyf = Some(table),
            b"loca" => loca = Some(table),
            b"CFF " => cff = Some(table),
            b"CFF2" => cff2 = Some(table),
            _ => {}
        }
    }

    let Some(head) = head else { return false };
    if head.len() < 54 || read_be_u32(head, 12) != Some(0x5F0F_3CF5) {
        return false;
    }
    if !read_be_u16(head, 18).is_some_and(|u| (16..=16384).contains(&u)) {
        return false;
    }
    let Some(loc_fmt) = read_be_u16(head, 50) else {
        return false;
    };
    if loc_fmt != 0 && loc_fmt != 1 {
        return false;
    }

    let Some(maxp) = maxp else { return false };
    let Some(num_glyphs) = (maxp.len() >= 6).then(|| read_be_u16(maxp, 4)).flatten() else {
        return false;
    };
    if num_glyphs == 0 {
        return false;
    }

    let Some(hhea) = hhea else { return false };
    let Some(num_h) = (hhea.len() >= 36).then(|| read_be_u16(hhea, 34)).flatten() else {
        return false;
    };
    if num_h == 0 || num_h > num_glyphs {
        return false;
    }

    let Some(hmtx) = hmtx else { return false };
    let Some(min_hmtx) = usize::from(num_h).checked_mul(4).and_then(|full| {
        usize::from(num_glyphs - num_h)
            .checked_mul(2)
            .and_then(|lsbs| full.checked_add(lsbs))
    }) else {
        return false;
    };
    if hmtx.len() < min_hmtx {
        return false;
    }

    let Some(cmap) = cmap else { return false };
    let Some(cmap_tables) = (cmap.len() >= 4).then(|| read_be_u16(cmap, 2)).flatten() else {
        return false;
    };
    if cmap_tables == 0 {
        return false;
    }
    let Some(cmap_dir_end) = usize::from(cmap_tables)
        .checked_mul(8)
        .and_then(|n| 4usize.checked_add(n))
    else {
        return false;
    };
    if cmap_dir_end > cmap.len() {
        return false;
    }
    let mut has_cmap = false;
    for j in 0..usize::from(cmap_tables) {
        let Some(sub_off) = read_be_u32(cmap, 8 + j * 8) else {
            return false;
        };
        if (sub_off as usize) >= cmap_dir_end && validate_cmap_subtable(cmap, sub_off as usize) {
            has_cmap = true;
            break;
        }
    }
    if !has_cmap {
        return false;
    }

    let has_tt = match (glyf, loca) {
        (Some(g), Some(l)) => validate_loca(g, l, num_glyphs, loc_fmt),
        _ => false,
    };
    let has_cff = cff.is_some_and(validate_cff);
    let has_cff2 = cff2.is_some_and(validate_cff2);
    has_tt || has_cff || has_cff2
}

fn validate_cmap_subtable(cmap: &[u8], sub_off: usize) -> bool {
    let Some(format) = read_be_u16(cmap, sub_off) else {
        return false;
    };
    let (min_len, decl_len): (usize, usize) = match format {
        0 | 2 | 4 | 6 => {
            let Some(len) = sub_off.checked_add(2).and_then(|o| read_be_u16(cmap, o)) else {
                return false;
            };
            (6, usize::from(len))
        }
        8 | 10 | 12 | 13 => {
            let Some(len) = sub_off.checked_add(4).and_then(|o| read_be_u32(cmap, o)) else {
                return false;
            };
            (12, len as usize)
        }
        14 => {
            let Some(len) = sub_off.checked_add(2).and_then(|o| read_be_u32(cmap, o)) else {
                return false;
            };
            (10, len as usize)
        }
        _ => return false,
    };
    decl_len >= min_len && sub_off.checked_add(decl_len).is_some_and(|end| end <= cmap.len())
}

fn validate_loca(glyf: &[u8], loca: &[u8], num_glyphs: u16, loc_fmt: u16) -> bool {
    if glyf.is_empty() {
        return false;
    }
    let count = usize::from(num_glyphs) + 1;
    let step = if loc_fmt == 0 { 2usize } else { 4usize };
    let Some(min_len) = count.checked_mul(step) else {
        return false;
    };
    if loca.len() < min_len {
        return false;
    }
    let mut prev = 0usize;
    for i in 0..count {
        let off = if loc_fmt == 0 {
            let Some(raw) = read_be_u16(loca, i * 2) else {
                return false;
            };
            usize::from(raw) * 2
        } else {
            let Some(raw) = read_be_u32(loca, i * 4) else {
                return false;
            };
            raw as usize
        };
        if off < prev || off > glyf.len() {
            return false;
        }
        prev = off;
    }
    true
}
fn validate_cff_index(t: &[u8], pos: usize, count_size: usize) -> Option<usize> {
    let count: usize = if count_size == 2 {
        usize::from(read_be_u16(t, pos)?)
    } else {
        read_be_u32(t, pos)? as usize
    };
    let after_count = pos.checked_add(count_size)?;
    if count == 0 {
        return (after_count <= t.len()).then_some(after_count);
    }
    let off_size = usize::from(*t.get(after_count)?);
    if !(1..=4).contains(&off_size) {
        return None;
    }
    let offsets_start = after_count.checked_add(1)?;
    let offsets_len = count.checked_add(1)?.checked_mul(off_size)?;
    let data_base = offsets_start.checked_add(offsets_len)?;
    if data_base > t.len() {
        return None;
    }
    let last_off_pos = offsets_start + count * off_size;
    let mut last_off = 0usize;
    for &b in t.get(last_off_pos..last_off_pos + off_size)? {
        last_off = (last_off << 8) | usize::from(b);
    }
    if last_off == 0 {
        return None;
    }
    let end = data_base.checked_add(last_off - 1)?;
    (end <= t.len()).then_some(end)
}

fn validate_cff(t: &[u8]) -> bool {
    if t.len() < 4 || t[0] != 1 || t[2] < 4 || usize::from(t[2]) > t.len() {
        return false;
    }
    let mut pos = usize::from(t[2]);
    for _ in 0..4 {
        let Some(next) = validate_cff_index(t, pos, 2) else {
            return false;
        };
        pos = next;
    }
    true
}

fn validate_cff2(t: &[u8]) -> bool {
    if t.len() < 5 || t[0] != 2 || t[2] < 5 || usize::from(t[2]) > t.len() {
        return false;
    }
    let Some(top_dict_len) = read_be_u16(t, 3) else {
        return false;
    };
    let Some(subr_pos) = usize::from(t[2]).checked_add(usize::from(top_dict_len)) else {
        return false;
    };
    if subr_pos > t.len() {
        return false;
    }
    validate_cff_index(t, subr_pos, 4).is_some()
}
