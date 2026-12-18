#![forbid(unsafe_code)]

use crate::push::{
    VAPID_PUBLIC_KEY_LEN, build_subscription, classify_js_subscribe_error,
    classify_permission_for_push, decode_base64url, decode_vapid_public_key, encode_base64url,
    format_js_error, is_push_supported, keys_match, validate_endpoint,
};
use crate::{
    Permission, PushError, PushSubscription, current_push_subscription, push_supported,
    subscribe_push, unsubscribe_push,
};

#[test]
fn base64url_round_trips_and_rejects_malformed_inputs() {
    // RFC 4648 §10 test vectors (unpadded base64url).
    let vectors = [
        (b"".as_slice(), ""),
        (b"f", "Zg"),
        (b"fo", "Zm8"),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg"),
        (b"fooba", "Zm9vYmE"),
        (b"foobar", "Zm9vYmFy"),
        (&[0xfb, 0xff, 0xbf], "-_-_"),
    ];
    for (raw, enc) in vectors {
        assert_eq!(encode_base64url(raw), enc);
        assert_eq!(decode_base64url(enc).unwrap(), raw);
    }
    // Canonical trailing padding is accepted and normalized on encode.
    assert_eq!(decode_base64url("Zg==").unwrap(), b"f");
    assert_eq!(decode_base64url("Zm8=").unwrap(), b"fo");

    // Exhaustive lengths 0..=68 round-trip cleanly.
    for len in 0..=68 {
        let data: Vec<u8> = (0..len).map(|i| (i * 37 + 13) as u8).collect();
        let encoded = encode_base64url(&data);
        assert!(!encoded.contains(['+', '/', '=']));
        assert_eq!(decode_base64url(&encoded).unwrap(), data);
    }

    for bad in [
        "=", "==", "====", "A", "Zg=", "Zg===", "Zm9v=", "A=AA", "ab+c", "ab/c", "ab c", "AB",
        "AAB",
    ] {
        assert!(decode_base64url(bad).is_err(), "expected error for {bad:?}");
    }
}

#[test]
fn vapid_public_key_decoding_enforces_uncompressed_p256() {
    let mut key = [0u8; VAPID_PUBLIC_KEY_LEN];
    key[0] = 0x04;
    for (i, slot) in key[1..].iter_mut().enumerate() {
        *slot = (i as u8).wrapping_mul(7).wrapping_add(1);
    }
    let unpadded = encode_base64url(&key);
    assert_eq!(unpadded.len(), 87);
    assert_eq!(decode_vapid_public_key(&unpadded).unwrap(), key);

    let padded = format!("{unpadded}=");
    assert_eq!(decode_vapid_public_key(&padded).unwrap(), key);

    assert!(decode_vapid_public_key("").is_err());
    assert!(decode_vapid_public_key(&encode_base64url(&key[..64])).is_err());
    let mut too_long = key.to_vec();
    too_long.push(0x99);
    assert!(decode_vapid_public_key(&encode_base64url(&too_long)).is_err());

    for bad_prefix in [0x00, 0x02, 0x03, 0xff] {
        let mut bad = key;
        bad[0] = bad_prefix;
        assert!(decode_vapid_public_key(&encode_base64url(&bad)).is_err());
    }
    assert!(matches!(
        decode_vapid_public_key("not+valid"),
        Err(PushError::Failed(_))
    ));
}

#[test]
fn support_endpoint_subscription_and_json_escaping() {
    assert!(is_push_supported(true, Some(true), true, true, true));
    assert!(!is_push_supported(false, Some(true), true, true, true));
    assert!(!is_push_supported(true, Some(false), true, true, true));
    assert!(!is_push_supported(true, None, true, true, true));
    assert!(!is_push_supported(true, Some(true), false, true, true));
    assert!(!is_push_supported(true, Some(true), true, false, true));
    assert!(!is_push_supported(true, Some(true), true, true, false));

    let ep = "https://fcm.googleapis.com/fcm/send/abc-123";
    assert_eq!(validate_endpoint(ep).unwrap(), ep);
    for bad in [
        "",
        "http://example.com/push",
        "javascript:alert(1)",
        "https://",
        "https:///x",
        "https://ex.com/\n",
        "https://ex.com/ a",
    ] {
        assert!(
            validate_endpoint(bad).is_err(),
            "expected endpoint error for {bad:?}"
        );
    }

    // Normalizes padded JSON keys and falls back to raw `getKey` bytes when JSON keys are missing or non-base64url.
    let sub = build_subscription(
        Some(ep),
        Some("Zm8="),
        Some("legacy+key"),
        None,
        Some(b"foobar"),
    )
    .unwrap();
    assert_eq!(
        sub,
        PushSubscription {
            endpoint: ep.into(),
            p256dh: "Zm8".into(),
            auth: "Zm9vYmFy".into(),
        },
    );
    assert!(build_subscription(None, Some("Zm8"), Some("Zm8"), None, None).is_err());
    assert!(build_subscription(Some(ep), Some(""), Some("Zm8"), Some(&[]), None).is_err());
    assert!(build_subscription(Some(ep), Some("Zm8"), None, None, None).is_err());

    let tricky = PushSubscription {
        endpoint: "https://example.com/a\"b\\c\nd".into(),
        p256dh: "key_1".into(),
        auth: "auth-2\u{0001}".into(),
    };
    assert_eq!(
        tricky.to_json(),
        r#"{"endpoint":"https://example.com/a\"b\\c\nd","keys":{"p256dh":"key_1","auth":"auth-2\u0001"}}"#,
    );
}

#[test]
fn permission_js_error_classification_and_key_matching() {
    assert_eq!(classify_permission_for_push(Permission::Allowed), Ok(()));
    assert_eq!(
        classify_permission_for_push(Permission::Provisional),
        Ok(())
    );
    assert_eq!(
        classify_permission_for_push(Permission::Denied),
        Err(PushError::Denied)
    );
    assert_eq!(
        classify_permission_for_push(Permission::NotDetermined),
        Err(PushError::Dismissed)
    );
    assert!(
        classify_permission_for_push(Permission::Unavailable)
            .unwrap_err()
            .is_unsupported()
    );

    assert_eq!(
        classify_js_subscribe_error(Some("NotAllowedError"), Some("blocked")),
        PushError::Denied
    );
    assert!(classify_js_subscribe_error(Some("NotSupportedError"), Some("off")).is_unsupported());
    assert_eq!(
        classify_js_subscribe_error(Some("AbortError"), Some("network")),
        PushError::Failed("AbortError: network".into()),
    );
    assert_eq!(format_js_error(None, None), "unknown browser error");
    assert_eq!(PushError::Denied.to_string(), "Web Push permission denied");
    assert_eq!(
        PushError::Dismissed.to_string(),
        "Web Push permission prompt dismissed"
    );

    let mut k1 = [0x04u8; VAPID_PUBLIC_KEY_LEN];
    let mut k2 = k1;
    k1[1] = 1;
    k2[1] = 2;
    assert!(keys_match(Some(&k1), &k1));
    assert!(!keys_match(Some(&k2), &k1));
    assert!(!keys_match(None, &k1));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn non_web_targets_report_unsupported_and_catch_callback_panics() {
    use std::sync::{Arc, Mutex};

    assert!(!push_supported());

    let sub_res = Arc::new(Mutex::new(None));
    let sub_slot = Arc::clone(&sub_res);
    subscribe_push("invalid", move |r| *sub_slot.lock().unwrap() = Some(r));
    assert!(
        sub_res
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap_err()
            .is_unsupported()
    );

    let cur_res = Arc::new(Mutex::new(None));
    let cur_slot = Arc::clone(&cur_res);
    current_push_subscription(move |r| *cur_slot.lock().unwrap() = Some(r));
    assert!(
        cur_res
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap_err()
            .is_unsupported()
    );

    let unsub_res = Arc::new(Mutex::new(None));
    let unsub_slot = Arc::clone(&unsub_res);
    unsubscribe_push(move |r| *unsub_slot.lock().unwrap() = Some(r));
    assert!(
        unsub_res
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap_err()
            .is_unsupported()
    );

    subscribe_push("invalid", |_| panic!("callback panic must be caught"));
}
