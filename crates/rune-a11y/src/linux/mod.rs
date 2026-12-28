//! Native Linux/Unix AT-SPI2 D-Bus accessibility bridge built directly on [`crate::A11yTree`],
//! [`crate::long_text`], and `rune-dbus`.

#![forbid(unsafe_code)]

mod adapter;
mod bus;
mod collection;
mod context;
mod handler;
mod hypertext;
mod interfaces;
mod node;
mod node_text;
mod table;
mod wire;
mod wrapper;

#[cfg(test)]
mod adapter_tests;
#[cfg(test)]
mod collection_tests;
#[cfg(test)]
mod editable_text_tests;
#[cfg(test)]
mod hypertext_tests;
#[cfg(test)]
mod long_text_tests;
#[cfg(test)]
mod mark_tests;
#[cfg(test)]
mod node_tests;
#[cfg(test)]
mod shortcut_tests;
#[cfg(test)]
mod table_tests;

pub use adapter::{Adapter, PendingMessages};
pub use context::set_application_name;