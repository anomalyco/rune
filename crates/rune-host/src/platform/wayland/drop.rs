//! Native Wayland file drops via `wl_data_device` / `wl_data_offer`.
//!
//! The drag state machine, RFC 2483 URI-list decoder, surface routing table, and bounded pipe-read
//! loop live in `machine` so they compile and run unit tests on every platform; the Wayland wire
//! binding lives in `wire` on desktop Unix targets and is driven via `window::wayland_wake`.

#[doc(hidden)] pub mod app_drag;
#[doc(hidden)] pub mod binding;
#[doc(hidden)] pub mod machine;
#[doc(hidden)] pub mod text;
#[doc(hidden)] pub mod types;
#[doc(hidden)] pub mod uri;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod watch;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wire;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use app_drag::AppDragStep;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use wire::{
    ClipboardHold, DropTarget, ExternalAppDrag, begin_app_drag, begin_drag, begin_drag_with_action,
    can_begin_app_drag, set_drag_image,
    cancel_offer_read,
    dispatch_pending_clipboard, ensure_clipboard_for_display_ptr, ensure_clipboard_for_event_loop, ensure_clipboard_for_window,
    finish_drop, has_active_drag, has_clipboard, has_pending_promised_feedback,
    has_pending_wayland_events, has_viewporter, hold_clipboard,
    install, is_app_drag_hovering_window, needs_wayland_wake, next_feedback_deadline,
    owns_active_app_drag, owns_clipboard, poll_feedback_timeouts,
    pump_clipboard, read_offer,
    send_clipboard, set_feedback, set_interest, sync_app_drag, take, take_app_drag, try_write_focused,
};
#[cfg(all(any(test, feature = "test-hooks"), unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use wire::{ensure_clipboard_for_display, has_controller, mark_display_dead, shutdown};
