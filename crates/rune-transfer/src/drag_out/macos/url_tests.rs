use super::pasteboard::pasteboard_items;
use crate::clipboard::macos::static_nsstring;
use crate::clipboard::mime::UTI_URL_NAME;
use crate::drag_out::{DragItem, DragOutStart};
use rune_objc::app_kit::{
    NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString, NSPasteboardTypeURL,
};
use rune_objc::foundation::NSArray;
use rune_objc::{AnyObject, NSString};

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
    let ptrs: Vec<*const AnyObject> = items.iter().map(|i| i.as_objc_ptr().cast_const()).collect();
    pb.clear_contents();
    // SAFETY: every element in `items` is a live `NSPasteboardItem` conforming to `NSPasteboardWriting`.
    let ok = unsafe {
        let objects = NSArray::from_ptrs(&ptrs);
        pb.write_objects(&objects)
    };
    assert!(ok);
}

#[test]
fn pasteboard_items_write_public_url_title_and_plain_fallback() {
    let Some(pb) = crate::clipboard::macos::test_pasteboard::unique() else {
        return;
    };
    // SAFETY: `NSPasteboardType{URL,String,FileURL}` are immutable AppKit statics.
    let (ty_url, ty_string, ty_file_url) = unsafe {
        (
            static_nsstring(NSPasteboardTypeURL),
            static_nsstring(NSPasteboardTypeString),
            static_nsstring(NSPasteboardTypeFileURL),
        )
    };
    let item = DragItem::new().url_with_title("https://example.com/docs", "Example Docs");
    write_drag_to_board(&pb, item, 1);

    assert_eq!(
        pb.string_for_type(&ty_url).map(|s| s.to_string()),
        Some("https://example.com/docs".to_owned()),
    );
    assert_eq!(
        pb.string_for_type(&NSString::from_str(UTI_URL_NAME))
            .map(|s| s.to_string()),
        Some("Example Docs".to_owned()),
    );
    assert_eq!(
        pb.string_for_type(&ty_string).map(|s| s.to_string()),
        Some("https://example.com/docs".to_owned()),
    );
    assert!(pb.string_for_type(&ty_file_url).is_none());

    // Explicit plain text overrides the URL plain-text fallback while keeping public.url intact.
    let custom_text = DragItem::new()
        .url("https://example.com/guide")
        .text("Guide Link");
    write_drag_to_board(&pb, custom_text, 1);
    assert_eq!(
        pb.string_for_type(&ty_url).map(|s| s.to_string()),
        Some("https://example.com/guide".to_owned()),
    );
    assert_eq!(
        pb.string_for_type(&ty_string).map(|s| s.to_string()),
        Some("Guide Link".to_owned()),
    );

    // Non-file text/uri-list custom data also populates native public.url + plain fallback.
    let from_uri_list = DragItem::new().data("text/uri-list", "https://example.com/uri\r\n");
    write_drag_to_board(&pb, from_uri_list, 1);
    assert_eq!(
        pb.string_for_type(&ty_url).map(|s| s.to_string()),
        Some("https://example.com/uri".to_owned()),
    );
    assert_eq!(
        pb.string_for_type(&ty_string).map(|s| s.to_string()),
        Some("https://example.com/uri".to_owned()),
    );

    // Invalid URLs in custom text/uri-list never crash NSURL::with_string.
    let invalid = DragItem::new().data("text/uri-list", "https://[bad/\r\n");
    write_drag_to_board(&pb, invalid, 1);
    assert!(pb.string_for_type(&ty_url).is_none());
}
