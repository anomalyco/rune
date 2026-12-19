//! Cross-platform pure-Rust unit tests for the Linux screen-capture backend helpers (plus Linux
//! `rune-dbus` response parsing and backend metadata checks).

#![forbid(unsafe_code)]

use super::linux::{
    CURSOR_MODE_EMBEDDED, CURSOR_MODE_HIDDEN, CURSOR_MODE_METADATA, DBUS_NAME, PORTAL_DEST,
    SCREEN_SYSTEM_APPSINK_CAPS, SOURCE_TYPE_MONITOR, SOURCE_TYPE_VIRTUAL, SOURCE_TYPE_WINDOW,
    StreamTupleShape, build_screen_appsink_caps, classify_dbus_error, extract_first_stream_node_id,
    is_unavailable_error_name, is_valid_session_handle, map_response_code,
    min_frame_interval_nanos, next_handle_token, portal_owner_lost, request_path,
    select_cursor_mode, select_source_types, validate_start,
};
use super::{ScreenCaptureConfig, ScreenCaptureError, ScreenTarget};
use crate::video::linux::caps::{
    DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12,
    DRM_FORMAT_XRGB8888,
};
use std::collections::HashSet;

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

#[cfg(target_os = "linux")]
mod linux_only {
    use super::super::linux::{
        IS_SUPPORTED, PICKER_KIND, list, parse_session_handle, parse_streams_node_id, permission,
        request_permission, thumbnail,
    };
    use super::super::{MediaPermission, ScreenCaptureError, ScreenListOptions, ScreenPickerKind};
    use rune_dbus::{ObjectPath, Signature, Value, VarDict};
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
}
