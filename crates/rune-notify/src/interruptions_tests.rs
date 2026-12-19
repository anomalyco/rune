use crate::interruptions::{
    APPLE_FOCUS_AUTHORIZED, APPLE_FOCUS_DENIED, APPLE_FOCUS_NOT_DETERMINED, APPLE_FOCUS_RESTRICTED,
    FDO_INHIBITED_PROP, FDO_NOTIFICATIONS_IFACE, INTERRUPTION_FILTER_ALARMS,
    INTERRUPTION_FILTER_ALL, INTERRUPTION_FILTER_NONE, INTERRUPTION_FILTER_PRIORITY,
    INTERRUPTION_FILTER_UNKNOWN, LinuxPropertyUpdate, QUNS_ACCEPTS_NOTIFICATIONS, QUNS_APP,
    QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE, QUNS_QUIET_TIME,
    QUNS_RUNNING_D3D_FULL_SCREEN, apple_focus_authorized, classify_linux_inhibited_change,
    decode_cached_state, encode_cached_state, from_android_interruption_filter,
    from_apple_focus_status, from_linux_inhibited, from_windows_notification_state,
    supports_android_interruption_filter,
};
use crate::interruptions_allowed;

#[test]
fn interruptions_allowed_returns_none_in_headless_tests() {
    assert!(crate::is_headless());
    assert_eq!(interruptions_allowed(), None);
}

#[test]
fn windows_quns_classification() {
    assert_eq!(QUNS_NOT_PRESENT, 1);
    assert_eq!(QUNS_BUSY, 2);
    assert_eq!(QUNS_RUNNING_D3D_FULL_SCREEN, 3);
    assert_eq!(QUNS_PRESENTATION_MODE, 4);
    assert_eq!(QUNS_ACCEPTS_NOTIFICATIONS, 5);
    assert_eq!(QUNS_QUIET_TIME, 6);
    assert_eq!(QUNS_APP, 7);

    // S_OK (0) and S_FALSE (1) are both non-negative success HRESULTs.
    assert_eq!(
        from_windows_notification_state(0, QUNS_ACCEPTS_NOTIFICATIONS),
        Some(true)
    );
    assert_eq!(
        from_windows_notification_state(1, QUNS_ACCEPTS_NOTIFICATIONS),
        Some(true)
    );

    for suppressed in [
        QUNS_NOT_PRESENT,
        QUNS_BUSY,
        QUNS_RUNNING_D3D_FULL_SCREEN,
        QUNS_PRESENTATION_MODE,
        QUNS_QUIET_TIME,
        QUNS_APP,
    ] {
        assert_eq!(
            from_windows_notification_state(0, suppressed),
            Some(false),
            "state={suppressed}"
        );
    }

    // Any failed HRESULT returns None regardless of the output value.
    let e_fail = 0x8000_4005u32 as i32;
    assert_eq!(
        from_windows_notification_state(-1, QUNS_ACCEPTS_NOTIFICATIONS),
        None
    );
    assert_eq!(
        from_windows_notification_state(e_fail, QUNS_ACCEPTS_NOTIFICATIONS),
        None
    );
    assert_eq!(
        from_windows_notification_state(e_fail, QUNS_QUIET_TIME),
        None
    );

    // Unrecognized enum values return None.
    for unknown in [i32::MIN, -1, 0, 8, 99, i32::MAX] {
        assert_eq!(
            from_windows_notification_state(0, unknown),
            None,
            "state={unknown}"
        );
    }
}

#[test]
fn android_interruption_filter_classification_and_api_gate() {
    assert!(!supports_android_interruption_filter(0));
    assert!(!supports_android_interruption_filter(21));
    assert!(!supports_android_interruption_filter(22));
    assert!(supports_android_interruption_filter(23));
    assert!(supports_android_interruption_filter(33));
    assert!(supports_android_interruption_filter(35));

    assert_eq!(INTERRUPTION_FILTER_UNKNOWN, 0);
    assert_eq!(INTERRUPTION_FILTER_ALL, 1);
    assert_eq!(INTERRUPTION_FILTER_PRIORITY, 2);
    assert_eq!(INTERRUPTION_FILTER_NONE, 3);
    assert_eq!(INTERRUPTION_FILTER_ALARMS, 4);

    assert_eq!(
        from_android_interruption_filter(INTERRUPTION_FILTER_ALL),
        Some(true)
    );
    assert_eq!(
        from_android_interruption_filter(INTERRUPTION_FILTER_PRIORITY),
        Some(false)
    );
    assert_eq!(
        from_android_interruption_filter(INTERRUPTION_FILTER_NONE),
        Some(false)
    );
    assert_eq!(
        from_android_interruption_filter(INTERRUPTION_FILTER_ALARMS),
        Some(false)
    );
    assert_eq!(
        from_android_interruption_filter(INTERRUPTION_FILTER_UNKNOWN),
        None
    );

    for unknown in [i32::MIN, -1, 5, 42, i32::MAX] {
        assert_eq!(
            from_android_interruption_filter(unknown),
            None,
            "filter={unknown}"
        );
    }
}

#[test]
fn linux_inhibited_mapping_cache_and_properties_changed() {
    assert_eq!(from_linux_inhibited(false), Some(true));
    assert_eq!(from_linux_inhibited(true), Some(false));

    for state in [None, Some(false), Some(true)] {
        assert_eq!(decode_cached_state(encode_cached_state(state)), state);
    }
    assert_eq!(decode_cached_state(0), None);
    assert_eq!(decode_cached_state(3), None);
    assert_eq!(decode_cached_state(u8::MAX), None);

    let inv_hit = vec![FDO_INHIBITED_PROP.to_owned()];
    let inv_other = vec!["ServerVersion".to_owned()];

    assert_eq!(
        classify_linux_inhibited_change(FDO_NOTIFICATIONS_IFACE, Some(true), &[]),
        LinuxPropertyUpdate::Set(true)
    );
    assert_eq!(
        classify_linux_inhibited_change(FDO_NOTIFICATIONS_IFACE, Some(false), &[]),
        LinuxPropertyUpdate::Set(false)
    );
    // Explicit value in `changed_properties` takes precedence over `invalidated_properties`.
    assert_eq!(
        classify_linux_inhibited_change(FDO_NOTIFICATIONS_IFACE, Some(true), &inv_hit),
        LinuxPropertyUpdate::Set(true)
    );
    assert_eq!(
        classify_linux_inhibited_change(FDO_NOTIFICATIONS_IFACE, None, &inv_hit),
        LinuxPropertyUpdate::Invalidated
    );
    assert_eq!(
        classify_linux_inhibited_change(FDO_NOTIFICATIONS_IFACE, None, &inv_other),
        LinuxPropertyUpdate::Unchanged
    );
    assert_eq!(
        classify_linux_inhibited_change(FDO_NOTIFICATIONS_IFACE, None, &[]),
        LinuxPropertyUpdate::Unchanged
    );
    // Signals for other interfaces are ignored.
    assert_eq!(
        classify_linux_inhibited_change("org.freedesktop.DBus", Some(true), &inv_hit),
        LinuxPropertyUpdate::Unchanged
    );
}

#[test]
fn apple_focus_status_classification() {
    assert!(!apple_focus_authorized(APPLE_FOCUS_NOT_DETERMINED));
    assert!(!apple_focus_authorized(APPLE_FOCUS_RESTRICTED));
    assert!(!apple_focus_authorized(APPLE_FOCUS_DENIED));
    assert!(apple_focus_authorized(APPLE_FOCUS_AUTHORIZED));
    assert!(!apple_focus_authorized(-1));
    assert!(!apple_focus_authorized(4));

    assert_eq!(
        from_apple_focus_status(APPLE_FOCUS_AUTHORIZED, Some(false)),
        Some(true)
    );
    assert_eq!(
        from_apple_focus_status(APPLE_FOCUS_AUTHORIZED, Some(true)),
        Some(false)
    );
    assert_eq!(from_apple_focus_status(APPLE_FOCUS_AUTHORIZED, None), None);

    for status in [
        APPLE_FOCUS_NOT_DETERMINED,
        APPLE_FOCUS_RESTRICTED,
        APPLE_FOCUS_DENIED,
        -1,
        4,
        isize::MAX,
    ] {
        assert_eq!(
            from_apple_focus_status(status, Some(false)),
            None,
            "status={status}"
        );
        assert_eq!(
            from_apple_focus_status(status, Some(true)),
            None,
            "status={status}"
        );
        assert_eq!(
            from_apple_focus_status(status, None),
            None,
            "status={status}"
        );
    }
}
