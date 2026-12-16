//! Minimal `AppKit` ABI types, constants, extern string globals, foreign
//! declarations, and [`Retained`](crate::Retained) Objective-C wrappers.
//!
//! Enabled on macOS only by the `app-kit` Cargo feature, which links Apple's
//! `AppKit` framework. Cross-framework methods referencing `Foundation`,
//! `CoreGraphics`, `QuartzCore`, or `CoreText` types are gated on their
//! respective peer features (`foundation`, `core-graphics`, `quartz-core`,
//! `core-text`) so every feature subset compiles independently.
//!
//! Unless Apple documents an AppKit API as thread-safe (for example
//! [`NSRunningApplication`], [`NSWorkspace`], [`NSColor`], [`NSImage`], and
//! [`NSPasteboard`]), AppKit UI classes and methods must be invoked on the
//! macOS main thread. Callers can also send arbitrary selectors directly via
//! [`crate::msg_send!`] using borrowed references to any wrapper type.

mod animation;
mod app;
mod color;
mod consts;
mod controls;
mod cursor;
mod dialogs;
mod enums;
mod event;
mod flags;
mod image;
mod menu;
mod pasteboard;
mod print;
mod spell;
mod statics;
mod statics_a11y;
mod sys;
mod system;
mod types;
mod view;
mod window;
mod window_ops;

pub use consts::*;
pub use enums::*;
pub use flags::*;
pub use statics::*;
pub use statics_a11y::*;
pub use sys::*;
pub use types::*;
