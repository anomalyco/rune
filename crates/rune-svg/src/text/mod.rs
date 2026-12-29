//! Isolated SFNT/TTC font collection (`FontSet`) with strict pre-validation and `rune-font`
//! text shaping / outline extraction. Zero host OS font access.

pub(crate) mod fallback;
pub(crate) mod layout;
pub(crate) mod scratch;

pub use fallback::{FontFallbackFn, SharedFontBytes};

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_font::{
    F2Dot14, FontRef, Os2, guess_script_direction, is_default_ignorable, name_id, tags,
};

use crate::limits::SvgError;
use crate::path_stroke::{PathBuf, PathBuilder};

pub(crate) use scratch::TextCompileScratch;
use scratch::{ShapePlanKeyRef, outline_glyph_into};

/// Maximum font blobs accepted by one [`FontSet`].
pub const MAX_SVG_FONT_BLOBS: usize = 64;
/// Maximum combined byte size across all font blobs (64 MiB).
pub const MAX_SVG_FONT_BYTES: usize = 64 << 20;
/// Maximum faces inside one TrueType/OpenType Collection (`.ttc`/`.otc`).
pub(super) const MAX_SVG_TTC_FACES: u32 = 64;
/// `head.macStyle` bit for bold faces when `OS/2` is absent.
const HEAD_MAC_STYLE_BOLD: u16 = 1 << 0;
/// `head.macStyle` bit for italic faces when `OS/2` is absent.
const HEAD_MAC_STYLE_ITALIC: u16 = 1 << 1;
/// Process-wide monotonic identifier assigned to each validated immutable font blob so cached
/// `ShapePlan` and CFF1 descriptor entries never collide across distinct `FontSet`s.
pub(super) static NEXT_FONT_BLOB_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub(crate) enum SvgFontData {
    Static(&'static [u8]),
    Shared(Arc<[u8]>),
    Erased(SharedFontBytes),
}

impl SvgFontData {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(bytes) => bytes,
            Self::Shared(bytes) => bytes,
            Self::Erased(bytes) => bytes.as_ref().as_ref(),
        }
    }
}

/// Pre-parsed, immutable per-face metrics in unscaled font design units, cached at load time so
/// repeated `<text>` and `<tspan>` runs avoid re-reading `head`, `OS/2`, `hhea`, and `fvar`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FaceMetrics {
    pub(crate) units_per_em: u16,
    pub(crate) ascender: f32,
    pub(crate) descender: f32,
    pub(crate) has_fvar: bool,
}

#[derive(Clone)]
pub(crate) struct LoadedFace {
    pub(crate) blob_id: u64,
    pub(crate) data: SvgFontData,
    pub(crate) index: u32,
    pub(crate) families: Vec<Box<str>>,
    pub(crate) weight: u16,
    pub(crate) italic: bool,
    pub(crate) is_fixed_pitch: bool,
    pub(crate) metrics: Option<FaceMetrics>,
}

/// Validated, isolated in-memory font set for SVG `<text>` rendering (zero host OS fonts unless a
/// caller explicitly attaches a [`FontFallbackFn`] via [`Self::set_fallback_resolver`]).
#[derive(Clone, Default)]
pub struct FontSet {
    pub(super) faces: Vec<LoadedFace>,
    fallback_family: Option<Box<str>>,
    pub(super) fallback: Option<FontFallbackFn>,
    blob_count: usize,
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
        self.add_font_data(SvgFontData::Shared(bytes.into()))
    }

    /// Validates and adds a `'static` SFNT (`.ttf`/`.otf`) or TTC (`.ttc`/`.otc`) font blob
    /// without copying its bytes onto the heap.
    pub fn add_static_font_bytes(&mut self, bytes: &'static [u8]) -> Result<(), SvgError> {
        self.add_font_data(SvgFontData::Static(bytes))
    }

    fn add_font_data(&mut self, blob: SvgFontData) -> Result<(), SvgError> {
        let raw = blob.as_slice();
        if self.blob_count >= MAX_SVG_FONT_BLOBS {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum font count of {MAX_SVG_FONT_BLOBS}"
            )));
        }
        if raw.is_empty() {
            return Err(SvgError::new("SVG font data is empty"));
        }
        let next_total_bytes = self
            .total_bytes
            .checked_add(raw.len())
            .filter(|&n| n <= MAX_SVG_FONT_BYTES)
            .ok_or_else(|| {
                SvgError::new(format!(
                    "SVG font data exceeds maximum budget of {MAX_SVG_FONT_BYTES} bytes"
                ))
            })?;

        let face_count = validate_font_blob(raw).ok_or_else(|| {
            SvgError::new("SVG font data contains incomplete or malformed font tables")
        })?;

        let blob_id = NEXT_FONT_BLOB_ID.fetch_add(1, Ordering::Relaxed);
        let pending_faces: Vec<LoadedFace> = (0..face_count)
            .filter_map(|idx| load_face(blob_id, &blob, idx))
            .collect();
        if pending_faces.is_empty() {
            return Err(SvgError::new("SVG font data contains no valid font faces"));
        }
        self.faces.extend(pending_faces);
        self.blob_count += 1;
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

    /// Attaches or clears an optional lazy fallback font resolver invoked only when a `<text>` run
    /// contains characters missing from every face already loaded in this [`FontSet`].
    pub fn set_fallback_resolver(&mut self, resolver: Option<FontFallbackFn>) {
        self.fallback = resolver;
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
            if is_monospace_generic(name)
                && let Some(face) = self.best_matching_face(weight, italic, |f| f.is_fixed_pitch)
            {
                return Some(face);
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
        self.best_matching_face(weight, italic, |face| {
            face.families.iter().any(|f| f.eq_ignore_ascii_case(family))
        })
    }

    fn best_matching_face(
        &self,
        weight: u16,
        italic: bool,
        matches: impl Fn(&LoadedFace) -> bool,
    ) -> Option<&LoadedFace> {
        let mut best: Option<(&LoadedFace, (u8, u16))> = None;
        for face in &self.faces {
            if !matches(face) {
                continue;
            }
            let score = (u8::from(face.italic != italic), face.weight.abs_diff(weight));
            if best.is_none_or(|(_, b_score)| score < b_score) {
                best = Some((face, score));
            }
        }
        best.map(|(f, _)| f)
    }
}

fn is_monospace_generic(name: &str) -> bool {
    name.eq_ignore_ascii_case("monospace") || name.eq_ignore_ascii_case("ui-monospace")
}

pub(super) fn load_face(blob_id: u64, blob: &SvgFontData, idx: u32) -> Option<LoadedFace> {
    let font = FontRef::from_index(blob.as_slice(), idx).ok()?;
    let mut families: Vec<Box<str>> = Vec::new();
    if let Ok(name_table) = font.name() {
        for sid in [name_id::TYPO_FAMILY, name_id::FAMILY] {
            if let Some(preferred) = name_table.get(sid) {
                push_unique_family(&mut families, &preferred);
            }
            for rec in name_table.records() {
                if rec.name_id == sid
                    && let Some(decoded) = name_table.decode_record(&rec)
                {
                    push_unique_family(&mut families, &decoded);
                }
            }
        }
    }
    let head = font.head().ok();
    let os2 = font.os2().ok();
    let (weight, italic) = if let Some(os2) = os2 {
        (os2.weight_class.clamp(100, 900), os2.is_italic() || os2.is_oblique())
    } else if let Some(head) = head {
        let weight = if (head.mac_style & HEAD_MAC_STYLE_BOLD) != 0 { 700 } else { 400 };
        (weight, (head.mac_style & HEAD_MAC_STYLE_ITALIC) != 0)
    } else {
        (400, false)
    };
    let is_fixed_pitch = font.post().is_ok_and(|post| post.is_fixed_pitch);
    let metrics = head.map(|head| {
        let (ascender, descender) = unscaled_line_metrics(&font, os2);
        let has_fvar = font.fvar().ok().flatten().is_some_and(|f| f.axis_count() > 0);
        FaceMetrics { units_per_em: head.units_per_em, ascender, descender, has_fvar }
    });
    Some(LoadedFace {
        blob_id,
        data: blob.clone(),
        index: idx,
        families,
        weight,
        italic,
        is_fixed_pitch,
        metrics,
    })
}

pub(super) fn is_generic_family(name: &str) -> bool {
    name.eq_ignore_ascii_case("serif")
        || name.eq_ignore_ascii_case("sans-serif")
        || name.eq_ignore_ascii_case("monospace")
        || name.eq_ignore_ascii_case("cursive")
        || name.eq_ignore_ascii_case("fantasy")
        || name.eq_ignore_ascii_case("system-ui")
        || name.eq_ignore_ascii_case("ui-sans-serif")
        || name.eq_ignore_ascii_case("ui-serif")
        || name.eq_ignore_ascii_case("ui-monospace")
        || name.eq_ignore_ascii_case("ui-rounded")
}

fn push_unique_family(families: &mut Vec<Box<str>>, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !families.iter().any(|f| f.eq_ignore_ascii_case(trimmed)) {
        families.push(trimmed.into());
    }
}

/// Computes unscaled `(ascent, descent)` in y-up font units, following OpenType / FreeType order.
fn unscaled_line_metrics(font: &FontRef<'_>, os2: Option<Os2>) -> (f32, f32) {
    if let Some(os2) = os2
        && os2.use_typo_metrics()
    {
        return (
            f32::from(os2.s_typo_ascender),
            f32::from(os2.s_typo_descender),
        );
    }
    let (mut ascent, mut descent) = match font.hhea() {
        Ok(hhea) => (f32::from(hhea.ascender), f32::from(hhea.descender)),
        Err(_) => (0.0, 0.0),
    };
    if ascent == 0.0
        && descent == 0.0
        && let Some(os2) = os2
    {
        if os2.s_typo_ascender != 0 || os2.s_typo_descender != 0 {
            ascent = f32::from(os2.s_typo_ascender);
            descent = f32::from(os2.s_typo_descender);
        } else {
            ascent = f32::from(os2.us_win_ascent);
            descent = -f32::from(os2.us_win_descent);
        }
    }
    (ascent, descent)
}

/// Normalizes CSS `font-weight` against `font`'s `fvar`/`avar` `wght` axis without allocating for
/// fonts with up to 8 axes. Returns an empty slice for static fonts or default coordinates.
fn normalized_weight_coords<'a>(
    font: &FontRef<'_>,
    font_weight: u16,
    inline: &'a mut [F2Dot14; 8],
    heap: &'a mut Vec<F2Dot14>,
) -> &'a [F2Dot14] {
    let Ok(Some(fvar)) = font.fvar() else {
        return &[];
    };
    let axis_count = fvar.axis_count() as usize;
    let settings = [(tags::WGHT, f32::from(font_weight))];
    let coords: &'a [F2Dot14] = if axis_count <= inline.len() {
        match font.normalize_coords_into_slice(&settings, &mut inline[..axis_count]) {
            Ok(written) if written == axis_count => &inline[..written],
            _ => return &[],
        }
    } else if font.normalize_coords(&settings, heap).is_ok() {
        heap.as_slice()
    } else {
        return &[];
    };
    if coords.iter().any(|c| *c != F2Dot14::ZERO) {
        coords
    } else {
        &[]
    }
}

/// Shapes `text` and extracts glyph outlines via `rune-font`, reusing `scratch` across runs and
/// returning `(outline_path, total_advance_x, ascent, descent)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shape_run_to_path(
    face: &LoadedFace,
    text: &str,
    font_size: f32,
    font_weight: u16,
    letter_spacing: f32,
    origin_x: f32,
    baseline_y: f32,
    scratch: &mut TextCompileScratch,
) -> Option<(Option<PathBuf>, f32, f32, f32)> {
    let mut pb = PathBuilder::new();
    let (adv, ascent, descent, _) = shape_run_into(
        face, text, font_size, font_weight, letter_spacing, origin_x, baseline_y, &mut pb, scratch,
    )?;
    Some((pb.finish(), adv, ascent, descent))
}

/// Shapes `text` and appends glyph outlines into `pb`, returning
/// `(total_advance_x, ascent, descent, had_glyphs)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn shape_run_into(
    face: &LoadedFace,
    text: &str,
    font_size: f32,
    font_weight: u16,
    letter_spacing: f32,
    origin_x: f32,
    baseline_y: f32,
    pb: &mut PathBuilder,
    scratch: &mut TextCompileScratch,
) -> Option<(f32, f32, f32, bool)> {
    let metrics = face.metrics?;
    let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
    let upem = f32::from(metrics.units_per_em).max(1.0);
    let scale = font_size / upem;
    let ascent = metrics.ascender * scale;
    let descent = metrics.descender * scale;
    if text.is_empty() {
        return Some((0.0, ascent, descent, false));
    }

    let mut inline_coords = [F2Dot14::ZERO; 8];
    let coords = if metrics.has_fvar {
        normalized_weight_coords(&font, font_weight, &mut inline_coords, &mut scratch.coords_heap)
    } else {
        &[]
    };

    let (script, direction) = guess_script_direction(text);
    let key = ShapePlanKeyRef {
        blob_id: face.blob_id,
        face_index: face.index,
        script,
        language: None,
        direction,
        features: &[],
        coords,
    };
    let plan = scratch.plans.get_or_insert(&font, key).ok()?;
    plan.shape_scaled(&font, text, coords, scale, &mut scratch.shape)
        .ok()?;

    let mut pen_x = origin_x;
    let glyphs = scratch.shape.glyphs();
    let had_glyphs = !glyphs.is_empty();

    scratch
        .glyph
        .with_font_id(face.blob_id, face.index, |glyph_scratch| {
            for (idx, glyph) in glyphs.iter().enumerate() {
                if glyph.x_advance == 0.0
                    && glyph.y_advance == 0.0
                    && text
                        .get(glyph.cluster as usize..)
                        .and_then(|s| s.chars().next())
                        .is_some_and(is_default_ignorable)
                {
                    continue;
                }
                let gx = pen_x + glyph.x_offset;
                let gy = baseline_y - glyph.y_offset;
                outline_glyph_into(pb, gx, gy, |sink| {
                    font.outline_glyph_scaled(glyph.gid, coords, scale, glyph_scratch, sink)
                });
                pen_x += glyph.x_advance;
                if idx + 1 < glyphs.len() {
                    pen_x += letter_spacing;
                }
            }
        });

    Some((pen_x - origin_x, ascent, descent, had_glyphs))
}

// --- Strict SFNT / TTC pre-validator (matches rune-image's security contract) ---

fn read_be_u16(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes: [u8; 2] = data.get(offset..end)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

pub(super) fn read_be_u32(data: &[u8], offset: usize) -> Option<u32> {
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

pub(super) fn validate_sfnt_face_at(data: &[u8], sfnt_offset: usize) -> bool {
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

#[cfg(test)]
mod fallback_tests;
#[cfg(test)]
mod scratch_tests;
#[cfg(test)]
mod tests;
