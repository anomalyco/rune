//! Process-wide clipboard entry points that need no handle: the change counter and worker control.

#[cfg(not(target_arch = "wasm32"))]
use super::native;
#[cfg(doc)]
use super::on_changed;

/// The OS clipboard's current change counter, when the platform exposes one without reading
/// the clipboard's contents.
///
/// Returns `Some(n)` on macOS (`NSPasteboard.changeCount`), iOS
/// (`UIPasteboard.generalPasteboard.changeCount`, metadata-only without triggering the iOS 16+
/// paste banner), Windows (`GetClipboardSequenceNumber`), Android (from
/// `OnPrimaryClipChangedListener` once a `RuneView` has initialized), and Linux/BSD while a
/// clipboard watcher ([`on_changed`], `App::on_clipboard_change`,
/// or `WindowSpec::on_clipboard_change`) is active
/// (focused-only on Wayland compositors without `ext_data_control_v1` / `zwlr_data_control_v1`,
/// such as GNOME). Returns `None` on Linux/BSD when no watcher is active, and on web.
///
/// Reading the counter never opens or reads the clipboard's contents and starts no background
/// work. Compare two readings for inequality (`!=`) rather than ordering, as the Windows
/// sequence number is a 32-bit counter that can wrap.
///
/// ```
/// if let Some(rev) = rune_transfer::clipboard::revision() {
///     // Compare against the last seen revision before requesting a read.
///     let _ = rev;
/// }
/// ```
pub fn revision() -> Option<u64> {
    #[cfg(not(target_arch = "wasm32"))]
    { native::revision() }
    #[cfg(target_arch = "wasm32")]
    { None }
}

/// Wipes the secret Rune copied last, if the clipboard still holds it, from outside any handler
/// (the session locking, `platform::win32::session_lock`). Nothing was copied yet: nothing to do.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn clear_secret_now() {
    native::clear_secret_now();
}

/// Called by the shared event-loop exit path, including overlay-only applications.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn shutdown() {
    native::shutdown();
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub fn native_worker_started() -> bool {
    native::worker_started()
}
