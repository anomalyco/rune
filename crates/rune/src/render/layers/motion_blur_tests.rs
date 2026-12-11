//! Unit, Naga WGSL validation, CPU fallback, and headless `Offscreen` GPU tests for shutter motion
//! blur (`El::motion_blur`, `El::clear_motion_blur`, `El::live_motion_blur`,
//! `El::live_motion_blur_affine`, `MotionBlur`).
use super::motion_blur::{
    LAYER_MOTION_BLUR_PARAM, LayerMotionBlurDraw, MAX_MOTION_BLUR_RADIUS, MAX_MOTION_BLUR_TAPS,
    MIN_MOTION_BLUR_PX, MotionBlurUniforms, source,
};
use crate::color::srgb_decode;
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene as CpuScene, Target as CpuTarget};
use crate::render::{
    Gpu, Instance, KIND_LAYER, LayerSpec, OFFSCREEN_FORMAT, Offscreen, Renderer, pack_u64_f32,
};
use crate::runtime::{Node, same_visual};
use crate::{Color, Cx, El, Env, Live, MotionBlur, Runtime, Spring, Tx, el};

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

#[test]
fn size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain strictly 144 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
    assert_eq!(std::mem::size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
    assert_eq!(std::mem::size_of::<LayerSpec>(), 16, "LayerSpec must remain 16 bytes");
    assert_eq!(
        std::mem::size_of::<MotionBlurUniforms>(),
        48,
        "MotionBlurUniforms ABI must remain 48 bytes"
    );
}

#[test]
fn shutter_angle_exposure_and_radius_clamping() {
    // 25p camera with 180-degree shutter: exposure = (1/25) * (180/360) = 0.02 s (1/50 s).
    let broadcast = MotionBlur::velocity(1000.0, -500.0)
        .with_frame_dt(1.0 / 25.0)
        .with_shutter_angle(180.0);
    assert!(approx(broadcast.exposure(), 0.02, 1e-6));
    assert!(approx(broadcast.displacement()[0], 20.0, 1e-5));
    assert!(approx(broadcast.displacement()[1], -10.0, 1e-5));
    assert!(!broadcast.is_stationary());

    // Shutter angle clamps to 0..=360; non-finite/negative values close the shutter.
    assert_eq!(MotionBlur::shutter(20.0, 0.0).with_shutter_angle(720.0).shutter_angle(), 360.0);
    assert_eq!(MotionBlur::shutter(20.0, 0.0).with_shutter_angle(-45.0).shutter_angle(), 0.0);
    assert_eq!(MotionBlur::shutter(20.0, 0.0).with_shutter_angle(f32::NAN).exposure(), 0.0);
    assert_eq!(MotionBlur::shutter(20.0, 0.0).with_frame_dt(-0.1).exposure(), 0.0);
    assert_eq!(MotionBlur::shutter(20.0, 0.0).with_frame_dt(f32::INFINITY).exposure(), 0.0);
    assert!(MotionBlur::shutter(20.0, 0.0).with_shutter_angle(0.0).is_stationary());

    // Max radius clamps to 0..=MAX_MOTION_BLUR_RADIUS.
    assert_eq!(
        MotionBlur::shutter(20.0, 0.0).with_max_radius(999.0).max_radius(),
        MAX_MOTION_BLUR_RADIUS
    );
    assert_eq!(MotionBlur::shutter(20.0, 0.0).with_max_radius(-5.0).max_radius(), 0.0);
    assert_eq!(MotionBlur::shutter(20.0, 0.0).with_max_radius(f32::NAN).max_radius(), 0.0);

    // Extreme velocity clamps cleanly to max_radius in LayerMotionBlurDraw.
    let clamped = LayerMotionBlurDraw::new(
        0,
        [0.0, 0.0, 100.0, 40.0],
        [50.0, 20.0],
        [5000.0, 0.0],
        [0.0; 4],
        48.0,
        false,
    )
    .expect("large velocity produces clamped motion blur");
    assert!(approx(clamped.velocity_at([50.0, 20.0])[0], 48.0, 1e-4));
    assert!(approx(clamped.reach_px[0], 24.0, 1e-4));
    assert_eq!(clamped.reach_px[1], 0.0);
    assert_eq!(clamped.tap_count_at([50.0, 20.0]), 48);

    // Cap above MAX_MOTION_BLUR_RADIUS still clamps to MAX_MOTION_BLUR_RADIUS and MAX_MOTION_BLUR_TAPS.
    let hard_capped = LayerMotionBlurDraw::new(
        0,
        [0.0, 0.0, 100.0, 40.0],
        [50.0, 20.0],
        [10_000.0, 0.0],
        [0.0; 4],
        999.0,
        false,
    )
    .expect("capped motion blur");
    assert!(approx(hard_capped.max_radius, MAX_MOTION_BLUR_RADIUS, 1e-4));
    assert!(approx(hard_capped.velocity_at([50.0, 20.0])[0], MAX_MOTION_BLUR_RADIUS, 1e-3));
    assert_eq!(hard_capped.tap_count_at([50.0, 20.0]), MAX_MOTION_BLUR_TAPS);

    // Sub-threshold smear (< MIN_MOTION_BLUR_PX) returns None (zero overhead).
    assert!(
        LayerMotionBlurDraw::new(
            0,
            [0.0, 0.0, 100.0, 40.0],
            [50.0, 20.0],
            [MIN_MOTION_BLUR_PX * 0.5, 0.0],
            [0.0; 4],
            64.0,
            false,
        )
        .is_none()
    );
}

#[test]
fn affine_velocity_field_rotation_zoom_composition_and_coverage() {
    // Pure clockwise rotation about center [100, 70] by 0.4 rad.
    let rot = LayerMotionBlurDraw::new(
        0,
        [50.0, 50.0, 100.0, 40.0],
        [100.0, 70.0],
        [0.0, 0.0],
        [0.0, -0.4, 0.4, 0.0],
        64.0,
        false,
    )
    .expect("rotation smear");
    assert_eq!(rot.velocity_at([100.0, 70.0]), [0.0, 0.0]);
    assert_eq!(rot.tap_count_at([100.0, 70.0]), 1, "still pivot costs 1 tap");
    let right_v = rot.velocity_at([150.0, 70.0]);
    assert!(approx(right_v[0], 0.0, 1e-5) && approx(right_v[1], 20.0, 1e-4));
    assert_eq!(rot.tap_count_at([150.0, 70.0]), 20);
    let top_v = rot.velocity_at([100.0, 50.0]);
    assert!(approx(top_v[0], 8.0, 1e-4) && approx(top_v[1], 0.0, 1e-5));

    // Pure radial zoom about center [100, 70] by +0.2.
    let zoom = LayerMotionBlurDraw::new(
        0,
        [50.0, 50.0, 100.0, 40.0],
        [100.0, 70.0],
        [0.0, 0.0],
        [0.2, 0.0, 0.0, 0.2],
        64.0,
        false,
    )
    .expect("zoom smear");
    assert_eq!(zoom.tap_count_at([100.0, 70.0]), 1);
    let corner_v = zoom.velocity_at([150.0, 90.0]);
    assert!(approx(corner_v[0], 10.0, 1e-4) && approx(corner_v[1], 4.0, 1e-4));

    // Opposite motions in nested layers cancel cleanly via compose_fields.
    let (net_off, net_lin) = LayerMotionBlurDraw::compose_fields(
        [100.0, 70.0],
        [24.0, 0.0],
        [0.0; 4],
        [120.0, 70.0],
        [-24.0, 0.0],
        [0.0; 4],
    );
    assert_eq!(net_off, [0.0, 0.0]);
    assert_eq!(net_lin, [0.0; 4]);
    assert!(
        LayerMotionBlurDraw::new(0, [70.0, 50.0, 100.0, 40.0], [120.0, 70.0], net_off, net_lin, 64.0, false)
            .is_none(),
        "cancelled motion produces zero smear"
    );

    // Box-shutter vs smooth-shutter coverage on a 100x40 box moving right by 20 px.
    let linear_box = LayerMotionBlurDraw::new(
        0,
        [50.0, 50.0, 100.0, 40.0],
        [100.0, 70.0],
        [20.0, 0.0],
        [0.0; 4],
        64.0,
        false,
    )
    .expect("linear box smear");
    let smooth_box = LayerMotionBlurDraw::new(
        0,
        [50.0, 50.0, 100.0, 40.0],
        [100.0, 70.0],
        [20.0, 0.0],
        [0.0; 4],
        64.0,
        true,
    )
    .expect("smooth box smear");
    assert_eq!(linear_box.smear_bounds(), [40.0, 50.0, 160.0, 90.0]);
    assert!(approx(linear_box.eval_box_coverage([100.0, 70.0]), 1.0, 1e-5));
    assert!(approx(linear_box.eval_box_coverage([50.0, 70.0]), 0.5, 0.06));
    assert!(approx(linear_box.eval_box_coverage([150.0, 70.0]), 0.5, 0.06));
    assert_eq!(linear_box.eval_box_coverage([39.0, 70.0]), 0.0);
    assert_eq!(linear_box.eval_box_coverage([161.0, 70.0]), 0.0);
    // Integral of coverage across the smeared span preserves total box width (energy conservation).
    let integral: f32 = (35..165).map(|x| linear_box.eval_box_coverage([x as f32 + 0.5, 70.0])).sum();
    assert!(approx(integral, 100.0, 1.5), "energy conservation integral={integral}");
    // Smooth shutter keeps center solid (1.0) and softens the far trail end relative to box shutter.
    assert!(approx(smooth_box.eval_box_coverage([100.0, 70.0]), 1.0, 1e-5));
    assert!(
        smooth_box.eval_box_coverage([42.5, 70.0]) < linear_box.eval_box_coverage([42.5, 70.0]),
        "raised-cosine window tapers trail ends more softly than a box shutter"
    );
}

#[test]
fn noop_and_stationary_motion_blur_skip_cold_alloc_and_layers() {
    let cases = [
        el().motion_blur(MotionBlur::NONE),
        el().motion_blur(MotionBlur::shutter(0.0, 0.0)),
        el().motion_blur(MotionBlur::shutter(f32::NAN, f32::INFINITY)),
        el().motion_blur(MotionBlur::affine(0.0, 0.0, 0.0, 0.0)),
        el().clear_motion_blur(),
    ];
    for (idx, item) in cases.iter().enumerate() {
        assert!(item.vis.cold.is_empty(), "case {idx} must avoid VisualCold allocation");
    }

    let cleared = el().motion_blur(MotionBlur::shutter(16.0, 0.0)).clear_motion_blur();
    assert!(cleared.vis.motion_blur.is_none());
    let reset_none = el().motion_blur(MotionBlur::shutter(16.0, 0.0)).motion_blur(MotionBlur::NONE);
    assert!(reset_none.vis.motion_blur.is_none());

    // Stationary specs (sub-threshold, closed shutter, zero max_radius) emit zero layers.
    let stationary_specs = [
        MotionBlur::shutter(0.1, 0.0),
        MotionBlur::velocity(0.0, 0.0),
        MotionBlur::shutter(24.0, 0.0).with_shutter_angle(0.0),
        MotionBlur::shutter(24.0, 0.0).with_max_radius(0.0),
        MotionBlur::auto(),
    ];
    for spec in stationary_specs {
        let mut rt = Runtime::new(
            spec,
            |s, _: &mut Cx<MotionBlur>| el().size(64.0, 32.0).fill(Color::WHITE).motion_blur(*s),
            (64.0, 32.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        assert!(rt.layer_motion_blurs().is_empty(), "stationary {spec:?} must emit no draw");
        assert!(
            !rt.instances.iter().any(|i| i.params[1] == KIND_LAYER),
            "stationary {spec:?} must emit no Kind::Layer marker"
        );
    }

    // Empty container with motion blur drops its unused scope cleanly (no orphan draw).
    let mut rt_empty = Runtime::new(
        (),
        |(), _: &mut Cx<()>| el().size(64.0, 32.0).motion_blur(MotionBlur::shutter(20.0, 0.0)),
        (64.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_empty.set_system_reduced_motion(false);
    rt_empty.frame(0.0);
    assert!(rt_empty.layer_motion_blurs().is_empty(), "empty container leaves no orphan draw");
    assert!(!rt_empty.instances.iter().any(|i| i.params[1] == KIND_LAYER));

    // same_visual distinguishes motion_blur specs for memoization reuse.
    let a = el().motion_blur(MotionBlur::shutter(12.0, 0.0));
    let a_dup = el().motion_blur(MotionBlur::shutter(12.0, 0.0));
    let b = el().motion_blur(MotionBlur::shutter(24.0, 0.0));
    let c = el().motion_blur(MotionBlur::shutter(12.0, 0.0).with_smooth_shutter(true));
    assert!(same_visual(&a.vis, &a_dup.vis));
    assert!(!same_visual(&a.vis, &b.vis));
    assert!(!same_visual(&a.vis, &c.vis));
}

#[test]
fn reduced_motion_disables_motion_blur_cleanly() {
    let live_v = Live::new([24.0_f32, 0.0]);
    let mut rt = Runtime::new(
        live_v.clone(),
        |v, _: &mut Cx<Live<[f32; 2]>>| {
            el().size(120.0, 40.0)
                .child(el().size(40.0, 20.0).fill(Color::WHITE).motion_blur(MotionBlur::shutter(20.0, 0.0)))
                .child(el().size(40.0, 20.0).fill(Color::WHITE).live_motion_blur(v))
        },
        (120.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert_eq!(rt.layer_motion_blurs().len(), 2, "both elements emit motion blur when motion is on");
    assert_eq!(
        rt.instances.iter().filter(|i| i.params[3] == LAYER_MOTION_BLUR_PARAM).count(),
        2
    );

    rt.set_system_reduced_motion(true);
    rt.frame(0.016);
    assert!(
        rt.layer_motion_blurs().is_empty(),
        "reduced_motion must disable all shutter motion blur"
    );
    assert!(
        !rt.instances.iter().any(|i| i.params[1] == KIND_LAYER),
        "reduced_motion must emit zero motion-blur layers"
    );
}

#[test]
fn live_motion_blur_updates_state_hash_and_returns_to_zero_overhead() {
    let vel = Live::new([0.0_f32, 0.0]);
    let aff = Live::new([0.0_f32, 0.0, 0.0, 0.0]);
    let mut rt = Runtime::new(
        (vel.clone(), aff.clone()),
        |(v, a), _: &mut Cx<(Live<[f32; 2]>, Live<[f32; 4]>)>| {
            el().size(120.0, 60.0)
                .child(el().size(40.0, 20.0).fill(Color::WHITE).live_motion_blur(v))
                .child(el().size(40.0, 20.0).fill(Color::WHITE).live_motion_blur_affine(a))
        },
        (120.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!(rt.layer_motion_blurs().is_empty(), "stationary live bindings emit zero draws");
    let commits = rt.stats.commits;

    vel.set([16.0, 0.0]);
    aff.set([0.0, 0.0, 0.3, 0.0]);
    rt.frame(0.016);
    assert_eq!(rt.stats.commits, commits, "live_motion_blur updates without rebuilding view");
    assert_eq!(rt.layer_motion_blurs().len(), 2);
    let h0 = rt.layer_motion_blurs()[0].state_hash;
    let idx0 = rt.layer_motion_blurs()[0].layer_instance as usize;
    assert_eq!(rt.instances[idx0].params[3], LAYER_MOTION_BLUR_PARAM);
    assert_eq!(rt.instances[idx0].uv, pack_u64_f32(h0));

    vel.set([32.0, -8.0]);
    rt.frame(0.032);
    let h1 = rt.layer_motion_blurs()[0].state_hash;
    assert_ne!(h0, h1, "changing live velocity updates packed state_hash");
    assert_eq!(
        rt.instances[rt.layer_motion_blurs()[0].layer_instance as usize].uv,
        pack_u64_f32(h1)
    );

    // Returning to rest eliminates layers completely.
    vel.set([0.0, 0.0]);
    aff.set([0.0, 0.0, 0.0, 0.0]);
    rt.frame(0.048);
    assert!(rt.layer_motion_blurs().is_empty());
    assert!(!rt.instances.iter().any(|i| i.params[1] == KIND_LAYER));
}

#[test]
fn auto_motion_blur_reads_analytic_spring_velocity_and_clears_at_rest() {
    let mut rt = Runtime::new(
        0.0_f32,
        |x, _: &mut Cx<f32>| {
            el().size(200.0, 60.0).child(
                el().key("card")
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .offset(*x, 0.0)
                    .motion(Spring::SNAPPY)
                    .motion_blur(MotionBlur::auto()),
            )
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!(rt.layer_motion_blurs().is_empty(), "at rest before motion starts");

    rt.update(|x, _| {
        *x = 120.0;
    });
    rt.frame(0.0);
    rt.frame(0.032);
    assert_eq!(rt.layer_motion_blurs().len(), 1, "active spring produces shutter blur");
    assert!(
        rt.layer_motion_blurs()[0].offset[0] > 0.25,
        "positive offset spring produces positive horizontal smear, got {:?}",
        rt.layer_motion_blurs()[0].offset
    );

    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.layer_motion_blurs().is_empty(), "settled spring returns to zero layers");
    assert!(!rt.instances.iter().any(|i| i.params[1] == KIND_LAYER));
}

#[test]
fn cpu_fallback_scaled_paint_and_subtree_capture() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(120.0, 60.0).child(
                el().key("mover")
                    .absolute(20.0, 10.0)
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .motion_blur(MotionBlur::shutter(16.0, 0.0)),
            )
        },
        (120.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    // CPU fallback reports degradable LayerMotionBlur and paints cleanly in degraded mode.
    let mut painter = CpuPainter::new(1);
    let mut pixels = vec![0u8; 120 * 60 * 4];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (120, 60), [0.0, 0.0, 0.0, 1.0]);
    assert!(NeedsGpu::LayerMotionBlur.is_degradable());
    assert_eq!(NeedsGpu::LayerMotionBlur.name(), "LayerMotionBlur");
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::LayerMotionBlur));
    assert_eq!(
        painter.paint(&scene, &mut CpuTarget::new(&mut pixels, 120, 60)).unwrap_err(),
        NeedsGpu::LayerMotionBlur,
    );
    painter
        .paint(&scene.degraded(true), &mut CpuTarget::new(&mut pixels, 120, 60))
        .expect("degraded CpuPainter paints motion-blurred element sharp");

    // ScaledPaint at 2x doubles device-pixel smear and reach.
    let scaled = rt.paint_at_scale(2.0).expect("scaled paint at 2x");
    assert_eq!(scaled.layer_motion_blurs.len(), 1);
    assert!(approx(scaled.layer_motion_blurs[0].offset[0], 32.0, 1e-4));
    assert!(approx(scaled.layer_motion_blurs[0].reach_px[0], 16.0, 1e-4));

    // SubtreeCapture translates box_rect and pivot to (0, 0) origin and preserves live frame.
    let live_before = rt.layer_motion_blurs().to_vec();
    let capture = rt.core_mut().prepare_subtree_capture("mover").expect("subtree capture");
    assert_eq!(capture.layer_motion_blurs.len(), 1);
    let cm = &capture.layer_motion_blurs[0];
    assert!(approx(cm.box_rect[0], 0.0, 1e-3) && approx(cm.box_rect[1], 0.0, 1e-3));
    assert!(approx(cm.pivot[0], 20.0, 1e-3) && approx(cm.pivot[1], 10.0, 1e-3));
    assert_eq!(
        capture.instances[cm.layer_instance as usize].uv,
        pack_u64_f32(cm.state_hash)
    );
    assert_eq!(rt.layer_motion_blurs(), live_before.as_slice());
}

#[test]
fn motion_blur_layer_wgsl_validates_in_naga() {
    let src = source();
    let module = naga::front::wgsl::parse_str(&src).expect("parse motion_blur WGSL");
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    );
    validator.validate(&module).expect("validate motion_blur WGSL");
}

#[test]
fn gpu_offscreen_motion_blur_smear_and_reduced_motion() {
    let Some(gpu) = Gpu::test_headless() else { return };

    let mut rt = Runtime::new(
        MotionBlur::shutter(20.0, 0.0),
        |mb, _: &mut Cx<MotionBlur>| {
            el().size(120.0, 60.0).child(
                el().absolute(40.0, 20.0)
                    .size(40.0, 20.0)
                    .fill(srgb_color(1.0, 0.0, 0.0))
                    .motion_blur(*mb),
            )
        },
        (120.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    rt.set_system_reduced_motion(false);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 120, 60);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba = target.read(&gpu.device);
    assert_eq!(
        renderer.layer_stats().extra_passes,
        1,
        "composite motion-blur pipeline needs zero extra scratch passes"
    );

    // Smear extends +/-10 px outside [40..80]: center is opaque, edges are ~50%, trails fade out.
    let far_left = pixel_at(&rgba, 120, 10, 30);
    let trail_left = pixel_at(&rgba, 120, 34, 30);
    let center = pixel_at(&rgba, 120, 60, 30);
    let trail_right = pixel_at(&rgba, 120, 85, 30);
    let far_right = pixel_at(&rgba, 120, 110, 30);
    assert_eq!(far_left[3], 0, "far outside left smear stays transparent");
    assert!(trail_left[3] > 20 && trail_left[3] < 200, "left smear trail alpha={trail_left:?}");
    assert!(center[0] >= 250 && center[3] >= 250, "solid interior stays opaque red: {center:?}");
    assert!(trail_right[3] > 20 && trail_right[3] < 200, "right smear trail alpha={trail_right:?}");
    assert_eq!(far_right[3], 0, "far outside right smear stays transparent");
    for x in 0..120 {
        let p = pixel_at(&rgba, 120, x, 30);
        assert!(
            p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3],
            "premultiplied invariant at x={x}: {p:?}"
        );
    }

    // Enabling Reduce Motion disables smear completely and drops layer isolation.
    rt.set_system_reduced_motion(true);
    rt.frame(0.016);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let sharp = target.read(&gpu.device);
    assert_eq!(renderer.layer_stats().targets, 0, "reduced_motion allocates zero layers");
    assert_eq!(pixel_at(&sharp, 120, 34, 30)[3], 0, "reduced_motion clears left trail");
    assert_eq!(pixel_at(&sharp, 120, 85, 30)[3], 0, "reduced_motion clears right trail");
    assert!(pixel_at(&sharp, 120, 60, 30)[3] >= 250, "box remains sharp and opaque");
}