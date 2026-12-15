//! Semantic design tokens: [`Kit`], colour palettes, glyphs, CSS shadow parsing and defaults.

pub(crate) mod contrast;
pub mod css;
pub mod ext;
pub(crate) mod find_highlight;
pub mod glyphs;
pub mod kit;
pub(crate) mod legible;
pub mod metrics;
mod neutral;
pub(crate) mod palette;
pub(crate) mod text_scale;
pub mod theme;

#[cfg(test)]
mod touch_controls_tests;
