//! End-to-end emission, CPU fallback, damage-hazard, `saveLayer` instance-stream, and headless
//! GPU conformance tests for composable `RenderEffectChain` layers (`El::render_effect`,
//! `El::blur_mask`, `El::blur_mask_radius`, and `LAYER_RENDER_EFFECT_PARAM`).

use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene as CpuScene, Target as CpuTarget};
use crate::render::{
    Gpu, Instance, LAYER_RENDER_EFFECT_PARAM, LayerRenderEffectDraw, LayerSpec, OFFSCREEN_FORMAT,
    Offscreen, Renderer, RendererFxAccessExt as _, pack_u64_f32,
};
use crate::{
    BlendMode, BlurStyle, Color, ColorFilter, ColorMatrix, Cx, Env, RenderEffect,
    RenderEffectChain, Runtime, TileMode, el, radius_to_sigma, sigma_to_radius,
};
use rune_paint::{KIND_RECT, NO_CLIP};
use rune_render_core::damaged::{LayerHazards, hazards::check_patched_slots};

fn pixel_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
}

fn max_diff(a: &[u8], b: &[u8], w: u32) -> (u8, u32, u32, [u8; 4], [u8; 4]) {
    let mut best = (0u8, 0u32, 0u32, [0u8; 4], [0u8; 4]);
    for (i, (pa, pb)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
        let d = (0..4).map(|k| pa[k].abs_diff(pb[k])).max().unwrap_or(0);
        if d > best.0 {
            let px = i as u32;
            best = (d, px % w, px / w, [pa[0], pa[1], pa[2], pa[3]], [pb[0], pb[1], pb[2], pb[3]]);
        }
    }
    best
}

fn render_el_rgba(
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &Offscreen,
    chain: RenderEffectChain,
    box_xywh: [f32; 4],
    fill: Color,
    el_opacity: f32,
) -> Vec<u8> {
    struct CaseState {
        chain: RenderEffectChain,
        box_xywh: [f32; 4],
        fill: Color,
        el_opacity: f32,
        w: f32,
        h: f32,
    }
    let (w, h) = (target.width as f32, target.height as f32);
    let mut rt = Runtime::new(
        CaseState { chain, box_xywh, fill, el_opacity, w, h },
        |s, _: &mut Cx<CaseState>| {
            let mut node = el()
                .absolute(s.box_xywh[0], s.box_xywh[1])
                .size(s.box_xywh[2], s.box_xywh[3])
                .fill(s.fill)
                .render_effect(s.chain.clone());
            if s.el_opacity < 1.0 {
                node = node.opacity(s.el_opacity);
            }
            el().size(s.w, s.h).child(node)
        },
        (w, h),
        Env::new(true, 1.0),
    );
    rt.set_transparent(true);
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    renderer.set_srgb_blend(true);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, target, &mut rt);
    target.read(&gpu.device)
}

fn cpu_rect_buf(w: u32, h: u32, xywh: [u32; 4], rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in xywh[1]..(xywh[1] + xywh[3]).min(h) {
        for x in xywh[0]..(xywh[0] + xywh[2]).min(w) {
            let at = ((y * w + x) * 4) as usize;
            buf[at..at + 4].copy_from_slice(&rgba);
        }
    }
    buf
}

#[test]
fn el_render_effect_emission_noop_hazard_and_cpu_scene() {
    // No-op chain and clear_render_effect do not allocate cold visual storage or emit a layer.
    let plain = el().render_effect(RenderEffectChain::new()).clear_render_effect();
    assert!(plain.vis.cold.get().is_none());

    let mut rt_empty = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el()
                .size(64.0, 64.0)
                .child(el().size(20.0, 20.0).blur_mask(BlurStyle::Outer, 3.0))
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_empty.frame(0.0);
    assert!(
        rt_empty.layer_render_effects().is_empty(),
        "empty render-effect container must not leave an orphan LayerRenderEffectDraw"
    );

    let mut rt = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el().size(64.0, 64.0).child(
                el()
                    .key("fx")
                    .absolute(20.0, 20.0)
                    .size(20.0, 20.0)
                    .fill(Color::srgb(0xFF0000))
                    .blur_mask_radius(BlurStyle::Outer, 4.0),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    assert_eq!(rt.layer_render_effects().len(), 1);
    let draw = &rt.layer_render_effects()[0];
    let marker = rt.instances[draw.layer_instance as usize];
    assert_eq!(marker.params[3], LAYER_RENDER_EFFECT_PARAM);
    assert_eq!(marker.uv, pack_u64_f32(draw.state_hash));
    assert!((sigma_to_radius(radius_to_sigma(4.0)) - 4.0).abs() < 1e-4);

    // Default CPU-first scene escalates to GPU; opt-in software_effects renders the outer mask.
    let mut painter = CpuPainter::new(1);
    let mut pixels = vec![0u8; 64 * 64 * 4];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4])
        .spatial_nodes(rt.spatial_nodes());
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::ElementShader));
    assert_eq!(
        painter.paint(&scene, &mut CpuTarget::new(&mut pixels, 64, 64)).unwrap_err(),
        NeedsGpu::ElementShader,
    );
    let sw_scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4])
        .spatial_nodes(rt.spatial_nodes())
        .software_effects(true)
        .layer_render_effects(rt.layer_render_effects());
    assert_eq!(sw_scene.needs_gpu(), None);
    painter.paint(&sw_scene, &mut CpuTarget::new(&mut pixels, 64, 64)).unwrap();
    // Inside (30, 30) is transparent for Outer; just outside (18, 30) has blurred halo.
    assert_eq!(pixel_at(&pixels, 64, 30, 30)[3], 0);
    assert!(pixel_at(&pixels, 64, 18, 30)[3] > 10);

    // Damage hazard rejects patching a LAYER_RENDER_EFFECT_PARAM slot.
    let mut m = Instance::begin_layer([20.0, 20.0, 20.0, 20.0], [0.0, 0.0, 64.0, 64.0], LayerSpec::default());
    m.params[3] = LAYER_RENDER_EFFECT_PARAM;
    let insts = [m, Instance::end_layer()];
    assert_eq!(check_patched_slots(&[0], &insts, Some(&insts), &LayerHazards::default()), Err("layer"));

    // ScaledPaint at 2x doubles spatial parameters and reach.
    let scaled = rt.paint_at_scale(2.0).unwrap();
    assert_eq!(scaled.layer_render_effects.len(), 1);
    let expected_sigma = radius_to_sigma(4.0) * 2.0;
    assert_eq!(
        scaled.layer_render_effects[0].effect.steps,
        vec![RenderEffect::blur_mask(BlurStyle::Outer, expected_sigma)]
    );

    // Subtree capture preserves LayerRenderEffectDraw without mutating the live frame.
    let live_before = rt.layer_render_effects().to_vec();
    let cap = rt.core_mut().prepare_subtree_capture("fx").unwrap();
    assert_eq!(cap.layer_render_effects.len(), 1);
    assert_eq!(rt.layer_render_effects(), live_before.as_slice());
}

#[test]
fn gpu_el_blur_mask_styles_conformance() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !rune_render_fx::layers::filter::can_compile_runtime_wgsl(&gpu.device) {
        return;
    }
    let (w, h) = (64u32, 64u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, w, h);
    let src = cpu_rect_buf(w, h, [20, 20, 24, 24], [255, 255, 255, 255]);
    let radius = 4.0;

    let mut rendered = Vec::new();
    for style in [BlurStyle::Normal, BlurStyle::Solid, BlurStyle::Outer, BlurStyle::Inner] {
        let chain = RenderEffectChain::new().then(RenderEffect::blur_mask_radius(style, radius));
        let gpu_px = render_el_rgba(&gpu, &mut renderer, &target, chain.clone(), [20.0, 20.0, 24.0, 24.0], Color::WHITE, 1.0);
        let cpu_px = chain.apply_rgba_premul_u8(&src, w, h, true);
        let (diff, x, y, gp, cp) = max_diff(&gpu_px, &cpu_px, w);
        assert!(diff <= 3, "{style:?}: GPU vs CPU max diff {diff} > 3 at ({x},{y}) gpu={gp:?} cpu={cp:?}");
        rendered.push(gpu_px);
    }
    let [normal, solid, outer, inner] = [&rendered[0], &rendered[1], &rendered[2], &rendered[3]];
    // Inside edge (20, 32) and outside edge (18, 32).
    assert!(pixel_at(normal, w, 20, 32)[3] < 255 && pixel_at(normal, w, 20, 32)[3] > 50);
    assert!(pixel_at(normal, w, 18, 32)[3] > 10);
    assert_eq!(pixel_at(solid, w, 20, 32)[3], 255);
    assert!(pixel_at(solid, w, 18, 32)[3] > 10);
    assert_eq!(pixel_at(outer, w, 20, 32)[3], 0);
    assert!(pixel_at(outer, w, 18, 32)[3] > 10);
    assert!(pixel_at(inner, w, 20, 32)[3] > 50 && pixel_at(inner, w, 20, 32)[3] < 255);
    assert_eq!(pixel_at(inner, w, 18, 32)[3], 0);
}

#[test]
fn gpu_el_render_effect_shadow_offset_color_clip_alpha_and_android_chain() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !rune_render_fx::layers::filter::can_compile_runtime_wgsl(&gpu.device) {
        return;
    }
    let (w, h) = (96u32, 96u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, w, h);
    let bx = [28.0, 28.0, 24.0, 24.0];
    let fill = Color::srgb(0xE06020);
    let src = cpu_rect_buf(w, h, [28, 28, 24, 24], [0xE0, 0x60, 0x20, 0xFF]);

    let cases: Vec<(&str, RenderEffectChain, u8)> = vec![
        (
            "drop_shadow",
            RenderEffectChain::new().then(RenderEffect::DropShadow {
                dx: 5.0,
                dy: 6.0,
                sigma_x: 2.5,
                sigma_y: 2.5,
                color: [0.0, 0.0, 0.8, 0.8],
                shadow_only: false,
            }),
            3,
        ),
        (
            "offset",
            RenderEffectChain::new().then(RenderEffect::Offset { dx: 6.0, dy: -4.0 }),
            2,
        ),
        (
            "color_filter",
            RenderEffectChain::new().then(RenderEffect::ColorFilter(
                ColorFilter::Matrix(ColorMatrix::saturate(0.25)).then(ColorFilter::Blend {
                    color: [0.0, 0.3, 0.2, 0.4],
                    mode: BlendMode::SrcAtop,
                }),
            )),
            3,
        ),
        (
            "clip_to_layer",
            RenderEffectChain::new()
                .then(RenderEffect::Blur { sigma_x: 4.0, sigma_y: 4.0, tile: TileMode::Decal })
                .clip([0.0, 0.0, 24.0, 24.0]),
            3,
        ),
        (
            "layer_alpha",
            RenderEffectChain::new()
                .then(RenderEffect::Offset { dx: 2.0, dy: 2.0 })
                .alpha(0.5),
            2,
        ),
        (
            "android_blur_offset_color_shadow",
            RenderEffectChain::new()
                .then(RenderEffect::blur_radius(3.0, 2.0, TileMode::Decal))
                .then(RenderEffect::Offset { dx: 3.0, dy: -2.0 })
                .then(RenderEffect::ColorFilter(ColorFilter::Matrix(ColorMatrix::contrast(1.15))))
                .then(RenderEffect::DropShadow {
                    dx: 4.0,
                    dy: 5.0,
                    sigma_x: 2.0,
                    sigma_y: 2.0,
                    color: [0.0, 0.0, 0.0, 0.7],
                    shadow_only: false,
                })
                .clip([-4.0, -4.0, 32.0, 32.0])
                .alpha(0.8),
            5,
        ),
        (
            "blend_and_compose",
            RenderEffectChain::new().then(RenderEffect::blend(
                RenderEffectChain::new().then(RenderEffect::compose(
                    RenderEffect::Offset { dx: -4.0, dy: 0.0 },
                    RenderEffect::Blur { sigma_x: 2.0, sigma_y: 2.0, tile: TileMode::Decal },
                )),
                RenderEffectChain::new()
                    .then(RenderEffect::Offset { dx: 4.0, dy: 0.0 })
                    .then(RenderEffect::ColorFilter(ColorFilter::Matrix(ColorMatrix::invert(1.0)))),
                BlendMode::Normal,
            )),
            4,
        ),
    ];

    for (name, chain, tol) in &cases {
        let gpu_px = render_el_rgba(&gpu, &mut renderer, &target, chain.clone(), bx, fill, 1.0);
        // Shift element-local clip_rect into full-canvas coordinates for the CPU reference.
        let cpu_chain = chain.with_clip_offset(bx[0], bx[1]);
        let cpu_px = cpu_chain.apply_rgba_premul_u8(&src, w, h, true);
        let (diff, x, y, gp, cp) = max_diff(&gpu_px, &cpu_px, w);
        assert!(diff <= *tol, "{name}: GPU vs CPU max diff {diff} > {tol} at ({x},{y}) gpu={gp:?} cpu={cp:?}");
        if *name == "clip_to_layer" {
            // Strictly transparent outside [28..52, 28..52].
            assert_eq!(pixel_at(&gpu_px, w, 27, 40), [0, 0, 0, 0]);
            assert_eq!(pixel_at(&gpu_px, w, 52, 40), [0, 0, 0, 0]);
            assert!(pixel_at(&gpu_px, w, 28, 40)[3] > 50);
        }
    }

    // Two render-effect layers of different sizes in one frame share ScratchPool without clobbering
    // the smaller layer's bind groups.
    let mut rt_multi = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el()
                .size(96.0, 96.0)
                .child(
                    el()
                        .absolute(8.0, 8.0)
                        .size(12.0, 12.0)
                        .fill(Color::srgb(0xFF0000))
                        .blur_mask(BlurStyle::Outer, 2.0),
                )
                .child(
                    el()
                        .absolute(48.0, 48.0)
                        .size(28.0, 28.0)
                        .fill(Color::srgb(0x00FF00))
                        .blur_mask(BlurStyle::Outer, 3.0),
                )
        },
        (96.0, 96.0),
        Env::new(true, 1.0),
    );
    rt_multi.set_transparent(true);
    rt_multi.set_srgb_blend(true);
    rt_multi.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_multi);
    let multi_px = target.read(&gpu.device);
    assert_eq!(pixel_at(&multi_px, w, 14, 14)[3], 0);
    assert!(pixel_at(&multi_px, w, 6, 14)[0] > 10);
    assert_eq!(pixel_at(&multi_px, w, 62, 62)[3], 0);
    assert!(pixel_at(&multi_px, w, 46, 62)[1] > 10);

    // An empty-layer frame releases auxiliary scratch and the shared blur pool.
    let mut rt_plain = Runtime::new(
        (),
        |_, _: &mut Cx<()>| el().size(96.0, 96.0).fill(Color::BLACK),
        (96.0, 96.0),
        Env::new(true, 1.0),
    );
    rt_plain.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_plain);
    let fx = renderer.core.layers_fx();
    assert_eq!(fx.render_effect.as_ref().map_or(0, |r| r.aux_bytes()), 0);
    assert!(fx.blur_pool.is_empty());
}

#[test]
fn gpu_save_layer_instance_stream_with_layer_alpha_and_clamp_blur() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !rune_render_fx::layers::filter::can_compile_runtime_wgsl(&gpu.device) {
        return;
    }
    let (w, h) = (64u32, 64u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_srgb_blend(true);
    let target = Offscreen::new(&gpu.device, w, h);
    let mut atlas = crate::text::Atlas::new();

    // Direct saveLayer instance stream: Clamp blur on a solid box keeps full edge alpha (not
    // faded by transparent padding), scaled by LayerSpec::opacity = 0.5.
    let box_rect = [16.0, 16.0, 32.0, 32.0];
    let chain = RenderEffectChain::new().then(RenderEffect::Blur {
        sigma_x: 4.0,
        sigma_y: 4.0,
        tile: TileMode::Clamp,
    });
    let draw = LayerRenderEffectDraw::new(0, box_rect, chain).unwrap();
    let mut begin = Instance::begin_layer(
        box_rect,
        [0.0, 0.0, w as f32, h as f32],
        LayerSpec { opacity: 0.5, ..LayerSpec::default() },
    );
    draw.tag_marker(&mut begin);
    let rect = Instance {
        rect: box_rect,
        fill: [1.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..bytemuck::Zeroable::zeroed()
    };
    let insts = [begin, rect, Instance::end_layer()];
    rune_core::render_used::mark_layer_effects();
    renderer.set_layer_render_effects(&[draw]);
    renderer.core.prepare_offscreen_instances(&gpu.device, &gpu.queue, &mut atlas, &insts, (w, h));
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    target.copy(&mut enc);
    gpu.queue.submit([enc.finish()]);
    let px = target.read(&gpu.device);
    let edge = pixel_at(&px, w, 16, 32);
    assert!((edge[0] as i32 - 128).abs() <= 3 && (edge[3] as i32 - 128).abs() <= 3, "edge={edge:?}");
    assert_eq!(pixel_at(&px, w, 15, 32), [0, 0, 0, 0]);
}

#[test]
fn gpu_el_grayscale_and_color_matrix_filter_untinted_raster_images() {
    use crate::{Pixels, SurfaceFit, col};

    let Some(gpu) = Gpu::test_headless() else { return };
    if !rune_render_fx::layers::filter::can_compile_runtime_wgsl(&gpu.device) {
        return;
    }
    let photo = Pixels::new();
    photo.set(8, 8, [204, 51, 102, 255].repeat(64));
    let expected_luma = (0.2126 * 204.0 + 0.7152 * 51.0 + 0.0722 * 102.0_f32).round() as i32;

    let (w, h) = (32u32, 96u32);
    let mut rt = Runtime::new(
        photo,
        |p, _: &mut Cx<Pixels>| {
            col()
                .size(32.0, 96.0)
                .child(el().size(32.0, 32.0).pixels_fit(p, SurfaceFit::Fill).grayscale(1.0))
                .child(el().size(32.0, 32.0).pixels_fit(p, SurfaceFit::Fill).grayscale(0.0))
                .child(
                    el().size(32.0, 32.0)
                        .color_matrix(ColorMatrix::invert(1.0))
                        .child(el().size(32.0, 32.0).pixels_fit(p, SurfaceFit::Fill)),
                )
        },
        (w as f32, h as f32),
        Env::new(true, 1.0),
    );
    rt.set_transparent(true);
    rt.set_srgb_blend(true);
    rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_srgb_blend(true);
    let target = Offscreen::new(&gpu.device, w, h);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let px = target.read(&gpu.device);

    let grey = pixel_at(&px, w, 16, 16);
    assert!(grey[0].abs_diff(grey[1]) <= 1 && grey[1].abs_diff(grey[2]) <= 1, "grey={grey:?}");
    assert!((grey[0] as i32 - expected_luma).abs() <= 2 && grey[3] == 255, "grey={grey:?}");

    let raw = pixel_at(&px, w, 16, 48);
    assert!((raw[0] as i32 - 204).abs() <= 1 && (raw[1] as i32 - 51).abs() <= 1 && (raw[2] as i32 - 102).abs() <= 1 && raw[3] == 255, "raw={raw:?}");

    let inv = pixel_at(&px, w, 16, 80);
    assert!((inv[0] as i32 - 51).abs() <= 2 && (inv[1] as i32 - 204).abs() <= 2 && (inv[2] as i32 - 153).abs() <= 2 && inv[3] == 255, "inv={inv:?}");
}
