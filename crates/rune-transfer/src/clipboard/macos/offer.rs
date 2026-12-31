//! Off-main-thread materialization and main-thread commit for macOS [`ClipboardOffer`] writes.

use std::path::PathBuf;

use rune_core::zeroize::Zeroizing;
use rune_objc::app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeHTML,
    NSPasteboardTypePNG, NSPasteboardTypeRTF, NSPasteboardTypeString, NSPasteboardTypeTIFF,
    NSPasteboardTypeURL,
};
use rune_objc::foundation::NSData;
use rune_objc::{NSString, Retained, autoreleasepool};

use super::imageio::png_to_tiff_bytes;
use super::super::html::declare_utf8;
use super::super::mime::{UTI_URL_NAME, charset, media_type};
use super::super::offer::{
    ClipboardOffer, MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN, MIME_URI_LIST,
    parse_uri_list_paths,
};
use super::super::uri_list;
use super::{
    attach_concealed_markers, commit_items, file_url_string, set_pb_data, set_pb_str,
    static_nsstring, validated_web_url_string, write_custom_format,
};

struct PreparedOfferEntry {
    mime: String,
    bytes: Zeroizing<Vec<u8>>,
    tiff: Option<Vec<u8>>,
}

/// Materialized [`ClipboardOffer`] with lazy producers resolved and PNG-to-TIFF encoding completed
/// off the main thread.
pub(crate) struct PreparedOffer {
    file_paths: Vec<PathBuf>,
    entries: Vec<PreparedOfferEntry>,
    url_title: Option<String>,
}

/// Resolves every format in `offer` and pre-encodes any `image/png` entry to TIFF off the main
/// thread before committing to `NSPasteboard`.
pub(crate) fn prepare_offer(offer: &ClipboardOffer) -> PreparedOffer {
    let file_paths = offer
        .resolve(MIME_URI_LIST)
        .map(|b| parse_uri_list_paths(&b))
        .unwrap_or_default();
    let mut entries = Vec::new();
    for mime in offer.formats() {
        let Some(bytes) = offer.resolve(mime) else {
            continue;
        };
        let tiff = media_type(mime)
            .eq_ignore_ascii_case(MIME_PNG)
            .then(|| png_to_tiff_bytes(&bytes))
            .flatten();
        entries.push(PreparedOfferEntry {
            mime: mime.to_owned(),
            bytes: Zeroizing::new(bytes),
            tiff,
        });
    }
    PreparedOffer {
        file_paths,
        entries,
        url_title: offer.url_title().map(str::to_owned),
    }
}

/// Replaces `pb`'s contents with every MIME form in `offer` in one `clearContents` transaction.
/// Standard MIME types map onto AppKit's UTI pasteboard types; reverse-DNS Apple UTIs pass through
/// verbatim and custom MIME types map to registered or dynamic (`dyn.*`) UTIs. Unmappable or
/// refused custom formats are skipped while other formats succeed, failing only when zero writable
/// formats succeed. Attaches concealed pasteboard-manager markers and fails closed when `secret` is
/// true.
pub(crate) fn write_prepared_offer(
    pb: &NSPasteboard,
    offer: &PreparedOffer,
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
        let file_paths = &offer.file_paths;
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
        for entry in &offer.entries {
            let mime = entry.mime.as_str();
            let bytes = entry.bytes.as_slice();
            let base = media_type(mime);
            let utf8_plain = base.eq_ignore_ascii_case(MIME_TEXT_PLAIN)
                && charset(mime).is_none_or(|cs| cs.eq_ignore_ascii_case("utf-8"));
            if utf8_plain {
                if !wrote_text {
                    match std::str::from_utf8(bytes) {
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
                match std::str::from_utf8(bytes) {
                    Ok(html) => match set_pb_str(first, &declare_utf8(html), &ty_html, "HTML") {
                        Ok(()) => wrote_any = true,
                        Err(err) => record_err(err),
                    },
                    Err(_) => record_err("the HTML was not valid UTF-8".into()),
                }
            } else if base.eq_ignore_ascii_case(MIME_RTF)
                || base.eq_ignore_ascii_case("application/rtf")
            {
                match set_pb_data(first, bytes, &ty_rtf, "RTF") {
                    Ok(()) => wrote_any = true,
                    Err(err) => record_err(err),
                }
            } else if base.eq_ignore_ascii_case(MIME_PNG) {
                let png_ok = first.set_data_for_type(&NSData::with_bytes(bytes), &ty_png);
                let tiff_ok = entry
                    .tiff
                    .as_deref()
                    .is_some_and(|tiff| first.set_data_for_type(&NSData::with_bytes(tiff), &ty_tiff));
                if png_ok || tiff_ok {
                    wrote_any = true;
                } else {
                    record_err("the pasteboard refused PNG".into());
                }
            } else if base.eq_ignore_ascii_case(MIME_URI_LIST) {
                if !file_paths.is_empty() {
                    for (item, path) in items.iter().zip(file_paths) {
                        if file_url_string(path)
                            .is_some_and(|url| item.set_string_for_type(&url, &ty_file_url))
                        {
                            wrote_any = true;
                        } else {
                            record_err("the pasteboard refused the file".into());
                        }
                    }
                } else if let Some(url) = uri_list::parse_first_url(bytes)
                    && let Some(ns_url) = validated_web_url_string(&url)
                {
                    if first.set_string_for_type(&ns_url, &ty_url) {
                        wrote_any = true;
                        if let Some(title) = offer.url_title.as_deref() {
                            let url_name = NSString::from_str(UTI_URL_NAME);
                            first.set_string_for_type(&NSString::from_str(title), &url_name);
                        }
                        fallback_url = Some(url);
                    } else {
                        record_err("the pasteboard refused the URL".into());
                    }
                }
            } else if write_custom_format(first, mime, bytes) {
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
