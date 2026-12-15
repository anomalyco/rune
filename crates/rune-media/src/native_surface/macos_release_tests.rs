#![allow(unsafe_code)]

use super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, draw};
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

fn bgra_solid(width: u32, height: u32, bgra: [u8; 4]) -> ByteFrame {
    let pixels = bgra.repeat((width * height) as usize);
    ByteFrame {
        width,
        height,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [pixels, Vec::new()],
    }
}

fn create_iosurface_cv(width: usize, height: usize, pixel_format: u32) -> CFRetained<CVPixelBuffer> {
    let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    // SAFETY: `kCVPixelBufferIOSurfacePropertiesKey` and `kCVPixelBufferMetalCompatibilityKey`
    // are immutable static `CFString` constants.
    let attrs = unsafe {
        CFDictionary::<CFString, CFType>::from_slices(
            &[kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey],
            &[AsRef::<CFType>::as_ref(&*empty), CFBoolean::new(true).as_ref()],
        )
    };
    let mut raw = null_mut();
    // SAFETY: `width`, `height`, and `attrs` are valid, and `raw` is a valid aligned out-pointer.
    let status = unsafe {
        CVPixelBufferCreate(None, width, height, pixel_format, Some(attrs.as_opaque()), NonNull::from(&mut raw))
    };
    assert_eq!(status, 0, "CVPixelBufferCreate({pixel_format:#x}) failed with {status}");
    // SAFETY: `CVPixelBufferCreate` returned 0 and transferred ownership of a retained `CVPixelBuffer`.
    unsafe { CFRetained::from_raw(NonNull::new(raw).expect("non-null CVPixelBuffer")) }
}

fn fill_bgra_cv(cv: &CVPixelBuffer, width: usize, height: usize, bgra: [u8; 4]) {
    // SAFETY: caller ensures `cv` is no longer read by any GPU submission before locking for CPU write.
    unsafe {
        assert_eq!(CVPixelBufferLockBaseAddress(cv, CVPixelBufferLockFlags(0)), 0, "lock BGRA CVPixelBuffer");
        let ptr = CVPixelBufferGetBaseAddress(cv).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRow(cv);
        assert!(!ptr.is_null() && stride >= width * 4, "invalid BGRA mapping: stride={stride}");
        for y in 0..height {
            let row = ptr.add(y * stride);
            for x in 0..width {
                std::ptr::copy_nonoverlapping(bgra.as_ptr(), row.add(x * 4), 4);
            }
        }
        CVPixelBufferUnlockBaseAddress(cv, CVPixelBufferLockFlags(0));
    }
}

fn begin_clear_pass<'e>(
    encoder: &'e mut rune_gpu::CommandEncoder,
    view: &rune_gpu::TextureView,
    timestamp_writes: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
) -> rune_gpu::RenderPass<'e> {
    encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
        })],
        timestamp_writes,
        ..Default::default()
    })
}

fn encode_sample_texture(device: &rune_gpu::Device, texture: &rune_gpu::Texture, target: &Offscreen) -> rune_gpu::CommandEncoder {
    let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("release-sample-test"),
        source: rune_gpu::ShaderSource::Wgsl(
            r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(pos[i], 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    return textureSample(tex, samp, vec2(0.5, 0.5));
}
"#
            .into(),
        ),
    });
    let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("release-sample-test"),
        entries: &[
            rune_gpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Texture {
                    sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                    view_dimension: rune_gpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            rune_gpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("release-sample-test"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
        label: Some("release-sample-test"),
        layout: Some(&layout),
        vertex: rune_gpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(rune_gpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(rune_gpu::ColorTargetState {
                format: OFFSCREEN_FORMAT,
                blend: None,
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let view = texture.create_view(&Default::default());
    let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor::default());
    let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("release-sample-test"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(&view) },
            rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&sampler) },
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = begin_clear_pass(&mut encoder, &target.view, None);
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }
    encoder
}

#[test]
fn superseded_cleared_dropped_and_invalid_pixel_buffers_release_immediately() {
    // 1. Unpushed drop fires once; chained on_release disarms the prior callback without running it.
    let first_ran = Arc::new(AtomicUsize::new(0));
    let second_ran = Arc::new(AtomicUsize::new(0));
    {
        let r1 = first_ran.clone();
        let r2 = second_ran.clone();
        let pb = PixelBuffer::from_bytes(&bgra_solid(8, 8, [0, 0, 255, 255]))
            .unwrap()
            .on_release(move || { r1.fetch_add(1, Ordering::SeqCst); })
            .on_release(move || { r2.fetch_add(1, Ordering::SeqCst); });
        assert_eq!(first_ran.load(Ordering::SeqCst), 0);
        assert_eq!(second_ran.load(Ordering::SeqCst), 0);
        drop(pb);
    }
    assert_eq!(first_ran.load(Ordering::SeqCst), 0, "chained replacement must not run prior callback");
    assert_eq!(second_ran.load(Ordering::SeqCst), 1);

    // 2. Pooled base clone pattern: unattached `base` stays live while pushed clone releases on supersede.
    let surface = NativeSurface::new();
    let base = PixelBuffer::from_bytes(&bgra_solid(8, 8, [10, 20, 30, 255])).unwrap();
    let released = Arc::new(Mutex::new(Vec::new()));
    let push_tagged = |id: u64, pb: PixelBuffer| {
        let log = released.clone();
        surface.push(pb.on_release(move || log.lock().unwrap().push(id)), id).unwrap();
    };
    push_tagged(1, base.clone());
    assert!(released.lock().unwrap().is_empty());
    push_tagged(2, base.clone());
    assert_eq!(*released.lock().unwrap(), [1], "superseded undrawn frame must release synchronously");
    surface.clear();
    assert_eq!(*released.lock().unwrap(), [1, 2], "clear must release undrawn frame synchronously");
    push_tagged(3, base.clone());
    drop(surface);
    assert_eq!(*released.lock().unwrap(), [1, 2, 3], "dropping NativeSurface must release its frame");
    drop(base);

    // 3. Failed push (unsupported format) releases the consumed PixelBuffer immediately.
    let bad_cv = create_iosurface_cv(4, 4, kCVPixelFormatType_32ARGB);
    let bad_released = Arc::new(AtomicBool::new(false));
    let bad_flag = bad_released.clone();
    // SAFETY: `bad_cv` is a live immutable `CVPixelBuffer` for this call.
    let bad_pb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&bad_cv).as_ptr().cast()) }
        .unwrap()
        .on_release(move || bad_flag.store(true, Ordering::SeqCst));
    let surface = NativeSurface::new();
    assert!(surface.push(bad_pb, 99).is_err());
    assert!(bad_released.load(Ordering::SeqCst), "rejected push must release consumed buffer");
}

#[test]
fn on_release_reentering_or_panicking_never_deadlocks_or_poisons_surface() {
    let surface = NativeSurface::new();
    let checks = Arc::new(Mutex::new(Vec::new()));

    let s1 = surface.clone();
    let c1 = checks.clone();
    let pb1 = PixelBuffer::from_bytes(&bgra_solid(4, 4, [1, 2, 3, 255]))
        .unwrap()
        .on_release(move || {
            c1.lock().unwrap().push(s1.0.try_lock().is_ok());
            assert_eq!(s1.counts(), (0, 0));
            let _rev = s1.revision();
            assert_eq!(s1.last_error(), None);
            drop(s1);
        });
    surface.push(pb1, 1).unwrap();

    // Superseding push runs pb1's callback outside `surface`'s lock; pb2 panics on clear.
    let pb2 = PixelBuffer::from_bytes(&bgra_solid(4, 4, [4, 5, 6, 255]))
        .unwrap()
        .on_release(|| panic!("simulated on_release panic"));
    surface.push(pb2, 2).unwrap();
    assert_eq!(*checks.lock().unwrap(), [true], "on_release ran while surface lock was held");

    surface.clear();
    assert_eq!(surface.counts(), (0, 0), "surface stays usable after panicking on_release");
}

fn assert_rendered_release_after_gpu(gpu: Gpu) {
    // Verify `CVMetalTexture` is already dropped (`live_planes == 0`) BEFORE `on_release` runs.
    let direct_importer = Importer::new(&gpu.device).expect("macos importer");
    let planes_counter = direct_importer.live_planes.clone();
    let seen_planes = Arc::new(AtomicUsize::new(usize::MAX));
    let seen_cb = seen_planes.clone();
    let nv12 = PixelBuffer::from_bytes(&synthetic(16, 16, 1))
        .unwrap()
        .on_release(move || {
            seen_cb.store(planes_counter.load(Ordering::SeqCst), Ordering::SeqCst);
        });
    let fence::ImportStep::Ready(textures) = direct_importer
        .import(&gpu.queue, &nv12, Format::Nv12Video, [16, 16])
        .expect("import nv12")
    else {
        panic!("unfenced nv12 buffer must import immediately");
    };
    assert_eq!(direct_importer.live_planes.load(Ordering::SeqCst), 2);
    drop(nv12);
    assert_eq!(seen_planes.load(Ordering::SeqCst), usize::MAX, "GPU plane owners must keep buffer live");
    drop(textures);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    assert_eq!(seen_planes.load(Ordering::SeqCst), 0, "all CVMetalTextures must drop before on_release");

    // Rendered BGRA (1 plane) and NV12 (2 planes) via SurfaceRenderer, including with FrameObserver.
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    let (obs_tx, obs_rx) = mpsc::channel();
    surface.set_observer(Arc::new(move |t| {
        if t.completed_at.is_some() {
            obs_tx.send(t.frame_id).ok();
        }
    }));

    for (frame_id, frame, expected_planes) in [
        (10u64, bgra_solid(16, 16, [0, 0, 255, 255]), 1usize),
        (11u64, synthetic(16, 16, 2), 2usize),
    ] {
        let (rel_tx, rel_rx) = mpsc::channel();
        let pb = PixelBuffer::from_bytes(&frame)
            .unwrap()
            .on_release(move || { rel_tx.send(frame_id).ok(); });
        surface.push(pb, frame_id).unwrap();
        renderer.prepare(&gpu.device, &gpu.queue, &[draw(&surface, [0.0, 0.0, 16.0, 16.0])], (16, 16));
        assert_eq!(renderer.live_planes(), expected_planes);

        let target = Offscreen::new(&gpu.device, 16, 16);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = begin_clear_pass(&mut encoder, &target.view, renderer.timestamp_writes());
            renderer.draw(&mut pass, 0);
        }
        target.copy(&mut encoder);

        // Submit through SurfaceRenderer so CompletionWorker wakes automatically (no manual poll).
        renderer.submit(&gpu.queue, encoder);
        assert!(rel_rx.try_recv().is_err(), "frame {frame_id} released while still held by surface/renderer");

        // Evict host mailbox and renderer cache slots.
        surface.clear();
        renderer.prepare(&gpu.device, &gpu.queue, &[], (16, 16));

        let got = gpu.wait(&rel_rx, WAIT_TIMEOUT).expect("on_release fired via completion worker");
        assert_eq!(got, frame_id);
        assert!(rel_rx.try_recv().is_err(), "on_release fired more than once");
        assert_eq!(renderer.live_planes(), 0, "CVMetalTexture leaked after on_release");

        let obs_id = gpu.wait(&obs_rx, WAIT_TIMEOUT).expect("observer completed");
        assert_eq!(obs_id, frame_id);
        let pixels = target.read(&gpu.device);
        assert_eq!(pixels[3], 255);
    }

    // Encoded-but-unsubmitted draw must NOT fire on_release until submitted and completed.
    let (enc_tx, enc_rx) = mpsc::channel();
    let pb = PixelBuffer::from_bytes(&synthetic(16, 16, 3))
        .unwrap()
        .on_release(move || { enc_tx.send(()).ok(); });
    surface.push(pb, 12).unwrap();
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&surface, [0.0, 0.0, 16.0, 16.0])], (16, 16));
    let target = Offscreen::new(&gpu.device, 16, 16);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = begin_clear_pass(&mut encoder, &target.view, None);
        renderer.draw(&mut pass, 0);
    }
    surface.clear();
    renderer.prepare(&gpu.device, &gpu.queue, &[], (16, 16));
    assert!(enc_rx.try_recv().is_err(), "encoded unsubmitted frame released too early");
    assert_eq!(renderer.live_planes(), 2);
    gpu.queue.submit([encoder.finish()]);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    gpu.wait(&enc_rx, WAIT_TIMEOUT).expect("released after plain submit + poll");
    assert_eq!(renderer.live_planes(), 0);

    // Dropping SurfaceRenderer releases a prepared (unsubmitted) frame when mailbox is already cleared.
    let (drop_tx, drop_rx) = mpsc::channel();
    let pb = PixelBuffer::from_bytes(&bgra_solid(8, 8, [0, 255, 0, 255]))
        .unwrap()
        .on_release(move || { drop_tx.send(()).ok(); });
    surface.push(pb, 13).unwrap();
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8));
    surface.clear();
    assert!(drop_rx.try_recv().is_err(), "renderer must retain prepared frame until replaced or dropped");
    drop(renderer);
    assert!(drop_rx.try_recv().is_ok(), "dropping SurfaceRenderer must release its held frame");
}

#[test]
fn rendered_pixel_buffer_releases_after_gpu_read_wgpu() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    assert_rendered_release_after_gpu(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn rendered_pixel_buffer_releases_after_gpu_read_native_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_rendered_release_after_gpu(gpu);
}

fn assert_surface_importer_release(gpu: Gpu) {
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    let target = Offscreen::new(&gpu.device, 8, 8);

    // Path 1: `SurfaceImporter::submit` wakes completion automatically (no manual device.poll).
    let (tx1, rx1) = mpsc::channel();
    let pb1 = PixelBuffer::from_bytes(&bgra_solid(8, 8, [255, 0, 0, 255]))
        .unwrap()
        .on_release(move || { tx1.send(1u64).ok(); });
    surface.push(pb1, 1).unwrap();
    let imported1 = importer.import(&gpu.queue, &surface).unwrap().expect("imported 1");
    assert!(importer.has_pending_submit(), "PixelBuffer with on_release marks pending wake");
    let encoder1 = encode_sample_texture(&gpu.device, imported1.texture(), &target);
    drop(imported1);
    importer.submit(&gpu.queue, encoder1);
    assert!(!importer.has_pending_submit());
    surface.clear();
    assert!(importer.import(&gpu.queue, &surface).unwrap().is_none());
    assert_eq!(gpu.wait(&rx1, WAIT_TIMEOUT), Some(1));
    assert_eq!(importer.live_planes(), 0);

    // Path 2: plain `queue.submit` does not leak strong refs in `pending_submit`.
    let (tx2, rx2) = mpsc::channel();
    let pb2 = PixelBuffer::from_bytes(&bgra_solid(8, 8, [0, 255, 0, 255]))
        .unwrap()
        .on_release(move || { tx2.send(2u64).ok(); });
    surface.push(pb2, 2).unwrap();
    let imported2 = importer.import(&gpu.queue, &surface).unwrap().expect("imported 2");
    let encoder2 = encode_sample_texture(&gpu.device, imported2.texture(), &target);
    drop(imported2);
    gpu.queue.submit([encoder2.finish()]);
    surface.clear();
    assert!(importer.import(&gpu.queue, &surface).unwrap().is_none());
    assert_eq!(gpu.wait(&rx2, WAIT_TIMEOUT), Some(2));
    assert_eq!(importer.live_planes(), 0);
}

#[test]
fn surface_importer_release_wakes_and_does_not_leak_wgpu() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    assert_surface_importer_release(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn surface_importer_release_wakes_and_does_not_leak_native_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_surface_importer_release(gpu);
}

fn assert_drop_and_reenter_from_gpu_on_release_never_deadlocks(gpu: Gpu) {
    let surface = NativeSurface::new();
    let surface_for_cb = surface.clone();
    let nested_pb = PixelBuffer::from_bytes(&bgra_solid(4, 4, [9, 8, 7, 255])).unwrap();
    let (nested_tx, nested_rx) = mpsc::channel();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();

    let pb = PixelBuffer::from_bytes(&bgra_solid(64, 64, [0, 128, 255, 255]))
        .unwrap()
        .on_release(move || {
            entered_tx.send(()).ok();
            // Internal NativeSurface mutex must be unlocked when on_release fires after GPU work.
            assert!(surface_for_cb.0.try_lock().is_ok(), "surface lock held during GPU on_release");
            let _counts = surface_for_cb.counts();
            let _rev = surface_for_cb.revision();
            // Re-entering push + clear triggers a nested on_release synchronously without deadlock.
            let nested = nested_pb.on_release(move || {
                nested_tx.send(()).ok();
            });
            surface_for_cb.push(nested, 2).unwrap();
            surface_for_cb.clear();
            // Dropping the surface handle from inside on_release must not deadlock.
            drop(surface_for_cb);
            done_tx.send(()).ok();
        });

    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    surface.push(pb, 1).unwrap();
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&surface, [0.0, 0.0, 64.0, 64.0])], (64, 64));
    let target = Offscreen::new(&gpu.device, 64, 64);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = begin_clear_pass(&mut encoder, &target.view, None);
        for _ in 0..8 {
            renderer.draw(&mut pass, 0);
        }
    }
    renderer.submit(&gpu.queue, encoder);
    surface.clear();
    drop(surface);
    renderer.prepare(&gpu.device, &gpu.queue, &[], (64, 64));

    gpu.wait(&entered_rx, WAIT_TIMEOUT).expect("on_release entered after GPU read");
    // Dropping SurfaceRenderer while on_release runs on `rune-video-completion` joins cleanly.
    drop(renderer);
    gpu.wait(&nested_rx, WAIT_TIMEOUT).expect("nested on_release fired");
    gpu.wait(&done_rx, WAIT_TIMEOUT).expect("outer on_release completed without deadlock");
}

#[test]
fn drop_and_reenter_from_gpu_on_release_never_deadlocks_wgpu() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    assert_drop_and_reenter_from_gpu_on_release_never_deadlocks(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn drop_and_reenter_from_gpu_on_release_never_deadlocks_native_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_drop_and_reenter_from_gpu_on_release_never_deadlocks(gpu);
}

fn assert_three_surface_pool_recycles_cleanly(gpu: Gpu) {
    const POOL_SIZE: usize = 3;
    const TOTAL_PUSHES: usize = 36;
    const PALETTE: [[u8; 4]; 6] = [
        [0, 0, 255, 255],
        [0, 255, 0, 255],
        [255, 0, 0, 255],
        [255, 255, 0, 255],
        [255, 0, 255, 255],
        [0, 255, 255, 255],
    ];

    let slots: Vec<CFRetained<CVPixelBuffer>> = (0..POOL_SIZE)
        .map(|_| create_iosurface_cv(16, 16, kCVPixelFormatType_32BGRA))
        .collect();
    let (pool_tx, pool_rx) = mpsc::channel::<usize>();
    for idx in 0..POOL_SIZE {
        pool_tx.send(idx).unwrap();
    }

    let surface = NativeSurface::new();
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let total_released = Arc::new(AtomicUsize::new(0));
    let target = Offscreen::new(&gpu.device, 16, 16);

    for seq in 0..TOTAL_PUSHES {
        let slot_idx = gpu
            .wait(&pool_rx, WAIT_TIMEOUT)
            .unwrap_or_else(|| panic!("3-surface pool starved at push {seq}"));
        let bgra = PALETTE[seq % PALETTE.len()];
        fill_bgra_cv(&slots[slot_idx], 16, 16, bgra);

        let fired = AtomicBool::new(false);
        let rel_count = total_released.clone();
        let return_tx = pool_tx.clone();
        // SAFETY: `slots[slot_idx]` is live, just finished CPU fill, and stays immutable until `on_release` runs.
        let pb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&slots[slot_idx]).as_ptr().cast()) }
            .unwrap()
            .on_release(move || {
                assert!(!fired.swap(true, Ordering::SeqCst), "frame {seq} released twice");
                rel_count.fetch_add(1, Ordering::SeqCst);
                return_tx.send(slot_idx).ok();
            });
        surface.push(pb, seq as u64).unwrap();

        // Draw every other push (2:1 producer-to-display ratio, like 120 pushes/s over 60 Hz).
        if seq % 2 == 0 {
            renderer.prepare(&gpu.device, &gpu.queue, &[draw(&surface, [0.0, 0.0, 16.0, 16.0])], (16, 16));
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let mut pass = begin_clear_pass(&mut encoder, &target.view, None);
                renderer.draw(&mut pass, 0);
            }
            let verify_pixels = seq % 6 == 0;
            if verify_pixels {
                target.copy(&mut encoder);
            }
            renderer.submit(&gpu.queue, encoder);
            if verify_pixels {
                let pixels = target.read(&gpu.device);
                let expected = [bgra[2], bgra[1], bgra[0], 255];
                for c in 0..4 {
                    assert!(
                        pixels[c].abs_diff(expected[c]) <= 1,
                        "push {seq} ch {c}: got {:?}, want {expected:?}",
                        &pixels[0..4]
                    );
                }
            }
        }
    }

    surface.clear();
    renderer.prepare(&gpu.device, &gpu.queue, &[], (16, 16));
    let mut returned = Vec::with_capacity(POOL_SIZE);
    for _ in 0..POOL_SIZE {
        returned.push(gpu.wait(&pool_rx, WAIT_TIMEOUT).expect("all 3 pooled surfaces returned"));
    }
    returned.sort_unstable();
    assert_eq!(returned, [0, 1, 2]);
    assert_eq!(total_released.load(Ordering::SeqCst), TOTAL_PUSHES);
    assert_eq!(renderer.live_planes(), 0);
}

#[test]
fn three_surface_iosurface_pool_never_starves_wgpu() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    assert_three_surface_pool_recycles_cleanly(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn three_surface_iosurface_pool_never_starves_native_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_three_surface_pool_recycles_cleanly(gpu);
}
