use super::promise::promise_provider;
use super::uti::mime_to_uti;
use crate::drag_out::{DragOutStart, path_text};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{
    NSPasteboardItem, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeURL, NSPasteboardWriting,
};
use objc2_foundation::{NSData, NSOperationQueue, NSString, NSURL};
use std::sync::{Arc, atomic::AtomicBool};

/// One pasteboard item per file, with PNG, text, and custom MIME data riding on the first (or
/// alone when there are no files). Explicit custom entries take precedence over built-in types
/// that map to the same UTI.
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
        if item.png_data().is_some() || item.plain_text().is_some() || !custom.is_empty() {
            let p = match out.first() {
                Some(p) => p.clone(),
                None => {
                    out.push(NSPasteboardItem::new());
                    out[0].clone()
                }
            };
            if let Some(png) = item.png_data()
                && !overrides(NSPasteboardTypePNG)
            {
                p.setData_forType(&NSData::with_bytes(png), NSPasteboardTypePNG);
            }
            if let Some(text) = item.plain_text()
                && !overrides(NSPasteboardTypeString)
            {
                p.setString_forType(&NSString::from_str(text), NSPasteboardTypeString);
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
