use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::open_url::incoming::{Glue, Inbox};
use crate::{App, AppSpec, Cx, Env, Runtime, el};

const SAMPLE_PNG: [u8; 16] = [
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
];

#[test]
fn spotlight_item_defaults_and_normalization() {
    let basic = SpotlightItem::new("  note:1\0  ", "  Quarterly\0 Plan  ");
    assert_eq!(basic.id(), "note:1");
    assert_eq!(basic.title(), "Quarterly Plan");
    assert_eq!(basic.domain_id(), None);
    assert_eq!(basic.description_text(), None);
    assert!(basic.keyword_list().is_empty());
    assert_eq!(basic.content_type_id(), DEFAULT_CONTENT_TYPE);
    assert_eq!(SPOTLIGHT_ACTION_TYPE, "com.apple.corespotlightitem");
    assert_eq!(SPOTLIGHT_ACTIVITY_ID_KEY, "kCSSearchableItemActivityIdentifier");
    assert_eq!(basic.thumbnail_png_bytes(), None);
    assert_eq!(basic.thumbnail_url_str(), None);
    assert_eq!(basic.expiration_unix_secs(), None);
    assert_eq!(basic.validate(), Ok(()));

    let rich = SpotlightItem::new("doc-42", "Architecture Notes")
        .domain("  com.example.docs  ")
        .description("  CoreSpotlight design summary  ")
        .keyword("  search ")
        .keywords(["spotlight", "", "   ", "search", "macos\0", "spotlight"])
        .content_type("  public.text  ")
        .thumbnail_png(SAMPLE_PNG.to_vec())
        .thumbnail_url("  file:///tmp/thumb.png  ")
        .expiration(UNIX_EPOCH + Duration::from_secs(1_800_000_000));
    assert_eq!(rich.domain_id(), Some("com.example.docs"));
    assert_eq!(rich.description_text(), Some("CoreSpotlight design summary"));
    assert_eq!(rich.keyword_list(), &["search", "spotlight", "macos"]);
    assert_eq!(rich.content_type_id(), "public.text");
    assert_eq!(rich.thumbnail_png_bytes(), Some(SAMPLE_PNG.as_slice()));
    assert_eq!(rich.thumbnail_url_str(), Some("file:///tmp/thumb.png"));
    assert_eq!(rich.expiration_unix_secs(), Some(1_800_000_000));
    assert_eq!(rich.validate(), Ok(()));

    // Clearing optional fields and resetting content_type to default on empty input.
    let cleared = rich
        .domain("   ")
        .description("")
        .content_type("  ")
        .thumbnail_png(Vec::<u8>::new())
        .thumbnail_url("")
        .expiration(UNIX_EPOCH - Duration::from_secs(60));
    assert_eq!(cleared.domain_id(), None);
    assert_eq!(cleared.description_text(), None);
    assert_eq!(cleared.content_type_id(), DEFAULT_CONTENT_TYPE);
    assert_eq!(cleared.thumbnail_png_bytes(), None);
    assert_eq!(cleared.thumbnail_url_str(), None);
    assert_eq!(cleared.expiration_unix_secs(), Some(-60));
    assert_eq!(cleared.validate(), Ok(()));
}

#[test]
fn spotlight_item_validation_rejects_invalid_fields() {
    assert!(matches!(
        SpotlightItem::new("", "Title").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("   \0 ", "Title").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "   ").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").content_type("public.text extra").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_png(b"not-a-png".to_vec()).validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("https://example.com/a.png").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("relative/thumb.png").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("file://").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert!(matches!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("/").validate(),
        Err(SpotlightError::Invalid(_))
    ));
    assert_eq!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("/tmp/icon.png").validate(),
        Ok(())
    );
    assert_eq!(
        SpotlightItem::new("id-1", "Title").thumbnail_url("file://localhost/tmp/icon.png").validate(),
        Ok(())
    );
}

#[test]
fn spotlight_functions_validate_arguments_before_platform_dispatch() {
    let invalid = SpotlightItem::new("", "Missing ID");
    assert!(matches!(spotlight_index(&[invalid]), Err(SpotlightError::Invalid(_))));
    assert!(matches!(spotlight_delete(["valid", "   "]), Err(SpotlightError::Invalid(_))));
    assert!(matches!(spotlight_delete_domain("   \0"), Err(SpotlightError::Invalid(_))));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn non_macos_spotlight_is_unsupported_noop() {
    assert!(!spotlight_available());
    let item = SpotlightItem::new("doc:1", "Hello").domain("com.example.docs");
    assert_eq!(spotlight_index(&[item]), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_index(&[]), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_delete(["doc:1"]), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_delete::<[&str; 0], &str>([]), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_delete_domain("com.example.docs"), Err(SpotlightError::Unsupported));
    assert_eq!(spotlight_delete_all(), Err(SpotlightError::Unsupported));
}

#[derive(Default)]
struct FakeGlue {
    installed: AtomicBool,
}

impl Glue for FakeGlue {
    fn handled_elsewhere(&self) -> bool { false }
    fn install(&self) -> bool {
        self.installed.store(true, Ordering::SeqCst);
        true
    }
    fn remove(&self) {
        self.installed.store(false, Ordering::SeqCst);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn on_spotlight_open_buffers_at_launch_wakes_active_window_and_hands_off_on_drop() {
    let inbox: &'static Inbox<String> = Box::leak(Box::new(Inbox::new()));
    let glue = FakeGlue::default();

    let make_app = || {
        let spec = AppSpec::new(
            "spotlight",
            (120.0, 120.0),
            Vec::<String>::new,
            |_: &Vec<String>, _: &mut Cx<Vec<String>>| el(),
        );
        App::new(spec).on_spotlight_open(|opened, id, _| opened.push(id))
    };

    let first = make_app();
    let second = make_app();

    inbox.prepare(&glue);
    assert!(glue.installed.load(Ordering::SeqCst));
    assert!(inbox.try_receive("doc:launch".to_owned()), "buffered before window starts");

    let first_guard = inbox.listen_spotlight(&first, &glue).expect("first listens");
    let _second_guard = inbox.listen_spotlight(&second, &glue).expect("second listens");
    inbox.settle(&glue);
    assert!(glue.installed.load(Ordering::SeqCst));

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    first.shared.connect(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    let before = wakes.load(Ordering::SeqCst);

    assert!(inbox.try_receive("doc:live".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), before + 1);
    assert!(first.shared.has_updates());

    drop(first_guard);
    assert!(inbox.try_receive("doc:handoff".to_owned()));

    let mut rt1 = Runtime::new(
        Vec::<String>::new(),
        |_: &Vec<String>, _: &mut Cx<Vec<String>>| el(),
        (120.0, 120.0),
        Env::default(),
    );
    let mut rt2 = Runtime::new(
        Vec::<String>::new(),
        |_: &Vec<String>, _: &mut Cx<Vec<String>>| el(),
        (120.0, 120.0),
        Env::default(),
    );
    let _ = first.shared.drain_window_with_args(
        &mut rt1,
        None,
        first.on_spotlight_open.as_ref(),
        |_| {},
    );
    let _ = second.shared.drain_window_with_args(
        &mut rt2,
        None,
        second.on_spotlight_open.as_ref(),
        |_| {},
    );
    assert_eq!(rt1.state, vec!["doc:launch", "doc:live"]);
    assert_eq!(rt2.state, vec!["doc:handoff"]);
}

#[test]
fn settled_spotlight_inbox_without_listener_removes_glue_and_returns_false() {
    let inbox: &'static Inbox<String> = Box::leak(Box::new(Inbox::new()));
    let glue = FakeGlue::default();
    let plain = App::new(AppSpec::new("plain", (100.0, 100.0), || (), |_, _| el()));

    inbox.prepare(&glue);
    assert!(glue.installed.load(Ordering::SeqCst));
    assert!(inbox.listen_spotlight(&plain, &glue).is_none());
    inbox.settle(&glue);
    assert!(!glue.installed.load(Ordering::SeqCst));
    assert!(
        !inbox.try_receive("doc:ignored".to_owned()),
        "settled inbox with no on_spotlight_open listener reports unhandled"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_continue_user_activity_type_encoding_and_payload_extraction() {
    use objc2::rc::{Allocated, Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    let enc = macos::continue_user_activity_type_encoding();
    if cfg!(target_arch = "aarch64") {
        assert_eq!(enc, c"B@:@@@?");
    } else {
        assert_eq!(enc, c"c@:@@@?");
    }
    assert!(macos::is_spotlight_activity_type(SPOTLIGHT_ACTION_TYPE));
    assert!(!macos::is_spotlight_activity_type("NSUserActivityTypeBrowsingWeb"));

    autoreleasepool(|_| {
        // SAFETY: Foundation `NSUserActivity` and `NSDictionary` selectors match their Objective-C signatures.
        unsafe {
        let make_activity = |activity_type: &str| -> Retained<AnyObject> {
            let alloc: Allocated<AnyObject> = msg_send![class!(NSUserActivity), alloc];
            let ns_type = NSString::from_str(activity_type);
            let act: Option<Retained<AnyObject>> =
                msg_send![alloc, initWithActivityType: &*ns_type];
            act.expect("NSUserActivity initWithActivityType:")
        };

        // Matching Spotlight activity with string identifier extracts cleanly.
        let good = make_activity(SPOTLIGHT_ACTION_TYPE);
        let key = NSString::from_str(SPOTLIGHT_ACTIVITY_ID_KEY);
        let val = NSString::from_str("note:42");
        let dict: Option<Retained<AnyObject>> =
            msg_send![class!(NSDictionary), dictionaryWithObject: &*val, forKey: &*key];
        let dict = dict.expect("NSDictionary");
        let _: () = msg_send![&*good, setUserInfo: &*dict];
        assert_eq!(
            macos::extract_spotlight_id_from_user_activity(&good),
            Some("note:42".to_owned())
        );

        // Non-Spotlight activity (e.g. universal link) is ignored even with matching key.
        let web = make_activity("NSUserActivityTypeBrowsingWeb");
        let _: () = msg_send![&*web, setUserInfo: &*dict];
        assert_eq!(macos::extract_spotlight_id_from_user_activity(&web), None);

        // Missing userInfo yields None.
        let empty = make_activity(SPOTLIGHT_ACTION_TYPE);
        assert_eq!(macos::extract_spotlight_id_from_user_activity(&empty), None);

        // Non-string value (NSNumber) yields None without crashing.
        let num: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithInt: 7i32];
        let num_dict: Option<Retained<AnyObject>> =
            msg_send![class!(NSDictionary), dictionaryWithObject: &*num, forKey: &*key];
        let bad_type = make_activity(SPOTLIGHT_ACTION_TYPE);
        let _: () = msg_send![&*bad_type, setUserInfo: &*num_dict.expect("NSDictionary")];
        assert_eq!(macos::extract_spotlight_id_from_user_activity(&bad_type), None);

        // Blank string yields None.
        let blank_val = NSString::from_str("   ");
        let blank_dict: Option<Retained<AnyObject>> =
            msg_send![class!(NSDictionary), dictionaryWithObject: &*blank_val, forKey: &*key];
        let blank = make_activity(SPOTLIGHT_ACTION_TYPE);
        let _: () = msg_send![&*blank, setUserInfo: &*blank_dict.expect("NSDictionary")];
        assert_eq!(macos::extract_spotlight_id_from_user_activity(&blank), None);
        }
    });
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_corespotlight_builds_searchable_item_attributes() {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::msg_send;
    use objc2_foundation::NSString;

    let Some(cs) = macos::load_for_test() else { return };
    let item = SpotlightItem::new("doc:99", "Release Checklist")
        .domain("com.example.docs")
        .description("Ship steps")
        .keywords(["release", "checklist"])
        .thumbnail_png(SAMPLE_PNG.to_vec());

    autoreleasepool(|_| {
        // SAFETY: `cs` holds loaded CoreSpotlight class pointers inside an autoreleasepool.
        unsafe {
        let cs_item = macos::build_searchable_item(cs, &item).expect("CSSearchableItem");
        let uid: Option<Retained<NSString>> = msg_send![&*cs_item, uniqueIdentifier];
        let dom: Option<Retained<NSString>> = msg_send![&*cs_item, domainIdentifier];
        let attrs: Option<Retained<AnyObject>> = msg_send![&*cs_item, attributeSet];
        let attrs = attrs.expect("attributeSet");
        let title: Option<Retained<NSString>> = msg_send![&*attrs, title];
        let desc: Option<Retained<NSString>> = msg_send![&*attrs, contentDescription];
        assert_eq!(uid.map(|s| s.to_string()).as_deref(), Some("doc:99"));
        assert_eq!(dom.map(|s| s.to_string()).as_deref(), Some("com.example.docs"));
        assert_eq!(title.map(|s| s.to_string()).as_deref(), Some("Release Checklist"));
        assert_eq!(desc.map(|s| s.to_string()).as_deref(), Some("Ship steps"));
        }
    });
}
