//! Zero-allocation UAX #29 extended grapheme cluster and pure rule-based word segmentation
//! delegated to `rune-unicode`.

#![forbid(unsafe_code)]

#[doc(hidden)]
pub use rune_unicode::{
    GraphemeIndices, Graphemes, WordBoundIndices, ceil_grapheme_boundary, floor_grapheme_boundary,
    grapheme_indices, graphemes, next_grapheme_boundary, prev_grapheme_boundary,
    split_word_bound_indices,
};
