#![allow(unsafe_code)]

use std::mem;

use rune_objc::foundation::NSObject;
use rune_objc::{ClassBuilder, Retained, objc_bool};

use super::*;
use crate::a11y::AccessibilityLink;
use crate::{Cx, El, Env, Runtime, col, row, text};

fn test_view(_: &(), _: &mut Cx<()>) -> El {
    col()
        .size(320.0, 200.0)
        .child(
            row()
                .key("save")
                .role("button")
                .focusable(true)
                .on_press(|_: &mut ()| {})
                .child(text("Save")),
        )
}

fn make_runtime() -> Runtime<()> {
    let mut rt = Runtime::new((), test_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn new_instance(cls: &'static Class) -> Retained<AnyObject> {
    // SAFETY: `cls` is a registered `NSObject` subclass responding to `+new`.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `+new` returns a `+1` owned instance.
    unsafe { Retained::from_retained(raw) }.expect("+new returned nil")
}

fn read_bool_attr(obj: &AnyObject, attr: *const AnyObject) -> bool {
    // SAFETY: `obj` is a live test object implementing `accessibilityAttributeValue:`.
    let raw: *mut AnyObject = unsafe { msg_send![obj, accessibilityAttributeValue: attr] };
    assert!(!raw.is_null(), "expected non-null NSNumber for attribute");
    // SAFETY: `raw` is a live autoreleased `NSNumber` returned by `accessibilityAttributeValue:`.
    let b: BOOL = unsafe { msg_send![raw, boolValue] };
    from_objc_bool(b)
}

fn count_attr_in_names(obj: &AnyObject, attr: *const AnyObject) -> usize {
    // SAFETY: `obj` is a live test object implementing `accessibilityAttributeNames`.
    let names: *mut AnyObject = unsafe { msg_send![obj, accessibilityAttributeNames] };
    assert!(!names.is_null(), "accessibilityAttributeNames returned nil");
    // SAFETY: `names` is an `NSArray` of `NSString`s.
    unsafe {
        let len: usize = msg_send![names, count];
        let mut hits = 0usize;
        for i in 0..len {
            let item: *mut AnyObject = msg_send![names, objectAtIndex: i];
            let eq: BOOL = msg_send![item, isEqualToString: attr];
            if from_objc_bool(eq) {
                hits += 1;
            }
        }
        hits
    }
}

fn is_settable(obj: &AnyObject, attr: *const AnyObject) -> bool {
    // SAFETY: `obj` is a live test object implementing `accessibilityIsAttributeSettable:`.
    let flag: BOOL = unsafe { msg_send![obj, accessibilityIsAttributeSettable: attr] };
    from_objc_bool(flag)
}

fn set_bool_attr(obj: &AnyObject, attr: *const AnyObject, enabled: bool) {
    let num = NSNumber::new_bool(enabled);
    // SAFETY: `obj` is a live test object implementing `accessibilitySetValue:forAttribute:`.
    unsafe {
        let (): () = msg_send![obj, accessibilitySetValue: num.as_objc_ptr(), forAttribute: attr];
    }
}

fn never_workspace_at() -> bool {
    false
}

#[test]
fn ns_application_hook_toggles_manual_and_enhanced_and_activates_links() {
    static BASE_ENHANCED_SET_CALLS: AtomicUsize = AtomicUsize::new(0);
    static BASE_MANUAL_SET_CALLS: AtomicUsize = AtomicUsize::new(0);
    static BASE_OTHER_SET_CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C-unwind" fn base_attr_names(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: `ns_string!` returns process-lifetime non-null `NSString *` pointers.
        let arr = unsafe {
            NSArray::from_ptrs(&[ns_string!("AXRole"), ns_string!("AXEnhancedUserInterface")])
        };
        arr.autorelease().cast::<AnyObject>()
    }
    unsafe extern "C-unwind" fn base_is_settable(
        _: *mut AnyObject,
        _: Sel,
        attr: *mut AnyObject,
    ) -> BOOL {
        if attr.is_null() {
            return NO;
        }
        // SAFETY: `attr` is an `NSString` passed by the test.
        let is_enh: BOOL =
            unsafe { msg_send![attr, isEqualToString: ns_string!("AXEnhancedUserInterface")] };
        // SAFETY: `attr` is an `NSString` passed by the test.
        let is_other: BOOL =
            unsafe { msg_send![attr, isEqualToString: ns_string!("AXFrontmost")] };
        objc_bool(from_objc_bool(is_enh) || from_objc_bool(is_other))
    }
    unsafe extern "C-unwind" fn base_attr_value(
        _: *mut AnyObject,
        _: Sel,
        attr: *mut AnyObject,
    ) -> *mut AnyObject {
        if attr.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `attr` is an `NSString` passed by the test.
        let is_role: BOOL = unsafe { msg_send![attr, isEqualToString: ns_string!("AXRole")] };
        if from_objc_bool(is_role) {
            return NSString::from_str("AXApplication").into_retained().autorelease();
        }
        NSNumber::new_bool(false).autorelease().cast::<AnyObject>()
    }
    unsafe extern "C-unwind" fn base_set_value(
        _: *mut AnyObject,
        _: Sel,
        _val: *mut AnyObject,
        attr: *mut AnyObject,
    ) {
        if attr.is_null() {
            return;
        }
        // SAFETY: `attr` is an `NSString` passed by the test.
        unsafe {
            let is_enh: BOOL =
                msg_send![attr, isEqualToString: ns_string!("AXEnhancedUserInterface")];
            let is_man: BOOL =
                msg_send![attr, isEqualToString: ns_string!("AXManualAccessibility")];
            if from_objc_bool(is_enh) {
                BASE_ENHANCED_SET_CALLS.fetch_add(1, Ordering::SeqCst);
            } else if from_objc_bool(is_man) {
                BASE_MANUAL_SET_CALLS.fetch_add(1, Ordering::SeqCst);
            } else {
                BASE_OTHER_SET_CALLS.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    autoreleasepool(|| {
        let mut builder = ClassBuilder::new(class!(NSObject), c"RuneAppAxMockToggle")
            .expect("unique test class");
        // SAFETY: all four IMPs match the informal NSAccessibility selector ABIs.
        unsafe {
            builder.add_method(
                sel!(accessibilityAttributeNames),
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject, Imp>(
                    base_attr_names,
                ),
                c"@@:",
            );
            builder.add_method(
                sel!(accessibilityIsAttributeSettable:),
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL,
                    Imp,
                >(base_is_settable),
                IS_SETTABLE_TYPES,
            );
            builder.add_method(
                sel!(accessibilityAttributeValue:),
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject,
                    Imp,
                >(base_attr_value),
                c"@@:@",
            );
            builder.add_method(
                sel!(accessibilitySetValue:forAttribute:),
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
                    Imp,
                >(base_set_value),
                c"v@:@@",
            );
        }
        let cls = builder.register();
        let obj = new_instance(cls);

        let registry = Arc::new(AppAxRegistry::new());
        // SAFETY: `obj` is a live instance of `cls`.
        unsafe { install_on_object(&obj, Arc::clone(&registry), never_workspace_at) };

        // Both attributes are exposed once (no duplicates) and reported settable.
        assert_eq!(count_attr_in_names(&obj, ns_string!("AXManualAccessibility")), 1);
        assert_eq!(count_attr_in_names(&obj, ns_string!("AXEnhancedUserInterface")), 1);
        assert_eq!(count_attr_in_names(&obj, ns_string!("AXRole")), 1);
        assert!(is_settable(&obj, ns_string!("AXManualAccessibility")));
        assert!(is_settable(&obj, ns_string!("AXEnhancedUserInterface")));
        assert!(is_settable(&obj, ns_string!("AXFrontmost")));
        assert!(!is_settable(&obj, ns_string!("AXRole")));
        assert!(!read_bool_attr(&obj, ns_string!("AXManualAccessibility")));
        assert!(!read_bool_attr(&obj, ns_string!("AXEnhancedUserInterface")));

        // Normal non-a11y launch stays lazy with zero wakes or tree builds.
        let wakes_a = Arc::new(AtomicUsize::new(0));
        let wakes_b = Arc::new(AtomicUsize::new(0));
        let mut link_a = AccessibilityLink::with_wake({
            let w = Arc::clone(&wakes_a);
            Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })
        });
        let mut link_b = AccessibilityLink::with_wake({
            let w = Arc::clone(&wakes_b);
            Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })
        });
        let (_reg_a, _pin_a) = registry.register(&link_a.shared);
        let (_reg_b, _pin_b) = registry.register(&link_b.shared);
        let mut rt_a = make_runtime();
        let mut rt_b = make_runtime();
        assert_eq!(wakes_a.load(Ordering::SeqCst), 0);
        assert_eq!(wakes_b.load(Ordering::SeqCst), 0);
        assert!(link_a.service(&mut rt_a, "WinA").is_none());
        assert!(!rt_a.core().a11y_active());

        // Setting AXManualAccessibility = YES activates both open windows without forwarding to base.
        set_bool_attr(&obj, ns_string!("AXManualAccessibility"), true);
        assert!(read_bool_attr(&obj, ns_string!("AXManualAccessibility")));
        assert!(!read_bool_attr(&obj, ns_string!("AXEnhancedUserInterface")));
        assert_eq!(BASE_MANUAL_SET_CALLS.load(Ordering::SeqCst), 0);
        assert_eq!(wakes_a.load(Ordering::SeqCst), 1);
        assert_eq!(wakes_b.load(Ordering::SeqCst), 1);
        let update_a = link_a.service(&mut rt_a, "WinA").expect("WinA full tree on AXManualAccessibility");
        let update_b = link_b.service(&mut rt_b, "WinB").expect("WinB full tree on AXManualAccessibility");
        assert!(update_a.nodes.iter().any(|(_, n)| n.author_id() == Some("save")));
        assert!(update_b.nodes.iter().any(|(_, n)| n.author_id() == Some("save")));
        assert!(rt_a.core().a11y_active());
        assert!(rt_b.core().a11y_active());

        // Newly created window while AXManualAccessibility == YES activates immediately.
        let wakes_c = Arc::new(AtomicUsize::new(0));
        let mut link_c = AccessibilityLink::with_wake({
            let w = Arc::clone(&wakes_c);
            Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })
        });
        let (_reg_c, _pin_c) = registry.register(&link_c.shared);
        assert_eq!(wakes_c.load(Ordering::SeqCst), 1);
        let mut rt_c = make_runtime();
        assert!(link_c.service(&mut rt_c, "WinC").is_some());

        // Setting AXEnhancedUserInterface = YES while AXManualAccessibility is active forwards
        // to base without enabling screen-reader mode or emitting an extra wake.
        assert!(!registry.screen_reader_active());
        set_bool_attr(&obj, ns_string!("AXEnhancedUserInterface"), true);
        assert!(read_bool_attr(&obj, ns_string!("AXEnhancedUserInterface")));
        assert!(registry.is_active());
        assert!(!registry.screen_reader_active());
        assert_eq!(BASE_ENHANCED_SET_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(wakes_a.load(Ordering::SeqCst), 1);
        assert_eq!(wakes_b.load(Ordering::SeqCst), 1);
        assert!(link_a.service(&mut rt_a, "WinA").is_none());
        assert!(rt_a.core().a11y_active());

        // Clearing AXManualAccessibility while AXEnhancedUserInterface is still YES keeps the
        // tree active (still without enabling screen-reader mode) and emits no extra wake.
        set_bool_attr(&obj, ns_string!("AXManualAccessibility"), false);
        assert!(!read_bool_attr(&obj, ns_string!("AXManualAccessibility")));
        assert!(read_bool_attr(&obj, ns_string!("AXEnhancedUserInterface")));
        assert!(registry.is_active());
        assert!(!registry.screen_reader_active());
        assert_eq!(wakes_a.load(Ordering::SeqCst), 1);
        assert_eq!(wakes_b.load(Ordering::SeqCst), 1);
        assert!(rt_a.core().a11y_active());

        // Clearing AXEnhancedUserInterface too deactivates all unpinned windows.
        set_bool_attr(&obj, ns_string!("AXEnhancedUserInterface"), false);
        assert!(!read_bool_attr(&obj, ns_string!("AXEnhancedUserInterface")));
        assert!(!registry.is_active());
        assert!(!registry.screen_reader_active());
        assert_eq!(BASE_ENHANCED_SET_CALLS.load(Ordering::SeqCst), 2);
        assert_eq!(wakes_a.load(Ordering::SeqCst), 2);
        assert_eq!(wakes_b.load(Ordering::SeqCst), 2);
        assert!(link_a.service(&mut rt_a, "WinA").is_none());
        assert!(link_b.service(&mut rt_b, "WinB").is_none());
        assert!(!rt_a.core().a11y_active());
        assert!(!rt_b.core().a11y_active());

        // Unrelated attribute forwards cleanly to base.
        set_bool_attr(&obj, ns_string!("AXFrontmost"), true);
        assert_eq!(BASE_OTHER_SET_CALLS.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn direct_view_activation_and_workspace_at_guard_deactivation() {
    static WORKSPACE_AT: AtomicBool = AtomicBool::new(false);
    fn probe_workspace() -> bool {
        WORKSPACE_AT.load(Ordering::SeqCst)
    }

    autoreleasepool(|| {
        let builder = ClassBuilder::new(class!(NSObject), c"RuneAppAxMockGuard")
            .expect("unique test class");
        let cls = builder.register();
        let obj = new_instance(cls);
        let registry = Arc::new(AppAxRegistry::new());
        // SAFETY: `obj` is a live instance of `cls`.
        unsafe { install_on_object(&obj, Arc::clone(&registry), probe_workspace) };

        let mut link_pinned = AccessibilityLink::new();
        let mut link_plain = AccessibilityLink::new();
        let (_reg_p, pin_p) = registry.register(&link_pinned.shared);
        let (_reg_u, _pin_u) = registry.register(&link_plain.shared);
        let mut rt_pinned = make_runtime();
        let mut rt_plain = make_runtime();

        // Simulate another AT querying `link_pinned`'s NSView directly while app AX is lazy.
        registry.note_direct_view_activation(&pin_p);
        link_pinned.activate();
        assert!(link_pinned.service(&mut rt_pinned, "Pinned").is_some());
        assert!(rt_pinned.core().a11y_active());

        // Now toggle AXManualAccessibility YES -> NO: pinned stays active, plain deactivates.
        set_bool_attr(&obj, ns_string!("AXManualAccessibility"), true);
        assert!(link_plain.service(&mut rt_plain, "Plain").is_some());
        assert!(rt_plain.core().a11y_active());

        set_bool_attr(&obj, ns_string!("AXManualAccessibility"), false);
        assert!(link_pinned.service(&mut rt_pinned, "Pinned").is_none());
        assert!(rt_pinned.core().a11y_active(), "direct NSView client must remain active");
        assert!(link_plain.service(&mut rt_plain, "Plain").is_none());
        assert!(!rt_plain.core().a11y_active(), "unpinned window must deactivate");

        // Workspace VoiceOver/Switch Control active defers deactivation until workspace turns off.
        WORKSPACE_AT.store(true, Ordering::SeqCst);
        set_bool_attr(&obj, ns_string!("AXEnhancedUserInterface"), true);
        assert!(link_plain.service(&mut rt_plain, "Plain").is_some());
        assert!(rt_plain.core().a11y_active());

        set_bool_attr(&obj, ns_string!("AXEnhancedUserInterface"), false);
        assert!(!read_bool_attr(&obj, ns_string!("AXEnhancedUserInterface")));
        assert!(link_plain.service(&mut rt_plain, "Plain").is_none());
        assert!(rt_plain.core().a11y_active(), "workspace AT must defer deactivation");
        registry.workspace_changed(true, false);
        assert!(registry.is_active());
        assert!(!registry.screen_reader_active(), "Switch Control alone must not set screen reader");

        WORKSPACE_AT.store(false, Ordering::SeqCst);
        registry.workspace_changed(false, false);
        assert!(link_plain.service(&mut rt_plain, "Plain").is_none());
        assert!(!rt_plain.core().a11y_active(), "clearing workspace AT must finish deactivation");
        assert!(!registry.screen_reader_active());
        let _ = voiceover_active();
    });
}

#[test]
fn nil_and_non_bool_values_and_kvo_and_preexisting_seeding_are_safe() {
    unsafe extern "C-unwind" fn seeded_attr_names(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: `ns_string!` returns a process-lifetime non-null `NSString *` pointer.
        let arr = unsafe { NSArray::from_ptrs(&[ns_string!("AXEnhancedUserInterface")]) };
        arr.autorelease().cast::<AnyObject>()
    }
    unsafe extern "C-unwind" fn seeded_attr_value(
        _: *mut AnyObject,
        _: Sel,
        attr: *mut AnyObject,
    ) -> *mut AnyObject {
        if !attr.is_null() {
            // SAFETY: `attr` is an `NSString` passed by the test.
            let is_enh: BOOL =
                unsafe { msg_send![attr, isEqualToString: ns_string!("AXEnhancedUserInterface")] };
            if from_objc_bool(is_enh) {
                return NSNumber::new_bool(true).autorelease().cast::<AnyObject>();
            }
        }
        ptr::null_mut()
    }

    autoreleasepool(|| {
        // 1. Pre-existing AXEnhancedUserInterface = YES is seeded on install.
        let mut seeded_builder = ClassBuilder::new(class!(NSObject), c"RuneAppAxMockSeeded")
            .expect("unique test class");
        // SAFETY: IMPs match `accessibilityAttributeNames` and `accessibilityAttributeValue:`.
        unsafe {
            seeded_builder.add_method(
                sel!(accessibilityAttributeNames),
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject, Imp>(
                    seeded_attr_names,
                ),
                c"@@:",
            );
            seeded_builder.add_method(
                sel!(accessibilityAttributeValue:),
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject,
                    Imp,
                >(seeded_attr_value),
                c"@@:@",
            );
        }
        let seeded_cls = seeded_builder.register();
        let seeded_obj = new_instance(seeded_cls);
        let seeded_registry = Arc::new(AppAxRegistry::new());
        // SAFETY: `seeded_obj` is a live instance of `seeded_cls`.
        unsafe { install_on_object(&seeded_obj, Arc::clone(&seeded_registry), never_workspace_at) };
        assert!(read_bool_attr(&seeded_obj, ns_string!("AXEnhancedUserInterface")));
        assert!(seeded_registry.is_active());
        assert!(!seeded_registry.screen_reader_active());

        // Nil clears the attribute cleanly; plain NSObject (no boolValue) is ignored safely.
        let plain_obj = NSObject::new();
        // SAFETY: `seeded_obj` implements `accessibilitySetValue:forAttribute:`.
        unsafe {
            let _: () = msg_send![
                &*seeded_obj,
                accessibilitySetValue: plain_obj.as_objc_ptr(),
                forAttribute: ns_string!("AXEnhancedUserInterface")
            ];
        }
        assert!(read_bool_attr(&seeded_obj, ns_string!("AXEnhancedUserInterface")));
        // SAFETY: `seeded_obj` accepts nil to clear the attribute.
        unsafe {
            let _: () = msg_send![
                &*seeded_obj,
                accessibilitySetValue: std::ptr::null_mut::<AnyObject>(),
                forAttribute: ns_string!("AXEnhancedUserInterface")
            ];
        }
        assert!(!read_bool_attr(&seeded_obj, ns_string!("AXEnhancedUserInterface")));
        assert!(!seeded_registry.is_active());

        // 2. KVO-observed object keeps NSKVONotifying_ on top and removes observer cleanly;
        //    installing twice on the same class is idempotent.
        let kvo_cls = ClassBuilder::new(class!(NSObject), c"RuneAppAxMockKvo")
            .expect("unique test class")
            .register();
        let observer = NSObject::new();
        let key = NSString::from_str("probe");
        let kvo_registry = Arc::new(AppAxRegistry::new());
        let obj = new_instance(kvo_cls);
        // SAFETY: `kvo_cls` is a registered `NSObject` subclass; KVO selectors match their ABIs.
        unsafe {
            let (): () = msg_send![
                &obj,
                addObserver: observer.as_objc_ptr(),
                forKeyPath: key.as_objc_ptr(),
                options: 0usize,
                context: ptr::null_mut::<c_void>()
            ];
            let kvo_class = object_class(&obj).expect("KVO class");
            assert!(class_name(kvo_class).to_bytes().starts_with(b"NSKVONotifying_"));

            install_on_object(&obj, Arc::clone(&kvo_registry), never_workspace_at);
            assert!(
                ptr::eq(object_class(&obj).expect("KVO class"), kvo_class),
                "KVO subclass must stay on top",
            );
            let imp_once = method_getImplementation(class_getInstanceMethod(
                ptr::from_ref(kvo_cls),
                sel!(accessibilitySetValue:forAttribute:),
            ));

            install_on_object(&obj, Arc::clone(&kvo_registry), never_workspace_at);
            let imp_twice = method_getImplementation(class_getInstanceMethod(
                ptr::from_ref(kvo_cls),
                sel!(accessibilitySetValue:forAttribute:),
            ));
            assert_eq!(imp_once, imp_twice, "installing twice must be idempotent");

            set_bool_attr(&obj, ns_string!("AXManualAccessibility"), true);
            assert!(read_bool_attr(&obj, ns_string!("AXManualAccessibility")));

            let (): () = msg_send![
                &obj,
                removeObserver: observer.as_objc_ptr(),
                forKeyPath: key.as_objc_ptr()
            ];
        }
    });
}
