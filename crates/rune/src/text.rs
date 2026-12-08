//! Text shaping, layout, glyph rasterization and icon rendering, re-exported from [`rune_text`],
//! plus the GPU-backed CoreText pixel comparison harness (`pixel_compare`).

pub use rune_text::*;

// The CoreText comparison harness (its test, and `--example coretext_compare`) is a development
// tool: `text-compare` builds it into an app on request, and tests always have it.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "text-compare")))]
#[doc(hidden)]
pub mod pixel_compare;

#[cfg(test)]
mod measurer_tests;
#[cfg(test)]
mod runtime_tests;
