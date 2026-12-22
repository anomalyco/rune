//! Apple `ImageIO` (`CGImageSource`) + `CoreGraphics` (`CGBitmapContext`) AVIF still decoder.
//!
//! Supported natively on macOS 13+ and iOS 16+ with zero external dependencies (reusing
//! `rune-objc`'s `CoreFoundation` wrappers and `CG*` geometry types). On older Apple OS versions
//! lacking `"public.avif"` in `CGImageSourceCopyTypeIdentifiers`, decoding returns a graceful
//! codec-unavailable [`ImageError`].
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use super::super::color::{ColorTransform, NclxColor};
use super::super::limits::too_large;
use super::super::{checked_rgba_bytes_with, unpremultiply_row};
use super::{DecodedAvif, codec_unavailable, invalid};
use crate::{ColorGamut, ImageError, ImageLimits, MAX_ALLOC};
use rune_objc::cf::{CFEqual, CFGetTypeID, CFNumberGetTypeID, CFRelease};
use rune_objc::{
    CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFString, CGFloat, CGPoint, CGRect, CGSize,
    CfRef,
};

/// `kCGImageAlphaPremultipliedLast` (`1`) | `kCGBitmapByteOrder32Big` (`4 << 12`) -> `[R, G, B, A]`.
const BITMAP_INFO_RGBA8_PREMUL: u32 = 1 | (4 << 12);
/// `kCGImageAlphaPremultipliedLast` (`1`) | `kCGBitmapFloatComponents` (`1 << 8`) |
/// `kCGBitmapByteOrder32Host` (`4 << 12` big-endian, `2 << 12` little-endian) -> `[f32; 4]`.
const BITMAP_INFO_RGBAF32_PREMUL: u32 =
    1 | (1 << 8) | if cfg!(target_endian = "big") { 4 << 12 } else { 2 << 12 };
/// `kCGBlendModeCopy` from `CoreGraphics/CGContext.h`.
const K_CG_BLEND_MODE_COPY: i32 = 17;
/// Maximum rows rasterized per `RGBA32F` strip when applying an explicit [`ColorTransform`].
const F32_STRIP_ROWS: usize = 64;
/// `CGImageAlphaInfo` and `CGBitmapInfo` constants from `CoreGraphics/CGImage.h`.
const K_CG_IMAGE_ALPHA_NONE: u32 = 0;
const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
const K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST: u32 = 2;
const K_CG_IMAGE_ALPHA_LAST: u32 = 3;
const K_CG_IMAGE_ALPHA_FIRST: u32 = 4;
const K_CG_IMAGE_ALPHA_NONE_SKIP_LAST: u32 = 5;
const K_CG_IMAGE_ALPHA_NONE_SKIP_FIRST: u32 = 6;
const K_CG_BITMAP_ALPHA_INFO_MASK: u32 = 0x1f;
/// Maximum encoded AVIF container length copied into `ImageIO` (`64 MiB`, `MAX_ALLOC / 4`).
///
/// Matches `rune-image`'s `MAX_ALLOC / 4` input caps and keeps the `prem`-strip retry (the
/// stripped copy plus its retry `CFData`, alongside the caller's slice) within [`MAX_ALLOC`].
const MAX_ENCODED_BYTES: usize = (MAX_ALLOC / 4) as usize;
const _: () = assert!(MAX_ENCODED_BYTES <= isize::MAX as usize);

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImagePropertyPixelWidth: *const CFString;
    static kCGImagePropertyPixelHeight: *const CFString;
    static kCGImageSourceShouldCache: *const CFString;
    static kCGImageSourceShouldCacheImmediately: *const CFString;

    fn CGImageSourceCopyTypeIdentifiers() -> *const CFArray;
    fn CGImageSourceCreateWithData(
        data: *const CFData,
        options: *const CFDictionary,
    ) -> *const c_void;
    fn CGImageSourceGetCount(isrc: *const c_void) -> usize;
    fn CGImageSourceGetPrimaryImageIndex(isrc: *const c_void) -> usize;
    fn CGImageSourceCopyPropertiesAtIndex(
        isrc: *const c_void,
        index: usize,
        options: *const CFDictionary,
    ) -> *const CFDictionary;
    fn CGImageSourceCreateImageAtIndex(
        isrc: *const c_void,
        index: usize,
        options: *const CFDictionary,
    ) -> *const c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: *const c_void;

    fn CGColorSpaceCreateWithName(name: *const c_void) -> *const c_void;
    fn CGColorSpaceCreateDeviceRGB() -> *const c_void;
    fn CGColorSpaceGetNumberOfComponents(space: *const c_void) -> usize;
    fn CGColorSpaceRelease(space: *const c_void);

    fn CGImageGetWidth(image: *const c_void) -> usize;
    fn CGImageGetHeight(image: *const c_void) -> usize;
    fn CGImageGetBitsPerComponent(image: *const c_void) -> usize;
    fn CGImageGetBitsPerPixel(image: *const c_void) -> usize;
    fn CGImageGetBytesPerRow(image: *const c_void) -> usize;
    fn CGImageGetColorSpace(image: *const c_void) -> *const c_void;
    fn CGImageGetAlphaInfo(image: *const c_void) -> u32;
    fn CGImageGetBitmapInfo(image: *const c_void) -> u32;
    fn CGImageGetDataProvider(image: *const c_void) -> *const c_void;
    fn CGImageGetDecode(image: *const c_void) -> *const CGFloat;
    fn CGImageGetShouldInterpolate(image: *const c_void) -> bool;
    fn CGImageGetRenderingIntent(image: *const c_void) -> i32;
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: *const c_void,
        bitmap_info: u32,
        provider: *const c_void,
        decode: *const CGFloat,
        should_interpolate: bool,
        intent: i32,
    ) -> *const c_void;
    fn CGImageCreateCopyWithColorSpace(image: *const c_void, space: *const c_void)
    -> *const c_void;
    fn CGImageRelease(image: *const c_void);

    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *const c_void,
        bitmap_info: u32,
    ) -> *const c_void;
    fn CGContextSetBlendMode(c: *const c_void, mode: i32);
    fn CGContextDrawImage(c: *const c_void, rect: CGRect, image: *const c_void);
    fn CGContextRelease(c: *const c_void);
}

struct CfOwned(NonNull<c_void>);

impl CfOwned {
    fn from_raw(ptr: *const c_void) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` retained CoreFoundation / ImageIO handle released once here.
        unsafe { CFRelease(self.as_ptr()) };
    }
}

struct CgImage(NonNull<c_void>);

impl CgImage {
    fn from_raw(ptr: *const c_void) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CgImage {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` retained `CGImageRef` released once here.
        unsafe { CGImageRelease(self.as_ptr()) };
    }
}

struct CgColorSpace(NonNull<c_void>);

impl CgColorSpace {
    fn srgb() -> Option<Self> {
        // SAFETY: `kCGColorSpaceSRGB` is an immutable process-lifetime CoreGraphics `CFStringRef`;
        // both creators return NULL or a `+1` retained `CGColorSpaceRef`.
        let raw = unsafe {
            let named = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            if named.is_null() {
                CGColorSpaceCreateDeviceRGB()
            } else {
                named
            }
        };
        NonNull::new(raw.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CgColorSpace {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` retained `CGColorSpaceRef` released once here.
        unsafe { CGColorSpaceRelease(self.as_ptr()) };
    }
}

struct CgContext(NonNull<c_void>);

impl CgContext {
    /// # Safety
    /// `data` must point to at least `height * bytes_per_row` writable, unaliased bytes (aligned
    /// to `bits_per_component / 8`) for the entire lifetime of the returned `CgContext`. The bytes
    /// may be uninitialized if the caller overwrites the full bitmap with `K_CG_BLEND_MODE_COPY`
    /// before reading them.
    unsafe fn bitmap(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: &CgColorSpace,
        bitmap_info: u32,
    ) -> Option<Self> {
        // SAFETY: Caller guarantees `data` backs `height * bytes_per_row` writable, properly
        // aligned bytes for the context's lifetime, and `space` is a live `CGColorSpaceRef`.
        let raw = unsafe {
            CGBitmapContextCreate(
                data,
                width,
                height,
                bits_per_component,
                bytes_per_row,
                space.as_ptr(),
                bitmap_info,
            )
        };
        NonNull::new(raw.cast_mut()).map(Self)
    }

    fn draw_image(&self, width: usize, height: usize, image: &CgImage) {
        self.draw_image_at(0.0, width, height, image);
    }

    fn draw_image_at(&self, origin_y: CGFloat, width: usize, height: usize, image: &CgImage) {
        let rect = CGRect::new(
            CGPoint::new(0.0, origin_y),
            CGSize::new(width as CGFloat, height as CGFloat),
        );
        // SAFETY: `self.0` is a live `CGBitmapContext` and `image` is a live `CGImageRef`.
        unsafe {
            CGContextSetBlendMode(self.as_ptr(), K_CG_BLEND_MODE_COPY);
            CGContextDrawImage(self.as_ptr(), rect, image.as_ptr());
        }
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CgContext {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` retained `CGContextRef` released once here.
        unsafe { CGContextRelease(self.as_ptr()) };
    }
}

fn is_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        // SAFETY: `CGImageSourceCopyTypeIdentifiers` returns a `+1` retained `CFArrayRef` or NULL.
        let Some(types) = (unsafe { CfRef::from_create_rule(CGImageSourceCopyTypeIdentifiers()) })
        else {
            return false;
        };
        let target = CFString::from_str("public.avif");
        for i in 0..types.len() {
            if let Some(entry) = types.get_raw(i)
                && !entry.is_null()
            {
                // SAFETY: Both `entry` (from `types`) and `target` are live non-null CF objects.
                if unsafe { CFEqual(entry, target.as_type_ref()) != 0 } {
                    return true;
                }
            }
        }
        false
    })
}

fn cf_u32(dict: &CFDictionary, key: *const CFString) -> Option<u32> {
    if key.is_null() {
        return None;
    }
    // SAFETY: `dict` is an ImageIO properties dictionary and `key` is a non-null `CFStringRef`.
    let val = unsafe { dict.get_raw(key.cast::<c_void>()) }?;
    if val.is_null() {
        return None;
    }
    // SAFETY: `val` is a non-null CoreFoundation object retained inside `dict`.
    if unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    // SAFETY: `val` matched `CFNumber`'s runtime type ID above and stays alive with `dict`.
    let num = unsafe { &*val.cast::<CFNumber>() };
    u32::try_from(num.to_i64()?).ok()
}

fn open_image_source(bytes: &[u8]) -> Result<(CfOwned, usize), ImageError> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: `data` is a live `CFData`; `CGImageSourceCreateWithData` retains it internally and
    // returns NULL or a `+1` retained `CGImageSourceRef`.
    let source =
        CfOwned::from_raw(unsafe { CGImageSourceCreateWithData(data.as_ptr(), ptr::null()) })
            .ok_or_else(|| invalid("ImageIO failed to open AVIF image"))?;
    // SAFETY: `source` is a live `CGImageSourceRef`.
    let count = unsafe { CGImageSourceGetCount(source.as_ptr()) };
    Ok((source, count))
}

/// Decodes an AVIF still via `ImageIO` into straight-alpha RGBA8 under `limits`.
///
/// `CGImageSourceCreateImageAtIndex` returns raw un-oriented coded pixels, so
/// `orientation_applied` is always `false` and the caller applies `irot`/`imir` in `ipma` order.
/// When `premultiplied_alpha` is `true` and `ImageIO` reports zero images because `CoreMedia`'s
/// `IFF_Parsing` rejects the standard MIAF §7.3.5.2 `auxl` + `prem` pair as a cyclic reference,
/// this strips `prem` into an adjacent `free` box (preserving all `iloc`/`mdat` offsets) and
/// re-tags the decoded straight-alpha `CGImage` as premultiplied before drawing so
/// `CoreGraphics` does not double-premultiply RGB. When `retag_raw_rgb` is `true` (embedded ICC,
/// preserved sRGB-transfer Display P3/BT.2020, or an explicit `transform` for
/// PQ/HLG/linear/BT.709), 3-component RGB images are re-tagged as sRGB so ColorSync leaves raw
/// code values intact. When `transform` is `Some`, samples are rasterized in reusable
/// `F32_STRIP_ROWS`-row `RGBA32F` strips (when the strip plus RGBA8 output fit within
/// `limits.max_alloc()`), unpremultiplied in float, and passed through the shared `ColorTransform`
/// before 8-bit quantization.
pub(super) fn decode_avif(
    bytes: &[u8],
    limits: ImageLimits,
    premultiplied_alpha: bool,
    retag_raw_rgb: bool,
    transform: Option<ColorTransform>,
) -> Result<DecodedAvif, ImageError> {
    if bytes.is_empty() {
        return Err(invalid("empty AVIF input"));
    }
    let max_encoded = limits.max_encoded_bytes().min(MAX_ENCODED_BYTES as u64) as usize;
    if bytes.len() > max_encoded {
        return Err(too_large());
    }
    if !is_available() {
        return Err(codec_unavailable(
            "ImageIO does not support AVIF on this OS version",
        ));
    }

    let (source, count) = open_image_source(bytes)?;
    let (source, count, stripped_prem) = if count == 0 {
        // Release the empty `CGImageSource` (and its retained `CFData` copy) before allocating a
        // `prem`-stripped copy and retry `CFData`. `open_image_source` copies `stripped` via
        // `CFData::from_bytes`, so `stripped` drops as soon as the retry source opens.
        drop(source);
        let retry = if premultiplied_alpha {
            strip_prem_iref(bytes, max_encoded)
                .and_then(|stripped| open_image_source(&stripped).ok())
                .filter(|(_, retry_count)| *retry_count > 0)
        } else {
            None
        };
        let Some((retry_source, retry_count)) = retry else {
            return Err(invalid("AVIF contains no images"));
        };
        (retry_source, retry_count, true)
    } else {
        (source, count, false)
    };
    // SAFETY: `source` is live with `count > 0`.
    let primary = unsafe { CGImageSourceGetPrimaryImageIndex(source.as_ptr()) };
    let index = if primary < count { primary } else { 0 };

    // Validate primary header dimensions before decoding pixels so direct `decode_avif` calls stay
    // bounded even when preflight is bypassed.
    // SAFETY: `source` is live and `index < count`; returns NULL or a `+1` retained `CFDictionary`.
    let props = unsafe {
        CfRef::from_create_rule(CGImageSourceCopyPropertiesAtIndex(
            source.as_ptr(),
            index,
            ptr::null(),
        ))
    }
    .ok_or_else(|| invalid("ImageIO did not report AVIF dimensions"))?;
    // SAFETY: `kCGImagePropertyPixelWidth` and `kCGImagePropertyPixelHeight` are immutable statics.
    let (prop_w, prop_h) = unsafe {
        (
            cf_u32(&props, kCGImagePropertyPixelWidth),
            cf_u32(&props, kCGImagePropertyPixelHeight),
        )
    };
    let (Some(prop_w), Some(prop_h)) = (prop_w, prop_h) else {
        return Err(invalid("ImageIO did not report AVIF dimensions"));
    };
    checked_rgba_bytes_with(prop_w as usize, prop_h as usize, limits)?;

    // SAFETY: Both `kCGImageSourceShouldCache*` statics are immutable ImageIO `CFStringRef`s.
    let (k_cache, k_cache_now) = unsafe {
        (
            kCGImageSourceShouldCache,
            kCGImageSourceShouldCacheImmediately,
        )
    };
    let decode_opts = if !k_cache.is_null() && !k_cache_now.is_null() {
        let cf_false = CFBoolean::from_bool(false);
        let cf_true = CFBoolean::from_bool(true);
        // SAFETY: Both keys are non-null `CFStringRef` statics and both values are live `CFBoolean`s.
        Some(unsafe {
            CFDictionary::from_pairs(
                &[k_cache.cast(), k_cache_now.cast()],
                &[cf_false.as_type_ref(), cf_true.as_type_ref()],
            )
        })
    } else {
        None
    };
    let opts_ptr = decode_opts.as_ref().map_or(ptr::null(), CfRef::as_ptr);
    // SAFETY: `source` is live, `index < count`, and `opts_ptr` is NULL or a valid `CFDictionary`.
    let cg_image = CgImage::from_raw(unsafe {
        CGImageSourceCreateImageAtIndex(source.as_ptr(), index, opts_ptr)
    })
    .ok_or_else(|| invalid("ImageIO failed to decode AVIF image"))?;

    // SAFETY: `cg_image` is a live `CGImageRef`.
    let (w, h) = unsafe {
        (
            CGImageGetWidth(cg_image.as_ptr()),
            CGImageGetHeight(cg_image.as_ptr()),
        )
    };
    let (width, height, byte_len) = checked_rgba_bytes_with(w, h, limits)?;
    let bytes_per_row = (width as usize).checked_mul(4).ok_or_else(too_large)?;
    let cg_image = if stripped_prem {
        retag_premultiplied_alpha(cg_image, w, h)?
    } else {
        cg_image
    };

    let color_space =
        CgColorSpace::srgb().ok_or_else(|| invalid("CoreGraphics sRGB color space unavailable"))?;
    let (draw_image, color_applied) = if retag_raw_rgb {
        // SAFETY: `cg_image` is live; returns a borrowed (`+0`) `CGColorSpaceRef` or NULL.
        let src_space = unsafe { CGImageGetColorSpace(cg_image.as_ptr()) };
        let is_rgb = if src_space.is_null() {
            false
        } else {
            // SAFETY: `src_space` is a non-null borrowed `CGColorSpaceRef`.
            unsafe { CGColorSpaceGetNumberOfComponents(src_space) == 3 }
        };
        if is_rgb {
            // Re-tag as sRGB without altering pixel samples so `avif::rgba_with_limits` runs
            // `rune-image`'s ICC engine once with no ColorSync double conversion.
            // SAFETY: `cg_image` is live and `color_space` is a live 3-component `CGColorSpaceRef`.
            match CgImage::from_raw(unsafe {
                CGImageCreateCopyWithColorSpace(cg_image.as_ptr(), color_space.as_ptr())
            }) {
                Some(retagged) => (retagged, false),
                None => (cg_image, true),
            }
        } else {
            (cg_image, true)
        }
    } else {
        (cg_image, true)
    };

    // SAFETY: `draw_image` is a live `CGImageRef`.
    let alpha_info = unsafe { CGImageGetAlphaInfo(draw_image.as_ptr()) };
    let has_alpha = !matches!(
        alpha_info,
        K_CG_IMAGE_ALPHA_NONE | K_CG_IMAGE_ALPHA_NONE_SKIP_LAST | K_CG_IMAGE_ALPHA_NONE_SKIP_FIRST
    );

    if !color_applied
        && let Some(tf) = transform
        && let Some(pixels) = try_draw_transformed_f32(
            &draw_image,
            width as usize,
            height as usize,
            limits,
            &color_space,
            has_alpha,
            tf,
        )
    {
        return Ok(DecodedAvif {
            width,
            height,
            pixels,
            color_applied: true,
            orientation_applied: false,
            gamut: tf.output_gamut(),
            cicp: NclxColor::UNSPECIFIED,
        });
    }

    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(byte_len)
        .map_err(|_| too_large())?;
    {
        // SAFETY: `width` and `height` are `>= 1` and `pixels` has spare capacity for
        // `byte_len == height * bytes_per_row` writable bytes (no `&mut [u8]` is formed); `pixels`
        // stays exclusively owned and unaccessed while `ctx` lives, and `ctx` drops before `set_len`.
        let ctx = unsafe {
            CgContext::bitmap(
                pixels.as_mut_ptr().cast::<c_void>(),
                width as usize,
                height as usize,
                8,
                bytes_per_row,
                &color_space,
                BITMAP_INFO_RGBA8_PREMUL,
            )
        }
        .ok_or_else(|| invalid("CoreGraphics failed to create RGBA8 bitmap context"))?;
        ctx.draw_image(width as usize, height as usize, &draw_image);
        drop(ctx);
    }
    // SAFETY: `pixels` has capacity `>= byte_len`, `ctx` is dropped, and `draw_image` drew the
    // eagerly decoded `width × height` image over `(0, 0, width, height)` with exact `CGFloat`
    // bounds (`<= MAX_SIDE`), `K_CG_BLEND_MODE_COPY` (`R = S`), and tightly packed
    // `bytes_per_row == width * 4` (`0` padding bytes), initializing all `byte_len` bytes.
    unsafe { pixels.set_len(byte_len) };

    if has_alpha {
        for row in pixels.chunks_exact_mut(bytes_per_row) {
            unpremultiply_row(row);
        }
    }
    Ok(DecodedAvif {
        width,
        height,
        pixels,
        color_applied,
        orientation_applied: false,
        gamut: ColorGamut::Srgb,
        cicp: NclxColor::UNSPECIFIED,
    })
}

/// Quartz (bottom-left origin) `CGRect.origin.y` that maps top-down image row `y0` onto row `0`
/// of a `CGBitmapContext` with height `ctx_h` when drawing an image of height `height` at 1:1 scale.
fn f32_strip_origin_y(ctx_h: usize, height: usize, y0: usize) -> isize {
    ctx_h as isize + y0 as isize - height as isize
}

fn try_draw_transformed_f32(
    draw_image: &CgImage,
    width: usize,
    height: usize,
    limits: ImageLimits,
    color_space: &CgColorSpace,
    has_alpha: bool,
    transform: ColorTransform,
) -> Option<Vec<u8>> {
    let strip_cap = height.min(F32_STRIP_ROWS);
    let row_f32 = width.checked_mul(4)?;
    let byte_len = row_f32.checked_mul(height)?;
    let bytes_per_row = width.checked_mul(16)?;
    let strip_f32 = row_f32.checked_mul(strip_cap)?;
    let strip_bytes = bytes_per_row.checked_mul(strip_cap)?;
    if strip_bytes > isize::MAX as usize
        || strip_bytes
            .checked_add(byte_len)
            .is_none_or(|n| (n as u64) > limits.max_alloc())
    {
        return None;
    }
    let mut samples: Vec<f32> = Vec::new();
    samples.try_reserve_exact(strip_f32).ok()?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(byte_len).ok()?;
    let mut y0 = 0usize;
    while y0 < height {
        let band_h = (height - y0).min(strip_cap);
        let band_f32 = row_f32 * band_h;
        samples.clear();
        let origin_y = f32_strip_origin_y(band_h, height, y0);
        {
            // SAFETY: `width` and `band_h` are `>= 1` and `samples` has spare capacity for
            // `strip_f32 >= band_f32 == band_h * bytes_per_row / 4` 4-byte-aligned `f32` slots
            // (no `&mut [f32]` is formed); `samples` stays exclusively owned and unaccessed while
            // `ctx` lives, and `ctx` drops before `set_len`.
            let ctx = unsafe {
                CgContext::bitmap(
                    samples.as_mut_ptr().cast::<c_void>(),
                    width,
                    band_h,
                    32,
                    bytes_per_row,
                    color_space,
                    BITMAP_INFO_RGBAF32_PREMUL,
                )
            }?;
            ctx.draw_image_at(origin_y as CGFloat, width, height, draw_image);
            drop(ctx);
        }
        // SAFETY: `samples` has capacity `>= band_f32`, `ctx` is dropped, and `draw_image_at` drew
        // the `width × height` image at `origin_y <= 0` with `origin_y + height >= band_h` (exact
        // `CGFloat` coordinates, `<= MAX_SIDE`), `K_CG_BLEND_MODE_COPY` (`R = S`), and tightly
        // packed `bytes_per_row == width * 16` (`0` padding bytes), initializing `band_f32` floats.
        unsafe { samples.set_len(band_f32) };
        let band = samples[..band_f32].as_chunks::<4>().0;
        if has_alpha {
            for src in band {
                pixels.extend_from_slice(&transform.map_premul_f32_to_rgba8(
                    [src[0], src[1], src[2]],
                    src[3],
                ));
            }
        } else {
            for src in band {
                let [r, g, b] = transform.map_rgb_to_srgb_u8([src[0], src[1], src[2]]);
                pixels.extend_from_slice(&[r, g, b, 255]);
            }
        }
        y0 += band_h;
    }
    Some(pixels)
}

/// Re-wraps a straight-alpha `CGImage` decoded from a `prem`-stripped AVIF as premultiplied alpha
/// (sharing its `CGDataProvider` without copying pixels) so drawing into a premultiplied bitmap
/// context preserves the already-premultiplied RGB samples.
fn retag_premultiplied_alpha(image: CgImage, w: usize, h: usize) -> Result<CgImage, ImageError> {
    let raw = image.as_ptr();
    // SAFETY: `image` is a live `CGImageRef`.
    let new_alpha = match unsafe { CGImageGetAlphaInfo(raw) } {
        K_CG_IMAGE_ALPHA_LAST => K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
        K_CG_IMAGE_ALPHA_FIRST => K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST,
        _ => return Ok(image),
    };
    // SAFETY: `image` is a live `CGImageRef`; getters return scalars or borrowed (`+0`) pointers
    // owned by `image`, which stays alive across `CGImageCreate`. `CGImageCreate` retains `space`
    // and `provider`, copies `decode` when non-null, and returns NULL or a `+1` retained
    // `CGImageRef` over the same validated pixel layout.
    let rewrapped = unsafe {
        let space = CGImageGetColorSpace(raw);
        let provider = CGImageGetDataProvider(raw);
        if space.is_null() || provider.is_null() {
            ptr::null()
        } else {
            let bitmap_info =
                (CGImageGetBitmapInfo(raw) & !K_CG_BITMAP_ALPHA_INFO_MASK) | new_alpha;
            CGImageCreate(
                w,
                h,
                CGImageGetBitsPerComponent(raw),
                CGImageGetBitsPerPixel(raw),
                CGImageGetBytesPerRow(raw),
                space,
                bitmap_info,
                provider,
                CGImageGetDecode(raw),
                CGImageGetShouldInterpolate(raw),
                CGImageGetRenderingIntent(raw),
            )
        }
    };
    CgImage::from_raw(rewrapped)
        .ok_or_else(|| invalid("CoreGraphics failed to re-tag premultiplied AVIF alpha"))
}

fn read_box_header(bytes: &[u8], pos: usize, limit: usize) -> Option<(usize, usize, [u8; 4])> {
    let head_end = pos.checked_add(8)?;
    if head_end > limit {
        return None;
    }
    let size32 = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?);
    let kind: [u8; 4] = bytes[pos + 4..head_end].try_into().ok()?;
    let (hdr, end) = match size32 {
        0 => (8, limit),
        1 => {
            let large_end = pos.checked_add(16)?;
            if large_end > limit {
                return None;
            }
            let size = usize::try_from(u64::from_be_bytes(
                bytes[head_end..large_end].try_into().ok()?,
            ))
            .ok()?;
            if size < 16 {
                return None;
            }
            (16, pos.checked_add(size)?)
        }
        n => {
            let size = usize::try_from(n).ok()?;
            if size < 8 {
                return None;
            }
            (8, pos.checked_add(size)?)
        }
    };
    (end <= limit).then_some((hdr, end, kind))
}

/// Removes `prem` entries from the first `meta` box's `iref` and fills the reclaimed bytes right
/// after `iref` with a `free` box of the exact same length so `meta`'s size and every `iloc` and
/// `mdat` byte offset stay unchanged. Returns `None` when `bytes` exceeds
/// `max_bytes.min(MAX_ENCODED_BYTES)`.
fn strip_prem_iref(bytes: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    if bytes.len() > max_bytes.min(MAX_ENCODED_BYTES) {
        return None;
    }
    let mut pos = 0;
    while pos < bytes.len() {
        let (meta_hdr, meta_end, kind) = read_box_header(bytes, pos, bytes.len())?;
        if kind != *b"meta" {
            pos = meta_end;
            continue;
        }
        let mut cpos = pos.checked_add(meta_hdr)?.checked_add(4)?;
        if cpos > meta_end {
            return None;
        }
        while cpos < meta_end {
            let (iref_hdr, iref_end, ckind) = read_box_header(bytes, cpos, meta_end)?;
            if ckind != *b"iref" {
                cpos = iref_end;
                continue;
            }
            let body_start = cpos.checked_add(iref_hdr)?.checked_add(4)?;
            if body_start > iref_end {
                return None;
            }
            let mut kept = Vec::new();
            let mut removed = 0usize;
            let mut rpos = body_start;
            while rpos < iref_end {
                let (_, rend, rkind) = read_box_header(bytes, rpos, iref_end)?;
                if rkind == *b"prem" {
                    removed = removed.checked_add(rend - rpos)?;
                } else {
                    kept.push(rpos..rend);
                }
                rpos = rend;
            }
            if removed < 8 {
                return None;
            }
            let new_iref_size = (iref_end - cpos).checked_sub(removed)?;
            let mut out = Vec::new();
            out.try_reserve_exact(bytes.len()).ok()?;
            out.extend_from_slice(bytes);
            if iref_hdr == 8 {
                let sz32 = u32::try_from(new_iref_size).ok()?;
                out[cpos..cpos + 4].copy_from_slice(&sz32.to_be_bytes());
            } else {
                out[cpos + 8..cpos + 16].copy_from_slice(&(new_iref_size as u64).to_be_bytes());
            }
            let mut wpos = body_start;
            for range in kept {
                let len = range.len();
                out[wpos..wpos + len].copy_from_slice(&bytes[range]);
                wpos += len;
            }
            if let Ok(rem32) = u32::try_from(removed) {
                out[wpos..wpos + 4].copy_from_slice(&rem32.to_be_bytes());
                out[wpos + 4..wpos + 8].copy_from_slice(b"free");
                out[wpos + 8..iref_end].fill(0);
            } else {
                out[wpos..wpos + 4].copy_from_slice(&1u32.to_be_bytes());
                out[wpos + 4..wpos + 8].copy_from_slice(b"free");
                out[wpos + 8..wpos + 16].copy_from_slice(&(removed as u64).to_be_bytes());
                out[wpos + 16..iref_end].fill(0);
            }
            return Some(out);
        }
        return None;
    }
    None
}

#[cfg(test)]
#[deny(unsafe_code)]
mod tests {
    use super::*;

    #[test]
    fn encoded_limit_rejects_oversized_decode_and_prem_strip() {
        assert_eq!(MAX_ENCODED_BYTES, 64 * 1024 * 1024);
        #[rustfmt::skip]
        let meta: [u8; 40] = [
            0, 0, 0, 40, b'm', b'e', b't', b'a', 0, 0, 0, 0,
            0, 0, 0, 28, b'i', b'r', b'e', b'f', 0, 0, 0, 0,
            0, 0, 0, 8, b'a', b'u', b'x', b'l',
            0, 0, 0, 8, b'p', b'r', b'e', b'm',
        ];
        assert_eq!(strip_prem_iref(&meta, meta.len() - 1), None);
        let tight = ImageLimits::new().with_max_encoded_bytes((meta.len() - 1) as u64);
        assert_eq!(decode_avif(&meta, tight, true, false, None), Err(too_large()));

        let stripped = strip_prem_iref(&meta, meta.len()).expect("exact limit should strip");
        assert_eq!(stripped.len(), meta.len());
        assert_eq!(&stripped[12..16], &20u32.to_be_bytes());
        assert_eq!(&stripped[24..32], &meta[24..32]);
        assert_eq!(&stripped[32..40], &[0, 0, 0, 8, b'f', b'r', b'e', b'e']);
    }

    #[test]
    fn f32_strip_origin_maps_every_band_top_down() {
        for h in [1usize, 2, 63, 64, 65, 100, 128, 129, 200, 2160] {
            let cap = h.min(F32_STRIP_ROWS);
            let (mut y0, mut mapped) = (0usize, Vec::with_capacity(h));
            while y0 < h {
                let band_h = (h - y0).min(cap);
                let oy = f32_strip_origin_y(band_h, h, y0);
                assert!(oy <= 0 && oy + h as isize >= band_h as isize, "h={h} y0={y0} oy={oy}");
                mapped.extend((0..band_h).map(|r| (r as isize + oy + h as isize - band_h as isize) as usize));
                y0 += band_h;
            }
            assert_eq!(mapped, (0..h).collect::<Vec<_>>(), "h={h}");
        }
        assert_eq!(f32_strip_origin_y(64, 100, 0), -36);
        assert_eq!((f32_strip_origin_y(36, 100, 64), f32_strip_origin_y(64, 100, 64)), (0, 28));
        assert_eq!(F32_STRIP_ROWS, 64);
        let fits = |w: u64, h: u64| w * h.min(F32_STRIP_ROWS as u64) * 16 + w * h * 4 <= MAX_ALLOC;
        assert!(fits(3840, 2160) && fits(4000, 3000) && fits(4500, 3000) && fits(8192, 7936));
        assert!(!fits(8192, 8192));
    }
}
