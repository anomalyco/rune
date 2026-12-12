//! Pixel buffers an app replaces at will (a CPU-shaded HUD frame, a video frame), drawn by
//! `El::pixels`. Each runtime keeps a CPU-side RGBA atlas the renderer uploads by dirty rows,
//! like the glyph atlas, allocated only once an element shows pixels.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub mod convert;
mod dirty;
mod update;

pub use convert::*;
pub(crate) use dirty::{DirtyHistory, clip_rects, copy_subrects, extract_subrect, rect_contains};
pub use crate::atlas::*;
use crate::ColorGamut;
#[cfg(test)]
use crate::place::ImageFilter;
#[cfg(test)]
use crate::place::{SurfaceFit, SurfacePlace};

/// Backing bytes for one frame. Shared through `Arc` so `ImageAtlas::place_at` copies outside
/// the frame lock without blocking `Pixels::set`. Peak memory for a streaming `Pixels` is at
/// most two RGBA buffers: the current frame in `Frame` plus one in-flight snapshot held on
/// `place_at`'s stack when `set` runs concurrently (any further `set` drops the uncopied
/// intermediate frame immediately, and the snapshot drops before `place_at` returns).
#[derive(Clone)]
pub(crate) enum FrameData {
    Empty,
    Rgba(Arc<Vec<u8>>, ColorGamut),
    SharedRgba(Arc<[u8]>, ColorGamut),
    Mips(Arc<crate::Decoded>),
    GpuOnly {
        handle: Arc<crate::GpuOnlyImage>,
        decoded: Option<Arc<crate::Decoded>>,
    },
}

impl FrameData {
    pub(crate) fn gamut(&self) -> ColorGamut {
        match self {
            FrameData::Empty => ColorGamut::Srgb,
            FrameData::Rgba(_, gamut) | FrameData::SharedRgba(_, gamut) => *gamut,
            FrameData::Mips(decoded) => decoded.gamut,
            FrameData::GpuOnly { handle, .. } => handle.meta.gamut,
        }
    }

    pub(crate) fn opaque(&self) -> bool {
        match self {
            FrameData::Empty | FrameData::Rgba(..) | FrameData::SharedRgba(..) => false,
            FrameData::Mips(decoded) => decoded.opaque,
            FrameData::GpuOnly { handle, decoded } => {
                decoded.as_ref().map_or(handle.meta.opaque, |d| d.opaque)
            }
        }
    }

    /// Borrows tightly packed `w × h × 4` RGBA8 bytes for `(level, frame)` when present and matching.
    pub(crate) fn slice(&self, level: usize, frame: usize, w: u32, h: u32) -> Option<&[u8]> {
        let need = rgba_byte_len(w, h)?;
        match self {
            FrameData::Empty => None,
            FrameData::Rgba(rgba, _) => (rgba.len() == need).then_some(rgba.as_slice()),
            FrameData::SharedRgba(rgba, _) => (rgba.len() == need).then_some(rgba.as_ref()),
            FrameData::Mips(decoded) => {
                let mips = match &decoded.motion {
                    Some(motion) => motion.frame_checked(&decoded.mips, frame)?,
                    None if frame == 0 => &decoded.mips,
                    None => return None,
                };
                let mip = mips.get(level)?;
                (mip.width == w && mip.height == h && mip.pixels.len() == need).then_some(mip.pixels.as_ref())
            }
            FrameData::GpuOnly { decoded, .. } => {
                if frame != 0 {
                    return None;
                }
                let decoded = decoded.as_ref()?;
                let mip = decoded.mips.get(level)?;
                (mip.width == w && mip.height == h && mip.pixels.len() == need).then_some(mip.pixels.as_ref())
            }
        }
    }
}

pub(crate) struct Frame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) generation: u64,
    pub(crate) data: FrameData,
    pub(crate) dirty: DirtyHistory,
}

impl Frame {
    fn bump_full(&mut self, mirror: &AtomicU64) {
        self.generation += 1;
        self.dirty.reset_full(self.generation);
        mirror.store(self.generation, Ordering::Release);
    }
}

pub(crate) struct FrameInner {
    pub(crate) source_id: u64,
    pub(crate) frame: Mutex<Frame>,
    /// Mirror of `Frame::generation`, updated under `frame` so `ImageAtlas::hold` checks for
    /// pixel updates without taking the frame lock.
    pub(crate) generation: AtomicU64,
    /// Monotonic latest-wins ticket advanced by `Pixels::replace`/`set`, `store_mips`, and
    /// `ImageCache::rgba_into`, so an older off-thread mip build never overwrites a newer frame.
    ticket: AtomicU64,
    /// Dedicated wake sources belonging to derived `Pixels::with_animation_control` handles.
    derived: crate::animated::control::DerivedSources,
    /// Off-UI-thread GPU residency slot shared with `Image`'s `State` (unset for raw `Pixels`).
    gpu: std::sync::OnceLock<Arc<crate::gpu_upload::GpuResidentSlot>>,
    /// Weak back-reference to the owning `Image` `State` so `ImageAtlas::place` can enqueue
    /// off-UI-thread GPU uploads without creating a reference cycle.
    image_state: std::sync::OnceLock<std::sync::Weak<crate::State>>,
}

impl FrameInner {
    #[inline]
    pub(crate) fn gpu_slot(&self) -> Option<&Arc<crate::gpu_upload::GpuResidentSlot>> {
        self.gpu.get()
    }
}

impl Drop for FrameInner {
    fn drop(&mut self) {
        if crate::residency::gpu_budget_active() {
            crate::residency::on_source_dropped(self.source_id);
        }
    }
}

fn next_pixels_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Weak reference to a `Pixels`' frame storage and live source, used by off-thread
/// [`crate::ImageCache::rgba_into`] jobs so abandoned handles skip mip work.
pub(crate) struct WeakPixels {
    inner: std::sync::Weak<FrameInner>,
    source: std::sync::Weak<rune_core::live::Source>,
}

fn rgba_byte_len(width: u32, height: u32) -> Option<usize> {
    (width as usize).checked_mul(height as usize)?.checked_mul(4)
}

fn straight_srgb_cow(rgba: &[u8], gamut: ColorGamut) -> std::borrow::Cow<'_, [u8]> {
    match gamut {
        ColorGamut::Srgb => std::borrow::Cow::Borrowed(rgba),
        ColorGamut::DisplayP3 => {
            let mut out = rgba.to_vec();
            crate::mips::convert_straight_p3_to_srgb(&mut out);
            std::borrow::Cow::Owned(out)
        }
        ColorGamut::Bt2020 => {
            let mut out = rgba.to_vec();
            crate::mips::convert_straight_bt2020_to_srgb(&mut out);
            std::borrow::Cow::Owned(out)
        }
    }
}

/// A replaceable RGBA image, shared between the producer and the view. Clone it freely.
#[derive(Clone)]
pub struct Pixels {
    pub(crate) id: u64,
    pub(crate) inner: Arc<FrameInner>,
    /// Wakes the windows and overlays whose scene shows this image.
    #[doc(hidden)]
    pub source: Arc<rune_core::live::Source>,
    /// The URL or path an `ImageCache` loaded it from.
    url: Option<Arc<str>>,
    /// The candidates `ImageCache::url_set` chose `url` from, as an HTML `srcset`.
    srcset: Option<Arc<str>>,
    /// The `ImageCache` entry these pixels came from, so the cache still finds it while
    /// anything draws them, and a view that asks for the image again on its next build gets it
    /// back instead of fetching it anew.
    keep: Option<Arc<dyn std::any::Any + Send + Sync>>,
    /// Optional per-view animation transport control attached via
    /// [`Pixels::with_animation_control`].
    pub(crate) control: Option<crate::animated::AnimationControl>,
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (width, height, generation) = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.generation)
        };
        write!(f, "Pixels({}, {}x{}, gen {})", self.id, width, height, generation)
    }
}

impl Default for Pixels {
    fn default() -> Self {
        Self::new()
    }
}

impl Pixels {
    fn with_frame(frame: Frame) -> Pixels {
        let generation = frame.generation;
        let id = next_pixels_id();
        Pixels {
            id,
            inner: Arc::new(FrameInner {
                source_id: id,
                frame: Mutex::new(frame),
                generation: AtomicU64::new(generation),
                ticket: AtomicU64::new(0),
                derived: crate::animated::control::DerivedSources::default(),
                gpu: std::sync::OnceLock::new(),
                image_state: std::sync::OnceLock::new(),
            }),
            source: rune_core::live::Source::new(0),
            url: None,
            srcset: None,
            keep: None,
            control: None,
        }
    }

    pub fn new() -> Pixels {
        Self::with_frame(Frame { width: 0, height: 0, generation: 0, data: FrameData::Empty, dirty: DirtyHistory::full(0) })
    }

    /// Creates a handle owning straight-alpha sRGB RGBA8 bytes (`width * height * 4` bytes,
    /// rows top first) without copying `rgba`.
    ///
    /// Returns an empty handle if `rgba.len()` does not match `width * height * 4` or is empty,
    /// matching [`Pixels::set`].
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Pixels {
        if Some(rgba.len()) != rgba_byte_len(width, height) || rgba.is_empty() {
            return Self::new();
        }
        Self::with_frame(Frame { width, height, generation: 1, data: FrameData::Rgba(Arc::new(rgba), ColorGamut::Srgb), dirty: DirtyHistory::full(1) })
    }

    /// Creates a handle sharing straight-alpha sRGB RGBA8 bytes (`width * height * 4` bytes,
    /// rows top first) from `rgba` with zero CPU copy and zero extra buffer allocation, so a
    /// producer's cache and the view share one buffer and GPU upload reads directly from it.
    ///
    /// Returns an empty handle if `rgba.len()` does not match `width * height * 4` or is empty,
    /// matching [`Pixels::set_shared`].
    pub fn from_shared(width: u32, height: u32, rgba: Arc<[u8]>) -> Pixels {
        if Some(rgba.len()) != rgba_byte_len(width, height) || rgba.is_empty() {
            return Self::new();
        }
        Self::with_frame(Frame { width, height, generation: 1, data: FrameData::SharedRgba(rgba, ColorGamut::Srgb), dirty: DirtyHistory::full(1) })
    }

    pub(crate) fn from_url(url: Option<Arc<str>>, srcset: Option<Arc<str>>) -> Pixels {
        Pixels { url, srcset, ..Pixels::new() }
    }

    pub(crate) fn keeping(mut self, keep: Arc<dyn std::any::Any + Send + Sync>) -> Pixels {
        self.keep = Some(keep);
        self
    }

    pub(crate) fn attach_image_state(
        &self,
        gpu: Arc<crate::gpu_upload::GpuResidentSlot>,
        state: std::sync::Weak<crate::State>,
    ) {
        self.inner.gpu.set(gpu).ok();
        self.inner.image_state.set(state).ok();
    }

    #[inline]
    pub(crate) fn gpu_slot(&self) -> Option<&Arc<crate::gpu_upload::GpuResidentSlot>> {
        self.inner.gpu.get()
    }

    #[inline]
    pub(crate) fn image_state(&self) -> Option<Arc<crate::State>> {
        self.inner.image_state.get().and_then(std::sync::Weak::upgrade)
    }

    /// Returns a derived `Pixels` handle sharing this buffer's decoded frames and cache lifetime,
    /// with its own atlas identity, wake source, and per-view
    /// [`AnimationControl`](crate::AnimationControl).
    ///
    /// Transport mutations on `control` wake only windows and overlays rendering views linked to
    /// `control` via `live_latch`, with zero view rebuilds and without affecting uncontrolled
    /// handles sharing the same underlying image. Transport calls made before async decode
    /// finishes are honored immediately on the first rendered frame.
    pub fn with_animation_control(&self, control: &crate::animated::AnimationControl) -> Pixels {
        let source = rune_core::live::Source::new(0);
        self.inner.derived.add(&source);
        control.attach(&self.inner, &source);
        let decoded = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            match &frame.data {
                FrameData::Mips(decoded) => Some(Arc::clone(decoded)),
                FrameData::Empty | FrameData::Rgba(..) | FrameData::SharedRgba(..) | FrameData::GpuOnly { .. } => None,
            }
        };
        if let Some(decoded) = decoded
            && let Some(motion) = &decoded.motion
        {
            motion.attach_extra_source(&source);
        }
        Pixels {
            id: next_pixels_id(),
            inner: Arc::clone(&self.inner),
            source,
            url: self.url.clone(),
            srcset: self.srcset.clone(),
            keep: self.keep.clone(),
            control: Some(control.clone()),
        }
    }

    pub(crate) fn notify_all(&self) {
        self.source.notify();
        self.inner.derived.notify();
    }

    /// The URL ([`ImageCache::url`](crate::ImageCache::url)) or path
    /// ([`ImageCache::file`](crate::ImageCache::file)) the image was loaded from, as given, so
    /// a page export can point an `<img>` at it.
    pub fn source_url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    /// For an image from [`ImageCache::url_set`](crate::ImageCache::url_set), every size it
    /// chose from, as an HTML `srcset` (`"a-640.avif 640w, a-1280.avif 1280w"`).
    pub fn source_set(&self) -> Option<&str> {
        self.srcset.as_deref()
    }

    /// Runs `f` with the current raw straight-alpha RGBA frame: `(width, height, bytes)`, rows
    /// top first, in [`Pixels::gamut`] primaries without copying the pixel buffer. Returns `None`
    /// when empty or when the handle holds decoded mipmaps (from [`crate::ImageCache`]).
    ///
    /// The frame lock is released before `f` runs, so calling [`Pixels::size`], [`Pixels::set`],
    /// or [`Pixels::replace`] inside `f` does not deadlock and does not block rendering. While
    /// `f` runs, the borrowed slice keeps showing the snapshotted frame even if another call
    /// replaces it.
    ///
    /// # Example
    /// ```
    /// use rune_image::Pixels;
    ///
    /// let pixels = Pixels::new();
    /// pixels.set(2, 1, vec![10, 20, 30, 255, 40, 50, 60, 255]);
    /// let first_red = pixels.with_rgba(|w, h, bytes| {
    ///     assert_eq!((w, h), (2, 1));
    ///     bytes[0]
    /// });
    /// assert_eq!(first_red, Some(10));
    /// ```
    pub fn with_rgba<R>(&self, f: impl FnOnce(u32, u32, &[u8]) -> R) -> Option<R> {
        let (width, height, data) = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            match &frame.data {
                FrameData::Rgba(..) | FrameData::SharedRgba(..) => (frame.width, frame.height, frame.data.clone()),
                FrameData::Empty | FrameData::Mips(_) | FrameData::GpuOnly { .. } => return None,
            }
        };
        match &data {
            FrameData::Rgba(rgba, _) => Some(f(width, height, rgba)),
            FrameData::SharedRgba(rgba, _) => Some(f(width, height, rgba)),
            FrameData::Empty | FrameData::Mips(_) | FrameData::GpuOnly { .. } => None,
        }
    }

    /// Reads the current pixels back as straight-alpha sRGB RGBA8 (`width * height * 4` bytes,
    /// rows top first), whether this handle holds raw RGBA from [`Pixels::set`] /
    /// [`Pixels::replace`] (converting [`ColorGamut::DisplayP3`] frames to clamped sRGB) or
    /// decoded mipmaps from [`crate::ImageCache`]. Returns `None` when empty or not yet decoded.
    ///
    /// Releases the frame lock before copying or converting pixels, so it does not block
    /// rendering. For mip-backed images, follows [`crate::Image::to_rgba`]'s rounding and
    /// SVG intrinsic-size rules.
    ///
    /// ```
    /// use rune_image::Pixels;
    ///
    /// let pixels = Pixels::new();
    /// assert_eq!(pixels.to_rgba(), None);
    /// pixels.set(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 128]);
    /// assert_eq!(pixels.to_rgba(), Some((2, 1, vec![255, 0, 0, 255, 0, 0, 255, 128])));
    /// ```
    pub fn to_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        let (width, height, data) = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        match data {
            FrameData::Empty => None,
            FrameData::Rgba(rgba, gamut) => (width > 0 && height > 0).then(|| (width, height, straight_srgb_cow(&rgba, gamut).into_owned())),
            FrameData::SharedRgba(rgba, gamut) => (width > 0 && height > 0).then(|| (width, height, straight_srgb_cow(&rgba, gamut).into_owned())),
            FrameData::Mips(decoded) => crate::readback::decoded_to_rgba(&decoded),
            FrameData::GpuOnly { decoded, .. } => decoded.as_deref().and_then(crate::readback::decoded_to_rgba),
        }
    }

    /// Borrows the current frame's pixels (straight sRGB RGBA or mip-0 linear-premultiplied sRGB;
    /// [`ColorGamut::DisplayP3`] frames convert to clamped sRGB) for off-thread un-premultiplication
    /// and PNG encoding on web.
    #[doc(hidden)]
    pub fn with_copy_pixels<R>(&self, f: impl FnOnce(crate::CopyPixels<'_>) -> R) -> Option<R> {
        let (width, height, data) = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        match data {
            FrameData::Empty => None,
            FrameData::Rgba(rgba, gamut) => (width > 0 && height > 0).then(|| {
                f(crate::CopyPixels::Straight { width, height, bytes: straight_srgb_cow(&rgba, gamut) })
            }),
            FrameData::SharedRgba(rgba, gamut) => (width > 0 && height > 0).then(|| {
                f(crate::CopyPixels::Straight { width, height, bytes: straight_srgb_cow(&rgba, gamut) })
            }),
            FrameData::Mips(decoded) => crate::readback::with_decoded_copy_pixels(&decoded, f),
            FrameData::GpuOnly { decoded, .. } => decoded.as_deref().and_then(|d| crate::readback::with_decoded_copy_pixels(d, f)),
        }
    }

    pub fn size(&self) -> (u32, u32) {
        let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        (frame.width, frame.height)
    }

    /// Colour gamut of the stored pixels (`ColorGamut::DisplayP3` for decoded Display P3 images
    /// and frames tagged via [`Pixels::set_gamut`], [`Pixels::set_shared_gamut`], or
    /// [`Pixels::replace_gamut`]; `ColorGamut::Srgb` for sRGB images, default caller-supplied
    /// buffers, or empty handles).
    pub fn gamut(&self) -> ColorGamut {
        self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data.gamut()
    }

    #[doc(hidden)]
    pub fn signature(&self) -> (u64, u64) {
        let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        (self.id, frame.generation)
    }

    /// The image's RGBA bytes as [`Pixels::set`] gave them (empty for a decoded image's mips).
    #[doc(hidden)]
    pub fn rgba(&self) -> Vec<u8> {
        let data = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data.clone();
        match data {
            FrameData::Rgba(rgba, _) => (*rgba).clone(),
            FrameData::SharedRgba(rgba, _) => rgba.to_vec(),
            FrameData::Empty | FrameData::Mips(_) | FrameData::GpuOnly { .. } => Vec::new(),
        }
    }

    /// Holds the frame lock until dropped, so tests can pause a concurrent pixel update.
    #[cfg(test)]
    pub(crate) fn hold_frame(&self) -> impl Drop + '_ {
        self.inner.frame.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Weak handle to the current streaming RGBA buffer, so tests can verify reference counts.
    #[cfg(test)]
    fn rgba_weak(&self) -> Option<std::sync::Weak<Vec<u8>>> {
        match &self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data {
            FrameData::Rgba(rgba, _) => Some(Arc::downgrade(rgba)),
            FrameData::Empty | FrameData::SharedRgba(..) | FrameData::Mips(_) | FrameData::GpuOnly { .. } => None,
        }
    }

    /// Raw pointer to the current streaming `Arc<Vec<u8>>` without taking a `Weak` count, so
    /// tests can verify in-place `Arc` reuse.
    #[cfg(test)]
    fn rgba_arc_ptr(&self) -> Option<*const Vec<u8>> {
        match &self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data {
            FrameData::Rgba(rgba, _) => Some(Arc::as_ptr(rgba)),
            FrameData::Empty | FrameData::SharedRgba(..) | FrameData::Mips(_) | FrameData::GpuOnly { .. } => None,
        }
    }
}

#[doc(hidden)]
pub use crate::place::{fit, fit_in, fit_in_exact};

#[cfg(test)]
#[path = "pixels_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "pixels/gamut_tests.rs"]
mod gamut_tests;
#[cfg(test)]
#[path = "pixels/update_rects_tests.rs"]
mod update_rects_tests;
