//! Pure-Rust unit tests for [`Camera`], [`CameraDevice`], [`CameraPosition`], [`FakeCamera`],
//! [`MediaPermission`] / [`MicPermission`] compatibility, and platform parser helpers.

#![forbid(unsafe_code)]

use super::apple::{
    PermissionCallback, classify_av_error_code, invoke_permission_callback,
    is_valid_usage_description, map_authorization_status, map_device_position,
    select_supported_pixel_format, session_preset_candidates,
};
use super::linux::{
    V4L2_CAP_DEVICE_CAPS, V4L2_CAP_META_CAPTURE, V4L2_CAP_VIDEO_CAPTURE, build_linux_camera_device,
    effective_v4l2_caps, is_video_capture_caps, parse_cstr_bytes, parse_sysfs_name,
    parse_video_node_index,
};
use super::web::{
    classify_get_user_media_error, classify_get_user_media_error_permission,
    fallback_poll_interval_ms, map_permission_state, parse_web_camera_devices,
};
use super::{
    Camera, CameraConfig, CameraDevice, CameraError, CameraPosition, CaptureState, FakeCamera,
    MediaPermission, clean_device_string, normalize_camera_devices,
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
    assert_eq!(
        TypeId::of::<MicPermission>(),
        TypeId::of::<MediaPermission>()
    );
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
        .device(CameraDevice::new(
            "outer",
            "Outer Cam",
            true,
            CameraPosition::Front,
        ));
    let outer_guard = outer.install();
    assert_eq!(Camera::permission(), MediaPermission::Denied);
    assert_eq!(Camera::devices().len(), 1);
    assert_eq!(Camera::devices()[0].id(), "outer");

    {
        let inner = FakeCamera::new()
            .permission(MediaPermission::Undetermined)
            .answers(MediaPermission::Granted)
            .device(CameraDevice::new(
                "inner",
                "Inner Cam",
                false,
                CameraPosition::External,
            ));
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
    handle.add_device(CameraDevice::new(
        "b",
        "Cam B Updated",
        true,
        CameraPosition::Back,
    ));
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
    for bad in [
        "",
        "video",
        "video-1",
        "video+1",
        "video0a",
        "vbi0",
        "radio0",
        "v4l-subdev0",
    ] {
        assert_eq!(
            parse_video_node_index(bad),
            None,
            "expected None for {bad:?}"
        );
    }

    assert_eq!(
        parse_sysfs_name("Integrated Webcam\n").as_deref(),
        Some("Integrated Webcam")
    );
    assert_eq!(parse_sysfs_name("  \0 \n "), None);

    assert_eq!(
        parse_cstr_bytes(b"HD Pro Webcam\0garbage"),
        Some("HD Pro Webcam".to_owned())
    );
    assert_eq!(parse_cstr_bytes(b"NoNul"), Some("NoNul".to_owned()));
    assert_eq!(parse_cstr_bytes(b"\0ignored"), None);

    // Legacy driver without `V4L2_CAP_DEVICE_CAPS`.
    assert_eq!(
        effective_v4l2_caps(V4L2_CAP_VIDEO_CAPTURE, 0),
        V4L2_CAP_VIDEO_CAPTURE
    );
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

    let from_path =
        build_linux_camera_device("video3", None, b"\0", V4L2_CAP_VIDEO_CAPTURE, 0, false)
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
    assert!(is_valid_usage_description(Some(
        "Camera access for video calls."
    )));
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
    assert_eq!(
        map_permission_state("prompt"),
        MediaPermission::Undetermined
    );
    assert_eq!(
        map_permission_state("unknown"),
        MediaPermission::Undetermined
    );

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

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn camera_types_are_send_sync_and_errors_format_cleanly() {
    assert_send_sync::<Camera>();
    assert_send_sync::<CameraConfig>();
    assert_send_sync::<CameraDevice>();
    assert_send_sync::<CameraPosition>();
    assert_send_sync::<CameraError>();
    assert_send_sync::<FakeCamera>();

    let cases = [
        (
            CameraError::InvalidConfig("bad config".into()),
            "bad config",
        ),
        (CameraError::PermissionDenied("denied".into()), "denied"),
        (CameraError::DeviceNotFound("missing".into()), "missing"),
        (CameraError::Busy("in use".into()), "in use"),
        (CameraError::Unsupported("not yet".into()), "not yet"),
        (CameraError::Backend("failed".into()), "failed"),
    ];
    for (err, expected) in cases {
        assert_eq!(err.message(), expected);
        assert_eq!(err.to_string(), expected);
        assert_eq!(err.clone(), err);
        let _: &dyn std::error::Error = &err;
    }
}

#[test]
fn camera_config_defaults_builders_and_validation() {
    let default_cfg = CameraConfig::new();
    assert_eq!(default_cfg, CameraConfig::default());
    assert_eq!(default_cfg.device_id, None);
    assert_eq!(default_cfg.width, None);
    assert_eq!(default_cfg.height, None);
    assert_eq!(default_cfg.fps, None);
    assert!(default_cfg.validate().is_ok());

    let custom = CameraConfig::new()
        .device_id("cam-1")
        .width(1920)
        .height(1080)
        .fps(60);
    assert_eq!(
        custom,
        CameraConfig::new()
            .device_id("cam-1")
            .size(1920, 1080)
            .fps(60)
    );
    assert!(custom.validate().is_ok());
    assert!(CameraConfig::new().size(1, 1).fps(1).validate().is_ok());
    assert!(
        CameraConfig::new()
            .size(CameraConfig::MAX_DIMENSION, CameraConfig::MAX_DIMENSION)
            .fps(CameraConfig::MAX_FPS)
            .validate()
            .is_ok()
    );

    let invalid = [
        CameraConfig::new().device_id(""),
        CameraConfig::new().device_id("   \0\t "),
        CameraConfig::new().width(0),
        CameraConfig::new().width(CameraConfig::MAX_DIMENSION + 1),
        CameraConfig::new().height(0),
        CameraConfig::new().height(CameraConfig::MAX_DIMENSION + 1),
        CameraConfig::new().fps(0),
        CameraConfig::new().fps(CameraConfig::MAX_FPS + 1),
    ];
    for cfg in invalid {
        assert!(
            matches!(cfg.validate(), Err(CameraError::InvalidConfig(_))),
            "expected InvalidConfig for {cfg:?}"
        );
    }
}

#[test]
fn fake_camera_start_frames_cloning_stop_and_drop() {
    let fake = FakeCamera::new()
        .device(CameraDevice::new(
            "cam-a",
            "Front Cam",
            true,
            CameraPosition::Front,
        ))
        .device(CameraDevice::new(
            "cam-b",
            "USB Cam",
            false,
            CameraPosition::External,
        ));
    let _guard = fake.install();

    let cfg = CameraConfig::new()
        .device_id(" cam-a\0 ")
        .size(1280, 720)
        .fps(30);
    let cam = Camera::start(cfg).unwrap();
    assert!(cam.is_active());
    assert!(!cam.is_stopped());
    assert_eq!(cam.last_error(), None);
    assert_eq!(cam.config().device_id.as_deref(), Some("cam-a"));
    assert_eq!(cam.config().width, Some(1280));
    assert_eq!(cam.config().height, Some(720));
    assert_eq!(cam.config().fps, Some(30));
    assert_eq!(fake.active_count(), 1);
    assert_eq!(fake.stop_count(), 0);
    assert_eq!(fake.started_configs().len(), 1);
    assert_eq!(fake.started_configs()[0], *cam.config());
    assert!(cam.surface().latest().is_some());

    let rev_before = cam.surface().revision();
    assert_eq!(fake.push_test_frame(8, 8).unwrap(), 1);
    assert!(cam.surface().revision() > rev_before);

    let bgra = [0, 0, 255, 255].repeat(4);
    assert_eq!(fake.push_bgra_frame(2, 2, &bgra).unwrap(), 1);
    assert_eq!(fake.push_bgra_frame_for("cam-a", 2, 2, &bgra).unwrap(), 1);
    assert_eq!(fake.push_bgra_frame_for("cam-b", 2, 2, &bgra).unwrap(), 0);

    // Clones share the underlying surface and session lifecycle; dropping one clone keeps it live.
    let clone = cam.clone();
    assert_eq!(clone.surface().id(), cam.surface().id());
    drop(clone);
    assert!(cam.is_active());
    assert_eq!(fake.active_count(), 1);
    assert_eq!(fake.stop_count(), 0);

    // Stopping is idempotent and increments `stop_count` once.
    let clone2 = cam.clone();
    cam.stop();
    cam.stop();
    clone2.stop();
    assert!(!cam.is_active());
    assert!(cam.is_stopped());
    assert!(clone2.is_stopped());
    assert_eq!(fake.active_count(), 0);
    assert_eq!(fake.stop_count(), 1);
    drop(clone2);
    drop(cam);
    assert_eq!(fake.stop_count(), 1);

    // Default device selection (`device_id: None`) picks the default device, and dropping the last
    // clone stops the session.
    let cam_default = Camera::start(CameraConfig::new()).unwrap();
    assert_eq!(fake.push_bgra_frame_for("cam-a", 2, 2, &bgra).unwrap(), 1);
    assert_eq!(fake.active_count(), 1);
    drop(cam_default);
    assert_eq!(fake.active_count(), 0);
    assert_eq!(fake.stop_count(), 2);
}

#[test]
fn fake_camera_errors_initial_frame_flag_and_headless_fallback() {
    let fake = FakeCamera::new()
        .permission(MediaPermission::Undetermined)
        .answers(MediaPermission::Granted)
        .emit_initial_frame(false);
    let _guard = fake.install();

    assert!(matches!(
        Camera::start(CameraConfig::new()),
        Err(CameraError::PermissionDenied(_))
    ));
    assert_eq!(request_sync(), MediaPermission::Granted);

    // No devices registered -> DeviceNotFound.
    assert!(matches!(
        Camera::start(CameraConfig::new()),
        Err(CameraError::DeviceNotFound(_))
    ));

    // Falls back to the first sorted device when none is marked default.
    fake.add_device(CameraDevice::new(
        "cam-2",
        "Beta",
        false,
        CameraPosition::Back,
    ));
    fake.add_device(CameraDevice::new(
        "cam-1",
        "Alpha",
        false,
        CameraPosition::Front,
    ));
    assert!(matches!(
        Camera::start(CameraConfig::new().device_id("missing")),
        Err(CameraError::DeviceNotFound(_))
    ));

    // Simulated start error blocks `start` without recording a session.
    fake.set_start_error(Some(CameraError::Busy("held by another app".into())));
    assert_eq!(
        Camera::start(CameraConfig::new()).unwrap_err(),
        CameraError::Busy("held by another app".into())
    );
    assert_eq!(fake.active_count(), 0);
    fake.set_start_error(None);

    let cam = Camera::start(CameraConfig::new()).unwrap();
    assert!(cam.surface().latest().is_none());
    assert_eq!(
        fake.push_bgra_frame_for("cam-1", 2, 2, &[255; 16]).unwrap(),
        1
    );
    assert!(cam.surface().latest().is_some());

    // Simulated backend failure transitions active session to stopped with error without counting
    // as a caller-initiated stop.
    let err = CameraError::Backend("device disconnected".into());
    assert_eq!(fake.fail_active(err.clone()), 1);
    assert!(cam.is_stopped());
    assert!(!cam.is_active());
    assert_eq!(cam.last_error(), Some(err));
    assert_eq!(fake.active_count(), 0);
    drop(cam);
    assert_eq!(fake.stop_count(), 0);

    // Builder `start_error` works directly, and Denied blocks capture.
    let busy_fake = FakeCamera::new()
        .device(CameraDevice::new(
            "cam-1",
            "Cam",
            true,
            CameraPosition::Front,
        ))
        .start_error(CameraError::Busy("busy".into()));
    {
        let _busy_guard = busy_fake.install();
        assert!(matches!(
            Camera::start(CameraConfig::new()),
            Err(CameraError::Busy(_))
        ));
    }
    fake.set_permission(MediaPermission::Denied);
    assert!(matches!(
        Camera::start(CameraConfig::new()),
        Err(CameraError::PermissionDenied(_))
    ));

    // Without `FakeCamera` in headless mode, `Camera::start` returns `Unsupported`.
    drop(_guard);
    FakeCamera::uninstall();
    assert!(matches!(
        Camera::start(CameraConfig::new()),
        Err(CameraError::Unsupported(_))
    ));
}

#[test]
fn capture_state_publishes_error_before_stopped_flag() {
    let state = CaptureState::new();
    assert!(!state.is_stopped());
    assert_eq!(state.last_error(), None);

    let first = CameraError::Busy("busy".into());
    state.fail(first.clone());
    state.fail(CameraError::Backend("ignored second".into()));
    assert!(state.is_stopped());
    assert_eq!(state.last_error(), Some(first));

    let clean = CaptureState::new();
    clean.mark_stopped();
    assert!(clean.is_stopped());
    assert_eq!(clean.last_error(), None);

    #[cfg(not(target_arch = "wasm32"))]
    for _ in 0..64 {
        let shared = Arc::new(CaptureState::new());
        let writer = Arc::clone(&shared);
        let handle = std::thread::spawn(move || {
            writer.fail(CameraError::DeviceNotFound("unplugged".into()));
        });
        while !shared.is_stopped() {
            std::hint::spin_loop();
        }
        assert_eq!(
            shared.last_error(),
            Some(CameraError::DeviceNotFound("unplugged".into()))
        );
        handle.join().unwrap();
    }
}

#[test]
fn apple_and_web_capture_helpers() {
    assert_eq!(
        classify_av_error_code(-11852, "no auth".into()),
        CameraError::PermissionDenied("no auth".into())
    );
    assert_eq!(
        classify_av_error_code(-11836, "denied".into()),
        CameraError::PermissionDenied("denied".into())
    );
    assert_eq!(
        classify_av_error_code(-11814, "gone".into()),
        CameraError::DeviceNotFound("gone".into())
    );
    assert_eq!(
        classify_av_error_code(-11808, "disconnected".into()),
        CameraError::DeviceNotFound("disconnected".into())
    );
    assert_eq!(
        classify_av_error_code(-11815, "in use".into()),
        CameraError::Busy("in use".into())
    );
    assert_eq!(
        classify_av_error_code(-11804, "other session".into()),
        CameraError::Busy("other session".into())
    );
    assert_eq!(
        classify_av_error_code(-11817, "locked".into()),
        CameraError::Busy("locked".into())
    );
    assert_eq!(
        classify_av_error_code(-11840, "encoder busy".into()),
        CameraError::Backend("encoder busy".into())
    );
    assert_eq!(
        classify_av_error_code(-11816, "other".into()),
        CameraError::Backend("other".into())
    );
    assert_eq!(
        classify_av_error_code(-11800, "unknown".into()),
        CameraError::Backend("unknown".into())
    );

    let preferred = [0x3432_3076, 0x3432_3066, 0x4247_5241];
    assert_eq!(
        select_supported_pixel_format(&preferred, &[0x4247_5241, 0x3432_3076]),
        Some(0x3432_3076)
    );
    assert_eq!(
        select_supported_pixel_format(&preferred, &[0x3276_7579, 0x3432_3066]),
        Some(0x3432_3066)
    );
    assert_eq!(
        select_supported_pixel_format(&preferred, &[0x4247_5241]),
        Some(0x4247_5241)
    );
    assert_eq!(
        select_supported_pixel_format(&preferred, &[0x3276_7579]),
        None
    );
    assert_eq!(select_supported_pixel_format(&preferred, &[]), None);

    assert_eq!(session_preset_candidates(None, None), None);
    assert_eq!(
        session_preset_candidates(Some(1280), Some(720)).unwrap()[0],
        c"AVCaptureSessionPreset1280x720"
    );
    assert_eq!(
        session_preset_candidates(Some(1920), Some(1080)).unwrap()[0],
        c"AVCaptureSessionPreset1920x1080"
    );
    assert_eq!(
        session_preset_candidates(Some(640), Some(480)).unwrap()[0],
        c"AVCaptureSessionPreset640x480"
    );
    assert_eq!(
        session_preset_candidates(Some(3840), Some(2160)).unwrap()[0],
        c"AVCaptureSessionPreset3840x2160"
    );
    assert_eq!(
        session_preset_candidates(None, Some(720)).unwrap()[0],
        c"AVCaptureSessionPreset1280x720"
    );

    assert!(matches!(
        classify_get_user_media_error("NotAllowedError", "user denied"),
        CameraError::PermissionDenied(ref msg) if msg == "camera permission was denied: user denied"
    ));
    assert!(matches!(
        classify_get_user_media_error("SecurityError", ""),
        CameraError::PermissionDenied(ref msg) if msg == "camera capture requires a secure context"
    ));
    assert!(matches!(
        classify_get_user_media_error("NotFoundError", ""),
        CameraError::DeviceNotFound(_)
    ));
    assert!(matches!(
        classify_get_user_media_error("NotReadableError", "in use"),
        CameraError::Busy(_)
    ));
    assert!(matches!(
        classify_get_user_media_error("TrackStartError", ""),
        CameraError::Busy(_)
    ));
    assert!(matches!(
        classify_get_user_media_error("OverconstrainedError", "deviceId"),
        CameraError::InvalidConfig(_)
    ));
    assert!(matches!(
        classify_get_user_media_error("TypeError", ""),
        CameraError::InvalidConfig(_)
    ));
    assert!(matches!(
        classify_get_user_media_error("AbortError", "oops"),
        CameraError::Backend(_)
    ));

    assert_eq!(fallback_poll_interval_ms(None), 33);
    assert_eq!(fallback_poll_interval_ms(Some(30)), 33);
    assert_eq!(fallback_poll_interval_ms(Some(120)), 16);
    assert_eq!(fallback_poll_interval_ms(Some(1)), 1000);
}
