//! Native Windows UI Automation (`IUIAutomation`) accessibility bridge.
//!
//! Directly owns COM UIA element providers (`PlatformNode`), text ranges (`PlatformRange`),
//! lifecycle/idle deactivation (`Adapter`), and dynamic live-region notifications
//! (`UiaRaiseNotificationEvent`) on top of [`crate::A11yTree`].

#![allow(unsafe_code)]

mod adapter;
mod changes;
mod com;
mod context;
mod node;
mod patterns;
mod table_scroll;
mod text;
mod text_move;
mod util;
mod wrapper;

pub use adapter::{Adapter, QueuedEvents};
pub use context::PartialScrollOffset;
pub use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

#[cfg(test)]
mod adapter_tests;
#[cfg(test)]
mod scroll_tests;
#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod text_tests;