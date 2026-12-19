//! Pure-Rust unit tests for [`ScreenCapture`], [`ScreenSource`], [`FakeScreenCapture`], config
//! validation, picker modes, normalization, and platform helper parsers.

#![forbid(unsafe_code)]

use super::apple::{
    ParsedSourceId, classify_sck_error_code, format_display_id, format_display_title,
    format_window_id, is_complete_frame_status, map_preflight_permission, parse_source_id,
    scaled_capture_size, should_exclude_window, should_keep_window,
};
use super::web::{
    classify_display_media_error, classify_display_media_permission, cursor_constraint,
    fallback_poll_interval_ms, self_surface_constraint,
};
use super::{
    FakeScreenCapture, MAX_THUMBNAIL_SIDE, MediaPermission, ScreenCapture, ScreenCaptureConfig,
    ScreenCaptureError, ScreenListOptions, ScreenPickerKind, ScreenSource, ScreenSourceInfo,
    ScreenSourceKind, ScreenTarget, fit_thumbnail_size, normalize_sources,
};
use crate::MicPermission;
use rune_image::Pixels;
use std::any::TypeId;
use std::sync::{Arc, Mutex};

fn assert_send_sync<T: Send + Sync>() {}

fn request_perm_sync() -> MediaPermission {
    let slot = Arc::new(Mutex::new(None));
    let slot_c = Arc::clone(&slot);
    ScreenCapture::request_permission(move |perm| {
        *slot_c.lock().unwrap() = Some(perm);
    });
    slot.lock().unwrap().expect("permission callback invoked")
}

fn list_sync(options: ScreenListOptions) -> Vec<ScreenSourceInfo> {
    let slot = Arc::new(Mutex::new(None));
    let slot_c = Arc::clone(&slot);
    ScreenSource::list(options, move |list| {
        *slot_c.lock().unwrap() = Some(list);
    });
    slot.lock().unwrap().take().expect("list callback invoked")
}

fn thumb_sync(id: &str, max_size: u32) -> Option<Pixels> {
    let slot = Arc::new(Mutex::new(None));
    let slot_c = Arc::clone(&slot);
    ScreenSource::thumbnail(id, max_size, move |px| {
        *slot_c.lock().unwrap() = Some(px);
    });
    slot.lock()
        .unwrap()
        .take()
        .expect("thumbnail callback invoked")
}

#[test]
fn types_are_send_sync_and_reuse_media_permission() {
    assert_send_sync::<ScreenCapture>();
    assert_send_sync::<ScreenSourceInfo>();
    assert_send_sync::<ScreenListOptions>();
    assert_send_sync::<ScreenCaptureConfig>();
    assert_send_sync::<ScreenCaptureError>();
    assert_send_sync::<ScreenTarget>();
    assert_send_sync::<FakeScreenCapture>();
    assert_eq!(
        TypeId::of::<MediaPermission>(),
        TypeId::of::<MicPermission>()
    );
}

#[test]
fn fake_guard_nesting_and_unwind_restore_previous() {
    FakeScreenCapture::uninstall();
    let base_perm = ScreenCapture::permission();
    let base_picker = ScreenCapture::picker_kind();

    let outer = FakeScreenCapture::new()
        .permission(MediaPermission::Denied)
        .picker_kind(ScreenPickerKind::InApp);
    let inner = FakeScreenCapture::new()
        .permission(MediaPermission::Restricted)
        .picker_kind(ScreenPickerKind::SystemOwned);

    {
        let _g_outer = outer.install();
        assert_eq!(ScreenCapture::permission(), MediaPermission::Denied);
        assert_eq!(ScreenCapture::picker_kind(), ScreenPickerKind::InApp);

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g_inner = inner.install();
            assert_eq!(ScreenCapture::permission(), MediaPermission::Restricted);
            assert_eq!(ScreenCapture::picker_kind(), ScreenPickerKind::SystemOwned);
            panic!("unwind");
        }));
        assert!(panicked.is_err());

        assert_eq!(ScreenCapture::permission(), MediaPermission::Denied);
        assert_eq!(ScreenCapture::picker_kind(), ScreenPickerKind::InApp);
    }

    assert_eq!(ScreenCapture::permission(), base_perm);
    assert_eq!(ScreenCapture::picker_kind(), base_picker);
}

#[test]
fn fake_permission_resolution_sticks_and_blocks_start() {
    let fake = FakeScreenCapture::new()
        .permission(MediaPermission::Undetermined)
        .answers(MediaPermission::Granted)
        .source(ScreenSourceInfo::new(
            "display:1",
            ScreenSourceKind::Display,
            "Main",
            None,
            [1920, 1080],
        ));
    let _guard = fake.install();

    assert_eq!(ScreenCapture::permission(), MediaPermission::Undetermined);
    let err = ScreenCapture::start(
        ScreenTarget::source("display:1"),
        ScreenCaptureConfig::new(),
    )
    .unwrap_err();
    assert!(matches!(err, ScreenCaptureError::PermissionDenied(_)));

    assert_eq!(request_perm_sync(), MediaPermission::Granted);
    assert_eq!(ScreenCapture::permission(), MediaPermission::Granted);

    // Changing `answers` after resolution does not override an already-decided state.
    fake.set_answer(MediaPermission::Denied);
    assert_eq!(request_perm_sync(), MediaPermission::Granted);

    fake.set_permission(MediaPermission::Denied);
    let err = ScreenCapture::start(
        ScreenTarget::source("display:1"),
        ScreenCaptureConfig::new(),
    )
    .unwrap_err();
    assert!(matches!(err, ScreenCaptureError::PermissionDenied(_)));
}

#[test]
fn fake_list_filtering_exclusion_and_thumbnails() {
    let thumb = Pixels::from_rgba(2, 2, vec![255; 16]);
    let fake = FakeScreenCapture::new()
        .source(ScreenSourceInfo::new(
            "display:2",
            ScreenSourceKind::Display,
            "Display 2",
            None,
            [2560, 1440],
        ))
        .source(
            ScreenSourceInfo::new(
                "window:10",
                ScreenSourceKind::Window,
                "Editor",
                Some("Code".into()),
                [1200, 800],
            )
            .with_window_number(10),
        )
        .source(
            ScreenSourceInfo::new(
                "window:20",
                ScreenSourceKind::Window,
                "Floating Controls",
                Some("App".into()),
                [300, 100],
            )
            .with_window_number(20),
        )
        .thumbnail("window:10", thumb);
    let _guard = fake.install();

    let all = list_sync(ScreenListOptions::new());
    assert_eq!(
        all.iter().map(ScreenSourceInfo::id).collect::<Vec<_>>(),
        vec!["display:2", "window:10", "window:20"]
    );

    let displays_only = list_sync(ScreenListOptions::new().include_windows(false));
    assert_eq!(displays_only.len(), 1);
    assert_eq!(displays_only[0].kind(), ScreenSourceKind::Display);

    let excluded = list_sync(
        ScreenListOptions::new()
            .include_displays(false)
            .exclude_window_numbers([20]),
    );
    assert_eq!(excluded.len(), 1);
    assert_eq!(excluded[0].id(), "window:10");
    assert_eq!(excluded[0].window_number(), Some(10));

    let got_thumb = thumb_sync("window:10", 320).expect("registered thumbnail");
    assert_eq!(got_thumb.size(), (2, 2));
    assert!(thumb_sync("window:10", 0).is_none());
    assert!(thumb_sync("window:missing", 320).is_none());
    assert!(thumb_sync("   ", 320).is_none());

    assert!(fake.remove_source("window:10"));
    assert!(thumb_sync("window:10", 320).is_none());

    // System-owned picker platforms always report an empty list.
    fake.set_picker_kind(ScreenPickerKind::SystemOwned);
    assert!(list_sync(ScreenListOptions::new()).is_empty());
}

#[test]
fn fake_start_frames_stop_drop_and_exclude_window_numbers() {
    let fake = FakeScreenCapture::new().source(ScreenSourceInfo::new(
        "display:1",
        ScreenSourceKind::Display,
        "Main",
        None,
        [1920, 1080],
    ));
    let _guard = fake.install();

    let cfg = ScreenCaptureConfig::new()
        .fps(60)
        .show_cursor(false)
        .exclude_self(true)
        .exclude_window_numbers([101, 202]);
    let capture = ScreenCapture::start(ScreenTarget::source(" display:1 "), cfg.clone()).unwrap();
    assert!(capture.is_active());
    assert_eq!(capture.target(), &ScreenTarget::source("display:1"));
    assert_eq!(capture.config().exclude_window_numbers, vec![101, 202]);
    assert_eq!(fake.active_count(), 1);
    assert_eq!(fake.started_configs().len(), 1);
    assert_eq!(fake.started_configs()[0].1, cfg);
    assert!(capture.surface().latest().is_some());

    let pushed = fake.push_test_frame(8, 8).unwrap();
    assert_eq!(pushed, 1);
    let pushed_targeted = fake
        .push_bgra_frame_for("display:1", 2, 2, &[0, 0, 255, 255].repeat(4))
        .unwrap();
    assert_eq!(pushed_targeted, 1);
    assert_eq!(
        fake.push_bgra_frame_for("display:99", 2, 2, &[0; 16])
            .unwrap(),
        0
    );

    let clone = capture.clone();
    capture.stop();
    capture.stop();
    assert!(!capture.is_active());
    assert!(!clone.is_active());
    assert_eq!(fake.active_count(), 0);

    // Dropping the last clone also releases the session.
    let capture2 = ScreenCapture::start(
        ScreenTarget::source("display:1"),
        ScreenCaptureConfig::new(),
    )
    .unwrap();
    assert_eq!(fake.active_count(), 1);
    drop(capture2);
    assert_eq!(fake.active_count(), 0);

    // Simulated OS-initiated stop records the error and deactivates the session.
    let capture3 = ScreenCapture::start(
        ScreenTarget::source("display:1"),
        ScreenCaptureConfig::new(),
    )
    .unwrap();
    assert_eq!(
        fake.fail_active(ScreenCaptureError::Cancelled("stopped by user".into())),
        1
    );
    assert!(!capture3.is_active());
    assert_eq!(
        capture3.last_error(),
        Some(ScreenCaptureError::Cancelled("stopped by user".into()))
    );
}

#[test]
fn fake_system_picker_and_config_validation() {
    let fake = FakeScreenCapture::new()
        .picker_kind(ScreenPickerKind::SystemOwned)
        .permission(MediaPermission::Undetermined)
        .answers(MediaPermission::Granted)
        .system_picker_choice("tab:1")
        .emit_initial_frame(false);
    let _guard = fake.install();

    assert!(matches!(
        ScreenCaptureConfig::new().fps(0).validate(),
        Err(ScreenCaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        ScreenCaptureConfig::new()
            .fps(ScreenCaptureConfig::MAX_FPS + 1)
            .validate(),
        Err(ScreenCaptureError::InvalidConfig(_))
    ));
    assert!(ScreenCaptureConfig::new().fps(1).validate().is_ok());
    assert!(
        ScreenCaptureConfig::new()
            .fps(ScreenCaptureConfig::MAX_FPS)
            .validate()
            .is_ok()
    );

    assert!(matches!(
        ScreenCapture::start(ScreenTarget::source("  \0 "), ScreenCaptureConfig::new()),
        Err(ScreenCaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        ScreenCapture::start(
            ScreenTarget::source("display:missing"),
            ScreenCaptureConfig::new()
        ),
        Err(ScreenCaptureError::PermissionDenied(_))
    ));

    let capture =
        ScreenCapture::start(ScreenTarget::SystemPicker, ScreenCaptureConfig::new()).unwrap();
    assert!(capture.is_active());
    assert_eq!(ScreenCapture::permission(), MediaPermission::Granted);
    assert!(capture.surface().latest().is_none());
    capture.stop();

    assert!(matches!(
        ScreenCapture::start(
            ScreenTarget::source("display:missing"),
            ScreenCaptureConfig::new()
        ),
        Err(ScreenCaptureError::SourceNotFound(_))
    ));

    let cancelled_fake = FakeScreenCapture::new()
        .picker_kind(ScreenPickerKind::SystemOwned)
        .cancel_system_picker(true);
    let _g2 = cancelled_fake.install();
    assert!(matches!(
        ScreenCapture::start(ScreenTarget::SystemPicker, ScreenCaptureConfig::new()),
        Err(ScreenCaptureError::Cancelled(_))
    ));
}

#[test]
fn normalize_sources_deduplicates_cleans_and_sorts() {
    let list = normalize_sources(
        vec![
            ScreenSourceInfo::new("  ", ScreenSourceKind::Window, "Empty", None, [10, 10]),
            ScreenSourceInfo::new(
                "window:2",
                ScreenSourceKind::Window,
                "zeta",
                Some("App".into()),
                [100, 100],
            ),
            ScreenSourceInfo::new(
                "window:1\0",
                ScreenSourceKind::Window,
                "",
                Some("AlphaApp".into()),
                [0, 0],
            ),
            ScreenSourceInfo::new("window:1", ScreenSourceKind::Window, "", None, [800, 600]),
            ScreenSourceInfo::new(
                "display:1",
                ScreenSourceKind::Display,
                "Built-in",
                None,
                [1920, 1080],
            ),
        ],
        None,
    );
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].id(), "display:1");
    assert_eq!(list[1].id(), "window:1");
    assert_eq!(list[1].title(), "AlphaApp");
    assert_eq!(list[1].size_px(), [800, 600]);
    assert_eq!(list[2].id(), "window:2");
}

#[test]
fn apple_and_web_pure_helpers() {
    assert_eq!(format_display_id(42), "display:42");
    assert_eq!(format_window_id(77), "window:77");
    assert_eq!(
        parse_source_id("display:42"),
        Some(ParsedSourceId::Display(42))
    );
    assert_eq!(
        parse_source_id(" window:77 "),
        Some(ParsedSourceId::Window(77))
    );
    assert_eq!(parse_source_id("display:-1"), None);
    assert_eq!(parse_source_id("other:1"), None);

    assert_eq!(format_display_title(1, true), "Display 1 (Main)");
    assert_eq!(format_display_title(2, false), "Display 2");

    assert_eq!(
        map_preflight_permission(true, false),
        MediaPermission::Granted
    );
    assert_eq!(
        map_preflight_permission(true, true),
        MediaPermission::Granted
    );
    assert_eq!(
        map_preflight_permission(false, false),
        MediaPermission::Undetermined
    );
    assert_eq!(
        map_preflight_permission(false, true),
        MediaPermission::Denied
    );

    assert!(should_exclude_window(5, 100, 100, true, &[]));
    assert!(!should_exclude_window(5, 100, 100, false, &[]));
    assert!(should_exclude_window(5, 200, 100, true, &[5, 9]));
    assert!(!should_exclude_window(6, 200, 100, true, &[5, 9]));
    assert!(!should_exclude_window(6, 0, 100, true, &[]));

    assert!(should_keep_window(100.0, 50.0, "Doc", ""));
    assert!(should_keep_window(100.0, 50.0, " ", "Terminal"));
    assert!(!should_keep_window(0.0, 50.0, "Doc", "Terminal"));
    assert!(!should_keep_window(100.0, 50.0, " ", " "));
    assert!(!should_keep_window(f64::NAN, 50.0, "Doc", "Terminal"));

    assert_eq!(scaled_capture_size(1440.0, 900.0, 2.0), [2880, 1800]);
    assert_eq!(scaled_capture_size(1440.0, 900.0, 0.0), [1440, 900]);
    assert_eq!(scaled_capture_size(100_000.0, 0.0, 2.0), [16_384, 1]);
    assert_eq!(fit_thumbnail_size(1920, 1080, 320), [320, 180]);
    assert_eq!(fit_thumbnail_size(200, 100, 320), [200, 100]);
    assert_eq!(fit_thumbnail_size(0, 100, 320), [320, 320]);

    assert!(matches!(
        classify_sck_error_code(-3801, "declined".into()),
        ScreenCaptureError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_sck_error_code(-3803, "entitlement".into()),
        ScreenCaptureError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_sck_error_code(-3817, "stopped".into()),
        ScreenCaptureError::Cancelled(_)
    ));
    assert!(matches!(
        classify_sck_error_code(-3802, "failed".into()),
        ScreenCaptureError::Backend(_)
    ));
    assert!(is_complete_frame_status(0));
    assert!(!is_complete_frame_status(1));
    assert!(!is_complete_frame_status(2));

    assert_eq!(
        classify_display_media_permission("NotAllowedError"),
        Some(MediaPermission::Denied)
    );
    assert_eq!(
        classify_display_media_permission("SecurityError"),
        Some(MediaPermission::Restricted)
    );
    assert_eq!(classify_display_media_permission("AbortError"), None);

    assert!(matches!(
        classify_display_media_error("AbortError", ""),
        ScreenCaptureError::Cancelled(_)
    ));
    assert!(matches!(
        classify_display_media_error("NotAllowedError", "user dismissed"),
        ScreenCaptureError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_display_media_error("NotFoundError", ""),
        ScreenCaptureError::SourceNotFound(_)
    ));
    assert!(matches!(
        classify_display_media_error("NotReadableError", "busy"),
        ScreenCaptureError::Backend(_)
    ));
    assert_eq!(cursor_constraint(true), "always");
    assert_eq!(cursor_constraint(false), "never");
    assert_eq!(self_surface_constraint(true), "exclude");
    assert_eq!(self_surface_constraint(false), "include");
    assert_eq!(fallback_poll_interval_ms(30), 33);
    assert_eq!(fallback_poll_interval_ms(120), 16);
    assert_eq!(fallback_poll_interval_ms(0), 1000);
}

#[test]
fn fake_thumbnail_respects_max_size_bounds() {
    let pixel = [10u8, 20, 30, 255];
    let fake = FakeScreenCapture::new()
        .thumbnail("wide", Pixels::from_rgba(16, 8, pixel.repeat(16 * 8)))
        .thumbnail("tall", Pixels::from_rgba(4, 20, pixel.repeat(4 * 20)))
        .thumbnail("empty", Pixels::new())
        .thumbnail("huge", Pixels::from_rgba(4200, 2, vec![255; 4200 * 2 * 4]));
    let _guard = fake.install();

    assert!(thumb_sync("wide", 0).is_none());
    assert!(super::fake::installed_thumbnail("wide", 0).is_some_and(|px| px.is_none()));
    assert!(thumb_sync("empty", 32).is_none());

    let scaled_wide = thumb_sync("wide", 8).expect("downscaled wide thumbnail");
    let (w, h, rgba) = scaled_wide.to_rgba().expect("rgba bytes");
    assert_eq!((w, h), (8, 4));
    assert_eq!(rgba, pixel.repeat(8 * 4));

    let tiny = thumb_sync("wide", 1).expect("1px bounded thumbnail");
    assert_eq!(tiny.size(), (1, 1));

    let exact = thumb_sync("wide", 16).expect("exact-fit thumbnail");
    assert_eq!(exact.size(), (16, 8));

    let unscaled = thumb_sync("wide", 64).expect("never upscaled thumbnail");
    assert_eq!(unscaled.size(), (16, 8));

    let scaled_tall = thumb_sync("tall", 10).expect("downscaled tall thumbnail");
    assert_eq!(scaled_tall.size(), (2, 10));

    let capped = thumb_sync("huge", MAX_THUMBNAIL_SIDE * 2).expect("capped huge thumbnail");
    assert_eq!(capped.size(), (MAX_THUMBNAIL_SIDE, 2));
}
