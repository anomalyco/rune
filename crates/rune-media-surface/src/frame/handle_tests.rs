use super::*;
use crate::clock::{FrameIndex, RationalTime};
use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface, synthetic};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn bgra_solid(width: u32, height: u32, bgra: [u8; 4]) -> ByteFrame {
    let mut plane = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        plane.extend_from_slice(&bgra);
    }
    ByteFrame {
        width,
        height,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [plane, Vec::new()],
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn video_frame_handle_is_pointer_sized() {
    assert_eq!(std::mem::size_of::<VideoFrame>(), 8);
    assert_eq!(std::mem::size_of::<Option<VideoFrame>>(), 8);
}

#[test]
fn refcounted_release_fires_strictly_once_on_last_reader_drop() {
    let released = Arc::new(AtomicUsize::new(0));
    let released_cb = Arc::clone(&released);

    let frame = VideoFrame::builder_from_bytes(bgra_solid(16, 16, [10, 20, 30, 255]), 42)
        .unwrap()
        .stream_id(7)
        .frame_index(FrameIndex::new(120))
        .pts(RationalTime::new(120, 24).unwrap())
        .duration(RationalTime::new(1, 24).unwrap())
        .on_release(move || {
            released_cb.fetch_add(1, Ordering::AcqRel);
        })
        .build();

    assert_eq!(frame.id(), 42);
    assert_eq!(frame.stream_id(), 7);
    assert_eq!(frame.frame_index(), Some(FrameIndex::new(120)));
    assert_eq!(frame.pts(), Some(RationalTime::new(5, 1).unwrap()));
    assert_eq!(frame.duration(), Some(RationalTime::new(1, 24).unwrap()));
    assert_eq!(frame.storage_kind(), FrameStorageKind::Cpu);
    assert_eq!(frame.memory(), FrameMemory::cpu(16 * 16 * 4));
    assert_eq!(frame.byte_size(), 16 * 16 * 4);
    assert_eq!(frame.ref_count(), 1);
    assert!(frame.is_unique());
    assert!(frame.as_bytes().is_some());

    let weak = frame.downgrade();
    assert_eq!(frame.weak_count(), 1);
    assert!(weak.is_alive());

    // Fan out clones across worker threads.
    let mut handles = Vec::new();
    for _ in 0..8 {
        let clone = frame.clone();
        assert!(frame.ptr_eq(&clone));
        handles.push(std::thread::spawn(move || {
            assert_eq!(clone.id(), 42);
            assert!(clone.ref_count() >= 2);
            drop(clone);
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(frame.ref_count(), 1);
    assert_eq!(released.load(Ordering::Acquire), 0);
    assert!(weak.upgrade().is_some());

    drop(frame);
    assert_eq!(released.load(Ordering::Acquire), 1);
    assert!(!weak.is_alive());
    assert_eq!(weak.strong_count(), 0);
    assert!(weak.upgrade().is_none());
}

#[test]
fn builder_on_release_chaining_abandonment_and_panic_safety() {
    let first = Arc::new(AtomicBool::new(false));
    let second = Arc::new(AtomicUsize::new(0));
    let first_cb = Arc::clone(&first);
    let second_cb = Arc::clone(&second);

    // Chaining .on_release(a).on_release(b) disarms `a` without running it; dropping builder
    // without calling .build() still runs `b` once.
    {
        let _abandoned = VideoFrame::builder_from_bytes(bgra_solid(4, 4, [0; 4]), 1)
            .unwrap()
            .on_release(move || first_cb.store(true, Ordering::Release))
            .on_release(move || {
                second_cb.fetch_add(1, Ordering::AcqRel);
            });
    }
    assert!(!first.load(Ordering::Acquire));
    assert_eq!(second.load(Ordering::Acquire), 1);

    // A panic inside on_release must be caught and never abort or unwind the caller.
    let frame = VideoFrame::builder_from_bytes(bgra_solid(4, 4, [0; 4]), 2)
        .unwrap()
        .on_release(|| panic!("simulated pool callback panic"))
        .build();
    drop(frame);
}

#[test]
fn native_surface_push_video_frame_shares_arc_and_releases_cleanly_under_rapid_scrub() {
    let surface = NativeSurface::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    surface.set_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));

    let released = Arc::new(AtomicUsize::new(0));
    let r_cb = Arc::clone(&released);
    let frame = VideoFrame::builder_from_bytes(synthetic(32, 24, 1), 10)
        .unwrap()
        .crop_insets(0, 0, 0, 8)
        .unwrap()
        .rotation(Rotation::Deg90)
        .on_release(move || {
            r_cb.fetch_add(1, Ordering::AcqRel);
        })
        .build();

    assert_eq!(frame.coded_size(), [32, 24]);
    assert_eq!(frame.display_size(), [16, 32]);
    assert_eq!(frame.ref_count(), 1);

    surface.push_video_frame(&frame);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert_eq!(frame.ref_count(), 2);

    let fetched = surface.latest_video_frame().unwrap();
    assert!(fetched.ptr_eq(&frame));
    assert_eq!(frame.ref_count(), 3);
    assert_eq!(fetched.display_size(), [16, 32]);

    drop(frame);
    drop(fetched);
    // Surface still holds the last reference.
    assert_eq!(released.load(Ordering::Acquire), 0);

    surface.clear();
    assert_eq!(released.load(Ordering::Acquire), 1);
    assert!(surface.latest_video_frame().is_none());

    // Rapid multi-threaded scrub burst: every single pushed frame releases deterministically.
    let burst_released = Arc::new(AtomicUsize::new(0));
    let total = 200usize;
    let prod_surface = surface.clone();
    let prod_released = Arc::clone(&burst_released);
    std::thread::spawn(move || {
        for i in 0..total {
            let cb = Arc::clone(&prod_released);
            let f = VideoFrame::builder_from_bytes(bgra_solid(8, 8, [i as u8, 0, 0, 255]), i as u64)
                .unwrap()
                .on_release(move || {
                    cb.fetch_add(1, Ordering::AcqRel);
                })
                .build();
            prod_surface.push_video_frame(&f);
        }
    })
    .join()
    .unwrap();

    // Only the final latched frame remains alive until clear().
    assert_eq!(burst_released.load(Ordering::Acquire), total - 1);
    surface.clear();
    assert_eq!(burst_released.load(Ordering::Acquire), total);
}

#[test]
fn byte_frame_validation_rejects_bad_dimensions_and_plane_lengths() {
    let odd_nv12 = ByteFrame {
        width: 15,
        height: 8,
        format: Format::Nv12Video,
        color: ColorInfo::default(),
        planes: [vec![0; 120], vec![0; 60]],
    };
    assert!(matches!(
        VideoFrame::from_bytes(odd_nv12, 1),
        Err(FrameError::OddBiplanarDimensions { .. })
    ));

    let short_plane = ByteFrame {
        width: 8,
        height: 8,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0; 10], Vec::new()],
    };
    assert!(matches!(
        VideoFrame::from_bytes(short_plane, 2),
        Err(FrameError::PlaneLengthMismatch { plane: 0, expected: 256, actual: 10 })
    ));

    let mismatched_geom = DisplayGeometry::from_coded([16, 16]).unwrap();
    let builder = VideoFrame::builder_from_bytes(bgra_solid(8, 8, [0; 4]), 3).unwrap();
    assert!(matches!(
        builder.display_geometry(mismatched_geom),
        Err(FrameError::CodedSizeMismatch { frame_size: [8, 8], geometry_size: [16, 16] })
    ));
}

#[test]
fn as_bytes_hides_padded_frames_and_as_strided_bytes_exposes_stride_and_rows() {
    let surface = NativeSurface::new();
    let row0 = [1u8, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255];
    let row1 = [10u8, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18, 255];

    // Tightly packed 3x2 BGRA stays accessible via both as_bytes() and as_strided_bytes().
    let mut packed = Vec::with_capacity(24);
    packed.extend_from_slice(&row0);
    packed.extend_from_slice(&row1);
    surface
        .push_bytes(
            ByteFrame::new(3, 2, Format::Bgra, ColorInfo::default(), [packed.clone(), Vec::new()]),
            1,
        )
        .unwrap();
    let vf = surface.latest_video_frame().unwrap();
    assert_eq!(vf.as_bytes().unwrap().planes[0], packed);
    assert_eq!(vf.stride_bytes(), Some(12));
    let view: StridedByteFrameView<'_> = vf.as_strided_bytes().unwrap();
    assert_eq!(view.stride_bytes, 12);
    assert_eq!(view.plane0_row(0), Some(row0.as_slice()));
    assert_eq!(view.plane0_row(1), Some(row1.as_slice()));
    assert_eq!(view.plane0_row(2), None);

    // Padded 3x2 BGRA with stride 16 and exact 28 bytes returns None from as_bytes().
    let mut padded = Vec::with_capacity(28);
    padded.extend_from_slice(&row0);
    padded.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    padded.extend_from_slice(&row1);
    surface
        .push_strided_bytes(
            ByteFrame::new(3, 2, Format::Bgra, ColorInfo::default(), [padded, Vec::new()])
                .with_stride_bytes(16),
            2,
        )
        .unwrap();
    let vf = surface.latest_video_frame().unwrap();
    assert_eq!(vf.storage_kind(), FrameStorageKind::Cpu);
    assert!(vf.as_bytes().is_none());
    assert_eq!(vf.stride_bytes(), Some(16));
    let view = vf.as_strided_bytes().unwrap();
    assert_eq!(view.stride_bytes, 16);
    assert_eq!(view.plane0_row(0), Some(row0.as_slice()));
    assert_eq!(view.plane0_row(1), Some(row1.as_slice()));
    assert_eq!(view.plane0_row(2), None);
    assert!(format!("{view:?}").contains("stride_bytes: 16"));

    // Strided push with tight stride and exact length still satisfies as_bytes(); trailing bytes
    // past the active image hide it from as_bytes() while remaining readable via as_strided_bytes().
    surface
        .push_strided_bytes(
            ByteFrame::new(3, 2, Format::Bgra, ColorInfo::default(), [packed.clone(), Vec::new()])
                .with_stride_bytes(12),
            3,
        )
        .unwrap();
    let vf = surface.latest_video_frame().unwrap();
    assert!(vf.as_bytes().is_some());
    assert_eq!(vf.stride_bytes(), Some(12));

    let mut trailing = packed;
    trailing.extend_from_slice(&[0xAA; 8]);
    surface
        .push_strided_bytes(
            ByteFrame::new(3, 2, Format::Bgra, ColorInfo::default(), [trailing, Vec::new()])
                .with_stride_bytes(12),
            4,
        )
        .unwrap();
    let vf = surface.latest_video_frame().unwrap();
    assert!(vf.as_bytes().is_none());
    assert_eq!(vf.as_strided_bytes().unwrap().plane0_row(1), Some(row1.as_slice()));

    // Single-row frame with stride > width * bpp stays hidden from as_bytes().
    surface
        .push_strided_bytes(
            ByteFrame::new(3, 1, Format::Bgra, ColorInfo::default(), [row0.to_vec(), Vec::new()])
                .with_stride_bytes(16),
            5,
        )
        .unwrap();
    let vf = surface.latest_video_frame().unwrap();
    assert!(vf.as_bytes().is_none());
    assert_eq!(vf.stride_bytes(), Some(16));
    assert_eq!(vf.as_strided_bytes().unwrap().plane0_row(0), Some(row0.as_slice()));

    // 8-byte-per-pixel Rgba16Float (2x2, packed row 16, stride 24) and biplanar NV12 (4x2).
    let mut f16 = vec![0x55u8; 40];
    f16[24..40].copy_from_slice(&[0x99u8; 16]);
    surface
        .push_strided_bytes(
            ByteFrame::new(2, 2, Format::Rgba16Float, ColorInfo::default(), [f16, Vec::new()])
                .with_stride_bytes(24),
            6,
        )
        .unwrap();
    let vf = surface.latest_video_frame().unwrap();
    assert!(vf.as_bytes().is_none());
    assert_eq!(vf.stride_bytes(), Some(24));
    assert_eq!(vf.as_strided_bytes().unwrap().plane0_row(1), Some([0x99u8; 16].as_slice()));

    let nv12 = VideoFrame::from_bytes(
        ByteFrame::new(
            4,
            2,
            Format::Nv12Video,
            ColorInfo::default(),
            [vec![1, 2, 3, 4, 5, 6, 7, 8], vec![128; 4]],
        ),
        7,
    )
    .unwrap();
    assert!(nv12.as_bytes().is_some());
    assert_eq!(nv12.stride_bytes(), Some(4));
    assert_eq!(nv12.as_strided_bytes().unwrap().plane0_row(1), Some([5u8, 6, 7, 8].as_slice()));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_render_applies_crop_and_rotations_without_padding_bleed() {
    use crate::native_surface::{SurfaceDraw, SurfaceFit, SurfacePlace, SurfaceRenderer};

    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
        power_preference: rune_gpu::PowerPreference::LowPower,
        ..Default::default()
    })) else {
        return;
    };
    let Ok((device, queue)) =
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    else {
        return;
    };

    // Build a 16x16 BGRA buffer where outside the 8x4 crop rect at (4, 6) every pixel is bright
    // magenta (B=255, G=0, R=255), while the 8x4 active crop has 4 distinct quadrants:
    // TL (4..8, 6..8): red, TR (8..12, 6..8): green, BL (4..8, 8..10): blue, BR (8..12, 8..10): white.
    let make_cropped_quadrants = || {
        let mut pixels = vec![0u8; 16 * 16 * 4];
        for y in 0..16u32 {
            for x in 0..16u32 {
                let bgra = if (4..12).contains(&x) && (6..10).contains(&y) {
                    match (x >= 8, y >= 8) {
                        (false, false) => [0, 0, 255, 255],     // red
                        (true, false) => [0, 255, 0, 255],      // green
                        (false, true) => [255, 0, 0, 255],      // blue
                        (true, true) => [255, 255, 255, 255],   // white
                    }
                } else {
                    [255, 0, 255, 255] // magenta padding (must never appear!)
                };
                let i = ((y * 16 + x) * 4) as usize;
                pixels[i..i + 4].copy_from_slice(&bgra);
            }
        }
        ByteFrame {
            width: 16,
            height: 16,
            format: Format::Bgra,
            color: ColorInfo::default(),
            planes: [pixels, Vec::new()],
        }
    };

    let mut renderer = SurfaceRenderer::new(&device, rune_gpu::TextureFormat::Bgra8Unorm);
    let surface = NativeSurface::new();

    // Test 0°, 90°, 180°, 270° rotated renders at exact 1:1 display size AND 2x scaled size.
    let cases = [
        // (rotation, expected_display_size, expected_tl_rgb, expected_tr_rgb)
        (Rotation::Deg0, [8u32, 4u32], [255u8, 0, 0], [0u8, 255, 0]),
        (Rotation::Deg90, [4, 8], [0, 0, 255], [255, 0, 0]),
        (Rotation::Deg180, [8, 4], [255, 255, 255], [0, 0, 255]),
        (Rotation::Deg270, [4, 8], [0, 255, 0], [255, 255, 255]),
    ];

    for (idx, (rot, [dw, dh], want_tl, want_tr)) in cases.into_iter().enumerate() {
        let vf = VideoFrame::builder_from_bytes(make_cropped_quadrants(), (idx + 1) as u64)
            .unwrap()
            .crop(CropRect::new(4, 6, 8, 4))
            .unwrap()
            .rotation(rot)
            .build();
        assert_eq!(vf.display_size(), [dw, dh]);
        surface.push_video_frame(&vf);

        for scale in [1u32, 2u32] {
            let (tw, th) = (dw * scale, dh * scale);
            let target = device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("crop-test-target"),
                size: rune_gpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: rune_gpu::TextureFormat::Bgra8Unorm,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let draw = SurfaceDraw {
                fit: SurfaceFit::Fit,
                place: SurfacePlace::CENTRED,
                ..SurfaceDraw::new(surface.clone(), [0.0, 0.0, tw as f32, th as f32])
            };
            renderer.prepare(&device, &queue, &[draw], (tw, th));
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let view = target.create_view(&Default::default());
                let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: Some("crop-test-pass"),
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations {
                            load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                            store: rune_gpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                renderer.draw(&mut pass, 0);
            }
            let bpr = (tw * 4).next_multiple_of(256);
            let readback = device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("crop-readback"),
                size: u64::from(bpr * th),
                usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                target.as_image_copy(),
                rune_gpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: rune_gpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(bpr),
                        rows_per_image: Some(th),
                    },
                },
                rune_gpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
            );
            let sub = renderer.submit(&queue, encoder);
            let (tx, rx) = std::sync::mpsc::channel();
            readback.slice(..).map_async(rune_gpu::MapMode::Read, move |r| {
                drop(tx.send(r));
            });
            drop(device.poll(rune_gpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: None,
            }));
            rx.recv().unwrap().unwrap();
            let data = readback.slice(..).get_mapped_range().unwrap();
            let px = |x: u32, y: u32| -> [u8; 3] {
                let o = (y * bpr + x * 4) as usize;
                [data[o + 2], data[o + 1], data[o]] // BGRA -> RGB
            };
            // Verify zero magenta padding leaked anywhere in the rendered display rect.
            for y in 0..th {
                for x in 0..tw {
                    let [r, g, b] = px(x, y);
                    assert!(
                        !(r > 200 && g < 30 && b > 200),
                        "rot={rot:?} scale={scale} pixel ({x},{y}) bled magenta padding: [{r},{g},{b}]"
                    );
                }
            }
            let got_tl = px(0, 0);
            let got_tr = px(tw - 1, 0);
            for ch in 0..3 {
                assert!(
                    got_tl[ch].abs_diff(want_tl[ch]) <= 4,
                    "rot={rot:?} scale={scale} TL got={got_tl:?} want={want_tl:?}"
                );
                assert!(
                    got_tr[ch].abs_diff(want_tr[ch]) <= 4,
                    "rot={rot:?} scale={scale} TR got={got_tr:?} want={want_tr:?}"
                );
            }
            drop(data);
            readback.unmap();
        }
    }
}