//! Pixel buffers an app replaces at will (a CPU-shaded HUD frame, a video frame), drawn by
//! `El::pixels`. Each runtime keeps a CPU-side RGBA atlas the renderer uploads by dirty rows,
//! like the glyph atlas, allocated only once an element shows pixels.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub mod convert;
mod dirty;

pub use convert::*;
pub(crate) use dirty::{DirtyHistory, clip_rects, copy_subrects, extract_subrect, rect_contains};
pub use crate::atlas::*;
pub(crate) use crate::atlas::IMAGE_PAGE_START_ROWS;
use crate::ColorGamut;
#[cfg(test)]
use crate::place::ImageFilter;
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
}

impl FrameData {
    pub(crate) fn gamut(&self) -> ColorGamut {
        match self {
            FrameData::Empty => ColorGamut::Srgb,
            FrameData::Rgba(_, gamut) | FrameData::SharedRgba(_, gamut) => *gamut,
            FrameData::Mips(decoded) => decoded.gamut,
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
                    None if frame == 0 => &decoded.mips[..],
                    None => return None,
                };
                let mip = mips.get(level)?;
                (mip.width == w && mip.height == h && mip.pixels.len() == need).then_some(mip.pixels.as_slice())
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
    pub(crate) frame: Mutex<Frame>,
    /// Mirror of `Frame::generation`, updated under `frame` so `ImageAtlas::hold` checks for
    /// pixel updates without taking the frame lock.
    pub(crate) generation: AtomicU64,
    /// Monotonic latest-wins ticket advanced by `Pixels::replace`/`set`, `store_mips`, and
    /// `ImageCache::rgba_into`, so an older off-thread mip build never overwrites a newer frame.
    ticket: AtomicU64,
    /// Dedicated wake sources belonging to derived `Pixels::with_animation_control` handles.
    derived: crate::animated::control::DerivedSources,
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

impl WeakPixels {
    pub(crate) fn is_current(&self, ticket: u64) -> bool {
        self.inner.upgrade().is_some_and(|inner| inner.ticket.load(Ordering::Acquire) == ticket)
    }

    pub(crate) fn store_mips_if_current(&self, ticket: u64, mips: Arc<crate::Decoded>) -> bool {
        let (Some(inner), Some(source)) = (self.inner.upgrade(), self.source.upgrade()) else {
            return false;
        };
        store_mips_if_current_inner(&inner, &source, ticket, mips)
    }
}

fn rgba_byte_len(width: u32, height: u32) -> Option<usize> {
    (width as usize).checked_mul(height as usize)?.checked_mul(4)
}

fn reclaim_rgba(replaced: FrameData) -> Vec<u8> {
    match replaced {
        FrameData::Rgba(arc, _) => Arc::into_inner(arc).unwrap_or_default(),
        FrameData::Empty | FrameData::SharedRgba(..) | FrameData::Mips(_) => Vec::new(),
    }
}

fn straight_srgb_cow(rgba: &[u8], gamut: ColorGamut) -> std::borrow::Cow<'_, [u8]> {
    match gamut {
        ColorGamut::Srgb => std::borrow::Cow::Borrowed(rgba),
        ColorGamut::DisplayP3 => {
            let mut out = rgba.to_vec();
            crate::mips::convert_straight_p3_to_srgb(&mut out);
            std::borrow::Cow::Owned(out)
        }
    }
}

fn store_mips_if_current_inner(
    inner: &FrameInner,
    source: &rune_core::live::Source,
    ticket: u64,
    mips: Arc<crate::Decoded>,
) -> bool {
    let (width, height) = (mips.mips[0].width, mips.mips[0].height);
    let replaced = {
        let mut frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        if inner.ticket.load(Ordering::Acquire) != ticket {
            drop(frame);
            return false;
        }
        frame.width = width;
        frame.height = height;
        frame.bump_full(&inner.generation);
        std::mem::replace(&mut frame.data, FrameData::Mips(mips))
    };
    drop(replaced);
    source.notify();
    inner.derived.notify();
    true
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
        Pixels {
            id: next_pixels_id(),
            inner: Arc::new(FrameInner {
                frame: Mutex::new(frame),
                generation: AtomicU64::new(generation),
                ticket: AtomicU64::new(0),
                derived: crate::animated::control::DerivedSources::default(),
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
                FrameData::Empty | FrameData::Rgba(..) | FrameData::SharedRgba(..) => None,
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

    /// Replaces the image: `rgba` is `width * height` straight-alpha sRGB pixels, rows top
    /// first. Call it from any thread: it wakes only the windows and overlays showing the
    /// image, and their next frame uploads it. Sets between two frames coalesce into one wake
    /// and one upload of the latest image; a hidden or covered window catches up when it shows
    /// again. This is the streaming path: no decoding or mip generation, and a same-size
    /// frame reuses its atlas slot.
    ///
    /// To recycle the previous frame's buffer instead of dropping it, use [`Pixels::replace`].
    /// To build downscaling mipmaps off the main thread into this handle, use
    /// [`crate::ImageCache::rgba_into`].
    pub fn set(&self, width: u32, height: u32, rgba: Vec<u8>) {
        self.set_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    /// Like [`Pixels::set`], tagging the straight-alpha RGBA8 frame with `gamut` (all variants
    /// share the sRGB transfer curve). Passing an empty buffer clears the handle and resets
    /// [`Pixels::gamut`] to [`ColorGamut::Srgb`].
    pub fn set_gamut(&self, width: u32, height: u32, rgba: Vec<u8>, gamut: ColorGamut) {
        drop(self.replace_gamut(width, height, rgba, gamut));
    }

    /// Replaces the image with a shared straight-alpha sRGB RGBA8 buffer (`width * height * 4`
    /// bytes, rows top first) without copying the bytes or allocating another backing buffer.
    ///
    /// Call from any thread: like [`Pixels::set`], it wakes windows and overlays showing this
    /// handle, coalesces rapid updates, and uploads directly from the shared buffer in GPU-backed
    /// atlases. A buffer whose length is not `width * height * 4` is dropped without publishing
    /// a frame or displacing the previous one; passing an empty buffer clears the handle.
    pub fn set_shared(&self, width: u32, height: u32, rgba: Arc<[u8]>) {
        self.set_shared_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    /// Like [`Pixels::set_shared`], tagging the shared straight-alpha RGBA8 frame with `gamut`
    /// (all variants share the sRGB transfer curve). Passing an empty buffer clears the handle
    /// and resets [`Pixels::gamut`] to [`ColorGamut::Srgb`].
    pub fn set_shared_gamut(&self, width: u32, height: u32, rgba: Arc<[u8]>, gamut: ColorGamut) {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return;
        }
        let data = if rgba.is_empty() { FrameData::Empty } else { FrameData::SharedRgba(rgba, gamut) };
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.width = width;
            frame.height = height;
            frame.bump_full(&self.inner.generation);
            std::mem::replace(&mut frame.data, data)
        };
        drop(replaced);
        self.source.notify();
    }

    /// Replaces the image like [`Pixels::set`] and returns the buffer the previous frame held,
    /// so a streaming producer can refill and reuse it without allocating a new buffer every
    /// frame.
    ///
    /// Returns an empty `Vec` on the first frame, when replacing decoded mipmaps or a shared
    /// buffer, or while an in-flight render copy or [`Pixels::with_rgba`] borrow still holds
    /// the previous buffer (that buffer is freed once the reader finishes). No spare buffer is
    /// retained inside `Pixels` when idle.
    ///
    /// A buffer whose length is not `width * height * 4` is dropped without publishing a
    /// frame, so a malformed frame from a codec never panics the caller and never displaces a
    /// good one.
    ///
    /// # Example
    /// ```
    /// use rune_image::Pixels;
    ///
    /// let pixels = Pixels::new();
    /// let mut spare = pixels.replace(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    /// assert!(spare.is_empty());
    /// spare.resize(8, 0);
    /// let recycled = pixels.replace(2, 1, spare);
    /// assert_eq!(recycled.len(), 8);
    /// ```
    pub fn replace(&self, width: u32, height: u32, rgba: Vec<u8>) -> Vec<u8> {
        self.replace_gamut(width, height, rgba, ColorGamut::Srgb)
    }

    /// Like [`Pixels::replace`], tagging the straight-alpha RGBA8 frame with `gamut` (all
    /// variants share the sRGB transfer curve). Updates the stored gamut in place when recycling
    /// an unshared buffer, and resets [`Pixels::gamut`] to [`ColorGamut::Srgb`] when cleared.
    pub fn replace_gamut(&self, width: u32, height: u32, rgba: Vec<u8>, gamut: ColorGamut) -> Vec<u8> {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return Vec::new();
        }
        if rgba.is_empty() {
            let replaced = {
                let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                self.advance_ticket();
                frame.width = width;
                frame.height = height;
                frame.bump_full(&self.inner.generation);
                std::mem::replace(&mut frame.data, FrameData::Empty)
            };
            let old = reclaim_rgba(replaced);
            self.source.notify();
            return old;
        }
        // Fast path: when no reader holds a clone of the current Arc, swap the Vec in place so
        // steady-state streaming allocates nothing per update.
        let (rgba, old_vec) = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            if let FrameData::Rgba(arc, stored_gamut) = &mut frame.data
                && let Some(slot) = Arc::get_mut(arc)
            {
                self.advance_ticket();
                let old = std::mem::replace(slot, rgba);
                *stored_gamut = gamut;
                frame.width = width;
                frame.height = height;
                frame.bump_full(&self.inner.generation);
                (None, Some(old))
            } else {
                (Some(rgba), None)
            }
        };
        if let Some(old) = old_vec {
            self.source.notify();
            return old;
        }
        // Slow path: first frame, replacing mips, or an in-flight copy/borrow holds the old Arc.
        // Allocate the new Arc outside the lock, then swap it in and reclaim or drop the replaced
        // holder outside the lock.
        let data = FrameData::Rgba(Arc::new(rgba.unwrap()), gamut);
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.width = width;
            frame.height = height;
            frame.bump_full(&self.inner.generation);
            std::mem::replace(&mut frame.data, data)
        };
        let old = reclaim_rgba(replaced);
        self.source.notify();
        old
    }

    /// Copies only the listed `rects` (`[x, y, width, height]` in texels) from a full
    /// straight-alpha sRGB RGBA8 framebuffer `src` (`width * height * 4` bytes, rows top first)
    /// and uploads only those dirty regions on the next frame.
    ///
    /// Falls back to a full frame replace on the initial frame, on resize, when replacing decoded
    /// mipmaps, or when clearing to an empty size (`width == 0 || height == 0`). Rectangles
    /// extending past `(width, height)` are clipped to the frame bounds; empty or out-of-bounds
    /// rectangles are ignored. On a same-size RGBA frame, if no clipped rectangle is non-empty,
    /// nothing is copied and no window is woken.
    ///
    /// As with [`Pixels::set`], a `src` slice whose length is not `width * height * 4` is dropped
    /// without publishing a frame or displacing the previous one.
    pub fn update_rects(&self, width: u32, height: u32, src: &[u8], rects: &[[u32; 4]]) {
        let Some(need) = rgba_byte_len(width, height) else {
            return;
        };
        if src.len() != need {
            return;
        }
        if need == 0 {
            self.set(width, height, Vec::new());
            return;
        }
        let clipped = clip_rects(width, height, rects);
        loop {
            let cow_snapshot = {
                let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                let same_size = frame.width == width && frame.height == height;
                if !same_size || matches!(frame.data, FrameData::Empty | FrameData::Mips(_)) {
                    drop(frame);
                    self.set(width, height, src.to_vec());
                    return;
                }
                if clipped.is_empty() {
                    return;
                }
                if let FrameData::Rgba(arc, _) = &mut frame.data
                    && let Some(dst) = Arc::get_mut(arc)
                {
                    copy_subrects(dst, src, width, &clipped);
                    self.advance_ticket();
                    frame.generation += 1;
                    let generation = frame.generation;
                    frame.dirty.record(generation, &clipped, width, height);
                    self.inner.generation.store(generation, Ordering::Release);
                    drop(frame);
                    self.source.notify();
                    return;
                }
                (frame.generation, frame.data.clone())
            };
            // Copy-on-write path when a reader holds the current Arc or previous data was SharedRgba:
            // clone and patch outside the lock, then swap in if the generation has not moved.
            let (mut next_buf, gamut) = match &cow_snapshot.1 {
                FrameData::Rgba(rgba, gamut) => ((**rgba).clone(), *gamut),
                FrameData::SharedRgba(rgba, gamut) => (rgba.to_vec(), *gamut),
                FrameData::Empty | FrameData::Mips(_) => continue,
            };
            copy_subrects(&mut next_buf, src, width, &clipped);
            let next_data = FrameData::Rgba(Arc::new(next_buf), gamut);
            let replaced = {
                let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                if frame.generation != cow_snapshot.0 {
                    continue;
                }
                self.advance_ticket();
                frame.generation += 1;
                let generation = frame.generation;
                frame.dirty.record(generation, &clipped, width, height);
                self.inner.generation.store(generation, Ordering::Release);
                std::mem::replace(&mut frame.data, next_data)
            };
            drop(replaced);
            self.source.notify();
            return;
        }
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
                FrameData::Empty | FrameData::Mips(_) => return None,
            }
        };
        match &data {
            FrameData::Rgba(rgba, _) => Some(f(width, height, rgba)),
            FrameData::SharedRgba(rgba, _) => Some(f(width, height, rgba)),
            FrameData::Empty | FrameData::Mips(_) => None,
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
        }
    }

    pub(crate) fn advance_ticket(&self) -> u64 {
        self.inner.ticket.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn downgrade(&self) -> WeakPixels {
        WeakPixels {
            inner: Arc::downgrade(&self.inner),
            source: Arc::downgrade(&self.source),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn store_mips_if_current(&self, ticket: u64, mips: Arc<crate::Decoded>) -> bool {
        store_mips_if_current_inner(&self.inner, &self.source, ticket, mips)
    }

    /// Stores `mips` without notifying subscribers, so [`crate::Image::finish`] can publish
    /// `decoded` before waking windows (`Image::wait` and `is_ready` see the pixels, and woken
    /// windows see `is_ready` and `size`).
    pub(crate) fn store_mips(&self, mips: Arc<crate::Decoded>) {
        if let Some(motion) = &mips.motion {
            motion.attach_source(&self.source);
        }
        let (width, height) = (mips.mips[0].width, mips.mips[0].height);
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.width = width;
            frame.height = height;
            frame.bump_full(&self.inner.generation);
            std::mem::replace(&mut frame.data, FrameData::Mips(Arc::clone(&mips)))
        };
        drop(replaced);
        // Attach derived sources after publishing `frame.data` so a concurrent
        // `with_animation_control` either sees `Mips` or is observed here.
        if let Some(motion) = &mips.motion {
            self.inner.derived.attach_to_motion(motion);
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
            FrameData::Empty | FrameData::Mips(_) => Vec::new(),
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
            FrameData::Empty | FrameData::SharedRgba(..) | FrameData::Mips(_) => None,
        }
    }

    /// Raw pointer to the current streaming `Arc<Vec<u8>>` without taking a `Weak` count, so
    /// tests can verify in-place `Arc` reuse.
    #[cfg(test)]
    fn rgba_arc_ptr(&self) -> Option<*const Vec<u8>> {
        match &self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data {
            FrameData::Rgba(rgba, _) => Some(Arc::as_ptr(rgba)),
            FrameData::Empty | FrameData::SharedRgba(..) | FrameData::Mips(_) => None,
        }
    }
}

/// Where an image of `size` texels draws in `rect` ([x, y, w, h], device pixels) and which window
/// of it shows, as fractions [x0, y0, x1, y1]. `None` stretches; `Fit` letterboxes (on whole
/// pixels at unscaled rest, continuous while scaled); `Fill` keeps the rect and crops the
/// overflow. Spare space and overflow split by `place`'s anchor (centred by default); an unscaled
/// place draws one texel per pixel and crops or leaves the rest empty.
#[doc(hidden)]
pub fn fit(
    fit: Option<SurfaceFit>,
    place: SurfacePlace,
    rect: [f32; 4],
    size: (u32, u32),
) -> ([f32; 4], [f32; 4]) {
    fit_in(fit, place, rect, size, 1.0)
}

#[doc(hidden)]
pub fn fit_in(
    fit: Option<SurfaceFit>,
    place: SurfacePlace,
    rect: [f32; 4],
    size: (u32, u32),
    snap_weight: f32,
) -> ([f32; 4], [f32; 4]) {
    let whole = [0.0, 0.0, 1.0, 1.0];
    let [x, y, w, h] = rect;
    let (iw, ih) = (size.0 as f32, size.1 as f32);
    if fit.is_none() || iw <= 0.0 || ih <= 0.0 || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return (rect, whole);
    }
    let [kx, ky] = place.share();
    let u = if (w - w.round()).abs() < 1.0 / 512.0 && (h - h.round()).abs() < 1.0 / 512.0 && !snap_weight.is_nan() {
        snap_weight.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let blend = |exact: [f32; 4], snapped: [f32; 4]| {
        if u <= 0.0 {
            exact
        } else if u >= 1.0 {
            snapped
        } else {
            std::array::from_fn(|i| exact[i] + (snapped[i] - exact[i]) * u)
        }
    };
    if place.unscaled {
        let (dw, dh) = (iw.min(w), ih.min(h));
        let (sx, sy) = (dw / iw, dh / ih);
        let ((x0, x1), (y0, y1)) = (window(sx, kx), window(sy, ky));
        let exact = [x + (w - dw) * kx, y + (h - dh) * ky, dw, dh];
        let snapped = [x + ((w - dw) * kx).round(), y + ((h - dh) * ky).round(), dw, dh];
        return (blend(exact, snapped), [x0, y0, x1, y1]);
    }
    if fit == Some(SurfaceFit::Fit) {
        let k = (w / iw).min(h / ih);
        let (min_w, min_h) = (w.min(1.0), h.min(1.0));
        let (dw, dh) = ((iw * k).clamp(min_w, w), (ih * k).clamp(min_h, h));
        let exact = [x + (w - dw) * kx, y + (h - dh) * ky, dw, dh];
        if u <= 0.0 {
            return (exact, whole);
        }
        let (sw, sh) = ((iw * k).round().clamp(min_w, w), (ih * k).round().clamp(min_h, h));
        let snapped = [x + ((w - sw) * kx).round(), y + ((h - sh) * ky).round(), sw, sh];
        return (blend(exact, snapped), whole);
    }
    let k = (w / iw).max(h / ih);
    if !(k > 0.0 && k.is_finite()) { return (rect, whole); }
    let (sx, sy) = ((w / (iw * k)).clamp(0.0, 1.0), (h / (ih * k)).clamp(0.0, 1.0));
    let ((x0, x1), (y0, y1)) = (window(sx, kx), window(sy, ky));
    (rect, [x0, y0, x1, y1])
}

/// The visible fraction `[a, b]` of an axis when `span` of it shows and `share` of the hidden part lies before.
fn window(span: f32, share: f32) -> (f32, f32) {
    if share == 0.5 { return ((1.0 - span) * 0.5, (1.0 + span) * 0.5); }
    let a = (1.0 - span) * share;
    (a, a + span)
}

#[cfg(test)]
#[path = "pixels_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "pixels/gamut_tests.rs"]
mod gamut_tests;
#[cfg(test)]
#[path = "pixels/update_rects_tests.rs"]
mod update_rects_tests;
