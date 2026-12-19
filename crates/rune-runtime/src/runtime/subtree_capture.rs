//! Queued [`Tx::capture_subtree`] requests, validation, completion, cancellation, headless CPU
//! fulfillment, and `Runtime::capture_subtree_pixels`.
//!
//! Host-typed `CpuPainter::capture_subtree`, `Renderer::capture_subtree_pixels`, and GPU
//! readback submission/failure live in [`crate::render::runtime_hooks`] and
//! `crate::render::offscreen`.

use super::*;
use crate::el::{
    DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, SubtreeCaptureFn, SubtreeCaptureOptions,
    SubtreeCaptureRequest,
};
use crate::render::SubtreeCapture;

const _: () = assert!(DEFAULT_SUBTREE_CAPTURE_MAX_BYTES == rune_paint::MAX_SUBTREE_CAPTURE_BYTES);

/// Pending isolated element-subtree capture requests and callbacks owned by [`HostState`].
#[derive(Default)]
#[doc(hidden)] pub struct SubtreeCaptures {
    /// True when a live host (window, overlay, or web) owns fulfilling pending requests after
    /// each drawn frame; false on headless [`Runtime`]s so [`RuntimeCore::frame`] fulfills them
    /// automatically on the CPU.
    hosted: bool,
    next_id: u64,
    pending: Vec<(u64, String, Option<SubtreeCaptureOptions>)>,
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
    #[doc(hidden)] pub fn set_subtree_capture_hosted(&mut self, hosted: bool) {
        self.host.subtree_captures.hosted = hosted;
    }

    /// Registers one latched [`Tx::capture_subtree`] request to run after the next painted frame.
    #[doc(hidden)] pub fn request_subtree_capture(&mut self, request: SubtreeCaptureRequest) {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        if !cfg!(feature = "hot") && !crate::el::used::subtree_capture_used() {
            return;
        }
        let Some((key, options, cb)) = request.take() else { return };
        let sc = &mut self.host.subtree_captures;
        sc.next_id += 1;
        let id = sc.next_id;
        sc.callbacks.push((id, cb));
        sc.pending.push((id, key, options));
    }

    /// Whether any [`Tx::capture_subtree`] request is waiting to be captured after this frame.
    #[inline]
    #[doc(hidden)] pub fn has_pending_subtree_captures(&self) -> bool {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        (cfg!(feature = "hot") || crate::el::used::subtree_capture_used())
            && !self.host.subtree_captures.pending.is_empty()
    }

    /// Takes all pending `(id, key, options)` capture requests for a live host to execute.
    #[doc(hidden)] pub fn take_subtree_captures(&mut self) -> Vec<(u64, String, Option<SubtreeCaptureOptions>)> {
        std::mem::take(&mut self.host.subtree_captures.pending)
    }

    /// Validates and extracts an isolated [`SubtreeCapture`] for `key`, rejecting targets whose
    /// width or height exceeds `max_dim` device pixels.
    #[doc(hidden)] pub fn prepare_subtree_capture_bounded(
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
    #[doc(hidden)] pub fn prepare_pending_subtree_captures(
        &mut self,
        max_dim: u32,
    ) -> (Vec<(u64, SubtreeCapture)>, bool) {
        let (prepared, resolved_now) = self.prepare_pending_subtree_captures_with(max_dim);
        (prepared.into_iter().map(|(id, cap, _, _)| (id, cap)).collect(), resolved_now)
    }

    /// Takes all pending subtree capture requests, validating legacy `capture_subtree` requests
    /// strictly against `max_dim` (single texture) and `capture_subtree_with` requests against
    /// their configured `max_bytes` and tile-count budget (`allow_tiling = true`).
    ///
    /// Returns `(prepared, resolved_now)`, where each prepared tuple is
    /// `(id, capture, max_bytes, allow_tiling)`.
    #[doc(hidden)] pub fn prepare_pending_subtree_captures_with(
        &mut self,
        max_dim: u32,
    ) -> (Vec<(u64, SubtreeCapture, u64, bool)>, bool) {
        let requests = self.take_subtree_captures();
        let mut prepared = Vec::with_capacity(requests.len());
        let mut resolved_now = false;
        let max_dim = max_dim.max(1);
        for (id, key, options) in requests {
            let res = match options {
                None => self
                    .prepare_subtree_capture_bounded(&key, max_dim)
                    .map(|cap| (cap, rune_paint::MAX_SUBTREE_CAPTURE_BYTES, false)),
                Some(opts) => self.prepare_subtree_capture_with(&key, opts).and_then(|cap| {
                    let (w, h) = cap.size;
                    let max_bytes = opts.max_bytes.min(rune_paint::MAX_SUBTREE_CAPTURE_BYTES);
                    if w > max_dim || h > max_dim {
                        let _ = rune_paint::plan_capture_tiles(w, h, max_dim, max_bytes)?;
                    }
                    Ok((cap, max_bytes, true))
                }),
            };
            match res {
                Ok((capture, max_bytes, allow_tiling)) => {
                    prepared.push((id, capture, max_bytes, allow_tiling));
                }
                Err(err) => {
                    self.resolve_subtree_capture(id, Err(err));
                    resolved_now = true;
                }
            }
        }
        (prepared, resolved_now)
    }

    /// Delivers a completed capture result for `id`, queueing its callback for the next frame.
    #[doc(hidden)] pub fn resolve_subtree_capture(&mut self, id: u64, result: Result<crate::Pixels, String>) {
        self.frame.queue.push(Action::SubtreeCapture(id, result));
    }

    /// Delivers a batch of completed `(id, result)` subtree captures, queueing each callback for
    /// the next frame. Returns `true` if at least one result was delivered.
    #[doc(hidden)] pub fn resolve_subtree_captures(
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

    /// Runs the stored callback for `Action::SubtreeCapture`.
    #[doc(hidden)] pub fn run_subtree_capture(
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
    #[doc(hidden)] pub fn fulfill_headless_subtree_captures(&mut self) {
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
        for (id, key, options) in requests {
            let result = match options {
                Some(opts) => self.capture_subtree_pixels_with_core(&key, opts),
                None => self.capture_subtree_pixels_core(&key),
            };
            self.resolve_subtree_capture(id, result);
        }
    }

    /// Cancels all pending unstarted capture requests with `reason` (e.g. device loss or host
    /// teardown). Returns `true` if at least one request was cancelled.
    #[doc(hidden)] pub fn cancel_pending_subtree_captures(&mut self, reason: &str) -> bool {
        let pending = self.take_subtree_captures();
        let had_any = !pending.is_empty();
        for (id, _, _) in pending {
            self.resolve_subtree_capture(id, Err(reason.to_owned()));
        }
        had_any
    }

    /// Synchronously captures the isolated element subtree named `key` into straight-alpha sRGB
    /// [`Pixels`](crate::Pixels) via Rune's CPU painter at this runtime's physical scale.
    #[doc(hidden)] pub fn capture_subtree_pixels_core(&mut self, key: &str) -> Result<crate::Pixels, String> {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        debug_assert!(cfg!(feature = "hot") || crate::el::used::subtree_capture_used());
        let capture = self.prepare_subtree_capture(key)?;
        crate::runtime::host_hooks::paint_prepared_subtree_pixels(
            &capture,
            key,
            &mut self.text.atlas,
            &self.images,
        )
    }

    /// Synchronously captures the isolated element subtree named `key` using `options` via Rune's
    /// CPU painter.
    #[doc(hidden)] pub fn capture_subtree_pixels_with_core(
        &mut self,
        key: &str,
        options: SubtreeCaptureOptions,
    ) -> Result<crate::Pixels, String> {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        debug_assert!(cfg!(feature = "hot") || crate::el::used::subtree_capture_used());
        let capture = self.prepare_subtree_capture_with(key, options)?;
        crate::runtime::host_hooks::paint_prepared_subtree_pixels(
            &capture,
            key,
            &mut self.text.atlas,
            &self.images,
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
