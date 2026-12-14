use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::{
    AnimPlayback, Color, Cx, ElementShader, Env, GridRow, LiveShape, LottieAnimation,
    LottieControl, Runtime, ShaderSpec, ShaderStatus, Shape, TextStyle, Track, Transform2D,
    VectorFit, VectorGroup, VectorPlayer, VectorScene, VectorShape, canvas, canvas_live,
    canvas_vector, canvas_vector_fit, canvas_with, el, grid, lottie, lottie_static,
};

const INVERT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
"#;

const MINIMAL_LOTTIE_JSON: &str = r#"{
  "v": "5.12.2",
  "nm": "Hook Test",
  "fr": 60,
  "ip": 0,
  "op": 60,
  "w": 100,
  "h": 100,
  "layers": [
    {
      "ty": 4,
      "nm": "Square",
      "ip": 0,
      "op": 60,
      "st": 0,
      "ks": {
        "p": { "a": 0, "k": [50, 50] },
        "a": { "a": 0, "k": [0, 0] },
        "s": { "a": 0, "k": [100, 100] },
        "r": { "a": 0, "k": 0 },
        "o": { "a": 0, "k": 100 }
      },
      "shapes": [
        { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
        { "ty": "fl", "c": { "a": 0, "k": [1, 1, 1, 1] }, "o": { "a": 0, "k": 100 } }
      ]
    }
  ]
}"#;

#[test]
fn unregistered_hook_slot_dispatches_as_noop_and_first_registration_wins() {
    let slot: HookSlot<fn(u32) -> u32> = HookSlot::new();
    assert!(slot.get().is_none(), "fresh slot starts unregistered");

    let calls = AtomicUsize::new(0);
    if let Some(f) = slot.get() {
        calls.fetch_add(f(1) as usize, Ordering::Relaxed);
    }
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "unregistered hook dispatch must be a no-op with zero panics"
    );

    fn add_one(v: u32) -> u32 {
        v + 1
    }
    fn add_hundred(v: u32) -> u32 {
        v + 100
    }

    slot.register(add_one);
    assert_eq!(slot.get().map(|f| f(41)), Some(42));

    // Subsequent registrations are idempotent no-ops (OnceLock semantics).
    slot.register(add_hundred);
    assert_eq!(slot.get().map(|f| f(41)), Some(42));
}

#[test]
fn vector_shape_lottie_and_grid_constructors_register_and_render_identically() {
    let shape = Shape::new().rect([0.0, 0.0, 24.0, 24.0], Color::WHITE);
    let _ = el().size(24.0, 24.0).shape(shape.clone());
    assert!(
        vector().is_some(),
        "El::shape must register the vector subsystem hook"
    );

    // 1. Static canvas + shape_with emit geometry through the hook.
    let mut rt_static = Runtime::new(
        shape.clone(),
        |s: &Shape, _: &mut Cx<Shape>| {
            el().size(80.0, 40.0)
                .child(canvas(s.clone()).size(24.0, 24.0))
                .child(
                    canvas_with(|size, _| {
                        Shape::new().rect([0.0, 0.0, size[0], size[1]], Color::WHITE)
                    })
                    .size(20.0, 20.0),
                )
        },
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    rt_static.frame(0.0);
    assert!(
        rt_static.instances.len() >= 2,
        "canvas and canvas_with must emit shape instances via VectorHooks"
    );

    // 2. VectorScene + Lottie constructors emit geometry identically.
    let scene = Arc::new(
        VectorScene::new(100.0, 100.0).group(
            VectorGroup::new()
                .transform(
                    Track::at(0.0, Transform2D::new().translated([0.0, 0.0]))
                        .linear(1.0, Transform2D::new().translated([30.0, 0.0])),
                )
                .shape(VectorShape::rect([0.0, 0.0, 20.0, 20.0]).fill_color(Color::WHITE)),
        ),
    );
    let mut rt_vec = Runtime::new(
        Arc::clone(&scene),
        |s: &Arc<VectorScene>, _: &mut Cx<Arc<VectorScene>>| {
            el().size(200.0, 100.0)
                .child(canvas_vector(s, 0.5).size(100.0, 100.0))
                .child(canvas_vector_fit(Arc::clone(s), 0.0, VectorFit::Contain).size(100.0, 100.0))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_vec.frame(0.0);
    assert!(
        rt_vec.instances.len() >= 2,
        "canvas_vector and canvas_vector_fit must emit instances via VectorHooks"
    );

    // 3. LiveShape updates splice cleanly through VectorHooks.
    let live = LiveShape::default();
    let mut player = VectorPlayer::new(scene).with_playback(AnimPlayback::play().once());
    assert!(player.step_and_sync(0.0, false, true, &live).changed);
    let mut rt_live = Runtime::new(
        live.clone(),
        |l: &LiveShape, _: &mut Cx<LiveShape>| canvas_live(l).size(100.0, 100.0),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_live.frame(0.0);
    let x0 = rt_live.instances[0].rect[0];
    assert!(player.step_and_sync(0.5, false, true, &live).changed);
    rt_live.frame(0.5);
    let x1 = rt_live.instances[0].rect[0];
    assert!(
        x1 > x0 + 10.0,
        "LiveShape active splice must advance x from {x0} to ~15, got {x1}"
    );

    // 4. Lottie constructors render via VectorHooks.
    let anim = Arc::new(LottieAnimation::from_json_str(MINIMAL_LOTTIE_JSON).expect("valid lottie"));
    let ctrl = LottieControl::new(Arc::clone(&anim));
    let mut rt_lottie = Runtime::new(
        (ctrl, anim),
        |(c, a): &(LottieControl, Arc<LottieAnimation>), _: &mut Cx<_>| {
            el().size(200.0, 100.0)
                .child(lottie(c).size(100.0, 100.0))
                .child(lottie_static(Arc::clone(a), 0.25, VectorFit::Contain).size(100.0, 100.0))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_lottie.frame(0.0);
    assert!(
        rt_lottie.instances.len() >= 2,
        "lottie and lottie_static must emit instances via VectorHooks"
    );

    // 5. GridRow::shape renders overlay vector strokes through VectorHooks.
    let row = Rc::new(
        GridRow::new("abc", Vec::new(), TextStyle::new(13.0, 400.0))
            .shape(Shape::new().rect([0.0, 0.0, 16.0, 4.0], Color::WHITE)),
    );
    let mut rt_grid = Runtime::new(
        row,
        |r: &Rc<GridRow>, _: &mut Cx<Rc<GridRow>>| grid(10, 8.0, 16.0, vec![Rc::clone(r)]).size(80.0, 32.0),
        (80.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_grid.frame(0.0);
    assert!(
        !rt_grid.instances.is_empty(),
        "GridRow::shape must paint overlay geometry via VectorHooks"
    );
}

#[test]
fn shader_constructors_register_shader_hook_and_emit_draw_identically() {
    let spec = ShaderSpec::new(INVERT_WGSL);
    let elem_shader = ElementShader::new(&spec).uniform_f32(0.75);
    assert!(
        shader().is_some(),
        "ElementShader::new must register the shader subsystem hook"
    );

    let mut rt = Runtime::new(
        (spec.clone(), elem_shader),
        |(s, sh): &(ShaderSpec, ElementShader), cx: &mut Cx<_>| {
            let key = match cx.shader_status(s) {
                ShaderStatus::Pending => "pending",
                ShaderStatus::Ready => "ready",
                ShaderStatus::Failed => "failed",
            };
            el().key(key)
                .size(32.0, 32.0)
                .fill(Color::WHITE)
                .shader(sh.clone())
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.find("pending").is_some());
    assert_eq!(
        rt.core().element_shaders().len(),
        1,
        "El::shader must emit an ElementShaderDraw via ShaderHooks"
    );
    assert_eq!(rt.core().element_shaders()[0].spec, spec);

    rt.set_shader_status(&spec, ShaderStatus::Ready);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("ready").is_some(),
        "Cx::shader_status rebuilds cleanly after Runtime::set_shader_status"
    );
}

#[cfg(feature = "media")]
#[test]
fn video_and_native_surface_register_video_hook_and_emit_surface_draw() {
    use crate::{NativeSurface, SurfaceFit, Video};

    let surf = NativeSurface::new();
    let _ = el()
        .size(40.0, 20.0)
        .native_surface(&surf, SurfaceFit::Fit);
    assert!(
        video().is_some(),
        "El::native_surface must register the video subsystem hook"
    );

    let mut rt_surf = Runtime::new(
        surf,
        |s: &NativeSurface, _: &mut Cx<NativeSurface>| {
            el().key("surf")
                .size(40.0, 20.0)
                .native_surface(s, SurfaceFit::Fit)
        },
        (40.0, 20.0),
        Env::new(true, 1.0),
    );
    rt_surf.frame(0.0);
    assert_eq!(
        rt_surf.surfaces.len(),
        1,
        "El::native_surface must emit SurfaceDraw via VideoHooks"
    );
    assert!(!rt_surf.core().has_pull_video_surface());

    let clip = Video::file("/nonexistent/hook-test.mp4");
    let mut rt_vid = Runtime::new(
        clip,
        |v: &Video, _: &mut Cx<Video>| {
            el().key("clip")
                .size(32.0, 18.0)
                .video(v, SurfaceFit::Fit)
        },
        (32.0, 18.0),
        Env::new(true, 1.0),
    );
    rt_vid.frame(0.0);
    assert_eq!(
        rt_vid.surfaces.len(),
        1,
        "El::video must emit SurfaceDraw via VideoHooks"
    );
    assert!(rt_vid.core().has_pull_video_surface());
    assert_eq!(rt_vid.core().videos().len(), 1);

    // Direct Runtime::surfaces / surfaces_mut access also registers VideoHooks.
    let mut rt_direct = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().size(16.0, 16.0),
        (16.0, 16.0),
        Env::new(true, 1.0),
    );
    assert!(rt_direct.surfaces().is_empty());
    assert!(rt_direct.surfaces_mut().is_empty());
    assert!(video().is_some());
}

#[test]
fn element_shader_and_compositor_builders_register_metal_wgsl_compiler() {
    struct NoopCompositor;
    impl crate::compose::Compositor<()> for NoopCompositor {
        fn render(&mut self, _f: &mut crate::compose::Frame<'_, ()>) {}
    }

    struct NoopEffectCompositor;
    impl crate::compose::EffectCompositor for NoopEffectCompositor {
        fn render(&mut self, _f: &mut crate::compose::PaintFrame<'_>) {}
    }

    let _shader = ElementShader::new(INVERT_WGSL);
    let _app = crate::App::new(crate::AppSpec::new("hook", (32.0, 32.0), || (), |_, _| el()))
        .compositor(NoopCompositor);
    let _eff = crate::App::new(crate::AppSpec::new("hook-eff", (32.0, 32.0), || (), |_, _| el()))
        .effect_compositor(NoopEffectCompositor);
    let _shared = crate::SharedWindowSpec::new("shared", "Shared", (32.0, 32.0), |_, _| el())
        .compositor(NoopCompositor);
    let _overlay = crate::OverlaySpec::new("overlay", (32.0, 32.0), |_, _| el())
        .compositor(NoopCompositor);

    #[cfg(all(target_vendor = "apple", feature = "metal-backend", feature = "metal-wgsl-compiler"))]
    assert!(
        crate::gpu::metal::wgsl_compiler_registered(),
        "ElementShader and Compositor builders must register the native Metal WGSL compiler hook"
    );
}
