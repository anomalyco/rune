//! Pure-Rust unit tests for [`Camera`], [`CameraDevice`], [`CameraPosition`], [`FakeCamera`],
//! [`MediaPermission`] / [`MicPermission`] compatibility, and platform parser helpers.

#![forbid(unsafe_code)]

use super::apple::{
    PermissionCallback, invoke_permission_callback, is_valid_usage_description,
    map_authorization_status, map_device_position,
};
use super::linux::{
    V4L2_CAP_DEVICE_CAPS, V4L2_CAP_META_CAPTURE, V4L2_CAP_VIDEO_CAPTURE,
    build_linux_camera_device, effective_v4l2_caps, is_video_capture_caps, parse_cstr_bytes,
    parse_sysfs_name, parse_video_node_index,
};
use super::web::{
    classify_get_user_media_error_permission, map_permission_state, parse_web_camera_devices,
};
use super::{
    Camera, CameraDevice, CameraPosition, FakeCamera, MediaPermission, clean_device_string,
    normalize_camera_devices,
};
use crate::MicPermission;
use std::any::TypeId;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn request_sync() -> MediaPermission {
    let slot = Arc::new(Mutex::new(None));
    let slot_clone = Arc::clone(&slot);
    Camera::request_permission(move |perm| {
        *slot_clone.lock().unwrap() = Some(perm);
    });
    slot.lock().unwrap().expect("callback invoked")
}

fn devices_async_sync() -> Vec<CameraDevice> {
    let slot = Arc::new(Mutex::new(None));
    let slot_clone = Arc::clone(&slot);
    Camera::devices_async(move |list| {
        *slot_clone.lock().unwrap() = Some(list);
    });
    slot.lock().unwrap().take().expect("callback invoked")
}

#[test]
fn mic_permission_reexports_media_permission_and_variants() {
    use crate::MicPermission::{Denied, Granted, Restricted, Undetermined};
    use crate::recorder::MicPermission::{
        Denied as RecDenied, Granted as RecGranted, Restricted as RecRestricted,
        Undetermined as RecUndetermined,
    };

    assert_eq!(
        [Granted, Denied, Undetermined, Restricted],
        [RecGranted, RecDenied, RecUndetermined, RecRestricted]
    );
    assert_eq!(TypeId::of::<MicPermission>(), TypeId::of::<MediaPermission>());
    assert_eq!(
        TypeId::of::<crate::recorder::MicPermission>(),
        TypeId::of::<crate::recorder::MediaPermission>()
    );
    assert_eq!(
        TypeId::of::<crate::recorder::MediaPermission>(),
        TypeId::of::<crate::MediaPermission>()
    );

    let all: [MicPermission; 4] = [
        MediaPermission::Granted,
        MediaPermission::Denied,
        MediaPermission::Undetermined,
        MediaPermission::Restricted,
    ];
    let mut set = HashSet::new();
    for perm in all {
        let as_media: MediaPermission = perm;
        let roundtrip: MicPermission = match as_media {
            MicPermission::Granted => MediaPermission::Granted,
            MicPermission::Denied => MediaPermission::Denied,
            MicPermission::Undetermined => MediaPermission::Undetermined,
            MicPermission::Restricted => MediaPermission::Restricted,
        };
        assert_eq!(roundtrip, perm);
        set.insert(as_media);
    }
    assert_eq!(set.len(), 4);
}

#[test]
fn fake_camera_guard_overrides_nests_and_restores_on_drop() {
    FakeCamera::uninstall();
    assert_eq!(Camera::permission(), MediaPermission::Granted);
    assert!(Camera::devices().is_empty());

    let outer = FakeCamera::new()
        .permission(MediaPermission::Denied)
        .device(CameraDevice::new("outer", "Outer Cam", true, CameraPosition::Front));
    let outer_guard = outer.install();
    assert_eq!(Camera::permission(), MediaPermission::Denied);
    assert_eq!(Camera::devices().len(), 1);
    assert_eq!(Camera::devices()[0].id(), "outer");

    {
        let inner = FakeCamera::new()
            .permission(MediaPermission::Undetermined)
            .answers(MediaPermission::Granted)
            .device(CameraDevice::new("inner", "Inner Cam", false, CameraPosition::External));
        let _inner_guard = inner.install();
        assert_eq!(Camera::permission(), MediaPermission::Undetermined);
        assert_eq!(request_sync(), MediaPermission::Granted);
        assert_eq!(Camera::permission(), MediaPermission::Granted);
        assert_eq!(devices_async_sync().len(), 1);
        assert_eq!(devices_async_sync()[0].id(), "inner");
    }

    // Dropping the inner guard restores the untouched outer override.
    assert_eq!(Camera::permission(), MediaPermission::Denied);
    assert_eq!(Camera::devices().len(), 1);
    assert_eq!(Camera::devices()[0].id(), "outer");

    drop(outer_guard);
    assert_eq!(Camera::permission(), MediaPermission::Granted);
    assert!(Camera::devices().is_empty());
    assert!(devices_async_sync().is_empty());
}

#[test]
fn fake_camera_guard_restores_on_panic_unwind() {
    let base = FakeCamera::new().permission(MediaPermission::Restricted);
    let _base_guard = base.install();

    let panicked = std::panic::catch_unwind(|| {
        let _inner = FakeCamera::new()
            .permission(MediaPermission::Denied)
            .install();
        assert_eq!(Camera::permission(), MediaPermission::Denied);
        panic!("intentional unwind");
    });
    assert!(panicked.is_err());
    assert_eq!(Camera::permission(), MediaPermission::Restricted);
}

#[test]
fn fake_camera_permission_resolution_and_shared_clones() {
    let fake = FakeCamera::new()
        .permission(MediaPermission::Undetermined)
        .answers(MediaPermission::Denied);
    let handle = fake.clone();
    let _guard = fake.install();

    assert_eq!(request_sync(), MediaPermission::Denied);
    assert_eq!(Camera::permission(), MediaPermission::Denied);

    // Once decided, request_permission keeps the existing state instead of applying `answer`.
    handle.set_answer(MediaPermission::Granted);
    assert_eq!(request_sync(), MediaPermission::Denied);

    handle.set_permission(MediaPermission::Restricted);
    assert_eq!(request_sync(), MediaPermission::Restricted);

    // Mutations on a clone are immediately visible through `Camera::devices()`.
    handle.add_device(CameraDevice::new("a", "Cam A", true, CameraPosition::Front));
    handle.add_device(CameraDevice::new("b", "Cam B", false, CameraPosition::Back));
    assert_eq!(Camera::devices().len(), 2);
    assert_eq!(Camera::devices()[0].id(), "a");

    // Adding a new default clears the previous default flag.
    handle.add_device(CameraDevice::new("b", "Cam B Updated", true, CameraPosition::Back));
    let listed = Camera::devices();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id(), "b");
    assert_eq!(listed[0].name(), "Cam B Updated");
    assert!(listed[0].is_default());
    assert!(!listed[1].is_default());

    assert!(!handle.set_default_device(Some("missing")));
    assert!(handle.set_default_device(Some("a")));
    assert_eq!(Camera::devices()[0].id(), "a");
    assert!(handle.set_default_device(None));
    assert!(Camera::devices().iter().all(|d| !d.is_default()));

    assert!(!handle.remove_device("missing"));
    assert!(handle.remove_device("a"));
    assert_eq!(Camera::devices().len(), 1);
    assert_eq!(Camera::devices()[0].id(), "b");

    handle.set_devices(Vec::new());
    assert!(Camera::devices().is_empty());
}

#[test]
fn normalize_camera_devices_cleans_dedups_picks_single_default_and_sorts() {
    assert_eq!(clean_device_string("  cam\0-1 \n "), "cam-1");
    assert_eq!(clean_device_string("plain"), "plain");

    let raw = vec![
        CameraDevice::new("   ", "Ignored Empty ID", true, CameraPosition::Front),
        CameraDevice::new("z-cam", "zeta", false, CameraPosition::Unknown),
        CameraDevice::new("a-cam", "", false, CameraPosition::Unknown),
        CameraDevice::new("a-cam", "Alpha USB", false, CameraPosition::External),
        CameraDevice::new("d1", "First Default", true, CameraPosition::Front),
        CameraDevice::new("d2", "Second Default", true, CameraPosition::Back),
        CameraDevice::new("b-2", "beta", false, CameraPosition::Unknown),
        CameraDevice::new("b-1", "Beta", false, CameraPosition::Unknown),
    ];

    let normalized = normalize_camera_devices(raw);
    let ids: Vec<&str> = normalized.iter().map(CameraDevice::id).collect();
    assert_eq!(ids, vec!["d1", "a-cam", "b-1", "b-2", "d2", "z-cam"]);

    // Only the first default remains marked default.
    assert!(normalized[0].is_default());
    assert!(normalized[1..].iter().all(|d| !d.is_default()));

    // Duplicate `a-cam` upgraded both display name and position.
    assert_eq!(normalized[1].name(), "Alpha USB");
    assert_eq!(normalized[1].position(), CameraPosition::External);
}

#[test]
fn normalize_camera_devices_leaves_all_non_default_when_none_flagged() {
    let normalized = normalize_camera_devices(vec![
        CameraDevice::new("c1", "Cam 1", false, CameraPosition::Unknown),
        CameraDevice::new("c2", "Cam 2", false, CameraPosition::Front),
    ]);
    assert_eq!(normalized.len(), 2);
    assert!(normalized.iter().all(|d| !d.is_default()));
    assert_eq!(CameraPosition::default(), CameraPosition::Unknown);
}

#[test]
fn linux_sysfs_and_v4l2_helpers_skip_metadata_nodes() {
    assert_eq!(parse_video_node_index("video0"), Some(0));
    assert_eq!(parse_video_node_index("video12"), Some(12));
    for bad in ["", "video", "video-1", "video+1", "video0a", "vbi0", "radio0", "v4l-subdev0"] {
        assert_eq!(parse_video_node_index(bad), None, "expected None for {bad:?}");
    }

    assert_eq!(parse_sysfs_name("Integrated Webcam\n").as_deref(), Some("Integrated Webcam"));
    assert_eq!(parse_sysfs_name("  \0 \n "), None);

    assert_eq!(parse_cstr_bytes(b"HD Pro Webcam\0garbage"), Some("HD Pro Webcam".to_owned()));
    assert_eq!(parse_cstr_bytes(b"NoNul"), Some("NoNul".to_owned()));
    assert_eq!(parse_cstr_bytes(b"\0ignored"), None);

    // Legacy driver without `V4L2_CAP_DEVICE_CAPS`.
    assert_eq!(effective_v4l2_caps(V4L2_CAP_VIDEO_CAPTURE, 0), V4L2_CAP_VIDEO_CAPTURE);
    assert!(is_video_capture_caps(V4L2_CAP_VIDEO_CAPTURE, 0));
    assert!(!is_video_capture_caps(V4L2_CAP_META_CAPTURE, 0));

    // Modern UVC webcam: device-level caps contain both video + metadata, node caps distinguish.
    let combined = V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_META_CAPTURE | V4L2_CAP_DEVICE_CAPS;
    assert!(is_video_capture_caps(combined, V4L2_CAP_VIDEO_CAPTURE));
    assert!(!is_video_capture_caps(combined, V4L2_CAP_META_CAPTURE));

    // /dev/video0 (capture) vs /dev/video1 (metadata-only companion).
    let video0 = build_linux_camera_device(
        "video0",
        Some("USB Camera: USB Camera\n"),
        b"Fallback Card\0",
        combined,
        V4L2_CAP_VIDEO_CAPTURE,
        true,
    )
    .expect("capture node");
    assert_eq!(video0.id(), "/dev/video0");
    assert_eq!(video0.name(), "USB Camera: USB Camera");
    assert!(video0.is_default());
    assert_eq!(video0.position(), CameraPosition::Unknown);

    let video1 = build_linux_camera_device(
        "video1",
        Some("USB Camera: USB Camera\n"),
        b"Fallback Card\0",
        combined,
        V4L2_CAP_META_CAPTURE,
        false,
    );
    assert!(video1.is_none());

    // Falls back to `card` when sysfs `name` is absent, then `/dev/videoN` when both are blank.
    let from_card = build_linux_camera_device(
        "video2",
        Some("  "),
        b"Card Name\0",
        V4L2_CAP_VIDEO_CAPTURE,
        0,
        false,
    )
    .expect("card fallback");
    assert_eq!(from_card.name(), "Card Name");

    let from_path = build_linux_camera_device(
        "video3",
        None,
        b"\0",
        V4L2_CAP_VIDEO_CAPTURE,
        0,
        false,
    )
    .expect("path fallback");
    assert_eq!(from_path.name(), "/dev/video3");
}

#[test]
fn apple_status_position_and_usage_description_helpers() {
    assert_eq!(map_authorization_status(0), MediaPermission::Undetermined);
    assert_eq!(map_authorization_status(1), MediaPermission::Restricted);
    assert_eq!(map_authorization_status(2), MediaPermission::Denied);
    assert_eq!(map_authorization_status(3), MediaPermission::Granted);
    assert_eq!(map_authorization_status(99), MediaPermission::Undetermined);
    assert_eq!(map_authorization_status(-1), MediaPermission::Undetermined);

    assert_eq!(map_device_position(2, false), CameraPosition::Front);
    assert_eq!(map_device_position(1, false), CameraPosition::Back);
    assert_eq!(map_device_position(0, true), CameraPosition::External);
    assert_eq!(map_device_position(0, false), CameraPosition::Unknown);
    assert_eq!(map_device_position(42, true), CameraPosition::External);
    assert_eq!(map_device_position(42, false), CameraPosition::Unknown);

    // Every Apple process must supply a non-blank usage description; missing bundle lookups,
    // missing keys, non-string values, and blank strings are all strictly rejected.
    assert!(!is_valid_usage_description(None));
    assert!(!is_valid_usage_description(Some("")));
    assert!(!is_valid_usage_description(Some("  \t\n ")));
    assert!(is_valid_usage_description(Some("Camera access for video calls.")));
}

#[test]
fn apple_permission_callback_invokes_once_and_catches_panic() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&calls);
    let slot: Mutex<Option<PermissionCallback>> = Mutex::new(Some(Box::new(move |perm| {
        assert_eq!(perm, MediaPermission::Granted);
        calls_clone.fetch_add(1, Ordering::SeqCst);
        panic!("callback panic must not unwind across FFI");
    })));
    invoke_permission_callback(&slot, true);
    invoke_permission_callback(&slot, false);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let delivered = Arc::new(Mutex::new(None));
    let delivered_clone = Arc::clone(&delivered);
    let slot2: Mutex<Option<PermissionCallback>> = Mutex::new(Some(Box::new(move |perm| {
        *delivered_clone.lock().unwrap() = Some(perm);
    })));
    invoke_permission_callback(&slot2, false);
    assert_eq!(*delivered.lock().unwrap(), Some(MediaPermission::Denied));
}

#[test]
fn web_permission_and_device_parsing_helpers() {
    assert_eq!(map_permission_state("granted"), MediaPermission::Granted);
    assert_eq!(map_permission_state(" granted "), MediaPermission::Granted);
    assert_eq!(map_permission_state("denied"), MediaPermission::Denied);
    assert_eq!(map_permission_state("prompt"), MediaPermission::Undetermined);
    assert_eq!(map_permission_state("unknown"), MediaPermission::Undetermined);

    assert_eq!(
        classify_get_user_media_error_permission("SecurityError"),
        MediaPermission::Restricted
    );
    assert_eq!(
        classify_get_user_media_error_permission("NotAllowedError"),
        MediaPermission::Denied
    );
    assert_eq!(
        classify_get_user_media_error_permission(" PermissionDeniedError "),
        MediaPermission::Denied
    );
    for non_denial in [
        "NotFoundError",
        "NotReadableError",
        "AbortError",
        "OverconstrainedError",
        "",
    ] {
        assert_eq!(
            classify_get_user_media_error_permission(non_denial),
            MediaPermission::Undetermined,
            "expected Undetermined for {non_denial:?}"
        );
    }

    let parsed = parse_web_camera_devices([
        ("audioinput".into(), "mic-1".into(), "Mic".into()),
        ("audiooutput".into(), "spk-1".into(), "Speakers".into()),
        ("videoinput".into(), "".into(), "".into()),
        ("videoinput".into(), "cam-b".into(), "USB Webcam".into()),
        ("videoinput".into(), "default".into(), "".into()),
    ]);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id(), "default");
    assert_eq!(parsed[0].name(), "default");
    assert!(parsed[0].is_default());
    assert_eq!(parsed[0].position(), CameraPosition::Unknown);
    assert_eq!(parsed[1].id(), "cam-b");
    assert_eq!(parsed[1].name(), "USB Webcam");
    assert!(!parsed[1].is_default());
}
