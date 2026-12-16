//! Minimal `Metal` ABI types, enums, bitflags, opaque protocol/class wrappers,
//! and Objective-C message helpers.
//!
//! Enabled by the `metal` Cargo feature, which links Apple's `Metal` framework.
//! Calling [`MTLCreateSystemDefaultDevice`] on Apple platforms also requires
//! linking `CoreGraphics` (for example by enabling the `core-graphics` feature).
//! The typed `IOSurface` texture constructor on [`MTLDevice`] requires the
//! `io-surface` feature; a raw `*mut c_void` variant is always available.

mod blit;
mod command;
mod compute;
mod device;
mod enums;
mod formats;
mod objects;
mod pass;
mod pipeline;
mod render;
mod resources;
mod state;
mod sys;
mod types;

pub use enums::*;
pub use formats::*;
pub use objects::*;
pub use sys::*;
pub use types::*;
