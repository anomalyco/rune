//! `ImageCache`: content-addressed image handles that share one decode, and the requests that
//! queue one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
use std::sync::mpsc;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::decode::{INLINE_RGBA_PIXELS, Job, JobTarget, decode_later};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use crate::decode::{browser_decodes, decode_encoded_in_browser, wanted};
use crate::decode::{hash_limits, icon_pixels, scaled_pixels};
use crate::image::{Image, Input};
use crate::pixels::Pixels;
use crate::{DecodeFailure, ImageError, ImageId, ImageLimits, State, MAX_SIDE};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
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

pub(crate) struct CacheEntries {
    map: HashMap<ImageId, Weak<State>>,
    inserts_since_sweep: usize,
    gauge: procwatch::Lease,
    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    sweeps: usize,
}

impl CacheEntries {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            inserts_since_sweep: 0,
            gauge: procwatch::Lease::empty(&crate::IMAGE_CACHES_GAUGE),
            #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
            sweeps: 0,
        }
    }

    #[inline]
    pub(crate) fn map_bytes(&self) -> usize {
        self.map
            .capacity()
            .saturating_mul(std::mem::size_of::<(ImageId, Weak<State>)>() + 1)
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
}

/// Construct once during app setup. The cache deduplicates by content, not a path or pointer;
/// dropping all handles releases decoded pixels. Its images decode on the process's decoder
/// threads, which every cache shares. The waker should be the one supplied by `AppSpec::setup`.
pub struct ImageCache {
    pub(crate) entries: Mutex<CacheEntries>,
    waker: rune_core::Waker,
}
impl ImageCache {
    pub fn new(waker: rune_core::Waker) -> Self {
        Self { entries: Mutex::new(CacheEntries::new()), waker }
    }

    /// PNG (APNG animates), JPEG, GIF and WebP (both animate), BMP, ICO, AVIF (with the `avif`
    /// feature; stills only), JPEG XL (with the `jxl` feature; bare codestream or ISO-BMFF
    /// container, first frame for animations), modern ICNS containing a PNG representation, or SVG (plain or
    /// gzipped SVGZ, recognised by its content). Embedded RGB ICC colour profiles (PNG/APNG
    /// `iCCP`, JPEG `APP2`, WebP `ICCP`, GIF `ICCRGBG1`, and AVIF `colr` `prof`/`rICC`) are
    /// converted to sRGB with relative colorimetric intent (preserving alpha and clipping
    /// out-of-gamut colours) before mip generation; untagged, sRGB-equivalent, non-RGB, oversized,
    /// or unreadable profiles leave pixels unchanged. An SVG rasterizes at twice its own size; use
    /// [`ImageCache::svg`] to rasterize it at the size it draws at. Legacy ICNS codecs return an
    /// explicit error; callers can provide platform-decoded RGBA instead. An animation decodes
    /// every frame on the worker, and plays only while an element draws it in a shown window.
    /// On web the browser decodes everything but PNG, SVG and ICNS (and PNG/ICNS too when the
    /// `png` feature is disabled), matching the raster formats Chrome decodes (including animated
    /// AVIF and JPEG XL). Animated GIF, animated WebP and browser-decoded APNG decode every frame
    /// through WebCodecs `ImageDecoder` where available (Chrome, Edge and Firefox), feeding the
    /// same timing, loop count and memory-budget rules as native; where `ImageDecoder` is absent
    /// (such as Safari), they fall back to their first frame through `createImageBitmap`, as do
    /// animated AVIF and animated JPEG XL.
    #[inline]
    pub fn load(&self, bytes: impl Into<Arc<[u8]>>) -> Image {
        self.load_arc(bytes.into())
    }

    /// Non-generic body of [`ImageCache::load`].
    fn load_arc(&self, bytes: Arc<[u8]>) -> Image {
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-encoded\0");
        hash.update(&bytes);
        let id = *hash.finalize().as_bytes();
        self.request(id, Input::Encoded(bytes))
    }

    /// Like [`ImageCache::load`], but enforces caller-supplied per-load [`ImageLimits`] (clamped
    /// to Rune's global ceiling) during preflight, inside the native AVIF `rav1d` decoder
    /// (`frame_size_limit`), and before raster buffer allocation.
    ///
    /// Use this for preview surfaces, thumbnails, or untrusted feeds that should reject oversized
    /// inputs before allocating large frame buffers. Default limits share cache entries with
    /// [`ImageCache::load`]; tighter limits use distinct cache keys so a rejected preview load
    /// never poisons a full-budget load of the same bytes.
    #[inline]
    pub fn load_with_limits(&self, bytes: impl Into<Arc<[u8]>>, limits: ImageLimits) -> Image {
        self.load_limited_arc(bytes.into(), limits)
    }

    /// Non-generic body of [`ImageCache::load_with_limits`].
    fn load_limited_arc(&self, bytes: Arc<[u8]>, limits: ImageLimits) -> Image {
        if limits.is_default() {
            return self.load_arc(bytes);
        }
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-encoded-limited\0");
        hash_limits(&mut hash, limits);
        hash.update(&bytes);
        self.request(*hash.finalize().as_bytes(), Input::EncodedLimited(bytes, Box::new(limits)))
    }

    /// Like [`ImageCache::load`], but deduplicates by a caller-supplied 32-byte `key` instead of
    /// hashing `bytes` on the calling thread.
    ///
    /// Use this when an asset browser, disk cache, or thumbnail slab already holds a stable
    /// content-addressed key (such as a precomputed BLAKE3/SHA-256 digest or versioned slab entry
    /// ID). The cache hashes `key` under a dedicated domain prefix so caller keys never collide
    /// with [`ImageCache::load`] or other cache methods, and checks for a live entry before
    /// calling `bytes.into()`: a cache hit returns in O(1) without hashing, allocating, or copying
    /// `bytes`. On a miss, `bytes` are converted once and decoded off the calling thread
    /// identically to [`ImageCache::load`] (on both native and `wasm32`).
    ///
    /// Callers must ensure distinct payloads use distinct keys, or drop all existing [`Image`]
    /// handles for `key` before reloading updated bytes under the same key.
    ///
    /// # Example
    /// ```
    /// # #[cfg(feature = "svg")]
    /// # {
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#000"/></svg>"##;
    /// let key = [7u8; 32];
    /// let first = cache.load_keyed(key, &svg[..]);
    /// let hit = cache.load_keyed(key, &svg[..]);
    /// assert_eq!(first.id(), hit.id());
    /// assert_eq!(first.wait(), Ok([16, 16]));
    /// # }
    /// ```
    pub fn load_keyed(&self, key: ImageId, bytes: impl Into<Arc<[u8]>>) -> Image {
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-keyed\0");
        hash.update(&key);
        let id = *hash.finalize().as_bytes();
        self.request_lazy(id, || Input::Encoded(bytes.into()))
    }

    /// Like [`ImageCache::load_keyed`], but enforces caller-supplied per-load [`ImageLimits`]
    /// (clamped to Rune's global ceiling) during preflight, inside native decoders, and before
    /// raster buffer allocation, matching [`ImageCache::load_with_limits`].
    ///
    /// Default limits share cache entries with [`ImageCache::load_keyed`]; tighter or customized
    /// limits derive a distinct cache key so a rejected preview load never poisons a full-budget
    /// load for the same `key`. Like [`ImageCache::load_keyed`], a cache hit returns in O(1)
    /// without converting `bytes` into `Arc<[u8]>`.
    pub fn load_keyed_with_limits(
        &self,
        key: ImageId,
        bytes: impl Into<Arc<[u8]>>,
        limits: ImageLimits,
    ) -> Image {
        if limits.is_default() {
            return self.load_keyed(key, bytes);
        }
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-keyed-limited\0");
        hash_limits(&mut hash, limits);
        hash.update(&key);
        let id = *hash.finalize().as_bytes();
        self.request_lazy(id, || Input::EncodedLimited(bytes.into(), Box::new(limits)))
    }

    /// Like [`ImageCache::load`], but downsamples raster images to fit `size_pt` points square at
    /// `scale` device pixels per point (pass the window's `Env::scale`), keeping the aspect ratio
    /// and decoding only the first frame of animations, before building mipmaps.
    ///
    /// Rasters whose longest side is already at or below the target device pixel size are never
    /// upscaled. SVGs and SVGZs rasterize directly to the target pixel size (up to 4096 px) while
    /// preserving their document dimensions on [`Image::intrinsic_size`]. Handles are
    /// content-addressed by `(bytes, max_px)` where `max_px = (size_pt * scale).ceil().clamp(1, 8192)`
    /// (non-finite inputs clamp to 1 px).
    ///
    /// Use this for thumbnails, avatars, tray icons, and notification images drawn smaller than
    /// their source files so the cache and atlas store only the pixels needed and animated images
    /// stay still without waking idle frames.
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
    /// let thumb = cache.load_scaled(&svg[..], 32.0, 2.0);
    /// assert_eq!(thumb.wait(), Ok([64, 32]));
    /// assert_eq!(thumb.intrinsic_size(), Some([16.0, 8.0]));
    /// # }
    /// ```
    #[inline]
    pub fn load_scaled(&self, bytes: impl Into<Arc<[u8]>>, size_pt: f32, scale: f32) -> Image {
        self.load_scaled_arc(bytes.into(), size_pt, scale)
    }

    /// Non-generic body of [`ImageCache::load_scaled`].
    fn load_scaled_arc(&self, bytes: Arc<[u8]>, size_pt: f32, scale: f32) -> Image {
        let max_px = scaled_pixels(size_pt, scale);
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-encoded-scaled\0");
        hash.update(&max_px.to_le_bytes());
        hash.update(&bytes);
        self.request(*hash.finalize().as_bytes(), Input::EncodedScaled(bytes, max_px))
    }

    /// Like [`ImageCache::load_scaled`], but enforces caller-supplied per-load [`ImageLimits`]
    /// before decoding the source image and downsampling to `size_pt` at `scale`.
    pub fn load_scaled_with_limits(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        size_pt: f32,
        scale: f32,
        limits: ImageLimits,
    ) -> Image {
        let bytes = bytes.into();
        if limits.is_default() {
            return self.load_scaled_arc(bytes, size_pt, scale);
        }
        self.load_scaled_limited(bytes, size_pt, scale, limits)
    }

    /// Non-generic body of [`ImageCache::load_scaled_with_limits`] for non-default `limits`.
    fn load_scaled_limited(&self, bytes: Arc<[u8]>, size_pt: f32, scale: f32, limits: ImageLimits) -> Image {
        let max_px = scaled_pixels(size_pt, scale);
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-encoded-scaled-limited\0");
        hash.update(&max_px.to_le_bytes());
        hash_limits(&mut hash, limits);
        hash.update(&bytes);
        self.request(*hash.finalize().as_bytes(), Input::EncodedScaledLimited(bytes, max_px, Box::new(limits)))
    }

    /// SVG or SVGZ bytes rasterized to fit `size_pt` points square at `scale` device pixels per
    /// point (pass the window's `Env::scale`), keeping the drawing's aspect ratio.
    /// Rasterize at the largest size the image draws at: smaller draws use its mips, so 16 pt at
    /// 2× stays crisp. Handles are shared by content, size and scale.
    #[inline]
    pub fn svg(&self, bytes: impl Into<Arc<[u8]>>, size_pt: f32, scale: f32) -> Image {
        self.svg_arc(bytes.into(), size_pt, scale)
    }

    /// Non-generic body of [`ImageCache::svg`].
    fn svg_arc(&self, bytes: Arc<[u8]>, size_pt: f32, scale: f32) -> Image {
        let px = icon_pixels(size_pt, scale);
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-svg\0");
        hash.update(&px.to_le_bytes());
        hash.update(&bytes);
        self.request(*hash.finalize().as_bytes(), Input::Svg(bytes, px))
    }

    /// Bytes with a MIME type, as from a data URL or a `Content-Type` header: `image/svg+xml`
    /// rasterizes like [`ImageCache::svg`], anything else decodes like [`ImageCache::load`].
    pub fn load_mime(&self, bytes: impl Into<Arc<[u8]>>, mime: &str, size_pt: f32, scale: f32) -> Image {
        let essence = mime.split(';').next().unwrap_or("").trim();
        let bytes = bytes.into();
        if essence.eq_ignore_ascii_case("image/svg+xml") { self.svg_arc(bytes, size_pt, scale) } else { self.load_arc(bytes) }
    }

    /// An image file, read and decoded on the worker. `.svg` and `.svgz` files (or SVG content)
    /// rasterize like [`ImageCache::svg`]; other formats decode like [`ImageCache::load`], ignoring
    /// the size. Handles are shared by path, size and scale, so an edited file needs a new handle
    /// once the old ones drop. On web the path is a URL relative to the page, fetched as
    /// [`ImageCache::url`] does, so `cache.file("assets/logo.webp", ..)` works in both builds.
    #[inline]
    pub fn file(&self, path: impl AsRef<std::path::Path>, size_pt: f32, scale: f32) -> Image {
        self.file_at(path.as_ref(), size_pt, scale)
    }

    /// Non-generic body of [`ImageCache::file`].
    fn file_at(&self, path: &std::path::Path, size_pt: f32, scale: f32) -> Image {
        let path = path.to_path_buf();
        let px = icon_pixels(size_pt, scale);
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-file\0");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(&[0]);
        hash.update(&px.to_le_bytes());
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let input = Input::Url(path.to_string_lossy().into_owned(), px);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let input = Input::File(path, px);
        self.request(*hash.finalize().as_bytes(), input)
    }

    /// Like [`ImageCache::file`], but also downsamples raster files to fit `size_pt` points square
    /// at `scale` device pixels per point (pass the window's `Env::scale`), keeping the aspect
    /// ratio and decoding only the first frame of animations, before building mipmaps.
    ///
    /// Rasters whose longest side is already at or below the target device pixel size are never
    /// upscaled. `.svg` and `.svgz` files (or SVG content) rasterize directly to the target pixel
    /// size (up to 4096 px) while preserving [`Image::intrinsic_size`]. Handles are shared by path
    /// and target pixel size `max_px = (size_pt * scale).ceil().clamp(1, 8192)`, so an edited file
    /// needs a new handle once the old ones drop. On web the path is fetched relative to the page
    /// like [`ImageCache::url`] and scaled to fit.
    ///
    /// Use [`ImageCache::file_scaled_with_limits`] to opt in to source dimensions over 8192 px a
    /// side (via [`ImageLimits::with_max_source_side`] / [`ImageLimits::with_max_source_pixels`]).
    #[inline]
    pub fn file_scaled(&self, path: impl AsRef<std::path::Path>, size_pt: f32, scale: f32) -> Image {
        self.file_scaled_at(path.as_ref(), size_pt, scale)
    }

    /// Non-generic body of [`ImageCache::file_scaled`].
    fn file_scaled_at(&self, path: &std::path::Path, size_pt: f32, scale: f32) -> Image {
        let path = path.to_path_buf();
        let max_px = scaled_pixels(size_pt, scale);
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-file-scaled\0");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(&[0]);
        hash.update(&max_px.to_le_bytes());
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let input = Input::UrlScaled(Box::new((path.to_string_lossy().into_owned(), max_px, ImageLimits::new())));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let input = Input::FileScaled(Box::new((path, max_px, ImageLimits::new())));
        self.request(*hash.finalize().as_bytes(), input)
    }

    /// Like [`ImageCache::file_scaled`], but enforces caller-supplied per-load [`ImageLimits`]
    /// before decoding the source file and downsampling to `size_pt` at `scale`.
    ///
    /// Pass [`ImageLimits::with_max_source_side`], [`ImageLimits::with_max_source_pixels`], or
    /// [`ImageLimits::with_max_source_alloc`] to decode large trusted rasters (panoramas, 50–200 MP
    /// photos, scans) directly into a bounded display-sized texture. Default limits share cache
    /// entries with [`ImageCache::file_scaled`]; custom limits use distinct cache keys so a
    /// rejected load never poisons a load with raised source limits.
    pub fn file_scaled_with_limits(
        &self,
        path: impl AsRef<std::path::Path>,
        size_pt: f32,
        scale: f32,
        limits: ImageLimits,
    ) -> Image {
        if limits.is_default() {
            return self.file_scaled_at(path.as_ref(), size_pt, scale);
        }
        self.file_scaled_limited(path.as_ref(), size_pt, scale, limits)
    }

    /// Non-generic body of [`ImageCache::file_scaled_with_limits`] for non-default `limits`.
    fn file_scaled_limited(&self, path: &std::path::Path, size_pt: f32, scale: f32, limits: ImageLimits) -> Image {
        let path = path.to_path_buf();
        let max_px = scaled_pixels(size_pt, scale);
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-file-scaled-limited\0");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(&[0]);
        hash.update(&max_px.to_le_bytes());
        hash_limits(&mut hash, limits);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let input = Input::UrlScaled(Box::new((path.to_string_lossy().into_owned(), max_px, limits)));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let input = Input::FileScaled(Box::new((path, max_px, limits)));
        self.request(*hash.finalize().as_bytes(), input)
    }

    /// Straight-alpha sRGB RGBA8. Validation, premultiplication and mips happen off-thread.
    #[inline]
    pub fn rgba(&self, width: u32, height: u32, bytes: impl Into<Arc<[u8]>>) -> Image {
        self.rgba_arc(width, height, bytes.into())
    }

    /// Non-generic body of [`ImageCache::rgba`].
    fn rgba_arc(&self, width: u32, height: u32, bytes: Arc<[u8]>) -> Image {
        let mut hash = blake3::Hasher::new();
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
                if let Some(Ok(decoded)) = input.decode_caught(&|| true)
                    && target.store_mips_if_current(ticket, Arc::new(decoded))
                {
                    (self.waker)();
                }
                return Ok(());
            }
            if !decode_later(Job {
                target: JobTarget::Pixels { target: target.downgrade(), ticket },
                input,
                waker: self.waker.clone(),
            }) {
                return Err(RgbaError::WorkerStopped);
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let weak = target.downgrade();
            let wake = self.waker.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let Some(Ok(decoded)) = from_url::mip_chain_in_slices(width, height, &bytes, || weak.is_current(ticket)).await else {
                    return;
                };
                if weak.store_mips_if_current(ticket, Arc::new(decoded)) {
                    wake();
                }
            });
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
                return Image::new(state);
            }
        }
        self.request(id, make_input())
    }

    pub(crate) fn request(&self, id: ImageId, input: Input) -> Image {
        self.request_set(id, input, None)
    }

    pub(crate) fn request_set(&self, id: ImageId, input: Input, srcset: Option<Arc<str>>) -> Image {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
            return Image::new(state);
        }
        // A small straight RGBA image (a 16 pt tile at 2x) is ready at once: its mips take
        // microseconds, less than handing it to a decoder, and the view that asked for it draws it
        // in the same frame rather than a placeholder first. Decode and finish outside `entries`
        // so the cache lock is never held during mip generation, `Image::finish`, or waking.
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Input::Rgba(w, h, _) = &input
            && u64::from(*w) * u64::from(*h) <= INLINE_RGBA_PIXELS
        {
            drop(entries);
            let image = Image::new(Arc::new(State::new(id, Pixels::from_url(None, srcset))));
            if let Some(decoded) = input.decode_caught(&|| true) {
                image.finish(decoded);
            }
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
                return Image::new(state);
            }
            entries.insert(id, Arc::downgrade(image.state()));
            drop(entries);
            (self.waker)();
            return image;
        }
        let url: Option<Arc<str>> = match &input {
            Input::Url(url, _) => Some(url.as_str().into()),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlScaled(scaled) => Some(scaled.0.as_str().into()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::File(path, _) => Some(path.to_string_lossy().into()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileScaled(scaled) => Some(scaled.0.to_string_lossy().into()),
            _ => None,
        };
        let image = Image::new(Arc::new(State::new(id, Pixels::from_url(url, srcset))));
        entries.insert(id, Arc::downgrade(image.state()));
        drop(entries);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if !decode_later(Job { target: JobTarget::Image(Arc::downgrade(image.state())), input, waker: self.waker.clone() }) {
            image.state().decoded.set(Err(DecodeFailure::from(ImageError("image worker stopped".into())))).ok();
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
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
                let decoded = match input {
                    Input::Url(url, px) => match from_url::fetch_and_land_in_slices(&url, px, &weak, &alive).await {
                        Some(res) => res.map_err(DecodeFailure::from),
                        None => return,
                    },
                    Input::UrlScaled(scaled) => {
                        let (url, max_px, limits) = *scaled;
                        match from_url::fetch_and_land_scaled_in_slices(&url, max_px, limits, &weak, &alive).await {
                            Some(res) => res.map_err(DecodeFailure::from),
                            None => return,
                        }
                    }
                    Input::Encoded(bytes) if browser_decodes(&bytes) => {
                        match decode_encoded_in_browser(&bytes, ImageLimits::new(), None, true, &alive).await {
                            Some(res) => res.map_err(DecodeFailure::from),
                            None => return,
                        }
                    }
                    Input::EncodedLimited(bytes, limits) if browser_decodes(&bytes) => {
                        let limits = *limits;
                        let allow_anim = crate::animated::web::allow_browser_animation(None, limits);
                        match decode_encoded_in_browser(&bytes, limits, None, allow_anim, &alive).await {
                            Some(res) => res.map_err(DecodeFailure::from),
                            None => return,
                        }
                    }
                    Input::EncodedScaled(bytes, max_px) if browser_decodes(&bytes) => {
                        match decode_encoded_in_browser(&bytes, ImageLimits::new(), Some(max_px), false, &alive).await {
                            Some(res) => res.map_err(DecodeFailure::from),
                            None => return,
                        }
                    }
                    Input::EncodedScaledLimited(bytes, max_px, limits) if browser_decodes(&bytes) => {
                        let limits = *limits;
                        let allow_anim = crate::animated::web::allow_browser_animation(Some(max_px), limits);
                        match decode_encoded_in_browser(&bytes, limits, Some(max_px), allow_anim, &alive).await {
                            Some(res) => res.map_err(DecodeFailure::from),
                            None => return,
                        }
                    }
                    input => match input.decode(&alive) {
                        Some(res) => res,
                        None => return,
                    },
                };
                let Some(state) = weak.upgrade() else { return };
                Image::new(state).finish(decoded);
                wake();
            });
        }
        image
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "cache_tests.rs"]
mod tests;
