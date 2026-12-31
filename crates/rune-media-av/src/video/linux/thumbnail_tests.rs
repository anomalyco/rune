//! Unit and (on Linux with GStreamer installed) fixture tests for Linux video thumbnails.

use super::diagnostics::format_gst_error_with_missing;
use super::state::{format_missing_element_error, format_missing_library_error};
use super::thumbnail::{
    DecodeAttempt, NO_FRAME, clamp_thumbnail_target, convert_thumbnail_frame,
    decode_with_eos_fallback, effective_video_duration, eos_fallback_times,
    is_missing_gstreamer_error, thumbnail_target_size,
};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Transfer};

#[test]
fn effective_video_duration_prefers_shorter_finite_stream() {
    assert_eq!(effective_video_duration(3.0, 1.0), 1.0);
    assert_eq!(effective_video_duration(1.0, 3.0), 1.0);
    assert_eq!(effective_video_duration(3.0, f64::INFINITY), 3.0);
    assert_eq!(effective_video_duration(f64::INFINITY, 2.5), 2.5);
    assert_eq!(effective_video_duration(0.0, 2.5), 2.5);
    assert_eq!(effective_video_duration(2.5, -1.0), 2.5);
    assert_eq!(effective_video_duration(2.5, f64::NAN), 2.5);
    assert_eq!(effective_video_duration(f64::INFINITY, f64::INFINITY), f64::INFINITY);
}

#[test]
fn clamp_thumbnail_target_handles_bounds_and_unknown_duration() {
    assert_eq!(clamp_thumbnail_target(-5.0, 1.0), 0.0);
    assert_eq!(clamp_thumbnail_target(f64::NAN, 1.0), 0.0);
    assert_eq!(clamp_thumbnail_target(0.5, 1.0), 0.5);
    assert_eq!(clamp_thumbnail_target(10.0, 1.0), 1.0);
    assert_eq!(clamp_thumbnail_target(10.0, f64::INFINITY), 10.0);
    assert_eq!(clamp_thumbnail_target(10.0, 0.0), 10.0);
    assert_eq!(clamp_thumbnail_target(10.0, f64::NAN), 10.0);
}

#[test]
fn eos_fallback_times_steps_back_and_deduplicates_zero() {
    assert_eq!(eos_fallback_times(1.0, 1.0, 0.25), [Some(0.75), Some(0.0)]);
    // Video shorter than audio: target is earlier than `duration - frame_step`, so skip straight to 0.0.
    assert_eq!(eos_fallback_times(2.4, 3.0, 0.04), [None, Some(0.0)]);
    // Single-frame clip where `duration - frame_step` clamps to 0.0 does not retry 0.0 twice.
    assert_eq!(eos_fallback_times(0.1, 0.1, 0.25), [Some(0.0), None]);
    // Already at 0.0: nothing earlier to try.
    assert_eq!(eos_fallback_times(0.0, 1.0, 0.25), [None, None]);
    // Unknown duration still allows scanning from 0.0 when target > 0.0.
    assert_eq!(eos_fallback_times(2.0, f64::INFINITY, 0.25), [None, Some(0.0)]);
    // Non-positive or NaN frame step falls back to DEFAULT_FRAME (1/30 s).
    let [first, second] = eos_fallback_times(1.0, 1.0, f64::NAN);
    assert!((first.unwrap() - (1.0 - 1.0 / 30.0)).abs() < 1e-12);
    assert_eq!(second, Some(0.0));
}

#[test]
fn decode_with_eos_fallback_retries_only_no_frame_and_marks_poison_on_real_error() {
    // NO_FRAME at 1.0 falls back to 0.75 and succeeds without poisoning.
    let mut calls = Vec::new();
    let mut poisoned = false;
    let res = decode_with_eos_fallback(1.0, 1.0, 0.25, &mut poisoned, |attempt| {
        calls.push(attempt);
        match attempt {
            DecodeAttempt::Primary(_) => Err(NO_FRAME.to_owned()),
            DecodeAttempt::Fallback { seek_to, .. } if (seek_to - 0.75).abs() < 1e-9 => Ok("last"),
            _ => Err(NO_FRAME.to_owned()),
        }
    });
    assert_eq!(res, Ok("last"));
    assert!(!poisoned);
    assert_eq!(
        calls,
        vec![
            DecodeAttempt::Primary(1.0),
            DecodeAttempt::Fallback { seek_to: 0.75, max_time: 1.0 },
        ]
    );

    // Exhausting all NO_FRAME fallbacks stays NO_FRAME and does not poison the pipeline.
    calls.clear();
    let res: Result<&str, String> =
        decode_with_eos_fallback(1.0, 1.0, 0.25, &mut poisoned, |attempt| {
            calls.push(attempt);
            Err(NO_FRAME.to_owned())
        });
    assert_eq!(res.as_deref().map_err(String::as_str), Err(NO_FRAME));
    assert!(!poisoned);
    assert_eq!(calls.len(), 3);

    // A bus/seek error does not substitute another timestamp and marks the pipeline poisoned.
    calls.clear();
    let res: Result<&str, String> =
        decode_with_eos_fallback(1.0, 1.0, 0.25, &mut poisoned, |attempt| {
            calls.push(attempt);
            Err("Internal data stream error.".to_owned())
        });
    assert_eq!(res.as_deref().map_err(String::as_str), Err("Internal data stream error."));
    assert!(poisoned);
    assert_eq!(calls, vec![DecodeAttempt::Primary(1.0)]);

    // A bus error encountered during a fallback also stops immediately and poisons.
    calls.clear();
    poisoned = false;
    let res: Result<&str, String> =
        decode_with_eos_fallback(1.0, 1.0, 0.25, &mut poisoned, |attempt| {
            calls.push(attempt);
            match attempt {
                DecodeAttempt::Primary(_) => Err(NO_FRAME.to_owned()),
                DecodeAttempt::Fallback { .. } => Err("GStreamer seek failed".to_owned()),
            }
        });
    assert_eq!(res.as_deref().map_err(String::as_str), Err("GStreamer seek failed"));
    assert!(poisoned);
    assert_eq!(calls.len(), 2);
}

#[test]
fn thumbnail_target_size_preserves_aspect_without_upscaling() {
    assert_eq!(thumbnail_target_size([64, 36], (64, 36), 320), (64, 36));
    assert_eq!(thumbnail_target_size([64, 36], (64, 36), 32), (32, 18));
    assert_eq!(thumbnail_target_size([32, 64], (32, 64), 32), (16, 32));
    // Decoded frame smaller than natural keeps aspect ratio instead of clamping one axis.
    assert_eq!(thumbnail_target_size([100, 100], (400, 200), 320), (100, 50));
}

#[test]
fn convert_thumbnail_frame_handles_nv12_bgra_downscale_and_empty() {
    let srgb = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    let empty = ByteFrame {
        width: 0,
        height: 4,
        format: Format::Bgra,
        color: srgb,
        planes: [Vec::new(), Vec::new()],
    };
    assert!(convert_thumbnail_frame(&empty, 0.0, (4, 4), 320).is_err());

    // 4x2 solid green BGRA frame, downscaled to max_size = 2 -> 2x1.
    let bgra = ByteFrame {
        width: 4,
        height: 2,
        format: Format::Bgra,
        color: srgb,
        planes: [[0u8, 255, 0, 255].repeat(8), Vec::new()],
    };
    let small = convert_thumbnail_frame(&bgra, 0.25, (4, 2), 2).expect("downscale bgra");
    assert_eq!((small.width, small.height), (2, 1));
    assert_eq!(small.rgba, [0u8, 255, 0, 255].repeat(2));
    assert_eq!(small.gamut, ColorGamut::Srgb);
    assert_eq!(small.actual_time, 0.25);

    // 2x2 neutral NV12 frame tagged DisplayP3 is converted to sRGB and never upscaled.
    let p3 = ColorInfo {
        matrix: Matrix::Bt709,
        transfer: Transfer::Srgb,
        gamut: ColorGamut::DisplayP3,
    };
    let nv12_frame = ByteFrame {
        width: 2,
        height: 2,
        format: Format::Nv12Full,
        color: p3,
        planes: [vec![128u8; 4], vec![128u8, 128u8]],
    };
    let out = convert_thumbnail_frame(&nv12_frame, -1.0, (2, 2), 320).expect("convert nv12");
    assert_eq!((out.width, out.height), (2, 2));
    assert_eq!(out.gamut, ColorGamut::Srgb);
    assert_eq!(out.actual_time, 0.0);
    assert_eq!(out.rgba.len(), 16);
    assert_eq!(out.rgba[3], 255);
}

#[test]
fn is_missing_gstreamer_error_matches_runtime_and_plugin_diagnostics() {
    assert!(is_missing_gstreamer_error(&format_missing_library_error("libgstreamer-1.0.so.0", "")));
    assert!(is_missing_gstreamer_error(&format_missing_element_error("playbin")));
    assert!(is_missing_gstreamer_error(&format_gst_error_with_missing(
        "Your GStreamer installation is missing a plug-in.",
        None,
        &[],
    )));
    assert!(is_missing_gstreamer_error(&format_gst_error_with_missing(
        "decode failed",
        None,
        &["H.264 decoder".to_owned()],
    )));
    assert!(!is_missing_gstreamer_error(NO_FRAME));
    assert!(!is_missing_gstreamer_error("GStreamer seek failed"));
}

#[cfg(target_os = "linux")]
mod live_fixtures {
    use super::is_missing_gstreamer_error;
    use crate::video::linux::abi::gst_api;
    use crate::video::linux::ffi::GstElementRef;
    use crate::video::{ThumbnailPrecision, Thumbnails};

    fn fixture_path(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures").join(name)
    }

    fn skip_if_missing_gstreamer(strip: &Thumbnails) -> bool {
        strip
            .frames()
            .iter()
            .any(|f| f.error().is_some_and(is_missing_gstreamer_error))
    }

    #[test]
    fn linux_thumbnails_rgbw_exact_downscale_keyframe_and_clamping() {
        let path = fixture_path("rgbw.mp4");
        let strip = Thumbnails::request(path.as_path())
            .times([0.0, 0.25, 0.5, 0.75])
            .max_size(320)
            .precision(ThumbnailPrecision::Exact)
            .start();
        strip.wait();
        assert!(strip.is_done());
        assert_eq!(strip.completed(), 4);
        if skip_if_missing_gstreamer(&strip) {
            return;
        }

        let expected_times = [0.0, 0.25, 0.5, 0.75];
        let mut natural = (0u32, 0u32);
        for (i, &want_t) in expected_times.iter().enumerate() {
            let frame = strip.frame(i).unwrap();
            assert!(frame.is_ready(), "frame {i} failed: {:?}", frame.error());
            let (w, h) = frame.size().unwrap();
            assert!(w > 0 && h > 0 && w.max(h) < 320, "never upscaled to 320: {w}x{h}");
            natural = (w, h);
            let actual = frame.actual_time().unwrap();
            assert!((actual - want_t).abs() < 0.05, "frame {i}: actual={actual} want={want_t}");
            let center = frame
                .pixels()
                .with_rgba(|rw, rh, rgba| {
                    let idx = ((rh / 2) * rw + (rw / 2)) as usize * 4;
                    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
                })
                .unwrap();
            assert_eq!(center[3], 255);
            match i {
                0 => assert!(center[0] > 200 && center[1] < 50 && center[2] < 50, "red: {center:?}"),
                1 => assert!(center[0] < 50 && center[1] > 200 && center[2] < 50, "green: {center:?}"),
                2 => assert!(center[0] < 50 && center[1] < 50 && center[2] > 200, "blue: {center:?}"),
                3 => assert!(center[0] > 200 && center[1] > 200 && center[2] > 200, "white: {center:?}"),
                _ => unreachable!(),
            }
        }

        let small = Thumbnails::request(path.as_path()).at(0.25).max_size(32).start();
        small.wait();
        let f = small.frame(0).unwrap();
        assert!(f.is_ready(), "{:?}", f.error());
        let (sw, sh) = f.size().unwrap();
        assert_eq!(sw.max(sh), 32, "natural={natural:?} got={sw}x{sh}");

        let kf = Thumbnails::request(path.as_path())
            .times([0.0, 0.5, 10.0])
            .precision(ThumbnailPrecision::NearestKeyframe)
            .start();
        kf.wait();
        for (i, frame) in kf.frames().iter().enumerate() {
            assert!(frame.is_ready(), "keyframe {i} failed: {:?}", frame.error());
            assert_eq!(frame.size(), Some(natural));
            assert!(frame.actual_time().unwrap() <= frame.requested_time() + 0.05);
        }

        let clamped = Thumbnails::request(path.as_path()).times([-5.0, 10.0]).start();
        clamped.wait();
        let first = clamped.frame(0).unwrap();
        assert!(first.is_ready(), "{:?}", first.error());
        assert!(first.actual_time().unwrap().abs() < 0.05);
        let last = clamped.frame(1).unwrap();
        assert!(last.is_ready(), "{:?}", last.error());
        assert!((last.actual_time().unwrap() - 0.75).abs() < 0.05, "{:?}", last.actual_time());
    }

    #[test]
    fn linux_thumbnails_quadrants_rot90_upright_when_videoflip_installed() {
        let path = fixture_path("quadrants-rot90.mp4");
        let strip = Thumbnails::request(path.as_path()).at(0.125).max_size(320).start();
        strip.wait();
        if skip_if_missing_gstreamer(&strip) {
            return;
        }
        let frame = strip.frame(0).unwrap();
        assert!(frame.is_ready(), "{:?}", frame.error());
        let has_videoflip =
            gst_api().is_ok_and(|api| GstElementRef::factory_exists(api, c"videoflip"));
        if !has_videoflip {
            return;
        }
        assert_eq!(frame.size(), Some((32, 64)), "portrait upright dimensions after rotate=90");
        let quadrants = frame
            .pixels()
            .with_rgba(|w, h, rgba| {
                assert_eq!((w, h), (32, 64));
                [(0u32, 0u32), (1, 0), (0, 1), (1, 1)].map(|(qx, qy)| {
                    let x = qx * 16 + 8;
                    let y = qy * 32 + 16;
                    let idx = (y * w + x) as usize * 4;
                    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
                })
            })
            .unwrap();
        for i in 0..4 {
            assert_eq!(quadrants[i][3], 255);
            for j in (i + 1)..4 {
                let diff = (0..3).map(|c| quadrants[i][c].abs_diff(quadrants[j][c])).max().unwrap();
                assert!(diff > 50, "quadrants {i} and {j} should be distinct: {quadrants:?}");
            }
        }
    }

    #[test]
    fn linux_thumbnails_audio_only_and_missing_fail_cleanly() {
        for name in ["silence.m4a", "silence.wav"] {
            let strip = Thumbnails::request(fixture_path(name)).times([0.0, 0.5]).start();
            strip.wait();
            assert!(strip.is_done());
            assert_eq!(strip.completed(), 2);
            for f in strip.frames() {
                assert!(!f.is_ready(), "{name} should not produce a video thumbnail");
                assert!(f.error().is_some(), "{name} should report an error");
                assert_eq!(f.size(), None);
                assert_eq!(f.pixels().size(), (0, 0));
            }
        }
        let missing = Thumbnails::request(fixture_path("does-not-exist.mp4")).at(0.0).start();
        missing.wait();
        let f = missing.frame(0).unwrap();
        assert!(!f.is_ready());
        assert!(f.error().is_some());
        assert_eq!(f.pixels().size(), (0, 0));
    }
}
