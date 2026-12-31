//! Re-exports of `rune_text_types` hashing/spec/case PODs plus `BrokenParagraph` metric helpers.

use rune_core::tok::TextStyle;

use super::engine::BrokenParagraph;
use super::span::{CertifiedSpans, PillChip, Span};
use super::styles::LineHeightMode;

pub use rune_text_types::case::{Source, TextCase};
pub use rune_text_types::hash::{
    byte_ordered, directed, elide_key, mix_element_features, mix_family_features,
    mix_inline_boxes, mix_language, mix_line_height_mode, mix_line_layouts, mix_line_widgets,
    mix_font_extras, mix_mono_tab_columns, mix_no_wrap_ranges, mix_span_boxes, mix_span_styles, mix_text_box_trim,
    mix_word_break, mix_wrap_trailing_spaces, text_hash,
    text_hash_certified,
};
pub use rune_text_types::spec::{
    HangingIndent, LineLayout, pretty_wrap, set_pretty_wrap, trim_line_layouts,
};

#[doc(hidden)]
#[inline]
pub fn shape_key(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    scale: f32,
    wrap_anywhere: bool,
    pills: &[PillChip],
) -> u64 {
    rune_text_types::hash::shape_key(text, spans, style, scale, wrap_anywhere, pills)
}

#[doc(hidden)]
#[inline]
pub fn shape_key_certified(
    text: &str,
    spans: &CertifiedSpans,
    style: TextStyle,
    scale: f32,
    wrap_anywhere: bool,
    pills: &[PillChip],
) -> u64 {
    rune_text_types::hash::shape_key_certified(text, spans, style, scale, wrap_anywhere, pills)
}

#[inline]
pub fn text_width(px: f32) -> f32 {
    if px.is_finite() { px.ceil().max(0.0) } else { 0.0 }
}

pub fn layout_height(l: &BrokenParagraph, style: TextStyle, scale: f32) -> f32 {
    layout_height_with_mode(l, style, scale, LineHeightMode::Relative)
}

pub fn layout_height_with_mode(l: &BrokenParagraph, style: TextStyle, scale: f32, _mode: LineHeightMode) -> f32 {
    if l.height > 0.0 { l.height } else { (style.line_px() * scale).max(0.0) }
}

#[doc(hidden)]
pub fn spec_height(l: &BrokenParagraph, style: TextStyle, scale: f32, exact: bool) -> f32 {
    spec_height_with_mode(l, style, scale, exact, LineHeightMode::Relative)
}

#[doc(hidden)]
pub fn spec_height_with_mode(
    l: &BrokenParagraph,
    style: TextStyle,
    scale: f32,
    exact: bool,
    mode: LineHeightMode,
) -> f32 {
    let h = layout_height_with_mode(l, style, scale, mode);
    if exact { h } else { h.ceil() }
}

#[doc(hidden)]
pub fn trimmed_height_to_line(
    _l: &BrokenParagraph,
    _last: usize,
    _trim: crate::TextBoxTrim,
    _edge: crate::TextBoxEdge,
    _font_size_px: f32,
    _exact: bool,
) -> Option<f32> {
    None
}

pub fn last_line_fill(l: &BrokenParagraph, width: f32) -> f32 {
    if width <= 0.0 || !width.is_finite() {
        return 0.0;
    }
    l.lines.last().map_or(0.0, |line| (line.advance / width).clamp(0.0, 1.0))
}

#[doc(hidden)]
pub fn stream_height_lag(_l: &BrokenParagraph, _width: f32, _scale: f32) -> f32 { 0.0 }
