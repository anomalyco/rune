//! Pixel buffers an app replaces at will (a CPU-shaded HUD frame, a video frame), drawn by
//! `El::pixels`. Each runtime keeps a CPU-side RGBA atlas the renderer uploads by dirty rows,
//! like the glyph atlas, allocated only once an element shows pixels.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::place::{ImageFilter, SurfaceFit, SurfacePlace};
use crate::slots::{Slot, Slots};

pub const IMAGE_ATLAS_SIZE: u32 = 1024;
/// Maximum retained atlas pages when evicting unshown slots across frames.
pub const IMAGE_ATLAS_MAX_PAGES: usize = 16;
/// Maximum retained decoded CPU pixel bytes across atlas pages (64 MiB: 16 full 1024×1024 pages).
pub const IMAGE_ATLAS_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Maximum retained slot entries in the atlas.
pub const IMAGE_ATLAS_MAX_SLOTS: usize = 4096;

/// The largest texture side of any GPU that draws images in this process (`limit_side`).
static LIMIT: AtomicU32 = AtomicU32::new(crate::MAX_SIDE);

/// Says a GPU draws images here whose textures are at most `side` texels a side. The atlas then
/// places nothing larger: a decoded image draws from its largest mip that fits.
pub fn limit_side(side: u32) {
    LIMIT.fetch_min(side.max(1), Ordering::Relaxed);
}

/// The largest side the atlas places.
pub fn max_side() -> u32 {
    LIMIT.load(Ordering::Relaxed)
}
/// Rows a shelf page starts with (`ImagePage::new`).
pub(crate) const IMAGE_PAGE_START_ROWS: u32 = 128;

/// Backing bytes for one frame. Shared through `Arc` so `ImageAtlas::place_at` copies outside
/// the frame lock without blocking `Pixels::set`. Peak memory for a streaming `Pixels` is at
/// most two RGBA buffers: the current frame in `Frame` plus one in-flight snapshot held on
/// `place_at`'s stack when `set` runs concurrently (any further `set` drops the uncopied
/// intermediate frame immediately, and the snapshot drops before `place_at` returns).
#[derive(Clone)]
pub(crate) enum FrameData {
    Empty,
    Rgba(Arc<Vec<u8>>),
    SharedRgba(Arc<[u8]>),
    Mips(Arc<crate::Decoded>),
}

impl FrameData {
    /// Borrows tightly packed `w × h × 4` RGBA8 bytes for `(level, frame)` when present and matching.
    pub(crate) fn slice(&self, level: usize, frame: usize, w: u32, h: u32) -> Option<&[u8]> {
        let need = rgba_byte_len(w, h)?;
        match self {
            FrameData::Empty => None,
            FrameData::Rgba(rgba) => (rgba.len() == need).then_some(rgba.as_slice()),
            FrameData::SharedRgba(rgba) => (rgba.len() == need).then_some(rgba.as_ref()),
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

struct Frame {
    width: u32,
    height: u32,
    generation: u64,
    data: FrameData,
}

pub(crate) struct FrameInner {
    frame: Mutex<Frame>,
    /// Monotonic latest-wins ticket advanced by `Pixels::replace`/`set`, `store_mips`, and
    /// `ImageCache::rgba_into`, so an older off-thread mip build never overwrites a newer frame.
    ticket: AtomicU64,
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
        FrameData::Rgba(arc) => Arc::into_inner(arc).unwrap_or_default(),
        FrameData::Empty | FrameData::SharedRgba(_) | FrameData::Mips(_) => Vec::new(),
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
        frame.generation += 1;
        std::mem::replace(&mut frame.data, FrameData::Mips(mips))
    };
    drop(replaced);
    source.notify();
    true
}

/// A replaceable RGBA image, shared between the producer and the view. Clone it freely.
#[derive(Clone)]
pub struct Pixels {
    id: u64,
    inner: Arc<FrameInner>,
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
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Pixels {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            inner: Arc::new(FrameInner {
                frame: Mutex::new(frame),
                ticket: AtomicU64::new(0),
            }),
            source: rune_core::live::Source::new(0),
            url: None,
            srcset: None,
            keep: None,
        }
    }

    pub fn new() -> Pixels {
        Self::with_frame(Frame { width: 0, height: 0, generation: 0, data: FrameData::Empty })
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
        Self::with_frame(Frame { width, height, generation: 1, data: FrameData::Rgba(Arc::new(rgba)) })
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
        Self::with_frame(Frame { width, height, generation: 1, data: FrameData::SharedRgba(rgba) })
    }

    pub(crate) fn from_url(url: Option<Arc<str>>, srcset: Option<Arc<str>>) -> Pixels {
        Pixels { url, srcset, ..Pixels::new() }
    }

    pub(crate) fn keeping(mut self, keep: Arc<dyn std::any::Any + Send + Sync>) -> Pixels {
        self.keep = Some(keep);
        self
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
        let _ = self.replace(width, height, rgba);
    }

    /// Replaces the image like [`Pixels::set`] and returns the buffer the previous frame held,
    /// so a streaming producer can refill and reuse it without allocating a new buffer every
    /// frame.
    ///
    /// Returns an empty `Vec` on the first frame, when replacing decoded mipmaps, or while an
    /// in-flight render copy or [`Pixels::with_rgba`] borrow still holds the previous buffer
    /// (that buffer is freed once the reader finishes). No spare buffer is retained inside
    /// `Pixels` when idle.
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
    /// Replaces the image with a shared straight-alpha sRGB RGBA8 buffer (`width * height * 4`
    /// bytes, rows top first) without copying the bytes or allocating another backing buffer.
    ///
    /// Call from any thread: like [`Pixels::set`], it wakes windows and overlays showing this
    /// handle, coalesces rapid updates, and uploads directly from the shared buffer in GPU-backed
    /// atlases. A buffer whose length is not `width * height * 4` is dropped without publishing
    /// a frame or displacing the previous one; passing an empty buffer clears the handle.
    pub fn set_shared(&self, width: u32, height: u32, rgba: Arc<[u8]>) {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return;
        }
        let data = if rgba.is_empty() { FrameData::Empty } else { FrameData::SharedRgba(rgba) };
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.width = width;
            frame.height = height;
            frame.generation += 1;
            std::mem::replace(&mut frame.data, data)
        };
        drop(replaced);
        self.source.notify();
    }

    pub fn replace(&self, width: u32, height: u32, rgba: Vec<u8>) -> Vec<u8> {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return Vec::new();
        }
        if rgba.is_empty() {
            let replaced = {
                let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                self.advance_ticket();
                frame.width = width;
                frame.height = height;
                frame.generation += 1;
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
            if let FrameData::Rgba(arc) = &mut frame.data
                && let Some(slot) = Arc::get_mut(arc)
            {
                self.advance_ticket();
                let old = std::mem::replace(slot, rgba);
                frame.width = width;
                frame.height = height;
                frame.generation += 1;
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
        let data = FrameData::Rgba(Arc::new(rgba.unwrap()));
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.width = width;
            frame.height = height;
            frame.generation += 1;
            std::mem::replace(&mut frame.data, data)
        };
        let old = reclaim_rgba(replaced);
        self.source.notify();
        old
    }

    /// Runs `f` with the current straight-alpha sRGB RGBA frame: `(width, height, bytes)`, rows
    /// top first, without copying the pixel buffer. Returns `None` when empty or when the handle
    /// holds decoded mipmaps (from [`crate::ImageCache`]).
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
                FrameData::Rgba(_) | FrameData::SharedRgba(_) => (frame.width, frame.height, frame.data.clone()),
                FrameData::Empty | FrameData::Mips(_) => return None,
            }
        };
        match &data {
            FrameData::Rgba(rgba) => Some(f(width, height, rgba)),
            FrameData::SharedRgba(rgba) => Some(f(width, height, rgba)),
            FrameData::Empty | FrameData::Mips(_) => None,
        }
    }

    /// Reads the current pixels back as straight-alpha sRGB RGBA8 (`width * height * 4` bytes,
    /// rows top first), whether this handle holds raw RGBA from [`Pixels::set`] /
    /// [`Pixels::replace`] or decoded mipmaps from [`crate::ImageCache`]. Returns `None` when
    /// empty or not yet decoded.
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
            FrameData::Rgba(rgba) => (width > 0 && height > 0).then(|| (width, height, (*rgba).clone())),
            FrameData::SharedRgba(rgba) => (width > 0 && height > 0).then(|| (width, height, rgba.to_vec())),
            FrameData::Mips(decoded) => crate::readback::decoded_to_rgba(&decoded),
        }
    }

    /// Borrows the current frame's pixels (straight RGBA or mip-0 linear-premultiplied) for
    /// off-thread un-premultiplication and PNG encoding on web.
    #[doc(hidden)]
    pub fn with_copy_pixels<R>(&self, f: impl FnOnce(crate::CopyPixels<'_>) -> R) -> Option<R> {
        let (width, height, data) = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        match data {
            FrameData::Empty => None,
            FrameData::Rgba(rgba) => (width > 0 && height > 0).then(|| {
                f(crate::CopyPixels::Straight { width, height, bytes: std::borrow::Cow::Borrowed(&rgba) })
            }),
            FrameData::SharedRgba(rgba) => (width > 0 && height > 0).then(|| {
                f(crate::CopyPixels::Straight { width, height, bytes: std::borrow::Cow::Borrowed(&rgba) })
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
            frame.generation += 1;
            std::mem::replace(&mut frame.data, FrameData::Mips(mips))
        };
        drop(replaced);
    }

    pub fn size(&self) -> (u32, u32) {
        let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        (frame.width, frame.height)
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
            FrameData::Rgba(rgba) => (*rgba).clone(),
            FrameData::SharedRgba(rgba) => rgba.to_vec(),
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
            FrameData::Rgba(rgba) => Some(Arc::downgrade(rgba)),
            FrameData::Empty | FrameData::SharedRgba(_) | FrameData::Mips(_) => None,
        }
    }

    /// Raw pointer to the current streaming `Arc<Vec<u8>>` without taking a `Weak` count, so
    /// tests can verify in-place `Arc` reuse.
    #[cfg(test)]
    fn rgba_arc_ptr(&self) -> Option<*const Vec<u8>> {
        match &self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data {
            FrameData::Rgba(rgba) => Some(Arc::as_ptr(rgba)),
            FrameData::Empty | FrameData::SharedRgba(_) | FrameData::Mips(_) => None,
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

pub use crate::shelf::ImagePage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub rect: [u32; 4],
    pub page: usize,
    pub premultiplied: bool,
}

/// Whether `ImageAtlas` retains a full-page CPU copy (`ImagePage::data`) beside GPU textures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backing {
    /// Keep `ImagePage::data` for CPU painting (`cpu_boot::Scene`) and standalone atlas inspection.
    #[default]
    Cpu,
    /// Do not retain `ImagePage::data`: stage dirty rectangles directly from `Pixels` on GPU
    /// upload, and re-upload live slots from `Pixels` after texture resize, hide/wake, or device loss.
    Gpu,
}

/// Animation playback clock anchor and optional handle to trim a streamed decoder when evicted.
struct AnimTrack {
    start: f64,
    #[cfg(not(target_arch = "wasm32"))]
    stream: Option<std::sync::Weak<crate::animated::StreamMotion>>,
}

impl AnimTrack {
    fn new(start: f64, _motion: &crate::animated::Motion) -> Self {
        Self {
            start,
            #[cfg(not(target_arch = "wasm32"))]
            stream: _motion.stream_weak(),
        }
    }

    fn trim(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(stream) = self.stream.as_ref().and_then(std::sync::Weak::upgrade) {
            stream.trim();
        }
    }
}

/// Streaming buffers keep one slot. Static images keep a slot per sampled mip level.
#[derive(Default)]
pub struct ImageAtlas {
    pub pages: Vec<ImagePage>,
    slots: Slots,
    /// When each animated image drawn here started playing, on the animation clock: its first
    /// draw, kept while the atlas holds it.
    starts: HashMap<u64, AnimTrack>,
    /// Monotonic frame counter advanced by `end_frame`, used for LRU eviction.
    frame: u64,
    /// Rects of touched slots replaced by a mid-frame resize, held until the frame finishes drawing.
    deferred_this_frame: Vec<(usize, u32, u32, u32)>,
    /// Deferred rects from the previous frame, released on the next `end_frame` or `rest`.
    deferred_prev_frame: Vec<(usize, u32, u32, u32)>,
    /// Page-backing mode: `Backing::Cpu` keeps `ImagePage::data`; `Backing::Gpu` drops it and
    /// uploads dirty rectangles directly from `Pixels`.
    backing: Backing,
    /// Frames copied in so far, so the idle meter sees new pixels in a slot it already drew.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub copies: u64,
    /// How long the last `place_at` call held `pixels.frame`.
    #[cfg(test)]
    last_lock_hold: std::time::Duration,
}

impl ImageAtlas {
    /// The atlas origin and size of `pixels`, copying a new frame in when it changed. None while
    /// it's empty or doesn't fit.
    pub fn place(&mut self, pixels: &Pixels, drawn: [f32; 2]) -> Option<Placed> {
        self.place_at(pixels, drawn, None).map(|(placed, _)| placed)
    }

    /// [`Self::place`] at `now` on the animation clock: an animated image shows the frame for
    /// the time since it was first drawn here, and says when (on the same clock) the next one
    /// shows, or `None` for a still or an animation that has stopped. `None` for `now` shows
    /// an animation's first frame.
    #[doc(hidden)]
    pub fn place_at(&mut self, pixels: &Pixels, drawn: [f32; 2], now: Option<f64>) -> Option<(Placed, Option<f64>)> {
        self.place_at_filtered(pixels, drawn, now, ImageFilter::Linear)
    }

    /// [`Self::place_at`] with an explicit sampling filter: [`ImageFilter::Nearest`] selects mip
    /// level 0 (the highest level within `max_side()`) instead of linear-prefiltered downsampled
    /// mips so crisp pixel edges stay sharp even when scaled down.
    #[doc(hidden)]
    pub fn place_at_filtered(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        filter: ImageFilter,
    ) -> Option<(Placed, Option<f64>)> {
        self.place_at_inner(pixels, drawn, now, filter, |_| {})
    }

    #[cfg(test)]
    fn place_at_with_copy_hook(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        on_copy_row: impl FnMut(usize),
    ) -> Option<(Placed, Option<f64>)> {
        self.place_at_inner(pixels, drawn, now, ImageFilter::Linear, on_copy_row)
    }

    fn place_at_inner(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        filter: ImageFilter,
        mut on_copy_row: impl FnMut(usize),
    ) -> Option<(Placed, Option<f64>)> {
        #[cfg(test)]
        let lock_start = rune_core::time::now();
        let (frame_w, frame_h, generation, data) = {
            let frame = pixels.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            if frame.width == 0 || frame.height == 0 || frame.width > crate::MAX_SIDE || frame.height > crate::MAX_SIDE {
                #[cfg(test)]
                { self.last_lock_hold = lock_start.elapsed(); }
                return None;
            }
            (frame.width, frame.height, frame.generation, frame.data.clone())
        };
        #[cfg(test)]
        { self.last_lock_hold = lock_start.elapsed(); }
        let (mut w, mut h) = (frame_w, frame_h);
        let mut level = 0;
        let mut shown = 0;
        let mut next = None;
        let mut stream_frame: Option<Arc<Vec<crate::Mip>>> = None;
        let premultiplied = matches!(data, FrameData::Mips(_));
        let bytes: &[u8] = match &data {
            FrameData::Mips(decoded) => {
                let mips: &[crate::Mip] = match (&decoded.motion, now) {
                    (Some(motion), Some(now)) => {
                        let start = self.starts.entry(pixels.id).or_insert_with(|| AnimTrack::new(now, motion)).start;
                        let (i, change, streamed) = motion.select(now - start);
                        (shown, next) = (i, change.map(|t| start + t));
                        if let Some(arc) = streamed {
                            stream_frame.insert(arc).as_slice()
                        } else {
                            motion.eager_frame(&decoded.mips, i)
                        }
                    }
                    _ => &decoded.mips[..],
                };
                // Choose the smallest prefiltered level that still covers both device-pixel axes
                // when linearly filtered. Nearest-neighbour requests mip 0 so downsampled linear
                // mips never blur hard pixel edges. No mip construction happens on the render thread.
                if filter == ImageFilter::Linear {
                    while let Some(next) = mips.get(level + 1) {
                        if (next.width as f32) < drawn[0].clamp(1.0, frame_w as f32)
                            || (next.height as f32) < drawn[1].clamp(1.0, frame_h as f32) { break; }
                        level += 1;
                    }
                }
                // A level past the GPU's largest texture can't go up: draw from the largest that fits.
                let limit = max_side();
                while mips[level].width.max(mips[level].height) > limit && level + 1 < mips.len() { level += 1; }
                let mip = &mips[level];
                (w, h) = (mip.width, mip.height);
                &mip.pixels
            }
            FrameData::Rgba(rgba) => rgba,
            FrameData::SharedRgba(rgba) => rgba,
            FrameData::Empty => return None,
        };
        if w > max_side() || h > max_side() { return None; }
        let key = (pixels.id, level);
        if self.slots.get(&key).is_some_and(|s| s.w != w || s.h != h)
            && let Some(old) = self.slots.remove(&mut self.pages, &key)
        {
            if old.touched {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
            }
        } else if self.slots.get(&key).is_some_and(|s| s.relocate && !s.touched) {
            if let Some((page, x, y)) = self.try_allocate_within(w, h, IMAGE_ATLAS_MAX_PAGES, true) {
                if let Some(old) = self.slots.remove(&mut self.pages, &key) {
                    self.pages[old.page].free_rect(old.x, old.y, old.w);
                }
                self.slots.insert(&mut self.pages, key, Slot {
                    page, x, y, w, h, generation: 0, frame: 0,
                    live: Arc::downgrade(&pixels.inner),
                    shown: false, touched: false, last_frame: self.frame, relocate: false,
                });
            } else if let Some(slot) = self.slots.get_mut(&key) {
                slot.relocate = false;
            }
        }
        if !self.slots.contains_key(&key) {
            let (page, x, y) = self.allocate(w, h);
            self.slots.insert(&mut self.pages, key, Slot {
                page, x, y, w, h, generation: 0, frame: 0,
                live: Arc::downgrade(&pixels.inner),
                shown: false, touched: false, last_frame: self.frame, relocate: false,
            });
        }
        let slot = self.slots.get_mut(&key).unwrap();
        slot.touched = true;
        slot.last_frame = self.frame;
        self.pages[slot.page].touched = true;
        if slot.generation != generation || slot.frame != shown {
            slot.generation = generation;
            slot.frame = shown;
            #[cfg(debug_assertions)]
            { self.copies += 1; }
            let page = &mut self.pages[slot.page];
            if !page.data.is_empty() {
                let row = (page.width * 4) as usize;
                for line in 0..h as usize {
                    let dst = (slot.y as usize + line) * row + slot.x as usize * 4;
                    let src = line * w as usize * 4;
                    page.data[dst..dst + w as usize * 4].copy_from_slice(&bytes[src..src + w as usize * 4]);
                    on_copy_row(line);
                }
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                let pending_data = match stream_frame {
                    Some(mips) => crate::shelf::PendingData::StreamFrame(mips),
                    None => crate::shelf::PendingData::Frame(data),
                };
                #[cfg(target_arch = "wasm32")]
                let pending_data = {
                    let _ = stream_frame;
                    crate::shelf::PendingData::Frame(data)
                };
                page.queue_pending(crate::shelf::PendingWrite {
                    x: slot.x,
                    y: slot.y,
                    w,
                    h,
                    level,
                    frame: shown,
                    data: pending_data,
                });
            }
            let (y0, y1) = (slot.y, slot.y + h);
            page.dirty = Some(page.dirty.map_or((y0, y1), |(a, b)| (a.min(y0), b.max(y1))));
        }
        Some((Placed { rect: [slot.x, slot.y, w, h], page: slot.page, premultiplied }, next))
    }

    /// Whether the atlas currently holds a slot for `pixels` at mip `level`.
    #[doc(hidden)]
    pub fn has_slot(&self, pixels: &Pixels, level: usize) -> bool {
        self.slots.contains_key(&(pixels.id, level))
    }

    /// Forgets dropped images everywhere, images on untouched pages above page 0, and oldest
    /// unshown slots past `IMAGE_ATLAS_MAX_SLOTS` / `IMAGE_ATLAS_MAX_BYTES` / `IMAGE_ATLAS_MAX_PAGES`,
    /// freeing their shelf spans and emptying pages left with zero slots.
    pub fn end_frame(&mut self) {
        self.frame = self.frame.saturating_add(1);
        if !self.deferred_prev_frame.is_empty() {
            for (page, x, y, w) in self.deferred_prev_frame.drain(..) {
                if let Some(p) = self.pages.get_mut(page) { p.free_rect(x, y, w); }
            }
        }
        let first_kept = self.pages.first().is_some_and(ImagePage::is_shelf);
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.touched || (s.live.strong_count() > 0 && (pages[s.page].touched || (s.page == 0 && first_kept)));
            if !keep { pages[s.page].free_rect(s.x, s.y, s.w); }
            keep
        });
        self.enforce_bounds();
        self.retain_starts();
        for slot in self.slots.values_mut() {
            slot.shown = std::mem::take(&mut slot.touched);
        }
        let deferred = self.deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        for (i, page) in self.pages.iter_mut().enumerate() {
            page.shown = std::mem::take(&mut page.touched);
            if page.live_slots == 0 && !held(i) {
                page.empty();
            }
        }
        let keep = self.pages.iter().enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        if self.pages.len() > IMAGE_ATLAS_MAX_PAGES
            && self.pages[..IMAGE_ATLAS_MAX_PAGES].iter().any(ImagePage::has_free_space)
        {
            for slot in self.slots.values_mut() {
                if slot.page >= IMAGE_ATLAS_MAX_PAGES { slot.relocate = true; }
            }
        }
        std::mem::swap(&mut self.deferred_prev_frame, &mut self.deferred_this_frame);
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    /// A window at rest (`window::rest`): forgets the images no element showed in the last
    /// frame (or whose handles were dropped), the first page's included, shrinks shelf pages to
    /// their remaining rows, and frees the CPU copy of every page left empty.
    pub fn rest(&mut self) {
        for (page, x, y, w) in self.deferred_prev_frame.drain(..).chain(self.deferred_this_frame.drain(..)) {
            if let Some(p) = self.pages.get_mut(page) { p.free_rect(x, y, w); }
        }
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.shown && s.live.strong_count() > 0;
            if !keep { pages[s.page].free_rect(s.x, s.y, s.w); }
            keep
        });
        self.retain_starts();
        for page in &mut self.pages {
            if page.live_slots == 0 {
                page.empty();
            } else {
                page.shrink_to_fit_rows();
            }
        }
        let keep = self.pages.iter().rposition(|page| page.live_slots > 0).map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    /// Forgets the animation start (trimming its stream) of every image left without a slot.
    fn retain_starts(&mut self) {
        if self.starts.is_empty() { return; }
        let starts = &self.starts;
        let held: HashSet<u64> = self.slots.iter().map(|(&(id, _), _)| id).filter(|id| starts.contains_key(id)).collect();
        self.starts.retain(|id, track| {
            let keep = held.contains(id);
            if !keep { track.trim(); }
            keep
        });
    }

    /// Per page, whether a rect replaced mid-frame still holds it until the frame finishes drawing.
    /// Empty, without allocating, when no rect was replaced (every frame that resizes nothing).
    fn deferred_pages(&self) -> Vec<bool> {
        if self.deferred_this_frame.is_empty() { return Vec::new(); }
        let mut deferred = vec![false; self.pages.len()];
        for &(p, ..) in &self.deferred_this_frame {
            if let Some(d) = deferred.get_mut(p) { *d = true; }
        }
        deferred
    }

    /// Drops every page, slot and animation start, freeing all CPU image buffers. Returns whether
    /// the atlas held any pages or slots.
    pub fn clear(&mut self) -> bool {
        let had = !self.pages.is_empty() || !self.slots.is_empty() || !self.starts.is_empty();
        for (_, track) in self.starts.drain() {
            track.trim();
        }
        self.pages.clear();
        self.slots.clear();
        self.deferred_this_frame.clear();
        self.deferred_prev_frame.clear();
        had
    }

    /// Current page-backing mode (`Backing::Cpu` or `Backing::Gpu`).
    pub fn backing(&self) -> Backing {
        self.backing
    }

    /// Switches how the atlas stages pixel data. `Backing::Gpu` drops all retained
    /// `ImagePage::data` buffers immediately and uploads future dirty rectangles directly from
    /// `Pixels`. `Backing::Cpu` materializes `ImagePage::data` for active pages so the CPU
    /// painter can borrow them directly.
    pub fn set_backing(&mut self, backing: Backing) {
        self.backing = backing;
        match backing {
            Backing::Gpu => {
                for page in &mut self.pages {
                    if !page.data.is_empty() {
                        if page.dirty.is_some() { page.full_upload = true; }
                        page.drop_cpu_data();
                    }
                }
            }
            Backing::Cpu => {
                for index in 0..self.pages.len() {
                    if self.pages[index].is_active() && self.pages[index].data.is_empty() {
                        let buf = self.read_page_rgba(index);
                        self.pages[index].data = buf;
                    }
                }
            }
        }
    }

    /// Releases all retained `ImagePage::data` CPU buffers and switches to `Backing::Gpu`.
    pub fn release_cpu_pages(&mut self) {
        self.set_backing(Backing::Gpu);
    }

    /// Total CPU heap bytes currently retained in `ImagePage::data` buffers across all pages.
    pub fn cpu_bytes(&self) -> usize {
        self.pages.iter().map(ImagePage::cpu_bytes).sum()
    }

    /// Clears pending upload state on an inactive or oversized page.
    pub fn clear_page_uploads(&mut self, index: usize) {
        if let Some(page) = self.pages.get_mut(index) {
            page.dirty = None;
            page.full_upload = false;
            page.pending.clear();
        }
    }

    /// Calls `upload(x, y, width, height, rgba_bytes)` for every rectangle on active page `index`
    /// that needs to reach the GPU texture, then clears that page's pending/dirty upload state.
    /// When `force_full` is true (new/resized texture, wake from hide, or device loss) or the page
    /// was invalidated, uploads every live slot directly from `Pixels` (plus any in-frame pending
    /// snapshots) without needing a retained `ImagePage::data` buffer.
    pub fn drain_page_uploads(
        &mut self,
        index: usize,
        force_full: bool,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) {
        let Some(page) = self.pages.get_mut(index) else { return };
        if !page.is_active() {
            page.dirty = None;
            page.full_upload = false;
            page.pending.clear();
            return;
        }
        let (page_w, page_h) = (page.width, page.height);
        if !page.data.is_empty() {
            let rows = if force_full || page.full_upload {
                page.dirty = None;
                Some((0, page_h))
            } else {
                page.dirty.take()
            };
            page.full_upload = false;
            page.pending.clear();
            if let Some((y0, y1)) = rows {
                let row_bytes = page_w as usize * 4;
                let max_y = (page.data.len() / row_bytes.max(1)) as u32;
                let y1 = y1.min(page_h).min(max_y);
                if y1 > y0 {
                    upload(0, y0, page_w, y1 - y0, &page.data[(y0 as usize * row_bytes)..(y1 as usize * row_bytes)]);
                }
            }
            return;
        }
        let need_full = force_full || page.full_upload || (page.dirty.is_some() && page.pending.is_empty());
        let pending = std::mem::take(&mut page.pending);
        page.full_upload = false;
        page.dirty = None;
        if need_full {
            for (&(_, level), slot) in self.slots.iter_mut() {
                if slot.page != index || slot.x + slot.w > page_w || slot.y + slot.h > page_h {
                    continue;
                }
                if pending.iter().any(|p| p.x == slot.x && p.y == slot.y && p.w == slot.w && p.h == slot.h) {
                    continue;
                }
                let (sx, sy, sw, sh) = (slot.x, slot.y, slot.w, slot.h);
                Self::upload_live_slot(slot, level, |bytes| upload(sx, sy, sw, sh, bytes));
            }
        }
        for p in &pending {
            if p.x + p.w <= page_w && p.y + p.h <= page_h
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                upload(p.x, p.y, p.w, p.h, bytes);
            }
        }
    }

    /// Reconstructs a full tightly packed RGBA8 buffer (`width * height * 4` bytes) for active
    /// page `index` from its live slots and pending writes, for CPU painting after `data` was
    /// released on GPU upload.
    pub fn read_page_rgba(&self, index: usize) -> Vec<u8> {
        let Some(page) = self.pages.get(index) else { return Vec::new() };
        if !page.is_active() { return Vec::new(); }
        if !page.data.is_empty() { return page.data.clone(); }
        let mut out = vec![0u8; page.pixel_bytes()];
        let stride = page.width as usize * 4;
        let blit = |out: &mut [u8], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]| {
            let row_bytes = w as usize * 4;
            for line in 0..h as usize {
                let dst = (y as usize + line) * stride + x as usize * 4;
                let src = line * row_bytes;
                out[dst..dst + row_bytes].copy_from_slice(&bytes[src..src + row_bytes]);
            }
        };
        for (&(_, level), slot) in self.slots.iter() {
            if slot.page != index || slot.x + slot.w > page.width || slot.y + slot.h > page.height {
                continue;
            }
            if page.pending.iter().any(|p| p.x == slot.x && p.y == slot.y && p.w == slot.w && p.h == slot.h) {
                continue;
            }
            self.with_live_slot_bytes(slot, level, |bytes| blit(&mut out, slot.x, slot.y, slot.w, slot.h, bytes));
        }
        for p in &page.pending {
            if p.x + p.w <= page.width && p.y + p.h <= page.height
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                blit(&mut out, p.x, p.y, p.w, p.h, bytes);
            }
        }
        out
    }

    fn with_live_slot_bytes(&self, slot: &Slot, level: usize, f: impl FnOnce(&[u8])) {
        let _ = Self::read_live_slot(slot, level, false, f);
    }

    fn upload_live_slot(slot: &mut Slot, level: usize, f: impl FnOnce(&[u8])) {
        if let Some(actual_frame) = Self::read_live_slot(slot, level, true, f) {
            slot.frame = actual_frame;
        }
    }

    /// Calls `f` with the bytes for `slot` at mip `level`. For streamed animations whose
    /// previously uploaded frame was trimmed or superseded, falls back to the currently held
    /// streamed frame (or frame 0), notifies the stream's live source when `notify_fallback` is
    /// set, and returns `Some(actual_frame)` so the caller can keep `slot.frame` accurate.
    fn read_live_slot(
        slot: &Slot,
        level: usize,
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
        notify_fallback: bool,
        f: impl FnOnce(&[u8]),
    ) -> Option<usize> {
        let inner = slot.live.upgrade()?;
        let (frame_w, frame_h, data) = {
            let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        let need = (slot.w as usize).checked_mul(slot.h as usize)?.checked_mul(4)?;
        fn check_mip(mips: &[crate::Mip], level: usize, w: u32, h: u32, need: usize) -> Option<&[u8]> {
            let mip = mips.get(level)?;
            (mip.width == w && mip.height == h && mip.pixels.len() == need)
                .then_some(mip.pixels.as_slice())
        }
        match &data {
            FrameData::Empty => None,
            FrameData::Rgba(rgba) => {
                if frame_w == slot.w && frame_h == slot.h && rgba.len() == need {
                    f(rgba.as_slice());
                }
                None
            }
            FrameData::SharedRgba(rgba) => {
                if frame_w == slot.w && frame_h == slot.h && rgba.len() == need {
                    f(rgba.as_ref());
                }
                None
            }
            FrameData::Mips(decoded) => match &decoded.motion {
                None => {
                    if slot.frame == 0 && let Some(bytes) = check_mip(&decoded.mips, level, slot.w, slot.h, need) {
                        f(bytes);
                    }
                    None
                }
                Some(motion) => match motion.reconstruct_frame(&decoded.mips, slot.frame)? {
                    crate::animated::ReconstructedFrame::Borrowed(mips) => {
                        if let Some(bytes) = check_mip(mips, level, slot.w, slot.h, need) { f(bytes); }
                        None
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    crate::animated::ReconstructedFrame::StreamExact(mips) => {
                        if let Some(bytes) = check_mip(&mips, level, slot.w, slot.h, need) { f(bytes); }
                        None
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    crate::animated::ReconstructedFrame::StreamFallback { actual_frame, mips } => {
                        let slice = mips.as_deref().map_or(decoded.mips.as_slice(), Vec::as_slice);
                        if let Some(bytes) = check_mip(slice, level, slot.w, slot.h, need) {
                            f(bytes);
                        }
                        if notify_fallback {
                            motion.notify_stream();
                        }
                        Some(actual_frame)
                    }
                },
            },
        }
    }

    /// Marks every row for upload (a new texture or lost device).
    pub fn invalidate(&mut self) {
        for page in &mut self.pages {
            if page.is_active() {
                page.full_upload = true;
                page.dirty = Some((0, page.height));
            }
        }
    }

    fn try_allocate_within(&mut self, w: u32, h: u32, max_pages: usize, reclaim_stale: bool) -> Option<(usize, u32, u32)> {
        let retain_cpu = self.backing == Backing::Cpu;
        let limit = max_pages.min(self.pages.len());
        for (i, page) in self.pages[..limit].iter_mut().enumerate() {
            if !page.is_active() { *page = ImagePage::new(w, h, retain_cpu); }
            if let Some((x, y)) = page.allocate(w, h) { return Some((i, x, y)); }
        }
        let is_shelf_req = w <= IMAGE_ATLAS_SIZE && h <= IMAGE_ATLAS_SIZE;
        // Full: start over an idle shelf page before growing.
        if is_shelf_req && let Some(i) = self.pages[..limit].iter().enumerate().position(|(i, p)| {
            !p.shown && !p.touched && p.is_shelf() && !p.shelves.is_empty() && !self.page_pinned(i)
        }) {
            self.slots.drop_page(&mut self.pages, i);
            let page = &mut self.pages[i];
            page.shelves.reset();
            page.pending.clear();
            let (x, y) = page.allocate(w, h).unwrap();
            return Some((i, x, y));
        }
        if !reclaim_stale { return None; }
        // At or past the atlas bound: reclaim idle pages or stale unshown slots on shelf pages.
        if let Some(i) = self.pages[..limit].iter().enumerate().position(|(i, p)| !p.shown && !p.touched && !self.page_pinned(i)) {
            self.slots.drop_page(&mut self.pages, i);
            self.pages[i] = ImagePage::new(w, h, retain_cpu);
            let (x, y) = self.pages[i].allocate(w, h).unwrap();
            return Some((i, x, y));
        }
        if !is_shelf_req { return None; }
        let (pinned, stale) = self.slots.page_stats(&self.pages, limit);
        if stale {
            let need_area = u64::from(w) * u64::from(h);
            let max_area = u64::from(IMAGE_ATLAS_SIZE) * u64::from(IMAGE_ATLAS_SIZE);
            let mut evictable: Vec<((u64, usize), bool, u64)> = self.slots.iter()
                .filter(|(_, s)| s.page < limit && !s.touched && !s.shown && self.pages[s.page].is_shelf())
                .filter(|(_, s)| pinned[s.page].saturating_add(need_area) <= max_area)
                .map(|(&k, s)| (k, s.live.strong_count() > 0, s.last_frame))
                .collect();
            evictable.sort_by_key(|&(_, alive, last)| (alive, last));
            for (key, _, _) in evictable {
                if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                    self.pages[s.page].free_rect(s.x, s.y, s.w);
                    if let Some((x, y)) = self.pages[s.page].allocate(w, h) {
                        return Some((s.page, x, y));
                    }
                }
            }
        }
        None
    }

    fn allocate(&mut self, w: u32, h: u32) -> (usize, u32, u32) {
        let need_bytes = ImagePage::initial_bytes(w, h);
        let reclaim = self.pages.len() >= IMAGE_ATLAS_MAX_PAGES
            || self.total_bytes().saturating_add(need_bytes) > IMAGE_ATLAS_MAX_BYTES;
        if let Some(placed) = self.try_allocate_within(w, h, self.pages.len(), reclaim) {
            return placed;
        }
        let mut page = ImagePage::new(w, h, self.backing == Backing::Cpu);
        let (x, y) = page.allocate(w, h).unwrap();
        self.pages.push(page);
        (self.pages.len() - 1, x, y)
    }

    fn page_pinned(&self, page: usize) -> bool {
        self.deferred_this_frame.iter().any(|&(p, ..)| p == page)
    }

    fn total_bytes(&self) -> usize {
        self.pages.iter().map(ImagePage::pixel_bytes).sum()
    }

    fn active_pages(&self) -> usize {
        self.pages.iter().filter(|p| p.is_active()).count()
    }

    fn enforce_bounds(&mut self) {
        // Emptying a page is the only change here to the page bytes and active count, so both
        // are tracked as slots go instead of summed over every page per eviction.
        let (mut bytes, mut active) = (self.total_bytes(), self.active_pages());
        let over = |slots: usize, bytes: usize, active: usize| {
            slots > IMAGE_ATLAS_MAX_SLOTS || bytes > IMAGE_ATLAS_MAX_BYTES || active > IMAGE_ATLAS_MAX_PAGES
        };
        if !over(self.slots.len(), bytes, active) { return; }
        let mut evictable: Vec<((u64, usize), u64)> = self.slots.iter()
            .filter(|(_, s)| !s.touched)
            .map(|(&k, s)| (k, s.last_frame))
            .collect();
        evictable.sort_by_key(|&(_, last)| last);
        let deferred = self.deferred_pages();
        for (key, _) in evictable {
            if !over(self.slots.len(), bytes, active) { break; }
            if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if !deferred.get(s.page).copied().unwrap_or(false) && page.live_slots == 0 {
                    bytes -= page.pixel_bytes();
                    active -= usize::from(page.is_active());
                    page.empty();
                }
            }
        }
        if self.total_bytes() > IMAGE_ATLAS_MAX_BYTES {
            for page in &mut self.pages { page.shrink_to_fit_rows(); }
        }
    }
}



impl Drop for ImageAtlas {
    fn drop(&mut self) {
        for (_, track) in self.starts.drain() {
            track.trim();
        }
    }
}

#[cfg(test)]
#[path = "pixels_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "atlas_tests.rs"]
mod atlas_tests;
#[cfg(test)]
#[path = "slots_tests.rs"]
mod slots_tests;
