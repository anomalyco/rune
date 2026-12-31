//! Encoded image loads: cache keys and decoder inputs for bytes and files.

use std::sync::Arc;

use super::{Image, ImageCache, ImageId, ImageLimits, Input, SvgFontSnapshot};
use crate::decode::{hash_limits, icon_pixels, scaled_pixels};
use crate::mips::ResizeTarget;
use crate::place::{SurfaceFit, snap_box_axis};

#[inline]
fn capture_for_bytes(bytes: &[u8]) -> SvgFontSnapshot {
    #[cfg(feature = "svg-text")]
    if crate::svg::has_default_svg_fonts() && crate::decode::is_svg(bytes) {
        return SvgFontSnapshot::capture();
    }
    #[cfg(not(feature = "svg-text"))]
    let _ = bytes;
    SvgFontSnapshot::empty()
}

/// Converts a logical extent for `load_resized` / `file_resized` to device pixels using the same
/// resting nearest-pixel snap as `El::pixels_fit` (`place::snap_box_axis`), clamped to
/// `1..=MAX_SIDE` (non-finite or non-positive inputs clamp to 1 px).
#[inline]
pub(super) fn resized_pixels(size_pt: f32, scale: f32) -> u32 {
    if !size_pt.is_finite() || !scale.is_finite() || size_pt <= 0.0 || scale <= 0.0 {
        return 1;
    }
    let (px, _) = snap_box_axis(size_pt, scale, 1.0);
    if px.is_finite() { px.clamp(1.0, crate::MAX_SIDE as f32) as u32 } else { 1 }
}

#[inline]
pub(super) const fn fit_tag(fit: SurfaceFit) -> u8 {
    match fit {
        SurfaceFit::Fit => 0,
        SurfaceFit::Fill => 1,
        SurfaceFit::Stretch => 2,
        SurfaceFit::ScaleDown => 3,
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn file_scaled_level_id(
    path: &std::path::Path,
    start_level: usize,
    limits: Option<ImageLimits>,
) -> ImageId {
    let mut hash = rune_core::blake3::Hasher::new();
    match limits {
        None => {
            hash.update(b"rune-file-scaled-level\0");
            hash.update(path.as_os_str().as_encoded_bytes());
            hash.update(&[0]);
            hash.update(&(start_level as u32).to_le_bytes());
        }
        Some(limits) => {
            hash.update(b"rune-file-scaled-limited-level\0");
            hash.update(path.as_os_str().as_encoded_bytes());
            hash.update(&[0]);
            hash.update(&(start_level as u32).to_le_bytes());
            hash_limits(&mut hash, limits);
        }
    }
    *hash.finalize().as_bytes()
}

impl ImageCache {
    /// PNG (APNG animates), JPEG, GIF and WebP (both animate), BMP, ICO, AVIF (with the `avif`
    /// feature; stills only), JPEG XL (with the `jxl` feature; bare codestream or ISO-BMFF
    /// container, first frame for animations), OpenEXR (with the `exr` feature; stills clamped to
    /// `[0, 1]` and encoded to sRGB), HEIF/HEIC (with the `heif` feature and system `libheif`
    /// installed; stills only), modern ICNS containing a PNG representation, or SVG (plain or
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
    /// AVIF and JPEG XL). Animated GIF, animated WebP, animated AVIF (`avis`) and browser-decoded
    /// APNG decode every frame through WebCodecs `ImageDecoder` where available, feeding the same
    /// timing, loop count and memory-budget rules as native; where `ImageDecoder` is absent or
    /// lacks the format, they fall back to their first frame through `createImageBitmap`, as does
    /// animated JPEG XL.
    #[inline]
    pub fn load(&self, bytes: impl Into<Arc<[u8]>>) -> Image {
        self.load_arc(bytes.into())
    }

    /// Non-generic body of [`ImageCache::load`], applying [`ImageCache::default_limits`].
    fn load_arc(&self, bytes: Arc<[u8]>) -> Image {
        if self.default_limits.is_default() {
            self.load_unbounded_arc(bytes)
        } else {
            self.load_limited_arc(bytes, self.default_limits)
        }
    }

    fn load_unbounded_arc(&self, bytes: Arc<[u8]>) -> Image {
        let svg_fonts = capture_for_bytes(&bytes);
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-encoded\0");
        hash.update(&bytes);
        svg_fonts.mix_hash(&mut hash);
        let id = *hash.finalize().as_bytes();
        self.request(id, svg_fonts, Input::Encoded(bytes))
    }

    /// Like [`ImageCache::load`], but enforces caller-supplied per-load [`ImageLimits`] (clamped
    /// to Rune's global ceiling) during preflight, inside the native AVIF decoder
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
            return self.load_unbounded_arc(bytes);
        }
        let svg_fonts = capture_for_bytes(&bytes);
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-encoded-limited\0");
        hash_limits(&mut hash, limits);
        hash.update(&bytes);
        svg_fonts.mix_hash(&mut hash);
        self.request(*hash.finalize().as_bytes(), svg_fonts, Input::EncodedLimited(bytes, Box::new(limits)))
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
    /// Registers a caller-supplied block-compressed mip chain (`ASTC` LDR or `BC7`) under a
    /// 32-byte content `key` without opening a file or expanding blocks to RGBA.
    ///
    /// Validation completes synchronously without spawning a decoder worker, and a live cache hit
    /// for `key` returns immediately in O(1).
    pub fn blocks(&self, key: ImageId, blocks: crate::Blocks) -> Image {
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-blocks\0");
        hash.update(&key);
        let id = *hash.finalize().as_bytes();
        self.request_lazy(id, SvgFontSnapshot::empty(), || Input::Blocks(Box::new(blocks)))
    }

    pub fn load_keyed(&self, key: ImageId, bytes: impl Into<Arc<[u8]>>) -> Image {
        if self.default_limits.is_default() {
            self.load_keyed_unbounded(key, bytes)
        } else {
            self.load_keyed_limited(key, bytes, self.default_limits)
        }
    }

    fn load_keyed_unbounded(&self, key: ImageId, bytes: impl Into<Arc<[u8]>>) -> Image {
        let svg_fonts = SvgFontSnapshot::capture();
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-keyed\0");
        hash.update(&key);
        svg_fonts.mix_hash(&mut hash);
        let id = *hash.finalize().as_bytes();
        self.request_lazy(id, svg_fonts, || Input::Encoded(bytes.into()))
    }

    fn load_keyed_limited(
        &self,
        key: ImageId,
        bytes: impl Into<Arc<[u8]>>,
        limits: ImageLimits,
    ) -> Image {
        let svg_fonts = SvgFontSnapshot::capture();
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-keyed-limited\0");
        hash_limits(&mut hash, limits);
        hash.update(&key);
        svg_fonts.mix_hash(&mut hash);
        let id = *hash.finalize().as_bytes();
        self.request_lazy(id, svg_fonts, || Input::EncodedLimited(bytes.into(), Box::new(limits)))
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
            return self.load_keyed_unbounded(key, bytes);
        }
        self.load_keyed_limited(key, bytes, limits)
    }

    /// Like [`ImageCache::rgba`], but deduplicates by a caller-supplied 32-byte `key` instead of
    /// hashing the pixel buffer on the calling thread.
    ///
    /// Use this when an app decodes images itself and already knows a stable identity for the
    /// pixels (such as the file's SHA-256/BLAKE3 digest or a path and version). The cache hashes
    /// `key` under a dedicated domain prefix so keys never collide with [`ImageCache::rgba`],
    /// [`ImageCache::load_keyed`], or other cache methods, and checks for a live entry before
    /// calling `bytes.into()`: a cache hit returns in O(1) without converting or reading `bytes`.
    /// On a miss, `bytes` are converted once and validated, premultiplied, and mipmapped just like
    /// [`ImageCache::rgba`] (inline for small images up to 64 × 64 px and off-thread for larger
    /// ones on native; async/sync on `wasm32`).
    ///
    /// Callers must ensure different pixel buffers use different keys, or drop all existing
    /// [`Image`] handles for `key` (or call [`ImageCache::evict`]) before reusing a key.
    ///
    /// # Example
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let key = [7u8; 32];
    /// let first = cache.rgba_keyed(key, 4, 4, vec![200u8; 4 * 4 * 4]);
    /// let hit = cache.rgba_keyed(key, 4, 4, Vec::new());
    /// assert_eq!(first.id(), hit.id());
    /// assert_eq!(first.wait(), Ok([4, 4]));
    /// ```
    #[inline]
    pub fn rgba_keyed(
        &self,
        key: ImageId,
        width: u32,
        height: u32,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Image {
        let id = Self::rgba_keyed_id(key);
        self.request_lazy(id, SvgFontSnapshot::empty(), || Input::Rgba(width, height, bytes.into()))
    }

    fn rgba_keyed_id(key: ImageId) -> ImageId {
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-rgba8-keyed\0");
        hash.update(&key);
        *hash.finalize().as_bytes()
    }

    /// Uploads a pre-decoded straight-alpha RGBA8 animation keyed by `(key, limits)` without
    /// re-encoding to APNG or GIF, returning an existing live entry in O(1) on a cache hit.
    ///
    /// Validates dimensions, frame and delay lengths, and `limits` (`max_side`, `max_pixels`,
    /// `max_alloc`, `first_frame_only`, `mips`). Single-frame inputs (or `first_frame_only`)
    /// become stills; multi-frame inputs fail with [`ImageError`] when total eager frame bytes
    /// exceed `min(256 MiB, limits.max_alloc())` or when `animated` playback is disabled.
    pub fn rgba_animated_keyed(
        &self,
        key: ImageId,
        animation: crate::AnimatedRgba,
        limits: ImageLimits,
    ) -> Image {
        let id = crate::animated::animated_rgba_keyed_id(key, limits);
        self.request_lazy(id, SvgFontSnapshot::empty(), || {
            Input::AnimatedRgba(Box::new((
                animation,
                limits,
                crate::animated::decode_animated_rgba_alive,
            )))
        })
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

    /// Non-generic body of [`ImageCache::load_scaled`], applying [`ImageCache::default_limits`].
    fn load_scaled_arc(&self, bytes: Arc<[u8]>, size_pt: f32, scale: f32) -> Image {
        if self.default_limits.is_default() {
            self.load_scaled_unbounded(bytes, size_pt, scale)
        } else {
            self.load_scaled_limited(bytes, size_pt, scale, self.default_limits)
        }
    }

    fn load_scaled_unbounded(&self, bytes: Arc<[u8]>, size_pt: f32, scale: f32) -> Image {
        let max_px = scaled_pixels(size_pt, scale);
        let svg_fonts = capture_for_bytes(&bytes);
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-encoded-scaled\0");
        hash.update(&max_px.to_le_bytes());
        hash.update(&bytes);
        svg_fonts.mix_hash(&mut hash);
        self.request(*hash.finalize().as_bytes(), svg_fonts, Input::EncodedScaled(bytes, max_px))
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
            return self.load_scaled_unbounded(bytes, size_pt, scale);
        }
        self.load_scaled_limited(bytes, size_pt, scale, limits)
    }

    /// Non-generic body of [`ImageCache::load_scaled_with_limits`] for non-default `limits`.
    fn load_scaled_limited(&self, bytes: Arc<[u8]>, size_pt: f32, scale: f32, limits: ImageLimits) -> Image {
        let max_px = scaled_pixels(size_pt, scale);
        let svg_fonts = capture_for_bytes(&bytes);
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-encoded-scaled-limited\0");
        hash.update(&max_px.to_le_bytes());
        hash_limits(&mut hash, limits);
        hash.update(&bytes);
        svg_fonts.mix_hash(&mut hash);
        self.request(*hash.finalize().as_bytes(), svg_fonts, Input::EncodedScaledLimited(bytes, max_px, Box::new(limits)))
    }

    /// Like [`ImageCache::load_scaled`], but targets a rectangular logical box `size_pt`
    /// (`[width_pt, height_pt]`) at `scale` device pixels per point using `fit`
    /// ([`SurfaceFit::Fit`], [`SurfaceFit::Fill`], [`SurfaceFit::Stretch`], or [`SurfaceFit::ScaleDown`]), decoding directly
    /// to exact Retina physical dimensions while preserving the oriented source dimensions on
    /// [`Image::intrinsic_size`].
    ///
    /// Each axis rounds to the nearest device pixel using the same resting snap as `El::pixels_fit`
    /// and clamps to `1..=8192` px (non-finite or non-positive inputs clamp to 1 px), so decoded
    /// images match their drawn size 1:1 instead of rounding 1 px up. Never upscales rasters whose
    /// dimensions are already at or below the target box. Use this
    /// for non-square shelf cards and media tiles so decoded textures pack cleanly onto shared
    /// shelf pages (`<= 512 px`) instead of decoding oversized axes. Streaming animations
    /// (`with_stream_animations_over`) and `wasm32` browser-decoded formats fit within the
    /// derived aspect-preserving bounding box while preserving [`Image::intrinsic_size`].
    ///
    /// # Example
    /// ```
    /// # #[cfg(feature = "svg")]
    /// # {
    /// use std::sync::Arc;
    /// use rune_image::{ImageCache, SurfaceFit};
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#000"/></svg>"##;
    /// let card = cache.load_resized(&svg[..], [32.0, 12.0], 2.0, SurfaceFit::Fit);
    /// assert_eq!(card.wait(), Ok([48, 24]));
    /// assert_eq!(card.intrinsic_size(), Some([16.0, 8.0]));
    /// # }
    /// ```
    #[inline]
    pub fn load_resized(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        size_pt: [f32; 2],
        scale: f32,
        fit: SurfaceFit,
    ) -> Image {
        self.load_resized_arc(bytes.into(), size_pt, scale, fit, self.default_limits)
    }

    /// Like [`ImageCache::load_resized`], enforcing explicit caller-supplied [`ImageLimits`]
    /// instead of [`ImageCache::default_limits`].
    #[inline]
    pub fn load_resized_with_limits(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        size_pt: [f32; 2],
        scale: f32,
        fit: SurfaceFit,
        limits: ImageLimits,
    ) -> Image {
        self.load_resized_arc(bytes.into(), size_pt, scale, fit, limits)
    }

    fn load_resized_arc(
        &self,
        bytes: Arc<[u8]>,
        size_pt: [f32; 2],
        scale: f32,
        fit: SurfaceFit,
        limits: ImageLimits,
    ) -> Image {
        let target_w = resized_pixels(size_pt[0], scale);
        let target_h = resized_pixels(size_pt[1], scale);
        let target = ResizeTarget::exact(target_w, target_h, fit);
        let mut hash = rune_core::blake3::Hasher::new();
        if limits.is_default() {
            hash.update(b"rune-encoded-resized\0");
        } else {
            hash.update(b"rune-encoded-resized-limited\0");
            hash_limits(&mut hash, limits);
        }
        hash.update(&target_w.to_le_bytes());
        hash.update(&target_h.to_le_bytes());
        let svg_fonts = capture_for_bytes(&bytes);
        hash.update(&[fit_tag(fit)]);
        hash.update(&bytes);
        svg_fonts.mix_hash(&mut hash);
        self.request(*hash.finalize().as_bytes(), svg_fonts, Input::EncodedResized(Box::new((bytes, target, limits))))
    }

    /// SVG or SVGZ bytes rasterized to fit `size_pt` points square at `scale` device pixels per
    /// point (pass the window's `Env::scale`), keeping the drawing's aspect ratio.
    /// Rasterize at the largest size the image draws at: smaller draws use its mips, so 16 pt at
    /// 2× stays crisp. Handles are shared by content, size and scale.
    #[inline]
    pub fn svg(&self, bytes: impl Into<Arc<[u8]>>, size_pt: f32, scale: f32) -> Image {
        self.svg_arc(bytes.into(), size_pt, scale)
    }

    /// Non-generic body of [`ImageCache::svg`], applying [`ImageCache::default_limits`].
    fn svg_arc(&self, bytes: Arc<[u8]>, size_pt: f32, scale: f32) -> Image {
        let px = icon_pixels(size_pt, scale);
        let svg_fonts = SvgFontSnapshot::capture();
        if self.default_limits.is_default() {
            let mut hash = rune_core::blake3::Hasher::new();
            hash.update(b"rune-svg\0");
            hash.update(&px.to_le_bytes());
            hash.update(&bytes);
            svg_fonts.mix_hash(&mut hash);
            self.request(*hash.finalize().as_bytes(), svg_fonts, Input::Svg(bytes, px))
        } else {
            let limits = self.default_limits;
            let mut hash = rune_core::blake3::Hasher::new();
            hash.update(b"rune-svg-limited\0");
            hash.update(&px.to_le_bytes());
            hash_limits(&mut hash, limits);
            hash.update(&bytes);
            svg_fonts.mix_hash(&mut hash);
            self.request(*hash.finalize().as_bytes(), svg_fonts, Input::SvgLimited(Box::new((bytes, px, limits))))
        }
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

    /// Non-generic body of [`ImageCache::file`], applying [`ImageCache::default_limits`].
    fn file_at(&self, path: &std::path::Path, size_pt: f32, scale: f32) -> Image {
        if self.default_limits.is_default() {
            self.file_unbounded(path, size_pt, scale)
        } else {
            self.file_limited(path, size_pt, scale, self.default_limits)
        }
    }

    fn file_unbounded(&self, path: &std::path::Path, size_pt: f32, scale: f32) -> Image {
        let path = path.to_path_buf();
        let px = icon_pixels(size_pt, scale);
        let mut hash = rune_core::blake3::Hasher::new();
        let svg_fonts = SvgFontSnapshot::capture();
        hash.update(b"rune-file\0");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(&[0]);
        hash.update(&px.to_le_bytes());
        svg_fonts.mix_hash(&mut hash);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let input = Input::Url(path.to_string_lossy().into_owned(), px);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let input = Input::File(path, px);
        self.request(*hash.finalize().as_bytes(), svg_fonts, input)
    }

    /// Like [`ImageCache::file`], but enforces caller-supplied per-load [`ImageLimits`] (including
    /// [`ImageLimits::with_mips`], [`ImageLimits::with_gpu_only`], and
    /// [`ImageLimits::with_first_frame_only`]).
    ///
    /// Default limits share cache entries with [`ImageCache::file`]; custom limits derive a
    /// distinct cache key so tighter or GPU-only loads never poison full-budget loads of the same
    /// file.
    pub fn file_with_limits(
        &self,
        path: impl AsRef<std::path::Path>,
        size_pt: f32,
        scale: f32,
        limits: ImageLimits,
    ) -> Image {
        if limits.is_default() {
            return self.file_unbounded(path.as_ref(), size_pt, scale);
        }
        self.file_limited(path.as_ref(), size_pt, scale, limits)
    }

    /// Non-generic body of [`ImageCache::file_with_limits`] for non-default `limits`.
    fn file_limited(&self, path: &std::path::Path, size_pt: f32, scale: f32, limits: ImageLimits) -> Image {
        let path = path.to_path_buf();
        let px = icon_pixels(size_pt, scale);
        let mut hash = rune_core::blake3::Hasher::new();
        let svg_fonts = SvgFontSnapshot::capture();
        hash.update(b"rune-file-limited\0");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(&[0]);
        hash.update(&px.to_le_bytes());
        hash_limits(&mut hash, limits);
        svg_fonts.mix_hash(&mut hash);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let input = Input::UrlLimited(Box::new((path.to_string_lossy().into_owned(), px, limits)));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let input = Input::FileLimited(Box::new((path, px, limits)));
        self.request(*hash.finalize().as_bytes(), svg_fonts, input)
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

    /// Non-generic body of [`ImageCache::file_scaled`], applying [`ImageCache::default_limits`].
    fn file_scaled_at(&self, path: &std::path::Path, size_pt: f32, scale: f32) -> Image {
        let custom = (!self.default_limits.is_default()).then_some(self.default_limits);
        self.file_scaled_dispatch(path, size_pt, scale, custom)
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
            return self.file_scaled_dispatch(path.as_ref(), size_pt, scale, None);
        }
        self.file_scaled_limited(path.as_ref(), size_pt, scale, limits)
    }

    /// Non-generic body of [`ImageCache::file_scaled_with_limits`] for non-default `limits`.
    fn file_scaled_limited(&self, path: &std::path::Path, size_pt: f32, scale: f32, limits: ImageLimits) -> Image {
        self.file_scaled_dispatch(path, size_pt, scale, Some(limits))
    }

    /// Like [`ImageCache::file_scaled`], but targets a rectangular logical box `size_pt`
    /// (`[width_pt, height_pt]`) at `scale` device pixels per point using `fit`
    /// ([`SurfaceFit::Fit`], [`SurfaceFit::Fill`], [`SurfaceFit::Stretch`], or [`SurfaceFit::ScaleDown`]), decoding directly
    /// to exact Retina physical dimensions while preserving the oriented source dimensions on
    /// [`Image::intrinsic_size`].
    ///
    /// Each axis rounds to the nearest device pixel using the same resting snap as `El::pixels_fit`
    /// and clamps to `1..=8192` px (non-finite or non-positive inputs clamp to 1 px). Applies
    /// [`ImageCache::default_limits`] (for example `with_gpu_only(true)` +
    /// `with_first_frame_only(true)` on media-heavy caches). On `wasm32`, browser-fetched URLs
    /// scale to fit `max(target_w, target_h)`. Use [`ImageCache::file_resized_with_limits`] to
    /// override limits per call.
    #[inline]
    pub fn file_resized(
        &self,
        path: impl AsRef<std::path::Path>,
        size_pt: [f32; 2],
        scale: f32,
        fit: SurfaceFit,
    ) -> Image {
        self.file_resized_at(path.as_ref(), size_pt, scale, fit, self.default_limits)
    }

    /// Like [`ImageCache::file_resized`], enforcing explicit caller-supplied [`ImageLimits`]
    /// instead of [`ImageCache::default_limits`].
    #[inline]
    pub fn file_resized_with_limits(
        &self,
        path: impl AsRef<std::path::Path>,
        size_pt: [f32; 2],
        scale: f32,
        fit: SurfaceFit,
        limits: ImageLimits,
    ) -> Image {
        self.file_resized_at(path.as_ref(), size_pt, scale, fit, limits)
    }

    fn file_resized_at(
        &self,
        path: &std::path::Path,
        size_pt: [f32; 2],
        scale: f32,
        fit: SurfaceFit,
        limits: ImageLimits,
    ) -> Image {
        let path = path.to_path_buf();
        let target_w = resized_pixels(size_pt[0], scale);
        let target_h = resized_pixels(size_pt[1], scale);
        let target = ResizeTarget::exact(target_w, target_h, fit);
        let mut hash = rune_core::blake3::Hasher::new();
        if limits.is_default() {
            hash.update(b"rune-file-resized\0");
        } else {
            hash.update(b"rune-file-resized-limited\0");
            hash_limits(&mut hash, limits);
        }
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(&[0]);
        hash.update(&target_w.to_le_bytes());
        let svg_fonts = SvgFontSnapshot::capture();
        hash.update(&target_h.to_le_bytes());
        hash.update(&[fit_tag(fit)]);
        svg_fonts.mix_hash(&mut hash);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let input = Input::UrlResized(Box::new((path.to_string_lossy().into_owned(), target, limits)));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let input = Input::FileResized(Box::new((path, target, limits)));
        self.request(*hash.finalize().as_bytes(), svg_fonts, input)
    }

    fn file_scaled_dispatch(
        &self,
        path: &std::path::Path,
        size_pt: f32,
        scale: f32,
        custom_limits: Option<ImageLimits>,
    ) -> Image {
        let path = path.to_path_buf();
        let max_px = scaled_pixels(size_pt, scale);
        let eff_limits = custom_limits.unwrap_or_default();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let mut hash = rune_core::blake3::Hasher::new();
            match custom_limits {
                None => {
                    hash.update(b"rune-file-scaled\0");
                    hash.update(path.as_os_str().as_encoded_bytes());
                    hash.update(&[0]);
                    hash.update(&max_px.to_le_bytes());
                }
                Some(limits) => {
                    hash.update(b"rune-file-scaled-limited\0");
                    hash.update(path.as_os_str().as_encoded_bytes());
                    hash.update(&[0]);
                    hash.update(&max_px.to_le_bytes());
                    hash_limits(&mut hash, limits);
                }
            }
            let svg_fonts = SvgFontSnapshot::capture();
            svg_fonts.mix_hash(&mut hash);
            let input = Input::UrlScaled(Box::new((path.to_string_lossy().into_owned(), max_px, eff_limits)));
            return self.request(*hash.finalize().as_bytes(), svg_fonts, input);
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            // 1. Warm path: O(1) RAM lookup when any level of this KTX2 file is already live.
            let cached_hdr = {
                let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(hdr) = entries.lookup_live_ktx2_header(&path) {
                    let start_level = crate::ktx2::pick_start_level(
                        hdr.width,
                        hdr.height,
                        hdr.level_count,
                        max_px,
                    );
                    let level_id = file_scaled_level_id(&path, start_level, custom_limits);
                    if let Some(state) = entries.get(&level_id).and_then(std::sync::Weak::upgrade) {
                        state.touch_request_seq();
                        return Image::new(state);
                    }
                    Some((hdr, level_id))
                } else {
                    None
                }
            };
            let reg = crate::decode::Ktx2LevelRegister {
                cache: Arc::downgrade(&self.entries),
                path: path.clone(),
                limits: custom_limits,
            };
            if let Some((hdr, level_id)) = cached_hdr {
                let path_for_hdr = path.clone();
                let input = Input::FileScaled(Box::new((path, max_px, eff_limits)));
                return self.request_with_ktx2_header(level_id, input, &path_for_hdr, hdr, Some(reg));
            }
            // 2. Cold miss: zero filesystem I/O on the UI thread; hash (path, max_px, limits)
            //    and enqueue onto `DECODING`. Concurrent cold widths resolving to the same KTX2
            //    start level coalesce pre-body on the decode worker before reading/decompressing.
            let mut hash = rune_core::blake3::Hasher::new();
            match custom_limits {
                None => {
                    hash.update(b"rune-file-scaled\0");
                    hash.update(path.as_os_str().as_encoded_bytes());
                    hash.update(&[0]);
                    hash.update(&max_px.to_le_bytes());
                }
                Some(limits) => {
                    hash.update(b"rune-file-scaled-limited\0");
                    hash.update(path.as_os_str().as_encoded_bytes());
                    hash.update(&[0]);
                    hash.update(&max_px.to_le_bytes());
                    hash_limits(&mut hash, limits);
                }
            }
            let svg_fonts = SvgFontSnapshot::capture();
            svg_fonts.mix_hash(&mut hash);
            let input = Input::FileScaled(Box::new((path, max_px, eff_limits)));
            self.request_with_ktx2(*hash.finalize().as_bytes(), svg_fonts, input, Some(reg))
        }
    }
}
