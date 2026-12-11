use super::pasteboard::pasteboard_items;
use crate::clipboard::mime::UTI_URL_NAME;
use crate::drag_out::{DragItem, DragOutStart};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString, NSPasteboardTypeURL,
    NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSString};

fn start_for(item: DragItem) -> DragOutStart {
    DragOutStart {
        path: "link".into(),
        item,
        rect: [0.0, 0.0, 100.0, 24.0],
        bounds: [0.0, 0.0, 100.0, 24.0],
        press: (10.0, 10.0),
    }
}

fn write_drag_to_board(pb: &NSPasteboard, item: DragItem, expected_count: usize) {
    let items = pasteboard_items(&start_for(item));
    assert_eq!(items.len(), expected_count);
    let objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    pb.clearContents();
    assert!(pb.writeObjects(&NSArray::from_retained_slice(&objects)));
}

#[test]
fn pasteboard_items_write_public_url_title_and_plain_fallback() {
    let Some(pb) = crate::clipboard::macos::test_pasteboard::unique() else {
        return;
    };
    let item = DragItem::new().url_with_title("https://example.com/docs", "Example Docs");
    write_drag_to_board(&pb, item, 1);

    // SAFETY: `pb` is a live private `NSPasteboard` and AppKit type constants are immutable statics.
    unsafe {
        assert_eq!(
            pb.stringForType(NSPasteboardTypeURL).map(|s| s.to_string()),
            Some("https://example.com/docs".to_owned()),
        );
        assert_eq!(
            pb.stringForType(&NSString::from_str(UTI_URL_NAME))
                .map(|s| s.to_string()),
            Some("Example Docs".to_owned()),
        );
        assert_eq!(
            pb.stringForType(NSPasteboardTypeString).map(|s| s.to_string()),
            Some("https://example.com/docs".to_owned()),
        );
        assert!(pb.stringForType(NSPasteboardTypeFileURL).is_none());
    }

    // Explicit plain text overrides the URL plain-text fallback while keeping public.url intact.
    let custom_text = DragItem::new()
        .url("https://example.com/guide")
        .text("Guide Link");
    write_drag_to_board(&pb, custom_text, 1);
    // SAFETY: `pb` is a live private `NSPasteboard` and AppKit type constants are immutable statics.
    unsafe {
        assert_eq!(
            pb.stringForType(NSPasteboardTypeURL).map(|s| s.to_string()),
            Some("https://example.com/guide".to_owned()),
        );
        assert_eq!(
            pb.stringForType(NSPasteboardTypeString).map(|s| s.to_string()),
            Some("Guide Link".to_owned()),
        );
    }

    // Non-file text/uri-list custom data also populates native public.url + plain fallback.
    let from_uri_list = DragItem::new().data("text/uri-list", "https://example.com/uri\r\n");
    write_drag_to_board(&pb, from_uri_list, 1);
    // SAFETY: `pb` is a live private `NSPasteboard` and AppKit type constants are immutable statics.
    unsafe {
        assert_eq!(
            pb.stringForType(NSPasteboardTypeURL).map(|s| s.to_string()),
            Some("https://example.com/uri".to_owned()),
        );
        assert_eq!(
            pb.stringForType(NSPasteboardTypeString).map(|s| s.to_string()),
            Some("https://example.com/uri".to_owned()),
        );
    }

    // Invalid URLs in custom text/uri-list never crash NSURL::URLWithString.
    let invalid = DragItem::new().data("text/uri-list", "https://[bad/\r\n");
    write_drag_to_board(&pb, invalid, 1);
    // SAFETY: `pb` is a live private `NSPasteboard` and `NSPasteboardTypeURL` is an immutable static.
    unsafe {
        assert!(pb.stringForType(NSPasteboardTypeURL).is_none());
    }
}