pub(crate) mod activation;
pub(crate) mod backdrop;
pub(crate) mod drag_source;
pub(crate) mod drop;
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
