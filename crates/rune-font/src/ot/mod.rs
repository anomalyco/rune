#[cfg(feature = "aat")]
pub mod aat;
pub(crate) mod buffer;
pub(crate) mod complex;
mod context;
mod digest;
pub(crate) mod fallback;
#[allow(dead_code)] // `RangedPlan::has_ranged` has no callers yet.
pub(crate) mod features;
pub(crate) mod gdef;
pub(crate) mod gpos;
mod gpos_pair;
pub(crate) mod gsub;
mod gsub_lig;
pub(crate) mod lang;
pub(crate) mod layout;
pub(crate) mod normalize;
pub(crate) mod shape;
#[allow(dead_code)] // `ShaperData::has_stat` is reserved and not read yet.
pub(crate) mod shaper;
pub(crate) mod value;

#[cfg(all(test, feature = "aat"))]
mod aat_tests;
#[cfg(test)]
mod context_digest_tests;
#[cfg(test)]
mod fast_path_tests;
#[cfg(test)]
mod gpos_pair_tests;
#[cfg(test)]
mod gsub_lig_tests;
#[cfg(test)]
mod lazy_context_tests;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod regression_tests;

pub use buffer::{
    BufferClusterLevel, GlyphBuffer, GlyphInfo, GlyphPosition, MAX_CONTEXT_CODEPOINTS,
    UnicodeBuffer, Variation,
};
pub use complex::{
    ComplexShaper, IndicCategory, IndicScript, JOINING_TABLE_BYTES, JoiningType, MAX_SYLLABLE_LEN,
    USE_TABLE_BYTES, UseCategory, compose_syllable, compute_joining_masks, decompose_syllable,
    glyph_mask, hebrew_combining_class, indic_category, is_hangul_syllable, joining_type,
    thai_combining_class, tibetan_combining_class, use_category,
};
pub use features::Feature;
pub use gdef::{Gdef, GlyphClass};
pub use gpos::Gpos;
pub use gsub::{
    Gsub, MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR, MAX_LOOKUP_OPS, MAX_NESTING_DEPTH,
};
pub use lang::{LangTags, Language, LanguageParseError};
pub use layout::lookup_flag;
pub use normalize::{guess_script_direction, is_default_ignorable};
pub use shape::{DEFAULT_FEATURES, Direction, FeatureSetting, ShapeBuffer, ShapePlan};
pub use shaper::{ShapeOptions, Shaper, ShaperBuilder, ShaperData, ShaperInstance};
