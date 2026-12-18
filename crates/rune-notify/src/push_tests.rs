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

fn p256_uncompressed(x_hex: &str, y_hex: &str) -> [u8; VAPID_PUBLIC_KEY_LEN] {
    let mut out = [0u8; VAPID_PUBLIC_KEY_LEN];
    out[0] = 0x04;
    for (i, slot) in out[1..33].iter_mut().enumerate() {
        *slot = u8::from_str_radix(&x_hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    for (i, slot) in out[33..65].iter_mut().enumerate() {
        *slot = u8::from_str_radix(&y_hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    out
}

#[test]
fn vapid_public_key_decoding_enforces_uncompressed_p256() {
    // Official NIST P-256 base point G, 2G, and -G = (Gx, p - Gy).
    let gx = "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296";
    let gy = "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5";
    let g2x = "7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978";
    let g2y = "07775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1";
    let neg_gy = "b01cbd1c01e58065711814b583f061e9d431cca994cea1313449bf97c840ae0a";
    let p_hex = "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff";
    let key = p256_uncompressed(gx, gy);
    let unpadded = encode_base64url(&key);
    assert_eq!(unpadded.len(), 87);
    assert_eq!(decode_vapid_public_key(&unpadded).unwrap(), key);
    assert_eq!(
        decode_vapid_public_key(&format!("{unpadded}=")).unwrap(),
        key
    );
    assert_eq!(
        decode_vapid_public_key(&encode_base64url(&p256_uncompressed(g2x, g2y))).unwrap(),
        p256_uncompressed(g2x, g2y)
    );
    assert_eq!(
        decode_vapid_public_key(&encode_base64url(&p256_uncompressed(gx, neg_gy))).unwrap(),
        p256_uncompressed(gx, neg_gy)
    );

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
    // Off-curve point (Gy + 1), synthetic non-curve bytes, x >= p, y >= p, and (0, 0).
    let mut off_curve = key;
    off_curve[64] = off_curve[64].wrapping_add(1);
    let mut synthetic = [0u8; VAPID_PUBLIC_KEY_LEN];
    synthetic[0] = 0x04;
    for (i, slot) in synthetic[1..].iter_mut().enumerate() {
        *slot = (i as u8).wrapping_mul(7).wrapping_add(1);
    }
    let zero = [0x04u8].into_iter().chain([0u8; 64]).collect::<Vec<_>>();
    for invalid in [
        off_curve.as_slice(),
        synthetic.as_slice(),
        p256_uncompressed(p_hex, gy).as_slice(),
        p256_uncompressed(gx, p_hex).as_slice(),
        zero.as_slice(),
    ] {
        assert!(
            matches!(
                decode_vapid_public_key(&encode_base64url(invalid)),
                Err(PushError::Failed(_))
            ),
            "expected off-curve VAPID key rejection"
        );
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
    for good in [
        ep,
        "https://push.example.com:8443/v1?k=1",
        "https://[::1]/push",
        "https://[::1]:443/push",
        "https://[2001:db8::1]/push",
        "HTTPS://EXAMPLE.COM:443",
        "https://example.com/push?a=@b",
    ] {
        assert_eq!(
            validate_endpoint(good).unwrap(),
            good,
            "expected valid endpoint {good:?}"
        );
    }
    for bad in [
        "",
        "http://example.com/push",
        "javascript:alert(1)",
        "https://",
        "https:///x",
        "https:///path",
        "https://?q=1",
        "https://#frag",
        "https://:443/path",
        "https://@/push",
        "https://user:pass@example.com/push",
        "https://example.com:/push",
        "https://example.com:0/push",
        "https://example.com:65536/push",
        "https://example.com:abc/push",
        "https://example.com:+443/push",
        "https://[]/push",
        "https://[::1/push",
        "https://[::1]foo/push",
        "https://[::1]:/push",
        "https://[invalid]/push",
        "https://[:::]/push",
        "https://::1/push",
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
