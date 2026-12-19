//! Caller-attached custom web `<video>` source helpers (`Player::web_custom`).
//!
//! `CustomSourceSlot` is generic over the attach callback so cross-platform unit tests verify
//! single-shot consumption, `Closed` non-fallback, and uninvoked-callback drop without
//! `wasm-bindgen`.

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use std::cell::Cell;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use std::rc::Rc;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use wasm_bindgen::JsValue;

/// One-shot teardown callback returned by a `Player::web_custom` attach closure (for example to
/// call `hls.destroy()` or release an external `MediaSource`).
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) type CustomCleanup = Box<dyn FnOnce()>;

/// One-shot attach callback invoked with the detached `HTMLVideoElement` before `src` is set.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) type CustomAttach = Box<dyn FnOnce(JsValue) -> Option<CustomCleanup>>;

/// Deferred `Player::web_custom` attach invocation captured while `DomMediaHost` creates the
/// element and run immediately after `Shared::native` and `Shared::ctl` locks are released.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) struct PendingAttach {
    pub(super) attach: CustomAttach,
    pub(super) element: JsValue,
    pub(super) play_gen: Rc<Cell<u64>>,
}

/// Lifecycle slot for a caller-attached custom web `<video>` source (`Player::web_custom`).
pub(super) enum CustomSourceSlot<A> {
    /// Regular URL, file, in-memory byte-stream, or live `MediaStream` player.
    None,
    /// Custom source waiting for lazy `<video>` creation.
    Pending(A),
    /// Attach callback has been claimed for the active `<video>` element.
    Attached,
    /// Custom source released after failure, element creation error, or drop; keeps the player
    /// identified as custom so it never falls back to `media.set_src(...)`.
    Closed,
}

impl<A> Default for CustomSourceSlot<A> {
    fn default() -> Self {
        Self::None
    }
}

impl<A> CustomSourceSlot<A> {
    pub(super) fn is_custom(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// Takes the one-shot attach callback and moves to `Attached`, returning `None` if already
    /// attached, closed, or not a custom source.
    pub(super) fn take_attach(&mut self) -> Option<A> {
        if matches!(self, Self::Pending(_)) {
            if let Self::Pending(attach) = std::mem::replace(self, Self::Attached) {
                return Some(attach);
            }
        }
        None
    }

    /// Moves any custom slot to `Closed`, dropping any uninvoked attach callback.
    pub(super) fn close(&mut self) {
        if !matches!(self, Self::None) {
            *self = Self::Closed;
        }
    }
}
