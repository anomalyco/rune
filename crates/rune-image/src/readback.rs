//! A decoded image's pixels read back as straight RGBA, for a copy to the clipboard or a save.
use std::borrow::Cow;
use std::fmt;
use std::iter::FusedIterator;
use std::sync::Arc;
use super::mips::{downsample_premul_to_srgb, straight_rgba_for_gamut, straight_rgba_native};
use super::{ColorGamut, Decoded, Image};

/// Straight-alpha 8-bit RGBA pixels of one decoded frame in its native [`ColorGamut`].
///
/// Returned by [`Image::frame_rgba`] and [`Image::frames_rgba`] so callers preserve wide-gamut
/// [`ColorGamut::DisplayP3`] pixels without clipping to sRGB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub gamut: ColorGamut,
}

/// Sequential iterator over an [`Image`]'s decoded frames as straight-alpha 8-bit RGBA in its
/// native [`ColorGamut`], returned by [`Image::frames_rgba`].
///
/// Stills yield 1 frame, eager animations read each frame's mip 0 directly, and streamed
/// animations advance a single caller-owned decoder cursor in O(N) total time without disturbing
/// live playback state. Dropping or exhausting the iterator releases any codec canvas buffers
/// immediately.
pub struct FrameRgbaIter {
    decoded: Arc<Decoded>,
    next: usize,
    total: usize,
    cursor: Option<crate::animated::StreamRgbaCursor>,
}

impl fmt::Debug for FrameRgbaIter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameRgbaIter")
            .field("next", &self.next)
            .field("total", &self.total)
            .finish_non_exhaustive()
    }
}

impl Iterator for FrameRgbaIter {
    type Item = FrameRgba;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next >= self.total {
            return None;
        }
        let index = self.next;
        self.next += 1;
        let frame = if index == 0 {
            decoded_frame0_rgba(&self.decoded)
        } else {
            self.decoded
                .motion
                .as_deref()
                .and_then(|motion| motion.next_frame_rgba(index, &mut self.cursor))
        };
        let Some((width, height, rgba)) = frame else {
            self.next = self.total;
            self.cursor = None;
            return None;
        };
        if self.next >= self.total {
            self.cursor = None;
        }
        Some(FrameRgba { width, height, rgba, gamut: self.decoded.gamut })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.total.saturating_sub(self.next)))
    }
}

impl FusedIterator for FrameRgbaIter {}

fn decoded_frame0_rgba(decoded: &Decoded) -> Option<(u32, u32, Vec<u8>)> {
    if let Some(blocks) = decoded.blocks.as_deref() {
        return blocks.decode_level_straight_rgba(0, decoded.gamut, false);
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
    if let Some(web) = decoded.mips.web_bitmap()
        && let Some(rgba) = web.read_unmaterialized_straight_rgba()
    {
        return Some(rgba);
    }
    let mip = decoded.mips.first()?;
    Some((mip.width, mip.height, straight_rgba_native(&mip.pixels)))
}

/// Borrowed or owned pixel data ready for off-thread PNG encoding without running
/// linear-premultiplied un-premultiplication on the UI thread.
#[doc(hidden)]
pub enum CopyPixels<'a> {
    /// Straight-alpha sRGB RGBA8 (`width * height * 4` bytes, rows top first).
    Straight { width: u32, height: u32, bytes: Cow<'a, [u8]> },
    /// Mip-0 linear-premultiplied sRGB RGBA8 (`width * height * 4` bytes, rows top first)
    /// requiring `straight_rgba` un-premultiplication off the UI thread.
    PremulMip0 { width: u32, height: u32, bytes: &'a [u8] },
}

#[inline]
fn intrinsic_downsample_target(intrinsic: Option<[f32; 2]>, full: (u32, u32)) -> Option<(u32, u32)> {
    let [iw, ih] = intrinsic?;
    let side = |v: f32| if v.is_finite() { v.round().max(1.0) as u32 } else { u32::MAX };
    let (nw, nh) = (side(iw), side(ih));
    (nw <= full.0 && nh <= full.1 && (nw, nh) != full).then_some((nw, nh))
}

pub(crate) fn with_decoded_copy_pixels<R>(decoded: &Decoded, f: impl FnOnce(CopyPixels<'_>) -> R) -> Option<R> {
    if let Some(blocks) = decoded.blocks.as_deref() {
        let (width, height, rgba) = blocks.decode_level_straight_rgba(0, decoded.gamut, true)?;
        return Some(f(CopyPixels::Straight { width, height, bytes: Cow::Owned(rgba) }));
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
    if decoded.intrinsic.is_none()
        && let Some(web) = decoded.mips.web_bitmap()
        && let Some((width, height, rgba)) = web.read_unmaterialized_straight_rgba()
    {
        return Some(f(CopyPixels::Straight { width, height, bytes: Cow::Owned(rgba) }));
    }
    let mip = decoded.mips.first()?;
    let full = (mip.width, mip.height);
    if let Some((nw, nh)) = intrinsic_downsample_target(decoded.intrinsic, full) {
        let (w, h, rgba) = downsample_premul_to_srgb(full.0, full.1, &mip.pixels, nw, nh, decoded.gamut).ok()?;
        return Some(f(CopyPixels::Straight { width: w, height: h, bytes: Cow::Owned(rgba) }));
    }
    if decoded.gamut != ColorGamut::Srgb {
        let rgba = straight_rgba_for_gamut(&mip.pixels, decoded.gamut);
        return Some(f(CopyPixels::Straight { width: full.0, height: full.1, bytes: Cow::Owned(rgba) }));
    }
    Some(f(CopyPixels::PremulMip0 { width: full.0, height: full.1, bytes: &mip.pixels }))
}

/// Converts a decoded image's top mip (linear-premultiplied RGBA8) back to straight-alpha sRGB
/// RGBA8 (clamping wide-gamut Display P3 channels to sRGB), downsampling a 2x-rasterized SVG in
/// linear-premultiplied space before un-premultiplying when smaller than mip 0.
pub(crate) fn decoded_to_rgba(decoded: &Decoded) -> Option<(u32, u32, Vec<u8>)> {
    if let Some(blocks) = decoded.blocks.as_deref() {
        return blocks.decode_level_straight_rgba(0, decoded.gamut, true);
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
    if decoded.intrinsic.is_none()
        && let Some(web) = decoded.mips.web_bitmap()
        && let Some(rgba) = web.read_unmaterialized_straight_rgba()
    {
        return Some(rgba);
    }
    let mip = decoded.mips.first()?;
    let full = (mip.width, mip.height);
    if let Some((nw, nh)) = intrinsic_downsample_target(decoded.intrinsic, full) {
        return downsample_premul_to_srgb(full.0, full.1, &mip.pixels, nw, nh, decoded.gamut).ok();
    }
    Some((full.0, full.1, straight_rgba_for_gamut(&mip.pixels, decoded.gamut)))
}

impl Image {
    /// The decoded image as straight-alpha sRGB RGBA8 (`width * height * 4` bytes, rows top
    /// first), at full resolution: a raster at its decoded size (after EXIF orientation and ICC
    /// conversion), an animated GIF/WebP/APNG's frame 0 (not the currently displayed frame),
    /// a native AVIF still (animated `avis` is rejected natively; first frame on web), and an
    /// SVG loaded via [`ImageCache::load`](crate::ImageCache::load) at its rounded intrinsic
    /// size ([`Image::intrinsic_size`], capped at 4096 px/side) when rasterized larger. An SVG
    /// rasterized smaller via [`ImageCache::svg`](crate::ImageCache::svg) or an image from
    /// [`ImageCache::load_scaled`](crate::ImageCache::load_scaled) returns its rasterized/
    /// scaled size. `None` while decoding or when decoding failed.
    ///
    /// Opaque 8-bit sRGB pixels (`alpha == 255`) round-trip bit-exactly (`0` error);
    /// translucent pixels (`1..=254`) round-trip through premultiplied 8-bit sRGB mip 0
    /// (worst channel error ±1 for `alpha >= 128`, ±4 for `alpha >= 32`, up to 55 at
    /// `alpha == 1`), and fully transparent pixels (`alpha == 0`) zero RGB. Wide-gamut ICC
    /// profiles are converted to sRGB and >8-bit HDR sources are reduced to 8-bit sRGB.
    ///
    /// It copies and converts every pixel, so call it off the event thread for a large image
    /// (`Tx::copy_image` in `rune` does).
    ///
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let image = cache.rgba(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]);
    /// image.wait().unwrap();
    /// assert_eq!(image.to_rgba(), Some((2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])));
    /// ```
    pub fn to_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        if !rune_core::render_used::image_used() {
            return None;
        }
        let decoded = self.current_decoded_arc()?;
        decoded_to_rgba(&decoded)
    }

    /// Number of retained linear-light 2×2 mip levels in this decoded image (`0` while pending,
    /// when decoding failed, or after a [`crate::ImageLimits::with_gpu_only`] image releases its
    /// CPU pixels).
    ///
    /// Level `0` has dimensions [`Image::size`] and each subsequent level halves both axes via
    /// `(side / 2).max(1)` down to `1×1` (or `1` level total when loaded with
    /// [`crate::ImageLimits::with_mips(false)`](crate::ImageLimits::with_mips)). For animated
    /// images, this is the level count of frame 0's mip chain.
    pub fn mip_count(&self) -> usize {
        self.current_decoded_arc().map_or(0, |d| d.mip_count())
    }

    /// Picks the smallest mip level whose dimensions still cover both axes of `drawn` (in target
    /// device pixels `[width, height]`), using the same linear-filtering rule as `ImageAtlas`.
    ///
    /// Returns `None` while decoding, when decoding failed, or after a
    /// [`crate::ImageLimits::with_gpu_only`] image releases its CPU pixels. Axes are clamped to
    /// `[1.0, decoded_side]` (`NaN` behaves as `1.0`), so sizes larger than [`Image::size`] select
    /// level `0` and sizes at or below `1×1` select the final `1×1` level. Unlike `ImageAtlas`,
    /// this does not clamp to any GPU maximum texture side.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let image = cache.rgba(16, 8, vec![255u8; 16 * 8 * 4]);
    /// assert_eq!(image.wait(), Ok([16, 8]));
    /// assert_eq!(image.mip_count(), 5);
    /// assert_eq!(image.mip_level_for([16.0, 8.0]), Some(0));
    /// assert_eq!(image.mip_level_for([8.0, 4.0]), Some(1));
    /// assert_eq!(image.mip_level_for([9.0, 4.0]), Some(0));
    /// assert_eq!(image.mip_level_for([1.0, 1.0]), Some(4));
    /// ```
    pub fn mip_level_for(&self, drawn: [f32; 2]) -> Option<usize> {
        self.current_decoded_arc()?.select_level(drawn)
    }

    /// Borrows retained mip `level` zero-copy as `(width, height, bytes)` (`width * height * 4`
    /// bytes, rows top first).
    ///
    /// Returns `None` while decoding, when decoding failed, or when `level >= self.mip_count()`.
    /// Level `0` matches [`Image::size`] (for a 2×-supersampled SVG, level `0` is the decoded
    /// raster, not resampled to [`Image::intrinsic_size`]). For animated images, borrows frame 0's
    /// mip chain.
    ///
    /// **Pixel encoding:** bytes use GPU `Rgba8UnormSrgb` layout — **sRGB-encoded
    /// linear-premultiplied RGB plus linear 8-bit alpha**:
    /// `rgb = srgb_encode(srgb_decode(rgb_straight) * a)`. Translucent pixels can therefore have
    /// encoded `r`, `g`, or `b` greater than `a` (for example straight white
    /// `[255, 255, 255, 128]` is stored as `[188, 188, 188, 128]`), and fully transparent pixels
    /// (`a == 0`) are `[0, 0, 0, 0]`.
    ///
    /// **Colour gamut:** primaries stay in [`Image::gamut`] (`ColorGamut::Srgb` or
    /// `ColorGamut::DisplayP3`, both sharing the sRGB transfer curve). Call [`Image::mip_to_rgba`]
    /// if you need straight-alpha clamped sRGB RGBA8 instead.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// // Black/white 2×2 checkerboard averages to 0.5 linear light (~188 sRGB, not 128).
    /// let checker = vec![
    ///     0, 0, 0, 255, 255, 255, 255, 255,
    ///     255, 255, 255, 255, 0, 0, 0, 255,
    /// ];
    /// let image = cache.rgba(2, 2, checker);
    /// image.wait().unwrap();
    /// assert_eq!(image.with_mip(1, |w, h, bytes| (w, h, bytes.to_vec())), Some((1, 1, vec![188, 188, 188, 255])));
    /// assert_eq!(image.with_mip(2, |_, _, _| ()), None);
    /// ```
    pub fn with_mip<R>(&self, level: usize, f: impl FnOnce(u32, u32, &[u8]) -> R) -> Option<R> {
        let decoded = self.current_decoded_arc()?;
        let mip = decoded.mips.get(level)?;
        Some(f(mip.width, mip.height, &mip.pixels))
    }

    /// Reads back mip `level` as straight-alpha sRGB RGBA8 (`width * height * 4` bytes, rows top
    /// first), undoing linear-light premultiplication and converting [`ColorGamut::DisplayP3`]
    /// pixels to clamped sRGB.
    ///
    /// Returns `None` while decoding, when decoding failed, or when `level >= self.mip_count()`.
    /// Dimensions always match [`Image::with_mip`] for the same `level` (including 2×-supersampled
    /// SVGs, which are not resampled to [`Image::intrinsic_size`] here). For animated images,
    /// reads from frame 0's mip chain.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use rune_image::ImageCache;
    ///
    /// let cache = ImageCache::new(Arc::new(|| {}));
    /// let image = cache.rgba(2, 2, [255u8, 255, 255, 128].repeat(4));
    /// image.wait().unwrap();
    /// assert_eq!(image.with_mip(0, |_, _, b| [b[0], b[1], b[2], b[3]]), Some([188, 188, 188, 128]));
    /// assert_eq!(image.mip_to_rgba(1), Some((1, 1, vec![255, 255, 255, 128])));
    /// ```
    pub fn mip_to_rgba(&self, level: usize) -> Option<(u32, u32, Vec<u8>)> {
        let decode_mip = |decoded: &Decoded| {
            if let Some(blocks) = decoded.blocks.as_deref() {
                return blocks.decode_level_straight_rgba(level, decoded.gamut, true);
            }
            let mip = decoded.mips.get(level)?;
            Some((mip.width, mip.height, straight_rgba_for_gamut(&mip.pixels, decoded.gamut)))
        };
        let decoded = self.current_decoded_arc()?;
        decode_mip(&decoded)
    }

    /// Extracts frame `index` as straight-alpha 8-bit RGBA in the image's native [`ColorGamut`]
    /// ([`ColorGamut::Srgb`] or [`ColorGamut::DisplayP3`]) without clipping Display P3 to sRGB.
    ///
    /// Returns `None` while decoding, when decoding failed, or when `index >= self.frame_count()`.
    /// Frame `0` is read directly from mip 0 (at decoded resolution [`Image::size`]); eager
    /// animations read frame `index`'s mip 0 directly; streamed animations check their held frames
    /// first and otherwise decode synchronously on demand from the retained encoded bytes using an
    /// isolated local decoder without disturbing live playback state.
    ///
    /// Opaque pixels (`alpha == 255`) pass through unchanged, translucent pixels (`1..=254`)
    /// un-premultiply in linear light when read from mip 0, and fully transparent pixels
    /// (`alpha == 0`) zero RGB.
    ///
    /// Like [`Image::to_rgba`], this is synchronous and may decode on demand for streamed
    /// animations (reusing a bounded sequential readback cursor on `rune-anim` so forward loops
    /// stay O(N)); call it off the UI thread, or prefer [`Image::frames_rgba`] for deterministic
    /// cursor cleanup when scanning every frame.
    pub fn frame_rgba(&self, index: usize) -> Option<FrameRgba> {
        let decoded = self.current_decoded_arc()?;
        let (width, height, rgba) = if index == 0 {
            decoded_frame0_rgba(&decoded)?
        } else {
            decoded
                .motion
                .as_deref()?
                .frame_rgba(&decoded.mips, index)?
        };
        Some(FrameRgba {
            width,
            height,
            rgba,
            gamut: decoded.gamut,
        })
    }

    /// Returns a sequential iterator yielding every frame as straight-alpha 8-bit RGBA in the
    /// image's native [`ColorGamut`], or `None` while decoding, when decoding failed, or after a
    /// [`crate::ImageLimits::with_gpu_only`] image releases its CPU pixels.
    ///
    /// Stills yield 1 frame, eager animations read each frame's mip 0 directly, and streamed
    /// animations keep one caller-owned decoder cursor (O(N) total) that drops its canvas buffers
    /// on exhaustion or drop without touching live playback state. Call off the UI thread.
    pub fn frames_rgba(&self) -> Option<FrameRgbaIter> {
        let decoded = self.current_decoded_arc()?;
        let total = match &decoded.motion {
            Some(motion) => motion.effective_ends().len(),
            None if decoded.is_non_empty() => 1,
            None => 0,
        };
        if total == 0 {
            return None;
        }
        Some(FrameRgbaIter { decoded, next: 0, total, cursor: None })
    }

    /// Borrows mip-0 bytes (or straight RGBA for 2x SVGs downsampled to intrinsic size) for
    /// off-thread un-premultiplication and PNG encoding on web.
    #[doc(hidden)]
    pub fn with_copy_pixels<R>(&self, f: impl FnOnce(CopyPixels<'_>) -> R) -> Option<R> {
        let decoded = self.current_decoded_arc()?;
        with_decoded_copy_pixels(&decoded, f)
    }
}
