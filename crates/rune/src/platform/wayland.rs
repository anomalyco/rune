pub(crate) mod activation;
pub(crate) mod appmenu;
pub(crate) mod backdrop;
pub(crate) mod drag_source;
pub(crate) mod drop;
pub(crate) mod flash;
#[cfg(any(test, all(feature = "native-file-dialog", target_os = "linux")))]
pub(crate) mod foreign;
#[cfg(test)]
mod axis_value120_tests;

pub(crate) mod output;
pub(crate) use rune_transfer::pipe;
#[allow(unused_imports)]
pub(crate) use rune_transfer::pipe_write;
pub(crate) mod pointer;
#[cfg(feature = "desktop-shell")]
pub(crate) mod popup;
#[cfg(not(feature = "desktop-shell"))]
pub(crate) mod popup {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[allow(dead_code)]
    pub(crate) mod wire {
        #[inline(always)]
        pub(crate) fn register_display_thread(_display_ptr: usize) {}
        #[inline(always)]
        pub(crate) fn consumes_parent_window_event(
            _window: &winit::window::Window,
            _event: &winit::event::WindowEvent,
        ) -> bool {
            false
        }
        #[inline(always)]
        pub(crate) fn mark_display_dead(_display_ptr: usize) {}
        #[inline(always)]
        pub(crate) fn shutdown() {}
    }
}
pub(crate) mod presentation;
pub(crate) mod primary_selection;
pub(crate) mod serial;
pub(crate) mod teardown;
pub(crate) mod transient;
#[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod wire_test_support;

/// Dispatches all already-queued events on `queue` without reading the display socket, ignoring
/// unknown-opcode `BadMessage`s and returning `false` on a backend error.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use rune_transfer::pipe::drain_queue;

/// True when `conn`'s backend has already recorded a fatal Wayland protocol or socket I/O error
/// (anything other than `WouldBlock`). Reads only the Rust backend mutex and never calls into
/// `libwayland-client`, so it is safe to call even after winit has closed the foreign `wl_display`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn foreign_connection_is_dead(conn: &rune_core::linux_wayland::Connection) -> bool {
    match conn.backend().last_error() {
        Some(rune_core::linux_wayland::backend::WaylandError::Protocol(_)) => true,
        Some(rune_core::linux_wayland::backend::WaylandError::Io(err)) => {
            err.kind() != std::io::ErrorKind::WouldBlock
        }
        None => false,
    }
}

/// Retains one `Arc` handle to a dead foreign `Connection`'s backend so `wayland-backend`'s
/// `ConnectionState::drop` never invokes `wl_proxy_destroy` or `wl_event_queue_destroy` against a
/// `wl_display` that winit may have already freed.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn forget_foreign_connection(conn: &rune_core::linux_wayland::Connection) {
    std::mem::forget(conn.clone());
}
