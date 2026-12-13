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
use crate::{Color, Cx, El, Env, Ime, Runtime, TextEdit, TextGeometryLine, TextStyle, Tx, el, text_input};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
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
fn ime_area_follows_affine_transform_matrix_for_text_input_caret_and_preedit() {
    struct State {
        field: TextEdit,
        matrix: Option<[f32; 6]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let input = text_input(&s.field, TextStyle::new(14.0, 400.0))
            .key("field")
            .absolute(10.0, 10.0)
            .size(160.0, 32.0)
            .on_edit(|s: &mut State| &mut s.field);
        let mut wrap = el().key("wrap").absolute(0.0, 0.0).size(200.0, 60.0);
        if let Some(m) = s.matrix {
            wrap = wrap.transform_matrix(m);
        }
        el().size(400.0, 300.0).child(wrap.child(input))
    }

    let shift = [1.0, 0.0, 0.0, 1.0, 80.0, 30.0];
    for scale in [1.0_f32, 2.0] {
        let make_rt = |matrix: Option<[f32; 6]>| {
            let mut field = TextEdit::new("Hello".to_string());
            field.set_selection(2, 2);
            let mut rt = Runtime::new(State { field, matrix }, view, (400.0, 300.0), Env::new(true, scale));
            rt.update(|s, _| s.field.focused = true);
            rt.frame(0.0);
            rt
        };

        let mut base = make_rt(None);
        let mut moved = make_rt(Some(shift));

        // Resting caret IME area translates by (+80, +30) logical points at both 1x and 2x.
        let base_caret = base.ime_area.expect("base resting ime_area");
        let moved_caret = moved.ime_area.expect("transformed resting ime_area");
        let expected_caret = [base_caret[0] + 80.0, base_caret[1] + 30.0, base_caret[2], base_caret[3]];
        for k in 0..4 {
            assert!(
                approx(moved_caret[k], expected_caret[k], 1e-3),
                "resting scale={scale} comp {k}: got {moved_caret:?} vs {expected_caret:?}",
            );
        }

        // Active IME preedit target clause transforms identically in logical points.
        for rt in [&mut base, &mut moved] {
            rt.ime(Ime::Enabled);
            rt.ime(Ime::Preedit("world".into(), Some((2, 5)), Vec::new()));
            rt.frame(0.0);
        }
        let base_pre = base.ime_area.expect("base preedit ime_area");
        let moved_pre = moved.ime_area.expect("transformed preedit ime_area");
        assert!(base_pre[2] > base_caret[2], "preedit clause spans multiple glyphs: {base_pre:?}");
        let expected_pre = [base_pre[0] + 80.0, base_pre[1] + 30.0, base_pre[2], base_pre[3]];
        for k in 0..4 {
            assert!(
                approx(moved_pre[k], expected_pre[k], 1e-3),
                "preedit scale={scale} comp {k}: got {moved_pre:?} vs {expected_pre:?}",
            );
        }

        // Singular transform keeps `ime_area` populated with finite zero-size bounds (entrance readiness).
        moved.update(|s, tx| {
            s.matrix = Some([0.0; 6]);
            tx.instant();
        });
        moved.frame(0.0);
        let singular = moved.ime_area.expect("singular transform preserves IME readiness");
        assert!(singular.iter().all(|v| v.is_finite()), "scale={scale}: non-finite {singular:?}");
        assert_eq!(singular[2], 0.0, "scale={scale}: singular width collapses to 0");
        assert_eq!(singular[3], 0.0, "scale={scale}: singular height collapses to 0");
    }
}

#[test]
fn ime_area_follows_affine_transform_matrix_for_text_geometry_caret_and_preedit() {
    struct State {
        field: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let lines = vec![
            TextGeometryLine {
                range: 0..6,
                rect: [10.0, 5.0, 60.0, 20.0],
                carets: vec![10.0, 16.0, 22.0, 28.0, 34.0, 40.0, 46.0],
            },
            TextGeometryLine {
                range: 6..11,
                rect: [10.0, 25.0, 50.0, 20.0],
                carets: vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0],
            },
        ];
        let input = text_input(&s.field, TextStyle::new(14.0, 400.0))
            .key("field")
            .absolute(0.0, 0.0)
            .size(200.0, 60.0)
            .on_edit(|s: &mut State| &mut s.field)
            .text_geometry(lines);
        el().size(400.0, 300.0).child(
            el().key("wrap")
                .absolute(0.0, 0.0)
                .size(200.0, 60.0)
                .transform_matrix([1.0, 0.0, 0.0, 1.0, 80.0, 30.0])
                .child(input),
        )
    }

    for scale in [1.0_f32, 2.0] {
        // Resting `El::text_geometry` caret after "w" on line 2: untransformed [20, 25, 2, 20].
        let mut field = TextEdit::new("Hello world".to_string());
        field.set_selection(7, 7);
        let mut rt = Runtime::new(State { field }, view, (400.0, 300.0), Env::new(true, scale));
        rt.update(|s, _| s.field.focused = true);
        rt.frame(0.0);
        let got = rt.ime_area.expect("text_geometry resting ime_area");
        let expected = [100.0, 55.0, 2.0, 20.0];
        for k in 0..4 {
            assert!(
                approx(got[k], expected[k], 1e-3),
                "geometry resting scale={scale} comp {k}: got {got:?} vs {expected:?}",
            );
        }

        // Preedit clause "Hello " before "world": untransformed [10, 5, 36, 20].
        let mut pre_field = TextEdit::new("world".to_string());
        pre_field.set_selection(0, 0);
        let mut pre_rt = Runtime::new(State { field: pre_field }, view, (400.0, 300.0), Env::new(true, scale));
        pre_rt.update(|s, _| s.field.focused = true);
        pre_rt.frame(0.0);
        pre_rt.ime(Ime::Enabled);
        pre_rt.ime(Ime::Preedit("Hello ".into(), Some((0, 6)), Vec::new()));
        pre_rt.frame(0.0);
        let got_pre = pre_rt.ime_area.expect("text_geometry preedit ime_area");
        let expected_pre = [90.0, 35.0, 36.0, 20.0];
        for k in 0..4 {
            assert!(
                approx(got_pre[k], expected_pre[k], 1e-3),
                "geometry preedit scale={scale} comp {k}: got {got_pre:?} vs {expected_pre:?}",
            );
        }
    }
}

#[test]
fn ime_cursor_inside_translated_scaled_rotated_ancestor_chain_matches_drawn_box() {
    for scale in [1.0_f32, 2.0] {
        let mut rt = Runtime::new(
            (),
            |(), _: &mut Cx<()>| {
                el().size(400.0, 300.0).child(
                    el().key("outer")
                        .absolute(50.0, 40.0)
                        .size(120.0, 80.0)
                        .origin(0.0, 0.0)
                        .transform_matrix([1.0, 0.0, 0.0, 1.0, 30.0, 20.0])
                        .child(
                            el().key("inner")
                                .absolute(10.0, 10.0)
                                .size(60.0, 40.0)
                                .origin(0.0, 0.0)
                                .scale_xy(2.0, 1.5)
                                .rotate(FRAC_PI_4)
                                .child(
                                    el().key("caret")
                                        .absolute(12.0, 8.0)
                                        .size(2.0, 16.0)
                                        .ime_cursor(),
                                ),
                        ),
                )
            },
            (400.0, 300.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let idx = rt.core().tree.selects_index("outer/inner/caret").unwrap();
        let drawn = rt.drawn_box(idx);
        let area = rt.ime_area.expect("transformed ime_cursor publishes ime_area");
        let expected = [drawn[0], drawn[1], drawn[2] - drawn[0], drawn[3] - drawn[1]];
        for k in 0..4 {
            assert!(
                approx(area[k], expected[k], 1e-3),
                "ime_cursor scale={scale} comp {k}: ime_area={area:?} vs drawn_box={expected:?}",
            );
        }
        // Transformed bounds differ markedly from the untransformed upright rect [72, 58, 2, 16].
        assert!(area[0] > 80.0 && area[1] > 90.0 && area[2] > 10.0, "scale={scale}: {area:?}");
    }
}

#[test]
fn ime_area_guards_zero_and_non_finite_display_scale() {
    use crate::runtime::paint::build::{transform_ime_area, transform_ime_px};

    let shift = [1.0, 0.0, 0.0, 1.0, 80.0, 30.0];
    let turn = super::Turn::from_layer(LayerTransform::Affine(shift), [0.0, 0.0, 200.0, 60.0], NO_CLIP);
    let non_finite_turn = super::Turn::from_layer(
        LayerTransform::Affine([1.0, 0.0, 0.0, 1.0, f32::INFINITY, 0.0]),
        [0.0, 0.0, 200.0, 60.0],
        NO_CLIP,
    );

    // Direct helper checks: invalid scales and non-finite geometry always collapse to finite [0.0; 4].
    for bad_scale in [0.0_f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(transform_ime_area([10.0, 20.0, 2.0, 16.0], None, bad_scale), [0.0; 4]);
        assert_eq!(transform_ime_area([10.0, 20.0, 2.0, 16.0], Some(turn), bad_scale), [0.0; 4]);
        assert_eq!(transform_ime_px([10.0, 20.0, 12.0, 36.0], None, bad_scale), [0.0; 4]);
        assert_eq!(transform_ime_px([10.0, 20.0, 12.0, 36.0], Some(turn), bad_scale), [0.0; 4]);
    }
    assert_eq!(transform_ime_area([f32::NAN, 0.0, 2.0, 16.0], None, 1.0), [0.0; 4]);
    assert_eq!(transform_ime_area([10.0, 20.0, 2.0, 16.0], Some(non_finite_turn), 1.0), [0.0; 4]);
    assert_eq!(transform_ime_px([f32::INFINITY, 0.0, 12.0, 36.0], None, 1.0), [0.0; 4]);
    assert_eq!(transform_ime_px([10.0, 20.0, 12.0, 36.0], Some(non_finite_turn), 1.0), [0.0; 4]);

    // End-to-end `RuntimeCore::build()` checks for both `text_input` and `El::ime_cursor`.
    struct State {
        field: TextEdit,
    }
    fn input_view(s: &State, _: &mut Cx<State>) -> El {
        el().size(400.0, 300.0).child(
            el().key("wrap")
                .absolute(0.0, 0.0)
                .size(200.0, 60.0)
                .transform_matrix([1.0, 0.0, 0.0, 1.0, 80.0, 30.0])
                .child(
                    text_input(&s.field, TextStyle::new(14.0, 400.0))
                        .key("field")
                        .absolute(10.0, 10.0)
                        .size(160.0, 32.0)
                        .on_edit(|s: &mut State| &mut s.field),
                ),
        )
    }

    for bad_scale in [0.0_f32, f32::NAN] {
        let mut field = TextEdit::new("Hello".to_string());
        field.set_selection(2, 2);
        let mut input_rt = Runtime::new(State { field }, input_view, (400.0, 300.0), Env::new(true, 1.0));
        input_rt.update(|s, _| s.field.focused = true);
        input_rt.frame(0.0);
        input_rt.env.scale = bad_scale;
        input_rt.build();
        assert_eq!(
            input_rt.ime_area,
            Some([0.0; 4]),
            "text_input with scale={bad_scale} must stay finite Some([0.0; 4])",
        );

        let mut cursor_rt = Runtime::new(
            (),
            |(), _: &mut Cx<()>| {
                el().size(400.0, 300.0).child(
                    el().key("wrap")
                        .absolute(0.0, 0.0)
                        .size(200.0, 60.0)
                        .transform_matrix([1.0, 0.0, 0.0, 1.0, 80.0, 30.0])
                        .child(el().key("caret").absolute(12.0, 8.0).size(2.0, 16.0).ime_cursor()),
                )
            },
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        cursor_rt.frame(0.0);
        cursor_rt.env.scale = bad_scale;
        cursor_rt.build();
        assert_eq!(
            cursor_rt.ime_area,
            Some([0.0; 4]),
            "ime_cursor with scale={bad_scale} must stay finite Some([0.0; 4])",
        );
    }
}
