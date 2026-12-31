//! macOS ImageIO & `NSBitmapImageRep` raster transcoding for `clipboard::macos`.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use rune_objc::app_kit::{
    NSBitmapImageRep, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeTIFF,
};
use rune_objc::cf::{
    CFAllocatorRef, CFGetTypeID, CFNumberGetTypeID, CFRelease, kCFAllocatorDefault,
};
use rune_objc::foundation::NSData;
use rune_objc::{
    CFBoolean, CFData, CFDictionary, CFIndex, CFNumber, CFString, CfRef, NSString, Retained,
    autoreleasepool,
};

use super::static_nsstring;
use super::super::{ClipboardImage, MAX_IMAGE_BYTES, valid_image_size};

/// TIFF for PNG bytes, through `NSBitmapImageRep`.
pub(super) fn png_to_tiff(png: &[u8]) -> Option<Retained<NSData>> {
    NSBitmapImageRep::with_data(&NSData::with_bytes(png))?.tiff_representation()
}

/// Owned TIFF bytes for PNG bytes, converted inside an `autoreleasepool` so callers can prepare
/// image writes off the main thread before touching `NSPasteboard`.
pub(super) fn png_to_tiff_bytes(png: &[u8]) -> Option<Vec<u8>> {
    autoreleasepool(|| png_to_tiff(png).map(|data| data.to_vec()))
}

const MAX_TIFF_BYTES: usize = 8 * MAX_IMAGE_BYTES;

/// Pasteboard UTIs decoded through ImageIO after checking for raw PNG, in priority order.
/// Compressed formats are capped at [`MAX_IMAGE_BYTES`]; TIFF is checked last with
/// [`MAX_TIFF_BYTES`] because it is often uncompressed.
const IMAGEIO_PASTEBOARD_TYPES: [(&str, usize); 3] = [
    ("public.jpeg", MAX_IMAGE_BYTES),
    ("public.heic", MAX_IMAGE_BYTES),
    ("com.compuserve.gif", MAX_IMAGE_BYTES),
];

#[repr(C)]
struct CFMutableData {
    _priv: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataCreateMutable(allocator: CFAllocatorRef, capacity: CFIndex) -> *mut CFMutableData;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: *const c_void) -> usize;
    fn CGImageGetHeight(image: *const c_void) -> usize;
    fn CGImageRelease(image: *const c_void);
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImagePropertyPixelWidth: *const CFString;
    static kCGImagePropertyPixelHeight: *const CFString;
    #[cfg(test)]
    static kCGImagePropertyOrientation: *const CFString;
    static kCGImageSourceCreateThumbnailFromImageAlways: *const CFString;
    static kCGImageSourceCreateThumbnailWithTransform: *const CFString;
    static kCGImageSourceThumbnailMaxPixelSize: *const CFString;
    static kCGImageSourceShouldCache: *const CFString;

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
    ) -> *mut CFDictionary;
    fn CGImageSourceCreateThumbnailAtIndex(
        isrc: *const c_void,
        index: usize,
        options: *const CFDictionary,
    ) -> *const c_void;

    fn CGImageDestinationCreateWithData(
        data: *mut CFMutableData,
        r#type: *const CFString,
        count: usize,
        options: *const CFDictionary,
    ) -> *const c_void;
    fn CGImageDestinationAddImage(
        idst: *const c_void,
        image: *const c_void,
        properties: *const CFDictionary,
    );
    fn CGImageDestinationFinalize(idst: *const c_void) -> bool;
}

/// RAII owner for `+1` retained CoreFoundation / ImageIO handles (`CGImageSourceRef`,
/// `CGImageDestinationRef`), releasing on drop regardless of early return.
pub(super) struct CfOwned(NonNull<c_void>);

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
        // SAFETY: `self.0` is a non-null `+1` owned CF/ImageIO handle created via a `Create`
        // function and released once here.
        unsafe { CFRelease(self.0.as_ptr().cast_const()) };
    }
}

/// RAII owner for a `+1` retained `CGImageRef`.
struct CgImage(NonNull<c_void>);

impl CgImage {
    fn from_raw(ptr: *const c_void) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }

    fn size(&self) -> Option<(u32, u32)> {
        // SAFETY: `self.0` is a live `CGImageRef`.
        let (w, h) = unsafe {
            (
                CGImageGetWidth(self.as_ptr()),
                CGImageGetHeight(self.as_ptr()),
            )
        };
        Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?))
    }
}

impl Drop for CgImage {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a non-null `+1` owned `CGImageRef` created by ImageIO and
        // released once here.
        unsafe { CGImageRelease(self.0.as_ptr().cast_const()) };
    }
}

/// Reads an integer pixel dimension property from an ImageIO properties dictionary.
fn cf_u32(dict: &CFDictionary, key: *const CFString) -> Option<u32> {
    if key.is_null() {
        return None;
    }
    // SAFETY: `dict` is an ImageIO properties dictionary keyed by `CFStringRef`, and `key` is a
    // non-null immutable ImageIO `CFStringRef` static constant.
    let val = unsafe { dict.get_raw(key.cast::<c_void>()) }?;
    if val.is_null() {
        return None;
    }
    // SAFETY: `val` is a non-null CoreFoundation object stored in `dict`.
    if unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    // SAFETY: `val` matched `CFNumber`'s runtime type ID above and stays alive with `dict`.
    let num = unsafe { &*val.cast::<CFNumber>() };
    u32::try_from(num.to_i64()?).ok()
}

/// Opens `bytes` as a `CGImageSource` and reads the primary image's header pixel dimensions
/// (`kCGImagePropertyPixelWidth` / `kCGImagePropertyPixelHeight`) without decoding pixels.
pub(super) fn image_source_primary(bytes: &[u8]) -> Option<(CfOwned, usize, (u32, u32))> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: `data` is a live `CFData`; `CGImageSourceCreateWithData` retains it internally
    // and returns null or a `+1` retained `CGImageSourceRef` owned by `CfOwned`.
    let source =
        CfOwned::from_raw(unsafe { CGImageSourceCreateWithData(data.as_ptr(), ptr::null()) })?;
    // SAFETY: `source` is a live `CGImageSourceRef`.
    let count = unsafe { CGImageSourceGetCount(source.as_ptr()) };
    if count == 0 {
        return None;
    }
    // SAFETY: `source` is a live `CGImageSourceRef` with `count > 0`.
    let primary = unsafe { CGImageSourceGetPrimaryImageIndex(source.as_ptr()) };
    let index = if primary < count { primary } else { 0 };
    // SAFETY: `source` is live and `index < count`; returns null or a `+1` retained `CFDictionary`.
    let props = unsafe {
        let raw = CGImageSourceCopyPropertiesAtIndex(source.as_ptr(), index, ptr::null());
        CfRef::from_create_rule(raw.cast_const())?
    };
    // SAFETY: `kCGImagePropertyPixelWidth` and `kCGImagePropertyPixelHeight` are immutable
    // ImageIO `CFStringRef` statics.
    let (w, h) = unsafe {
        (
            cf_u32(&props, kCGImagePropertyPixelWidth)?,
            cf_u32(&props, kCGImagePropertyPixelHeight)?,
        )
    };
    Some((source, index, (w, h)))
}

/// Decodes frame `index` of `source` via `CGImageSourceCreateThumbnailAtIndex`, optionally
/// applying EXIF orientation (`kCGImageSourceCreateThumbnailWithTransform`).
fn decode_thumbnail(
    source: &CfOwned,
    index: usize,
    max_dim: u32,
    with_transform: bool,
) -> Option<CgImage> {
    // SAFETY: all four `kCGImageSource*` statics are immutable ImageIO `CFStringRef` constants.
    let (k_always, k_transform, k_max_size, k_cache) = unsafe {
        (
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,
            kCGImageSourceShouldCache,
        )
    };
    if k_always.is_null() || k_transform.is_null() || k_max_size.is_null() || k_cache.is_null() {
        return None;
    }
    let max_size = CFNumber::from_i64(i64::from(max_dim));
    let cf_true = CFBoolean::from_bool(true);
    let cf_false = CFBoolean::from_bool(false);
    // SAFETY: every key is a non-null immutable ImageIO `CFStringRef` static and every value is a
    // live `CFBoolean` or `CFNumber` kept alive until after `from_pairs` returns.
    let thumb_opts = unsafe {
        if with_transform {
            CFDictionary::from_pairs(
                &[
                    k_always.cast(),
                    k_transform.cast(),
                    k_max_size.cast(),
                    k_cache.cast(),
                ],
                &[
                    cf_true.as_type_ref(),
                    cf_true.as_type_ref(),
                    max_size.as_type_ref(),
                    cf_false.as_type_ref(),
                ],
            )
        } else {
            CFDictionary::from_pairs(
                &[k_always.cast(), k_max_size.cast(), k_cache.cast()],
                &[
                    cf_true.as_type_ref(),
                    max_size.as_type_ref(),
                    cf_false.as_type_ref(),
                ],
            )
        }
    };
    // SAFETY: `source` is a live `CGImageSourceRef`, `index` is within `CGImageSourceGetCount`,
    // `thumb_opts` is a valid `CFDictionary`, and the returned `+1` `CGImageRef` is owned by `CgImage`.
    CgImage::from_raw(unsafe {
        CGImageSourceCreateThumbnailAtIndex(source.as_ptr(), index, thumb_opts.as_ptr())
    })
}

/// Encodes `cg_image` into a `CFMutableData` in format `uti` with optional ImageIO properties.
fn encode_cg_image(
    cg_image: &CgImage,
    uti: &CFString,
    props: Option<&CFDictionary>,
) -> Option<CfRef<CFData>> {
    // SAFETY: `kCFAllocatorDefault` is valid; `CFDataCreateMutable` follows the Create Rule.
    let out =
        unsafe { CfRef::from_create_rule(CFDataCreateMutable(kCFAllocatorDefault, 0).cast_const()) }?;
    // SAFETY: `out` is a live, exclusively owned `CFMutableData` with no active `&CFData` borrow,
    // `uti` is a valid `CFString` UTI, and `CGImageDestinationCreateWithData` returns null or a
    // `+1` retained handle owned by `CfOwned`.
    let dest = CfOwned::from_raw(unsafe {
        CGImageDestinationCreateWithData(out.as_mut_ptr(), ptr::from_ref(uti), 1, ptr::null())
    })?;
    let props_ptr = props.map_or(ptr::null(), ptr::from_ref);
    // SAFETY: `dest` is a live `CGImageDestination`, `cg_image` is a live `CGImage`, and `props_ptr` is null or a valid `CFDictionary`.
    let finalized = unsafe {
        CGImageDestinationAddImage(dest.as_ptr(), cg_image.as_ptr(), props_ptr);
        CGImageDestinationFinalize(dest.as_ptr())
    };
    drop(dest);
    // SAFETY: `dest` has been dropped so no further mutation occurs, and `CFMutableData` is
    // readable as `CFData` under CoreFoundation's toll-free mutability hierarchy.
    finalized.then(|| unsafe { out.cast::<CFData>() })
}

/// Encodes an already-oriented `CGImage` into PNG bytes via `CGImageDestination`, enforcing
/// [`valid_image_size`] and [`MAX_IMAGE_BYTES`].
fn cg_image_to_png(cg_image: &CgImage) -> Option<ClipboardImage> {
    let (w, h) = cg_image.size()?;
    if !valid_image_size(w, h) {
        return None;
    }
    let out = encode_cg_image(cg_image, &CFString::from_str("public.png"), None)?;
    let len = out.len();
    if len == 0 || len > MAX_IMAGE_BYTES {
        return None;
    }
    ClipboardImage::from_png(out.to_vec())
}

/// Decodes JPEG, HEIC, GIF, TIFF or other ImageIO-supported raster bytes into an upright PNG.
/// Inspects the primary image's header pixel size before decoding any pixel buffer, applies
/// EXIF orientation (`kCGImageSourceCreateThumbnailWithTransform`), and validates both input
/// and output bounds.
pub(super) fn image_to_png(bytes: &[u8], max_input_bytes: usize) -> Option<ClipboardImage> {
    if bytes.is_empty() || bytes.len() > max_input_bytes {
        return None;
    }
    let (source, index, (w, h)) = image_source_primary(bytes)?;
    if !valid_image_size(w, h) {
        return None;
    }
    let cg_image = decode_thumbnail(&source, index, w.max(h), true)?;
    cg_image_to_png(&cg_image)
}

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Decodes bytes advertised under `public.png`: keeps valid PNG bytes as is, and falls back to
/// ImageIO when another app places non-PNG raster bytes (such as JPEG) under `public.png`.
pub(super) fn decode_png_slot(bytes: &[u8]) -> Option<ClipboardImage> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    if bytes.starts_with(PNG_SIGNATURE) {
        return ClipboardImage::from_png(bytes);
    }
    image_to_png(bytes, MAX_IMAGE_BYTES)
}

/// Raw image payload copied from `NSPasteboard` without decoding pixels, so ImageIO decoding can
/// run on the background clipboard worker after the main-thread pasteboard read finishes.
pub(crate) enum RawImageSlot {
    /// Header-validated PNG bytes (no pixel decode needed).
    Ready(ClipboardImage),
    /// Encoded raster bytes to decode through ImageIO off the main thread.
    Encoded {
        next_slot: usize,
        bytes: Vec<u8>,
        max_bytes: usize,
        is_png_slot: bool,
    },
}

/// Copies the first present, size-bounded image slot at or after `start_slot` from `pb` without
/// decoding pixels. Slot `0` is `public.png`, `1..=3` are JPEG/HEIC/GIF, and `4` is TIFF.
pub(crate) fn read_raw_image_from(pb: &NSPasteboard, start_slot: usize) -> Option<RawImageSlot> {
    let fits = |d: &Retained<NSData>, max: usize| !d.is_empty() && d.len() <= max;
    autoreleasepool(|| {
        if start_slot == 0 {
            // SAFETY: `NSPasteboardTypePNG` is an immutable AppKit static.
            let ty_png = unsafe { static_nsstring(NSPasteboardTypePNG) };
            if let Some(data) = pb.data_for_type(&ty_png).filter(|d| fits(d, MAX_IMAGE_BYTES)) {
                // SAFETY: `data` is alive and unmutated while inspecting/copying its bytes.
                let bytes = unsafe { data.as_bytes() };
                if bytes.starts_with(PNG_SIGNATURE) {
                    if let Some(img) = ClipboardImage::from_png(bytes) {
                        return Some(RawImageSlot::Ready(img));
                    }
                } else {
                    return Some(RawImageSlot::Encoded {
                        next_slot: 1,
                        bytes: bytes.to_vec(),
                        max_bytes: MAX_IMAGE_BYTES,
                        is_png_slot: true,
                    });
                }
            }
        }
        for (idx, &(uti, max_bytes)) in IMAGEIO_PASTEBOARD_TYPES.iter().enumerate() {
            let slot = idx + 1;
            if slot < start_slot {
                continue;
            }
            let pb_type = NSString::from_str(uti);
            if let Some(data) = pb.data_for_type(&pb_type).filter(|d| fits(d, max_bytes)) {
                return Some(RawImageSlot::Encoded {
                    next_slot: slot + 1,
                    bytes: data.to_vec(),
                    max_bytes,
                    is_png_slot: false,
                });
            }
        }
        let tiff_slot = IMAGEIO_PASTEBOARD_TYPES.len() + 1;
        if start_slot <= tiff_slot {
            // SAFETY: `NSPasteboardTypeTIFF` is an immutable AppKit static.
            let ty_tiff = unsafe { static_nsstring(NSPasteboardTypeTIFF) };
            // TIFF is uncompressed more often than not: allow it more room than the PNG it becomes.
            if let Some(tiff) = pb.data_for_type(&ty_tiff).filter(|d| fits(d, MAX_TIFF_BYTES)) {
                return Some(RawImageSlot::Encoded {
                    next_slot: tiff_slot + 1,
                    bytes: tiff.to_vec(),
                    max_bytes: MAX_TIFF_BYTES,
                    is_png_slot: false,
                });
            }
        }
        None
    })
}

/// Decodes a [`RawImageSlot`] into a [`ClipboardImage`], returning the next slot index to try when
/// decoding fails.
pub(crate) fn decode_raw_image(slot: RawImageSlot) -> Result<ClipboardImage, usize> {
    match slot {
        RawImageSlot::Ready(img) => Ok(img),
        RawImageSlot::Encoded {
            next_slot,
            bytes,
            max_bytes,
            is_png_slot,
        } => {
            let decoded = if is_png_slot {
                decode_png_slot(&bytes)
            } else {
                image_to_png(&bytes, max_bytes)
            };
            decoded.ok_or(next_slot)
        }
    }
}

/// Decodes `first`, lazily fetching subsequent slots via `fetch_next` only when decoding fails.
pub(crate) fn decode_raw_image_chain(
    first: Option<RawImageSlot>,
    mut fetch_next: impl FnMut(usize) -> Option<RawImageSlot>,
) -> Option<ClipboardImage> {
    let mut current = first;
    while let Some(slot) = current {
        match decode_raw_image(slot) {
            Ok(img) => return Some(img),
            Err(next) => current = fetch_next(next),
        }
    }
    None
}

/// The pasteboard's PNG as is (or non-PNG raster bytes placed under `public.png` decoded through
/// ImageIO), else its JPEG, HEIC, GIF or TIFF decoded to upright PNG through ImageIO.
#[cfg(test)]
pub(super) fn read_image(pb: &NSPasteboard) -> Option<ClipboardImage> {
    decode_raw_image_chain(read_raw_image_from(pb, 0), |next| {
        read_raw_image_from(pb, next)
    })
}

/// PNG for TIFF (or any ImageIO-supported raster) bytes, decoding the primary image with EXIF
/// orientation applied and checking pixel dimensions before decoding.
pub fn tiff_to_png(tiff: &[u8]) -> Option<ClipboardImage> {
    image_to_png(tiff, MAX_TIFF_BYTES)
}

#[cfg(test)]
pub(super) fn encode_with_imageio(
    png: &[u8],
    uti: &str,
    orientation: Option<i32>,
) -> Option<Vec<u8>> {
    let (source, index, (w, h)) = image_source_primary(png)?;
    let cg = decode_thumbnail(&source, index, w.max(h), false)?;
    let props = orientation.and_then(|o| {
        // SAFETY: `kCGImagePropertyOrientation` is an immutable ImageIO `CFStringRef` static.
        let key = unsafe { kCGImagePropertyOrientation };
        if key.is_null() {
            return None;
        }
        let num = CFNumber::from_i32(o);
        // SAFETY: `key` is a non-null `CFStringRef` static and `num` is a live `CFNumber`.
        Some(unsafe { CFDictionary::from_pairs(&[key.cast()], &[num.as_type_ref()]) })
    });
    let out = encode_cg_image(&cg, &CFString::from_str(uti), props.as_deref())?;
    let bytes = out.to_vec();
    (!bytes.is_empty()).then_some(bytes)
}
