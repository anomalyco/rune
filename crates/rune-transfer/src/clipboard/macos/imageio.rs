//! macOS ImageIO & `NSBitmapImageRep` raster transcoding for `clipboard::macos`.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSBitmapImageRep, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeTIFF};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFMutableData, CFNumber, CFRetained, CFString, CFType,
};
use objc2_foundation::{NSData, NSString};

use super::super::{ClipboardImage, MAX_IMAGE_BYTES, valid_image_size};

/// TIFF for PNG bytes, through `NSBitmapImageRep`.
pub(super) fn png_to_tiff(png: &[u8]) -> Option<Retained<NSData>> {
    NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(png))?.TIFFRepresentation()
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

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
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
fn cf_u32(dict: &CFDictionary<CFString, CFType>, key: *const CFString) -> Option<u32> {
    // SAFETY: `key` is an immutable ImageIO `CFStringRef` static constant.
    let key = unsafe { key.as_ref()? };
    let val = dict.get(key)?;
    let num = val.downcast::<CFNumber>().ok()?;
    u32::try_from(num.as_i64()?).ok()
}

/// Opens `bytes` as a `CGImageSource` and reads the primary image's header pixel dimensions
/// (`kCGImagePropertyPixelWidth` / `kCGImagePropertyPixelHeight`) without decoding pixels.
pub(super) fn image_source_primary(bytes: &[u8]) -> Option<(CfOwned, usize, (u32, u32))> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: `data` is a live `CFData`; `CGImageSourceCreateWithData` retains it internally
    // and returns null or a `+1` retained `CGImageSourceRef` owned by `CfOwned`.
    let source =
        CfOwned::from_raw(unsafe { CGImageSourceCreateWithData(&*data, std::ptr::null()) })?;
    // SAFETY: `source` is a live `CGImageSourceRef`.
    let count = unsafe { CGImageSourceGetCount(source.as_ptr()) };
    if count == 0 {
        return None;
    }
    // SAFETY: `source` is a live `CGImageSourceRef` with `count > 0`.
    let primary = unsafe { CGImageSourceGetPrimaryImageIndex(source.as_ptr()) };
    let index = if primary < count { primary } else { 0 };
    // SAFETY: `source` is live and `index < count`; returns null or a `+1` retained `CFDictionary`.
    let props_raw = unsafe {
        let ptr = CGImageSourceCopyPropertiesAtIndex(source.as_ptr(), index, std::ptr::null());
        CFRetained::from_raw(NonNull::new(ptr)?)
    };
    // SAFETY: ImageIO property dictionaries map `CFString` keys to `CFType` values.
    let props: &CFDictionary<CFString, CFType> = unsafe { props_raw.cast_unchecked() };
    // SAFETY: `kCGImagePropertyPixelWidth` and `kCGImagePropertyPixelHeight` are immutable
    // ImageIO `CFStringRef` statics.
    let (w, h) = unsafe {
        (
            cf_u32(props, kCGImagePropertyPixelWidth)?,
            cf_u32(props, kCGImagePropertyPixelHeight)?,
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
            kCGImageSourceCreateThumbnailFromImageAlways.as_ref()?,
            kCGImageSourceCreateThumbnailWithTransform.as_ref()?,
            kCGImageSourceThumbnailMaxPixelSize.as_ref()?,
            kCGImageSourceShouldCache.as_ref()?,
        )
    };
    let max_size = CFNumber::new_i64(i64::from(max_dim));
    let cf_true = CFBoolean::new(true);
    let cf_false = CFBoolean::new(false);
    let thumb_opts = if with_transform {
        CFDictionary::<CFString, CFType>::from_slices(
            &[k_always, k_transform, k_max_size, k_cache],
            &[
                cf_true.as_ref(),
                cf_true.as_ref(),
                max_size.as_ref(),
                cf_false.as_ref(),
            ],
        )
    } else {
        CFDictionary::<CFString, CFType>::from_slices(
            &[k_always, k_max_size, k_cache],
            &[cf_true.as_ref(), max_size.as_ref(), cf_false.as_ref()],
        )
    };
    // SAFETY: `source` is a live `CGImageSourceRef`, `index` is within `CGImageSourceGetCount`,
    // `thumb_opts` is a valid `CFDictionary`, and the returned `+1` `CGImageRef` is owned by `CgImage`.
    CgImage::from_raw(unsafe {
        CGImageSourceCreateThumbnailAtIndex(source.as_ptr(), index, thumb_opts.as_opaque())
    })
}

/// Encodes `cg_image` into a `CFMutableData` in format `uti` with optional ImageIO properties.
fn encode_cg_image(
    cg_image: &CgImage,
    uti: &CFString,
    props: Option<&CFDictionary<CFString, CFType>>,
) -> Option<CFRetained<CFMutableData>> {
    let out = CFMutableData::new(None, 0)?;
    // SAFETY: `out` is a live `CFMutableData`, `uti` is a valid `CFString` UTI,
    // and `CGImageDestinationCreateWithData` returns null or a `+1` retained handle owned by `CfOwned`.
    let dest = CfOwned::from_raw(unsafe {
        CGImageDestinationCreateWithData(
            (&*out as *const CFMutableData).cast_mut(),
            uti,
            1,
            std::ptr::null(),
        )
    })?;
    let props_ptr = props.map_or(std::ptr::null(), |d| d.as_opaque() as *const CFDictionary);
    // SAFETY: `dest` is a live `CGImageDestination`, `cg_image` is a live `CGImage`, and `props_ptr` is null or a valid `CFDictionary`.
    let finalized = unsafe {
        CGImageDestinationAddImage(dest.as_ptr(), cg_image.as_ptr(), props_ptr);
        CGImageDestinationFinalize(dest.as_ptr())
    };
    drop(dest);
    finalized.then_some(out)
}

/// Encodes an already-oriented `CGImage` into PNG bytes via `CGImageDestination`, enforcing
/// [`valid_image_size`] and [`MAX_IMAGE_BYTES`].
fn cg_image_to_png(cg_image: &CgImage) -> Option<ClipboardImage> {
    let (w, h) = cg_image.size()?;
    if !valid_image_size(w, h) {
        return None;
    }
    let out = encode_cg_image(cg_image, &CFString::from_static_str("public.png"), None)?;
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

/// The pasteboard's PNG as is, else its JPEG, HEIC, GIF or TIFF decoded to upright PNG through
/// ImageIO.
pub(super) fn read_image(pb: &NSPasteboard) -> Option<ClipboardImage> {
    let fits = |d: &Retained<NSData>, max: usize| !d.is_empty() && d.len() <= max;
    // SAFETY: `pb` is a live `NSPasteboard`, the PNG/TIFF type constants are immutable AppKit
    // statics, `as_bytes_unchecked` is only borrowed while `d` is alive and unmutated, and
    // `autoreleasepool` bounds autoreleased AppKit temporaries.
    autoreleasepool(|_| unsafe {
        if let Some(png) = pb
            .dataForType(NSPasteboardTypePNG)
            .filter(|d| fits(d, MAX_IMAGE_BYTES))
            .and_then(|d| ClipboardImage::from_png(d.as_bytes_unchecked()))
        {
            return Some(png);
        }
        for &(uti, max_bytes) in &IMAGEIO_PASTEBOARD_TYPES {
            let pb_type = NSString::from_str(uti);
            if let Some(img) = pb
                .dataForType(&pb_type)
                .filter(|d| fits(d, max_bytes))
                .and_then(|d| image_to_png(d.as_bytes_unchecked(), max_bytes))
            {
                return Some(img);
            }
        }
        // TIFF is uncompressed more often than not: allow it more room than the PNG it becomes.
        let tiff = pb
            .dataForType(NSPasteboardTypeTIFF)
            .filter(|d| fits(d, MAX_TIFF_BYTES))?;
        image_to_png(tiff.as_bytes_unchecked(), MAX_TIFF_BYTES)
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
        let key = unsafe { kCGImagePropertyOrientation.as_ref()? };
        let num = CFNumber::new_i32(o);
        Some(CFDictionary::<CFString, CFType>::from_slices(
            &[key],
            &[num.as_ref()],
        ))
    });
    let out = encode_cg_image(&cg, &CFString::from_str(uti), props.as_deref())?;
    let bytes = out.to_vec();
    (!bytes.is_empty()).then_some(bytes)
}
