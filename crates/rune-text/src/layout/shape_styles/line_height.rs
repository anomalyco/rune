//! Paragraph-default and per-span line-height modes pushed onto Parley's `RangedBuilder`.

use std::ops::Range;

use crate::{Span, SpanStyle};

/// Collects valid UTF-8 byte ranges of `spans` that override font size, when at least one
/// flattened [`SpanStyle`] requests [`crate::LineHeightMode::Relative`].
pub(crate) fn resized_span_ranges(
    text: &str,
    spans: &[Span],
    flat_styles: &[SpanStyle],
) -> Vec<Range<usize>> {
    if !flat_styles
        .iter()
        .any(|s| s.span_line_height_mode() == Some(crate::LineHeightMode::Relative))
    {
        return Vec::new();
    }
    spans
        .iter()
        .filter(|s| s.start < s.end && s.size.is_some())
        .map(|s| (s.start as usize).min(text.len())..(s.end as usize).min(text.len()))
        .filter(|r| !r.is_empty() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
        .collect()
}

/// Pushes the paragraph-default `LineHeight` (and `VerticalAlign::TOP` across `0..text.len()` for
/// [`crate::LineHeightMode::TopAligned`]) onto Parley's `RangedBuilder`.
#[allow(dead_code)]
pub(crate) fn push_default_line_height(
    b: &mut parley::RangedBuilder<'_, crate::Ink>,
    mode: crate::LineHeightMode,
    line_px: f32,
    text_len: usize,
) {
    match mode {
        crate::LineHeightMode::Relative | crate::LineHeightMode::Absolute => {
            b.push_default(parley::LineHeight::Absolute(line_px));
        }
        crate::LineHeightMode::FontMetrics => {
            b.push_default(parley::LineHeight::MetricsRelative(1.0));
        }
        crate::LineHeightMode::TopAligned => {
            b.push_default(parley::LineHeight::Absolute(line_px));
            if text_len > 0 {
                b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::TOP), 0..text_len);
            }
        }
    }
}

/// Applies per-range [`SpanStyle::line_height_mode`] overrides from `flat_styles` onto Parley's
/// `RangedBuilder` after `Span` sizes and defaults have been pushed.
#[allow(dead_code)]
pub(crate) fn push_span_line_height_modes(
    b: &mut parley::RangedBuilder<'_, crate::Ink>,
    text: &str,
    flat_styles: &[SpanStyle],
    resized_ranges: &[Range<usize>],
    paragraph_mode: crate::LineHeightMode,
    line_px: f32,
    rel_ratio: f32,
) {
    for s in flat_styles {
        let Some(mode) = s.span_line_height_mode() else { continue };
        let start = (s.start() as usize).min(text.len());
        let end = (s.end() as usize).min(text.len());
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        let range = start..end;
        match mode {
            crate::LineHeightMode::Relative => {
                b.push(parley::LineHeight::Absolute(line_px), range.clone());
                for rr in resized_ranges {
                    let lo = rr.start.max(range.start);
                    let hi = rr.end.min(range.end);
                    if lo < hi {
                        b.push(parley::LineHeight::FontSizeRelative(rel_ratio), lo..hi);
                    }
                }
                if paragraph_mode == crate::LineHeightMode::TopAligned {
                    b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::BASELINE), range);
                }
            }
            crate::LineHeightMode::Absolute => {
                b.push(parley::LineHeight::Absolute(line_px), range.clone());
                if paragraph_mode == crate::LineHeightMode::TopAligned {
                    b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::BASELINE), range);
                }
            }
            crate::LineHeightMode::FontMetrics => {
                b.push(parley::LineHeight::MetricsRelative(1.0), range.clone());
                if paragraph_mode == crate::LineHeightMode::TopAligned {
                    b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::BASELINE), range);
                }
            }
            crate::LineHeightMode::TopAligned => {
                b.push(parley::LineHeight::Absolute(line_px), range.clone());
                b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::TOP), range);
            }
        }
    }
}
