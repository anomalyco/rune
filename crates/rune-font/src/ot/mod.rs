// New modules below are re-exported from `lib.rs` in PR 5 once parallel Wave 1 edits land.
#[allow(dead_code)]
pub mod aat;
#[allow(dead_code)]
pub(crate) mod buffer;
pub(crate) mod complex;
mod context;
#[allow(dead_code)]
pub(crate) mod fallback;
#[allow(dead_code)]
pub(crate) mod features;
pub(crate) mod gdef;
pub(crate) mod gpos;
pub(crate) mod gsub;
#[allow(dead_code)]
pub(crate) mod lang;
pub(crate) mod layout;
pub(crate) mod normalize;
pub(crate) mod shape;
#[allow(dead_code)]
pub(crate) mod shaper;
pub(crate) mod value;

#[cfg(test)]
mod aat_tests;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod regression_tests;

#[allow(unused_imports)]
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
#[allow(unused_imports)]
pub use features::Feature;
pub use gdef::{Gdef, GlyphClass};
pub use gpos::Gpos;
pub use gsub::{
    Gsub, MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR, MAX_LOOKUP_OPS, MAX_NESTING_DEPTH,
};
#[allow(unused_imports)]
pub use lang::{LangTags, Language, LanguageParseError};
pub use layout::lookup_flag;
pub use normalize::{guess_script_direction, is_default_ignorable};
pub use shape::{DEFAULT_FEATURES, Direction, FeatureSetting, ShapeBuffer, ShapePlan};
#[allow(unused_imports)]
pub use shaper::{ShapeOptions, Shaper, ShaperBuilder, ShaperData, ShaperInstance};
