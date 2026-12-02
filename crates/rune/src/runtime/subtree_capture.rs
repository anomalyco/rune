//! Queued [`Tx::capture_subtree`] requests, headless CPU fulfillment, and [`Runtime::capture_subtree_pixels`].

use super::*;
use crate::el::{SubtreeCaptureFn, SubtreeCaptureRequest};

/// Pending isolated element-subtree capture requests and callbacks owned by [`HostState`].
#[derive(Default)]
pub(crate) struct SubtreeCaptures {
    /// True when a live host (window, overlay, or web) owns fulfilling pending requests after
    /// each drawn frame; false on headless [`Runtime`]s so [`RuntimeCore::frame`] fulfills them
    /// automatically on the CPU.
    hosted: bool,
    next_id: u64,
    pending: Vec<(u64, String)>,
    callbacks: Vec<(u64, SubtreeCaptureFn)>,
}

impl RuntimeCore {
    /// Marks whether a live host fulfills queued [`Tx::capture_subtree`] requests.
    pub(crate) fn set_subtree_capture_hosted(&mut self, hosted: bool) {
        self.host.subtree_captures.hosted = hosted;
    }

    /// Registers one latched [`Tx::capture_subtree`] request to run after the next painted frame.
    pub(in crate::runtime) fn request_subtree_capture(&mut self, request: SubtreeCaptureRequest) {
        let Some((key, cb)) = request.take() else { return };
        let sc = &mut self.host.subtree_captures;
        sc.next_id += 1;
        let id = sc.next_id;
        sc.callbacks.push((id, cb));
        sc.pending.push((id, key));
    }

    /// Whether any [`Tx::capture_subtree`] request is waiting to be captured after this frame.
    #[inline]
    pub(crate) fn has_pending_subtree_captures(&self) -> bool {
        !self.host.subtree_captures.pending.is_empty()
    }

    /// Takes all pending `(id, key)` capture requests for a live host to execute.
    pub(crate) fn take_subtree_captures(&mut self) -> Vec<(u64, String)> {
        std::mem::take(&mut self.host.subtree_captures.pending)
    }

    /// Delivers a completed capture result for `id`, queueing its callback for the next frame.
    pub(crate) fn resolve_subtree_capture(&mut self, id: u64, result: Result<crate::Pixels, String>) {
        self.frame.queue.push(Action::SubtreeCapture(id, result));
    }

    /// Runs the stored callback for `Action::SubtreeCapture`.
    pub(in crate::runtime) fn run_subtree_capture(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        result: Result<crate::Pixels, String>,
        one: &mut Tx,
    ) -> bool {
        let Some(pos) = self.host.subtree_captures.callbacks.iter().position(|(cid, _)| *cid == id) else {
            return false;
        };
        let (_, cb) = self.host.subtree_captures.callbacks.remove(pos);
        cb(app.states(), result, one);
        true
    }

    /// On headless runtimes (no live host attached), fulfills any pending [`Tx::capture_subtree`]
    /// requests on the CPU right after the frame builds so their callbacks fire on the next frame.
    pub(in crate::runtime) fn fulfill_headless_subtree_captures(&mut self) {
        if self.host.subtree_captures.hosted || self.host.subtree_captures.pending.is_empty() {
            return;
        }
        let requests = self.take_subtree_captures();
        for (id, key) in requests {
            let result = self.capture_subtree_pixels_core(&key);
            self.resolve_subtree_capture(id, result);
        }
    }

    /// Cancels all pending unstarted capture requests with `reason` (e.g. host teardown).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn cancel_pending_subtree_captures(&mut self, reason: &str) {
        let pending = self.take_subtree_captures();
        for (id, _) in pending {
            self.resolve_subtree_capture(id, Err(reason.to_owned()));
        }
    }

    /// Synchronously captures the isolated element subtree named `key` into straight-alpha sRGB
    /// [`Pixels`](crate::Pixels) via Rune's CPU painter at this runtime's physical scale.
    pub(crate) fn capture_subtree_pixels_core(&mut self, key: &str) -> Result<crate::Pixels, String> {
        crate::render::cpu_boot::subtree::paint_subtree_pixels(self, key, None)
    }
}

impl<S: 'static> Runtime<S> {
    /// Captures the isolated element subtree named `key` from the last built frame into
    /// straight-alpha sRGB [`Pixels`](crate::Pixels) at this runtime's physical scale.
    ///
    /// Only the element named `key` and its descendants are rendered, translated so the
    /// element's top-left sits at `(0, 0)` over a transparent background. Surrounding siblings,
    /// ancestor backgrounds, ancestor clips, and overlapping overlays outside the subtree are
    /// excluded.
    ///
    /// Returns `Err` if no frame has been built yet, `key` is not mounted, has zero physical
    /// size, or requires non-CPU-rasterizable features (such as Slug outline text).
    ///
    /// ```
    /// use rune::{Color, Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_, _| {
    ///         el().w_full().h_full().fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }).child(
    ///             el().key("card").size(40.0, 20.0).fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }),
    ///         )
    ///     },
    ///     (100.0, 100.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let pixels = rt.capture_subtree_pixels("card").unwrap();
    /// assert_eq!(pixels.size(), (40, 20));
    /// ```
    #[inline(always)]
    pub fn capture_subtree_pixels(&mut self, key: &str) -> Result<crate::Pixels, String> {
        self.core_mut().capture_subtree_pixels_core(key)
    }
}
