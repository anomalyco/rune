//! Caller-attached custom web `<video>` source helpers (`Player::web_custom`).
//!
//! `CustomSourceSlot` is generic over the attach callback so cross-platform unit tests verify
//! single-shot consumption, `Attaching` reentrancy gating, `Closed` non-fallback, and deferred
//! uninvoked-callback drop without `wasm-bindgen`.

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

/// Deferred `Player::web_custom` callbacks collected while `DomMediaHost` holds player locks,
/// executed or dropped strictly after both `Shared::native` and `Shared::ctl` mutexes release.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
#[derive(Default)]
pub(super) struct DeferredCustomHooks {
    pub(super) pending_attach: Option<PendingAttach>,
    pub(super) pending_cleanups: Vec<CustomCleanup>,
    pub(super) dropped_attaches: Vec<CustomAttach>,
}

/// RAII drop guard that runs `on_drop` unless disarmed, ensuring `CustomSourceSlot::Attaching` is
/// cleared even if a deferred callback unwinds.
pub(super) struct AttachGuard<F: FnOnce()> {
    on_drop: Option<F>,
}

impl<F: FnOnce()> AttachGuard<F> {
    pub(super) fn new(armed: bool, on_drop: F) -> Self {
        Self { on_drop: armed.then_some(on_drop) }
    }

    pub(super) fn disarm(&mut self) {
        self.on_drop = None;
    }
}

impl<F: FnOnce()> Drop for AttachGuard<F> {
    fn drop(&mut self) {
        if let Some(on_drop) = self.on_drop.take() {
            on_drop();
        }
    }
}

/// Lifecycle slot for a caller-attached custom web `<video>` source (`Player::web_custom`).
pub(super) enum CustomSourceSlot<A> {
    /// Regular URL, file, in-memory byte-stream, or live `MediaStream` player.
    None,
    /// Custom source waiting for lazy `<video>` creation.
    Pending(A),
    /// Attach callback has been claimed and is pending or executing outside player locks;
    /// suppresses premature `prime_play` across the initial and any nested `drive`/`pull` turns.
    Attaching,
    /// Attach callback has finished running for the active `<video>` element.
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

    /// Returns `true` while the one-shot attach callback has been claimed and has not yet
    /// finished (or been closed), including across reentrant turns with a fresh host.
    pub(super) fn is_attaching(&self) -> bool {
        matches!(self, Self::Attaching)
    }

    /// Takes the one-shot attach callback and moves to `Attaching`, returning `None` if already
    /// attaching, attached, closed, or not a custom source.
    pub(super) fn take_attach(&mut self) -> Option<A> {
        if matches!(self, Self::Pending(_)) {
            if let Self::Pending(attach) = std::mem::replace(self, Self::Attaching) {
                return Some(attach);
            }
        }
        None
    }

    /// Transitions `Attaching` to `Attached` once the attach callback completes or unwinds.
    /// Leaves `Closed` and all other states unchanged so a reentrant teardown is never undone.
    pub(super) fn finish_attach(&mut self) {
        if matches!(self, Self::Attaching) {
            *self = Self::Attached;
        }
    }

    /// Moves any custom slot to `Closed`, returning any uninvoked attach callback so callers can
    /// drop it strictly after releasing player locks.
    #[must_use]
    pub(super) fn close(&mut self) -> Option<A> {
        if matches!(self, Self::None) {
            return None;
        }
        match std::mem::replace(self, Self::Closed) {
            Self::Pending(attach) => Some(attach),
            Self::None | Self::Attaching | Self::Attached | Self::Closed => None,
        }
    }
}
