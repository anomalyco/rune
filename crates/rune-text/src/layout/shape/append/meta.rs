//! Compact shaping-span and [`SpanStyle`] snapshot helpers for [`super::StreamAppendCache`].

#![forbid(unsafe_code)]

use crate::layout::mono_cells::INK_SPAN_MASK;
use crate::{Span, SpanStyle};

/// Maximum retained `ShapingSpan` + `SpanStyle` metadata bytes per slot (`256 KiB`).
const MAX_APPEND_META_BYTES: usize = 256 * 1024;

/// Compact snapshot of a non-empty [`Span::affects_shaping`] span (excludes paint-only fields).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShapingSpan {
    start: u32,
    end: u32,
    weight_bits: Option<u32>,
    size_bits: Option<u32>,
    mono: bool,
    italic: bool,
}

impl ShapingSpan {
    #[inline]
    fn from_span(s: &Span) -> Self {
        Self {
            start: s.start,
            end: s.end,
            weight_bits: s.weight.map(f32::to_bits),
            size_bits: s.size.map(f32::to_bits),
            mono: s.mono,
            italic: s.italic,
        }
    }

    #[inline]
    fn same_attrs(self, other: Self) -> bool {
        self.weight_bits == other.weight_bits
            && self.size_bits == other.size_bits
            && self.mono == other.mono
            && self.italic == other.italic
    }
}

#[inline]
fn same_span_style_attrs(a: &SpanStyle, b: &SpanStyle) -> bool {
    a.span_family() == b.span_family()
        && a.span_features() == b.span_features()
        && a.span_baseline_offset().map(f32::to_bits) == b.span_baseline_offset().map(f32::to_bits)
        && a.span_expand_line_height() == b.span_expand_line_height()
        && a.span_line_height_mode() == b.span_line_height_mode()
        && a.span_letter_spacing().map(f32::to_bits) == b.span_letter_spacing().map(f32::to_bits)
        && a.span_lang() == b.span_lang()
}

pub(super) fn collect_meta(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
) -> Option<(Vec<ShapingSpan>, Vec<SpanStyle>)> {
    let len = text.len();
    let mut out_spans = Vec::new();
    let mut meta_bytes = 0usize;
    for s in spans {
        if !(s.start < s.end && s.affects_shaping()) {
            continue;
        }
        let (a, b) = (s.start as usize, s.end as usize);
        if b > len || !text.is_char_boundary(a) || !text.is_char_boundary(b) {
            return None;
        }
        meta_bytes = meta_bytes.saturating_add(std::mem::size_of::<ShapingSpan>());
        if meta_bytes > MAX_APPEND_META_BYTES || out_spans.len() >= INK_SPAN_MASK as usize {
            return None;
        }
        out_spans.push(ShapingSpan::from_span(s));
    }
    let mut out_styles = Vec::new();
    for ss in span_styles {
        if !ss.has_effect() {
            continue;
        }
        let (a, b) = (ss.start() as usize, ss.end() as usize);
        if b > len || !text.is_char_boundary(a) || !text.is_char_boundary(b) {
            return None;
        }
        meta_bytes = meta_bytes
            .saturating_add(std::mem::size_of::<SpanStyle>())
            .saturating_add(ss.heap_bytes());
        if meta_bytes > MAX_APPEND_META_BYTES {
            return None;
        }
        out_styles.push(ss.clone());
    }
    Some((out_spans, out_styles))
}

pub(super) fn verify_meta_append(
    text: &str,
    old_len: u32,
    old_spans: &[ShapingSpan],
    old_styles: &[SpanStyle],
    new_spans: &[Span],
    new_styles: &[SpanStyle],
) -> bool {
    let len = text.len();
    let mut si = 0usize;
    for s in new_spans {
        if !(s.start < s.end && s.affects_shaping()) {
            continue;
        }
        if si >= INK_SPAN_MASK as usize {
            return false;
        }
        let (a, b) = (s.start as usize, s.end as usize);
        if b > len || !text.is_char_boundary(a) || !text.is_char_boundary(b) {
            return false;
        }
        let cur = ShapingSpan::from_span(s);
        if let Some(&prev) = old_spans.get(si) {
            if prev.start != cur.start
                || !prev.same_attrs(cur)
                || (prev.end != cur.end && !(prev.end == old_len && cur.end >= old_len))
            {
                return false;
            }
        } else if cur.start < old_len {
            return false;
        }
        si += 1;
    }
    if si < old_spans.len() {
        return false;
    }

    let mut ssi = 0usize;
    for ss in new_styles {
        if !ss.has_effect() {
            continue;
        }
        let (a, b) = (ss.start() as usize, ss.end() as usize);
        if b > len || !text.is_char_boundary(a) || !text.is_char_boundary(b) {
            return false;
        }
        if let Some(prev) = old_styles.get(ssi) {
            if prev.start() != ss.start()
                || (prev.end() != ss.end() && !(prev.end() == old_len && ss.end() >= old_len))
                || !same_span_style_attrs(prev, ss)
            {
                return false;
            }
        } else if ss.start() < old_len {
            return false;
        }
        ssi += 1;
    }
    ssi >= old_styles.len()
}

#[inline]
pub(super) fn span_mono_flags(spans: &[Span], base_size: f32) -> (bool, bool) {
    let mut has_mono = false;
    let mut has_smaller_non_mono = false;
    for s in spans {
        if s.mono {
            has_mono = true;
        } else if s.size.is_some_and(|z| z < base_size) {
            has_smaller_non_mono = true;
        }
    }
    (has_mono, has_smaller_non_mono)
}
