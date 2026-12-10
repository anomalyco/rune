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

pub use imageio::tiff_to_png;

use std::path::{Path, PathBuf};

use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSAttributedStringAppKitDocumentFormats, NSAttributedStringDocumentFormats,
    NSCharacterEncodingDocumentAttribute, NSDocumentTypeDocumentAttribute, NSHTMLTextDocumentType,
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeHTML,
    NSPasteboardTypePNG, NSPasteboardTypeRTF, NSPasteboardTypeString, NSPasteboardTypeTIFF,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSData, NSDictionary, NSNumber, NSRange, NSString, NSURL,
    NSUTF8StringEncoding,
};
use zeroize::Zeroizing;

use self::imageio::{png_to_tiff, read_image};
use super::html::{MAX_RICH_BYTES, declare_utf8};
use super::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN,
    MIME_TEXT_UTF8, MIME_URI_LIST, normalize_offered_types, parse_uri_list_paths,
    uri_list_from_paths,
};
use super::{ClipboardContent, ReadForms};

/// Refuse to hand AppKit's RTF parser multi-megabyte blobs (e.g. embedded images).
const MAX_RTF_CONVERT_BYTES: usize = 1024 * 1024;

fn file_url_string(path: &Path) -> Option<Retained<NSString>> {
    path.to_str()
        .and_then(|p| NSURL::fileURLWithPath(&NSString::from_str(p)).absoluteString())
}

fn set_pb_str(
    item: &NSPasteboardItem,
    text: &str,
    ty: &NSString,
    form: &str,
) -> Result<(), String> {
    if !item.setString_forType(&NSString::from_str(text), ty) {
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
    if !item.setData_forType(&NSData::with_bytes(bytes), ty) {
        return Err(format!("the pasteboard refused {form}"));
    }
    Ok(())
}

fn commit_items(
    pb: &NSPasteboard,
    items: Vec<Retained<NSPasteboardItem>>,
    form: &str,
) -> Result<(), String> {
    pb.clearContents();
    let objects: Vec<_> = items
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    let objects = NSArray::from_retained_slice(&objects);
    if !pb.writeObjects(&objects) {
        return Err(format!("the pasteboard refused {form}"));
    }
    Ok(())
}

/// Replaces the pasteboard's contents with every form `content` carries. The first pasteboard
/// item holds the text (unless it's empty and another form isn't), HTML, RTF and the image as
/// PNG and TIFF (for apps that take only TIFF); each file is an item of its own with its file
/// URL, as Finder writes a copy of several files, so a file manager pastes them all.
pub(super) fn write(pb: &NSPasteboard, content: &ClipboardContent) -> Result<(), String> {
    // SAFETY: `pb` is a live `NSPasteboard`, every Foundation/AppKit argument and static
    // pasteboard type constant is valid, and `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
        let items: Vec<Retained<NSPasteboardItem>> = (0..content.files().len().max(1))
            .map(|_| NSPasteboardItem::new())
            .collect();
        let first = &items[0];
        let text = content.text();
        if !text.is_empty() || !content.is_rich() {
            set_pb_str(first, text, NSPasteboardTypeString, "the text")?;
        }
        if let Some(html) = content.html() {
            set_pb_str(first, &declare_utf8(html), NSPasteboardTypeHTML, "the HTML")?;
        }
        if let Some(rtf) = content.rtf() {
            set_pb_data(first, rtf.as_bytes(), NSPasteboardTypeRTF, "the RTF")?;
        }
        if let Some(image) = content.image() {
            let tiff = png_to_tiff(image.png())
                .ok_or_else(|| "the image didn't convert to TIFF".to_string())?;
            if !first.setData_forType(&NSData::with_bytes(image.png()), NSPasteboardTypePNG)
                || !first.setData_forType(&tiff, NSPasteboardTypeTIFF)
            {
                return Err("the pasteboard refused the image".into());
            }
        }
        for (item, path) in items.iter().zip(content.files()) {
            if !file_url_string(path)
                .is_some_and(|url| item.setString_forType(&url, NSPasteboardTypeFileURL))
            {
                return Err("the pasteboard refused the file".into());
            }
        }
        for (mime, bytes) in content.custom_types() {
            let pb_type = NSString::from_str(mime);
            if !first.setData_forType(&NSData::with_bytes(bytes), &pb_type) {
                return Err(format!("the pasteboard refused the {mime}"));
            }
        }
        commit_items(pb, items, "the content")
    })
}

/// Replaces the pasteboard's contents with every MIME form in `offer` in one `clearContents`
/// transaction. Standard MIME types map onto AppKit's UTI pasteboard types; custom MIME names
/// are stored verbatim as custom `NSPasteboardType` identifiers.
pub(super) fn write_offer(pb: &NSPasteboard, offer: &ClipboardOffer) -> Result<(), String> {
    // SAFETY: `pb` is a live `NSPasteboard`, every Foundation/AppKit argument and static
    // pasteboard type constant is valid, and `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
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
        for mime in offer.formats() {
            let Some(bytes) = offer.resolve(mime) else {
                continue;
            };
            if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8)
                || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN)
            {
                if !wrote_text && let Ok(text) = std::str::from_utf8(&bytes) {
                    set_pb_str(first, text, NSPasteboardTypeString, "text")?;
                    wrote_text = true;
                    wrote_any = true;
                }
            } else if mime.eq_ignore_ascii_case(MIME_HTML) {
                if let Ok(html) = std::str::from_utf8(&bytes) {
                    set_pb_str(first, &declare_utf8(html), NSPasteboardTypeHTML, "HTML")?;
                    wrote_any = true;
                }
            } else if mime.eq_ignore_ascii_case(MIME_RTF)
                || mime.eq_ignore_ascii_case("application/rtf")
            {
                set_pb_data(first, &bytes, NSPasteboardTypeRTF, "RTF")?;
                wrote_any = true;
            } else if mime.eq_ignore_ascii_case(MIME_PNG) {
                set_pb_data(first, &bytes, NSPasteboardTypePNG, "PNG")?;
                if let Some(tiff) = png_to_tiff(&bytes) {
                    let _ = first.setData_forType(&tiff, NSPasteboardTypeTIFF);
                }
                wrote_any = true;
            } else if mime.eq_ignore_ascii_case(MIME_URI_LIST) {
                for (item, path) in items.iter().zip(&file_paths) {
                    if file_url_string(path)
                        .is_some_and(|url| item.setString_forType(&url, NSPasteboardTypeFileURL))
                    {
                        wrote_any = true;
                    }
                }
                let pb_type = NSString::from_str(MIME_URI_LIST);
                let _ = first.setData_forType(&NSData::with_bytes(&bytes), &pb_type);
            } else {
                let pb_type = NSString::from_str(mime);
                set_pb_data(first, &bytes, &pb_type, mime)?;
                wrote_any = true;
            }
        }
        if !wrote_any {
            return Err("clipboard offer contained no writable formats".into());
        }
        commit_items(pb, items, "content")
    })
}

/// Lists all pasteboard types currently offered on `pb`, mapping standard AppKit UTIs to
/// canonical MIME names and passing custom type identifiers through unchanged.
pub(super) fn available_formats(pb: &NSPasteboard) -> Vec<String> {
    autoreleasepool(|_| {
        let Some(types) = pb.types() else {
            return Vec::new();
        };
        normalize_offered_types(types.iter().map(|ty| {
            let s = ty.to_string();
            match s.as_str() {
                "public.utf8-plain-text" => MIME_TEXT_UTF8.to_owned(),
                "public.html" => MIME_HTML.to_owned(),
                "public.rtf" => MIME_RTF.to_owned(),
                "public.png" | "public.jpeg" | "public.heic" | "com.compuserve.gif"
                | "public.tiff" => MIME_PNG.to_owned(),
                "public.file-url" => MIME_URI_LIST.to_owned(),
                _ => s,
            }
        }))
    })
}

/// Reads raw bytes for `mime` from `pb`, supporting both standard mapped UTIs and custom
/// pasteboard type identifiers.
pub(super) fn read_format(pb: &NSPasteboard, mime: &str) -> Option<Vec<u8>> {
    // SAFETY: `pb` is a live `NSPasteboard`, type constants are immutable AppKit statics, and
    // `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
        let pb_type = NSString::from_str(mime);
        if let Some(data) = pb
            .dataForType(&pb_type)
            .filter(|d| d.len() <= MAX_FORMAT_BYTES)
        {
            return Some(data.to_vec());
        }
        if mime.eq_ignore_ascii_case(MIME_TEXT_UTF8) || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN) {
            return pb
                .stringForType(NSPasteboardTypeString)
                .map(|s| s.to_string().into_bytes());
        }
        if mime.eq_ignore_ascii_case(MIME_HTML) {
            return pb
                .stringForType(NSPasteboardTypeHTML)
                .map(|s| s.to_string().into_bytes());
        }
        if mime.eq_ignore_ascii_case(MIME_RTF) || mime.eq_ignore_ascii_case("application/rtf") {
            return pb
                .dataForType(NSPasteboardTypeRTF)
                .filter(|d| d.len() <= MAX_FORMAT_BYTES)
                .map(|d| d.to_vec());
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
        let text = pb
            .stringForType(NSPasteboardTypeString)
            .map(|s| Zeroizing::new(s.to_string()));
        let html = pb
            .stringForType(NSPasteboardTypeHTML)
            .map(|s| s.to_string())
            .filter(|h| !h.is_empty() && h.len() <= MAX_RICH_BYTES);
        let rtf = pb
            .dataForType(NSPasteboardTypeRTF)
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
    let Some(items) = pb.pasteboardItems() else {
        return Vec::new();
    };
    // SAFETY: each `item` is a live `NSPasteboardItem` from `items` and `NSPasteboardTypeFileURL` is an immutable AppKit static.
    items
        .iter()
        .filter_map(|item| {
            unsafe { item.stringForType(NSPasteboardTypeFileURL) }.and_then(|url| file_path(&url))
        })
        .collect()
}

/// A UTF-8 HTML document for RTF, through `NSAttributedString`.
pub(super) fn rtf_to_html(rtf: &[u8]) -> Option<String> {
    if rtf.is_empty() || rtf.len() > MAX_RTF_CONVERT_BYTES {
        return None;
    }
    // SAFETY: the RTF data and attribute objects are valid Foundation instances, the range
    // is `0..string.length()`, and `autoreleasepool` bounds autoreleased temporaries.
    autoreleasepool(|_| unsafe {
        let string = NSAttributedString::initWithRTF_documentAttributes(
            NSAttributedString::alloc(),
            &NSData::with_bytes(rtf),
            None,
        )?;
        let html_type: &AnyObject = NSHTMLTextDocumentType;
        let utf8 = NSNumber::new_usize(NSUTF8StringEncoding);
        let utf8: &AnyObject = &utf8;
        let attributes = NSDictionary::from_slices(
            &[
                NSDocumentTypeDocumentAttribute,
                NSCharacterEncodingDocumentAttribute,
            ],
            &[html_type, utf8],
        );
        let data = string
            .dataFromRange_documentAttributes_error(NSRange::new(0, string.length()), &attributes)
            .ok()?;
        if data.len() > MAX_RICH_BYTES {
            return None;
        }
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
        fn deref(&self) -> &NSPasteboard {
            &self.0
        }
    }

    fn create() -> Option<Board> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = NSString::from_str(&format!("dev.rune.test.{}.{n}", std::process::id()));
        // SAFETY: `+[NSPasteboard pasteboardWithName:]` takes an `NSString` and returns a retained or
        // nil `NSPasteboard`; the private pasteboard is released once in `Board::drop`.
        let pb: Option<Retained<NSPasteboard>> =
            unsafe { msg_send![class!(NSPasteboard), pasteboardWithName: &*name] };
        pb.map(Board)
    }

    pub(crate) fn available() -> bool {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            let probe = std::panic::catch_unwind(|| {
                let Some(pb) = create() else {
                    return false;
                };
                pb.clearContents();
                let item = NSPasteboardItem::new();
                let kind = NSString::from_str("public.utf8-plain-text");
                item.setString_forType(&NSString::from_str("probe"), &kind)
                    && pb.writeObjects(&NSArray::from_retained_slice(&[
                        objc2::runtime::ProtocolObject::from_retained(item),
                    ]))
                    && pb.stringForType(&kind).is_some_and(|s| s.to_string() == "probe")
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
