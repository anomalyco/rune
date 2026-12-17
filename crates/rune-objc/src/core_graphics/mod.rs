//! Minimal `CoreGraphics` ABI types, constants, foreign declarations, and
//! [`CfRef`](crate::CfRef) helpers.
//!
//! Enabled by the `core-graphics` Cargo feature, which links Apple's
//! `CoreGraphics` framework.

mod sys;
mod types;
mod wrappers;

pub use crate::runtime::{CGAffineTransform, CGFloat, CGPoint, CGRect, CGSize};
pub use sys::*;
pub use types::*;
#[cfg(target_os = "macos")]
pub use wrappers::*;
