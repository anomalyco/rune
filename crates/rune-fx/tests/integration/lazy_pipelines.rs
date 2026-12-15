//! A renderer builds an effect's pipeline only when a frame draws that effect, in that blend,
//! into that format, so one that only glows never pays for the other families.

use rune::render::{Gpu, Offscreen};
use rune_fx::*;

fn draw(gpu: &Gpu, fx: &mut FxRenderer, format: rune_gpu::TextureFormat, layers: &[FxLayer], slots: &[FxSlot]) {
    let target = Offscreen::with_format(&gpu.device, 64, 64, format);
    fx.prepare_with_slots(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers, backdrop: None, sources: &[] }, slots);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        for i in 0..layers.len() {
            fx.draw_layer_in(&mut pass, format, [0.0; 2], i);
        }
    }
    gpu.queue.submit([encoder.finish()]);
}

#[test]
fn pipelines_are_built_for_what_frames_draw() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let window = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let layer = rune_gpu::TextureFormat::Rgba16Float;
    let mut fx = FxRenderer::new(&gpu.device, window, FxOptions::default());
    fx.add_format(&gpu.device, layer);
    assert_eq!(fx.built_pipelines(), 0, "nothing is built before a frame draws");

    let shape = Shape::rounded(16.0, 16.0, 32.0, 32.0, 6.0);
    let glow = Fx::glow(GlowParams::default()).on(shape);
    draw(&gpu, &mut fx, window, std::slice::from_ref(&glow), &[]);
    assert_eq!(fx.built_pipelines(), 1, "a glow builds the glow");
    draw(&gpu, &mut fx, window, std::slice::from_ref(&glow), &[]);
    assert_eq!(fx.built_pipelines(), 1, "and keeps it");

    let fire = Fx::fire(FireParams::default()).on(shape);
    draw(&gpu, &mut fx, window, &[glow.clone(), fire, glow.clone()], &[FxSlot::default(), FxSlot::default(), FxSlot::default().blend(FxBlend::Screen)]);
    assert_eq!(fx.built_pipelines(), 3, "a fire and a screen-blended glow build one each");

    draw(&gpu, &mut fx, layer, std::slice::from_ref(&glow), &[]);
    assert_eq!(fx.built_pipelines(), 4, "another format builds its own when drawn into");

    fx.build_every_pipeline();
    assert_eq!(fx.built_pipelines(), 32, "eight families, two blends, two formats");
}

#[test]
fn supported_accepts_real_adapter_and_matches_new() {
    let Some(gpu) = Gpu::test_headless() else { return };
    assert_eq!(FxRenderer::supported(&gpu.adapter, &gpu.device), Ok(()));
    let _fx = FxRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8UnormSrgb, FxOptions::default());
}

#[test]
fn with_pipeline_cache_accepts_none_and_gpu_cache() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let fx_none = FxRenderer::with_pipeline_cache(&gpu.device, fmt, FxOptions::default(), None);
    assert!(fx_none.pipeline_cache().is_none());
    assert_eq!(fx_none.compiled_pipeline_count(), 0);

    let cache = gpu.pipeline_cache();
    let mut fx = FxRenderer::with_pipeline_cache(&gpu.device, fmt, FxOptions::default(), cache.as_ref());
    assert_eq!(fx.pipeline_cache().is_some(), cache.is_some());
    assert_eq!(fx.compiled_pipeline_count(), 0);

    let shape = Shape::rounded(8.0, 8.0, 24.0, 24.0, 4.0);
    let glow = Fx::glow(GlowParams::default()).on(shape);
    draw(&gpu, &mut fx, fmt, std::slice::from_ref(&glow), &[]);
    assert_eq!(fx.built_pipelines(), 1);
    assert_eq!(fx.compiled_pipeline_count(), 1);
    // Repeated draw hits cached pipeline; count stays unchanged.
    draw(&gpu, &mut fx, fmt, std::slice::from_ref(&glow), &[]);
    assert_eq!(fx.compiled_pipeline_count(), 1);

    // Enabling fire sim builds its 6 compute pipelines and bumps the monotonic counter.
    fx.set_fire_sim(&gpu.device, true);
    assert_eq!(fx.compiled_pipeline_count(), 7);
    fx.set_fire_sim(&gpu.device, false);
    assert_eq!(fx.compiled_pipeline_count(), 7, "counter must stay monotonic on disable");

    gpu.note_pipeline_compiled();
    gpu.flush_pipeline_cache();
}
