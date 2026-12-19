//! Cross-platform pure-Rust unit tests for the Linux screen-capture backend helpers (plus Linux
//! `rune-dbus` response parsing and backend metadata checks).

#![forbid(unsafe_code)]

use super::linux::{
    CURSOR_MODE_EMBEDDED, CURSOR_MODE_HIDDEN, CURSOR_MODE_METADATA, DBUS_NAME, PORTAL_DEST,
    REQUEST_PATH_NAMESPACE, SCREEN_SYSTEM_APPSINK_CAPS, SOURCE_TYPE_MONITOR, SOURCE_TYPE_VIRTUAL,
    SOURCE_TYPE_WINDOW, StreamTupleShape, TeardownState, build_screen_appsink_caps,
    classify_dbus_error, extract_first_stream_node_id, finalize_teardown,
    is_request_path_in_namespace, is_unavailable_error_name, is_unique_bus_name,
    is_valid_session_handle, map_response_code, matches_portal_signal, min_frame_interval_nanos,
    next_handle_token, portal_owner_lost, request_path, select_cursor_mode, select_source_types,
    validate_start,
};
use super::{ScreenCaptureConfig, ScreenCaptureError, ScreenTarget};
use crate::video::linux::caps::{
    DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12,
    DRM_FORMAT_XRGB8888,
};
use crate::video::linux::lifecycle::DmabufLifecycle;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn linux_validate_start_rejects_source_and_explicit_window_exclusions() {
    let default_cfg = ScreenCaptureConfig::new();
    assert!(default_cfg.exclude_self);
    assert!(validate_start(&ScreenTarget::SystemPicker, &default_cfg).is_ok());

    let allow_self = ScreenCaptureConfig::new().exclude_self(false);
    assert!(validate_start(&ScreenTarget::SystemPicker, &allow_self).is_ok());

    let source_err = validate_start(&ScreenTarget::source("display:1"), &default_cfg).unwrap_err();
    assert!(matches!(source_err, ScreenCaptureError::Unsupported(_)));

    let excluded_cfg = ScreenCaptureConfig::new().exclude_window_numbers([42, 99]);
    let excluded_err = validate_start(&ScreenTarget::SystemPicker, &excluded_cfg).unwrap_err();
    assert!(matches!(excluded_err, ScreenCaptureError::Unsupported(_)));

    let zero_excluded = ScreenCaptureConfig::new().exclude_window_number(0);
    assert!(matches!(
        validate_start(&ScreenTarget::SystemPicker, &zero_excluded),
        Err(ScreenCaptureError::Unsupported(_))
    ));
}

#[test]
fn linux_handle_tokens_are_unique_and_valid_path_elements() {
    let mut seen = HashSet::new();
    for _ in 0..64 {
        let tok = next_handle_token("create");
        assert!(!tok.is_empty());
        assert!(
            tok.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "token contained invalid character: {tok}"
        );
        assert!(seen.insert(tok), "duplicate portal handle token generated");
    }
    let a = next_handle_token("session");
    let b = next_handle_token("start");
    assert_ne!(a, b);
    assert!(a.starts_with("rune_screen_session_"));
    assert!(b.starts_with("rune_screen_start_"));
}

#[test]
fn linux_request_path_formats_and_validates() {
    assert_eq!(
        request_path(":1.42", "rune_screen_create_1").as_deref(),
        Some("/org/freedesktop/portal/desktop/request/1_42/rune_screen_create_1")
    );
    assert_eq!(
        request_path(":1.2.3", "tok_9").as_deref(),
        Some("/org/freedesktop/portal/desktop/request/1_2_3/tok_9")
    );
    assert_eq!(request_path("", "tok"), None);
    assert_eq!(request_path(":", "tok"), None);
    assert_eq!(request_path(":1.42", ""), None);
    assert_eq!(request_path(":1.42", "bad/tok"), None);
    assert_eq!(request_path(":1.42", "bad-tok"), None);
    assert_eq!(request_path(":1.42", "bad.tok"), None);
    assert_eq!(request_path(":1.42", "bad\0tok"), None);
    assert_eq!(request_path(":1/42", "tok"), None);
    assert_eq!(request_path(":1-42", "tok"), None);
}

#[test]
fn linux_select_source_types_masks_advertised_bits() {
    assert_eq!(
        select_source_types(None),
        Ok(SOURCE_TYPE_MONITOR | SOURCE_TYPE_WINDOW)
    );
    assert_eq!(
        select_source_types(Some(SOURCE_TYPE_MONITOR)),
        Ok(SOURCE_TYPE_MONITOR)
    );
    assert_eq!(
        select_source_types(Some(SOURCE_TYPE_WINDOW)),
        Ok(SOURCE_TYPE_WINDOW)
    );
    assert_eq!(
        select_source_types(Some(
            SOURCE_TYPE_MONITOR | SOURCE_TYPE_WINDOW | SOURCE_TYPE_VIRTUAL
        )),
        Ok(SOURCE_TYPE_MONITOR | SOURCE_TYPE_WINDOW)
    );
    assert!(matches!(
        select_source_types(Some(0)),
        Err(ScreenCaptureError::Unsupported(_))
    ));
    assert!(matches!(
        select_source_types(Some(SOURCE_TYPE_VIRTUAL)),
        Err(ScreenCaptureError::Unsupported(_))
    ));
}

#[test]
fn linux_select_cursor_mode_only_picks_advertised_modes() {
    let all = CURSOR_MODE_HIDDEN | CURSOR_MODE_EMBEDDED | CURSOR_MODE_METADATA;
    assert_eq!(select_cursor_mode(true, None), None);
    assert_eq!(select_cursor_mode(false, None), None);
    assert_eq!(
        select_cursor_mode(true, Some(all)),
        Some(CURSOR_MODE_EMBEDDED)
    );
    assert_eq!(
        select_cursor_mode(true, Some(CURSOR_MODE_EMBEDDED)),
        Some(CURSOR_MODE_EMBEDDED)
    );
    assert_eq!(
        select_cursor_mode(true, Some(CURSOR_MODE_HIDDEN | CURSOR_MODE_METADATA)),
        None
    );
    assert_eq!(
        select_cursor_mode(false, Some(all)),
        Some(CURSOR_MODE_HIDDEN)
    );
    assert_eq!(
        select_cursor_mode(false, Some(CURSOR_MODE_EMBEDDED | CURSOR_MODE_METADATA)),
        None
    );
    assert_eq!(select_cursor_mode(false, Some(0)), None);
}

#[test]
fn linux_response_code_mapping() {
    assert_eq!(map_response_code(0), Ok(()));
    assert!(matches!(
        map_response_code(1),
        Err(ScreenCaptureError::Cancelled(_))
    ));
    assert!(matches!(
        map_response_code(2),
        Err(ScreenCaptureError::Backend(_))
    ));
    assert!(matches!(
        map_response_code(99),
        Err(ScreenCaptureError::Backend(_))
    ));
}

#[test]
fn linux_extract_first_stream_node_id() {
    assert_eq!(
        extract_first_stream_node_id(&[StreamTupleShape::NodeId(73), StreamTupleShape::NodeId(99)]),
        Ok(73)
    );
    assert!(matches!(
        extract_first_stream_node_id(&[]),
        Err(ScreenCaptureError::SourceNotFound(_))
    ));
    assert!(matches!(
        extract_first_stream_node_id(&[StreamTupleShape::MissingOrWrongField]),
        Err(ScreenCaptureError::Backend(_))
    ));
    assert!(matches!(
        extract_first_stream_node_id(&[StreamTupleShape::NotAStruct]),
        Err(ScreenCaptureError::Backend(_))
    ));
}

#[test]
fn linux_session_handle_validation() {
    assert!(is_valid_session_handle(
        "/org/freedesktop/portal/desktop/session/1_42/rune_screen_session_2"
    ));
    assert!(is_valid_session_handle("/"));
    assert!(!is_valid_session_handle(""));
    assert!(!is_valid_session_handle("org/freedesktop/session"));
    assert!(!is_valid_session_handle("/trailing/"));
    assert!(!is_valid_session_handle("/double//slash"));
    assert!(!is_valid_session_handle("/bad-char"));
    assert!(!is_valid_session_handle("/has\0nul"));
}

#[test]
fn linux_portal_owner_lost_and_dbus_error_classification() {
    assert!(portal_owner_lost(
        Some(":1.50"),
        Some(DBUS_NAME),
        PORTAL_DEST,
        ":1.50",
        ""
    ));
    assert!(portal_owner_lost(
        Some(":1.50"),
        Some(DBUS_NAME),
        PORTAL_DEST,
        ":1.50",
        ":1.99"
    ));
    assert!(!portal_owner_lost(
        Some(":1.50"),
        Some(DBUS_NAME),
        PORTAL_DEST,
        "",
        ":1.50"
    ));
    assert!(!portal_owner_lost(
        Some(":1.50"),
        Some(DBUS_NAME),
        PORTAL_DEST,
        ":1.50",
        ":1.50"
    ));
    assert!(!portal_owner_lost(
        Some(":1.50"),
        Some(":1.50"),
        PORTAL_DEST,
        ":1.50",
        ""
    ));
    assert!(!portal_owner_lost(
        Some(":1.50"),
        Some(DBUS_NAME),
        "org.example.Other",
        ":1.50",
        ""
    ));
    assert!(portal_owner_lost(
        None,
        Some(DBUS_NAME),
        PORTAL_DEST,
        ":1.10",
        ""
    ));
    assert!(!portal_owner_lost(
        None,
        Some(DBUS_NAME),
        PORTAL_DEST,
        "",
        ":1.10"
    ));

    assert!(is_unavailable_error_name(
        "org.freedesktop.DBus.Error.ServiceUnknown"
    ));
    assert!(is_unavailable_error_name(
        "org.freedesktop.portal.Error.NotFound"
    ));
    assert!(!is_unavailable_error_name(
        "org.freedesktop.DBus.Error.AccessDenied"
    ));

    assert!(matches!(
        classify_dbus_error(Some("org.freedesktop.DBus.Error.AccessDenied"), "denied"),
        ScreenCaptureError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_dbus_error(Some("org.freedesktop.portal.Error.NotAllowed"), ""),
        ScreenCaptureError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_dbus_error(Some("org.freedesktop.portal.Error.Cancelled"), ""),
        ScreenCaptureError::Cancelled(_)
    ));
    assert!(matches!(
        classify_dbus_error(Some("org.freedesktop.DBus.Error.UnknownInterface"), ""),
        ScreenCaptureError::Unsupported(_)
    ));
    assert!(matches!(
        classify_dbus_error(Some("org.freedesktop.DBus.Error.Failed"), "boom."),
        ScreenCaptureError::Backend(ref msg) if !msg.ends_with('.')
    ));
    assert!(matches!(
        classify_dbus_error(None, "unknown"),
        ScreenCaptureError::Backend(_)
    ));
}

#[test]
fn linux_appsink_caps_prefers_rgb_dmabuf_and_skips_invalid_modifiers() {
    assert_eq!(
        build_screen_appsink_caps(&[(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR)], false),
        SCREEN_SYSTEM_APPSINK_CAPS
    );
    assert_eq!(
        build_screen_appsink_caps(&[], true),
        SCREEN_SYSTEM_APPSINK_CAPS
    );
    assert_eq!(
        build_screen_appsink_caps(&[(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID)], true),
        SCREEN_SYSTEM_APPSINK_CAPS
    );

    let tiled_mod = 0x0100_0000_0000_0001_u64;
    let caps = build_screen_appsink_caps(
        &[
            (DRM_FORMAT_NV12, DRM_FORMAT_MOD_LINEAR),
            (DRM_FORMAT_XRGB8888, tiled_mod),
            (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID),
        ],
        true,
    );
    assert_eq!(
        caps,
        format!(
            "video/x-raw(memory:DMABuf),format=(string)DMA_DRM,drm-format=(string){{AR24,XR24:0x0100000000000001,NV12}}; video/x-raw(memory:DMABuf),format=(string){{BGRA,NV12}}; {SCREEN_SYSTEM_APPSINK_CAPS}"
        )
    );
}

#[test]
fn linux_min_frame_interval_nanos_bounds() {
    assert_eq!(min_frame_interval_nanos(0), 1_000_000_000);
    assert_eq!(min_frame_interval_nanos(1), 1_000_000_000);
    assert_eq!(min_frame_interval_nanos(30), 33_333_333);
    assert_eq!(min_frame_interval_nanos(60), 16_666_666);
    assert_eq!(min_frame_interval_nanos(240), 4_166_666);
}

#[test]
fn linux_teardown_quarantined_and_stopped_are_idempotent() {
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    // Failed `set_null()` transitions `Active -> Quarantined`; a subsequent teardown (such as
    // `Drop` running after an explicit `teardown()`) must be a no-op even if `confirmed_null`
    // is passed as `true`, leaving quarantined DMA-BUFs and the PipeWire FD untouched.
    let sample_drops = Arc::new(AtomicUsize::new(0));
    let fd_drops = Arc::new(AtomicUsize::new(0));
    let lc = Arc::new(DmabufLifecycle::new());
    lc.handle_read_result(
        DropCounter(Arc::clone(&sample_drops)),
        &Err("wait for the dmabuf copy: timed out".into()),
    );
    let mut fd = Some(DropCounter(Arc::clone(&fd_drops)));
    let mut state = TeardownState::Active;

    assert!(finalize_teardown(&mut state, false, &lc, &mut fd));
    assert_eq!(state, TeardownState::Quarantined);
    assert!(fd.is_none());
    assert_eq!(sample_drops.load(Ordering::SeqCst), 0);
    assert_eq!(fd_drops.load(Ordering::SeqCst), 0);
    assert_eq!(lc.quarantined_len(), 1);

    let untouched_drops = Arc::new(AtomicUsize::new(0));
    let mut untouched_fd = Some(DropCounter(Arc::clone(&untouched_drops)));
    assert!(!finalize_teardown(&mut state, true, &lc, &mut untouched_fd));
    assert_eq!(state, TeardownState::Quarantined);
    assert!(untouched_fd.is_some());
    assert_eq!(untouched_drops.load(Ordering::SeqCst), 0);
    assert_eq!(sample_drops.load(Ordering::SeqCst), 0);
    assert_eq!(fd_drops.load(Ordering::SeqCst), 0);
    assert_eq!(lc.quarantined_len(), 1);

    // Late incomplete GPU reads arriving after quarantine remain retained as well.
    lc.handle_read_result(
        DropCounter(Arc::clone(&sample_drops)),
        &Err("wait for the dmabuf copy: device lost".into()),
    );
    assert_eq!(lc.quarantined_len(), 2);
    drop(lc);
    assert_eq!(sample_drops.load(Ordering::SeqCst), 0);
    assert_eq!(fd_drops.load(Ordering::SeqCst), 0);
    drop(untouched_fd);
    assert_eq!(untouched_drops.load(Ordering::SeqCst), 1);

    // Confirmed `set_null()` transitions `Active -> Stopped`, drains quarantined samples, and
    // drops the FD once; a second teardown call does nothing and does not retain the `Arc`.
    let stopped_sample_drops = Arc::new(AtomicUsize::new(0));
    let stopped_fd_drops = Arc::new(AtomicUsize::new(0));
    let stopped_lc = Arc::new(DmabufLifecycle::new());
    stopped_lc.handle_read_result(
        DropCounter(Arc::clone(&stopped_sample_drops)),
        &Err("wait for the dmabuf copy: timed out".into()),
    );
    let mut stopped_fd = Some(DropCounter(Arc::clone(&stopped_fd_drops)));
    let mut stopped_state = TeardownState::Active;

    assert!(finalize_teardown(
        &mut stopped_state,
        true,
        &stopped_lc,
        &mut stopped_fd,
    ));
    assert_eq!(stopped_state, TeardownState::Stopped);
    assert!(stopped_fd.is_none());
    assert_eq!(stopped_sample_drops.load(Ordering::SeqCst), 1);
    assert_eq!(stopped_fd_drops.load(Ordering::SeqCst), 1);
    assert_eq!(stopped_lc.quarantined_len(), 0);

    assert!(!finalize_teardown(
        &mut stopped_state,
        false,
        &stopped_lc,
        &mut stopped_fd,
    ));
    assert_eq!(stopped_state, TeardownState::Stopped);
    assert_eq!(Arc::strong_count(&stopped_lc), 1);
}

#[test]
fn linux_exact_sender_and_request_namespace_filtering() {
    assert!(is_unique_bus_name(":1.42"));
    assert!(is_unique_bus_name(":1.2.3"));
    assert!(is_unique_bus_name(":a_b.c-d"));
    assert!(!is_unique_bus_name(""));
    assert!(!is_unique_bus_name(":"));
    assert!(!is_unique_bus_name(":1"));
    assert!(!is_unique_bus_name(":.1"));
    assert!(!is_unique_bus_name(":1."));
    assert!(!is_unique_bus_name(":1..2"));
    assert!(!is_unique_bus_name("1.42"));
    assert!(!is_unique_bus_name(PORTAL_DEST));
    assert!(!is_unique_bus_name(":1.42/bad"));

    let req = "/org/freedesktop/portal/desktop/request/1_42/rune_screen_start_1";
    let legacy_req = "/org/freedesktop/portal/desktop/request/legacy_7";
    let other_req = "/org/freedesktop/portal/desktop/request/1_42/rune_screen_start_2";
    assert!(is_request_path_in_namespace(req));
    assert!(is_request_path_in_namespace(legacy_req));
    assert!(!is_request_path_in_namespace(REQUEST_PATH_NAMESPACE));
    assert!(!is_request_path_in_namespace(
        "/org/freedesktop/portal/desktop/request/"
    ));
    assert!(!is_request_path_in_namespace(
        "/org/freedesktop/portal/desktop/request2/x"
    ));
    assert!(!is_request_path_in_namespace(
        "/org/freedesktop/portal/desktop/session/1_42/s"
    ));
    assert!(!is_request_path_in_namespace(""));

    assert!(matches_portal_signal(
        Some(":1.42"),
        Some(req),
        ":1.42",
        req
    ));
    assert!(!matches_portal_signal(
        Some(":1.99"),
        Some(req),
        ":1.42",
        req
    ));
    assert!(!matches_portal_signal(
        Some(PORTAL_DEST),
        Some(req),
        ":1.42",
        req
    ));
    assert!(!matches_portal_signal(None, Some(req), ":1.42", req));
    assert!(!matches_portal_signal(
        Some(":1.42"),
        Some(other_req),
        ":1.42",
        req
    ));
    assert!(!matches_portal_signal(Some(":1.42"), None, ":1.42", req));
    assert!(!matches_portal_signal(
        Some(PORTAL_DEST),
        Some(req),
        PORTAL_DEST,
        req
    ));
    assert!(!matches_portal_signal(Some(""), Some(req), "", req));
}

#[cfg(target_os = "linux")]
mod linux_only {
    use super::super::linux::{
        IS_SUPPORTED, PICKER_KIND, PORTAL_DEST, list, parse_session_handle, parse_streams_node_id,
        permission, request_permission, response_rule, session_closed_rule, thumbnail,
    };
    use super::super::{MediaPermission, ScreenCaptureError, ScreenListOptions, ScreenPickerKind};
    use rune_dbus::{Message, ObjectPath, Signature, Value, VarDict};
    use std::sync::{Arc, Mutex};

    #[test]
    fn portal_parse_session_handle_accepts_string_and_object_path() {
        let mut dict = VarDict::new();
        assert!(matches!(
            parse_session_handle(&dict),
            Err(ScreenCaptureError::Backend(_))
        ));

        let path = "/org/freedesktop/portal/desktop/session/1_7/rune_screen_session_1";
        dict.insert("session_handle".into(), Value::Str(path.into()));
        assert_eq!(parse_session_handle(&dict).unwrap().as_str(), path);

        dict.insert(
            "session_handle".into(),
            Value::ObjectPath(ObjectPath::new(path).unwrap()),
        );
        assert_eq!(parse_session_handle(&dict).unwrap().as_str(), path);

        dict.insert("session_handle".into(), Value::Str("not/a/path".into()));
        assert!(matches!(
            parse_session_handle(&dict),
            Err(ScreenCaptureError::Backend(_))
        ));

        dict.insert("session_handle".into(), Value::U32(7));
        assert!(matches!(
            parse_session_handle(&dict),
            Err(ScreenCaptureError::Backend(_))
        ));
    }

    #[test]
    fn portal_parse_streams_node_id_decodes_vardict_array() {
        let mut dict = VarDict::new();
        assert!(matches!(
            parse_streams_node_id(&dict),
            Err(ScreenCaptureError::Backend(_))
        ));

        dict.insert("streams".into(), Value::U32(1));
        assert!(matches!(
            parse_streams_node_id(&dict),
            Err(ScreenCaptureError::Backend(_))
        ));

        dict.insert(
            "streams".into(),
            Value::Array(Signature::from_static("(ua{sv})"), Vec::new()),
        );
        assert!(matches!(
            parse_streams_node_id(&dict),
            Err(ScreenCaptureError::SourceNotFound(_))
        ));

        let entry = Value::Struct(vec![Value::U32(42), Value::from(VarDict::new())]);
        let second = Value::Struct(vec![Value::U32(84), Value::from(VarDict::new())]);
        dict.insert(
            "streams".into(),
            Value::Array(Signature::from_static("(ua{sv})"), vec![entry, second]),
        );
        assert_eq!(parse_streams_node_id(&dict), Ok(42));
    }

    #[test]
    fn linux_backend_metadata_and_empty_listing() {
        assert!(IS_SUPPORTED);
        assert_eq!(PICKER_KIND, ScreenPickerKind::SystemOwned);
        assert_eq!(permission(), MediaPermission::Undetermined);

        let perm = Arc::new(Mutex::new(None));
        let perm_c = Arc::clone(&perm);
        request_permission(Box::new(move |p| {
            *perm_c.lock().unwrap() = Some(p);
        }));
        assert_eq!(*perm.lock().unwrap(), Some(MediaPermission::Undetermined));

        let listed = Arc::new(Mutex::new(None));
        let listed_c = Arc::clone(&listed);
        list(
            ScreenListOptions::new(),
            Box::new(move |items| {
                *listed_c.lock().unwrap() = Some(items);
            }),
        );
        assert!(listed.lock().unwrap().as_ref().unwrap().is_empty());

        let thumb = Arc::new(Mutex::new(Some(true)));
        let thumb_c = Arc::clone(&thumb);
        thumbnail(
            "display:1",
            128,
            Box::new(move |px| {
                *thumb_c.lock().unwrap() = Some(px.is_some());
            }),
        );
        assert_eq!(*thumb.lock().unwrap(), Some(false));
    }

    #[test]
    fn portal_match_rules_bind_exact_owner_and_request_namespace() {
        let req_rule = response_rule(":1.42");
        assert_eq!(
            req_rule.to_rule_string(),
            "type='signal',sender=':1.42',interface='org.freedesktop.portal.Request',member='Response',path_namespace='/org/freedesktop/portal/desktop/request'"
        );

        let mut sig = Message::signal(
            1,
            None,
            "/org/freedesktop/portal/desktop/request/1_42/rune_screen_create_1",
            "org.freedesktop.portal.Request",
            "Response",
            &(0_u32, VarDict::new()),
        )
        .unwrap();
        sig.header.sender = Some(":1.42".into());
        assert!(req_rule.matches(&sig));

        // Spoofed unique sender, well-known sender, and missing sender are rejected.
        sig.header.sender = Some(":1.99".into());
        assert!(!req_rule.matches(&sig));
        sig.header.sender = Some(PORTAL_DEST.into());
        assert!(!req_rule.matches(&sig));
        sig.header.sender = None;
        assert!(!req_rule.matches(&sig));

        // Non-predicted paths inside the request namespace are captured; paths outside are not.
        sig.header.sender = Some(":1.42".into());
        sig.header.path = Some(ObjectPath::from_static(
            "/org/freedesktop/portal/desktop/request/legacy_9",
        ));
        assert!(req_rule.matches(&sig));
        sig.header.path = Some(ObjectPath::from_static(
            "/org/freedesktop/portal/desktop/session/1_42/s",
        ));
        assert!(!req_rule.matches(&sig));

        let session_path = "/org/freedesktop/portal/desktop/session/1_42/rune_screen_session_1";
        let closed_rule = session_closed_rule(":1.42", session_path);
        let mut closed = Message::signal(
            2,
            None,
            session_path,
            "org.freedesktop.portal.Session",
            "Closed",
            &(VarDict::new(),),
        )
        .unwrap();
        closed.header.sender = Some(":1.42".into());
        assert!(closed_rule.matches(&closed));
        closed.header.sender = Some(":1.99".into());
        assert!(!closed_rule.matches(&closed));
        closed.header.sender = Some(":1.42".into());
        closed.header.path = Some(ObjectPath::from_static(
            "/org/freedesktop/portal/desktop/session/1_42/other",
        ));
        assert!(!closed_rule.matches(&closed));
    }
}
