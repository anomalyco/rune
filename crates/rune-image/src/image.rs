//! `Image`: a cheap shared handle on a content-addressed decode, and the `Input` a cache queues
//! for it.

use std::sync::Arc;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
use std::sync::mpsc;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::app_icon;
use crate::decode::{
    decode_resized_with_limits_alive, decode_scaled_with_limits_alive, decode_with_limits_alive,
};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::decode::{has_svg_extension, is_svg};
use crate::freedesktop;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::from_url;
use crate::mips::{ResizeTarget, mip_chain_with_options_alive};
use crate::pixels::Pixels;
use crate::svg::{svg_rgba_with_size, svg_rgba_with_size_and_limits};
use crate::ColorGamut;
use crate::{DecodeFailure, Decoded, DecodedSlot, ImageError, ImageId, ImageLimits, State};

/// A cheap shared handle. Pending images paint nothing until their worker wakes the app.
#[derive(Clone)]
pub struct Image(Arc<State>, Pixels);
impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image").field("id", &self.id()).field("size", &self.size()).finish()
    }
}
impl Image {
    /// A handle on `state`, whose pixels keep it in the cache while drawn.
    pub(crate) fn new(state: Arc<State>) -> Image {
        state.pixels.attach_image_state(Arc::clone(&state.gpu), Arc::downgrade(&state));
        let pixels = state.pixels.clone().keeping(state.clone());
        Image(state, pixels)
    }

    /// The shared static pixel handle, ready to pass to `El::pixels` after decoding. While
    /// any clone of it lives (an element drawing it), the cache hands back this image.
    pub(crate) fn state(&self) -> &Arc<State> { &self.0 }
    pub fn pixels(&self) -> &Pixels {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if !self.0.is_ready() {
            self.0.touch_request_seq();
        }
        &self.1
    }
    /// Returns a derived [`Pixels`] sharing this image's decoded frames and cache lifetime with a
    /// dedicated atlas slot, wake source, and per-view [`AnimationControl`](crate::AnimationControl).
    ///
    /// Multiple views of the same cached `Image` can each attach their own `AnimationControl` (or
    /// keep calling [`Image::pixels`] for zero-overhead autonomous playback) without duplicating
    /// pixel buffers or disturbing one another. Transport calls issued on `control` before async
    /// decode finishes take effect on the first rendered frame.
    pub fn controlled(&self, control: &crate::AnimationControl) -> Pixels {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if !self.0.is_ready() {
            self.0.touch_request_seq();
        }
        self.1.with_animation_control(control)
    }
    pub fn id(&self) -> ImageId { self.0.id }
    pub fn size(&self) -> Option<[u32; 2]> {
        match self.decoded_slot()?.ok()? {
            DecodedSlot::Retained(d) => d.size(),
            DecodedSlot::GpuOnly(h) => Some(h.meta.size),
        }
    }
    /// Intrinsic logical dimensions in CSS pixels `[width, height]`, independent of the decoded
    /// raster resolution.
    ///
    /// For SVG and SVGZ images, this returns the document's resolved `width`/`height`/`viewBox`
    /// size from the SVG tree (preserving non-integer values and unaffected by default 2×
    /// supersampling, the 4096 px raster cap, or a custom [`crate::ImageCache::svg`] /
    /// [`crate::ImageCache::load_scaled`] target size), matching HTML `naturalWidth` / `naturalHeight`.
    /// For raster images, this returns mip 0's decoded dimensions as `[f32; 2]`. Returns `None`
    /// while the image is still decoding or if decoding failed.
    ///
    /// # Example
    /// ```
    /// # #[cfg(feature = "svg")]
    /// # {
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#000"/></svg>"##;
    /// let image = cache.load(&svg[..]);
    /// assert_eq!(image.wait(), Ok([32, 16]));
    /// assert_eq!(image.intrinsic_size(), Some([16.0, 8.0]));
    /// # }
    /// ```
    pub fn intrinsic_size(&self) -> Option<[f32; 2]> {
        match self.decoded_slot()?.ok()? {
            DecodedSlot::Retained(d) => {
                d.intrinsic.or_else(|| d.size().map(|[w, h]| [w as f32, h as f32]))
            }
            DecodedSlot::GpuOnly(h) => {
                Some(h.meta.intrinsic.unwrap_or([h.meta.size[0] as f32, h.meta.size[1] as f32]))
            }
        }
    }
    /// CPU bytes this decoded image currently retains: its materialized mip pixel buffers plus
    /// any kept animation frames.
    ///
    /// For small images up to `256 × 256` pixels, sub-mips are built lazily on first downscaled
    /// draw or `with_mip` access (opaque images retain mip 0 only until `level >= 1`;
    /// translucent images retain mip 0 and straight-alpha mip 1 until `level >= 2`). Larger
    /// images build their full mip pyramid eagerly off-thread.
    ///
    /// Returns `0` while the image is still pending or if decoding failed. Because
    /// [`crate::ImageCache`] deduplicates by content, two handles for the same bytes share one
    /// backing decode, so callers summing a memory budget across handles should count each
    /// [`Image::id`] once.
    ///
    /// # Example
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let img = cache.rgba(4, 4, vec![255u8; 4 * 4 * 4]);
    /// assert_eq!(img.wait(), Ok([4, 4]));
    /// // 4x4 mip 0 = 16 pixels * 4 bytes = 64 bytes (sub-mips build lazily on downscaled draw).
    /// assert_eq!(img.decoded_bytes(), 64);
    /// assert!(img.with_mip(1, |w, h, _| (w, h)) == Some((2, 2)));
    /// // 4x4 + 2x2 + 1x1 mips = 21 pixels * 4 bytes = 84 bytes once sub-mips materialize.
    /// assert_eq!(img.decoded_bytes(), 84);
    /// assert!(!img.is_animated());
    /// ```
    pub fn decoded_bytes(&self) -> usize {
        match self.decoded_slot().and_then(Result::ok) {
            Some(DecodedSlot::Retained(d)) => d.decoded_bytes(),
            Some(DecodedSlot::GpuOnly(h)) => h.decoded_bytes(),
            None => 0,
        }
    }
    /// Returns `true` when this image finished decoding as an animation with more than one
    /// frame.
    ///
    /// Returns `false` while pending, on error, for still images, for single-frame
    /// GIF/WebP/APNG files, for [`crate::ImageCache::load_scaled`] thumbnails, for loads with
    /// [`crate::ImageLimits::with_first_frame_only`] enabled, and for animations that fell back to
    /// their first frame still.
    pub fn is_animated(&self) -> bool {
        match self.decoded_slot().and_then(Result::ok) {
            Some(DecodedSlot::Retained(d)) => d.motion.is_some(),
            Some(DecodedSlot::GpuOnly(_)) | None => false,
        }
    }
    /// Number of frames in this decoded image: `0` while pending or on decode error, `1` for
    /// still images (including single-frame containers, `first_frame_only`, and fallback stills),
    /// and `N >= 2` for multi-frame animations.
    pub fn frame_count(&self) -> usize {
        let Some(Ok(slot)) = self.decoded_slot() else { return 0; };
        match slot {
            DecodedSlot::Retained(d) => match &d.motion {
                Some(motion) => motion.effective_ends().len(),
                None if d.is_non_empty() => 1,
                None => 0,
            },
            DecodedSlot::GpuOnly(h) => usize::from(h.meta.size[0] > 0 && h.meta.size[1] > 0),
        }
    }
    /// Total loop duration in seconds for multi-frame animations, or `None` for stills, pending
    /// images, and decode errors.
    pub fn duration(&self) -> Option<f64> {
        self.frame_ends()?.last().copied()
    }
    /// Cumulative end timestamps in seconds for each frame of a multi-frame animation (frame 0's
    /// end first, total loop duration last), or `None` for stills, pending images, and decode
    /// errors.
    pub fn frame_ends(&self) -> Option<&[f64]> {
        match self.decoded_slot()?.ok()? {
            DecodedSlot::Retained(d) => d.motion.as_deref().map(crate::animated::Motion::effective_ends),
            DecodedSlot::GpuOnly(_) => None,
        }
    }
    /// Colour gamut of the decoded image's stored pixels.
    ///
    /// Returns [`ColorGamut::DisplayP3`](crate::ColorGamut::DisplayP3) for decoded Display P3
    /// images (embedded Display P3 ICC profile or PNG3 `cICP`) and
    /// [`ColorGamut::Srgb`](crate::ColorGamut::Srgb) otherwise (including while pending or on
    /// decode error).
    pub fn gamut(&self) -> crate::ColorGamut {
        match self.decoded_slot().and_then(Result::ok) {
            Some(DecodedSlot::Retained(d)) => d.gamut,
            Some(DecodedSlot::GpuOnly(h)) => h.meta.gamut,
            None => crate::ColorGamut::Srgb,
        }
    }
    pub fn is_ready(&self) -> bool { self.0.is_ready() }
    /// Requests background decoding and off-UI-thread GPU texture upload for this still image
    /// ahead of drawing.
    ///
    /// Returns immediately without blocking. If the image is still decoding, GPU upload starts as
    /// soon as decoding completes; if a GPU device is active, texture creation and mip uploads run
    /// on the upload worker and wake the app when resident. No-op for multi-frame animations or
    /// failed decodes.
    pub fn warm(&self) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if !self.0.is_ready() {
            self.0.touch_request_seq();
        }
        self.0.gpu.mark_warm_requested();
        crate::residency::touch_warm_source(self.1.id);
        if self.is_resident() {
            return;
        }
        if self.0.decoded.get().is_some() {
            let _queued = crate::gpu_upload::dispatch_gpu_upload(&self.0, None);
        }
    }
    /// Returns `true` when this image's GPU texture is already uploaded and ready for the next
    /// frame to bind with no UI-thread texture creation or pixel upload.
    ///
    /// Returns `false` while decoding, while uploading, on decode error, after eviction, or after
    /// GPU device loss.
    pub fn is_resident(&self) -> bool {
        self.0.gpu.is_resident()
    }
    /// Whether this image's GPU texture is currently resident on the specific device `device_key`.
    #[doc(hidden)]
    pub fn is_resident_on(&self, device_key: u64) -> bool {
        self.0.gpu.is_resident_on(device_key)
    }
    pub fn error(&self) -> Option<&ImageError> { self.0.decoded.get()?.as_ref().err().map(|f| &f.error) }
    /// Returns `true` when this image finished resolving and failed specifically because the
    /// requested icon or file was not found (as opposed to still pending, decoded, or failing
    /// due to a corrupt file or decode error).
    ///
    /// # Example
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let missing = cache.themed_icon(&["rune-nonexistent-icon"], Some("hicolor"), 24.0, 1.0);
    /// assert!(missing.wait().is_err());
    /// assert!(missing.is_not_found());
    /// let corrupt = cache.load(b"not an image".as_slice());
    /// assert!(corrupt.wait().is_err());
    /// assert!(!corrupt.is_not_found());
    /// ```
    pub fn is_not_found(&self) -> bool {
        self.0.decoded.get().is_some_and(|r| r.as_ref().err().is_some_and(|f| f.not_found))
    }
    /// Wait for fixture assets before advancing a deterministic headless scene. Interactive
    /// apps use the cache's waker instead; decode still happens on the cache worker.
    ///
    /// On web nothing can block: an image still decoding returns an `Err` instead of aborting
    /// the tab, so callers poll [`Self::is_ready`] and the cache waker there.
    pub fn wait(&self) -> Result<[u32; 2], &ImageError> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let decoded = match self.0.decoded.get() {
            Some(decoded) => decoded,
            None => {
                static NOT_READY: std::sync::OnceLock<ImageError> = std::sync::OnceLock::new();
                return Err(NOT_READY.get_or_init(|| ImageError("Image::wait cannot block on web before decode finishes; use is_ready and the cache waker".into())));
            }
        };
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let decoded = {
            let d = self.0.decoded.wait();
            self.0.wait_ready();
            d
        };
        match decoded.as_ref().map_err(|f| &f.error)? {
            DecodedSlot::Retained(d) => Ok(d.size().unwrap_or([0, 0])),
            DecodedSlot::GpuOnly(h) => Ok(h.meta.size),
        }
    }
    pub(crate) fn decoded_slot(&self) -> Option<Result<&DecodedSlot, &ImageError>> {
        self.0.decoded.get().map(|r| r.as_ref().map_err(|f| &f.error))
    }
    #[cfg(test)]
    pub(crate) fn decoded(&self) -> Option<Result<&Decoded, &ImageError>> {
        self.0.decoded.get().map(|r| match r {
            Ok(DecodedSlot::Retained(d)) => Ok(d.as_ref()),
            Ok(DecodedSlot::GpuOnly(_)) => {
                panic!("Image::decoded() called on gpu_only image; use public readbacks instead")
            }
            Err(f) => Err(&f.error),
        })
    }
    // Pixels (and, under a GPU budget with a live uploader, the device-shared tail) are published
    // before `ready` flips true so `is_ready` (and `wait` when a GPU uploader is live) never
    // observes an undrawable image, and windows wake once when ready.
    pub(crate) fn finish(&self, decoded: Result<Decoded, impl Into<DecodeFailure>>) {
        let _ = self.finish_inner(decoded, false, false, None);
    }

    /// Synchronous `ImageCache` completion (`Blocks` or inline `Rgba <= 64x64`): returns `true`
    /// when a GPU budget is active and tail publication + `ready` flip must run off-thread.
    pub(crate) fn finish_sync_for_cache(&self, decoded: Result<Decoded, impl Into<DecodeFailure>>) -> bool {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let defer = self.0.gpu_budget_active();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let defer = false;
        !self.finish_inner(decoded, false, defer, None)
    }

    /// Worker completion: stores the decoded frame, fires `waker` once when `ready` flips true,
    /// and notifies `Image::wait` waiters strictly after `waker` returns.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn finish_from_worker(&self, decoded: Result<Decoded, impl Into<DecodeFailure>>, waker: &rune_core::Waker) {
        let _ = self.finish_inner(decoded, true, false, Some(waker));
    }

    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables))]
    fn finish_inner(
        &self,
        decoded: Result<Decoded, impl Into<DecodeFailure>>,
        on_worker: bool,
        defer_sync_tail: bool,
        waker: Option<&rune_core::Waker>,
    ) -> bool {
        let reload = self.0.reload.lock().unwrap_or_else(|e| e.into_inner()).take();
        use crate::gpu_upload::BudgetTailPublish;
        let (slot, has_mips, still_non_empty, budget_outcome) = match (decoded, reload) {
            (Ok(decoded), Some(reload)) if decoded.motion.is_none() && decoded.is_non_empty() => {
                let decoded = Arc::new(decoded);
                let handle = crate::GpuOnlyImage::new(
                    Arc::clone(&decoded),
                    reload,
                    Arc::downgrade(&self.0),
                );
                self.0.pixels.store_gpu_only(Arc::clone(&handle), Arc::clone(&decoded));
                let outcome = if on_worker {
                    crate::gpu_upload::publish_budget_tails_on_decode(&self.0, &decoded, Some(&handle))
                } else {
                    BudgetTailPublish::NotBudgeted
                };
                (Ok(DecodedSlot::GpuOnly(handle)), true, true, outcome)
            }
            (Ok(decoded), reload) => {
                drop(reload);
                let still = decoded.motion.is_none() && decoded.is_non_empty();
                let decoded = Arc::new(decoded);
                self.0.pixels.store_mips(Arc::clone(&decoded));
                let outcome = if on_worker && still {
                    crate::gpu_upload::publish_budget_tails_on_decode(&self.0, &decoded, None)
                } else {
                    BudgetTailPublish::NotBudgeted
                };
                (Ok(DecodedSlot::Retained(decoded)), true, still, outcome)
            }
            (Err(err), reload) => {
                drop(reload);
                (Err(err.into()), false, false, BudgetTailPublish::NotBudgeted)
            }
        };
        if self.0.decoded.set(slot).is_err() {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if still_non_empty && defer_sync_tail {
            self.0.notify_wait_deferred();
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if on_worker && still_non_empty && self.0.gpu_budget_active() {
            match budget_outcome {
                BudgetTailPublish::NoUploader | BudgetTailPublish::NotBudgeted => {
                    let _notify = self.0.begin_deferred_notify();
                    crate::gpu_upload::defer_pre_device_tail(Arc::downgrade(&self.0));
                    self.notify_followers_decoded();
                    return false;
                }
                BudgetTailPublish::Rejected(rejected_gen) => {
                    let _notify = self.0.begin_deferred_notify();
                    crate::gpu_upload::defer_rejected_tail(Arc::downgrade(&self.0), rejected_gen);
                    self.notify_followers_decoded();
                    return false;
                }
                BudgetTailPublish::Published(_) => {}
            }
        }
        let Some(_notify) = self.0.begin_ready_notify() else {
            return false;
        };
        let mut first_panic = None;
        if has_mips {
            if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.0.pixels.notify_all();
            })) {
                first_panic = Some(panic);
            }
            if let BudgetTailPublish::Published(plan) = budget_outcome {
                crate::gpu_upload::start_budget_heads_after_decode(&self.0, plan);
            } else if self.0.gpu.warm_requested() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&self.0, None);
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.drain_followers();
        })) && first_panic.is_none()
        {
            first_panic = Some(panic);
        }
        if let Some(waker) = waker {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker())).ok();
        }
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
        true
    }

    /// Transitions `followers` from `Decoding` -> `AwaitingTail` and populates every follower's
    /// `pixels` & `decoded` immediately on CPU decode completion so pure-CPU `wait()` never
    /// deadlocks while tail publication is deferred before device registration.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn notify_followers_decoded(&self) {
        let snapshot: Vec<std::sync::Weak<State>> = {
            let mut guard = self.0.followers.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *guard, crate::Followers::Done) {
                crate::Followers::Decoding(list) => {
                    let weaks = list.iter().map(|(w, _)| w.clone()).collect();
                    *guard = crate::Followers::AwaitingTail(list);
                    weaks
                }
                other => {
                    *guard = other;
                    return;
                }
            }
        };
        let mut first_panic = None;
        for weak in snapshot {
            if let Some(follower) = weak.upgrade()
                && let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    Image::new(follower).populate_decoded_from_canonical(&self.0, true);
                }))
                && first_panic.is_none()
            {
                first_panic = Some(panic);
            }
        }
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
    }

    /// Transitions `followers` to `Done` and copies this canonical decode + published tails into
    /// every live follower `State`, waking each follower once.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn drain_followers(&self) {
        let list = {
            let mut guard = self.0.followers.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *guard, crate::Followers::Done) {
                crate::Followers::Decoding(v) | crate::Followers::AwaitingTail(v) => v,
                crate::Followers::Done => return,
            }
        };
        let mut first_panic = None;
        for (weak, waker) in list {
            if let Some(follower) = weak.upgrade()
                && let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    Image::new(follower).finish_from_canonical(&self.0, Some(&waker));
                }))
                && first_panic.is_none()
            {
                first_panic = Some(panic);
            }
        }
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
    }

    /// Populates a follower's `pixels` and `decoded` from `canonical` (idempotently) while keeping
    /// a strong `Arc<State>` reference to `canonical` for the follower's lifetime so dropping the
    /// original handle never expires `level_id` dedup while any follower stays alive.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn populate_decoded_from_canonical(&self, canonical: &Arc<State>, deferred: bool) -> bool {
        self.0.set_following(Some(Arc::clone(canonical)));
        if self.0.decoded.get().is_some() {
            return matches!(self.0.decoded.get(), Some(Ok(_)));
        }
        let _ = self.0.reload.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (slot, has_mips) = match canonical.decoded.get() {
            Some(Ok(DecodedSlot::Retained(decoded))) => {
                self.0.pixels.store_mips(Arc::clone(decoded));
                (Ok(DecodedSlot::Retained(Arc::clone(decoded))), true)
            }
            Some(Ok(DecodedSlot::GpuOnly(handle))) => {
                handle.attach_follower_state(Arc::downgrade(&self.0));
                self.0.pixels.store_gpu_only_opt(Arc::clone(handle), handle.snapshot());
                (Ok(DecodedSlot::GpuOnly(Arc::clone(handle))), true)
            }
            Some(Err(f)) => (Err(DecodeFailure { error: f.error.clone(), not_found: f.not_found }), false),
            None => (Err(DecodeFailure::from(ImageError("canonical decode cancelled".into()))), false),
        };
        let set_ok = self.0.decoded.set(slot).is_ok();
        if deferred {
            let _notify = self.0.begin_deferred_notify();
            if set_ok && has_mips && !self.0.has_any_live_uploader() {
                self.0.pixels.notify_all();
            }
        }
        matches!(self.0.decoded.get(), Some(Ok(_)))
    }

    /// Finalizes a follower `State` from a ready canonical `State`, sharing the canonical
    /// `Arc<Decoded>` / `Arc<GpuOnlyImage>` and cloning `PublishedTail` (`Arc` texture + `Arc`
    /// lease) so concurrent KTX2 widths decode once and occupy one tail slot.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn finish_from_canonical(&self, canonical: &Arc<State>, waker: Option<&rune_core::Waker>) {
        let has_mips = self.populate_decoded_from_canonical(canonical, false);
        if has_mips {
            let pixel_gen = self.0.pixels.inner.generation.load(std::sync::atomic::Ordering::Acquire);
            for mut tail in canonical.gpu.clone_live_tails() {
                tail.generation = pixel_gen;
                self.0.gpu.publish_tail(tail);
            }
        }
        let Some(_notify) = self.0.begin_ready_notify() else {
            return;
        };
        let mut first_panic = None;
        if has_mips {
            if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.0.pixels.notify_all();
            })) {
                first_panic = Some(panic);
            }
            if self.0.gpu.warm_requested() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&self.0, None);
            }
        }
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.drain_followers();
        })) && first_panic.is_none()
        {
            first_panic = Some(panic);
        }
        if let Some(waker) = waker {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker())).ok();
        }
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
    }
}

pub(crate) enum Input {
    Encoded(Arc<[u8]>),
    EncodedLimited(Arc<[u8]>, Box<ImageLimits>),
    EncodedScaled(Arc<[u8]>, u32),
    EncodedScaledLimited(Arc<[u8]>, u32, Box<ImageLimits>),
    EncodedResized(Box<(Arc<[u8]>, ResizeTarget, ImageLimits)>),
    Rgba(u32, u32, Arc<[u8]>),
    Blocks(Box<crate::Blocks>),
    Icon(
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
        Box<(std::path::PathBuf, u32, u32, u32)>,
    ),
    ThemedIcon(Box<freedesktop::ThemedIconRequest>),
    Svg(Arc<[u8]>, u32),
    SvgLimited(Box<(Arc<[u8]>, u32, ImageLimits)>),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    File(std::path::PathBuf, u32),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    FileLimited(Box<(std::path::PathBuf, u32, ImageLimits)>),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    FileScaled(Box<(std::path::PathBuf, u32, ImageLimits)>),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    FileResized(Box<(std::path::PathBuf, ResizeTarget, ImageLimits)>),
    /// `ImageCache::url`, and `ImageCache::file` on web.
    Url(
        String,
        #[cfg_attr(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")), allow(dead_code))]
        u32,
    ),
    /// `ImageCache::file_with_limits` on web.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    UrlLimited(Box<(String, u32, ImageLimits)>),
    /// `ImageCache::file_scaled` / `file_scaled_with_limits` on web.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    UrlScaled(Box<(String, u32, ImageLimits)>),
    /// `ImageCache::file_resized` / `file_resized_with_limits` on web.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    UrlResized(Box<(String, ResizeTarget, ImageLimits)>),
    /// A decoder that panics, standing in for a codec bug.
    #[cfg(test)]
    Panic,
    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    Gated(Box<Input>, mpsc::Receiver<()>),
    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    Hook(Box<dyn FnOnce() -> Result<Decoded, DecodeFailure> + Send>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Input>() <= 40);

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) enum DecodeOutcome {
    Decoded(Result<Decoded, DecodeFailure>),
    Followed(Arc<State>),
}

impl Input {
    /// Decodes this input, returning `None` if `alive` becomes false before or during decode.
    pub(crate) fn decode(self, alive: &dyn Fn() -> bool) -> Option<Result<Decoded, DecodeFailure>> {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            match self.decode_with_ktx2_hook(alive, &|_, _| crate::ktx2::Ktx2PreBodyDecision::DecodeBody)? {
                DecodeOutcome::Decoded(res) => Some(res),
                DecodeOutcome::Followed(_) => None,
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            self.decode_with_ktx2_hook(alive)
        }
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn decode_with_ktx2_hook(
        self,
        alive: &dyn Fn() -> bool,
    ) -> Option<Result<Decoded, DecodeFailure>> {
        const URL_MSG: &str = if cfg!(feature = "web-browser") {
            "fetched, not decoded"
        } else {
            "browser URL fetching requires rune-image's `web-browser` feature"
        };
        if !alive() { return None; }
        match self {
            Input::Encoded(bytes) => decode_with_limits_alive(bytes, ImageLimits::new(), alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::EncodedLimited(bytes, limits) => decode_with_limits_alive(bytes, *limits, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::EncodedScaled(bytes, max_px) => decode_scaled_with_limits_alive(bytes, max_px, ImageLimits::new(), alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::EncodedScaledLimited(bytes, max_px, limits) => decode_scaled_with_limits_alive(bytes, max_px, *limits, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::EncodedResized(resized) => {
                let (bytes, target, limits) = *resized;
                decode_resized_with_limits_alive(bytes, target, limits, alive).map(|r| r.map_err(DecodeFailure::from))
            }
            Input::Rgba(w, h, bytes) => mip_chain_with_options_alive(w, h, &bytes, None, ColorGamut::Srgb, true, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::Blocks(blocks) => Some(crate::blocks::BlockMipChain::from_blocks(*blocks, ImageLimits::new()).map_err(DecodeFailure::from)),
            Input::Svg(bytes, px) => {
                let (w, h, intrinsic, rgba) = match svg_rgba_with_size(&bytes, px) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(DecodeFailure::from(e))),
                };
                mip_chain_with_options_alive(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, true, alive).map(|r| r.map_err(DecodeFailure::from))
            }
            Input::SvgLimited(svg) => {
                let (bytes, px, limits) = *svg;
                let (w, h, intrinsic, rgba) = match svg_rgba_with_size_and_limits(&bytes, px, limits) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(DecodeFailure::from(e))),
                };
                mip_chain_with_options_alive(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, limits.mips(), alive).map(|r| r.map_err(DecodeFailure::from))
            }
            Input::Icon(_) => Some(Err(DecodeFailure::from(ImageError("filesystem images are unsupported on web".into())))),
            Input::ThemedIcon(req) => Some(freedesktop::decode_themed_request(*req)),
            Input::Url(url, _) => Some(Err(DecodeFailure::from(ImageError(format!("{url}: {URL_MSG}"))))),
            Input::UrlLimited(limited) => Some(Err(DecodeFailure::from(ImageError(format!("{}: {URL_MSG}", limited.0))))),
            Input::UrlScaled(scaled) => Some(Err(DecodeFailure::from(ImageError(format!("{}: {URL_MSG}", scaled.0))))),
            Input::UrlResized(resized) => Some(Err(DecodeFailure::from(ImageError(format!("{}: {URL_MSG}", resized.0))))),
            #[cfg(test)]
            Input::Panic => panic!("decoder bug"),
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn decode_with_ktx2_hook(
        self,
        alive: &dyn Fn() -> bool,
        on_ktx2: &dyn Fn(crate::ktx2::Ktx2FileHeader, usize) -> crate::ktx2::Ktx2PreBodyDecision,
    ) -> Option<DecodeOutcome> {
        if !alive() {
            return None;
        }
        let wrap = |r: Result<Decoded, ImageError>| DecodeOutcome::Decoded(r.map_err(DecodeFailure::from));
        match self {
            Input::Encoded(bytes) => decode_with_limits_alive(bytes, ImageLimits::new(), alive).map(wrap),
            Input::EncodedLimited(bytes, limits) => decode_with_limits_alive(bytes, *limits, alive).map(wrap),
            Input::EncodedScaled(bytes, max_px) => decode_scaled_with_limits_alive(bytes, max_px, ImageLimits::new(), alive).map(wrap),
            Input::EncodedScaledLimited(bytes, max_px, limits) => decode_scaled_with_limits_alive(bytes, max_px, *limits, alive).map(wrap),
            Input::EncodedResized(resized) => {
                let (bytes, target, limits) = *resized;
                decode_resized_with_limits_alive(bytes, target, limits, alive).map(wrap)
            }
            Input::Rgba(w, h, bytes) => mip_chain_with_options_alive(w, h, &bytes, None, ColorGamut::Srgb, true, alive).map(wrap),
            Input::Blocks(blocks) => Some(wrap(crate::blocks::BlockMipChain::from_blocks(*blocks, ImageLimits::new()))),
            Input::Svg(bytes, px) => {
                let (w, h, intrinsic, rgba) = match svg_rgba_with_size(&bytes, px) {
                    Ok(v) => v,
                    Err(e) => return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(e)))),
                };
                mip_chain_with_options_alive(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, true, alive).map(wrap)
            }
            Input::SvgLimited(svg) => {
                let (bytes, px, limits) = *svg;
                let (w, h, intrinsic, rgba) = match svg_rgba_with_size_and_limits(&bytes, px, limits) {
                    Ok(v) => v,
                    Err(e) => return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(e)))),
                };
                mip_chain_with_options_alive(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, limits.mips(), alive).map(wrap)
            }
            Input::Icon(icon) => {
                let (path, nominal_px, scale, raster_px) = *icon;
                Some(DecodeOutcome::Decoded(app_icon::app_icon_decoded(&path, nominal_px, scale, raster_px)))
            }
            Input::ThemedIcon(req) => Some(DecodeOutcome::Decoded(freedesktop::decode_themed_request(*req))),
            Input::File(path, px) => {
                let bytes = match crate::ktx2::read_file_or_ktx2(&path, crate::MAX_ALLOC, None, ImageLimits::new(), alive)? {
                    Ok(crate::ktx2::FileOrKtx2::Ktx2 { decoded }) => return Some(DecodeOutcome::Decoded(Ok(decoded))),
                    Ok(crate::ktx2::FileOrKtx2::Followed(c)) => return Some(DecodeOutcome::Followed(c)),
                    Ok(crate::ktx2::FileOrKtx2::Bytes(b)) => b,
                    Err(e) => return Some(DecodeOutcome::Decoded(Err(e))),
                };
                if !alive() { return None; }
                if has_svg_extension(&path) || is_svg(&bytes) {
                    let (w, h, intrinsic, rgba) = match svg_rgba_with_size(&bytes, px) {
                        Ok(v) => v,
                        Err(e) => return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(e)))),
                    };
                    mip_chain_with_options_alive(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, true, alive).map(wrap)
                } else {
                    decode_with_limits_alive(Arc::from(bytes), ImageLimits::new(), alive).map(wrap)
                }
            }
            Input::FileLimited(limited) => {
                let (path, px, limits) = *limited;
                let bytes = match crate::ktx2::read_file_or_ktx2(&path, crate::MAX_ALLOC, None, limits, alive)? {
                    Ok(crate::ktx2::FileOrKtx2::Ktx2 { decoded }) => return Some(DecodeOutcome::Decoded(Ok(decoded))),
                    Ok(crate::ktx2::FileOrKtx2::Followed(c)) => return Some(DecodeOutcome::Followed(c)),
                    Ok(crate::ktx2::FileOrKtx2::Bytes(b)) => b,
                    Err(e) => return Some(DecodeOutcome::Decoded(Err(e))),
                };
                if !alive() { return None; }
                if has_svg_extension(&path) || is_svg(&bytes) {
                    let (w, h, intrinsic, rgba) = match svg_rgba_with_size_and_limits(&bytes, px, limits) {
                        Ok(v) => v,
                        Err(e) => return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(e)))),
                    };
                    mip_chain_with_options_alive(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, limits.mips(), alive).map(wrap)
                } else {
                    decode_with_limits_alive(Arc::from(bytes), limits, alive).map(wrap)
                }
            }
            Input::FileScaled(scaled) => {
                let (path, max_px, limits) = *scaled;
                let max_file_bytes = crate::MAX_ALLOC.max(limits.max_source_alloc());
                let bytes = match crate::ktx2::read_file_or_ktx2_with_hook(&path, max_file_bytes, Some(max_px), limits, alive, on_ktx2)? {
                    Ok(crate::ktx2::FileOrKtx2::Ktx2 { decoded }) => return Some(DecodeOutcome::Decoded(Ok(decoded))),
                    Ok(crate::ktx2::FileOrKtx2::Followed(c)) => return Some(DecodeOutcome::Followed(c)),
                    Ok(crate::ktx2::FileOrKtx2::Bytes(b)) => b,
                    Err(e) => return Some(DecodeOutcome::Decoded(Err(e))),
                };
                if !alive() { return None; }
                if has_svg_extension(&path) || is_svg(&bytes) {
                    let (w, h, intrinsic, rgba) = match svg_rgba_with_size_and_limits(&bytes, max_px, limits) {
                        Ok(v) => v,
                        Err(e) => return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(e)))),
                    };
                    mip_chain_with_options_alive(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, limits.mips(), alive).map(wrap)
                } else {
                    decode_scaled_with_limits_alive(Arc::from(bytes), max_px, limits, alive).map(wrap)
                }
            }
            Input::FileResized(resized) => {
                let (path, target, limits) = *resized;
                let max_file_bytes = crate::MAX_ALLOC.max(limits.max_source_alloc());
                let ktx2_orig = std::cell::Cell::new(None::<[f32; 2]>);
                let capture_ktx2 = |hdr: crate::ktx2::Ktx2FileHeader, lv: usize| {
                    if hdr.width > 0 && hdr.height > 0 {
                        ktx2_orig.set(Some([hdr.width as f32, hdr.height as f32]));
                    }
                    on_ktx2(hdr, lv)
                };
                let bytes = match crate::ktx2::read_file_or_ktx2_with_hook(&path, max_file_bytes, Some(target.max_px()), limits, alive, &capture_ktx2)? {
                    Ok(crate::ktx2::FileOrKtx2::Ktx2 { mut decoded }) => {
                        if decoded.intrinsic.is_none() {
                            decoded.intrinsic = ktx2_orig.get();
                        }
                        return Some(DecodeOutcome::Decoded(Ok(decoded)));
                    }
                    Ok(crate::ktx2::FileOrKtx2::Followed(c)) => return Some(DecodeOutcome::Followed(c)),
                    Ok(crate::ktx2::FileOrKtx2::Bytes(b)) => b,
                    Err(e) => return Some(DecodeOutcome::Decoded(Err(e))),
                };
                if !alive() { return None; }
                if has_svg_extension(&path) || is_svg(&bytes) {
                    crate::scaled::decode_svg_resized_alive(&bytes, target, limits, alive).map(wrap)
                } else {
                    decode_resized_with_limits_alive(Arc::from(bytes), target, limits, alive).map(wrap)
                }
            }
            Input::Url(url, px) => {
                let path = match from_url::file_path(&url) {
                    Ok(p) => p,
                    Err(e) => return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(e)))),
                };
                Input::File(path, px).decode(alive).map(DecodeOutcome::Decoded)
            }
            #[cfg(test)]
            Input::Panic => panic!("decoder bug"),
            #[cfg(test)]
            Input::Gated(input, release) => {
                if release.recv().is_err() {
                    return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(ImageError("test gate dropped".into())))));
                }
                if !alive() { return None; }
                input.decode_with_ktx2_hook(alive, on_ktx2)
            }
            #[cfg(test)]
            Input::Hook(f) => Some(DecodeOutcome::Decoded(f())),
        }
    }

    /// `decode`, with a panic in a codec (a malformed file can still trip one) failing this
    /// image instead of unwinding the worker, which would leave it pending and fail every later one.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn decode_caught(self, alive: &dyn Fn() -> bool) -> Option<Result<Decoded, DecodeFailure>> {
        match self.decode_caught_with_ktx2_hook(alive, &|_, _| crate::ktx2::Ktx2PreBodyDecision::DecodeBody)? {
            DecodeOutcome::Decoded(res) => Some(res),
            DecodeOutcome::Followed(_) => None,
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn decode_caught_with_ktx2_hook(
        self,
        alive: &dyn Fn() -> bool,
        on_ktx2: &dyn Fn(crate::ktx2::Ktx2FileHeader, usize) -> crate::ktx2::Ktx2PreBodyDecision,
    ) -> Option<DecodeOutcome> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.decode_with_ktx2_hook(alive, on_ktx2)
        }))
        .unwrap_or_else(|panic| {
            let why = panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str));
            let msg = format!("image decoder panicked: {}", why.unwrap_or("no message"));
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Image,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::ImageDecodePanic,
                None,
                &msg,
            );
            Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(ImageError(msg)))))
        })
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod diagnostic_tests {
    use std::sync::{Arc, Mutex};
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
    use super::Input;

    #[test]
    fn decode_caught_panic_emits_image_decode_panic_diagnostic() {
        let tid = std::thread::current().id();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let _guard = tap_diagnostics(move |diag| {
            if std::thread::current().id() == tid {
                rune_core::sync::lock_unpoisoned(&sink).push(diag.clone());
            }
        });

        let result = Input::Panic.decode_caught(&|| true);
        assert!(matches!(result, Some(Err(_))));

        let list = rune_core::sync::lock_unpoisoned(&seen);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Image);
        assert_eq!(list[0].severity(), DiagnosticSeverity::Error);
        assert_eq!(list[0].code(), DiagnosticCode::ImageDecodePanic);
        assert_eq!(list[0].window(), None);
        assert!(list[0].message().contains("decoder bug"));
    }
}
