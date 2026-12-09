pub(crate) mod activation;
pub(crate) mod backdrop;
pub(crate) mod drag_source;
pub(crate) mod drop;
pub(crate) mod flash;
#[cfg(any(test, all(feature = "native-file-dialog", target_os = "linux")))]
pub(crate) mod foreign;
#[cfg(test)]
mod keyboard_repeat_tests;
#[cfg(test)]
mod pinch_gesture_tests;
#[cfg(test)]
mod pointer_warp_tests;
pub(crate) mod output;
pub(crate) mod pipe;
pub(crate) mod pipe_write;
pub(crate) mod pointer;
pub(crate) mod popup;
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
pub(crate) fn drain_queue<S>(queue: &mut wayland_client::EventQueue<S>, state: &mut S) -> bool {
    loop {
        match queue.dispatch_pending(state) {
            Ok(0) => return true,
            Ok(_) | Err(wayland_client::DispatchError::BadMessage { .. }) => {}
            Err(_) => return false,
        }
    }
}

/// True when `conn`'s backend has already recorded a fatal Wayland protocol or socket I/O error
/// (anything other than `WouldBlock`). Reads only the Rust backend mutex and never calls into
/// `libwayland-client`, so it is safe to call even after winit has closed the foreign `wl_display`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn foreign_connection_is_dead(conn: &wayland_client::Connection) -> bool {
    match conn.backend().last_error() {
        Some(wayland_backend::client::WaylandError::Protocol(_)) => true,
        Some(wayland_backend::client::WaylandError::Io(err)) => {
            err.kind() != std::io::ErrorKind::WouldBlock
        }
        None => false,
    }
}

/// Retains one `Arc` handle to a dead foreign `Connection`'s backend so `wayland-backend`'s
/// `ConnectionState::drop` never invokes `wl_proxy_destroy` or `wl_event_queue_destroy` against a
/// `wl_display` that winit may have already freed.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn forget_foreign_connection(conn: &wayland_client::Connection) {
    std::mem::forget(conn.clone());
}
