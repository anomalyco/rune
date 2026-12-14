//! `ImageCache`: content-addressed image handles that share one decode, and the requests that
//! queue one.

mod load;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
use std::sync::mpsc;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::decode::{INLINE_RGBA_PIXELS, Job, JobTarget, decode_later};
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use crate::decode::{browser_decodes, decode_encoded_in_browser, wanted};
use crate::image::{Image, Input};
use crate::pixels::Pixels;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use crate::{DecodeFailure, Decoded};
use crate::{ImageError, ImageId, ImageLimits, ReloadSpec, State, MAX_SIDE};
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use crate::from_url;

/// Why [`ImageCache::try_rgba_into`] rejected an RGBA buffer without modifying the target
/// [`Pixels`] handle.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RgbaError {
    /// Width or height exceeded Rune's per-side raster limit (`max_side`, currently 8192 px).
    DimensionsTooLarge { width: u32, height: u32, max_side: u32 },
    /// `bytes.len()` did not equal `width * height * 4`.
    ByteLengthMismatch { expected: usize, actual: usize },
    /// The shared background image worker could not be started to build mipmaps off-thread.
    WorkerStopped,
}

impl std::fmt::Display for RgbaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DimensionsTooLarge { width, height, max_side } => {
                write!(f, "RGBA dimensions {width}x{height} exceed maximum side of {max_side} px")
            }
            Self::ByteLengthMismatch { expected, actual } => {
                write!(f, "RGBA byte length {actual} does not match expected {expected} bytes")
            }
            Self::WorkerStopped => f.write_str("image worker stopped"),
        }
    }
}

impl std::error::Error for RgbaError {}

impl From<RgbaError> for ImageError {
    fn from(err: RgbaError) -> Self {
        ImageError(err.to_string())
    }
}

/// Minimum cache misses between dead weak-entry sweeps on [`ImageCache`]. Larger live sets scale
/// the interval to `entries.len() / SWEEP_DIVISOR` so bulk admission stays O(1) amortized while
/// dead weak shells remain bounded to roughly `max(MIN_SWEEP_INTERVAL, live / SWEEP_DIVISOR)`.
const MIN_SWEEP_INTERVAL: usize = 64;
/// Divisor for scaling the dead-entry sweep interval with the current map size (`len / 8`).
const SWEEP_DIVISOR: usize = 8;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) struct Ktx2HeaderEntry {
    header: crate::ktx2::Ktx2FileHeader,
    /// All currently live `State` handles across mip levels of this path; the cached header stays
    /// valid while ANY level remains alive and is dropped once all handles drop.
    live: Vec<Weak<State>>,
}

pub(crate) struct CacheEntries {
    map: HashMap<ImageId, Weak<State>>,
    /// Cached KTX2 mip-chain headers keyed by file path so `file_scaled*` resolves widths that
    /// pick the same start level to one `Image` (#6505).
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    ktx2_headers: HashMap<std::path::PathBuf, Ktx2HeaderEntry>,
    inserts_since_sweep: usize,
    gauge: procwatch::Lease,
    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    sweeps: usize,
}

impl CacheEntries {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            ktx2_headers: HashMap::new(),
            inserts_since_sweep: 0,
            gauge: procwatch::Lease::empty(&crate::IMAGE_CACHES_GAUGE),
            #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
            sweeps: 0,
        }
    }

    #[inline]
    pub(crate) fn map_bytes(&self) -> usize {
        let base = self
            .map
            .capacity()
            .saturating_mul(std::mem::size_of::<(ImageId, Weak<State>)>() + 1);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let base = base.saturating_add(self.ktx2_headers.capacity().saturating_mul(
            std::mem::size_of::<(std::path::PathBuf, Ktx2HeaderEntry)>() + 1,
        ));
        base
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.map_bytes());
        }
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    pub(crate) fn get(&self, id: &ImageId) -> Option<&Weak<State>> {
        self.map.get(id)
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn capacity(&self) -> usize {
        self.map.capacity()
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn sweeps(&self) -> usize {
        self.sweeps
    }

    fn insert(&mut self, id: ImageId, state: Weak<State>) {
        self.inserts_since_sweep = self.inserts_since_sweep.saturating_add(1);
        let threshold = (self.map.len() / SWEEP_DIVISOR).max(MIN_SWEEP_INTERVAL);
        if self.inserts_since_sweep >= threshold {
            self.map.retain(|_, value| value.strong_count() > 0);
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            {
                self.ktx2_headers.retain(|_, entry| {
                    entry.live.retain(|w| w.strong_count() > 0);
                    !entry.live.is_empty()
                });
            }
            let max_cap = self.map.len().saturating_mul(4).max(MIN_SWEEP_INTERVAL * 4);
            if self.map.capacity() > max_cap {
                self.map.shrink_to(self.map.len().saturating_mul(2).max(MIN_SWEEP_INTERVAL));
            }
            self.inserts_since_sweep = 0;
            #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
            {
                self.sweeps += 1;
            }
        }
        self.map.insert(id, state);
        self.sync_gauge();
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn lookup_live_ktx2_header(
        &mut self,
        path: &std::path::Path,
    ) -> Option<crate::ktx2::Ktx2FileHeader> {
        let mut remove = false;
        let out = if let Some(entry) = self.ktx2_headers.get_mut(path) {
            entry.live.retain(|w| w.strong_count() > 0);
            if entry.live.is_empty() {
                remove = true;
                None
            } else {
                Some(entry.header)
            }
        } else {
            None
        };
        if remove {
            self.ktx2_headers.remove(path);
        }
        out
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn register_ktx2_header_live(
        &mut self,
        path: &std::path::Path,
        header: crate::ktx2::Ktx2FileHeader,
        state: Weak<State>,
    ) {
        if state.strong_count() == 0 {
            return;
        }
        let entry = self
            .ktx2_headers
            .entry(path.to_path_buf())
            .or_insert_with(|| Ktx2HeaderEntry { header, live: Vec::new() });
        entry.header = header;
        entry.live.retain(|w| w.strong_count() > 0);
        if !entry.live.iter().any(|w| Weak::ptr_eq(w, &state)) {
            entry.live.push(state);
        }
        self.sync_gauge();
    }

    /// Claims `(path, start_level, limits)` for `state` before KTX2 body I/O, or returns the
    /// live canonical `State` that already claimed it so this worker skips body decompression and
    /// follows the canonical decode (still registering `state` in `ktx2_headers.live`).
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn claim_or_follow_ktx2_level(
        &mut self,
        path: &std::path::Path,
        limits: Option<ImageLimits>,
        header: crate::ktx2::Ktx2FileHeader,
        start_level: usize,
        state: &Arc<State>,
    ) -> Option<Arc<State>> {
        let weak = Arc::downgrade(state);
        self.register_ktx2_header_live(path, header, weak.clone());
        let level_id = load::file_scaled_level_id(path, start_level, limits);
        if let Some(existing) = self.map.get(&level_id).and_then(Weak::upgrade)
            && !Arc::ptr_eq(&existing, state)
        {
            self.sync_gauge();
            return Some(existing);
        }
        self.map.insert(level_id, weak);
        self.sync_gauge();
        None
    }
}

/// Construct once during app setup. The cache deduplicates by content, not a path or pointer;
/// dropping all handles releases decoded pixels. Its images decode on the process's decoder
/// threads, which every cache shares. The waker should be the one supplied by `AppSpec::setup`.
pub struct ImageCache {
    pub(crate) entries: Arc<Mutex<CacheEntries>>,
    waker: rune_core::Waker,
    default_limits: ImageLimits,
    #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
    test_gpu_epoch: u64,
}
impl ImageCache {
    pub fn new(waker: rune_core::Waker) -> Self {
        Self {
            entries: Arc::new(Mutex::new(CacheEntries::new())),
            waker,
            default_limits: ImageLimits::new(),
            #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
            test_gpu_epoch: crate::gpu_upload::test_scope::current_thread_epoch(),
        }
    }

    /// Configures default [`ImageLimits`] applied by loads on this cache that do not pass explicit
    /// per-load limits (`load`, `load_keyed`, `load_scaled`, `load_resized`, `file`,
    /// `file_scaled`, `file_resized`, and `load_mime`).
    ///
    /// Image-heavy apps can enable [`ImageLimits::with_gpu_only`] and
    /// [`ImageLimits::with_first_frame_only`] on file-backed loads without affecting default caches
    /// that rely on CPU pixel readback. Explicit `*_with_limits` calls override these defaults.
    ///
    /// # Example
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::{ImageCache, ImageLimits};
    ///
    /// let limits = ImageLimits::new().with_gpu_only(true).with_first_frame_only(true);
    /// let cache = ImageCache::new(Arc::new(|| {})).with_default_limits(limits);
    /// assert_eq!(cache.default_limits(), limits);
    /// ```
    pub fn with_default_limits(mut self, limits: ImageLimits) -> Self {
        self.default_limits = limits;
        self
    }

    /// Returns the default [`ImageLimits`] applied to loads on this cache when no explicit
    /// per-load limits are passed.
    pub fn default_limits(&self) -> ImageLimits {
        self.default_limits
    }

    fn new_state(&self, id: ImageId, pixels: Pixels, reload: Option<ReloadSpec>) -> Arc<State> {
        let state = State::new_with_reload_and_waker(id, pixels, reload, Some(self.waker.clone()));
        #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
        let state = state.with_test_gpu_epoch(self.test_gpu_epoch);
        Arc::new(state)
    }

    /// Sets or clears the process-wide GPU texture residency budget for all images loaded through
    /// any [`ImageCache`] across every window and device.
    ///
    /// Pass `None` to restore Rune's default draw-only texture lifetime. Pass `Some(budget)` to
    /// retain off-screen image textures in global least-recently-used order up to
    /// `budget.resident` bytes and purgeable (`MTLPurgeableState.volatile` on Metal) up to
    /// `budget.volatile` bytes.
    pub fn set_gpu_budget(budget: Option<crate::GpuBudget>) {
        crate::residency::set_gpu_budget(budget);
    }

    /// Returns the currently configured process-wide GPU texture residency budget, if any.
    pub fn gpu_budget() -> Option<crate::GpuBudget> {
        crate::residency::gpu_budget()
    }

    /// Returns a process-wide GPU image texture residency snapshot across all caches and windows.
    pub fn gpu_stats() -> crate::GpuStats {
        crate::residency::gpu_stats()
    }

    /// Straight-alpha sRGB RGBA8. Validation, premultiplication and mips happen off-thread.
    #[inline]
    pub fn rgba(&self, width: u32, height: u32, bytes: impl Into<Arc<[u8]>>) -> Image {
        self.rgba_arc(width, height, bytes.into())
    }

    /// Non-generic body of [`ImageCache::rgba`].
    fn rgba_arc(&self, width: u32, height: u32, bytes: Arc<[u8]>) -> Image {
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-rgba8\0");
        hash.update(&width.to_le_bytes());
        hash.update(&height.to_le_bytes());
        hash.update(&bytes);
        self.request(*hash.finalize().as_bytes(), Input::Rgba(width, height, bytes))
    }

    /// Populates an existing [`Pixels`] handle with linear-premultiplied mipmaps built from
    /// straight-alpha sRGB RGBA8 `bytes` (`width * height * 4` bytes, rows top first).
    ///
    /// Unlike [`ImageCache::rgba`], this updates `target` in place without allocating a new
    /// [`Image`] handle or content-hashing `bytes`. On native targets, images up to 64 × 64
    /// pixels finish inline on the calling thread; larger images build their mip chain on the
    /// cache's shared decoder workers and wake both `target` and the cache's waker when ready.
    /// On web (`wasm32`), mip levels are built in main-thread slices so frames are not blocked.
    ///
    /// Ordering is latest-wins per [`Pixels`] handle: a newer [`Pixels::set`],
    /// [`Pixels::replace`], or `rgba_into` call supersedes any earlier in-flight `rgba_into` on
    /// the same handle so an older worker never overwrites a newer frame. Passing zero width or
    /// height with empty `bytes` clears `target` to empty; oversized dimensions (over 8192
    /// pixels per side) or a mismatched byte length are ignored without modifying `target`.
    /// To detect and handle rejected buffers instead of ignoring them, use
    /// [`ImageCache::try_rgba_into`].
    ///
    /// # Example
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::{ImageCache, Pixels};
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let thumb = Pixels::new();
    /// cache.rgba_into(&thumb, 4, 4, vec![200u8; 4 * 4 * 4]);
    /// assert_eq!(thumb.size(), (4, 4));
    /// ```
    pub fn rgba_into(&self, target: &Pixels, width: u32, height: u32, bytes: impl Into<Arc<[u8]>>) {
        let _ignored = self.try_rgba_into(target, width, height, bytes);
    }

    /// Fallible form of [`ImageCache::rgba_into`] that validates dimensions and byte length
    /// synchronously and returns [`RgbaError`] instead of silently dropping an invalid buffer.
    ///
    /// On `Err`, `target` is left unchanged, no in-flight update is superseded, and no waker
    /// fires. Passing zero width or height with empty `bytes` clears `target` to empty and
    /// returns `Ok(())`. Check [`ImageLimits::new`](crate::ImageLimits::new)
    /// (`.max_side()`, currently 8192 px) when capping dimensions up front.
    ///
    /// # Example
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::{ImageCache, Pixels, RgbaError};
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let thumb = Pixels::new();
    /// assert!(cache.try_rgba_into(&thumb, 4, 4, vec![200u8; 4 * 4 * 4]).is_ok());
    /// assert_eq!(thumb.size(), (4, 4));
    /// assert_eq!(
    ///     cache.try_rgba_into(&thumb, 4, 4, vec![0u8; 4]),
    ///     Err(RgbaError::ByteLengthMismatch { expected: 64, actual: 4 }),
    /// );
    /// assert_eq!(thumb.size(), (4, 4));
    /// ```
    pub fn try_rgba_into(
        &self,
        target: &Pixels,
        width: u32,
        height: u32,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Result<(), RgbaError> {
        let bytes = bytes.into();
        if width > MAX_SIDE || height > MAX_SIDE {
            return Err(RgbaError::DimensionsTooLarge { width, height, max_side: MAX_SIDE });
        }
        // Both sides are <= MAX_SIDE (8192), so width * height * 4 <= 256 MiB and never overflows
        // usize on 32-bit (wasm32) or 64-bit targets.
        let expected = (width as usize) * (height as usize) * 4;
        if bytes.len() != expected {
            return Err(RgbaError::ByteLengthMismatch { expected, actual: bytes.len() });
        }
        if width == 0 || height == 0 {
            target.set(width, height, Vec::new());
            return Ok(());
        }
        let ticket = target.advance_ticket();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let input = Input::Rgba(width, height, bytes);
            if u64::from(width) * u64::from(height) <= INLINE_RGBA_PIXELS {
                match input.decode_caught(&|| true) {
                    Some(Ok(decoded)) => {
                        if target.store_mips_if_current(ticket, Arc::new(decoded)) {
                            (self.waker)();
                        }
                    }
                    Some(Err(err)) => {
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Image,
                            rune_core::diagnostic::DiagnosticSeverity::Error,
                            rune_core::diagnostic::DiagnosticCode::ImagePixelUpdateDropped,
                            None,
                            format!("inline pixel update failed and was dropped: {}", err.error),
                        );
                    }
                    None => {}
                }
                return Ok(());
            }
            if !decode_later(Job {
                target: JobTarget::Pixels { target: target.downgrade(), ticket },
                input,
                waker: self.waker.clone(),
                ktx2_register: None,
            }) {
                return Err(RgbaError::WorkerStopped);
            }
        }
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        {
            let weak = target.downgrade();
            let wake = self.waker.clone();
            wasm_bindgen_futures::spawn_local(async move {
                match from_url::mip_chain_in_slices(width, height, &bytes, || weak.is_current(ticket)).await {
                    Some(Ok(decoded)) => {
                        if weak.store_mips_if_current(ticket, Arc::new(decoded)) {
                            wake();
                        }
                    }
                    Some(Err(err)) => {
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Image,
                            rune_core::diagnostic::DiagnosticSeverity::Error,
                            rune_core::diagnostic::DiagnosticCode::ImagePixelUpdateDropped,
                            None,
                            format!("web pixel update failed and was dropped: {err}"),
                        );
                    }
                    None => {}
                }
            });
        }
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
        {
            let weak = target.downgrade();
            match Input::Rgba(width, height, bytes).decode(&|| weak.is_current(ticket)) {
                Some(Ok(decoded)) => {
                    if weak.store_mips_if_current(ticket, Arc::new(decoded)) {
                        (self.waker)();
                    }
                }
                Some(Err(err)) => {
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Image,
                        rune_core::diagnostic::DiagnosticSeverity::Error,
                        rune_core::diagnostic::DiagnosticCode::ImagePixelUpdateDropped,
                        None,
                        format!("pixel update failed and was dropped: {}", err.error),
                    );
                }
                None => {}
            }
        }
        Ok(())
    }

    /// Queues an `rgba_into` mip build behind a test gate so tests can force out-of-order
    /// completion deterministically without sleeps.
    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn rgba_into_gated(
        &self,
        target: &Pixels,
        width: u32,
        height: u32,
        bytes: impl Into<Arc<[u8]>>,
        release: mpsc::Receiver<()>,
    ) -> u64 {
        let ticket = target.advance_ticket();
        let input = Input::Gated(Box::new(Input::Rgba(width, height, bytes.into())), release);
        assert!(decode_later(Job {
            target: JobTarget::Pixels { target: target.downgrade(), ticket },
            input,
            waker: self.waker.clone(),
            ktx2_register: None,
        }));
        ticket
    }

    /// Looks up `id` under `self.entries` before invoking `make_input`, so pre-keyed cache hits
    /// avoid allocating or copying `bytes`. On a miss, `make_input` runs outside the cache lock
    /// and `request_set` re-checks `self.entries` so concurrent misses still share one `State`.
    fn request_lazy(&self, id: ImageId, make_input: impl FnOnce() -> Input) -> Image {
        {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                state.touch_request_seq();
                return Image::new(state);
            }
        }
        self.request(id, make_input())
    }

    pub(crate) fn request(&self, id: ImageId, input: Input) -> Image {
        self.request_set_inner(
            id,
            input,
            None,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            None,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            None,
        )
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn request_with_ktx2(
        &self,
        id: ImageId,
        input: Input,
        ktx2_register: Option<crate::decode::Ktx2LevelRegister>,
    ) -> Image {
        self.request_set_inner(id, input, None, ktx2_register, None)
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn request_with_ktx2_header(
        &self,
        id: ImageId,
        input: Input,
        path: &std::path::Path,
        header: crate::ktx2::Ktx2FileHeader,
        ktx2_register: Option<crate::decode::Ktx2LevelRegister>,
    ) -> Image {
        self.request_set_inner(id, input, None, ktx2_register, Some((path, header)))
    }

    pub(crate) fn request_set(&self, id: ImageId, input: Input, srcset: Option<Arc<str>>) -> Image {
        self.request_set_inner(
            id,
            input,
            srcset,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            None,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            None,
        )
    }

    fn request_set_inner(
        &self,
        id: ImageId,
        input: Input,
        srcset: Option<Arc<str>>,
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        ktx2_register: Option<crate::decode::Ktx2LevelRegister>,
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        ktx2_header: Option<(&std::path::Path, crate::ktx2::Ktx2FileHeader)>,
    ) -> Image {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            {
                state.touch_request_seq();
                if let Some((path, hdr)) = ktx2_header {
                    entries.register_ktx2_header_live(path, hdr, Arc::downgrade(&state));
                }
            }
            return Image::new(state);
        }
        // A small straight RGBA image (a 16 pt tile at 2x) is ready at once: its mips take
        // microseconds, less than handing it to a decoder, and the view that asked for it draws it
        // in the same frame rather than a placeholder first. Decode and finish outside `entries`
        // so the cache lock is never held during mip generation, `Image::finish`, or waking.
        if let Input::Blocks(_) = &input {
            drop(entries);
            let image = Image::new(self.new_state(id, Pixels::from_url(None, srcset), None));
            let defer_tail = input.decode(&|| true).is_some_and(|d| image.finish_sync_for_cache(d));
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
                return Image::new(state);
            }
            entries.insert(id, Arc::downgrade(image.state()));
            drop(entries);
            if defer_tail {
                crate::gpu_upload::schedule_tail_publish_or_defer(Arc::downgrade(image.state()));
            } else {
                (self.waker)();
            }
            return image;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Input::Rgba(w, h, _) = &input
            && u64::from(*w) * u64::from(*h) <= INLINE_RGBA_PIXELS
        {
            drop(entries);
            let image = Image::new(self.new_state(id, Pixels::from_url(None, srcset), None));
            let defer_tail = input.decode_caught(&|| true).is_some_and(|d| image.finish_sync_for_cache(d));
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
                return Image::new(state);
            }
            entries.insert(id, Arc::downgrade(image.state()));
            drop(entries);
            if defer_tail {
                crate::gpu_upload::schedule_tail_publish_or_defer(Arc::downgrade(image.state()));
            } else {
                (self.waker)();
            }
            return image;
        }
        let url: Option<Arc<str>> = match &input {
            Input::Url(url, _) => Some(url.as_str().into()),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlLimited(limited) => Some(limited.0.as_str().into()),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlScaled(scaled) => Some(scaled.0.as_str().into()),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlResized(resized) => Some(resized.0.as_str().into()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::File(path, _) => Some(path.to_string_lossy().into()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileLimited(limited) => Some(limited.0.to_string_lossy().into()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileScaled(scaled) => Some(scaled.0.to_string_lossy().into()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileResized(resized) => Some(resized.0.to_string_lossy().into()),
            _ => None,
        };
        let reload = crate::gpu_only::ReloadInput::from_input(&input)
            .map(|input| ReloadSpec { input, waker: self.waker.clone() });
        let image = Image::new(self.new_state(id, Pixels::from_url(url, srcset), reload));
        entries.insert(id, Arc::downgrade(image.state()));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Some((path, hdr)) = ktx2_header {
            entries.register_ktx2_header_live(path, hdr, Arc::downgrade(image.state()));
        }
        drop(entries);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if !decode_later(Job { target: JobTarget::Image(Arc::downgrade(image.state())), input, waker: self.waker.clone(), ktx2_register }) {
            image.finish(Err(ImageError("image worker stopped".into())));
        }
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        {
            // The task holds the image weakly, so a request dropped before it runs (a view's
            // guess, replaced in the same frame once layout knows the size) fetches nothing,
            // and one dropped while its bytes download or decode aborts its fetch and never
            // finishes or wakes.
            let weak = Arc::downgrade(image.state());
            let wake = self.waker.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let alive = || wanted(&weak);
                if !alive() { return; }
                let Some(decoded) = decode_input_web(input, &weak, &alive).await else { return };
                let Some(state) = weak.upgrade() else { return };
                Image::new(state).finish(decoded);
                wake();
            });
        }
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
        {
            if let Some(decoded) = input.decode(&|| true) {
                image.finish(decoded);
                (self.waker)();
            }
        }
        image
    }
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
pub(crate) async fn decode_input_web(
    input: Input,
    weak: &Weak<State>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, DecodeFailure>> {
    match input {
        Input::Url(url, px) => from_url::fetch_and_land_in_slices(&url, px, weak, alive)
            .await
            .map(|res| res.map_err(DecodeFailure::from)),
        Input::UrlLimited(limited) => {
            let (url, px, limits) = *limited;
            from_url::fetch_and_land_with_limits_in_slices(&url, px, limits, weak, alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        Input::UrlScaled(scaled) => {
            let (url, max_px, limits) = *scaled;
            from_url::fetch_and_land_scaled_in_slices(&url, max_px, limits, weak, alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        Input::UrlResized(resized) => {
            let (url, target, limits) = *resized;
            from_url::fetch_and_land_scaled_in_slices(&url, target.max_px(), limits, weak, alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        Input::Encoded(bytes) if browser_decodes(&bytes) => {
            decode_encoded_in_browser(&bytes, ImageLimits::new(), None, true, alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        Input::EncodedLimited(bytes, limits) if browser_decodes(&bytes) => {
            let limits = *limits;
            let allow_anim = crate::animated::web::allow_browser_animation(None, limits);
            decode_encoded_in_browser(&bytes, limits, None, allow_anim, alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        Input::EncodedScaled(bytes, max_px) if browser_decodes(&bytes) => {
            decode_encoded_in_browser(&bytes, ImageLimits::new(), Some(max_px), false, alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        Input::EncodedScaledLimited(bytes, max_px, limits) if browser_decodes(&bytes) => {
            let limits = *limits;
            let allow_anim = crate::animated::web::allow_browser_animation(Some(max_px), limits);
            decode_encoded_in_browser(&bytes, limits, Some(max_px), allow_anim, alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        Input::EncodedResized(resized) if browser_decodes(&resized.0) => {
            let (bytes, target, limits) = *resized;
            let orig = crate::probe::web_upright_dimensions(&bytes);
            let max_px = orig.map_or_else(|| target.max_px(), |[w, h]| {
                let (tw, th) = target.dimensions(w, h);
                tw.max(th)
            });
            let allow_anim = crate::animated::web::allow_browser_animation(Some(max_px), limits);
            decode_encoded_in_browser(&bytes, limits, Some(max_px), allow_anim, alive)
                .await
                .map(|mut res| {
                    if let (Ok(decoded), Some([w, h])) = (&mut res, orig)
                        && decoded.intrinsic.is_none()
                    {
                        decoded.intrinsic = Some([w as f32, h as f32]);
                    }
                    res.map_err(DecodeFailure::from)
                })
        }
        #[cfg(not(feature = "svg"))]
        Input::Svg(bytes, px) => {
            from_url::decode_svg_in_browser("svg", &bytes, px, ImageLimits::new(), alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        #[cfg(not(feature = "svg"))]
        Input::SvgLimited(svg) => {
            let (bytes, px, limits) = *svg;
            from_url::decode_svg_in_browser("svg", &bytes, px, limits, alive)
                .await
                .map(|res| res.map_err(DecodeFailure::from))
        }
        input => input.decode(alive),
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[path = "cache_tests.rs"]
mod tests;
