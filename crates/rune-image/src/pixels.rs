//! Pixel buffers an app replaces at will (a CPU-shaded HUD frame, a video frame), drawn by
//! `El::pixels`. Each runtime keeps a CPU-side RGBA atlas the renderer uploads by dirty rows,
//! like the glyph atlas, allocated only once an element shows pixels.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub mod convert;
mod dirty;
mod encode;
mod gpu_only;
mod update;

pub use convert::*;
pub(crate) use dirty::{DirtyHistory, clip_rects, copy_subrects, extract_subrect, rect_contains};
pub(crate) use gpu_only::{GpuOnlyRgbaBytes, LeasedRgba, LeasedSharedRgba};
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
type ReloadCallback = (Arc<dyn Fn(&Pixels) + Send + Sync>, std::sync::Weak<rune_core::live::Source>);

#[derive(Clone)]
pub(crate) enum FrameData {
    Empty,
    Rgba(Arc<LeasedRgba>, ColorGamut),
    SharedRgba(Arc<LeasedSharedRgba>, ColorGamut),
    RgbaGpuOnly {
        bytes: Option<Arc<GpuOnlyRgbaBytes>>,
        gamut: ColorGamut,
        opaque: bool,
    },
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
            FrameData::RgbaGpuOnly { gamut, .. } => *gamut,
            FrameData::Mips(decoded) => decoded.gamut,
            FrameData::GpuOnly { handle, .. } => handle.meta.gamut,
        }
    }

    pub(crate) fn opaque(&self) -> bool {
        match self {
            FrameData::Empty | FrameData::Rgba(..) | FrameData::SharedRgba(..) => false,
            FrameData::RgbaGpuOnly { opaque, .. } => *opaque,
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
            FrameData::SharedRgba(rgba, _) => (rgba.len() == need).then_some(rgba.as_slice()),
            FrameData::RgbaGpuOnly { bytes, .. } => {
                if level != 0 || frame != 0 {
                    return None;
                }
                let slice = bytes.as_deref()?.as_slice();
                (slice.len() == need).then_some(slice)
            }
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
    pub(crate) reload_requested: bool,
    pub(crate) reload_episode: bool,
    pub(crate) on_reload: Option<ReloadCallback>,
}

impl Frame {
    fn new(width: u32, height: u32, generation: u64, data: FrameData) -> Self {
        Self {
            width,
            height,
            generation,
            data,
            dirty: DirtyHistory::full(generation),
            reload_requested: false,
            reload_episode: false,
            on_reload: None,
        }
    }

    fn bump_full(&mut self, mirror: &AtomicU64) {
        self.generation += 1;
        self.dirty.reset_full(self.generation);
        mirror.store(self.generation, Ordering::Release);
    }

    fn clear_reload(&mut self) {
        self.reload_requested = false;
        self.reload_episode = false;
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
    /// Mirror of `matches!(frame.data, FrameData::RgbaGpuOnly { bytes: None, .. })`, updated under
    /// `frame` so atlas eviction and invalidation skip non-GPU-only slots lock-free.
    pub(crate) gpu_only_released: AtomicBool,
    /// Mirror of `frame.on_reload.is_some()`, updated under `frame` so atlas lifecycle passes
    /// identify reloadable GPU-only slots without taking the frame lock.
    pub(crate) has_on_reload: AtomicBool,
    pub(crate) animated: AtomicBool,
    /// Dedicated wake sources belonging to derived `Pixels::with_animation_control` handles.
    pub(crate) derived: crate::animated::control::DerivedSources,
    /// Off-UI-thread GPU residency slot shared with `Image`'s `State` (unset for raw `Pixels`).
    gpu: std::sync::OnceLock<Arc<crate::gpu_upload::GpuResidentSlot>>,
    /// Weak back-reference to the owning `Image` `State` so `ImageAtlas::place` can enqueue
    /// off-UI-thread GPU uploads without creating a reference cycle.
    image_state: std::sync::OnceLock<std::sync::Weak<crate::State>>,
}

rune_core::tls::thread_local! {
    static SUPPRESS_GPU_ONLY_NOTIFY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
pub(crate) fn gpu_only_notify_suppressed() -> bool {
    SUPPRESS_GPU_ONLY_NOTIFY.with(std::cell::Cell::get)
}

/// Runs `f` while suppressing synchronous `Pixels::set_gpu_only` live-wake notifications on the
/// current thread (used by idle-rest atlas compaction so background threads' live updates are
/// never consumed or dropped while avoiding a redundant idle-rest GPU redraw).
pub(crate) fn with_suppressed_gpu_only_notify<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            SUPPRESS_GPU_ONLY_NOTIFY.with(|c| c.set(self.0));
        }
    }
    let prev = SUPPRESS_GPU_ONLY_NOTIFY.with(|c| c.replace(true));
    let _guard = Reset(prev);
    f()
}

impl FrameInner {
    #[inline]
    pub(crate) fn gpu_slot(&self) -> Option<&Arc<crate::gpu_upload::GpuResidentSlot>> {
        self.gpu.get()
    }

    #[inline]
    pub(crate) fn is_gpu_only_released(&self) -> bool {
        self.gpu_only_released.load(Ordering::Acquire)
    }

    /// Whether this frame holds released `RgbaGpuOnly` pixels (`bytes: None`) with an `on_reload`
    /// callback registered.
    #[inline]
    pub(crate) fn is_gpu_only_reloadable(&self) -> bool {
        self.gpu_only_released.load(Ordering::Acquire)
            && self.has_on_reload.load(Ordering::Acquire)
    }

    /// Drops the resident CPU bytes inside `FrameData::RgbaGpuOnly` when they still match
    /// `uploaded`, keeping `(width, height, gamut, opaque)` and `generation` intact.
    pub(crate) fn release_gpu_only_rgba(&self, uploaded: &Arc<GpuOnlyRgbaBytes>) {
        let dropped = {
            let mut frame = self.frame.lock().unwrap_or_else(|e| e.into_inner());
            match &mut frame.data {
                FrameData::RgbaGpuOnly { bytes, .. }
                    if bytes.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, uploaded)) =>
                {
                    self.gpu_only_released.store(true, Ordering::Release);
                    bytes.take()
                }
                _ => None,
            }
        };
        drop(dropped);
    }

    /// Latches `reload_requested` and invokes `on_reload` with a borrowed `&Pixels` handle at most
    /// once per release/eviction episode, strictly outside all internal locks.
    pub(crate) fn request_gpu_only_reload(self: &Arc<Self>) {
        let cb_and_source = {
            let mut frame = self.frame.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(frame.data, FrameData::RgbaGpuOnly { bytes: None, .. })
                || frame.reload_episode
            {
                return;
            }
            frame.reload_requested = true;
            frame.reload_episode = true;
            frame.on_reload.as_ref().map(|(cb, src)| (Arc::clone(cb), src.upgrade()))
        };
        if let Some((cb, Some(source))) = cb_and_source {
            let handle = Pixels {
                id: self.source_id,
                inner: Arc::clone(self),
                source,
                url: None,
                srcset: None,
                keep: None,
                control: None,
            };
            cb(&handle);
        }
    }
}

impl Drop for FrameInner {
    fn drop(&mut self) {
        if rune_core::render_used::image_used() && crate::residency::gpu_budget_active() {
            crate::residency::on_source_dropped(self.source_id);
        }
    }
}

fn next_pixels_id() -> u64 {
    rune_core::render_used::mark_image();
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
                gpu_only_released: AtomicBool::new(false),
                has_on_reload: AtomicBool::new(false),
                animated: AtomicBool::new(false),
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
        Self::with_frame(Frame::new(0, 0, 0, FrameData::Empty))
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
        Self::with_frame(Frame::new(
            width,
            height,
            1,
            FrameData::Rgba(Arc::new(LeasedRgba::new(rgba)), ColorGamut::Srgb),
        ))
    }

    /// Creates a GPU-only handle owning straight-alpha sRGB RGBA8 bytes (`width * height * 4`
    /// bytes, rows top first) without copying `rgba`.
    ///
    /// After upload to a GPU-backed atlas, Rune drops the CPU byte buffer while keeping
    /// `(width, height, gamut, opaque)` metadata resident. Register [`Pixels::on_reload`] or poll
    /// [`Pixels::needs_reload`] / [`Pixels::take_reload_requested`] to re-supply pixels if Rune
    /// later needs them again (device loss, hide/wake, eviction, shelf compaction, or another
    /// window's atlas). Returns an empty handle if `rgba.len()` does not match `width * height * 4`
    /// or is empty, matching [`Pixels::set_gpu_only`].
    pub fn from_rgba_gpu_only(width: u32, height: u32, rgba: Vec<u8>) -> Pixels {
        if Some(rgba.len()) != rgba_byte_len(width, height) || rgba.is_empty() {
            return Self::new();
        }
        let id = next_pixels_id();
        let inner = Arc::new_cyclic(|weak| FrameInner {
            source_id: id,
            frame: Mutex::new(Frame::new(
                width,
                height,
                1,
                FrameData::RgbaGpuOnly {
                    bytes: Some(GpuOnlyRgbaBytes::from_vec(rgba, weak.clone())),
                    gamut: ColorGamut::Srgb,
                    opaque: false,
                },
            )),
            generation: AtomicU64::new(1),
            ticket: AtomicU64::new(0),
            gpu_only_released: AtomicBool::new(false),
            has_on_reload: AtomicBool::new(false),
            animated: AtomicBool::new(false),
            derived: crate::animated::control::DerivedSources::default(),
            gpu: std::sync::OnceLock::new(),
            image_state: std::sync::OnceLock::new(),
        });
        Pixels {
            id,
            inner,
            source: rune_core::live::Source::new(0),
            url: None,
            srcset: None,
            keep: None,
            control: None,
        }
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
        Self::with_frame(Frame::new(
            width,
            height,
            1,
            FrameData::SharedRgba(Arc::new(LeasedSharedRgba::new(rgba)), ColorGamut::Srgb),
        ))
    }

    /// Registers a callback fired at most once per release/eviction episode when Rune needs a
    /// GPU-only handle's CPU pixels again (device loss, hide/wake, atlas capacity eviction, idle
    /// rest, shelf compaction, or a second window's atlas cache miss).
    ///
    /// While the `Pixels` handle stays live on a non-overflow shelf page, registering `on_reload`
    /// keeps its released GPU slot resident across off-screen active frames and periodic active
    /// trims until atlas capacity pressure (`IMAGE_ATLAS_MAX_SLOTS` / `IMAGE_ATLAS_MAX_BYTES` /
    /// `IMAGE_ATLAS_MAX_PAGES`) or idle `rest()` / `clear()` / `invalidate()`.
    ///
    /// **Execution model:** `cb` runs **synchronously on the UI thread** during atlas lifecycle
    /// passes (`end_frame`, `rest`, `clear`, `invalidate`, `place`, `drain_page_uploads`),
    /// strictly outside all internal locks. Avoid heavy decode or rasterization inline—enqueue a
    /// job onto a background worker thread and let that worker call [`Pixels::set_gpu_only`] or
    /// [`Pixels::set_shared_gpu_only`] to push fresh bytes and wake the UI.
    ///
    /// Receives a borrowed `&Pixels` handle so `cb` does not need to capture a strong `Pixels`
    /// clone (avoiding reference cycles) and replaces any previously registered callback.
    ///
    /// # Example (non-blocking worker hand-off)
    /// ```no_run
    /// use std::sync::{Mutex, mpsc};
    /// use rune_image::Pixels;
    ///
    /// let (tx, rx) = mpsc::channel::<Pixels>();
    /// let tx = Mutex::new(tx);
    /// let pixels = Pixels::from_rgba_gpu_only(64, 64, vec![255; 64 * 64 * 4]);
    /// pixels.on_reload(move |px| {
    ///     if let Ok(tx) = tx.lock() {
    ///         let _ = tx.send(px.clone());
    ///     }
    /// });
    ///
    /// std::thread::spawn(move || {
    ///     while let Ok(px) = rx.recv() {
    ///         let (w, h) = px.size();
    ///         let rgba = vec![255u8; (w as usize) * (h as usize) * 4];
    ///         px.set_gpu_only(w, h, rgba);
    ///     }
    /// });
    /// ```
    pub fn on_reload(&self, cb: impl Fn(&Pixels) + Send + Sync + 'static) {
        let prev = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.inner.has_on_reload.store(true, Ordering::Release);
            frame.on_reload.replace((Arc::new(cb), Arc::downgrade(&self.source)))
        };
        drop(prev);
    }

    /// Whether Rune evicted, invalidated, or missed this GPU-only handle after releasing its CPU
    /// bytes and needs the app to re-supply pixels via [`Pixels::set_gpu_only`] or
    /// [`Pixels::set_shared_gpu_only`].
    pub fn needs_reload(&self) -> bool {
        self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).reload_requested
    }

    /// Returns whether a GPU-only reload was requested and clears the latch in one step.
    ///
    /// Does not re-arm [`Pixels::on_reload`] until pixels are re-supplied and later released after
    /// GPU upload, so polling while an async re-render is in flight never fires duplicate callbacks.
    pub fn take_reload_requested(&self) -> bool {
        let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut frame.reload_requested, false)
    }

    /// Clears the one-shot reload latch while CPU pixels remain released so a future atlas
    /// placement or lifecycle pass can invoke [`Pixels::on_reload`] again, without changing
    /// `generation` or notifying subscribers.
    pub fn rearm_gpu_only_reload(&self) {
        let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(frame.data, FrameData::RgbaGpuOnly { bytes: None, .. }) {
            frame.clear_reload();
        }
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
                FrameData::Empty
                | FrameData::Rgba(..)
                | FrameData::SharedRgba(..)
                | FrameData::RgbaGpuOnly { .. }
                | FrameData::GpuOnly { .. } => None,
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
                FrameData::Rgba(..)
                | FrameData::SharedRgba(..)
                | FrameData::RgbaGpuOnly { bytes: Some(_), .. } => (frame.width, frame.height, frame.data.clone()),
                FrameData::Empty
                | FrameData::Mips(_)
                | FrameData::GpuOnly { .. }
                | FrameData::RgbaGpuOnly { bytes: None, .. } => return None,
            }
        };
        match &data {
            FrameData::Rgba(rgba, _) => Some(f(width, height, rgba)),
            FrameData::SharedRgba(rgba, _) => Some(f(width, height, rgba)),
            FrameData::RgbaGpuOnly { bytes: Some(rgba), .. } => Some(f(width, height, rgba.as_slice())),
            FrameData::Empty
            | FrameData::Mips(_)
            | FrameData::GpuOnly { .. }
            | FrameData::RgbaGpuOnly { bytes: None, .. } => None,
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
        if !rune_core::render_used::image_used() {
            return None;
        }
        let (width, height, data) = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        match data {
            FrameData::Empty => None,
            FrameData::Rgba(rgba, gamut) => (width > 0 && height > 0).then(|| (width, height, straight_srgb_cow(&rgba, gamut).into_owned())),
            FrameData::SharedRgba(rgba, gamut) => (width > 0 && height > 0).then(|| (width, height, straight_srgb_cow(&rgba, gamut).into_owned())),
            FrameData::RgbaGpuOnly { bytes: Some(rgba), gamut, .. } => (width > 0 && height > 0).then(|| (width, height, straight_srgb_cow(rgba.as_slice(), gamut).into_owned())),
            FrameData::RgbaGpuOnly { bytes: None, .. } => None,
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
            FrameData::RgbaGpuOnly { bytes: Some(rgba), gamut, .. } => (width > 0 && height > 0).then(|| {
                f(crate::CopyPixels::Straight { width, height, bytes: straight_srgb_cow(rgba.as_slice(), gamut) })
            }),
            FrameData::RgbaGpuOnly { bytes: None, .. } => None,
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

    /// Whether the current frame is known to be fully opaque (`alpha == 255` for every pixel),
    /// delegating directly to `FrameData::opaque`. Returns `false` for empty handles, images with
    /// transparency, and unscanned raw/shared RGBA streaming frames.
    #[doc(hidden)]
    pub fn is_opaque(&self) -> bool {
        self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data.opaque()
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
            FrameData::Rgba(rgba, _) => rgba.data.clone(),
            FrameData::SharedRgba(rgba, _) => rgba.to_vec(),
            FrameData::RgbaGpuOnly { bytes: Some(rgba), .. } => rgba.as_slice().to_vec(),
            FrameData::Empty
            | FrameData::Mips(_)
            | FrameData::GpuOnly { .. }
            | FrameData::RgbaGpuOnly { bytes: None, .. } => Vec::new(),
        }
    }

    /// Bytes currently leased on `IMAGE_CACHES_GAUGE` by a resident GPU-only RGBA frame (`0` once
    /// released after GPU upload or for non-GPU-only frames).
    #[cfg(test)]
    pub(crate) fn gpu_only_lease_bytes(&self) -> usize {
        match &self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data {
            FrameData::RgbaGpuOnly { bytes: Some(rgba), .. } => rgba.leased_bytes(),
            _ => 0,
        }
    }

    /// Bytes currently leased on `IMAGE_CACHES_GAUGE` by an owned or shared raw RGBA frame.
    #[cfg(test)]
    pub(crate) fn rgba_lease_bytes(&self) -> usize {
        match &self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data {
            FrameData::Rgba(rgba, _) => rgba.leased_bytes(),
            FrameData::SharedRgba(rgba, _) => rgba.leased_bytes(),
            FrameData::RgbaGpuOnly { bytes: Some(rgba), .. } => rgba.leased_bytes(),
            _ => 0,
        }
    }

    /// Holds the frame lock until dropped, so tests can pause a concurrent pixel update.
    #[cfg(test)]
    pub(crate) fn hold_frame(&self) -> impl Drop + '_ {
        self.inner.frame.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Weak handle to the current streaming RGBA buffer, so tests can verify reference counts.
    #[cfg(test)]
    fn rgba_weak(&self) -> Option<std::sync::Weak<LeasedRgba>> {
        match &self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data {
            FrameData::Rgba(rgba, _) => Some(Arc::downgrade(rgba)),
            FrameData::Empty
            | FrameData::SharedRgba(..)
            | FrameData::RgbaGpuOnly { .. }
            | FrameData::Mips(_)
            | FrameData::GpuOnly { .. } => None,
        }
    }

    /// Raw pointer to the current streaming `Arc<LeasedRgba>` without taking a `Weak` count, so
    /// tests can verify in-place `Arc` reuse.
    #[cfg(test)]
    fn rgba_arc_ptr(&self) -> Option<*const LeasedRgba> {
        match &self.inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data {
            FrameData::Rgba(rgba, _) => Some(Arc::as_ptr(rgba)),
            FrameData::Empty
            | FrameData::SharedRgba(..)
            | FrameData::RgbaGpuOnly { .. }
            | FrameData::Mips(_)
            | FrameData::GpuOnly { .. } => None,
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
#[cfg(test)]
#[path = "pixels/gpu_only_tests.rs"]
mod gpu_only_tests;
