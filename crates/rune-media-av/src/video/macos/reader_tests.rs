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
    use rune_objc::core_video::{
        CVAttachmentMode, CVPixelBuffer, CVPixelBufferLockFlags, kCVImageBufferColorPrimariesKey,
        kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunctionKey,
        kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferYCbCrMatrixKey,
        kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelFormatType_32BGRA,
    };

    let (w, h) = (4usize, 4usize);
    // SAFETY: `w` and `h` are valid; `None` attributes produce a CPU-only non-IOSurface buffer.
    let cv = unsafe { CVPixelBuffer::create(w, h, kCVPixelFormatType_32BGRA, None) }
        .unwrap_or_else(|status| panic!("CVPixelBufferCreate failed ({status})"));
    assert!(cv.iosurface().is_none(), "expected non-IOSurface buffer");

    let mid_gray = [128u8, 128, 128, 255];
    let mut raw_pixels = Vec::with_capacity(w * h * 4);
    for _ in 0..(w * h) {
        raw_pixels.extend_from_slice(&mid_gray);
    }
    // SAFETY: `cv` is uniquely owned and locked for CPU writes for `h` rows of `stride >= w * 4`.
    unsafe {
        assert_eq!(cv.lock_base_address(CVPixelBufferLockFlags(0)), 0);
        let base = cv.base_address().cast::<u8>();
        let stride = cv.bytes_per_row();
        assert!(!base.is_null() && stride >= w * 4);
        for y in 0..h {
            std::ptr::copy_nonoverlapping(raw_pixels.as_ptr().add(y * w * 4), base.add(y * stride), w * 4);
        }
        let _ = cv.unlock_base_address(CVPixelBufferLockFlags(0));
        cv.set_attachment(
            kCVImageBufferColorPrimariesKey,
            kCVImageBufferColorPrimaries_ITU_R_709_2.cast(),
            CVAttachmentMode::ShouldPropagate,
        );
        cv.set_attachment(
            kCVImageBufferTransferFunctionKey,
            kCVImageBufferTransferFunction_ITU_R_709_2.cast(),
            CVAttachmentMode::ShouldPropagate,
        );
        cv.set_attachment(
            kCVImageBufferYCbCrMatrixKey,
            kCVImageBufferYCbCrMatrix_ITU_R_709_2.cast(),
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

mod rotated_clip_gpu {
    use super::fixture;
    use crate::native_surface::{ByteFrame, NativeSurface, Orient, SurfaceDraw, SurfaceRenderer, macos};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    const OFFSCREEN_FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    static GPU_INIT: Mutex<()> = Mutex::new(());

    struct TestGpu {
        adapter: rune_gpu::Adapter,
        device: rune_gpu::Device,
        queue: rune_gpu::Queue,
        lost: Arc<Mutex<Option<String>>>,
    }

    impl Drop for TestGpu {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                self.assert_alive();
            }
        }
    }

    impl TestGpu {
        fn try_new(instance: rune_gpu::Instance) -> Option<Self> {
            let _init = crate::lock::lock(&GPU_INIT);
            let pick = match rune_gpu::pick::pick(&instance, None, false) {
                Ok(pick) => pick,
                Err(error) => {
                    rune_gpu::skip_test_without_gpu(&error);
                    return None;
                }
            };
            let required_features = pick.adapter.features()
                & (rune_gpu::Features::TIMESTAMP_QUERY
                    | rune_gpu::backend::free_features(&pick.adapter));
            let adapter_limits = pick.adapter.limits();
            let required_limits = if adapter_limits.max_inter_stage_shader_variables
                < rune_gpu::Limits::default().max_inter_stage_shader_variables
                || adapter_limits.max_color_attachments
                    < rune_gpu::Limits::default().max_color_attachments
                || adapter_limits.max_compute_workgroup_storage_size
                    < rune_gpu::Limits::default().max_compute_workgroup_storage_size
            {
                rune_gpu::Limits::downlevel_defaults()
                    .using_resolution(adapter_limits.clone())
                    .using_alignment(adapter_limits)
            } else {
                rune_gpu::Limits::default()
                    .using_resolution(adapter_limits.clone())
                    .using_alignment(adapter_limits)
            };
            let (device, queue) = rune_core::task::block_on(pick.adapter.request_device(
                &rune_gpu::DeviceDescriptor {
                    label: Some("rune-media-reader-test"),
                    required_features,
                    required_limits,
                    memory_hints: rune_gpu::MemoryHints::MemoryUsage,
                    ..Default::default()
                },
            ))
            .expect("request GPU device");
            let lost = Arc::new(Mutex::new(None));
            let heard = lost.clone();
            device.set_device_lost_callback(move |reason, message| {
                if reason != rune_gpu::DeviceLostReason::Destroyed {
                    *crate::lock::lock(&heard) = Some(format!("{reason:?}: {message}"));
                }
            });
            Some(Self { adapter: pick.adapter, device, queue, lost })
        }

        fn headless_wgpu() -> Option<Self> {
            static INSTANCE: OnceLock<rune_gpu::Instance> = OnceLock::new();
            let instance = INSTANCE.get_or_init(|| {
                let _init = crate::lock::lock(&GPU_INIT);
                let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
                desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
                rune_gpu::Instance::new(desc)
            });
            Self::try_new(instance.clone())
        }

        fn assert_alive(&self) {
            if rune_gpu::health::removed(&self.device) {
                panic!(
                    "the GPU device was removed during this test, on {}",
                    self.adapter.get_info().name
                );
            }
            if let Some(why) = crate::lock::lock(&self.lost).clone() {
                panic!(
                    "the GPU device was lost during this test ({why}), on {}",
                    self.adapter.get_info().name
                );
            }
        }
    }

    fn render_surface(
        gpu: &TestGpu,
        renderer: &mut SurfaceRenderer,
        surface: &NativeSurface,
        size: (u32, u32),
    ) -> Vec<u8> {
        let draw = SurfaceDraw::new(surface.clone(), [0.0, 0.0, size.0 as f32, size.1 as f32]);
        let (completed, completion) = std::sync::mpsc::channel();
        draw.surface.set_observer(Arc::new(move |t| {
            if t.completed_at.is_some() {
                completed.send(()).ok();
            }
        }));
        renderer.prepare(&gpu.device, &gpu.queue, &[draw], size);
        assert_eq!(surface.last_error(), None);
        let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("offscreen"),
            size: rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let padded_row = (size.0 * 4).div_ceil(256) * 256;
        let buffer = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(padded_row) * u64::from(size.1),
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_waits(&mut encoder);
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                timestamp_writes: renderer.timestamp_writes(),
                ..Default::default()
            });
            for i in 0..renderer.len() {
                renderer.draw(&mut pass, i);
            }
        }
        encoder.copy_texture_to_buffer(
            rune_gpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: rune_gpu::Origin3d::ZERO,
                aspect: rune_gpu::TextureAspect::All,
            },
            rune_gpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(size.1),
                },
            },
            rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );
        renderer.submit(&gpu.queue, encoder);
        let slice = buffer.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, |_| {});
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
        let row = (size.0 * 4) as usize;
        let stride = padded_row as usize;
        let pixels = {
            let data = slice.get_mapped_range().expect("mapped range");
            let mut out = Vec::with_capacity(row * size.1 as usize);
            for y in 0..size.1 as usize {
                out.extend_from_slice(&data[y * stride..y * stride + row]);
            }
            out
        };
        buffer.unmap();
        let until = rune_core::time::now() + Duration::from_secs(10);
        loop {
            if completion.recv_timeout(Duration::from_millis(5)).is_ok() {
                gpu.assert_alive();
                break;
            }
            gpu.assert_alive();
            assert!(rune_core::time::now() < until, "frame completion");
        }
        pixels
    }

    fn push_frame(surface: &NativeSurface, frame: ByteFrame, native: bool, orient: Option<Orient>) {
        match (native, orient) {
            (true, Some(o)) => {
                surface.push_oriented(macos::PixelBuffer::from_bytes(&frame).unwrap(), 1, o).unwrap();
            }
            (true, None) => {
                surface.push(macos::PixelBuffer::from_bytes(&frame).unwrap(), 1).unwrap();
            }
            (false, Some(o)) => surface.push_bytes_oriented(frame, 1, o).unwrap(),
            (false, None) => surface.push_bytes(frame, 1).unwrap(),
        }
    }

    fn pixel(p: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        p[i..i + 4].try_into().unwrap()
    }

    fn run_on(gpu: TestGpu) {
        let (upright, raw, o) =
            super::super::super::test_frames(&crate::MediaSource::File(fixture("quadrants-rot90.mp4")), 0.125)
                .unwrap();
        assert_eq!((raw.width, raw.height), (64, 32), "stored landscape");
        assert_eq!((upright.width, upright.height), (32, 64), "shown portrait");
        assert!(o.swaps(), "{o:?}");
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        for native in [false, true] {
            let (oriented, poster) = (NativeSurface::new(), NativeSurface::new());
            push_frame(&oriented, ByteFrame { planes: raw.planes.clone(), ..raw }, native, Some(o));
            push_frame(
                &poster,
                ByteFrame { planes: upright.planes.clone(), ..upright },
                native,
                None,
            );
            for scale in [1, 2] {
                let (w, h) = (32 / scale, 64 / scale);
                let got = render_surface(&gpu, &mut renderer, &oriented, (w, h));
                let want = render_surface(&gpu, &mut renderer, &poster, (w, h));
                // Inside each quadrant, clear of chroma bleed at its edges.
                let mut colours = Vec::new();
                for (qx, qy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (x, y) = ((qx * 16 + 8) / scale, (qy * 32 + 16) / scale);
                    let (g, r) = (pixel(&got, w, x, y), pixel(&want, w, x, y));
                    assert!(
                        g.iter().zip(r).all(|(g, r)| g.abs_diff(r) <= 8),
                        "native={native} 1/{scale} quadrant ({qx},{qy}): {g:?} != {r:?}"
                    );
                    colours.push(r);
                }
                colours.dedup();
                assert_eq!(colours.len(), 4, "four distinct quadrants: {colours:?}");
            }
        }
    }

    // A portrait clip stored sideways (display matrix rotate=90): its player buffers, drawn with
    // the track's orientation, match the upright poster AVFoundation decodes, quadrant by quadrant.
    #[test]
    fn rotated_clip_buffers_draw_upright_like_its_poster() {
        let Some(gpu) = TestGpu::headless_wgpu() else { return };
        run_on(gpu);
    }

    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    #[test]
    fn rotated_clip_on_metal() {
        let Some(gpu) = TestGpu::try_new(rune_gpu::metal::instance()) else { return };
        run_on(gpu);
    }
}
