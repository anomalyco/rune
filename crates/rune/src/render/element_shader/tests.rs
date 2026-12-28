use super::*;
use crate::color::srgb_decode;
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene as CpuScene, Target as CpuTarget};
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::runtime::AnimSource;
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{Color, Cx, El, ElementShader, Env, Live, Runtime, ShaderSpec, ShaderUniforms, Tx, el};

const INVERT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
"#;

const LIVE_TINT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    let amount = clamp(rune_param(0u), 0.0, 1.0);
    let tint = vec3<f32>(rune_param(1u), rune_param(2u), rune_param(3u));
    let out_rgb = mix(c.rgb, tint, amount);
    return rune_from_srgb(vec4<f32>(out_rgb, c.a));
}
"#;

const CLOCK_RED_WGSL: &str = r#"
@fragment
fn fs_main(_in: RuneShaderIn) -> @location(0) vec4<f32> {
    let r = clamp(u_rune.time, 0.0, 1.0);
    return rune_from_srgb(vec4<f32>(r, 0.0, 0.0, 1.0));
}
"#;

fn srgb_color(r: f32, g: f32, b: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a: 1.0 }
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn assert_rgba_near(actual: [u8; 4], expected: [u8; 4], tol: u8, label: &str) {
    for ch in 0..4 {
        let diff = actual[ch].abs_diff(expected[ch]);
        assert!(
            diff <= tol,
            "{label}: channel {ch} actual={actual:?} expected={expected:?} (diff {diff} > {tol})"
        );
    }
}

#[test]
fn shader_spec_content_hash_and_equality() {
    let a = ShaderSpec::new(INVERT_WGSL);
    let b = ShaderSpec::new(INVERT_WGSL.to_string());
    let c = ShaderSpec::with_entry_point(INVERT_WGSL, "custom_fs");
    let d = ShaderSpec::new(LIVE_TINT_WGSL);
    assert_eq!(a, b);
    assert_eq!(a.content_hash(), b.content_hash());
    assert_ne!(a, c);
    assert_ne!(a.content_hash(), c.content_hash());
    assert_ne!(a, d);
    assert_ne!(a.content_hash(), d.content_hash());
    assert_eq!(a.entry_point(), "fs_main");
    assert_eq!(c.entry_point(), "custom_fs");
}

#[test]
fn shader_uniforms_packing_bytes_and_capacity() {
    let raw = [0.25f32.to_le_bytes(), 0.75f32.to_le_bytes()].concat();
    let u = ShaderUniforms::new()
        .f32(1.5)
        .vec2([2.0, 3.0])
        .vec4([4.0, 5.0, 6.0, 7.0])
        .color(Color { r: 0.1, g: 0.2, b: 0.3, a: 0.9 })
        .bytes(&raw);
    assert_eq!(u.len(), 13);
    assert!(!u.is_empty());
    assert!(!u.has_live());
    let (params, count) = u.resolve();
    assert_eq!(count, 13);
    assert_eq!(params[0], [1.5, 2.0, 3.0, 4.0]);
    assert_eq!(params[1], [5.0, 6.0, 7.0, 0.1]);
    assert_eq!(params[2], [0.2, 0.3, 0.9, 0.25]);
    assert_eq!(params[3][0], 0.75);

    // Pushing past capacity clamps cleanly at 64 floats (256 bytes).
    let mut full = ShaderUniforms::new();
    for i in 0..80 {
        full = full.f32(i as f32);
    }
    assert_eq!(full.len(), crate::MAX_SHADER_UNIFORM_FLOATS);
    let (params, count) = full.resolve();
    assert_eq!(count, crate::MAX_SHADER_UNIFORM_FLOATS as u32);
    assert_eq!(params[15][3], 63.0);
}

#[test]
fn live_uniforms_update_without_view_rebuild() {
    struct State {
        mix: Live<f32>,
        tint: Live<[f32; 4]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let shader = ElementShader::new(LIVE_TINT_WGSL)
            .live_f32(&s.mix)
            .live_vec4(&s.tint);
        el().size(40.0, 30.0)
            .fill(Color::WHITE)
            .shader(shader)
            .on_press(|s: &mut State, tx: &mut Tx| {
                s.mix.set(0.8);
                s.tint.set([0.2, 0.6, 0.9, 1.0]);
                tx.live_only();
            })
    }
    let state = State {
        mix: Live::new(0.25),
        tint: Live::new([1.0, 0.0, 0.0, 1.0]),
    };
    let mut rt = Runtime::new(state, view, (64.0, 64.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    assert!(!rt.frame(0.0), "static shader with Live values rests when unchanged");
    let commits = rt.stats.commits;
    assert_eq!(rt.core().element_shaders().len(), 1);
    let d0 = rt.core().element_shaders()[0].clone();
    assert_eq!(d0.param_count, 5);
    assert_eq!(d0.params[0], [0.25, 1.0, 0.0, 0.0]);
    assert_eq!(d0.params[1][0], 1.0);

    // Press triggers Tx::live_only() -> updates Live uniforms with ZERO view rebuilds.
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits, "Live shader uniform update must not rebuild view");
    let d1 = rt.core().element_shaders()[0].clone();
    assert_eq!(d1.params[0], [0.8, 0.2, 0.6, 0.9]);
    assert_eq!(d1.params[1][0], 1.0);
    assert_ne!(d0.state_hash, d1.state_hash);

    // Direct out-of-band Live::set also wakes the runtime live lane.
    assert!(rt.state.mix.set(0.9));
    assert!(rt.live_pending(), "Live::set wakes the runtime live lane");
}

#[test]
fn smoothed_live_uniform_eases_reverses_and_settles() {
    struct State {
        mix: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let shader = ElementShader::new(LIVE_TINT_WGSL)
            .live_f32(s.mix.smooth_with(rune_motion::Curve::tween(0.2, rune_motion::Easing::LINEAR)));
        el().key("card").size(40.0, 30.0).fill(Color::WHITE).shader(shader)
    }
    let mut rt = Runtime::new(State { mix: Live::new(0.0) }, view, (64.0, 64.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    assert!(!rt.frame(0.0));
    let commits = rt.stats.commits;
    assert_eq!(rt.core().element_shaders()[0].params[0][0], 0.0);

    // Move 0 -> 1: eases smoothly without rebuilding the view.
    assert!(rt.state.mix.set(1.0));
    let _ = rt.frame(0.04);
    assert!(rt.frame(0.04), "smoothed uniform should keep requesting frames mid-flight");
    let mid = rt.core().element_shaders()[0].params[0][0];
    assert!(mid > 0.0 && mid < 1.0, "expected eased mid-flight value, got {mid}");
    assert_eq!(rt.stats.commits, commits);

    // Reverse midway back to 0 and settle cleanly.
    assert!(rt.state.mix.set(0.0));
    let mut settled = false;
    for _ in 0..40 {
        if !rt.frame(0.02) {
            settled = true;
            break;
        }
    }
    assert!(settled, "smoothed uniform must stop requesting frames once settled");
    assert!((rt.core().element_shaders()[0].params[0][0] - 0.0).abs() < 1e-4);
}

#[test]
fn settled_live_uniform_with_raw_nan_bytes_skips_and_invalidates_on_change() {
    struct State {
        mix: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Non-canonical NaN payload via `bytes()` must compare by bits so it still settles.
        let uniforms = ShaderUniforms::new().bytes(&[0x01, 0x00, 0xc0, 0x7f]).live_f32(&s.mix);
        let shader = ElementShader::new(LIVE_TINT_WGSL).uniforms(uniforms);
        el().key("card").size(40.0, 30.0).fill(Color::WHITE).shader(shader)
    }
    let mut rt = Runtime::new(State { mix: Live::new(0.2) }, view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    assert!(rt.core().idle_paint_eligible(), "unchanged raw NaN bytes + Live uniform must settle");
    let build0 = rt.core().tree.build_gen;
    let hash0 = rt.core().element_shaders()[0].state_hash;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build0);

    assert!(rt.state.mix.set(0.6));
    assert!(!rt.core().idle_paint_eligible());
    assert!(!rt.frame(1.0 / 60.0));
    assert!(rt.core().tree.build_gen > build0);
    assert_eq!(rt.core().element_shaders()[0].params[0][1], 0.6);
    assert_ne!(rt.core().element_shaders()[0].state_hash, hash0);
    let build1 = rt.core().tree.build_gen;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build1);
}

#[test]
fn smoothed_live_uniforms_block_while_easing_and_skip_once_settled() {
    struct State {
        mix: Live<f32>,
        tint: Live<Color>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let curve = rune_motion::Curve::tween(0.2, rune_motion::Easing::LINEAR);
        let shader = ElementShader::new(LIVE_TINT_WGSL)
            .live_f32(s.mix.smooth_with(curve))
            .live_color(s.tint.smooth_with(curve));
        el().key("card").size(40.0, 30.0).fill(Color::WHITE).shader(shader)
    }
    let state = State { mix: Live::new(0.0), tint: Live::new(srgb_color(0.2, 0.55, 0.85)) };
    let mut rt = Runtime::new(state, view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    assert!(rt.core().idle_paint_eligible(), "initially settled smoothed uniforms must be eligible");
    let build0 = rt.core().tree.build_gen;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build0);

    // Unlatched writes immediately block cheap paint paths before `frame()` runs.
    assert!(rt.state.mix.set(1.0));
    assert!(rt.state.tint.set(srgb_color(0.85, 0.3, 0.15)));
    assert!(!rt.core().idle_paint_eligible());
    assert!(!rt.core().idle_paint_eligible_for_spatial_scroll(true, true));

    let _ = rt.frame(0.04);
    assert!(rt.frame(0.04), "expected smoothed uniforms mid-flight");
    assert!(!rt.core().idle_paint_eligible());
    assert!(!rt.core().idle_paint_eligible_for_spatial_scroll(true, true));

    let mut settled = false;
    for _ in 0..40 {
        if !rt.frame(0.02) {
            settled = true;
            break;
        }
    }
    assert!(settled, "smoothed uniforms must settle");
    assert_eq!(rt.core().element_shaders()[0].params[0][0], 1.0);
    // `Color` tracks round-trip through Oklab; once settled, both paths must still re-enable.
    assert!(rt.core().idle_paint_eligible());
    assert!(rt.core().idle_paint_eligible_for_spatial_scroll(true, false));
    let build1 = rt.core().tree.build_gen;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build1);

    // Resuming animation invalidates again and repaints to the new target without stale frames.
    assert!(rt.state.mix.set(0.25));
    assert!(!rt.core().idle_paint_eligible());
    let mut resettled = false;
    for _ in 0..40 {
        if !rt.frame(0.02) {
            resettled = true;
            break;
        }
    }
    assert!(resettled);
    assert_eq!(rt.core().element_shaders()[0].params[0][0], 0.25);
    assert!(rt.core().idle_paint_eligible());
}

#[test]
fn spatial_pure_scroll_runs_over_settled_live_shader_and_rebuilds_on_change() {
    use crate::{ScrollSpec, col, row};
    use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;

    struct State {
        mix: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let shader = ElementShader::new(LIVE_TINT_WGSL).live_f32(&s.mix);
        row()
            .size(200.0, 100.0)
            .child(el().key("bg").size(40.0, 100.0).shrink_by(0.0).fill(Color::WHITE).shader(shader))
            .child(
                col()
                    .key("vp")
                    .size(160.0, 100.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..24).map(|i| {
                        let c = if i % 2 == 0 { Color::WHITE } else { Color::BLACK };
                        el().size(160.0, 24.0).shrink_by(0.0).fill(c)
                    })),
            )
    }
    let set_scroll = |rt: &mut Runtime<State>, y: f64| {
        let id = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
        rt.core_mut().scroll.scrolls.get_mut(&id).unwrap().offset = y;
    };
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(State { mix: Live::new(0.25) }, view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_some());

        set_scroll(&mut rt, 12.0);
        let hits0 = rt.core().paint.spatial.fast_scroll_hits;
        let gen0 = rt.core().tree.build_gen;
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0 + 1, "settled live shader must allow spatial pure scroll");
        assert_eq!(rt.core().tree.build_gen, gen0);

        assert!(rt.state.mix.set(0.8));
        set_scroll(&mut rt, 24.0);
        let hits1 = rt.core().paint.spatial.fast_scroll_hits;
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits1, "changed live shader must bail out of spatial pure scroll");
        assert!(rt.core().tree.build_gen > gen0);
        assert_eq!(rt.core().element_shaders()[0].params[0][0], 0.8);

        set_scroll(&mut rt, 36.0);
        let gen2 = rt.core().tree.build_gen;
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits1 + 1, "re-settled live shader must resume spatial pure scroll");
        assert_eq!(rt.core().tree.build_gen, gen2);
    });
}

#[test]
fn clock_is_opt_in_and_sleeps_when_static_or_hidden() {
    fn view_static(_: &(), _: &mut Cx<()>) -> El {
        el().size(32.0, 32.0).fill(Color::WHITE).shader(ElementShader::new(INVERT_WGSL))
    }
    let mut rt_static = Runtime::new((), view_static, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rt_static.frame(0.1), "static shader must let the window go idle");
    assert_eq!(rt_static.core().element_shaders()[0].time, 0.0);
    assert_eq!(rt_static.core().anim_sources() & AnimSource::SHADER_CLOCK, 0);

    fn view_clock(_: &(), _: &mut Cx<()>) -> El {
        el().size(32.0, 32.0).fill(Color::WHITE).shader(ElementShader::new(CLOCK_RED_WGSL).with_clock())
    }
    let mut rt_clock = Runtime::new((), view_clock, (64.0, 64.0), Env::new(true, 1.0));
    assert!(rt_clock.frame(0.25), "opt-in clock shader keeps animating while visible");
    assert_ne!(rt_clock.core().anim_sources() & AnimSource::SHADER_CLOCK, 0);
    let t0 = rt_clock.core().element_shaders()[0].time;
    assert!((t0 - 0.25).abs() < 1e-4, "expected time ~0.25, got {t0}");
    assert!(rt_clock.frame(0.5));
    let t1 = rt_clock.core().element_shaders()[0].time;
    assert!((t1 - 0.75).abs() < 1e-4, "expected time ~0.75, got {t1}");

    fn view_hidden(_: &(), _: &mut Cx<()>) -> El {
        el().size(32.0, 32.0).fill(Color::WHITE).opacity(0.0).shader(ElementShader::new(CLOCK_RED_WGSL).with_clock())
    }
    let mut rt_hidden = Runtime::new((), view_hidden, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rt_hidden.frame(0.25), "zero-opacity clocked shader must sleep");
    assert!(rt_hidden.core().element_shaders().is_empty());
}

#[test]
fn damage_plan_tracks_shader_uniform_changes_within_bounds() {
    fn view(amount: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let shader = ElementShader::new(LIVE_TINT_WGSL).live_f32(amount);
        el().size(200.0, 200.0).padding(10.0).child(
            el().size(20.0, 20.0).fill(Color::WHITE).shader(shader),
        )
    }
    let mut rt = Runtime::new(Live::new(0.0), view, (200.0, 200.0), Env::new(true, 1.0));
    let mut damage = Damage::default();
    let clear = [0.0, 0.0, 0.0, 1.0];
    let size = (200, 200);

    rt.frame(0.0);
    let atlas = GlyphAtlas::of(&rt.text.atlas);
    let _ = damage.plan_with(None, &rt.instances, size, clear, 1, atlas, rt.fade_stops(), true, false);
    let prev = rt.instances.clone();

    // Unchanged frame -> zero damage (minimal 1x1 keepalive rect).
    rt.frame(0.0);
    let atlas = GlyphAtlas::of(&rt.text.atlas);
    assert_eq!(
        damage.plan_with(Some(&prev), &rt.instances, size, clear, 1, atlas, rt.fade_stops(), true, false),
        Plan::Part { draw: vec![[0, 0, 1, 1]], present: vec![[0, 0, 1, 1]] }
    );
    let prev = rt.instances.clone();

    // Mutating Live uniform -> partial damage covering the 20x20 shaded rect at (10, 10).
    rt.state.set(0.5);
    rt.frame(1.0 / 60.0);
    let atlas = GlyphAtlas::of(&rt.text.atlas);
    match damage.plan_with(Some(&prev), &rt.instances, size, clear, 1, atlas, rt.fade_stops(), true, false) {
        Plan::Part { draw, .. } => {
            // Damage::plan pads instance bounds by 2 px for antialiasing.
            assert_eq!(draw, vec![[8, 8, 24, 24]], "expected partial damage on shaded element only");
        }
        other => panic!("expected partial damage for Live shader uniform update, got {other:?}"),
    }
}

#[test]
fn cpu_painter_requests_gpu_handover_and_degraded_falls_back_unshaded() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(64.0, 64.0).padding(8.0).child(
            el().size(32.0, 32.0)
                .fill(srgb_color(1.0, 0.0, 0.0))
                .shader(ElementShader::new(INVERT_WGSL)),
        )
    }
    let mut rt = Runtime::new((), view, (64.0, 64.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut painter = CpuPainter::new(1);
    let mut bgra = vec![0u8; 64 * 64 * 4];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0, 0.0, 0.0, 1.0]).spatial_nodes(rt.spatial_nodes());
    assert!(NeedsGpu::ElementShader.is_degradable());
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::ElementShader));
    assert_eq!(
        painter.paint(&scene, &mut CpuTarget::new(&mut bgra, 64, 64)).unwrap_err(),
        NeedsGpu::ElementShader,
        "exact CpuPainter paint must report NeedsGpu::ElementShader so CpuFirst hands over to GPU",
    );
    painter
        .paint(&scene.degraded(true), &mut CpuTarget::new(&mut bgra, 64, 64))
        .expect("degraded CpuPainter paints shaded element unshaded");
    // CpuPainter outputs BGRA: inside [8..40, 8..40] must be unshaded red (B=0, G=0, R=255, A=255).
    let inside = pixel_at(&bgra, 64, 20, 20);
    assert_eq!(inside, [0, 0, 255, 255], "degraded CpuPainter must render shaded element unshaded");
    let outside = pixel_at(&bgra, 64, 2, 2);
    assert_eq!(outside, [0, 0, 0, 255], "background outside element must stay clear black");

    // A quarter-turned shader layer still requests GPU handover for the shader.
    let mut rt_quarter = Runtime::new(
        (),
        |_, _| {
            el().size(64.0, 64.0).padding(16.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(1.0, 0.0, 0.0))
                    .rotate(std::f32::consts::FRAC_PI_2)
                    .shader(ElementShader::new(INVERT_WGSL)),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_quarter.frame(0.0);
    let quarter_scene = CpuScene::new(&rt_quarter.instances, &rt_quarter.text.atlas, &rt_quarter.images, (64, 64), [0.0, 0.0, 0.0, 1.0]).spatial_nodes(rt_quarter.spatial_nodes());
    assert_eq!(quarter_scene.needs_gpu(), Some(NeedsGpu::ElementShader));

    // A zero-opacity shader element emits no shader marker and stays CPU-paintable.
    let mut rt_hidden = Runtime::new(
        (),
        |_, _| {
            el().size(64.0, 64.0).padding(8.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(1.0, 0.0, 0.0))
                    .opacity(0.0)
                    .shader(ElementShader::new(INVERT_WGSL)),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_hidden.frame(0.0);
    let hidden_scene = CpuScene::new(&rt_hidden.instances, &rt_hidden.text.atlas, &rt_hidden.images, (64, 64), [0.0, 0.0, 0.0, 1.0]).spatial_nodes(rt_hidden.spatial_nodes());
    assert_eq!(hidden_scene.needs_gpu(), None);
}

#[test]
fn gpu_custom_wgsl_invert_shader_transforms_exact_pixels() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(64.0, 64.0).padding(8.0).child(
            el().size(32.0, 32.0)
                .fill(srgb_color(0.2, 0.4, 0.8))
                .shader(ElementShader::new(INVERT_WGSL)),
        )
    }
    let mut rt = Runtime::new((), view, (64.0, 64.0), Env::new(true, 1.0));
    rt.transparent = true;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 64, 64);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba = target.read(&gpu.device);

    assert_eq!(renderer.layer_stats().extra_passes, 2, "1 isolated subtree pass + 1 shader pass");
    // sRGB(0.2, 0.4, 0.8) inverted -> sRGB(0.8, 0.6, 0.2) -> (204, 153, 51, 255).
    assert_rgba_near(pixel_at(&rgba, 64, 24, 24), [204, 153, 51, 255], 3, "inverted interior (srgb_blend)");
    assert_rgba_near(pixel_at(&rgba, 64, 2, 2), [0, 0, 0, 0], 0, "transparent outside");

    // Linear-light mode produces the exact same visual output through rune_sample_srgb / rune_from_srgb.
    rt.set_srgb_blend(false);
    let mut linear_renderer = Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT_LINEAR);
    linear_renderer.set_srgb_blend(false);
    let linear_target = Offscreen::with_format(&gpu.device, 64, 64, crate::render::OFFSCREEN_FORMAT_LINEAR);
    rt.frame(0.0);
    linear_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &linear_target, &mut rt);
    let linear_rgba = linear_target.read(&gpu.device);
    assert_rgba_near(pixel_at(&linear_rgba, 64, 24, 24), [204, 153, 51, 255], 3, "inverted interior (linear)");
}

#[test]
fn gpu_live_uniform_tint_shader_updates_pixels_without_view_rebuild() {
    let Some(gpu) = Gpu::test_headless() else { return };
    struct State {
        amount: Live<f32>,
        tint: Live<[f32; 4]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(64.0, 64.0).padding(8.0).child(
            el().size(32.0, 32.0)
                .fill(Color::WHITE)
                .shader(ElementShader::new(LIVE_TINT_WGSL).live_f32(&s.amount).live_vec4(&s.tint)),
        )
    }
    let state = State {
        amount: Live::new(0.0),
        tint: Live::new([0.0, 1.0, 0.0, 1.0]),
    };
    let mut rt = Runtime::new(state, view, (64.0, 64.0), Env::new(true, 1.0));
    rt.transparent = true;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 64, 64);

    // Frame 1: amount = 0.0 -> pure white.
    rt.frame(0.0);
    let commits = rt.stats.commits;
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba1 = target.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba1, 64, 24, 24), [255, 255, 255, 255], 2, "frame 1 white");

    // Frame 2: update Live values -> pure green with ZERO view rebuilds.
    rt.state.amount.set(1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits, "Live uniform update must skip view rebuild");
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba2 = target.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba2, 64, 24, 24), [0, 255, 0, 255], 2, "frame 2 green");
}

#[test]
fn gpu_clocked_shader_advances_output_with_time() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Empty element (no fill) still renders synthetic shader output within its bounds.
        el().size(32.0, 32.0).shader(ElementShader::new(CLOCK_RED_WGSL).with_clock())
    }
    let mut rt = Runtime::new((), view, (32.0, 32.0), Env::new(true, 1.0));
    rt.transparent = true;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 32, 32);

    assert!(rt.frame(0.25));
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba1 = target.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba1, 32, 16, 16), [64, 0, 0, 255], 3, "t = 0.25");

    assert!(rt.frame(0.5));
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba2 = target.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba2, 32, 16, 16), [191, 0, 0, 255], 3, "t = 0.75");
}

#[test]
fn gpu_shader_respects_clip_and_opacity() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(64.0, 64.0).child(
            el().size(24.0, 24.0).clip_soft(0.0).child(
                el().size(48.0, 48.0)
                    .fill(srgb_color(1.0, 0.0, 0.0))
                    .opacity(0.5)
                    .shader(ElementShader::new(INVERT_WGSL)),
            ),
        )
    }
    let mut rt = Runtime::new((), view, (64.0, 64.0), Env::new(true, 1.0));
    rt.transparent = true;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 64, 64);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba = target.read(&gpu.device);

    // Red inverted -> cyan (0, 255, 255), composited at opacity 0.5 -> premultiplied (0, 128, 128, 128).
    let inside = pixel_at(&rgba, 64, 12, 12);
    assert_rgba_near(inside, [0, 128, 128, 128], 4, "clipped shaded interior at 0.5 opacity");
    // Outside the 24x24 clip must remain transparent.
    let clipped = pixel_at(&rgba, 64, 36, 36);
    assert_rgba_near(clipped, [0, 0, 0, 0], 0, "outside parent clip");
}

#[test]
fn gpu_invalid_wgsl_falls_back_gracefully_to_unshaded() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let bad_sources = [
        "this is not valid wgsl !!!",
        "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return missing_ident; }",
        "@fragment fn wrong_entry_name(in: RuneShaderIn) -> @location(0) vec4<f32> { return rune_sample(in.uv); }",
    ];
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 64, 64);

    for bad in bad_sources {
        let spec = ShaderSpec::new(bad);
        let hash = spec.content_hash();
        let mut rt = Runtime::new(
            spec,
            |spec: &ShaderSpec, _: &mut Cx<ShaderSpec>| {
                el().size(64.0, 64.0).padding(8.0).child(
                    el().size(32.0, 32.0)
                        .fill(srgb_color(0.0, 0.0, 1.0))
                        .shader(ElementShader::new(spec)),
                )
            },
            (64.0, 64.0),
            Env::new(true, 1.0),
        );
        rt.transparent = true;
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let rgba = target.read(&gpu.device);
        assert_rgba_near(
            pixel_at(&rgba, 64, 24, 24),
            [0, 0, 255, 255],
            2,
            "invalid WGSL must fall back to unshaded blue",
        );
        assert_eq!(renderer.layer_stats().extra_passes, 0, "broken shader falls back inline");
        assert!(
            renderer.layers.element_shaders.as_ref().is_some_and(|c| c.is_broken(hash)),
            "invalid shader must be cached as Broken"
        );
    }
}

#[test]
fn gpu_pipeline_cache_reuses_content_hash_and_bounds_entries() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut cache = Cache::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let a = ShaderSpec::new(INVERT_WGSL);
    let b = ShaderSpec::new(INVERT_WGSL.to_string());
    assert!(cache.prepare_pipeline(&gpu.device, &a).is_some());
    assert!(cache.prepare_pipeline(&gpu.device, &b).is_some());
    assert_eq!(cache.len(), 1, "identical WGSL source shares one pipeline entry");

    for i in 0..(MAX_SHADER_PIPELINES + 8) {
        let src = format!(
            "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {{ let k = {i}.0 * 0.001; return rune_sample(in.uv) * (1.0 - k); }}"
        );
        let spec = ShaderSpec::new(src);
        assert!(cache.prepare_pipeline(&gpu.device, &spec).is_some());
    }
    assert_eq!(cache.len(), MAX_SHADER_PIPELINES, "pipeline cache stays bounded");
}

#[test]
fn gpu_partial_damage_rejects_active_element_shader_and_updates_neighbor_pixels() {
    const SHIFT_RIGHT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let src = vec2<f32>(in.uv.x - 0.5, in.uv.y);
    let c = rune_sample(clamp(src, vec2<f32>(0.0), vec2<f32>(1.0)));
    return select(vec4<f32>(0.0), c, src.x >= 0.0);
}
"#;
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(green: &bool, _: &mut Cx<bool>) -> El {
        let color = if *green { srgb_color(0.0, 1.0, 0.0) } else { srgb_color(1.0, 0.0, 0.0) };
        el().size(128.0, 64.0).padding(8.0).child(
            el().size(64.0, 32.0)
                .shader(ElementShader::new(SHIFT_RIGHT_WGSL))
                .child(el().size(16.0, 16.0).fill(color)),
        )
    }
    let size = (128u32, 64u32);
    let mut rt = Runtime::new(false, view, (128.0, 64.0), Env::new(true, 1.0));
    rt.transparent = true;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let mut damage = Damage::default();
    let clear = rt.clear_color();

    // Frame 1: left child is red, so the shifted right half at (48, 16) renders red.
    rt.frame(0.0);
    assert!(matches!(
        damage.plan_with(renderer.last_instances(), &rt.instances, size, clear, 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true, false),
        Plan::All(_),
    ));
    let prev = rt.instances.clone();
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert!(!renderer.layers_fx().in_place(), "active El::shader layer must not report in_place");
    assert_eq!(renderer.redraws_in_place(false), Err("layer"));
    assert_rgba_near(
        pixel_at(&target.read(&gpu.device), size.0, 48, 16),
        [255, 0, 0, 255],
        2,
        "frame 1 shifted neighbor must be red",
    );

    // Frame 2: only the 16x16 left child flips red -> green; settle the default Oklab fill-color
    // spring so the child lands on pure green this frame, and Damage::plan emits only that rect.
    rt.state = true;
    rt.invalidate();
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let Plan::Part { draw, .. } =
        damage.plan_with(Some(&prev), &rt.instances, size, clear, 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true, false)
    else {
        panic!("expected Damage::plan to isolate the small child update");
    };
    assert!(
        draw.iter().all(|r| r[0] + r[2] < 48),
        "child dirty rect {draw:?} should not cover shifted pixel x=48",
    );

    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &draw, clear, size, OFFSCREEN_FORMAT, false);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(
        renderer.damage_drawn(),
        Err("layer"),
        "partial damage must fall back to whole draw when an El::shader layer is active",
    );
    assert_rgba_near(
        pixel_at(&target.read(&gpu.device), size.0, 48, 16),
        [0, 255, 0, 255],
        2,
        "frame 2 shifted neighbor outside child dirty rect must update to green",
    );
}

#[cfg(feature = "test-gpu-counters")]
fn hal_counters(device: &rune_gpu::Device) -> (isize, isize) {
    let c = device.get_internal_counters().hal;
    (c.shader_modules.read(), c.render_pipelines.read())
}

#[test]
fn gpu_two_renderers_share_element_shader_pipeline_and_base_on_same_device() {
    use crate::render::pipelines::cache as pipeline_cache;

    let Some(gpu) = Gpu::test_headless() else { return };
    let device_cache = pipeline_cache::for_device(&gpu.device).expect("registered device cache");

    let mut r1 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut r2 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r1.wait_pinned();
    r2.wait_pinned();

    let t1 = Offscreen::new(&gpu.device, 64, 64);
    let t2 = Offscreen::new(&gpu.device, 64, 64);

    let make_rt = |src: String| {
        let mut rt = Runtime::new(
            src,
            |src: &String, _: &mut Cx<String>| {
                el().size(64.0, 64.0).padding(8.0).child(
                    el().size(32.0, 32.0)
                        .fill(srgb_color(0.2, 0.4, 0.8))
                        .shader(ElementShader::new(src.as_str())),
                )
            },
            (64.0, 64.0),
            Env::new(true, 1.0),
        );
        rt.transparent = true;
        rt.frame(0.0);
        rt
    };

    // First renderer compiles the custom shader once and populates the per-device cache.
    let mut rt1 = make_rt(INVERT_WGSL.to_string());
    r1.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &t1, &mut rt1);
    assert_rgba_near(
        pixel_at(&t1.read(&gpu.device), 64, 24, 24),
        [204, 153, 51, 255],
        3,
        "first renderer inverted interior",
    );
    assert!(device_cache.get_element_shader_base().is_some(), "shared base layouts cached");
    assert_eq!(device_cache.element_shader_pipeline_count(), 1);

    // Pre-warm r2's non-shader layer isolation pipeline so counters isolate the El::shader pass.
    let mut rt_plain = Runtime::new(
        (),
        |_, _| el().size(64.0, 64.0).padding(8.0).child(el().size(32.0, 32.0).fill(Color::WHITE).opacity(0.5)),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_plain.transparent = true;
    rt_plain.frame(0.0);
    r2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &t2, &mut rt_plain);
    r1.wait_pinned();
    r2.wait_pinned();

    #[cfg(feature = "test-gpu-counters")]
    let before = hal_counters(&gpu.device);

    // Second renderer on the same device uses a freshly allocated ShaderSpec with identical WGSL
    // and must hit the shared per-device cache with zero shader compilation.
    let mut rt2 = make_rt(INVERT_WGSL.to_string());
    r2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &t2, &mut rt2);

    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        hal_counters(&gpu.device),
        before,
        "second Renderer on the same Gpu must compile zero extra shader modules or pipelines for an already-cached El::shader",
    );

    assert_rgba_near(
        pixel_at(&t2.read(&gpu.device), 64, 24, 24),
        [204, 153, 51, 255],
        3,
        "second renderer inverted interior",
    );
    let hash = ShaderSpec::new(INVERT_WGSL).content_hash();
    let c1 = r1.layers.element_shaders.as_ref().expect("r1 element shader cache");
    let c2 = r2.layers.element_shaders.as_ref().expect("r2 element shader cache");
    assert_eq!(c1.pipeline(hash), c2.pipeline(hash), "both renderers share one compiled pipeline");
    assert!(c1.pipeline(hash).is_some());
    assert_eq!(c1.bind_layout, c2.bind_layout, "renderers share bind group layout");
    assert_eq!(c1.pipeline_layout, c2.pipeline_layout, "renderers share pipeline layout");
    assert_eq!(c1.sampler, c2.sampler, "renderers share sampler");
    assert_eq!(device_cache.element_shader_pipeline_count(), 1);
}

#[test]
fn gpu_shared_element_shader_cache_keys_by_format_and_entry_point() {
    use crate::render::pipelines::cache as pipeline_cache;

    const MULTI_ENTRY_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    return rune_sample(in.uv);
}

@fragment
fn fs_alt(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample(in.uv);
    return vec4<f32>(c.bgr, c.a);
}
"#;

    let Some(gpu) = Gpu::test_headless() else { return };
    let device_cache = pipeline_cache::for_device(&gpu.device).expect("registered device cache");

    let spec_main = ShaderSpec::new(MULTI_ENTRY_WGSL);
    let spec_alt = ShaderSpec::with_entry_point(MULTI_ENTRY_WGSL, "fs_alt");
    assert_ne!(spec_main.content_hash(), spec_alt.content_hash());

    let mut c_srgb = Cache::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut c_linear = Cache::new(&gpu.device, crate::render::OFFSCREEN_FORMAT_LINEAR);

    assert!(c_srgb.prepare_pipeline(&gpu.device, &spec_main).is_some());
    assert!(c_linear.prepare_pipeline(&gpu.device, &spec_main).is_some());
    assert!(c_srgb.prepare_pipeline(&gpu.device, &spec_alt).is_some());

    let p_srgb_main = c_srgb.pipeline(spec_main.content_hash()).cloned().expect("srgb main");
    let p_linear_main = c_linear.pipeline(spec_main.content_hash()).cloned().expect("linear main");
    let p_srgb_alt = c_srgb.pipeline(spec_alt.content_hash()).cloned().expect("srgb alt");

    assert_ne!(p_srgb_main, p_linear_main, "distinct target formats must never alias pipelines");
    assert_ne!(p_srgb_main, p_srgb_alt, "distinct entry points must never alias pipelines");
    assert_ne!(p_linear_main, p_srgb_alt);
    assert_eq!(device_cache.element_shader_pipeline_count(), 3);

    #[cfg(feature = "test-gpu-counters")]
    let before = hal_counters(&gpu.device);
    let mut c_linear_2 = Cache::new(&gpu.device, crate::render::OFFSCREEN_FORMAT_LINEAR);
    assert!(c_linear_2.prepare_pipeline(&gpu.device, &spec_main).is_some());
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(hal_counters(&gpu.device), before, "matching (content_hash, format) must hit cache");
    assert_eq!(
        c_linear_2.pipeline(spec_main.content_hash()),
        Some(&p_linear_main),
        "second cache for the linear format must reuse the linear pipeline, not the srgb one",
    );
}

#[test]
fn gpu_shared_element_shader_cache_lru_bound_without_cache_and_eviction() {
    use crate::render::pipelines::cache as pipeline_cache;
    use pipeline_cache::ElementShaderPipelineKey;

    let Some(gpu) = Gpu::test_headless() else { return };
    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let device_cache = pipeline_cache::for_device(&gpu.device).expect("registered device cache");
    let invert = ShaderSpec::new(INVERT_WGSL);
    let key_of = |spec: &ShaderSpec| ElementShaderPipelineKey {
        content_hash: spec.content_hash(),
        format,
    };

    // Bypassed scopes must neither read from nor populate the shared device cache.
    let bypassed = pipeline_cache::without_cache(|| {
        let mut c = Cache::new(&gpu.device, format);
        assert!(c.prepare_pipeline(&gpu.device, &invert).is_some());
        c.pipeline(invert.content_hash()).cloned().expect("bypassed pipeline")
    });
    assert_eq!(device_cache.element_shader_pipeline_count(), 0);
    assert!(device_cache.get_element_shader_base().is_none());

    // Real cache compiles outside bypass and populates the shared device cache.
    let mut c1 = Cache::new(&gpu.device, format);
    assert!(c1.prepare_pipeline(&gpu.device, &invert).is_some());
    let real_p = c1.pipeline(invert.content_hash()).cloned().expect("real pipeline");
    assert_ne!(real_p, bypassed, "real cache must not adopt a bypassed pipeline");
    assert_eq!(device_cache.element_shader_pipeline_count(), 1);
    assert!(device_cache.get_element_shader_base().is_some());

    // Broken shaders stay local to the renderer cache and never pollute the shared device cache.
    let bad = ShaderSpec::new("this is not valid wgsl !!!");
    assert!(c1.prepare_pipeline(&gpu.device, &bad).is_none());
    assert!(c1.is_broken(bad.content_hash()));
    assert_eq!(device_cache.element_shader_pipeline_count(), 1);

    // Fill the remaining shared capacity, refresh `invert` via a second Cache so entry 1 becomes
    // LRU, then insert one more shader and verify `invert` survives while entry 1 is evicted.
    let make_spec = |i: usize| {
        ShaderSpec::new(format!(
            "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {{ let k = {i}.0 * 0.001; return rune_sample(in.uv) * (1.0 - k); }}"
        ))
    };
    let cold = make_spec(1);
    assert!(c1.prepare_pipeline(&gpu.device, &cold).is_some());
    for i in 2..MAX_SHADER_PIPELINES {
        let spec = make_spec(i);
        assert!(c1.prepare_pipeline(&gpu.device, &spec).is_some());
    }
    assert_eq!(device_cache.element_shader_pipeline_count(), MAX_SHADER_PIPELINES);

    let mut c2 = Cache::new(&gpu.device, format);
    assert!(c2.prepare_pipeline(&gpu.device, &invert).is_some());
    assert_eq!(c2.pipeline(invert.content_hash()), Some(&real_p));

    let extra = make_spec(MAX_SHADER_PIPELINES);
    assert!(c1.prepare_pipeline(&gpu.device, &extra).is_some());
    assert_eq!(device_cache.element_shader_pipeline_count(), MAX_SHADER_PIPELINES);
    assert!(
        device_cache.get_element_shader_pipeline(key_of(&invert)).is_some(),
        "recently accessed shader must survive LRU eviction",
    );
    assert!(
        device_cache.get_element_shader_pipeline(key_of(&cold)).is_none(),
        "least recently used shader must be evicted once capacity is exceeded",
    );
    assert!(device_cache.get_element_shader_pipeline(key_of(&extra)).is_some());

    // Device loss immediately evicts all shared element-shader handles and rejects new inserts.
    gpu.mark_lost();
    assert!(pipeline_cache::for_device(&gpu.device).is_none());
    assert_eq!(device_cache.element_shader_pipeline_count(), 0);
    assert!(device_cache.get_element_shader_base().is_none());
    assert_eq!(device_cache.total_entries(), 0);
    device_cache.put_element_shader_pipeline(key_of(&invert), real_p);
    assert_eq!(
        device_cache.element_shader_pipeline_count(),
        0,
        "evicted cache must reject post-eviction element-shader inserts",
    );
    drop((c1, c2, device_cache, gpu));

    // Dropping the last Gpu for a device releases the cache and all element-shader pipelines.
    let Some(gpu2) = Gpu::test_headless() else { return };
    let mut c3 = Cache::new(&gpu2.device, format);
    assert!(c3.prepare_pipeline(&gpu2.device, &invert).is_some());
    let weak = pipeline_cache::CacheHandle::downgrade(
        &pipeline_cache::for_device(&gpu2.device).expect("registered device cache"),
    );
    assert_eq!(weak.upgrade().expect("live cache").element_shader_pipeline_count(), 1);
    drop(c3);
    drop(gpu2);
    assert!(weak.upgrade().is_none(), "dropping Gpu must release its DevicePipelineCache");
}
