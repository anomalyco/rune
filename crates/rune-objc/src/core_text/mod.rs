//! Minimal `CoreText` ABI types, constants, foreign declarations, and
//! [`CfRef`](crate::CfRef) helpers.
//!
//! Enabled by the `core-text` Cargo feature, which links Apple's `CoreText`
//! framework. Cross-framework methods referencing `CGContext`, `CGFont`, or
//! `CGPath` require the `core-graphics` feature.

mod font;
mod layout;
mod manager;
mod sys;
mod types;

pub use manager::*;
pub use sys::*;
pub use types::*;
