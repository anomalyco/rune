//! Native Wayland file drops via `wl_data_device` / `wl_data_offer`.
//!
//! The drag state machine, RFC 2483 URI-list decoder, surface routing table, and bounded pipe-read
//! loop live in `machine` so they compile and run unit tests on every platform; the Wayland wire
//! binding and reader thread live in `wire` on desktop Unix targets.

pub(crate) mod binding;
pub(crate) mod machine;
pub(crate) mod text;
pub(crate) mod uri;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod watch;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wire;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use wire::{
    ClipboardCmd, ClipboardHold, DropTarget, begin_drag, finish_drop, has_active_drag, has_clipboard,
    hold_clipboard, install, pump_clipboard, send_clipboard, set_feedback, shutdown, take,
};

#[cfg(test)]
#[path = "drop/tests.rs"]
mod tests;
