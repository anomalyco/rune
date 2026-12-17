pub(crate) mod complex;
mod context;
pub(crate) mod gdef;
pub(crate) mod gpos;
pub(crate) mod gsub;
pub(crate) mod layout;
pub(crate) mod normalize;
pub(crate) mod shape;
pub(crate) mod value;

pub use complex::{
    ComplexShaper, IndicCategory, IndicScript, JOINING_TABLE_BYTES, JoiningType, MAX_SYLLABLE_LEN,
    USE_TABLE_BYTES, UseCategory, compose_syllable, compute_joining_masks, decompose_syllable,
    glyph_mask, hebrew_combining_class, indic_category, is_hangul_syllable, joining_type,
    thai_combining_class, tibetan_combining_class, use_category,
};
pub use gdef::{Gdef, GlyphClass};
pub use gpos::Gpos;
pub use gsub::{
    Gsub, MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR, MAX_LOOKUP_OPS, MAX_NESTING_DEPTH,
};
pub use layout::lookup_flag;
pub use normalize::{guess_script_direction, is_default_ignorable};
pub use shape::{DEFAULT_FEATURES, Direction, FeatureSetting, ShapeBuffer, ShapePlan};
