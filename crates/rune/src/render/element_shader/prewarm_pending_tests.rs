use std::mem::size_of;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

#[cfg(not(target_arch = "wasm32"))]
use super::super::pipelines::cache as pipeline_cache;
#[cfg(not(target_arch = "wasm32"))]
use crate::color::srgb_decode;
#[cfg(not(target_arch = "wasm32"))]
use crate::live::Wake;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
#[cfg(not(target_arch = "wasm32"))]
use crate::{App, AppSpec, OverlaySpec, SharedWindowSpec, WindowSpec};
#[cfg(not(target_arch = "wasm32"))]
use crate::row;
use crate::{Color, Cx, El, ElementShader, Env, Runtime, ShaderPending, ShaderSpec, Tx, el};

const REVEAL_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample(in.uv);
    return c * rune_param(0u);
}
"#;

#[cfg(not(target_arch = "wasm32"))]
const INVERT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
"#;

const TINT_GREEN_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(0.0, 1.0, 0.0, c.a));
}
"#;

#[cfg(not(target_arch = "wasm32"))]
fn srgb_color(r: f32, g: f32, b: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a: 1.0 }
}

#[cfg(not(target_arch = "wasm32"))]
fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

#[cfg(not(target_arch = "wasm32"))]
fn assert_rgba_near(actual: [u8; 4], expected: [u8; 4], tol: u8, label: &str) {
    for ch in 0..4 {
        let diff = actual[ch].abs_diff(expected[ch]);
        assert!(
            diff <= tol,
            "{label}: channel {ch} actual={actual:?} expected={expected:?} (diff {diff} > {tol})",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn counting_wake() -> (Arc<Wake>, Arc<AtomicUsize>, mpsc::Receiver<()>) {
    let count = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel();
    let c = Arc::clone(&count);
    let tx = Mutex::new(tx);
    let wake = Wake::new(Arc::new(move || {
        c.fetch_add(1, Ordering::AcqRel);
        if let Ok(guard) = tx.lock() {
            guard.send(()).ok();
        }
    }));
    (wake, count, rx)
}

#[test]
fn hot_struct_sizes_stay_within_invariants() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
        assert!(size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes, got {}", size_of::<Tx>());
    }
    assert_eq!(size_of::<ShaderPending>(), 1);
}

#[test]
fn element_shader_pending_defaults_unshaded_and_propagates_to_draw_descriptor() {
    let spec = ShaderSpec::new(REVEAL_WGSL);
    let default_shader = ElementShader::new(&spec).uniform_f32(0.0);
    assert_eq!(default_shader.pending_mode(), ShaderPending::Unshaded);

    let hidden_via_enum = ElementShader::new(&spec).pending(ShaderPending::Hidden);
    assert_eq!(hidden_via_enum.pending_mode(), ShaderPending::Hidden);

    let hidden_via_helper = ElementShader::new(&spec).hide_while_compiling();
    assert_eq!(hidden_via_helper.pending_mode(), ShaderPending::Hidden);
    assert_ne!(default_shader, hidden_via_helper);

    let draw_unshaded = super::ElementShaderDraw::new(
        0,
        spec.clone(),
        [32.0, 32.0],
        [0.0, 0.0, 32.0, 32.0],
        1.0,
        0.0,
        [[0.0; 4]; 16],
        0,
    );
    let draw_hidden = draw_unshaded.clone().with_pending(ShaderPending::Hidden);
    assert_eq!(draw_unshaded.pending, ShaderPending::Unshaded);
    assert_eq!(draw_hidden.pending, ShaderPending::Hidden);
    assert_ne!(
        draw_unshaded.state_hash, draw_hidden.state_hash,
        "switching ShaderPending must change ElementShaderDraw::state_hash",
    );

    let mut rt = Runtime::new(
        spec,
        |spec: &ShaderSpec, _: &mut Cx<ShaderSpec>| {
            el().size(64.0, 64.0).child(
                el().size(32.0, 32.0)
                    .fill(Color::WHITE)
                    .shader(ElementShader::new(spec).uniform_f32(0.0).hide_while_compiling()),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().element_shaders().len(), 1);
    assert_eq!(rt.core().element_shaders()[0].pending, ShaderPending::Hidden);
}

#[test]
fn tx_prewarm_shader_latches_deduplicates_and_clears_on_take() {
    let a = ShaderSpec::new(REVEAL_WGSL);
    let b = ShaderSpec::new(TINT_GREEN_WGSL);
    let a_cl = a.clone();
    let b_cl = b.clone();

    let mut rt = Runtime::new(
        (a_cl, b_cl),
        |_: &(ShaderSpec, ShaderSpec), _: &mut Cx<(ShaderSpec, ShaderSpec)>| el().size(32.0, 32.0),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|state, _dt, tx| {
        tx.prewarm_shader(&state.0);
        tx.prewarm_shaders([state.0.clone(), state.1.clone()]);
        false
    });
    rt.frame(0.0);

    let drained = rt.core().take_prewarm_shaders();
    assert_eq!(drained, vec![a, b], "Tx prewarm shaders must deduplicate preserving order");
    assert!(
        rt.core().take_prewarm_shaders().is_empty(),
        "second take_prewarm_shaders must be empty",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn app_window_shared_and_overlay_prewarm_shaders_inherit_dedup_and_override() {
    let a = ShaderSpec::new(REVEAL_WGSL);
    let b = ShaderSpec::new(TINT_GREEN_WGSL);
    let mk_spec = || AppSpec::new("Test", (320.0, 240.0), || (), |_, _| el());

    let app_default = App::new(mk_spec());
    assert!(app_default.prewarm_shaders.is_empty());

    let mut app = App::new(mk_spec());
    let _ov_before = app.overlay(OverlaySpec::new("before", (80.0, 40.0), |_: &(), _| el()), ());
    let _ov_override = app.overlay(
        OverlaySpec::new("override", (80.0, 40.0), |_: &(), _| el())
            .prewarm_shaders([b.clone(), b.clone()]),
        (),
    );
    let _ov_opt_out = app.overlay(
        OverlaySpec::new("opt-out", (80.0, 40.0), |_: &(), _| el()).prewarm_shaders([]),
        (),
    );
    app = app.prewarm_shaders([a.clone(), a.clone(), b.clone()]);
    let _ov_after = app.overlay(OverlaySpec::new("after", (80.0, 40.0), |_: &(), _| el()), ());

    assert_eq!(app.prewarm_shaders, vec![a.clone(), b.clone()]);
    assert_eq!(
        app.overlays[0].prewarm_shaders(),
        &[a.clone(), b.clone()],
        "overlay added before App::prewarm_shaders must inherit",
    );
    assert_eq!(
        app.overlays[1].prewarm_shaders(),
        &[b.clone()],
        "OverlaySpec::prewarm_shaders must override and not be clobbered by App::prewarm_shaders",
    );
    assert!(
        app.overlays[2].prewarm_shaders().is_empty(),
        "OverlaySpec::prewarm_shaders([]) must opt out of inheriting App::prewarm_shaders",
    );
    assert_eq!(
        app.overlays[3].prewarm_shaders(),
        &[a.clone(), b.clone()],
        "overlay added after App::prewarm_shaders must inherit",
    );

    let win = WindowSpec::new("secondary", mk_spec()).prewarm_shaders([a.clone(), a.clone()]);
    assert_eq!(win.app.prewarm_shaders, vec![a.clone()]);

    let shared_defaults = crate::app::shared_runtime::SharedWindowDefaults::from_app(&app);
    assert_eq!(shared_defaults.prewarm_shaders, vec![a.clone(), b.clone()]);
    let shared_override =
        SharedWindowSpec::new("sec", "Secondary", (200.0, 120.0), |_: &(), _| el())
            .prewarm_shaders([b.clone()]);
    assert_eq!(shared_override.prewarm_shaders.as_deref(), Some(&[b.clone()][..]));

    // Dynamic `AppHandle::overlay` builder path via `OverlayDefaults`.
    let ov_defaults = crate::overlay::headless::overlay_defaults_from_app(&app);
    assert_eq!(ov_defaults.prewarm_shaders, vec![a.clone(), b.clone()]);
    let (builder_inherit, _h1) = crate::overlay::make_pending_overlay(|| {
        (OverlaySpec::new("dyn-inherit", (80.0, 40.0), |_: &(), _| el()), ())
    });
    let built_inherit = builder_inherit(&ov_defaults).expect("built dynamic overlay");
    assert_eq!(built_inherit.prewarm_shaders(), &[a.clone(), b.clone()]);

    let b_dyn = b.clone();
    let (builder_override, _h2) = crate::overlay::make_pending_overlay(move || {
        (
            OverlaySpec::new("dyn-override", (80.0, 40.0), |_: &(), _| el())
                .prewarm_shaders([b_dyn]),
            (),
        )
    });
    let built_override = builder_override(&ov_defaults).expect("built dynamic overlay override");
    assert_eq!(built_override.prewarm_shaders(), &[b]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_pending_hidden_skips_layer_and_nested_children_while_unshaded_keeps_default() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let spec_hidden = ShaderSpec::new(INVERT_WGSL);
    let spec_unshaded = ShaderSpec::new(TINT_GREEN_WGSL);

    #[derive(Clone)]
    struct State {
        hidden: ShaderSpec,
        unshaded: ShaderSpec,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        row()
            .size(96.0, 64.0)
            .padding(8.0)
            .gap(16.0)
            // Left box [8..40, 8..40]: ShaderPending::Hidden with a nested opacity child layer
            // at [12..28, 12..28].
            .child(
                el().size(32.0, 32.0)
                    .padding(4.0)
                    .fill(srgb_color(0.2, 0.4, 0.8))
                    .shader(ElementShader::new(&s.hidden).hide_while_compiling())
                    .child(
                        el().size(16.0, 16.0)
                            .opacity(0.9)
                            .fill(srgb_color(1.0, 0.0, 0.0)),
                    ),
            )
            // Right box [56..88, 8..40]: default ShaderPending::Unshaded.
            .child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(0.0, 0.0, 1.0))
                    .shader(ElementShader::new(&s.unshaded)),
            )
    }

    let mut rt = Runtime::new(
        State { hidden: spec_hidden, unshaded: spec_unshaded },
        view,
        (96.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    rt.frame(0.0);

    let (wake, _wakes, wake_rx) = counting_wake();
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Mutex::new(entered_tx);
    let release = Arc::new(AtomicBool::new(false));
    let rel_w = Arc::clone(&release);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_frame_wake(&wake);
    renderer.element_shader_worker.set_on_compile_start(Some(Arc::new(move |_key, cancel| {
        if let Ok(guard) = entered_tx.lock() {
            guard.send(()).ok();
        }
        while !rel_w.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    })));

    let target = Offscreen::new(&gpu.device, 96, 64);
    let render_live_frame = |renderer: &mut Renderer, rt: &mut Runtime<State>| -> Vec<u8> {
        let core = rt.core_mut();
        renderer.set_fade_stops(core.fade_stops());
        renderer.set_element_shaders(core.element_shaders());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (96, 64));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, core.clear_color());
        target.copy(&mut encoder);
        let _ = renderer.submit(&gpu.queue, encoder);
        target.read(&gpu.device)
    };

    // Frame 1 (while compiling): Hidden layer and its nested child layer draw nothing; Unshaded
    // sibling still draws its unshaded blue fill.
    let rgba1 = render_live_frame(&mut renderer, &mut rt);
    entered_rx.recv().expect("worker started compiling off the UI thread");
    assert!(renderer.element_shaders_pending());
    assert!(renderer.async_pipelines_pending());
    assert!(renderer.checking_gpu());
    assert!(
        renderer.layers.hazards.has_shader,
        "pending element shader must mark hazards.has_shader so partial damage never caches it",
    );
    // Left box (outer + nested child) must be completely transparent — zero unshaded flash.
    assert_rgba_near(pixel_at(&rgba1, 96, 20, 20), [0, 0, 0, 0], 0, "hidden pending child pixel");
    assert_rgba_near(pixel_at(&rgba1, 96, 34, 34), [0, 0, 0, 0], 0, "hidden pending outer pixel");
    // Right box (default Unshaded) must draw its unshaded blue fill.
    assert_rgba_near(
        pixel_at(&rgba1, 96, 72, 24),
        [0, 0, 255, 255],
        2,
        "default Unshaded pending shader must draw unshaded",
    );

    // Let both shaders finish compiling and wake the window.
    release.store(true, Ordering::Release);
    wake_rx.recv().expect("settled compile must wake window");
    renderer.wait_element_shaders();

    // Frame 2: both shaders settle to Working and render shaded.
    let rgba2 = render_live_frame(&mut renderer, &mut rt);
    assert!(!renderer.element_shaders_pending());
    assert!(!renderer.async_pipelines_pending());
    // Left outer pixel [51, 102, 204] inverted -> [204, 153, 51, 255].
    assert_rgba_near(
        pixel_at(&rgba2, 96, 34, 34),
        [204, 153, 51, 255],
        3,
        "frame 2 must render previously hidden shader once compiled",
    );
    // Right box tinted green -> [0, 255, 0, 255].
    assert_rgba_near(
        pixel_at(&rgba2, 96, 72, 24),
        [0, 255, 0, 255],
        2,
        "frame 2 must render unshaded-fallback shader once compiled",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_pending_hidden_broken_shader_falls_back_unshaded_once_settled() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let bad = ShaderSpec::new("not valid wgsl @@@");
    let hash = bad.content_hash();

    let mut rt = Runtime::new(
        bad,
        |spec: &ShaderSpec, _: &mut Cx<ShaderSpec>| {
            el().size(64.0, 64.0).padding(8.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(0.0, 0.0, 1.0))
                    .shader(ElementShader::new(spec).hide_while_compiling()),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    rt.frame(0.0);

    let (wake, _wakes, wake_rx) = counting_wake();
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Mutex::new(entered_tx);
    let release = Arc::new(AtomicBool::new(false));
    let rel_w = Arc::clone(&release);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_frame_wake(&wake);
    renderer.element_shader_worker.set_on_compile_start(Some(Arc::new(move |_key, cancel| {
        if let Ok(guard) = entered_tx.lock() {
            guard.send(()).ok();
        }
        while !rel_w.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    })));
    let target = Offscreen::new(&gpu.device, 64, 64);

    let render_live_frame = |renderer: &mut Renderer, rt: &mut Runtime<ShaderSpec>| -> Vec<u8> {
        let core = rt.core_mut();
        renderer.set_element_shaders(core.element_shaders());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (64, 64));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, core.clear_color());
        target.copy(&mut encoder);
        let _ = renderer.submit(&gpu.queue, encoder);
        target.read(&gpu.device)
    };

    // Frame 1: hidden while compiling.
    let rgba1 = render_live_frame(&mut renderer, &mut rt);
    entered_rx.recv().expect("worker started");
    assert_rgba_near(pixel_at(&rgba1, 64, 24, 24), [0, 0, 0, 0], 0, "hidden while compiling");

    // Release worker -> compilation fails -> wakes window -> settles to Broken.
    release.store(true, Ordering::Release);
    wake_rx.recv().expect("failed compile must wake window");
    renderer.wait_element_shaders();

    // Frame 2: settled Broken falls back cleanly to unshaded blue (never stuck invisible).
    let rgba2 = render_live_frame(&mut renderer, &mut rt);
    assert!(!renderer.element_shaders_pending());
    assert!(renderer.layers.element_shaders.as_ref().is_some_and(|c| c.is_broken(hash)));
    assert_rgba_near(
        pixel_at(&rgba2, 64, 24, 24),
        [0, 0, 255, 255],
        2,
        "broken shader must fall back unshaded once settled",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_build_renderer_and_overlay_prewarm_shaders_warm_shared_cache_for_first_frame() {
    let Some(gpu) = Gpu::test_headless() else { return };
    crate::runtime::hooks::register_shader();
    let reveal = ShaderSpec::new(REVEAL_WGSL);
    let specs = [reveal.clone()];
    let config = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: OFFSCREEN_FORMAT,
        width: 64,
        height: 64,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let params = crate::window::SurfaceParams {
        srgb_blend: true,
        frame_callback_paced: false,
        wide_color: false,
        wide_color_blend: crate::WideColorBlend::Linear,
        wide_color_depth: crate::WideColorDepth::Float16,
        vsync: true,
        present_mode: None,
        retain_large_damage: false,
        layer_cache_budget: None,
        frame_latency: 2,
        prewarm_effects: crate::PrewarmEffects::NONE,
        prewarm_shaders: &specs,
    };

    // Renderer built through the shared window/overlay `build_renderer` path receives prewarm_shaders.
    let mut overlay_renderer =
        crate::window::build_renderer(&gpu, &config, None, &params, false).expect("build_renderer");
    assert_eq!(overlay_renderer.prewarm_shaders(), &[reveal.clone()]);

    // Re-attaching an existing renderer updates its prewarm list cleanly.
    let empty_params = crate::window::SurfaceParams { prewarm_shaders: &[], ..params };
    overlay_renderer =
        crate::window::build_renderer(&gpu, &config, Some(overlay_renderer), &empty_params, false)
            .expect("re-attach empty");
    assert!(overlay_renderer.prewarm_shaders().is_empty());
    overlay_renderer =
        crate::window::build_renderer(&gpu, &config, Some(overlay_renderer), &params, false)
            .expect("re-attach specs");
    assert_eq!(overlay_renderer.prewarm_shaders(), &[reveal.clone()]);

    // Overlay startup prewarm hook (`warm_element_shaders`) warms the shared DevicePipelineCache.
    let (wake, wakes, _rx) = counting_wake();
    overlay_renderer.set_frame_wake(&wake);
    overlay_renderer.warm_element_shaders(&gpu.device);
    overlay_renderer.wait_element_shaders();
    assert_eq!(wakes.load(Ordering::Acquire), 0, "prewarm must not spuriously wake idle overlay");
    assert!(
        pipeline_cache::for_device(&gpu.device)
            .expect("device cache")
            .element_shader_pipeline_count()
            >= 1,
    );

    // A freshly built renderer on the same GPU (e.g. an overlay re-attaching after
    // release_gpu_when_hidden) renders the reveal shader on Frame 1 with zero pending frames.
    let mut second_renderer =
        crate::window::build_renderer(&gpu, &config, None, &params, false).expect("second renderer");
    second_renderer.set_frame_wake(&wake);
    let mut rt = Runtime::new(
        reveal,
        |spec: &ShaderSpec, _: &mut Cx<ShaderSpec>| {
            el().size(64.0, 64.0).padding(8.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(0.0, 0.0, 1.0))
                    .shader(ElementShader::new(spec).uniform_f32(0.0).hide_while_compiling()),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    rt.frame(0.0);

    let target = Offscreen::new(&gpu.device, 64, 64);
    {
        let core = rt.core_mut();
        second_renderer.set_element_shaders(core.element_shaders());
        second_renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (64, 64));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        second_renderer.draw(&mut encoder, &target.view, core.clear_color());
        target.copy(&mut encoder);
        let _ = second_renderer.submit(&gpu.queue, encoder);
    }
    let rgba = target.read(&gpu.device);
    assert!(!second_renderer.element_shaders_pending());
    assert_eq!(second_renderer.layer_stats().extra_passes, 2, "frame 1 must hit prewarmed pipeline");
    assert_rgba_near(pixel_at(&rgba, 64, 24, 24), [0, 0, 0, 0], 0, "reveal shader at 0.0 is transparent");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_tx_prewarm_shader_merges_and_warms_overlay_renderer_immediately() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let gpu = Arc::new(gpu);
    let spec_a = ShaderSpec::new(REVEAL_WGSL);
    let spec_b = ShaderSpec::new(TINT_GREEN_WGSL);
    let app_spec = AppSpec::new("Test", (64.0, 64.0), || (), |_, _| el());

    let (mut host, handle) = crate::overlay::OverlayHost::new(
        OverlaySpec::new("hud", (64.0, 64.0), |_: &(), _| el()),
        (),
        &app_spec,
        crate::overlay::AppOverlayDefaults::default(),
    );

    // 1. Before GPU attach: Tx::prewarm_shader via OverlayHandle::update merges into the overlay's
    // prewarm_shaders list so surface attach receives it.
    let spec_a_send = spec_a.clone();
    handle.update(move |_, tx| tx.prewarm_shader(spec_a_send));
    host.drain_updates_for_test();
    assert_eq!(host.prewarm_shaders(), &[spec_a.clone()]);

    // 2. With live GPU + renderer: Tx::prewarm_shader updates renderer.prewarm_shaders AND
    // dispatches immediate background compilation.
    let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    host.attach_gpu_for_test(Arc::clone(&gpu), renderer);
    let spec_b_send = spec_b.clone();
    handle.update(move |_, tx| tx.prewarm_shader(spec_b_send));
    host.drain_updates_for_test();

    assert_eq!(host.prewarm_shaders(), &[spec_a, spec_b.clone()]);
    let ren = host.renderer_for_test().expect("attached renderer");
    assert_eq!(ren.prewarm_shaders().len(), 2);
    ren.wait_element_shaders();
    let key = pipeline_cache::ElementShaderPipelineKey {
        content_hash: spec_b.content_hash(),
        format: ren.layer_format(),
    };
    assert!(
        pipeline_cache::for_device(&gpu.device)
            .expect("device cache")
            .get_element_shader_pipeline(key)
            .is_some(),
        "Tx::prewarm_shader must compile spec_b into DevicePipelineCache immediately",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_ready_hidden_shader_keeps_hazard_while_isolation_checking_then_repaints_on_settle() {
    use crate::render::breaker::{Answer, Event as BreakerEvent, Feature as BreakerFeature, Verdict};

    let Some(gpu) = Gpu::test_headless() else { return };
    let spec = ShaderSpec::new(INVERT_WGSL);

    let mut rt = Runtime::new(
        spec.clone(),
        |spec: &ShaderSpec, _: &mut Cx<ShaderSpec>| {
            el().size(64.0, 64.0).padding(8.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(0.2, 0.4, 0.8))
                    .shader(ElementShader::new(spec).hide_while_compiling()),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    rt.frame(0.0);

    let (wake, _wakes, _rx) = counting_wake();
    let target = Offscreen::new(&gpu.device, 64, 64);
    let render_live_frame = |renderer: &mut Renderer, rt: &mut Runtime<ShaderSpec>| -> Vec<u8> {
        let core = rt.core_mut();
        renderer.set_fade_stops(core.fade_stops());
        renderer.set_element_shaders(core.element_shaders());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (64, 64));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, core.clear_color());
        target.copy(&mut encoder);
        let _ = renderer.submit(&gpu.queue, encoder);
        target.read(&gpu.device)
    };

    // 1. Ready hidden shader while layer isolation is Checking -> Working.
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_frame_wake(&wake);
    renderer.prewarm_shader(&gpu.device, &spec);
    renderer.wait_element_shaders();
    assert!(!renderer.element_shaders_pending());

    let answer = Answer::default();
    let _ = renderer
        .breakers
        .step(BreakerFeature::Isolation, BreakerEvent::Built(Verdict::Later(answer.clone())));

    let rgba1 = render_live_frame(&mut renderer, &mut rt);
    assert!(!renderer.element_shaders_pending(), "element shader pipeline is already Ready");
    assert!(renderer.checking_gpu(), "isolation breaker is still Checking");
    assert!(
        renderer.layers.hazards.has_shader,
        "ready hidden shader deferred by Checking isolation must keep hazards.has_shader true",
    );
    assert_eq!(renderer.layer_stats().extra_passes, 0, "hidden layer must skip passes while isolation checks");
    assert_rgba_near(
        pixel_at(&rgba1, 64, 24, 24),
        [0, 0, 0, 0],
        0,
        "ready hidden shader stays hidden while isolation checks",
    );

    *answer.lock().unwrap() = Some(None);
    assert!(renderer.poll_breaker_checks(&gpu.device));
    assert!(!renderer.checking_gpu());
    assert!(renderer.breakers.health(BreakerFeature::Isolation).working());

    let rgba2 = render_live_frame(&mut renderer, &mut rt);
    assert!(!renderer.layers.hazards.has_shader && renderer.layers.hazards.entries.len() == 1, "active ready shader must move from pending blocker to spatial hazard entry");
    assert_eq!(renderer.layer_stats().extra_passes, 2, "settled isolation must render isolated subtree + shader pass");
    assert_rgba_near(
        pixel_at(&rgba2, 64, 24, 24),
        [204, 153, 51, 255],
        3,
        "ready hidden shader must paint shaded once isolation settles to Working",
    );

    // 2. Ready hidden shader while layer isolation is Checking -> Broken clears has_shader and falls back unshaded.
    let mut broken_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    broken_renderer.set_frame_wake(&wake);
    broken_renderer.prewarm_shader(&gpu.device, &spec);
    broken_renderer.wait_element_shaders();
    let broken_answer = Answer::default();
    let _ = broken_renderer.breakers.step(
        BreakerFeature::Isolation,
        BreakerEvent::Built(Verdict::Later(broken_answer.clone())),
    );

    let rgba_checking = render_live_frame(&mut broken_renderer, &mut rt);
    assert!(!broken_renderer.element_shaders_pending());
    assert!(broken_renderer.layers.hazards.has_shader);
    assert_rgba_near(pixel_at(&rgba_checking, 64, 24, 24), [0, 0, 0, 0], 0, "hidden while isolation checks");

    *broken_answer.lock().unwrap() = Some(Some("isolation refused".into()));
    assert!(broken_renderer.poll_breaker_checks(&gpu.device));
    assert!(!broken_renderer.checking_gpu());

    let rgba_broken = render_live_frame(&mut broken_renderer, &mut rt);
    assert!(
        !broken_renderer.layers.hazards.has_shader && broken_renderer.layers.hazards.entries.is_empty(),
        "settled Broken isolation must clear pending and spatial shader hazards once shader falls back unshaded",
    );
    assert_rgba_near(
        pixel_at(&rgba_broken, 64, 24, 24),
        [51, 102, 204, 255],
        3,
        "settled Broken isolation must fall back unshaded instead of staying hidden",
    );
}