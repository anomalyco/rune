//! Deterministic unit tests for perspective vertical-axis rotation (`El::rotate_y`,
//! `El::rotate_y_motion`, `El::perspective`, `El::live_rotate_y`), CSS composition order,
//! inverse-homography hit-testing, backface/edge-on culling, behind-camera (`w <= 0`) safety,
//! `Instance::perspective` ABI/opacity/placement/hashing, `CpuPainter` `NeedsGpu::TurnedLayer`
//! fallback, `PaintKeep` parity, and WGSL Naga validation.
use std::collections::hash_map::DefaultHasher;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, FRAC_PI_6, PI, TAU};
use std::hash::Hasher;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::el::Visual;
use crate::render::cpu_boot::{self, NeedsGpu, Scene, Target};
use crate::render::{
    Instance, KIND_LAYER, KIND_RECT, LAYER_PERSPECTIVE_PARAM, LayerSpec, LayerTransform, NO_CLIP, end_layer,
    invert_homography_3x3, perspective_bounds, translate_homography_3x3, unturn_point_3x3,
};
use crate::runtime::Node;
use crate::runtime::commit::memo_reuse::same_visual;
use crate::{Color, Curve, Cx, Easing, El, Env, Live, Runtime, Spring, Tx, el, row, text};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn solid_red_rect(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill: [1.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn project_y(u: f32, v: f32, ry: f32, d: f32, pivot: [f32; 2]) -> [f32; 2] {
    let (sy, cy) = (f64::from(ry).sin(), f64::from(ry).cos());
    let w = 1.0 + (sy / f64::from(d)) * f64::from(u);
    [
        (f64::from(pivot[0]) + (f64::from(u) * cy) / w) as f32,
        (f64::from(pivot[1]) + f64::from(v) / w) as f32,
    ]
}

fn make_rotate_y_homography(ry: f32, d: f32, [px, py]: [f32; 2]) -> [f32; 9] {
    let (sy, cy) = (f64::from(ry).sin(), f64::from(ry).cos());
    let k = sy / f64::from(d);
    let (px, py) = (f64::from(px), f64::from(py));
    let h22 = 1.0 - k * px;
    [
        (cy + px * k) as f32,
        0.0,
        (-cy * px + px * h22) as f32,
        (py * k) as f32,
        1.0,
        (-py + py * h22) as f32,
        k as f32,
        0.0,
        h22 as f32,
    ]
}

#[test]
fn size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 192, "El must remain strictly 192 bytes");
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 160, "Node must remain strictly 160 bytes");
    assert_eq!(std::mem::size_of::<Visual>(), 40, "Visual must remain strictly 40 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
    assert_eq!(std::mem::size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
}

#[test]
fn zero_and_invalid_inputs_avoid_cold_allocation_and_layer_overhead() {
    for bad in [0.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(el().rotate_y(bad).vis.cold.is_empty(), "rotate_y({bad}) must stay cold-empty");
    }
    for bad_d in [0.0, -0.0, -250.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1000.0] {
        let e = el().perspective(bad_d);
        assert!(e.vis.cold.is_empty(), "perspective({bad_d}) must stay cold-empty");
        assert_eq!(e.vis.perspective_pt(), 1000.0);
    }

    let custom = el().perspective(420.0);
    assert_eq!(custom.vis.perspective_pt(), 420.0);
    assert_eq!(custom.perspective(-5.0).vis.perspective_pt(), 1000.0);
    assert_eq!(el().rotate_y(0.5).rotate_y(f32::NAN).vis.rotate_y, 0.0);

    // Explicit perspective without rotate_y must not allocate an isolated layer.
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("flat").absolute(20.0, 20.0).size(60.0, 40.0).fill(RED).perspective(400.0),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.instances.iter().all(|q| q.params[1] != KIND_LAYER),
        "unrotated element with perspective() must emit zero layers",
    );
}

#[test]
fn positive_rotate_y_turns_right_edge_away_left_edge_nearer_and_hits_projected_quad() {
    let build = |explicit_persp: bool| {
        let mut rt = Runtime::new(
            explicit_persp,
            |&explicit, _: &mut Cx<bool>| {
                let mut card = el()
                    .key("card")
                    .size(200.0, 100.0)
                    .fill(RED)
                    .rotate_y(FRAC_PI_6)
                    .hit();
                if explicit {
                    card = card.perspective(1000.0);
                }
                row()
                    .size(600.0, 300.0)
                    .child(el().size(100.0, 100.0))
                    .child(card)
                    .child(el().key("sibling").size(50.0, 100.0).fill(BLUE))
            },
            (600.0, 300.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    let rt_default = build(false);
    let rt_explicit = build(true);

    // Sibling keeps upright layout slot starting at x = 300.
    let sib = rt_default.elements().into_iter().find(|e| e.key.as_deref() == Some("sibling")).unwrap();
    assert!(approx(sib.rect[0], 300.0, 0.01), "sibling must not shift: {:?}", sib.rect);

    // Emits a perspective layer with params[3] == 5.0, identical for default and explicit 1000 pt.
    let l_def = rt_default.instances.iter().find(|q| q.is_perspective_layer()).expect("perspective layer");
    let l_exp = rt_explicit.instances.iter().find(|q| q.is_perspective_layer()).expect("perspective layer");
    assert_eq!(l_def.params[3], LAYER_PERSPECTIVE_PARAM);
    assert_eq!(l_def.layer_transform(), l_exp.layer_transform());

    // Card laid out at [100, 0, 200, 100], pivot (200, 50).
    let pivot = [200.0, 50.0];
    let tl = project_y(-100.0, -50.0, FRAC_PI_6, 1000.0, pivot);
    let bl = project_y(-100.0, 50.0, FRAC_PI_6, 1000.0, pivot);
    let tr = project_y(100.0, -50.0, FRAC_PI_6, 1000.0, pivot);
    let br = project_y(100.0, 50.0, FRAC_PI_6, 1000.0, pivot);
    assert!(bl[1] - tl[1] > 100.0, "near left edge must be taller than upright");
    assert!(br[1] - tr[1] < 100.0, "far right edge must be shorter than upright");

    let info = rt_default.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
    assert!(approx(info.rect[0], tl[0], 0.02) && approx(info.rect[1], tl[1], 0.02), "{:?} vs {tl:?}", info.rect);
    assert!(approx(info.rect[0] + info.rect[2], tr[0], 0.02), "{:?} vs {tr:?}", info.rect);
    assert!(approx(info.rect[1] + info.rect[3], bl[1], 0.02), "{:?} vs {bl:?}", info.rect);

    let card = rt_default.core().tree.selects_index("card").unwrap();
    // Just inside the enlarged near bottom-left edge (below upright y = 100.0).
    assert_eq!(rt_default.core().top_hit(tl[0] + 2.0, bl[1] - 1.0), Some(card), "enlarged near bottom-left must hit");
    // Outside foreshortened far top-right edge (inside upright [100..300, 0..100] but above tr[1] ≈ 2.38).
    assert_eq!(rt_default.core().top_hit(tr[0] - 2.0, 0.5), None, "above foreshortened far right edge must miss");
    assert_eq!(rt_default.core().top_hit(tr[0] - 2.0, tr[1] + 2.0), Some(card), "inside far right edge must hit");
    // Outside foreshortened horizontal extent (inside upright x=295 but right of tr[0] ≈ 282.48).
    assert_eq!(rt_default.core().top_hit(295.0, 50.0), None, "past foreshortened right edge must miss");

    // Local coordinates invert the homography accurately.
    let [lx, ly] = rt_default.core().to_local(card, tl[0], tl[1]);
    assert!(approx(lx, 0.0, 1e-2) && approx(ly, 0.0, 1e-2), "tl local ({lx}, {ly})");
    let [lx, ly] = rt_default.core().to_local(card, br[0], br[1]);
    assert!(approx(lx, 200.0, 1e-2) && approx(ly, 100.0, 1e-2), "br local ({lx}, {ly})");
}

#[test]
fn negative_rotate_y_and_custom_origin_and_hidpi_scale() {
    let run = |scale: f32| {
        let mut rt = Runtime::new(
            (),
            |(), _: &mut Cx<()>| {
                el().size(400.0, 300.0)
                    .child(
                        el().key("neg")
                            .absolute(100.0, 100.0)
                            .size(200.0, 100.0)
                            .fill(RED)
                            .rotate_y(-FRAC_PI_6)
                            .perspective(1000.0)
                            .hit(),
                    )
                    .child(
                        el().key("hinge")
                            .absolute(100.0, 100.0)
                            .size(200.0, 100.0)
                            .origin(0.0, 0.5)
                            .fill(BLUE)
                            .rotate_y(FRAC_PI_6)
                            .perspective(500.0),
                    )
            },
            (400.0, 300.0),
            Env::new(false, scale),
        );
        rt.frame(0.0);
        rt
    };
    let rt1 = run(1.0);
    let rt2 = run(2.0);
    let r1 = rt1.elements().into_iter().find(|e| e.key.as_deref() == Some("neg")).unwrap().rect;
    let r2 = rt2.elements().into_iter().find(|e| e.key.as_deref() == Some("neg")).unwrap().rect;
    for k in 0..4 {
        assert!(approx(r1[k], r2[k], 0.05), "HiDPI must preserve logical foreshortening: {r1:?} vs {r2:?}");
    }

    // Negative rotate_y turns right edge nearer (y < 100 hits) and left edge away (y = 100.5 misses).
    let neg = rt1.core().tree.selects_index("neg").unwrap();
    let tr = project_y(100.0, -50.0, -FRAC_PI_6, 1000.0, [200.0, 150.0]);
    let tl = project_y(-100.0, -50.0, -FRAC_PI_6, 1000.0, [200.0, 150.0]);
    assert_eq!(rt1.core().top_hit(tr[0] - 2.0, tr[1] + 1.0), Some(neg));
    assert_eq!(rt1.core().top_hit(tl[0] + 2.0, 100.5), None);

    // Left-edge hinge origin(0, 0.5) pins x0 == 100, y in [100, 200] while foreshortening right edge.
    let hinge = rt1.elements().into_iter().find(|e| e.key.as_deref() == Some("hinge")).unwrap().rect;
    let o_tr = project_y(200.0, -50.0, FRAC_PI_6, 500.0, [100.0, 150.0]);
    assert!(approx(hinge[0], 100.0, 0.02) && approx(hinge[1], 100.0, 0.02), "{hinge:?}");
    assert!(approx(hinge[0] + hinge[2], o_tr[0], 0.02) && approx(hinge[3], 100.0, 0.02), "{hinge:?}");
}

#[test]
fn css_composition_order_with_rotate_z_and_negative_scale_mirroring() {
    // perspective(1000) * rotateZ(+90°) * rotateY(+30°) turns the foreshortened right edge to the
    // bottom (narrower horizontally) and the enlarged left edge to the top (wider horizontally).
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(400.0, 400.0)
                .child(
                    el().key("combo")
                        .absolute(100.0, 150.0)
                        .size(200.0, 100.0)
                        .fill(RED)
                        .rotate(FRAC_PI_2)
                        .rotate_y(FRAC_PI_6)
                        .perspective(1000.0)
                        .hit(),
                )
                .child(
                    el().key("mirrored")
                        .absolute(100.0, 150.0)
                        .size(100.0, 60.0)
                        .fill(BLUE)
                        .scale_xy(-1.0, 1.0)
                        .rotate_y(FRAC_PI_6)
                        .perspective(800.0)
                        .hit(),
                )
        },
        (400.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    let combo = rt.core().tree.selects_index("combo").unwrap();
    // Top edge (u = -100, w = 0.95): horizontal half-span = 50 / 0.95 = 52.63 -> x in [147.37, 252.63].
    let top_y = 200.0 - (100.0 * FRAC_PI_6.cos()) / 0.95;
    // Bottom edge (u = +100, w = 1.05): horizontal half-span = 50 / 1.05 = 47.62 -> x in [152.38, 247.62].
    let bot_y = 200.0 + (100.0 * FRAC_PI_6.cos()) / 1.05;
    assert_eq!(rt.core().top_hit(251.0, top_y + 2.0), Some(combo), "near top edge is wider");
    assert_eq!(rt.core().top_hit(251.0, bot_y - 2.0), None, "far bottom edge is narrower");

    // Negative determinant mirroring (`scale_xy(-1, 1)`) must still keep `inv_w > 0` valid!
    let mir = rt.core().tree.selects_index("mirrored").unwrap();
    assert_eq!(rt.core().top_hit(150.0, 180.0), Some(mir), "mirrored centre must hit");
    let [lx, ly] = rt.core().to_local(mir, 150.0, 180.0);
    assert!(approx(lx, 50.0, 1e-2) && approx(ly, 30.0, 1e-2), "mirrored centre local ({lx}, {ly})");
}

#[test]
fn backface_and_edge_on_angles_cull_paint_bounds_hits_and_selection_while_tau_draws() {
    for culled in [FRAC_PI_2, -FRAC_PI_2, PI, -PI, 2.0, 3.0 * FRAC_PI_2] {
        let mut rt = Runtime::new(
            culled,
            |&angle, _: &mut Cx<f32>| {
                el().size(300.0, 200.0).child(
                    el().key("card")
                        .absolute(50.0, 50.0)
                        .size(120.0, 80.0)
                        .fill(RED)
                        .rotate_y(angle)
                        .hit()
                        .child(text("hidden").key("label").selectable(true)),
                )
            },
            (300.0, 200.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        assert!(
            rt.instances.iter().all(|q| !q.is_perspective_layer()),
            "angle {culled}: culled face must not emit a perspective layer",
        );
        let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
        assert_eq!((info.rect[2], info.rect[3]), (0.0, 0.0), "angle {culled}: rect must be empty: {:?}", info.rect);
        assert_eq!(rt.core().top_hit(110.0, 90.0), None, "angle {culled}: must not hit");
        let lbl = rt.core().tree.selects_index("card/label").unwrap();
        assert!(rt.core().is_text_hidden(lbl), "angle {culled}: backface text must be hidden from selection");
    }

    // Full turn (2π) is front-facing and upright (hittable, no perspective layer).
    let mut rt_tau = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(300.0, 200.0).child(
                el().key("card").absolute(50.0, 50.0).size(120.0, 80.0).fill(RED).rotate_y(TAU).hit(),
            )
        },
        (300.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_tau.frame(0.0);
    assert!(rt_tau.instances.iter().all(|q| !q.is_perspective_layer()), "TAU should skip perspective layer");
    let card = rt_tau.core().tree.selects_index("card").unwrap();
    assert_eq!(rt_tau.core().top_hit(110.0, 90.0), Some(card));
}

#[test]
fn behind_camera_w_non_positive_is_bounded_and_non_hittable() {
    // Wide element [100, 100, 400, 100], pivot (300, 150), ry = 45°, d = 80:
    // left corner u = -200 has w = 1 - 200*sin(45°)/80 ≈ -0.768 < 0 (behind camera!).
    // Horizon in screen x is 300 + 80 * cot(45°) = 380.
    let h = make_rotate_y_homography(FRAC_PI_4, 80.0, [300.0, 150.0]);
    assert!(invert_homography_3x3(h).is_some());
    let b = perspective_bounds([100.0, 100.0, 500.0, 200.0], h);
    assert!(b.iter().all(|v| v.is_finite()), "partial behind-camera bounds must be finite: {b:?}");
    assert!(b[2] > b[0] && b[3] > b[1], "visible front-of-camera portion must remain non-empty: {b:?}");

    // Past the horizon (x = 430 > 380) has inv_w <= 0 and must be rejected.
    assert_eq!(unturn_point_3x3(h, [430.0, 150.0]), None, "point past horizon must return None");
    assert_eq!(unturn_point_3x3(h, [380.0, 150.0]), None, "point on horizon must return None");
    let center = unturn_point_3x3(h, [300.0, 150.0]).expect("pivot in front of camera must invert");
    assert!(approx(center[0], 300.0, 1e-3) && approx(center[1], 150.0, 1e-3));

    // Entirely behind camera (pivot far to the right: [300, 150], rect [0, 100, 40, 200], u in [-300, -260]).
    let all_behind = perspective_bounds([0.0, 100.0, 40.0, 200.0], h);
    assert_eq!(all_behind, [0.0; 4], "all-behind-camera quad must collapse to empty");

    // Non-finite query points safely return None.
    assert_eq!(unturn_point_3x3(h, [f32::NAN, 150.0]), None);
    assert_eq!(unturn_point_3x3(h, [300.0, f32::INFINITY]), None);
    assert_eq!(unturn_point_3x3([0.0; 9], [300.0, 150.0]), None);
}

#[test]
fn rotate_y_springs_with_rotate_y_motion_and_snaps_under_reduced_motion() {
    let mut rt = Runtime::new(
        0.0_f32,
        |&angle, _: &mut Cx<f32>| {
            el().size(300.0, 200.0).child(
                el().key("card")
                    .absolute(50.0, 50.0)
                    .size(120.0, 80.0)
                    .fill(RED)
                    .rotate_y(angle)
                    .rotate_y_motion(Curve::tween(0.2, Easing::LINEAR)),
            )
        },
        (300.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.presented_pose("card").unwrap().rotate_y(), 0.0);

    rt.update(|a, _| { *a = 0.6; });
    rt.frame(0.0);
    assert!(rt.frame(0.1), "mid-tween frame must still animate");
    let mid = rt.presented_pose("card").unwrap();
    assert!(mid.moving(), "moving() must be true while rotate_y animates");
    assert!(approx(mid.rotate_y(), 0.3, 0.05), "expected ~0.3 mid-tween, got {}", mid.rotate_y());

    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    let end = rt.presented_pose("card").unwrap();
    assert!(approx(end.rotate_y(), 0.6, 1e-4), "expected 0.6 settled, got {}", end.rotate_y());
    assert!(!end.moving());

    // Reduce Motion snaps rotate_y immediately.
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|a, _| { *a = -0.4; });
    rt.frame(1.0 / 120.0);
    assert!(
        approx(rt.presented_pose("card").unwrap().rotate_y(), -0.4, 1e-4),
        "reduced motion must snap rotate_y at once",
    );
}

#[test]
fn live_rotate_y_updates_without_commit_supports_smooth_and_restores_on_unbind() {
    struct State {
        angle: Live<f32>,
        bound: bool,
        static_ry: f32,
        views: AtomicUsize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        let mut card = el()
            .key("card")
            .absolute(100.0, 100.0)
            .size(200.0, 100.0)
            .fill(RED)
            .rotate_y(s.static_ry)
            .perspective(1000.0)
            .hit();
        if s.bound {
            card = card.live_rotate_y(&s.angle);
        }
        el().size(400.0, 300.0)
            .child(card)
            .child(
                el().key("smooth")
                    .absolute(10.0, 10.0)
                    .size(40.0, 40.0)
                    .fill(BLUE)
                    .live_rotate_y(s.angle.smooth(Spring::new(0.25, 0.0))),
            )
    }

    let mut rt = Runtime::new(
        State { angle: Live::new(0.0), bound: true, static_ry: 0.25, views: AtomicUsize::new(0) },
        view,
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.presented_pose("card").unwrap().rotate_y(), 0.0);

    let commits_before = rt.stats.commits;
    let views_before = rt.state.views.load(Ordering::Relaxed);

    // Non-finite Live::set is rejected; valid angle updates zero-commit.
    assert!(!rt.state.angle.set(f32::NAN));
    assert!(rt.state.angle.set(FRAC_PI_6));
    rt.frame(0.05);
    assert_eq!(rt.stats.commits, commits_before, "live_rotate_y must cause 0 commits");
    assert_eq!(rt.state.views.load(Ordering::Relaxed), views_before, "live_rotate_y must cause 0 view rebuilds");
    assert!(approx(rt.presented_pose("card").unwrap().rotate_y(), FRAC_PI_6, 1e-5));

    // Smoothed live_rotate_y is mid-spring.
    let smooth_mid = rt.presented_pose("smooth").unwrap().rotate_y();
    assert!(smooth_mid > 0.0 && smooth_mid < FRAC_PI_6, "expected mid-spring, got {smooth_mid}");

    // Hit testing reflects the live projected quad.
    let card = rt.core().tree.selects_index("card").unwrap();
    let tr = project_y(100.0, -50.0, FRAC_PI_6, 1000.0, [200.0, 150.0]);
    assert_eq!(rt.core().top_hit(tr[0] - 2.0, 100.5), None);
    assert_eq!(rt.core().top_hit(tr[0] - 2.0, tr[1] + 2.0), Some(card));

    // Unrelated view rebuild preserves live_rotate_y instead of overwriting with static_ry.
    rt.invalidate();
    rt.frame(0.0);
    assert!(approx(rt.presented_pose("card").unwrap().rotate_y(), FRAC_PI_6, 1e-5));

    // Under reduced motion, smoothed live_rotate_y lands immediately.
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    assert!(rt.state.angle.set(-0.2));
    rt.frame(1.0 / 120.0);
    assert!(approx(rt.presented_pose("smooth").unwrap().rotate_y(), -0.2, 1e-3));

    // Unbinding restores authored static rotate_y (and 0.0 when cleared).
    rt.update(|s, tx| { s.bound = false; tx.settle(); });
    rt.frame(0.0);
    assert!(approx(rt.presented_pose("card").unwrap().rotate_y(), 0.25, 1e-5));
    rt.update(|s, tx| { s.static_ry = 0.0; tx.settle(); });
    rt.frame(0.0);
    assert_eq!(rt.presented_pose("card").unwrap().rotate_y(), 0.0);
}

#[test]
fn instance_perspective_abi_opacity_translate_hash_and_end_layer() {
    let h = make_rotate_y_homography(FRAC_PI_6, 1000.0, [200.0, 150.0]);
    let mut inst = Instance::begin_layer(
        [100.0, 100.0, 200.0, 100.0],
        NO_CLIP,
        LayerSpec { opacity: 0.8, ..Default::default() },
    );
    inst.uv[2] = 180.0;
    inst.uv[3] = 90.0;
    inst = inst.perspective(h);

    assert!(inst.is_perspective_layer());
    assert!(!inst.is_affine_layer());
    assert_eq!(inst.params[3], LAYER_PERSPECTIVE_PARAM);
    assert_eq!(inst.layer_transform(), Some(LayerTransform::Perspective(h)));
    assert_eq!(inst.uv[2], 180.0);
    assert_eq!(inst.uv[3], 90.0);
    assert!(approx(inst.fill[3], 0.8, 1e-6));

    // scale_opacity must only scale fill[3], never corrupting bottom homography row fill[0..3].
    let mut faded = inst;
    faded.scale_opacity(0.5);
    assert_eq!(
        [faded.fill[0], faded.fill[1], faded.fill[2]].map(f32::to_bits),
        [inst.fill[0], inst.fill[1], inst.fill[2]].map(f32::to_bits),
    );
    assert!(approx(faded.fill[3], 0.4, 1e-6));

    // quad_bounds matches perspective_bounds inflated by GROW_FLAT (1.0).
    let expected = perspective_bounds([99.0, 99.0, 301.0, 201.0], h);
    let got = inst.quad_bounds().expect("perspective quad_bounds");
    for k in 0..4 {
        assert!(approx(got[k], expected[k], 1e-3), "edge {k}: {got:?} vs {expected:?}");
    }

    // translate_geometry shifts bounds identically and keeps hash_relative shift-invariant.
    let hash_at = |i: &Instance, origin: [f32; 2]| {
        let mut hasher = DefaultHasher::new();
        i.hash_relative(origin, &mut hasher);
        hasher.finish()
    };
    let h0 = hash_at(&inst, [100.0, 100.0]);
    let (dx, dy) = (17.5, -9.25);
    let expected_h = translate_homography_3x3(h, dx, dy);
    inst.translate_geometry(dx, dy);
    assert_eq!(inst.layer_transform(), Some(LayerTransform::Perspective(expected_h)));
    let shifted = inst.quad_bounds().unwrap();
    for (k, d) in [(0, dx), (1, dy), (2, dx), (3, dy)] {
        assert!(approx(shifted[k], expected[k] + d, 1e-2), "shifted edge {k}: {shifted:?}");
    }
    assert_eq!(h0, hash_at(&inst, [100.0 + dx, 100.0 + dy]), "hash_relative must be shift-invariant");

    // Empty perspective scope folds away in end_layer; non-empty stays isolated.
    let mut empty = vec![inst];
    let mut marks = Vec::new();
    end_layer(&mut empty, &mut [], &mut marks, 0, 0);
    assert!(empty.is_empty(), "empty perspective layer should fold away");

    let mut non_empty = vec![inst, solid_red_rect([100.0, 100.0, 20.0, 20.0])];
    end_layer(&mut non_empty, &mut [], &mut marks, 0, 0);
    assert_eq!(non_empty.len(), 3, "non-empty perspective layer must stay isolated");
}

#[test]
fn cpu_boot_reports_needs_gpu_turned_layer_and_hides_singular_perspective() {
    // border[1] == FRAC_PI_2 would mimic a 90° quarter turn if is_perspective_layer() were ignored.
    let mut h = make_rotate_y_homography(FRAC_PI_6, 500.0, [20.0, 20.0]);
    h[1] = FRAC_PI_2;
    let instances = vec![
        Instance::begin_layer([10.0, 10.0, 20.0, 20.0], NO_CLIP, LayerSpec::default()).perspective(h),
        solid_red_rect([10.0, 10.0, 20.0, 20.0]),
        Instance::end_layer(),
    ];
    let rt = Runtime::new((), |(), _: &mut Cx<()>| el().size(64.0, 64.0), (64.0, 64.0), Env::new(false, 1.0));
    let scene = Scene::new(&instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4]);
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::TurnedLayer));
    let mut px = vec![0u8; 64 * 64 * 4];
    cpu_boot::paint(&scene.degraded(true), &mut Target::new(&mut px, 64, 64), 1)
        .expect("degraded cpu_boot must paint perspective layer without error");

    // Singular perspective layer hides its contents completely even on degraded cpu_boot.
    let singular_instances = vec![
        Instance::begin_layer([10.0, 10.0, 20.0, 20.0], NO_CLIP, LayerSpec::default()).perspective([0.0; 9]),
        solid_red_rect([10.0, 10.0, 20.0, 20.0]),
        Instance::end_layer(),
    ];
    let singular_scene = Scene::new(&singular_instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4]);
    let mut blank = vec![0u8; 64 * 64 * 4];
    cpu_boot::paint(&singular_scene.degraded(true), &mut Target::new(&mut blank, 64, 64), 1)
        .expect("degraded cpu_boot singular perspective");
    assert!(blank.iter().all(|&b| b == 0), "singular perspective layer must paint nothing on cpu_boot");
}

#[test]
fn nested_perspective_layers_compose_hit_testing() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(400.0, 400.0).child(
                el().key("outer")
                    .absolute(100.0, 100.0)
                    .size(200.0, 200.0)
                    .rotate(FRAC_PI_2)
                    .child(
                        el().key("inner")
                            .absolute(0.0, 50.0)
                            .size(200.0, 100.0)
                            .fill(RED)
                            .rotate_y(FRAC_PI_6)
                            .perspective(1000.0)
                            .hit(),
                    ),
            )
        },
        (400.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let inner = rt.core().tree.selects_index("outer/inner").unwrap();
    // Outer rotates inner's perspective trapezoid 90° CW about (200, 200):
    // near left edge moves to the top (wider, half-span ≈ 52.63); far right moves to bottom (≈ 47.62).
    let top_y = 200.0 - (100.0 * FRAC_PI_6.cos()) / 0.95;
    let bot_y = 200.0 + (100.0 * FRAC_PI_6.cos()) / 1.05;
    assert_eq!(rt.core().top_hit(251.0, top_y + 2.0), Some(inner));
    assert_eq!(rt.core().top_hit(251.0, bot_y - 2.0), None);
}

#[test]
fn paint_keep_and_same_visual_track_rotate_y_and_perspective_without_mismatch() {
    let a = el().fill(RED).rotate_y(0.3).perspective(1000.0);
    let b = el().fill(RED).rotate_y(0.3);
    let c = el().fill(RED).rotate_y(0.3).perspective(500.0);
    let d = el().fill(RED).rotate_y(0.4);
    let e = el().fill(RED).rotate_y(0.3).rotate_y_motion(Curve::tween(0.1, Easing::LINEAR));
    assert!(same_visual(&a.vis, &b.vis), "explicit default 1000 pt equals unset perspective");
    assert!(!same_visual(&a.vis, &c.vis));
    assert!(!same_visual(&a.vis, &d.vis));
    assert!(!same_visual(&a.vis, &e.vis));

    let mut rt = Runtime::new(
        (0.0_f32, 1000.0_f32),
        |&(ry, d), _: &mut Cx<(f32, f32)>| {
            el().size(200.0, 200.0)
                .child(el().key("static").absolute(0.0, 0.0).size(20.0, 20.0).fill(BLUE))
                .child(
                    el().key("card")
                        .absolute(50.0, 50.0)
                        .size(80.0, 60.0)
                        .fill(RED)
                        .rotate_y(ry)
                        .perspective(d)
                        .hit()
                        .child(el().key("dot").absolute(10.0, 10.0).size(12.0, 12.0).fill(BLUE).hit()),
                )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    for (step, next) in [
        (0.4, 1000.0),
        (0.4, 500.0),
        (0.4, 500.0),
        (FRAC_PI_2, 500.0),
        (PI, 500.0),
        (-0.3, 800.0),
        (0.0, 1000.0),
    ]
    .into_iter()
    .enumerate()
    {
        rt.update(|s, tx| { *s = next; tx.instant(); });
        rt.frame((step + 1) as f64 * 0.016);
        assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "step {step}: zero PaintKeep mismatches");
    }
}

#[test]
fn perspective_layer_wgsl_validates_in_naga() {
    let src = crate::render::layers::affine::source();
    let module = naga::front::wgsl::parse_str(&src).expect("parse perspective/affine WGSL");
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    );
    validator.validate(&module).expect("validate perspective/affine WGSL");
}
