//! The macOS pasteboard's rich forms. Every form is written after one `clearContents`, so the
//! change count moves once; RTF from apps that offer nothing richer (TextEdit, Notes, Pages)
//! is converted to HTML. Runs on the clipboard worker: AppKit's RTF reader and HTML writer
//! don't need the main thread (its HTML *reader* does, and isn't used). JPEG, HEIC, GIF and
//! TIFF images are decoded to upright PNG there too, through ImageIO, and a copied PNG to
//! TIFF through `NSBitmapImageRep`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::AnyThread;
use objc2_app_kit::{
    NSAttributedStringAppKitDocumentFormats, NSAttributedStringDocumentFormats, NSBitmapImageRep,
    NSCharacterEncodingDocumentAttribute, NSDocumentTypeDocumentAttribute, NSHTMLTextDocumentType, NSPasteboard, NSPasteboardItem,
    NSPasteboardTypeFileURL, NSPasteboardTypeHTML, NSPasteboardTypePNG, NSPasteboardTypeRTF, NSPasteboardTypeString, NSPasteboardTypeTIFF,
};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFMutableData, CFNumber, CFRetained, CFString, CFType,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSData, NSDictionary, NSNumber, NSRange, NSString, NSURL, NSUTF8StringEncoding,
};
use zeroize::Zeroizing;
use super::html::{MAX_RICH_BYTES, declare_utf8};
use super::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN,
    MIME_TEXT_UTF8, MIME_URI_LIST, normalize_offered_types, parse_uri_list_paths,
    uri_list_from_paths,
};
use super::{ClipboardContent, ClipboardImage, MAX_IMAGE_BYTES, ReadForms};

/// Refuse to hand AppKit's RTF parser multi-megabyte blobs (e.g. embedded images).
const MAX_RTF_CONVERT_BYTES: usize = 1024 * 1024;

/// Replaces the pasteboard's contents with every form `content` carries. The first pasteboard
/// item holds the text (unless it's empty and another form isn't), HTML, RTF and the image as
/// PNG and TIFF (for apps that take only TIFF); each file is an item of its own with its file
/// URL, as Finder writes a copy of several files, so a file manager pastes them all.
pub(super) fn write(pb: &NSPasteboard, content: &ClipboardContent) -> Result<(), String> {
    // SAFETY: `pb` is a live `NSPasteboard`, every Foundation/AppKit argument and static
    // pasteboard type constant is valid, and `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
        let refused = |form: &str| format!("the pasteboard refused the {form}");
        let items: Vec<Retained<NSPasteboardItem>> = (0..content.files().len().max(1)).map(|_| NSPasteboardItem::new()).collect();
        let first = &items[0];
        let text = content.text();
        if (!text.is_empty() || !content.is_rich()) && !first.setString_forType(&NSString::from_str(text), NSPasteboardTypeString) {
            return Err(refused("text"));
        }
        if let Some(html) = content.html() && !first.setString_forType(&NSString::from_str(&declare_utf8(html)), NSPasteboardTypeHTML) {
            return Err(refused("HTML"));
        }
        if let Some(rtf) = content.rtf() && !first.setData_forType(&NSData::with_bytes(rtf.as_bytes()), NSPasteboardTypeRTF) {
            return Err(refused("RTF"));
        }
        if let Some(image) = content.image() {
            let tiff = png_to_tiff(image.png()).ok_or_else(|| "the image didn't convert to TIFF".to_string())?;
            if !first.setData_forType(&NSData::with_bytes(image.png()), NSPasteboardTypePNG) || !first.setData_forType(&tiff, NSPasteboardTypeTIFF) {
                return Err(refused("image"));
            }
        }
        for (item, path) in items.iter().zip(content.files()) {
            let url = path.to_str().and_then(|p| NSURL::fileURLWithPath(&NSString::from_str(p)).absoluteString());
            if !url.is_some_and(|url| item.setString_forType(&url, NSPasteboardTypeFileURL)) { return Err(refused("file")); }
        }
        for (mime, bytes) in content.custom_types() {
            let pb_type = NSString::from_str(mime);
            if !first.setData_forType(&NSData::with_bytes(bytes), &pb_type) {
                return Err(refused(mime));
            }
        }
        pb.clearContents();
        let objects: Vec<_> = items.into_iter().map(ProtocolObject::from_retained).collect();
        let objects = NSArray::from_retained_slice(&objects);
        if !pb.writeObjects(&objects) { return Err(refused("content")); }
        Ok(())
    })
}

/// Replaces the pasteboard's contents with every MIME form in `offer` in one `clearContents`
/// transaction. Standard MIME types map onto AppKit's UTI pasteboard types; custom MIME names
/// are stored verbatim as custom `NSPasteboardType` identifiers.
pub(super) fn write_offer(pb: &NSPasteboard, offer: &ClipboardOffer) -> Result<(), String> {
    // SAFETY: `pb` is a live `NSPasteboard`, every Foundation/AppKit argument and static
    // pasteboard type constant is valid, and `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
        let refused = |form: &str| format!("the pasteboard refused {form}");
        let file_paths = offer
            .resolve(MIME_URI_LIST)
            .map(|b| parse_uri_list_paths(&b))
            .unwrap_or_default();
        let items: Vec<Retained<NSPasteboardItem>> = (0..file_paths.len().max(1)).map(|_| NSPasteboardItem::new()).collect();
        let first = &items[0];
        let mut wrote_text = false;
        let mut wrote_any = false;
        for mime in offer.formats() {
            let Some(bytes) = offer.resolve(mime) else { continue };
            if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8) || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN) {
                if !wrote_text && let Ok(text) = std::str::from_utf8(&bytes) {
                    if !first.setString_forType(&NSString::from_str(text), NSPasteboardTypeString) {
                        return Err(refused("text"));
                    }
                    wrote_text = true;
                    wrote_any = true;
                }
            } else if mime.eq_ignore_ascii_case(MIME_HTML) {
                if let Ok(html) = std::str::from_utf8(&bytes) {
                    if !first.setString_forType(&NSString::from_str(&declare_utf8(html)), NSPasteboardTypeHTML) {
                        return Err(refused("HTML"));
                    }
                    wrote_any = true;
                }
            } else if mime.eq_ignore_ascii_case(MIME_RTF) || mime.eq_ignore_ascii_case("application/rtf") {
                if !first.setData_forType(&NSData::with_bytes(&bytes), NSPasteboardTypeRTF) {
                    return Err(refused("RTF"));
                }
                wrote_any = true;
            } else if mime.eq_ignore_ascii_case(MIME_PNG) {
                if !first.setData_forType(&NSData::with_bytes(&bytes), NSPasteboardTypePNG) {
                    return Err(refused("PNG"));
                }
                if let Some(tiff) = png_to_tiff(&bytes) {
                    let _ = first.setData_forType(&tiff, NSPasteboardTypeTIFF);
                }
                wrote_any = true;
            } else if mime.eq_ignore_ascii_case(MIME_URI_LIST) {
                for (item, path) in items.iter().zip(&file_paths) {
                    let url = path.to_str().and_then(|p| NSURL::fileURLWithPath(&NSString::from_str(p)).absoluteString());
                    if url.is_some_and(|url| item.setString_forType(&url, NSPasteboardTypeFileURL)) {
                        wrote_any = true;
                    }
                }
                let pb_type = NSString::from_str(MIME_URI_LIST);
                let _ = first.setData_forType(&NSData::with_bytes(&bytes), &pb_type);
            } else {
                let pb_type = NSString::from_str(mime);
                if !first.setData_forType(&NSData::with_bytes(&bytes), &pb_type) {
                    return Err(refused(mime));
                }
                wrote_any = true;
            }
        }
        if !wrote_any {
            return Err("clipboard offer contained no writable formats".into());
        }
        pb.clearContents();
        let objects: Vec<_> = items.into_iter().map(ProtocolObject::from_retained).collect();
        let objects = NSArray::from_retained_slice(&objects);
        if !pb.writeObjects(&objects) { return Err(refused("content")); }
        Ok(())
    })
}

/// Lists all pasteboard types currently offered on `pb`, mapping standard AppKit UTIs to
/// canonical MIME names and passing custom type identifiers through unchanged.
pub(super) fn available_formats(pb: &NSPasteboard) -> Vec<String> {
    autoreleasepool(|_| {
        let Some(types) = pb.types() else { return Vec::new() };
        let mut raw = Vec::new();
        for ty in types.iter() {
            let s = ty.to_string();
            let mapped = match s.as_str() {
                "public.utf8-plain-text" => MIME_TEXT_UTF8.to_owned(),
                "public.html" => MIME_HTML.to_owned(),
                "public.rtf" => MIME_RTF.to_owned(),
                "public.png" | "public.jpeg" | "public.heic" | "com.compuserve.gif" | "public.tiff" => MIME_PNG.to_owned(),
                "public.file-url" => MIME_URI_LIST.to_owned(),
                _ => s,
            };
            raw.push(mapped);
        }
        normalize_offered_types(raw)
    })
}

/// Reads raw bytes for `mime` from `pb`, supporting both standard mapped UTIs and custom
/// pasteboard type identifiers.
pub(super) fn read_format(pb: &NSPasteboard, mime: &str) -> Option<Vec<u8>> {
    // SAFETY: `pb` is a live `NSPasteboard`, type constants are immutable AppKit statics, and
    // `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
        let pb_type = NSString::from_str(mime);
        if let Some(data) = pb.dataForType(&pb_type).filter(|d| d.len() <= MAX_FORMAT_BYTES) {
            return Some(data.to_vec());
        }
        if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8) || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN) {
            return pb.stringForType(NSPasteboardTypeString).map(|s| s.to_string().into_bytes());
        }
        if mime.eq_ignore_ascii_case(MIME_HTML) {
            return pb.stringForType(NSPasteboardTypeHTML).map(|s| s.to_string().into_bytes());
        }
        if mime.eq_ignore_ascii_case(MIME_RTF) || mime.eq_ignore_ascii_case("application/rtf") {
            return pb.dataForType(NSPasteboardTypeRTF).filter(|d| d.len() <= MAX_FORMAT_BYTES).map(|d| d.to_vec());
        }
        if mime.eq_ignore_ascii_case(MIME_PNG) {
            return read_image(pb).map(|img| img.png().to_vec());
        }
        if mime.eq_ignore_ascii_case(MIME_URI_LIST) {
            let paths = read_files(pb);
            if !paths.is_empty() {
                return Some(uri_list_from_paths(&paths));
            }
        }
        None
    })
}

/// Plain text, HTML and RTF, with HTML made from the RTF when the pasteboard has no HTML, and
/// with `all`, the pasteboard's image (PNG as is, or JPEG, HEIC, GIF or TIFF decoded to upright
/// PNG through ImageIO) and its file URLs too.
pub(super) fn read(pb: &NSPasteboard, all: bool) -> Option<ClipboardContent> {
    // SAFETY: `pb` is a live `NSPasteboard`, the pasteboard type constants are immutable
    // AppKit statics, and `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
        let text = pb.stringForType(NSPasteboardTypeString).map(|s| Zeroizing::new(s.to_string()));
        let html = pb.stringForType(NSPasteboardTypeHTML).map(|s| s.to_string()).filter(|h| !h.is_empty() && h.len() <= MAX_RICH_BYTES);
        let rtf = pb.dataForType(NSPasteboardTypeRTF)
            .filter(|d| !d.is_empty() && d.len() <= MAX_RICH_BYTES)
            .map(|d| Zeroizing::new(d.to_vec()));
        let image = if all { read_image(pb) } else { None };
        let files = if all { read_files(pb) } else { Vec::new() };
        let html = html.or_else(|| rtf.as_deref().and_then(|rtf| rtf_to_html(rtf)));
        ClipboardContent::from_read_forms(ReadForms {
            text,
            html,
            rtf: rtf.map(|rtf| String::from_utf8_lossy(&rtf).into_owned()),
            image,
            files,
            offered_types: if all { available_formats(pb) } else { Vec::new() },
            ..ReadForms::default()
        })
    })
}

/// The path of each pasteboard item's file URL, in order.
fn read_files(pb: &NSPasteboard) -> Vec<PathBuf> {
    let Some(items) = pb.pasteboardItems() else { return Vec::new() };
    // SAFETY: each `item` is a live `NSPasteboardItem` from `items` and `NSPasteboardTypeFileURL` is an immutable AppKit static.
    items.iter().filter_map(|item| unsafe { item.stringForType(NSPasteboardTypeFileURL) }.and_then(|url| file_path(&url))).collect()
}

/// TIFF for PNG bytes, through `NSBitmapImageRep`.
fn png_to_tiff(png: &[u8]) -> Option<Retained<NSData>> {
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
        let (w, h) = unsafe { (CGImageGetWidth(self.as_ptr()), CGImageGetHeight(self.as_ptr())) };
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
fn image_source_primary(bytes: &[u8]) -> Option<(CfOwned, usize, (u32, u32))> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: `data` is a live `CFData`; `CGImageSourceCreateWithData` retains it internally
    // and returns null or a `+1` retained `CGImageSourceRef` owned by `CfOwned`.
    let source = CfOwned::from_raw(unsafe {
        CGImageSourceCreateWithData(&*data, std::ptr::null())
    })?;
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

/// Encodes an already-oriented `CGImage` into PNG bytes via `CGImageDestination`, enforcing
/// [`super::valid_image_size`] and [`MAX_IMAGE_BYTES`].
fn cg_image_to_png(cg_image: &CgImage) -> Option<ClipboardImage> {
    let (w, h) = cg_image.size()?;
    if !super::valid_image_size(w, h) {
        return None;
    }
    let out = CFMutableData::new(None, 0)?;
    let png_uti = CFString::from_static_str("public.png");
    // SAFETY: `out` is a live `CFMutableData`, `png_uti` is a valid `CFString` UTI for PNG,
    // and `CGImageDestinationCreateWithData` returns null or a `+1` retained handle owned by `CfOwned`.
    let dest = CfOwned::from_raw(unsafe {
        CGImageDestinationCreateWithData(
            (&*out as *const CFMutableData).cast_mut(),
            &*png_uti,
            1,
            std::ptr::null(),
        )
    })?;
    // SAFETY: `dest` is a live `CGImageDestination` and `cg_image` is a live `CGImage`.
    let finalized = unsafe {
        CGImageDestinationAddImage(dest.as_ptr(), cg_image.as_ptr(), std::ptr::null());
        CGImageDestinationFinalize(dest.as_ptr())
    };
    drop(dest);
    if !finalized {
        return None;
    }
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
fn image_to_png(bytes: &[u8], max_input_bytes: usize) -> Option<ClipboardImage> {
    if bytes.is_empty() || bytes.len() > max_input_bytes {
        return None;
    }
    let (source, index, (w, h)) = image_source_primary(bytes)?;
    if !super::valid_image_size(w, h) {
        return None;
    }
    // SAFETY: all four `kCGImageSource*` statics are immutable ImageIO `CFStringRef` constants.
    let (k_always, k_transform, k_max_size, k_cache) = unsafe {
        (
            kCGImageSourceCreateThumbnailFromImageAlways.as_ref()?,
            kCGImageSourceCreateThumbnailWithTransform.as_ref()?,
            kCGImageSourceThumbnailMaxPixelSize.as_ref()?,
            kCGImageSourceShouldCache.as_ref()?,
        )
    };
    let max_size = CFNumber::new_i64(i64::from(w.max(h)));
    let thumb_opts = CFDictionary::<CFString, CFType>::from_slices(
        &[k_always, k_transform, k_max_size, k_cache],
        &[
            CFBoolean::new(true).as_ref(),
            CFBoolean::new(true).as_ref(),
            max_size.as_ref(),
            CFBoolean::new(false).as_ref(),
        ],
    );
    // SAFETY: `source` is a live `CGImageSourceRef`, `index` is within `CGImageSourceGetCount`,
    // `thumb_opts` is a valid `CFDictionary`, and the returned `+1` `CGImageRef` is owned by `CgImage`.
    let cg_image = CgImage::from_raw(unsafe {
        CGImageSourceCreateThumbnailAtIndex(source.as_ptr(), index, thumb_opts.as_opaque())
    })?;
    cg_image_to_png(&cg_image)
}

/// The pasteboard's PNG as is, else its JPEG, HEIC, GIF or TIFF decoded to upright PNG through
/// ImageIO.
fn read_image(pb: &NSPasteboard) -> Option<ClipboardImage> {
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
        let tiff = pb.dataForType(NSPasteboardTypeTIFF).filter(|d| fits(d, MAX_TIFF_BYTES))?;
        image_to_png(tiff.as_bytes_unchecked(), MAX_TIFF_BYTES)
    })
}

/// PNG for TIFF (or any ImageIO-supported raster) bytes, decoding the primary image with EXIF
/// orientation applied and checking pixel dimensions before decoding.
pub fn tiff_to_png(tiff: &[u8]) -> Option<ClipboardImage> {
    image_to_png(tiff, MAX_TIFF_BYTES)
}

/// A UTF-8 HTML document for RTF, through `NSAttributedString`.
pub(super) fn rtf_to_html(rtf: &[u8]) -> Option<String> {
    if rtf.is_empty() || rtf.len() > MAX_RTF_CONVERT_BYTES { return None; }
    // SAFETY: the RTF data and attribute objects are valid Foundation instances, the range
    // is `0..string.length()`, and `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
        let string = NSAttributedString::initWithRTF_documentAttributes(NSAttributedString::alloc(), &NSData::with_bytes(rtf), None)?;
        let html_type: &AnyObject = NSHTMLTextDocumentType;
        let utf8 = NSNumber::new_usize(NSUTF8StringEncoding);
        let utf8: &AnyObject = &utf8;
        let attributes = NSDictionary::from_slices(&[NSDocumentTypeDocumentAttribute, NSCharacterEncodingDocumentAttribute], &[html_type, utf8]);
        let data = string.dataFromRange_documentAttributes_error(NSRange::new(0, string.length()), &attributes).ok()?;
        if data.len() > MAX_RICH_BYTES { return None; }
        String::from_utf8(data.to_vec()).ok()
    })
}


/// The path of a `file://` URL, resolving the file-reference form (`file:///.file/id=…`).
pub fn file_path(url: &NSString) -> Option<PathBuf> {
    let url = NSURL::URLWithString(url)?;
    let url = url.filePathURL()?;
    Some(PathBuf::from(url.path()?.to_string()))
}


#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) mod test_pasteboard {
    use objc2::rc::Retained;
    use objc2::{class, msg_send};
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem};
    use objc2_foundation::{NSArray, NSString};

    /// A private named pasteboard, released globally when dropped.
    pub(crate) struct Board(Retained<NSPasteboard>);

    impl Drop for Board {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a private named pasteboard created via `pasteboardWithName:` and released once on drop.
            unsafe { msg_send![&*self.0, releaseGlobally] }
        }
    }

    impl std::ops::Deref for Board {
        type Target = NSPasteboard;
        fn deref(&self) -> &NSPasteboard { &self.0 }
    }

    fn create() -> Option<Board> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = NSString::from_str(&format!("dev.rune.test.{}.{n}", std::process::id()));
        // SAFETY: `+[NSPasteboard pasteboardWithName:]` takes an `NSString` and returns a retained or
        // nil `NSPasteboard`; the private pasteboard is released once in `Board::drop`.
        let pb: Option<Retained<NSPasteboard>> = unsafe { msg_send![class!(NSPasteboard), pasteboardWithName: &*name] };
        pb.map(Board)
    }

    pub(crate) fn available() -> bool {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            let probe = std::panic::catch_unwind(|| {
                let Some(pb) = create() else { return false };
                pb.clearContents();
                let item = NSPasteboardItem::new();
                let kind = NSString::from_str("public.utf8-plain-text");
                item.setString_forType(&NSString::from_str("probe"), &kind)
                    && pb.writeObjects(&NSArray::from_retained_slice(&[objc2::runtime::ProtocolObject::from_retained(item)]))
                    && pb.stringForType(&kind).is_some_and(|s| s.to_string() == "probe")
            });
            let ok = probe.unwrap_or(false);
            if !ok { eprintln!("macos: no pasteboard in this session (headless?); skipping pasteboard round-trip tests"); }
            ok
        })
    }

    pub(crate) fn unique() -> Option<Board> {
        if !available() { return None; }
        create()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::test_pasteboard;

    const RTF: &str = r"{\rtf1\ansi\ansicpg1252\cocoartf2761
{\fonttbl\f0\fswiss\fcharset0 Helvetica;}
\pard\f0\fs24 Hello \b bold\b0  and \i italic\i0  caf\'e9}";

    /// Off the main thread, as on the clipboard worker, and bounded so a main-thread wait in
    /// AppKit fails the test instead of hanging it.
    #[test]
    fn rtf_becomes_html_off_the_main_thread() {
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || { send.send(rtf_to_html(RTF.as_bytes())).ok(); });
        let html = recv.recv_timeout(std::time::Duration::from_secs(20)).expect("conversion finished").expect("converted");
        let text: String = super::super::sanitize_html(&html);
        assert!(text.contains("Hello") && text.contains("bold") && text.contains("café"), "{text}");
        assert!(html.contains("font-weight: bold") || html.contains("<b>"), "{html}");
        assert!(rtf_to_html(b"not rtf").is_none());
        assert!(rtf_to_html(&[]).is_none());
        assert!(rtf_to_html(&vec![b'a'; MAX_RTF_CONVERT_BYTES + 1]).is_none(), "oversized RTF is refused before AppKit");
    }

    /// A private pasteboard, never the user's. Skipped where there is no pasteboard server (a
    /// build machine's SSH session).
    #[test]
    fn every_form_round_trips_in_one_change() {
        let Some(pb) = test_pasteboard::unique() else { return };
        let before = pb.changeCount();
        let content = ClipboardContent::new("Hi there").with_html("<b>Hi</b> there").with_rtf(RTF);
        write(&pb, &content).unwrap();
        assert_eq!(pb.changeCount(), before + 1);
        let back = read(&pb, true).unwrap();
        assert_eq!(back.text(), "Hi there");
        assert!(back.html().unwrap().ends_with("<b>Hi</b> there"));
        assert_eq!(back.rtf(), Some(RTF));

        // SAFETY: `pb` is a live retained `NSPasteboard`, the `NSData` is valid, and `NSPasteboardTypeRTF` is an immutable static.
        unsafe {
            pb.clearContents();
            pb.setData_forType(Some(&NSData::with_bytes(RTF.as_bytes())), NSPasteboardTypeRTF);
        }
        let rtf_only = read(&pb, true).unwrap();
        assert_eq!(rtf_only.text(), "Hello bold and italic café", "the pasteboard derives text from RTF");
        assert!(rtf_only.html().unwrap().contains("bold"));

        let tiff = tiff_of(&png_2x3());
        // SAFETY: `pb` is a live retained `NSPasteboard`, the `NSData` is valid, and `NSPasteboardTypeTIFF` is an immutable static.
        unsafe {
            pb.clearContents();
            pb.setData_forType(Some(&NSData::with_bytes(&tiff)), NSPasteboardTypeTIFF);
        }
        assert_eq!(read(&pb, true).unwrap().image().map(ClipboardImage::size), Some((2, 3)), "a TIFF image pastes as PNG");
        assert!(read(&pb, false).is_none(), "an image is read only when asked for");
        // SAFETY: `pb` is a live retained `NSPasteboard`, the `NSString`/`NSData` values are valid, and the type constants are immutable statics.
        unsafe {
            pb.clearContents();
            pb.setString_forType(&NSString::from_str("shot.png"), NSPasteboardTypeString);
            pb.setData_forType(Some(&NSData::with_bytes(&png_2x3())), NSPasteboardTypePNG);
        }
        let both = read(&pb, true).unwrap();
        assert_eq!((both.text(), both.image().map(|i| i.png().to_vec())), ("shot.png", Some(png_2x3())), "PNG passes through as is");
    }

    /// An image Rune copies goes on as PNG and TIFF with no empty text beside it; files go on
    /// one item each, with every other form on the first.
    #[test]
    fn images_and_files_are_written_for_other_apps() {
        let Some(pb) = test_pasteboard::unique() else { return };
        let before = pb.changeCount();
        let image = ClipboardImage::from_png(png_2x3()).unwrap();
        write(&pb, &ClipboardContent::default().with_image(image.clone())).unwrap();
        assert_eq!(pb.changeCount(), before + 1);
        // SAFETY: `pb` is a live retained `NSPasteboard` and the pasteboard type constants are immutable AppKit statics.
        unsafe {
            assert_eq!(pb.dataForType(NSPasteboardTypePNG).map(|d| d.to_vec()), Some(png_2x3()));
            assert_eq!(pb.dataForType(NSPasteboardTypeTIFF).and_then(|d| tiff_to_png(d.as_bytes_unchecked())).map(|i| i.size()), Some((2, 3)));
            assert!(pb.stringForType(NSPasteboardTypeString).is_none(), "an empty text isn't written beside the image");
        }
        assert_eq!(read(&pb, true).unwrap(), ClipboardContent::default().with_image(image), "the image pastes back as is");

        let files = [PathBuf::from("/fixtures/a.txt"), PathBuf::from("/fixtures/b c.png")];
        write(&pb, &ClipboardContent::new("a.txt b c.png").with_html("<b>files</b>").with_files(files.clone())).unwrap();
        let items = pb.pasteboardItems().unwrap();
        assert_eq!(items.count(), 2, "one item per file");
        // SAFETY: `items.count() == 2` was asserted above, so index 1 is in bounds, and `NSPasteboardTypeFileURL` is an immutable static.
        let url = unsafe { items.objectAtIndex(1).stringForType(NSPasteboardTypeFileURL) }.unwrap().to_string();
        assert_eq!(url, "file:///fixtures/b%20c.png");
        // SAFETY: `items.count() == 2` was asserted above, so index 1 is in bounds, and `NSPasteboardTypeString` is an immutable static.
        assert!(unsafe { items.objectAtIndex(1).stringForType(NSPasteboardTypeString) }.is_none(), "other forms ride on the first item");
        let back = read(&pb, true).unwrap();
        assert_eq!((back.text(), back.files()), ("a.txt b c.png", &files[..]));
        assert!(read(&pb, false).unwrap().files().is_empty(), "files are read only when asked for");
    }

    /// Parallel clipboard tests each get their own private named pasteboard, so concurrent writes
    /// and reads never overwrite each other's contents or change counts.
    #[test]
    fn parallel_clipboard_boards_do_not_collide() {
        if !test_pasteboard::available() { return; }
        const THREADS: usize = 8;
        const ROUNDS: usize = 20;
        for round in 0..ROUNDS {
            let start = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
            std::thread::scope(|scope| {
                for slot in 0..THREADS {
                    let start = start.clone();
                    scope.spawn(move || {
                        let text = format!("clipboard-test-{round}-{slot}");
                        let content = ClipboardContent::new(text.clone());
                        start.wait();
                        let pb = test_pasteboard::unique().expect("pasteboard available");
                        let before = pb.changeCount();
                        write(&pb, &content).unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        assert_eq!(pb.changeCount(), before + 1);
                        assert_eq!(read(&pb, false).as_ref().map(ClipboardContent::text), Some(text.as_str()));
                    });
                }
            });
        }
    }

    fn png_2x3() -> Vec<u8> {
        let rgba: Vec<u8> = (0..6u8).flat_map(|i| [i * 40, 255 - i * 40, 128, 255]).collect();
        crate::drag_out::encode_png(2, 3, &rgba).unwrap()
    }

    fn tiff_of(png: &[u8]) -> Vec<u8> { png_to_tiff(png).unwrap().to_vec() }

    #[test]
    fn tiff_becomes_png_off_the_main_thread() {
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || { send.send(tiff_to_png(&tiff_of(&png_2x3())).map(|i| (i.size(), i.png().starts_with(b"\x89PNG")))).ok(); });
        let converted = recv.recv_timeout(std::time::Duration::from_secs(20)).expect("conversion finished");
        assert_eq!(converted, Some(((2, 3), true)));
        assert!(tiff_to_png(b"not a tiff").is_none());
        assert!(tiff_to_png(&[]).is_none());
        // A tiny TIFF header claiming 65535×65535 pixels (~4.3 GP) is refused before decoding.
        let mut bomb = Vec::from(&b"II\x2a\x00\x08\x00\x00\x00\x02\x00"[..]);
        bomb.extend_from_slice(&[0x00, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00]);
        bomb.extend_from_slice(&[0x01, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00]);
        bomb.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        assert!(tiff_to_png(&bomb).is_none());
    }

    fn encode_with_imageio(png: &[u8], uti: &str, orientation: Option<i32>) -> Option<Vec<u8>> {
        let (source, index, (w, h)) = image_source_primary(png)?;
        // SAFETY: `kCGImageSource*` statics are immutable ImageIO `CFStringRef` constants.
        let (k_always, k_max_size, k_cache) = unsafe {
            (
                kCGImageSourceCreateThumbnailFromImageAlways.as_ref()?,
                kCGImageSourceThumbnailMaxPixelSize.as_ref()?,
                kCGImageSourceShouldCache.as_ref()?,
            )
        };
        let max_size = CFNumber::new_i64(i64::from(w.max(h)));
        let decode_opts = CFDictionary::<CFString, CFType>::from_slices(
            &[k_always, k_max_size, k_cache],
            &[
                CFBoolean::new(true).as_ref(),
                max_size.as_ref(),
                CFBoolean::new(false).as_ref(),
            ],
        );
        // SAFETY: `source` is a live `CGImageSourceRef`, `index` is in bounds, and `decode_opts` is a valid `CFDictionary`.
        let cg = CgImage::from_raw(unsafe {
            CGImageSourceCreateThumbnailAtIndex(source.as_ptr(), index, decode_opts.as_opaque())
        })?;
        let out = CFMutableData::new(None, 0)?;
        let cf_uti = CFString::from_str(uti);
        // SAFETY: `out` is a live `CFMutableData` and `cf_uti` is a valid `CFString` UTI.
        let dest = CfOwned::from_raw(unsafe {
            CGImageDestinationCreateWithData(
                (&*out as *const CFMutableData).cast_mut(),
                &*cf_uti,
                1,
                std::ptr::null(),
            )
        })?;
        let props = orientation.and_then(|o| {
            // SAFETY: `kCGImagePropertyOrientation` is an immutable ImageIO `CFStringRef` static.
            let key = unsafe { kCGImagePropertyOrientation.as_ref()? };
            let num = CFNumber::new_i32(o);
            Some(CFDictionary::<CFString, CFType>::from_slices(&[key], &[num.as_ref()]))
        });
        let props_ptr = props.as_ref().map_or(std::ptr::null(), |d| d.as_opaque() as *const CFDictionary);
        // SAFETY: `dest` is a live `CGImageDestination`, `cg` is a live `CGImage`, and `props_ptr` is null or a valid `CFDictionary`.
        let finalized = unsafe {
            CGImageDestinationAddImage(dest.as_ptr(), cg.as_ptr(), props_ptr);
            CGImageDestinationFinalize(dest.as_ptr())
        };
        drop(dest);
        if !finalized {
            return None;
        }
        let bytes = out.to_vec();
        (!bytes.is_empty()).then_some(bytes)
    }

    fn png_16x8_red_left_blue_right() -> Vec<u8> {
        let mut rgba = Vec::with_capacity(16 * 8 * 4);
        for _y in 0..8 {
            for x in 0..16 {
                if x < 8 {
                    rgba.extend_from_slice(&[255, 0, 0, 255]);
                } else {
                    rgba.extend_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        crate::drag_out::encode_png(16, 8, &rgba).unwrap()
    }

    fn patch_jpeg_sof_dimensions(jpeg: &mut [u8], width: u16, height: u16) -> bool {
        if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
            return false;
        }
        let mut i = 2;
        while i + 1 < jpeg.len() {
            if jpeg[i] != 0xFF {
                return false;
            }
            while i < jpeg.len() && jpeg[i] == 0xFF {
                i += 1;
            }
            if i >= jpeg.len() {
                return false;
            }
            let marker = jpeg[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
                continue;
            }
            if i + 2 > jpeg.len() {
                return false;
            }
            let seg_len = u16::from_be_bytes([jpeg[i], jpeg[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > jpeg.len() {
                return false;
            }
            if matches!(marker, 0xC0..=0xC3) && seg_len >= 7 {
                jpeg[i + 3..i + 5].copy_from_slice(&height.to_be_bytes());
                jpeg[i + 5..i + 7].copy_from_slice(&width.to_be_bytes());
                return true;
            }
            i += seg_len;
        }
        false
    }

    #[test]
    fn jpeg_heic_gif_only_pasteboards_decode_to_png() {
        let Some(pb) = test_pasteboard::unique() else { return };
        let png = png_2x3();

        let jpeg = encode_with_imageio(&png, "public.jpeg", None).expect("encode JPEG");
        pb.clearContents();
        assert!(pb.setData_forType(Some(&NSData::with_bytes(&jpeg)), &NSString::from_str("public.jpeg")));
        assert!(available_formats(&pb).iter().any(|t| t == MIME_PNG));
        let pasted_jpeg = read_image(&pb).expect("JPEG-only pasteboard decodes");
        assert_eq!(pasted_jpeg.size(), (2, 3));
        assert!(pasted_jpeg.png().starts_with(b"\x89PNG"));
        assert_eq!(read(&pb, true).unwrap().image().map(ClipboardImage::size), Some((2, 3)));
        assert!(read_format(&pb, MIME_PNG).is_some_and(|b| b.starts_with(b"\x89PNG")));

        let gif = encode_with_imageio(&png, "com.compuserve.gif", None).expect("encode GIF");
        pb.clearContents();
        assert!(pb.setData_forType(Some(&NSData::with_bytes(&gif)), &NSString::from_str("com.compuserve.gif")));
        assert!(available_formats(&pb).iter().any(|t| t == MIME_PNG));
        let pasted_gif = read_image(&pb).expect("GIF-only pasteboard decodes");
        assert_eq!(pasted_gif.size(), (2, 3));

        if let Some(heic) = encode_with_imageio(&png, "public.heic", None) {
            pb.clearContents();
            assert!(pb.setData_forType(Some(&NSData::with_bytes(&heic)), &NSString::from_str("public.heic")));
            assert!(available_formats(&pb).iter().any(|t| t == MIME_PNG));
            let pasted_heic = read_image(&pb).expect("HEIC-only pasteboard decodes");
            assert_eq!(pasted_heic.size(), (2, 3));
        }

        // PNG takes priority over JPEG when both are offered, passing through untouched.
        pb.clearContents();
        // SAFETY: `pb` is a live `NSPasteboard` and `NSPasteboardTypePNG` is an immutable AppKit static.
        unsafe {
            assert!(pb.setData_forType(Some(&NSData::with_bytes(&png)), NSPasteboardTypePNG));
        }
        assert!(pb.setData_forType(Some(&NSData::with_bytes(&jpeg)), &NSString::from_str("public.jpeg")));
        let preferred = read_image(&pb).expect("PNG preferred");
        assert_eq!(preferred.png(), png.as_slice());
    }

    #[test]
    fn exif_orientation_rotates_jpeg_and_tiff_upright() {
        let Some(pb) = test_pasteboard::unique() else { return };
        let src = png_16x8_red_left_blue_right();

        let jpeg_rot6 = encode_with_imageio(&src, "public.jpeg", Some(6)).expect("encode EXIF-6 JPEG");
        assert_eq!(image_source_primary(&jpeg_rot6).map(|(_, _, sz)| sz), Some((16, 8)));
        pb.clearContents();
        assert!(pb.setData_forType(Some(&NSData::with_bytes(&jpeg_rot6)), &NSString::from_str("public.jpeg")));
        let upright_jpeg = read_image(&pb).expect("rotated JPEG decodes");
        assert_eq!(upright_jpeg.size(), (8, 16), "EXIF orientation 6 swaps width and height");
        let decoded_jpeg = rune_image::png_rgba8(upright_jpeg.png()).expect("decode upright JPEG PNG");
        let top = decoded_jpeg.get_pixel(4, 4).0;
        let bottom = decoded_jpeg.get_pixel(4, 12).0;
        assert!(top[0] > 200 && top[2] < 50, "top half should be red after 90° CW rotation, got {top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 50, "bottom half should be blue after 90° CW rotation, got {bottom:?}");

        let tiff_rot6 = encode_with_imageio(&src, "public.tiff", Some(6)).expect("encode EXIF-6 TIFF");
        assert_eq!(image_source_primary(&tiff_rot6).map(|(_, _, sz)| sz), Some((16, 8)));
        pb.clearContents();
        // SAFETY: `pb` is a live `NSPasteboard` and `NSPasteboardTypeTIFF` is an immutable AppKit static.
        unsafe {
            assert!(pb.setData_forType(Some(&NSData::with_bytes(&tiff_rot6)), NSPasteboardTypeTIFF));
        }
        let upright_tiff = read_image(&pb).expect("rotated TIFF decodes");
        assert_eq!(upright_tiff.size(), (8, 16), "TIFF orientation 6 swaps width and height");
        let decoded_tiff = rune_image::png_rgba8(upright_tiff.png()).expect("decode upright TIFF PNG");
        assert_eq!(decoded_tiff.get_pixel(4, 4).0, [255, 0, 0, 255]);
        assert_eq!(decoded_tiff.get_pixel(4, 12).0, [0, 0, 255, 255]);
        assert_eq!(tiff_to_png(&tiff_rot6).map(|i| i.size()), Some((8, 16)));
    }

    #[test]
    fn oversized_headers_and_invalid_bytes_are_rejected_before_decode() {
        let Some(pb) = test_pasteboard::unique() else { return };

        // Patch a valid JPEG's SOF header to 9000×9000 (81 MP > 64 MP, within ImageIO's 65500-px JPEG cap).
        let mut jpeg_bomb = encode_with_imageio(&png_2x3(), "public.jpeg", None).expect("encode JPEG");
        assert!(patch_jpeg_sof_dimensions(&mut jpeg_bomb, 9000, 9000));
        assert_eq!(image_source_primary(&jpeg_bomb).map(|(_, _, sz)| sz), Some((9000, 9000)));
        assert!(image_to_png(&jpeg_bomb, MAX_IMAGE_BYTES).is_none());
        pb.clearContents();
        assert!(pb.setData_forType(Some(&NSData::with_bytes(&jpeg_bomb)), &NSString::from_str("public.jpeg")));
        assert!(read_image(&pb).is_none());

        // A valid little-endian TIFF header claiming 100000×100000 pixels (10 GP > 64 MP).
        let mut tiff_100k = Vec::from(&b"II\x2a\x00\x08\x00\x00\x00\x02\x00"[..]);
        let dim = 100_000u32.to_le_bytes();
        tiff_100k.extend_from_slice(&[0x00, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, dim[0], dim[1], dim[2], dim[3]]);
        tiff_100k.extend_from_slice(&[0x01, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, dim[0], dim[1], dim[2], dim[3]]);
        tiff_100k.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        assert!(tiff_to_png(&tiff_100k).is_none());

        // Invalid bytes on any image UTI return None safely.
        for uti in ["public.jpeg", "public.heic", "com.compuserve.gif", "public.tiff"] {
            assert!(image_to_png(b"not an image", MAX_IMAGE_BYTES).is_none());
            pb.clearContents();
            assert!(pb.setData_forType(Some(&NSData::with_bytes(b"not an image")), &NSString::from_str(uti)));
            assert!(read_image(&pb).is_none(), "corrupt {uti} returns None");
        }
    }

    #[test]
    fn read_all_preserves_offered_types_for_custom_and_undecoded_pasteboards() {
        let Some(pb) = test_pasteboard::unique() else { return };
        let custom_uti = "com.example.rune-offered-only";
        let offer = ClipboardOffer::new().mime(custom_uti, b"payload".to_vec());
        write_offer(&pb, &offer).unwrap();
        assert!(read(&pb, false).is_none(), "all=false omits custom-only pasteboard");
        let custom_only = read(&pb, true).expect("all=true preserves offered_types for custom-only pasteboard");
        assert!(custom_only.is_empty());
        assert!(!custom_only.has_plain());
        assert!(custom_only.offered_types().iter().any(|t| t == custom_uti));
        assert_eq!(custom_only.offered_types(), available_formats(&pb).as_slice());
        assert!(custom_only.text_forms().is_none());
        assert_eq!(read_format(&pb, custom_uti).as_deref(), Some(b"payload".as_slice()));

        let undecoded_png = ClipboardOffer::new().mime(MIME_PNG, b"not-a-png".to_vec());
        write_offer(&pb, &undecoded_png).unwrap();
        assert!(read(&pb, false).is_none(), "all=false omits undecoded image pasteboard");
        let bad_png = read(&pb, true).expect("all=true preserves offered_types when PNG decode fails");
        assert!(bad_png.image().is_none());
        assert!(bad_png.is_empty());
        assert!(!bad_png.has_plain());
        assert!(bad_png.offered_types().iter().any(|t| t == MIME_PNG));

        pb.clearContents();
        assert!(read(&pb, true).is_none(), "cleared pasteboard returns None");
    }
}
