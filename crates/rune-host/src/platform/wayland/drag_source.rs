//! Native Wayland `wl_data_source` drag-out backend sharing `platform::wayland::drop`'s
//! per-display `wl_data_device` per `wl_seat` without patching winit.
//!
//! Reuses the shared per-seat serial tracker (`platform::wayland::serial`) and shared
//! non-blocking bounded pipe writer (`platform::wayland::pipe_write`).

#[doc(hidden)] pub mod file_transfer;
#[doc(hidden)] pub mod icon;
#[doc(hidden)] pub mod machine;
#[doc(hidden)] pub mod mime;
#[doc(hidden)] pub mod promised;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wire;

/// Invokes a drag-end callback, catching any panic so an unwinding app callback never aborts or
/// corrupts the Wayland protocol event loop.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn report_done(
    done: Box<dyn FnOnce(rune_transfer::drag_out::DragOutcome)>,
    outcome: rune_transfer::drag_out::DragOutcome,
) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| done(outcome))).is_err() {
        eprintln!("rune: drag end callback panicked");
    }
}
