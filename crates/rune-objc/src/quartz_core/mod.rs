//! Minimal `QuartzCore` (Core Animation) ABI types, constants, foreign
//! declarations, and typed Objective-C wrappers (`CALayer`, `CAMetalLayer`,
//! `CAMetalDrawable`, `CAEDRMetadata`, `CATransaction`, `CADisplayLink`).
//!
//! Enabled by the `quartz-core` Cargo feature, which links Apple's
//! `QuartzCore` framework. Cross-framework methods referencing `CGColor` /
//! `CGColorSpace` require the `core-graphics` feature, and methods referencing
//! `MTLDevice` / `MTLPixelFormat` / `MTLTexture` require the `metal` feature.

mod animation;
mod layer;
mod metal_layer;
mod sys;

pub use sys::*;
