//! Integration tests for `rune-text-fonts` that exercise `TextSystem`, layout, or `engine`.
//! Kept inside `rune-text` so `rune-text-fonts` has zero `[dev-dependencies]` cycle back to it.

mod aliases_tests;
mod collection_tests;
mod default_fonts_tests;
mod face_weights_tests;
mod families_tests;
mod family_features_tests;
mod family_size_adjust_tests;
mod full_faces_tests;
mod language_tests;
mod lazy_pua_tests;
mod on_demand_tests;
mod optical_scale_tests;
mod shared_fonts_tests;
mod unicode_range_tests;
pub(crate) mod system_fonts;
#[cfg(feature = "woff2")]
mod woff2_tests;
