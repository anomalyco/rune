//! Minimal `CoreVideo` ABI types, constants, foreign declarations, and
//! [`CfRef`](crate::CfRef) helpers.
//!
//! Enabled by the `core-video` Cargo feature, which links Apple's `CoreVideo`
//! framework. Cross-framework bindings are gated on their peer feature:
//!
//! - `core-graphics`: `CVImageBufferGetColorSpace` and
//!   `CVImageBufferCreateColorSpaceFromAttachments`.
//! - `io-surface`: `CVPixelBufferGetIOSurface` and
//!   `CVPixelBufferCreateWithIOSurface`.
//! - `metal`: `CVMetalTextureCache` and `CVMetalTexture` helpers.
//!
//! `CVDisplayLink` bindings are available on macOS (`target_os = "macos"`) only.

mod buffer;
#[cfg(target_os = "macos")]
mod display_link;
#[cfg(feature = "metal")]
mod metal_texture;
mod sys;
mod types;

pub use buffer::*;
#[cfg(feature = "metal")]
pub use metal_texture::*;
pub use sys::*;
pub use types::*;
