//! Partial frames of a compositor that opted in (`Compositor::partial_frames`): its effect slots,
//! unchanged (`Frame::effects_unchanged`), are painted by its hook only where they reach what the
//! frame redraws, and the picture is the one a whole frame draws.
use super::*;
use crate::{Color, Cx, El, Env, Runtime, effect, el};

const SIZE: (u32, u32) = (200, 100);
/// The rectangle around the swatch that changes (the slot is at 10, 10, 100 x 60).
const SWATCH: [u32; 4] = [140, 10, 40, 40];

#[derive(Clone, Copy)]
struct Scene { hue: f32, backdrop: bool }

fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
    el().w_full().h_full().fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
        .child(effect(1).effect_backdrop(s.backdrop).absolute(10.0, 10.0).size(100.0, 60.0))
        .child(el().absolute(150.0, 20.0).size(20.0, 20.0).fill(crate::oklch(0.7, 0.15, s.hue)))
}

/// A hook that paints its slot's rectangle solid, counting its calls and keeping the last scissor.
struct Paint { pipeline: wgpu::RenderPipeline, calls: usize, scissor: Option<[u32; 4]> }

impl Paint {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("slot paint"),
            source: wgpu::ShaderSource::Wgsl(r#"
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0))[i];
    return vec4(p, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return vec4(0.9, 0.5, 0.2, 1.0); }
"#.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("slot paint"),
            layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: OFFSCREEN_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, calls: 0, scissor: None }
    }
}

/// How a frame is armed: the rectangles, whether for an opted-in compositor, and whether its slots
/// are unchanged.
struct Arm<'a> { rects: &'a [[u32; 4]], compositor: bool, unchanged: bool }

/// Draws `rt`'s frame with `draw_with` (or `draw` when `hooked` is false), armed as `arm` says.
fn frame(gpu: &Gpu, renderer: &mut Renderer, rt: &mut Runtime<Scene>, paint: &mut Paint, arm: Option<Arm<'_>>, hooked: bool) -> (Vec<u8>, Drawn) {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("effect damage target"),
        size: wgpu::Extent3d { width: SIZE.0, height: SIZE.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let readback = rune_staging::Readback::new(&gpu.device, "effect damage readback", SIZE.0, SIZE.1, 4);
    let clear = rt.clear_color();
    renderer.set_fade_stops(rt.fade_stops());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, SIZE);
    if let Some(arm) = arm {
        if arm.compositor { renderer.arm_for_compositor(); }
        renderer.arm_damage(&gpu.device, &gpu.queue, arm.rects, clear, SIZE, OFFSCREEN_FORMAT, true);
        if arm.unchanged { renderer.effects_unchanged(); }
    }
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    if hooked {
        let (pipeline, calls, scissor) = (&paint.pipeline, &mut paint.calls, &mut paint.scissor);
        renderer.draw_with(&mut encoder, &view, clear, &mut |pass, site| {
            *calls += 1;
            *scissor = Some(site.scissor);
            let r = site.instance.rect;
            pass.set_viewport(r[0] - site.origin[0], r[1] - site.origin[1], r[2], r[3], 0.0, 1.0);
            pass.set_pipeline(pipeline);
            pass.draw(0..3, 0..1);
        });
    } else {
        renderer.draw(&mut encoder, &view, clear);
    }
    let drawn = renderer.damage_drawn();
    readback.copy_from(&mut encoder, &texture);
    renderer.submit(&gpu.queue, encoder);
    (readback.read(&gpu.device), drawn)
}

/// The same scene drawn whole, by a renderer of its own.
fn fresh(gpu: &Gpu, scene: Scene) -> Vec<u8> {
    let mut rt = Runtime::new(scene, view, (SIZE.0 as f32, SIZE.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut paint = Paint::new(&gpu.device);
    frame(gpu, &mut renderer, &mut rt, &mut paint, None, true).0
}

/// A runtime and renderer whose kept frame holds the first scene, drawn whole.
fn kept(gpu: &Gpu, backdrop: bool) -> (Runtime<Scene>, Renderer, Paint) {
    let mut rt = Runtime::new(Scene { hue: 30.0, backdrop }, view, (SIZE.0 as f32, SIZE.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut paint = Paint::new(&gpu.device);
    let whole = [[0, 0, SIZE.0, SIZE.1]];
    let (_, drawn) = frame(gpu, &mut renderer, &mut rt, &mut paint, Some(Arm { rects: &whole, compositor: true, unchanged: true }), true);
    assert_eq!(drawn, Ok(KeptDraw::Whole), "the first frame brings the kept frame current");
    (rt, renderer, paint)
}

fn next(rt: &mut Runtime<Scene>) -> Scene {
    rt.update(|s, tx| { s.hue = 200.0; tx.instant(); });
    rt.frame(0.0);
    rt.state
}

#[test]
fn an_opted_in_compositors_unchanged_slots_let_a_frame_redraw_only_what_changed() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (mut rt, mut renderer, mut paint) = kept(&gpu, false);
    let scene = next(&mut rt);
    paint.calls = 0;
    let (picture, drawn) = frame(&gpu, &mut renderer, &mut rt, &mut paint, Some(Arm { rects: &[SWATCH], compositor: true, unchanged: true }), true);
    assert_eq!(drawn, Ok(KeptDraw::Partial), "only the swatch is redrawn");
    assert_eq!(paint.calls, 0, "the slot is outside it: its pixels are kept, the hook isn't called");
    assert!(picture == fresh(&gpu, scene), "the partial frame is the whole frame's picture");

    // A rectangle around the swatch and across the slot: the hook paints the slot inside it only.
    let scene = { rt.update(|s, tx| { s.hue = 90.0; tx.instant(); }); rt.frame(0.0); rt.state };
    let across = [[60, 15, 125, 40]];
    let (picture, drawn) = frame(&gpu, &mut renderer, &mut rt, &mut paint, Some(Arm { rects: &across, compositor: true, unchanged: true }), true);
    assert_eq!(drawn, Ok(KeptDraw::Partial));
    assert_eq!(paint.calls, 1);
    assert_eq!(paint.scissor, Some(across[0]), "the slot's clip (the window) cut to the rectangle: EffectSite::scissor");
    assert!(picture == fresh(&gpu, scene), "the partial frame across the slot is the whole frame's picture");
}

#[test]
fn without_effects_unchanged_or_the_opt_in_a_frame_with_slots_draws_whole() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (mut rt, mut renderer, mut paint) = kept(&gpu, false);
    let scene = next(&mut rt);
    let (picture, drawn) = frame(&gpu, &mut renderer, &mut rt, &mut paint, Some(Arm { rects: &[SWATCH], compositor: true, unchanged: false }), true);
    assert_eq!(drawn, Err("effect"), "slots that may have changed draw the frame whole");
    assert!(picture == fresh(&gpu, scene));

    // A compositor that didn't opt in: draw_with leaves what's armed alone, as it always did.
    let (mut rt, mut renderer, mut paint) = kept(&gpu, false);
    next(&mut rt);
    let (_, drawn) = frame(&gpu, &mut renderer, &mut rt, &mut paint, Some(Arm { rects: &[SWATCH], compositor: false, unchanged: true }), true);
    assert_eq!(drawn, Err("drawn by the compositor"));

    // Renderer::draw has no hook to paint slots with: it draws the frame whole.
    let (mut rt, mut renderer, mut paint) = kept(&gpu, false);
    next(&mut rt);
    let (_, drawn) = frame(&gpu, &mut renderer, &mut rt, &mut paint, Some(Arm { rects: &[SWATCH], compositor: true, unchanged: true }), false);
    assert_eq!(drawn, Err("effect"));
}

#[test]
fn a_slot_that_asks_for_a_backdrop_draws_the_frame_whole() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(Scene { hue: 30.0, backdrop: true }, view, (SIZE.0 as f32, SIZE.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut paint = Paint::new(&gpu.device);
    let whole = [[0, 0, SIZE.0, SIZE.1]];
    let (_, drawn) = frame(&gpu, &mut renderer, &mut rt, &mut paint, Some(Arm { rects: &whole, compositor: true, unchanged: true }), true);
    assert_eq!(drawn, Err("effect"), "a backdrop slot draws the first frame whole too");
    next(&mut rt);
    let (_, drawn) = frame(&gpu, &mut renderer, &mut rt, &mut paint, Some(Arm { rects: &[SWATCH], compositor: true, unchanged: true }), true);
    assert_eq!(drawn, Err("effect"));
}
