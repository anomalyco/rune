use std::cell::{Cell, RefCell};

use rune_objc::foundation::NSObject;
use rune_objc::NSPoint;

use super::*;

struct FakeWindow {
    frame: Cell<NSRect>,
    content_min_size: Cell<NSSize>,
    content_max_size: Cell<NSSize>,
    title: RefCell<NSString>,
    level: Cell<NSWindowLevel>,
    alpha_value: Cell<CGFloat>,
    collection_behavior: Cell<NSWindowCollectionBehavior>,
    workspace_id: RefCell<Option<String>>,
    saw_unencodable: Cell<bool>,
    restore_calls: Cell<usize>,
}

impl FakeWindow {
    #[allow(clippy::too_many_arguments)]
    fn new(
        frame: NSRect,
        min: NSSize,
        max: NSSize,
        title: &str,
        level: NSWindowLevel,
        alpha: CGFloat,
        behavior: NSWindowCollectionBehavior,
        workspace_id: Option<&str>,
    ) -> Self {
        Self {
            frame: Cell::new(frame),
            content_min_size: Cell::new(min),
            content_max_size: Cell::new(max),
            title: RefCell::new(NSString::from_str(title)),
            level: Cell::new(level),
            alpha_value: Cell::new(alpha),
            collection_behavior: Cell::new(behavior),
            workspace_id: RefCell::new(workspace_id.map(str::to_owned)),
            saw_unencodable: Cell::new(false),
            restore_calls: Cell::new(0),
        }
    }
}

impl RestorableTarget for FakeWindow {
    fn frame(&self) -> NSRect { self.frame.get() }
    fn set_frame(&self, frame: NSRect) { self.frame.set(frame); }
    fn content_min_size(&self) -> NSSize { self.content_min_size.get() }
    fn set_content_min_size(&self, size: NSSize) { self.content_min_size.set(size); }
    fn content_max_size(&self) -> NSSize { self.content_max_size.get() }
    fn set_content_max_size(&self, size: NSSize) { self.content_max_size.set(size); }
    fn title(&self) -> NSString { self.title.borrow().clone() }
    fn set_title(&self, title: &NSString) { *self.title.borrow_mut() = title.clone(); }
    fn level(&self) -> NSWindowLevel { self.level.get() }
    fn set_level(&self, level: NSWindowLevel) { self.level.set(level); }
    fn alpha_value(&self) -> CGFloat { self.alpha_value.get() }
    fn set_alpha_value(&self, alpha: CGFloat) { self.alpha_value.set(alpha); }
    fn collection_behavior(&self) -> NSWindowCollectionBehavior { self.collection_behavior.get() }
    fn set_collection_behavior(&self, behavior: NSWindowCollectionBehavior) {
        self.collection_behavior.set(behavior);
    }

    unsafe fn encode_restorable_state(&self, coder: &NSCoder) {
        if let Some(ws) = self.workspace_id.borrow().as_deref() {
            let val = NSString::from_str(ws);
            let key = NSString::from_str("NSWindowWorkspaceID");
            // SAFETY: `val` is an `NSString` (`NSSecureCoding`) and `coder` is valid for writing.
            unsafe {
                let _: () = msg_send![coder, encodeObject: val.as_objc_ptr(), forKey: key.as_objc_ptr()];
            }
        }
        // Plain `NSObject` does not implement `NSCoding`; `ArchiverDelegate` must skip it
        // cleanly instead of raising `NSInvalidArgumentException`.
        let unencodable = NSObject::new();
        let skip_key = NSString::from_str("RuneUnencodableObject");
        // SAFETY: `coder` is valid for writing; the delegate filters non-coding objects to `nil`.
        unsafe {
            let _: () = msg_send![coder, encodeObject: unencodable.as_objc_ptr(), forKey: skip_key.as_objc_ptr()];
        }
    }

    unsafe fn restore_restorable_state(&self, coder: &NSCoder) {
        self.restore_calls.set(self.restore_calls.get() + 1);
        let key = NSString::from_str("NSWindowWorkspaceID");
        // SAFETY: `coder` is a valid reading `NSCoder`; requesting `NSString` via secure decoding.
        let decoded: *mut AnyObject = unsafe {
            msg_send![coder, decodeObjectOfClass: class!(NSString), forKey: key.as_objc_ptr()]
        };
        *self.workspace_id.borrow_mut() = if decoded.is_null() {
            None
        } else {
            // SAFETY: `decoded` is a non-null object; verify it is an `NSString` before reading.
            let is_str: BOOL = unsafe { msg_send![decoded, isKindOfClass: class!(NSString)] };
            from_objc_bool(is_str).then(|| {
                // SAFETY: Confirmed `NSString` above, kept alive by the enclosing autorelease pool.
                unsafe { NSString::read_ptr(decoded) }
            })
        };

        // When `archiver:willEncodeObject:` returns `nil`, `NSKeyedArchiver` encodes a `$null`
        // placeholder under the key (so `containsValueForKey:` is `true`), and decoding it
        // returns `nil` with no coder error.
        let skip_key = NSString::from_str("RuneUnencodableObject");
        // SAFETY: `coder` is a valid reading `NSCoder`; requesting a secure-coding class decodes
        // `$null` cleanly to `nil` without raising an error.
        let skipped: *mut AnyObject = unsafe {
            msg_send![coder, decodeObjectOfClass: class!(NSString), forKey: skip_key.as_objc_ptr()]
        };
        // SAFETY: `coder` is a valid reading `NSCoder`.
        let decode_error: *mut AnyObject = unsafe { msg_send![coder, error] };
        self.saw_unencodable.set(!skipped.is_null() || !decode_error.is_null());

        // Simulate AppKit overwriting window geometry and properties during `restoreStateWithCoder:`.
        self.frame.set(NSRect::new(NSPoint::new(-5000.0, -5000.0), NSSize::new(200.0, 150.0)));
        self.content_min_size.set(NSSize::new(10.0, 10.0));
        self.content_max_size.set(NSSize::new(500.0, 500.0));
        *self.title.borrow_mut() = NSString::from_str("Stale Archived Title");
        self.level.set(99);
        self.alpha_value.set(0.25);
        self.collection_behavior.set(NSWindowCollectionBehavior(1 << 9));
    }
}

#[test]
fn archive_and_restore_round_trips_state_and_reapplies_explicit_bounds() {
    let source = FakeWindow::new(
        NSRect::new(NSPoint::new(100.0, 200.0), NSSize::new(900.0, 600.0)),
        NSSize::new(320.0, 240.0),
        NSSize::new(1920.0, 1080.0),
        "Source Window",
        0,
        1.0,
        NSWindowCollectionBehavior(0),
        Some("space-uuid-2"),
    );

    let bytes = capture_with_target(&source).expect("archiver should produce restorable bytes");
    assert!(!bytes.is_empty());

    let explicit_frame = NSRect::new(NSPoint::new(40.0, 80.0), NSSize::new(1280.0, 720.0));
    let explicit_min = NSSize::new(420.0, 400.0);
    let explicit_max = NSSize::new(2560.0, 1440.0);
    let explicit_behavior = NSWindowCollectionBehavior(1 << 4);
    let target = FakeWindow::new(
        explicit_frame,
        explicit_min,
        explicit_max,
        "Explicit Title",
        3,
        0.9,
        explicit_behavior,
        None,
    );

    assert!(restore_with_target(&target, &bytes));
    assert_eq!(target.restore_calls.get(), 1);
    assert_eq!(target.workspace_id.borrow().as_deref(), Some("space-uuid-2"));
    assert!(
        !target.saw_unencodable.get(),
        "non-NSCoding objects must encode as nil and decode cleanly without coder errors"
    );

    // Explicit bounds and window properties win over archived geometry.
    assert_eq!(target.frame(), explicit_frame);
    assert_eq!(target.content_min_size(), explicit_min);
    assert_eq!(target.content_max_size(), explicit_max);
    assert_eq!(target.title().to_string(), "Explicit Title");
    assert_eq!(target.level(), 3);
    assert_eq!(target.alpha_value().to_bits(), (0.9 as CGFloat).to_bits());
    assert_eq!(target.collection_behavior(), explicit_behavior);
}

#[test]
fn restore_ignores_empty_corrupt_and_truncated_bytes() {
    let source = FakeWindow::new(
        NSRect::new(NSPoint::new(10.0, 20.0), NSSize::new(800.0, 600.0)),
        NSSize::new(300.0, 200.0),
        NSSize::new(1600.0, 1200.0),
        "Source",
        0,
        1.0,
        NSWindowCollectionBehavior(0),
        Some("space-uuid-3"),
    );
    let valid = capture_with_target(&source).expect("valid archive bytes");
    let truncated = &valid[..valid.len() / 2];

    let expected_frame = NSRect::new(NSPoint::new(120.0, 140.0), NSSize::new(640.0, 480.0));
    let target = FakeWindow::new(
        expected_frame,
        NSSize::new(420.0, 400.0),
        NSSize::new(2000.0, 1500.0),
        "Untouched",
        0,
        1.0,
        NSWindowCollectionBehavior(0),
        None,
    );

    for bad in [&[][..], b"not an NSKeyedArchiver blob", &[0u8; 32], truncated] {
        assert!(!restore_with_target(&target, bad));
    }
    assert_eq!(target.restore_calls.get(), 0);
    assert_eq!(target.frame(), expected_frame);
    assert_eq!(target.title().to_string(), "Untouched");
    assert_eq!(target.workspace_id.borrow().as_deref(), None);
}

#[test]
fn archiver_filter_accepts_secure_coding_and_rejects_plain_nsobject() {
    autoreleasepool(|| {
        let archiver = NSKeyedArchiver::new_requiring_secure_coding(true);
        let valid = NSString::from_str("space-uuid-1");
        let plain = NSObject::new();
        // SAFETY: `valid` is a live toll-free bridged `NSString *`.
        let valid_obj = unsafe { &*valid.as_objc_ptr() };
        assert!(should_encode_object(&archiver, valid_obj));
        assert!(!should_encode_object(&archiver, plain.as_any_object()));
        archiver.finish_encoding();
    });
}
