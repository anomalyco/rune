//! Native macOS `NSAccessibility` bridge built directly on [`crate::A11yTree`] and
//! [`crate::long_text`].

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

mod adapter;
mod context;
mod event;
mod node;
mod patch;
mod roles;
mod subclass;
mod table;
mod text_change;

pub use adapter::Adapter;
pub use event::QueuedEvents;
pub use objc2_foundation::{NSArray, NSObject, NSPoint};
pub use patch::add_focus_forwarder_to_window_class;
pub use subclass::SubclassingAdapter;