use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use super::*;

const HRESULT_E_FAIL: i32 = 0x8000_4005_u32 as i32;
const HRESULT_E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
const HRESULT_E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
const HRESULT_ERROR_FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

#[test]
fn setting_error_maps_only_error_not_found_to_allowed() {
    assert_eq!(
        permission_from_setting_error_code(HRESULT_ERROR_NOT_FOUND),
        Permission::Allowed
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_ERROR_FILE_NOT_FOUND),
        Permission::Unavailable
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_E_ACCESSDENIED),
        Permission::Unavailable
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_E_FAIL),
        Permission::Unavailable
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_RPC_E_CHANGED_MODE),
        Permission::Unavailable
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_S_OK),
        Permission::Unavailable
    );
}

#[test]
fn classify_apartment_init_follows_com_balancing_contract() {
    assert_eq!(
        classify_apartment_init(HRESULT_S_OK),
        ApartmentInit::InitializedNeedsUninit
    );
    assert_eq!(
        classify_apartment_init(HRESULT_S_FALSE),
        ApartmentInit::InitializedNeedsUninit
    );
    assert_eq!(
        classify_apartment_init(HRESULT_RPC_E_CHANGED_MODE),
        ApartmentInit::AlreadyInitializedOtherMode
    );
    assert_eq!(
        classify_apartment_init(HRESULT_E_FAIL),
        ApartmentInit::Failed
    );
    assert_eq!(
        classify_apartment_init(HRESULT_E_OUTOFMEMORY),
        ApartmentInit::Failed
    );
}

#[test]
fn apartment_guard_uninitializes_on_s_ok_and_s_false() {
    for hr in [HRESULT_S_OK, HRESULT_S_FALSE] {
        let uninit_calls = Cell::new(0usize);
        {
            let guard = ApartmentGuard::enter(|| hr, || uninit_calls.set(uninit_calls.get() + 1))
                .expect("S_OK and S_FALSE must yield an active guard");
            assert!(guard.needs_uninit());
            assert_eq!(uninit_calls.get(), 0);
        }
        assert_eq!(uninit_calls.get(), 1);
    }
}

#[test]
fn apartment_guard_skips_uninit_on_rpc_e_changed_mode() {
    let uninit_calls = Cell::new(0usize);
    {
        let guard = ApartmentGuard::enter(
            || HRESULT_RPC_E_CHANGED_MODE,
            || uninit_calls.set(uninit_calls.get() + 1),
        )
        .expect("RPC_E_CHANGED_MODE reuses existing apartment");
        assert!(!guard.needs_uninit());
        assert_eq!(uninit_calls.get(), 0);
    }
    assert_eq!(uninit_calls.get(), 0);
}

#[test]
fn apartment_guard_returns_none_and_skips_uninit_on_failure() {
    for hr in [
        HRESULT_E_OUTOFMEMORY,
        HRESULT_E_FAIL,
        HRESULT_E_ACCESSDENIED,
    ] {
        let uninit_calls = Cell::new(0usize);
        let guard = ApartmentGuard::enter(|| hr, || uninit_calls.set(uninit_calls.get() + 1));
        assert!(guard.is_none());
        assert_eq!(uninit_calls.get(), 0);
    }
}

#[test]
fn apartment_guard_uninitializes_after_local_resources_on_unwind() {
    struct LocalResource {
        events: Rc<RefCell<Vec<&'static str>>>,
    }
    impl Drop for LocalResource {
        fn drop(&mut self) {
            self.events.borrow_mut().push("resource_drop");
        }
    }

    let events = Rc::new(RefCell::new(Vec::new()));
    let unwind_events = Rc::clone(&events);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let uninit_events = Rc::clone(&unwind_events);
        let _guard = ApartmentGuard::enter(
            || HRESULT_S_OK,
            move || uninit_events.borrow_mut().push("apartment_uninit"),
        )
        .expect("guard");
        let _resource = LocalResource {
            events: Rc::clone(&unwind_events),
        };
        panic!("simulated failure inside WinRT scope");
    }));
    assert!(result.is_err());
    assert_eq!(*events.borrow(), vec!["resource_drop", "apartment_uninit"]);
}

#[test]
fn write_app_id_values_preserves_existing_icon_uri_when_omitted() {
    let mut reg = BTreeMap::from([
        ("DisplayName".to_owned(), "Old Name".to_owned()),
        (
            "IconUri".to_owned(),
            r"C:\Program Files\App\installer.ico".to_owned(),
        ),
    ]);
    let identity = Identity::new("com.example.app", "New Name");

    let res = write_app_id_values(
        &identity,
        |k, v| -> Result<(), &'static str> {
            reg.insert(k.to_owned(), v.to_owned());
            Ok(())
        },
        |k, e| format!("{k}: {e}"),
    );

    assert_eq!(res, Ok(()));
    assert_eq!(reg.get("DisplayName").map(String::as_str), Some("New Name"));
    assert_eq!(
        reg.get("IconUri").map(String::as_str),
        Some(r"C:\Program Files\App\installer.ico")
    );
}

#[test]
fn write_app_id_values_sets_and_replaces_icon_uri_when_provided() {
    let mut reg = BTreeMap::new();
    let first = Identity::new("com.example.app", "Example").icon(r"C:\app\first.png");
    write_app_id_values(
        &first,
        |k, v| -> Result<(), &'static str> {
            reg.insert(k.to_owned(), v.to_owned());
            Ok(())
        },
        |k, e| format!("{k}: {e}"),
    )
    .expect("initial registration succeeds");
    assert_eq!(
        reg.get("IconUri").map(String::as_str),
        Some(r"C:\app\first.png")
    );

    let second = Identity::new("com.example.app", "").icon(r"C:\app\second.ico");
    write_app_id_values(
        &second,
        |k, v| -> Result<(), &'static str> {
            reg.insert(k.to_owned(), v.to_owned());
            Ok(())
        },
        |k, e| format!("{k}: {e}"),
    )
    .expect("update succeeds");
    assert_eq!(
        reg.get("DisplayName").map(String::as_str),
        Some("com.example.app")
    );
    assert_eq!(
        reg.get("IconUri").map(String::as_str),
        Some(r"C:\app\second.ico")
    );
}

#[test]
fn write_app_id_values_leaves_icon_uri_absent_on_fresh_key_when_omitted() {
    let mut reg = BTreeMap::new();
    let identity = Identity::new("com.example.dev", "Example Dev");

    write_app_id_values(
        &identity,
        |k, v| -> Result<(), &'static str> {
            reg.insert(k.to_owned(), v.to_owned());
            Ok(())
        },
        |k, e| format!("{k}: {e}"),
    )
    .expect("fresh registration succeeds");

    assert_eq!(
        reg.get("DisplayName").map(String::as_str),
        Some("Example Dev")
    );
    assert!(!reg.contains_key("IconUri"));
}

#[test]
fn write_app_id_values_propagates_errors_without_continuing() {
    let mut written = Vec::new();
    let identity = Identity::new("com.example.app", "Example").icon(r"C:\app\icon.png");

    let display_err = write_app_id_values(
        &identity,
        |k, _| -> Result<(), &'static str> {
            written.push(k.to_owned());
            Err("access denied")
        },
        |k, e| format!("{k}: {e}"),
    );
    assert_eq!(display_err, Err("DisplayName: access denied".to_owned()));
    assert_eq!(written, vec!["DisplayName"]);

    written.clear();
    let icon_err = write_app_id_values(
        &identity,
        |k, _| -> Result<(), &'static str> {
            written.push(k.to_owned());
            if k == "IconUri" {
                Err("disk full")
            } else {
                Ok(())
            }
        },
        |k, e| format!("{k}: {e}"),
    );
    assert_eq!(icon_err, Err("IconUri: disk full".to_owned()));
    assert_eq!(written, vec!["DisplayName", "IconUri"]);
}

#[test]
fn xml_1_0_char_predicate_matches_spec_boundaries() {
    for cp in 0x00u32..=0x1F {
        let c = char::from_u32(cp).expect("valid scalar value");
        let expected = matches!(cp, 0x09 | 0x0A | 0x0D);
        assert_eq!(
            is_xml_1_0_char(c),
            expected,
            "unexpected result for U+{cp:04X}"
        );
    }
    assert!(is_xml_1_0_char('\u{0020}'));
    assert!(is_xml_1_0_char('\u{007E}'));
    assert!(is_xml_1_0_char('\u{D7FF}'));
    assert!(is_xml_1_0_char('\u{E000}'));
    assert!(is_xml_1_0_char('\u{FFFD}'));
    assert!(!is_xml_1_0_char('\u{FFFE}'));
    assert!(!is_xml_1_0_char('\u{FFFF}'));
    assert!(is_xml_1_0_char('\u{10000}'));
    assert!(is_xml_1_0_char('🚀'));
    assert!(is_xml_1_0_char('\u{10FFFF}'));
}

#[test]
fn escape_xml_strips_illegal_noncharacters_and_controls_while_preserving_whitespace() {
    let mut input = String::from("a");
    for cp in 0x00u32..=0x1F {
        input.push(char::from_u32(cp).expect("C0 scalar"));
    }
    input.push_str("b\u{007F}\u{0080}\u{0085}\u{009F}c\u{FFFE}\u{FFFF}\u{FFFD}d");
    input.push_str("<tag attr=\"v\" & 'q'>\u{10000}🚀");

    assert_eq!(
        escape_xml(&input),
        "a\t\n\rbc\u{FFFD}d&lt;tag attr=&quot;v&quot; &amp; &apos;q&apos;&gt;\u{10000}🚀"
    );
    assert_eq!(escape_xml(""), "");
    assert_eq!(escape_xml("\u{FFFE}\u{FFFF}\0\x0B\x0C\x1B"), "");
}

#[test]
fn should_post_for_permission_gates_on_setting_and_reuses_error_not_found_mapping() {
    assert!(should_post_for_permission(Permission::Allowed));
    assert!(should_post_for_permission(Permission::Provisional));
    assert!(!should_post_for_permission(Permission::NotDetermined));
    assert!(!should_post_for_permission(Permission::Denied));
    assert!(!should_post_for_permission(Permission::Unavailable));

    assert!(should_post_for_permission(
        permission_from_setting_error_code(HRESULT_ERROR_NOT_FOUND)
    ));
    assert!(!should_post_for_permission(
        permission_from_setting_error_code(HRESULT_E_ACCESSDENIED)
    ));
    assert!(!should_post_for_permission(
        permission_from_setting_error_code(HRESULT_E_FAIL)
    ));
}

#[test]
fn click_retention_default_exceeds_legacy_64_and_clamps_bounds() {
    assert_eq!(DEFAULT_CLICK_RETENTION, 256);
    assert!(DEFAULT_CLICK_RETENTION > 64);
    assert_eq!(clamp_click_retention(0), 1);
    assert_eq!(clamp_click_retention(1), 1);
    assert_eq!(clamp_click_retention(128), 128);
    assert_eq!(
        clamp_click_retention(DEFAULT_CLICK_RETENTION),
        DEFAULT_CLICK_RETENTION
    );
    assert_eq!(
        clamp_click_retention(MAX_CLICK_RETENTION),
        MAX_CLICK_RETENTION
    );
    assert_eq!(
        clamp_click_retention(MAX_CLICK_RETENTION + 1),
        MAX_CLICK_RETENTION
    );
    assert_eq!(clamp_click_retention(usize::MAX), MAX_CLICK_RETENTION);
}

#[test]
fn posted_tracker_retains_256_by_default_and_evicts_oldest_fifo() {
    let mut tracker = PostedTracker::new();
    assert_eq!(tracker.limit(), DEFAULT_CLICK_RETENTION);

    for i in 0..DEFAULT_CLICK_RETENTION {
        let displaced = tracker.insert(format!("id-{i}"), format!("tag-{i}"), i as i64);
        assert!(
            displaced.is_empty(),
            "entry {i} should fit within default retention"
        );
    }
    assert_eq!(tracker.len(), DEFAULT_CLICK_RETENTION);
    assert_eq!(tracker.id_for_tag("tag-0"), Some("id-0"));
    assert_eq!(tracker.id_for_tag("tag-64"), Some("id-64"));

    let displaced = tracker.insert("id-256".into(), "tag-256".into(), 256);
    assert_eq!(displaced.len(), 1);
    assert_eq!(displaced[0].id, "id-0");
    assert_eq!(displaced[0].tag, "tag-0");
    assert_eq!(displaced[0].handle, 0);
    assert_eq!(tracker.len(), DEFAULT_CLICK_RETENTION);
    assert_eq!(tracker.id_for_tag("tag-0"), None);
    assert_eq!(tracker.id_for_tag("tag-1"), Some("id-1"));
    assert_eq!(tracker.id_for_tag("tag-256"), Some("id-256"));
}

#[test]
fn posted_tracker_replaces_same_tag_without_evicting_unrelated_entry_at_cap() {
    let mut tracker = PostedTracker::new();
    let (applied, evicted) = tracker.set_limit(3);
    assert_eq!(applied, 3);
    assert!(evicted.is_empty());

    assert!(tracker.insert("id-a".into(), "tag-a".into(), 10).is_empty());
    assert!(tracker.insert("id-b".into(), "tag-b".into(), 20).is_empty());
    assert!(tracker.insert("id-c".into(), "tag-c".into(), 30).is_empty());

    let displaced = tracker.insert("id-a-v2".into(), "tag-a".into(), 11);
    assert_eq!(displaced.len(), 1);
    assert_eq!(displaced[0].id, "id-a");
    assert_eq!(displaced[0].handle, 10);
    assert_eq!(tracker.len(), 3);
    assert_eq!(tracker.id_for_tag("tag-a"), Some("id-a-v2"));
    assert_eq!(tracker.id_for_tag("tag-b"), Some("id-b"));
    assert_eq!(tracker.id_for_tag("tag-c"), Some("id-c"));

    // Next distinct insert evicts `tag-b` (now oldest because `tag-a` moved to back).
    let displaced = tracker.insert("id-d".into(), "tag-d".into(), 40);
    assert_eq!(displaced.len(), 1);
    assert_eq!(displaced[0].tag, "tag-b");
    assert_eq!(displaced[0].handle, 20);
}

#[test]
fn posted_tracker_set_limit_shrinks_fifo_and_remove_tag_returns_removed() {
    let mut tracker = PostedTracker::new();
    for i in 1..=5 {
        assert!(
            tracker
                .insert(format!("long-id-{i}"), format!("t{i}"), i as i64)
                .is_empty()
        );
    }

    let (applied, evicted) = tracker.set_limit(3);
    assert_eq!(applied, 3);
    assert_eq!(
        evicted.iter().map(|e| e.handle).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(tracker.len(), 3);
    assert_eq!(tracker.id_for_tag("t2"), None);
    assert_eq!(tracker.id_for_tag("t3"), Some("long-id-3"));

    let removed = tracker.remove_tag("t4");
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].handle, 4);
    assert!(tracker.remove_tag("missing").is_empty());
    assert_eq!(tracker.len(), 2);

    // Requesting 0 clamps to 1 and keeps only the newest entry (`t5`).
    let (applied, evicted) = tracker.set_limit(0);
    assert_eq!(applied, 1);
    assert_eq!(
        evicted.iter().map(|e| e.handle).collect::<Vec<_>>(),
        vec![3]
    );
    assert_eq!(tracker.id_for_tag("t5"), Some("long-id-5"));
}

#[test]
fn event_token_detaches_exactly_once_across_replace_remove_and_evict() {
    let detached = Rc::new(RefCell::new(Vec::new()));
    let mut token = EventToken::new(42);
    assert!(token.is_attached());
    token.detach_with(|t| detached.borrow_mut().push(t));
    assert!(!token.is_attached());
    token.detach_with(|t| detached.borrow_mut().push(t));
    assert_eq!(*detached.borrow(), vec![42]);

    detached.borrow_mut().clear();
    let mut tracker = PostedTracker::new();
    let (applied, evicted) = tracker.set_limit(2);
    assert_eq!(applied, 2);
    assert!(evicted.is_empty());
    assert!(
        tracker
            .insert("a".into(), "a".into(), EventToken::new(101))
            .is_empty()
    );
    assert!(
        tracker
            .insert("b".into(), "b".into(), EventToken::new(102))
            .is_empty()
    );

    for mut entry in tracker.insert("a2".into(), "a".into(), EventToken::new(103)) {
        entry.handle.detach_with(|t| detached.borrow_mut().push(t));
    }
    for mut entry in tracker.insert("c".into(), "c".into(), EventToken::new(104)) {
        entry.handle.detach_with(|t| detached.borrow_mut().push(t));
    }
    for mut entry in tracker.remove_tag("c") {
        entry.handle.detach_with(|t| detached.borrow_mut().push(t));
    }
    assert_eq!(*detached.borrow(), vec![101, 102, 104]);
}

#[test]
fn toast_key_preserves_short_ids_and_matches_legacy_default_hasher_for_overlong_ids() {
    use std::hash::{Hash, Hasher};

    assert_eq!(toast_key("short-id"), "short-id");

    let exact_64 = "a".repeat(TOAST_KEY_MAX);
    assert_eq!(toast_key(&exact_64), exact_64);

    let multibyte_64 = "é".repeat(TOAST_KEY_MAX);
    assert_eq!(toast_key(&multibyte_64), multibyte_64);

    let over_64 = "b".repeat(TOAST_KEY_MAX + 1);
    let mut legacy = std::collections::hash_map::DefaultHasher::new();
    over_64.as_str().hash(&mut legacy);
    let expected = format!("{:016x}", legacy.finish());

    let hashed = toast_key(&over_64);
    assert_eq!(hashed.len(), 16);
    assert_eq!(hashed, expected);
    assert_eq!(hashed, toast_key(&over_64));
}

#[test]
fn toast_group_namespaces_user_groups_without_colliding_with_default_group() {
    assert_eq!(toast_group(None), DEFAULT_GROUP);
    assert_eq!(toast_group(Some("")), DEFAULT_GROUP);

    let user_rune = toast_group(Some(DEFAULT_GROUP));
    assert_ne!(user_rune, DEFAULT_GROUP);
    assert_eq!(user_rune, format!("{USER_GROUP_PREFIX}{DEFAULT_GROUP}"));
    assert_eq!(group_from_toast(&user_rune), Some(DEFAULT_GROUP.to_owned()));

    let chat = toast_group(Some("chat-42"));
    assert_eq!(chat, "g:chat-42");
    assert_eq!(group_from_toast(&chat), Some("chat-42".to_owned()));

    let nested = toast_group(Some("g:nested"));
    assert_eq!(nested, "g:g:nested");
    assert_eq!(group_from_toast(&nested), Some("g:nested".to_owned()));

    assert_eq!(group_from_toast(""), None);
    assert_eq!(group_from_toast(DEFAULT_GROUP), None);
    assert_eq!(group_from_toast(USER_GROUP_PREFIX), None);
    assert_eq!(group_from_toast("legacy-group"), Some("legacy-group".to_owned()));

    let exact_62 = "a".repeat(TOAST_KEY_MAX - USER_GROUP_PREFIX.len());
    let encoded_62 = toast_group(Some(&exact_62));
    assert_eq!(encoded_62.len(), TOAST_KEY_MAX);
    assert_eq!(group_from_toast(&encoded_62), Some(exact_62));

    let over_62 = "c".repeat(TOAST_KEY_MAX - USER_GROUP_PREFIX.len() + 1);
    let encoded_over_62 = toast_group(Some(&over_62));
    assert!(encoded_over_62.starts_with(USER_GROUP_PREFIX));
    assert!(encoded_over_62.len() <= TOAST_KEY_MAX);
    assert_eq!(
        group_from_toast(&encoded_over_62),
        Some(encoded_over_62.strip_prefix(USER_GROUP_PREFIX).unwrap().to_owned())
    );

    let over_64 = "b".repeat(TOAST_KEY_MAX + 1);
    let encoded_over_64 = toast_group(Some(&over_64));
    assert_eq!(encoded_over_64, format!("{USER_GROUP_PREFIX}{}", toast_key(&over_64)));
    assert_eq!(group_from_toast(&encoded_over_64), Some(toast_key(&over_64)));
}

#[test]
fn format_toast_xml_maps_urgency_scenario_audio_actions_and_xml_escaping() {
    let normal_silent = Notification::new("n-1", "Normal & <Quiet>").body("Line\u{FFFE}1");
    let xml = format_toast_xml(&normal_silent, None, false);
    assert!(!xml.contains("scenario="));
    assert!(xml.contains("<audio silent=\"true\"/>"));
    assert!(xml.contains("<text>Normal &amp; &lt;Quiet&gt;</text>"));
    assert!(xml.contains("<text>Line1</text>"));

    let normal_sound = Notification::new("n-2", "Normal Sound").sound(true);
    let xml = format_toast_xml(&normal_sound, None, false);
    assert!(!xml.contains("scenario="));
    assert!(!xml.contains("<audio silent=\"true\"/>"));

    let low_sound = Notification::new("n-3", "Low Priority")
        .sound(true)
        .urgency(Urgency::Low);
    let xml = format_toast_xml(&low_sound, None, false);
    assert!(!xml.contains("scenario="));
    assert!(xml.contains("<audio silent=\"true\"/>"));

    let urgent = Notification::new("n-4", "Deadline")
        .urgency(Urgency::TimeSensitive)
        .sound(true)
        .action("open", "Open")
        .reply("msg", "Type reply", "Send");
    let xml = format_toast_xml(&urgent, Some("myapp"), false);
    assert!(xml.starts_with("<toast scenario=\"urgent\" activationType=\"protocol\" "));
    assert!(!xml.contains("<audio silent=\"true\"/>"));
    assert!(xml.contains("<input id=\"msg\" type=\"text\" placeHolderContent=\"Type reply\"/>"));
    assert!(xml.contains("<action content=\"Open\" "));
    assert!(xml.contains("<action content=\"Send\" "));
    assert!(xml.contains("activationType=\"foreground\""));
    assert!(xml.contains("hint-inputId=\"msg\"/>"));

    let critical_silent = Notification::new("n-5", "Critical")
        .urgency(Urgency::Critical)
        .action("ack", "Ack");
    let xml = format_toast_xml(&critical_silent, None, true);
    assert!(xml.starts_with("<toast scenario=\"urgent\" launch=\""));
    assert!(xml.contains("activationType=\"background\"/>"));
    assert!(xml.contains("<audio silent=\"true\"/>"));
}

#[test]
fn posted_tracker_tracks_groups_and_isolates_user_rune_group_from_ungrouped() {
    let mut tracker = PostedTracker::new();
    let ungrouped = toast_group(None);
    let named_rune = toast_group(Some(DEFAULT_GROUP));
    let grp_a = toast_group(Some("grp-a"));

    tracker.insert_grouped("id-ungrouped".into(), "t0".into(), ungrouped, 0i64);
    tracker.insert_grouped("id-rune".into(), "t1".into(), named_rune.clone(), 1i64);
    tracker.insert_grouped("id-a1".into(), "t2".into(), grp_a.clone(), 2i64);
    tracker.insert_grouped("id-a2".into(), "t3".into(), grp_a.clone(), 3i64);
    assert_eq!(tracker.len(), 4);

    let removed_rune = tracker.remove_group(&named_rune);
    assert_eq!(
        removed_rune.iter().map(|e| e.handle).collect::<Vec<_>>(),
        vec![1]
    );
    assert_eq!(tracker.id_for_tag("t0"), Some("id-ungrouped"));

    let removed_a = tracker.remove_group(&grp_a);
    assert_eq!(
        removed_a.iter().map(|e| e.handle).collect::<Vec<_>>(),
        vec![2, 3]
    );
    assert_eq!(tracker.len(), 1);
    assert_eq!(tracker.id_for_tag("t0"), Some("id-ungrouped"));
    assert!(tracker.remove_group("missing").is_empty());
}

#[test]
fn toast_binding_xml_emits_escaped_avatar_and_hero_images() {
    let plain = toast_binding_xml("Hello", "World", None, None);
    assert_eq!(
        plain,
        "<visual><binding template=\"ToastGeneric\"><text>Hello</text><text>World</text></binding></visual>"
    );

    let with_avatar = toast_binding_xml(
        "Alice",
        "Hi",
        Some("file:///C:/Users/Alice/avatar.png"),
        None,
    );
    assert!(with_avatar.contains(
        "<image placement=\"appLogoOverride\" hint-crop=\"circle\" src=\"file:///C:/Users/Alice/avatar.png\"/>"
    ));
    assert!(!with_avatar.contains("placement=\"hero\""));

    let with_both = toast_binding_xml(
        "Alice",
        "Photo",
        Some("file:///C:/Users/A & B/\"me\"'s<av>.png\0"),
        Some("file:///C:/Users/A & B/pic\"1'<>.jpg"),
    );
    assert!(with_both.contains(
        "<image placement=\"appLogoOverride\" hint-crop=\"circle\" src=\"file:///C:/Users/A &amp; B/&quot;me&quot;&apos;s&lt;av&gt;.png\"/>"
    ));
    assert!(with_both.contains(
        "<image placement=\"hero\" src=\"file:///C:/Users/A &amp; B/pic&quot;1&apos;&lt;&gt;.jpg\"/>"
    ));
    assert!(!with_both.contains('\0'));
}

#[test]
fn windows_expiration_universal_time_computes_and_saturates() {
    use std::time::Duration;

    assert_eq!(expiration_universal_time(133_000_000_000_000_000, None), None);
    assert_eq!(
        expiration_universal_time(133_000_000_000_000_000, Some(Duration::ZERO)),
        None
    );
    assert_eq!(
        expiration_universal_time(133_000_000_000_000_000, Some(Duration::from_secs(60))),
        Some(133_000_000_000_000_000 + 600_000_000)
    );
    assert_eq!(
        expiration_universal_time(i64::MAX - 5, Some(Duration::from_secs(1))),
        Some(i64::MAX)
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_unregistered_permission_and_delivered_invoke_callback_synchronously() {
    use std::sync::{Arc, Mutex};

    let caller_tid = std::thread::current().id();
    let perm_result = Arc::new(Mutex::new(None));
    let perm_slot = Arc::clone(&perm_result);
    crate::windows::permission(move |perm| {
        *perm_slot.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((perm, std::thread::current().id()));
    });
    assert_eq!(
        *perm_result.lock().unwrap_or_else(|e| e.into_inner()),
        Some((Permission::Unavailable, caller_tid)),
        "unregistered permission(cb) must invoke cb(Unavailable) synchronously on caller thread"
    );

    let delivered_result = Arc::new(Mutex::new(None));
    let delivered_slot = Arc::clone(&delivered_result);
    crate::windows::delivered(move |list| {
        *delivered_slot.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((list.len(), std::thread::current().id()));
    });
    assert_eq!(
        *delivered_result.lock().unwrap_or_else(|e| e.into_inner()),
        Some((0, caller_tid)),
        "unregistered delivered(cb) must invoke cb(empty) synchronously on caller thread"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_permission_and_delivered_do_not_block_caller_when_mta_is_occupied() {
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::time::Duration;

    const CALL_TIMEOUT: Duration = Duration::from_secs(2);
    const TIMEOUT: Duration = Duration::from_secs(10);

    // Release guard so a panicking assertion never leaves the shared `WINRT_MTA` worker parked.
    struct ReleaseOnDrop(Arc<(Mutex<bool>, Condvar)>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.0;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cvar.notify_all();
        }
    }

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let release_guard = ReleaseOnDrop(Arc::clone(&gate));
    let (entered_tx, entered_rx) = mpsc::sync_channel::<()>(1);
    let (blocker_done_tx, blocker_done_rx) = mpsc::sync_channel::<()>(1);
    let worker_gate = Arc::clone(&gate);

    let blocker = std::thread::spawn(move || {
        crate::windows::run_in_winrt_mta(move || {
            entered_tx.send(()).ok();
            let (lock, cvar) = &*worker_gate;
            let mut released = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*released {
                let (guard, wait) = cvar
                    .wait_timeout(released, TIMEOUT)
                    .unwrap_or_else(|e| e.into_inner());
                released = guard;
                if wait.timed_out() {
                    break;
                }
            }
        });
        blocker_done_tx.send(()).ok();
    });

    entered_rx
        .recv_timeout(TIMEOUT)
        .expect("WINRT_MTA worker must enter barrier within timeout");

    let test_tid = std::thread::current().id();
    let (caller_done_tx, caller_done_rx) = mpsc::sync_channel::<std::thread::ThreadId>(1);
    let (perm_tx, perm_rx) = mpsc::sync_channel(1);
    let (delivered_tx, delivered_rx) = mpsc::sync_channel(1);

    let caller = std::thread::spawn(move || {
        let caller_tid = std::thread::current().id();
        crate::windows::permission_for_app("rune.test.async.queries".into(), move |perm| {
            let current = std::thread::current();
            perm_tx
                .send((perm, current.id(), current.name().map(str::to_owned)))
                .ok();
        });
        crate::windows::delivered_for_app("rune.test.async.queries".into(), move |list| {
            let current = std::thread::current();
            delivered_tx
                .send((list.len(), current.id(), current.name().map(str::to_owned)))
                .ok();
        });
        caller_done_tx.send(caller_tid).ok();
    });

    // Both calls must return promptly BEFORE the MTA barrier is released.
    let caller_tid = caller_done_rx
        .recv_timeout(CALL_TIMEOUT)
        .expect("permission and delivered must return immediately while WINRT_MTA is occupied");
    caller.join().expect("caller helper thread panicked");

    assert!(
        matches!(perm_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "permission callback must stay queued while WINRT_MTA is occupied"
    );
    assert!(
        matches!(delivered_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "delivered callback must stay queued while WINRT_MTA is occupied"
    );

    drop(release_guard);
    blocker_done_rx
        .recv_timeout(TIMEOUT)
        .expect("MTA barrier helper thread must exit within timeout after barrier release");
    blocker.join().expect("MTA barrier helper thread panicked");

    let (_perm, perm_tid, perm_thread_name) = perm_rx
        .recv_timeout(TIMEOUT)
        .expect("permission callback must fire once WINRT_MTA unblocks");
    assert_ne!(perm_tid, caller_tid);
    assert_ne!(perm_tid, test_tid);
    assert_eq!(
        perm_thread_name.as_deref(),
        Some(crate::windows::WINRT_MTA_THREAD_NAME)
    );

    let (_count, delivered_tid, delivered_thread_name) = delivered_rx
        .recv_timeout(TIMEOUT)
        .expect("delivered callback must fire once WINRT_MTA unblocks");
    assert_ne!(delivered_tid, caller_tid);
    assert_ne!(delivered_tid, test_tid);
    assert_eq!(
        delivered_thread_name.as_deref(),
        Some(crate::windows::WINRT_MTA_THREAD_NAME)
    );
    assert_eq!(perm_tid, delivered_tid);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_callback_guard_invokes_once_on_deliver_or_drop_fallback() {
    use std::sync::{Arc, Mutex};

    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let guard = crate::windows::CallbackGuard::new(
        move |perm: Permission| sink.lock().unwrap_or_else(|e| e.into_inner()).push(perm),
        Permission::Unavailable,
    );
    assert!(seen.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    drop(guard);
    assert_eq!(
        *seen.lock().unwrap_or_else(|e| e.into_inner()),
        vec![Permission::Unavailable]
    );

    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let guard = crate::windows::CallbackGuard::new(
        move |perm: Permission| sink.lock().unwrap_or_else(|e| e.into_inner()).push(perm),
        Permission::Unavailable,
    );
    guard.deliver(Permission::Allowed);
    assert_eq!(
        *seen.lock().unwrap_or_else(|e| e.into_inner()),
        vec![Permission::Allowed]
    );

    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = crate::windows::CallbackGuard::new(
            move |list: Vec<crate::DeliveredNotification>| {
                sink.lock().unwrap_or_else(|e| e.into_inner()).push(list.len());
            },
            Vec::new(),
        );
        panic!("simulated WinRT query panic before deliver");
    }));
    assert!(unwound.is_err());
    assert_eq!(*seen.lock().unwrap_or_else(|e| e.into_inner()), vec![0]);

    // A panicking fallback callback during an outer unwind must be caught rather than aborting.
    let fallback_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fallback_flag = Arc::clone(&fallback_ran);
    let double_unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = crate::windows::CallbackGuard::new(
            move |_perm: Permission| {
                fallback_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                panic!("simulated panicking fallback callback during unwind");
            },
            Permission::Unavailable,
        );
        panic!("simulated outer WinRT query panic");
    }));
    assert!(double_unwind.is_err());
    assert!(fallback_ran.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn toast_key_and_group_enforce_64_utf16_code_unit_winrt_hstring_limit() {
    let emoji = "🔔"; // U+1F514: 4 UTF-8 bytes, 2 UTF-16 code units (surrogate pair).
    let group_max = TOAST_KEY_MAX - USER_GROUP_PREFIX.len();

    let exact_tag = emoji.repeat(TOAST_KEY_MAX / 2);
    assert_eq!(exact_tag.encode_utf16().count(), TOAST_KEY_MAX);
    assert_eq!(toast_key(&exact_tag), exact_tag);

    let boundary_tag = format!("{}{emoji}", "a".repeat(TOAST_KEY_MAX - 1));
    assert_eq!(boundary_tag.chars().count(), TOAST_KEY_MAX);
    assert_eq!(boundary_tag.encode_utf16().count(), TOAST_KEY_MAX + 1);
    let hashed_boundary_tag = toast_key(&boundary_tag);
    assert_eq!(hashed_boundary_tag.len(), 16);
    assert_eq!(hashed_boundary_tag, hash_toast_key(&boundary_tag));

    let over_tag = emoji.repeat(TOAST_KEY_MAX);
    assert_eq!(over_tag.chars().count(), TOAST_KEY_MAX);
    assert_eq!(over_tag.encode_utf16().count(), TOAST_KEY_MAX * 2);
    let hashed_over_tag = toast_key(&over_tag);
    assert_eq!(hashed_over_tag.len(), 16);
    assert_eq!(hashed_over_tag, hash_toast_key(&over_tag));

    let exact_group = emoji.repeat(group_max / 2);
    assert_eq!(exact_group.encode_utf16().count(), group_max);
    let encoded_exact_group = toast_group(Some(&exact_group));
    assert_eq!(encoded_exact_group, format!("{USER_GROUP_PREFIX}{exact_group}"));
    assert_eq!(encoded_exact_group.encode_utf16().count(), TOAST_KEY_MAX);
    assert_eq!(group_from_toast(&encoded_exact_group), Some(exact_group));

    let boundary_group = format!("{}{emoji}", "a".repeat(group_max - 1));
    assert_eq!(boundary_group.chars().count(), group_max);
    assert_eq!(boundary_group.encode_utf16().count(), group_max + 1);
    let encoded_boundary_group = toast_group(Some(&boundary_group));
    let expected_group_hash = hash_toast_key(&boundary_group);
    assert_eq!(encoded_boundary_group, format!("{USER_GROUP_PREFIX}{expected_group_hash}"));
    assert_eq!(encoded_boundary_group.encode_utf16().count(), USER_GROUP_PREFIX.len() + 16);
    assert_eq!(group_from_toast(&encoded_boundary_group), Some(expected_group_hash));
}

#[test]
fn parse_activation_args_handles_protocol_urls_and_button_queries() {
    let url = "OpenCode://Notification/run-ses_1?session=ses_1&server=sidecar&window=w1";
    let click = parse_activation_args(
        url,
        Some("opencode"),
        vec![("input.reply".into(), "ok".into())],
    )
    .expect("matching adopted scheme parses protocol link");
    assert_eq!(click.id, "run-ses_1");
    assert_eq!(click.get("session"), Some("ses_1"));
    assert_eq!(click.get("server"), Some("sidecar"));
    assert_eq!(click.get("input.reply"), Some("ok"));
    assert!(parse_protocol_click(url, "opencode").is_some());
    assert!(parse_protocol_click(url, "other").is_none());
    let btn = parse_activation_args(
        "rune.action=once&rune.id=req-9&session=ses_9",
        None,
        Vec::new(),
    )
    .expect("query-encoded button args parse without scheme");
    assert_eq!(btn.id, "req-9");
    assert_eq!(btn.action(), Some("once"));
    assert_eq!(btn.get("session"), Some("ses_9"));
}

struct FakeFg {
    us: u32,
    owner: u32,
    them: u32,
    attach_ok: bool,
    fg_results: Vec<bool>,
    calls: Vec<String>,
}

impl ForegroundOps for FakeFg {
    fn restore_or_show(&mut self) { self.calls.push("show".into()); }
    fn set_foreground(&mut self) -> bool {
        self.calls.push("fg".into());
        self.fg_results.remove(0)
    }
    fn bring_to_top(&mut self) { self.calls.push("top".into()); }
    fn pulse_topmost(&mut self) { self.calls.push("pulse".into()); }
    fn current_thread(&self) -> u32 { self.us }
    fn owner_thread(&self) -> u32 { self.owner }
    fn foreground_thread(&self) -> u32 { self.them }
    fn attach_thread_input(&mut self, from: u32, to: u32, attach: bool) -> bool {
        self.calls.push(format!("{}:{from}->{to}", if attach { "att" } else { "det" }));
        !attach || self.attach_ok
    }
}

#[test]
fn raise_window_fast_path_stops_after_first_set_foreground() {
    let mut fg = FakeFg { us: 1, owner: 1, them: 2, attach_ok: true, fg_results: vec![true], calls: vec![] };
    assert!(raise_window(&mut fg));
    assert_eq!(fg.calls, ["show", "fg"]);
}

#[test]
fn raise_window_attaches_caller_and_owner_then_detaches_in_reverse() {
    let mut fg = FakeFg { us: 1, owner: 2, them: 3, attach_ok: true, fg_results: vec![false, true], calls: vec![] };
    assert!(raise_window(&mut fg));
    assert_eq!(fg.calls, ["show", "fg", "att:1->3", "att:2->3", "top", "fg", "det:2->3", "det:1->3"]);
}

#[test]
fn raise_window_pulses_topmost_when_foreground_missing_or_attach_denied() {
    let mut null_fg = FakeFg { us: 1, owner: 1, them: 0, attach_ok: true, fg_results: vec![false, true], calls: vec![] };
    assert!(raise_window(&mut null_fg));
    assert_eq!(null_fg.calls, ["show", "fg", "pulse", "top", "fg"]);
    let mut denied = FakeFg { us: 1, owner: 1, them: 2, attach_ok: false, fg_results: vec![false, false], calls: vec![] };
    assert!(!raise_window(&mut denied));
    assert_eq!(denied.calls, ["show", "fg", "att:1->2", "pulse", "top", "fg"]);
}
