use super::super::phases::{Event, Item, LOAD_PATIENCE, step};
use super::super::{Control, Kind, MediaSource, MediaStream, Meta, PlayerState};
use super::bridge::{
    AndroidAudioFocusState, AndroidDecodedFrame, AndroidFramePixels, AndroidSessionStatus,
    AndroidSourceSpec, STATUS_FOCUS_SHIFT, check_plane_bounds, color_info_from_media_format,
    validate_frame_dimensions,
};
use super::state::{
    AndroidMediaHost, FrameTimingDecision, JniSessionAction, JniSessionEvent, JniSessionState,
    LATE_DROP_THRESHOLD_US, clamp_pts, compute_frame_delay_ms, decode_frame_to_byte_frame,
    effective_gain, frame_duration_from_fps, meta_from_status, next_due, normalize_duration_us,
    orient_from_rotation_degrees, resolve_source_for_open, run_android_turn,
    sanitize_playback_rate, sanitize_time, secs_to_us, step_jni_session, us_to_secs,
    validate_headers, validate_source_syntax, validate_url,
};
use super::yuv::{
    MAX_FRAME_PIXELS, MAX_VIDEO_DIM, Yuv420Planes, rgba8_to_bgra_frame, yuv420_888_to_bgra_frame,
    yuv420_888_to_rgba8,
};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Orient, Transfer};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn build_strided_plane(
    cols: usize,
    rows: usize,
    row_stride: usize,
    pixel_stride: usize,
    fill: impl Fn(usize, usize) -> u8,
) -> Vec<u8> {
    let min_row_span = (cols - 1) * pixel_stride + 1;
    let total = (rows - 1) * row_stride + min_row_span;
    let mut buf = vec![0xAAu8; total];
    for r in 0..rows {
        for c in 0..cols {
            buf[r * row_stride + c * pixel_stride] = fill(c, r);
        }
    }
    buf
}

fn assert_rgb_near(actual: &[u8], expected: [u8; 4], tol: u8) {
    assert_eq!(actual.len(), 4);
    for ch in 0..4 {
        let diff = actual[ch].abs_diff(expected[ch]);
        assert!(
            diff <= tol,
            "channel {ch} mismatch: actual={actual:?}, expected={expected:?}, tol={tol}"
        );
    }
}

#[test]
fn yuv420_888_i420_planar_padded_strides_converts_colors_accurately() {
    // 4x2 frame with padded row strides: top-left black, top-right white, bottom red-ish/blue-ish.
    // Limited-range BT.709 neutral grey/black/white:
    //   black: Y=16, U=128, V=128 -> RGBA (0, 0, 0, 255)
    //   white: Y=235, U=128, V=128 -> RGBA (255, 255, 255, 255)
    let y = build_strided_plane(4, 2, 7, 1, |x, _row| if x < 2 { 16 } else { 235 });
    let u = build_strided_plane(2, 1, 5, 1, |_, _| 128);
    let v = build_strided_plane(2, 1, 5, 1, |_, _| 128);

    let planes = Yuv420Planes {
        width: 4,
        height: 2,
        y: &y,
        y_row_stride: 7,
        u: &u,
        u_row_stride: 5,
        u_pixel_stride: 1,
        v: &v,
        v_row_stride: 5,
        v_pixel_stride: 1,
        full_range: false,
        matrix: Matrix::Bt709,
    };

    let rgba = yuv420_888_to_rgba8(&planes).expect("I420 conversion should succeed");
    assert_eq!(rgba.len(), 4 * 2 * 4);
    for row in 0..2 {
        for col in 0..4 {
            let px = &rgba[(row * 4 + col) * 4..(row * 4 + col + 1) * 4];
            if col < 2 {
                assert_rgb_near(px, [0, 0, 0, 255], 1);
            } else {
                assert_rgb_near(px, [255, 255, 255, 255], 1);
            }
        }
    }

    let bgra = yuv420_888_to_bgra_frame(&planes, ColorInfo::default())
        .expect("I420 BGRA ByteFrame conversion should succeed");
    assert_eq!(bgra.width, 4);
    assert_eq!(bgra.height, 2);
    assert_eq!(bgra.format, Format::Bgra);
    assert_eq!(bgra.planes[0].len(), 4 * 2 * 4);
    assert!(bgra.planes[1].is_empty());
}

#[test]
fn yuv420_888_nv12_and_nv21_semi_planar_with_arbitrary_strides_match_i420() {
    // 5x3 odd-sized frame with distinct per-quadrant Y/U/V values so chroma swap (U vs V)
    // and row/pixel stride bugs are caught immediately.
    let (w, h) = (5usize, 3usize);
    let (uv_w, uv_h) = (w.div_ceil(2), h.div_ceil(2));

    let y_sample = |x: usize, y: usize| -> u8 { (40 + (x * 35 + y * 50) % 180) as u8 };
    let u_sample = |cx: usize, cy: usize| -> u8 { (70 + cx * 45 + cy * 30) as u8 };
    let v_sample = |cx: usize, cy: usize| -> u8 { (190 - cx * 40 - cy * 25) as u8 };

    // Reference planar I420 (pixel_stride = 1, tight row strides).
    let y_i420 = build_strided_plane(w, h, w, 1, y_sample);
    let u_i420 = build_strided_plane(uv_w, uv_h, uv_w, 1, u_sample);
    let v_i420 = build_strided_plane(uv_w, uv_h, uv_w, 1, v_sample);

    // Semi-planar NV12 interleaved UV buffer with padded row stride (11 bytes per chroma row).
    let nv12_uv_row_stride = 11usize;
    let mut nv12_uv = vec![0x55u8; nv12_uv_row_stride * uv_h];
    for r in 0..uv_h {
        for c in 0..uv_w {
            nv12_uv[r * nv12_uv_row_stride + c * 2] = u_sample(c, r);
            nv12_uv[r * nv12_uv_row_stride + c * 2 + 1] = v_sample(c, r);
        }
    }
    let y_padded = build_strided_plane(w, h, 13, 1, y_sample);

    // Semi-planar NV21 interleaved VU buffer with padded row stride (13 bytes per chroma row).
    let nv21_vu_row_stride = 13usize;
    let mut nv21_vu = vec![0x33u8; nv21_vu_row_stride * uv_h];
    for r in 0..uv_h {
        for c in 0..uv_w {
            nv21_vu[r * nv21_vu_row_stride + c * 2] = v_sample(c, r);
            nv21_vu[r * nv21_vu_row_stride + c * 2 + 1] = u_sample(c, r);
        }
    }

    // Exotic vendor pixel stride (u_pixel_stride = 3, v_pixel_stride = 4).
    let u_exotic = build_strided_plane(uv_w, uv_h, 17, 3, u_sample);
    let v_exotic = build_strided_plane(uv_w, uv_h, 19, 4, v_sample);

    for (matrix, full_range) in [
        (Matrix::Bt601, false),
        (Matrix::Bt709, false),
        (Matrix::Bt709, true),
        (Matrix::Bt2020, false),
    ] {
        let i420_rgba = yuv420_888_to_rgba8(&Yuv420Planes {
            width: w as u32,
            height: h as u32,
            y: &y_i420,
            y_row_stride: w,
            u: &u_i420,
            u_row_stride: uv_w,
            u_pixel_stride: 1,
            v: &v_i420,
            v_row_stride: uv_w,
            v_pixel_stride: 1,
            full_range,
            matrix,
        })
        .expect("I420 must convert");

        // Android Image.Plane for NV12 hands U starting at offset 0 and V starting at offset 1.
        let nv12_rgba = yuv420_888_to_rgba8(&Yuv420Planes {
            width: w as u32,
            height: h as u32,
            y: &y_padded,
            y_row_stride: 13,
            u: &nv12_uv,
            u_row_stride: nv12_uv_row_stride,
            u_pixel_stride: 2,
            v: &nv12_uv[1..],
            v_row_stride: nv12_uv_row_stride,
            v_pixel_stride: 2,
            full_range,
            matrix,
        })
        .expect("NV12 must convert");

        // Android Image.Plane for NV21 hands V starting at offset 0 and U starting at offset 1.
        let nv21_rgba = yuv420_888_to_rgba8(&Yuv420Planes {
            width: w as u32,
            height: h as u32,
            y: &y_padded,
            y_row_stride: 13,
            u: &nv21_vu[1..],
            u_row_stride: nv21_vu_row_stride,
            u_pixel_stride: 2,
            v: &nv21_vu,
            v_row_stride: nv21_vu_row_stride,
            v_pixel_stride: 2,
            full_range,
            matrix,
        })
        .expect("NV21 must convert");

        let exotic_rgba = yuv420_888_to_rgba8(&Yuv420Planes {
            width: w as u32,
            height: h as u32,
            y: &y_padded,
            y_row_stride: 13,
            u: &u_exotic,
            u_row_stride: 17,
            u_pixel_stride: 3,
            v: &v_exotic,
            v_row_stride: 19,
            v_pixel_stride: 4,
            full_range,
            matrix,
        })
        .expect("exotic pixel stride must convert");

        assert_eq!(nv12_rgba, i420_rgba);
        assert_eq!(nv21_rgba, i420_rgba);
        assert_eq!(exotic_rgba, i420_rgba);

        // Verify BGRA output swaps R and B channels exactly.
        let bgra_frame = yuv420_888_to_bgra_frame(
            &Yuv420Planes {
                width: w as u32,
                height: h as u32,
                y: &y_padded,
                y_row_stride: 13,
                u: &nv12_uv,
                u_row_stride: nv12_uv_row_stride,
                u_pixel_stride: 2,
                v: &nv12_uv[1..],
                v_row_stride: nv12_uv_row_stride,
                v_pixel_stride: 2,
                full_range,
                matrix,
            },
            ColorInfo::default(),
        )
        .expect("BGRA frame must convert");
        for (rgba_px, bgra_px) in i420_rgba.chunks_exact(4).zip(bgra_frame.planes[0].chunks_exact(4))
        {
            assert_eq!(bgra_px, [rgba_px[2], rgba_px[1], rgba_px[0], 255]);
        }
    }
}

#[test]
fn yuv420_888_full_range_bt601_primaries_match_expected_rgb() {
    // Full-range BT.601 pure red: Y=76, U=85, V=255 -> ~(255, 0, 0, 255)
    // Full-range BT.601 pure blue: Y=29, U=255, V=107 -> ~(0, 0, 255, 255)
    let red = yuv420_888_to_rgba8(&Yuv420Planes {
        width: 1,
        height: 1,
        y: &[76],
        y_row_stride: 1,
        u: &[85],
        u_row_stride: 1,
        u_pixel_stride: 1,
        v: &[255],
        v_row_stride: 1,
        v_pixel_stride: 1,
        full_range: true,
        matrix: Matrix::Bt601,
    })
    .expect("red pixel");
    assert_rgb_near(&red, [255, 0, 0, 255], 2);

    let blue = yuv420_888_to_rgba8(&Yuv420Planes {
        width: 1,
        height: 1,
        y: &[29],
        y_row_stride: 1,
        u: &[255],
        u_row_stride: 1,
        u_pixel_stride: 1,
        v: &[107],
        v_row_stride: 1,
        v_pixel_stride: 1,
        full_range: true,
        matrix: Matrix::Bt601,
    })
    .expect("blue pixel");
    assert_rgb_near(&blue, [0, 0, 255, 255], 2);
}

#[test]
fn dimension_limit_and_buffer_bounds_guards_reject_corrupt_headers() {
    // Zero dimensions.
    assert!(validate_frame_dimensions(0, 0).is_err());
    assert!(validate_frame_dimensions(0, 720).is_err());
    assert!(validate_frame_dimensions(1280, 0).is_err());

    // Per-axis ceiling (`MAX_VIDEO_DIM = 16_384`).
    assert!(validate_frame_dimensions(MAX_VIDEO_DIM + 1, 16).is_err());
    assert!(validate_frame_dimensions(16, MAX_VIDEO_DIM + 1).is_err());
    assert!(validate_frame_dimensions(u32::MAX, 2).is_err());

    // Total pixel cap (`MAX_FRAME_PIXELS = 32 MP`) blocks 16384x16384 (1 GiB RGBA OOM).
    assert_eq!(MAX_FRAME_PIXELS, 33_554_432);
    assert!(validate_frame_dimensions(MAX_VIDEO_DIM, MAX_VIDEO_DIM).is_err());
    assert!(validate_frame_dimensions(8192, 4096).is_ok());
    assert!(validate_frame_dimensions(8192, 4097).is_err());

    // Zero pixel stride, undersized row stride, overflow stride, and truncated buffers.
    assert!(check_plane_bounds("U", 64, 4, 2, 4, 0).is_err());
    assert!(check_plane_bounds("U", 64, 4, 2, 6, 2).is_err()); // need (4-1)*2 + 1 = 7
    assert!(check_plane_bounds("U", 64, 4, 2, usize::MAX, 2).is_err());
    assert!(check_plane_bounds("Y", 15, 4, 4, 4, 1).is_err()); // 1 byte short

    // Truncated Y/U/V buffers rejected cleanly without panicking.
    let truncated_y = Yuv420Planes {
        width: 4,
        height: 4,
        y: &[0u8; 15],
        y_row_stride: 4,
        u: &[128u8; 4],
        u_row_stride: 2,
        u_pixel_stride: 1,
        v: &[128u8; 4],
        v_row_stride: 2,
        v_pixel_stride: 1,
        full_range: false,
        matrix: Matrix::Bt709,
    };
    assert!(yuv420_888_to_rgba8(&truncated_y).is_err());

    // RGBA8 swizzle rejects undersized stride, truncated buffer, and huge dimensions.
    assert!(rgba8_to_bgra_frame(2, 2, &[0u8; 16], 4, ColorInfo::default()).is_err());
    assert!(rgba8_to_bgra_frame(2, 2, &[0u8; 15], 8, ColorInfo::default()).is_err());
    assert!(rgba8_to_bgra_frame(MAX_VIDEO_DIM, MAX_VIDEO_DIM, &[], 0, ColorInfo::default()).is_err());

    let rgba_padded = [
        10, 20, 30, 255, 40, 50, 60, 255, 0xFF, 0xFF, // row 0 (8 bytes + 2 pad)
        70, 80, 90, 255, 100, 110, 120, 255, 0xFF, 0xFF, // row 1
    ];
    let frame = rgba8_to_bgra_frame(2, 2, &rgba_padded, 10, ColorInfo::default()).unwrap();
    assert_eq!(frame.planes[0][0..4], [30, 20, 10, 255]);
    assert_eq!(frame.planes[0][12..16], [120, 110, 100, 255]);
}

#[test]
fn color_info_mapping_covers_bt601_bt709_bt2020_and_hdr_transfers() {
    let (full, info) = color_info_from_media_format(2, 1, 1);
    assert!(full);
    assert_eq!(info.matrix, Matrix::Bt601);
    assert_eq!(info.transfer, Transfer::Linear);
    assert_eq!(info.gamut, ColorGamut::Srgb);

    let (full_hdr, hdr) = color_info_from_media_format(6, 2, 6);
    assert!(!full_hdr);
    assert_eq!(hdr.matrix, Matrix::Bt2020);
    assert_eq!(hdr.transfer, Transfer::Pq);
    assert_eq!(hdr.gamut, ColorGamut::Bt2020);

    let (full_hlg, hlg) = color_info_from_media_format(1, 2, 7);
    assert!(!full_hlg);
    assert_eq!(hlg.matrix, Matrix::Bt709);
    assert_eq!(hlg.transfer, Transfer::Hlg);
}

#[test]
fn pts_sync_clamping_duration_fps_and_orientation_helpers() {
    assert_eq!(secs_to_us(-1.0), 0);
    assert_eq!(secs_to_us(f64::NAN), 0);
    assert_eq!(secs_to_us(f64::INFINITY), 0);
    assert_eq!(secs_to_us(1.25), 1_250_000);
    assert_eq!(secs_to_us(1e30), i64::MAX);

    assert_eq!(us_to_secs(-1), None);
    assert_eq!(us_to_secs(0), Some(0.0));
    assert_eq!(us_to_secs(2_500_000), Some(2.5));

    assert_eq!(sanitize_time(f64::NAN), 0.0);
    assert_eq!(sanitize_time(-5.0), 0.0);
    assert_eq!(sanitize_time(3.5), 3.5);

    assert_eq!(clamp_pts(-1.0, Some(10.0)), 0.0);
    assert_eq!(clamp_pts(f64::NAN, Some(10.0)), 0.0);
    assert_eq!(clamp_pts(14.0, Some(10.0)), 10.0);
    assert_eq!(clamp_pts(14.0, Some(f64::INFINITY)), 14.0);
    assert_eq!(clamp_pts(14.0, None), 14.0);

    assert!(normalize_duration_us(0).is_infinite());
    assert!(normalize_duration_us(-100).is_infinite());
    assert!((normalize_duration_us(5_500_000) - 5.5).abs() < 1e-9);

    assert_eq!(frame_duration_from_fps(0.0), None);
    assert_eq!(frame_duration_from_fps(-24.0), None);
    assert_eq!(frame_duration_from_fps(f32::NAN), None);
    assert_eq!(frame_duration_from_fps(2000.0), None);
    assert!((frame_duration_from_fps(60.0).unwrap() - (1.0 / 60.0)).abs() < 1e-9);

    assert_eq!(orient_from_rotation_degrees(0), Orient::UP);
    assert_eq!(orient_from_rotation_degrees(90), Orient::ROTATE_90_CW);
    assert_eq!(orient_from_rotation_degrees(180), Orient::ROTATE_180);
    assert_eq!(orient_from_rotation_degrees(270), Orient::ROTATE_270_CW);
    assert_eq!(orient_from_rotation_degrees(-90), Orient::ROTATE_270_CW);
    assert_eq!(orient_from_rotation_degrees(450), Orient::ROTATE_90_CW);

    // Frame presentation pacing relative to audio clock and playback rate.
    assert_eq!(compute_frame_delay_ms(100_000, 100_000, 1.0), FrameTimingDecision::PresentNow);
    assert_eq!(compute_frame_delay_ms(101_500, 100_000, 1.0), FrameTimingDecision::PresentNow);
    assert_eq!(compute_frame_delay_ms(150_000, 100_000, 1.0), FrameTimingDecision::WaitMs(50));
    assert_eq!(compute_frame_delay_ms(150_000, 100_000, 2.0), FrameTimingDecision::WaitMs(25));
    assert_eq!(compute_frame_delay_ms(150_000, 100_000, 0.5), FrameTimingDecision::WaitMs(100));
    assert_eq!(
        compute_frame_delay_ms(100_000 - LATE_DROP_THRESHOLD_US - 1, 100_000, 1.0),
        FrameTimingDecision::DropLate
    );

    assert_eq!(effective_gain(true, 0.8), 0.0);
    assert_eq!(effective_gain(false, f32::NAN), 0.0);
    assert_eq!(effective_gain(false, 1.5), 1.0);
    assert_eq!(effective_gain(false, -0.2), 0.0);
    assert_eq!(effective_gain(false, 0.4), 0.4);

    assert_eq!(sanitize_playback_rate(f32::NAN), 1.0);
    assert_eq!(sanitize_playback_rate(-1.0), 1.0);
    assert_eq!(sanitize_playback_rate(0.001), 0.01);
    assert_eq!(sanitize_playback_rate(128.0), 64.0);
}

#[test]
fn source_and_header_validation_accepts_content_http_file_and_stream_and_rejects_unsafe_inputs() {
    assert_eq!(
        validate_url("content://com.android.providers.media.documents/document/video%3A42").unwrap(),
        "content://com.android.providers.media.documents/document/video%3A42"
    );
    assert_eq!(
        validate_url("https://example.com/clip.mp4").unwrap(),
        "https://example.com/clip.mp4"
    );
    assert_eq!(
        validate_url("file://localhost/sdcard/clip.mp4").unwrap(),
        "file:///sdcard/clip.mp4"
    );
    assert!(validate_url("").is_err());
    assert!(validate_url("content://").is_err());
    assert!(validate_url("file://evil.example/share/clip.mp4").is_err());
    assert!(validate_url("javascript://alert(1)").is_err());
    assert!(validate_url("https://example.com/a\r\nX-Inject: 1").is_err());

    assert!(validate_headers(&[("Authorization".into(), "Bearer tok".into())]).is_ok());
    assert!(validate_headers(&[("Bad:Name".into(), "val".into())]).is_err());
    let bad_val_err =
        validate_headers(&[("Authorization".into(), "secret\r\ninjected".into())]).unwrap_err();
    assert!(!bad_val_err.contains("secret"), "header value must never leak into errors");

    let empty_stream = MediaStream::from_bytes(Arc::from([]), "video/mp4", "mp4");
    assert!(validate_source_syntax(&MediaSource::Stream(empty_stream), &[]).is_err());
    let ok_stream = MediaStream::from_bytes(Arc::from([1u8, 2, 3, 4]), "video/mp4", "mp4");
    assert!(validate_source_syntax(&MediaSource::Stream(ok_stream.clone()), &[]).is_ok());
    assert!(matches!(
        resolve_source_for_open(&MediaSource::Stream(ok_stream), &[]).unwrap(),
        AndroidSourceSpec::Stream(_)
    ));
    assert!(validate_source_syntax(&MediaSource::File(PathBuf::from("bad\0path.mp4")), &[]).is_err());
}

#[test]
fn jni_session_state_machine_transitions_are_deterministic_and_close_is_idempotent() {
    let mut state = JniSessionState::Idle;
    assert_eq!(step_jni_session(&mut state, JniSessionEvent::Open), JniSessionAction::StartOpen);
    assert_eq!(state, JniSessionState::Opening);

    // Duplicate Open while Opening is a no-op.
    assert_eq!(step_jni_session(&mut state, JniSessionEvent::Open), JniSessionAction::None);

    // Prepared -> Ready(paused).
    assert_eq!(step_jni_session(&mut state, JniSessionEvent::Prepared), JniSessionAction::None);
    assert_eq!(state, JniSessionState::Ready { playing: false, seeking: false });

    // Play at 1.5x.
    assert_eq!(
        step_jni_session(&mut state, JniSessionEvent::SetRate(1.5)),
        JniSessionAction::ApplyRate(1.5)
    );
    assert_eq!(state, JniSessionState::Ready { playing: true, seeking: false });

    // Seek while playing clamps negative targets and tracks seeking=true until SeekComplete.
    assert_eq!(
        step_jni_session(&mut state, JniSessionEvent::SeekStart(-500)),
        JniSessionAction::BeginSeek(0)
    );
    assert_eq!(state, JniSessionState::Ready { playing: true, seeking: true });
    assert_eq!(
        step_jni_session(&mut state, JniSessionEvent::SeekComplete),
        JniSessionAction::FinishSeek
    );
    assert_eq!(state, JniSessionState::Ready { playing: true, seeking: false });

    // Activity.onStop pauses audio/decode and remembers whether to resume.
    assert_eq!(
        step_jni_session(&mut state, JniSessionEvent::BackgroundStop),
        JniSessionAction::PauseAudioAndDecode
    );
    assert_eq!(state, JniSessionState::BackgroundPaused { resume_playing: true });
    assert_eq!(
        step_jni_session(&mut state, JniSessionEvent::ForegroundResume),
        JniSessionAction::ResumeAfterBackground
    );
    assert_eq!(state, JniSessionState::Ready { playing: true, seeking: false });

    // EOS pauses decode and moves to Ended; subsequent Play resumes.
    assert_eq!(
        step_jni_session(&mut state, JniSessionEvent::EndOfStream),
        JniSessionAction::PauseAudioAndDecode
    );
    assert_eq!(state, JniSessionState::Ended);
    assert_eq!(
        step_jni_session(&mut state, JniSessionEvent::SetRate(1.0)),
        JniSessionAction::ApplyRate(1.0)
    );
    assert_eq!(state, JniSessionState::Ready { playing: true, seeking: false });

    // Close releases deterministically; subsequent events (including duplicate Close) are no-ops.
    assert_eq!(
        step_jni_session(&mut state, JniSessionEvent::Close),
        JniSessionAction::StopAndRelease
    );
    assert_eq!(state, JniSessionState::Closed);
    assert_eq!(step_jni_session(&mut state, JniSessionEvent::Close), JniSessionAction::None);
    assert_eq!(step_jni_session(&mut state, JniSessionEvent::SetRate(1.0)), JniSessionAction::None);
    assert_eq!(step_jni_session(&mut state, JniSessionEvent::Fail), JniSessionAction::None);
}

#[derive(Default)]
struct MockAndroidHost {
    running: bool,
    start_error: Option<String>,
    item: Option<Item>,
    meta: Option<Meta>,
    muted: bool,
    volume: f32,
    rate: f32,
    current_time: f64,
    seeking: bool,
    ended: bool,
    audio_focus: AndroidAudioFocusState,
    rate_calls: Vec<f32>,
    next_frame: Option<Result<(ByteFrame, Orient, f64), String>>,
    pushed: Vec<(u64, Orient)>,
    seeks: Vec<(f64, bool)>,
    restarts: Vec<f32>,
    stops: usize,
}

impl AndroidMediaHost for MockAndroidHost {
    type Frame = ByteFrame;

    fn has_session(&self) -> bool {
        self.running
    }

    fn start_session(
        &mut self,
        _source: &AndroidSourceSpec,
        _headers: &[(String, String)],
        _kind: Kind,
        muted: bool,
        volume: f32,
    ) -> Result<(), String> {
        if let Some(err) = self.start_error.clone() {
            return Err(err);
        }
        self.running = true;
        self.muted = muted;
        self.volume = volume;
        Ok(())
    }

    fn stop_session(&mut self) {
        if self.running {
            self.running = false;
            self.stops += 1;
        }
    }

    fn item(&self) -> Item {
        self.item.clone().unwrap_or(Item::Loading)
    }

    fn meta(&self) -> Option<Meta> {
        self.meta
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume;
    }

    fn seek_to(&mut self, at: f64, exact: bool, _rate: f32) {
        self.seeks.push((at, exact));
    }

    fn set_rate(&mut self, rate: f32) {
        self.rate = rate;
        self.rate_calls.push(rate);
        self.audio_focus = AndroidAudioFocusState::Active;
    }

    fn restart(&mut self, rate: f32) {
        self.restarts.push(rate);
        self.audio_focus = AndroidAudioFocusState::Active;
    }

    fn current_time(&self) -> f64 {
        self.current_time
    }

    fn seeking(&self) -> bool {
        self.seeking
    }

    fn ended(&self) -> bool {
        self.ended
    }

    fn audio_focus(&self) -> AndroidAudioFocusState {
        self.audio_focus
    }

    fn take_frame(&mut self) -> Option<Result<(ByteFrame, Orient, f64), String>> {
        self.next_frame.take()
    }

    fn push_frame(&mut self, _frame: ByteFrame, orient: Orient, frame_id: u64) -> Result<(), String> {
        self.pushed.push((frame_id, orient));
        Ok(())
    }
}

#[test]
fn run_android_turn_drives_video_lifecycle_rotation_seek_loop_and_error_teardown() {
    let mut ctl = Control::default();
    let src = MediaSource::Url("content://media/external/video/media/99".into());
    let now = rune_core::time::now();
    let mut host = MockAndroidHost { volume: 1.0, ..MockAndroidHost::default() };

    // Loading phase starts session and schedules load-patience deadline.
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now, true));
    assert!(host.running);
    assert_eq!(ctl.state(), PlayerState::Loading);
    assert_eq!(next_due(&ctl, now), Some(now + LOAD_PATIENCE));

    // Ready with 90-degree rotated 1920x1080 portrait clip -> upright natural_size is 1080x1920.
    let ready_status = AndroidSessionStatus {
        ready: true,
        duration_us: 4_000_000,
        width: 1920,
        height: 1080,
        rotation_degrees: 90,
        fps: 30.0,
        has_audio: true,
        ..AndroidSessionStatus::default()
    };
    let meta = meta_from_status(&ready_status, Kind::Video).unwrap();
    assert_eq!(meta.size, Some((1080, 1920)));
    assert!(meta.sound);

    host.item = Some(Item::Ready);
    host.meta = Some(meta);

    // Deliver a decoded YUV_420_888 frame rotated 90 degrees.
    let decoded = AndroidDecodedFrame {
        width: 2,
        height: 2,
        rotation_degrees: 90,
        pts_us: 500_000,
        color: ColorInfo::default(),
        full_range: false,
        pixels: AndroidFramePixels::Yuv420 {
            y: vec![16, 235, 16, 235],
            y_row_stride: 2,
            u: vec![128],
            u_row_stride: 1,
            u_pixel_stride: 1,
            v: vec![128],
            v_row_stride: 1,
            v_pixel_stride: 1,
        },
    };
    host.next_frame = Some(decode_frame_to_byte_frame(decoded));

    step(&mut ctl, Event::Play);
    ctl.muted = false;
    ctl.volume = 0.75;
    ctl.looping = true;
    host.current_time = 0.5;

    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(16), true));
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert_eq!(ctl.size, Some((1080, 1920)));
    assert!(!host.muted);
    assert!((host.volume - 0.75).abs() < 1e-6);
    assert_eq!(host.rate, 1.0);
    assert_eq!(host.pushed.len(), 1);
    assert_eq!(host.pushed[0].1, Orient::ROTATE_90_CW);
    assert_eq!(ctl.presented, Some(0.5));

    // Exact seek dispatches to host and settles once the sought frame lands.
    step(&mut ctl, Event::Seek { to: 2.0, exact: true });
    host.current_time = 2.0;
    host.next_frame = Some(decode_frame_to_byte_frame(AndroidDecodedFrame {
        width: 2,
        height: 2,
        rotation_degrees: 90,
        pts_us: 2_000_000,
        color: ColorInfo::default(),
        full_range: false,
        pixels: AndroidFramePixels::Rgba8 {
            data: vec![255; 16],
            row_stride: 8,
        },
    }));
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(32), true));
    assert_eq!(host.seeks, vec![(2.0, true)]);
    assert_eq!(ctl.presented, Some(2.0));

    // Looping end-of-stream triggers restart instead of staying ended.
    host.ended = true;
    host.current_time = 4.0;
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(48), true));
    assert_eq!(host.restarts, vec![1.0]);

    // Codec failure tears down session deterministically.
    host.item = Some(Item::Failed("MediaCodec decoder error".into()));
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(64), true));
    assert!(!host.running);
    assert_eq!(host.stops, 1);
    assert!(matches!(ctl.state(), PlayerState::Failed(_)));
    assert_eq!(next_due(&ctl, now + Duration::from_millis(64)), None);
}

fn scalar_android_yuv_rgb(y_raw: u8, u_raw: u8, v_raw: u8, full: bool, matrix: Matrix) -> [u8; 3] {
    let (kr, kb) = match matrix {
        Matrix::Bt601 => (0.299_f32, 0.114_f32),
        Matrix::Bt709 => (0.2126_f32, 0.0722_f32),
        Matrix::Bt2020 => (0.2627_f32, 0.0593_f32),
    };
    let kg = 1.0 - kr - kb;
    let r_v = 2.0 * (1.0 - kr);
    let b_u = 2.0 * (1.0 - kb);
    let g_u = -2.0 * kb * (1.0 - kb) / kg;
    let g_v = -2.0 * kr * (1.0 - kr) / kg;
    let (yf, uf, vf) = (f32::from(y_raw), f32::from(u_raw) - 128.0, f32::from(v_raw) - 128.0);
    let (y, cb, cr) = if full {
        (yf / 255.0, uf / 255.0, vf / 255.0)
    } else {
        ((yf - 16.0) / 219.0, uf / 224.0, vf / 224.0)
    };
    let r = (y + r_v * cr).clamp(0.0, 1.0);
    let g = (y + g_u * cb + g_v * cr).clamp(0.0, 1.0);
    let b = (y + b_u * cb).clamp(0.0, 1.0);
    [(r * 255.0).round() as u8, (g * 255.0).round() as u8, (b * 255.0).round() as u8]
}

#[test]
fn convert_yuv420_888_odd_and_batch_boundary_dims_match_scalar() {
    for (w, h) in [(1u32, 1u32), (3, 5), (63, 1), (64, 1), (65, 3)] {
        let (wu, hu) = (w as usize, h as usize);
        let (uv_w, uv_h) = (wu.div_ceil(2), hu.div_ceil(2));
        let y_stride = wu + 3;
        let y_buf = build_strided_plane(wu, hu, y_stride, 1, |x, r| ((x * 23 + r * 37) % 256) as u8);
        for (u_ps, v_ps) in [(1usize, 1usize), (2, 2), (2, 3)] {
            let u_stride = (uv_w - 1) * u_ps + 1 + 2;
            let v_stride = (uv_w - 1) * v_ps + 1 + 3;
            let u_buf =
                build_strided_plane(uv_w, uv_h, u_stride, u_ps, |x, r| ((x * 41 + r * 19 + 11) % 256) as u8);
            let v_buf =
                build_strided_plane(uv_w, uv_h, v_stride, v_ps, |x, r| ((x * 53 + r * 13 + 29) % 256) as u8);
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
                for full_range in [false, true] {
                    let planes = Yuv420Planes {
                        width: w,
                        height: h,
                        y: &y_buf,
                        y_row_stride: y_stride,
                        u: &u_buf,
                        u_row_stride: u_stride,
                        u_pixel_stride: u_ps,
                        v: &v_buf,
                        v_row_stride: v_stride,
                        v_pixel_stride: v_ps,
                        full_range,
                        matrix,
                    };
                    let rgba = match yuv420_888_to_rgba8(&planes) {
                        Ok(buf) => buf,
                        Err(err) => panic!("RGBA {w}x{h} failed: {err}"),
                    };
                    let color = ColorInfo { matrix, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb };
                    let bgra = match yuv420_888_to_bgra_frame(&planes, color) {
                        Ok(frame) => frame,
                        Err(err) => panic!("BGRA {w}x{h} failed: {err}"),
                    };
                    assert_eq!(bgra.format, Format::Bgra);
                    assert_eq!((bgra.width, bgra.height), (w, h));
                    assert!(bgra.planes[1].is_empty());
                    let mut want_rgba = Vec::with_capacity(wu * hu * 4);
                    let mut want_bgra = Vec::with_capacity(wu * hu * 4);
                    for row in 0..hu {
                        for col in 0..wu {
                            let yv = y_buf[row * y_stride + col];
                            let uv = u_buf[(row / 2) * u_stride + (col / 2) * u_ps];
                            let vv = v_buf[(row / 2) * v_stride + (col / 2) * v_ps];
                            let [r, g, b] = scalar_android_yuv_rgb(yv, uv, vv, full_range, matrix);
                            want_rgba.extend_from_slice(&[r, g, b, 255]);
                            want_bgra.extend_from_slice(&[b, g, r, 255]);
                        }
                    }
                    assert_eq!(rgba, want_rgba);
                    assert_eq!(bgra.planes[0], want_bgra);
                }
            }
        }
    }
}

#[test]
fn rgba8_to_bgra_frame_odd_and_batch_boundary_dims_swizzle_exact() {
    for (w, h) in [(1u32, 1u32), (3, 5), (63, 1), (64, 1), (65, 2)] {
        let (wu, hu) = (w as usize, h as usize);
        let row_bytes = wu * 4;
        let row_stride = row_bytes + 3;
        let mut rgba = vec![0xCCu8; (hu - 1) * row_stride + row_bytes];
        let mut want = Vec::with_capacity(row_bytes * hu);
        for row in 0..hu {
            for col in 0..wu {
                let r = ((row * 29 + col * 7 + 5) % 256) as u8;
                let g = ((row * 17 + col * 11 + 9) % 256) as u8;
                let b = ((row * 13 + col * 19 + 3) % 256) as u8;
                let a = ((row * 31 + col * 5 + 15) % 256) as u8;
                let idx = row * row_stride + col * 4;
                rgba[idx..idx + 4].copy_from_slice(&[r, g, b, a]);
                want.extend_from_slice(&[b, g, r, a]);
            }
        }
        let frame = match rgba8_to_bgra_frame(w, h, &rgba, row_stride, ColorInfo::default()) {
            Ok(frame) => frame,
            Err(err) => panic!("rgba8_to_bgra_frame {w}x{h} failed: {err}"),
        };
        assert_eq!(frame.format, Format::Bgra);
        assert_eq!((frame.width, frame.height), (w, h));
        assert_eq!(frame.planes[0], want);
        assert!(frame.planes[1].is_empty());
    }
}

fn start_playing(kind: Kind) -> (Control, MockAndroidHost, MediaSource, rune_core::time::Instant) {
    let mut ctl = Control { kind, muted: false, ..Control::default() };
    let src = MediaSource::Url("https://example.com/clip.m4a".into());
    let now = rune_core::time::now();
    let status = AndroidSessionStatus {
        ready: true,
        duration_us: 60_000_000,
        width: if kind == Kind::Video { 640 } else { 0 },
        height: if kind == Kind::Video { 360 } else { 0 },
        has_audio: true,
        ..AndroidSessionStatus::default()
    };
    let mut host = MockAndroidHost {
        item: Some(Item::Ready),
        meta: Some(meta_from_status(&status, kind).unwrap()),
        ..MockAndroidHost::default()
    };
    step(&mut ctl, Event::Play);
    run_android_turn(&mut ctl, &src, &[], &mut host, now, kind == Kind::Video);
    assert_eq!((ctl.state(), ctl.playing(), host.rate), (PlayerState::Playing, true, 1.0));
    host.rate_calls.clear();
    (ctl, host, src, now + Duration::from_millis(16))
}

#[test]
fn audio_focus_status_flags_decode_all_states_and_preserve_default() {
    assert_eq!(AndroidSessionStatus::default().audio_focus, AndroidAudioFocusState::Active);
    assert_eq!(AndroidAudioFocusState::from_status_flags(0b1_1111), AndroidAudioFocusState::Active);
    assert_eq!(
        AndroidAudioFocusState::from_status_flags((1 << STATUS_FOCUS_SHIFT) | 0b0_1001),
        AndroidAudioFocusState::PausedPermanent
    );
    assert_eq!(
        AndroidAudioFocusState::from_status_flags((2 << STATUS_FOCUS_SHIFT) | 0b0_1001),
        AndroidAudioFocusState::PausedTransient
    );
    assert_eq!(
        AndroidAudioFocusState::from_status_flags((3 << STATUS_FOCUS_SHIFT) | 0b0_1001),
        AndroidAudioFocusState::Resumed
    );
}

#[test]
fn permanent_audio_focus_loss_pauses_control_and_play_recovers() {
    for kind in [Kind::Audio, Kind::Video] {
        let (mut ctl, mut host, src, now) = start_playing(kind);
        let gen_before = ctl.generation;

        // Native focusListener handles AUDIOFOCUS_LOSS: pauses native playback and notifies Rust.
        host.rate = 0.0;
        host.current_time = 12.5;
        host.audio_focus = AndroidAudioFocusState::PausedPermanent;
        assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now, kind == Kind::Video));
        assert_eq!(ctl.state(), PlayerState::Ready);
        assert!(!ctl.playing());
        assert_eq!(ctl.time, 12.5);
        assert!(ctl.generation > gen_before);
        assert!(host.rate_calls.is_empty());

        // Repeated idle turns do not double-bump generation or send spurious set_rate calls.
        let gen_paused = ctl.generation;
        assert!(!run_android_turn(
            &mut ctl,
            &src,
            &[],
            &mut host,
            now + Duration::from_millis(16),
            kind == Kind::Video,
        ));
        assert_eq!(ctl.generation, gen_paused);
        assert!(host.rate_calls.is_empty());

        // App calling play() re-issues SetRate(1.0) so Kotlin re-requests focus and resumes.
        step(&mut ctl, Event::Play);
        assert!(run_android_turn(
            &mut ctl,
            &src,
            &[],
            &mut host,
            now + Duration::from_millis(32),
            kind == Kind::Video,
        ));
        assert_eq!(ctl.state(), PlayerState::Playing);
        assert!(ctl.playing());
        assert_eq!(host.rate, 1.0);
        assert_eq!(host.rate_calls, vec![1.0]);
        assert_eq!(host.audio_focus, AndroidAudioFocusState::Active);
    }
}

#[test]
fn transient_audio_focus_loss_auto_resumes_on_gain_and_respects_explicit_controls() {
    // 1. Transient loss pauses Control; AUDIOFOCUS_GAIN resumes at the clip's current rate.
    let (mut ctl, mut host, src, now) = start_playing(Kind::Audio);
    host.rate = 0.0;
    host.current_time = 8.0;
    host.audio_focus = AndroidAudioFocusState::PausedTransient;
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now, false));
    assert_eq!(ctl.state(), PlayerState::Ready);
    assert!(!ctl.playing());
    assert!(ctl.focus_interrupted);

    // Rate edited while paused during the interruption is applied when focus returns.
    step(&mut ctl, Event::Rate(1.5));
    let gen_paused = ctl.generation;
    host.rate = 1.0;
    host.audio_focus = AndroidAudioFocusState::Resumed;
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(16), false));
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert!(ctl.playing());
    assert!(!ctl.focus_interrupted);
    assert!(ctl.generation > gen_paused);
    assert_eq!(host.rate, 1.5);
    assert_eq!(host.rate_calls, vec![1.5]);
    assert_eq!(host.audio_focus, AndroidAudioFocusState::Active);

    // 2. Explicit play() during a transient interruption recovers immediately without clobber.
    host.rate_calls.clear();
    host.rate = 0.0;
    host.audio_focus = AndroidAudioFocusState::PausedTransient;
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(32), false));
    assert_eq!(ctl.state(), PlayerState::Ready);
    step(&mut ctl, Event::Play);
    assert!(run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(48), false));
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert_eq!(host.rate, 1.5);
    assert_eq!(host.rate_calls, vec![1.5]);

    // 3. Explicit pause() during a transient interruption cancels auto-resume via set_rate(0.0).
    host.rate_calls.clear();
    host.rate = 0.0;
    host.audio_focus = AndroidAudioFocusState::PausedTransient;
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(64), false));
    assert!(ctl.focus_interrupted);
    step(&mut ctl, Event::Pause);
    assert!(!ctl.focus_interrupted);
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(80), false));
    assert_eq!(ctl.state(), PlayerState::Ready);
    assert_eq!(host.rate_calls, vec![0.0]);
    assert_eq!(host.audio_focus, AndroidAudioFocusState::Active);

    // 4. Even if AUDIOFOCUS_GAIN raced with explicit pause(), explicit pause wins.
    host.rate_calls.clear();
    host.rate = 1.5;
    host.audio_focus = AndroidAudioFocusState::Resumed;
    assert!(!run_android_turn(&mut ctl, &src, &[], &mut host, now + Duration::from_millis(96), false));
    assert_eq!(ctl.state(), PlayerState::Ready);
    assert!(!ctl.playing());
    assert_eq!(host.rate, 0.0);
    assert_eq!(host.rate_calls, vec![0.0]);
}
