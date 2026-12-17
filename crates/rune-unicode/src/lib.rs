//! Zero-dependency, `#![forbid(unsafe_code)]` Unicode 17.0.0 property lookup,
//! UAX #24 `Script_Extensions`, UAX #9 bidi mirroring/brackets, UAX #15 canonical
//! normalization (NFD/NFC), UAX #29 extended grapheme cluster & word segmentation,
//! and UAX #14 + CSS Text 3 line breaking.
//!
//! # Unicode Data Attribution
//!
//! The generated static tables under `src/tables/` are derived from the Unicode Character
//! Database (UCD) 17.0.0 (`Copyright © 1991-2025 Unicode, Inc.`) and are distributed under
//! the Unicode License v3 (`SPDX-License-Identifier: Unicode-3.0`,
//! <https://www.unicode.org/license.txt>); each generated file carries the full notice.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod bidi_data;
mod grapheme;
mod linebreak;
mod lookup;
mod normalize;
mod props;
mod script;
mod script_ext;
mod tables;
mod word;

pub use bidi_data::{
    BidiMirroringGlyph, BidiPairedBracketType, bidi_brackets_match, bidi_mirroring_glyph,
    canonical_bracket_equivalent,
};
pub use grapheme::{
    GraphemeBoundaries, GraphemeIndices, Graphemes, ceil_grapheme_boundary,
    floor_grapheme_boundary, grapheme_boundaries, grapheme_indices, graphemes,
    next_grapheme_boundary, prev_grapheme_boundary,
};
pub use linebreak::{
    LineBreakBoundaries, LineBreakOptions, LineBreakStrictness, LineBreakWordOption,
    line_break_boundaries,
};
pub use lookup::lookup;
pub use normalize::{
    Decomposed, canonical_combining_class, compose_canonical, decompose_canonical_one,
    decompose_nfd, normalize_nfc, to_nfc, to_nfd,
};
pub use props::{
    BidiClass, CharProps, EastAsianWidth, GeneralCategory, GraphemeClusterBreak,
    IndicConjunctBreak, LineBreakClass, WordBreak,
};
pub use script::Script;
pub use script_ext::{has_script_extension, script_extensions};
pub use word::{WordBoundIndices, WordBoundaries, split_word_bound_indices, word_break_boundaries};

/// Alias for [`LineBreakClass`].
pub type LineBreak = LineBreakClass;

/// Total static `.rodata` byte footprint of all embedded Unicode lookup tables.
pub const TABLES_RODATA_BYTES: usize = core::mem::size_of_val(&tables::ascii::ASCII_PROPS)
    + core::mem::size_of_val(&tables::bmp::BMP_IDX1)
    + core::mem::size_of_val(&tables::supp::SUPP_IDX1)
    + core::mem::size_of_val(&tables::supp::SUPP_IDX2)
    + core::mem::size_of_val(&tables::supp::PLANE14_IDX1)
    + core::mem::size_of_val(&tables::stage2::STAGE2)
    + core::mem::size_of_val(&tables::dict::PROPS_DICT)
    + core::mem::size_of_val(&tables::scripts::SCRIPT_ISO15924)
    + core::mem::size_of_val(&tables::scripts::SCRIPT_EXT_META)
    + core::mem::size_of_val(&tables::scripts::SCRIPT_EXT_OFF)
    + core::mem::size_of_val(&tables::scripts::SCRIPT_EXT_POOL)
    + core::mem::size_of_val(&tables::bidi::BIDI_MIRROR_BRACKETS)
    + core::mem::size_of_val(&tables::bidi::BIDI_MIRROR_OVERFLOW)
    + core::mem::size_of_val(&tables::ccc::CCC_RANGES)
    + core::mem::size_of_val(&tables::decomp::DECOMP_CJK_BMP)
    + core::mem::size_of_val(&tables::decomp::DECOMP_CJK_SUPP)
    + core::mem::size_of_val(&tables::decomp::DECOMP_BMP1_KEYS)
    + core::mem::size_of_val(&tables::decomp::DECOMP_BMP1_VALS)
    + core::mem::size_of_val(&tables::decomp::DECOMP_SUPP1)
    + core::mem::size_of_val(&tables::decomp::DECOMP_BMP2_KEYS)
    + core::mem::size_of_val(&tables::decomp::DECOMP_BMP2_VALS)
    + core::mem::size_of_val(&tables::decomp::DECOMP_SUPP2)
    + core::mem::size_of_val(&tables::comp::COMP_BMP_KEYS)
    + core::mem::size_of_val(&tables::comp::COMP_BMP_VALS)
    + core::mem::size_of_val(&tables::comp::COMP_SUPP)
    + core::mem::size_of_val(&tables::lb::LB_PAIR_TABLE)
    + core::mem::size_of_val(&script_ext::SINGLE_SCRIPT);

#[inline(always)]
pub const fn script(ch: char) -> Script {
    lookup(ch).script()
}

#[inline(always)]
pub const fn general_category(ch: char) -> GeneralCategory {
    lookup(ch).general_category()
}

#[inline(always)]
pub const fn bidi_class(ch: char) -> BidiClass {
    lookup(ch).bidi_class()
}

#[inline(always)]
pub const fn east_asian_width(ch: char) -> EastAsianWidth {
    lookup(ch).east_asian_width()
}

#[inline(always)]
pub const fn grapheme_cluster_break(ch: char) -> GraphemeClusterBreak {
    lookup(ch).grapheme_cluster_break()
}

#[inline(always)]
pub const fn word_break(ch: char) -> WordBreak {
    lookup(ch).word_break()
}

#[inline(always)]
pub const fn line_break_class(ch: char) -> LineBreakClass {
    lookup(ch).line_break_class()
}

#[inline(always)]
pub const fn indic_conjunct_break(ch: char) -> IndicConjunctBreak {
    lookup(ch).indic_conjunct_break()
}

#[inline(always)]
pub const fn is_bidi_mirrored(ch: char) -> bool {
    lookup(ch).is_bidi_mirrored()
}

#[inline(always)]
pub const fn is_emoji(ch: char) -> bool {
    lookup(ch).is_emoji()
}

#[inline(always)]
pub const fn is_emoji_presentation(ch: char) -> bool {
    lookup(ch).is_emoji_presentation()
}

#[inline(always)]
pub const fn is_emoji_modifier(ch: char) -> bool {
    lookup(ch).is_emoji_modifier()
}

#[inline(always)]
pub const fn is_emoji_modifier_base(ch: char) -> bool {
    lookup(ch).is_emoji_modifier_base()
}

#[inline(always)]
pub const fn is_extended_pictographic(ch: char) -> bool {
    lookup(ch).is_extended_pictographic()
}

#[inline(always)]
pub const fn is_variation_selector(ch: char) -> bool {
    lookup(ch).is_variation_selector()
}

#[inline(always)]
pub const fn is_regional_indicator(ch: char) -> bool {
    lookup(ch).is_regional_indicator()
}

#[inline(always)]
pub const fn is_xid_start(ch: char) -> bool {
    lookup(ch).is_xid_start()
}

#[inline(always)]
pub const fn is_xid_continue(ch: char) -> bool {
    lookup(ch).is_xid_continue()
}

#[inline(always)]
pub const fn is_id_start(ch: char) -> bool {
    lookup(ch).is_id_start()
}

#[inline(always)]
pub const fn is_id_continue(ch: char) -> bool {
    lookup(ch).is_id_continue()
}
