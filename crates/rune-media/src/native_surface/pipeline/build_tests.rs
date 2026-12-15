use super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, draw};
use super::super::*;
use super::build::dedup_extra_formats;

fn solid_bgra(width: u32, height: u32, bgra: [u8; 4]) -> ByteFrame {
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

fn draw_into_format(
    gpu: &Gpu,
    renderer: &mut SurfaceRenderer,
    draws: &[SurfaceDraw],
    format: rune_gpu::TextureFormat,
) {
    renderer.prepare(&gpu.device, &gpu.queue, draws, (4, 4));
    for d in draws {
        assert_eq!(d.surface.last_error(), None);
    }
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("extra format target"),
        size: rune_gpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.encode_waits(&mut encoder);
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("extra format draw"),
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
            renderer.draw_format(&mut pass, i, format);
        }
    }
    renderer.submit(&gpu.queue, encoder);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}

#[test]
fn dedup_extra_formats_drops_primary_and_duplicates_in_order() {
    let primary = rune_gpu::TextureFormat::Bgra8Unorm;
    assert!(dedup_extra_formats(primary, &[]).is_empty());
    assert!(dedup_extra_formats(primary, &[primary, primary]).is_empty());
    assert_eq!(
        dedup_extra_formats(
            primary,
            &[
                primary,
                rune_gpu::TextureFormat::Rgba16Float,
                rune_gpu::TextureFormat::Rgba8UnormSrgb,
                rune_gpu::TextureFormat::Rgba16Float,
                primary,
                rune_gpu::TextureFormat::Rgba8Unorm,
            ],
        ),
        vec![
            rune_gpu::TextureFormat::Rgba16Float,
            rune_gpu::TextureFormat::Rgba8UnormSrgb,
            rune_gpu::TextureFormat::Rgba8Unorm,
        ],
    );
}

fn build_precompiles_deduplicated_extra_formats_on(gpu: Gpu) {
    let primary = OFFSCREEN_FORMAT;
    let extra_a = rune_gpu::TextureFormat::Rgba16Float;
    let extra_b = rune_gpu::TextureFormat::Bgra8Unorm;
    let late = rune_gpu::TextureFormat::Rgba8Unorm;

    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    let building = SurfaceRenderer::build(
        &gpu.device,
        primary,
        &[primary, extra_a, extra_b, extra_a],
        Box::new(move || {
            assert!(done_tx.send(()).is_ok());
        }),
    );
    gpu.wait(&done_rx, std::time::Duration::from_secs(30))
        .expect("background build finished");
    let mut renderer = SurfaceRenderer::finish(&gpu.device, &building)
        .expect("finished renderer after done callback");

    assert!(renderer.has_format(primary));
    assert!(renderer.has_format(extra_a));
    assert!(renderer.has_format(extra_b));
    assert_eq!(renderer.extra_formats(), vec![extra_a, extra_b]);

    // Precompiled primary and deduplicated extra formats require zero compiles on the UI thread.
    assert!(!renderer.add_format(&gpu.device, primary));
    assert!(!renderer.add_format(&gpu.device, extra_a));
    assert!(!renderer.add_format(&gpu.device, extra_b));

    // A format added after build compiles lazily once and stays idempotent on repeat calls.
    assert!(!renderer.has_format(late));
    assert!(renderer.add_format(&gpu.device, late));
    assert!(renderer.has_format(late));
    assert!(!renderer.add_format(&gpu.device, late));
    assert_eq!(renderer.extra_formats(), vec![extra_a, extra_b, late]);

    // Execute real draws against both a precompiled extra format and the late-added format.
    let surface = NativeSurface::new();
    surface.push_bytes(solid_bgra(4, 4, [0, 0, 255, 255]), 1).unwrap();
    let draws = [draw(&surface, [0.0, 0.0, 4.0, 4.0])];
    draw_into_format(&gpu, &mut renderer, &draws, primary);
    draw_into_format(&gpu, &mut renderer, &draws, extra_a);
    draw_into_format(&gpu, &mut renderer, &draws, late);
}

#[test]
fn build_precompiles_deduplicated_extra_formats_and_add_format_handles_late_formats() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    build_precompiles_deduplicated_extra_formats_on(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn build_precompiles_deduplicated_extra_formats_and_add_format_handles_late_formats_on_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    build_precompiles_deduplicated_extra_formats_on(gpu);
}

#[test]
fn build_with_no_extra_formats_keeps_extra_empty() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    let building = SurfaceRenderer::build(
        &gpu.device,
        OFFSCREEN_FORMAT,
        &[],
        Box::new(move || {
            assert!(done_tx.send(()).is_ok());
        }),
    );
    gpu.wait(&done_rx, std::time::Duration::from_secs(30))
        .expect("background build finished");
    let mut renderer = SurfaceRenderer::finish(&gpu.device, &building)
        .expect("finished renderer after done callback");
    assert!(renderer.extra_formats().is_empty());
    assert!(renderer.has_format(OFFSCREEN_FORMAT));
    renderer.ensure_format(&gpu.device, OFFSCREEN_FORMAT);
    assert!(renderer.extra_formats().is_empty());
    assert!(!renderer.add_format(&gpu.device, OFFSCREEN_FORMAT));
}

#[test]
fn finish_returns_none_while_empty_and_recovers_when_worker_disconnects() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let primary = OFFSCREEN_FORMAT;
    let extra = rune_gpu::TextureFormat::Rgba16Float;
    let (built_tx, built_rx) = std::sync::mpsc::sync_channel(1);
    let (punch_tx, punch_rx) = std::sync::mpsc::sync_channel(1);
    let building = Building {
        format: primary,
        extra_formats: vec![extra],
        layout: SurfaceRenderer::bind_layout(&gpu.device),
        built: Some(built_rx),
        punch: std::sync::Mutex::new(Some(punch_rx)),
    };

    // Channel still open and empty => worker still compiling => pending.
    assert!(SurfaceRenderer::finish(&gpu.device, &building).is_none());

    // Worker exits or panics before sending => channel disconnected => synchronous fallback.
    drop(built_tx);
    drop(punch_tx);
    let mut renderer = SurfaceRenderer::finish(&gpu.device, &building)
        .expect("disconnected worker must recover synchronously instead of hanging pending");
    assert!(renderer.has_format(primary));
    assert!(renderer.has_format(extra));
    assert_eq!(renderer.extra_formats(), vec![extra]);
    assert!(renderer.punch_building.is_none());
    assert!(!renderer.add_format(&gpu.device, extra));
}
