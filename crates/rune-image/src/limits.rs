//! Per-load and cache-default image decode budgets and retention policies for
//! [`crate::ImageCache::with_default_limits`], [`crate::ImageCache::load_with_limits`],
//! [`crate::ImageCache::load_keyed_with_limits`],
//! [`crate::ImageCache::load_scaled_with_limits`],
//! [`crate::ImageCache::load_resized_with_limits`],
//! [`crate::ImageCache::file_with_limits`], [`crate::ImageCache::file_scaled_with_limits`], and
//! [`crate::ImageCache::file_resized_with_limits`].
use crate::{MAX_ALLOC, MAX_PIXELS, MAX_SIDE};

/// Per-load (or cache-wide via [`crate::ImageCache::with_default_limits`]) decode limits and CPU
/// retention policy for [`crate::ImageCache::load_with_limits`],
/// [`crate::ImageCache::load_keyed_with_limits`],
/// [`crate::ImageCache::load_scaled_with_limits`],
/// [`crate::ImageCache::load_resized_with_limits`],
/// [`crate::ImageCache::file_with_limits`], [`crate::ImageCache::file_scaled_with_limits`], and
/// [`crate::ImageCache::file_resized_with_limits`].
///
/// Defaults to Rune's global raster ceiling (8192 px per side, 8192 × 8192 total pixels, and
/// 256 MiB decoded RGBA8 buffer). Callers that only render smaller preview surfaces can tighten
/// any limit with [`Self::with_max_side`], [`Self::with_max_pixels`], or [`Self::with_max_alloc`];
/// values above Rune's global ceiling are clamped so output limits never exceed the global cap.
///
/// For scaled loads of trusted large rasters (panoramas, 50–200 MP camera photos, scans) whose
/// downscaled output stays within the output limits, callers can opt in to higher source budgets
/// with [`Self::with_max_source_side`], [`Self::with_max_source_pixels`], and
/// [`Self::with_max_source_alloc`]. Unscaled loads (`load_with_limits`) always enforce the output
/// limits (`max_side`, `max_pixels`, `max_alloc`).
///
/// For native AVIF decoding (`avif` feature), the effective pixel budget is enforced inside
/// the native AVIF decoder (`Dav1dSettings::frame_size_limit` / OS bounds), in pre-decode ISO-BMFF/AV1 header preflight, and
/// again before allocating the RGBA8 conversion buffer. For native JPEG XL decoding (`jxl`
/// feature), dimensions and decoded RGBA8 size are enforced in header preflight, after
/// `ImageHeader` parsing, and before RGBA8 allocation, while `jxl-oxide`'s working-plane tracker
/// is sized proportionally to the validated pixel count. For native OpenEXR decoding (`exr`
/// feature), `displayWindow` and `dataWindow` dimensions are validated in header preflight and
/// again against the float decoder's `total_bytes()` before allocating source pixel buffers. For
/// opt-in HEIF/HEIC still decoding (`heif` feature), coded and display dimensions plus decoded
/// RGBA8 byte limits are enforced before calling `heif_decode_image` and again before copying pixel
/// planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageLimits {
    max_side: u32,
    max_pixels: u64,
    max_alloc: u64,
    max_encoded_bytes: u64,
    max_source_side: Option<u32>,
    max_source_pixels: Option<u64>,
    max_source_alloc: Option<u64>,
    stream_animations_over: Option<u64>,
    first_frame_only: bool,
    mips: bool,
    gpu_only: bool,
}

impl ImageLimits {
    /// Rune's global raster decode limits (8192 px per side, 67,108,864 pixels, 256 MiB).
    pub const fn new() -> Self {
        Self {
            max_side: MAX_SIDE,
            max_pixels: MAX_PIXELS,
            max_alloc: MAX_ALLOC,
            max_encoded_bytes: MAX_ALLOC,
            max_source_side: None,
            max_source_pixels: None,
            max_source_alloc: None,
            stream_animations_over: None,
            first_frame_only: false,
            mips: true,
            gpu_only: false,
        }
    }

    /// Caps both output image width and height to at most `max_side` pixels (clamped to 8192).
    pub const fn with_max_side(mut self, max_side: u32) -> Self {
        self.max_side = if max_side < MAX_SIDE { max_side } else { MAX_SIDE };
        self
    }

    /// Caps total output decoded pixel count (`width * height`) to at most `max_pixels` (clamped to
    /// `8192 * 8192`).
    pub const fn with_max_pixels(mut self, max_pixels: u64) -> Self {
        self.max_pixels = if max_pixels < MAX_PIXELS { max_pixels } else { MAX_PIXELS };
        self
    }

    /// Caps output decoded raster buffer bytes to at most `max_alloc` (clamped to 256 MiB).
    pub const fn with_max_alloc(mut self, max_alloc: u64) -> Self {
        self.max_alloc = if max_alloc < MAX_ALLOC { max_alloc } else { MAX_ALLOC };
        self
    }

    /// Caps encoded input payload bytes accepted by background fetchers
    /// ([`crate::ImageCache::fetch_keyed_with_limits`],
    /// [`crate::ImageCache::fetch_keyed_scaled_with_limits`]) to at most `max_bytes` (clamped to
    /// 256 MiB).
    ///
    /// Defaults to 256 MiB (`MAX_ALLOC`). The effective cap is passed to the fetcher closure and
    /// enforced again on the returned `Arc<[u8]>` before decoding.
    ///
    /// # Example
    /// ```
    /// use rune_image::ImageLimits;
    ///
    /// let limits = ImageLimits::new().with_max_encoded_bytes(512 * 1024);
    /// assert_eq!(limits.max_encoded_bytes(), 512 * 1024);
    /// assert_eq!(limits.with_max_encoded_bytes(u64::MAX), ImageLimits::new());
    /// ```
    pub const fn with_max_encoded_bytes(mut self, max_bytes: u64) -> Self {
        self.max_encoded_bytes = if max_bytes < MAX_ALLOC { max_bytes } else { MAX_ALLOC };
        self
    }

    /// Opts in to accepting source images up to `max_source_side` pixels per side during scaled
    /// loads ([`crate::ImageCache::load_scaled_with_limits`],
    /// [`crate::ImageCache::file_scaled_with_limits`]).
    ///
    /// Decoded outputs remain capped by [`Self::max_side`], [`Self::max_pixels`], and
    /// [`Self::max_alloc`]. When unset, scaled loads inherit [`Self::max_side`] (8192 px by
    /// default) so untrusted inputs keep the safe default ceiling.
    ///
    /// # Example
    /// ```
    /// use rune_image::ImageLimits;
    ///
    /// // Allow a 16000 × 3000 panorama to decode into a scaled preview while keeping outputs <= 8192 px.
    /// let limits = ImageLimits::new().with_max_source_side(16_384);
    /// assert_eq!(limits.max_source_side(), 16_384);
    /// assert_eq!(limits.max_side(), 8192);
    /// ```
    pub const fn with_max_source_side(mut self, max_source_side: u32) -> Self {
        self.max_source_side = Some(max_source_side);
        self
    }

    /// Opts in to accepting source images up to `max_source_pixels` total pixels (`width * height`)
    /// during scaled loads ([`crate::ImageCache::load_scaled_with_limits`],
    /// [`crate::ImageCache::file_scaled_with_limits`]).
    ///
    /// Decoded outputs remain capped by [`Self::max_side`], [`Self::max_pixels`], and
    /// [`Self::max_alloc`]. When unset, scaled loads inherit [`Self::max_pixels`] (`8192 * 8192`
    /// by default).
    pub const fn with_max_source_pixels(mut self, max_source_pixels: u64) -> Self {
        self.max_source_pixels = Some(max_source_pixels);
        self
    }

    /// Opts in to a higher intermediate source buffer allocation cap (`max_source_alloc` bytes)
    /// during scaled loads for formats that cannot stream rows during decode (such as interlaced
    /// PNG, JPEG, WebP, BMP, or AVIF).
    ///
    /// Non-interlaced PNGs stream row-by-row into the linear-light resampler and JPEGs decode into
    /// a 3-byte RGB8 intermediate before downsampling directly to RGBA8 (skipping a 4-byte full-
    /// size RGBA8 buffer). Decoded outputs remain capped by [`Self::max_alloc`].
    pub const fn with_max_source_alloc(mut self, max_source_alloc: u64) -> Self {
        self.max_source_alloc = Some(max_source_alloc);
        self
    }

    /// Opts into memory-bounded animation streaming when an animation's full decoded frame set
    /// (including mip chains) would exceed `bytes` (clamped to Rune's 256 MiB global ceiling and
    /// bounded by [`Self::max_alloc`] during decode).
    ///
    /// When unset (`None`, the default), [`crate::ImageCache::load`] and
    /// [`crate::ImageCache::load_with_limits`] eagerly decode every frame up to `max_alloc` for
    /// zero per-frame playback CPU, while [`crate::ImageCache::load_scaled`] and
    /// [`crate::ImageCache::load_scaled_with_limits`] decode frame 0 only.
    ///
    /// When set (`Some(bytes)`), both `load_with_limits` (at source resolution) and
    /// `load_scaled_with_limits` (fitted to the display box) animate unless
    /// [`Self::with_first_frame_only(true)`](Self::with_first_frame_only) is also set: animations
    /// whose decoded frames fit within `bytes` stay eager in memory, while larger ones retain
    /// frame 0, the encoded bytes, and at most two decoded frames driven by a shared background
    /// decoder thread.
    ///
    /// # Example
    /// ```
    /// use rune_image::ImageLimits;
    ///
    /// // Stream animations larger than 4 MiB; smaller animations stay eagerly decoded.
    /// let limits = ImageLimits::new().with_stream_animations_over(4 * 1024 * 1024);
    /// assert_eq!(limits.stream_animations_over(), Some(4 * 1024 * 1024));
    /// ```
    pub const fn with_stream_animations_over(mut self, bytes: u64) -> Self {
        self.stream_animations_over = Some(if bytes < MAX_ALLOC { bytes } else { MAX_ALLOC });
        self
    }

    /// Decodes only composited frame 0 of animated GIF, WebP, and APNG images as a static
    /// [`Image`](crate::Image) (`is_animated() == false`) without decoding later frames or
    /// starting animation playback or streaming.
    ///
    /// Defaults to `false`. When `true`, takes precedence over
    /// [`Self::with_stream_animations_over`] on both native and web, and composes with
    /// [`crate::ImageCache::load_with_limits`] / [`crate::ImageCache::load_keyed_with_limits`]
    /// (keeping full source resolution within the configured limits) as well as
    /// [`crate::ImageCache::load_scaled_with_limits`] /
    /// [`crate::ImageCache::file_scaled_with_limits`].
    ///
    /// # Example
    /// ```
    /// use rune_image::ImageLimits;
    ///
    /// let limits = ImageLimits::new().with_first_frame_only(true);
    /// assert!(limits.first_frame_only());
    /// assert_eq!(limits.with_first_frame_only(false), ImageLimits::new());
    /// ```
    pub const fn with_first_frame_only(mut self, first_frame_only: bool) -> Self {
        self.first_frame_only = first_frame_only;
        self
    }

    /// Controls whether linear-light sub-mip levels below level 0 are generated for this load.
    ///
    /// Defaults to `true`. When `false`, only mip level 0 is built (skipping sub-mip generation
    /// even for images over `1024 × 1024` pixels and for translucent images), `Image::mip_count()`
    /// is `1`, and atlas sampling clamps to level 0. Use this for full-size images drawn 1:1 (such
    /// as desktop backgrounds or lock screens) that never downscale.
    ///
    /// # Example
    /// ```
    /// use rune_image::ImageLimits;
    ///
    /// let limits = ImageLimits::new().with_mips(false);
    /// assert!(!limits.mips());
    /// assert_eq!(limits.with_mips(true), ImageLimits::new());
    /// ```
    pub const fn with_mips(mut self, mips: bool) -> Self {
        self.mips = mips;
        self
    }

    /// Releases decoded CPU pixel buffers for still images once uploaded to the GPU while keeping
    /// metadata (`Image::size`, `Image::intrinsic_size`, `Image::gamut`) and the re-decode source
    /// (file path for file loads, encoded `Arc<[u8]>` for byte loads).
    ///
    /// Defaults to `false`. Applies to still images only (ignored on multi-frame animations;
    /// combine with [`Self::with_first_frame_only(true)`](Self::with_first_frame_only) to force
    /// frame 0). When a GPU texture must be recreated (device loss, hide/wake, shelf resize, or a
    /// second window), the image re-decodes asynchronously from its retained source. While
    /// CPU pixels are released, every CPU readback (`Image::with_mip`, `Image::mip_to_rgba`,
    /// `Image::to_rgba`, `Image::frame_rgba`, `Pixels::to_rgba`) returns `None`.
    ///
    /// # Example
    /// ```
    /// use rune_image::ImageLimits;
    ///
    /// let limits = ImageLimits::new().with_gpu_only(true);
    /// assert!(limits.gpu_only());
    /// assert_eq!(limits.with_gpu_only(false), ImageLimits::new());
    /// ```
    pub const fn with_gpu_only(mut self, gpu_only: bool) -> Self {
        self.gpu_only = gpu_only;
        self
    }

    /// Maximum allowed output width or height in pixels.
    pub const fn max_side(self) -> u32 { self.max_side }

    /// Maximum allowed output total pixels (`width * height`).
    pub const fn max_pixels(self) -> u64 { self.max_pixels }

    /// Maximum allowed output decoded buffer allocation in bytes.
    pub const fn max_alloc(self) -> u64 { self.max_alloc }

    /// Maximum allowed encoded input payload size in bytes for background-fetched images.
    pub const fn max_encoded_bytes(&self) -> u64 { self.max_encoded_bytes }

    /// Maximum allowed source width or height in pixels for scaled loads (inherits
    /// [`Self::max_side`] when unset).
    pub const fn max_source_side(self) -> u32 {
        match self.max_source_side {
            Some(v) => v,
            None => self.max_side,
        }
    }

    /// Maximum allowed source total pixels (`width * height`) for scaled loads (inherits
    /// [`Self::max_pixels`] when unset).
    pub const fn max_source_pixels(self) -> u64 {
        match self.max_source_pixels {
            Some(v) => v,
            None => self.max_pixels,
        }
    }

    /// Maximum allowed intermediate source buffer allocation in bytes for scaled loads (inherits
    /// [`Self::max_alloc`] when unset).
    pub const fn max_source_alloc(self) -> u64 {
        match self.max_source_alloc {
            Some(v) => v,
            None => self.max_alloc,
        }
    }

    /// Decoded byte threshold above which animations stream instead of keeping every frame in
    /// memory, or `None` for the default eager / still-scaled policy.
    pub const fn stream_animations_over(self) -> Option<u64> { self.stream_animations_over }

    /// Whether animated images decode only their composited first frame as a static image.
    pub const fn first_frame_only(self) -> bool { self.first_frame_only }

    /// Whether linear-light sub-mip levels below level 0 are generated (`true` by default).
    pub const fn mips(self) -> bool { self.mips }

    /// Whether still images release their decoded CPU pixel buffers after GPU upload (`false` by
    /// default).
    pub const fn gpu_only(self) -> bool { self.gpu_only }

    /// Whether this matches Rune's global default limits.
    pub(crate) const fn is_default(self) -> bool {
        self.max_side == MAX_SIDE
            && self.max_pixels == MAX_PIXELS
            && self.max_alloc == MAX_ALLOC
            && self.max_encoded_bytes == MAX_ALLOC
            && self.max_source_side() == MAX_SIDE
            && self.max_source_pixels() == MAX_PIXELS
            && self.max_source_alloc() == MAX_ALLOC
            && self.stream_animations_over.is_none()
            && !self.first_frame_only
            && self.mips
            && !self.gpu_only
    }

    /// Tightest total pixel budget implied by `max_side`, `max_pixels`, and `max_alloc / 4`.
    pub(crate) const fn effective_max_pixels(self) -> u64 {
        let side_sq = (self.max_side as u64) * (self.max_side as u64);
        let alloc_px = self.max_alloc / 4;
        let a = if self.max_pixels < side_sq { self.max_pixels } else { side_sq };
        if a < alloc_px { a } else { alloc_px }
    }

    /// Pixel count limit for `libdav1d`'s `Dav1dSettings::frame_size_limit` and native AVIF decoders.
    ///
    /// Returns `None` when the effective pixel budget is zero, because `0` disables the limit in
    /// `libdav1d`; callers must reject the decode before invoking the decoder.
    #[cfg_attr(not(any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))), allow(dead_code))]
    pub(crate) const fn avif_frame_size_limit(self) -> Option<u32> {
        let px = self.effective_max_pixels();
        if px == 0 {
            None
        } else if px > u32::MAX as u64 {
            Some(u32::MAX)
        } else {
            Some(px as u32)
        }
    }

    /// Returns whether `w × h` at `bytes_per_pixel` fits within `max_side`, `max_pixels`, and
    /// `max_alloc` without overflow.
    pub(crate) const fn fits(self, w: u32, h: u32, bytes_per_pixel: u64) -> bool {
        if w == 0 || h == 0 || w > self.max_side || h > self.max_side {
            return false;
        }
        let pixels = (w as u64) * (h as u64);
        if pixels > self.max_pixels {
            return false;
        }
        match pixels.checked_mul(bytes_per_pixel) {
            Some(bytes) => bytes <= self.max_alloc,
            None => false,
        }
    }

    /// Returns whether source dimensions `w × h` fit within `max_source_side` and
    /// `max_source_pixels`. Used by codecs that stream rows or DCT-scale during decode.
    #[cfg_attr(not(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")))), allow(dead_code))]
    pub(crate) const fn source_fits_dimensions(self, w: u32, h: u32) -> bool {
        if w == 0 || h == 0 || w > self.max_source_side() || h > self.max_source_side() {
            return false;
        }
        (w as u64) * (h as u64) <= self.max_source_pixels()
    }

    /// Returns whether source dimensions `w × h` at `bytes_per_pixel` fit within
    /// `max_source_side`, `max_source_pixels`, and `max_source_alloc`.
    #[cfg_attr(not(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")))), allow(dead_code))]
    pub(crate) const fn source_fits_alloc(self, w: u32, h: u32, bytes_per_pixel: u64) -> bool {
        if !self.source_fits_dimensions(w, h) {
            return false;
        }
        match ((w as u64) * (h as u64)).checked_mul(bytes_per_pixel) {
            Some(bytes) => bytes <= self.max_source_alloc(),
            None => false,
        }
    }

    /// Promotes source limits into `max_side`/`max_pixels`/`max_alloc` for codecs that decode
    /// full-size frames before downscaling (AVIF, ICNS, animated frames).
    pub(crate) const fn for_source_decode(self) -> Self {
        Self {
            max_side: self.max_source_side(),
            max_pixels: self.max_source_pixels(),
            max_alloc: self.max_source_alloc(),
            max_encoded_bytes: self.max_encoded_bytes,
            max_source_side: self.max_source_side,
            max_source_pixels: self.max_source_pixels,
            max_source_alloc: self.max_source_alloc,
            stream_animations_over: self.stream_animations_over,
            first_frame_only: self.first_frame_only,
            mips: self.mips,
            gpu_only: self.gpu_only,
        }
    }

    /// Promotes source limits for [`crate::probe_raster`] and [`crate::probe_raster_with_format`] so callers probing large rasters
    /// before scaled loads validate against `max_source_side`, `max_source_pixels`, and
    /// `max_source_alloc` (each inheriting the corresponding output limit when unset).
    ///
    /// When a caller explicitly raises `max_source_pixels` without tightening `max_alloc` or
    /// setting `max_source_alloc`, the default 256 MiB RGBA8 buffer cap is lifted so probing
    /// matches streaming/DCT-scaled decoders that never allocate a full-size source buffer.
    pub(crate) const fn for_probe(self) -> Self {
        let max_alloc = match self.max_source_alloc {
            Some(v) => v,
            None if self.max_alloc < MAX_ALLOC => self.max_alloc,
            None if self.max_source_pixels.is_some() => u64::MAX,
            None => self.max_alloc,
        };
        Self {
            max_side: self.max_source_side(),
            max_pixels: self.max_source_pixels(),
            max_alloc,
            max_encoded_bytes: self.max_encoded_bytes,
            max_source_side: self.max_source_side,
            max_source_pixels: self.max_source_pixels,
            max_source_alloc: self.max_source_alloc,
            stream_animations_over: self.stream_animations_over,
            first_frame_only: self.first_frame_only,
            mips: self.mips,
            gpu_only: self.gpu_only,
        }
    }

    /// Promotes source side and pixel limits for web header preflight on scaled loads, where the
    /// browser resizes during `createImageBitmap` without returning a full-size RGBA buffer to
    /// WASM. Output dimensions are still validated against `self.fits(nw, nh, 4)`.
    #[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
    pub(crate) const fn for_web_scaled_preflight(self) -> Self {
        Self {
            max_side: self.max_source_side(),
            max_pixels: self.max_source_pixels(),
            max_alloc: u64::MAX,
            max_encoded_bytes: self.max_encoded_bytes,
            max_source_side: self.max_source_side,
            max_source_pixels: self.max_source_pixels,
            max_source_alloc: self.max_source_alloc,
            stream_animations_over: self.stream_animations_over,
            first_frame_only: self.first_frame_only,
            mips: self.mips,
            gpu_only: self.gpu_only,
        }
    }
}

impl Default for ImageLimits {
    fn default() -> Self { Self::new() }
}

#[cfg(all(test, feature = "png", feature = "gif"))]
#[path = "limits_tests.rs"]
mod tests;
