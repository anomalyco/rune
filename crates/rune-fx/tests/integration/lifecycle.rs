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

#[test]
fn uniform_slab_stride_and_slot_layout_parity() {
    for (align, want_stride) in [
        (0u32, 256u64),
        (16, 256),
        (256, 256),
        (300, 512),
        (512, 512),
        (1024, 1024),
        (4096, 4096),
        (u32::MAX, 1u64 << 32),
    ] {
        let stride = u64::from(align.max(256)).next_power_of_two();
        assert_eq!(stride, want_stride, "align={align}");
        assert!(stride.is_power_of_two() && stride >= 256 && stride >= u64::from(align));
        let total = 7 * stride;
        let mut prev_end = 0u64;
        for slot in 0..7u64 {
            let offset = slot * stride;
            assert!(offset.is_multiple_of(stride));
            assert!(offset >= prev_end);
            assert!(offset + 16 <= total);
            prev_end = offset + 16;
        }
        let blur_base = 5 * stride;
        assert!(blur_base + 16 <= total);
        assert!(blur_base + stride + 16 <= total);
        if align == 256 {
            assert_eq!(total, 1_792);
            assert_eq!(256 * stride, 65_536);
        }
    }
}

#[test]
fn packed_uniform_slab_keeps_encodings_fade_stops_and_blur_weights_distinct() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let align = u64::from(gpu.device.limits().min_uniform_buffer_offset_alignment.max(1));
    let stride = u64::from(gpu.device.limits().min_uniform_buffer_offset_alignment.max(256)).next_power_of_two();
    assert!(stride.is_multiple_of(align));

    let (w, h, cell) = (128u32, 128u32, 16u32);
    let (_tex, bd) = stripes(&gpu, w, h, cell);
    let clear_lens = || Fx::lens(LensParams { frost: 0.0, ..Default::default() }).on(Shape::rounded(24.0, 24.0, 48.0, 48.0, 8.0)).at(0.5);
    let layers = [glow(), glow(), clear_lens(), clear_lens()];
    let slots = [
        FxSlot::default().backdrop_srgb(false),
        FxSlot::default().backdrop_srgb(true),
        FxSlot::default().backdrop_srgb(false),
        FxSlot::default().backdrop_srgb(true),
    ];
    let mut fx = FxRenderer::new(&gpu.device, FORMAT, FxOptions::default());
    let fx_frame = FxFrame { viewport: [w, h], scale: 1.0, layers: &layers, backdrop: Some(&bd), sources: &[] };
    fx.prepare_with_slots(&gpu.device, &gpu.queue, &fx_frame, &slots);
    let first_bgs: Vec<_> = (0..4).map(|i| fx.layer_bind_group(i).cloned()).collect();
    assert!(first_bgs.iter().all(Option::is_some));
    for (i, a) in first_bgs.iter().enumerate() {
        for b in &first_bgs[i + 1..] {
            assert_ne!(a, b);
        }
    }
    fx.prepare_with_slots(&gpu.device, &gpu.queue, &fx_frame, &slots);
    let second_bgs: Vec<_> = (0..4).map(|i| fx.layer_bind_group(i).cloned()).collect();
    assert_eq!(first_bgs, second_bgs);

    let idle = FxFrame { viewport: [w, h], scale: 1.0, layers: &[], backdrop: None, sources: &[] };
    fx.prepare(&gpu.device, &gpu.queue, &idle);
    let Some(before) = fx.upload_stats() else { panic!("missing upload stats") };
    fx.set_fade_stops([0.2, 0.8]);
    fx.prepare(&gpu.device, &gpu.queue, &idle);
    let Some(after) = fx.upload_stats() else { panic!("missing upload stats") };
    assert_eq!(after.writes, before.writes + 4, "fade_stops updates all 4 encoding slots");
    fx.prepare(&gpu.device, &gpu.queue, &idle);
    let Some(again) = fx.upload_stats() else { panic!("missing upload stats") };
    assert_eq!(again.writes, after.writes, "unchanged fade_stops skips re-upload");

    let make_lens = |sigma| {
        Fx::lens(LensParams { frost: 1.0, frost_sigma: sigma, depth: 0.0, magnification: 1.0, shadow: 0.0, rim: 0.0, ..Default::default() })
            .on(Shape::rounded(24.0, 24.0, 80.0, 80.0, 8.0))
            .at(1.0)
    };
    let fine = frost(&gpu, &[make_lens(2.0)], &bd, [w, h], false);
    let coarse = frost(&gpu, &[make_lens(4.0)], &bd, [w, h], false);
    let mid = frost(&gpu, &[make_lens(6.0)], &bd, [w, h], false);
    assert_ne!(fine, coarse, "static blur weights 0.0 and 1.0 must stay distinct");
    assert_ne!(coarse, mid, "fractional blur promotion must stay distinct");

    let mut fx_stops = FxRenderer::new(&gpu.device, FORMAT, FxOptions::default());
    fx_stops.set_fade_stops([0.2, 0.8]);
    let target = Offscreen::with_format(&gpu.device, w, h, FORMAT);
    let lens_layers = [make_lens(2.0), make_lens(4.0)];
    fx_stops.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [w, h], scale: 1.0, layers: &lens_layers, backdrop: None, sources: &[] });
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(fx_stops.blur_backdrop(&gpu.device, &gpu.queue, &mut enc, &bd, 1));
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
        fx_stops.draw_layer(&mut pass, 1);
    }
    target.copy(&mut enc);
    gpu.queue.submit([enc.finish()]);
    assert_eq!(target.read(&gpu.device), coarse, "fade_stops update must not clobber globals or static blur slots");
}
