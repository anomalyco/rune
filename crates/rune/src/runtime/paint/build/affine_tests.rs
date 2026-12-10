//! Deterministic unit tests for 2D affine subtree transforms (`El::scale_xy`, `El::skew_xy`,
//! `El::transform_matrix`), CSS composition order, exact inverse-matrix hit-testing, singular
//! matrix safety, bounding-box projection, `Instance::affine` placement/hashing, `CpuPainter`
//! `NeedsGpu::TurnedLayer` fallback, `WebImageDraw::transform`, `PaintKeep` parity, and WGSL
//! Naga validation.
use std::collections::hash_map::DefaultHasher;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};
use std::hash::Hasher;

use crate::render::cpu_boot::{self, NeedsGpu, Scene, Target};
use crate::render::{
    Instance, KIND_LAYER, LAYER_AFFINE_PARAM, LayerSpec, LayerTransform, NO_CLIP, affine_bounds,
    invert_affine_2x3, unturn_point_2x3,
};
use crate::runtime::commit::memo_reuse::same_visual;
use crate::{Color, Cx, El, Env, Runtime, Tx, el};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 192, "El must remain strictly 192 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
    assert_eq!(std::mem::size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
}

#[test]
fn identity_and_non_finite_inputs_avoid_cold_allocation_and_reset_cleanly() {
    for (sx, sy) in [
        (1.0, 1.0),
        (f32::NAN, 1.0),
        (1.0, f32::INFINITY),
        (f32::NEG_INFINITY, f32::NAN),
    ] {
        assert!(el().scale_xy(sx, sy).vis.cold.is_empty(), "scale_xy({sx}, {sy}) stays cold-empty");
    }
    for (ax, ay) in [
        (0.0, 0.0),
        (-0.0, 0.0),
        (f32::NAN, 0.0),
        (FRAC_PI_2, -FRAC_PI_2),
        (2.0, f32::INFINITY),
    ] {
        assert!(el().skew_xy(ax, ay).vis.cold.is_empty(), "skew_xy({ax}, {ay}) stays cold-empty");
    }
    for bad in [
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        [f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0],
        [1.0, f32::INFINITY, 0.0, 1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, 1.0, f32::NEG_INFINITY, 0.0],
    ] {
        assert!(el().transform_matrix(bad).vis.cold.is_empty(), "transform_matrix({bad:?}) stays cold-empty");
    }

    let reset = el()
        .scale_xy(2.0, 0.5)
        .skew_xy(0.2, -0.1)
        .transform_matrix([1.0, 0.2, 0.0, 1.0, 4.0, -2.0])
        .scale_xy(1.0, 1.0)
        .skew_xy(0.0, 0.0)
        .transform_matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    assert!(!reset.vis.has_affine(), "resetting all components clears cold affine storage");
}

#[test]
fn uniform_positive_scale_xy_uses_crisp_scale_path_without_layer() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("box")
                    .absolute(50.0, 50.0)
                    .size(40.0, 20.0)
                    .fill(RED)
                    .scale_xy(2.0, 2.0)
                    .hit(),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.instances.iter().all(|q| q.params[1] != KIND_LAYER),
        "uniform positive scale_xy(2, 2) must not allocate an isolated layer",
    );
    // Centered at (70, 60), scaled 2x -> [30, 40, 80, 40]
    let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("box")).unwrap();
    assert!(approx(info.rect[0], 30.0, 0.01) && approx(info.rect[1], 40.0, 0.01), "{:?}", info.rect);
    assert!(approx(info.rect[2], 80.0, 0.01) && approx(info.rect[3], 40.0, 0.01), "{:?}", info.rect);
    assert!(rt.core().top_hit(35.0, 45.0).is_some());
    assert!(rt.core().top_hit(25.0, 45.0).is_none());
}

#[test]
fn non_uniform_scale_xy_emits_affine_layer_bounds_and_exact_hit_testing() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(300.0, 200.0).child(
                el().key("card")
                    .absolute(100.0, 60.0)
                    .size(40.0, 40.0)
                    .fill(RED)
                    .scale_xy(2.0, 0.5)
                    .hit(),
            )
        },
        (300.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let layer = rt.instances.iter().find(|q| q.is_affine_layer()).expect("affine layer emitted");
    assert_eq!(layer.params[3], LAYER_AFFINE_PARAM);
    assert!(approx(layer.border[0], 2.0, 1e-5) && approx(layer.border[3], 0.5, 1e-5));

    // Centre is (120, 80). Scaled (2.0, 0.5) -> x in [80, 160], y in [70, 90].
    let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
    assert!(approx(info.rect[0], 80.0, 0.01) && approx(info.rect[1], 70.0, 0.01), "{:?}", info.rect);
    assert!(approx(info.rect[2], 80.0, 0.01) && approx(info.rect[3], 20.0, 0.01), "{:?}", info.rect);

    let card = rt.core().tree.selects_index("card").unwrap();
    assert_eq!(rt.core().top_hit(82.0, 80.0), Some(card));
    assert_eq!(rt.core().top_hit(158.0, 80.0), Some(card));
    assert_eq!(rt.core().top_hit(78.0, 80.0), None);
    assert_eq!(rt.core().top_hit(120.0, 65.0), None);
    assert_eq!(rt.core().top_hit(120.0, 95.0), None);

    // Local coordinates map back to [0..40, 0..40].
    let [lx, ly] = rt.core().to_local(card, 80.0, 70.0);
    assert!(approx(lx, 0.0, 1e-3) && approx(ly, 0.0, 1e-3), "got ({lx}, {ly})");
    let [lx, ly] = rt.core().to_local(card, 160.0, 90.0);
    assert!(approx(lx, 40.0, 1e-3) && approx(ly, 40.0, 1e-3), "got ({lx}, {ly})");
}

#[test]
fn negative_scale_xy_mirrors_hit_testing_and_local_coordinates() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("flip")
                    .absolute(40.0, 40.0)
                    .size(60.0, 40.0)
                    .fill(RED)
                    .scale_xy(-1.0, 1.0)
                    .hit()
                    .child(el().key("left_child").absolute(0.0, 0.0).size(15.0, 40.0).fill(BLUE).hit()),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.instances.iter().any(Instance::is_affine_layer));

    let flip = rt.core().tree.selects_index("flip").unwrap();
    let left_child = rt.core().tree.selects_index("flip/left_child").unwrap();
    // Flipping [40..100] around x=70 sends left_child [40..55] to screen [85..100].
    assert_eq!(rt.core().top_hit(92.0, 60.0), Some(left_child));
    assert_eq!(rt.core().top_hit(45.0, 60.0), Some(flip));
    let [lx, _] = rt.core().to_local(flip, 95.0, 60.0);
    assert!(approx(lx, 5.0, 1e-3), "mirrored local x expected 5.0, got {lx}");
}

#[test]
fn skew_xy_hit_testing_follows_parallelogram_corners() {
    // tan(atan(1.0)) = 1.0: (x, y) -> (x + (y - py), y) about centre (100, 100).
    let mut rt = Runtime::new(
        1.0_f32.atan(),
        |&angle, _: &mut Cx<f32>| {
            el().size(300.0, 200.0).child(
                el().key("skew")
                    .absolute(80.0, 80.0)
                    .size(40.0, 40.0)
                    .fill(RED)
                    .skew_xy(angle, 0.0)
                    .hit(),
            )
        },
        (300.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let node = rt.core().tree.selects_index("skew").unwrap();
    // Top edge (y=80, dy=-20) shifts left by 20 -> x in [60, 100].
    // Bottom edge (y=120, dy=+20) shifts right by 20 -> x in [100, 140].
    let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("skew")).unwrap();
    assert!(approx(info.rect[0], 60.0, 0.01) && approx(info.rect[2], 80.0, 0.01), "{:?}", info.rect);

    assert_eq!(rt.core().top_hit(65.0, 82.0), Some(node), "top-left shifted corner hits");
    assert_eq!(rt.core().top_hit(115.0, 82.0), None, "former upright top-right corner misses");
    assert_eq!(rt.core().top_hit(135.0, 118.0), Some(node), "bottom-right shifted corner hits");
    assert_eq!(rt.core().top_hit(85.0, 118.0), None, "former upright bottom-left corner misses");
    assert_eq!(rt.core().top_hit(100.0, 100.0), Some(node), "centre stays fixed");
}

#[test]
fn css_composition_order_and_matrix_column_major_semantics() {
    // origin (0, 0) at (100, 50) at scale factor 2.0 (HiDPI).
    // CSS order: rotate(PI/2) * skew(atan(0.5), 0) * scale(2, 3) * matrix(1, 0, 0, 1, 10, 5)
    // Apply to local (x, y) = (4, 2) relative to origin:
    //   1. matrix: (14, 7)
    //   2. scale(2, 3): (28, 21)
    //   3. skew(atan(0.5), 0): (28 + 0.5*21, 21) = (38.5, 21)
    //   4. rotate(PI/2) clockwise: (-21, 38.5)
    //   5. + origin (100, 50) -> window point (79.0, 88.5)
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(300.0, 300.0).child(
                el().key("comp")
                    .absolute(100.0, 50.0)
                    .size(20.0, 20.0)
                    .origin(0.0, 0.0)
                    .fill(RED)
                    .rotate(FRAC_PI_2)
                    .skew_xy(0.5_f32.atan(), 0.0)
                    .scale_xy(2.0, 3.0)
                    .transform_matrix([1.0, 0.0, 0.0, 1.0, 10.0, 5.0])
                    .hit(),
            )
        },
        (300.0, 300.0),
        Env::new(false, 2.0),
    );
    rt.frame(0.0);
    let idx = rt.core().tree.selects_index("comp").unwrap();
    assert_eq!(rt.core().top_hit(79.0, 88.5), Some(idx));
    let [lx, ly] = rt.core().to_local(idx, 79.0, 88.5);
    assert!(approx(lx, 4.0, 1e-2) && approx(ly, 2.0, 1e-2), "expected (4, 2), got ({lx}, {ly})");
}

#[test]
fn nested_affine_subtrees_compose_exact_hit_testing() {
    // Parent at (50, 50) size (100, 100), origin (0, 0), scale_xy(2.0, 1.0).
    // Child at parent-local (10, 20) -> upright (60, 70), size (20, 20), origin (0, 0), skew_xy(atan(1), 0).
    // Child local point (5, 10):
    //   After child skew around (60, 70): (60 + 5 + 10, 70 + 10) = (75, 80).
    //   After parent scale_xy(2, 1) around (50, 50): (50 + 2*(75 - 50), 80) = (100, 80).
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(400.0, 300.0).child(
                el().key("outer")
                    .absolute(50.0, 50.0)
                    .size(100.0, 100.0)
                    .origin(0.0, 0.0)
                    .scale_xy(2.0, 1.0)
                    .fill(BLUE)
                    .child(
                        el().key("inner")
                            .absolute(10.0, 20.0)
                            .size(20.0, 20.0)
                            .origin(0.0, 0.0)
                            .skew_xy(1.0_f32.atan(), 0.0)
                            .fill(RED)
                            .hit(),
                    ),
            )
        },
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let inner = rt.core().tree.selects_index("outer/inner").unwrap();
    assert_eq!(rt.core().top_hit(100.0, 80.0), Some(inner));
    let [lx, ly] = rt.core().to_local(inner, 100.0, 80.0);
    assert!(approx(lx, 5.0, 1e-2) && approx(ly, 10.0, 1e-2), "expected (5, 10), got ({lx}, {ly})");
    // Unskewed position (50 + 2*15 = 80, 80) misses because child skewed bottom right.
    assert_eq!(rt.core().top_hit(72.0, 88.0), None);
}

#[test]
fn singular_and_near_singular_matrices_return_no_hit_empty_bounds_and_no_nan() {
    let cases: &[(&str, fn(El) -> El)] = &[
        ("scale_zero_x", |e| e.scale_xy(0.0, 2.0)),
        ("scale_zero_both", |e| e.scale_xy(0.0, 0.0)),
        ("skew_45_45", |e| e.skew_xy(FRAC_PI_4, FRAC_PI_4)),
        ("matrix_zero", |e| e.transform_matrix([0.0; 6])),
        ("matrix_rank1", |e| e.transform_matrix([1.0, 2.0, 2.0, 4.0, 5.0, -3.0])),
        ("matrix_near_singular", |e| e.transform_matrix([1.0, 1.0, 1.0, 1.0 + 1e-13, 0.0, 0.0])),
    ];
    for &(label, apply) in cases {
        let mut rt = Runtime::new(
            apply,
            |&apply, _: &mut Cx<fn(El) -> El>| {
                el().size(200.0, 200.0).child(
                    apply(
                        el().key("s")
                            .absolute(40.0, 40.0)
                            .size(60.0, 60.0)
                            .fill(RED)
                            .hit(),
                    )
                    .child(el().key("kid").absolute(10.0, 10.0).size(20.0, 20.0).fill(BLUE).hit()),
                )
            },
            (200.0, 200.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let s_idx = rt.core().tree.selects_index("s").unwrap();
        let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("s")).unwrap();
        assert!(info.rect.iter().all(|v| v.is_finite()), "{label}: non-finite drawn {:?}", info.rect);
        assert_eq!(info.rect[2], 0.0, "{label}: width must collapse to 0");
        assert_eq!(info.rect[3], 0.0, "{label}: height must collapse to 0");
        for &(x, y) in &[(70.0, 70.0), (40.0, 40.0), (100.0, 100.0), (0.0, 0.0)] {
            assert_eq!(rt.core().top_hit(x, y), None, "{label}: singular node must never hit at ({x},{y})");
            assert!(!rt.core().node_contains(s_idx, x, y), "{label}: node_contains must be false");
            let loc = rt.core().to_local(s_idx, x, y);
            assert!(loc[0].is_finite() && loc[1].is_finite(), "{label}: to_local produced {loc:?}");
        }
        assert!(
            rt.instances.iter().all(|q| !q.is_affine_layer()),
            "{label}: singular subtree should not emit an affine layer marker",
        );
    }

    assert!(invert_affine_2x3([1.0, 2.0, 2.0, 4.0, 0.0, 0.0]).is_none());
    assert!(invert_affine_2x3([f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]).is_none());
    assert!(unturn_point_2x3([0.0; 6], [10.0, 20.0]).is_none());
    assert!(unturn_point_2x3([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], [f32::NAN, 0.0]).is_none());
}

#[test]
fn spatial_hit_grid_handles_affine_transformed_targets() {
    // Exceed GRID_THRESHOLD (64) so SpatialGrid indexes affine-transformed hit rects.
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            let mut root = el().size(400.0, 400.0);
            for i in 0..70 {
                root = root.child(
                    el().absolute((i % 10) as f32 * 5.0, (i / 10) as f32 * 5.0)
                        .size(4.0, 4.0)
                        .hit(),
                );
            }
            root.child(
                el().key("big")
                    .absolute(150.0, 150.0)
                    .size(40.0, 40.0)
                    .fill(RED)
                    .scale_xy(3.0, 0.5)
                    .hit(),
            )
        },
        (400.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let big = rt.core().tree.selects_index("big").unwrap();
    // Centre (170, 170), scale_xy(3, 0.5) -> x in [110, 230], y in [160, 180].
    assert_eq!(rt.core().top_hit(115.0, 170.0), Some(big));
    assert_eq!(rt.core().top_hit(225.0, 170.0), Some(big));
    assert_eq!(rt.core().top_hit(170.0, 152.0), None);
}

#[test]
fn instance_affine_bounds_translate_and_hash_relative_are_exact() {
    let mat = [2.0, 0.5, -0.25, 1.5, 10.0, -4.0];
    let mut inst = Instance::begin_layer([20.0, 30.0, 40.0, 20.0], NO_CLIP, LayerSpec::default()).affine(mat);
    assert!(inst.is_affine_layer());
    assert_eq!(inst.layer_transform(), Some(LayerTransform::Affine(mat)));

    // quad_bounds inflates by GROW_FLAT (1.0) then projects all 4 corners.
    let expected = affine_bounds([19.0, 29.0, 61.0, 51.0], mat);
    let got = inst.quad_bounds().expect("layer quad_bounds");
    for k in 0..4 {
        assert!(approx(got[k], expected[k], 1e-4), "edge {k}: got {got:?} vs {expected:?}");
    }

    let hash_at = |i: &Instance, origin: [f32; 2]| {
        let mut h = DefaultHasher::new();
        i.hash_relative(origin, &mut h);
        h.finish()
    };
    let h0 = hash_at(&inst, [20.0, 30.0]);
    let (dx, dy) = (17.5, -9.25);
    inst.translate_geometry(dx, dy);
    let shifted_bounds = inst.quad_bounds().unwrap();
    assert!(approx(shifted_bounds[0], expected[0] + dx, 1e-3));
    assert!(approx(shifted_bounds[1], expected[1] + dy, 1e-3));
    assert!(approx(shifted_bounds[2], expected[2] + dx, 1e-3));
    assert!(approx(shifted_bounds[3], expected[3] + dy, 1e-3));
    assert_eq!(h0, hash_at(&inst, [20.0 + dx, 30.0 + dy]), "hash_relative must be shift-invariant");
}

#[test]
fn cpu_boot_reports_needs_gpu_turned_layer_even_when_b_equals_quarter_turn() {
    // `border[1]` == FRAC_PI_2 would look like a 90° quarter turn if `is_affine_layer()` were ignored.
    let instances = vec![
        Instance::begin_layer([10.0, 10.0, 20.0, 20.0], NO_CLIP, LayerSpec::default())
            .affine([1.0, FRAC_PI_2, 0.0, 1.0, 0.0, 0.0]),
        Instance::end_layer(),
    ];
    let rt = Runtime::new((), |(), _: &mut Cx<()>| el().size(64.0, 64.0), (64.0, 64.0), Env::new(false, 1.0));
    let scene = Scene::new(&instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4]);
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::TurnedLayer));
    let mut px = vec![0u8; 64 * 64 * 4];
    cpu_boot::paint(&scene.degraded(true), &mut Target::new(&mut px, 64, 64), 1)
        .expect("degraded cpu_boot must paint affine layer without error");
}

#[test]
fn paint_keep_and_same_visual_track_affine_updates_without_mismatch() {
    let a = el().fill(RED).scale_xy(2.0, 1.0);
    let b = el().fill(RED).scale_xy(2.0, 1.0);
    let c = el().fill(RED).scale_xy(2.0, 1.5);
    let d = el().fill(RED).skew_xy(0.2, 0.0);
    assert!(same_visual(&a.vis, &b.vis));
    assert!(!same_visual(&a.vis, &c.vis));
    assert!(!same_visual(&a.vis, &d.vis));

    let mut rt = Runtime::new(
        (2.0_f32, 0.5_f32, 0.0_f32),
        |&(sx, sy, skew), _: &mut Cx<(f32, f32, f32)>| {
            el().size(200.0, 200.0)
                .child(el().key("static").absolute(0.0, 0.0).size(20.0, 20.0).fill(BLUE))
                .child(
                    el().key("aff")
                        .absolute(60.0, 60.0)
                        .size(40.0, 40.0)
                        .fill(RED)
                        .scale_xy(sx, sy)
                        .skew_xy(skew, 0.0)
                        .hit()
                        .child(el().key("dot").absolute(5.0, 5.0).size(10.0, 10.0).fill(BLUE).hit()),
                )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    for (i, state) in [
        (2.0, 0.5, 0.0),
        (1.5, 0.75, 0.3),
        (1.5, 0.75, 0.3),
        (2.0, 2.0, 0.0),
        (1.0, 1.0, 0.0),
        (-1.0, 1.0, 0.0),
    ]
    .into_iter()
    .enumerate()
    {
        rt.update(|s, tx| { *s = state; tx.instant(); });
        rt.frame((i + 1) as f64 * 0.016);
        assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "step {i}: zero PaintKeep mismatches");
    }
}

#[test]
fn web_image_emits_affine_css_matrix_and_skips_singular() {
    let mut rt = Runtime::new(
        2.0_f32,
        |&sx, _: &mut Cx<f32>| {
            el().size(200.0, 200.0).child(
                el().absolute(40.0, 40.0)
                    .size(40.0, 20.0)
                    .origin(0.0, 0.0)
                    .scale_xy(sx, 0.5)
                    .web_image("https://example.com/a.png"),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let m = rt.web_images()[0].transform.expect("affine web image emits CSS matrix");
    assert!(approx(m[0], 2.0, 1e-5) && approx(m[3], 0.5, 1e-5), "got {m:?}");

    rt.update(|sx, tx| { *sx = 0.0; tx.instant(); });
    rt.frame(0.016);
    assert!(rt.web_images().is_empty(), "singular affine web image must not emit DOM draw");
}

#[test]
fn affine_layer_wgsl_validates_in_naga() {
    let src = crate::render::layers::affine::source();
    let module = naga::front::wgsl::parse_str(&src).expect("parse affine_layer WGSL");
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    );
    validator.validate(&module).expect("validate affine_layer WGSL");
}

#[test]
fn presence_scale_opacity_subtree_uses_single_affine_layer_with_invariant_inner_instances() {
    use crate::render::{KIND_GLYPH, KIND_LAYER_END};
    use crate::{RendererKind, Spring, SpringPair, TextStyle, Transition, col, text};

    fn page_view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col()
            .key("root")
            .size(320.0, 240.0)
            .child(el().key("bg").absolute(0.0, 0.0).size(320.0, 240.0).fill(BLUE));
        if *open {
            root = root.child(
                col()
                    .key("detail")
                    .absolute(0.0, 0.0)
                    .size(320.0, 240.0)
                    .padding(16.0)
                    .gap(8.0)
                    .fill(RED)
                    .transition(
                        Transition::opacity()
                            .combined(Transition::scale(0.97))
                            .springs(SpringPair::new(Spring::new(0.24, 0.0), Spring::new(0.20, 0.0))),
                    )
                    .child(text("Detail Page").key("title").font(TextStyle::new(16.0, 600.0)).color(Color::WHITE))
                    .child(el().key("btn").size(120.0, 36.0).fill(Color::WHITE).hit()),
            );
        }
        root
    }

    let mut rt = Runtime::new(false, page_view, (320.0, 240.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|open, _| *open = true);

    let mut first_inner: Option<Vec<Instance>> = None;
    let mut observed_frames = 0usize;
    let mut last_scale = 0.0f32;
    let mut last_opacity = 0.0f32;
    for step in 1..=12 {
        rt.frame(1.0 / 60.0);
        let detail = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("detail")).unwrap();
        if detail.opacity <= 0.01 || detail.opacity >= 0.99 || (detail.scale - 1.0).abs() <= 1e-4 {
            continue;
        }
        observed_frames += 1;
        let layer_starts: Vec<usize> = rt
            .instances
            .iter()
            .enumerate()
            .filter_map(|(idx, q)| (q.params[1] == KIND_LAYER).then_some(idx))
            .collect();
        assert_eq!(layer_starts.len(), 1, "step {step}: opacity + presence scale must fold into ONE layer");
        let start = layer_starts[0];
        let end = rt.instances[start + 1..]
            .iter()
            .position(|q| q.params[1] == KIND_LAYER_END)
            .map(|rel| start + 1 + rel)
            .expect("matching layer end");
        let marker = rt.instances[start];
        assert!(marker.is_affine_layer(), "step {step}: presence scale must emit affine layer");
        assert!(approx(marker.border[0], detail.scale, 1e-4), "step {step}: affine sx matches ElementInfo::scale");
        assert!(approx(marker.border[3], detail.scale, 1e-4), "step {step}: affine sy matches ElementInfo::scale");
        assert!(approx(marker.fill[3], detail.opacity, 1e-4), "step {step}: folded opacity matches ElementInfo::opacity");
        assert!(
            rt.instances[start + 1..end].iter().any(|q| q.params[1] == KIND_GLYPH),
            "step {step}: text inside GPU-scaled presence layer stays on crisp glyph atlas",
        );

        let inner = rt.instances[start + 1..end].to_vec();
        if let Some(prev) = &first_inner {
            assert_eq!(
                inner.len(),
                prev.len(),
                "step {step}: inner instance count must stay invariant while opacity/scale animate",
            );
            for (k, (a, b)) in inner.iter().zip(prev.iter()).enumerate() {
                assert_eq!(
                    bytemuck::bytes_of(a),
                    bytemuck::bytes_of(b),
                    "step {step} inst {k}: inner instance bytes must be bit-identical across frames for LayerRenderSig reuse",
                );
            }
            assert!(
                (detail.scale - last_scale).abs() > 1e-4 || (detail.opacity - last_opacity).abs() > 1e-4,
                "step {step}: transition must actually advance between sampled frames",
            );
        } else {
            first_inner = Some(inner);
        }
        last_scale = detail.scale;
        last_opacity = detail.opacity;

        // Exact inverse-matrix hit testing on the scaled button inside the affine layer.
        let btn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("btn")).unwrap();
        assert!(approx(btn.scale, detail.scale, 1e-4), "child ElementInfo::scale reflects hoisted presence scale");
        let cx = btn.rect[0] + btn.rect[2] * 0.5;
        let cy = btn.rect[1] + btn.rect[3] * 0.5;
        assert!(rt.core().top_hit(cx, cy).is_some(), "step {step}: hit inside scaled button");
    }
    assert!(observed_frames >= 4, "must sample multiple animating transition frames, got {observed_frames}");

    // Settle completely: affine layer drops away and inner rects/glyphs sit at the exact same pixels.
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.instances.iter().all(|q| q.params[1] != KIND_LAYER),
        "settled detail page must emit zero isolated layers",
    );
    let inner_ref = first_inner.as_ref().unwrap();
    // Skip the background sibling rect at index 0.
    let settled_detail = &rt.instances[1..];
    assert_eq!(settled_detail.len(), inner_ref.len(), "settled inner instance count matches cached layer");
    for (k, (a, b)) in settled_detail.iter().zip(inner_ref.iter()).enumerate() {
        assert_eq!(
            bytemuck::bytes_of(a),
            bytemuck::bytes_of(b),
            "settled inst {k}: zero pixel jump between GPU-scaled layer and settled resting frame",
        );
    }

    // CPU renderer must stay off GPU affine layers (`NeedsGpu::TurnedLayer` avoidance).
    let mut cpu_rt = Runtime::new(false, page_view, (320.0, 240.0), Env::new(true, 1.0));
    cpu_rt.set_renderer_kind(RendererKind::Cpu);
    cpu_rt.frame(0.0);
    cpu_rt.update(|open, _| *open = true);
    cpu_rt.frame(2.0 / 60.0);
    assert!(
        cpu_rt.instances.iter().all(|q| !q.is_affine_layer()),
        "CPU renderer must not hoist presence scale onto GPU affine layer",
    );
}

#[test]
fn rotate_with_opacity_folds_into_single_layer() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("card")
                    .absolute(40.0, 40.0)
                    .size(80.0, 60.0)
                    .fill(RED)
                    .rotate(0.35)
                    .opacity(0.6)
                    .child(el().size(40.0, 30.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let layers: Vec<&Instance> = rt.instances.iter().filter(|q| q.params[1] == KIND_LAYER).collect();
    assert_eq!(layers.len(), 1, "rotate + opacity must fold into one isolated layer");
    assert!(approx(layers[0].fill[3], 0.6, 1e-4), "folded opacity preserved: {}", layers[0].fill[3]);
    assert!(layers[0].layer_transform().is_some(), "rotation transform preserved");
}

#[test]
fn turned_opacity_does_not_fold_across_rounded_clip_or_backdrop_effects() {
    // 1. Rounded clip: overlapping fills inside a turned + opaque rounded-clip group must keep
    //    their inner rounded-clip isolating layer so the completed group clips once.
    let mut rt_round = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("card")
                    .absolute(40.0, 40.0)
                    .size(80.0, 60.0)
                    .fill(RED)
                    .clip_rounded(12.0)
                    .rotate(0.35)
                    .opacity(0.6)
                    .child(el().size(80.0, 60.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_round.frame(0.0);
    let round_layers: Vec<&Instance> = rt_round.instances.iter().filter(|q| q.params[1] == KIND_LAYER).collect();
    assert_eq!(round_layers.len(), 2, "rounded clip must keep separate inner isolating layer");
    assert!(approx(round_layers[0].fill[3], 1.0, 1e-4), "outer turned layer must stay opaque");
    assert!(approx(round_layers[1].fill[3], 0.6, 1e-4), "inner rounded-clip layer carries opacity");
    assert_ne!(round_layers[1].fade[3], 0, "inner layer carries rounded clip corners");

    // 2. Backdrop blur: backdrop blur already received group opacity inside the turned layer, so
    //    folding opacity onto the outer turned layer would double-multiply alpha (0.5 * 0.5).
    let mut rt_blur = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("glass")
                    .absolute(40.0, 40.0)
                    .size(80.0, 60.0)
                    .fill(RED)
                    .backdrop_blur(8.0)
                    .rotate(0.35)
                    .opacity(0.5)
                    .child(el().size(40.0, 30.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_blur.frame(0.0);
    let blur_layers: Vec<&Instance> = rt_blur.instances.iter().filter(|q| q.params[1] == KIND_LAYER).collect();
    assert_eq!(blur_layers.len(), 2, "backdrop_blur must not fold opacity onto outer turned layer");
    assert!(approx(blur_layers[0].fill[3], 1.0, 1e-4), "outer turned layer must stay opaque to avoid double alpha");
    assert!(approx(blur_layers[1].fill[3], 0.5, 1e-4), "inner opacity layer applies alpha once to children");

    // 3. Backdrop effect with `effect_applies_opacity(true)`: same no-double-alpha invariant.
    let mut rt_fx = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("fx")
                    .absolute(40.0, 40.0)
                    .size(80.0, 60.0)
                    .effect_backdrop(true)
                    .effect_applies_opacity(true)
                    .rotate(0.35)
                    .opacity(0.5)
                    .child(el().size(40.0, 30.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_fx.frame(0.0);
    let fx_layers: Vec<&Instance> = rt_fx.instances.iter().filter(|q| q.params[1] == KIND_LAYER).collect();
    assert_eq!(fx_layers.len(), 2, "backdrop effect applying opacity must not fold onto outer turned layer");
    assert!(approx(fx_layers[0].fill[3], 1.0, 1e-4), "outer turned layer must stay opaque");
    assert!(approx(fx_layers[1].fill[3], 0.5, 1e-4), "inner layer carries opacity once");
}

#[test]
fn presence_scale_excludes_screen_text_native_view_native_surface_and_scopes_hw_bilinear() {
    use crate::{NativeSurface, NativeView, Spring, SpringPair, SurfaceFit, TextStyle, Transition, col, text};

    let make_transition = || {
        Transition::opacity()
            .combined(Transition::scale(0.92))
            .springs(SpringPair::new(Spring::new(0.24, 0.0), Spring::new(0.20, 0.0)))
    };

    // 1. Descendant with `screen_text(true)` must NOT hoist onto GPU affine layer.
    let mut rt_screen = Runtime::new(
        false,
        |open: &bool, _: &mut Cx<bool>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *open {
                root = root.child(
                    col().key("panel").size(200.0, 120.0).fill(RED).transition(make_transition())
                        .child(text("Pinned").font(TextStyle::new(14.0, 500.0)).color(Color::WHITE).screen_text(true)),
                );
            }
            root
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_screen.frame(0.0);
    rt_screen.update(|open, _| *open = true);
    rt_screen.frame(2.0 / 60.0);
    assert!(
        rt_screen.instances.iter().all(|q| !q.is_affine_layer()),
        "subtree with screen_text(true) descendant must not hoist presence scale onto GPU affine layer",
    );

    // 2. Descendant with OS `NativeView` must NOT hoist onto GPU affine layer.
    let nv = NativeView::new();
    let mut rt_nv = Runtime::new(
        (false, nv),
        |(open, nv): &(bool, NativeView), _: &mut Cx<(bool, NativeView)>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *open {
                root = root.child(
                    col().key("panel").size(200.0, 120.0).fill(RED).transition(make_transition())
                        .child(el().key("host").size(80.0, 40.0).native_view(nv)),
                );
            }
            root
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_nv.frame(0.0);
    rt_nv.update(|s, _| s.0 = true);
    rt_nv.frame(2.0 / 60.0);
    assert!(
        rt_nv.instances.iter().all(|q| !q.is_affine_layer()),
        "subtree with NativeView descendant must not hoist presence scale onto GPU affine layer",
    );

    // 3. Descendant with `NativeSurface` must NOT hoist onto GPU affine layer.
    let surf = NativeSurface::new();
    let mut rt_surf = Runtime::new(
        (false, surf),
        |(open, surf): &(bool, NativeSurface), _: &mut Cx<(bool, NativeSurface)>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *open {
                root = root.child(
                    col().key("panel").size(200.0, 120.0).fill(RED).transition(make_transition())
                        .child(el().key("video").size(80.0, 40.0).native_surface(surf, SurfaceFit::Fill)),
                );
            }
            root
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_surf.frame(0.0);
    rt_surf.update(|s, _| s.0 = true);
    rt_surf.frame(2.0 / 60.0);
    assert!(
        rt_surf.instances.iter().all(|q| !q.is_affine_layer()),
        "subtree with NativeSurface descendant must not hoist presence scale onto GPU affine layer",
    );

    // 4. Hardware bilinear flag (`fill[0] == 1.0`) is set ONLY on presence-scale turns, never on
    //    legacy `scale_xy` / `skew_xy` / `transform_matrix` affine layers.
    let mut rt_pres = Runtime::new(
        false,
        |open: &bool, _: &mut Cx<bool>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *open {
                root = root.child(
                    col().key("panel").size(200.0, 120.0).fill(RED).transition(make_transition())
                        .child(el().size(60.0, 30.0).fill(BLUE)),
                );
            }
            root
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_pres.frame(0.0);
    rt_pres.update(|open, _| *open = true);
    rt_pres.frame(2.0 / 60.0);
    let pres_marker = rt_pres.instances.iter().find(|q| q.is_affine_layer()).expect("presence scale affine layer");
    assert_eq!(pres_marker.fill[0], 1.0, "presence-scale affine turn opts into hardware bilinear");

    let mut rt_legacy = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("scaled").size(80.0, 60.0).fill(RED).scale_xy(1.2, 0.8)
                    .child(el().size(40.0, 30.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_legacy.frame(0.0);
    let legacy_marker = rt_legacy.instances.iter().find(|q| q.is_affine_layer()).expect("scale_xy affine layer");
    assert_eq!(legacy_marker.fill[0], 0.0, "legacy scale_xy affine layer stays on exact f32 sampling");
}
