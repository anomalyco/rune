//! Native Windows UI Automation (`IUIAutomation`) accessibility bridge.
//!
//! Directly owns COM UIA element providers (`PlatformNode`), text ranges (`PlatformRange`),
//! lifecycle/idle deactivation (`Adapter`), and dynamic live-region notifications
//! (`UiaRaiseNotificationEvent`) on top of [`crate::A11yTree`].

#![allow(unsafe_code)]

mod adapter;
mod changes;
mod com;
mod commit;
mod context;
mod node;
mod patterns;
mod range_recovery;
mod structure;
mod table_scroll;
mod text;
mod document;
mod document_search;
mod embedded;
mod embedded_move;
mod doc_unit;
mod text_move;
mod util;
mod wrapper;

pub use adapter::{Adapter, QueuedEvents};
pub use commit::CommitHandle;
pub use context::PartialScrollOffset;
pub use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

#[cfg(test)]
mod adapter_tests;
#[cfg(test)]
mod nvda_tests;
#[cfg(test)]
mod root_doc_tests;
#[cfg(test)]
mod scroll_tests;
#[cfg(test)]
mod shortcut_tests;
#[cfg(test)]
mod structure_tests;
#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod document_tests;
#[cfg(test)]
mod document_slice2_tests;
#[cfg(test)]
mod embedded_move_tests;
#[cfg(test)]
mod embedded_tests;
#[cfg(test)]
mod mark_tests;
#[cfg(test)]
mod text_tests;