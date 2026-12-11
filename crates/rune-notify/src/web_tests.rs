use crate::web_format::{
    MAX_TRACKED_NOTIFICATIONS, WebNotificationOptions, WebTracker, click_from_notification,
    is_app_focused, is_available, permission_from_str, should_post_for_permission,
};
use crate::{DeliveredNotification, Notification, Permission, Urgency};

#[test]
fn web_availability_requires_secure_window_and_notification_ctor() {
    assert!(is_available(true, Some(true), true));
    // Worker / non-window global lacks `window`.
    assert!(!is_available(false, Some(true), true));
    // Insecure context (`http://` non-localhost) or missing `isSecureContext`.
    assert!(!is_available(true, Some(false), true));
    assert!(!is_available(true, None, true));
    // Browser or restricted iframe without `Notification`.
    assert!(!is_available(true, Some(true), false));
    assert!(!is_available(false, None, false));
}

#[test]
fn web_permission_string_maps_to_permission_enum() {
    assert_eq!(permission_from_str(Some("granted")), Permission::Allowed);
    assert_eq!(permission_from_str(Some("denied")), Permission::Denied);
    assert_eq!(permission_from_str(Some("default")), Permission::NotDetermined);
    assert_eq!(permission_from_str(Some("")), Permission::Unavailable);
    assert_eq!(permission_from_str(Some("prompt")), Permission::Unavailable);
    assert_eq!(permission_from_str(None), Permission::Unavailable);
}

#[test]
fn web_should_post_only_when_permission_is_allowed() {
    assert!(should_post_for_permission(Permission::Allowed));
    assert!(should_post_for_permission(Permission::Provisional));
    assert!(!should_post_for_permission(Permission::NotDetermined));
    assert!(!should_post_for_permission(Permission::Denied));
    assert!(!should_post_for_permission(Permission::Unavailable));
}

#[test]
fn web_notification_options_maps_title_body_tag_and_silent() {
    let silent = Notification::new("n-1", "Build finished").body("All checks passed");
    assert_eq!(
        WebNotificationOptions::from_notification(&silent),
        WebNotificationOptions {
            title: "Build finished",
            body: Some("All checks passed"),
            tag: Some("n-1"),
            silent: true,
            require_interaction: false,
        }
    );

    let audible = Notification::new("", "Ping").sound(true);
    assert_eq!(
        WebNotificationOptions::from_notification(&audible),
        WebNotificationOptions {
            title: "Ping",
            body: None,
            tag: None,
            silent: false,
            require_interaction: false,
        }
    );
}

#[test]
fn web_click_payload_preserves_id_and_user_info() {
    let note = Notification::new("msg-42", "New reply")
        .body("Check PR")
        .info("session", "ses_42")
        .info("route", "/inbox");
    let click = click_from_notification(&note);
    assert_eq!(click.id, "msg-42");
    assert_eq!(click.get("session"), Some("ses_42"));
    assert_eq!(click.get("route"), Some("/inbox"));
    assert_eq!(click.action(), None);
}

#[test]
fn web_app_focused_requires_visible_tab_and_document_focus() {
    assert!(is_app_focused(Some("visible"), Some(true)));
    assert!(!is_app_focused(Some("hidden"), Some(true)));
    assert!(!is_app_focused(Some("visible"), Some(false)));
    assert!(!is_app_focused(Some("visible"), None));
    assert!(!is_app_focused(None, Some(true)));
    assert!(!is_app_focused(None, None));
}

#[test]
fn web_tracker_replaces_same_id_and_removes_by_id_or_seq() {
    let mut tracker = WebTracker::new(MAX_TRACKED_NOTIFICATIONS);
    assert!(tracker.is_empty());

    let seq1 = tracker.alloc_seq();
    let out1 = tracker.insert(seq1, "chat-1".into(), "handle-1");
    assert!(out1.replaced.is_empty());
    assert!(out1.evicted.is_empty());
    assert_eq!(tracker.len(), 1);

    let seq2 = tracker.alloc_seq();
    let out2 = tracker.insert(seq2, "chat-2".into(), "handle-2");
    assert!(out2.replaced.is_empty());
    assert_eq!(tracker.len(), 2);

    // Reposting `chat-1` displaces the older handle without evicting `chat-2`.
    let seq3 = tracker.alloc_seq();
    let out3 = tracker.insert(seq3, "chat-1".into(), "handle-3");
    assert_eq!(out3.replaced, vec!["handle-1"]);
    assert!(out3.evicted.is_empty());
    assert_eq!(tracker.len(), 2);
    assert!(!tracker.contains_seq(seq1));
    assert!(tracker.contains_seq(seq3));

    // A stale `onclose` for `seq1` does not touch the newer `seq3`.
    assert_eq!(tracker.remove_seq(seq1), None);
    assert!(tracker.contains_seq(seq3));

    // `remove_ids` removes matching notifications and leaves others intact.
    assert_eq!(tracker.remove_ids(&["chat-1", "missing"]), vec!["handle-3"]);
    assert!(!tracker.contains_id("chat-1"));
    assert!(tracker.contains_id("chat-2"));

    // Exact `remove_seq` clears the remaining notification.
    assert_eq!(tracker.remove_seq(seq2), Some("handle-2"));
    assert!(tracker.is_empty());
}

#[test]
fn web_tracker_empty_ids_do_not_clobber_each_other() {
    let mut tracker = WebTracker::new(8);
    let seq1 = tracker.alloc_seq();
    let seq2 = tracker.alloc_seq();
    assert!(tracker.insert(seq1, String::new(), "anon-1").replaced.is_empty());
    assert!(tracker.insert(seq2, String::new(), "anon-2").replaced.is_empty());
    assert_eq!(tracker.len(), 2);
    assert_eq!(tracker.remove_seq(seq1), Some("anon-1"));
    assert_eq!(tracker.remove_seq(seq2), Some("anon-2"));
    assert!(tracker.is_empty());
}

#[test]
fn web_tracker_evicts_oldest_entries_when_over_capacity() {
    let mut tracker = WebTracker::new(3);
    for i in 1..=5u32 {
        let seq = tracker.alloc_seq();
        let out = tracker.insert(seq, format!("id-{i}"), i);
        assert!(out.replaced.is_empty());
        if i <= 3 {
            assert!(out.evicted.is_empty());
        } else {
            assert_eq!(out.evicted, vec![i - 3]);
        }
        assert!(tracker.len() <= 3);
    }
    assert!(!tracker.contains_id("id-1"));
    assert!(!tracker.contains_id("id-2"));
    assert!(tracker.contains_id("id-3"));
    assert!(tracker.contains_id("id-4"));
    assert!(tracker.contains_id("id-5"));
}

#[test]
fn web_tracker_zero_capacity_immediately_evicts() {
    let mut tracker = WebTracker::new(0);
    let seq = tracker.alloc_seq();
    let out = tracker.insert(seq, "id-0".into(), "h0");
    assert!(out.replaced.is_empty());
    assert_eq!(out.evicted, vec!["h0"]);
    assert!(tracker.is_empty());
}

#[test]
fn web_tracker_retire_closes_evicted_257th_and_keeps_replaced_open() {
    let mut tracker = WebTracker::new(MAX_TRACKED_NOTIFICATIONS);
    let mut retired = Vec::new();

    for i in 1..=MAX_TRACKED_NOTIFICATIONS {
        let seq = tracker.alloc_seq();
        let outcome = tracker.insert(seq, format!("note-{i}"), i);
        outcome.retire_with(|handle, close| retired.push((handle, close)));
    }
    assert!(retired.is_empty());
    assert_eq!(tracker.len(), MAX_TRACKED_NOTIFICATIONS);

    // Replacing an existing id detaches without closing (`close = false`) so the browser's
    // in-place `tag` replacement stays visible.
    let replace_seq = tracker.alloc_seq();
    let replace_outcome = tracker.insert(replace_seq, "note-2".into(), 10_002);
    replace_outcome.retire_with(|handle, close| retired.push((handle, close)));
    assert_eq!(retired, vec![(2, false)]);
    assert_eq!(tracker.len(), MAX_TRACKED_NOTIFICATIONS);
    retired.clear();

    // Inserting the 257th distinct notification evicts the oldest entry (`note-1`) and retires it
    // with `close = true` so its browser notification is closed rather than left orphaned on screen.
    let next = MAX_TRACKED_NOTIFICATIONS + 1;
    let overflow_seq = tracker.alloc_seq();
    let overflow_outcome = tracker.insert(overflow_seq, format!("note-{next}"), next);
    overflow_outcome.retire_with(|handle, close| retired.push((handle, close)));
    assert_eq!(retired, vec![(1, true)]);
    assert_eq!(tracker.len(), MAX_TRACKED_NOTIFICATIONS);
    assert!(!tracker.contains_id("note-1"));
    assert!(tracker.contains_id(&format!("note-{next}")));
}

#[test]
fn web_notification_options_maps_group_to_tag_and_urgency_to_silent_and_require_interaction() {
    let grouped = Notification::new("msg-1", "New message")
        .group("thread-42")
        .urgency(Urgency::TimeSensitive)
        .sound(true);
    assert_eq!(
        WebNotificationOptions::from_notification(&grouped),
        WebNotificationOptions {
            title: "New message",
            body: None,
            tag: Some("thread-42"),
            silent: false,
            require_interaction: true,
        }
    );

    let low_audible = Notification::new("msg-2", "Background sync")
        .urgency(Urgency::Low)
        .sound(true);
    assert_eq!(
        WebNotificationOptions::from_notification(&low_audible),
        WebNotificationOptions {
            title: "Background sync",
            body: None,
            tag: Some("msg-2"),
            silent: true,
            require_interaction: false,
        }
    );

    let critical = Notification::new("msg-3", "Alert").urgency(Urgency::Critical);
    let opts = WebNotificationOptions::from_notification(&critical);
    assert!(opts.silent);
    assert!(opts.require_interaction);
}

#[test]
fn web_tracker_lists_delivered_and_removes_by_group() {
    let mut tracker = WebTracker::new(MAX_TRACKED_NOTIFICATIONS);
    let s1 = tracker.alloc_seq();
    tracker.insert_with_meta(
        s1,
        "m-1".into(),
        Some("chat-a".into()),
        "Hello".into(),
        Some("chat-a".into()),
        1u32,
    );
    let s2 = tracker.alloc_seq();
    // Different id in the same group shares `tag = "chat-a"`, replacing `m-1` in place.
    let out = tracker.insert_with_meta(
        s2,
        "m-2".into(),
        Some("chat-a".into()),
        "Follow-up".into(),
        Some("chat-a".into()),
        2u32,
    );
    assert_eq!(out.replaced, vec![1]);

    let s3 = tracker.alloc_seq();
    tracker.insert_with_meta(
        s3,
        "m-3".into(),
        Some("chat-b".into()),
        "Other".into(),
        Some("chat-b".into()),
        3u32,
    );

    assert_eq!(
        tracker.delivered(),
        vec![
            DeliveredNotification {
                id: "m-2".into(),
                group: Some("chat-a".into()),
                title: "Follow-up".into(),
            },
            DeliveredNotification {
                id: "m-3".into(),
                group: Some("chat-b".into()),
                title: "Other".into(),
            },
        ]
    );

    assert_eq!(tracker.remove_group("chat-a"), vec![2]);
    assert_eq!(tracker.len(), 1);
    assert_eq!(tracker.delivered()[0].id, "m-3");
}

#[test]
fn web_expiry_timeout_ms_clamps_for_js_set_timeout() {
    use std::time::Duration;
    use crate::web_format::expiry_timeout_ms;

    assert_eq!(expiry_timeout_ms(None), None);
    assert_eq!(expiry_timeout_ms(Some(Duration::ZERO)), None);
    assert_eq!(expiry_timeout_ms(Some(Duration::from_nanos(1))), Some(1));
    assert_eq!(expiry_timeout_ms(Some(Duration::from_secs(12))), Some(12_000));
    assert_eq!(expiry_timeout_ms(Some(Duration::MAX)), Some(i32::MAX as u32));
}
