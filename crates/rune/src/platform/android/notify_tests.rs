use rune_core::android_jni::{
    MAX_NOTIFY_PAYLOAD_BYTES, PendingAndroidNotifyTap, should_accept_notify_tap,
};

use super::links::IntentSource;
use super::notify::{
    EXTRA_NOTIFICATION_ACTION, EXTRA_NOTIFICATION_ID, EXTRA_NOTIFICATION_NONCE,
    EXTRA_NOTIFICATION_PAYLOAD, FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY, MAX_SHORT_EXTRA_UNITS,
    REQUEST_CODE_POST_NOTIFICATIONS, is_notification_permission_request,
    should_dispatch_tap_intent,
};

#[test]
fn request_code_matches_contract_and_does_not_collide_with_activity_codes() {
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");

    const DOCUMENT_PICK: i32 = 0x5255;
    const USER_PRESENCE: i32 = 0x5256;
    assert_eq!(REQUEST_CODE_POST_NOTIFICATIONS, 0x5257);
    assert_ne!(REQUEST_CODE_POST_NOTIFICATIONS, DOCUMENT_PICK);
    assert_ne!(REQUEST_CODE_POST_NOTIFICATIONS, USER_PRESENCE);

    assert!(activity_src.contains("private const val REQUEST_CODE_DOCUMENT_PICK: Int = 0x5255"));
    assert!(activity_src.contains("private const val REQUEST_CODE_USER_PRESENCE: Int = 0x5256"));
    assert!(activity_src.contains("const val REQUEST_CODE_POST_NOTIFICATIONS: Int = 0x5257"));
    assert!(view_src.contains("const val REQUEST_CODE_POST_NOTIFICATIONS: Int = 0x5257"));

    assert!(is_notification_permission_request(
        REQUEST_CODE_POST_NOTIFICATIONS
    ));
    assert!(!is_notification_permission_request(DOCUMENT_PICK));
    assert!(!is_notification_permission_request(USER_PRESENCE));
    assert!(!is_notification_permission_request(0));
    assert!(!is_notification_permission_request(1));
    assert!(!is_notification_permission_request(i32::MAX));
    assert!(!is_notification_permission_request(i32::MIN));
}

#[test]
fn tap_intent_filtering_rejects_recreated_history_and_unrelated_intents() {
    // Cold start with payload or fallback_id is dispatched.
    assert!(should_dispatch_tap_intent(
        IntentSource::Create { recreated: false },
        0,
        true,
        false,
    ));
    assert!(should_dispatch_tap_intent(
        IntentSource::Create { recreated: false },
        0,
        false,
        true,
    ));
    assert!(should_dispatch_tap_intent(
        IntentSource::Create { recreated: false },
        0,
        true,
        true,
    ));

    // Unrelated intents (ACTION_MAIN, ACTION_VIEW, ACTION_SEND) have neither extra.
    assert!(!should_dispatch_tap_intent(
        IntentSource::Create { recreated: false },
        0,
        false,
        false,
    ));
    assert!(!should_dispatch_tap_intent(
        IntentSource::NewIntent,
        0,
        false,
        false
    ));

    // Config-change or process-death recreation (savedInstanceState != null) must not replay.
    assert!(!should_dispatch_tap_intent(
        IntentSource::Create { recreated: true },
        0,
        true,
        true,
    ));

    // Recents relaunch (FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) must not replay on cold or warm start.
    assert!(!should_dispatch_tap_intent(
        IntentSource::Create { recreated: false },
        FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY,
        true,
        true,
    ));
    assert!(!should_dispatch_tap_intent(
        IntentSource::NewIntent,
        FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY | 0x1000_0000,
        true,
        true,
    ));

    // Warm onNewIntent with non-history flags is dispatched.
    assert!(should_dispatch_tap_intent(
        IntentSource::NewIntent,
        0x2400_0000,
        true,
        false,
    ));

    // Shared `rune-core` tap gate enforces the same history-flag and extra-presence contract.
    assert!(should_accept_notify_tap(&PendingAndroidNotifyTap {
        flags: 0x2000_0000,
        payload: Some("rn1:abc".to_owned()),
        ..Default::default()
    }));
    assert!(should_accept_notify_tap(&PendingAndroidNotifyTap {
        flags: 0,
        fallback_id: Some("msg-1".to_owned()),
        ..Default::default()
    }));
    assert!(!should_accept_notify_tap(
        &PendingAndroidNotifyTap::default()
    ));
    assert!(!should_accept_notify_tap(&PendingAndroidNotifyTap {
        flags: FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY,
        payload: Some("rn1:abc".to_owned()),
        fallback_id: Some("msg-1".to_owned()),
        ..Default::default()
    }));
}

#[test]
fn kotlin_and_jni_host_wire_notify_lifecycle_permissions_and_tap_intents() {
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let notify_src = include_str!("notify.rs");
    let host_jni_src = include_str!("host/jni.rs");
    let bridge_src = include_str!("bridge.rs");

    // 1. RuneActivity stages recreated launch flag before RuneView construction.
    let stage_pos = activity_src
        .find("RuneView.stageNotificationLaunch(savedInstanceState != null)")
        .expect("RuneActivity must stage savedInstanceState != null before constructing RuneView");
    let ctor_pos = activity_src
        .find("runeView = RuneView(this, nativeLibraryName(), hostToken)")
        .expect("RuneActivity constructs RuneView");
    assert!(stage_pos < ctor_pos);

    // 2. RuneActivity dispatches notification intents on cold start (savedInstanceState == null)
    //    and onNewIntent (after setIntent).
    let on_create_start = activity_src
        .find("override fun onCreate(")
        .expect("RuneActivity.onCreate");
    let on_create_end = activity_src[on_create_start..]
        .find("fun setBackGestureInterceptEnabled(")
        .expect("RuneActivity.onCreate end");
    let on_create = &activity_src[on_create_start..on_create_start + on_create_end];
    let saved_null = on_create
        .find("if (savedInstanceState == null)")
        .expect("savedInstanceState == null guard");
    let saved_null_end = on_create[saved_null..]
        .find('}')
        .expect("savedInstanceState == null closing brace");
    assert!(
        on_create[saved_null..saved_null + saved_null_end]
            .contains("dispatchNotificationIntent(intent)"),
        "onCreate must dispatch notification intent inside savedInstanceState == null guard",
    );

    let new_intent_start = activity_src
        .find("override fun onNewIntent(intent: Intent)")
        .expect("RuneActivity.onNewIntent");
    let new_intent_end = activity_src[new_intent_start..]
        .find("private fun configureInspectSocketFromIntent(")
        .expect("RuneActivity.onNewIntent end");
    let on_new_intent = &activity_src[new_intent_start..new_intent_start + new_intent_end];
    let set_intent_pos = on_new_intent
        .find("setIntent(intent)")
        .expect("onNewIntent calls setIntent");
    let warm_dispatch_pos = on_new_intent
        .find("dispatchNotificationIntent(intent)")
        .expect("onNewIntent dispatches notification intent");
    assert!(set_intent_pos < warm_dispatch_pos);

    // 3. RuneActivity forwards only REQUEST_CODE_POST_NOTIFICATIONS and falls through to super.
    assert!(activity_src.contains("override fun onRequestPermissionsResult("));
    assert!(activity_src.contains("requestCode == REQUEST_CODE_POST_NOTIFICATIONS"));
    assert!(activity_src.contains(
        "runeView.handleRequestPermissionsResult(requestCode, permissions, grantResults)"
    ));
    assert!(
        activity_src
            .contains("super.onRequestPermissionsResult(requestCode, permissions, grantResults)")
    );

    // 4. RuneActivity detaches the Activity before branching on isChangingConfigurations so both
    //    config-change and real-exit destroy paths detach cleanly.
    let destroy_start = activity_src
        .find("override fun onDestroy()")
        .expect("RuneActivity.onDestroy");
    let destroy = &activity_src[destroy_start..];
    let detach_pos = destroy
        .find("runeView.detachNotificationActivity(this)")
        .expect("onDestroy detaches notification activity");
    let cfg_branch_pos = destroy
        .find("if (isChangingConfigurations)")
        .expect("onDestroy config-change branch");
    assert!(detach_pos < cfg_branch_pos);

    // 5. RuneView attaches Activity before nativeReattach/nativeInit, checks history flag, strips
    //    all four extras, and declares all four external JNI methods.
    let init_start = view_src.find("init {").expect("RuneView.init");
    let init_end = view_src[init_start..]
        .find("override fun onAttachedToWindow()")
        .expect("RuneView.init end");
    let init_body = &view_src[init_start..init_start + init_end];
    let attach_pos = init_body
        .find("nativeNotifyAttachActivity(it, launchRecreated)")
        .expect("RuneView.init attaches notification activity");
    let reattach_pos = init_body
        .find("nativeReattach(retainedHostToken)")
        .expect("RuneView.init nativeReattach");
    assert!(attach_pos < reattach_pos);

    let payload_kt_src =
        include_str!("../../../android/src/main/java/dev/rune/RuneNotificationPayload.kt");
    let notifications_kt_src =
        include_str!("../../../android/src/main/java/dev/rune/RuneNotifications.kt");

    for (const_name, extra) in [
        ("EXTRA_NOTIFICATION_ID", EXTRA_NOTIFICATION_ID),
        ("EXTRA_NOTIFICATION_PAYLOAD", EXTRA_NOTIFICATION_PAYLOAD),
        ("EXTRA_NOTIFICATION_ACTION", EXTRA_NOTIFICATION_ACTION),
        ("EXTRA_NOTIFICATION_NONCE", EXTRA_NOTIFICATION_NONCE),
    ] {
        assert!(
            payload_kt_src.contains(extra),
            "RuneNotificationPayload.kt must define notification extra {extra}",
        );
        assert!(
            view_src.contains(&format!("RuneNotificationPayload.{const_name}")),
            "RuneView.kt must reference RuneNotificationPayload.{const_name}",
        );
    }
    assert!(payload_kt_src.contains(r#"PAYLOAD_VERSION_PREFIX: String = "rn1:""#));
    assert!(payload_kt_src.contains("MAX_INFO_ENTRIES: Int = 256"));
    assert_eq!(MAX_NOTIFY_PAYLOAD_BYTES % 1024, 0);
    let payload_bytes_kib =
        format!("const val MAX_PAYLOAD_BYTES: Int = {} * 1024", MAX_NOTIFY_PAYLOAD_BYTES / 1024);
    let payload_bytes_raw = format!("const val MAX_PAYLOAD_BYTES: Int = {MAX_NOTIFY_PAYLOAD_BYTES}");
    assert!(
        payload_kt_src.contains(&payload_bytes_kib) || payload_kt_src.contains(&payload_bytes_raw),
        "RuneNotificationPayload.kt must match MAX_NOTIFY_PAYLOAD_BYTES ({MAX_NOTIFY_PAYLOAD_BYTES})",
    );
    let short_extra_decl = format!("const val MAX_SHORT_EXTRA_UNITS: Int = {MAX_SHORT_EXTRA_UNITS}");
    assert!(
        payload_kt_src.contains(&short_extra_decl),
        "RuneNotificationPayload.kt must match MAX_SHORT_EXTRA_UNITS ({MAX_SHORT_EXTRA_UNITS})",
    );

    // 5b. RuneNotifications builds tap PendingIntents without loading any native library or AndroidX.
    assert!(notifications_kt_src.contains("object RuneNotifications"));
    assert!(notifications_kt_src.contains("fun tapIntent("));
    assert!(notifications_kt_src.contains("fun buildTapIntent("));
    assert!(!notifications_kt_src.contains("System.loadLibrary"));
    assert!(!notifications_kt_src.contains("androidx."));
    assert!(notifications_kt_src.contains("PendingIntent.getActivity("));
    assert!(notifications_kt_src.contains("intent.setIdentifier("));
    assert!(view_src.contains("private external fun nativeNotifyAttachActivity("));
    assert!(view_src.contains("private external fun nativeNotifyDetachActivity("));
    assert!(view_src.contains("private external fun nativeNotifyPermissionsResult("));
    assert!(view_src.contains("private external fun nativeNotifyTap("));

    // 6. Rust JNI bridge registers all four exact descriptors unconditionally and records JavaVM*.
    assert!(notify_src.contains(r#"c"nativeNotifyAttachActivity""#));
    assert!(notify_src.contains(r#"c"(Landroid/app/Activity;Z)V""#));
    assert!(notify_src.contains(r#"c"nativeNotifyDetachActivity""#));
    assert!(notify_src.contains(r#"c"(Landroid/app/Activity;)V""#));
    assert!(notify_src.contains(r#"c"nativeNotifyPermissionsResult""#));
    assert!(notify_src.contains(r#"c"(I[Ljava/lang/String;[I)Z""#));
    assert!(notify_src.contains(r#"c"nativeNotifyTap""#));
    assert!(notify_src.contains(
        r#"c"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;I)Z""#
    ));
    assert!(host_jni_src.contains("methods.extend(notify::native_methods());"));
    assert!(bridge_src.contains("rune_core::android_jni::set_notify_vm("));
}

#[test]
fn tap_queue_serializes_drain_so_reentrant_tap_does_not_overtake_buffered_taps() {
    use std::cell::RefCell;

    static QUEUE: rune_core::android_jni::AndroidNotifyTapQueue =
        rune_core::android_jni::AndroidNotifyTapQueue::new(16);

    thread_local! {
        static DELIVERED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn make_tap(id: &str) -> PendingAndroidNotifyTap {
        PendingAndroidNotifyTap {
            flags: 0,
            fallback_id: Some(id.to_owned()),
            ..Default::default()
        }
    }

    fn alternate_hook(_tap: PendingAndroidNotifyTap) -> bool {
        panic!("re-entrant install_and_drain must not replace the active hook");
    }

    fn on_tap(tap: PendingAndroidNotifyTap) -> bool {
        let id = tap.fallback_id.expect("test tap carries fallback_id");
        DELIVERED.with(|log| log.borrow_mut().push(format!("enter:{id}")));
        if id == "cold-1" {
            // Re-entrant tap arriving mid-drain must queue strictly behind `cold-2` and must not
            // execute synchronously before `cold-1` finishes.
            assert!(QUEUE.dispatch(make_tap("warm-during-drain")));
            // Re-entrant registration during drain must not deadlock or swap hooks.
            QUEUE.install_and_drain(alternate_hook);
        }
        DELIVERED.with(|log| log.borrow_mut().push(format!("exit:{id}")));
        true
    }

    assert!(QUEUE.dispatch(make_tap("cold-1")));
    assert!(QUEUE.dispatch(make_tap("cold-2")));
    QUEUE.install_and_drain(on_tap);
    assert!(QUEUE.dispatch(make_tap("warm-after-ready")));

    let events = DELIVERED.with(|log| log.borrow().clone());
    assert_eq!(
        events,
        vec![
            "enter:cold-1",
            "exit:cold-1",
            "enter:cold-2",
            "exit:cold-2",
            "enter:warm-during-drain",
            "exit:warm-during-drain",
            "enter:warm-after-ready",
            "exit:warm-after-ready",
        ],
    );
}

#[test]
fn tap_queue_drop_guard_unwedges_after_panic_and_enforces_fifo_capacity() {
    use std::cell::RefCell;

    static PANIC_QUEUE: rune_core::android_jni::AndroidNotifyTapQueue =
        rune_core::android_jni::AndroidNotifyTapQueue::new(4);
    static CAP_QUEUE: rune_core::android_jni::AndroidNotifyTapQueue =
        rune_core::android_jni::AndroidNotifyTapQueue::new(2);

    thread_local! {
        static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn make_tap(id: &str) -> PendingAndroidNotifyTap {
        PendingAndroidNotifyTap {
            flags: 0,
            fallback_id: Some(id.to_owned()),
            ..Default::default()
        }
    }

    fn panic_on_boom(tap: PendingAndroidNotifyTap) -> bool {
        let id = tap.fallback_id.expect("test tap carries fallback_id");
        if id == "boom" {
            panic!("simulated handler unwind");
        }
        SEEN.with(|log| log.borrow_mut().push(id));
        true
    }

    assert!(PANIC_QUEUE.dispatch(make_tap("boom")));
    assert!(PANIC_QUEUE.dispatch(make_tap("skipped-after-boom")));
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            PANIC_QUEUE.install_and_drain(panic_on_boom);
        }))
        .is_err()
    );
    // Future taps must still deliver immediately instead of staying wedged in `Draining`.
    assert!(PANIC_QUEUE.dispatch(make_tap("recovered")));
    assert_eq!(SEEN.with(|log| log.borrow().clone()), vec!["recovered"]);

    SEEN.with(|log| log.borrow_mut().clear());
    assert!(CAP_QUEUE.dispatch(make_tap("oldest")));
    assert!(CAP_QUEUE.dispatch(make_tap("middle")));
    assert!(CAP_QUEUE.dispatch(make_tap("newest")));
    CAP_QUEUE.install_and_drain(panic_on_boom);
    assert_eq!(
        SEEN.with(|log| log.borrow().clone()),
        vec!["middle", "newest"],
    );
}
