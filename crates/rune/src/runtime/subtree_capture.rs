//! Queued [`Tx::capture_subtree`] requests, validation, completion, cancellation, headless CPU
//! fulfillment, and public runtime capture entry points (`Runtime::capture_subtree_pixels`,
//! `CpuPainter::capture_subtree`, and `Renderer::capture_subtree_pixels`).

use super::*;
use crate::el::{SubtreeCaptureFn, SubtreeCaptureRequest};
use crate::render::SubtreeCapture;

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

/// The oversize rejection of a capture, formatted out of line: only a failed capture pays for it.
#[cold]
#[inline(never)]
fn too_large_err(key: &str, w: u32, h: u32, max_dim: u32) -> String {
    format!("element {key:?} ({w}x{h}) exceeds GPU max texture size {max_dim}")
}

impl RuntimeCore {
    /// Marks whether a live host fulfills queued [`Tx::capture_subtree`] requests.
    pub(crate) fn set_subtree_capture_hosted(&mut self, hosted: bool) {
        self.host.subtree_captures.hosted = hosted;
    }

    /// Registers one latched [`Tx::capture_subtree`] request to run after the next painted frame.
    pub(in crate::runtime) fn request_subtree_capture(&mut self, request: SubtreeCaptureRequest) {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        if !cfg!(feature = "hot") && !crate::el::used::subtree_capture_used() {
            return;
        }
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
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        (cfg!(feature = "hot") || crate::el::used::subtree_capture_used())
            && !self.host.subtree_captures.pending.is_empty()
    }

    /// Takes all pending `(id, key)` capture requests for a live host to execute.
    pub(crate) fn take_subtree_captures(&mut self) -> Vec<(u64, String)> {
        std::mem::take(&mut self.host.subtree_captures.pending)
    }

    /// Validates and extracts an isolated [`SubtreeCapture`] for `key`, rejecting targets whose
    /// width or height exceeds `max_dim` device pixels.
    pub(crate) fn prepare_subtree_capture_bounded(
        &mut self,
        key: &str,
        max_dim: u32,
    ) -> Result<SubtreeCapture, String> {
        let capture = self.prepare_subtree_capture(key)?;
        let (w, h) = capture.size;
        let max_dim = max_dim.max(1);
        if w > max_dim || h > max_dim {
            return Err(too_large_err(key, w, h, max_dim));
        }
        Ok(capture)
    }

    /// Takes all pending [`Tx::capture_subtree`] requests, validating and preparing each against
    /// `max_dim` device pixels per side. Requests that fail preparation or exceed `max_dim` are
    /// resolved immediately in the same turn; valid captures are returned paired with their
    /// runtime-owned request IDs.
    ///
    /// Returns `(prepared, resolved_now)`.
    pub(crate) fn prepare_pending_subtree_captures(
        &mut self,
        max_dim: u32,
    ) -> (Vec<(u64, SubtreeCapture)>, bool) {
        let requests = self.take_subtree_captures();
        let mut prepared = Vec::with_capacity(requests.len());
        let mut resolved_now = false;
        for (id, key) in requests {
            match self.prepare_subtree_capture_bounded(&key, max_dim) {
                Ok(capture) => prepared.push((id, capture)),
                Err(err) => {
                    self.resolve_subtree_capture(id, Err(err));
                    resolved_now = true;
                }
            }
        }
        (prepared, resolved_now)
    }

    /// Delivers a completed capture result for `id`, queueing its callback for the next frame.
    pub(crate) fn resolve_subtree_capture(&mut self, id: u64, result: Result<crate::Pixels, String>) {
        self.frame.queue.push(Action::SubtreeCapture(id, result));
    }

    /// Delivers a batch of completed `(id, result)` subtree captures, queueing each callback for
    /// the next frame. Returns `true` if at least one result was delivered.
    pub(crate) fn resolve_subtree_captures(
        &mut self,
        results: impl IntoIterator<Item = (u64, Result<crate::Pixels, String>)>,
    ) -> bool {
        let mut any = false;
        for (id, result) in results {
            self.resolve_subtree_capture(id, result);
            any = true;
        }
        any
    }

    /// Validates pending [`Tx::capture_subtree`] requests against `renderer.max_texture_dim()`
    /// and submits prepared captures to `queue`, cancelling immediately on a lost device and
    /// resolving any same-turn validation or submit failures.
    ///
    /// Returns `true` if at least one request resolved immediately so the host schedules a redraw.
    pub(crate) fn submit_gpu_subtree_captures(
        &mut self,
        queue: &mut crate::render::subtree_readback::SubtreeReadbackQueue,
        gpu: &crate::render::Gpu,
        renderer: &mut crate::render::Renderer,
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> bool {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        if !cfg!(feature = "hot") && !crate::el::used::subtree_capture_used() {
            return false;
        }
        if gpu.is_lost() {
            return self.cancel_pending_subtree_captures("GPU device lost");
        }
        let (prepared, mut resolved) = self.prepare_pending_subtree_captures(renderer.max_texture_dim());
        if !prepared.is_empty() {
            let immediate = queue.submit(gpu, renderer, &mut self.images, &mut self.text.atlas, &prepared, wake);
            resolved |= self.resolve_subtree_captures(immediate);
        }
        resolved
    }

    /// Drains all in-flight captures from `queue` as failed with `reason`, then cancels any
    /// pending unstarted requests with the same `reason`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn fail_gpu_subtree_captures(
        &mut self,
        queue: &mut crate::render::subtree_readback::SubtreeReadbackQueue,
        reason: &str,
    ) {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        if !cfg!(feature = "hot") && !crate::el::used::subtree_capture_used() {
            return;
        }
        let failed = queue.fail_all(reason);
        self.resolve_subtree_captures(failed);
        self.cancel_pending_subtree_captures(reason);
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
        let (_, cb) = self.host.subtree_captures.callbacks.swap_remove(pos);
        cb(app.states(), result, one);
        true
    }

    /// On headless runtimes (no live host attached), fulfills any pending [`Tx::capture_subtree`]
    /// requests on the CPU right after the frame builds so their callbacks fire on the next frame.
    #[inline]
    pub(in crate::runtime) fn fulfill_headless_subtree_captures(&mut self) {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        if (!cfg!(feature = "hot") && !crate::el::used::subtree_capture_used())
            || self.host.subtree_captures.hosted
            || self.host.subtree_captures.pending.is_empty()
        {
            return;
        }
        self.fulfill_headless_subtree_captures_cold();
    }

    #[cold]
    #[inline(never)]
    fn fulfill_headless_subtree_captures_cold(&mut self) {
        let requests = self.take_subtree_captures();
        for (id, key) in requests {
            let result = self.capture_subtree_pixels_core(&key);
            self.resolve_subtree_capture(id, result);
        }
    }

    /// Cancels all pending unstarted capture requests with `reason` (e.g. device loss or host
    /// teardown). Returns `true` if at least one request was cancelled.
    pub(crate) fn cancel_pending_subtree_captures(&mut self, reason: &str) -> bool {
        let pending = self.take_subtree_captures();
        let had_any = !pending.is_empty();
        for (id, _) in pending {
            self.resolve_subtree_capture(id, Err(reason.to_owned()));
        }
        had_any
    }

    /// Synchronously captures the isolated element subtree named `key` into straight-alpha sRGB
    /// [`Pixels`](crate::Pixels) via Rune's CPU painter at this runtime's physical scale.
    pub(crate) fn capture_subtree_pixels_core(&mut self, key: &str) -> Result<crate::Pixels, String> {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        debug_assert!(cfg!(feature = "hot") || crate::el::used::subtree_capture_used());
        let capture = self.prepare_subtree_capture(key)?;
        crate::render::cpu_boot::subtree::paint_prepared_subtree_pixels(
            &capture,
            key,
            &mut self.text.atlas,
            &self.images,
            None,
        )
    }
}

impl crate::render::cpu_boot::CpuPainter {
    /// Captures the isolated element subtree named `key` from `rt` into straight-alpha sRGB
    /// [`Pixels`](crate::Pixels) at `rt`'s physical scale, with transparent background outside the
    /// element and excluding surrounding siblings, ancestor backgrounds, and overlays.
    ///
    /// Uses this painter's worker pool without disturbing its retained window buffer or tile cache.
    pub fn capture_subtree<S: 'static>(
        &mut self,
        rt: &mut crate::Runtime<S>,
        key: &str,
    ) -> Result<crate::Pixels, String> {
        crate::el::used::mark_subtree_capture();
        self.capture_subtree_core(rt.core_mut(), key)
    }

    pub(crate) fn capture_subtree_core(
        &mut self,
        rt: &mut RuntimeCore,
        key: &str,
    ) -> Result<crate::Pixels, String> {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        debug_assert!(cfg!(feature = "hot") || crate::el::used::subtree_capture_used());
        let capture = rt.prepare_subtree_capture(key)?;
        self.capture_prepared_subtree(&capture, key, &mut rt.text.atlas, &rt.images)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl crate::render::Renderer {
    /// Synchronously captures the isolated element subtree named `key` from `rt` on the GPU into
    /// straight-alpha sRGB [`Pixels`](crate::Pixels) at `rt`'s physical scale.
    ///
    /// Supports all GPU-only features (layer blur, arbitrary rotation, linear blending). Call
    /// [`Runtime::frame`](crate::Runtime::frame) before capturing. For live windowed apps, prefer
    /// [`Tx::capture_subtree`](crate::Tx::capture_subtree) which reads back asynchronously without
    /// blocking the UI thread.
    pub fn capture_subtree_pixels<S: 'static>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        rt: &mut crate::Runtime<S>,
        key: &str,
    ) -> Result<crate::Pixels, String> {
        crate::el::used::mark_subtree_capture();
        let core = rt.core_mut();
        let capture = core.prepare_subtree_capture_bounded(key, self.max_texture_dim())?;
        self.capture_prepared_subtree_pixels(
            device,
            queue,
            &mut core.images,
            &mut core.text.atlas,
            &capture,
        )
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
        crate::el::used::mark_subtree_capture();
        self.core_mut().capture_subtree_pixels_core(key)
    }
}
