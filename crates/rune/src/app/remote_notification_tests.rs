use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::app::remote_notification::{
    Channel, IncomingRemoteNotification, RemoteNotificationHost,
};
use crate::platform::ios::remote_notification::{
    EMPTY_PAYLOAD_JSON, FALLBACK_ERROR_MESSAGE, normalize_error_message, normalize_payload_json,
};
use crate::{
    App, AppSpec, El, Env, RemoteNotificationCompletion, RemoteNotificationFetchResult, Tx, el,
};

fn assert_send_sync<T: Send + Sync>() {}

fn record_completion() -> (
    RemoteNotificationCompletion,
    Arc<Mutex<Vec<RemoteNotificationFetchResult>>>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let slot = Arc::clone(&seen);
    let token = RemoteNotificationCompletion::new(move |res| {
        slot.lock().unwrap().push(res);
    });
    (token, seen)
}

#[derive(Default)]
struct PushState {
    tokens: Vec<Result<Vec<u8>, String>>,
    payloads: Vec<String>,
    held: Vec<RemoteNotificationCompletion>,
    requested_register: bool,
}

fn push_spec() -> AppSpec<PushState> {
    AppSpec::new("PushTest", (390.0, 844.0), PushState::default, |_, _| el())
}

#[test]
fn fetch_result_defaults_to_no_data_and_maps_exact_uikit_constants() {
    assert_eq!(
        RemoteNotificationFetchResult::default(),
        RemoteNotificationFetchResult::NoData
    );
    assert_eq!(RemoteNotificationFetchResult::NewData.to_raw_uikit(), 0);
    assert_eq!(RemoteNotificationFetchResult::NoData.to_raw_uikit(), 1);
    assert_eq!(RemoteNotificationFetchResult::Failed.to_raw_uikit(), 2);
}

#[test]
fn completion_token_is_send_sync_and_runs_exactly_once_for_finish_drop_unwind_and_worker() {
    assert_send_sync::<RemoteNotificationCompletion>();

    for expected in [
        RemoteNotificationFetchResult::NewData,
        RemoteNotificationFetchResult::NoData,
        RemoteNotificationFetchResult::Failed,
    ] {
        let (token, seen) = record_completion();
        assert!(format!("{token:?}").contains("pending: true"));
        token.finish(expected);
        assert_eq!(*seen.lock().unwrap(), vec![expected]);
    }

    // Dropping without calling `finish` defaults to `NoData`.
    let (dropped, seen_drop) = record_completion();
    drop(dropped);
    assert_eq!(
        *seen_drop.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NoData]
    );

    // Unwinding during a panic still completes once with `NoData`.
    let (unwind_token, seen_unwind) = record_completion();
    let res = catch_unwind(AssertUnwindSafe(move || {
        let _keep = unwind_token;
        panic!("simulated background refresh panic");
    }));
    assert!(res.is_err());
    assert_eq!(
        *seen_unwind.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NoData]
    );

    // Moving onto a worker thread completes once with the worker's chosen result.
    let (worker_token, seen_worker) = record_completion();
    std::thread::spawn(move || {
        worker_token.finish(RemoteNotificationFetchResult::NewData);
    })
    .join()
    .unwrap();
    assert_eq!(
        *seen_worker.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NewData]
    );

    // No-op tokens drop and finish cleanly.
    RemoteNotificationCompletion::noop().finish(RemoteNotificationFetchResult::Failed);
    drop(RemoteNotificationCompletion::noop());
}

#[test]
fn pre_launch_and_post_launch_tokens_and_errors_deliver_in_fifo_order() {
    static TOKENS: Channel<Result<Vec<u8>, String>> = Channel::new();
    static NOTES: Channel<IncomingRemoteNotification> = Channel::new();

    // Arriving before `prepare()` (e.g. embedded host) and during `Launch` both buffer.
    let raw_token: Vec<u8> = (0u8..32).collect();
    assert!(TOKENS.try_receive(Err("no valid aps-environment entitlement".into())));
    TOKENS.prepare();
    assert!(TOKENS.try_receive(Ok(raw_token.clone())));
    assert!(TOKENS.try_receive(Ok(Vec::new())));

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);

    let mut app = App::new(push_spec()).on_remote_notification_token(|s, res, tx| {
        if res.is_err() {
            s.requested_register = true;
            tx.register_remote_notifications();
        }
        s.tokens.push(res);
    });
    let shared = Arc::clone(&app.shared);
    shared.connect(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));
    // `Shared::connect` fires one initial wake; reset so we count only channel deliveries.
    wakes.store(0, Ordering::SeqCst);

    let host = RemoteNotificationHost::from_app_with_channels(&mut app, &TOKENS, &NOTES);
    TOKENS.settle();
    NOTES.settle();

    assert!(host.has_pending(), "buffered pre-launch deliveries wait for first drain");
    assert_eq!(wakes.load(Ordering::SeqCst), 3);

    let mut rt = app.headless_runtime((390.0, 844.0), Env::default());
    assert!(host.drain(&mut rt));
    assert!(!host.has_pending());
    assert!(!host.drain(&mut rt));
    assert!(rt.state.requested_register);
    assert_eq!(
        rt.state.tokens,
        vec![
            Err("no valid aps-environment entitlement".into()),
            Ok(raw_token),
            Ok(Vec::new()),
        ]
    );

    // Re-attach counter waker so post-launch wake is verified independently of headless setup.
    let post_wakes = Arc::new(AtomicUsize::new(0));
    let post_wakes_cb = Arc::clone(&post_wakes);
    shared.connect(Arc::new(move || {
        post_wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));
    post_wakes.store(0, Ordering::SeqCst);

    // Post-launch delivery wakes immediately and delivers into the next drain.
    let rotated = vec![0xDE, 0xAD, 0xBE, 0xEF];
    assert!(TOKENS.try_receive(Ok(rotated.clone())));
    assert_eq!(post_wakes.load(Ordering::SeqCst), 1);
    assert!(host.drain(&mut rt));
    assert_eq!(rt.state.tokens.last(), Some(&Ok(rotated)));
}

#[test]
fn silent_push_buffers_before_launch_and_delivers_completion_token() {
    static TOKENS: Channel<Result<Vec<u8>, String>> = Channel::new();
    static NOTES: Channel<IncomingRemoteNotification> = Channel::new();

    NOTES.prepare();
    let (pre_token, pre_seen) = record_completion();
    let pre_payload = r#"{"aps":{"content-available":1,"badge":4},"room":"general"}"#.to_owned();
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: pre_payload.clone(),
        completion: pre_token,
    }));
    // Must stay pending while buffered before launch settles.
    assert!(pre_seen.lock().unwrap().is_empty());

    let mut app = App::new(push_spec()).on_remote_notification(|s, json, done, _| {
        s.payloads.push(json);
        s.held.push(done);
    });
    let host = RemoteNotificationHost::from_app_with_channels(&mut app, &TOKENS, &NOTES);
    NOTES.settle();

    let mut rt = app.headless_runtime((390.0, 844.0), Env::default());
    assert!(host.drain(&mut rt));
    assert_eq!(rt.state.payloads, vec![pre_payload]);
    assert!(
        pre_seen.lock().unwrap().is_empty(),
        "completion waits while app holds token"
    );

    // Complete asynchronously from a worker thread with NewData.
    let held = rt.state.held.pop().unwrap();
    std::thread::spawn(move || held.finish(RemoteNotificationFetchResult::NewData))
        .join()
        .unwrap();
    assert_eq!(
        *pre_seen.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NewData]
    );

    // Post-launch silent push completes with Failed.
    let (post_token, post_seen) = record_completion();
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: r#"{"aps":{"content-available":1}}"#.into(),
        completion: post_token,
    }));
    assert!(host.drain(&mut rt));
    rt.state
        .held
        .pop()
        .unwrap()
        .finish(RemoteNotificationFetchResult::Failed);
    assert_eq!(
        *post_seen.lock().unwrap(),
        vec![RemoteNotificationFetchResult::Failed]
    );
}

#[test]
fn unhandled_silent_push_completes_with_no_data_on_settle_and_when_closed() {
    static TOKENS: Channel<Result<Vec<u8>, String>> = Channel::new();
    static NOTES: Channel<IncomingRemoteNotification> = Channel::new();

    TOKENS.prepare();
    NOTES.prepare();
    let (buffered_token, buffered_seen) = record_completion();
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: "{}".into(),
        completion: buffered_token,
    }));
    assert!(buffered_seen.lock().unwrap().is_empty());

    // App registers only token hook, NOT silent-push hook.
    let mut app = App::new(push_spec()).on_remote_notification_token(|s, res, _| {
        s.tokens.push(res);
    });
    let _host = RemoteNotificationHost::from_app_with_channels(&mut app, &TOKENS, &NOTES);
    TOKENS.settle();
    NOTES.settle();

    // Settling without a silent-push listener completes the buffered push with NoData once.
    assert_eq!(
        *buffered_seen.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NoData]
    );

    // Later silent push on a settled/closed channel returns false and completes immediately.
    let (late_token, late_seen) = record_completion();
    assert!(!NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: r#"{"aps":{"content-available":1}}"#.into(),
        completion: late_token,
    }));
    assert_eq!(
        *late_seen.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NoData]
    );

    // Token channel stayed independently open because the app registered `on_remote_notification_token`.
    assert!(TOKENS.try_receive(Ok(vec![1, 2, 3])));
}

#[test]
fn settled_token_channel_without_listener_drops_and_allows_late_embedded_listener() {
    static TOKENS: Channel<Result<Vec<u8>, String>> = Channel::new();
    static NOTES: Channel<IncomingRemoteNotification> = Channel::new();

    TOKENS.prepare();
    assert!(TOKENS.try_receive(Ok(vec![0xAA])));
    TOKENS.settle();
    assert!(!TOKENS.try_receive(Ok(vec![0xBB])));

    // Late-mounted embedded view re-opens listening cleanly without receiving stale dropped tokens.
    let mut app = App::new(push_spec()).on_remote_notification_token(|s, res, _| {
        s.tokens.push(res);
    });
    let host = RemoteNotificationHost::from_app_with_channels(&mut app, &TOKENS, &NOTES);
    assert!(!host.has_pending());
    assert!(TOKENS.try_receive(Ok(vec![0xCC])));
    let mut rt = app.headless_runtime((390.0, 844.0), Env::default());
    assert!(host.drain(&mut rt));
    assert_eq!(rt.state.tokens, vec![Ok(vec![0xCC])]);
}

#[test]
fn listener_handoff_and_host_shutdown_complete_undelivered_tokens() {
    static TOKENS: Channel<Result<Vec<u8>, String>> = Channel::new();
    static NOTES: Channel<IncomingRemoteNotification> = Channel::new();

    let mut first_app = App::new(push_spec()).on_remote_notification(|s, json, done, _| {
        s.payloads.push(json);
        done.finish(RemoteNotificationFetchResult::NewData);
    });
    let mut second_app = App::new(push_spec()).on_remote_notification(|s, json, done, _| {
        s.payloads.push(json);
        done.finish(RemoteNotificationFetchResult::Failed);
    });

    let mut first_host =
        RemoteNotificationHost::from_app_with_channels(&mut first_app, &TOKENS, &NOTES);
    let second_host =
        RemoteNotificationHost::from_app_with_channels(&mut second_app, &TOKENS, &NOTES);

    // Queue a silent push on `first_host` and shut it down before draining: token must complete
    // with `NoData` instead of leaking.
    let (queued_token, queued_seen) = record_completion();
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: r#"{"id":1}"#.into(),
        completion: queued_token,
    }));
    first_host.shutdown();
    assert_eq!(
        *queued_seen.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NoData]
    );

    // Next delivery automatically hands off to `second_host`.
    let (handoff_token, handoff_seen) = record_completion();
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: r#"{"id":2}"#.into(),
        completion: handoff_token,
    }));
    let mut second_rt = second_app.headless_runtime((390.0, 844.0), Env::default());
    assert!(second_host.drain(&mut second_rt));
    assert_eq!(second_rt.state.payloads, vec![r#"{"id":2}"#.to_owned()]);
    assert_eq!(
        *handoff_seen.lock().unwrap(),
        vec![RemoteNotificationFetchResult::Failed]
    );

    // Dropping the last listener returns false and completes subsequent pushes with `NoData`.
    drop(second_host);
    let (after_token, after_seen) = record_completion();
    assert!(!NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: r#"{"id":3}"#.into(),
        completion: after_token,
    }));
    assert_eq!(
        *after_seen.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NoData]
    );
}

#[test]
fn panic_in_silent_push_hook_completes_token_with_no_data() {
    static TOKENS: Channel<Result<Vec<u8>, String>> = Channel::new();
    static NOTES: Channel<IncomingRemoteNotification> = Channel::new();

    let mut app = App::new(push_spec())
        .recover_panics(true)
        .on_remote_notification(|_, _, _done, _| {
            panic!("boom inside on_remote_notification");
        });
    let host = RemoteNotificationHost::from_app_with_channels(&mut app, &TOKENS, &NOTES);
    let (token, seen) = record_completion();
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: r#"{"aps":{"content-available":1}}"#.into(),
        completion: token,
    }));

    let mut rt = app.headless_runtime((390.0, 844.0), Env::default());
    assert!(host.drain(&mut rt));
    assert!(rt.panic_report().is_some());
    assert_eq!(
        *seen.lock().unwrap(),
        vec![RemoteNotificationFetchResult::NoData]
    );
}

#[test]
fn reentrant_receive_from_completion_drop_during_settle_does_not_deadlock() {
    static NOTES: Channel<IncomingRemoteNotification> = Channel::new();

    NOTES.prepare();
    let reentered = Arc::new(AtomicUsize::new(0));
    let flag = Arc::clone(&reentered);
    let token = RemoteNotificationCompletion::new(move |res| {
        assert_eq!(res, RemoteNotificationFetchResult::NoData);
        let accepted = NOTES.try_receive(IncomingRemoteNotification {
            user_info_json: "{}".into(),
            completion: RemoteNotificationCompletion::noop(),
        });
        assert!(!accepted, "channel is already closed during settle drop");
        flag.fetch_add(1, Ordering::SeqCst);
    });
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: "{}".into(),
        completion: token,
    }));
    NOTES.settle();
    assert_eq!(reentered.load(Ordering::SeqCst), 1);
}

#[test]
fn ios_payload_and_error_normalizers_handle_edge_cases() {
    assert_eq!(normalize_error_message(None), FALLBACK_ERROR_MESSAGE);
    assert_eq!(normalize_error_message(Some("")), FALLBACK_ERROR_MESSAGE);
    assert_eq!(normalize_error_message(Some("   \n\t ")), FALLBACK_ERROR_MESSAGE);
    assert_eq!(
        normalize_error_message(Some("  aps-environment missing  ")),
        "aps-environment missing"
    );

    assert_eq!(normalize_payload_json(b""), EMPTY_PAYLOAD_JSON);
    assert_eq!(normalize_payload_json(&[0xFF, 0xFE]), EMPTY_PAYLOAD_JSON);
    assert_eq!(
        normalize_payload_json(br#"{"aps":{"badge":7}}"#),
        r#"{"aps":{"badge":7}}"#
    );
}

#[test]
fn non_ios_noop_parity_and_el_tx_size_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    let captured_tag = String::from("capturing-closure");
    let app = App::new(push_spec())
        .on_remote_notification_token(move |s, res, _| {
            let _ = &captured_tag;
            s.tokens.push(res);
        })
        .on_remote_notification(|s, json, done, _| {
            s.payloads.push(json);
            done.finish(RemoteNotificationFetchResult::NoData);
        });
    assert!(app.on_remote_notification_token.is_some());
    assert!(app.on_remote_notification.is_some());

    let mut rt = app.headless_runtime((390.0, 844.0), Env::default());
    rt.update(|_, tx| {
        tx.register_remote_notifications();
    });
    rt.update(|_, tx| {
        tx.unregister_remote_notifications();
    });
    assert!(rt.state.tokens.is_empty());
    assert!(rt.state.payloads.is_empty());

    // Calling merge across two `Tx` values preserves `remote_notifications` via `replace`.
    let mut a = Tx::default();
    let mut b = Tx::default();
    b.register_remote_notifications();
    crate::runtime::action::merge(&mut a, b);
    assert_eq!(
        a.take_cold(|cold| &mut cold.remote_notifications),
        Some(crate::el::RemoteNotificationsRequest::Register)
    );
    assert_eq!(a.take_cold(|cold| &mut cold.remote_notifications), None);
}

#[test]
fn register_and_unregister_remote_notifications_last_call_wins() {
    use crate::el::RemoteNotificationsRequest;

    // Within a single `Tx`, the last call wins and marks `TxCold` non-clean for text coalesce.
    let mut tx = Tx::default();
    tx.register_remote_notifications();
    assert!(!tx.cold().unwrap().is_clean_for_text_coalesce());
    assert_eq!(
        tx.cold().and_then(|cold| cold.remote_notifications),
        Some(RemoteNotificationsRequest::Register)
    );
    tx.unregister_remote_notifications();
    assert!(!tx.cold().unwrap().is_clean_for_text_coalesce());
    assert_eq!(
        tx.cold().and_then(|cold| cold.remote_notifications),
        Some(RemoteNotificationsRequest::Unregister)
    );
    tx.register_remote_notifications();
    assert_eq!(
        tx.take_cold(|cold| &mut cold.remote_notifications),
        Some(RemoteNotificationsRequest::Register)
    );
    assert_eq!(tx.take_cold(|cold| &mut cold.remote_notifications), None);

    // Across merged `Tx` values, a later request overwrites an earlier one, while an empty `Tx`
    // preserves the earlier request.
    let mut a = Tx::default();
    a.register_remote_notifications();
    let mut b = Tx::default();
    b.unregister_remote_notifications();
    crate::runtime::action::merge(&mut a, b);
    assert_eq!(
        a.cold().and_then(|cold| cold.remote_notifications),
        Some(RemoteNotificationsRequest::Unregister)
    );

    // Empty `Tx` merged after `Unregister` keeps `Unregister`.
    crate::runtime::action::merge(&mut a, Tx::default());
    assert_eq!(
        a.cold().and_then(|cold| cold.remote_notifications),
        Some(RemoteNotificationsRequest::Unregister)
    );

    // Later `Register` merged after `Unregister` wins.
    let mut c = Tx::default();
    c.register_remote_notifications();
    crate::runtime::action::merge(&mut a, c);
    assert_eq!(
        a.take_cold(|cold| &mut cold.remote_notifications),
        Some(RemoteNotificationsRequest::Register)
    );
    assert_eq!(a.take_cold(|cold| &mut cold.remote_notifications), None);
}

#[test]
fn shared_popup_forwarding_preserves_last_remote_notifications_request() {
    use crate::el::RemoteNotificationsRequest;

    let mut popup = App::new(push_spec()).headless_runtime((240.0, 180.0), Env::default());
    popup.core_mut().enable_shared_popup_request_forwarding(false);

    popup.update(|_, tx| {
        tx.register_remote_notifications();
    });
    let mut first = popup
        .core_mut()
        .take_shared_popup_requests()
        .expect("register request captured from shared popup");

    popup.update(|_, tx| {
        tx.unregister_remote_notifications();
    });
    let second = popup
        .core_mut()
        .take_shared_popup_requests()
        .expect("unregister request captured from shared popup");

    first.extend(*second);

    // Replaying onto a parent `Tx` that had `Register` overwrites it with the popup's later
    // `Unregister`.
    let mut parent = Tx::default();
    parent.register_remote_notifications();
    first.push_into_tx(&mut parent);
    assert_eq!(
        parent.take_cold(|cold| &mut cold.remote_notifications),
        Some(RemoteNotificationsRequest::Unregister)
    );
}

/// Verifies `TypedWindowApp` integration using injected test `Channel`s (bypassing native
/// `NSApplicationDelegate` installation and AppKit/APNs delivery): pre-listener FIFO buffering,
/// wake + `has_updates()`, `drain_startup` (including re-entrant `tx.register_remote_notifications()`
/// during the startup error callback), `RemoteNotificationCompletion::noop()`, subsequent live
/// token/payload draining in `drain_window`, and `close_shared()` unsubscribe. Native APNs
/// delivery and macOS AppKit delegate wiring require a macOS target build and run.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn desktop_typed_window_app_drains_buffered_and_live_remote_notifications() {
    use crate::window::host::app::{TypedWindowApp, WindowApp};
    use crate::window::shell_hooks::ShortcutsGuard;

    static TOKENS: Channel<Result<Vec<u8>, String>> = Channel::new();
    static NOTES: Channel<IncomingRemoteNotification> = Channel::new();

    TOKENS.prepare();
    NOTES.prepare();
    assert!(TOKENS.try_receive(Ok(vec![0xDE, 0xAD, 0xBE, 0xEF])));
    assert!(TOKENS.try_receive(Err("missing entitlement".to_owned())));
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: r#"{"aps":{"content-available":1}}"#.to_owned(),
        completion: RemoteNotificationCompletion::noop(),
    }));

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let waker: crate::runtime::Waker = Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    });

    let mut app = App::new(push_spec())
        .on_remote_notification_token(|s, res, tx| {
            if res.is_err() {
                s.requested_register = true;
                tx.register_remote_notifications();
            }
            s.tokens.push(res);
        })
        .on_remote_notification(|s, json, done, _| {
            s.payloads.push(json);
            done.finish(RemoteNotificationFetchResult::NewData);
        });
    app.shared.core.connect(Arc::clone(&waker));
    let rn_host = RemoteNotificationHost::from_app_with_channels(&mut app, &TOKENS, &NOTES);
    let mut win = TypedWindowApp::from_app(app, Arc::clone(&waker));
    assert!(win.remote_notifications.is_none());
    win.remote_notifications = Some(rn_host);

    let shortcuts = ShortcutsGuard::attach(&win.shared, Arc::clone(&waker), false, false);
    let mut menus =
        crate::overlay::runtime_hooks::shell_presenters::native_menu_attach(&win.shared, false);

    assert!(win.has_updates());
    assert!(wakes.load(Ordering::SeqCst) >= 3);

    win.drain_startup(&shortcuts, &mut menus);
    assert!(!win.has_updates());
    let crate::app::shared_runtime::HostRuntime::Owned(ref rt) = win.rt else {
        panic!("expected owned runtime");
    };
    assert_eq!(
        rt.state.tokens,
        vec![
            Ok(vec![0xDE, 0xAD, 0xBE, 0xEF]),
            Err("missing entitlement".to_owned()),
        ]
    );
    assert_eq!(
        rt.state.payloads,
        vec![r#"{"aps":{"content-available":1}}"#]
    );
    assert!(rt.state.requested_register);

    let wakes_before = wakes.load(Ordering::SeqCst);
    assert!(TOKENS.try_receive(Ok(vec![0x42])));
    assert!(NOTES.try_receive(IncomingRemoteNotification {
        user_info_json: r#"{"aps":{"alert":"hi"}}"#.to_owned(),
        completion: RemoteNotificationCompletion::noop(),
    }));
    assert!(win.has_updates());
    assert!(wakes.load(Ordering::SeqCst) > wakes_before);

    let (_reqs, had_updates, updated) = win.drain_window(&shortcuts, &mut menus);
    assert!(had_updates);
    assert!(updated);
    assert!(!win.has_updates());
    let crate::app::shared_runtime::HostRuntime::Owned(ref rt) = win.rt else {
        panic!("expected owned runtime");
    };
    assert_eq!(rt.state.tokens.last(), Some(&Ok(vec![0x42])));
    assert_eq!(
        rt.state.payloads.last().map(String::as_str),
        Some(r#"{"aps":{"alert":"hi"}}"#)
    );

    // Closing the host unsubscribes immediately so subsequent deliveries are rejected cleanly.
    win.close_shared();
    assert!(!TOKENS.try_receive(Ok(vec![0x99])));
}
