//! Minimal `CoreMedia` ABI types, constants, foreign declarations, and
//! [`CfRef`](crate::CfRef) helpers.
//!
//! Enabled by the `core-media` Cargo feature, which links Apple's `CoreMedia`
//! framework. Cross-framework bindings referencing `CVImageBuffer` or
//! `CVPixelBuffer` require the `core-video` feature.

mod buffer;
mod sys;
mod time;
mod types;

pub use sys::*;
pub use types::*;
