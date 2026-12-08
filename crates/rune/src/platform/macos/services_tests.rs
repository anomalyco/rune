use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AnyThread, msg_send};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardTypeURL,
};
use objc2_foundation::{NSArray, NSData, NSNumber, NSString, NSURL};

use super::{
    ServicesProvider, extract_pasteboard_input, register_selector, selector_for_message,
};
use crate::app::service::ServiceRequest;
use crate::platform::macos::test_pasteboard;

#[test]
fn register_selector_is_idempotent_and_rejects_invalid_names() {
    assert!(!register_selector(""));
    assert!(!register_selector("bad:colon"));
    assert!(!register_selector("has space"));
    assert!(!register_selector("has\0nul"));
    assert!(!register_selector("1digit"));

    assert!(register_selector("runeServiceIdempotentTest"));
    assert!(register_selector("runeServiceIdempotentTest"));

    let provider = ServicesProvider::new(None);
    let sel_ok = selector_for_message("runeServiceIdempotentTest").expect("valid selector");
    let sel_missing = selector_for_message("runeServiceNeverRegistered").expect("valid selector");
    // SAFETY: `provider` is a live `RuneServicesProvider` and both selectors are registered.
    let (has_ok, has_missing): (Bool, Bool) = unsafe {
        (
            msg_send![&*provider, respondsToSelector: sel_ok],
            msg_send![&*provider, respondsToSelector: sel_missing],
        )
    };
    assert!(has_ok.as_bool());
    assert!(!has_missing.as_bool());
}

#[test]
fn objc_service_callback_copies_pasteboard_synchronously_and_clears_error() {
    let Some(pb) = test_pasteboard::unique() else { return };
    assert!(register_selector("runeServiceAlpha"));
    assert!(register_selector("runeServiceBeta"));

    let received = Arc::new(Mutex::new(Vec::<ServiceRequest>::new()));
    let sink_log = Arc::clone(&received);
    let provider = ServicesProvider::new(Some(Arc::new(move |req| {
        sink_log.lock().unwrap().push(req);
    })));

    let temp_dir = std::env::temp_dir();
    let file_a = temp_dir.join("rune-service-alpha.txt");
    let file_b = temp_dir.join("rune-service-beta.txt");
    let url_a = NSURL::fileURLWithPath(&NSString::from_str(&file_a.to_string_lossy()))
        .absoluteString()
        .expect("file url a");
    let url_b = NSURL::fileURLWithPath(&NSString::from_str(&file_b.to_string_lossy()))
        .absoluteString()
        .expect("file url b");
    let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];

    let item1 = NSPasteboardItem::new();
    let item2 = NSPasteboardItem::new();
    // SAFETY: `pb`, `item1`, and `item2` are live AppKit pasteboard objects and the
    // `NSPasteboardType*` constants are immutable AppKit statics.
    unsafe {
        assert!(item1.setString_forType(&NSString::from_str("captured text"), NSPasteboardTypeString));
        assert!(item1.setString_forType(&NSString::from_str("https://rune.dev/docs"), NSPasteboardTypeURL));
        assert!(item1.setString_forType(&url_a, NSPasteboardTypeFileURL));
        assert!(item1.setData_forType(&NSData::with_bytes(&png_bytes), NSPasteboardTypePNG));

        assert!(item2.setString_forType(&NSString::from_str("https://example.org"), NSPasteboardTypeURL));
        assert!(item2.setString_forType(&url_b, NSPasteboardTypeFileURL));

        pb.clearContents();
        let objs = NSArray::from_retained_slice(&[
            ProtocolObject::from_retained(item1),
            ProtocolObject::from_retained(item2),
        ]);
        assert!(pb.writeObjects(&objs));
    }

    let user_data = NSString::from_str("inbox-tag");
    let sentinel = NSNumber::new_usize(42);
    let mut err_out: *mut AnyObject = (&*sentinel as *const NSNumber).cast::<AnyObject>().cast_mut();
    let pb_ptr = (&*pb as *const NSPasteboard).cast::<AnyObject>().cast_mut();
    let ud_ptr = (&*user_data as *const NSString).cast::<AnyObject>().cast_mut();

    // SAFETY: `runeServiceAlpha:userData:error:` was registered above with `v@:@@^@` encoding.
    unsafe {
        let _: () = msg_send![
            &*provider,
            runeServiceAlpha: pb_ptr,
            userData: ud_ptr,
            error: (&mut err_out as *mut *mut AnyObject)
        ];
    }
    assert!(err_out.is_null(), "callback must clear *error = nil on success");

    // Mutate/clear the pasteboard immediately after returning to verify synchronous owned copy.
    pb.clearContents();

    // Dispatch a second distinct message (`runeServiceBeta`) with TIFF fallback & nil userData.
    let tiff_bytes = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    let tiff_item = NSPasteboardItem::new();
    // SAFETY: live pasteboard item + immutable `NSPasteboardTypeTIFF` static.
    unsafe {
        assert!(tiff_item.setData_forType(&NSData::with_bytes(&tiff_bytes), NSPasteboardTypeTIFF));
        assert!(pb.writeObjects(&NSArray::from_retained_slice(&[ProtocolObject::from_retained(tiff_item)])));
        let _: () = msg_send![
            &*provider,
            runeServiceBeta: pb_ptr,
            userData: std::ptr::null_mut::<AnyObject>(),
            error: std::ptr::null_mut::<*mut AnyObject>()
        ];
    }
    pb.clearContents();

    let log = received.lock().unwrap();
    assert_eq!(log.len(), 2);

    assert_eq!(log[0].message, "runeServiceAlpha");
    assert_eq!(log[0].input.text.as_deref(), Some("captured text"));
    assert_eq!(log[0].input.urls, vec!["https://rune.dev/docs", "https://example.org"]);
    assert_eq!(log[0].input.files, vec![PathBuf::from(&file_a), PathBuf::from(&file_b)]);
    assert_eq!(log[0].input.image.as_deref(), Some(png_bytes.as_slice()));
    assert_eq!(log[0].input.user_data.as_deref(), Some("inbox-tag"));

    assert_eq!(log[1].message, "runeServiceBeta");
    assert_eq!(log[1].input.text, None);
    assert!(log[1].input.urls.is_empty());
    assert!(log[1].input.files.is_empty());
    assert_eq!(log[1].input.image.as_deref(), Some(tiff_bytes.as_slice()));
    assert_eq!(log[1].input.user_data, None);
}

#[test]
fn objc_service_callback_handles_nil_and_wrong_class_arguments_safely() {
    assert!(register_selector("runeServiceNilSafe"));

    let received = Arc::new(Mutex::new(Vec::<ServiceRequest>::new()));
    let sink_log = Arc::clone(&received);
    let provider = ServicesProvider::new(Some(Arc::new(move |req| {
        sink_log.lock().unwrap().push(req);
    })));

    let not_a_string = NSNumber::new_usize(7);
    let wrong_ptr = (&*not_a_string as *const NSNumber).cast::<AnyObject>().cast_mut();
    let mut err_out: *mut AnyObject = wrong_ptr;

    // SAFETY: `runeServiceNilSafe:userData:error:` was registered with `v@:@@^@`; passing wrong
    // object classes verifies dynamic `isKindOfClass:` guards never crash or cast unsafely.
    unsafe {
        let _: () = msg_send![
            &*provider,
            runeServiceNilSafe: wrong_ptr,
            userData: wrong_ptr,
            error: (&mut err_out as *mut *mut AnyObject)
        ];
    }
    assert!(err_out.is_null());

    // Nil pasteboard + nil userData + null error pointer.
    // SAFETY: matches registered selector `v@:@@^@`.
    unsafe {
        let _: () = msg_send![
            &*provider,
            runeServiceNilSafe: std::ptr::null_mut::<AnyObject>(),
            userData: std::ptr::null_mut::<AnyObject>(),
            error: std::ptr::null_mut::<*mut AnyObject>()
        ];
    }

    let log = received.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].input, Default::default());
    assert_eq!(log[1].input, Default::default());
}

#[test]
fn finder_duplicate_file_url_in_public_url_is_not_duplicated() {
    let Some(pb) = test_pasteboard::unique() else { return };
    let path = std::env::temp_dir().join("rune-service-finder.txt");
    let file_url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
        .absoluteString()
        .expect("file url");
    let item = NSPasteboardItem::new();
    // SAFETY: live pasteboard objects and immutable AppKit type statics.
    unsafe {
        assert!(item.setString_forType(&file_url, NSPasteboardTypeFileURL));
        assert!(item.setString_forType(&file_url, NSPasteboardTypeURL));
        pb.clearContents();
        assert!(pb.writeObjects(&NSArray::from_retained_slice(&[ProtocolObject::from_retained(item)])));
    }
    let extracted = extract_pasteboard_input(&pb, None);
    assert_eq!(extracted.files, vec![path]);
    assert!(extracted.urls.is_empty(), "file:// duplicate in public.url should not pollute urls");
}
