//! Isolated element-subtree pixel capture requests on [`Tx`].

use std::cell::Cell;
use std::rc::Rc;

use crate::Tx;

#[doc(hidden)] pub type SubtreeCaptureFn =
    Box<dyn FnOnce(crate::states::States<'_>, Result<crate::Pixels, String>, &mut Tx)>;

/// A [`Tx::capture_subtree`] request. `Tx` is `Clone`; clones share the callback slot and the
/// runtime takes it once when latching.
#[derive(Clone)]
#[doc(hidden)] pub struct SubtreeCaptureRequest {
    key: String,
    callback: Rc<Cell<Option<SubtreeCaptureFn>>>,
}

impl SubtreeCaptureRequest {
    #[doc(hidden)] pub fn take(self) -> Option<(String, SubtreeCaptureFn)> {
        self.callback.take().map(|cb| (self.key, cb))
    }
}

impl std::fmt::Debug for SubtreeCaptureRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtreeCaptureRequest").field("key", &self.key).finish()
    }
}

impl Tx {
    /// Captures the isolated element subtree named `key` from the next painted frame into
    /// straight-alpha sRGB [`Pixels`](crate::Pixels) at the window's physical scale.
    ///
    /// Only the element named `key` and its descendants are rendered, translated so the
    /// element's top-left sits at `(0, 0)` over a transparent background. Surrounding siblings,
    /// ancestor backgrounds, ancestor clips, and overlapping overlays outside the subtree are
    /// excluded.
    ///
    /// `on_result` runs on a subsequent frame with `Ok(pixels)` once capture finishes
    /// (asynchronously on GPU hosts without blocking the frame loop), or `Err(message)` when
    /// `key` is not mounted, has zero size, or cannot be captured.
    ///
    /// ```
    /// # use rune::{Pixels, Tx};
    /// # struct App { snapshot: Option<Pixels> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_subtree("card", |s: &mut App, result, _| {
    ///     if let Ok(pixels) = result {
    ///         s.snapshot = Some(pixels);
    ///     }
    /// });
    /// # }
    /// ```
    pub fn capture_subtree<S: 'static>(
        &mut self,
        key: impl Into<String>,
        on_result: impl FnOnce(&mut S, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        // Latch before enqueueing so Thin LTO strips subtree readback when unused.
        crate::el::used::mark_subtree_capture();
        let cb: SubtreeCaptureFn = Box::new(move |states, result, tx| {
            if let Some(s) = states.cast::<S>() { on_result(s, result, tx); }
        });
        self.cold_mut().subtree_captures.push(SubtreeCaptureRequest {
            key: key.into(),
            callback: Rc::new(Cell::new(Some(cb))),
        });
    }

    /// [`Self::capture_subtree`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic handlers can capture element subtrees
    /// without naming `S`.
    ///
    /// Call [`StateAccess::cast`](crate::StateAccess::cast) inside `on_result` to skip cleanly if
    /// a playground stage was dropped.
    pub fn capture_subtree_erased(
        &mut self,
        key: impl Into<String>,
        on_result: impl FnOnce(crate::states::StateAccess<'_>, Result<crate::Pixels, String>, &mut Tx) + 'static,
    ) {
        crate::el::used::mark_subtree_capture();
        let cb: SubtreeCaptureFn = Box::new(move |states, result, tx| {
            on_result(crate::states::StateAccess::new(states), result, tx);
        });
        self.cold_mut().subtree_captures.push(SubtreeCaptureRequest {
            key: key.into(),
            callback: Rc::new(Cell::new(Some(cb))),
        });
    }
}
