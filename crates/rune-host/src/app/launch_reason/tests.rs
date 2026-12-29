use std::sync::atomic::{AtomicU8, Ordering};

use super::{LaunchReason, mac_ae, record_into};
use crate::app::{App, AppSpec};

fn spec() -> AppSpec<()> {
    AppSpec::new("test", (200.0, 100.0), || (), |_, _| crate::el())
}

#[test]
fn launch_reason_helpers_and_raw_round_trip() {
    assert_eq!(LaunchReason::default(), LaunchReason::Unknown);

    assert!(!LaunchReason::Unknown.is_login_item());
    assert!(!LaunchReason::User.is_login_item());
    assert!(LaunchReason::LoginItem.is_login_item());
    assert!(!LaunchReason::ServiceItem.is_login_item());

    assert!(!LaunchReason::Unknown.is_background_item());
    assert!(!LaunchReason::User.is_background_item());
    assert!(LaunchReason::LoginItem.is_background_item());
    assert!(LaunchReason::ServiceItem.is_background_item());

    for reason in [
        LaunchReason::Unknown,
        LaunchReason::User,
        LaunchReason::LoginItem,
        LaunchReason::ServiceItem,
    ] {
        assert_eq!(LaunchReason::from_raw(reason as u8), reason);
    }
    assert_eq!(LaunchReason::from_raw(99), LaunchReason::Unknown);
}

#[test]
fn mac_ae_four_char_codes_and_classification() {
    // Exact values from CoreServices/AE/AppleEvents.h and AERegistry.h.
    assert_eq!(mac_ae::CORE_EVENT_CLASS, 0x6165_7674);
    assert_eq!(mac_ae::OPEN_APPLICATION, 0x6f61_7070);
    assert_eq!(mac_ae::PROP_DATA_KEYWORD, 0x7072_6474);
    assert_eq!(mac_ae::LAUNCHED_AS_LOGIN_ITEM, 0x6c67_6974);
    assert_eq!(mac_ae::LAUNCHED_AS_SERVICE_ITEM, 0x7376_6974);

    assert_eq!(mac_ae::classify_open_application_prop(None), LaunchReason::User);
    assert_eq!(
        mac_ae::classify_open_application_prop(Some(mac_ae::LAUNCHED_AS_LOGIN_ITEM)),
        LaunchReason::LoginItem
    );
    assert_eq!(
        mac_ae::classify_open_application_prop(Some(mac_ae::LAUNCHED_AS_SERVICE_ITEM)),
        LaunchReason::ServiceItem
    );
    assert_eq!(mac_ae::classify_open_application_prop(Some(0)), LaunchReason::Unknown);
    assert_eq!(
        mac_ae::classify_open_application_prop(Some(u32::from_be_bytes(*b"nope"))),
        LaunchReason::Unknown
    );
}

#[test]
fn record_into_ignores_unknown_and_latches_first_concrete_reason() {
    let slot = AtomicU8::new(LaunchReason::Unknown as u8);
    // An early probe without a current Apple Event leaves the slot open.
    record_into(&slot, LaunchReason::Unknown);
    assert_eq!(LaunchReason::from_raw(slot.load(Ordering::Acquire)), LaunchReason::Unknown);

    // The first concrete reason wins and later calls cannot overwrite it.
    record_into(&slot, LaunchReason::LoginItem);
    assert_eq!(LaunchReason::from_raw(slot.load(Ordering::Acquire)), LaunchReason::LoginItem);

    record_into(&slot, LaunchReason::User);
    record_into(&slot, LaunchReason::ServiceItem);
    assert_eq!(LaunchReason::from_raw(slot.load(Ordering::Acquire)), LaunchReason::LoginItem);
}

#[test]
fn app_windowless_at_login_and_windowless_if_apply_before_open() {
    let mut at_login = App::new(spec()).windowless_at_login();
    assert!(at_login.open && !at_login.keep_running);
    at_login.apply_launch_reason(LaunchReason::LoginItem);
    assert!(!at_login.open && at_login.keep_running);

    for reason in [LaunchReason::User, LaunchReason::ServiceItem, LaunchReason::Unknown] {
        let mut app = App::new(spec()).windowless_at_login();
        app.apply_launch_reason(reason);
        assert!(app.open && !app.keep_running, "unexpected windowless start for {reason:?}");
    }

    let mut bg = App::new(spec()).windowless_if(LaunchReason::is_background_item);
    bg.apply_launch_reason(LaunchReason::ServiceItem);
    assert!(!bg.open && bg.keep_running);

    let start_hidden = false;
    let mut pref_off = App::new(spec()).windowless_if(move |r| start_hidden && r.is_login_item());
    pref_off.apply_launch_reason(LaunchReason::LoginItem);
    assert!(pref_off.open && !pref_off.keep_running);

    // Explicit `windowless()` after `windowless_if` stays unconditionally windowless and clears
    // the deferred predicate.
    let mut always = App::new(spec()).windowless_at_login().windowless();
    assert!(!always.open && always.keep_running && always.windowless_if.is_none());
    always.apply_launch_reason(LaunchReason::User);
    assert!(!always.open && always.keep_running);
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_apple_event_descriptor_classifies_open_application_props() {
    use rune_objc::{AnyObject, autoreleasepool, class, msg_send};

    use super::mac::classify_apple_event;

    assert_eq!(classify_apple_event(None), LaunchReason::Unknown);

    // SAFETY: public Foundation constructors only; descriptors stay in memory and are never sent.
    autoreleasepool(|| unsafe {
        let make_event = |event_class: u32, event_id: u32| -> *mut AnyObject {
            msg_send![
                class!(NSAppleEventDescriptor),
                appleEventWithEventClass: event_class,
                eventID: event_id,
                targetDescriptor: std::ptr::null_mut::<AnyObject>(),
                returnID: -1i16,
                transactionID: 0i32
            ]
        };

        // Plain 'aevt'/'oapp' without keyAEPropData -> User.
        let plain = make_event(mac_ae::CORE_EVENT_CLASS, mac_ae::OPEN_APPLICATION);
        assert_eq!(classify_apple_event(plain.as_ref()), LaunchReason::User);

        // Non-oapp events ('aevt'/'odoc', 'GURL'/'GURL') -> Unknown.
        let odoc = make_event(mac_ae::CORE_EVENT_CLASS, u32::from_be_bytes(*b"odoc"));
        assert_eq!(classify_apple_event(odoc.as_ref()), LaunchReason::Unknown);
        let gurl = make_event(u32::from_be_bytes(*b"GURL"), u32::from_be_bytes(*b"GURL"));
        assert_eq!(classify_apple_event(gurl.as_ref()), LaunchReason::Unknown);

        // Parameter descriptor carrying keyAEPropData as typeEnumerated (enumCodeValue).
        for (code, expected) in [
            (mac_ae::LAUNCHED_AS_LOGIN_ITEM, LaunchReason::LoginItem),
            (mac_ae::LAUNCHED_AS_SERVICE_ITEM, LaunchReason::ServiceItem),
            (u32::from_be_bytes(*b"nope"), LaunchReason::Unknown),
        ] {
            let ev = make_event(mac_ae::CORE_EVENT_CLASS, mac_ae::OPEN_APPLICATION)
                .as_ref()
                .expect("NSAppleEventDescriptor");
            let prop: *mut AnyObject =
                msg_send![class!(NSAppleEventDescriptor), descriptorWithEnumCode: code];
            let _: () = msg_send![
                ev,
                setParamDescriptor: prop,
                forKeyword: mac_ae::PROP_DATA_KEYWORD
            ];
            assert_eq!(classify_apple_event(Some(ev)), expected);
        }

        // Parameter descriptor carrying keyAEPropData as typeType (typeCodeValue fallback).
        let type_ev = make_event(mac_ae::CORE_EVENT_CLASS, mac_ae::OPEN_APPLICATION)
            .as_ref()
            .expect("NSAppleEventDescriptor");
        let type_prop: *mut AnyObject = msg_send![
            class!(NSAppleEventDescriptor),
            descriptorWithTypeCode: mac_ae::LAUNCHED_AS_LOGIN_ITEM
        ];
        let _: () = msg_send![
            type_ev,
            setParamDescriptor: type_prop,
            forKeyword: mac_ae::PROP_DATA_KEYWORD
        ];
        assert_eq!(classify_apple_event(Some(type_ev)), LaunchReason::LoginItem);

        // Attribute descriptor fallback.
        let attr_ev = make_event(mac_ae::CORE_EVENT_CLASS, mac_ae::OPEN_APPLICATION)
            .as_ref()
            .expect("NSAppleEventDescriptor");
        let attr_prop: *mut AnyObject = msg_send![
            class!(NSAppleEventDescriptor),
            descriptorWithEnumCode: mac_ae::LAUNCHED_AS_LOGIN_ITEM
        ];
        let _: () = msg_send![
            attr_ev,
            setAttributeDescriptor: attr_prop,
            forKeyword: mac_ae::PROP_DATA_KEYWORD
        ];
        assert_eq!(classify_apple_event(Some(attr_ev)), LaunchReason::LoginItem);
    });
}
