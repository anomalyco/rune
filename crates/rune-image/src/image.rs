//! `Image`: a cheap shared handle on a content-addressed decode, and the `Input` a cache queues
//! for it.

use std::sync::Arc;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
use std::sync::mpsc;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::app_icon;
use crate::cache::{SvgFontSnapshot, svg_fonts};
use crate::decode::decode_alive;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::decode::{has_svg_extension, is_svg};
use crate::freedesktop;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::from_url;
use crate::mips::{ResizeTarget, mip_chain_with_options_alive};
use crate::pixels::Pixels;
use crate::ColorGamut;
use crate::{DecodeFailure, Decoded, DecodedSlot, ImageError, ImageId, ImageLimits, State};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod file_buf;
mod finish;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use finish::{FailCloseGuard, PendingPixels, PendingReady, fail_close_notify_all, fail_close_prepare, fail_close_state};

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
        rune_core::render_used::mark_image();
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
            DecodedSlot::Swappable(s) => s.current().size(),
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
        let intrinsic_of = |d: &Decoded| {
            d.intrinsic
                .or_else(|| d.size().map(|[w, h]| [w as f32, h as f32]))
        };
        match self.decoded_slot()?.ok()? {
            DecodedSlot::Retained(d) => intrinsic_of(d),
            DecodedSlot::Swappable(s) => intrinsic_of(&s.current()),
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
            Some(DecodedSlot::Swappable(s)) => s.current().decoded_bytes(),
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
            Some(DecodedSlot::Swappable(s)) => s.current().motion.is_some(),
            Some(DecodedSlot::GpuOnly(_)) | None => false,
        }
    }
    /// Number of frames in this decoded image: `0` while pending or on decode error, `1` for
    /// still images (including single-frame containers, `first_frame_only`, and fallback stills),
    /// and `N >= 2` for multi-frame animations.
    pub fn frame_count(&self) -> usize {
        let Some(Ok(slot)) = self.decoded_slot() else {
            return 0;
        };
        let count_of = |d: &Decoded| match &d.motion {
            Some(motion) => motion.effective_ends().len(),
            None if d.is_non_empty() => 1,
            None => 0,
        };
        match slot {
            DecodedSlot::Retained(d) => count_of(d),
            DecodedSlot::Swappable(s) => count_of(&s.current()),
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
            DecodedSlot::Retained(d) => d
                .motion
                .as_deref()
                .map(crate::animated::Motion::effective_ends),
            DecodedSlot::Swappable(s) => s.frame_ends(),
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
            Some(DecodedSlot::Swappable(s)) => s.current().gamut,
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
            DecodedSlot::Swappable(s) => Ok(s.current().size().unwrap_or([0, 0])),
            DecodedSlot::GpuOnly(h) => Ok(h.meta.size),
        }
    }
    /// Hot-swaps decoded pixels in place after background stale-while-revalidate succeeds,
    /// replacing and dropping the prior [`Decoded`] allocation inside [`DecodedSlot::Swappable`],
    /// bumping pixel generation, and dropping stale GPU handles.
    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
    pub(crate) fn replace_decoded(self, decoded: Arc<Decoded>, waker: &rune_core::Waker) {
        match self.0.decoded.get() {
            Some(Ok(DecodedSlot::Swappable(slot))) => slot.replace(Arc::clone(&decoded)),
            _ => debug_assert!(
                false,
                "replace_decoded requires a swappable persistent image"
            ),
        }
        self.0.pixels.store_mips(decoded);
        self.0.gpu.clear_all();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if self.0.gpu.warm_requested() {
            let _queued = crate::gpu_upload::dispatch_gpu_upload(&self.0, None);
        }
        let pending = finish::PendingPixels::from_state(&self.0);
        drop(self);
        pending.notify();
        waker();
    }

    pub(crate) fn current_decoded_arc(&self) -> Option<Arc<Decoded>> {
        match self.decoded_slot()?.ok()? {
            DecodedSlot::Retained(d) => Some(Arc::clone(d)),
            DecodedSlot::Swappable(s) => Some(s.current()),
            DecodedSlot::GpuOnly(h) => h.snapshot(),
        }
    }

    pub(crate) fn decoded_slot(&self) -> Option<Result<&DecodedSlot, &ImageError>> {
        self.0.decoded.get().map(|r| r.as_ref().map_err(|f| &f.error))
    }
    #[cfg(test)]
    pub(crate) fn decoded(&self) -> Option<Result<&Decoded, &ImageError>> {
        self.0.decoded.get().map(|r| match r {
            Ok(DecodedSlot::Retained(d)) => Ok(d.as_ref()),
            Ok(DecodedSlot::Swappable(_)) => {
                panic!("Image::decoded() called on swappable image; use public readbacks instead")
            }
            Ok(DecodedSlot::GpuOnly(_)) => {
                panic!("Image::decoded() called on gpu_only image; use public readbacks instead")
            }
            Err(f) => Err(&f.error),
        })
    }
}

/// Replaceable decoded-frame slot used by stale-while-revalidate persistent fetches so
/// [`Image::replace_decoded`] drops the previous [`Decoded`] allocation immediately and updates
/// [`Image::frame_ends`] without returning stale animation metadata.
pub(crate) struct SwappableSlot {
    current: std::sync::Mutex<Arc<Decoded>>,
    initial_frame_ends: Option<Box<[f64]>>,
    replaced_frame_ends: std::sync::OnceLock<Option<Box<[f64]>>>,
    replace_count: std::sync::atomic::AtomicU32,
}

impl SwappableSlot {
    pub(crate) fn new(decoded: Arc<Decoded>) -> Self {
        let initial_frame_ends = decoded.motion.as_deref().map(|m| m.effective_ends().into());
        Self {
            current: std::sync::Mutex::new(decoded),
            initial_frame_ends,
            replaced_frame_ends: std::sync::OnceLock::new(),
            replace_count: std::sync::atomic::AtomicU32::new(0),
        }
    }

    #[inline]
    pub(crate) fn current(&self) -> Arc<Decoded> {
        Arc::clone(&self.current.lock().unwrap_or_else(|e| e.into_inner()))
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
    pub(crate) fn replace(&self, decoded: Arc<Decoded>) {
        let ends = decoded.motion.as_deref().map(|m| m.effective_ends().into());
        let old = {
            let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *guard, decoded)
        };
        self.replaced_frame_ends.set(ends).ok();
        self.replace_count
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        drop(old);
    }

    pub(crate) fn frame_ends(&self) -> Option<&[f64]> {
        match self
            .replace_count
            .load(std::sync::atomic::Ordering::Acquire)
        {
            0 => self.initial_frame_ends.as_deref(),
            1 => self.replaced_frame_ends.get().and_then(Option::as_deref),
            _ => None,
        }
    }
}

impl crate::State {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn set_following(&self, canonical: Option<Arc<crate::State>>) {
        let old = std::mem::replace(
            &mut *self.following.lock().unwrap_or_else(|e| e.into_inner()),
            canonical,
        );
        drop(old);
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
impl Drop for crate::State {
    fn drop(&mut self) {
        let cancel_id = self
            .fetch_cancel
            .swap(0, std::sync::atomic::Ordering::AcqRel);
        if cancel_id != 0 {
            crate::from_url::cancel_fetch(cancel_id);
        }
    }
}

/// Disk reads stay in `Vec<u8>` until an animated decoder needs shared `Arc<[u8]>`.
pub(crate) enum EncodedBytes {
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    Owned(Vec<u8>),
    Shared(Arc<[u8]>),
    #[cfg(target_vendor = "apple")]
    Mapped(file_buf::MappedBytes),
}

impl EncodedBytes {
    #[inline]
    pub(crate) fn into_arc(self) -> Arc<[u8]> {
        match self {
            Self::Owned(bytes) => Arc::from(bytes),
            Self::Shared(bytes) => bytes,
            #[cfg(target_vendor = "apple")]
            Self::Mapped(bytes) => Arc::from(bytes.as_slice()),
        }
    }
}

impl std::ops::Deref for EncodedBytes {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Shared(bytes) => bytes,
            #[cfg(target_vendor = "apple")]
            Self::Mapped(bytes) => bytes.as_slice(),
        }
    }
}

pub(crate) type AnimatedRgbaDecodeFn =
    fn(crate::AnimatedRgba, ImageLimits, &dyn Fn() -> bool) -> Option<Result<Decoded, ImageError>>;

pub(crate) enum Input {
    Encoded(Arc<[u8]>),
    EncodedLimited(Arc<[u8]>, Box<ImageLimits>),
    EncodedScaled(Arc<[u8]>, u32),
    EncodedScaledLimited(Arc<[u8]>, u32, Box<ImageLimits>),
    EncodedResized(Box<(Arc<[u8]>, ResizeTarget, ImageLimits)>),
    Rgba(u32, u32, Arc<[u8]>),
    AnimatedRgba(Box<(crate::AnimatedRgba, ImageLimits, AnimatedRgbaDecodeFn)>),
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
    /// Decodes this input using `fonts`, returning `None` if `alive` becomes false before or during decode.
    pub(crate) fn decode(self, fonts: &SvgFontSnapshot, alive: &dyn Fn() -> bool) -> Option<Result<Decoded, DecodeFailure>> {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            match self.decode_with_ktx2_hook(fonts, alive, &|_, _| crate::ktx2::Ktx2PreBodyDecision::DecodeBody)? {
                DecodeOutcome::Decoded(res) => Some(res),
                DecodeOutcome::Followed(_) => None,
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            self.decode_with_ktx2_hook(fonts, alive)
        }
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn decode_with_ktx2_hook(
        self,
        fonts: &SvgFontSnapshot,
        alive: &dyn Fn() -> bool,
    ) -> Option<Result<Decoded, DecodeFailure>> {
        const URL_MSG: &str = if cfg!(feature = "web-browser") {
            "fetched, not decoded"
        } else {
            "browser URL fetching requires rune-image's `web-browser` feature"
        };
        if !alive() { return None; }
        match self {
            Input::Encoded(bytes) => decode_alive(EncodedBytes::Shared(bytes), None, ImageLimits::new(), fonts, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::EncodedLimited(bytes, limits) => decode_alive(EncodedBytes::Shared(bytes), None, *limits, fonts, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::EncodedScaled(bytes, max_px) => decode_alive(EncodedBytes::Shared(bytes), Some(ResizeTarget::max_square(max_px)), ImageLimits::new(), fonts, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::EncodedScaledLimited(bytes, max_px, limits) => decode_alive(EncodedBytes::Shared(bytes), Some(ResizeTarget::max_square(max_px)), *limits, fonts, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::EncodedResized(resized) => {
                let (bytes, target, limits) = *resized;
                decode_alive(EncodedBytes::Shared(bytes), Some(target), limits, fonts, alive).map(|r| r.map_err(DecodeFailure::from))
            }
            Input::Rgba(w, h, bytes) => mip_chain_with_options_alive(w, h, &bytes, None, ColorGamut::Srgb, true, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::AnimatedRgba(job) => {
                let (anim, limits, run) = *job;
                run(anim, limits, alive).map(|r| r.map_err(DecodeFailure::from))
            }
            Input::Blocks(blocks) => Some(crate::blocks::BlockMipChain::from_blocks(*blocks, ImageLimits::new()).map_err(DecodeFailure::from)),
            Input::Svg(bytes, px) => svg_fonts::mip_chain_alive(&bytes, px, ImageLimits::new(), fonts, alive).map(|r| r.map_err(DecodeFailure::from)),
            Input::SvgLimited(svg) => {
                let (bytes, px, limits) = *svg;
                svg_fonts::mip_chain_alive(&bytes, px, limits, fonts, alive).map(|r| r.map_err(DecodeFailure::from))
            }
            Input::Icon(_) => Some(Err(DecodeFailure::from(ImageError("filesystem images are unsupported on web".into())))),
            Input::ThemedIcon(req) => Some(freedesktop::decode_themed_request(*req, fonts)),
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
        fonts: &SvgFontSnapshot,
        alive: &dyn Fn() -> bool,
        on_ktx2: &dyn Fn(crate::ktx2::Ktx2FileHeader, usize) -> crate::ktx2::Ktx2PreBodyDecision,
    ) -> Option<DecodeOutcome> {
        if !alive() {
            return None;
        }
        let wrap = |r: Result<Decoded, ImageError>| DecodeOutcome::Decoded(r.map_err(DecodeFailure::from));
        match self {
            Input::Encoded(bytes) => decode_alive(EncodedBytes::Shared(bytes), None, ImageLimits::new(), fonts, alive).map(wrap),
            Input::EncodedLimited(bytes, limits) => decode_alive(EncodedBytes::Shared(bytes), None, *limits, fonts, alive).map(wrap),
            Input::EncodedScaled(bytes, max_px) => decode_alive(EncodedBytes::Shared(bytes), Some(ResizeTarget::max_square(max_px)), ImageLimits::new(), fonts, alive).map(wrap),
            Input::EncodedScaledLimited(bytes, max_px, limits) => decode_alive(EncodedBytes::Shared(bytes), Some(ResizeTarget::max_square(max_px)), *limits, fonts, alive).map(wrap),
            Input::EncodedResized(resized) => {
                let (bytes, target, limits) = *resized;
                decode_alive(EncodedBytes::Shared(bytes), Some(target), limits, fonts, alive).map(wrap)
            }
            Input::Rgba(w, h, bytes) => mip_chain_with_options_alive(w, h, &bytes, None, ColorGamut::Srgb, true, alive).map(wrap),
            Input::AnimatedRgba(job) => {
                let (anim, limits, run) = *job;
                run(anim, limits, alive).map(wrap)
            }
            Input::Blocks(blocks) => Some(wrap(crate::blocks::BlockMipChain::from_blocks(*blocks, ImageLimits::new()))),
            Input::Svg(bytes, px) => svg_fonts::mip_chain_alive(&bytes, px, ImageLimits::new(), fonts, alive).map(wrap),
            Input::SvgLimited(svg) => {
                let (bytes, px, limits) = *svg;
                svg_fonts::mip_chain_alive(&bytes, px, limits, fonts, alive).map(wrap)
            }
            Input::Icon(icon) => {
                let (path, nominal_px, scale, raster_px) = *icon;
                Some(DecodeOutcome::Decoded(app_icon::app_icon_decoded(&path, nominal_px, scale, raster_px, fonts)))
            }
            Input::ThemedIcon(req) => Some(DecodeOutcome::Decoded(freedesktop::decode_themed_request(*req, fonts))),
            Input::File(path, px) => decode_file_with_limits(&path, px, None, ImageLimits::new(), fonts, alive, on_ktx2),
            Input::FileLimited(limited) => {
                let (path, px, limits) = *limited;
                decode_file_with_limits(&path, px, None, limits, fonts, alive, on_ktx2)
            }
            Input::FileScaled(scaled) => {
                let (path, max_px, limits) = *scaled;
                decode_file_with_limits(&path, max_px, Some(max_px), limits, fonts, alive, on_ktx2)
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
                    crate::scaled::decode_svg_resized_alive(&bytes, target, limits, fonts, alive).map(wrap)
                } else {
                    decode_alive(bytes, Some(target), limits, fonts, alive).map(wrap)
                }
            }
            Input::Url(url, px) => {
                let path = match from_url::file_path(&url) {
                    Ok(p) => p,
                    Err(e) => return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(e)))),
                };
                Input::File(path, px).decode(fonts, alive).map(DecodeOutcome::Decoded)
            }
            #[cfg(test)]
            Input::Panic => panic!("decoder bug"),
            #[cfg(test)]
            Input::Gated(input, release) => {
                if release.recv().is_err() {
                    return Some(DecodeOutcome::Decoded(Err(DecodeFailure::from(ImageError("test gate dropped".into())))));
                }
                if !alive() { return None; }
                input.decode_with_ktx2_hook(fonts, alive, on_ktx2)
            }
            #[cfg(test)]
            Input::Hook(f) => Some(DecodeOutcome::Decoded(f())),
        }
    }

    /// `decode`, with a panic in a codec (a malformed file can still trip one) failing this
    /// image instead of unwinding the worker, which would leave it pending and fail every later one.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn decode_caught(self, fonts: &SvgFontSnapshot, alive: &dyn Fn() -> bool) -> Option<Result<Decoded, DecodeFailure>> {
        match self.decode_caught_with_ktx2_hook(fonts, alive, &|_, _| crate::ktx2::Ktx2PreBodyDecision::DecodeBody)? {
            DecodeOutcome::Decoded(res) => Some(res),
            DecodeOutcome::Followed(_) => None,
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn decode_caught_with_ktx2_hook(
        self,
        fonts: &SvgFontSnapshot,
        alive: &dyn Fn() -> bool,
        on_ktx2: &dyn Fn(crate::ktx2::Ktx2FileHeader, usize) -> crate::ktx2::Ktx2PreBodyDecision,
    ) -> Option<DecodeOutcome> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.decode_with_ktx2_hook(fonts, alive, on_ktx2)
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

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn decode_file_with_limits(
    path: &std::path::Path,
    svg_px: u32,
    scaled_px: Option<u32>,
    limits: ImageLimits,
    fonts: &SvgFontSnapshot,
    alive: &dyn Fn() -> bool,
    on_ktx2: &dyn Fn(crate::ktx2::Ktx2FileHeader, usize) -> crate::ktx2::Ktx2PreBodyDecision,
) -> Option<DecodeOutcome> {
    let max_bytes = if scaled_px.is_some() { crate::MAX_ALLOC.max(limits.max_source_alloc()) } else { crate::MAX_ALLOC };
    let ktx2 = if scaled_px.is_some() {
        crate::ktx2::read_file_or_ktx2_with_hook(path, max_bytes, scaled_px, limits, alive, on_ktx2)?
    } else {
        crate::ktx2::read_file_or_ktx2(path, max_bytes, None, limits, alive)?
    };
    let bytes = match ktx2 {
        Ok(crate::ktx2::FileOrKtx2::Ktx2 { decoded }) => return Some(DecodeOutcome::Decoded(Ok(decoded))),
        Ok(crate::ktx2::FileOrKtx2::Followed(c)) => return Some(DecodeOutcome::Followed(c)),
        Ok(crate::ktx2::FileOrKtx2::Bytes(b)) => b,
        Err(e) => return Some(DecodeOutcome::Decoded(Err(e))),
    };
    if !alive() { return None; }
    let res = if has_svg_extension(path) || is_svg(&bytes) {
        svg_fonts::mip_chain_alive(&bytes, svg_px, limits, fonts, alive)?
    } else if let Some(max_px) = scaled_px {
        decode_alive(bytes, Some(ResizeTarget::max_square(max_px)), limits, fonts, alive)?
    } else {
        decode_alive(bytes, None, limits, fonts, alive)?
    };
    Some(DecodeOutcome::Decoded(res.map_err(DecodeFailure::from)))
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "image_tests.rs"]
mod diagnostic_tests;
