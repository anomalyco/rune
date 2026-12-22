//! Cross-platform pure-Rust unit tests for the Windows Media Foundation and Linux GStreamer camera
//! capture backends (closest-match resolution/FPS selection, shared-texture LUID gating,
//! pixel-format unpacking, `TeardownState` idempotency, Linux device-path validation, source
//! selection, and GStreamer caps construction).

#![forbid(unsafe_code)]

use super::linux::{
    LinuxSourceKind, TeardownAction, TeardownState, build_camera_appsink_caps, classify_gst_error,
    is_negotiation_error, select_linux_source_kind, validate_linux_device_path,
};
use super::windows::{
    MF_MATRIX_BT601, MF_MATRIX_BT709, MF_NOMINAL_RANGE_FULL, MediaTypeCandidate, MfPixelFormat,
    OTHER_FORMAT_RANK, allows_shared_texture, classify_mf_hresult, mf_picture_color,
    mf_rotation_to_orient, pack_mf_ratio, rank_media_type_candidates, resolve_1d_scanline0_offset,
    unpack_cpu_frame, unpack_cpu_frame_pooled, unpack_mf_ratio,
};
use super::{CameraError, CaptureState};
use crate::frame::plane_pool::PlaneBufferPool;
use crate::native_surface::{
    ColorGamut, ColorInfo, Format, Matrix, NativeSurface, Orient, Transfer,
};
use crate::video::linux::state::is_gst_not_negotiated;
use std::sync::atomic::{AtomicUsize, Ordering};

fn cand(
    index: u32,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    rank: u8,
) -> MediaTypeCandidate {
    MediaTypeCandidate {
        index,
        width,
        height,
        fps_num,
        fps_den,
        format_rank: rank,
    }
}

#[test]
fn allows_shared_texture_requires_both_luids_known_and_equal() {
    assert!(allows_shared_texture(Some((0, 0x1234)), Some((0, 0x1234))));
    assert!(allows_shared_texture(
        Some((-1, u32::MAX)),
        Some((-1, u32::MAX))
    ));
    assert!(!allows_shared_texture(Some((0, 1)), Some((0, 2))));
    assert!(!allows_shared_texture(Some((1, 1)), Some((2, 1))));
    assert!(!allows_shared_texture(Some((0, 1)), None));
    assert!(!allows_shared_texture(None, Some((0, 1))));
    assert!(!allows_shared_texture(None, None));
}

#[test]
fn mf_ratio_pack_unpack_round_trips() {
    for (hi, lo) in [(0, 0), (1280, 720), (30_000, 1_001), (u32::MAX, u32::MAX)] {
        assert_eq!(unpack_mf_ratio(pack_mf_ratio(hi, lo)), (hi, lo));
    }
}

#[test]
fn rank_media_type_prefers_exact_match_then_closest_size_and_fps() {
    let modes = [
        cand(0, 640, 480, 30, 1, MfPixelFormat::Yuy2.rank()),
        cand(1, 1280, 720, 30, 1, OTHER_FORMAT_RANK),
        cand(2, 1280, 720, 30, 1, MfPixelFormat::Nv12.rank()),
        cand(3, 1920, 1080, 60, 1, MfPixelFormat::Nv12.rank()),
        cand(4, 1280, 720, 15, 1, MfPixelFormat::Nv12.rank()),
    ];

    // Exact 1280x720@30 picks NV12 over MJPG and over 15 fps.
    let exact = rank_media_type_candidates(&modes, Some(1280), Some(720), Some(30));
    assert_eq!(modes[exact[0]].index, 2);
    assert_eq!(modes[exact[1]].index, 1);
    assert_eq!(modes[exact[2]].index, 4);

    // Unsupported 1000x700@30 picks 1280x720 (Manhattan distance 300) over 640x480 (580).
    let near = rank_media_type_candidates(&modes, Some(1000), Some(700), Some(30));
    assert_eq!(modes[near[0]].width, 1280);
    assert_eq!(modes[near[0]].height, 720);
    assert_eq!(modes[near[0]].index, 2);
}

#[test]
fn rank_media_type_breaks_resolution_ties_toward_covering_size_and_handles_ntsc_fps() {
    let modes = [
        cand(0, 900, 600, 30_000, 1_001, MfPixelFormat::Nv12.rank()),
        cand(1, 1100, 800, 30_000, 1_001, MfPixelFormat::Nv12.rank()),
        cand(2, 1100, 800, 60, 1, MfPixelFormat::Nv12.rank()),
        cand(3, 1100, 800, 0, 0, MfPixelFormat::Nv12.rank()),
    ];

    // Both 900x600 and 1100x800 are distance 200 from 1000x700; 1100x800 covers the request.
    // NTSC 30000/1001 (~29.97 fps) is far closer to 30 fps than 60 fps or unknown 0/0.
    let ranked = rank_media_type_candidates(&modes, Some(1000), Some(700), Some(30));
    assert_eq!(modes[ranked[0]].index, 1);
    assert_eq!(modes[ranked[1]].index, 2);
    assert_eq!(modes[ranked[2]].index, 3);
    assert_eq!(modes[ranked[3]].index, 0);
}

#[test]
fn rank_media_type_prefers_higher_fps_when_fps_omitted_and_handles_single_axis() {
    let modes = [
        cand(0, 1920, 1080, 5, 1, MfPixelFormat::Nv12.rank()),
        cand(1, 1920, 1080, 30, 1, MfPixelFormat::Nv12.rank()),
        cand(2, 1280, 720, 60, 1, MfPixelFormat::Nv12.rank()),
    ];

    let no_fps = rank_media_type_candidates(&modes, Some(1920), Some(1080), None);
    assert_eq!(modes[no_fps[0]].index, 1);
    assert_eq!(modes[no_fps[1]].index, 0);

    let width_only = rank_media_type_candidates(&modes, Some(1280), None, None);
    assert_eq!(modes[width_only[0]].index, 2);

    let height_only = rank_media_type_candidates(&modes, None, Some(1080), Some(60));
    assert_eq!(modes[height_only[0]].index, 1);

    // Extreme values must never overflow.
    let extreme = [cand(
        0,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        1,
        MfPixelFormat::Nv12.rank(),
    )];
    assert_eq!(
        rank_media_type_candidates(&extreme, Some(1), Some(1), Some(240)),
        vec![0]
    );
}

#[test]
fn mf_color_rotation_and_hresult_classification() {
    let (full, color) = mf_picture_color(Some(MF_NOMINAL_RANGE_FULL), Some(MF_MATRIX_BT601), 1080);
    assert!(full);
    assert_eq!(
        color,
        ColorInfo {
            matrix: Matrix::Bt601,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::Srgb
        }
    );

    let (sd_full, sd_color) = mf_picture_color(None, None, 480);
    assert!(!sd_full);
    assert_eq!(sd_color.matrix, Matrix::Bt601);

    let (hd_full, hd_color) = mf_picture_color(None, Some(MF_MATRIX_BT709), 720);
    assert!(!hd_full);
    assert_eq!(hd_color.matrix, Matrix::Bt709);

    assert_eq!(mf_rotation_to_orient(0), Orient::UP);
    assert_eq!(mf_rotation_to_orient(90), Orient::ROTATE_90_CW);
    assert_eq!(mf_rotation_to_orient(180), Orient::ROTATE_180);
    assert_eq!(mf_rotation_to_orient(270), Orient::ROTATE_270_CW);
    assert_eq!(mf_rotation_to_orient(45), Orient::UP);

    assert!(matches!(
        classify_mf_hresult(0x8007_0005, "open", "denied"),
        CameraError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_mf_hresult(0xC00D_4E24, "open", "locked"),
        CameraError::Busy(_)
    ));
    assert!(matches!(
        classify_mf_hresult(0xC00D_3EA3, "read", "preempted"),
        CameraError::Busy(_)
    ));
    assert!(matches!(
        classify_mf_hresult(0x8007_0020, "open", "sharing"),
        CameraError::Busy(_)
    ));
    assert!(matches!(
        classify_mf_hresult(0xC00D_3EA2, "read", "unplugged"),
        CameraError::DeviceNotFound(_)
    ));
    assert!(matches!(
        classify_mf_hresult(0xC00D_36B4, "fmt", ""),
        CameraError::Unsupported(_)
    ));
    assert!(matches!(
        classify_mf_hresult(0x8000_4005, "read", "fail"),
        CameraError::Backend(_)
    ));
}

#[test]
fn unpack_cpu_frame_handles_nv12_yuy2_rgb32_and_negative_stride() {
    let color = ColorInfo::default();

    // NV12 2x2 with 4-byte padded stride and 4-row aligned luma plane? Use exact 2-row plane:
    // stride = 4, height = 2 -> 4 * 2 (Y) + 4 * 1 (UV) = 12 bytes.
    let nv12 = [
        10, 20, 99, 99, // Y row 0 + pad
        30, 40, 99, 99, // Y row 1 + pad
        128, 132, 99, 99, // UV row 0 + pad
    ];
    let frame = unpack_cpu_frame(MfPixelFormat::Nv12, &nv12, 0, 4, 2, 2, true, color).unwrap();
    assert_eq!(frame.format, Format::Nv12Full);
    assert_eq!((frame.width, frame.height), (2, 2));
    assert_eq!(frame.planes[0], vec![10, 20, 30, 40]);
    assert_eq!(frame.planes[1], vec![128, 132]);

    // YUY2 2x2 -> NV12 averages U and V across the 2 rows with rounding (+1 >> 1).
    let yuy2 = [
        10, 100, 20, 200, // row 0: Y0=10, U=100, Y1=20, V=200
        30, 101, 40, 204, // row 1: Y0=30, U=101, Y1=40, V=204
    ];
    let frame = unpack_cpu_frame(MfPixelFormat::Yuy2, &yuy2, 0, 4, 2, 2, false, color).unwrap();
    assert_eq!(frame.format, Format::Nv12Video);
    assert_eq!(frame.planes[0], vec![10, 20, 30, 40]);
    assert_eq!(frame.planes[1], vec![101, 202]);

    // RGB32 2x2 bottom-up (negative stride -8), 1D scanline0 offset points to row 1 (byte 8).
    let bottom_up = [
        1, 2, 3, 0, 4, 5, 6, 0, // stored bottom row (visual row 1)
        7, 8, 9, 0, 10, 11, 12, 0, // stored top row (visual row 0)
    ];
    let off = resolve_1d_scanline0_offset(bottom_up.len(), -8, 2).unwrap();
    assert_eq!(off, 8);
    let frame = unpack_cpu_frame(
        MfPixelFormat::Rgb32,
        &bottom_up,
        off,
        -8,
        2,
        2,
        false,
        color,
    )
    .unwrap();
    assert_eq!(frame.format, Format::Bgrx);
    assert_eq!(
        frame.planes[0],
        vec![7, 8, 9, 0, 10, 11, 12, 0, 1, 2, 3, 0, 4, 5, 6, 0]
    );

    // ARGB32 maps to Format::Bgra.
    let frame =
        unpack_cpu_frame(MfPixelFormat::Argb32, &bottom_up, 0, 8, 2, 2, false, color).unwrap();
    assert_eq!(frame.format, Format::Bgra);
    assert_eq!(frame.planes[0], bottom_up);

    // Undersized buffer and zero/extreme pitch fail cleanly without panicking.
    assert!(unpack_cpu_frame(MfPixelFormat::Argb32, &[0u8; 4], 0, 8, 2, 2, false, color).is_err());
    assert!(unpack_cpu_frame(MfPixelFormat::Rgb32, &bottom_up, 0, -8, 2, 2, false, color).is_err());
    assert!(resolve_1d_scanline0_offset(16, 0, 2).is_none());
    assert!(resolve_1d_scanline0_offset(16, i32::MIN, 2).is_none());
}

#[test]
fn unpack_cpu_frame_handles_bottom_up_nv12_and_rejects_out_of_bounds() {
    let color = ColorInfo::default();

    // Even height 2x4 bottom-up NV12 with padded stride -4 (16 Y bytes + 8 UV bytes).
    let even = [
        70, 80, 99, 99, // Y row 3
        50, 60, 99, 99, // Y row 2
        30, 40, 99, 99, // Y row 1
        10, 20, 99, 99, // Y row 0 (scanline 0)
        140, 150, 99, 99, // UV row 1
        120, 130, 99, 99, // UV row 0
    ];
    let even_off = resolve_1d_scanline0_offset(even.len(), -4, 4).unwrap();
    assert_eq!(even_off, 12);
    let frame =
        unpack_cpu_frame(MfPixelFormat::Nv12, &even, even_off, -4, 2, 4, true, color).unwrap();
    assert_eq!(frame.format, Format::Nv12Full);
    assert_eq!((frame.width, frame.height), (2, 4));
    assert_eq!(frame.planes[0], vec![10, 20, 30, 40, 50, 60, 70, 80]);
    assert_eq!(frame.planes[1], vec![120, 130, 140, 150]);

    // Odd height 2x5 bottom-up NV12 with stride -2 (5 Y rows + ceil(5/2)=3 UV rows = 16 bytes);
    // output crops to even 2x4 (top 4 Y rows and top 2 UV rows).
    let odd = [
        90, 91, // Y row 4 (cropped)
        70, 71, // Y row 3
        50, 51, // Y row 2
        30, 31, // Y row 1
        10, 11, // Y row 0 (scanline 0)
        160, 161, // UV row 2 (cropped)
        140, 141, // UV row 1
        120, 121, // UV row 0
    ];
    let odd_off = resolve_1d_scanline0_offset(odd.len(), -2, 5).unwrap();
    assert_eq!(odd_off, 8);
    let frame =
        unpack_cpu_frame(MfPixelFormat::Nv12, &odd, odd_off, -2, 2, 5, false, color).unwrap();
    assert_eq!(frame.format, Format::Nv12Video);
    assert_eq!((frame.width, frame.height), (2, 4));
    assert_eq!(frame.planes[0], vec![10, 11, 30, 31, 50, 51, 70, 71]);
    assert_eq!(frame.planes[1], vec![120, 121, 140, 141]);

    // 2x4 bottom-up NV12 inside a 6-row aligned surface (Lock2DSize scanline0 = (6 - 1) * 2 = 10).
    let aligned = [
        0, 0, 0, 0, // 2 padded Y rows below visual row 3
        70, 71, 50, 51, 30, 31, 10, 11, // Y rows 3..=0
        0, 0, // 1 padded UV row below visual UV row 1
        140, 141, 120, 121, // UV rows 1..=0
    ];
    let frame =
        unpack_cpu_frame(MfPixelFormat::Nv12, &aligned, 10, -2, 2, 4, false, color).unwrap();
    assert_eq!(frame.planes[0], vec![10, 11, 30, 31, 50, 51, 70, 71]);
    assert_eq!(frame.planes[1], vec![120, 121, 140, 141]);

    // Out-of-bounds offsets, truncated planes, and narrow/zero/extreme strides fail cleanly.
    assert!(
        unpack_cpu_frame(MfPixelFormat::Nv12, &even[..23], 12, -4, 2, 4, false, color).is_err()
    );
    assert!(unpack_cpu_frame(MfPixelFormat::Nv12, &odd[..15], 8, -2, 2, 5, false, color).is_err());
    assert!(unpack_cpu_frame(MfPixelFormat::Nv12, &even, 0, -4, 2, 4, false, color).is_err());
    assert!(unpack_cpu_frame(MfPixelFormat::Nv12, &even, 8, -4, 2, 4, false, color).is_err());
    assert!(unpack_cpu_frame(MfPixelFormat::Nv12, &even, 16, -4, 2, 4, false, color).is_err());
    assert!(
        unpack_cpu_frame(
            MfPixelFormat::Nv12,
            &even,
            usize::MAX,
            -4,
            2,
            4,
            false,
            color
        )
        .is_err()
    );
    assert!(unpack_cpu_frame(MfPixelFormat::Nv12, &even, 12, -1, 2, 4, false, color).is_err());
    assert!(unpack_cpu_frame(MfPixelFormat::Nv12, &[0u8; 32], 9, -3, 3, 4, false, color).is_err());
    assert!(unpack_cpu_frame(MfPixelFormat::Nv12, &even, 12, 0, 2, 4, false, color).is_err());
    assert!(
        unpack_cpu_frame(MfPixelFormat::Nv12, &even, 12, i32::MIN, 2, 4, false, color).is_err()
    );
    assert!(unpack_cpu_frame(MfPixelFormat::Nv12, &odd[..14], 0, 2, 2, 5, false, color).is_err());
}

#[test]
fn linux_teardown_state_is_idempotent_and_never_drains_quarantined_buffers() {
    // Clean stop path: drains once, second call is a no-op and does not invoke stop_fn.
    let mut state = TeardownState::Active;
    let calls = AtomicUsize::new(0);
    let first = state.finish(|| {
        calls.fetch_add(1, Ordering::SeqCst);
        true
    });
    assert_eq!(first, Some(TeardownAction::DrainQuarantine));
    assert_eq!(state, TeardownState::Stopped);

    let second = state.finish(|| {
        calls.fetch_add(1, Ordering::SeqCst);
        true
    });
    assert_eq!(second, None);
    assert_eq!(state, TeardownState::Stopped);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Failed GST_STATE_NULL path: quarantines once, second call never drains even if closure
    // would return true.
    let mut stuck = TeardownState::Active;
    let stuck_calls = AtomicUsize::new(0);
    let first = stuck.finish(|| {
        stuck_calls.fetch_add(1, Ordering::SeqCst);
        false
    });
    assert_eq!(first, Some(TeardownAction::RetainQuarantine));
    assert_eq!(stuck, TeardownState::Quarantined);

    let second = stuck.finish(|| {
        stuck_calls.fetch_add(1, Ordering::SeqCst);
        true
    });
    assert_eq!(second, None);
    assert_eq!(stuck, TeardownState::Quarantined);
    assert_eq!(stuck_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn linux_device_path_validation_accepts_only_canonical_video_nodes() {
    assert!(validate_linux_device_path("/dev/video0"));
    assert!(validate_linux_device_path("/dev/video1"));
    assert!(validate_linux_device_path("/dev/video12"));

    for bad in [
        "",
        "video0",
        "/dev/",
        "/dev/video",
        "/dev/video00",
        "/dev/video01",
        "/dev/video-1",
        "/dev/video0/extra",
        "/dev/../dev/video0",
        "/dev/video0 ",
        "/dev/null",
        "/tmp/video0",
        "/dev/video0\0",
        "/dev/video99999999999999999999",
    ] {
        assert!(
            !validate_linux_device_path(bad),
            "expected '{bad}' to be rejected"
        );
    }
}

#[test]
fn linux_source_selection_prefers_v4l2_and_falls_back_to_pipewire_only_when_unspecified() {
    // Explicit device ID uses v4l2src and never falls back to pipewiresrc.
    assert_eq!(
        select_linux_source_kind(Some("/dev/video0"), None, true, true),
        Ok(LinuxSourceKind::V4l2("/dev/video0".into()))
    );
    assert!(matches!(
        select_linux_source_kind(Some("/dev/video0"), None, false, true),
        Err(CameraError::Unsupported(_))
    ));
    assert!(matches!(
        select_linux_source_kind(Some("/etc/passwd"), Some("/dev/video0"), true, true),
        Err(CameraError::DeviceNotFound(_))
    ));

    // Unspecified device prefers discovered v4l2 node over pipewiresrc.
    assert_eq!(
        select_linux_source_kind(None, Some("/dev/video2"), true, true),
        Ok(LinuxSourceKind::V4l2("/dev/video2".into()))
    );
    // Unspecified device with no v4l2 node falls back to pipewiresrc when present.
    assert_eq!(
        select_linux_source_kind(None, None, true, true),
        Ok(LinuxSourceKind::PipeWire)
    );
    assert_eq!(
        select_linux_source_kind(None, None, false, true),
        Ok(LinuxSourceKind::PipeWire)
    );
    // Unspecified device with a discovered v4l2 node but missing v4l2src -> Unsupported.
    assert!(matches!(
        select_linux_source_kind(None, Some("/dev/video0"), false, true),
        Err(CameraError::Unsupported(ref msg)) if msg.contains("v4l2src")
    ));
    // Neither plugin installed -> Unsupported.
    assert!(matches!(
        select_linux_source_kind(None, Some("/dev/video0"), false, false),
        Err(CameraError::Unsupported(_))
    ));
    // v4l2src installed, no devices, no pipewiresrc -> DeviceNotFound.
    assert!(matches!(
        select_linux_source_kind(None, None, true, false),
        Err(CameraError::DeviceNotFound(_))
    ));
}

#[test]
fn linux_appsink_caps_orders_exact_then_relaxed_then_presets_then_unconstrained() {
    let base = "video/x-raw,format=(string){NV12,BGRA,RGBA}";
    assert_eq!(build_camera_appsink_caps(base, None, None, None), base);

    let caps = build_camera_appsink_caps(base, Some(1000), Some(700), Some(30));
    let parts: Vec<&str> = caps.split("; ").collect();
    assert_eq!(
        parts[0],
        format!("{base},width=(int)1000,height=(int)700,framerate=(fraction)30/1")
    );
    assert_eq!(parts[1], format!("{base},width=(int)1000,height=(int)700"));
    // Closest standard preset to 1000x700 is 1280x720 (distance 300), then 640x480 (distance 580).
    assert_eq!(parts[2], format!("{base},width=(int)1280,height=(int)720"));
    assert_eq!(parts[3], format!("{base},width=(int)640,height=(int)480"));
    assert_eq!(parts[4], base);
    assert_eq!(parts.len(), 5);
}

#[test]
fn linux_gst_error_classification_and_capture_state_ordering() {
    assert!(matches!(
        classify_gst_error("Device '/dev/video0' is busy"),
        CameraError::Busy(_)
    ));
    assert!(matches!(
        classify_gst_error("Could not open device: Permission denied"),
        CameraError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_gst_error("Cannot identify device '/dev/video9'"),
        CameraError::DeviceNotFound(_)
    ));
    assert!(matches!(
        classify_gst_error("internal pipeline failure"),
        CameraError::Backend(_)
    ));
    assert!(is_negotiation_error(
        "Internal data stream error (reason not-negotiated (-4))"
    ));
    assert!(!is_negotiation_error("Device '/dev/video0' is busy"));
    assert!(is_gst_not_negotiated(
        "Internal data stream error.",
        Some("gstbasesrc.c(3127): streaming stopped, reason not-negotiated (-4)"),
    ));
    assert!(is_gst_not_negotiated(
        "Internal data stream error.",
        Some("Could not negotiate format"),
    ));
    assert!(is_gst_not_negotiated("Failed to negotiate caps", None));
    assert!(!is_gst_not_negotiated(
        "Internal data stream error.",
        Some("gstbasesrc.c(3127): streaming stopped, reason error (-5)"),
    ));
    assert!(!is_gst_not_negotiated("Device '/dev/video0' is busy", None));

    // Verify CaptureState stores the error before Release-storing `stopped = true`.
    let state = CaptureState::new();
    assert!(!state.is_stopped());
    assert_eq!(state.last_error(), None);
    state.fail(CameraError::Busy("in use".into()));
    assert!(state.is_stopped());
    assert_eq!(state.last_error(), Some(CameraError::Busy("in use".into())));
}

#[test]
fn unpack_cpu_frame_pooled_reuses_buffers_and_matches_unpooled() {
    let pool = PlaneBufferPool::new();
    let surface = NativeSurface::new();
    let color = ColorInfo::default();

    // NV12 (including odd height clamping and padded stride -> biplanar Y + UV reuse).
    let nv12_a: Vec<u8> = (0u8..20).map(|b| 0xA0u8.wrapping_add(b)).collect();
    let nv12_b: Vec<u8> = (0u8..20).map(|b| 0x10u8.wrapping_add(b)).collect();
    let f0 = unpack_cpu_frame_pooled(MfPixelFormat::Nv12, &nv12_a, 0, 4, 3, 3, true, color, &pool)
        .unwrap();
    let y_ptr = f0.as_frame().planes[0].as_ptr().addr();
    let uv_ptr = f0.as_frame().planes[1].as_ptr().addr();
    let y_cap = f0.as_frame().planes[0].capacity();
    let uv_cap = f0.as_frame().planes[1].capacity();
    f0.push_oriented_to(&surface, 1, Orient::UP).unwrap();
    surface.clear();
    assert_eq!(pool.pooled_planes(), 2);

    // Malformed frame fails before perturbing the pool.
    assert!(
        unpack_cpu_frame_pooled(MfPixelFormat::Nv12, &[0u8; 4], 0, 4, 4, 4, true, color, &pool)
            .is_err()
    );
    assert_eq!(pool.pooled_planes(), 2);

    let f1 = unpack_cpu_frame_pooled(MfPixelFormat::Nv12, &nv12_b, 0, 4, 3, 3, true, color, &pool)
        .unwrap();
    let ref_nv12 =
        unpack_cpu_frame(MfPixelFormat::Nv12, &nv12_b, 0, 4, 3, 3, true, color).unwrap();
    assert_eq!(f1.as_frame().planes[0].as_ptr().addr(), y_ptr);
    assert_eq!(f1.as_frame().planes[1].as_ptr().addr(), uv_ptr);
    assert_eq!(f1.as_frame().planes[0].capacity(), y_cap);
    assert_eq!(f1.as_frame().planes[1].capacity(), uv_cap);
    assert_eq!(f1.as_frame().planes, ref_nv12.planes);
    drop(f1);

    // YUY2 -> NV12 conversion reuses Y + UV planes and matches unpooled output (tight and flipped).
    let yuy2_pool = PlaneBufferPool::new();
    let yuy2_a = [10, 100, 20, 200, 30, 102, 40, 204];
    let yuy2_b = [50, 120, 60, 180, 70, 124, 80, 184];
    let y0 = unpack_cpu_frame_pooled(
        MfPixelFormat::Yuy2,
        &yuy2_a,
        4,
        -4,
        2,
        2,
        false,
        color,
        &yuy2_pool,
    )
    .unwrap();
    let (yy_ptr, yuv_ptr) = (
        y0.as_frame().planes[0].as_ptr().addr(),
        y0.as_frame().planes[1].as_ptr().addr(),
    );
    drop(y0);
    let y1 = unpack_cpu_frame_pooled(
        MfPixelFormat::Yuy2,
        &yuy2_b,
        4,
        -4,
        2,
        2,
        false,
        color,
        &yuy2_pool,
    )
    .unwrap();
    let ref_yuy2 =
        unpack_cpu_frame(MfPixelFormat::Yuy2, &yuy2_b, 4, -4, 2, 2, false, color).unwrap();
    assert_eq!(y1.as_frame().planes[0].as_ptr().addr(), yy_ptr);
    assert_eq!(y1.as_frame().planes[1].as_ptr().addr(), yuv_ptr);
    assert_eq!(y1.as_frame().planes, ref_yuy2.planes);
    drop(y1);

    // ARGB32 and RGB32 reuse their single plane across both upright and rotated `push_oriented_to`.
    for (pixel, orient) in [
        (MfPixelFormat::Argb32, Orient::UP),
        (MfPixelFormat::Argb32, Orient::ROTATE_90_CW),
        (MfPixelFormat::Rgb32, Orient::ROTATE_180),
    ] {
        let rgb_pool = PlaneBufferPool::new();
        let a = [0xEEu8; 16];
        let b: Vec<u8> = (1u8..=16).collect();
        let p0 = unpack_cpu_frame_pooled(pixel, &a, 0, 8, 2, 2, false, color, &rgb_pool).unwrap();
        let ptr = p0.as_frame().planes[0].as_ptr().addr();
        p0.push_oriented_to(&surface, 10, orient).unwrap();
        assert_eq!(surface.latest().unwrap().orient, orient);
        surface.clear();
        assert_eq!(rgb_pool.pooled_planes(), 1);

        let p1 = unpack_cpu_frame_pooled(pixel, &b, 0, 8, 2, 2, false, color, &rgb_pool).unwrap();
        let ref_rgb = unpack_cpu_frame(pixel, &b, 0, 8, 2, 2, false, color).unwrap();
        assert_eq!(p1.as_frame().planes[0].as_ptr().addr(), ptr);
        assert_eq!(p1.as_frame().planes[0], ref_rgb.planes[0]);
        assert!(p1.as_frame().planes[1].is_empty());
        drop(p1);
        rgb_pool.close();
        assert_eq!(rgb_pool.pooled_planes(), 0);
    }

    // Switching to external GPU frames drains idle buffers immediately.
    pool.on_external_frame();
    assert_eq!(pool.pooled_planes(), 0);
}
