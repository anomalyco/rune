//! Glyph rasterization, font smoothing and platform pipelines.

pub(crate) mod bitmap;
pub(crate) mod color_glyph;
pub(crate) mod colr;
#[doc(hidden)]
pub mod coretext_match;
pub(crate) mod effects;
pub(crate) mod macos;
#[doc(hidden)]
pub mod subpixel;
pub(crate) mod support;
pub(crate) mod synthetic_bold;
pub(crate) mod windfoil;
pub(crate) mod windows;
