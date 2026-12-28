use super::promise::promise_provider;
use super::uti::mime_to_uti;
use crate::clipboard::macos::{static_nsstring, validated_web_url_string};
use crate::clipboard::mime::{MIME_URI_LIST, UTI_URL_NAME, media_type};
use crate::clipboard::uri_list;
use crate::drag_out::{DragOutStart, path_text};
use rune_objc::app_kit::{
    NSPasteboardItem, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeURL,
};
use rune_objc::foundation::{NSData, NSOperationQueue, NSURL};
use rune_objc::{AnyObject, NSString, Retained};
use std::sync::{Arc, atomic::AtomicBool};

/// One pasteboard item per file, with PNG, text, web URL (`public.url` + optional
/// `public.url-name`), and custom MIME data riding on the first (or alone when there are no
/// files). Explicit custom entries take precedence over built-in types that map to the same UTI.
pub(super) fn pasteboard_items(start: &DragOutStart) -> Vec<Retained<NSPasteboardItem>> {
    // SAFETY: `NSPasteboardType{FileURL,URL,PNG,String}` are immutable AppKit `NSString *` statics.
    let (ty_file_url, ty_url, ty_png, ty_string) = unsafe {
        (
            static_nsstring(NSPasteboardTypeFileURL),
            static_nsstring(NSPasteboardTypeURL),
            static_nsstring(NSPasteboardTypePNG),
            static_nsstring(NSPasteboardTypeString),
        )
    };
    let item = &start.item;
    let materialized = item.materialize_custom_data();
    let custom: Vec<(NSPasteboardType, &[u8])> = materialized
        .iter()
        .filter_map(|(mime, bytes)| Some((mime_to_uti(mime)?, bytes.as_ref())))
        .collect();
    let overrides = |builtin: &NSPasteboardType| custom.iter().any(|(uti, _)| uti == builtin);
    let mut out = Vec::with_capacity(item.paths().len());
    for (i, path) in item.paths().iter().enumerate() {
        let text = path_text(path);
        let ns_path = NSString::from_str(&text);
        let Some(url) = NSURL::file_url_with_path(&ns_path).and_then(|u| u.absolute_string())
        else {
            continue;
        };
        let p = NSPasteboardItem::new();
        if i > 0 || !overrides(&ty_file_url) {
            p.set_string_for_type(&url, &ty_file_url);
        }
        if !item.is_files_only() && (i > 0 || !overrides(&ty_url)) {
            p.set_string_for_type(&url, &ty_url);
        }
        if !item.is_files_only() && item.plain_text().is_none() && (i > 0 || !overrides(&ty_string)) {
            p.set_string_for_type(&ns_path, &ty_string);
        }
        out.push(p);
    }
    let web_url: Option<String> = item.url_str().map(str::to_owned).or_else(|| {
        if !item.paths().is_empty() {
            return None;
        }
        materialized.iter().find_map(|(mime, bytes)| {
            media_type(mime)
                .eq_ignore_ascii_case(MIME_URI_LIST)
                .then(|| uri_list::parse_first_url(bytes.as_ref()))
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
            && !overrides(&ty_url)
        {
            p.set_string_for_type(ns_url, &ty_url);
            if let Some(title) = item.url_title() {
                let url_name = NSString::from_str(UTI_URL_NAME);
                if !overrides(&url_name) {
                    p.set_string_for_type(&NSString::from_str(title), &url_name);
                }
            }
        }
        if let Some(png) = item.png_data()
            && !overrides(&ty_png)
        {
            p.set_data_for_type(&NSData::with_bytes(png), &ty_png);
        }
        if let Some(text) = item.plain_text()
            && !overrides(&ty_string)
        {
            p.set_string_for_type(&NSString::from_str(text), &ty_string);
        } else if item.plain_text().is_none()
            && item.paths().is_empty()
            && !overrides(&ty_string)
            && valid_web_url.is_some()
            && let Some(url_text) = &web_url
        {
            p.set_string_for_type(&NSString::from_str(url_text), &ty_string);
        }
        for (uti, bytes) in custom {
            p.set_data_for_type(&NSData::with_bytes(bytes), &uti);
        }
    }
    out
}

/// Pasteboard writers handed to `NSDraggingItem`: eager `NSPasteboardItem`s followed by one lazy
/// `NSFilePromiseProvider` per promised file.
pub(super) fn dragging_writers(
    start: &DragOutStart,
    cancelled: &Arc<AtomicBool>,
) -> Vec<Retained<AnyObject>> {
    let mut out: Vec<Retained<AnyObject>> = pasteboard_items(start)
        .into_iter()
        .map(|item| {
            // SAFETY: `NSPasteboardItem` is an Objective-C object conforming to `NSPasteboardWriting`.
            unsafe { item.cast::<AnyObject>() }
        })
        .collect();
    if !start.item.promises().is_empty() {
        out.reserve(start.item.promises().len());
        let queue = NSOperationQueue::new();
        for promise in start.item.promises() {
            let provider = promise_provider(promise, queue.clone(), Arc::clone(cancelled));
            // SAFETY: `NSFilePromiseProvider` is an Objective-C object conforming to `NSPasteboardWriting`.
            out.push(unsafe { provider.cast::<AnyObject>() });
        }
    }
    out
}
