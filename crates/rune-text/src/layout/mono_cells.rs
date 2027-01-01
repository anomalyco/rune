//! Monospace cell quantization: aligns East Asian Wide / Fullwidth clusters to exact
//! `2 × cell_advance` and halfwidth / narrow clusters to exact `1 × cell_advance` in monospace
//! styles and inline monospace spans, centering each glyph cleanly inside its quantized cell.

use std::ops::Range;

use rune_unicode::{EastAsianWidth, GeneralCategory, Script, lookup};
use rune_core::tok::{Family, TextStyle};
use rune_font::{F2Dot14, FontRef, GlyphId, Tag};

use crate::raster::synthetic_bold;
use crate::{BrokenParagraph, Span, SpanFamily, SpanStyle, TextSystem};

use super::shape::is_zero_width_format_control;
use super::shape_styles::SpanLetterSpacings;
use super::span_map::SpanMap;

/// Maximum 1-based layout-affecting span ordinal (up to 2,097,151).
pub(crate) const INK_SPAN_MASK: u32 = 0x001F_FFFF;

/// Legacy sign-magnitude 1/512 em centering-shift bit-field layout kept for `center_shift_px`.
const SHIFT_BIT_POS: u32 = 21;
const SHIFT_MAG_MASK: u32 = 0x01FF;
const SHIFT_NEG_BIT: u32 = 0x0200;
const MONO_SHIFT_MASK: u32 = 0x7FE0_0000;
const SHIFT_SCALE: f32 = 512.0;

/// Per-range letter-spacing and centering overrides produced by monospace cell quantization.
#[derive(Default)]
pub(crate) struct MonoQuant {
    pub(crate) spacings: Vec<(Range<usize>, f32)>,
    pub(crate) shifts: Vec<(Range<usize>, f32)>,
}

impl MonoQuant {
    pub(crate) const EMPTY: Self = Self { spacings: Vec::new(), shifts: Vec::new() };

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.spacings.is_empty() && self.shifts.is_empty()
    }
}

/// Whether `mono_cell_quantization` can possibly emit an override for `text`.
///
/// `ext_zw_fmt_mask` must cover only the standalone zero-width format-control bits of
/// `PUNCT_CHARS` (`U+200B`, `U+2066`, `U+2069`). Non-char-boundary mono span endpoints fail closed
/// to `true`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn needs_quantization(
    text: &str,
    spans: &[Span],
    flat_styles: &[SpanStyle],
    mono_style: bool,
    has_mono_span: bool,
    is_ascii: bool,
    is_ascii_or_ext_punct: bool,
    ext_punct_mask: u16,
    ext_zw_fmt_mask: u16,
) -> bool {
    if is_ascii {
        return false;
    }
    let has_mono_family_style =
        flat_styles.iter().any(|s| s.span_family().is_some_and(SpanFamily::is_mono));
    if !(mono_style || has_mono_span || has_mono_family_style) {
        return false;
    }
    if is_ascii_or_ext_punct && (ext_punct_mask & !ext_zw_fmt_mask) == 0 {
        return false;
    }
    if mono_style || has_mono_family_style || !is_ascii_or_ext_punct {
        return true;
    }
    let len = text.len();
    spans.iter().any(|s| {
        s.mono
            && s.start < s.end
            && !text
                .get((s.start as usize).min(len)..(s.end as usize).min(len))
                .is_some_and(str::is_ascii)
    })
}

/// Decodes the horizontal centering shift in device pixels for a glyph run with `brush` and
/// `font_size_px`. Non-quantized runs fast-path to `0.0` in a single mask test.
#[doc(hidden)]
#[inline]
pub fn center_shift_px(brush: u32, font_size_px: f32) -> f32 {
    let field = (brush & MONO_SHIFT_MASK) >> SHIFT_BIT_POS;
    if field == 0 {
        return 0.0;
    }
    let mag = (field & SHIFT_MAG_MASK) as f32;
    let signed = if field & SHIFT_NEG_BIT != 0 { -mag } else { mag };
    (signed / SHIFT_SCALE) * font_size_px
}

#[inline]
fn is_pua(c: char) -> bool {
    matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

#[inline]
fn is_regional_indicator(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

#[inline]
fn is_cjk_or_hangul_script(script: Script) -> bool {
    matches!(
        script,
        Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul | Script::Bopomofo
    )
}

#[inline]
fn is_cell_quantizable_script(script: Script) -> bool {
    matches!(
        script,
        Script::Common | Script::Inherited | Script::Latin | Script::Greek | Script::Cyrillic | Script::Braille
    )
}

/// Target monospace cell count (`1` or `2`) for a non-ASCII cluster, or `None` when the cluster
/// should keep its natural shaped advance (ASCII, zero-width controls, combining-only clusters,
/// PUA icons, or cursive/complex non-East-Asian scripts).
pub(crate) fn cluster_cell_count(cluster: &str) -> Option<u8> {
    if cluster.is_ascii() {
        return None;
    }
    let first = cluster.chars().find(|&c| {
        !c.is_control()
            && !is_zero_width_format_control(c)
            && !matches!(c, '\u{200C}' | '\u{200D}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
    })?;
    let props = lookup(first);
    let gc = props.general_category();
    if matches!(
        gc,
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::NonspacingMark
            | GeneralCategory::EnclosingMark
    ) {
        return None;
    }
    // Skip PUA icons and Arabic Tatweel (U+0640, Script::Common, Joining_Type=C) so cursive
    // shaping runs stay unbroken.
    if is_pua(first) || first == '\u{0640}' {
        return None;
    }
    if is_regional_indicator(first) {
        let count = cluster.chars().filter(|&c| is_regional_indicator(c)).count();
        return Some(if count >= 2 { 2 } else { 1 });
    }
    let has_vs16 = cluster.contains('\u{FE0F}');
    let has_vs15 = cluster.contains('\u{FE0E}');
    match props.east_asian_width() {
        EastAsianWidth::Wide | EastAsianWidth::Fullwidth => {
            if has_vs15 && !is_cjk_or_hangul_script(props.script()) {
                return Some(1);
            }
            Some(2)
        }
        EastAsianWidth::Halfwidth => Some(1),
        EastAsianWidth::Narrow => Some(if has_vs16 { 2 } else { 1 }),
        EastAsianWidth::Ambiguous | EastAsianWidth::Neutral => {
            if has_vs16 {
                return Some(2);
            }
            if matches!(first, '\u{2500}'..='\u{259F}' | '\u{2800}'..='\u{28FF}') {
                return Some(1);
            }
            if is_cell_quantizable_script(props.script()) {
                Some(1)
            } else {
                None
            }
        }
    }
}

/// Monospace column count (`0`, `1`, or `2`) contributed by one grapheme before a tab stop.
pub(crate) fn tab_grapheme_columns(grapheme: &str) -> u32 {
    if grapheme.is_ascii() {
        return 1;
    }
    match cluster_cell_count(grapheme) {
        Some(n) => u32::from(n),
        None => {
            if grapheme.chars().all(|c| c.is_control() || is_zero_width_format_control(c)) {
                0
            } else {
                1
            }
        }
    }
}

fn mono_of_span_family(fam: &SpanFamily) -> Option<Family> {
    match fam {
        SpanFamily::Mono => Some(Family::Mono),
        SpanFamily::SystemMono => Some(Family::SystemMono),
        SpanFamily::Sans | SpanFamily::Named(_) => None,
    }
}

fn push_spacing(out: &mut Vec<(Range<usize>, f32)>, range: Range<usize>, ls: f32) {
    match out.last_mut() {
        Some((last, v)) if last.end == range.start && (*v - ls).abs() <= 1e-5 => last.end = range.end,
        _ => out.push((range, ls)),
    }
}

fn push_shift(out: &mut Vec<(Range<usize>, f32)>, range: Range<usize>, shift_px: f32) {
    match out.last_mut() {
        Some((last, v)) if last.end == range.start && (*v - shift_px).abs() <= 1e-4 => last.end = range.end,
        _ => out.push((range, shift_px)),
    }
}

const INLINE_VAR_SETTINGS: usize = 4;
const INLINE_VAR_COORDS: usize = 8;
const INLINE_MONO_CELLS: usize = 4;

type MonoCellKey = (Family, u32, u32, bool);
type MonoCellEntry = (MonoCellKey, Option<f32>);

enum MonoCellCache {
    Inline {
        entries: [MonoCellEntry; INLINE_MONO_CELLS],
        len: usize,
    },
    Heap(Vec<MonoCellEntry>),
}

impl MonoCellCache {
    #[inline]
    const fn new() -> Self {
        Self::Inline {
            entries: [((Family::Sans, 0, 0, false), None); INLINE_MONO_CELLS],
            len: 0,
        }
    }

    #[inline]
    fn as_slice(&self) -> &[MonoCellEntry] {
        match self {
            Self::Inline { entries, len } => &entries[..*len],
            Self::Heap(entries) => entries.as_slice(),
        }
    }

    #[inline]
    fn get(&self, key: MonoCellKey) -> Option<Option<f32>> {
        self.as_slice()
            .iter()
            .find(|&&(k, _)| k == key)
            .map(|&(_, v)| v)
    }

    #[inline]
    fn insert(&mut self, key: MonoCellKey, value: Option<f32>) {
        match self {
            Self::Inline { entries, len } if *len < INLINE_MONO_CELLS => {
                entries[*len] = (key, value);
                *len += 1;
            }
            Self::Inline { entries, len } => {
                let mut heap = Vec::with_capacity(INLINE_MONO_CELLS * 2);
                heap.extend_from_slice(&entries[..*len]);
                heap.push((key, value));
                *self = Self::Heap(heap);
            }
            Self::Heap(entries) => entries.push((key, value)),
        }
    }
}

fn advance_width_with_vars(
    face: &FontRef<'_>,
    gid: GlyphId,
    font_px: f32,
    vars: &[([u8; 4], f32)],
) -> Option<f32> {
    if vars.is_empty() {
        return face.advance_width(gid, Some(font_px), &[]);
    }
    let mut inline_settings = [(Tag::new([0; 4]), 0.0f32); INLINE_VAR_SETTINGS];
    let mut heap_settings = Vec::new();
    let settings: &[(Tag, f32)] = if vars.len() <= INLINE_VAR_SETTINGS {
        for (dst, &(tag, val)) in inline_settings.iter_mut().zip(vars) {
            *dst = (Tag::new(tag), val);
        }
        &inline_settings[..vars.len()]
    } else {
        heap_settings.extend(vars.iter().map(|&(tag, val)| (Tag::new(tag), val)));
        &heap_settings
    };

    let mut inline_coords = [F2Dot14::ZERO; INLINE_VAR_COORDS];
    let mut heap_coords = Vec::new();
    let coords: &[F2Dot14] = if let Some(fvar) = face.fvar().ok()? {
        let axis_count = fvar.axis_count() as usize;
        if axis_count <= INLINE_VAR_COORDS {
            let written = face
                .normalize_coords_into_slice(settings, &mut inline_coords[..axis_count])
                .ok()?;
            if written != axis_count {
                return None;
            }
            &inline_coords[..written]
        } else {
            face.normalize_coords(settings, &mut heap_coords).ok()?;
            &heap_coords
        }
    } else {
        &[]
    };
    face.advance_width(gid, Some(font_px), coords)
}

impl TextSystem {
    /// Device-pixel advance of one ASCII cell in `family` (`Family::Mono` or `Family::SystemMono`)
    /// at `font_px = size_pt * scale`, `weight`, and `italic`, measured directly from the primary
    /// monospace face without touching layout caches or shaping scratch buffers.
    fn primary_mono_cell_px(
        &mut self,
        family: Family,
        font_px: f32,
        scale: f32,
        weight: f32,
        italic: bool,
    ) -> Option<f32> {
        let font = self.primary_font(family, weight, italic)?;
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        if crate::fonts::WEB_PLATFORM_TEXT || crate::fonts::platform_face::is_blob(font.face.blob().id()) {
            return self.platform_mono_cell_px(family, font_px, scale, weight, italic);
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
        let _ = scale;
        let face = FontRef::from_index(font.face.blob().as_ref(), font.face.index()).ok()?;
        let cmap = face.cmap().ok()?;
        let gid = ['0', ' ', 'M', 'A'].into_iter().find_map(|c| cmap.map(c).filter(|&g| g != GlyphId::NOTDEF))?;
        let adv =
            advance_width_with_vars(&face, gid, font_px, font.synthesis.variation_settings())?;
        (adv.is_finite() && adv > 0.0).then_some(adv)
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
    fn platform_mono_cell_px(
        &mut self,
        family: Family,
        font_px: f32,
        scale: f32,
        weight: f32,
        italic: bool,
    ) -> Option<f32> {
        let _ = self.system_mono();
        let system = self.font_state.system_mono.as_deref().unwrap_or(&[]);
        let mono_list = crate::family_list(&self.mono, system, &self.sans);
        let stack = match family {
            Family::SystemMono => system
                .iter()
                .map(|n| crate::fonts::css::FontFamilyName::named(n.as_str()))
                .chain(mono_list)
                .collect(),
            _ => mono_list,
        };
        let css = crate::fonts::web_fallback::format_css_family_stack(&stack, true);
        crate::fonts::platform_face::advance("0", font_px, scale, weight, italic, &css)
    }

    /// Computes per-range `LetterSpacing` and centering-brush overrides so non-ASCII monospace
    /// clusters advance by exact `2 × cell_advance` (East Asian Wide / Fullwidth) or
    /// `1 × cell_advance` (halfwidth / narrow) with each glyph centered inside its quantized cell.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn mono_cell_quantization(
        &mut self,
        layout: &BrokenParagraph,
        text: &str,
        spans: &[Span],
        flat_styles: &[SpanStyle],
        style: TextStyle,
        scale: f32,
        mono_style: bool,
        mono_spans: &SpanMap<()>,
        base_spacing: f32,
        given_map: &SpanMap<(f32, f32)>,
        span_ls: &SpanLetterSpacings,
        exact: &[(Range<usize>, f32)],
        bold: &[Range<usize>],
    ) -> MonoQuant {
        if !(scale.is_finite() && scale > 0.0) {
            return MonoQuant::default();
        }
        let has_family_override = flat_styles.iter().any(|s| s.span_family().is_some());
        let family_map = if has_family_override {
            let len = text.len();
            let mut entries: Vec<(Range<usize>, Option<Family>)> = Vec::new();
            if mono_style {
                entries.push((0..len, Some(style.family)));
            }
            for s in spans {
                if s.mono && s.start < s.end {
                    let r = (s.start as usize).min(len)..(s.end as usize).min(len);
                    if !r.is_empty() {
                        entries.push((r, Some(Family::Mono)));
                    }
                }
            }
            for s in flat_styles {
                if let Some(fam) = s.span_family() {
                    let r = (s.start() as usize).min(len)..(s.end() as usize).min(len);
                    if !r.is_empty() {
                        entries.push((r, mono_of_span_family(fam)));
                    }
                }
            }
            Some(SpanMap::new(entries))
        } else {
            None
        };
        let mono_family_at = |at: usize| -> Option<Family> {
            if let Some(map) = &family_map {
                map.get(at).flatten()
            } else if mono_style {
                Some(style.family)
            } else {
                mono_spans.get(at).map(|()| Family::Mono)
            }
        };

        let exact_map = if exact.is_empty() {
            SpanMap::empty()
        } else {
            SpanMap::new(exact.iter().map(|(r, v)| (r.clone(), *v)))
        };
        let bold_map = if bold.is_empty() {
            SpanMap::empty()
        } else {
            SpanMap::new(bold.iter().map(|r| (r.clone(), ())))
        };
        let has_span_weight = spans.iter().any(|s| s.start < s.end && s.weight.is_some());
        let has_span_italic = !style.italic && spans.iter().any(|s| s.start < s.end && s.italic);
        let mut weight_map: Option<SpanMap<f32>> = None;
        let mut italic_map: Option<SpanMap<()>> = None;
        let mut cell_cache = MonoCellCache::new();
        let mut out = MonoQuant::default();

        for line in layout.lines() {
            for run in line.runs() {
                let font_px = run.font_size();
                if crate::is_hidden_size(font_px) || !(font_px.is_finite() && font_px > 0.0) {
                    continue;
                }
                let run_range = run.text_range();
                if !mono_style && family_map.is_none() && !mono_spans.overlaps(run_range.clone()) {
                    continue;
                }
                let Some(run_text) = text.get(run_range) else { continue };
                if run_text.is_ascii() {
                    continue;
                }
                for cl in run.clusters() {
                    if cl.is_hard_line_break()
                        || cl.is_space_or_nbsp()
                        || cl.is_ligature_start()
                        || cl.is_ligature_continuation()
                    {
                        continue;
                    }
                    let range = cl.text_range();
                    if range.is_empty() {
                        continue;
                    }
                    let at = range.start;
                    let Some(mono_family) = mono_family_at(at) else { continue };
                    let Some(cluster_str) = text.get(range.clone()) else { continue };
                    let Some(cells) = cluster_cell_count(cluster_str) else { continue };
                    let actual_px = cl.advance();
                    if !(actual_px.is_finite() && actual_px > 0.0) {
                        continue;
                    }
                    let weight = if has_span_weight {
                        let map = weight_map.get_or_insert_with(|| {
                            SpanMap::new(spans.iter().filter_map(|s| {
                                (s.start < s.end)
                                    .then(|| {
                                        s.weight.map(|w| {
                                            ((s.start as usize).min(text.len())..(s.end as usize).min(text.len()), w)
                                        })
                                    })
                                    .flatten()
                            }))
                        });
                        map.get(at).unwrap_or(style.weight)
                    } else {
                        style.weight
                    };
                    let italic = if has_span_italic {
                        let map = italic_map.get_or_insert_with(|| {
                            SpanMap::new(
                                spans
                                    .iter()
                                    .filter(|s| s.start < s.end && s.italic)
                                    .map(|s| ((s.start as usize).min(text.len())..(s.end as usize).min(text.len()), ())),
                            )
                        });
                        map.get(at).is_some()
                    } else {
                        style.italic
                    };

                    let cell_key = (mono_family, font_px.to_bits(), weight.to_bits(), italic);
                    let font_cell_px = match cell_cache.get(cell_key) {
                        Some(v) => v,
                        None => {
                            let v = self.primary_mono_cell_px(mono_family, font_px, scale, weight, italic);
                            cell_cache.insert(cell_key, v);
                            v
                        }
                    };
                    let Some(font_cell_px) = font_cell_px else { continue };

                    let user_tracking_pt = span_ls.override_at(at).unwrap_or(style.tracking);
                    let cell_px = font_cell_px + user_tracking_pt * scale;
                    if !(cell_px.is_finite() && cell_px > 0.0) {
                        continue;
                    }
                    let target_px = f32::from(cells) * cell_px;
                    let delta_px = target_px - actual_px;
                    if delta_px.abs() <= 1e-3 {
                        continue;
                    }

                    let base_ls = span_ls.given_at(at, given_map.get(at).map_or(base_spacing, |v| v.0));
                    let non_bold_ls = exact_map.get(at).unwrap_or(base_ls);
                    let is_bold = bold_map.get(at).is_some();
                    let cur_ls_pt = if is_bold { non_bold_ls + synthetic_bold::ADVANCE } else { non_bold_ls };
                    let new_ls_pt = cur_ls_pt + delta_px / scale;
                    push_spacing(&mut out.spacings, range.clone(), new_ls_pt);

                    // Visual glyph width excluding extra letter-spacing (preserving synthetic-bold
                    // widening when active) so the glyph centers cleanly inside `target_px`.
                    let visual_px = actual_px - non_bold_ls * scale;
                    let shift_px = (target_px - visual_px) * 0.5;
                    if shift_px.is_finite() && shift_px.abs() > 1e-4 {
                        push_shift(&mut out.shifts, range, shift_px);
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
#[path = "mono_cells_tests.rs"]
mod tests;
