//! Queued [`Tx::capture_subtree`] requests, validation, completion, cancellation, headless CPU
//! fulfillment, and `Runtime::capture_subtree_pixels`.
//!
//! Host-typed `CpuPainter::capture_subtree`, `Renderer::capture_subtree_pixels`, and GPU
//! readback submission/failure live in [`crate::render::runtime_hooks`] and
//! `crate::render::offscreen`.

use super::*;
use crate::el::{
    DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, SubtreeCaptureFn, SubtreeCaptureOptions,
    SubtreeCaptureRequest, SubtreeCaptureTarget,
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
    pending_detached: Vec<(u64, Box<El>, (f32, f32), SubtreeCaptureOptions)>,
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
        let Some((target, options, cb)) = request.take() else { return };
        let sc = &mut self.host.subtree_captures;
        sc.next_id += 1;
        let id = sc.next_id;
        sc.callbacks.push((id, cb));
        match target {
            SubtreeCaptureTarget::Key(key) => sc.pending.push((id, key, options)),
            SubtreeCaptureTarget::Detached { root, size } => {
                sc.pending_detached.push((id, root, size, options.unwrap_or_default()));
            }
        }
    }

    /// Whether any [`Tx::capture_subtree`] or [`Tx::capture_el`] request is waiting to be
    /// captured after this frame.
    #[inline]
    #[doc(hidden)] pub fn has_pending_subtree_captures(&self) -> bool {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        (cfg!(feature = "hot") || crate::el::used::subtree_capture_used())
            && (!self.host.subtree_captures.pending.is_empty()
                || !self.host.subtree_captures.pending_detached.is_empty())
    }

    /// Takes all pending `(id, key, options)` capture requests for a live host to execute.
    #[doc(hidden)] pub fn take_subtree_captures(&mut self) -> Vec<(u64, String, Option<SubtreeCaptureOptions>)> {
        std::mem::take(&mut self.host.subtree_captures.pending)
    }

    /// Takes all pending detached `(id, root, size, options)` [`Tx::capture_el`] requests for a
    /// live host to execute.
    #[doc(hidden)] pub fn take_detached_captures(&mut self) -> Vec<(u64, Box<El>, (f32, f32), SubtreeCaptureOptions)> {
        std::mem::take(&mut self.host.subtree_captures.pending_detached)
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
        let detached = self.take_detached_captures();
        let mut prepared = Vec::with_capacity(requests.len() + detached.len());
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
        for (id, root, size, opts) in detached {
            let res = self.prepare_detached_capture(*root, size, opts).and_then(|cap| {
                let (w, h) = cap.size;
                let max_bytes = opts.max_bytes.min(rune_paint::MAX_SUBTREE_CAPTURE_BYTES);
                if w > max_dim || h > max_dim {
                    let _ = rune_paint::plan_capture_tiles(w, h, max_dim, max_bytes)?;
                }
                Ok((cap, max_bytes, true))
            });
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
            || (self.host.subtree_captures.pending.is_empty()
                && self.host.subtree_captures.pending_detached.is_empty())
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
        let detached = self.take_detached_captures();
        for (id, root, size, opts) in detached {
            let result = self.capture_el_pixels_with_core(*root, size, opts);
            self.resolve_subtree_capture(id, result);
        }
    }

    /// Cancels all pending unstarted capture requests with `reason` (e.g. device loss or host
    /// teardown). Returns `true` if at least one request was cancelled.
    #[doc(hidden)] pub fn cancel_pending_subtree_captures(&mut self, reason: &str) -> bool {
        let pending = self.take_subtree_captures();
        let detached = self.take_detached_captures();
        let had_any = !pending.is_empty() || !detached.is_empty();
        for (id, _, _) in pending {
            self.resolve_subtree_capture(id, Err(reason.to_owned()));
        }
        for (id, _, _, _) in detached {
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

    /// Lays out and paints a detached [`El`] tree at logical `size` into an isolated
    /// [`SubtreeCapture`] over a transparent background, borrowing this runtime's `TextSystem`
    /// (registered fonts and glyph atlas) and `ImageAtlas` without disturbing the live tree or
    /// clearing the live window's shown-image set.
    #[doc(hidden)] pub fn prepare_detached_capture(
        &mut self,
        root: El,
        size: (f32, f32),
        options: SubtreeCaptureOptions,
    ) -> Result<SubtreeCapture, String> {
        let (w, h) = size;
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Err(format!("capture size must be finite and positive, got ({w}, {h})"));
        }
        let scale = options.scale.unwrap_or(self.env.scale);
        if !scale.is_finite() || scale <= 0.0 {
            return Err(format!("capture scale must be finite and positive, got {scale}"));
        }
        if options.rect.is_none() {
            let (pw, ph) = ((w * scale).round(), (h * scale).round());
            if !pw.is_finite() || !ph.is_finite() || pw < 1.0 || ph < 1.0 || pw > u32::MAX as f32 || ph > u32::MAX as f32 {
                return Err(format!("capture pixel size is out of range ({pw}x{ph})"));
            }
            let max_bytes = options.max_bytes.min(rune_paint::MAX_SUBTREE_CAPTURE_BYTES);
            if rune_paint::checked_capture_bytes(pw as u32, ph as u32, max_bytes).is_none() {
                return Err(format!("capture ({}x{}) exceeds max_bytes budget ({max_bytes})", pw as u32, ph as u32));
            }
        }
        self.run_detached_capture(root, (w, h), scale, false, options)
    }

    /// Lays out and paints a detached [`El`] tree for [`DragImage::el`](crate::DragImage::el) into
    /// an isolated [`SubtreeCapture`] over a transparent background, bounded to `max_dim` device
    /// pixels per side.
    ///
    /// When `explicit_size` is `Some((w, h))`, `root` is laid out inside that logical box (capped
    /// to `max_dim`). When `None`, percentage root dimensions resolve against `source_size`, auto
    /// width is capped to the window width, and `root` shrinks to its intrinsic size. Returns
    /// `Err` when the laid-out size is zero.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn prepare_detached_drag_capture(
        &mut self,
        mut root: El,
        explicit_size: Option<(f32, f32)>,
        source_size: [f32; 2],
        scale: f32,
        max_dim: u32,
    ) -> Result<SubtreeCapture, String> {
        if !scale.is_finite() || scale <= 0.0 {
            return Err(format!("capture scale must be finite and positive, got {scale}"));
        }
        let max_dim = max_dim.max(1);
        let max_pt = (max_dim as f32 - 0.5).max(1.0) / scale;
        let opts = SubtreeCaptureOptions::new().scale(scale);
        let capture = if let Some((w, h)) = explicit_size {
            if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
                return Err(format!("drag image size must be finite and positive, got ({w}, {h})"));
            }
            self.prepare_detached_capture(root, (w.min(max_pt), h.min(max_pt)), opts)?
        } else {
            let resolve_dim = |d: Dimension, src: f32| -> (Dimension, bool) {
                if d.is_auto() {
                    return (d, true);
                }
                if d.maybe_resolve(None).is_some() {
                    return (d, false);
                }
                if src.is_finite() && src > 0.0 && let Some(px) = d.maybe_resolve(Some(src)) {
                    return (length(px), false);
                }
                (auto(), true)
            };
            let sz = root.style.size();
            let (w_dim, w_auto) = resolve_dim(sz.width, source_size[0]);
            let (h_dim, _) = resolve_dim(sz.height, source_size[1]);
            root.style.set_size(Size { width: w_dim, height: h_dim });
            let canvas_w = if w_auto && self.viewport.0.is_finite() && self.viewport.0 > 0.0 {
                self.viewport.0.min(max_pt)
            } else {
                max_pt
            };
            self.run_detached_capture(root, (canvas_w, max_pt), scale, true, opts)?
        };
        let (pw, ph) = capture.size;
        if pw == 0 || ph == 0 {
            return Err("drag image element has zero size".into());
        }
        if pw > max_dim || ph > max_dim {
            return Err(too_large_err("drag_image", pw, ph, max_dim));
        }
        Ok(capture)
    }

    fn run_detached_capture(
        &mut self,
        root: El,
        canvas: (f32, f32),
        scale: f32,
        intrinsic: bool,
        options: SubtreeCaptureOptions,
    ) -> Result<SubtreeCapture, String> {
        const DETACHED_ROOT_KEY: &str = "__rune_capture_el_root";
        type Slot = std::cell::Cell<Option<(El, bool, f32, f32)>>;
        fn detached_view(slot: &Slot, _: &mut Cx<Slot>) -> El {
            let (child, intrinsic, max_w, max_h) =
                slot.take().unwrap_or_else(|| (crate::el::el(), false, 0.0, 0.0));
            if intrinsic {
                crate::el::el()
                    .w_full()
                    .h_full()
                    .items_start()
                    .justify_start()
                    .child(
                        crate::el::el()
                            .key(DETACHED_ROOT_KEY)
                            .shrink()
                            .max_w(max_w)
                            .max_h(max_h)
                            .child(child),
                    )
            } else {
                crate::el::el().key(DETACHED_ROOT_KEY).w_full().h_full().child(child)
            }
        }
        struct BorrowGuard<'a> {
            host: &'a mut RuntimeCore,
            scratch: Runtime<Slot>,
            images_swapped: bool,
        }
        impl Drop for BorrowGuard<'_> {
            fn drop(&mut self) {
                if self.images_swapped {
                    std::mem::swap(&mut self.host.images, &mut self.scratch.core_mut().images);
                    self.host.images.end_overlay_frame();
                }
                std::mem::swap(&mut self.host.text, &mut self.scratch.core_mut().text);
            }
        }

        let (w, h) = canvas;
        let mut placeholder = TextSystem::with_config(
            crate::text::FontConfig::new().bundled_fonts(false).system_fonts(false),
        );
        placeholder.set_respect_user_font_smoothing(false);
        let borrowed_text = std::mem::replace(&mut self.text, placeholder);
        let mut scratch_core = RuntimeCore::new_scratch((w, h), Env::new(self.env.system_dark, scale), borrowed_text);
        scratch_core.set_transparent(true);
        scratch_core.set_srgb_blend(self.paint.srgb_blend);
        scratch_core.set_dither(self.paint.dither);
        scratch_core.reduced_motion = self.reduced_motion;
        scratch_core.commit.defaults = self.commit.defaults.clone();
        let scratch = Runtime::from_core(
            scratch_core,
            std::cell::Cell::new(Some((root, intrinsic, w, h))),
            detached_view,
        );
        let mut guard = BorrowGuard { host: self, scratch, images_swapped: false };
        // Build the scratch frame with its own empty ImageAtlas so `end_frame()` does not clear
        // the live window's shown images; then borrow `host.images` for the isolated capture walk.
        guard.scratch.frame(0.0);
        std::mem::swap(&mut guard.host.images, &mut guard.scratch.core_mut().images);
        guard.images_swapped = true;
        let mut opts = options;
        opts.scale = Some(scale);
        guard.scratch.core_mut().prepare_subtree_capture_with(DETACHED_ROOT_KEY, opts)
    }

    /// Synchronously renders a detached [`El`] tree at logical `size` using `options` via Rune's
    /// CPU painter into straight-alpha sRGB [`Pixels`](crate::Pixels).
    #[doc(hidden)] pub fn capture_el_pixels_with_core(
        &mut self,
        root: El,
        size: (f32, f32),
        options: SubtreeCaptureOptions,
    ) -> Result<crate::Pixels, String> {
        debug_assert!(cfg!(feature = "hot") || crate::el::used::subtree_capture_used());
        let capture = self.prepare_detached_capture(root, size, options)?;
        crate::runtime::host_hooks::paint_prepared_subtree_pixels(
            &capture,
            "detached",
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

    /// Renders a detached [`El`] tree offscreen at logical `size` (`(width, height)` in view
    /// points) and `scale` (device pixels per point) over a transparent background into
    /// straight-alpha sRGB [`Pixels`](crate::Pixels) via Rune's CPU painter, reusing this
    /// runtime's registered fonts, `Env::system_dark`, and blend mode.
    #[inline]
    pub fn capture_el_pixels(&mut self, root: El, size: (f32, f32), scale: f32) -> Result<crate::Pixels, String> {
        crate::el::used::mark_subtree_capture();
        self.core_mut().capture_el_pixels_with_core(root, size, SubtreeCaptureOptions::new().scale(scale))
    }
}
