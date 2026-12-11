use super::promise::promise_provider;
use super::uti::mime_to_uti;
use crate::clipboard::macos::validated_web_url_string;
use crate::clipboard::mime::{MIME_URI_LIST, UTI_URL_NAME, media_type};
use crate::clipboard::uri_list;
use crate::drag_out::{DragOutStart, path_text};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{
    NSPasteboardItem, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeURL, NSPasteboardWriting,
};
use objc2_foundation::{NSData, NSOperationQueue, NSString, NSURL};
use std::sync::{Arc, atomic::AtomicBool};

/// One pasteboard item per file, with PNG, text, web URL (`public.url` + optional
/// `public.url-name`), and custom MIME data riding on the first (or alone when there are no
/// files). Explicit custom entries take precedence over built-in types that map to the same UTI.
pub(super) fn pasteboard_items(start: &DragOutStart) -> Vec<Retained<NSPasteboardItem>> {
    // SAFETY: Foundation and AppKit pasteboard calls with live objects; AppKit's type
    // constants are immutable statics.
    unsafe {
        let item = &start.item;
        let custom: Vec<(Retained<NSPasteboardType>, &[u8])> = item
            .custom_data()
            .filter_map(|(mime, bytes)| Some((mime_to_uti(mime)?, bytes)))
            .collect();
        let overrides =
            |builtin: &NSPasteboardType| custom.iter().any(|(uti, _)| **uti == *builtin);
        let mut out = Vec::with_capacity(item.paths().len());
        for (i, path) in item.paths().iter().enumerate() {
            let text = path_text(path);
            let ns_path = NSString::from_str(&text);
            let url = NSURL::fileURLWithPath(&ns_path);
            let Some(url) = url.absoluteString() else {
                continue;
            };
            let p = NSPasteboardItem::new();
            if i > 0 || !overrides(NSPasteboardTypeFileURL) {
                p.setString_forType(&url, NSPasteboardTypeFileURL);
            }
            if i > 0 || !overrides(NSPasteboardTypeURL) {
                p.setString_forType(&url, NSPasteboardTypeURL);
            }
            if item.plain_text().is_none() && (i > 0 || !overrides(NSPasteboardTypeString)) {
                p.setString_forType(&ns_path, NSPasteboardTypeString);
            }
            out.push(p);
        }
        let web_url: Option<String> = item.url_str().map(str::to_owned).or_else(|| {
            if !item.paths().is_empty() {
                return None;
            }
            item.custom_data().find_map(|(mime, bytes)| {
                media_type(mime)
                    .eq_ignore_ascii_case(MIME_URI_LIST)
                    .then(|| uri_list::parse_first_url(bytes))
                    .flatten()
            })
        });
        let valid_web_url = if item.paths().is_empty() {
            web_url.as_deref().and_then(validated_web_url_string)
        } else {
            None
        };
        if item.png_data().is_some()
            || item.plain_text().is_some()
            || valid_web_url.is_some()
            || !custom.is_empty()
        {
            let p = match out.first() {
                Some(p) => p.clone(),
                None => {
                    out.push(NSPasteboardItem::new());
                    out[0].clone()
                }
            };
            if let Some(ns_url) = &valid_web_url
                && !overrides(NSPasteboardTypeURL)
            {
                p.setString_forType(ns_url, NSPasteboardTypeURL);
                if let Some(title) = item.url_title() {
                    let url_name = NSString::from_str(UTI_URL_NAME);
                    if !overrides(&url_name) {
                        p.setString_forType(&NSString::from_str(title), &url_name);
                    }
                }
            }
            if let Some(png) = item.png_data()
                && !overrides(NSPasteboardTypePNG)
            {
                p.setData_forType(&NSData::with_bytes(png), NSPasteboardTypePNG);
            }
            if let Some(text) = item.plain_text()
                && !overrides(NSPasteboardTypeString)
            {
                p.setString_forType(&NSString::from_str(text), NSPasteboardTypeString);
            } else if item.plain_text().is_none()
                && item.paths().is_empty()
                && !overrides(NSPasteboardTypeString)
                && valid_web_url.is_some()
                && let Some(url_text) = &web_url
            {
                p.setString_forType(&NSString::from_str(url_text), NSPasteboardTypeString);
            }
            for (uti, bytes) in custom {
                p.setData_forType(&NSData::with_bytes(bytes), &uti);
            }
        }
        out
    }
}

/// Pasteboard writers handed to `NSDraggingItem`: eager `NSPasteboardItem`s followed by one lazy
/// `NSFilePromiseProvider` per promised file.
pub(super) fn dragging_writers(
    start: &DragOutStart,
    cancelled: &Arc<AtomicBool>,
) -> Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> {
    let mut out: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = pasteboard_items(start)
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    if !start.item.promises().is_empty() {
        out.reserve(start.item.promises().len());
        let queue = NSOperationQueue::new();
        for promise in start.item.promises() {
            out.push(ProtocolObject::from_retained(promise_provider(
                promise,
                queue.clone(),
                Arc::clone(cancelled),
            )));
        }
    }
    out
}