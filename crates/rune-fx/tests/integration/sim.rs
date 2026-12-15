//! The simulated fire's compute steps, on Rune's GPU (`RUNE_GPU_BACKEND` picks its backend) and
//! on wgpu's own, frame for frame.

use rune::render::Gpu;
use rune_fx::*;

const W: u32 = 64;
const H: u32 = 96;

/// Three frames of a simulated fire, each one's f16 pixels.
fn frames(device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> Vec<Vec<u16>> {
    let fmt = rune_gpu::TextureFormat::Rgba16Float;
    let mut fx = FxRenderer::new(device, fmt, FxOptions { dither: false });
    fx.set_fire_sim_sync_warmup(true);
    fx.set_fire_sim(device, true);
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: None,
        size: rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: fmt,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let readback = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: None,
        size: u64::from(W * 8 * H),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    (1..=3)
        .map(|n| {
            let layers = [Fx::fire(FireParams::default()).on(Shape::rounded(8.0, 60.0, 48.0, 24.0, 6.0)).at(n as f32 * 0.05)];
            fx.prepare(device, queue, &FxFrame { viewport: [W, H], scale: 1.0, layers: &layers, backdrop: None, sources: &[] });
            let mut encoder = device.create_command_encoder(&Default::default());
            assert!(fx.simulate(queue, &mut encoder, None), "frame {n} stepped the simulation");
            {
                let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                    })],
                    ..Default::default()
                });
                fx.draw_layer(&mut pass, 0);
            }
            encoder.copy_texture_to_buffer(
                target.as_image_copy(),
                rune_gpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 8), rows_per_image: Some(H) },
                },
                target.size(),
            );
            queue.submit([encoder.finish()]);
            let slice = readback.slice(..);
            slice.map_async(rune_gpu::MapMode::Read, |_| {});
            device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
            let words = bytemuck::cast_slice(&slice.get_mapped_range().unwrap()).to_vec();
            readback.unmap();
            words
        })
        .collect()
}

#[test]
fn simulated_fire_matches_wgpus_frame_for_frame() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let got = frames(&gpu.device, &gpu.queue);
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    if cfg!(target_os = "windows") {
        // Match Gpu::headless()'s DX12 + FXC configuration; FXC and DXC round differently across
        // the 72-step warmup, and wgpu's default descriptor also loads Vulkan/dxcompiler.dll.
        desc.backends = rune_gpu::Backends::DX12;
        desc.backend_options.dx12.shader_compiler = rune_gpu::Dx12Compiler::Fxc;
    }
    let Some(wgpu) = Gpu::test_on(rune_gpu::Instance::new(desc)) else { return };
    let want = frames(&wgpu.device, &wgpu.queue);
    for (n, (got, want)) in got.iter().zip(&want).enumerate() {
        assert!(got.iter().all(|w| w & 0x7c00 != 0x7c00), "frame {n} is finite");
        let lit = got.chunks(4).filter(|p| p[3] != 0).count();
        assert!(lit > (W * H / 20) as usize, "frame {n} drew a fire ({lit} pixels lit)");
        assert!(got == want, "frame {n} differs from wgpu's at {:?}", got.iter().zip(want).position(|(a, b)| a != b));
    }
    assert!(got[0] != got[2], "the simulation moved the flame");
}

#[test]
fn amortized_warmup_settles_to_sync_warmup_and_tracks_state() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Rgba16Float;
    let target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: None,
        size: rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: fmt,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let readback = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: None,
        size: u64::from(W * 8 * H),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let layers = [Fx::fire(FireParams::default()).on(Shape::rounded(8.0, 60.0, 48.0, 24.0, 6.0)).at(0.5)];
    let fx_frame = FxFrame { viewport: [W, H], scale: 1.0, layers: &layers, backdrop: None, sources: &[] };

    let draw_and_read = |fx: &FxRenderer| -> Vec<u16> {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            fx.draw_layer(&mut pass, 0);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            rune_gpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 8), rows_per_image: Some(H) },
            },
            target.size(),
        );
        gpu.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, |_| {});
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
        let words = bytemuck::cast_slice(&slice.get_mapped_range().unwrap()).to_vec();
        readback.unmap();
        words
    };

    // Default amortized warmup finishes in 12 frames (6 steps/frame = 72 total steps).
    let mut amort = FxRenderer::new(&gpu.device, fmt, FxOptions { dither: false });
    assert!(!amort.fire_sim_sync_warmup());
    amort.set_fire_sim(&gpu.device, true);
    for f in 1..=12 {
        amort.prepare(&gpu.device, &gpu.queue, &fx_frame);
        assert!(amort.fire_sim_warming_up(), "warming up before simulate on frame {f}");
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        assert!(amort.simulate(&gpu.queue, &mut encoder, None), "frame {f} stepped warmup");
        gpu.queue.submit([encoder.finish()]);
        assert_eq!(amort.fire_sim_warming_up(), f < 12, "warming_up after frame {f}");
    }
    let got_amort = draw_and_read(&amort);
    // Frame 13 at the same timestamp is settled and records no steps.
    amort.prepare(&gpu.device, &gpu.queue, &fx_frame);
    assert!(!amort.fire_sim_warming_up());
    assert!(!amort.simulate_pending());
    let mut idle_enc = gpu.device.create_command_encoder(&Default::default());
    assert!(!amort.simulate(&gpu.queue, &mut idle_enc, None));

    // Opt-in synchronous warmup settles in one frame with identical pixels.
    let mut sync = FxRenderer::new(&gpu.device, fmt, FxOptions { dither: false });
    sync.set_fire_sim_sync_warmup(true);
    assert!(sync.fire_sim_sync_warmup());
    sync.set_fire_sim(&gpu.device, true);
    sync.prepare(&gpu.device, &gpu.queue, &fx_frame);
    assert!(sync.fire_sim_warming_up());
    let mut sync_enc = gpu.device.create_command_encoder(&Default::default());
    assert!(sync.simulate(&gpu.queue, &mut sync_enc, None));
    gpu.queue.submit([sync_enc.finish()]);
    assert!(!sync.fire_sim_warming_up());
    let got_sync = draw_and_read(&sync);

    assert!(got_amort == got_sync, "12-frame amortized warmup must match 1-frame sync warmup");
}
