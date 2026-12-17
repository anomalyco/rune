//! Glyph rasterization, font smoothing and platform pipelines.

pub mod bitmap;
pub mod color_glyph;
pub mod colr;
#[doc(hidden)]
pub mod coretext_match;
pub mod effects;
mod icons;
pub mod macos;
pub mod state;
#[doc(hidden)]
pub mod subpixel;
pub mod support;
pub mod synthetic_bold;
pub mod windfoil;
pub mod windows;

#[doc(hidden)]
pub use state::RasterState;
