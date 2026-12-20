//! Direct sweep-line span flattener into sorted [`StyleRun`]s and 28-byte [`SpanStyleMetrics`]
//! with zero `RangedBuilder` allocations.

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_font::{FontRef, Tag};

use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{Attributes, FontStyle, FontWeight, FontWidth, Language};

use super::shaped::ShapedParagraphBuilder;
use super::shaper::FirstFaceCache;
use super::{
    AlignmentBaseline, BaselineShift, FamilyStack, Feature, FontMetrics, LineHeight, Variation,
    VerticalAlign,
};

/// Borrowed input describing one styled span (default or range override).
#[derive(Clone, Debug)]
pub struct SpanInput<'a> {
    pub range: Range<usize>,
    pub span_id: u32,
    pub families: FamilyStack,
    pub font_size: f32,
    pub weight: FontWeight,
    pub width: FontWidth,
    pub font_style: FontStyle,
    pub line_height: LineHeight,
    pub vertical_align: VerticalAlign,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub mono_shift_px: f32,
    pub synth_bold: bool,
    pub locale: Option<Language>,
    pub features: &'a [Feature],
    pub variations: &'a [Variation],
    pub text_wrap: bool,
    pub overflow_wrap: bool,
    pub preserve_whitespace: bool,
}

impl<'a> SpanInput<'a> {
    pub fn plain(families: FamilyStack, font_size: f32) -> Self {
        Self {
            range: 0..usize::MAX,
            span_id: 0,
            families,
            font_size,
            weight: FontWeight::NORMAL,
            width: FontWidth::NORMAL,
            font_style: FontStyle::Normal,
            line_height: LineHeight::default(),
            vertical_align: VerticalAlign::default(),
            letter_spacing: 0.0,
            word_spacing: 0.0,
            mono_shift_px: 0.0,
            synth_bold: false,
            locale: None,
            features: &[],
            variations: &[],
            text_wrap: true,
            overflow_wrap: false,
            preserve_whitespace: true,
        }
    }

    #[inline]
    pub fn attributes(&self) -> Attributes {
        Attributes::new(self.width, self.font_style, self.weight)
    }

    #[inline]
    pub fn same_shaping_as(&self, other: &Self) -> bool {
        self.font_size.to_bits() == other.font_size.to_bits()
            && self.locale == other.locale
            && self.letter_spacing.to_bits() == other.letter_spacing.to_bits()
            && self.word_spacing.to_bits() == other.word_spacing.to_bits()
            && self.mono_shift_px.to_bits() == other.mono_shift_px.to_bits()
            && self.synth_bold == other.synth_bold
            && self.features == other.features
            && self.variations == other.variations
    }

    #[inline]
    pub fn same_font_query_as(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
            || (self.attributes() == other.attributes() && self.families == other.families)
    }
}

/// Resolved non-overlapping styled byte/char range produced by [`flatten_spans`].
#[derive(Clone, Debug)]
pub struct StyleRun {
    pub byte_range: Range<usize>,
    pub char_range: Range<usize>,
    /// Index into [`FlattenedSpans::styles`] (also serves as dense `span_id` table index).
    pub style_index: u32,
    /// Caller-supplied logical `span_id`.
    pub span_id: u32,
}

/// Compact 28-byte per-span vertical & spacing metrics stored on `ShapedParagraph`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpanStyleMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub over: f32,
    pub under: f32,
    pub baseline_offset: f32,
    pub letter_spacing: f32,
    pub word_spacing: f32,
}

const _: () = assert!(std::mem::size_of::<SpanStyleMetrics>() == 28);

/// Per-span layout flags bitmask stored alongside [`SpanStyleMetrics`].
pub const SPAN_FLAG_TEXT_WRAP: u8 = 1 << 0;
pub const SPAN_FLAG_OVERFLOW_WRAP: u8 = 1 << 1;
pub const SPAN_FLAG_PRESERVE_WS: u8 = 1 << 2;
pub const SPAN_FLAG_VA_TOP: u8 = 1 << 3;
pub const SPAN_FLAG_VA_BOTTOM: u8 = 1 << 4;

/// Reusable scratch buffers for [`flatten_spans`].
#[derive(Default)]
pub struct SpanScratch {
    boundaries: Vec<usize>,
    events: Vec<(usize, usize, u32)>,
    active: Vec<(u32, usize)>,
    char_style_indices: Vec<u32>,
    style_runs: Vec<StyleRun>,
}

impl SpanScratch {
    /// Clears all scratch buffers and releases their heap capacity back to `0`.
    pub fn clear_and_shrink(&mut self) {
        self.boundaries.clear();
        self.boundaries.shrink_to(0);
        self.events.clear();
        self.events.shrink_to(0);
        self.active.clear();
        self.active.shrink_to(0);
        self.char_style_indices.clear();
        self.char_style_indices.shrink_to(0);
        self.style_runs.clear();
        self.style_runs.shrink_to(0);
    }

    #[cfg(test)]
    pub(super) fn total_capacity(&self) -> usize {
        self.boundaries.capacity()
            + self.events.capacity()
            + self.active.capacity()
            + self.char_style_indices.capacity()
            + self.style_runs.capacity()
    }
}

/// Inline single-style or heap multi-style storage for [`FlattenedSpans`], avoiding a `Vec`
/// allocation on plain (single-style) paragraphs.
pub enum FlattenedStyles<'a> {
    Single([SpanInput<'a>; 1]),
    Many(Vec<SpanInput<'a>>),
}

impl<'a> std::ops::Deref for FlattenedStyles<'a> {
    type Target = [SpanInput<'a>];

    #[inline]
    fn deref(&self) -> &[SpanInput<'a>] {
        match self {
            Self::Single(one) => one,
            Self::Many(many) => many,
        }
    }
}

/// Flattened, sorted non-overlapping span table and per-char style map borrowed from
/// [`SpanScratch`]. When `char_style_indices` is empty, every character belongs to style `0`.
pub struct FlattenedSpans<'a, 's> {
    pub styles: FlattenedStyles<'a>,
    pub runs: &'s [StyleRun],
    pub char_style_indices: &'s [u32],
    pub has_multiple_styles: bool,
}

impl FlattenedSpans<'_, '_> {
    /// Style index for character `char_idx` (`0` when `char_style_indices` uses the empty
    /// single-style sentinel).
    #[inline]
    pub fn char_style_index(&self, char_idx: usize) -> u32 {
        if self.char_style_indices.is_empty() {
            0
        } else {
            self.char_style_indices[char_idx]
        }
    }
}

/// Flattens `default_span` and `override_spans` (last-writer-wins on overlaps) in one sweep line,
/// borrowing reusable output slices from `scratch` (zero allocations when `override_spans` is
/// empty once `scratch` is warm).
pub fn flatten_spans<'a, 's>(
    text: &str,
    default_span: &SpanInput<'a>,
    override_spans: &[SpanInput<'a>],
    scratch: &'s mut SpanScratch,
) -> FlattenedSpans<'a, 's> {
    let text_len = text.len();
    scratch.style_runs.clear();
    scratch.char_style_indices.clear();

    if override_spans.is_empty() || text_len == 0 {
        return single_style_spans(text, default_span, scratch);
    }

    scratch.boundaries.clear();
    scratch.events.clear();
    for (idx, ov) in override_spans.iter().enumerate() {
        let s = snap_char_boundary(text, ov.range.start.min(text_len));
        let e = snap_char_boundary(text, ov.range.end.min(text_len));
        if s < e {
            if scratch.events.is_empty() {
                scratch.boundaries.reserve(2 + 2 * (override_spans.len() - idx));
                scratch.boundaries.push(0);
                scratch.boundaries.push(text_len);
                scratch.events.reserve(override_spans.len() - idx);
            }
            scratch.boundaries.push(s);
            scratch.boundaries.push(e);
            scratch.events.push((s, e, (idx + 1) as u32));
        }
    }
    if scratch.events.is_empty() {
        return single_style_spans(text, default_span, scratch);
    }

    let char_count = text.chars().count();
    let mut styles = Vec::with_capacity(1 + override_spans.len());
    styles.push(default_span.clone());
    styles.extend(override_spans.iter().cloned());
    rune_core::sort::sort_usize(&mut scratch.boundaries);
    scratch.boundaries.dedup();
    rune_core::sort::small_sort_unstable_by(&mut scratch.events, |&(sa, _, ia), &(sb, _, ib)| (sa, ia) < (sb, ib));

    scratch.char_style_indices.reserve(char_count);
    scratch.active.clear();
    let mut ev_cursor = 0_usize;
    let mut char_cursor = 0_usize;
    for win in scratch.boundaries.windows(2) {
        let (seg_s, seg_e) = (win[0], win[1]);
        if seg_s >= seg_e {
            continue;
        }
        scratch.active.retain(|&(_, e)| e > seg_s);
        while ev_cursor < scratch.events.len() && scratch.events[ev_cursor].0 <= seg_s {
            let (_, e, id) = scratch.events[ev_cursor];
            ev_cursor += 1;
            if e > seg_s {
                scratch.active.push((id, e));
            }
        }
        let chosen = scratch.active.iter().map(|&(id, _)| id).max().unwrap_or(0);
        let seg_chars = text[seg_s..seg_e].chars().count();
        let next_char = char_cursor + seg_chars;
        scratch.char_style_indices.resize(next_char, chosen);
        let span_id = styles[chosen as usize].span_id;
        match scratch.style_runs.last_mut() {
            Some(prev) if prev.style_index == chosen => {
                prev.byte_range.end = seg_e;
                prev.char_range.end = next_char;
            }
            _ => scratch.style_runs.push(StyleRun {
                byte_range: seg_s..seg_e,
                char_range: char_cursor..next_char,
                style_index: chosen,
                span_id,
            }),
        }
        char_cursor = next_char;
    }

    let has_multiple = scratch.style_runs.len() > 1;
    FlattenedSpans {
        styles: FlattenedStyles::Many(styles),
        runs: &scratch.style_runs,
        char_style_indices: &scratch.char_style_indices,
        has_multiple_styles: has_multiple,
    }
}

fn single_style_spans<'a, 's>(
    text: &str,
    default_span: &SpanInput<'a>,
    scratch: &'s mut SpanScratch,
) -> FlattenedSpans<'a, 's> {
    if !text.is_empty() {
        scratch.style_runs.push(StyleRun {
            byte_range: 0..text.len(),
            char_range: 0..text.chars().count(),
            style_index: 0,
            span_id: default_span.span_id,
        });
    }
    FlattenedSpans {
        styles: FlattenedStyles::Single([default_span.clone()]),
        runs: &scratch.style_runs,
        char_style_indices: &[],
        has_multiple_styles: false,
    }
}

#[inline]
fn snap_char_boundary(text: &str, mut byte_idx: usize) -> usize {
    while byte_idx > 0 && !text.is_char_boundary(byte_idx) {
        byte_idx -= 1;
    }
    byte_idx
}

/// Resolves [`SpanStyleMetrics`] and per-span flags for every style in `flattened.styles`.
pub fn finalize_span_metrics(
    flattened: &FlattenedSpans<'_, '_>,
    collection: &FontCollection,
    builder: &mut ShapedParagraphBuilder,
    quantize: bool,
) {
    finalize_span_metrics_cached(flattened, collection, builder, quantize, None);
}

/// Like [`finalize_span_metrics`], reusing `first_face` across styles when provided and using
/// `reserve_exact` when the builder's output buffers start empty.
pub(super) fn finalize_span_metrics_cached(
    flattened: &FlattenedSpans<'_, '_>,
    collection: &FontCollection,
    builder: &mut ShapedParagraphBuilder,
    quantize: bool,
    mut first_face: Option<&mut FirstFaceCache>,
) {
    let mut out_metrics = std::mem::take(&mut builder.span_metrics);
    let mut out_flags = std::mem::take(&mut builder.span_flags);
    let mut out_span_ids = std::mem::take(&mut builder.style_span_ids);
    out_metrics.clear();
    out_flags.clear();
    out_span_ids.clear();
    let style_count = flattened.styles.len();
    if out_metrics.capacity() == 0 {
        out_metrics.reserve_exact(style_count);
    } else {
        out_metrics.reserve(style_count);
    }
    if out_flags.capacity() == 0 {
        out_flags.reserve_exact(style_count);
    } else {
        out_flags.reserve(style_count);
    }
    if out_span_ids.capacity() == 0 {
        out_span_ids.reserve_exact(style_count);
    } else {
        out_span_ids.reserve(style_count);
    }

    let mut root_x_height = 0.0_f32;
    let mut root_ascent = 0.0_f32;
    let mut root_descent = 0.0_f32;
    let mut root_font_size = 0.0_f32;

    for (idx, style) in flattened.styles.iter().enumerate() {
        let font_metrics = first_available_font_metrics(
            idx as u32,
            style,
            flattened,
            collection,
            builder,
            first_face.as_deref_mut(),
        )
        .unwrap_or_else(|| FontMetrics::fallback(style.font_size));
        let line_height = style.line_height.resolve(style.font_size, &font_metrics, quantize);
        let (ascent, descent) = if quantize {
            (font_metrics.ascent.round(), font_metrics.descent.round())
        } else {
            (font_metrics.ascent, font_metrics.descent)
        };
        let half_leading = (line_height - (ascent + descent)) / 2.0;
        let over = if quantize { ascent + half_leading.floor() } else { ascent + half_leading };
        let under = line_height - over;
        let x_height = font_metrics.x_height.unwrap_or(ascent * 0.56);
        let x_height = if quantize { x_height.round() } else { x_height };

        let baseline_offset = if idx == 0 {
            root_x_height = x_height;
            root_ascent = ascent;
            root_descent = descent;
            root_font_size = style.font_size;
            0.0
        } else if style.vertical_align.is_line_relative() {
            0.0
        } else {
            let align_shift = match style.vertical_align.alignment {
                AlignmentBaseline::Baseline => 0.0,
                AlignmentBaseline::TextTop => root_ascent - over,
                AlignmentBaseline::TextBottom => under - root_descent,
                AlignmentBaseline::Middle => root_x_height / 2.0 - (over - under) / 2.0,
            };
            let base_shift = match style.vertical_align.shift {
                BaselineShift::Zero | BaselineShift::Top | BaselineShift::Bottom => 0.0,
                BaselineShift::Length(len) => len,
                BaselineShift::Sub => -(root_font_size / 5.0),
                BaselineShift::Super => root_font_size / 3.0,
            };
            let raw = align_shift + base_shift;
            if quantize { raw.round() } else { raw }
        };

        out_metrics.push(SpanStyleMetrics {
            ascent,
            descent,
            over,
            under,
            baseline_offset,
            letter_spacing: style.letter_spacing,
            word_spacing: style.word_spacing,
        });

        let mut flags = 0_u8;
        if style.text_wrap {
            flags |= SPAN_FLAG_TEXT_WRAP;
        }
        if style.overflow_wrap {
            flags |= SPAN_FLAG_OVERFLOW_WRAP;
        }
        if style.preserve_whitespace {
            flags |= SPAN_FLAG_PRESERVE_WS;
        }
        match style.vertical_align.shift {
            BaselineShift::Top => flags |= SPAN_FLAG_VA_TOP,
            BaselineShift::Bottom => flags |= SPAN_FLAG_VA_BOTTOM,
            _ => {}
        }
        out_flags.push(flags);
        out_span_ids.push(style.span_id);
    }
    builder.span_metrics = out_metrics;
    builder.span_flags = out_flags;
    builder.style_span_ids = out_span_ids;
}

fn first_available_font_metrics(
    style_idx: u32,
    style: &SpanInput<'_>,
    flattened: &FlattenedSpans<'_, '_>,
    collection: &FontCollection,
    builder: &ShapedParagraphBuilder,
    first_face: Option<&mut FirstFaceCache>,
) -> Option<FontMetrics> {
    let matched = match first_face {
        Some(cache) => cache.get_or_insert(collection, &style.families, style.attributes()),
        None => collection.first_matching_face(&style.families, style.attributes()),
    }?;
    let matched_blob_id = matched.face.blob().id();
    let matched_index = matched.face.index();
    let target_size_bits = style.font_size.to_bits();
    for (run_idx, run) in builder.runs.iter().enumerate() {
        let face = &builder.faces[run.face_id as usize];
        let run_si = builder.run_style_indices.get(run_idx).copied().unwrap_or(0);
        if face.blob.id() == matched_blob_id
            && face.index == matched_index
            && face.synthesis == matched.synthesis
            && run.font_size.to_bits() == target_size_bits
            && (run_si == style_idx
                || flattened
                    .styles
                    .get(run_si as usize)
                    .is_some_and(|rs| rs.variations == style.variations))
        {
            return Some(builder.font_metrics[run.metrics_index as usize]);
        }
    }
    let font_ref = FontRef::from_index(matched.face.blob().data(), matched.face.index()).ok()?;
    let synth_vars = matched.synthesis.variation_settings();
    let mut coords = Vec::new();
    if !synth_vars.is_empty() || !style.variations.is_empty() {
        let mut settings = Vec::with_capacity(synth_vars.len() + style.variations.len());
        settings.extend(synth_vars.iter().map(|&(tag, val)| (Tag::new(tag), val)));
        settings.extend(style.variations.iter().map(|v| (Tag::new(v.tag), v.value)));
        if font_ref.normalize_coords(&settings, &mut coords).is_err() {
            coords.clear();
        }
    }
    let m = font_ref.scaled_metrics(Some(style.font_size), &coords);
    Some(crate::engine::font_metrics_from_scaled(&m, style.font_size))
}
