//! Cross-platform pure-Rust unit tests for the Windows screen-capture backend helpers.

#![forbid(unsafe_code)]

use super::windows::{
    EX_STYLE_APPWINDOW, EX_STYLE_TOOLWINDOW, MAX_CAPTURE_DIM, MAX_RECREATE_FAILURES,
    MONITORINFOF_PRIMARY, ParsedSourceId, WindowCandidate, acquire_pooled_bgra,
    allows_shared_texture,
    app_name_from_image_path, bgra_to_opaque_rgba, clamped_frame_crop, decode_utf16_nul,
    downscale_bgra_to_opaque_rgba, format_display_id, format_display_title, format_window_id,
    is_access_denied_hresult, is_desktop_class_name, is_device_lost_hresult,
    is_unsupported_hresult, min_frame_interval_nanos, parse_source_id, record_recreate_failure,
    rect_dimensions, should_include_window, thumbnail_dimensions, validate_capture_config,
};
use super::{MAX_THUMBNAIL_SIDE, ScreenCaptureConfig, ScreenCaptureError, ScreenListOptions};
use crate::frame::plane_pool::PlaneBufferPool;
use crate::native_surface::NativeSurface;

fn base_candidate() -> WindowCandidate<'static> {
    WindowCandidate {
        hwnd_id: 1024,
        owner_pid: 200,
        title: "Editor",
        visible: true,
        iconic: false,
        cloaked: false,
        ex_style: 0,
        width: 1280,
        height: 720,
        is_shell_or_desktop: false,
    }
}

#[test]
fn windows_source_id_roundtrip_and_rejection() {
    assert_eq!(
        format_display_id(r"\\.\DISPLAY1", 0x10001),
        r"display:\\.\DISPLAY1"
    );
    assert_eq!(
        parse_source_id(r"  display:\\.\DISPLAY1  "),
        Some(ParsedSourceId::DisplayDevice(r"\\.\DISPLAY1".to_owned()))
    );
    assert_eq!(
        format_display_id("  \0 ", 0x10001),
        "display:hmonitor:10001"
    );
    assert_eq!(
        parse_source_id("display:hmonitor:10001"),
        Some(ParsedSourceId::DisplayHandle(0x10001))
    );
    assert_eq!(
        parse_source_id("display:hmonitor:ABCDEF"),
        Some(ParsedSourceId::DisplayHandle(0x00ab_cdef))
    );
    assert_eq!(format_display_id("", 0), "");

    assert_eq!(format_window_id(42), "window:42");
    assert_eq!(format_window_id(0), "");
    assert_eq!(
        parse_source_id("window:42"),
        Some(ParsedSourceId::Window(42))
    );
    assert_eq!(
        parse_source_id(" window:4294967295 "),
        Some(ParsedSourceId::Window(u32::MAX))
    );

    assert_eq!(parse_source_id(""), None);
    assert_eq!(parse_source_id("display:"), None);
    assert_eq!(parse_source_id("display:hmonitor:"), None);
    assert_eq!(parse_source_id("display:hmonitor:0"), None);
    assert_eq!(parse_source_id("display:hmonitor:+1"), None);
    assert_eq!(parse_source_id("display:hmonitor:xyz"), None);
    assert_eq!(parse_source_id("window:"), None);
    assert_eq!(parse_source_id("window:0"), None);
    assert_eq!(parse_source_id("window:+1"), None);
    assert_eq!(parse_source_id("window:-1"), None);
    assert_eq!(parse_source_id("window:4294967296"), None);
    assert_eq!(parse_source_id("window:1\0"), None);
    assert_eq!(parse_source_id("display:1\0"), None);
    assert_eq!(parse_source_id("other:1"), None);

    assert_eq!(format_display_title(1, true), "Display 1 (Main)");
    assert_eq!(format_display_title(2, false), "Display 2");
    assert_eq!(MONITORINFOF_PRIMARY, 1);
}

#[test]
fn windows_filter_eligibility_rules() {
    let opts = ScreenListOptions::new();
    let current_pid = 100;

    let base = base_candidate();
    assert!(should_include_window(&base, current_pid, &opts));

    assert!(!should_include_window(
        &WindowCandidate { hwnd_id: 0, ..base },
        current_pid,
        &opts
    ));
    assert!(!should_include_window(
        &WindowCandidate {
            visible: false,
            ..base
        },
        current_pid,
        &opts
    ));
    assert!(!should_include_window(
        &WindowCandidate {
            cloaked: true,
            ..base
        },
        current_pid,
        &opts
    ));
    assert!(!should_include_window(
        &WindowCandidate {
            iconic: true,
            ..base
        },
        current_pid,
        &opts
    ));
    assert!(!should_include_window(
        &WindowCandidate { title: "", ..base },
        current_pid,
        &opts
    ));
    assert!(!should_include_window(
        &WindowCandidate {
            title: " \t\0\n ",
            ..base
        },
        current_pid,
        &opts
    ));
    assert!(!should_include_window(
        &WindowCandidate { width: 0, ..base },
        current_pid,
        &opts
    ));
    assert!(!should_include_window(
        &WindowCandidate {
            height: -10,
            ..base
        },
        current_pid,
        &opts
    ));

    // WS_EX_TOOLWINDOW is excluded unless paired with WS_EX_APPWINDOW.
    assert!(!should_include_window(
        &WindowCandidate {
            ex_style: EX_STYLE_TOOLWINDOW,
            ..base
        },
        current_pid,
        &opts
    ));
    assert!(should_include_window(
        &WindowCandidate {
            ex_style: EX_STYLE_TOOLWINDOW | EX_STYLE_APPWINDOW,
            ..base
        },
        current_pid,
        &opts
    ));
    assert!(should_include_window(
        &WindowCandidate {
            ex_style: EX_STYLE_APPWINDOW,
            ..base
        },
        current_pid,
        &opts
    ));

    // Self exclusion and explicit window numbers.
    let self_win = WindowCandidate {
        owner_pid: current_pid,
        ..base
    };
    assert!(!should_include_window(&self_win, current_pid, &opts));
    assert!(should_include_window(
        &self_win,
        current_pid,
        &ScreenListOptions::new().exclude_self(false)
    ));
    // PID 0 is unknown and must not match exclude_self even when current_pid == 0.
    assert!(should_include_window(
        &WindowCandidate {
            owner_pid: 0,
            ..base
        },
        0,
        &opts
    ));

    let excluded_opts = ScreenListOptions::new().exclude_window_numbers([512, 1024, 2048]);
    assert!(!should_include_window(&base, current_pid, &excluded_opts));
    assert!(should_include_window(
        &WindowCandidate {
            hwnd_id: 1025,
            ..base
        },
        current_pid,
        &excluded_opts
    ));

    // Desktop/shell host exclusion.
    let desktop = WindowCandidate {
        is_shell_or_desktop: true,
        ..base
    };
    assert!(!should_include_window(&desktop, current_pid, &opts));
    assert!(should_include_window(
        &desktop,
        current_pid,
        &ScreenListOptions::new().exclude_desktop_windows(false)
    ));
    assert!(is_desktop_class_name("Progman"));
    assert!(is_desktop_class_name("workerw"));
    assert!(!is_desktop_class_name("Chrome_WidgetWin_1"));
}

#[test]
fn windows_app_name_and_geometry_helpers() {
    assert_eq!(
        app_name_from_image_path(r"C:\Program Files\Editor\Code.exe").as_deref(),
        Some("Code")
    );
    assert_eq!(
        app_name_from_image_path(r"C:\Windows\System32\NOTEPAD.EXE").as_deref(),
        Some("NOTEPAD")
    );
    assert_eq!(
        app_name_from_image_path("/opt/tools/viewer").as_deref(),
        Some("viewer")
    );
    assert_eq!(
        app_name_from_image_path("C:\\tools\\caf\u{00e9}.exe").as_deref(),
        Some("caf\u{00e9}")
    );
    // Multi-byte UTF-8 ending without `.exe` must never panic on byte boundary slicing.
    assert_eq!(
        app_name_from_image_path("C:\\tools\\a\u{1f600}").as_deref(),
        Some("a\u{1f600}")
    );
    assert_eq!(app_name_from_image_path(".exe"), None);
    assert_eq!(app_name_from_image_path("   "), None);
    assert_eq!(app_name_from_image_path(r"C:\dir\"), Some("dir".to_owned()));

    assert_eq!(rect_dimensions(10, 20, 1930, 1100), [1920, 1080]);
    assert_eq!(rect_dimensions(100, 100, 50, 200), [0, 100]);
    assert_eq!(rect_dimensions(i32::MIN, 0, i32::MAX, 0), [u32::MAX, 0]);
    assert_eq!(
        decode_utf16_nul(&[b'A' as u16, b'B' as u16, 0, b'C' as u16]),
        "AB"
    );
    assert_eq!(decode_utf16_nul(&[b'X' as u16, b'Y' as u16]), "XY");
}

#[test]
fn windows_thumbnail_sizing_and_pixel_conversion() {
    assert_eq!(thumbnail_dimensions(1920, 1080, 0), None);
    assert_eq!(thumbnail_dimensions(0, 1080, 320), None);
    assert_eq!(thumbnail_dimensions(1920, 0, 320), None);
    assert_eq!(thumbnail_dimensions(1920, 1080, 320), Some([320, 180]));
    assert_eq!(thumbnail_dimensions(1080, 1920, 320), Some([180, 320]));
    assert_eq!(thumbnail_dimensions(200, 100, 320), Some([200, 100]));
    assert_eq!(thumbnail_dimensions(1920, 1080, 1), Some([1, 1]));
    assert_eq!(
        thumbnail_dimensions(10_000, 5_000, MAX_THUMBNAIL_SIDE * 2),
        Some([MAX_THUMBNAIL_SIDE, MAX_THUMBNAIL_SIDE / 2])
    );

    assert_eq!(
        bgra_to_opaque_rgba(&[10, 20, 30, 0, 1, 2, 3, 128]),
        vec![30, 20, 10, 255, 3, 2, 1, 255]
    );

    // 2x2 BGRA -> 1x1 averaged opaque RGBA.
    let src = [
        0u8, 0, 0, 0, // (0,0)
        0, 0, 100, 0, // (1,0)
        0, 200, 0, 0, // (0,1)
        40, 0, 100, 0, // (1,1)
    ];
    let dst = downscale_bgra_to_opaque_rgba(&src, 2, 2, 1, 1).expect("downscale");
    assert_eq!(dst, vec![50, 50, 10, 255]);

    // 1:1 passthrough swizzles BGRA -> opaque RGBA.
    let same = downscale_bgra_to_opaque_rgba(&src, 2, 2, 2, 2).expect("same size");
    assert_eq!(same, bgra_to_opaque_rgba(&src));

    // Invalid dimensions or mismatched slice length return None.
    assert_eq!(downscale_bgra_to_opaque_rgba(&src, 0, 2, 1, 1), None);
    assert_eq!(downscale_bgra_to_opaque_rgba(&src, 2, 2, 0, 1), None);
    assert_eq!(downscale_bgra_to_opaque_rgba(&src[..8], 2, 2, 1, 1), None);
}

#[test]
fn windows_wgc_crop_pacing_and_hresult_classification() {
    assert_eq!(clamped_frame_crop(0, 100, 100, 100), None);
    assert_eq!(clamped_frame_crop(100, -1, 100, 100), None);
    assert_eq!(clamped_frame_crop(100, 100, 0, 100), None);
    assert_eq!(
        clamped_frame_crop(1920, 1080, 1920, 1080),
        Some([0, 0, 1920, 1080])
    );
    assert_eq!(
        clamped_frame_crop(800, 600, 1920, 1080),
        Some([0, 0, 800, 600])
    );
    assert_eq!(
        clamped_frame_crop(2560, 1440, 1280, 720),
        Some([0, 0, 1280, 720])
    );
    assert_eq!(
        clamped_frame_crop(50_000, 50_000, 50_000, 50_000),
        Some([0, 0, MAX_CAPTURE_DIM, MAX_CAPTURE_DIM])
    );

    assert_eq!(min_frame_interval_nanos(0), 1_000_000_000);
    assert_eq!(min_frame_interval_nanos(1), 1_000_000_000);
    assert_eq!(min_frame_interval_nanos(60), 16_666_666);

    assert!(is_unsupported_hresult(0x8000_4001_u32 as i32)); // E_NOTIMPL
    assert!(is_unsupported_hresult(0x8000_4002_u32 as i32)); // E_NOINTERFACE
    assert!(is_unsupported_hresult(0x8004_0154_u32 as i32)); // REGDB_E_CLASSNOTREG
    assert!(is_unsupported_hresult(0x8004_0111_u32 as i32)); // CLASS_E_CLASSNOTAVAILABLE
    assert!(is_unsupported_hresult(0x8007_0032_u32 as i32)); // ERROR_NOT_SUPPORTED
    assert!(!is_unsupported_hresult(0));
    assert!(!is_unsupported_hresult(0x8007_0005_u32 as i32));

    assert!(is_access_denied_hresult(0x8007_0005_u32 as i32));
    assert!(is_access_denied_hresult(0x8000_0009_u32 as i32));
    assert!(!is_access_denied_hresult(0));

    assert!(is_device_lost_hresult(0x887A_0005_u32 as i32));
    assert!(is_device_lost_hresult(0x887A_0007_u32 as i32));
    assert!(!is_device_lost_hresult(0x8000_4005_u32 as i32));
}

#[test]
fn windows_display_capture_rejects_exclude_window_numbers() {
    let display_dev = ParsedSourceId::DisplayDevice(r"\\.\DISPLAY1".to_owned());
    let display_handle = ParsedSourceId::DisplayHandle(0x10001);
    let window = ParsedSourceId::Window(42);

    let default_cfg = ScreenCaptureConfig::new();
    assert_eq!(validate_capture_config(&display_dev, &default_cfg), Ok(()));
    assert_eq!(
        validate_capture_config(&display_handle, &default_cfg),
        Ok(())
    );
    assert_eq!(validate_capture_config(&window, &default_cfg), Ok(()));

    let with_excluded = ScreenCaptureConfig::new().exclude_window_numbers([42, 99]);
    assert!(matches!(
        validate_capture_config(&display_dev, &with_excluded),
        Err(ScreenCaptureError::Unsupported(_))
    ));
    assert!(matches!(
        validate_capture_config(&display_handle, &with_excluded),
        Err(ScreenCaptureError::Unsupported(_))
    ));
    assert_eq!(validate_capture_config(&window, &with_excluded), Ok(()));

    let with_zero = ScreenCaptureConfig::new().exclude_window_number(0);
    assert!(matches!(
        validate_capture_config(&display_dev, &with_zero),
        Err(ScreenCaptureError::Unsupported(_))
    ));
}

#[test]
fn windows_shared_texture_requires_matching_adapter_luid() {
    assert!(allows_shared_texture(Some((1, 2)), Some((1, 2))));
    assert!(allows_shared_texture(
        Some((-1, u32::MAX)),
        Some((-1, u32::MAX))
    ));
    assert!(!allows_shared_texture(Some((1, 2)), Some((1, 3))));
    assert!(!allows_shared_texture(Some((1, 2)), Some((3, 2))));
    assert!(!allows_shared_texture(Some((1, 2)), None));
    assert!(!allows_shared_texture(None, Some((1, 2))));
    assert!(!allows_shared_texture(None, None));
}

#[test]
fn windows_recreate_failure_counter_is_bounded() {
    let mut failures = 0;
    for expected in 1..MAX_RECREATE_FAILURES {
        assert!(!record_recreate_failure(&mut failures));
        assert_eq!(failures, expected);
    }
    assert!(record_recreate_failure(&mut failures));
    assert_eq!(failures, MAX_RECREATE_FAILURES);

    failures = 0;
    assert!(!record_recreate_failure(&mut failures));
    assert_eq!(failures, 1);

    failures = u32::MAX;
    assert!(record_recreate_failure(&mut failures));
    assert_eq!(failures, u32::MAX);
}

#[test]
fn acquire_pooled_bgra_reuses_buffer_overwrites_stale_bytes_and_evicts_on_resize() {
    let pool = PlaneBufferPool::new();
    let surface = NativeSurface::new();
    let total = 4 * 2 * 4;

    let f0 = acquire_pooled_bgra(&pool, 4, 2, total, |out| {
        out.resize(total, 0xDE);
    });
    let ptr0 = f0.as_frame().planes[0].as_ptr().addr();
    let cap0 = f0.as_frame().planes[0].capacity();
    f0.push_to(&surface, 1).unwrap();
    assert_eq!(pool.pooled_planes(), 0);
    surface.clear();
    assert_eq!(pool.pooled_planes(), 1);
    assert_eq!(pool.pooled_bytes(), cap0);

    // Second frame reuses the exact allocation and clears stale sentinel bytes before writing.
    let expected: Vec<u8> = (0..total as u8).map(|b| b.wrapping_mul(3)).collect();
    let f1 = acquire_pooled_bgra(&pool, 4, 2, total, |out| {
        assert!(out.is_empty());
        out.extend_from_slice(&expected);
    });
    assert_eq!(f1.as_frame().planes[0].as_ptr().addr(), ptr0);
    assert_eq!(f1.as_frame().planes[0].capacity(), cap0);
    assert_eq!(f1.as_frame().planes[0], expected);
    assert!(f1.as_frame().planes[1].is_empty());
    drop(f1);

    // Resizing evicts the previous buffer and closing drains idle buffers and discards late drops.
    let small_total = 2 * 2 * 4;
    let small = acquire_pooled_bgra(&pool, 2, 2, small_total, |out| {
        out.resize(small_total, 0x42);
    });
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);
    pool.close();
    drop(small);
    assert_eq!(pool.pooled_planes(), 0);
}
