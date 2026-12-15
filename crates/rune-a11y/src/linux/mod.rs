//! Native Linux/Unix AT-SPI2 D-Bus accessibility bridge built directly on [`crate::A11yTree`],
//! [`crate::long_text`], `zbus 5`, `async-io`, and `futures-lite`.

#![forbid(unsafe_code)]

mod adapter;
mod bus;
mod context;
mod interfaces;
mod node;
mod node_text;
mod table;
mod wire;
mod wrapper;

#[cfg(test)]
mod adapter_tests;
#[cfg(test)]
mod long_text_tests;
#[cfg(test)]
mod node_tests;

pub use adapter::Adapter;