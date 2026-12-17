//! One-shot presentation callbacks: [`Tx::after_presented`] and
//! [`OverlayHandle::after_presented`](crate::OverlayHandle::after_presented).
//!
//! Callers queue a closure on [`Tx`] (stored cold so `size_of::<Tx>()` does not grow) or on an
//! [`OverlayHandle`](crate::OverlayHandle). Ordinary frames pay nothing: no Wayland
//! `wp_presentation_feedback` object is requested, and identical-frame skipping remains active.
//! Only a frame with at least one queued callback bypasses identical-frame skip and arms platform
//! presentation feedback:
//!
//! - Wayland: `wp_presentation_feedback.presented` (`Presented(Some(at))`), falling back to
//!   `wl_surface.frame` done (`Presented(None)`) on layer-shell surfaces when the compositor does
//!   not advertise `wp_presentation`. If a subsequent `wl_surface.commit` on a still-shown surface
//!   (such as a hit-region update before repaint) supersedes an in-flight feedback and the
//!   compositor sends `discarded`, the callback stays pending and re-arms feedback onto the
//!   superseding commit so `Discarded` only reports hide, close, or surface/GPU loss. When a
//!   batch's last tracked sequence is discarded with no newer feedback armed, the host makes at
//!   most one bounded follow-up commit attempt per batch while the surface stays shown, then
//!   waits quietly for a future real commit if that retry is also discarded.
//! - macOS windows: Metal drawable presentation feedback (`Presented(Some(at))` when displayed),
//!   carrying pending callbacks forward across superseding commits on the same live, shown
//!   surface so a superseded drawable reporting `presentedTime == 0` stays armed for the newer
//!   drawable's scanout timestamp; delivers `Discarded` when hidden, closed, the surface is
//!   replaced, or all in-flight tracked drawables discard, and falls back to the event-loop turn
//!   after present (`Presented(None)`) if the Metal layer cannot be hooked.
//! - Windows windows: DXGI presentation feedback when active, else the event-loop turn after
//!   present (`Presented(None)`).
//! - Other hosts (X11, non-Wayland overlays, CPU renderers, web, headless): next turn after
//!   present (`Presented(None)`).
//!
//! Hiding, closing, or losing the surface or GPU device while a frame is waiting reports
//! [`PresentedOutcome::Discarded`]. Callbacks queued on an already-hidden overlay wait for its
//! next `show()`.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use crate::Tx;

/// Maximum in-flight presentation-callback batches tracked per surface, matching
/// [`crate::frame::presented::MAX_PENDING`].
#[doc(hidden)] pub const MAX_PENDING: usize = 64;

/// Maximum automatic follow-up commit attempts per batch after Wayland discards its last tracked
/// `wp_presentation_feedback` sequence while the surface stays shown.
///
/// Bounded to a single attempt so an idle, occluded, or DPMS-off output never triggers a repeated
/// redraw loop. If the retry commit is also discarded, the batch stays quietly in
/// `WaylandPresentationAwaitingCommit` until a future real commit presents or the surface hides,
/// closes, or loses its GPU device.
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub const MAX_WAYLAND_DISCARD_RETRIES: u8 = 1;

pub use rune_present::timing::presented::PresentedOutcome;

/// Type-erased one-shot callback run on the UI thread when a frame's presentation resolves.
#[doc(hidden)] pub type AfterPresentedFn =
    Box<dyn FnOnce(crate::states::States<'_>, PresentedOutcome, &mut Tx)>;

/// A queued [`Tx::after_presented`] request. `Tx` is `Clone`; clones share the callback slot and
/// the runtime takes it once when latching.
#[derive(Clone)]
#[doc(hidden)] pub struct AfterPresentedRequest {
    callback: Rc<Cell<Option<AfterPresentedFn>>>,
}

impl AfterPresentedRequest {
    #[doc(hidden)] pub fn new(callback: AfterPresentedFn) -> Self {
        Self { callback: Rc::new(Cell::new(Some(callback))) }
    }

    #[doc(hidden)] pub fn take(&self) -> Option<AfterPresentedFn> {
        self.callback.take()
    }
}

impl fmt::Debug for AfterPresentedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AfterPresentedRequest").finish_non_exhaustive()
    }
}

impl Tx {
    /// Runs `on_presented` once on the UI thread after the next frame drawn by this window or
    /// overlay has been shown by the display system.
    ///
    /// On Wayland, uses `wp_presentation_feedback` when the compositor offers it (reporting
    /// [`PresentedOutcome::Presented(Some(at))`](PresentedOutcome::Presented), carrying callbacks
    /// forward across superseding commits while the surface stays shown) and falls back to
    /// `wl_surface.frame` done on layer-shell surfaces (`Presented(None)`). On macOS, uses Metal
    /// drawable presentation feedback (`Presented(Some(at))` when displayed), carrying pending
    /// callbacks forward across superseding commits on the same live, shown surface so a
    /// superseded drawable reporting `presentedTime == 0` waits for the newer drawable's scanout
    /// timestamp; reports [`PresentedOutcome::Discarded`] when the window hides or closes, its
    /// surface is replaced, or all tracked in-flight drawables discard, and falls back to the next
    /// event-loop turn (`Presented(None)`) when the layer cannot be hooked. On Windows, uses DXGI
    /// presentation
    /// feedback when active and the event-loop turn after present (`Presented(None)`) otherwise.
    ///
    /// Frames with no queued callback pay zero cost (no feedback object is requested and
    /// identical-frame skipping stays active). A frame with a queued callback bypasses
    /// identical-frame skipping so `on_presented` always observes a real present.
    ///
    /// If the overlay or window hides, closes, or loses its surface or GPU device while waiting
    /// for the frame to present, `on_presented` receives [`PresentedOutcome::Discarded`]. Queued
    /// on an already-hidden overlay, it waits for the next `show()`.
    ///
    /// ```
    /// # use rune::{PresentedOutcome, Tx};
    /// # struct App { last: Option<PresentedOutcome> }
    /// # fn _notify(tx: &mut Tx) {
    /// tx.after_presented(|s: &mut App, outcome, _| {
    ///     s.last = Some(outcome);
    /// });
    /// # }
    /// ```
    pub fn after_presented<S: 'static>(
        &mut self,
        on_presented: impl FnOnce(&mut S, PresentedOutcome, &mut Tx) + 'static,
    ) {
        let f: AfterPresentedFn = Box::new(move |states, outcome, tx| {
            if let Some(s) = states.cast::<S>() {
                on_presented(s, outcome, tx);
            }
        });
        self.cold_mut().after_presented.push(AfterPresentedRequest::new(f));
    }

    /// [`Self::after_presented`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic handlers can observe frame presentation
    /// without naming `S`.
    ///
    /// Call [`StateAccess::cast`](crate::StateAccess::cast) inside `on_presented` to skip cleanly
    /// if a playground stage was dropped.
    pub fn after_presented_erased(
        &mut self,
        on_presented: impl FnOnce(crate::states::StateAccess<'_>, PresentedOutcome, &mut Tx) + 'static,
    ) {
        let f: AfterPresentedFn = Box::new(move |states, outcome, tx| {
            on_presented(crate::states::StateAccess::new(states), outcome, tx);
        });
        self.cold_mut().after_presented.push(AfterPresentedRequest::new(f));
    }
}
