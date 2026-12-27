//! Process-wide clipboard entry points that need no handle: the change counter and worker control.

use std::sync::Mutex;
use std::time::Duration;

use super::lock;
#[cfg(not(target_arch = "wasm32"))]
use super::native;
#[cfg(doc)]
use super::on_changed;

/// Default deadline for handing an owned non-secret X11 `CLIPBOARD` offer to `CLIPBOARD_MANAGER`
/// via `SAVE_TARGETS` during shutdown (200 ms).
pub const DEFAULT_HANDOFF_TIMEOUT: Duration = Duration::from_millis(200);

/// Upper bound applied to `Instant` arithmetic and channel/thread waits so callers passing
/// `Duration::MAX` never overflow monotonic clocks.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const MAX_HANDOFF_WAIT: Duration = Duration::from_secs(3600);

static HANDOFF_TIMEOUT: Mutex<Duration> = Mutex::new(DEFAULT_HANDOFF_TIMEOUT);

/// Outcome of handing an owned non-secret X11 `CLIPBOARD` offer to `CLIPBOARD_MANAGER` via
/// `SAVE_TARGETS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClipboardHandoffOutcome {
    /// The clipboard manager acknowledged `SAVE_TARGETS` before the deadline.
    Saved,
    /// The deadline elapsed before the clipboard manager replied.
    TimedOut,
    /// The clipboard manager rejected `SAVE_TARGETS` (`property == None`) or sending the request
    /// failed.
    Rejected,
    /// No client currently owns the X11 `CLIPBOARD_MANAGER` selection.
    NoManager,
    /// Nothing to hand off: `timeout` was zero, no non-secret `CLIPBOARD` offer is owned, the
    /// current offer was already saved, or the active backend is not X11.
    Skipped,
}

/// Sets the process-wide deadline for the automatic X11 `CLIPBOARD_MANAGER` (`SAVE_TARGETS`)
/// handoff on shutdown.
///
/// Defaults to [`DEFAULT_HANDOFF_TIMEOUT`] (200 ms). Passing `Duration::ZERO` skips the handoff
/// without waiting. Ignored by non-X11 backends and on the web.
pub fn set_handoff_timeout(timeout: Duration) {
    *lock(&HANDOFF_TIMEOUT) = timeout;
}

/// Returns the configured process-wide deadline for the automatic X11 `CLIPBOARD_MANAGER`
/// (`SAVE_TARGETS`) handoff on shutdown.
pub fn handoff_timeout() -> Duration {
    *lock(&HANDOFF_TIMEOUT)
}

/// Clamps a caller-supplied handoff timeout to a safe finite duration for `Instant` deadlines and
/// thread/channel waits.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn clamp_handoff_timeout(timeout: Duration) -> Duration {
    timeout.min(MAX_HANDOFF_WAIT)
}

/// Worker shutdown join bound, growing past the default 250 ms only when the configured X11
/// handoff timeout exceeds [`DEFAULT_HANDOFF_TIMEOUT`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn shutdown_join_bound() -> Duration {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    {
        let t = clamp_handoff_timeout(handoff_timeout());
        if t > DEFAULT_HANDOFF_TIMEOUT {
            return t.saturating_add(Duration::from_millis(150));
        }
    }
    Duration::from_millis(250)
}

/// Hands the currently owned non-secret X11 `CLIPBOARD` offer to `CLIPBOARD_MANAGER` via
/// `SAVE_TARGETS`, waiting at most `timeout` and returning the [`ClipboardHandoffOutcome`].
///
/// Secret offers and `PRIMARY` are never handed off. Passing `Duration::ZERO` returns
/// [`ClipboardHandoffOutcome::Skipped`] immediately without waiting. Once an explicit handoff is
/// attempted for the current offer, later automatic shutdown skips repeating it unless a newer
/// offer is written. Never spawns the clipboard worker if it is not already running, and returns
/// `Skipped` on non-X11 backends and on the web.
pub fn save_targets(timeout: Duration) -> ClipboardHandoffOutcome {
    if timeout.is_zero() {
        return ClipboardHandoffOutcome::Skipped;
    }
    #[cfg(not(target_arch = "wasm32"))]
    { native::save_targets(timeout) }
    #[cfg(target_arch = "wasm32")]
    { ClipboardHandoffOutcome::Skipped }
}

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
