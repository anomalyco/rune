//! Unit, Naga WGSL validation, CPU fallback, and headless `Offscreen` GPU tests for linear-gradient
//! alpha masks (`El::mask_linear`, `El::set_mask_linear`, `El::mask_fade_x`, `El::mask_fade_y`,
//! `El::clear_mask`).
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use super::mask::{LAYER_MASK_PARAM, LayerMaskDraw, MAX_MASK_STOPS, MaskUniforms, source};
use crate::color::srgb_decode;
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene as CpuScene, Target as CpuTarget};
use crate::render::{
    Gpu, Instance, KIND_LAYER, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer,
    pack_u64_f32,
};
use crate::runtime::{Node, same_visual};
use crate::{Color, Cx, Direction, El, Env, Runtime, el};

fn srgb_color(r: f32, g: f32, b: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a: 1.0 }
}

fn pixel_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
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
fn size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain strictly 144 bytes");
    assert_eq!(std::mem::size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
    assert_eq!(std::mem::size_of::<MaskUniforms>(), 160, "MaskUniforms ABI must remain 160 bytes");
}

#[test]
fn noop_and_non_finite_masks_avoid_cold_alloc_and_layer() {
    let cases = [
        el().mask_linear(FRAC_PI_2, []),
        el().mask_linear(FRAC_PI_2, [(f32::NAN, 0.0), (0.5, f32::NAN)]),
        el().mask_linear(f32::NAN, [(0.0, 0.0), (1.0, 1.0)]),
        el().mask_linear(f32::INFINITY, [(0.0, 0.0), (1.0, 1.0)]),
        el().mask_linear(f32::NEG_INFINITY, [(0.0, 0.0), (1.0, 1.0)]),
        el().mask_linear(PI, [(0.0, 1.0), (1.0, 1.0)]),
        el().mask_linear(0.0, [(0.5, 1.0)]),
        el().mask_linear(0.0, [(0.0, 2.5), (1.0, f32::INFINITY)]),
        el().mask_fade_x(0.0, 0.0),
        el().mask_fade_x(-0.25, f32::NAN),
        el().mask_fade_y(0.0, -1.0),
        el().clear_mask(),
    ];
    for (idx, item) in cases.iter().enumerate() {
        assert!(item.vis.cold.is_empty(), "case {idx} must stay cold-empty");
    }

    // Setting a real mask then resetting clears cold.mask cleanly.
    let cleared = el().mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)]).clear_mask();
    assert!(cleared.vis.mask.is_none());
    let cleared_empty = el().mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)]).mask_linear(0.0, []);
    assert!(cleared_empty.vis.mask.is_none());
    let cleared_opaque = el()
        .mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)])
        .mask_linear(0.0, [(0.0, 1.0), (1.0, 1.0)]);
    assert!(cleared_opaque.vis.mask.is_none());
    let cleared_fade = el().mask_fade_x(0.2, 0.2).mask_fade_x(0.0, 0.0);
    assert!(cleared_fade.vis.mask.is_none());
    let cleared_nan = el()
        .mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)])
        .mask_linear(f32::NAN, [(0.0, 0.0), (1.0, 1.0)]);
    assert!(cleared_nan.vis.mask.is_none());

    // Uniform 1.0 mask emits zero Kind::Layer markers and zero layer_masks.
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(64.0, 64.0)
                .fill(Color::WHITE)
                .mask_linear(FRAC_PI_2, [(0.0, 1.0), (0.5, 1.0), (1.0, 1.0)])
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.instances.iter().all(|q| q.params[1] != KIND_LAYER));
    assert!(rt.layer_masks().is_empty());
}

#[test]
fn empty_masked_container_elides_layer_and_draw() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(80.0, 40.0).mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)])
        },
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.instances.iter().all(|q| q.params[1] != KIND_LAYER), "empty masked container emits no layer");
    assert!(rt.layer_masks().is_empty(), "empty masked container leaves no orphan LayerMaskDraw");
}

#[test]
fn uniform_alpha_folds_to_opacity_layer_without_mask_draw() {
    for stops in [vec![(0.4, 0.5)], vec![(0.0, 0.5), (1.0, 0.5)], vec![(0.0, 0.0), (1.0, 0.0)]] {
        let mut rt = Runtime::new(
            stops,
            |st, _: &mut Cx<Vec<(f32, f32)>>| {
                el().size(64.0, 64.0).mask_linear(PI, st.as_slice()).child(
                    el().size(32.0, 32.0).fill(Color::WHITE),
                )
            },
            (64.0, 64.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.layer_masks().is_empty(), "uniform stops fold without LayerMaskDraw");
        let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4]);
        assert_eq!(scene.needs_gpu(), None, "uniform alpha mask renders natively on CpuPainter");
    }
}

#[test]
fn stop_normalization_clamping_hard_stops_and_eval_alpha() {
    // Out-of-order, ±Inf clamping, NaN filtering, and hard-stop stable sort.
    let e = el().mask_linear(
        FRAC_PI_2,
        [
            (1.0, 0.0),
            (f32::NAN, 0.5),
            (0.5, 1.0),
            (0.5, 0.25),
            (f32::NEG_INFINITY, f32::INFINITY),
            (0.75, f32::NEG_INFINITY),
        ],
    );
    let mask = e.vis.mask.as_deref().expect("normalized mask");
    assert_eq!(&*mask.stops, &[(0.0, 1.0), (0.5, 1.0), (0.5, 0.25), (0.75, 0.0), (1.0, 0.0)][..]);

    // Cap at MAX_MASK_STOPS (16).
    let many: Vec<(f32, f32)> = (0..24).map(|k| (k as f32 / 23.0, (k % 2) as f32)).collect();
    let capped = el().mask_linear(0.0, many);
    assert_eq!(capped.vis.mask.as_deref().unwrap().stops.len(), MAX_MASK_STOPS);

    // Edge fade helpers (non-overlapping and overlapping).
    let fx = el().mask_fade_x(0.1, 0.2);
    assert_eq!(
        &*fx.vis.mask.as_deref().unwrap().stops,
        &[(0.0, 0.0), (0.1, 1.0), (0.8, 1.0), (1.0, 0.0)][..],
    );
    let fx_overlap = el().mask_fade_x(0.75, 0.75);
    let ov = &fx_overlap.vis.mask.as_deref().unwrap().stops;
    assert_eq!(ov.len(), 3);
    assert!(approx(ov[1].0, 0.5, 1e-5) && approx(ov[1].1, 1.0 / 1.5, 1e-5), "got {ov:?}");

    // Directional CSS angle evaluation on a 100x100 box at (10, 20).
    let lr = LayerMaskDraw::new(0, [10.0, 20.0, 100.0, 100.0], FRAC_PI_2, &[(0.0, 0.0), (1.0, 1.0)]);
    assert!(approx(lr.eval_alpha([10.0, 70.0]), 0.0, 1e-5));
    assert!(approx(lr.eval_alpha([60.0, 70.0]), 0.5, 1e-5));
    assert!(approx(lr.eval_alpha([110.0, 70.0]), 1.0, 1e-5));
    assert!(approx(lr.eval_alpha([0.0, 70.0]), 0.0, 1e-5));
    assert!(approx(lr.eval_alpha([200.0, 70.0]), 1.0, 1e-5));

    let tb = LayerMaskDraw::new(0, [10.0, 20.0, 100.0, 100.0], PI, &[(0.0, 1.0), (1.0, 0.0)]);
    assert!(approx(tb.eval_alpha([60.0, 20.0]), 1.0, 1e-5));
    assert!(approx(tb.eval_alpha([60.0, 70.0]), 0.5, 1e-5));
    assert!(approx(tb.eval_alpha([60.0, 120.0]), 0.0, 1e-5));

    let bt = LayerMaskDraw::new(0, [10.0, 20.0, 100.0, 100.0], 0.0, &[(0.0, 1.0), (1.0, 0.0)]);
    assert!(approx(bt.eval_alpha([60.0, 120.0]), 1.0, 1e-5));
    assert!(approx(bt.eval_alpha([60.0, 20.0]), 0.0, 1e-5));

    // Hard stop at 0.5 takes right-side value at t == 0.5 (matching CSS linear-gradient).
    let hard = LayerMaskDraw::new(
        0,
        [0.0, 0.0, 100.0, 100.0],
        FRAC_PI_2,
        &[(0.0, 1.0), (0.5, 1.0), (0.5, 0.0), (1.0, 0.0)],
    );
    assert!(approx(hard.eval_alpha([49.5, 50.0]), 1.0, 1e-5));
    assert!(approx(hard.eval_alpha([50.0, 50.0]), 0.0, 1e-5));
    assert!(approx(hard.eval_alpha([50.5, 50.0]), 0.0, 1e-5));
}

#[test]
fn rtl_mirrors_mask_angle_like_linear_gradient() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(100.0, 40.0).dir(Direction::Rtl).child(
                el().size(100.0, 40.0)
                    .fill(Color::WHITE)
                    .mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)]),
            )
        },
        (100.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.layer_masks().len(), 1);
    assert!(approx(rt.layer_masks()[0].angle, -FRAC_PI_2, 1e-6));
}

#[test]
fn memo_reuse_and_keep_epoch_detect_mask_changes() {
    let plain = el();
    let a = el().mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)]);
    let a_dup = el().mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)]);
    let b_angle = el().mask_linear(PI, [(0.0, 0.0), (1.0, 1.0)]);
    let b_pos = el().mask_linear(FRAC_PI_2, [(0.2, 0.0), (1.0, 1.0)]);
    let b_alpha = el().mask_linear(FRAC_PI_2, [(0.0, 0.2), (1.0, 1.0)]);
    assert!(!same_visual(&plain.vis, &a.vis));
    assert!(same_visual(&a.vis, &a_dup.vis));
    assert!(!same_visual(&a.vis, &b_angle.vis));
    assert!(!same_visual(&a.vis, &b_pos.vis));
    assert!(!same_visual(&a.vis, &b_alpha.vis));

    #[derive(Clone)]
    struct S {
        angle: f32,
        stops: Vec<(f32, f32)>,
    }
    let mut rt = Runtime::new(
        S { angle: FRAC_PI_2, stops: vec![(0.0, 0.0), (1.0, 1.0)] },
        |s, _: &mut Cx<S>| {
            el().size(100.0, 60.0).child(
                el().key("masked")
                    .size(80.0, 40.0)
                    .fill(Color::WHITE)
                    .mask_linear(s.angle, s.stops.as_slice()),
            )
        },
        (100.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.layer_masks().len(), 1);
    let h0 = rt.layer_masks()[0].state_hash;
    let idx0 = rt.layer_masks()[0].layer_instance as usize;
    assert_eq!(rt.instances[idx0].params[3], LAYER_MASK_PARAM);
    assert_eq!(rt.instances[idx0].uv, pack_u64_f32(h0));

    // Change stop alpha -> immediate hash & marker.uv change, zero PaintKeep mismatch.
    rt.update(|s, tx| {
        s.stops = vec![(0.0, 0.25), (1.0, 1.0)];
        tx.instant();
    });
    rt.frame(0.016);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
    let h1 = rt.layer_masks()[0].state_hash;
    assert_ne!(h0, h1, "stop alpha change must change state_hash");
    assert_eq!(rt.instances[rt.layer_masks()[0].layer_instance as usize].uv, pack_u64_f32(h1));

    // Change angle -> immediate hash change.
    rt.update(|s, tx| {
        s.angle = PI;
        tx.instant();
    });
    rt.frame(0.032);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
    let h2 = rt.layer_masks()[0].state_hash;
    assert_ne!(h1, h2, "angle change must change state_hash");

    // Reset to opaque 1.0 -> layer and mask draw disappear immediately.
    rt.update(|s, tx| {
        s.stops = vec![(0.0, 1.0), (1.0, 1.0)];
        tx.instant();
    });
    rt.frame(0.048);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
    assert!(rt.layer_masks().is_empty());
    assert!(rt.instances.iter().all(|q| q.params[1] != KIND_LAYER));
}

#[test]
fn cpu_boot_reports_degradable_needs_gpu_and_paints_unmasked_fallback() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(64.0, 64.0).padding(8.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(1.0, 0.0, 0.0))
                    .mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)]),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut painter = CpuPainter::new(1);
    let mut bgra = vec![0u8; 64 * 64 * 4];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0, 0.0, 0.0, 1.0]);
    assert!(NeedsGpu::LayerMask.is_degradable());
    assert_eq!(NeedsGpu::LayerMask.name(), "LayerMask");
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::LayerMask));
    assert_eq!(
        painter.paint(&scene, &mut CpuTarget::new(&mut bgra, 64, 64)).unwrap_err(),
        NeedsGpu::LayerMask,
    );
    painter
        .paint(&scene.degraded(true), &mut CpuTarget::new(&mut bgra, 64, 64))
        .expect("degraded CpuPainter paints masked element unmasked");
    assert_eq!(pixel_at(&bgra, 64, 10, 20), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&bgra, 64, 2, 2), [0, 0, 0, 255]);
}

#[test]
fn scaled_subtree_capture_translates_mask_box_and_hash() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 120.0).child(
                el().key("card")
                    .absolute(40.0, 30.0)
                    .size(80.0, 50.0)
                    .fill(Color::WHITE)
                    .mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)]),
            )
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let scaled = rt.paint_subtree_at_scale("card", 1.0).expect("scaled capture");
    assert_eq!(scaled.layer_masks.len(), 1);
    let m = &scaled.layer_masks[0];
    assert!(approx(m.box_rect[0], 0.0, 1e-3) && approx(m.box_rect[1], 0.0, 1e-3), "got {:?}", m.box_rect);
    assert!(approx(m.box_rect[2], 80.0, 1e-3) && approx(m.box_rect[3], 50.0, 1e-3), "got {:?}", m.box_rect);
    assert_eq!(scaled.instances[m.layer_instance as usize].uv, pack_u64_f32(m.state_hash));
}

#[test]
fn mask_layer_wgsl_validates_in_naga() {
    let src = source();
    let module = naga::front::wgsl::parse_str(&src).expect("parse mask_layer WGSL");
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    );
    validator.validate(&module).expect("validate mask_layer WGSL");
}

#[test]
fn gpu_offscreen_linear_mask_horizontal_vertical_angled_and_premultiplied() {
    let Some(gpu) = Gpu::test_headless() else { return };

    // 1. Horizontal left-to-right mask over overlapping opaque children (verifies isolated subtree).
    let mut rt = Runtime::new(
        (FRAC_PI_2, vec![(0.0_f32, 0.0_f32), (1.0, 1.0)]),
        |(angle, stops), _: &mut Cx<(f32, Vec<(f32, f32)>)>| {
            el().size(100.0, 40.0)
                .mask_linear(*angle, stops.as_slice())
                .child(el().absolute(0.0, 0.0).size(100.0, 40.0).fill(srgb_color(0.0, 1.0, 0.0)))
                .child(el().absolute(0.0, 0.0).size(100.0, 40.0).fill(srgb_color(1.0, 0.0, 0.0)))
        },
        (100.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 100, 40);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba = target.read(&gpu.device);
    assert_eq!(renderer.layer_stats().extra_passes, 1, "composite pipeline needs zero extra scratch passes");

    let left = pixel_at(&rgba, 100, 0, 20);
    let mid = pixel_at(&rgba, 100, 50, 20);
    let right = pixel_at(&rgba, 100, 99, 20);
    assert_rgba_near(left, [1, 0, 0, 1], 3, "left edge near transparent");
    assert_rgba_near(mid, [129, 0, 0, 129], 4, "mid horizontal premultiplied red (no green bleed)");
    assert_rgba_near(right, [254, 0, 0, 254], 3, "right edge near opaque");
    for x in 0..100 {
        let p = pixel_at(&rgba, 100, x, 20);
        assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3], "premultiplied invariant at x={x}: {p:?}");
        assert_eq!(p[1], 0, "lower green child must not bleed through isolated masked red child at x={x}");
    }

    // 2. Vertical top-to-bottom mask (angle = PI), immediate repaint on state update.
    rt.update(|s, tx| {
        s.0 = PI;
        s.1 = vec![(0.0, 1.0), (1.0, 0.0)];
        tx.instant();
    });
    rt.frame(0.016);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let v_rgba = target.read(&gpu.device);
    let top = pixel_at(&v_rgba, 100, 50, 0);
    let bot = pixel_at(&v_rgba, 100, 50, 39);
    assert!(top[3] > 240 && bot[3] < 15, "vertical top={top:?} bot={bot:?}");

    // 3. Diagonal angled mask (FRAC_PI_4: bottom-left -> top-right).
    rt.update(|s, tx| {
        s.0 = FRAC_PI_4;
        s.1 = vec![(0.0, 0.0), (1.0, 1.0)];
        tx.instant();
    });
    rt.frame(0.032);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let d_rgba = target.read(&gpu.device);
    let bl = pixel_at(&d_rgba, 100, 1, 38);
    let tr = pixel_at(&d_rgba, 100, 98, 1);
    assert!(bl[3] < 20 && tr[3] > 235, "diagonal bl={bl:?} tr={tr:?}");

    // 4. Hard stop at 0.5.
    rt.update(|s, tx| {
        s.0 = FRAC_PI_2;
        s.1 = vec![(0.0, 1.0), (0.5, 1.0), (0.5, 0.0), (1.0, 0.0)];
        tx.instant();
    });
    rt.frame(0.048);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let h_rgba = target.read(&gpu.device);
    assert_rgba_near(pixel_at(&h_rgba, 100, 49, 20), [255, 0, 0, 255], 1, "left of hard stop");
    assert_rgba_near(pixel_at(&h_rgba, 100, 50, 20), [0, 0, 0, 0], 1, "right of hard stop");

    // 5. Linear-light mode (`srgb_blend == false`) preserves premultiplied invariance and linear alpha.
    rt.set_srgb_blend(false);
    rt.update(|s, tx| {
        s.0 = FRAC_PI_2;
        s.1 = vec![(0.0, 0.0), (1.0, 1.0)];
        tx.instant();
    });
    let mut lin_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    lin_renderer.set_srgb_blend(false);
    let lin_target = Offscreen::with_format(&gpu.device, 100, 40, OFFSCREEN_FORMAT_LINEAR);
    rt.frame(0.064);
    lin_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &lin_target, &mut rt);
    let lin_rgba = lin_target.read(&gpu.device);
    let lin_mid = pixel_at(&lin_rgba, 100, 50, 20);
    // Alpha channel is linear (0.505 * 255 ~= 129); premultiplied linear red encodes to sRGB(~0.505) ~= 188.
    assert!(lin_mid[3].abs_diff(129) <= 4, "linear alpha at mid: {lin_mid:?}");
    assert!(lin_mid[0].abs_diff(188) <= 6, "sRGB-encoded premultiplied linear red at mid: {lin_mid:?}");
    assert_eq!(lin_mid[1], 0);
    assert_eq!(lin_mid[2], 0);
}

#[test]
fn gpu_offscreen_mask_fade_x_and_identity_elision() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(
        (0.25_f32, 0.25_f32),
        |&(l, r), _: &mut Cx<(f32, f32)>| {
            el().size(100.0, 20.0).fill(Color::WHITE).mask_fade_x(l, r)
        },
        (100.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 100, 20);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba = target.read(&gpu.device);
    assert!(pixel_at(&rgba, 100, 0, 10)[3] < 10, "left faded");
    assert_eq!(pixel_at(&rgba, 100, 50, 10)[3], 255, "center opaque");
    assert!(pixel_at(&rgba, 100, 99, 10)[3] < 10, "right faded");

    // Resetting to (0, 0) elides the offscreen pass completely.
    rt.update(|s, tx| {
        *s = (0.0, 0.0);
        tx.instant();
    });
    rt.frame(0.016);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(renderer.layer_stats().extra_passes, 0, "zero-width mask_fade_x allocates no pass");
    assert_eq!(pixel_at(&target.read(&gpu.device), 100, 0, 10)[3], 255);
}
