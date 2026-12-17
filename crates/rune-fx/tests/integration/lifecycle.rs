//! What `FxRenderer` keeps between frames: the backdrop blur pyramid, and how uploads reach the GPU.

use rune::render::{Gpu, Offscreen};
use rune_fx::*;

const FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba8Unorm;
const SIZE: u32 = 96;

fn frame(layers: &[FxLayer]) -> FxFrame<'_> {
    FxFrame { viewport: [SIZE, SIZE], scale: 1.0, layers, backdrop: None, sources: &[] }
}

fn glow() -> FxLayer {
    Fx::glow(GlowParams { radius: 10.0, intensity: 0.8, ..Default::default() }).on(Shape::rounded(24.0, 24.0, 48.0, 48.0, 8.0)).at(0.5)
}

fn frosted() -> FxLayer {
    Fx::lens(LensParams { frost: 0.6, ..Default::default() }).on(Shape::rounded(16.0, 16.0, 48.0, 48.0, 12.0)).at(0.5)
}

#[test]
fn the_blur_pyramid_lives_only_while_a_frame_has_a_frosted_layer() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut fx = FxRenderer::new(&gpu.device, FORMAT, FxOptions::default());
    fx.prepare(&gpu.device, &gpu.queue, &frame(&[glow()]));
    assert!(!fx.has_blur_pyramid(), "no frosted layer, no pyramid");
    fx.prepare(&gpu.device, &gpu.queue, &frame(&[glow(), frosted()]));
    assert!(fx.has_blur_pyramid());
    fx.prepare(&gpu.device, &gpu.queue, &frame(&[glow(), frosted()]));
    assert!(fx.has_blur_pyramid(), "kept while the frosted layer stays");
    fx.prepare(&gpu.device, &gpu.queue, &frame(&[glow()]));
    assert!(!fx.has_blur_pyramid(), "freed with the last frosted layer");
    fx.prepare(&gpu.device, &gpu.queue, &frame(&[]));
    assert!(!fx.has_blur_pyramid());
    fx.prepare(&gpu.device, &gpu.queue, &frame(&[frosted()]));
    assert!(fx.has_blur_pyramid(), "made again when frost comes back");
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}

#[test]
fn an_idle_frame_submits_nothing() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut fx = FxRenderer::new(&gpu.device, FORMAT, FxOptions::default());
    fx.prepare(&gpu.device, &gpu.queue, &frame(&[glow()]));
    let first = fx.upload_stats().unwrap();
    // Backends whose buffers the CPU writes in place (`rune_staging::set_direct`) stage nothing.
    assert!(first.submits <= 1, "the first frame's uploads go in one submission: {first:?}");
    for _ in 0..3 {
        fx.prepare(&gpu.device, &gpu.queue, &frame(&[]));
    }
    let idle = fx.upload_stats().unwrap();
    assert_eq!((idle.writes, idle.submits), (first.writes, first.submits), "frames with nothing to upload submit nothing");
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}

/// Draws `layers` into a fresh target, preparing them with `prepare` or `prepare_with_encoder`.
fn draw(gpu: &Gpu, fx: &mut FxRenderer, layers: &[FxLayer], into_encoder: bool) -> Vec<u8> {
    let target = Offscreen::with_format(&gpu.device, SIZE, SIZE, FORMAT);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    let stats = if into_encoder {
        fx.prepare_with_encoder(&gpu.device, &gpu.queue, &mut enc, &frame(layers), &[])
    } else {
        fx.prepare(&gpu.device, &gpu.queue, &frame(layers))
    };
    assert_eq!(stats.drawn as usize, layers.len());
    {
        let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        fx.draw_all(&mut pass, layers, None);
    }
    target.copy(&mut enc);
    gpu.queue.submit([enc.finish()]);
    target.read(&gpu.device)
}

#[test]
fn uploads_recorded_into_the_frame_encoder_draw_the_same_without_a_submission_of_their_own() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let layers = [glow()];
    let mut queued = FxRenderer::new(&gpu.device, FORMAT, FxOptions::default());
    let want = draw(&gpu, &mut queued, &layers, false);
    assert!(want.as_chunks::<4>().0.iter().any(|p| p[0] > 8 || p[1] > 8 || p[2] > 8), "the glow drew something");

    let mut fx = FxRenderer::new(&gpu.device, FORMAT, FxOptions::default());
    for n in 0..3 {
        let got = draw(&gpu, &mut fx, &layers, true);
        assert_eq!(got, want, "frame {n} drew differently from uploads submitted on their own");
    }
    let stats = fx.upload_stats().unwrap();
    assert_eq!(stats.submits, 0, "no upload submission besides the frame's own");
    assert!(stats.writes >= 3, "each frame uploaded its layer: {stats:?}");
    assert!(stats.direct == stats.writes || stats.flushes >= 3, "each frame's staged uploads were recorded into its encoder: {stats:?}");
}

/// Vertical cyan and dark stripes, `cell` px a pair, for frost to smear.
fn stripes(gpu: &Gpu, w: u32, h: u32, cell: u32) -> (rune_gpu::Texture, rune_gpu::TextureView) {
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("lifecycle stripes"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: FORMAT,
        usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let row: Vec<u8> = (0..w).flat_map(|x| if x % cell < cell / 2 { [0u8, 229, 255, 255] } else { [20, 20, 20, 255] }).collect();
    let pixels: Vec<u8> = (0..h).flat_map(|_| row.iter().copied()).collect();
    gpu.queue.write_texture(
        rune_gpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        &pixels,
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
        rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    let view = tex.create_view(&Default::default());
    (tex, view)
}

/// Frosts `layers` over `bd`, blurring each just before drawing it, or all before drawing any.
fn frost(gpu: &Gpu, layers: &[FxLayer], bd: &rune_gpu::TextureView, [w, h]: [u32; 2], blur_all_first: bool) -> Vec<u8> {
    let mut fx = FxRenderer::new(&gpu.device, FORMAT, FxOptions::default());
    let target = Offscreen::with_format(&gpu.device, w, h, FORMAT);
    fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [w, h], scale: 1.0, layers, backdrop: None, sources: &[] });
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    if blur_all_first {
        for i in 0..layers.len() {
            assert!(fx.blur_backdrop(&gpu.device, &gpu.queue, &mut enc, bd, i));
        }
    }
    for i in 0..layers.len() {
        if !blur_all_first {
            assert!(fx.blur_backdrop(&gpu.device, &gpu.queue, &mut enc, bd, i));
        }
        let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: if i == 0 { rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK) } else { rune_gpu::LoadOp::Load },
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        fx.draw_layer(&mut pass, i);
    }
    target.copy(&mut enc);
    gpu.queue.submit([enc.finish()]);
    target.read(&gpu.device)
}

#[test]
fn layers_blurred_before_any_is_drawn_keep_their_own_frost() {
    let Some(gpu) = Gpu::test_headless() else { return };
    // Two lenses far enough apart (> 3 sigma + 8 px margins and the pyramid's padding) that
    // their blur regions never meet.
    let (w, h, cell) = (384u32, 128u32, 64u32);
    let (_tex, bd) = stripes(&gpu, w, h, cell);
    let lens = |x: f32| Fx::lens(LensParams { frost: 1.0, depth: 0.0, magnification: 1.0, shadow: 0.0, rim: 0.0, ..Default::default() }).on(Shape::rounded(x, 36.0, 56.0, 56.0, 8.0)).at(1.0);
    let layers = [lens(4.0 + cell as f32 * 0.5), lens(4.0 + cell as f32 * 4.5)];
    let interleaved = frost(&gpu, &layers, &bd, [w, h], false);
    let batched = frost(&gpu, &layers, &bd, [w, h], true);
    let worst = interleaved.iter().zip(&batched).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 2, "the first lens lost its frost to the second's blur (max channel diff {worst})");
}
