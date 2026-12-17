//! Glyph rasterization, font smoothing and platform pipelines.

pub(crate) mod bitmap;
pub(crate) mod color_glyph;
pub(crate) mod colr;
#[doc(hidden)]
pub mod coretext_match;
pub(crate) mod effects;
mod icons;
pub(crate) mod macos;
pub(crate) mod state;
#[doc(hidden)]
pub mod subpixel;
pub(crate) mod support;
pub(crate) mod synthetic_bold;
pub(crate) mod windfoil;
pub(crate) mod windows;

#[doc(hidden)]
pub use state::RasterState;
