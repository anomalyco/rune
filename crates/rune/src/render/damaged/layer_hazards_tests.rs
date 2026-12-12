use bytemuck::Zeroable;

use super::*;
use crate::color::srgb_decode;
use crate::render::{
    DropShadowEntry, Gpu, KIND_RECT, KeptDraw, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM,
    LayerDropShadowDraw, LayerMaskDraw, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Offscreen,
    pack_u64_f32,
};
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{Color, Cx, El, ElementShader, Env, Runtime, ShaderSpec, ShaderUniforms, col, el};

const PASS_WGSL: &str =
    "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return rune_sample(in.uv); }";

const TINT_PARAM_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    let t = clamp(rune_param(0u), 0.0, 1.0);
    return rune_from_srgb(vec4<f32>(mix(c.rgb, vec3<f32>(0.1, 0.9, 0.3), t), c.a));
}
"#;

const SHIFT_RIGHT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let src = vec2<f32>(in.uv.x - 0.5, in.uv.y);
    let c = rune_sample(clamp(src, vec2<f32>(0.0), vec2<f32>(1.0)));
    return select(vec4<f32>(0.0), c, src.x >= 0.0);
}
"#;

fn srgb_color(r: f32, g: f32, b: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a: 1.0 }
}

fn mode_ok() -> FrameRenderMode {
    FrameRenderMode {
        viewport_matches: true,
        dst_copy_src: true,
        srgb_blend: true,
        fade_stops: [0; 2],
        allow_layer_redraw: true,
    }
}

fn make_layer(
    bounds: [i32; 4],
    effect_sig: (u64, u64),
    partial_mode: LayerPartialMode,
    content: LayerContentSig,
) -> LayerHazard {
    LayerHazard {
        local_bounds: bounds,
        screen_bounds: bounds,
        rect_bits: f32x4_bits([
            bounds[0] as f32,
            bounds[1] as f32,
            (bounds[2] - bounds[0]) as f32,
            (bounds[3] - bounds[1]) as f32,
        ]),
        clip_bits: f32x4_bits(NO_CLIP),
        enclosing: None,
        opacity_bits: f32_bits(1.0),
        blur_bits: 0,
        blend: 0,
        turn_bits: None,
        free: false,
        fade: [0; 4],
        hole_bits: [0; 4],
        effect_sig,
        partial_mode,
        content,
    }
}

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    }
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn assert_rgba_near(actual: [u8; 4], expected: [u8; 4], tol: u8, label: &str) {
    for ch in 0..4 {
        assert!(
            actual[ch].abs_diff(expected[ch]) <= tol,
            "{label}: channel {ch} got {actual:?}, expected {expected:?} (tol {tol})",
        );
    }
}

#[test]
fn rect_covers_checks_full_containment_and_empty_bounds() {
    let target = [20, 30, 80, 90];
    assert!(rect_covers(&[], &[10, 10, 10, 20]));
    assert!(rect_covers(&[], &[0; 4]));
    assert!(rect_covers(&[target], &target));
    assert!(rect_covers(&[[10, 20, 100, 100]], &target));
    assert!(rect_covers(&[[0, 0, 10, 10], [20, 30, 80, 90]], &target));
    // 1 px short on any side must fail.
    assert!(!rect_covers(&[[21, 30, 80, 90]], &target));
    assert!(!rect_covers(&[[20, 31, 80, 90]], &target));
    assert!(!rect_covers(&[[20, 30, 79, 90]], &target));
    assert!(!rect_covers(&[[20, 30, 80, 89]], &target));
    assert!(!rect_covers(&[[20, 30, 50, 90], [50, 30, 80, 90]], &target));
}

#[test]
fn check_hazards_self_contained_shader_rules_and_scroll_blit_guard() {
    let c1 = LayerContentSig::Rendered { len: 3, hash: (1, 2) };
    let c2 = LayerContentSig::Rendered { len: 3, hash: (3, 4) };
    let sh_a = make_layer([20, 20, 120, 80], (0x10, 0x20), LayerPartialMode::SelfContained, c1);
    let sh_a_anim = make_layer([20, 20, 120, 80], (0x99, 0x88), LayerPartialMode::SelfContained, c1);
    let sh_a_child = make_layer([20, 20, 120, 80], (0x10, 0x20), LayerPartialMode::SelfContained, c2);
    let sh_a_moved = make_layer([30, 20, 130, 80], (0x10, 0x20), LayerPartialMode::SelfContained, c1);
    let sh_b = make_layer([200, 20, 260, 80], (0xaa, 0xbb), LayerPartialMode::SelfContained, c1);

    let haz = |entries: Vec<LayerHazard>| LayerHazards { entries, ..Default::default() };
    let prev_of = |layers: Vec<LayerHazard>| RetainedHazards { layers, srgb_blend: true, ..Default::default() };

    let disjoint = [[280, 20, 300, 40]];
    let partial_hit = [[20, 20, 60, 50]];
    let cover_a = [[18, 18, 122, 82]];
    let cover_moved = [[18, 18, 132, 82]];

    // Seed frame (`prev = None`): disjoint or fully covered ok; partial overlap rejects (#4369).
    assert_eq!(check_hazards_for_rects(None, &[], &haz(vec![sh_a.clone()]), &disjoint, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(None, &[], &haz(vec![sh_a.clone()]), &cover_a, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(None, &[], &haz(vec![sh_a.clone()]), &partial_hit, mode_ok(), BlurPrefix::NONE), Err("layer"));

    // Unchanged shader: disjoint, overlapped, and covered are all allowed.
    let prev_a = prev_of(vec![sh_a.clone()]);
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![sh_a.clone()]), &disjoint, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![sh_a.clone()]), &partial_hit, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![sh_a.clone()]), &cover_a, mode_ok(), BlurPrefix::NONE), Ok(()));

    // Animating uniform or child edit: requires full layer coverage.
    for next in [&sh_a_anim, &sh_a_child] {
        assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![next.clone()]), &disjoint, mode_ok(), BlurPrefix::NONE), Err("layer"));
        assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![next.clone()]), &partial_hit, mode_ok(), BlurPrefix::NONE), Err("layer"));
        assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![next.clone()]), &cover_a, mode_ok(), BlurPrefix::NONE), Ok(()));
    }

    // Moved shader: requires covering BOTH old and new bounds.
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![sh_a_moved.clone()]), &cover_a, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![sh_a_moved]), &cover_moved, mode_ok(), BlurPrefix::NONE), Ok(()));

    // Added / removed shader: requires covering its bounds.
    let empty_prev = prev_of(vec![]);
    assert_eq!(check_hazards_for_rects(Some(&empty_prev), &[], &haz(vec![sh_a.clone()]), &disjoint, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&empty_prev), &[], &haz(vec![sh_a.clone()]), &cover_a, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![]), &disjoint, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![]), &cover_a, mode_ok(), BlurPrefix::NONE), Ok(()));

    // Two shaders: animating A while B is static only needs A's bounds covered.
    let prev_ab = prev_of(vec![sh_a.clone(), sh_b.clone()]);
    assert_eq!(check_hazards_for_rects(Some(&prev_ab), &[], &haz(vec![sh_a_anim.clone(), sh_b]), &cover_a, mode_ok(), BlurPrefix::NONE), Ok(()));

    // With scroll blit active (`allow_layer_redraw = false`), shader falls back to DisjointOnly.
    let scroll_mode = FrameRenderMode { allow_layer_redraw: false, ..mode_ok() };
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![sh_a.clone()]), &disjoint, scroll_mode, BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![sh_a]), &partial_hit, scroll_mode, BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev_a), &[], &haz(vec![sh_a_anim]), &cover_a, scroll_mode, BlurPrefix::NONE), Err("layer"));
}

#[test]
fn check_hazards_pointwise_mask_allows_child_edits_and_requires_cover_for_mask_or_cache_changes() {
    let c1 = LayerContentSig::Rendered { len: 3, hash: (1, 2) };
    let c2 = LayerContentSig::Rendered { len: 3, hash: (5, 6) };
    let m1 = make_layer([20, 20, 120, 80], (0x44, 0x55), LayerPartialMode::Pointwise, c1);
    let m1_child = make_layer([20, 20, 120, 80], (0x44, 0x55), LayerPartialMode::Pointwise, c2);
    let m1_stops = make_layer([20, 20, 120, 80], (0x77, 0x88), LayerPartialMode::Pointwise, c1);
    let haz = |entries: Vec<LayerHazard>| LayerHazards { entries, ..Default::default() };
    let prev_m1 = RetainedHazards { layers: vec![m1.clone()], srgb_blend: true, ..Default::default() };

    let disjoint = [[240, 20, 260, 40]];
    let child_rect = [[30, 30, 46, 46]];
    let cover_m1 = [[18, 18, 122, 82]];

    // Seed, unchanged, and rendered child-only edits allow small partial rects.
    assert_eq!(check_hazards_for_rects(None, &[], &haz(vec![m1.clone()]), &child_rect, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_m1), &[], &haz(vec![m1.clone()]), &disjoint, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_m1), &[], &haz(vec![m1.clone()]), &child_rect, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_m1), &[], &haz(vec![m1_child.clone()]), &child_rect, mode_ok(), BlurPrefix::NONE), Ok(()));

    // Mask stop/box/angle change requires covering full bounds.
    assert_eq!(check_hazards_for_rects(Some(&prev_m1), &[], &haz(vec![m1_stops.clone()]), &child_rect, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev_m1), &[], &haz(vec![m1_stops]), &cover_m1, mode_ok(), BlurPrefix::NONE), Ok(()));

    // Cached pointwise layer content swap still requires full bounds coverage.
    let cached_a = make_layer(
        [20, 20, 120, 80],
        (0x44, 0x55),
        LayerPartialMode::Pointwise,
        LayerContentSig::Cached { target_identity: 1, cache: Some((1, 2)), content_size: [100, 60] },
    );
    let cached_b = make_layer(
        [20, 20, 120, 80],
        (0x44, 0x55),
        LayerPartialMode::Pointwise,
        LayerContentSig::Cached { target_identity: 2, cache: Some((1, 3)), content_size: [100, 60] },
    );
    let prev_cached = RetainedHazards { layers: vec![cached_a], srgb_blend: true, ..Default::default() };
    assert_eq!(check_hazards_for_rects(Some(&prev_cached), &[], &haz(vec![cached_b.clone()]), &child_rect, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev_cached), &[], &haz(vec![cached_b]), &cover_m1, mode_ok(), BlurPrefix::NONE), Ok(()));

    // Scroll blit disables pointwise overlap and child edits.
    let scroll_mode = FrameRenderMode { allow_layer_redraw: false, ..mode_ok() };
    assert_eq!(check_hazards_for_rects(Some(&prev_m1), &[], &haz(vec![m1]), &disjoint, scroll_mode, BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_m1), &[], &haz(vec![m1_child]), &child_rect, scroll_mode, BlurPrefix::NONE), Err("layer"));
}

fn render_rt_fresh<S: 'static>(
    gpu: &Gpu,
    rt: &mut Runtime<S>,
    size: (u32, u32),
) -> Vec<u8> {
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    fresh.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, rt);
    target.read(&gpu.device)
}

#[test]
fn gpu_static_shader_and_mask_fade_y_take_partial_damage_for_disjoint_blinker() {
    let Some(gpu) = Gpu::test_headless() else { return };
    #[derive(Clone, Copy)]
    enum Mode { Shader, Mask }
    struct State { tick: u32, mode: Mode, overlap: bool }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let blinker_col = if s.tick % 2 == 0 { srgb_color(0.9, 0.2, 0.2) } else { srgb_color(0.2, 0.8, 0.9) };
        let blinker = el().key("blinker").size(16.0, 16.0).fill(blinker_col);
        let mut other = el()
            .key("other")
            .size(160.0, 48.0)
            .fill(srgb_color(0.85, 0.55, 0.15))
            .child(el().size(40.0, 20.0).fill(srgb_color(0.15, 0.35, 0.9)));
        other = match s.mode {
            Mode::Shader => other.shader(ElementShader::new(ShaderSpec::new(PASS_WGSL))),
            Mode::Mask => other.mask_fade_y(0.2, 0.2),
        };
        let mut root = col()
            .size(320.0, 240.0)
            .padding(16.0)
            .gap(120.0)
            .fill(srgb_color(0.12, 0.14, 0.18))
            .child(blinker)
            .child(other);
        if s.overlap {
            // Sibling overlapping the left half of `other` (y = 152..200).
            let ov_col = if s.tick % 2 == 0 { srgb_color(0.9, 0.1, 0.8) } else { srgb_color(0.1, 0.9, 0.4) };
            root = root.child(el().key("ov").absolute(16.0, 156.0).size(40.0, 24.0).fill(ov_col));
        }
        root
    }

    let size = (320u32, 240u32);
    for mode in [Mode::Shader, Mode::Mask] {
        let mut rt = Runtime::new(State { tick: 0, mode, overlap: false }, view, (320.0, 240.0), Env::new(true, 1.0));
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, size.0, size.1);
        let mut damage = Damage::default();
        let clear = rt.clear_color();

        // Frames 0..3: frame 0 un-armed, frames 1..2 prime & seed retained, frame 3+ Partial!
        let mut prev: Option<Vec<Instance>> = None;
        for step in 0..5u32 {
            rt.state.tick = step;
            rt.invalidate();
            rt.settle_all();
            rt.frame(step as f64 / 60.0);
            let plan = damage.plan_with(
                prev.as_deref(),
                &rt.instances,
                size,
                clear,
                1,
                GlyphAtlas::of(&rt.text.atlas),
                rt.fade_stops(),
                true,
                false,
            );
            prev = Some(rt.instances.clone());
            if let Plan::Part { draw, .. } = plan {
                // Blinker is 16x16; damage must stay tiny and disjoint from `other` (y >= 152).
                assert!(draw.iter().all(|r| r[1] + r[3] < 100), "unexpectedly large draw rects: {draw:?}");
                renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &draw, clear, size, OFFSCREEN_FORMAT, false);
            } else {
                assert_eq!(step, 0, "only frame 0 should be Plan::All");
            }
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            let drawn = renderer.damage_drawn();
            if step >= 3 {
                assert_eq!(drawn, Ok(KeptDraw::Partial), "step {step} must take partial damage");
                assert_eq!(target.read(&gpu.device), render_rt_fresh(&gpu, &mut rt, size));
            }
        }

        // Overlapping sibling flipping over static shader/mask also stays Partial with exact pixels.
        rt.state.overlap = true;
        for step in 5..8u32 {
            rt.state.tick = step;
            rt.invalidate();
            rt.settle_all();
            rt.frame(step as f64 / 60.0);
            let Plan::Part { draw, .. } = damage.plan_with(
                prev.as_deref(),
                &rt.instances,
                size,
                clear,
                1,
                GlyphAtlas::of(&rt.text.atlas),
                rt.fade_stops(),
                true,
                false,
            ) else {
                panic!("expected Plan::Part for overlapping sibling at step {step}");
            };
            prev = Some(rt.instances.clone());
            renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &draw, clear, size, OFFSCREEN_FORMAT, false);
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            let drawn = renderer.damage_drawn();
            assert_eq!(drawn, Ok(KeptDraw::Partial), "overlapping sibling step {step} must stay partial");
            assert_eq!(target.read(&gpu.device), render_rt_fresh(&gpu, &mut rt, size));
        }
    }
}

#[test]
fn gpu_animating_shader_moving_mask_and_child_in_mask_keep_partial_damage() {
    let Some(gpu) = Gpu::test_headless() else { return };
    struct AnimState {
        shader_t: f32,
        mask_fade: f32,
        mask_child_alt: bool,
        blinker_alt: bool,
    }
    fn view(s: &AnimState, _: &mut Cx<AnimState>) -> El {
        let blinker_col = if s.blinker_alt { srgb_color(0.9, 0.9, 0.1) } else { srgb_color(0.1, 0.5, 0.9) };
        let child_col = if s.mask_child_alt { srgb_color(0.95, 0.2, 0.2) } else { srgb_color(0.2, 0.4, 0.95) };
        let shader_box = el()
            .key("sh")
            .size(100.0, 40.0)
            .fill(srgb_color(0.8, 0.2, 0.2))
            .shader(
                ElementShader::new(ShaderSpec::new(TINT_PARAM_WGSL))
                    .uniforms(ShaderUniforms::new().f32(s.shader_t)),
            );
        let mask_box = el()
            .key("mk")
            .size(120.0, 60.0)
            .fill(srgb_color(0.2, 0.7, 0.4))
            .mask_fade_y(s.mask_fade, s.mask_fade)
            .padding(16.0)
            .child(el().key("mc").size(20.0, 20.0).fill(child_col));
        col()
            .size(320.0, 260.0)
            .padding(16.0)
            .gap(24.0)
            .fill(srgb_color(0.1, 0.12, 0.16))
            .child(el().key("bl").size(16.0, 16.0).fill(blinker_col))
            .child(shader_box)
            .child(mask_box)
    }

    let size = (320u32, 260u32);
    let mut rt = Runtime::new(
        AnimState { shader_t: 0.0, mask_fade: 0.15, mask_child_alt: false, blinker_alt: false },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let mut damage = Damage::default();
    let clear = rt.clear_color();
    let mut prev: Option<Vec<Instance>> = None;

    let mut run_step = |rt: &mut Runtime<AnimState>, t: f64, expect_partial: bool, label: &str| -> Vec<[u32; 4]> {
        rt.invalidate();
        rt.settle_all();
        rt.frame(t);
        let plan = damage.plan_with(
            prev.as_deref(),
            &rt.instances,
            size,
            clear,
            1,
            GlyphAtlas::of(&rt.text.atlas),
            rt.fade_stops(),
            true,
            false,
        );
        prev = Some(rt.instances.clone());
        let armed_draw = if let Plan::Part { draw, .. } = plan {
            renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &draw, clear, size, OFFSCREEN_FORMAT, false);
            draw
        } else {
            Vec::new()
        };
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, rt);
        let drawn = renderer.damage_drawn();
        if expect_partial {
            assert_eq!(drawn, Ok(KeptDraw::Partial), "{label}");
            assert_eq!(target.read(&gpu.device), render_rt_fresh(&gpu, rt, size), "{label} pixels");
        }
        armed_draw
    };

    // Frame 0..2: prime & seed retained via animating shader itself!
    run_step(&mut rt, 0.0, false, "frame 0");
    rt.state.shader_t = 0.25;
    run_step(&mut rt, 1.0 / 60.0, false, "frame 1 prime");
    rt.state.shader_t = 0.50;
    run_step(&mut rt, 2.0 / 60.0, false, "frame 2 seed");
    // Frame 3..4: animating shader takes Partial (only shader's bounds)!
    rt.state.shader_t = 0.75;
    run_step(&mut rt, 3.0 / 60.0, true, "animating shader frame 3");
    rt.state.shader_t = 1.0;
    run_step(&mut rt, 4.0 / 60.0, true, "animating shader frame 4");
    // Frame 5: shader stops, disjoint blinker flips -> Partial (retained hazards stayed synced!).
    rt.state.blinker_alt = true;
    run_step(&mut rt, 5.0 / 60.0, true, "disjoint blinker after animating shader");
    // Frame 6: mask fade changes -> Partial (only mask's bounds)!
    rt.state.mask_fade = 0.35;
    run_step(&mut rt, 6.0 / 60.0, true, "animating mask_fade_y");
    // Frame 7: child inside mask changes -> Partial (only child's small rect, smaller than 120x60 mask)!
    rt.state.mask_child_alt = true;
    let child_draw = run_step(&mut rt, 7.0 / 60.0, true, "child edit inside static mask_fade_y");
    assert!(!child_draw.is_empty() && child_draw.iter().all(|r| r[2] < 60 && r[3] < 40), "expected small child rect, got {child_draw:?}");
}

#[test]
fn gpu_non_local_shader_child_edit_after_retained_seeded_still_aborts_and_updates() {
    let Some(gpu) = Gpu::test_headless() else { return };
    struct S { green: bool, blinker: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let child_col = if s.green { srgb_color(0.0, 1.0, 0.0) } else { srgb_color(1.0, 0.0, 0.0) };
        let blink_col = if s.blinker { srgb_color(0.2, 0.2, 0.9) } else { srgb_color(0.9, 0.9, 0.2) };
        col()
            .size(160.0, 128.0)
            .padding(8.0)
            .gap(40.0)
            .fill(srgb_color(0.08, 0.08, 0.1))
            .child(
                el().size(64.0, 32.0)
                    .shader(ElementShader::new(SHIFT_RIGHT_WGSL))
                    .child(el().size(16.0, 16.0).fill(child_col)),
            )
            .child(el().size(16.0, 16.0).fill(blink_col))
    }
    let size = (160u32, 128u32);
    let mut rt = Runtime::new(S { green: false, blinker: false }, view, (160.0, 128.0), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let mut damage = Damage::default();
    let clear = rt.clear_color();
    let mut prev: Option<Vec<Instance>> = None;

    // Seed retained with disjoint blinker frames until KeptDraw::Partial is active.
    for step in 0..4u32 {
        rt.state.blinker = step % 2 == 1;
        rt.invalidate();
        rt.settle_all();
        rt.frame(step as f64 / 60.0);
        let plan = damage.plan_with(prev.as_deref(), &rt.instances, size, clear, 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true, false);
        prev = Some(rt.instances.clone());
        if let Plan::Part { draw, .. } = plan {
            renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &draw, clear, size, OFFSCREEN_FORMAT, false);
        }
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let drawn = renderer.damage_drawn();
        if step == 3 {
            assert_eq!(drawn, Ok(KeptDraw::Partial));
        }
    }
    assert_rgba_near(pixel_at(&target.read(&gpu.device), size.0, 48, 16), [255, 0, 0, 255], 2, "initial shifted pixel");

    // Now flip the 16x16 left child inside SHIFT_RIGHT_WGSL: Damage::plan emits a rect < 48,
    // which does NOT cover the 64x32 shader bounds -> must abort to Whole and update x=48!
    rt.state.green = true;
    rt.invalidate();
    rt.settle_all();
    rt.frame(4.0 / 60.0);
    let Plan::Part { draw, .. } = damage.plan_with(prev.as_deref(), &rt.instances, size, clear, 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true, false) else {
        panic!("expected Plan::Part for child inside shader");
    };
    assert!(draw.iter().all(|r| r[0] + r[2] < 48), "child rect must not cover shifted x=48: {draw:?}");
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &draw, clear, size, OFFSCREEN_FORMAT, false);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(renderer.damage_drawn(), Err("layer"));
    assert_rgba_near(pixel_at(&target.read(&gpu.device), size.0, 48, 16), [0, 255, 0, 255], 2, "updated shifted pixel");
}

#[test]
fn gpu_static_drop_shadow_and_mask_low_level_hazards() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (320u32, 160u32);
    let clear = [0.06, 0.06, 0.09, 1.0];
    let mut rt = Runtime::new((), |_: &(), _| el().size(1.0, 1.0), (1.0, 1.0), Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // Drop shadow at [40, 40, 40, 40], offset (12, 0), sigma 4 -> right reach = 24 -> screen x1 = 104, padded 105.
    let ds = LayerDropShadowDraw::new(
        0,
        [40.0, 40.0, 40.0, 40.0],
        &[DropShadowEntry { offset_px: [12.0, 0.0], sigma_px: 4.0, color: [0.0, 0.0, 0.0, 0.7] }],
    )
    .expect("valid drop shadow");
    let mut ds_marker = Instance::begin_layer([40.0, 40.0, 40.0, 40.0], NO_CLIP, LayerSpec::default());
    ds_marker.params[3] = LAYER_DROP_SHADOW_PARAM;
    ds_marker.uv = pack_u64_f32(ds.state_hash);
    let mk_scene = |swatch: [f32; 4]| vec![
        ds_marker,
        rect_inst([40.0, 40.0, 40.0, 40.0], [0.9, 0.3, 0.2, 1.0]),
        Instance::end_layer(),
        rect_inst([240.0, 60.0, 24.0, 24.0], swatch),
    ];
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let far = [[238u32, 58, 28, 28]];

    renderer.set_layer_drop_shadows(&[ds]);
    for (step, swatch) in [
        [1.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
    ]
    .into_iter()
    .enumerate()
    {
        let insts = mk_scene(swatch);
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, &insts, &far, clear, size, OFFSCREEN_FORMAT, false);
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, &insts, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(&gpu.queue, enc);
        if step < 2 {
            assert_eq!(drawn, Ok(KeptDraw::Whole));
        } else {
            assert_eq!(drawn, Ok(KeptDraw::Partial), "disjoint drop_shadow must allow partial damage");
        }
    }

    // Dirty rect touching the drop shadow reach halo (x=100, outside sharp box [40..80]) must abort!
    let insts = mk_scene([0.0, 1.0, 0.0, 1.0]);
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &insts, &[[100, 50, 12, 12]], clear, size, OFFSCREEN_FORMAT, false);
    renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, &insts, size);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    assert_eq!(renderer.damage_drawn(), Err("layer"));
    renderer.submit(&gpu.queue, enc);
    renderer.set_layer_drop_shadows(&[]);

    // Low-level LayerMaskDraw: direct mask edit with disjoint rect must still abort cleanly!
    let mk_a = LayerMaskDraw::new(0, [20.0, 20.0, 60.0, 60.0], 0.0, &[(0.0, 0.0), (1.0, 1.0)]);
    let mk_b = LayerMaskDraw::new(0, [20.0, 20.0, 60.0, 60.0], 0.0, &[(0.0, 1.0), (1.0, 0.0)]);
    let mut m_marker = Instance::begin_layer([20.0, 20.0, 60.0, 60.0], NO_CLIP, LayerSpec::default());
    m_marker.params[3] = LAYER_MASK_PARAM;
    m_marker.uv = pack_u64_f32(mk_a.state_hash);
    let mask_scene = vec![
        m_marker,
        rect_inst([20.0, 20.0, 60.0, 60.0], [0.8, 0.8, 0.2, 1.0]),
        Instance::end_layer(),
        rect_inst([240.0, 60.0, 24.0, 24.0], [0.2, 0.8, 0.8, 1.0]),
    ];
    renderer.set_layer_masks(&[mk_a]);
    for expected in [Ok(KeptDraw::Whole), Ok(KeptDraw::Partial)] {
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, &mask_scene, &far, clear, size, OFFSCREEN_FORMAT, false);
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, &mask_scene, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        assert_eq!(renderer.damage_drawn(), expected);
        renderer.submit(&gpu.queue, enc);
    }
    renderer.set_layer_masks(&[mk_b]);
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &mask_scene, &far, clear, size, OFFSCREEN_FORMAT, false);
    renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, &mask_scene, size);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    assert_eq!(renderer.damage_drawn(), Err("layer"), "changed mask with uncovered disjoint rect must abort");
    renderer.submit(&gpu.queue, enc);
    renderer.set_layer_masks(&[]);
}
