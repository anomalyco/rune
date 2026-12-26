//! The macOS pasteboard's rich forms. Every form is written after one `clearContents`, so the
//! change count moves once; RTF from apps that offer nothing richer (TextEdit, Notes, Pages)
//! is converted to HTML. Runs on the clipboard worker: AppKit's RTF reader and HTML writer
//! don't need the main thread (its HTML *reader* does, and isn't used). JPEG, HEIC, GIF and
//! TIFF images are decoded to upright PNG there too, through ImageIO, and a copied PNG to
//! TIFF through `NSBitmapImageRep`.

#![allow(unsafe_code)]

mod imageio;
#[cfg(test)]
mod tests;
mod uti;

pub use imageio::tiff_to_png;

use std::path::{Path, PathBuf};
use std::ptr;

use rune_core::zeroize::Zeroizing;
use rune_objc::app_kit::{
    NSCharacterEncodingDocumentAttribute, NSDocumentTypeDocumentAttribute, NSHTMLTextDocumentType,
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeHTML,
    NSPasteboardTypePNG, NSPasteboardTypeRTF, NSPasteboardTypeString, NSPasteboardTypeTIFF,
    NSPasteboardTypeURL,
};
use rune_objc::foundation::{
    NSArray, NSAttributedString, NSData, NSDictionary, NSNumber, NSURL, NSUTF8StringEncoding,
};
use rune_objc::{
    AnyObject, BOOL, NSRange, NSString, Retained, autoreleasepool, class, from_objc_bool, msg_send,
};

use self::imageio::{png_to_tiff, read_image};
use super::html::{MAX_RICH_BYTES, declare_utf8};
use super::mime::{UTI_URL_NAME, charset, media_type};
use super::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN,
    MIME_TEXT_UTF8, MIME_URI_LIST, normalize_offered_types, parse_uri_list_paths,
    uri_list_from_paths,
};
use super::uri_list;
use super::{ClipboardContent, ReadForms};

/// Refuse to hand AppKit's RTF parser multi-megabyte blobs (e.g. embedded images).
const MAX_RTF_CONVERT_BYTES: usize = 1024 * 1024;

/// Retains an immutable AppKit or Foundation `NSString * const` static into an owned [`NSString`].
///
/// # Safety
///
/// `raw` must be a valid, non-null `NSString *` constant (such as `NSPasteboardTypeString`).
pub(crate) unsafe fn static_nsstring(raw: *const AnyObject) -> NSString {
    // SAFETY: caller guarantees `raw` is a valid, non-null immutable `NSString *` static.
    unsafe { NSString::retain_ptr(raw) }.expect("Apple NSString static was NULL")
}

/// Returns the `NSPasteboardItem` elements currently on `pb`, verified with `isKindOfClass:`.
pub(crate) fn array_pasteboard_items(pb: &NSPasteboard) -> Vec<Retained<NSPasteboardItem>> {
    let Some(items) = pb.pasteboard_items() else {
        return Vec::new();
    };
    let cls = class!(NSPasteboardItem);
    items
        .to_vec()
        .into_iter()
        .filter_map(|obj| {
            // SAFETY: `obj` is a live element of `pasteboardItems` and `cls` is `NSPasteboardItem`.
            let ok: BOOL = unsafe { msg_send![&obj, isKindOfClass: ptr::from_ref(cls)] };
            from_objc_bool(ok).then(|| {
                // SAFETY: verified `isKindOfClass: NSPasteboardItem` above.
                unsafe { obj.cast::<NSPasteboardItem>() }
            })
        })
        .collect()
}

fn array_nsstrings(arr: &NSArray) -> Vec<NSString> {
    let cls = class!(NSString);
    arr.to_vec()
        .into_iter()
        .filter_map(|obj| {
            // SAFETY: `obj` is a live element of `arr` and `cls` is `NSString`.
            let ok: BOOL = unsafe { msg_send![&obj, isKindOfClass: ptr::from_ref(cls)] };
            if !from_objc_bool(ok) {
                return None;
            }
            // SAFETY: verified `isKindOfClass: NSString` above; `into_raw` transfers `+1` ownership.
            unsafe { NSString::from_retained_ptr(obj.into_raw()) }
        })
        .collect()
}

fn file_url_string(path: &Path) -> Option<NSString> {
    path.to_str()
        .and_then(|p| NSURL::file_url_with_path(&NSString::from_str(p)))
        .and_then(|url| url.absolute_string())
}

/// Validates a non-file URL through [`uri_list::sanitize_url`] and Foundation's
/// `NSURL::URLWithString:` (percent-encoding non-ASCII UTF-8 bytes if needed), returning its
/// canonical string for `NSPasteboardTypeURL` (`public.url`) without crashing on invalid strings.
pub(crate) fn validated_web_url_string(url: &str) -> Option<NSString> {
    let clean = uri_list::sanitize_url(url)?;
    let direct = NSString::from_str(clean);
    let ns_url = NSURL::with_string(&direct).or_else(|| {
        match uri_list::percent_encode_non_ascii(clean) {
            std::borrow::Cow::Borrowed(_) => None,
            std::borrow::Cow::Owned(enc) => NSURL::with_string(&NSString::from_str(&enc)),
        }
    })?;
    if ns_url.is_file_url() {
        return None;
    }
    ns_url.absolute_string()
}

fn set_pb_str(
    item: &NSPasteboardItem,
    text: &str,
    ty: &NSString,
    form: &str,
) -> Result<(), String> {
    if !item.set_string_for_type(&NSString::from_str(text), ty) {
        return Err(format!("the pasteboard refused {form}"));
    }
    Ok(())
}

fn set_pb_data(
    item: &NSPasteboardItem,
    bytes: &[u8],
    ty: &NSString,
    form: &str,
) -> Result<(), String> {
    if !item.set_data_for_type(&NSData::with_bytes(bytes), ty) {
        return Err(format!("the pasteboard refused {form}"));
    }
    Ok(())
}

fn write_custom_format(item: &NSPasteboardItem, mime: &str, bytes: &[u8]) -> bool {
    let Some(pb_type) = uti::custom_format_to_uti(mime) else {
        return false;
    };
    item.set_data_for_type(&NSData::with_bytes(bytes), &pb_type)
}

fn commit_items(
    pb: &NSPasteboard,
    items: Vec<Retained<NSPasteboardItem>>,
    form: &str,
) -> Result<(), String> {
    pb.clear_contents();
    let ptrs: Vec<*const AnyObject> = items.iter().map(|i| i.as_objc_ptr().cast_const()).collect();
    // SAFETY: every pointer in `ptrs` is a live `NSPasteboardItem` (conforming to
    // `NSPasteboardWriting`) kept alive by `items` until retained by `objects`.
    let ok = unsafe {
        let objects = NSArray::from_ptrs(&ptrs);
        pb.write_objects(&objects)
    };
    if !ok {
        pb.clear_contents();
        return Err(format!("the pasteboard refused {form}"));
    }
    Ok(())
}

/// Community `NSPasteboard` markers (`http://nspasteboard.org/`) instructing clipboard history
/// managers to omit secret copies.
const CONCEALED_PASTEBOARD_TYPES: [&str; 3] = [
    "org.nspasteboard.ConcealedType",
    "org.nspasteboard.TransientType",
    "org.nspasteboard.AutoGeneratedType",
];

fn attach_concealed_markers(item: &NSPasteboardItem) -> Result<(), String> {
    let empty = NSString::from_str("");
    for marker in CONCEALED_PASTEBOARD_TYPES {
        let ty = NSString::from_str(marker);
        if !item.set_string_for_type(&empty, &ty) {
            return Err(format!("the pasteboard refused {marker}"));
        }
    }
    Ok(())
}

/// Replaces the pasteboard's contents with plain UTF-8 text (`NSPasteboardTypeString`).
///
/// When `concealed` is true (secret copies), attaches `org.nspasteboard.{ConcealedType,
/// TransientType,AutoGeneratedType}` markers on the same item in one `clearContents` transaction.
/// Fails closed (clearing the pasteboard) if any secret marker or the write is rejected.
pub(super) fn write_text(pb: &NSPasteboard, text: &str, concealed: bool) -> Result<(), String> {
    autoreleasepool(|| {
        let item = NSPasteboardItem::new();
        // SAFETY: `NSPasteboardTypeString` is an immutable AppKit `NSString *` static.
        let ty_string = unsafe { static_nsstring(NSPasteboardTypeString) };
        set_pb_str(&item, text, &ty_string, "the text")?;
        if concealed && let Err(err) = attach_concealed_markers(&item) {
            pb.clear_contents();
            return Err(err);
        }
        commit_items(pb, vec![item], "the text")
    })
}

/// Reads plain UTF-8 text (`NSPasteboardTypeString`) from the first pasteboard item carrying it,
/// avoiding `NSPasteboard::stringForType`'s multi-item concatenation.
pub(super) fn read_text(pb: &NSPasteboard) -> Option<Zeroizing<String>> {
    autoreleasepool(|| {
        // SAFETY: `NSPasteboardTypeString` is an immutable AppKit `NSString *` static.
        let ty_string = unsafe { static_nsstring(NSPasteboardTypeString) };
        for item in array_pasteboard_items(pb) {
            if let Some(s) = item.string_for_type(&ty_string) {
                return Some(Zeroizing::new(s.to_string()));
            }
        }
        None
    })
}

/// Empties `pb` via `clearContents`.
pub(super) fn clear(pb: &NSPasteboard) {
    autoreleasepool(|| {
        pb.clear_contents();
    });
}

/// Replaces the pasteboard's contents with every form `content` carries. The first pasteboard
/// item holds the text (unless it's empty and another form isn't), HTML, RTF and the image as
/// PNG and TIFF (for apps that take only TIFF); each file is an item of its own with its file
/// URL, as Finder writes a copy of several files, so a file manager pastes them all.
pub(super) fn write(pb: &NSPasteboard, content: &ClipboardContent) -> Result<(), String> {
    autoreleasepool(|| {
        // SAFETY: every `NSPasteboardType*` is an immutable AppKit `NSString *` static.
        let (ty_string, ty_html, ty_rtf, ty_png, ty_tiff, ty_file_url, ty_url) = unsafe {
            (
                static_nsstring(NSPasteboardTypeString),
                static_nsstring(NSPasteboardTypeHTML),
                static_nsstring(NSPasteboardTypeRTF),
                static_nsstring(NSPasteboardTypePNG),
                static_nsstring(NSPasteboardTypeTIFF),
                static_nsstring(NSPasteboardTypeFileURL),
                static_nsstring(NSPasteboardTypeURL),
            )
        };
        let items: Vec<Retained<NSPasteboardItem>> = (0..content.files().len().max(1))
            .map(|_| NSPasteboardItem::new())
            .collect();
        let first = &items[0];
        let mut wrote_any = false;
        let mut first_err: Option<String> = None;
        let mut record_err = |err: String| {
            if first_err.is_none() {
                first_err = Some(err);
            }
        };
        let text = content.text();
        let plain_fallback = if !text.is_empty() {
            Some(text)
        } else {
            content.url()
        };
        if let Some(plain) = plain_fallback {
            match set_pb_str(first, plain, &ty_string, "the text") {
                Ok(()) => wrote_any = true,
                Err(err) => record_err(err),
            }
        } else if !content.is_rich() {
            match set_pb_str(first, "", &ty_string, "the text") {
                Ok(()) => wrote_any = true,
                Err(err) => record_err(err),
            }
        }
        if let Some(html) = content.html() {
            match set_pb_str(first, &declare_utf8(html), &ty_html, "the HTML") {
                Ok(()) => wrote_any = true,
                Err(err) => record_err(err),
            }
        }
        if let Some(rtf) = content.rtf() {
            match set_pb_data(first, rtf.as_bytes(), &ty_rtf, "the RTF") {
                Ok(()) => wrote_any = true,
                Err(err) => record_err(err),
            }
        }
        if let Some(image) = content.image() {
            match png_to_tiff(image.png()) {
                Some(tiff) => {
                    let png_ok =
                        first.set_data_for_type(&NSData::with_bytes(image.png()), &ty_png);
                    let tiff_ok = first.set_data_for_type(&tiff, &ty_tiff);
                    if png_ok || tiff_ok {
                        wrote_any = true;
                    } else {
                        record_err("the pasteboard refused the image".into());
                    }
                }
                None => record_err("the image didn't convert to TIFF".into()),
            }
        }
        for (item, path) in items.iter().zip(content.files()) {
            if file_url_string(path).is_some_and(|url| item.set_string_for_type(&url, &ty_file_url))
            {
                wrote_any = true;
            } else {
                record_err("the pasteboard refused the file".into());
            }
        }
        if content.files().is_empty()
            && let Some(url) = content.url()
            && let Some(ns_url) = validated_web_url_string(url)
        {
            if first.set_string_for_type(&ns_url, &ty_url) {
                wrote_any = true;
                if let Some(title) = content.url_title() {
                    let url_name = NSString::from_str(UTI_URL_NAME);
                    first.set_string_for_type(&NSString::from_str(title), &url_name);
                }
            } else {
                record_err("the pasteboard refused the URL".into());
            }
        }
        for (mime, bytes) in content.custom_types() {
            if write_custom_format(first, mime, bytes) {
                wrote_any = true;
            } else {
                record_err(format!("the pasteboard refused {mime}"));
            }
        }
        if !wrote_any {
            return Err(first_err
                .unwrap_or_else(|| "clipboard content contained no writable formats".into()));
        }
        commit_items(pb, items, "the content")
    })
}

#[cfg(test)]
pub(super) fn write_offer(pb: &NSPasteboard, offer: &ClipboardOffer) -> Result<(), String> {
    write_offer_secret(pb, offer, false)
}

/// Replaces the pasteboard's contents with every MIME form in `offer` in one `clearContents`
/// transaction. Standard MIME types map onto AppKit's UTI pasteboard types; reverse-DNS Apple
/// UTIs pass through verbatim and custom MIME types map to registered or dynamic (`dyn.*`) UTIs.
/// Unmappable or refused custom formats are skipped while other formats succeed, failing only
/// when zero writable formats succeed. Attaches concealed pasteboard-manager markers and fails
/// closed when `secret` is true.
pub(super) fn write_offer_secret(
    pb: &NSPasteboard,
    offer: &ClipboardOffer,
    secret: bool,
) -> Result<(), String> {
    autoreleasepool(|| {
        // SAFETY: every `NSPasteboardType*` is an immutable AppKit `NSString *` static.
        let (ty_string, ty_html, ty_rtf, ty_png, ty_tiff, ty_file_url, ty_url) = unsafe {
            (
                static_nsstring(NSPasteboardTypeString),
                static_nsstring(NSPasteboardTypeHTML),
                static_nsstring(NSPasteboardTypeRTF),
                static_nsstring(NSPasteboardTypePNG),
                static_nsstring(NSPasteboardTypeTIFF),
                static_nsstring(NSPasteboardTypeFileURL),
                static_nsstring(NSPasteboardTypeURL),
            )
        };
        let file_paths = offer
            .resolve(MIME_URI_LIST)
            .map(|b| parse_uri_list_paths(&b))
            .unwrap_or_default();
        let items: Vec<Retained<NSPasteboardItem>> = (0..file_paths.len().max(1))
            .map(|_| NSPasteboardItem::new())
            .collect();
        let first = &items[0];
        let mut wrote_text = false;
        let mut wrote_any = false;
        let mut first_err: Option<String> = None;
        let mut record_err = |err: String| {
            if first_err.is_none() {
                first_err = Some(err);
            }
        };
        let mut fallback_url: Option<String> = None;
        for mime in offer.formats() {
            let Some(bytes) = offer.resolve(mime) else {
                continue;
            };
            let base = media_type(mime);
            let utf8_plain = base.eq_ignore_ascii_case(MIME_TEXT_PLAIN)
                && charset(mime).is_none_or(|cs| cs.eq_ignore_ascii_case("utf-8"));
            if utf8_plain {
                if !wrote_text {
                    match std::str::from_utf8(&bytes) {
                        Ok(text) => match set_pb_str(first, text, &ty_string, "text") {
                            Ok(()) => {
                                wrote_text = true;
                                wrote_any = true;
                            }
                            Err(err) => record_err(err),
                        },
                        Err(_) => record_err("the text was not valid UTF-8".into()),
                    }
                }
            } else if base.eq_ignore_ascii_case(MIME_HTML) {
                match std::str::from_utf8(&bytes) {
                    Ok(html) => match set_pb_str(first, &declare_utf8(html), &ty_html, "HTML") {
                        Ok(()) => wrote_any = true,
                        Err(err) => record_err(err),
                    },
                    Err(_) => record_err("the HTML was not valid UTF-8".into()),
                }
            } else if base.eq_ignore_ascii_case(MIME_RTF)
                || base.eq_ignore_ascii_case("application/rtf")
            {
                match set_pb_data(first, &bytes, &ty_rtf, "RTF") {
                    Ok(()) => wrote_any = true,
                    Err(err) => record_err(err),
                }
            } else if base.eq_ignore_ascii_case(MIME_PNG) {
                let png_ok = first.set_data_for_type(&NSData::with_bytes(&bytes), &ty_png);
                let tiff_ok = png_to_tiff(&bytes)
                    .is_some_and(|tiff| first.set_data_for_type(&tiff, &ty_tiff));
                if png_ok || tiff_ok {
                    wrote_any = true;
                } else {
                    record_err("the pasteboard refused PNG".into());
                }
            } else if base.eq_ignore_ascii_case(MIME_URI_LIST) {
                if !file_paths.is_empty() {
                    for (item, path) in items.iter().zip(&file_paths) {
                        if file_url_string(path)
                            .is_some_and(|url| item.set_string_for_type(&url, &ty_file_url))
                        {
                            wrote_any = true;
                        } else {
                            record_err("the pasteboard refused the file".into());
                        }
                    }
                } else if let Some(url) = uri_list::parse_first_url(&bytes)
                    && let Some(ns_url) = validated_web_url_string(&url)
                {
                    if first.set_string_for_type(&ns_url, &ty_url) {
                        wrote_any = true;
                        if let Some(title) = offer.url_title() {
                            let url_name = NSString::from_str(UTI_URL_NAME);
                            first.set_string_for_type(&NSString::from_str(title), &url_name);
                        }
                        fallback_url = Some(url);
                    } else {
                        record_err("the pasteboard refused the URL".into());
                    }
                }
            } else if write_custom_format(first, mime, &bytes) {
                wrote_any = true;
            } else {
                record_err(format!("the pasteboard refused {mime}"));
            }
        }
        if !wrote_text
            && let Some(url) = &fallback_url
            && let Err(err) = set_pb_str(first, url, &ty_string, "text")
        {
            record_err(err);
        }
        if !wrote_any {
            return Err(first_err
                .unwrap_or_else(|| "clipboard offer contained no writable formats".into()));
        }
        if secret && let Err(err) = attach_concealed_markers(first) {
            pb.clear_contents();
            return Err(err);
        }
        commit_items(pb, items, "content")
    })
}

/// Lists all pasteboard types currently offered on `pb`, mapping standard AppKit UTIs and
/// MIME-tagged UTIs (including `dyn.*`) to canonical MIME names while passing reverse-DNS UTIs
/// without a MIME tag through unchanged.
pub(super) fn available_formats(pb: &NSPasteboard) -> Vec<String> {
    autoreleasepool(|| {
        let Some(types) = pb.types() else {
            return Vec::new();
        };
        normalize_offered_types(
            array_nsstrings(&types)
                .into_iter()
                .map(|ty| uti::uti_to_mime(&ty.to_string())),
        )
    })
}

/// Reads raw bytes for `mime` from `pb`, supporting direct UTI lookup, standard mapped UTIs,
/// custom MIME-to-UTI lookup, and scanning `pb.types()` for external `dyn.*` UTIs with a
/// different supertype.
pub(super) fn read_format(pb: &NSPasteboard, mime: &str) -> Option<Vec<u8>> {
    autoreleasepool(|| {
        let pb_type = NSString::from_str(mime);
        if let Some(data) = pb
            .data_for_type(&pb_type)
            .filter(|d| d.len() <= MAX_FORMAT_BYTES)
        {
            return Some(data.to_vec());
        }
        // SAFETY: `NSPasteboardType{String,HTML,RTF}` are immutable AppKit `NSString *` statics.
        let (ty_string, ty_html, ty_rtf) = unsafe {
            (
                static_nsstring(NSPasteboardTypeString),
                static_nsstring(NSPasteboardTypeHTML),
                static_nsstring(NSPasteboardTypeRTF),
            )
        };
        if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8) || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN) {
            if let Some(s) = pb.string_for_type(&ty_string) {
                return Some(s.to_string().into_bytes());
            }
        } else if mime.eq_ignore_ascii_case(MIME_HTML) {
            if let Some(s) = pb.string_for_type(&ty_html) {
                return Some(s.to_string().into_bytes());
            }
        } else if mime.eq_ignore_ascii_case(MIME_RTF)
            || mime.eq_ignore_ascii_case("application/rtf")
        {
            if let Some(d) = pb
                .data_for_type(&ty_rtf)
                .filter(|d| d.len() <= MAX_FORMAT_BYTES)
            {
                return Some(d.to_vec());
            }
        } else if mime.eq_ignore_ascii_case(MIME_PNG) {
            if let Some(img) = read_image(pb) {
                return Some(img.png().to_vec());
            }
        } else if mime.eq_ignore_ascii_case(MIME_URI_LIST) {
            let paths = read_files(pb);
            if !paths.is_empty() {
                return Some(uri_list_from_paths(&paths));
            }
            if let (Some(url), _) = read_url(pb)
                && let Some(encoded) = uri_list::encode_url(&url)
            {
                return Some(encoded);
            }
        }
        if uti::is_non_utf8_text_plain(mime) {
            return None;
        }
        if let Some(uti_type) = uti::custom_format_to_uti(mime)
            && let Some(data) = pb
                .data_for_type(&uti_type)
                .filter(|d| d.len() <= MAX_FORMAT_BYTES)
        {
            return Some(data.to_vec());
        }
        if mime.contains('/')
            && let Some(types) = pb.types()
        {
            let target = media_type(mime);
            if !target.is_empty() {
                for ty in array_nsstrings(&types) {
                    if uti::uti_preferred_mime(&ty.to_string()).is_some_and(|m| {
                        !uti::is_non_utf8_text_plain(&m)
                            && media_type(&m).eq_ignore_ascii_case(target)
                    }) && let Some(data) = pb
                        .data_for_type(&ty)
                        .filter(|d| d.len() <= MAX_FORMAT_BYTES)
                    {
                        return Some(data.to_vec());
                    }
                }
            }
        }
        None
    })
}

/// Plain text, HTML and RTF, with HTML made from the RTF when the pasteboard has no HTML, and
/// with `all`, the pasteboard's image (PNG as is, or JPEG, HEIC, GIF or TIFF decoded to upright
/// PNG through ImageIO), its file URLs, and any non-file URL (`public.url`) too.
pub(super) fn read(pb: &NSPasteboard, all: bool) -> Option<ClipboardContent> {
    autoreleasepool(|| {
        // SAFETY: `NSPasteboardType{String,HTML,RTF}` are immutable AppKit `NSString *` statics.
        let (ty_string, ty_html, ty_rtf) = unsafe {
            (
                static_nsstring(NSPasteboardTypeString),
                static_nsstring(NSPasteboardTypeHTML),
                static_nsstring(NSPasteboardTypeRTF),
            )
        };
        let text = pb
            .string_for_type(&ty_string)
            .map(|s| Zeroizing::new(s.to_string()));
        let html = pb
            .string_for_type(&ty_html)
            .map(|s| s.to_string())
            .filter(|h| !h.is_empty() && h.len() <= MAX_RICH_BYTES);
        let rtf = pb
            .data_for_type(&ty_rtf)
            .filter(|d| !d.is_empty() && d.len() <= MAX_RICH_BYTES)
            .map(|d| Zeroizing::new(d.to_vec()));
        let image = if all { read_image(pb) } else { None };
        let files = if all { read_files(pb) } else { Vec::new() };
        let (url, url_title) = if all && files.is_empty() {
            read_url(pb)
        } else {
            (None, None)
        };
        let html = html.or_else(|| rtf.as_deref().and_then(|rtf| rtf_to_html(rtf)));
        ClipboardContent::from_read_forms(ReadForms {
            text,
            html,
            rtf: rtf.map(|rtf| String::from_utf8_lossy(&rtf).into_owned()),
            image,
            files,
            url,
            url_title,
            offered_types: if all {
                available_formats(pb)
            } else {
                Vec::new()
            },
            ..ReadForms::default()
        })
    })
}

/// The path of each pasteboard item's file URL, in order.
fn read_files(pb: &NSPasteboard) -> Vec<PathBuf> {
    // SAFETY: `NSPasteboardTypeFileURL` is an immutable AppKit `NSString *` static.
    let ty_file_url = unsafe { static_nsstring(NSPasteboardTypeFileURL) };
    array_pasteboard_items(pb)
        .into_iter()
        .filter_map(|item| {
            item.string_for_type(&ty_file_url)
                .and_then(|url| file_path(&url))
        })
        .collect()
}

/// Reads a non-file URL (`public.url`) and optional display title (`public.url-name`) from `pb`.
/// Local `file://` URLs written beside file copies are ignored.
fn read_url(pb: &NSPasteboard) -> (Option<String>, Option<String>) {
    // SAFETY: `NSPasteboardTypeURL` is an immutable AppKit `NSString *` static.
    let ty_url = unsafe { static_nsstring(NSPasteboardTypeURL) };
    let Some(raw) = pb.string_for_type(&ty_url) else {
        return (None, None);
    };
    let text = raw.to_string();
    let Some(clean) = uri_list::sanitize_url(&text) else {
        return (None, None);
    };
    let url = clean.to_owned();
    let url_name = NSString::from_str(UTI_URL_NAME);
    let title = pb
        .string_for_type(&url_name)
        .and_then(|s| uri_list::sanitize_url_title(&s.to_string()));
    (Some(url), title)
}

/// A UTF-8 HTML document for RTF, through `NSAttributedString`.
pub(super) fn rtf_to_html(rtf: &[u8]) -> Option<String> {
    if rtf.is_empty() || rtf.len() > MAX_RTF_CONVERT_BYTES {
        return None;
    }
    autoreleasepool(|| {
        let string = NSAttributedString::with_rtf(&NSData::with_bytes(rtf))?;
        let utf8 = NSNumber::new_usize(NSUTF8StringEncoding);
        // SAFETY: `NSDocumentTypeDocumentAttribute`, `NSCharacterEncodingDocumentAttribute`, and
        // `NSHTMLTextDocumentType` are immutable AppKit `NSString *` statics; `utf8` is a live
        // `NSNumber` (`NSUTF8StringEncoding`); and `0..string.length()` is in bounds.
        let data = unsafe {
            let attributes = NSDictionary::from_pairs(
                &[
                    NSDocumentTypeDocumentAttribute,
                    NSCharacterEncodingDocumentAttribute,
                ],
                &[NSHTMLTextDocumentType, utf8.as_objc_ptr().cast_const()],
            );
            string
                .data_from_range(NSRange::new(0, string.length()), &attributes)
                .ok()?
        };
        if data.len() > MAX_RICH_BYTES {
            return None;
        }
        String::from_utf8(data.to_vec()).ok()
    })
}

/// The path of a `file://` URL, resolving the file-reference form (`file:///.file/id=…`).
pub fn file_path(url: &NSString) -> Option<PathBuf> {
    let url = NSURL::with_string(url)?;
    let url = url.file_path_url()?;
    Some(PathBuf::from(url.path()?.to_string()))
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) mod test_pasteboard {
    use rune_objc::app_kit::{NSPasteboard, NSPasteboardItem};
    use rune_objc::foundation::NSArray;
    use rune_objc::{NSString, Retained, autoreleasepool, class, msg_send};

    /// A private named pasteboard, released globally when dropped.
    pub(crate) struct Board(Retained<NSPasteboard>);

    impl Drop for Board {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a private named pasteboard created via `pasteboardWithName:` and released once on drop.
            unsafe {
                let (): () = msg_send![&self.0, releaseGlobally];
            }
        }
    }

    impl std::ops::Deref for Board {
        type Target = NSPasteboard;
        fn deref(&self) -> &NSPasteboard {
            &self.0
        }
    }

    fn create() -> Option<Board> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = NSString::from_str(&format!("dev.rune.test.{}.{n}", std::process::id()));
        autoreleasepool(|| {
            // SAFETY: `+[NSPasteboard pasteboardWithName:]` takes an `NSString *` and returns an
            // unowned/autoreleased or nil `NSPasteboard *`; the private pasteboard is released
            // once in `Board::drop`.
            let raw: *mut NSPasteboard =
                unsafe { msg_send![class!(NSPasteboard), pasteboardWithName: name.as_objc_ptr()] };
            // SAFETY: `raw` is null or a valid `NSPasteboard` instance; retain before pool drains.
            unsafe { Retained::retain_raw(raw) }.map(Board)
        })
    }

    pub(crate) fn available() -> bool {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            let probe = std::panic::catch_unwind(|| {
                autoreleasepool(|| {
                    let Some(pb) = create() else {
                        return false;
                    };
                    pb.clear_contents();
                    let item = NSPasteboardItem::new();
                    let kind = NSString::from_str("public.utf8-plain-text");
                    if !item.set_string_for_type(&NSString::from_str("probe"), &kind) {
                        return false;
                    }
                    // SAFETY: `item` is a live `NSPasteboardItem` conforming to `NSPasteboardWriting`.
                    let wrote = unsafe {
                        let objects = NSArray::from_ptrs(&[item.as_objc_ptr().cast_const()]);
                        pb.write_objects(&objects)
                    };
                    wrote
                        && pb
                            .string_for_type(&kind)
                            .is_some_and(|s| s.to_string() == "probe")
                })
            });
            let ok = probe.unwrap_or(false);
            if !ok {
                eprintln!(
                    "macos: no pasteboard in this session (headless?); skipping pasteboard round-trip tests"
                );
            }
            ok
        })
    }

    pub(crate) fn unique() -> Option<Board> {
        if !available() {
            return None;
        }
        create()
    }
}
