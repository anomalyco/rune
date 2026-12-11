use crate::native_surface::Orient;
use crate::video::{Clock, Video};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn fixture(name: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rune/tests/fixtures")
        .join(name)
}

#[test]
fn sequential_reader_scales_to_drawn_size_and_grows_only_on_expansion() {
    let v = Video::file(fixture("rgbw.mp4"));
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));

    // Draw at half natural size (32x18 vs 64x36): first frame decodes at 32x18.
    let p0 = v
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((32, 18)))
        .unwrap();
    assert_eq!(v.natural_size(), Some((64, 36)));
    let f0 = v.surface().latest().expect("frame 0 pushed");
    assert_eq!(f0.size, [32, 18], "must decode capped at drawn size");
    assert!(p0.decode > Duration::ZERO, "initial open+decode reports timing");

    // Cached same frame does zero decode work.
    let p0_cached = v
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((32, 18)))
        .unwrap();
    assert_eq!(p0_cached.decode, Duration::ZERO);

    // Advance while shrinking to 16x9: grow-only cap keeps 32x18 without reconfiguring.
    v.play();
    v.surface().pull_video(Clock::Virtual(0.0), &wake, Some((16, 9)));
    v.surface().pull_video(Clock::Virtual(0.3), &wake, Some((16, 9)));
    let f1 = v.surface().latest().expect("frame 1 pushed");
    assert_eq!(f1.size, [32, 18], "shrinking must keep existing decode bounds");

    // Grow to 64x36: next new frame index reconfigures to 64x36.
    v.surface().pull_video(Clock::Virtual(0.6), &wake, Some((64, 36)));
    let f2 = v.surface().latest().expect("frame 2 pushed");
    assert_eq!(f2.size, [64, 36], "growing must reconfigure from next new frame index");
}

#[test]
fn sequential_play_and_direct_seek_land_on_same_exact_pts_across_loops_and_rates() {
    let v = Video::file(fixture("rgbw.mp4"));
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));
    v.play();

    // Sequential play across all 4 frames (0.0, 0.25, 0.50, 0.75).
    let mut seq_pts = Vec::new();
    for &t in &[0.0, 0.3, 0.6, 0.9] {
        v.surface().pull_video(Clock::Virtual(t), &wake, Some((64, 36)));
        seq_pts.push(v.presented_time().expect("presented PTS"));
    }
    for (got, want) in seq_pts.iter().zip([0.0, 0.25, 0.50, 0.75]) {
        assert!((got - want).abs() < 1e-2, "sequential play PTS: got {got}, want {want}");
    }

    // Direct backward seek and 2x looped wrap land on exact frames.
    v.pause();
    for &(seek_t, want) in &[(0.3, 0.25), (0.9, 0.75), (0.0, 0.0), (0.6, 0.50)] {
        v.seek(seek_t);
        v.surface().pull_video(Clock::Virtual(2.0), &wake, Some((64, 36)));
        let got = v.presented_time().expect("seek PTS");
        assert!((got - want).abs() < 1e-2, "seek({seek_t}): got {got}, want {want}");
    }

    v.set_looping(true);
    v.set_rate(2.0);
    v.play();
    v.surface().pull_video(Clock::Virtual(3.0), &wake, Some((64, 36)));
    v.surface().pull_video(Clock::Virtual(3.4), &wake, Some((64, 36)));
    // 0.6 + 2.0 * 0.4 = 1.4 -> wraps modulo 1.0 to 0.4 (frame 1, PTS 0.25).
    let looped = v.presented_time().expect("looped PTS");
    assert!((looped - 0.25).abs() < 1e-2, "looped 2x PTS: got {looped}, want 0.25");
}

#[test]
fn rotated_clip_virtual_reader_preserves_orient_and_drawn_scale() {
    use crate::video::{MediaSource, VirtualFrameRequest, VirtualPicture, nv12};

    let path = fixture("quadrants-rot90.mp4");
    let v = Video::file(path.clone());
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));
    v.surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((16, 32)));
    let frame = v.surface().latest().expect("rotated frame");
    // `quadrants-rot90.mp4` carries a 90° CCW (`[0, -1, 1, 0]`) tkhd display matrix.
    assert_eq!(frame.orient, Orient::ROTATE_270_CW);
    assert_eq!(frame.size, [32, 16]);
    assert_eq!(frame.orient.upright(frame.size), [16, 32]);

    // Verify rotated pixel parity against `AVAssetImageGenerator` (`appliesPreferredTrackTransform = YES`)
    // at both full upright size (32x64) and half drawn size (16x32).
    let source = MediaSource::File(path);
    for &(scale, uw, uh, max_opt) in &[(1u32, 32u32, 64u32, None), (2u32, 16u32, 32u32, Some(32.0))] {
        let reader_asset = super::asset::asset(&source, &[]).expect("open rotated reader asset");
        let mut reader =
            super::VirtualReader::new(reader_asset, &source).expect("create rotated virtual reader");
        let gen_asset = super::asset::asset(&source, &[]).expect("open rotated generator asset");
        let expected_orient = super::asset::orient(&gen_asset);
        assert_eq!(expected_orient, Orient::ROTATE_270_CW);
        let image_gen = super::asset::generator(&gen_asset, max_opt);

        let at = 0.125;
        let req = VirtualFrameRequest {
            at,
            frame_step: 0.25,
            drawn_px: Some((uw, uh)),
        };
        let (pic, reader_pts) = reader.decode(req).expect("rotated reader decode");
        assert!(
            reader.uses_sequential(),
            "scale 1/{scale}: expected sequential AVAssetReader path, not image generator fallback"
        );
        let (gen_frame, gen_pts) =
            super::asset::image(&image_gen, at).expect("rotated generator decode");
        assert!(
            (reader_pts - gen_pts).abs() < 1e-2,
            "scale 1/{scale}: reader_pts={reader_pts}, gen_pts={gen_pts}"
        );
        let (reader_frame, got_orient) = match pic {
            VirtualPicture::Bytes { frame, orient } => (frame, orient),
            VirtualPicture::PixelBuffer { buffer, orient } => (
                super::copy_bgra_bytes(buffer.cv_pixel_buffer())
                    .expect("copy_bgra_bytes")
                    .into_byte_frame(),
                orient,
            ),
        };
        assert_eq!(got_orient, expected_orient);
        let (rw, rh, got_rgba) =
            nv12::byte_frame_to_rgba(&reader_frame, got_orient).expect("orient reader frame");
        let (gw, gh, want_rgba) =
            nv12::byte_frame_to_rgba(&gen_frame, Orient::UP).expect("convert generator frame");
        assert_eq!((rw, rh), (uw, uh));
        assert_eq!((gw, gh), (uw, uh));

        // Sample inside each quadrant, clear of downscale/chroma edges between quadrants, and verify
        // all four quadrants are distinct so a wrong rotation or transpose cannot pass.
        let mut quadrants = Vec::with_capacity(4);
        for (qx, qy) in [(0u32, 0u32), (1, 0), (0, 1), (1, 1)] {
            let x = (qx * 16 + 8) / scale;
            let y = (qy * 32 + 16) / scale;
            let idx = (y * uw + x) as usize * 4;
            let got = &got_rgba[idx..idx + 4];
            let want = &want_rgba[idx..idx + 4];
            assert!(
                got.iter().zip(want).all(|(g, w)| g.abs_diff(*w) <= 8),
                "scale 1/{scale} quadrant ({qx},{qy}) at ({x},{y}): reader={got:?}, generator={want:?}"
            );
            quadrants.push([want[0], want[1], want[2]]);
        }
        for i in 0..4 {
            for j in (i + 1)..4 {
                let diff = (0..3)
                    .map(|c| quadrants[i][c].abs_diff(quadrants[j][c]))
                    .max()
                    .unwrap();
                assert!(
                    diff > 50,
                    "scale 1/{scale}: quadrants {i} and {j} must be distinct: {quadrants:?}"
                );
            }
        }
    }
}

#[test]
fn same_frame_cache_invalidates_when_drawn_size_grows() {
    let v = Video::file(fixture("rgbw.mp4"));
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));

    // Smaller view pulls frame 0 first at 32x18.
    let p_small = v
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((32, 18)))
        .unwrap();
    assert_eq!(v.surface().latest().expect("small frame 0").size, [32, 18]);
    assert!(p_small.decode > Duration::ZERO);

    // Same frame at the same or smaller size hits the cache with zero decode work.
    let p_hit = v
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((16, 9)))
        .unwrap();
    assert_eq!(p_hit.decode, Duration::ZERO);
    assert_eq!(v.surface().latest().expect("cached small frame 0").size, [32, 18]);

    // Larger view draws the SAME player on the SAME frame 0: must invalidate and re-decode at 64x36.
    let p_large = v
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((64, 36)))
        .unwrap();
    assert!(p_large.decode > Duration::ZERO, "growing on the same frame must re-decode");
    assert_eq!(v.surface().latest().expect("grown frame 0").size, [64, 36]);

    // Subsequent smaller view on the same frame reuses the grown 64x36 frame with zero decode work.
    let p_after = v
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((32, 18)))
        .unwrap();
    assert_eq!(p_after.decode, Duration::ZERO);
    assert_eq!(v.surface().latest().expect("retained grown frame 0").size, [64, 36]);

    // Uncapped (`None`) pull after a smaller capped pull on frame 0 also re-decodes to natural size.
    let v2 = Video::file(fixture("rgbw.mp4"));
    v2.surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((32, 18)));
    assert_eq!(v2.surface().latest().expect("v2 small frame 0").size, [32, 18]);
    let p_uncapped = v2
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, None)
        .unwrap();
    assert!(p_uncapped.decode > Duration::ZERO, "uncapped pull must outgrow smaller cap");
    assert_eq!(v2.surface().latest().expect("v2 uncapped frame 0").size, [64, 36]);
}

#[test]
fn sequential_reader_matches_image_generator_srgb_pixels() {
    use crate::native_surface::Transfer;
    use crate::video::{MediaSource, VirtualFrameRequest, VirtualPicture};

    let source = MediaSource::File(fixture("rgbw.mp4"));
    for &(w, h, max_opt) in &[(64u32, 36u32, None), (32u32, 18u32, Some(32.0))] {
        let reader_asset = super::asset::asset(&source, &[]).expect("open reader asset");
        let mut reader =
            super::VirtualReader::new(reader_asset, &source).expect("create virtual reader");
        let gen_asset = super::asset::asset(&source, &[]).expect("open generator asset");
        let image_gen = super::asset::generator(&gen_asset, max_opt);

        for &at in &[0.125, 0.375, 0.625, 0.875] {
            let req = VirtualFrameRequest {
                at,
                frame_step: 0.25,
                drawn_px: Some((w, h)),
            };
            let (pic, reader_pts) = reader.decode(req).expect("reader decode");
            assert!(
                reader.uses_sequential(),
                "{w}x{h} at {at}: expected sequential AVAssetReader path, not image generator fallback"
            );
            let (gen_frame, gen_pts) =
                super::asset::image(&image_gen, at).expect("generator decode");
            assert!(
                (reader_pts - gen_pts).abs() < 1e-2,
                "{w}x{h} at {at}: reader_pts={reader_pts}, gen_pts={gen_pts}"
            );
            let reader_frame = match pic {
                VirtualPicture::Bytes { frame, .. } => frame,
                VirtualPicture::PixelBuffer { buffer, .. } => {
                    super::copy_bgra_bytes(buffer.cv_pixel_buffer())
                        .expect("copy_bgra_bytes")
                        .into_byte_frame()
                }
            };
            assert_eq!((reader_frame.width, reader_frame.height), (w, h));
            assert_eq!((gen_frame.width, gen_frame.height), (w, h));
            assert_eq!(reader_frame.color.transfer, Transfer::Srgb);
            assert_eq!(reader_frame.color.gamut, gen_frame.color.gamut);
            assert_eq!(reader_frame.planes[0].len(), gen_frame.planes[0].len());
            for (i, (&got, &want)) in reader_frame.planes[0]
                .iter()
                .zip(gen_frame.planes[0].iter())
                .enumerate()
            {
                assert!(
                    got.abs_diff(want) <= 2,
                    "{w}x{h} at {at} byte {i} (ch {}): reader={got}, generator={want}",
                    i % 4
                );
            }
        }
    }
}

#[test]
fn non_iosurface_bt709_bgra_converts_to_srgb_pixels() {
    use crate::native_surface::{ColorGamut, Transfer};
    use objc2_core_foundation::CFRetained;
    use objc2_core_video::{
        CVAttachmentMode, CVPixelBufferCreate, CVPixelBufferGetBaseAddress,
        CVPixelBufferGetBytesPerRow, CVPixelBufferGetIOSurface, CVPixelBufferLockBaseAddress,
        CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVImageBufferColorPrimariesKey,
        kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunctionKey,
        kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferYCbCrMatrixKey,
        kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelFormatType_32BGRA,
    };
    use std::ptr::{NonNull, null_mut};

    let (w, h) = (4usize, 4usize);
    let mut raw = null_mut();
    // SAFETY: `w`, `h`, and `raw` are valid; `None` attributes produce a CPU-only non-IOSurface buffer.
    let status = unsafe {
        CVPixelBufferCreate(None, w, h, kCVPixelFormatType_32BGRA, None, NonNull::from(&mut raw))
    };
    assert_eq!(status, 0, "CVPixelBufferCreate failed ({status})");
    // SAFETY: `CVPixelBufferCreate` succeeded and returned a retained `CVPixelBuffer`.
    let cv = unsafe { CFRetained::from_raw(NonNull::new(raw).expect("non-null CVPixelBuffer")) };
    assert!(CVPixelBufferGetIOSurface(Some(&cv)).is_none(), "expected non-IOSurface buffer");

    let mid_gray = [128u8, 128, 128, 255];
    let mut raw_pixels = Vec::with_capacity(w * h * 4);
    for _ in 0..(w * h) {
        raw_pixels.extend_from_slice(&mid_gray);
    }
    // SAFETY: `cv` is uniquely owned and locked for CPU writes for `h` rows of `stride >= w * 4`.
    unsafe {
        assert_eq!(CVPixelBufferLockBaseAddress(&cv, CVPixelBufferLockFlags(0)), 0);
        let base = CVPixelBufferGetBaseAddress(&cv).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRow(&cv);
        assert!(!base.is_null() && stride >= w * 4);
        for y in 0..h {
            std::ptr::copy_nonoverlapping(raw_pixels.as_ptr().add(y * w * 4), base.add(y * stride), w * 4);
        }
        CVPixelBufferUnlockBaseAddress(&cv, CVPixelBufferLockFlags(0));
        cv.set_attachment(
            kCVImageBufferColorPrimariesKey,
            kCVImageBufferColorPrimaries_ITU_R_709_2.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
        cv.set_attachment(
            kCVImageBufferTransferFunctionKey,
            kCVImageBufferTransferFunction_ITU_R_709_2.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
        cv.set_attachment(
            kCVImageBufferYCbCrMatrixKey,
            kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
    }

    let space = super::buffer_color_space(&cv).expect("synthesized BT.709 CGColorSpace");
    let expected =
        super::convert_bgra_with_color_space(w, h, w * 4, &raw_pixels, &space).expect("CG convert");

    let super::ReaderFrame::Bytes(bytes) = super::cv_buffer_to_frame(cv).expect("copy_bgra_bytes")
    else {
        panic!("non-IOSurface buffer must take the CPU BGRA path");
    };
    assert_eq!(bytes.color.transfer, Transfer::Srgb);
    assert_eq!(bytes.color.gamut, ColorGamut::Srgb);
    assert_eq!(bytes.planes[0], expected.planes[0]);
    assert_ne!(
        bytes.planes[0][0], 128,
        "BT.709 mid-tone must convert to sRGB instead of passing raw BT.709 bytes through"
    );
}
