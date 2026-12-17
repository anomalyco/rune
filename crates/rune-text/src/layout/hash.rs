//! Re-exports of `rune_text_types::hash` with monomorphic `PillChip` wrappers so empty `&[]`
//! pill slices keep inferring without explicit type annotations.

#![forbid(unsafe_code)]

use std::hash::Hasher;

use rune_core::tok::TextStyle;

use crate::{CertifiedSpans, PillChip, Span, SpanProof};

pub use rune_text_types::hash::{
    byte_ordered, directed, elide_key, mix_element_features, mix_family_features,
    mix_inline_boxes, mix_language, mix_line_height_mode, mix_line_layouts, mix_line_widgets,
    mix_mono_tab_columns, mix_no_wrap_ranges, mix_span_boxes, mix_span_styles, text_hash,
    text_hash_certified,
};
pub(crate) use rune_text_types::hash::{
    KeyHasher, break_key, mix_code_block, mix_family_features_hash, plain_layout_keys,
    text_hash_with_proof,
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
pub(crate) fn shape_key_with_proof(
    text: &str,
    spans: &[Span],
    proof: SpanProof,
    style: TextStyle,
    scale: f32,
    wrap_anywhere: bool,
    pills: &[PillChip],
) -> u64 {
    rune_text_types::hash::shape_key_with_proof(
        text,
        spans,
        proof,
        style,
        scale,
        wrap_anywhere,
        pills,
    )
}

#[inline]
pub(crate) fn hash_pill_layout(p: &PillChip, h: &mut impl Hasher) {
    rune_text_types::hash::hash_pill_layout(p, h);
}
