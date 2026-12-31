//! Deterministic unit, `cpu_boot` pixel-parity, `wgpu::BlendState` preset, `PaintKeep`
//! invalidation, and headless GPU offscreen tests for [`BlendMode`] and [`El::blend_mode`].

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::f32::consts::FRAC_PI_2;
use std::mem::{align_of, size_of};

use crate::color::srgb_decode;
use crate::el::Visual;
use crate::render::cpu_boot::{self, Scene as CpuScene, Target as CpuTarget};
use crate::render::{
    Blend, BlendMode, Gpu, Instance, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer,
    blend_mode_state, blend_state,
};
use crate::runtime::{Node, same_visual};
use crate::{Color, Cx, El, Env, Runtime, Tx, el};

fn srgb_rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a }
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32, clear: [f32; 4]) -> Vec<u8> {
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), clear).spatial_nodes(rt.spatial_nodes());
    assert_eq!(scene.needs_gpu(), None, "BlendMode must render natively on cpu_boot without NeedsGpu");
    cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, w, h), 1)
        .expect("cpu_boot paints BlendMode layers");
    bgra
}

fn rgba_from_bgra(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]]
}

fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

fn assert_rgba_near(actual: [u8; 4], expected: [u8; 4], tol: u8, label: &str) {
    for ch in 0..4 {
        assert!(
            actual[ch].abs_diff(expected[ch]) <= tol,
            "{label}: channel {ch} got {actual:?}, expected {expected:?} (tol {tol})",
        );
    }
}

fn enable_strict_keep<S: 'static>(_rt: &mut Runtime<S>) {
    #[cfg(debug_assertions)]
    {
        _rt.core_mut().paint.keep.or_insert().strict_check = true;
    }
}

fn assert_no_keep_mismatches<S: 'static>(_rt: &Runtime<S>) {
    #[cfg(debug_assertions)]
    assert_eq!(_rt.core().paint.keep.or_init().check_mismatches, 0);
}

/// Evaluates a fixed-function [`wgpu::BlendComponent`] on a channel, verifying algebra against
/// [`BlendMode::blend_premul_f32`].
fn eval_factor(factor: rune_gpu::BlendFactor, src: f32, sa: f32, dst: f32, da: f32) -> f32 {
    match factor {
        rune_gpu::BlendFactor::Zero => 0.0,
        rune_gpu::BlendFactor::One => 1.0,
        rune_gpu::BlendFactor::Src => src,
        rune_gpu::BlendFactor::OneMinusSrc => 1.0 - src,
        rune_gpu::BlendFactor::SrcAlpha => sa,
        rune_gpu::BlendFactor::OneMinusSrcAlpha => 1.0 - sa,
        rune_gpu::BlendFactor::Dst => dst,
        rune_gpu::BlendFactor::OneMinusDst => 1.0 - dst,
        rune_gpu::BlendFactor::DstAlpha => da,
        rune_gpu::BlendFactor::OneMinusDstAlpha => 1.0 - da,
        other => panic!("unexpected BlendFactor in preset: {other:?}"),
    }
}

fn eval_component(comp: rune_gpu::BlendComponent, src: f32, sa: f32, dst: f32, da: f32) -> f32 {
    let sf = eval_factor(comp.src_factor, src, sa, dst, da);
    let df = eval_factor(comp.dst_factor, src, sa, dst, da);
    match comp.operation {
        rune_gpu::BlendOperation::Add => src * sf + dst * df,
        rune_gpu::BlendOperation::Subtract => src * sf - dst * df,
        rune_gpu::BlendOperation::ReverseSubtract => dst * df - src * sf,
        rune_gpu::BlendOperation::Min => {
            assert_eq!(comp.src_factor, rune_gpu::BlendFactor::One, "WebGPU requires One for Min");
            assert_eq!(comp.dst_factor, rune_gpu::BlendFactor::One, "WebGPU requires One for Min");
            src.min(dst)
        }
        rune_gpu::BlendOperation::Max => {
            assert_eq!(comp.src_factor, rune_gpu::BlendFactor::One, "WebGPU requires One for Max");
            assert_eq!(comp.dst_factor, rune_gpu::BlendFactor::One, "WebGPU requires One for Max");
            src.max(dst)
        }
    }
}

fn eval_wgpu_blend_state(state: rune_gpu::BlendState, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    [
        eval_component(state.color, src[0], src[3], dst[0], dst[3]),
        eval_component(state.color, src[1], src[3], dst[1], dst[3]),
        eval_component(state.color, src[2], src[3], dst[2], dst[3]),
        eval_component(state.alpha, src[3], src[3], dst[3], dst[3]),
    ]
}

#[test]
fn size_invariants_preserved() {
    assert_eq!(size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert!(size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes, got {}", size_of::<Tx>());
    #[cfg(target_pointer_width = "64")]
    assert!(size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    assert_eq!(size_of::<Visual>(), 32, "Visual must remain strictly 32 bytes");
    assert_eq!(size_of::<LayerSpec>(), 16, "LayerSpec ABI must remain 16 bytes");
    assert_eq!(size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
    assert_eq!(size_of::<BlendMode>(), 1);
    assert_eq!(align_of::<BlendMode>(), 1);
    assert_eq!(size_of::<Option<BlendMode>>(), 1);
}

#[test]
fn normal_blend_mode_has_zero_cold_alloc_and_zero_layer_overhead() {
    let plain = el().blend_mode(BlendMode::Normal);
    assert!(plain.vis.cold.is_empty(), "Normal must not allocate VisualCold");
    assert_eq!(plain.vis.blend_mode(), BlendMode::Normal);

    let reset = el().blend_mode(BlendMode::Multiply).blend_mode(BlendMode::Normal);
    assert_eq!(reset.vis.blend_mode(), BlendMode::Normal);

    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(48.0, 48.0)
                .fill(srgb_rgba(0.8, 0.2, 0.4, 1.0))
                .blend_mode(BlendMode::Normal)
        },
        (48.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.instances.iter().all(|i| i.kind() != Some(crate::render::Kind::Layer)),
        "BlendMode::Normal must emit zero KIND_LAYER markers"
    );

    // Instance params[0] bitfield roundtrip preserves both PlusLighter (bit 0) and BlendMode (bits 1..).
    for blend in [Blend::SourceOver, Blend::PlusLighter] {
        for &mode in &BlendMode::ALL {
            let mut inst = Instance::begin_layer(
                [0.0, 0.0, 32.0, 32.0],
                NO_CLIP,
                LayerSpec { opacity: 0.75, blend, ..Default::default() },
            )
            .with_blend_mode(mode);
            assert_eq!(inst.layer_blend(), blend);
            assert_eq!(inst.layer_blend_mode(), mode);
            if mode == BlendMode::Normal {
                let want = if blend == Blend::PlusLighter { 1.0 } else { 0.0 };
                assert_eq!(inst.params[0], want, "Normal must keep exact legacy params[0]");
            }
            inst.scale_opacity(0.5);
            assert_eq!(inst.layer_blend(), blend, "scale_opacity must preserve layer_blend");
            assert_eq!(inst.layer_blend_mode(), mode, "scale_opacity must preserve layer_blend_mode");
        }
    }
}

#[test]
fn wgpu_blend_state_presets_match_exact_math_and_webgpu_rules() {
    assert_eq!(blend_state(Blend::SourceOver), blend_mode_state(BlendMode::Normal));
    assert_eq!(blend_state(Blend::PlusLighter), blend_mode_state(BlendMode::PlusLighter));
    assert_eq!(blend_mode_state(BlendMode::Normal), rune_gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);

    let test_pairs: &[([f32; 4], [f32; 4])] = &[
        ([0.6, 0.2, 0.8, 1.0], [0.5, 0.5, 0.5, 1.0]),
        ([0.4, 0.2, 0.1, 0.5], [0.2, 0.4, 0.6, 0.8]),
        ([0.0, 0.0, 0.0, 0.0], [0.3, 0.5, 0.7, 0.9]),
        ([0.9, 0.8, 0.7, 1.0], [0.0, 0.0, 0.0, 0.0]),
    ];

    for &mode in &BlendMode::ALL {
        let state = blend_mode_state(mode);
        // Premultiplied alpha must never square src alpha via BlendFactor::SrcAlpha.
        assert_ne!(
            state.alpha.src_factor,
            rune_gpu::BlendFactor::SrcAlpha,
            "{mode:?} alpha must use premultiplied One, not BlendComponent::OVER"
        );
        if mode == BlendMode::Difference {
            // Fixed-function fallback is exclusion (S + D - 2*S*D), exact on black/white endpoints.
            for &(src, dst) in &[
                ([1.0, 1.0, 1.0, 1.0], [0.2, 0.5, 0.8, 1.0]),
                ([0.0, 0.0, 0.0, 1.0], [0.2, 0.5, 0.8, 1.0]),
                ([0.3, 0.6, 0.9, 1.0], [1.0, 1.0, 1.0, 1.0]),
            ] {
                let gpu_eval = eval_wgpu_blend_state(state, src, dst);
                let cpu_eval = mode.blend_premul_f32(src, dst);
                for ch in 0..4 {
                    assert!((gpu_eval[ch] - cpu_eval[ch]).abs() <= 1e-6, "{mode:?} fallback ch={ch}");
                }
            }
            continue;
        }
        if mode == BlendMode::Multiply {
            // Fixed-function Multiply is exact for all Sa whenever Da == 1 (opaque-backdrop fast
            // path and non-splittable fallback); translucent backdrops run exact WGSL.
            for &(src, dst) in &[
                ([0.6, 0.2, 0.8, 1.0], [0.5, 0.7, 0.3, 1.0]),
                ([0.4, 0.2, 0.1, 0.5], [0.5, 0.7, 0.3, 1.0]),
                ([0.0, 0.0, 0.0, 0.0], [0.5, 0.7, 0.3, 1.0]),
            ] {
                let gpu_eval = eval_wgpu_blend_state(state, src, dst);
                let cpu_eval = mode.blend_premul_f32(src, dst);
                for ch in 0..4 {
                    assert!((gpu_eval[ch] - cpu_eval[ch]).abs() <= 1e-6, "{mode:?} opaque dst ch={ch}");
                }
            }
            continue;
        }
        if matches!(mode, BlendMode::Darken | BlendMode::Lighten) {
            // Fixed-function Min/Max fallback is exact when both Sa == 1 and Da == 1 (and checks
            // WebGPU's One/One factor requirement); splittable passes run exact WGSL.
            let src = [0.6, 0.2, 0.8, 1.0];
            let dst = [0.5, 0.5, 0.5, 1.0];
            let gpu_eval = eval_wgpu_blend_state(state, src, dst);
            let cpu_eval = mode.blend_premul_f32(src, dst);
            for ch in 0..4 {
                assert!((gpu_eval[ch] - cpu_eval[ch]).abs() <= 1e-6, "{mode:?} opaque ch={ch}");
            }
            continue;
        }
        if mode.reads_backdrop() {
            // Remaining programmable modes fall back to premultiplied source-over when a pass
            // cannot split or runtime WGSL is unavailable; splittable layers run exact WGSL.
            assert_eq!(state, rune_gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING, "{mode:?} fallback");
            continue;
        }
        for &(src, dst) in test_pairs {
            let gpu_eval = eval_wgpu_blend_state(state, src, dst);
            let cpu_eval = mode.blend_premul_f32(src, dst);
            for ch in 0..4 {
                assert!(
                    (gpu_eval[ch] - cpu_eval[ch]).abs() <= 1e-6,
                    "{mode:?} src={src:?} dst={dst:?} ch={ch}: wgpu={gpu_eval:?} cpu={cpu_eval:?}",
                );
            }
        }
    }
}

#[test]
fn cpu_boot_pixel_parity_against_exact_math_for_every_mode() {
    struct Scene {
        mode: BlendMode,
        dst: Color,
        src: Color,
    }
    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        el().size(32.0, 32.0)
            .child(el().absolute(0.0, 0.0).size(32.0, 32.0).fill(s.dst))
            .child(el().absolute(8.0, 8.0).size(16.0, 16.0).fill(s.src).blend_mode(s.mode))
    }

    let cases: &[([f32; 4], [f32; 4], &str)] = &[
        ([0.6, 0.2, 0.8, 1.0], [0.5, 0.7, 0.3, 1.0], "opaque over opaque"),
        ([0.8, 0.4, 0.2, 0.5], [0.25, 0.5, 0.75, 0.8], "translucent over translucent"),
        ([0.9, 0.7, 0.3, 0.6], [0.4, 0.2, 0.8, 1.0], "translucent over opaque"),
    ];

    for &(src_straight, dst_straight, label) in cases {
        let src_col = srgb_rgba(src_straight[0], src_straight[1], src_straight[2], src_straight[3]);
        let dst_col = srgb_rgba(dst_straight[0], dst_straight[1], dst_straight[2], dst_straight[3]);
        let src_premul = src_col.premul_srgb(1.0);
        let dst_premul = dst_col.premul_srgb(1.0);

        for &mode in &BlendMode::ALL {
            let mut rt = Runtime::new(
                Scene { mode, dst: dst_col, src: src_col },
                view,
                (32.0, 32.0),
                Env::new(true, 1.0),
            );
            rt.set_srgb_blend(true);
            rt.frame(0.0);

            let bgra = render_cpu(&rt, 32, 32, [0.0, 0.0, 0.0, 0.0]);
            let expected = mode.blend_premul_unorm(src_premul, dst_premul).map(|v| (v * 255.0).round() as u8);
            let actual = rgba_from_bgra(&bgra, 32, 16, 16);
            assert_rgba_near(actual, expected, 1, &format!("{mode:?} ({label})"));

            // Pixels outside the blended layer remain untouched backdrop.
            let outside = rgba_from_bgra(&bgra, 32, 2, 2);
            let want_bg = dst_premul.map(|v| (v * 255.0).round() as u8);
            assert_rgba_near(outside, want_bg, 1, &format!("{mode:?} ({label}) outside"));
        }
    }
}

#[test]
fn cpu_boot_nested_layer_dissolve_and_quarter_turn_parity() {
    let dst_col = srgb_rgba(0.4, 0.6, 0.8, 1.0);
    let src_col = srgb_rgba(0.8, 0.3, 0.5, 1.0);

    // 1. Nested BlendMode::Multiply inside an isolated layer_opacity(0.8) parent (depth > 0 f16 path).
    fn nested_view(&(dst, src): &(Color, Color), _: &mut Cx<(Color, Color)>) -> El {
        el().size(32.0, 32.0)
            .layer_opacity(0.8)
            .child(el().absolute(0.0, 0.0).size(32.0, 32.0).fill(dst))
            .child(el().absolute(4.0, 4.0).size(24.0, 24.0).fill(src).blend_mode(BlendMode::Multiply))
    }
    let mut rt_nested = Runtime::new((dst_col, src_col), nested_view, (32.0, 32.0), Env::new(true, 1.0));
    rt_nested.set_srgb_blend(true);
    rt_nested.frame(0.0);
    let nested_bgra = render_cpu(&rt_nested, 32, 32, [0.0, 0.0, 0.0, 0.0]);
    let inner = BlendMode::Multiply.blend_premul_unorm(src_col.premul_srgb(1.0), dst_col.premul_srgb(1.0));
    let expected_nested = inner.map(|v| (v * 0.8 * 255.0).round() as u8);
    assert_rgba_near(rgba_from_bgra(&nested_bgra, 32, 16, 16), expected_nested, 2, "nested Multiply");

    // 2. El::dissolve() + El::blend_mode(BlendMode::Screen) coexist on one scope cleanly.
    let c1 = srgb_rgba(0.6, 0.1, 0.0, 1.0);
    let c2 = srgb_rgba(0.0, 0.1, 0.6, 1.0);
    fn dissolve_view(&(dst, a, b): &(Color, Color, Color), _: &mut Cx<(Color, Color, Color)>) -> El {
        el().size(32.0, 32.0)
            .child(el().absolute(0.0, 0.0).size(32.0, 32.0).fill(dst))
            .child(
                el().absolute(4.0, 4.0)
                    .size(24.0, 24.0)
                    .dissolve()
                    .blend_mode(BlendMode::Screen)
                    .child(el().absolute(0.0, 0.0).size(24.0, 24.0).opacity(0.5).fill(a))
                    .child(el().absolute(0.0, 0.0).size(24.0, 24.0).opacity(0.5).fill(b)),
            )
    }
    let mut rt_dissolve = Runtime::new((dst_col, c1, c2), dissolve_view, (32.0, 32.0), Env::new(true, 1.0));
    rt_dissolve.set_srgb_blend(true);
    rt_dissolve.frame(0.0);
    let dissolve_layer = rt_dissolve
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.layer_blend_mode() == BlendMode::Screen)
        .expect("dissolve + blend_mode layer");
    assert_eq!(dissolve_layer.layer_blend(), Blend::PlusLighter);
    let dissolve_bgra = render_cpu(&rt_dissolve, 32, 32, [0.0, 0.0, 0.0, 0.0]);
    let dissolved_src = BlendMode::PlusLighter.blend_premul_unorm(c1.premul_srgb(0.5), c2.premul_srgb(0.5));
    let expected_screen = BlendMode::Screen
        .blend_premul_unorm(dissolved_src, dst_col.premul_srgb(1.0))
        .map(|v| (v * 255.0).round() as u8);
    assert_rgba_near(rgba_from_bgra(&dissolve_bgra, 32, 16, 16), expected_screen, 2, "dissolve + Screen");

    // 3. Quarter-turned layer (`El::rotate(FRAC_PI_2)`) with `El::blend_mode(BlendMode::Multiply)`.
    fn turn_view(&(dst, src): &(Color, Color), _: &mut Cx<(Color, Color)>) -> El {
        el().size(32.0, 32.0)
            .child(el().absolute(0.0, 0.0).size(32.0, 32.0).fill(dst))
            .child(
                el().absolute(8.0, 8.0)
                    .size(16.0, 16.0)
                    .rotate(FRAC_PI_2)
                    .blend_mode(BlendMode::Multiply)
                    .child(el().size(16.0, 16.0).fill(src)),
            )
    }
    let mut rt_turn = Runtime::new((dst_col, src_col), turn_view, (32.0, 32.0), Env::new(true, 1.0));
    rt_turn.set_srgb_blend(true);
    rt_turn.frame(0.0);
    let turn_bgra = render_cpu(&rt_turn, 32, 32, [0.0, 0.0, 0.0, 0.0]);
    let expected_turn = BlendMode::Multiply
        .blend_premul_unorm(src_col.premul_srgb(1.0), dst_col.premul_srgb(1.0))
        .map(|v| (v * 255.0).round() as u8);
    assert_rgba_near(rgba_from_bgra(&turn_bgra, 32, 16, 16), expected_turn, 2, "quarter-turn Multiply");
}

#[test]
fn paint_keep_same_visual_and_snapshot_invalidation() {
    assert!(same_visual(&el().vis, &el().blend_mode(BlendMode::Normal).vis));
    assert!(!same_visual(&el().vis, &el().blend_mode(BlendMode::Multiply).vis));
    assert!(!same_visual(
        &el().blend_mode(BlendMode::Multiply).vis,
        &el().blend_mode(BlendMode::Screen).vis,
    ));
    assert!(same_visual(
        &el().blend_mode(BlendMode::Screen).vis,
        &el().blend_mode(BlendMode::Screen).vis,
    ));

    struct KeepSt {
        mode: BlendMode,
        bg: Color,
        fg: Color,
    }
    fn keep_view(st: &KeepSt, _: &mut Cx<KeepSt>) -> El {
        el().size(32.0, 32.0)
            .child(el().absolute(0.0, 0.0).size(32.0, 32.0).fill(st.bg))
            .child(el().key("fx").absolute(4.0, 4.0).size(24.0, 24.0).fill(st.fg).blend_mode(st.mode))
    }

    let bg = srgb_rgba(0.5, 0.6, 0.8, 1.0);
    let fg = srgb_rgba(0.8, 0.4, 0.2, 1.0);
    let mut rt = Runtime::new(
        KeepSt { mode: BlendMode::Normal, bg, fg },
        keep_view,
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    enable_strict_keep(&mut rt);
    rt.set_srgb_blend(true);

    // Step snapshot assertions on a sibling runtime so `frame_snapshot` neither clears `rt.instances`
    // nor sets `keep.off_once` between `PaintKeep` frames.
    let mut rt_snap = Runtime::new(
        KeepSt { mode: BlendMode::Normal, bg, fg },
        keep_view,
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_snap.set_srgb_blend(true);

    let sequence = [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::DstOut,
        BlendMode::Normal,
    ];
    for (step, &mode) in sequence.iter().enumerate() {
        if step > 0 {
            rt.update(|s, tx| {
                s.mode = mode;
                tx.instant();
            });
            rt_snap.update(|s, tx| {
                s.mode = mode;
                tx.instant();
            });
        }
        rt.frame(step as f64 * 0.016);
        assert_no_keep_mismatches(&rt);

        let layer_modes: Vec<BlendMode> = rt
            .instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Layer))
            .map(Instance::layer_blend_mode)
            .collect();
        if mode.is_normal() {
            assert!(layer_modes.is_empty(), "step {step}: Normal must emit zero layers");
        } else {
            assert_eq!(layer_modes, vec![mode], "step {step}: expected layer for {mode:?}");
        }

        let px = render_cpu(&rt, 32, 32, [0.0, 0.0, 0.0, 0.0]);
        let want = mode
            .blend_premul_unorm(fg.premul_srgb(1.0), bg.premul_srgb(1.0))
            .map(|v| (v * 255.0).round() as u8);
        assert_rgba_near(rgba_from_bgra(&px, 32, 16, 16), want, 1, &format!("keep step {step} {mode:?}"));

        let snap = rt_snap.frame_snapshot(step as f64 * 0.016).snapshot;
        let warned = snap.diagnostics.iter().any(|u| u.feature == "blend_mode");
        assert_eq!(warned, !mode.is_normal(), "step {step}: snapshot blend_mode warning mismatch");
    }
}

#[test]
fn gpu_offscreen_and_cpu_boot_parity_across_all_blend_modes() {
    let Some(gpu) = Gpu::test_headless() else { return };

    struct ParitySt {
        mode: BlendMode,
        bg: Color,
        fg: Color,
    }
    fn parity_view(st: &ParitySt, _: &mut Cx<ParitySt>) -> El {
        el().size(32.0, 32.0)
            .child(el().absolute(0.0, 0.0).size(32.0, 32.0).fill(st.bg))
            .child(el().absolute(8.0, 8.0).size(16.0, 16.0).fill(st.fg).blend_mode(st.mode))
    }

    let bg = srgb_rgba(0.25, 0.5, 0.75, 0.8);
    let fg = srgb_rgba(0.8, 0.4, 0.2, 0.5);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 32, 32);

    for &mode in &BlendMode::ALL {
        let mut rt = Runtime::new(
            ParitySt { mode, bg, fg },
            parity_view,
            (32.0, 32.0),
            Env::new(true, 1.0),
        );
        rt.transparent = true;
        rt.set_srgb_blend(true);
        rt.frame(0.0);

        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let gpu_rgba = target.read(&gpu.device);
        let cpu_bgra = render_cpu(&rt, 32, 32, [0.0, 0.0, 0.0, 0.0]);

        let g_in = rgba_at(&gpu_rgba, 32, 16, 16);
        let c_in = rgba_from_bgra(&cpu_bgra, 32, 16, 16);
        assert_rgba_near(g_in, c_in, 1, &format!("GPU vs CPU inside for {mode:?}"));

        let g_out = rgba_at(&gpu_rgba, 32, 2, 2);
        let c_out = rgba_from_bgra(&cpu_bgra, 32, 2, 2);
        assert_rgba_near(g_out, c_out, 1, &format!("GPU vs CPU outside for {mode:?}"));
    }
}

#[test]
fn clear_color_derives_from_first_opaque_ground_rect_and_skips_in_ground_range() {
    use rune_render_core::draw::ground::{PassTarget, cleared_ground_range, ground_of};
    use rune_gpu::TextureFormat as F;

    let bg = Color { r: 0.08, g: 0.12, b: 0.18, a: 1.0 };
    let accent = Color { r: 0.85, g: 0.35, b: 0.20, a: 1.0 };

    // Transparent root (e.g. a zoom wrapper) whose first child paints the full-viewport opaque
    // ground rect: `clear_color()` must match `instances[0].fill` and skip index 0 across both
    // sRGB and linear blend modes and fractional scale + zoom.
    for (srgb_blend, format, scale, zoom) in [
        (true, F::Bgra8Unorm, 1.0f32, 1.0f32),
        (true, F::Rgba8Unorm, 1.25, 1.1),
        (false, F::Bgra8UnormSrgb, 1.0, 1.0),
        (false, F::Rgba16Float, 1.25, 1.1),
    ] {
        let mut rt = Runtime::new(
            (bg, accent, zoom),
            |&(bg, accent, zoom), cx: &mut Cx<(Color, Color, f32)>| {
                cx.zoom(zoom);
                el().w_full().h_full().child(
                    el().w_full()
                        .h_full()
                        .fill(bg)
                        .child(el().absolute(12.0, 12.0).size(40.0, 24.0).fill(accent)),
                )
            },
            (200.0, 120.0),
            Env::new(true, scale),
        );
        rt.set_srgb_blend(srgb_blend);
        // Before first frame (`instances` empty), falls back to opaque black.
        assert_eq!(rt.clear_color(), [0.0, 0.0, 0.0, 1.0]);

        rt.frame(0.0);
        let clear = rt.clear_color();
        assert_eq!(clear, rt.instances[0].fill, "srgb={srgb_blend} scale={scale} zoom={zoom}");
        let expected_fill = if srgb_blend { bg.premul_srgb(1.0) } else { bg.premul(1.0) };
        assert_eq!(clear, expected_fill);

        let vp = ((200.0 * scale).round() as u32, (120.0 * scale).round() as u32);
        let ground = ground_of(rt.instances.first(), vp, srgb_blend);
        assert!(ground.is_some(), "instances[0] must qualify as GroundFill for {vp:?}");
        let count = rt.instances.len() as u32;
        assert!(count >= 2);
        let target = PassTarget {
            renderer_format: format,
            pass_format: format,
            tex_format: format,
            viewport: vp,
            tex_size: vp,
            plain_tex: true,
        };
        let load = rune_gpu::LoadOp::Clear(rune_gpu::Color {
            r: f64::from(clear[0]),
            g: f64::from(clear[1]),
            b: f64::from(clear[2]),
            a: f64::from(clear[3]),
        });
        assert_eq!(
            cleared_ground_range(ground, srgb_blend, target, false, true, &load, 0..count),
            1..count,
            "srgb={srgb_blend} {format:?}: cleared_ground_range must skip instance 0",
        );

        // Switching `srgb_blend` before the next paint must not leak the stale blend-space fill.
        rt.set_srgb_blend(!srgb_blend);
        assert_eq!(rt.clear_color(), [0.0, 0.0, 0.0, 1.0]);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.clear_color(), rt.instances[0].fill);
    }

    // Wide-color Display P3 ground rect preserves extended-sRGB negative channels and linear bits.
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let mut rt_p3 = Runtime::new(
        p3_red,
        |&c, _: &mut Cx<Color>| el().w_full().h_full().child(el().w_full().h_full().fill(c)),
        (64.0, 48.0),
        Env::new(true, 1.0),
    );
    rt_p3.frame(0.0);
    assert_eq!(rt_p3.clear_color(), p3_red.premul_srgb(1.0));
    rt_p3.set_srgb_blend(false);
    rt_p3.frame(1.0 / 60.0);
    assert_eq!(rt_p3.clear_color(), [p3_red.r, p3_red.g, p3_red.b, 1.0]);

    // Transparent window must never derive an opaque clear color from `instances[0]`.
    let mut rt_trans = Runtime::new(
        bg,
        |&bg, _: &mut Cx<Color>| el().w_full().h_full().child(el().w_full().h_full().fill(bg)),
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_trans.set_transparent(true);
    rt_trans.frame(0.0);
    assert_eq!(rt_trans.clear_color(), [0.0; 4]);

    // Non-full-viewport, rounded, bordered, or translucent `instances[0]` must not alter clear.
    let fail_closed: [(&str, fn(&Color, &mut Cx<Color>) -> El); 4] = [
        ("partial", |&bg, _| el().w_full().h_full().child(el().size(80.0, 60.0).fill(bg))),
        ("rounded", |&bg, _| el().w_full().h_full().child(el().w_full().h_full().radius(10.0).fill(bg))),
        ("bordered", |&bg, _| el().w_full().h_full().child(el().w_full().h_full().border(1.0, Color::WHITE).fill(bg))),
        ("translucent", |&bg, _| el().w_full().h_full().child(el().w_full().h_full().fill(bg.alpha(0.5)))),
    ];
    for (label, view) in fail_closed {
        let mut rt = Runtime::new(bg, view, (160.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.clear_color(), [0.0, 0.0, 0.0, 1.0], "{label}: must not derive clear_color");
    }

    // `cpu_boot` output with derived clear matches opaque-black clear byte-for-byte.
    let mut rt_cpu = Runtime::new(
        (bg, accent),
        |&(bg, accent), _: &mut Cx<(Color, Color)>| {
            el().w_full().h_full().child(
                el().w_full()
                    .h_full()
                    .fill(bg)
                    .child(el().absolute(8.0, 8.0).size(32.0, 20.0).fill(accent.alpha(0.5))),
            )
        },
        (64.0, 48.0),
        Env::new(true, 1.0),
    );
    rt_cpu.frame(0.0);
    assert_eq!(rt_cpu.clear_color(), bg.premul_srgb(1.0));
    assert_eq!(
        render_cpu(&rt_cpu, 64, 48, rt_cpu.clear_color()),
        render_cpu(&rt_cpu, 64, 48, [0.0, 0.0, 0.0, 1.0]),
    );
}

#[test]
fn clear_color_for_validates_explicit_target_dimensions_against_ground_rect() {
    let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    for srgb_blend in [true, false] {
        let mut rt = Runtime::new(
            red,
            |&red, _: &mut Cx<Color>| el().w_full().h_full().child(el().w_full().h_full().fill(red)),
            (64.0, 48.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(srgb_blend);
        rt.frame(0.0);

        let want_red = if srgb_blend { red.premul_srgb(1.0) } else { red.premul(1.0) };
        assert_eq!(rt.clear_color_for([64.0, 48.0]), want_red, "srgb={srgb_blend}: exact 64x48 target derives red");
        assert_eq!(
            rt.clear_color_for([80.0, 48.0]),
            [0.0, 0.0, 0.0, 1.0],
            "srgb={srgb_blend}: wider 80x48 target must not derive red from 64x48 ground",
        );
        assert_eq!(
            rt.clear_color_for([64.0, 64.0]),
            [0.0, 0.0, 0.0, 1.0],
            "srgb={srgb_blend}: taller 64x64 target must not derive red from 64x48 ground",
        );
        assert_eq!(rt.clear_color_for([0.0, 48.0]), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(rt.clear_color_for([f32::NAN, 48.0]), [0.0, 0.0, 0.0, 1.0]);

        if srgb_blend {
            let px = render_cpu(&rt, 80, 48, rt.clear_color_for([80.0, 48.0]));
            assert_eq!(rgba_from_bgra(&px, 80, 16, 24), [255, 0, 0, 255], "inside 64x48 ground stays red");
            assert_eq!(rgba_from_bgra(&px, 80, 70, 24), [0, 0, 0, 255], "extra 16 columns stay black");
        }
    }
}

#[test]
fn integer_aligned_outer_layer_isolates_porter_duff_masking_on_cpu_and_gpu() {
    use bytemuck::Zeroable;
    use crate::render::KIND_RECT;
    use crate::render::layers::needed_layer_features;

    let rect = |r: [f32; 4], fill: [f32; 4]| Instance {
        rect: r,
        clip: NO_CLIP,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Zeroable::zeroed()
    };

    // Over an opaque #000000 backdrop at scale = 1.0: integer-aligned outer layer scoping a
    // semi-transparent fill composited with SrcIn / DstIn / SrcAtop over a solid white mask rect
    // covering only the left half of the outer bounds.
    let (w, h) = (64u32, 32u32);
    let bounds = [8.0, 4.0, 48.0, 24.0];
    let outer_clip = [8.0, 4.0, 56.0, 28.0];
    let mask_rect = [8.0, 4.0, 20.0, 24.0];
    let white = [1.0, 1.0, 1.0, 1.0];
    // Premultiplied 50%-alpha orange-red stop: (r=1.0, g=0.5, b=0.0, a=0.5) -> [0.5, 0.25, 0.0, 0.5].
    let semi_fill = [0.5, 0.25, 0.0, 0.5];
    let black = [0.0, 0.0, 0.0, 1.0];

    let build_scene = |mode: BlendMode| -> Vec<Instance> {
        let (first, second) = match mode {
            // DstIn masks the already-painted fill by the mask rect's alpha.
            BlendMode::DstIn => (rect(bounds, semi_fill), rect(mask_rect, white)),
            // SrcIn / SrcAtop paint the mask first, then composite the fill onto it.
            _ => (rect(mask_rect, white), rect(bounds, semi_fill)),
        };
        vec![
            rect([0.0, 0.0, w as f32, h as f32], black),
            Instance::begin_layer(bounds, outer_clip, LayerSpec::default()),
            first,
            Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default()).with_blend_mode(mode),
            second,
            Instance::end_layer(),
            Instance::end_layer(),
        ]
    };

    // Explicit `Instance::isolated()` requests `Feature::Isolation` even with Normal children.
    let explicit_iso = vec![
        Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default()).isolated(),
        rect(mask_rect, white),
        Instance::end_layer(),
    ];
    assert_eq!(needed_layer_features(&explicit_iso), (true, false, false));

    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = crate::pixels::ImageAtlas::default();
    let gpu = Gpu::test_headless();
    let mut gpu_pair = gpu.as_ref().map(|g| {
        let mut r = Renderer::new(&g.device, OFFSCREEN_FORMAT);
        r.set_srgb_blend(true);
        let t = Offscreen::new(&g.device, w, h);
        (r, t)
    });

    for (mode, want_masked) in [
        // SrcIn over solid white mask: exact semi_fill over black -> zero white leak!
        (BlendMode::SrcIn, [128u8, 64, 0, 255]),
        // DstIn of semi_fill by solid white mask: exact semi_fill over black -> zero white leak!
        (BlendMode::DstIn, [128u8, 64, 0, 255]),
        // SrcAtop over solid white mask blends semi_fill over white (rgb = [1.0, 0.75, 0.5]).
        (BlendMode::SrcAtop, [255u8, 191, 128, 255]),
    ] {
        let insts = build_scene(mode);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let scene = CpuScene::new(&insts, &atlas, &images, (w, h), black);
        assert_eq!(scene.needs_gpu(), None, "{mode:?} masking scene must run on cpu_boot");
        cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, w, h), 1).expect("cpu_boot paint");

        // Inside the mask rect: exact masked fill.
        let cpu_masked = rgba_from_bgra(&bgra, w, 16, 16);
        assert_rgba_near(cpu_masked, want_masked, 1, &format!("cpu {mode:?} inside mask"));
        // Inside the outer layer bounds but OUTSIDE the mask rect: must remain pure #000000!
        let cpu_empty = rgba_from_bgra(&bgra, w, 44, 16);
        assert_rgba_near(cpu_empty, [0, 0, 0, 255], 1, &format!("cpu {mode:?} empty inside outer"));

        if let (Some(g), Some((renderer, target))) = (gpu.as_ref(), gpu_pair.as_mut()) {
            renderer.prepare(&g.device, &g.queue, &mut atlas, &insts, (w, h));
            let mut encoder = g.device.create_command_encoder(&Default::default());
            renderer.draw(&mut encoder, &target.view, black);
            target.copy(&mut encoder);
            renderer.submit(&g.queue, encoder);
            let gpu_rgba = target.read(&g.device);

            let gpu_masked = rgba_at(&gpu_rgba, w, 16, 16);
            let gpu_empty = rgba_at(&gpu_rgba, w, 44, 16);
            assert_rgba_near(gpu_masked, want_masked, 1, &format!("gpu {mode:?} inside mask"));
            assert_rgba_near(gpu_empty, [0, 0, 0, 255], 1, &format!("gpu {mode:?} empty inside outer"));
            assert_rgba_near(gpu_masked, cpu_masked, 1, &format!("gpu vs cpu {mode:?} masked"));
            assert_rgba_near(gpu_empty, cpu_empty, 1, &format!("gpu vs cpu {mode:?} empty"));
        }
    }
}

#[test]
fn dst_out_plain_shape_groups_erase_parent_target_inline() {
    use bytemuck::Zeroable;
    use crate::render::KIND_RECT;

    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (64u32, 64u32);
    let full = [0.0, 0.0, w as f32, h as f32];
    let white = [1.0, 1.0, 1.0, 1.0];
    let blue = [0.125, 0.25, 0.75, 1.0];
    let red = [0.8, 0.1, 0.1, 1.0];
    let half_erase = [0.0, 0.0, 0.0, 0.5];
    let full_erase = [0.0, 0.0, 0.0, 1.0];

    let rrect = |r: [f32; 4], radius: f32, fill: [f32; 4]| Instance {
        rect: r,
        radii: [radius; 4],
        clip: NO_CLIP,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Zeroable::zeroed()
    };

    let build_scene = |force_isolated: bool| -> Vec<Instance> {
        let open_erase = |clip: [f32; 4]| {
            let inst = Instance::begin_layer(full, clip, LayerSpec::default())
                .with_blend_mode(BlendMode::DstOut);
            if force_isolated { inst.isolated() } else { inst }
        };
        vec![
            rrect(full, 0.0, white),
            Instance::begin_layer(full, NO_CLIP, LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
            rrect(full, 0.0, blue),
            // Group 0: two overlapping semi-transparent rounded rects.
            open_erase(NO_CLIP),
            rrect([4.0, 4.0, 20.0, 20.0], 8.0, half_erase),
            rrect([12.0, 4.0, 20.0, 20.0], 8.0, half_erase),
            Instance::end_layer(),
            // Group 1: overlaps group 0 to test multi-group sequential DstOut.
            open_erase(NO_CLIP),
            rrect([8.0, 10.0, 18.0, 18.0], 6.0, half_erase),
            rrect([14.0, 12.0, 16.0, 16.0], 6.0, half_erase),
            Instance::end_layer(),
            // Group 2: integer-aligned scissor clip must restrict erasing to x < 32.
            open_erase([8.0, 32.0, 32.0, 56.0]),
            rrect([8.0, 32.0, 48.0, 24.0], 0.0, half_erase),
            Instance::end_layer(),
            // Group 3: full-alpha hole punch.
            open_erase(NO_CLIP),
            rrect([40.0, 40.0, 12.0, 12.0], 0.0, full_erase),
            Instance::end_layer(),
            // Trailing normal rect ensures pipeline, bind group, and scissor are restored.
            rrect([40.0, 8.0, 12.0, 12.0], 0.0, red),
            Instance::end_layer(),
        ]
    };

    let mut atlas = crate::text::TextSystem::default().atlas;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_srgb_blend(true);
    let target = Offscreen::new(&gpu.device, w, h);
    let expect_inline =
        !renderer.uses_warp_pinned_layer_composite(&gpu.device, renderer.layer_format());

    let mut render_once = |insts: &[Instance]| -> (Vec<u8>, u64) {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, insts, (w, h));
        let before = renderer.layer_encode_passes();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, white);
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        (target.read(&gpu.device), renderer.layer_encode_passes() - before)
    };

    let (inline_rgba, inline_passes) = render_once(&build_scene(false));
    let (isolated_rgba, isolated_passes) = render_once(&build_scene(true));

    assert_eq!(isolated_passes, 5, "isolated reference must encode parent + 4 DstOut layers");
    if expect_inline {
        assert_eq!(inline_passes, 1, "plain DstOut shape groups must erase directly into parent");
    } else {
        assert_eq!(inline_passes, 5, "WARP pinned layer composite must keep DstOut isolated");
    }

    for y in 0..h {
        for x in 0..w {
            let a = rgba_at(&inline_rgba, w, x, y);
            let b = rgba_at(&isolated_rgba, w, x, y);
            assert_rgba_near(a, b, 2, &format!("inline vs isolated DstOut at ({x}, {y})"));
        }
    }
    // Full-alpha hole reveals the white backdrop; outside group 2's scissor stays untouched blue.
    assert_rgba_near(rgba_at(&inline_rgba, w, 46, 46), [255, 255, 255, 255], 1, "full hole");
    assert_rgba_near(
        rgba_at(&inline_rgba, w, 36, 36),
        rgba_at(&inline_rgba, w, 60, 60),
        1,
        "outside scissor clip stays unerased",
    );

    // Group opacity < 1.0 cannot fold into sequential DstOut and must stay isolated.
    let partial_opacity = vec![
        rrect(full, 0.0, white),
        Instance::begin_layer(full, NO_CLIP, LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
        rrect(full, 0.0, blue),
        Instance::begin_layer(full, NO_CLIP, LayerSpec { opacity: 0.5, ..LayerSpec::default() })
            .with_blend_mode(BlendMode::DstOut),
        rrect([8.0, 8.0, 24.0, 24.0], 0.0, half_erase),
        rrect([16.0, 8.0, 24.0, 24.0], 0.0, half_erase),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let (partial_rgba, partial_passes) = render_once(&partial_opacity);
    assert_eq!(partial_passes, 2, "opacity < 1.0 DstOut group must remain isolated");
    let images = crate::pixels::ImageAtlas::default();
    let mut cpu_bgra = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(&partial_opacity, &atlas, &images, (w, h), white);
    cpu_boot::paint(&scene, &mut CpuTarget::new(&mut cpu_bgra, w, h), 1).expect("cpu_boot paint");
    assert_rgba_near(
        rgba_at(&partial_rgba, w, 20, 20),
        rgba_from_bgra(&cpu_bgra, w, 20, 20),
        1,
        "partial-opacity DstOut overlap GPU vs CPU",
    );
}