//! Pure UAX #29 rule-based word segmentation delegated to `rune-unicode`.

#![forbid(unsafe_code)]

pub(crate) use rune_unicode::split_word_bound_indices;
