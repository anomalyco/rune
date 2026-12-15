//! Native macOS `NSAccessibility` bridge built directly on [`crate::A11yTree`] and
//! [`crate::long_text`].

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

mod adapter;
mod context;
mod event;
mod node;
mod roles;
mod table;
mod text_change;

pub use adapter::{Adapter, DeactivatedContext, QueryContext, in_internal_notification};
pub use event::QueuedEvents;
pub use objc2_foundation::{NSArray, NSObject, NSPoint};