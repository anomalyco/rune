//! Minimal `Foundation` ABI types, constants, foreign declarations, and
//! [`Retained`](crate::Retained) Objective-C wrappers.
//!
//! Enabled by the `foundation` Cargo feature, which links Apple's `Foundation`
//! framework. [`NSString`] is re-exported from [`crate::cf::NSString`] (the
//! toll-free bridged UTF-8 helper shared with `CoreFoundation`, `QuartzCore`,
//! and `Metal`).

mod archive;
mod collections;
mod errors;
mod items;
mod notifications;
mod object;
mod strings;
mod sys;
mod system;
mod types;
mod url;
mod value;

pub use crate::cf::NSString;
pub use crate::runtime::{CGFloat, NSInteger, NSPoint, NSRange, NSRect, NSSize, NSUInteger};
pub use strings::{NSOrthography, NSTextCheckingResult, NSTextCheckingType, NSTextCheckingTypes};
pub use sys::*;
pub use types::*;
