//! Native Wayland file drops via `wl_data_device` / `wl_data_offer`.
//!
//! The drag state machine, RFC 2483 URI-list decoder, surface routing table, and bounded pipe-read
//! loop live in `machine` so they compile and run unit tests on every platform; the Wayland wire
//! binding lives in `wire` on desktop Unix targets and is driven via `window::wayland_wake`.

pub(crate) mod app_drag;
pub(crate) mod binding;
pub(crate) mod machine;
pub(crate) mod text;
pub(crate) mod types;
pub(crate) mod uri;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod watch;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wire;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use app_drag::AppDragStep;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use wire::{
    ClipboardHold, DropTarget, begin_app_drag, begin_drag,
    dispatch_pending_clipboard, ensure_clipboard_for_display_ptr, ensure_clipboard_for_event_loop, ensure_clipboard_for_window,
    finish_drop, has_active_drag, has_clipboard, has_pending_wayland_events, has_viewporter,
    hold_clipboard,
    install, needs_wayland_wake, owns_clipboard, pump_clipboard,
    send_clipboard, set_feedback, sync_app_drag, take, take_app_drag, try_write_focused,
};
#[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use wire::{ensure_clipboard_for_display, has_controller, mark_display_dead, shutdown};

#[cfg(test)]
#[path = "drop/tests.rs"]
mod tests;
