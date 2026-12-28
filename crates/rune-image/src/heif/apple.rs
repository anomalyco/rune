//! Apple `ImageIO` (`CGImageSource`) + `CoreGraphics` (`CGBitmapContext`) decoder for animated
//! HEIF/HEIC image sequences (`public.heics`).
//!
//! Uses only public `ImageIO` and `CoreGraphics` APIs (macOS 10.15+ / iOS 13.0+) and `rune-objc`'s
//! `CoreFoundation` wrappers with zero external dependencies. Every frame is validated against
//! [`ImageLimits`] before pixel decoding, rasterized into a premultiplied RGBA8 `CGBitmapContext`
//! (preserving Display P3 when tagged, otherwise converting to sRGB via ColorSync), unpremultiplied
//! to straight-alpha RGBA8, and oriented with `kCGImagePropertyOrientation`.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Arc, OnceLock};

use rune_objc::cf::{
    CFDictionaryGetTypeID, CFEqual, CFGetTypeID, CFNumberGetTypeID, CFRelease,
};
use rune_objc::{
    CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFString, CGFloat, CGPoint, CGRect, CGSize,
    CfRef,
};

use super::{
    HeifError, HeifSeqFrame, OpenedHeifSequence, checked_rgba_bytes_with, fit_to_canvas,
    unpremultiply_row,
};
use crate::decode::orient::Orientation;
use crate::header::heif_seq::{self, MAX_HEIF_SEQ_FRAMES};
use crate::{ColorGamut, ImageLimits, MAX_ALLOC};

/// `kCGImageAlphaPremultipliedLast` (`1`) | `kCGBitmapByteOrder32Big` (`4 << 12`) -> `[R, G, B, A]`.
const BITMAP_INFO_RGBA8_PREMUL: u32 = 1 | (4 << 12);
/// `kCGBlendModeCopy` from `CoreGraphics/CGContext.h`.
const K_CG_BLEND_MODE_COPY: i32 = 17;
/// `CGImageAlphaInfo` constants without an alpha channel.
const K_CG_IMAGE_ALPHA_NONE: u32 = 0;
const K_CG_IMAGE_ALPHA_NONE_SKIP_LAST: u32 = 5;
const K_CG_IMAGE_ALPHA_NONE_SKIP_FIRST: u32 = 6;
/// Maximum encoded HEIF sequence length copied into `ImageIO` (`64 MiB`, `MAX_ALLOC / 4`).
const MAX_ENCODED_BYTES: usize = (MAX_ALLOC / 4) as usize;
/// Default frame delay in milliseconds when neither `ImageIO` nor `stts` reports one.
const DEFAULT_DELAY_MS: f64 = 100.0;

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImagePropertyPixelWidth: *const CFString;
    static kCGImagePropertyPixelHeight: *const CFString;
    static kCGImagePropertyOrientation: *const CFString;
    static kCGImagePropertyProfileName: *const CFString;
    static kCGImagePropertyHEICSDictionary: *const CFString;
    static kCGImagePropertyHEICSLoopCount: *const CFString;
    static kCGImagePropertyHEICSDelayTime: *const CFString;
    static kCGImagePropertyHEICSUnclampedDelayTime: *const CFString;
    static kCGImagePropertyHEICSCanvasPixelWidth: *const CFString;
    static kCGImagePropertyHEICSCanvasPixelHeight: *const CFString;
    static kCGImageSourceShouldCache: *const CFString;
    static kCGImageSourceShouldCacheImmediately: *const CFString;

    fn CGImageSourceCopyTypeIdentifiers() -> *const CFArray;
    fn CGImageSourceCreateWithData(
        data: *const CFData,
        options: *const CFDictionary,
    ) -> *const c_void;
    fn CGImageSourceGetCount(isrc: *const c_void) -> usize;
    fn CGImageSourceCopyProperties(
        isrc: *const c_void,
        options: *const CFDictionary,
    ) -> *const CFDictionary;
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
    static kCGColorSpaceDisplayP3: *const c_void;

    fn CGColorSpaceCreateWithName(name: *const c_void) -> *const c_void;
    fn CGColorSpaceCreateDeviceRGB() -> *const c_void;
    fn CGColorSpaceRelease(space: *const c_void);

    fn CGImageGetWidth(image: *const c_void) -> usize;
    fn CGImageGetHeight(image: *const c_void) -> usize;
    fn CGImageGetAlphaInfo(image: *const c_void) -> u32;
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

impl Drop for CgImage {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` retained `CGImageRef` released once here.
        unsafe { CGImageRelease(self.0.as_ptr().cast_const()) };
    }
}

struct CgColorSpace(NonNull<c_void>);

impl CgColorSpace {
    fn srgb() -> Option<Self> {
        // SAFETY: `kCGColorSpaceSRGB` is an immutable CoreGraphics `CFStringRef`; both creators
        // return NULL or a `+1` retained `CGColorSpaceRef`.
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

    fn display_p3() -> Option<Self> {
        // SAFETY: `kCGColorSpaceDisplayP3` is an immutable CoreGraphics `CFStringRef`; returns
        // NULL or a `+1` retained `CGColorSpaceRef`.
        let raw = unsafe { CGColorSpaceCreateWithName(kCGColorSpaceDisplayP3) };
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

impl Drop for CgContext {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` retained `CGContextRef` released once here.
        unsafe { CGContextRelease(self.0.as_ptr().cast_const()) };
    }
}

/// Reports whether `ImageIO` advertises `public.heics` decoding on this OS version.
#[cfg_attr(not(feature = "animated"), allow(dead_code))]
pub(super) fn sequences_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        // SAFETY: `CGImageSourceCopyTypeIdentifiers` returns a `+1` retained `CFArrayRef` or NULL.
        let Some(types) = (unsafe { CfRef::from_create_rule(CGImageSourceCopyTypeIdentifiers()) })
        else {
            return false;
        };
        let target = CFString::from_str("public.heics");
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

fn cf_number<'a>(dict: &'a CFDictionary, key: *const CFString) -> Option<&'a CFNumber> {
    if key.is_null() {
        return None;
    }
    // SAFETY: `dict` is a live `CFDictionary` and `key` is a non-null `CFStringRef`.
    let val = unsafe { dict.get_raw(key.cast::<c_void>()) }?;
    if val.is_null() {
        return None;
    }
    // SAFETY: `val` is a non-null CF object retained by `dict`.
    if unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    // SAFETY: `val` matched `CFNumber`'s runtime type ID and stays alive with `dict`.
    Some(unsafe { &*val.cast::<CFNumber>() })
}

fn cf_u32(dict: &CFDictionary, key: *const CFString) -> Option<u32> {
    u32::try_from(cf_number(dict, key)?.to_i64()?).ok()
}

fn cf_f64(dict: &CFDictionary, key: *const CFString) -> Option<f64> {
    cf_number(dict, key)?.to_f64()
}

fn cf_dict<'a>(dict: &'a CFDictionary, key: *const CFString) -> Option<&'a CFDictionary> {
    if key.is_null() {
        return None;
    }
    // SAFETY: `dict` is a live `CFDictionary` and `key` is a non-null `CFStringRef`.
    let val = unsafe { dict.get_raw(key.cast::<c_void>()) }?;
    if val.is_null() {
        return None;
    }
    // SAFETY: `val` is a non-null CF object retained by `dict`.
    if unsafe { CFGetTypeID(val) != CFDictionaryGetTypeID() } {
        return None;
    }
    // SAFETY: `val` matched `CFDictionary`'s runtime type ID and stays alive with `dict`.
    Some(unsafe { &*val.cast::<CFDictionary>() })
}

fn is_display_p3_profile(props: &CFDictionary) -> bool {
    // SAFETY: `kCGImagePropertyProfileName` is an immutable ImageIO `CFStringRef`.
    let key = unsafe { kCGImagePropertyProfileName };
    if key.is_null() {
        return false;
    }
    // SAFETY: `props` is a live `CFDictionary` and `key` is non-null.
    let Some(val) = (unsafe { props.get_raw(key.cast::<c_void>()) }) else {
        return false;
    };
    if val.is_null() {
        return false;
    }
    let target = CFString::from_str("Display P3");
    // SAFETY: Both `val` (retained by `props`) and `target` are live non-null CF objects.
    unsafe { CFEqual(val, target.as_type_ref()) != 0 }
}

fn no_cache_options(cache_immediately: bool) -> Option<CfRef<CFDictionary>> {
    // SAFETY: Both `kCGImageSourceShouldCache*` statics are immutable ImageIO `CFStringRef`s.
    let (k_cache, k_now) =
        unsafe { (kCGImageSourceShouldCache, kCGImageSourceShouldCacheImmediately) };
    if k_cache.is_null() {
        return None;
    }
    let cf_false = CFBoolean::from_bool(false);
    if cache_immediately && !k_now.is_null() {
        let cf_true = CFBoolean::from_bool(true);
        // SAFETY: Keys are non-null `CFStringRef` statics and values are live `CFBoolean`s.
        Some(unsafe {
            CFDictionary::from_pairs(
                &[k_cache.cast(), k_now.cast()],
                &[cf_false.as_type_ref(), cf_true.as_type_ref()],
            )
        })
    } else {
        // SAFETY: Key is a non-null `CFStringRef` static and value is a live `CFBoolean`.
        Some(unsafe { CFDictionary::from_pairs(&[k_cache.cast()], &[cf_false.as_type_ref()]) })
    }
}

fn frame_orientation(props: &CFDictionary) -> Orientation {
    // SAFETY: `kCGImagePropertyOrientation` is an immutable ImageIO `CFStringRef`.
    let raw = unsafe { cf_u32(props, kCGImagePropertyOrientation) };
    raw.and_then(|v| u8::try_from(v).ok())
        .and_then(Orientation::from_exif)
        .unwrap_or(Orientation::NoTransforms)
}

fn swaps_axes(o: Orientation) -> bool {
    matches!(
        o,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

fn heics_delay_ms(props: &CFDictionary) -> Option<f64> {
    // SAFETY: `kCGImagePropertyHEICS*` statics are immutable ImageIO `CFStringRef`s.
    let heics = unsafe { cf_dict(props, kCGImagePropertyHEICSDictionary) }?;
    // Prefer unclamped delay because ImageIO clamps `kCGImagePropertyHEICSDelayTime` to >= 100 ms.
    // SAFETY: `kCGImagePropertyHEICS*` statics are immutable ImageIO `CFStringRef`s.
    let secs = unsafe {
        cf_f64(heics, kCGImagePropertyHEICSUnclampedDelayTime)
            .filter(|&s| s.is_finite() && s > 0.0)
            .or_else(|| {
                cf_f64(heics, kCGImagePropertyHEICSDelayTime)
                    .filter(|&s| s.is_finite() && s > 0.0)
            })
    }?;
    Some(secs * 1000.0)
}

/// Frame-by-frame `ImageIO` decoder for an animated HEIF/HEIC image sequence.
pub(crate) struct HeifFrames {
    source: CfOwned,
    count: usize,
    next_index: usize,
    canvas: (u32, u32),
    color_space: CgColorSpace,
    prop_opts: Option<CfRef<CFDictionary>>,
    decode_opts: Option<CfRef<CFDictionary>>,
    fallback_delays_ms: Vec<f64>,
    limits: ImageLimits,
    first_frame_only: bool,
}

impl HeifFrames {
    /// Opens a HEIF/HEIC sequence from shared encoded bytes after bounded pure-Rust preflight.
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<OpenedHeifSequence, HeifError> {
        Self::open_slice(&bytes, limits, scaled)
    }

    /// Opens a HEIF/HEIC sequence from a borrowed slice (avoiding an extra `Arc` copy when only
    /// frame 0 is needed).
    pub(super) fn open_slice(
        bytes: &[u8],
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<OpenedHeifSequence, HeifError> {
        let src_limits = if scaled { limits.for_source_decode() } else { limits };
        let first_frame_only = limits.first_frame_only();
        let max_encoded = src_limits.max_encoded_bytes().min(MAX_ENCODED_BYTES as u64) as usize;
        if bytes.len() > max_encoded {
            return Err(HeifError::OverBudget { width: 0, height: 0 });
        }
        let info = if first_frame_only {
            heif_seq::parse_with_limits(bytes, src_limits)?
        } else {
            heif_seq::parse_with_delays(bytes, src_limits)?
        };
        if !sequences_available() {
            return Err(HeifError::CodecUnavailable(
                "ImageIO does not support HEIF sequences on this OS version".into(),
            ));
        }

        let prop_opts = no_cache_options(false);
        let prop_ptr = prop_opts.as_ref().map_or(ptr::null(), CfRef::as_ptr);
        let data = CFData::from_bytes(bytes);
        // SAFETY: `data` is a live `CFData` retained internally by `CGImageSourceCreateWithData`;
        // returns NULL or a `+1` retained `CGImageSourceRef`.
        let source =
            CfOwned::from_raw(unsafe { CGImageSourceCreateWithData(data.as_ptr(), prop_ptr) })
                .ok_or_else(|| {
                    HeifError::InvalidInput("ImageIO failed to open HEIF sequence".into())
                })?;
        // SAFETY: `source` is a live `CGImageSourceRef`.
        let count = unsafe { CGImageSourceGetCount(source.as_ptr()) };
        if count == 0 {
            return Err(HeifError::InvalidInput(
                "HEIF sequence contains no decodable frames".into(),
            ));
        }
        if count > MAX_HEIF_SEQ_FRAMES as usize {
            return Err(HeifError::InvalidInput(
                "HEIF sequence frame count exceeds limit".into(),
            ));
        }

        // SAFETY: `source` is live; returns NULL or a `+1` retained `CFDictionaryRef`.
        let container_props =
            unsafe { CfRef::from_create_rule(CGImageSourceCopyProperties(source.as_ptr(), prop_ptr)) };
        let (mut canvas_opt, mut plays) = (None, info.plays);
        if let Some(ref cp) = container_props
            // SAFETY: `kCGImagePropertyHEICSDictionary` is an immutable ImageIO `CFStringRef`.
            && let Some(heics) = unsafe { cf_dict(cp, kCGImagePropertyHEICSDictionary) }
        {
            // SAFETY: `kCGImagePropertyHEICS*` statics are immutable ImageIO `CFStringRef`s.
            let (cw, ch, loop_count) = unsafe {
                (
                    cf_u32(heics, kCGImagePropertyHEICSCanvasPixelWidth),
                    cf_u32(heics, kCGImagePropertyHEICSCanvasPixelHeight),
                    cf_u32(heics, kCGImagePropertyHEICSLoopCount),
                )
            };
            if let (Some(w), Some(h)) = (cw, ch) {
                checked_rgba_bytes_with(w, h, src_limits)?;
                canvas_opt = Some((w, h));
            }
            if let Some(lc) = loop_count {
                plays = if lc == 0 { None } else { Some(lc) };
            }
        }

        // SAFETY: `source` is live and `0 < count`; returns NULL or a `+1` retained `CFDictionary`.
        let f0_props = unsafe {
            CfRef::from_create_rule(CGImageSourceCopyPropertiesAtIndex(
                source.as_ptr(),
                0,
                prop_ptr,
            ))
        }
        .ok_or_else(|| {
            HeifError::InvalidInput("ImageIO did not report HEIF sequence frame 0 properties".into())
        })?;
        // SAFETY: `kCGImagePropertyPixelWidth`/`Height` are immutable ImageIO `CFStringRef`s.
        let (f0_w, f0_h) = unsafe {
            (
                cf_u32(&f0_props, kCGImagePropertyPixelWidth),
                cf_u32(&f0_props, kCGImagePropertyPixelHeight),
            )
        };
        let (Some(f0_w), Some(f0_h)) = (f0_w, f0_h) else {
            return Err(HeifError::InvalidInput(
                "ImageIO did not report HEIF sequence dimensions".into(),
            ));
        };
        checked_rgba_bytes_with(f0_w, f0_h, src_limits)?;
        let f0_swaps = swaps_axes(frame_orientation(&f0_props));
        let oriented_f0 = if f0_swaps { (f0_h, f0_w) } else { (f0_w, f0_h) };
        let canvas = match canvas_opt {
            Some((cw, ch)) if f0_swaps && (cw, ch) == (f0_w, f0_h) => (ch, cw),
            Some(c) => c,
            None => oriented_f0,
        };
        checked_rgba_bytes_with(canvas.0, canvas.1, src_limits)?;

        let (color_space, gamut) = if is_display_p3_profile(&f0_props)
            && let Some(p3) = CgColorSpace::display_p3()
        {
            (p3, ColorGamut::DisplayP3)
        } else {
            let srgb = CgColorSpace::srgb().ok_or_else(|| {
                HeifError::DecodeFailed("CoreGraphics sRGB color space unavailable".into())
            })?;
            (srgb, ColorGamut::Srgb)
        };

        Ok(OpenedHeifSequence {
            frames: Self {
                source,
                count,
                next_index: 0,
                canvas,
                color_space,
                prop_opts,
                decode_opts: no_cache_options(true),
                fallback_delays_ms: info.delays_ms,
                limits: src_limits,
                first_frame_only,
            },
            size: canvas,
            gamut,
            plays,
        })
    }

    /// Reads per-frame delays (in milliseconds) without decoding frame pixels, for streaming
    /// timeline setup.
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) fn scan_delays_ms(&self) -> Option<Vec<f64>> {
        let prop_ptr = self.prop_opts.as_ref().map_or(ptr::null(), CfRef::as_ptr);
        let mut out = Vec::new();
        out.try_reserve_exact(self.count).ok()?;
        for idx in 0..self.count {
            // SAFETY: `self.source` is live and `idx < self.count`.
            let props = unsafe {
                CfRef::from_create_rule(CGImageSourceCopyPropertiesAtIndex(
                    self.source.as_ptr(),
                    idx,
                    prop_ptr,
                ))
            };
            let ms = props
                .as_deref()
                .and_then(heics_delay_ms)
                .or_else(|| self.fallback_delays_ms.get(idx).copied())
                .unwrap_or(DEFAULT_DELAY_MS);
            out.push(ms);
        }
        Some(out)
    }

    /// Decodes the next frame as straight-alpha RGBA8 sized to the sequence canvas.
    pub(crate) fn next_frame(&mut self) -> Option<Result<HeifSeqFrame, HeifError>> {
        if self.next_index >= self.count || (self.first_frame_only && self.next_index > 0) {
            return None;
        }
        let idx = self.next_index;
        self.next_index += 1;
        Some(self.decode_at(idx))
    }

    fn decode_at(&self, index: usize) -> Result<HeifSeqFrame, HeifError> {
        let prop_ptr = self.prop_opts.as_ref().map_or(ptr::null(), CfRef::as_ptr);
        // SAFETY: `self.source` is live and `index < self.count`.
        let props = unsafe {
            CfRef::from_create_rule(CGImageSourceCopyPropertiesAtIndex(
                self.source.as_ptr(),
                index,
                prop_ptr,
            ))
        };
        let (orientation, delay_ms) = if let Some(ref p) = props {
            // SAFETY: `kCGImagePropertyPixelWidth`/`Height` are immutable ImageIO `CFStringRef`s.
            let (pw, ph) = unsafe {
                (
                    cf_u32(p, kCGImagePropertyPixelWidth),
                    cf_u32(p, kCGImagePropertyPixelHeight),
                )
            };
            if let (Some(w), Some(h)) = (pw, ph) {
                checked_rgba_bytes_with(w, h, self.limits)?;
            }
            let delay = heics_delay_ms(p)
                .or_else(|| self.fallback_delays_ms.get(index).copied())
                .unwrap_or(DEFAULT_DELAY_MS);
            (frame_orientation(p), delay)
        } else {
            let delay = self
                .fallback_delays_ms
                .get(index)
                .copied()
                .unwrap_or(DEFAULT_DELAY_MS);
            (Orientation::NoTransforms, delay)
        };

        let opts_ptr = self.decode_opts.as_ref().map_or(ptr::null(), CfRef::as_ptr);
        // SAFETY: `self.source` is live, `index < self.count`, and `opts_ptr` is NULL or a live
        // `CFDictionaryRef`.
        let raw_img =
            unsafe { CGImageSourceCreateImageAtIndex(self.source.as_ptr(), index, opts_ptr) };
        let cg_image = NonNull::new(raw_img.cast_mut()).map(CgImage).ok_or_else(|| {
            HeifError::DecodeFailed(format!("ImageIO failed to decode HEIF frame {index}"))
        })?;
        let img_ptr = cg_image.0.as_ptr().cast_const();

        // SAFETY: `img_ptr` is a live `CGImageRef`.
        let (raw_w, raw_h, alpha_info) = unsafe {
            (
                CGImageGetWidth(img_ptr),
                CGImageGetHeight(img_ptr),
                CGImageGetAlphaInfo(img_ptr),
            )
        };
        let w = u32::try_from(raw_w).map_err(|_| HeifError::OverBudget { width: 0, height: 0 })?;
        let h = u32::try_from(raw_h).map_err(|_| HeifError::OverBudget { width: 0, height: 0 })?;
        let (width, height, byte_len) = checked_rgba_bytes_with(w, h, self.limits)?;
        let bytes_per_row = (width as usize) * 4;

        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(byte_len)
            .map_err(|_| HeifError::OverBudget { width, height })?;
        pixels.resize(byte_len, 0);
        {
            // SAFETY: `pixels` holds `height * bytes_per_row` writable, unaliased bytes for the
            // lifetime of `ctx`, and `self.color_space` is a live `CGColorSpaceRef`.
            let raw_ctx = unsafe {
                CGBitmapContextCreate(
                    pixels.as_mut_ptr().cast::<c_void>(),
                    width as usize,
                    height as usize,
                    8,
                    bytes_per_row,
                    self.color_space.as_ptr(),
                    BITMAP_INFO_RGBA8_PREMUL,
                )
            };
            let ctx = NonNull::new(raw_ctx.cast_mut()).map(CgContext).ok_or_else(|| {
                HeifError::DecodeFailed(
                    "CoreGraphics failed to create RGBA8 bitmap context".into(),
                )
            })?;
            let rect = CGRect::new(
                CGPoint::new(0.0, 0.0),
                CGSize::new(width as CGFloat, height as CGFloat),
            );
            // SAFETY: `ctx` is a live `CGBitmapContext` and `img_ptr` is a live `CGImageRef`.
            unsafe {
                let cp = ctx.0.as_ptr().cast_const();
                CGContextSetBlendMode(cp, K_CG_BLEND_MODE_COPY);
                CGContextDrawImage(cp, rect, img_ptr);
            }
        }

        let has_alpha = !matches!(
            alpha_info,
            K_CG_IMAGE_ALPHA_NONE
                | K_CG_IMAGE_ALPHA_NONE_SKIP_LAST
                | K_CG_IMAGE_ALPHA_NONE_SKIP_FIRST
        );
        if has_alpha {
            for row in pixels.chunks_exact_mut(bytes_per_row) {
                unpremultiply_row(row);
            }
        }

        let (ow, oh, rgba) = orientation
            .apply_rgba(width, height, pixels)
            .map_err(|e| HeifError::DecodeFailed(e.0))?;
        let rgba = fit_to_canvas(ow, oh, rgba, self.canvas.0, self.canvas.1, self.limits)?;
        Ok(HeifSeqFrame {
            width: self.canvas.0,
            height: self.canvas.1,
            rgba,
            delay_ms,
        })
    }
}
