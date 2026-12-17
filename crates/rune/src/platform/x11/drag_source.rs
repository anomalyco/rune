//! Native X11 XDND v5 drag-out backend (`XdndAware`, `XdndEnter`, `XdndPosition`,
//! `XdndStatus`, `XdndDrop`, `XdndSelection`, `XdndLeave`, `XdndFinished`).
//!
//! Protocol message encoding, action atom mapping, offer assembly, drag-icon pixel preparation,
//! and the explicit XDND v5 state machine live in cross-platform submodules so every transition
//! runs unit tests on all hosts without an X server. The live `x11rb` wire driver lives in
//! `wire` and is gated behind `#[cfg(x11)]`.

pub(crate) mod icon;
pub(crate) mod machine;
pub(crate) mod protocol;
pub(crate) mod setup;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
mod wire;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
mod x11_ops;

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
pub(crate) use wire::{WindowGuard, begin_drag, pump, shutdown};

#[cfg(test)]
#[path = "drag_source/protocol_tests.rs"]
mod protocol_tests;
#[cfg(test)]
#[path = "drag_source/setup_tests.rs"]
mod setup_tests;
#[cfg(test)]
#[path = "drag_source/tests.rs"]
mod tests;
#[cfg(all(test, unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[path = "drag_source/wire_tests.rs"]
mod wire_tests;
