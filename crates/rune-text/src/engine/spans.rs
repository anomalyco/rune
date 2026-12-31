//! Direct sweep-line span flattener into sorted [`StyleRun`]s and 28-byte [`SpanStyleMetrics`]
//! with zero `RangedBuilder` allocations.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::ops::{Index, Range};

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

/// Inline single-style or borrowed multi-style storage for [`FlattenedSpans`], avoiding a `Vec`
/// allocation and [`SpanInput`] / [`FamilyStack`] clones on every flattened paragraph.
pub enum FlattenedStyles<'a, 's> {
    Single([SpanInput<'a>; 1]),
    Borrowed {
        default: &'s SpanInput<'a>,
        overrides: &'s [SpanInput<'a>],
    },
}

impl<'a> FlattenedStyles<'a, '_> {
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Single(_) => 1,
            Self::Borrowed { overrides, .. } => 1 + overrides.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        false
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<&SpanInput<'a>> {
        match self {
            Self::Single(one) => one.get(idx),
            Self::Borrowed { default, overrides } => {
                if idx == 0 {
                    Some(*default)
                } else {
                    overrides.get(idx - 1)
                }
            }
        }
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = &SpanInput<'a>> {
        let (first, rest): (&SpanInput<'a>, &[SpanInput<'a>]) = match self {
            Self::Single(one) => (&one[0], &[]),
            Self::Borrowed { default, overrides } => (*default, *overrides),
        };
        std::iter::once(first).chain(rest.iter())
    }
}

impl<'a> Index<usize> for FlattenedStyles<'a, '_> {
    type Output = SpanInput<'a>;

    #[inline]
    fn index(&self, idx: usize) -> &Self::Output {
        self.get(idx).expect("FlattenedStyles index out of bounds")
    }
}

/// Flattened, sorted non-overlapping span table and per-char style map borrowed from
/// [`SpanScratch`]. When `char_style_indices` is empty, every character belongs to style `0`.
pub struct FlattenedSpans<'a, 's> {
    pub styles: FlattenedStyles<'a, 's>,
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

/// Counts UTF-8 scalars in a valid UTF-8 byte slice via 8-byte SWAR non-continuation counting.
#[inline]
fn count_utf8_chars(bytes: &[u8]) -> usize {
    const HI: u64 = 0x8080_8080_8080_8080;
    let (mut cont, mut chunks) = (0_usize, bytes.chunks_exact(8));
    for c in &mut chunks {
        let w = u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        cont += ((w & !(w << 1)) & HI).count_ones() as usize;
    }
    for &b in chunks.remainder() { cont += usize::from((b & 0xC0) == 0x80); }
    bytes.len() - cont
}

/// Flattens `default_span` and `override_spans` (last-writer-wins on overlaps) in one sweep line,
/// borrowing reusable output slices from `scratch` and caller-owned styles (zero allocations once
/// `scratch` is warm).
pub fn flatten_spans<'a, 's>(
    text: &str, default_span: &'s SpanInput<'a>, override_spans: &'s [SpanInput<'a>],
    scratch: &'s mut SpanScratch,
) -> FlattenedSpans<'a, 's> {
    let char_count = if text.is_ascii() { text.len() } else { count_utf8_chars(text.as_bytes()) };
    flatten_spans_analyzed(text, char_count, default_span, override_spans, scratch)
}

/// Like [`flatten_spans`], reusing the precomputed scalar count from paragraph analysis and taking
/// a single-pass fast path when `override_spans` are strictly sorted, disjoint, non-empty, and
/// char-boundary-aligned.
pub(super) fn flatten_spans_analyzed<'a, 's>(
    text: &str, char_count: usize, default_span: &'s SpanInput<'a>,
    override_spans: &'s [SpanInput<'a>], scratch: &'s mut SpanScratch,
) -> FlattenedSpans<'a, 's> {
    if !flatten_spans_into(text, char_count, default_span, override_spans, scratch, true) {
        return FlattenedSpans { styles: FlattenedStyles::Single([default_span.clone()]), runs: &scratch.style_runs, char_style_indices: &[], has_multiple_styles: false };
    }
    FlattenedSpans {
        styles: FlattenedStyles::Borrowed { default: default_span, overrides: override_spans },
        runs: &scratch.style_runs,
        char_style_indices: &scratch.char_style_indices,
        has_multiple_styles: scratch.style_runs.len() > 1,
    }
}

/// Like [`flatten_spans_analyzed`], skipping the per-char `char_style_indices` fill and returning
/// the backing scratch `Vec` when live overrides exist so callers materialize it only on fallback.
pub(super) fn flatten_spans_analyzed_lazy<'a, 's>(
    text: &str, char_count: usize, default_span: &'s SpanInput<'a>,
    override_spans: &'s [SpanInput<'a>], scratch: &'s mut SpanScratch,
) -> (FlattenedSpans<'a, 's>, Option<&'s mut Vec<u32>>) {
    if !flatten_spans_into(text, char_count, default_span, override_spans, scratch, false) {
        return (FlattenedSpans { styles: FlattenedStyles::Single([default_span.clone()]), runs: &scratch.style_runs, char_style_indices: &[], has_multiple_styles: false }, None);
    }
    (
        FlattenedSpans {
            styles: FlattenedStyles::Borrowed { default: default_span, overrides: override_spans },
            runs: &scratch.style_runs,
            char_style_indices: &[],
            has_multiple_styles: scratch.style_runs.len() > 1,
        },
        Some(&mut scratch.char_style_indices),
    )
}

fn push_single_run(text_len: usize, char_count: usize, span_id: u32, runs: &mut Vec<StyleRun>) -> bool {
    if text_len != 0 {
        runs.push(StyleRun { byte_range: 0..text_len, char_range: 0..char_count, style_index: 0, span_id });
    }
    false
}

fn flatten_spans_into(
    text: &str, char_count: usize, default_span: &SpanInput<'_>,
    override_spans: &[SpanInput<'_>], scratch: &mut SpanScratch, fill_csi: bool,
) -> bool {
    debug_assert_eq!(char_count, text.chars().count(), "char_count must match text scalar count");
    let text_len = text.len();
    scratch.style_runs.clear();
    scratch.char_style_indices.clear();
    if override_spans.is_empty() || text_len == 0 {
        return push_single_run(text_len, char_count, default_span.span_id, &mut scratch.style_runs);
    }
    let is_ascii = text_len == char_count;
    let (mut prev_end, mut sorted_disjoint) = (0_usize, true);
    for ov in override_spans {
        let (s, e) = (ov.range.start, ov.range.end);
        if prev_end > s || s >= e || e > text_len || (!is_ascii && (!text.is_char_boundary(s) || !text.is_char_boundary(e))) {
            sorted_disjoint = false;
            break;
        }
        prev_end = e;
    }
    if sorted_disjoint {
        if fill_csi { scratch.char_style_indices.reserve(char_count); }
        scratch.style_runs.reserve(1 + 2 * override_spans.len());
        let (mut byte_cursor, mut char_cursor, bytes) = (0_usize, 0_usize, text.as_bytes());
        for (idx, ov) in override_spans.iter().enumerate() {
            let (s, e) = (ov.range.start, ov.range.end);
            if byte_cursor < s {
                let next_char = char_cursor + if is_ascii { s - byte_cursor } else { count_utf8_chars(&bytes[byte_cursor..s]) };
                if fill_csi { scratch.char_style_indices.resize(next_char, 0); }
                scratch.style_runs.push(StyleRun { byte_range: byte_cursor..s, char_range: char_cursor..next_char, style_index: 0, span_id: default_span.span_id });
                char_cursor = next_char;
            }
            let next_char = char_cursor + if is_ascii { e - s } else { count_utf8_chars(&bytes[s..e]) };
            let style_index = (idx + 1) as u32;
            if fill_csi { scratch.char_style_indices.resize(next_char, style_index); }
            scratch.style_runs.push(StyleRun { byte_range: s..e, char_range: char_cursor..next_char, style_index, span_id: ov.span_id });
            (byte_cursor, char_cursor) = (e, next_char);
        }
        if byte_cursor < text_len {
            if fill_csi { scratch.char_style_indices.resize(char_count, 0); }
            scratch.style_runs.push(StyleRun { byte_range: byte_cursor..text_len, char_range: char_cursor..char_count, style_index: 0, span_id: default_span.span_id });
        }
        debug_assert!(!fill_csi || scratch.char_style_indices.len() == char_count);
        return true;
    }
    scratch.boundaries.clear();
    scratch.events.clear();
    for (idx, ov) in override_spans.iter().enumerate() {
        let s = snap_char_boundary(text, ov.range.start.min(text_len));
        let e = snap_char_boundary(text, ov.range.end.min(text_len));
        if s < e {
            if scratch.events.is_empty() {
                scratch.boundaries.reserve(2 + 2 * (override_spans.len() - idx));
                scratch.boundaries.extend_from_slice(&[0, text_len]);
                scratch.events.reserve(override_spans.len() - idx);
            }
            scratch.boundaries.extend_from_slice(&[s, e]);
            scratch.events.push((s, e, (idx + 1) as u32));
        }
    }
    if scratch.events.is_empty() {
        return push_single_run(text_len, char_count, default_span.span_id, &mut scratch.style_runs);
    }
    rune_core::sort::sort_usize(&mut scratch.boundaries);
    scratch.boundaries.dedup();
    rune_core::sort::small_sort_unstable_by(&mut scratch.events, |&(sa, _, ia), &(sb, _, ib)| (sa, ia) < (sb, ib));
    if fill_csi { scratch.char_style_indices.reserve(char_count); }
    scratch.active.clear();
    let mut active = std::collections::BinaryHeap::from(std::mem::take(&mut scratch.active));
    let (mut ev_cursor, mut char_cursor, bytes) = (0_usize, 0_usize, text.as_bytes());
    for win in scratch.boundaries.windows(2) {
        let (seg_s, seg_e) = (win[0], win[1]);
        if seg_s >= seg_e { continue; }
        while ev_cursor < scratch.events.len() && scratch.events[ev_cursor].0 <= seg_s {
            let (_, e, id) = scratch.events[ev_cursor];
            ev_cursor += 1;
            if e > seg_s { active.push((id, e)); }
        }
        while active.peek().is_some_and(|&(_, e)| e <= seg_s) { active.pop(); }
        let chosen = active.peek().map_or(0, |&(id, _)| id);
        let next_char = char_cursor + if is_ascii { seg_e - seg_s } else { count_utf8_chars(&bytes[seg_s..seg_e]) };
        if fill_csi { scratch.char_style_indices.resize(next_char, chosen); }
        let span_id = if chosen == 0 { default_span.span_id } else { override_spans[chosen as usize - 1].span_id };
        match scratch.style_runs.last_mut() {
            Some(prev) if prev.style_index == chosen => { prev.byte_range.end = seg_e; prev.char_range.end = next_char; }
            _ => scratch.style_runs.push(StyleRun { byte_range: seg_s..seg_e, char_range: char_cursor..next_char, style_index: chosen, span_id }),
        }
        char_cursor = next_char;
    }
    scratch.active = active.into_vec();
    scratch.active.clear();
    true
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

const SEEN_METRICS_BIT: u32 = 1 << 31;

#[derive(Clone, Copy)]
struct VertCacheEntry {
    metrics_id: u32,
    size_bits: u32,
    line_height: LineHeight,
    vertical_align: VerticalAlign,
    ascent: f32,
    descent: f32,
    over: f32,
    under: f32,
    baseline_offset: f32,
}

#[inline(always)]
fn same_line_height_bits(a: LineHeight, b: LineHeight) -> bool {
    match (a, b) {
        (LineHeight::FontSizeRelative(x), LineHeight::FontSizeRelative(y))
        | (LineHeight::Absolute(x), LineHeight::Absolute(y))
        | (LineHeight::MetricsRelative(x), LineHeight::MetricsRelative(y)) => {
            x.to_bits() == y.to_bits()
        }
        _ => false,
    }
}

#[inline(always)]
fn same_vertical_align_bits(a: VerticalAlign, b: VerticalAlign) -> bool {
    a.alignment == b.alignment
        && match (a.shift, b.shift) {
            (BaselineShift::Zero, BaselineShift::Zero)
            | (BaselineShift::Sub, BaselineShift::Sub)
            | (BaselineShift::Super, BaselineShift::Super)
            | (BaselineShift::Top, BaselineShift::Top)
            | (BaselineShift::Bottom, BaselineShift::Bottom) => true,
            (BaselineShift::Length(x), BaselineShift::Length(y)) => x.to_bits() == y.to_bits(),
            _ => false,
        }
}

#[inline(always)]
fn span_flags_for(style: &SpanInput<'_>) -> u8 {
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
    flags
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
    let elide_span_ids = flattened.styles.iter().enumerate().all(|(i, s)| s.span_id as usize == i);
    if !elide_span_ids {
        if out_span_ids.capacity() == 0 {
            out_span_ids.reserve_exact(style_count);
        } else {
            out_span_ids.reserve(style_count);
        }
    }

    let identity = first_face.as_ref().map(|_| collection.cache_identity());
    let hint_buf = match (first_face.as_deref_mut(), identity) {
        (Some(ff), Some(id)) => ff.style_metrics.take(id, style_count, builder),
        _ => None,
    };
    let hint = hint_buf.as_deref();

    if style_count == 1 {
        let style = &flattened.styles[0];
        let font_metrics = hint
            .and_then(|h| h.first().copied())
            .filter(|&mi| {
                mi != u32::MAX && (mi as usize) < builder.font_metrics.len()
            })
            .map(|mi| builder.font_metrics[mi as usize])
            .or_else(|| {
                first_available_font_metrics(
                    0,
                    style,
                    flattened,
                    collection,
                    builder,
                    first_face.as_deref_mut(),
                    identity,
                )
            })
            .unwrap_or_else(|| FontMetrics::fallback(style.font_size));
        let line_height = style.line_height.resolve(style.font_size, &font_metrics, quantize);
        let (ascent, descent) = if quantize {
            (font_metrics.ascent.round(), font_metrics.descent.round())
        } else {
            (font_metrics.ascent, font_metrics.descent)
        };
        let half_leading = (line_height - (ascent + descent)) / 2.0;
        let over = if quantize { ascent + half_leading.floor() } else { ascent + half_leading };
        out_metrics.push(SpanStyleMetrics {
            ascent,
            descent,
            over,
            under: line_height - over,
            baseline_offset: 0.0,
            letter_spacing: style.letter_spacing,
            word_spacing: style.word_spacing,
        });
        out_flags.push(span_flags_for(style));
        if !elide_span_ids {
            out_span_ids.push(style.span_id);
        }
    } else {
        let mut root_x_height = 0.0_f32;
        let mut root_ascent = 0.0_f32;
        let mut root_descent = 0.0_f32;
        let mut root_font_size = 0.0_f32;
        let mut seen: Option<[(usize, FontMetrics); 8]> = None;
        let mut seen_len = 0_usize;
        let mut vert_cache: Option<[VertCacheEntry; 4]> = None;
        let mut vert_len = 0_usize;

        for (idx, style) in flattened.styles.iter().enumerate() {
            let size_bits = style.font_size.to_bits();
            let hint_mi = hint.and_then(|h| h.get(idx).copied()).filter(|&mi| {
                mi != u32::MAX && (mi as usize) < builder.font_metrics.len()
            });
            let (font_metrics, metrics_id) = if let Some(mi) = hint_mi {
                (builder.font_metrics[mi as usize], (mi < SEEN_METRICS_BIT).then_some(mi))
            } else if let Some((slot, m)) = seen.as_ref().and_then(|arr| {
                arr[..seen_len].iter().enumerate().find_map(|(slot, &(prev_idx, m))| {
                    let prev = &flattened.styles[prev_idx];
                    (prev.font_size.to_bits() == size_bits
                        && prev.same_font_query_as(style)
                        && prev.variations == style.variations)
                        .then_some((slot, m))
                })
            }) {
                (m, Some(SEEN_METRICS_BIT | slot as u32))
            } else {
                let m = first_available_font_metrics(
                    idx as u32,
                    style,
                    flattened,
                    collection,
                    builder,
                    first_face.as_deref_mut(),
                    identity,
                )
                .unwrap_or_else(|| FontMetrics::fallback(style.font_size));
                let mid = if seen_len < 8 && idx + 1 < style_count {
                    let arr = seen.get_or_insert_with(|| [(idx, m); 8]);
                    let slot = seen_len;
                    arr[slot] = (idx, m);
                    seen_len += 1;
                    Some(SEEN_METRICS_BIT | slot as u32)
                } else {
                    None
                };
                (m, mid)
            };
            let cached_vert = if idx > 0
                && let (Some(mid), Some(vc)) = (metrics_id, vert_cache.as_ref())
            {
                vc[..vert_len].iter().find_map(|e| {
                    (e.metrics_id == mid
                        && e.size_bits == size_bits
                        && same_line_height_bits(e.line_height, style.line_height)
                        && same_vertical_align_bits(e.vertical_align, style.vertical_align))
                    .then_some((e.ascent, e.descent, e.over, e.under, e.baseline_offset))
                })
            } else {
                None
            };
            let (ascent, descent, over, under, baseline_offset) = if let Some(v) = cached_vert {
                v
            } else {
                let line_height = style.line_height.resolve(style.font_size, &font_metrics, quantize);
                let (ascent, descent) = if quantize {
                    (font_metrics.ascent.round(), font_metrics.descent.round())
                } else {
                    (font_metrics.ascent, font_metrics.descent)
                };
                let half_leading = (line_height - (ascent + descent)) / 2.0;
                let over =
                    if quantize { ascent + half_leading.floor() } else { ascent + half_leading };
                let under = line_height - over;
                let baseline_offset = if idx == 0 {
                    let x_height = font_metrics.x_height.unwrap_or(ascent * 0.56);
                    root_x_height = if quantize { x_height.round() } else { x_height };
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
                if idx > 0
                    && vert_len < 4
                    && idx + 1 < style_count
                    && let Some(mid) = metrics_id
                {
                    let entry = VertCacheEntry {
                        metrics_id: mid,
                        size_bits,
                        line_height: style.line_height,
                        vertical_align: style.vertical_align,
                        ascent,
                        descent,
                        over,
                        under,
                        baseline_offset,
                    };
                    let vc = vert_cache.get_or_insert_with(|| [entry; 4]);
                    vc[vert_len] = entry;
                    vert_len += 1;
                }
                (ascent, descent, over, under, baseline_offset)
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
            out_flags.push(span_flags_for(style));
            if !elide_span_ids {
                out_span_ids.push(style.span_id);
            }
        }
    }
    if let (Some(ff), Some(buf)) = (first_face, hint_buf) {
        ff.style_metrics.restore(buf);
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
    identity: Option<(u64, u64)>,
) -> Option<FontMetrics> {
    let matched = match (first_face, identity) {
        (Some(cache), Some(id)) => {
            cache.get_or_insert_ref_with_identity(collection, id, &style.families, style.attributes())?
        }
        (Some(cache), None) => cache.get_or_insert_ref(collection, &style.families, style.attributes())?,
        (None, _) => Cow::Owned(collection.first_matching_face(&style.families, style.attributes())?),
    };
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
    matched_face_metrics(&matched, style.variations, style.font_size)
}

/// Resolves unrounded scaled [`FontMetrics`] for the first matching face in `families`.
pub(crate) fn resolve_face_metrics(
    collection: &FontCollection,
    families: &FamilyStack,
    attrs: Attributes,
    variations: &[Variation],
    font_size: f32,
) -> Option<FontMetrics> {
    let matched = collection.first_matching_face(families, attrs)?;
    matched_face_metrics(&matched, variations, font_size)
}

fn matched_face_metrics(
    matched: &crate::fonts::collection::MatchedFace,
    variations: &[Variation],
    font_size: f32,
) -> Option<FontMetrics> {
    if crate::fonts::WEB_PLATFORM_TEXT {
        return Some(super::platform_font_metrics(font_size));
    }
    let font_ref = FontRef::from_index(matched.face.blob().data(), matched.face.index()).ok()?;
    let synth_vars = matched.synthesis.variation_settings();
    let mut coords = Vec::new();
    if !synth_vars.is_empty() || !variations.is_empty() {
        let mut settings = Vec::with_capacity(synth_vars.len() + variations.len());
        settings.extend(synth_vars.iter().map(|&(tag, val)| (Tag::new(tag), val)));
        settings.extend(variations.iter().map(|v| (Tag::new(v.tag), v.value)));
        if font_ref.normalize_coords(&settings, &mut coords).is_err() {
            coords.clear();
        }
    }
    let m = font_ref.scaled_metrics(Some(font_size), &coords);
    Some(crate::engine::font_metrics_from_scaled(&m, font_size))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_matches_naive(text: &str, default: &SpanInput<'_>, overrides: &[SpanInput<'_>]) {
        let len = text.len();
        let char_offsets: Vec<(usize, usize)> =
            text.char_indices().map(|(b, c)| (b, b + c.len_utf8())).collect();
        let char_count = char_offsets.len();
        let mut expected_csi = vec![0_u32; char_count];
        let mut any_live = false;
        for (idx, ov) in overrides.iter().enumerate() {
            let s = snap_char_boundary(text, ov.range.start.min(len));
            let e = snap_char_boundary(text, ov.range.end.min(len));
            if s < e {
                any_live = true;
                for (ci, &(cb, _)) in char_offsets.iter().enumerate() {
                    if cb >= s && cb < e {
                        expected_csi[ci] = (idx + 1) as u32;
                    }
                }
            }
        }

        let mut s1 = SpanScratch::default();
        let mut s2 = SpanScratch::default();
        let f1 = flatten_spans(text, default, overrides, &mut s1);
        let f2 = flatten_spans_analyzed(text, char_count, default, overrides, &mut s2);
        assert_eq!(f1.styles.len(), f2.styles.len());
        assert_eq!(f1.has_multiple_styles, f2.has_multiple_styles);
        assert_eq!(f1.char_style_indices, f2.char_style_indices);
        assert_eq!(f1.runs.len(), f2.runs.len());
        for (a, b) in f1.runs.iter().zip(f2.runs) {
            assert_eq!(
                (&a.byte_range, &a.char_range, a.style_index, a.span_id),
                (&b.byte_range, &b.char_range, b.style_index, b.span_id),
            );
        }

        assert!(!f2.styles.is_empty());
        assert_eq!(f2.styles.iter().count(), f2.styles.len());
        assert!(f2.styles.get(f2.styles.len()).is_none());
        if !any_live || text.is_empty() {
            assert!(matches!(f2.styles, FlattenedStyles::Single(_)));
            assert_eq!(f2.styles.len(), 1);
            assert!(f2.char_style_indices.is_empty());
            assert!(!f2.has_multiple_styles);
        } else {
            assert!(matches!(f2.styles, FlattenedStyles::Borrowed { .. }));
            assert_eq!(f2.styles.len(), 1 + overrides.len());
            assert_eq!(f2.char_style_indices, expected_csi.as_slice());
            for (i, ov) in overrides.iter().enumerate() {
                assert_eq!(f2.styles[i + 1].span_id, ov.span_id);
                assert_eq!(f2.styles.get(i + 1).map(|s| s.span_id), Some(ov.span_id));
            }
        }
        assert_eq!(f2.styles[0].span_id, default.span_id);

        let mut covered = 0_usize;
        for (ri, run) in f2.runs.iter().enumerate() {
            assert_eq!(run.char_range.start, covered);
            assert!(!run.char_range.is_empty());
            assert_eq!(run.byte_range.start, char_offsets[run.char_range.start].0);
            assert_eq!(run.byte_range.end, char_offsets[run.char_range.end - 1].1);
            for ci in run.char_range.clone() {
                assert_eq!(f2.char_style_index(ci), expected_csi[ci]);
                assert_eq!(expected_csi[ci], run.style_index);
            }
            if ri > 0 {
                assert_ne!(f2.runs[ri - 1].style_index, run.style_index);
            }
            covered = run.char_range.end;
        }
        assert_eq!(covered, char_count);
    }

    #[test]
    fn flatten_spans_analyzed_parity_across_fast_and_sweep_paths() {
        let default = SpanInput::plain(FamilyStack::new(), 14.0);
        let mk = |range: Range<usize>, id: u32| SpanInput { range, span_id: id, ..default.clone() };

        assert_matches_naive("", &default, &[]);
        assert_matches_naive("", &default, &[mk(0..4, 1)]);
        assert_matches_naive("hello", &default, &[]);
        assert_matches_naive("café—日本語", &default, &[]);

        // Sorted-disjoint fast path: full-span, adjacent, gapped, and multi-byte UTF-8.
        let utf8 = "aé—\u{202F}b";
        assert_eq!(utf8.len(), 10);
        assert_matches_naive("abcdef", &default, &[mk(0..6, 1)]);
        assert_matches_naive("abcdef", &default, &[mk(0..2, 1), mk(2..4, 2), mk(4..6, 3)]);
        assert_matches_naive("abcdefgh", &default, &[mk(1..3, 1), mk(5..7, 2)]);
        assert_matches_naive(utf8, &default, &[mk(1..3, 1), mk(3..9, 2)]);
        assert_matches_naive(utf8, &default, &[mk(0..1, 1), mk(9..10, 2)]);

        // Sweep-line slow path: unsorted, overlapping, duplicate, empty, inverted, OOB, mid-UTF-8.
        #[allow(clippy::reversed_empty_ranges)]
        let inv = mk(5..2, 1);
        assert_matches_naive("abcdefgh", &default, &[mk(5..7, 1), mk(1..3, 2)]);
        assert_matches_naive("abcdefgh", &default, &[mk(1..6, 1), mk(3..8, 2)]);
        assert_matches_naive("abcdefgh", &default, &[mk(1..7, 1), mk(3..5, 2)]);
        assert_matches_naive("abcdefgh", &default, &[mk(2..4, 1), mk(2..4, 2)]);
        assert_matches_naive("abcdefgh", &default, &[mk(2..2, 1), mk(3..5, 2), mk(5..5, 3)]);
        assert_matches_naive("abcdefgh", &default, &[inv, mk(1..3, 2), mk(6..999, 3)]);
        assert_matches_naive("abcdefgh", &default, &[mk(2..2, 1), mk(99..120, 2)]);
        assert_matches_naive(utf8, &default, &[mk(2..5, 1), mk(4..8, 2)]);
    }
}
