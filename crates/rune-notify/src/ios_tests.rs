use std::sync::{Arc, Mutex};

use super::ios_format::{
    ACTIONS_MAX, AUTH_ALERT, AUTH_BADGE, AUTH_SOUND, BadgeStrategy, CATEGORIES_MAX, CategoryRing,
    ClickInbox, PENDING_CLICKS_MAX, PRESENT_BADGE, PRESENT_BANNER, PRESENT_LIST, PRESENT_SOUND,
    auth_options, badge_count_to_nsinteger, build_click, category_id, is_app_active, is_bundled,
    is_custom_action, permission_from_grant, presentation_options, response_dedup_key,
    select_badge_strategy, strip_interior_nuls,
};
use super::{
    Action, Click, Permission, PermissionOptions, clear_badge, deliver_or_buffer, on_click,
    prepare, set_badge,
};

fn reset_dispatch() {
    *super::handler().lock().unwrap_or_else(|e| e.into_inner()) = None;
    super::pending().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Serializes tests that touch the process-wide handler and cold-launch click buffer.
fn dispatch_lock() -> std::sync::MutexGuard<'static, ()> {
    super::tests::exclusive()
}

#[test]
fn ios_auth_options_match_un_constants_and_gate_sound() {
    assert_eq!(auth_options(false), AUTH_BADGE | AUTH_ALERT);
    assert_eq!(auth_options(false) & AUTH_SOUND, 0);
    assert_eq!(auth_options(true), AUTH_BADGE | AUTH_ALERT | AUTH_SOUND);
}

#[test]
fn ios_permission_options_map_to_auth_options() {
    let silent = PermissionOptions::new();
    assert_eq!(auth_options(silent.has_sound()), AUTH_BADGE | AUTH_ALERT);
    assert_eq!(auth_options(silent.has_sound()) & AUTH_SOUND, 0);

    let with_sound = silent.sound(true);
    assert_eq!(auth_options(with_sound.has_sound()), AUTH_BADGE | AUTH_ALERT | AUTH_SOUND);

    let silenced = with_sound.sound(false);
    assert_eq!(auth_options(silenced.has_sound()), AUTH_BADGE | AUTH_ALERT);
}

#[test]
fn ios_presentation_options_combine_list_banner_sound_and_badge() {
    assert_eq!(presentation_options(false, false), PRESENT_LIST | PRESENT_BANNER);
    assert_eq!(presentation_options(true, false), PRESENT_LIST | PRESENT_BANNER | PRESENT_SOUND);
    assert_eq!(presentation_options(false, true), PRESENT_LIST | PRESENT_BANNER | PRESENT_BADGE);
    assert_eq!(
        presentation_options(true, true),
        PRESENT_LIST | PRESENT_BANNER | PRESENT_SOUND | PRESENT_BADGE
    );
}

#[test]
fn ios_permission_from_grant_maps_bool() {
    assert_eq!(permission_from_grant(true), Permission::Allowed);
    assert_eq!(permission_from_grant(false), Permission::Denied);
}

#[test]
fn ios_bundle_detection_requires_non_empty_id_and_app_suffix() {
    assert!(is_bundled(Some("com.example.hello"), Some("/private/var/containers/Hello.app")));
    assert!(!is_bundled(None, Some("/private/var/containers/Hello.app")));
    assert!(!is_bundled(Some(""), Some("/private/var/containers/Hello.app")));
    assert!(!is_bundled(Some("com.example.hello"), None));
    assert!(!is_bundled(Some("com.example.hello"), Some("/tmp/cargo-test-bin")));
    assert!(!is_bundled(Some("com.example.hello"), Some("/tmp/Hello.appex")));
}

#[test]
fn ios_app_active_matches_ui_application_state_active_only() {
    assert!(is_app_active(0)); // UIApplicationStateActive
    assert!(!is_app_active(1)); // UIApplicationStateInactive
    assert!(!is_app_active(2)); // UIApplicationStateBackground
    assert!(!is_app_active(-1));
}

#[test]
fn ios_badge_count_conversion_handles_zero_and_bounds() {
    assert_eq!(badge_count_to_nsinteger(0), 0);
    assert_eq!(badge_count_to_nsinteger(1), 1);
    assert_eq!(badge_count_to_nsinteger(42), 42);
    let max = badge_count_to_nsinteger(u32::MAX);
    assert!(max > 0);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(max, u32::MAX as isize);
}

#[test]
fn ios_badge_strategy_prefers_un_center_and_dispatches_legacy_off_main() {
    assert_eq!(select_badge_strategy(true, true), BadgeStrategy::UserNotificationCenter);
    assert_eq!(select_badge_strategy(true, false), BadgeStrategy::UserNotificationCenter);
    assert_eq!(select_badge_strategy(false, true), BadgeStrategy::UiApplicationMainThread);
    assert_eq!(select_badge_strategy(false, false), BadgeStrategy::UiApplicationDispatchMain);
}

#[test]
fn ios_strip_interior_nuls_borrows_clean_strings_and_strips_nuls() {
    let clean = strip_interior_nuls("hello iOS");
    assert!(matches!(clean, std::borrow::Cow::Borrowed("hello iOS")));

    let dirty = strip_interior_nuls("a\0b\0c");
    assert_eq!(dirty.as_ref(), "abc");
}

#[test]
fn ios_category_id_is_deterministic_distinguishes_actions_and_caps_at_max() {
    assert_eq!(category_id(&[]), None);

    let a1 = vec![Action::Button { id: "open".into(), label: "Open".into() }];
    let a2 = vec![Action::Button { id: "open".into(), label: "View".into() }];
    let r1 = vec![Action::Reply {
        id: "open".into(),
        placeholder: "Type...".into(),
        label: "Open".into(),
    }];
    let id1 = category_id(&a1).unwrap();
    assert!(id1.starts_with("rune."));
    assert_eq!(id1.len(), "rune.".len() + 16);
    assert_eq!(category_id(&a1), Some(id1.clone()));
    assert_ne!(category_id(&a1), category_id(&a2));
    assert_ne!(category_id(&a1), category_id(&r1));

    // Actions beyond ACTIONS_MAX are ignored when computing the category identifier.
    let mut ten = Vec::new();
    for i in 0..ACTIONS_MAX {
        ten.push(Action::Button { id: format!("b{i}"), label: format!("Btn {i}") });
    }
    let mut eleven = ten.clone();
    eleven.push(Action::Button { id: "extra".into(), label: "Extra".into() });
    assert_eq!(category_id(&ten), category_id(&eleven));
}

#[test]
fn ios_category_ring_deduplicates_and_evicts_oldest() {
    let mut ring = CategoryRing::new(3);
    assert!(ring.insert("c1".into(), 1));
    assert!(!ring.insert("c1".into(), 99));
    assert!(ring.insert("c2".into(), 2));
    assert!(ring.insert("c3".into(), 3));
    assert_eq!(ring.len(), 3);
    assert!(ring.contains("c1"));

    assert!(ring.insert("c4".into(), 4));
    assert_eq!(ring.len(), 3);
    assert!(!ring.contains("c1"));
    let vals: Vec<i32> = ring.values().copied().collect();
    assert_eq!(vals, vec![2, 3, 4]);

    let default_cap: CategoryRing<u8> = CategoryRing::new(CATEGORIES_MAX);
    assert_eq!(default_cap.len(), 0);
}

#[test]
fn ios_build_click_sorts_user_info_filters_system_actions_and_drops_dismiss() {
    // Default tap preserves user info sorted deterministically and leaves `action()` as None.
    let default_click = build_click(
        "n1".into(),
        vec![("z".into(), "last".into()), ("a".into(), "first".into())],
        Some("com.apple.UNNotificationDefaultActionIdentifier"),
        None,
    )
    .unwrap();
    assert_eq!(default_click.id, "n1");
    assert_eq!(default_click.info, vec![("a".into(), "first".into()), ("z".into(), "last".into())]);
    assert_eq!(default_click.get("a"), Some("first"));
    assert_eq!(default_click.action(), None);

    // Explicit swipe-to-dismiss is dropped (not a click).
    assert_eq!(
        build_click(
            "n1".into(),
            vec![("k".into(), "v".into())],
            Some("com.apple.UNNotificationDismissActionIdentifier"),
            None,
        ),
        None
    );

    // Custom button action sets Click::action().
    let button_click = build_click(
        "n2".into(),
        vec![("k".into(), "v".into())],
        Some("approve"),
        None,
    )
    .unwrap();
    assert_eq!(button_click.action(), Some("approve"));
    assert_eq!(button_click.input("approve"), None);
    assert_eq!(button_click.get("k"), Some("v"));

    // Text-input reply action populates both Click::action() and Click::input(id).
    let reply_click = build_click(
        "n3".into(),
        vec![("session".into(), "ses_9".into())],
        Some("reply"),
        Some("ship it".into()),
    )
    .unwrap();
    assert_eq!(reply_click.action(), Some("reply"));
    assert_eq!(reply_click.input("reply"), Some("ship it"));
    assert_eq!(reply_click.get("session"), Some("ses_9"));

    // Empty / missing action identifier behaves like default tap.
    assert!(!is_custom_action(""));
    assert!(!is_custom_action("com.apple.UNNotificationDefaultActionIdentifier"));
    assert!(is_custom_action("snooze"));
    let empty_action = build_click("n4".into(), Vec::new(), Some(""), Some("ignored".into())).unwrap();
    assert_eq!(empty_action.action(), None);
    assert!(empty_action.info.is_empty());
}

#[test]
fn ios_response_dedup_key_normalizes_zero_and_rejects_non_finite() {
    assert_eq!(response_dedup_key("n1", None, None), None);
    assert_eq!(response_dedup_key("n1", None, Some(f64::NAN)), None);
    assert_eq!(response_dedup_key("n1", None, Some(f64::INFINITY)), None);

    let pos_zero = response_dedup_key("n1", None, Some(0.0));
    let neg_zero = response_dedup_key("n1", None, Some(-0.0));
    assert_eq!(pos_zero, neg_zero);

    // Same notification id posted at two different timestamps produces distinct keys.
    assert_ne!(
        response_dedup_key("n1", None, Some(100.25)),
        response_dedup_key("n1", None, Some(101.25))
    );
    // Different action identifiers on the same notification produce distinct keys.
    assert_ne!(
        response_dedup_key("n1", Some("approve"), Some(100.25)),
        response_dedup_key("n1", Some("reject"), Some(100.25))
    );
}

#[test]
fn ios_click_inbox_buffers_fifo_deduplicates_and_evicts_oldest() {
    let mut inbox = ClickInbox::new(2);
    assert!(inbox.record_seen("k1".into()));
    assert!(!inbox.record_seen("k1".into()));

    inbox.push_unchecked(Click { id: "c1".into(), info: Vec::new() });
    inbox.push_unchecked(Click { id: "c2".into(), info: Vec::new() });
    inbox.push_unchecked(Click { id: "c3".into(), info: Vec::new() });
    assert_eq!(inbox.len(), 2);

    let drained: Vec<String> = inbox.drain().into_iter().map(|c| c.id).collect();
    assert_eq!(drained, vec!["c2", "c3"]);
    assert_eq!(inbox.len(), 0);

    // Dedup window is bounded (2 * max_pending = 4): inserting 4 newer keys evicts "k1".
    assert!(inbox.record_seen("k2".into()));
    assert!(inbox.record_seen("k3".into()));
    assert!(inbox.record_seen("k4".into()));
    assert!(inbox.record_seen("k5".into()));
    assert!(inbox.record_seen("k1".into()));

    let default_inbox = ClickInbox::default();
    assert_eq!(default_inbox.len(), 0);
    const { assert!(PENDING_CLICKS_MAX >= 16) };
}

#[test]
fn concurrent_deliver_or_buffer_and_on_click_never_loses_clicks() {
    let _guard = dispatch_lock();
    for round in 0..32usize {
        reset_dispatch();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let barrier = Arc::new(std::sync::Barrier::new(2));

        let b_prod = barrier.clone();
        let producer = std::thread::spawn(move || {
            b_prod.wait();
            for i in 0..8usize {
                let id = format!("r{round}-c{i}");
                let key = response_dedup_key(&id, None, Some((round * 100 + i) as f64));
                deliver_or_buffer(Click { id, info: Vec::new() }, key);
            }
        });

        let sink = seen.clone();
        barrier.wait();
        on_click(move |c| {
            sink.lock().unwrap_or_else(|e| e.into_inner()).push(c.id);
        });
        producer.join().unwrap();

        let mut got = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        got.sort();
        let mut expected: Vec<String> = (0..8usize).map(|i| format!("r{round}-c{i}")).collect();
        expected.sort();
        assert_eq!(got, expected, "lost or duplicated click on round {round}");
    }
    reset_dispatch();
}

#[test]
fn cold_launch_clicks_buffer_until_on_click_and_drain_in_fifo_order() {
    let _guard = dispatch_lock();
    reset_dispatch();

    // Two taps arrive before `on_click` is installed; the duplicate of tap 1 is suppressed.
    let k1 = response_dedup_key("cold-1", None, Some(750_000_001.5));
    let k2 = response_dedup_key("cold-2", Some("open"), Some(750_000_002.5));
    deliver_or_buffer(
        Click { id: "cold-1".into(), info: vec![("k".into(), "v1".into())] },
        k1.clone(),
    );
    deliver_or_buffer(
        Click { id: "cold-1".into(), info: vec![("k".into(), "v1".into())] },
        k1.clone(),
    );
    deliver_or_buffer(
        Click { id: "cold-2".into(), info: vec![("k".into(), "v2".into())] },
        k2,
    );

    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    on_click(move |c| {
        sink.lock().unwrap_or_else(|e| e.into_inner()).push((c.id.clone(), c.get("k").map(str::to_owned)));
    });

    // Installing `on_click` drained both cold-launch clicks once in FIFO order.
    assert_eq!(
        *seen.lock().unwrap_or_else(|e| e.into_inner()),
        vec![
            ("cold-1".to_owned(), Some("v1".to_owned())),
            ("cold-2".to_owned(), Some("v2".to_owned())),
        ]
    );

    // Late duplicate of `cold-1` arriving after `on_click` is still suppressed.
    deliver_or_buffer(
        Click { id: "cold-1".into(), info: vec![("k".into(), "v1".into())] },
        k1,
    );
    assert_eq!(seen.lock().unwrap_or_else(|e| e.into_inner()).len(), 2);

    // A fresh notification with the same id at a newer timestamp delivers immediately.
    deliver_or_buffer(
        Click { id: "cold-1".into(), info: vec![("k".into(), "v3".into())] },
        response_dedup_key("cold-1", None, Some(750_000_009.0)),
    );
    assert_eq!(seen.lock().unwrap_or_else(|e| e.into_inner()).len(), 3);
    assert_eq!(seen.lock().unwrap_or_else(|e| e.into_inner())[2].1.as_deref(), Some("v3"));

    // Replacing the handler does not replay already-drained cold-launch clicks.
    let second = Arc::new(Mutex::new(Vec::new()));
    let sink2 = second.clone();
    on_click(move |c| sink2.lock().unwrap_or_else(|e| e.into_inner()).push(c.id));
    assert!(second.lock().unwrap_or_else(|e| e.into_inner()).is_empty());

    reset_dispatch();
}

#[test]
fn cold_launch_drain_survives_panic_and_reentrant_on_click() {
    let _guard = dispatch_lock();
    reset_dispatch();

    deliver_or_buffer(Click { id: "first".into(), info: Vec::new() }, None);
    deliver_or_buffer(Click { id: "second".into(), info: Vec::new() }, None);
    deliver_or_buffer(Click { id: "third".into(), info: Vec::new() }, None);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    on_click(move |c| {
        if c.id == "first" {
            let next_sink = sink.clone();
            on_click(move |c2| {
                if c2.id == "second" {
                    panic!("second buffered click panic must not skip third");
                }
                next_sink.lock().unwrap_or_else(|e| e.into_inner()).push(c2.id);
            });
        }
    });

    assert_eq!(*seen.lock().unwrap_or_else(|e| e.into_inner()), vec!["third".to_owned()]);
    reset_dispatch();
}

#[test]
fn prepare_and_badge_are_safe_noops_when_unavailable() {
    prepare();
    assert!(!set_badge(5));
    assert!(!clear_badge());
}
