use super::android_format::{
    API_ARE_NOTIFICATIONS_ENABLED, API_INTENT_IDENTIFIER, API_NOTIFICATION_CHANNELS,
    API_PENDING_INTENT_IMMUTABLE, API_POST_NOTIFICATIONS, CHANNEL_ID_DEFAULT, CHANNEL_ID_SILENT,
    ChannelPriority, DEFAULT_CHANNEL_NAME, DEFAULT_NONE, DEFAULT_SOUND,
    FALLBACK_SMALL_ICON_RES_ID, FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY, IMPORTANCE_DEFAULT,
    IMPORTANCE_FOREGROUND, IMPORTANCE_HIGH, IMPORTANCE_LOW, IMPORTANCE_MIN, IMPORTANCE_NONE,
    INTENT_FLAG_ACTIVITY_CLEAR_TOP, INTENT_FLAG_ACTIVITY_NEW_TASK,
    INTENT_FLAG_ACTIVITY_SINGLE_TOP, IntentTapInput, MAX_CHANNEL_NAME_LEN, MAX_INFO_ENTRIES,
    MAX_PAYLOAD_BYTES, PENDING_INTENT_FLAG_IMMUTABLE, PENDING_INTENT_FLAG_UPDATE_CURRENT,
    PERMISSION_DENIED, PERMISSION_GRANTED, POST_NOTIFICATIONS_PERMISSION, PermissionProbe,
    PermissionRequestAction, PRIORITY_DEFAULT, PRIORITY_HIGH, PRIORITY_LOW, PRIORITY_MIN,
    REQUEST_CODE_POST_NOTIFICATIONS, TapInbox, decode_payload, default_channel_id,
    default_channels, encode_payload, extract_tap, is_interrupted_permission_result,
    is_process_foreground, legacy_defaults, needs_notification_channel, pending_intent_flags,
    permission_from_request_result, plan_permission_request, request_code_for_id,
    requires_runtime_post_permission, resolve_permission, resolve_small_icon,
    sanitize_channel_name, supports_are_notifications_enabled, supports_intent_identifier,
    tap_dedup_key, tap_intent_flags,
};
use super::android_format::{
    API_ACTIVE_NOTIFICATIONS, API_NOTIFICATION_GROUPS, CHANNEL_ID_URGENT, CHANNEL_ID_URGENT_SILENT,
    channel_id_for, legacy_defaults_for, supports_active_notifications,
    supports_notification_groups,
};
use super::{ACTION, Click, Permission, Urgency};

#[test]
fn channel_id_and_priority_mapping() {
    assert_eq!(default_channel_id(false), CHANNEL_ID_SILENT);
    assert_eq!(default_channel_id(true), CHANNEL_ID_DEFAULT);
    assert_ne!(CHANNEL_ID_SILENT, CHANNEL_ID_DEFAULT);

    assert_eq!(ChannelPriority::from_sound(false), ChannelPriority::Low);
    assert_eq!(ChannelPriority::from_sound(true), ChannelPriority::Default);

    assert_eq!(IMPORTANCE_NONE, 0);
    assert_eq!(ChannelPriority::Min.importance(), IMPORTANCE_MIN);
    assert_eq!(ChannelPriority::Low.importance(), IMPORTANCE_LOW);
    assert_eq!(ChannelPriority::Default.importance(), IMPORTANCE_DEFAULT);
    assert_eq!(ChannelPriority::High.importance(), IMPORTANCE_HIGH);

    assert_eq!(ChannelPriority::Min.legacy_priority(), PRIORITY_MIN);
    assert_eq!(ChannelPriority::Low.legacy_priority(), PRIORITY_LOW);
    assert_eq!(ChannelPriority::Default.legacy_priority(), PRIORITY_DEFAULT);
    assert_eq!(ChannelPriority::High.legacy_priority(), PRIORITY_HIGH);

    assert!(!ChannelPriority::Min.allows_sound());
    assert!(!ChannelPriority::Low.allows_sound());
    assert!(ChannelPriority::Default.allows_sound());
    assert!(ChannelPriority::High.allows_sound());

    assert_eq!(legacy_defaults(false), DEFAULT_NONE);
    assert_eq!(legacy_defaults(true), DEFAULT_SOUND);
}

#[test]
fn default_channels_reflect_silent_default_and_sanitize_name() {
    let unnamed = default_channels(None);
    assert_eq!(unnamed[0].id, CHANNEL_ID_SILENT);
    assert_eq!(unnamed[0].name, "Notifications (Silent)");
    assert_eq!(unnamed[0].priority, ChannelPriority::Low);
    assert!(!unnamed[0].sound);
    assert!(!unnamed[0].vibration);
    assert!(unnamed[0].show_badge);

    assert_eq!(unnamed[1].id, CHANNEL_ID_DEFAULT);
    assert_eq!(unnamed[1].name, "Notifications");
    assert_eq!(unnamed[1].priority, ChannelPriority::Default);
    assert!(unnamed[1].sound);
    assert!(unnamed[1].vibration);
    assert!(unnamed[1].show_badge);

    let named = default_channels(Some("  Code\x00Nomad\n\t "));
    assert_eq!(named[0].id, CHANNEL_ID_SILENT);
    assert_eq!(named[0].name, "CodeNomad (Silent)");
    assert_eq!(named[1].id, CHANNEL_ID_DEFAULT);
    assert_eq!(named[1].name, "CodeNomad");

    assert_eq!(sanitize_channel_name(Some("   \r\n\x07  ")), DEFAULT_CHANNEL_NAME);
    let long = "é".repeat(MAX_CHANNEL_NAME_LEN + 25);
    assert_eq!(sanitize_channel_name(Some(&long)).chars().count(), MAX_CHANNEL_NAME_LEN);
}

#[test]
fn api_level_feature_gates_match_android_versions() {
    assert!(!supports_are_notifications_enabled(API_ARE_NOTIFICATIONS_ENABLED - 1));
    assert!(supports_are_notifications_enabled(API_ARE_NOTIFICATIONS_ENABLED));

    assert!(!needs_notification_channel(API_NOTIFICATION_CHANNELS - 1));
    assert!(needs_notification_channel(API_NOTIFICATION_CHANNELS));

    assert!(!supports_intent_identifier(API_INTENT_IDENTIFIER - 1));
    assert!(supports_intent_identifier(API_INTENT_IDENTIFIER));

    assert!(!requires_runtime_post_permission(API_POST_NOTIFICATIONS - 1));
    assert!(requires_runtime_post_permission(API_POST_NOTIFICATIONS));

    assert_eq!(
        pending_intent_flags(API_PENDING_INTENT_IMMUTABLE - 1),
        PENDING_INTENT_FLAG_UPDATE_CURRENT
    );
    assert_eq!(
        pending_intent_flags(API_PENDING_INTENT_IMMUTABLE),
        PENDING_INTENT_FLAG_UPDATE_CURRENT | PENDING_INTENT_FLAG_IMMUTABLE
    );
    assert_eq!(
        pending_intent_flags(35),
        PENDING_INTENT_FLAG_UPDATE_CURRENT | PENDING_INTENT_FLAG_IMMUTABLE
    );

    assert_eq!(
        tap_intent_flags(true),
        INTENT_FLAG_ACTIVITY_SINGLE_TOP | INTENT_FLAG_ACTIVITY_CLEAR_TOP
    );
    assert_eq!(
        tap_intent_flags(false),
        INTENT_FLAG_ACTIVITY_SINGLE_TOP
            | INTENT_FLAG_ACTIVITY_CLEAR_TOP
            | INTENT_FLAG_ACTIVITY_NEW_TASK
    );
}

#[test]
fn permission_resolution_pre_api_33_uses_are_notifications_enabled() {
    for api in [21, 26, 30, 32] {
        let enabled = PermissionProbe {
            api_level: api,
            notifications_enabled: true,
            post_permission_granted: false,
            should_show_rationale: false,
            previously_requested: false,
        };
        assert_eq!(resolve_permission(enabled), Permission::Allowed);
        assert_eq!(
            plan_permission_request(enabled, true),
            PermissionRequestAction::ReturnImmediate(Permission::Allowed)
        );

        let disabled = PermissionProbe { notifications_enabled: false, ..enabled };
        assert_eq!(resolve_permission(disabled), Permission::Denied);
        assert_eq!(
            plan_permission_request(disabled, true),
            PermissionRequestAction::ReturnImmediate(Permission::Denied)
        );
    }
}

#[test]
fn permission_resolution_api_33_plus_distinguishes_not_determined_denied_and_allowed() {
    // Fresh install on Android 13+: `areNotificationsEnabled()` is false before the grant.
    let fresh = PermissionProbe {
        api_level: 33,
        notifications_enabled: false,
        post_permission_granted: false,
        should_show_rationale: false,
        previously_requested: false,
    };
    assert_eq!(resolve_permission(fresh), Permission::NotDetermined);
    assert_eq!(
        plan_permission_request(fresh, true),
        PermissionRequestAction::PromptRuntimePermission
    );
    assert_eq!(
        plan_permission_request(fresh, false),
        PermissionRequestAction::ReturnImmediate(Permission::NotDetermined)
    );

    // Denied once: rationale is true, so status is Denied and one re-prompt is permitted.
    let denied_once = PermissionProbe {
        should_show_rationale: true,
        previously_requested: true,
        ..fresh
    };
    assert_eq!(resolve_permission(denied_once), Permission::Denied);
    assert_eq!(
        plan_permission_request(denied_once, true),
        PermissionRequestAction::PromptRuntimePermission
    );

    // Denied permanently ("Don't ask again"): rationale false + previously_requested true.
    let denied_forever = PermissionProbe {
        should_show_rationale: false,
        previously_requested: true,
        ..fresh
    };
    assert_eq!(resolve_permission(denied_forever), Permission::Denied);
    assert_eq!(
        plan_permission_request(denied_forever, true),
        PermissionRequestAction::ReturnImmediate(Permission::Denied)
    );

    // Granted runtime permission + notifications enabled => Allowed.
    let allowed = PermissionProbe {
        api_level: 35,
        notifications_enabled: true,
        post_permission_granted: true,
        should_show_rationale: false,
        previously_requested: true,
    };
    assert_eq!(resolve_permission(allowed), Permission::Allowed);
    assert_eq!(
        plan_permission_request(allowed, true),
        PermissionRequestAction::ReturnImmediate(Permission::Allowed)
    );

    // Granted runtime permission bit, but master app toggle disabled in Settings => Denied.
    let master_off = PermissionProbe { notifications_enabled: false, ..allowed };
    assert_eq!(resolve_permission(master_off), Permission::Denied);
    assert_eq!(
        plan_permission_request(master_off, true),
        PermissionRequestAction::ReturnImmediate(Permission::Denied)
    );
}

#[test]
fn request_permissions_result_mapping() {
    assert_eq!(
        permission_from_request_result(
            REQUEST_CODE_POST_NOTIFICATIONS + 1,
            &[POST_NOTIFICATIONS_PERMISSION],
            &[PERMISSION_GRANTED],
            true,
        ),
        None
    );
    assert_eq!(
        permission_from_request_result(
            REQUEST_CODE_POST_NOTIFICATIONS,
            &[POST_NOTIFICATIONS_PERMISSION],
            &[PERMISSION_GRANTED],
            true,
        ),
        Some(Permission::Allowed)
    );
    assert_eq!(
        permission_from_request_result(
            REQUEST_CODE_POST_NOTIFICATIONS,
            &[POST_NOTIFICATIONS_PERMISSION],
            &[PERMISSION_GRANTED],
            false,
        ),
        Some(Permission::Denied)
    );
    assert_eq!(
        permission_from_request_result(
            REQUEST_CODE_POST_NOTIFICATIONS,
            &["android.permission.CAMERA", POST_NOTIFICATIONS_PERMISSION],
            &[PERMISSION_DENIED, PERMISSION_GRANTED],
            true,
        ),
        Some(Permission::Allowed)
    );
    assert_eq!(
        permission_from_request_result(
            REQUEST_CODE_POST_NOTIFICATIONS,
            &[POST_NOTIFICATIONS_PERMISSION],
            &[PERMISSION_DENIED],
            true,
        ),
        Some(Permission::Denied)
    );
    assert!(is_interrupted_permission_result(&[], &[]));
    assert!(is_interrupted_permission_result(&[POST_NOTIFICATIONS_PERMISSION], &[]));
    assert!(!is_interrupted_permission_result(
        &[POST_NOTIFICATIONS_PERMISSION],
        &[PERMISSION_DENIED]
    ));
}

#[test]
fn tap_activation_payload_roundtrips_arbitrary_utf8_and_delimiters() {
    let info = vec![
        ("session".to_owned(), "ses_42:with:colons".to_owned()),
        ("url".to_owned(), "https://example.com/a?x=1&y=2#frag".to_owned()),
        ("empty_val".to_owned(), String::new()),
        (String::new(), "empty_key".to_owned()),
        ("special".to_owned(), "line1\nline2\r\nnull\0byte".to_owned()),
        ("unicode".to_owned(), "日本語 🚀 👨‍👩‍👧‍👦".to_owned()),
        ("dup".to_owned(), "first".to_owned()),
        ("dup".to_owned(), "second".to_owned()),
    ];
    let encoded = encode_payload("notif:id/🚀\0-1", &info).expect("payload fits under cap");
    let decoded = decode_payload(&encoded).expect("payload decodes cleanly");
    assert_eq!(decoded.id, "notif:id/🚀\0-1");
    assert_eq!(decoded.info, info);

    let empty = encode_payload("", &[]).expect("empty payload encodes");
    assert_eq!(decode_payload(&empty), Some(Click { id: String::new(), info: Vec::new() }));
}

#[test]
fn tap_activation_payload_rejects_malformed_and_oversize_inputs() {
    assert_eq!(decode_payload(""), None);
    assert_eq!(decode_payload("rn2:1:a0:"), None);
    assert_eq!(decode_payload("rn1:-1:a0:"), None);
    assert_eq!(decode_payload("rn1:+1:a0:"), None);
    assert_eq!(decode_payload("rn1:5:abc0:"), None);
    assert_eq!(decode_payload("rn1:1:a0:trailing"), None);
    assert_eq!(decode_payload("rn1:1:a1:1:k"), None);
    // Mid-codepoint split inside a 4-byte emoji.
    assert_eq!(decode_payload("rn1:2:🚀0:"), None);
    assert_eq!(decode_payload(&format!("rn1:1:a{}:", MAX_INFO_ENTRIES + 1)), None);

    let too_many: Vec<(String, String)> =
        (0..=MAX_INFO_ENTRIES).map(|i| (format!("k{i}"), "v".to_owned())).collect();
    assert_eq!(encode_payload("id", &too_many), None);

    let huge = "x".repeat(MAX_PAYLOAD_BYTES);
    assert_eq!(encode_payload(&huge, &[]), None);
    assert_eq!(decode_payload(&format!("rn1:{}:{huge}0:", huge.len())), None);
}

#[test]
fn extract_tap_filters_recreation_and_recents_and_handles_fallback_id() {
    let payload = encode_payload("n-9", &[("room".to_owned(), "general".to_owned())]).unwrap();

    // Normal foreground / cold launch with action and nonce.
    let (click, dedup) = extract_tap(IntentTapInput {
        recreated: false,
        flags: 0,
        payload: Some(&payload),
        fallback_id: Some("ignored"),
        action: Some("open"),
        nonce: Some("77"),
    })
    .expect("valid tap");
    assert_eq!(click.id, "n-9");
    assert_eq!(click.get("room"), Some("general"));
    assert_eq!(click.action(), Some("open"));
    assert_eq!(dedup, tap_dedup_key("n-9", Some("open"), Some("77")));

    // Activity recreated on rotation (`savedInstanceState != null`): skipped.
    assert_eq!(
        extract_tap(IntentTapInput {
            recreated: true,
            flags: 0,
            payload: Some(&payload),
            fallback_id: None,
            action: None,
            nonce: Some("77"),
        }),
        None
    );

    // Relaunched from Android Recents: skipped.
    assert_eq!(
        extract_tap(IntentTapInput {
            recreated: false,
            flags: FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY | 0x1000_0000,
            payload: Some(&payload),
            fallback_id: None,
            action: None,
            nonce: Some("77"),
        }),
        None
    );

    // Custom host passing only `EXTRA_NOTIFICATION_ID`.
    let (fallback_click, no_dedup) = extract_tap(IntentTapInput {
        recreated: false,
        flags: 0,
        payload: None,
        fallback_id: Some("custom-id"),
        action: None,
        nonce: Some(""),
    })
    .expect("fallback ID accepted");
    assert_eq!(fallback_click, Click { id: "custom-id".to_owned(), info: Vec::new() });
    assert_eq!(no_dedup, None);

    // Does not duplicate ACTION when already embedded in payload info.
    let with_action =
        encode_payload("n-10", &[(ACTION.to_owned(), "reply".to_owned())]).unwrap();
    let (click, _) = extract_tap(IntentTapInput {
        recreated: false,
        flags: 0,
        payload: Some(&with_action),
        fallback_id: None,
        action: Some("reply"),
        nonce: None,
    })
    .unwrap();
    assert_eq!(click.info.iter().filter(|(k, _)| k == ACTION).count(), 1);
}

#[test]
fn tap_inbox_buffers_fifo_deduplicates_and_evicts_oldest() {
    let mut inbox = TapInbox::new(2);
    assert!(inbox.record_seen("k1".to_owned()));
    assert!(!inbox.record_seen("k1".to_owned()));

    inbox.push_unchecked(Click { id: "1".to_owned(), info: Vec::new() });
    inbox.push_unchecked(Click { id: "2".to_owned(), info: Vec::new() });
    inbox.push_unchecked(Click { id: "3".to_owned(), info: Vec::new() });
    assert_eq!(inbox.len(), 2);

    let drained: Vec<String> = inbox.drain().into_iter().map(|c| c.id).collect();
    assert_eq!(drained, vec!["2", "3"]);
    assert_eq!(inbox.len(), 0);
}

#[test]
fn small_icon_resolution_request_code_and_foreground_check() {
    assert_eq!(resolve_small_icon(42, 10, 20), 42);
    assert_eq!(resolve_small_icon(0, 10, 20), 10);
    assert_eq!(resolve_small_icon(0, 0, 20), 20);
    assert_eq!(resolve_small_icon(-1, 0, 0), FALLBACK_SMALL_ICON_RES_ID);

    let c1 = request_code_for_id("session-1");
    let c2 = request_code_for_id("session-2");
    assert!(c1 >= 0);
    assert!(c2 >= 0);
    assert_eq!(c1, request_code_for_id("session-1"));
    assert_ne!(c1, c2);

    assert!(is_process_foreground(IMPORTANCE_FOREGROUND));
    assert!(!is_process_foreground(200));
}

#[test]
fn android_contract_constants_are_distinct_and_non_empty() {
    use super::android_format::{
        ACTION_NOTIFICATION_CLICK, EXTRA_NOTIFICATION_ACTION, EXTRA_NOTIFICATION_ID,
        EXTRA_NOTIFICATION_NONCE, EXTRA_NOTIFICATION_PAYLOAD, NOTIFICATION_TAG_ID,
        PENDING_PERMISSION_CBS_MAX, PREF_POST_NOTIFICATIONS_REQUESTED, PREFS_NAME,
    };

    const { assert!(NOTIFICATION_TAG_ID == 0) };
    const { assert!(PENDING_PERMISSION_CBS_MAX >= 16) };
    const { assert!(!PREFS_NAME.is_empty()) };
    const { assert!(!PREF_POST_NOTIFICATIONS_REQUESTED.is_empty()) };
    const { assert!(!ACTION_NOTIFICATION_CLICK.is_empty()) };

    let extras = [
        EXTRA_NOTIFICATION_ID,
        EXTRA_NOTIFICATION_PAYLOAD,
        EXTRA_NOTIFICATION_ACTION,
        EXTRA_NOTIFICATION_NONCE,
    ];
    for (i, a) in extras.iter().enumerate() {
        assert!(a.starts_with("dev.rune.notify."));
        for b in &extras[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

#[test]
fn urgency_maps_android_channels_legacy_priority_and_group_api_gates() {
    assert_eq!(channel_id_for(false, Urgency::Low), CHANNEL_ID_SILENT);
    assert_eq!(channel_id_for(true, Urgency::Low), CHANNEL_ID_SILENT);
    assert_eq!(channel_id_for(false, Urgency::Normal), CHANNEL_ID_SILENT);
    assert_eq!(channel_id_for(true, Urgency::Normal), CHANNEL_ID_DEFAULT);
    assert_eq!(channel_id_for(false, Urgency::TimeSensitive), CHANNEL_ID_URGENT_SILENT);
    assert_eq!(channel_id_for(true, Urgency::TimeSensitive), CHANNEL_ID_URGENT);
    assert_eq!(channel_id_for(false, Urgency::Critical), CHANNEL_ID_URGENT_SILENT);
    assert_eq!(channel_id_for(true, Urgency::Critical), CHANNEL_ID_URGENT);

    assert_eq!(
        ChannelPriority::from_sound_and_urgency(true, Urgency::Low),
        ChannelPriority::Low
    );
    assert_eq!(
        ChannelPriority::from_sound_and_urgency(false, Urgency::Normal),
        ChannelPriority::Low
    );
    assert_eq!(
        ChannelPriority::from_sound_and_urgency(true, Urgency::Normal),
        ChannelPriority::Default
    );
    assert_eq!(
        ChannelPriority::from_sound_and_urgency(false, Urgency::TimeSensitive),
        ChannelPriority::High
    );
    assert_eq!(
        ChannelPriority::from_sound_and_urgency(true, Urgency::Critical),
        ChannelPriority::High
    );

    assert_eq!(legacy_defaults_for(true, Urgency::Low), DEFAULT_NONE);
    assert_eq!(legacy_defaults_for(true, Urgency::Normal), DEFAULT_SOUND);
    assert_eq!(legacy_defaults_for(false, Urgency::Critical), DEFAULT_NONE);
    assert_eq!(legacy_defaults_for(true, Urgency::Critical), DEFAULT_SOUND);

    let channels = default_channels(Some("Rune"));
    assert_eq!(channels.len(), 4);
    assert_eq!(channels[2].id, CHANNEL_ID_URGENT);
    assert_eq!(channels[2].priority, ChannelPriority::High);
    assert!(channels[2].sound);
    assert_eq!(channels[3].id, CHANNEL_ID_URGENT_SILENT);
    assert_eq!(channels[3].priority, ChannelPriority::High);
    assert!(!channels[3].sound);

    assert!(!supports_notification_groups(API_NOTIFICATION_GROUPS - 1));
    assert!(supports_notification_groups(API_NOTIFICATION_GROUPS));
    assert!(!supports_active_notifications(API_ACTIVE_NOTIFICATIONS - 1));
    assert!(supports_active_notifications(API_ACTIVE_NOTIFICATIONS));
}

#[test]
fn android_timeout_after_is_api_26_gated_and_clamped() {
    use std::time::Duration;
    use super::android_format::{supports_timeout_after, timeout_after_ms};

    assert!(!supports_timeout_after(25));
    assert!(supports_timeout_after(26));
    assert!(supports_timeout_after(34));

    assert_eq!(timeout_after_ms(None), None);
    assert_eq!(timeout_after_ms(Some(Duration::ZERO)), None);
    assert_eq!(timeout_after_ms(Some(Duration::from_nanos(1))), Some(1));
    assert_eq!(timeout_after_ms(Some(Duration::from_secs(45))), Some(45_000));
    assert_eq!(timeout_after_ms(Some(Duration::MAX)), Some(i64::MAX));
}

#[test]
fn android_bitmap_bounds_within_limit_rejects_zero_negative_and_oversized() {
    use super::android_format::bitmap_bounds_within_limit;
    use super::MAX_IMAGE_DIMENSION;

    let max = MAX_IMAGE_DIMENSION as i32;
    assert!(bitmap_bounds_within_limit(1, 1));
    assert!(bitmap_bounds_within_limit(max, max));
    assert!(!bitmap_bounds_within_limit(0, 10));
    assert!(!bitmap_bounds_within_limit(10, 0));
    assert!(!bitmap_bounds_within_limit(-1, -1));
    assert!(!bitmap_bounds_within_limit(max + 1, 1));
    assert!(!bitmap_bounds_within_limit(1, max + 1));
    assert!(!bitmap_bounds_within_limit(i32::MAX, i32::MAX));
}

#[test]
fn android_thread_name_modified_utf8_encoding_and_truncation() {
    use super::android_format::encode_modified_utf8_thread_name;

    let encode = |raw: &[u8; 16]| -> Option<Vec<u8>> {
        let mut out = [0xAAu8; 32];
        let ptr = encode_modified_utf8_thread_name(raw, &mut out)?;
        assert_eq!(ptr, out.as_mut_ptr().cast());
        let nul = out
            .iter()
            .position(|&b| b == 0)
            .expect("encoded name must be NUL-terminated");
        Some(out[..nul].to_vec())
    };
    let comm = |src: &[u8]| -> [u8; 16] {
        let mut buf = [0u8; 16];
        let n = src.len().min(buf.len());
        buf[..n].copy_from_slice(&src[..n]);
        buf
    };

    // Pure ASCII, 15-byte max, empty -> None, non-NUL 16-byte clamp.
    assert_eq!(encode(&comm(b"notify-worker")), Some(b"notify-worker".to_vec()));
    assert_eq!(encode(&comm(b"0123456789abcde")), Some(b"0123456789abcde".to_vec()));
    assert_eq!(encode(&[0u8; 16]), None);
    assert_eq!(encode(&[b'z'; 16]), Some(vec![b'z'; 15]));

    // Mid-2-byte, mid-3-byte, and mid-4-byte UTF-8 kernel truncation at byte 15.
    let mut mid2 = [0u8; 16];
    mid2[..14].copy_from_slice(b"notify-worker-");
    mid2[14] = 0xC3;
    assert_eq!(encode(&mid2), Some(b"notify-worker-".to_vec()));

    let mut mid3 = [0u8; 16];
    mid3[..13].copy_from_slice(b"notify-queue-");
    mid3[13..15].copy_from_slice(&[0xE2, 0x80]);
    assert_eq!(encode(&mid3), Some(b"notify-queue-".to_vec()));

    let mut mid4 = [0u8; 16];
    mid4[..12].copy_from_slice(b"notify-task-");
    mid4[12..15].copy_from_slice(&[0xF0, 0x9F, 0xA6]);
    assert_eq!(encode(&mid4), Some(b"notify-task-".to_vec()));

    // Supplementary 4-byte emoji -> 6-byte CESU-8 surrogate pairs, zero 0xF0.. bytes.
    const CRAB_CESU8: [u8; 6] = [0xED, 0xA0, 0xBE, 0xED, 0xB6, 0x80];
    let mut expected = CRAB_CESU8.to_vec();
    expected.extend_from_slice(b"-worker");
    let crab_worker = encode(&comm("🦀-worker".as_bytes())).expect("emoji worker should encode");
    assert_eq!(crab_worker, expected);
    assert!(!crab_worker.iter().any(|&b| b >= 0xF0));

    let three = encode(&comm("🦀🦀🦀".as_bytes())).expect("three emojis should encode");
    assert_eq!(three.len(), 18);
    assert_eq!(three, [CRAB_CESU8, CRAB_CESU8, CRAB_CESU8].concat());
    assert!(!three.iter().any(|&b| b >= 0xF0));
}

#[test]
fn shared_rune_core_notify_constants_match_android_format() {
    assert_eq!(
        REQUEST_CODE_POST_NOTIFICATIONS,
        rune_core::android_jni::REQUEST_CODE_POST_NOTIFICATIONS,
    );
    assert_eq!(
        FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY,
        rune_core::android_jni::FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY,
    );
    assert_eq!(
        MAX_PAYLOAD_BYTES,
        rune_core::android_jni::MAX_NOTIFY_PAYLOAD_BYTES,
    );
    assert_eq!(
        super::android_format::PENDING_CLICKS_MAX,
        rune_core::android_jni::MAX_PENDING_NOTIFY_TAPS,
    );
}

fn decode_hex_utf8(hex: &str) -> String {
    assert_eq!(hex.len() % 2, 0, "hex payload length must be even");
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for chunk in hex.as_bytes().chunks_exact(2) {
        let s = std::str::from_utf8(chunk).expect("valid ASCII hex");
        bytes.push(u8::from_str_radix(s, 16).expect("valid hex byte"));
    }
    String::from_utf8(bytes).expect("Kotlin payload must be valid UTF-8")
}

#[test]
fn kotlin_notification_contract_matches_rust_constants() {
    use super::android_format::{
        EXTRA_NOTIFICATION_ACTION, EXTRA_NOTIFICATION_ID, EXTRA_NOTIFICATION_NONCE,
        EXTRA_NOTIFICATION_PAYLOAD, PAYLOAD_VERSION_PREFIX,
    };

    let payload_kt =
        include_str!("../../rune/android/src/main/java/dev/rune/RuneNotificationPayload.kt");
    let notifications_kt =
        include_str!("../../rune/android/src/main/java/dev/rune/RuneNotifications.kt");
    let view_kt = include_str!("../../rune/android/src/main/java/dev/rune/RuneView.kt");
    let test_kt =
        include_str!("../../rune/android/src/test/java/dev/rune/RuneNotificationPayloadTest.kt");

    // Wire-format prefix and limits derived from Rust constants so any drift fails on every host.
    let prefix_decl =
        format!("const val PAYLOAD_VERSION_PREFIX: String = \"{PAYLOAD_VERSION_PREFIX}\"");
    assert!(
        payload_kt.contains(&prefix_decl),
        "RuneNotificationPayload.kt missing `{prefix_decl}`",
    );
    let entries_decl = format!("const val MAX_INFO_ENTRIES: Int = {MAX_INFO_ENTRIES}");
    assert!(
        payload_kt.contains(&entries_decl),
        "RuneNotificationPayload.kt missing `{entries_decl}`",
    );
    assert_eq!(MAX_PAYLOAD_BYTES % 1024, 0);
    let bytes_decl_kib =
        format!("const val MAX_PAYLOAD_BYTES: Int = {} * 1024", MAX_PAYLOAD_BYTES / 1024);
    let bytes_decl_raw = format!("const val MAX_PAYLOAD_BYTES: Int = {MAX_PAYLOAD_BYTES}");
    assert!(
        payload_kt.contains(&bytes_decl_kib) || payload_kt.contains(&bytes_decl_raw),
        "RuneNotificationPayload.kt missing MAX_PAYLOAD_BYTES matching {MAX_PAYLOAD_BYTES}",
    );

    for (const_name, value) in [
        ("EXTRA_NOTIFICATION_ID", EXTRA_NOTIFICATION_ID),
        ("EXTRA_NOTIFICATION_PAYLOAD", EXTRA_NOTIFICATION_PAYLOAD),
        ("EXTRA_NOTIFICATION_ACTION", EXTRA_NOTIFICATION_ACTION),
        ("EXTRA_NOTIFICATION_NONCE", EXTRA_NOTIFICATION_NONCE),
    ] {
        let decl = format!("const val {const_name}: String = \"{value}\"");
        assert!(payload_kt.contains(&decl), "RuneNotificationPayload.kt missing `{decl}`");
        assert!(
            view_kt.contains(&format!("RuneNotificationPayload.{const_name}")),
            "RuneView.kt must reference RuneNotificationPayload.{const_name}",
        );
    }

    for (const_name, value) in [
        ("API_PENDING_INTENT_IMMUTABLE", API_PENDING_INTENT_IMMUTABLE),
        ("API_INTENT_IDENTIFIER", API_INTENT_IDENTIFIER),
    ] {
        let decl = format!("const val {const_name}: Int = {value}");
        assert!(payload_kt.contains(&decl), "RuneNotificationPayload.kt missing `{decl}`");
    }
    for (const_name, value) in [
        ("INTENT_FLAG_ACTIVITY_CLEAR_TOP", INTENT_FLAG_ACTIVITY_CLEAR_TOP),
        ("INTENT_FLAG_ACTIVITY_NEW_TASK", INTENT_FLAG_ACTIVITY_NEW_TASK),
        ("INTENT_FLAG_ACTIVITY_SINGLE_TOP", INTENT_FLAG_ACTIVITY_SINGLE_TOP),
        ("PENDING_INTENT_FLAG_IMMUTABLE", PENDING_INTENT_FLAG_IMMUTABLE),
        ("PENDING_INTENT_FLAG_UPDATE_CURRENT", PENDING_INTENT_FLAG_UPDATE_CURRENT),
    ] {
        let decl = format!("const val {const_name}: Int = 0x{value:08x}");
        assert!(payload_kt.contains(&decl), "RuneNotificationPayload.kt missing `{decl}`");
    }

    assert!(notifications_kt.contains("object RuneNotifications"));
    assert!(notifications_kt.contains("fun tapIntent("));
    assert!(notifications_kt.contains("fun buildTapIntent("));
    assert!(!notifications_kt.contains("System.loadLibrary"));
    assert!(!notifications_kt.contains("androidx."));
    assert!(test_kt.contains("RuneNotificationPayload.vectors.txt"));
}

#[test]
fn kotlin_golden_vectors_decode_and_roundtrip_in_rust() {
    let golden =
        include_str!("../../rune/android/src/test/java/dev/rune/RuneNotificationPayload.vectors.txt");
    let max_entries_info: Vec<(String, String)> = (0..MAX_INFO_ENTRIES)
        .map(|i| (format!("k{i}"), format!("v{i}")))
        .collect();

    let mut payload_cases_seen = 0usize;
    let mut pending_flags_seen = 0usize;
    for line in golden.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        match cols.first().copied() {
            Some("PAYLOAD") => {
                assert_eq!(cols.len(), 6, "malformed PAYLOAD vector line");
                let case_name = cols[1];
                let kt_req_code: i32 = cols[2].parse().expect("valid request code");
                let kt_service_flags: i32 = cols[3].parse().expect("valid service flags");
                let kt_activity_flags: i32 = cols[4].parse().expect("valid activity flags");
                let kt_payload = decode_hex_utf8(cols[5]);

                let (expected_id, expected_info): (&str, Vec<(String, String)>) = match case_name {
                    "empty" => ("", Vec::new()),
                    "push_basic" => (
                        "push-42",
                        vec![
                            ("thread".to_owned(), "thr_99".to_owned()),
                            ("sender".to_owned(), "Alice".to_owned()),
                        ],
                    ),
                    "utf8_and_delimiters" => (
                        "notif:id/🚀\0-1",
                        vec![
                            ("session".to_owned(), "ses_42:with:colons".to_owned()),
                            ("url".to_owned(), "https://example.com/a?x=1&y=2#frag".to_owned()),
                            ("empty_val".to_owned(), String::new()),
                            (String::new(), "empty_key".to_owned()),
                            ("special".to_owned(), "line1\nline2\r\nnull\0byte".to_owned()),
                            ("unicode".to_owned(), "日本語 🚀 👨‍👩‍👧‍👦".to_owned()),
                        ],
                    ),
                    "max_entries" => ("max-entries", max_entries_info.clone()),
                    other => panic!("unexpected vector case: {other}"),
                };

                // Kotlin-encoded payload decodes cleanly in Rust and matches Rust's encoder byte-for-byte.
                let decoded = decode_payload(&kt_payload).unwrap_or_else(|| {
                    panic!("Rust decode_payload rejected Kotlin vector `{case_name}`")
                });
                assert_eq!(decoded.id, expected_id, "decoded id mismatch for `{case_name}`");
                assert_eq!(decoded.info, expected_info, "decoded info mismatch for `{case_name}`");
                assert_eq!(
                    encode_payload(expected_id, &expected_info).as_deref(),
                    Some(kt_payload.as_str()),
                    "Kotlin and Rust encodings diverged for `{case_name}`",
                );

                // Full cold/warm tap extraction works with Kotlin's flags, payload, and fallback ID.
                assert_eq!(kt_service_flags, tap_intent_flags(false));
                assert_eq!(kt_activity_flags, tap_intent_flags(true));
                assert_eq!(kt_req_code, request_code_for_id(expected_id));

                let (extracted, dedup) = extract_tap(IntentTapInput {
                    recreated: false,
                    flags: kt_service_flags as u32,
                    payload: Some(&kt_payload),
                    fallback_id: Some(expected_id),
                    action: None,
                    nonce: Some("golden-nonce"),
                })
                .unwrap_or_else(|| panic!("extract_tap rejected Kotlin vector `{case_name}`"));
                assert_eq!(extracted, decoded);
                assert_eq!(dedup, tap_dedup_key(expected_id, None, Some("golden-nonce")));
                assert!(dedup.is_some());

                // Action button extra propagates to Click::action() without breaking dedup.
                let (with_action, action_dedup) = extract_tap(IntentTapInput {
                    recreated: false,
                    flags: kt_service_flags as u32,
                    payload: Some(&kt_payload),
                    fallback_id: Some(expected_id),
                    action: Some("reply"),
                    nonce: Some("golden-nonce"),
                })
                .expect("extract_tap with action");
                assert_eq!(with_action.id, expected_id);
                assert_eq!(with_action.action(), Some("reply"));
                assert_eq!(
                    action_dedup,
                    tap_dedup_key(expected_id, Some("reply"), Some("golden-nonce")),
                );

                payload_cases_seen += 1;
            }
            Some("PENDING_FLAGS") => {
                assert_eq!(cols.len(), 3);
                let api: i32 = cols[1].parse().expect("valid api level");
                let kt_flags: i32 = cols[2].parse().expect("valid pending flags");
                assert_eq!(kt_flags, pending_intent_flags(api), "pending flags for API {api}");
                pending_flags_seen += 1;
            }
            other => panic!("unexpected vector record: {other:?}"),
        }
    }
    assert_eq!(payload_cases_seen, 4, "expected all 4 Kotlin golden payload vectors");
    assert_eq!(pending_flags_seen, 5, "expected all 5 PendingIntent API-level vectors");
}
