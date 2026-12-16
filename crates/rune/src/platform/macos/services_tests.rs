use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rune_objc::app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardTypeURL,
};
use rune_objc::foundation::{NSArray, NSData, NSNumber, NSURL};
use rune_objc::{AnyObject, BOOL, NSString, from_objc_bool, msg_send};

use super::{
    ServicesProvider, extract_pasteboard_input, register_selector, selector_for_message,
};
use crate::app::service::ServiceRequest;
use crate::platform::macos::test_pasteboard;

// TODO(rune-objc): Remove once `test_pasteboard::Board` in `platform/macos.rs` uses `rune_objc`.
fn as_rune_pb(pb: &objc2_app_kit::NSPasteboard) -> &NSPasteboard {
    // SAFETY: Both `NSPasteboard` types are align-1 opaque wrappers around `NSPasteboard *`.
    unsafe { &*std::ptr::from_ref(pb).cast::<NSPasteboard>() }
}

fn pb_type(raw: *const AnyObject) -> NSString {
    // SAFETY: Caller passes a non-null AppKit `NSPasteboardType*` static `NSString *`.
    unsafe { NSString::retain_ptr(raw) }.expect("NSPasteboardType static was null")
}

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
    let (has_ok, has_missing): (BOOL, BOOL) = unsafe {
        (
            msg_send![&*provider, respondsToSelector: sel_ok],
            msg_send![&*provider, respondsToSelector: sel_missing],
        )
    };
    assert!(from_objc_bool(has_ok));
    assert!(!from_objc_bool(has_missing));
}

#[test]
fn objc_service_callback_copies_pasteboard_synchronously_and_clears_error() {
    let Some(pb_guard) = test_pasteboard::unique() else { return };
    let pb = as_rune_pb(&pb_guard);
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
    let url_a = NSURL::file_url_with_path(&NSString::from_str(&file_a.to_string_lossy()))
        .absolute_string()
        .expect("file url a");
    let url_b = NSURL::file_url_with_path(&NSString::from_str(&file_b.to_string_lossy()))
        .absolute_string()
        .expect("file url b");
    let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];

    // SAFETY: `NSPasteboardType*` constants are immutable AppKit statics.
    let (t_str, t_url, t_file, t_png, t_tiff) = unsafe {
        (
            pb_type(NSPasteboardTypeString),
            pb_type(NSPasteboardTypeURL),
            pb_type(NSPasteboardTypeFileURL),
            pb_type(NSPasteboardTypePNG),
            pb_type(NSPasteboardTypeTIFF),
        )
    };
    let item1 = NSPasteboardItem::new();
    let item2 = NSPasteboardItem::new();
    assert!(item1.set_string_for_type(&NSString::from_str("captured text"), &t_str));
    assert!(item1.set_string_for_type(&NSString::from_str("https://rune.dev/docs"), &t_url));
    assert!(item1.set_string_for_type(&url_a, &t_file));
    assert!(item1.set_data_for_type(&NSData::with_bytes(&png_bytes), &t_png));

    assert!(item2.set_string_for_type(&NSString::from_str("https://example.org"), &t_url));
    assert!(item2.set_string_for_type(&url_b, &t_file));

    pb.clear_contents();
    // SAFETY: `item1` and `item2` are valid `NSPasteboardItem` instances implementing `NSPasteboardWriting`.
    let objs = unsafe { NSArray::from_ptrs(&[item1.as_objc_ptr().cast_const(), item2.as_objc_ptr().cast_const()]) };
    // SAFETY: `objs` contains only `NSPasteboardItem` objects.
    let wrote = unsafe { pb.write_objects(&objs) };
    assert!(wrote);

    let user_data = NSString::from_str("inbox-tag");
    let sentinel = NSNumber::new_usize(42);
    let mut err_out: *mut AnyObject = sentinel.as_objc_ptr();
    let pb_ptr = pb.as_objc_ptr();
    let ud_ptr = user_data.as_objc_ptr().cast_mut();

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
    pb.clear_contents();

    // Dispatch a second distinct message (`runeServiceBeta`) with TIFF fallback & nil userData.
    let tiff_bytes = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    let tiff_item = NSPasteboardItem::new();
    assert!(tiff_item.set_data_for_type(&NSData::with_bytes(&tiff_bytes), &t_tiff));
    // SAFETY: `tiff_item` is a valid `NSPasteboardItem` and `runeServiceBeta` matches `v@:@@^@`.
    unsafe {
        let objs = NSArray::from_ptrs(&[tiff_item.as_objc_ptr().cast_const()]);
        assert!(pb.write_objects(&objs));
        let _: () = msg_send![
            &*provider,
            runeServiceBeta: pb_ptr,
            userData: std::ptr::null_mut::<AnyObject>(),
            error: std::ptr::null_mut::<*mut AnyObject>()
        ];
    }
    pb.clear_contents();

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
    let wrong_ptr = not_a_string.as_objc_ptr();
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
    let Some(pb_guard) = test_pasteboard::unique() else { return };
    let pb = as_rune_pb(&pb_guard);
    let path = std::env::temp_dir().join("rune-service-finder.txt");
    let file_url = NSURL::file_url_with_path(&NSString::from_str(&path.to_string_lossy()))
        .absolute_string()
        .expect("file url");
    // SAFETY: `NSPasteboardType*` constants are immutable AppKit statics.
    let (t_file, t_url) = unsafe { (pb_type(NSPasteboardTypeFileURL), pb_type(NSPasteboardTypeURL)) };
    let item = NSPasteboardItem::new();
    assert!(item.set_string_for_type(&file_url, &t_file));
    assert!(item.set_string_for_type(&file_url, &t_url));
    pb.clear_contents();
    // SAFETY: `item` is a valid `NSPasteboardItem` implementing `NSPasteboardWriting`.
    unsafe {
        let objs = NSArray::from_ptrs(&[item.as_objc_ptr().cast_const()]);
        assert!(pb.write_objects(&objs));
    }
    let extracted = extract_pasteboard_input(pb, None);
    assert_eq!(extracted.files, vec![path]);
    assert!(extracted.urls.is_empty(), "file:// duplicate in public.url should not pollute urls");
}
