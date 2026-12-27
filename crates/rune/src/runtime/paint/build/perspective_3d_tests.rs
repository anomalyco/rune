//! Deterministic unit and headless `Runtime` tests for 3D perspective transforms:
//! `El::rotate_x`, `El::rotate_x_motion`, `El::live_rotate_x` (`Property::RotateX`),
//! `El::rotate_3d`, `El::transform_4x4`, full 4×4 composition order, inverse-homography
//! hit-testing, backface/singular fail-safes, `PaintKeep` parity, and `El`/`Node` size invariants.
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, FRAC_PI_6, PI, TAU};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::el::Visual;
use crate::render::{Instance, LAYER_PERSPECTIVE_PARAM, LayerTransform};
use crate::runtime::Node;
use crate::runtime::commit::memo_reuse::same_visual;
use crate::{Color, Curve, Cx, Easing, El, Env, Live, Runtime, Spring, Tx, el, row, text};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

const IDENTITY_4X4: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 1.0,
];

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn hom_approx(a: [f32; 9], b: [f32; 9], eps: f32) -> bool {
    a.iter().zip(b.iter()).all(|(&x, &y)| (x - y).abs() <= eps)
}

fn project_x(u: f32, v: f32, rx: f32, d: f32, pivot: [f32; 2]) -> [f32; 2] {
    let (sx, cx) = f64::from(rx).sin_cos();
    let w = 1.0 - (sx / f64::from(d)) * f64::from(v);
    [
        (f64::from(pivot[0]) + f64::from(u) / w) as f32,
        (f64::from(pivot[1]) + (f64::from(v) * cx) / w) as f32,
    ]
}

fn project_homography(h: [f32; 9], [x, y]: [f32; 2]) -> [f32; 2] {
    let (x, y) = (f64::from(x), f64::from(y));
    let w = f64::from(h[6]) * x + f64::from(h[7]) * y + f64::from(h[8]);
    [
        ((f64::from(h[0]) * x + f64::from(h[1]) * y + f64::from(h[2])) / w) as f32,
        ((f64::from(h[3]) * x + f64::from(h[4]) * y + f64::from(h[5])) / w) as f32,
    ]
}

fn col_major_rotate_x(a: f32) -> [f32; 16] {
    let (s, c) = a.sin_cos();
    [
        1.0, 0.0, 0.0, 0.0,
        0.0, c, s, 0.0,
        0.0, -s, c, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn col_major_perspective_rotate_y(a: f32, d: f32) -> [f32; 16] {
    let (s, c) = a.sin_cos();
    [
        c, 0.0, -s, s / d,
        0.0, 1.0, 0.0, 0.0,
        s, 0.0, c, -c / d,
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn col_major_translate_3d(tx: f32, ty: f32, tz: f32) -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        tx, ty, tz, 1.0,
    ]
}

#[test]
fn size_invariants_preserved_with_3d_transforms() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    assert_eq!(std::mem::size_of::<Visual>(), 32, "Visual must remain strictly 32 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
    assert_eq!(std::mem::size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
}

#[test]
fn zero_and_invalid_3d_inputs_avoid_cold_allocation_and_reset_cleanly() {
    for bad in [0.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(el().rotate_x(bad).vis.cold.is_empty(), "rotate_x({bad}) must stay cold-empty");
        assert!(
            el().rotate_3d(1.0, 0.0, 0.0, bad).vis.cold.is_empty(),
            "rotate_3d(1,0,0,{bad}) must stay cold-empty",
        );
    }
    for (x, y, z) in [
        (0.0, 0.0, 0.0),
        (-0.0, 0.0, -0.0),
        (1e-20, 0.0, 0.0),
        (f32::NAN, 1.0, 0.0),
        (1.0, f32::INFINITY, 0.0),
        (0.0, 0.0, f32::NEG_INFINITY),
    ] {
        assert!(
            el().rotate_3d(x, y, z, FRAC_PI_6).vis.cold.is_empty(),
            "rotate_3d({x},{y},{z}) must stay cold-empty",
        );
    }

    assert!(el().transform_4x4(IDENTITY_4X4).vis.cold.is_empty(), "identity 4x4 must stay cold-empty");
    let mut neg_zero_id = IDENTITY_4X4;
    neg_zero_id[1] = -0.0;
    assert!(el().transform_4x4(neg_zero_id).vis.cold.is_empty(), "-0.0 identity 4x4 must stay cold-empty");
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut m = IDENTITY_4X4;
        m[12] = bad;
        assert!(el().transform_4x4(m).vis.cold.is_empty(), "non-finite 4x4 ({bad}) must stay cold-empty");
    }

    // Clearing previously set 3D fields returns to identity cleanly.
    assert_eq!(el().rotate_x(0.5).rotate_x(f32::NAN).vis.rotate_x, 0.0);
    assert!(!el().rotate_3d(1.0, 0.0, 0.0, 0.5).rotate_3d(0.0, 0.0, 0.0, 0.5).vis.has_transform_3d());
    let shifted = col_major_translate_3d(10.0, 0.0, -20.0);
    assert!(!el().transform_4x4(shifted).transform_4x4(IDENTITY_4X4).vis.has_transform_3d());
    let mut nan_mat = shifted;
    nan_mat[0] = f32::NAN;
    assert!(!el().transform_4x4(shifted).transform_4x4(nan_mat).vis.has_transform_3d());
}

#[test]
fn rotate_x_foreshortening_inverse_hit_testing_origin_and_backface_culling() {
    let build = |explicit_persp: bool| {
        let mut rt = Runtime::new(
            explicit_persp,
            |&explicit, _: &mut Cx<bool>| {
                let mut card = el()
                    .key("card")
                    .size(200.0, 100.0)
                    .fill(RED)
                    .rotate_x(FRAC_PI_6)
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

    let rt_def = build(false);
    let rt_exp = build(true);

    // Sibling keeps its upright layout slot at x = 300.
    let sib = rt_def.elements().into_iter().find(|e| e.key.as_deref() == Some("sibling")).unwrap();
    assert!(approx(sib.rect[0], 300.0, 0.01), "sibling must not shift: {:?}", sib.rect);

    let l_def = rt_def.instances.iter().find(|q| q.is_perspective_layer()).expect("perspective layer");
    let l_exp = rt_exp.instances.iter().find(|q| q.is_perspective_layer()).expect("perspective layer");
    assert_eq!(l_def.params[3], LAYER_PERSPECTIVE_PARAM);
    assert_eq!(l_def.layer_transform(), l_exp.layer_transform());

    // Card laid out at [100, 0, 200, 100], pivot (200, 50).
    let pivot = [200.0, 50.0];
    let tl = project_x(-100.0, -50.0, FRAC_PI_6, 1000.0, pivot);
    let tr = project_x(100.0, -50.0, FRAC_PI_6, 1000.0, pivot);
    let bl = project_x(-100.0, 50.0, FRAC_PI_6, 1000.0, pivot);
    let br = project_x(100.0, 50.0, FRAC_PI_6, 1000.0, pivot);
    assert!(tr[0] - tl[0] < 200.0, "receding top edge must be narrower than upright");
    assert!(br[0] - bl[0] > 200.0, "nearer bottom edge must be wider than upright");

    let info = rt_def.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
    assert!(approx(info.rect[0], bl[0], 0.02) && approx(info.rect[1], tl[1], 0.02), "{:?} vs {bl:?}/{tl:?}", info.rect);
    assert!(approx(info.rect[0] + info.rect[2], br[0], 0.02), "{:?} vs {br:?}", info.rect);
    assert!(approx(info.rect[1] + info.rect[3], br[1], 0.02), "{:?} vs {br:?}", info.rect);

    let card = rt_def.core().tree.selects_index("card").unwrap();
    // Enlarged near bottom-right corner extends past upright x = 300.0.
    assert_eq!(rt_def.core().top_hit(br[0] - 1.0, br[1] - 2.0), Some(card), "enlarged near bottom-right must hit");
    // Outside foreshortened far top-right corner (inside upright x = 299 but past tr[0] ≈ 297.56).
    assert_eq!(rt_def.core().top_hit(299.0, tl[1] + 1.0), None, "outside receded top-right must miss");
    assert_eq!(rt_def.core().top_hit(tr[0] - 2.0, tl[1] + 2.0), Some(card), "inside receded top-right must hit");
    // Above receded top edge (inside upright y = 2.0 but above tl[1] ≈ 7.76).
    assert_eq!(rt_def.core().top_hit(200.0, 2.0), None, "above receded top edge must miss");

    // Exact inverse homography local coordinates.
    let [lx, ly] = rt_def.core().to_local(card, tl[0], tl[1]);
    assert!(approx(lx, 0.0, 1e-2) && approx(ly, 0.0, 1e-2), "tl local ({lx}, {ly})");
    let [lx, ly] = rt_def.core().to_local(card, br[0], br[1]);
    assert!(approx(lx, 200.0, 1e-2) && approx(ly, 100.0, 1e-2), "br local ({lx}, {ly})");

    // Negative rotate_x tips bottom away (narrower) and top nearer (wider); bottom-edge hinge pins y = 200.
    let mut rt_neg = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(400.0, 300.0)
                .child(
                    el().key("neg")
                        .absolute(100.0, 50.0)
                        .size(200.0, 100.0)
                        .fill(RED)
                        .rotate_x(-FRAC_PI_6)
                        .perspective(1000.0)
                        .hit(),
                )
                .child(
                    el().key("hinge")
                        .absolute(100.0, 160.0)
                        .size(200.0, 80.0)
                        .fill(BLUE)
                        .origin(0.5, 1.0)
                        .rotate_x(FRAC_PI_6)
                        .perspective(500.0),
                )
        },
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt_neg.frame(0.0);
    let neg = rt_neg.core().tree.selects_index("neg").unwrap();
    let neg_tl = project_x(-100.0, -50.0, -FRAC_PI_6, 1000.0, [200.0, 100.0]);
    assert_eq!(rt_neg.core().top_hit(neg_tl[0] + 1.0, neg_tl[1] + 2.0), Some(neg));
    let hinge = rt_neg.elements().into_iter().find(|e| e.key.as_deref() == Some("hinge")).unwrap();
    assert!(approx(hinge.rect[1] + hinge.rect[3], 240.0, 0.05), "bottom hinge pinned at y = 240: {:?}", hinge.rect);

    // Edge-on and back-facing rotate_x angles are culled.
    for culled in [FRAC_PI_2, -FRAC_PI_2, PI, -PI, 2.0] {
        let mut rt = Runtime::new(
            culled,
            |&angle, _: &mut Cx<f32>| {
                el().size(300.0, 200.0).child(
                    el().key("card").absolute(50.0, 50.0).size(120.0, 80.0).fill(RED).rotate_x(angle).hit(),
                )
            },
            (300.0, 200.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.instances.iter().all(|q| !q.is_perspective_layer()), "angle {culled}: culled must not emit layer");
        assert_eq!(rt.core().top_hit(110.0, 90.0), None, "angle {culled}: culled must not take hits");
    }

    // Full turn (TAU) skips perspective layer and remains hittable.
    let mut rt_tau = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(300.0, 200.0).child(
                el().key("card").absolute(50.0, 50.0).size(120.0, 80.0).fill(RED).rotate_x(TAU).hit(),
            )
        },
        (300.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_tau.frame(0.0);
    let card_tau = rt_tau.core().tree.selects_index("card").unwrap();
    assert!(rt_tau.instances.iter().all(|q| !q.is_perspective_layer()), "TAU should skip perspective layer");
    assert_eq!(rt_tau.core().top_hit(110.0, 90.0), Some(card_tau));
}

#[test]
fn rotate_3d_matches_cardinal_axes_and_handles_diagonal_and_zero_axis() {
    let run_single = |build_el: fn() -> El| {
        let mut rt = Runtime::new(
            build_el,
            |f, _: &mut Cx<fn() -> El>| el().size(400.0, 300.0).child(f()),
            (400.0, 300.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    // X axis (unit and non-unit) matches rotate_x.
    let rt_rx = run_single(|| el().key("c").absolute(100.0, 100.0).size(200.0, 100.0).fill(RED).rotate_x(FRAC_PI_6).perspective(800.0).hit());
    let rt_3x = run_single(|| el().key("c").absolute(100.0, 100.0).size(200.0, 100.0).fill(RED).rotate_3d(1.0, 0.0, 0.0, FRAC_PI_6).perspective(800.0).hit());
    let rt_3x_scaled = run_single(|| el().key("c").absolute(100.0, 100.0).size(200.0, 100.0).fill(RED).rotate_3d(7.5, 0.0, 0.0, FRAC_PI_6).perspective(800.0).hit());
    let Some(LayerTransform::Perspective(h_rx)) = rt_rx.instances.iter().find_map(|q| q.layer_transform()) else { panic!("expected perspective layer for rotate_x") };
    let Some(LayerTransform::Perspective(h_3x)) = rt_3x.instances.iter().find_map(|q| q.layer_transform()) else { panic!("expected perspective layer for rotate_3d X") };
    let Some(LayerTransform::Perspective(h_3xs)) = rt_3x_scaled.instances.iter().find_map(|q| q.layer_transform()) else { panic!("expected perspective layer for scaled rotate_3d X") };
    assert!(hom_approx(h_rx, h_3x, 1e-5), "rotate_3d X must match rotate_x: {h_rx:?} vs {h_3x:?}");
    assert!(hom_approx(h_rx, h_3xs, 1e-5), "unnormalized rotate_3d X must match rotate_x");

    // Y axis matches rotate_y.
    let rt_ry = run_single(|| el().key("c").absolute(100.0, 100.0).size(200.0, 100.0).fill(RED).rotate_y(FRAC_PI_6).perspective(800.0).hit());
    let rt_3y = run_single(|| el().key("c").absolute(100.0, 100.0).size(200.0, 100.0).fill(RED).rotate_3d(0.0, 3.0, 0.0, FRAC_PI_6).perspective(800.0).hit());
    let Some(LayerTransform::Perspective(h_ry)) = rt_ry.instances.iter().find_map(|q| q.layer_transform()) else { panic!("expected perspective layer for rotate_y") };
    let Some(LayerTransform::Perspective(h_3y)) = rt_3y.instances.iter().find_map(|q| q.layer_transform()) else { panic!("expected perspective layer for rotate_3d Y") };
    assert!(hom_approx(h_ry, h_3y, 1e-5), "rotate_3d Y must match rotate_y: {h_ry:?} vs {h_3y:?}");

    // Z axis matches El::rotate in projected bounds and inverse hit-testing.
    let rt_rz = run_single(|| el().key("c").absolute(100.0, 100.0).size(200.0, 100.0).fill(RED).rotate(FRAC_PI_4).hit());
    let rt_3z = run_single(|| el().key("c").absolute(100.0, 100.0).size(200.0, 100.0).fill(RED).rotate_3d(0.0, 0.0, 1.0, FRAC_PI_4).hit());
    let rz_el = rt_rz.elements().into_iter().find(|e| e.key.as_deref() == Some("c")).unwrap();
    let r3z_el = rt_3z.elements().into_iter().find(|e| e.key.as_deref() == Some("c")).unwrap();
    for (k, (&a, &b)) in rz_el.rect.iter().zip(r3z_el.rect.iter()).enumerate() {
        assert!(approx(a, b, 0.05), "Z rect[{k}]: {:?} vs {:?}", rz_el.rect, r3z_el.rect);
    }
    let idx_rz = rt_rz.core().tree.selects_index("c").unwrap();
    let idx_3z = rt_3z.core().tree.selects_index("c").unwrap();
    for pt in [(200.0, 150.0), (250.0, 190.0), (110.0, 105.0), (290.0, 195.0)] {
        assert_eq!(rt_rz.core().top_hit(pt.0, pt.1).is_some(), rt_3z.core().top_hit(pt.0, pt.1).is_some(), "Z hit parity at {pt:?}");
        let a = rt_rz.core().to_local(idx_rz, pt.0, pt.1);
        let b = rt_3z.core().to_local(idx_3z, pt.0, pt.1);
        assert!(approx(a[0], b[0], 1e-2) && approx(a[1], b[1], 1e-2), "Z to_local parity at {pt:?}: {a:?} vs {b:?}");
    }

    // Diagonal axis (1, 1, 0): top-right recedes (w > 1), bottom-left approaches (w < 1), axis stays fixed.
    let rt_diag = run_single(|| {
        el().key("c")
            .absolute(100.0, 100.0)
            .size(100.0, 100.0)
            .fill(RED)
            .rotate_3d(1.0, 1.0, 0.0, FRAC_PI_6)
            .perspective(800.0)
            .hit()
    });
    let Some(LayerTransform::Perspective(h_diag)) = rt_diag.instances.iter().find_map(|q| q.layer_transform()) else {
        panic!("expected perspective layer for diagonal rotate_3d");
    };
    let diag_idx = rt_diag.core().tree.selects_index("c").unwrap();
    // Point on axis (100, 100) relative to pivot (150, 150) is (-50, -50) -> stays fixed!
    let p_tl = project_homography(h_diag, [100.0, 100.0]);
    assert!(approx(p_tl[0], 100.0, 0.02) && approx(p_tl[1], 100.0, 0.02), "axis point must stay fixed: {p_tl:?}");
    let p_tr = project_homography(h_diag, [200.0, 100.0]);
    let p_bl = project_homography(h_diag, [100.0, 200.0]);
    let dist_tr = ((p_tr[0] - 150.0).powi(2) + (p_tr[1] - 150.0).powi(2)).sqrt();
    let dist_bl = ((p_bl[0] - 150.0).powi(2) + (p_bl[1] - 150.0).powi(2)).sqrt();
    assert!(dist_bl > dist_tr, "bottom-left ({dist_bl}) must be nearer/larger than receding top-right ({dist_tr})");
    let [lx, ly] = rt_diag.core().to_local(diag_idx, p_bl[0], p_bl[1]);
    assert!(approx(lx, 0.0, 1e-2) && approx(ly, 100.0, 1e-2), "diagonal to_local ({lx}, {ly})");

    // Diagonal edge-on (90° about in-plane axis) culls cleanly; zero-axis is a no-op.
    let rt_edge = run_single(|| el().key("c").absolute(100.0, 100.0).size(100.0, 100.0).fill(RED).rotate_3d(1.0, 1.0, 0.0, FRAC_PI_2).hit());
    assert!(rt_edge.instances.iter().all(|q| !q.is_perspective_layer()));
    assert_eq!(rt_edge.core().top_hit(150.0, 150.0), None);

    let rt_zero = run_single(|| el().key("c").absolute(100.0, 100.0).size(100.0, 100.0).fill(RED).rotate_3d(0.0, 0.0, 0.0, FRAC_PI_4).hit());
    let zero_idx = rt_zero.core().tree.selects_index("c").unwrap();
    assert!(rt_zero.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)), "zero-axis rotate_3d must emit zero layers");
    assert_eq!(rt_zero.core().top_hit(150.0, 150.0), Some(zero_idx));
}

#[test]
fn transform_4x4_projection_equivalence_composition_hidpi_and_degenerate_failsafe() {
    // 1. P(d) * R_y(a) passed directly to transform_4x4 matches rotate_y(a).perspective(d) at 1× and 2× HiDPI.
    for scale in [1.0_f32, 2.0_f32] {
        let mut rt_ref = Runtime::new(
            (),
            |(), _: &mut Cx<()>| {
                el().size(400.0, 300.0).child(
                    el().key("card")
                        .absolute(100.0, 80.0)
                        .size(160.0, 90.0)
                        .fill(RED)
                        .rotate_y(FRAC_PI_6)
                        .perspective(800.0)
                        .hit(),
                )
            },
            (400.0, 300.0),
            Env::new(false, scale),
        );
        let mut rt_4x4 = Runtime::new(
            (),
            |(), _: &mut Cx<()>| {
                el().size(400.0, 300.0).child(
                    el().key("card")
                        .absolute(100.0, 80.0)
                        .size(160.0, 90.0)
                        .fill(RED)
                        .transform_4x4(col_major_perspective_rotate_y(FRAC_PI_6, 800.0))
                        .hit(),
                )
            },
            (400.0, 300.0),
            Env::new(false, scale),
        );
        rt_ref.frame(0.0);
        rt_4x4.frame(0.0);
        let Some(LayerTransform::Perspective(h_ref)) = rt_ref.instances.iter().find_map(|q| q.layer_transform()) else {
            panic!("expected perspective layer on ref");
        };
        let Some(LayerTransform::Perspective(h_4x4)) = rt_4x4.instances.iter().find_map(|q| q.layer_transform()) else {
            panic!("expected perspective layer on transform_4x4");
        };
        assert!(hom_approx(h_ref, h_4x4, 1e-5), "scale={scale}: {h_ref:?} vs {h_4x4:?}");
    }

    // 2. Rigid R_x(a) in transform_4x4 with .perspective(600.0) matches rotate_x(a).perspective(600.0).
    let mut rt_rx = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(400.0, 300.0).child(
                el().key("c").absolute(80.0, 60.0).size(160.0, 90.0).fill(RED).rotate_x(FRAC_PI_6).perspective(600.0),
            )
        },
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    let mut rt_m4 = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(400.0, 300.0).child(
                el().key("c").absolute(80.0, 60.0).size(160.0, 90.0).fill(RED).transform_4x4(col_major_rotate_x(FRAC_PI_6)).perspective(600.0),
            )
        },
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt_rx.frame(0.0);
    rt_m4.frame(0.0);
    let Some(LayerTransform::Perspective(h_rx)) = rt_rx.instances.iter().find_map(|q| q.layer_transform()) else { panic!("ref rx") };
    let Some(LayerTransform::Perspective(h_m4)) = rt_m4.instances.iter().find_map(|q| q.layer_transform()) else { panic!("m4 rx") };
    assert!(hom_approx(h_rx, h_m4, 1e-5), "rigid R_x transform_4x4 must match rotate_x");

    // 3. Full composition: perspective * rotate_z * rotate_y * rotate_x * rotate_3d * matrix4x4 * affine.
    let mut rt_comp = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(500.0, 400.0).child(
                el().key("card")
                    .absolute(150.0, 120.0)
                    .size(160.0, 100.0)
                    .fill(RED)
                    .scale_xy(1.2, 0.9)
                    .transform_4x4(col_major_translate_3d(10.0, -5.0, -40.0))
                    .rotate_3d(1.0, 1.0, 0.0, 0.15)
                    .rotate_x(0.25)
                    .rotate_y(0.2)
                    .rotate(0.1)
                    .perspective(900.0)
                    .hit(),
            )
        },
        (500.0, 400.0),
        Env::new(false, 1.0),
    );
    rt_comp.frame(0.0);
    let Some(LayerTransform::Perspective(h_comp)) = rt_comp.instances.iter().find_map(|q| q.layer_transform()) else {
        panic!("expected perspective layer for full 3D composition");
    };
    let card_idx = rt_comp.core().tree.selects_index("card").unwrap();
    let centre_proj = project_homography(h_comp, [230.0, 170.0]);
    assert_eq!(rt_comp.core().top_hit(centre_proj[0], centre_proj[1]), Some(card_idx));
    let [lx, ly] = rt_comp.core().to_local(card_idx, centre_proj[0], centre_proj[1]);
    assert!(approx(lx, 80.0, 0.05) && approx(ly, 50.0, 0.05), "composed to_local ({lx}, {ly})");

    // 4. Degenerate / singular / behind-camera 4x4 matrices fail safely without painting or hits.
    let degenerate_cases: [[f32; 16]; 3] = [
        [0.0; 16],
        [
            1.0, 0.0, 0.0, 0.001,
            1.0, 0.0, 0.0, 0.001,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, 1.0,
        ],
        [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, -1.0,
        ],
    ];
    for (idx, m) in degenerate_cases.into_iter().enumerate() {
        let mut rt = Runtime::new(
            m,
            |&mat, _: &mut Cx<[f32; 16]>| {
                el().size(300.0, 200.0).child(
                    el().key("bad").absolute(50.0, 50.0).size(100.0, 80.0).fill(RED).transform_4x4(mat).hit(),
                )
            },
            (300.0, 200.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.instances.iter().all(|q| !q.is_perspective_layer()), "case {idx}: singular/behind-camera must not emit layer");
        assert_eq!(rt.core().top_hit(100.0, 90.0), None, "case {idx}: singular/behind-camera must not take hits");
        let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("bad")).unwrap();
        assert!(info.rect.iter().all(|v| v.is_finite()), "case {idx}: bounds must stay finite: {:?}", info.rect);
    }

    // NaN matrix resets to identity (upright, hittable, zero layers).
    let mut nan_m = IDENTITY_4X4;
    nan_m[3] = f32::NAN;
    let mut rt_nan = Runtime::new(
        nan_m,
        |&mat, _: &mut Cx<[f32; 16]>| {
            el().size(300.0, 200.0).child(
                el().key("ok").absolute(50.0, 50.0).size(100.0, 80.0).fill(RED).transform_4x4(mat).hit(),
            )
        },
        (300.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_nan.frame(0.0);
    let ok_idx = rt_nan.core().tree.selects_index("ok").unwrap();
    assert!(rt_nan.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)), "NaN 4x4 resets to identity with zero layers");
    assert_eq!(rt_nan.core().top_hit(100.0, 90.0), Some(ok_idx));
}

#[test]
fn transform_4x4_backface_culling_applies_after_full_matrix_composition() {
    // 1. Raw 180° X rotation (and edge-on 90° X / pre-projected 180° Y) in transform_4x4 must be
    // backface-culled: no painted rect/layer, empty bounds, no pointer hits, and hidden text.
    let culled_matrices = [
        col_major_rotate_x(PI),
        col_major_rotate_x(FRAC_PI_2),
        col_major_perspective_rotate_y(PI, 800.0),
    ];
    for (idx, mat) in culled_matrices.into_iter().enumerate() {
        let mut rt = Runtime::new(
            mat,
            |&m, _: &mut Cx<[f32; 16]>| {
                el().size(300.0, 200.0).child(
                    el().key("card")
                        .absolute(50.0, 50.0)
                        .size(120.0, 80.0)
                        .fill(RED)
                        .transform_4x4(m)
                        .hit()
                        .child(text("back").key("label").selectable(true)),
                )
            },
            (300.0, 200.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        assert!(
            rt.instances.iter().all(|q| !q.is_perspective_layer() && q.kind() != Some(crate::render::Kind::Rect)),
            "case {idx}: back-facing/edge-on transform_4x4 must not paint or emit a layer",
        );
        let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
        assert_eq!((info.rect[2], info.rect[3]), (0.0, 0.0), "case {idx}: culled rect must be empty: {:?}", info.rect);
        assert_eq!(rt.core().top_hit(110.0, 90.0), None, "case {idx}: culled transform_4x4 must not take hits");
        let lbl = rt.core().tree.selects_index("card/label").unwrap();
        assert!(rt.core().is_text_hidden(lbl), "case {idx}: culled transform_4x4 text must stay hidden");
    }

    // 2. Two cancelling 180° X rotations (rotate_x(PI) + 180° X transform_4x4) compose back to a
    // front-facing orientation and must paint, remain visible, and take hits cleanly.
    for (idx, mat) in [col_major_rotate_x(PI), col_major_rotate_x(-PI)].into_iter().enumerate() {
        let mut rt = Runtime::new(
            mat,
            |&m, _: &mut Cx<[f32; 16]>| {
                el().size(300.0, 200.0).child(
                    el().key("card")
                        .absolute(50.0, 50.0)
                        .size(120.0, 80.0)
                        .fill(RED)
                        .rotate_x(PI)
                        .transform_4x4(m)
                        .hit()
                        .child(text("front").key("label").selectable(true)),
                )
            },
            (300.0, 200.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        assert!(
            rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect)),
            "cancel {idx}: two cancelling 180° X rotations must paint",
        );
        let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
        assert!(
            approx(info.rect[0], 50.0, 0.05)
                && approx(info.rect[1], 50.0, 0.05)
                && approx(info.rect[2], 120.0, 0.05)
                && approx(info.rect[3], 80.0, 0.05),
            "cancel {idx}: upright rect expected, got {:?}",
            info.rect,
        );
        let card = rt.core().tree.selects_index("card").unwrap();
        assert_eq!(rt.core().top_hit(110.0, 90.0), Some(card), "cancel {idx}: front-facing card must hit");
        let [lx, ly] = rt.core().to_local(card, 110.0, 90.0);
        assert!(approx(lx, 60.0, 1e-2) && approx(ly, 40.0, 1e-2), "cancel {idx}: to_local ({lx}, {ly})");
        let lbl = rt.core().tree.selects_index("card/label").unwrap();
        assert!(!rt.core().is_text_hidden(lbl), "cancel {idx}: front-facing text must not be hidden");
    }
}

#[test]
fn rotate_x_springs_and_live_rotate_x_updates_without_commit_and_restores_on_unbind() {
    // 1. Static rotate_x + rotate_x_motion + Reduce Motion snap.
    let mut rt_tween = Runtime::new(
        0.0_f32,
        |&angle, _: &mut Cx<f32>| {
            el().size(300.0, 200.0).child(
                el().key("card")
                    .absolute(50.0, 50.0)
                    .size(120.0, 80.0)
                    .fill(RED)
                    .rotate_x(angle)
                    .rotate_x_motion(Curve::tween(0.2, Easing::LINEAR)),
            )
        },
        (300.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_tween.frame(0.0);
    assert_eq!(rt_tween.presented_pose("card").unwrap().rotate_x(), 0.0);

    rt_tween.update(|a, _| { *a = 0.6; });
    rt_tween.frame(0.0);
    assert!(rt_tween.frame(0.1), "mid-tween frame must still animate");
    let mid = rt_tween.presented_pose("card").unwrap();
    assert!(mid.moving(), "moving() must be true while rotate_x animates");
    assert!(approx(mid.rotate_x(), 0.3, 0.05), "expected ~0.3 mid-tween, got {}", mid.rotate_x());

    for _ in 0..20 {
        rt_tween.frame(1.0 / 60.0);
    }
    let end = rt_tween.presented_pose("card").unwrap();
    assert!(!end.moving(), "moving() must clear once rotate_x settles");
    assert!(approx(end.rotate_x(), 0.6, 1e-4), "expected 0.6 settled, got {}", end.rotate_x());

    rt_tween.set_system_reduced_motion(true);
    rt_tween.frame(0.0);
    rt_tween.update(|a, _| { *a = -0.4; });
    rt_tween.frame(1.0 / 120.0);
    assert!(approx(rt_tween.presented_pose("card").unwrap().rotate_x(), -0.4, 1e-4), "reduced motion must snap rotate_x");

    // 2. Live<f32> Property::RotateX: direct + smoothed, 0 commits, 0 view rebuilds, unbind restore.
    struct State {
        angle: Live<f32>,
        bound: bool,
        static_rx: f32,
        views: AtomicUsize,
    }
    let mut rt = Runtime::new(
        State {
            angle: Live::new(0.0),
            bound: true,
            static_rx: 0.25,
            views: AtomicUsize::new(0),
        },
        |s, _: &mut Cx<State>| {
            s.views.fetch_add(1, Ordering::Relaxed);
            let mut card = el()
                .key("card")
                .absolute(100.0, 50.0)
                .size(200.0, 100.0)
                .fill(RED)
                .rotate_x(s.static_rx)
                .perspective(1000.0)
                .hit();
            if s.bound {
                card = card.live_rotate_x(&s.angle);
            }
            el().size(400.0, 300.0)
                .child(card)
                .child(
                    el().key("smooth")
                        .absolute(100.0, 180.0)
                        .size(120.0, 60.0)
                        .fill(BLUE)
                        .live_rotate_x(s.angle.smooth(Spring::new(0.25, 0.0))),
                )
        },
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let commits_before = rt.stats.commits;
    let views_before = rt.state.views.load(Ordering::Relaxed);
    assert_eq!(rt.presented_pose("card").unwrap().rotate_x(), 0.0);

    assert!(!rt.state.angle.set(f32::NAN));
    assert!(rt.state.angle.set(FRAC_PI_6));
    rt.frame(0.05);
    assert_eq!(rt.stats.commits, commits_before, "live_rotate_x must cause 0 commits");
    assert_eq!(rt.state.views.load(Ordering::Relaxed), views_before, "live_rotate_x must cause 0 view rebuilds");
    assert!(approx(rt.presented_pose("card").unwrap().rotate_x(), FRAC_PI_6, 1e-5));

    // Hit testing reflects live_rotate_x foreshortening immediately.
    let card_idx = rt.core().tree.selects_index("card").unwrap();
    let live_br = project_x(100.0, 50.0, FRAC_PI_6, 1000.0, [200.0, 100.0]);
    assert_eq!(rt.core().top_hit(live_br[0] - 1.0, live_br[1] - 2.0), Some(card_idx));

    let smooth_mid = rt.presented_pose("smooth").unwrap().rotate_x();
    assert!(smooth_mid > 0.0 && smooth_mid < FRAC_PI_6, "smoothed live_rotate_x mid-spring: {smooth_mid}");

    // Unrelated view rebuild preserves live_rotate_x.
    rt.invalidate();
    rt.frame(0.0);
    assert!(approx(rt.presented_pose("card").unwrap().rotate_x(), FRAC_PI_6, 1e-5));

    // Under reduced motion, smoothed live_rotate_x lands at once.
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    assert!(rt.state.angle.set(-0.2));
    rt.frame(1.0 / 120.0);
    assert!(approx(rt.presented_pose("smooth").unwrap().rotate_x(), -0.2, 1e-3));

    // Unbinding restores static rotate_x (and 0.0 when cleared).
    rt.update(|s, tx| { s.bound = false; tx.settle(); });
    rt.frame(0.0);
    assert!(approx(rt.presented_pose("card").unwrap().rotate_x(), 0.25, 1e-5));
    rt.update(|s, tx| { s.static_rx = 0.0; tx.settle(); });
    rt.frame(0.0);
    assert_eq!(rt.presented_pose("card").unwrap().rotate_x(), 0.0);
}

#[test]
fn paint_keep_and_same_visual_track_3d_transforms_without_mismatch() {
    let a = el().fill(RED).rotate_x(0.3);
    let b = el().fill(RED).rotate_x(0.4);
    let c = el().fill(RED).rotate_x(0.3).rotate_x_motion(Curve::tween(0.1, Easing::LINEAR));
    let d1 = el().fill(RED).rotate_3d(1.0, 0.0, 0.0, 0.3);
    let d2 = el().fill(RED).rotate_3d(4.0, 0.0, 0.0, 0.3);
    let d3 = el().fill(RED).rotate_3d(0.0, 1.0, 0.0, 0.3);
    let m1 = el().fill(RED).transform_4x4(col_major_rotate_x(0.3));
    let m2 = el().fill(RED).transform_4x4(col_major_rotate_x(0.5));
    assert!(!same_visual(&a.vis, &b.vis));
    assert!(!same_visual(&a.vis, &c.vis));
    assert!(same_visual(&d1.vis, &d2.vis), "parallel axes normalize identically");
    assert!(!same_visual(&d1.vis, &d3.vis));
    assert!(!same_visual(&m1.vis, &m2.vis));

    #[derive(Clone, Copy)]
    enum Step {
        Flat,
        Rx(f32),
        R3d(f32, f32, f32, f32),
        M4([f32; 16]),
    }

    let mut rt = Runtime::new(
        Step::Flat,
        |&step, _: &mut Cx<Step>| {
            let mut card = el()
                .key("card")
                .absolute(50.0, 50.0)
                .size(80.0, 60.0)
                .fill(RED)
                .hit()
                .child(el().key("dot").absolute(10.0, 10.0).size(12.0, 12.0).fill(BLUE).hit());
            card = match step {
                Step::Flat => card,
                Step::Rx(a) => card.rotate_x(a),
                Step::R3d(x, y, z, a) => card.rotate_3d(x, y, z, a),
                Step::M4(m) => card.transform_4x4(m),
            };
            el().size(200.0, 200.0)
                .child(el().key("static").absolute(0.0, 0.0).size(20.0, 20.0).fill(BLUE))
                .child(card)
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    for (idx, next) in [
        Step::Rx(0.4),
        Step::Rx(FRAC_PI_2),
        Step::R3d(1.0, 1.0, 0.0, 0.35),
        Step::M4(col_major_perspective_rotate_y(0.3, 700.0)),
        Step::M4([0.0; 16]),
        Step::Flat,
    ]
    .into_iter()
    .enumerate()
    {
        rt.update(|s, tx| { *s = next; tx.instant(); });
        rt.frame((idx + 1) as f64 * 0.016);
        assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "step {idx}: zero PaintKeep mismatches");
    }
}

fn project_x_eye(
    u: f32,
    v: f32,
    rx: f32,
    d: f32,
    pivot: [f32; 2],
    eye_rel: [f32; 2],
) -> [f32; 2] {
    let (sx, cx) = f64::from(rx).sin_cos();
    let z = f64::from(v) * sx;
    let d = f64::from(d);
    let w = 1.0 - z / d;
    let x = f64::from(u) - (f64::from(eye_rel[0]) / d) * z;
    let y = f64::from(v) * cx - (f64::from(eye_rel[1]) / d) * z;
    [(f64::from(pivot[0]) + x / w) as f32, (f64::from(pivot[1]) + y / w) as f32]
}

#[test]
fn perspective_origin_matches_css_flap_projection_across_animation_and_hidpi() {
    struct State {
        angle: Live<f32>,
        persp_origin: Option<[f32; 2]>,
        reverse_order: bool,
    }
    let build_rt = |persp_origin: Option<[f32; 2]>, reverse_order: bool, scale: f32| {
        let mut rt = Runtime::new(
            State { angle: Live::new(-20f32.to_radians()), persp_origin, reverse_order },
            |s, _: &mut Cx<State>| {
                let mut flap = el()
                    .key("flap")
                    .absolute(100.0, 100.0)
                    .size(100.0, 100.0)
                    .fill(RED)
                    .perspective(300.0)
                    .live_rotate_x(&s.angle)
                    .hit();
                if s.reverse_order {
                    if let Some([px, py]) = s.persp_origin {
                        flap = flap.perspective_origin(px, py);
                    }
                    flap = flap.origin(0.5, 1.0);
                } else {
                    flap = flap.origin(0.5, 1.0);
                    if let Some([px, py]) = s.persp_origin {
                        flap = flap.perspective_origin(px, py);
                    }
                }
                el().size(400.0, 400.0).child(flap)
            },
            (400.0, 400.0),
            Env::new(false, scale),
        );
        rt.frame(0.0);
        rt
    };

    let mut rt_css = build_rt(Some([0.5, 0.5]), false, 1.0);
    let rt_rev = build_rt(Some([0.5, 0.5]), true, 1.0);
    let rt_hidpi = build_rt(Some([0.5, 0.5]), false, 2.0);
    let mut rt_default = build_rt(None, false, 1.0);

    // Builder order (origin then perspective_origin vs reversed) produces identical homography.
    let h_css = rt_css.instances.iter().find_map(|q| q.layer_transform()).expect("css layer");
    let h_rev = rt_rev.instances.iter().find_map(|q| q.layer_transform()).expect("rev layer");
    assert_eq!(h_css, h_rev, "origin/perspective_origin builder order must not matter");

    // 2x HiDPI preserves logical projected rect identically.
    let r1 = rt_css.elements().into_iter().find(|e| e.key.as_deref() == Some("flap")).unwrap().rect;
    let r2 = rt_hidpi.elements().into_iter().find(|e| e.key.as_deref() == Some("flap")).unwrap().rect;
    for k in 0..4 {
        assert!(approx(r1[k], r2[k], 0.05), "HiDPI rect[{k}]: {r1:?} vs {r2:?}");
    }

    // Check every angle of the animation: hinge at y = 200 stays fixed, top edge matches CSS.
    let flap_css = rt_css.core().tree.selects_index("flap").unwrap();
    let flap_def = rt_default.core().tree.selects_index("flap").unwrap();
    for deg in [-10.0_f32, -20.0, -40.0] {
        let rad = deg.to_radians();
        rt_css.state.angle.set(rad);
        rt_css.frame(0.016);
        rt_default.state.angle.set(rad);
        rt_default.frame(0.016);

        let Some(LayerTransform::Perspective(hom)) =
            rt_css.instances.iter().find_map(|q| q.layer_transform())
        else {
            panic!("expected perspective layer at {deg} deg");
        };
        let bl = project_homography(hom, [100.0, 200.0]);
        let br = project_homography(hom, [200.0, 200.0]);
        let tl = project_homography(hom, [100.0, 100.0]);
        let tr = project_homography(hom, [200.0, 100.0]);
        assert!(approx(bl[0], 100.0, 0.02) && approx(bl[1], 200.0, 0.02), "bl hinge at {deg}: {bl:?}");
        assert!(approx(br[0], 200.0, 0.02) && approx(br[1], 200.0, 0.02), "br hinge at {deg}: {br:?}");

        let exp_tl = project_x_eye(-50.0, -100.0, rad, 300.0, [150.0, 200.0], [0.0, -50.0]);
        let exp_tr = project_x_eye(50.0, -100.0, rad, 300.0, [150.0, 200.0], [0.0, -50.0]);
        assert!(approx(tl[0], exp_tl[0], 0.02) && approx(tl[1], exp_tl[1], 0.02), "tl at {deg}: {tl:?} vs {exp_tl:?}");
        assert!(approx(tr[0], exp_tr[0], 0.02) && approx(tr[1], exp_tr[1], 0.02), "tr at {deg}: {tr:?} vs {exp_tr:?}");

        // Hit testing and to_local follow the CSS-projected trapezoid.
        assert_eq!(rt_css.core().top_hit(tl[0] + 2.0, tl[1] + 2.0), Some(flap_css), "inside tl at {deg}");
        assert_eq!(rt_css.core().top_hit(150.0, tl[1] - 2.0), None, "above CSS top edge at {deg}");
        let [lx, ly] = rt_css.core().to_local(flap_css, tl[0], tl[1]);
        assert!(approx(lx, 0.0, 0.05) && approx(ly, 0.0, 0.05), "to_local tl at {deg}: ({lx}, {ly})");

        if (deg + 20.0).abs() < 1e-3 {
            // Issue #12155 table at -20 deg: CSS top width ~112.9 pt, height above hinge ~99.6 pt;
            // unset perspective_origin follows origin (hinge), giving ~106.1 pt height above hinge.
            assert!(approx(tr[0] - tl[0], 112.87, 0.1), "top width: {}", tr[0] - tl[0]);
            assert!(approx(200.0 - tl[1], 99.63, 0.1), "CSS top height above hinge: {}", 200.0 - tl[1]);
            let def_rect = rt_default.elements().into_iter().find(|e| e.key.as_deref() == Some("flap")).unwrap().rect;
            assert!(approx(200.0 - def_rect[1], 106.06, 0.1), "default unset must still follow origin: {def_rect:?}");
            // y = 97.0 is above CSS top edge (~100.37) -> misses with perspective_origin(0.5, 0.5),
            // but inside the eye-at-hinge default projection (~93.94) -> hits when unset.
            assert_eq!(rt_css.core().top_hit(150.0, 97.0), None);
            assert_eq!(rt_default.core().top_hit(150.0, 97.0), Some(flap_def));
        }
    }
}

#[test]
fn perspective_origin_invalid_reset_zero_layer_paint_keep_and_culling() {
    for (x, y) in [(f32::NAN, 0.5), (0.5, f32::INFINITY), (f32::NEG_INFINITY, 0.0)] {
        let e = el().perspective_origin(x, y);
        assert!(e.vis.cold.is_empty(), "non-finite perspective_origin({x},{y}) must stay cold-empty");
        assert_eq!(e.vis.perspective_origin(), None);
    }
    let set = el().perspective_origin(0.5, 0.5);
    assert_eq!(set.vis.perspective_origin(), Some([0.5, 0.5]));
    assert_eq!(set.perspective_origin(f32::NAN, 0.5).vis.perspective_origin(), None);

    // -0.0 canonicalizes to 0.0; same_visual distinguishes unset vs explicit values.
    let neg0 = el().origin(0.5, 1.0).perspective_origin(-0.0, 0.5).rotate_x(-0.3);
    let pos0 = el().origin(0.5, 1.0).perspective_origin(0.0, 0.5).rotate_x(-0.3);
    let unset = el().origin(0.5, 1.0).rotate_x(-0.3);
    let other = el().origin(0.5, 1.0).perspective_origin(0.5, 0.5).rotate_x(-0.3);
    assert!(same_visual(&neg0.vis, &pos0.vis));
    assert!(!same_visual(&other.vis, &unset.vis));
    assert!(!same_visual(&other.vis, &pos0.vis));

    // Unrotated element with perspective_origin emits zero isolated layers.
    let mut rt_flat = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("flat").absolute(20.0, 20.0).size(80.0, 80.0).fill(RED)
                    .origin(0.5, 1.0).perspective(300.0).perspective_origin(0.5, 0.5),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_flat.frame(0.0);
    assert!(rt_flat.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)));

    // PaintKeep parity when toggling perspective_origin.
    let mut rt_keep = Runtime::new(
        None::<[f32; 2]>,
        |po, _: &mut Cx<Option<[f32; 2]>>| {
            let mut card = el().key("card").absolute(50.0, 50.0).size(100.0, 100.0).fill(RED)
                .origin(0.5, 1.0).perspective(300.0).rotate_x(-20f32.to_radians()).hit();
            if let Some([x, y]) = *po {
                card = card.perspective_origin(x, y);
            }
            el().size(250.0, 250.0)
                .child(el().key("static").absolute(0.0, 0.0).size(20.0, 20.0).fill(BLUE))
                .child(card)
        },
        (250.0, 250.0),
        Env::new(false, 1.0),
    );
    rt_keep.frame(0.0);
    for (idx, next) in [Some([0.5, 0.5]), Some([0.0, 0.25]), None].into_iter().enumerate() {
        rt_keep.update(|s, tx| { *s = next; tx.instant(); });
        rt_keep.frame((idx + 1) as f64 * 0.016);
        assert_eq!(rt_keep.core().paint.keep_check_mismatches(), 0, "keep step {idx}");
    }

    // Perspective-camera backface culling & text visibility: on a 100 pt flap with origin(0.5, 1.0),
    // perspective(300.0), and perspective_origin(0.5, 0.5), eye is at (0, -50, 300) relative to
    // hinge, so -85 deg (past -atan(300/50) ≈ -80.54 deg) faces away from the eye and culls,
    // whereas +85 deg stays front-facing and unset perspective_origin at -85 deg stays front-facing.
    let check_culled = |deg: f32, po: Option<[f32; 2]>| {
        let mut rt = Runtime::new(
            (deg, po),
            |&(deg, po), _: &mut Cx<(f32, Option<[f32; 2]>)>| {
                let mut flap = el().key("flap").absolute(100.0, 100.0).size(100.0, 100.0).fill(RED)
                    .origin(0.5, 1.0).perspective(300.0).rotate_x(deg.to_radians()).hit()
                    .child(text("hi").key("label"));
                if let Some([x, y]) = po {
                    flap = flap.perspective_origin(x, y);
                }
                el().size(400.0, 400.0).child(flap)
            },
            (400.0, 400.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let has_layer = rt.instances.iter().any(|q| q.is_perspective_layer());
        let label = rt.core().tree.selects_index("label").unwrap();
        let text_hidden = rt.core().is_text_hidden(label);
        (has_layer, text_hidden)
    };
    assert_eq!(check_culled(-85.0, Some([0.5, 0.5])), (false, true), "-85 deg with centre eye must cull");
    assert_eq!(check_culled(85.0, Some([0.5, 0.5])), (true, false), "+85 deg with centre eye stays visible");
    assert_eq!(check_culled(-85.0, None), (true, false), "-85 deg with unset eye (at hinge) stays visible");
}