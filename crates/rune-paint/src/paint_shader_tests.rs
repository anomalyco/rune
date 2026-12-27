use rune_core::{BlendMode, Color, ColorMatrix};

use super::{
    ColorFilter, ColorFilterStep, GradientInterpolation, GradientKind, GradientStop, LocalMatrix,
    PaintShader, ShaderImage, ShaderSampling, TileMode, normalize_gradient_stops,
    sample_gradient_stops,
};

fn approx(a: [f32; 4], b: [f32; 4], eps: f32) {
    for k in 0..4 {
        assert!((a[k] - b[k]).abs() <= eps, "ch {k}: got {a:?}, want {b:?} (eps={eps})");
    }
}

#[test]
fn tile_mode_unit_and_index_cover_all_four_modes() {
    assert_eq!(TileMode::Clamp.apply_unit(-0.5), Some(0.0));
    assert_eq!(TileMode::Clamp.apply_unit(1.5), Some(1.0));
    assert!((TileMode::Repeat.apply_unit(-0.25).unwrap() - 0.75).abs() < 1e-6);
    assert!((TileMode::Repeat.apply_unit(2.25).unwrap() - 0.25).abs() < 1e-6);
    assert!((TileMode::Mirror.apply_unit(1.25).unwrap() - 0.75).abs() < 1e-6);
    assert!((TileMode::Mirror.apply_unit(-0.25).unwrap() - 0.25).abs() < 1e-6);
    assert_eq!(TileMode::Decal.apply_unit(-0.01), None);
    assert_eq!(TileMode::Decal.apply_unit(1.01), None);
    assert_eq!(TileMode::Decal.apply_unit(0.5), Some(0.5));
    assert_eq!(TileMode::Clamp.apply_unit(f32::NAN), None);

    assert_eq!(TileMode::Clamp.apply_index(-2, 4), Some(0));
    assert_eq!(TileMode::Clamp.apply_index(9, 4), Some(3));
    assert_eq!(TileMode::Repeat.apply_index(-1, 4), Some(3));
    assert_eq!(TileMode::Repeat.apply_index(5, 4), Some(1));
    // Mirror symmetry: ..., 1, 0 | 0, 1, 2, 3 | 3, 2, 1, 0
    assert_eq!(TileMode::Mirror.apply_index(-1, 4), Some(0));
    assert_eq!(TileMode::Mirror.apply_index(-2, 4), Some(1));
    assert_eq!(TileMode::Mirror.apply_index(4, 4), Some(3));
    assert_eq!(TileMode::Mirror.apply_index(5, 4), Some(2));
    assert_eq!(TileMode::Decal.apply_index(-1, 4), None);
    assert_eq!(TileMode::Decal.apply_index(4, 4), None);
    assert_eq!(TileMode::Decal.apply_index(2, 4), Some(2));
    assert_eq!(TileMode::Clamp.apply_index(0, 0), None);
}

#[test]
fn image_shader_decal_and_local_matrix() {
    // 2x1 image: red at (0,0), blue at (1,0).
    let px = [255u8, 0, 0, 255, 0, 0, 255, 255];
    let img = ShaderImage::new(2, 1, &px).unwrap();
    let shader = PaintShader::Image {
        image: 0,
        tile_x: TileMode::Decal,
        tile_y: TileMode::Clamp,
        sampling: ShaderSampling::Nearest,
        local_matrix: LocalMatrix::scale(2.0, 2.0).then(LocalMatrix::translate(10.0, 4.0)),
    };
    approx(shader.eval_premul([11.0, 5.0], &[img], true), [1.0, 0.0, 0.0, 1.0], 1e-5);
    approx(shader.eval_premul([13.0, 5.0], &[img], true), [0.0, 0.0, 1.0, 1.0], 1e-5);
    approx(shader.eval_premul([9.0, 5.0], &[img], true), [0.0; 4], 1e-5);
    approx(shader.eval_premul([15.0, 5.0], &[img], true), [0.0; 4], 1e-5);
    // Clamped on Y.
    approx(shader.eval_premul([11.0, 20.0], &[img], true), [1.0, 0.0, 0.0, 1.0], 1e-5);

    // Bilinear decal blends with transparent outside the edge.
    let lin = PaintShader::Image {
        image: 0,
        tile_x: TileMode::Decal,
        tile_y: TileMode::Decal,
        sampling: ShaderSampling::Linear,
        local_matrix: LocalMatrix::IDENTITY,
    };
    approx(lin.eval_premul([0.0, 0.5], &[img], true), [0.5, 0.0, 0.0, 0.5], 1e-5);
    approx(lin.eval_premul([1.0, 0.5], &[img], true), [0.5, 0.0, 0.5, 1.0], 1e-5);

    // Singular local matrix returns transparent.
    let singular = PaintShader::Image {
        image: 0,
        tile_x: TileMode::Clamp,
        tile_y: TileMode::Clamp,
        sampling: ShaderSampling::Nearest,
        local_matrix: LocalMatrix::scale(0.0, 1.0),
    };
    assert_eq!(singular.eval_premul([0.5, 0.5], &[img], true), [0.0; 4]);
}

#[test]
fn gradient_stop_interpolation_unpremul_vs_premul_and_hard_stops() {
    let stops = normalize_gradient_stops(&[
        GradientStop::new(0.0, [1.0, 0.0, 0.0, 1.0]),
        GradientStop::new(1.0, [0.0, 0.0, 1.0, 0.0]),
    ]);
    // Unpremul midpoint: straight (0.5, 0, 0.5, 0.5) -> premul (0.25, 0, 0.25, 0.5).
    approx(
        sample_gradient_stops(&stops, 0.5, TileMode::Clamp, GradientInterpolation::Unpremul),
        [0.25, 0.0, 0.25, 0.5],
        1e-5,
    );
    // Premul midpoint: lerp((1,0,0,1), (0,0,0,0), 0.5) = (0.5, 0, 0, 0.5).
    approx(
        sample_gradient_stops(&stops, 0.5, TileMode::Clamp, GradientInterpolation::Premul),
        [0.5, 0.0, 0.0, 0.5],
        1e-5,
    );
    // Hard stop and monotonic clamping.
    let hard = normalize_gradient_stops(&[
        GradientStop::new(0.5, [1.0, 0.0, 0.0, 1.0]),
        GradientStop::new(0.2, [0.0, 1.0, 0.0, 1.0]),
    ]);
    assert_eq!(hard[1].pos, 0.5);
    approx(
        sample_gradient_stops(&hard, 0.49, TileMode::Clamp, GradientInterpolation::Unpremul),
        [1.0, 0.0, 0.0, 1.0],
        1e-5,
    );
    approx(
        sample_gradient_stops(&hard, 0.5, TileMode::Clamp, GradientInterpolation::Unpremul),
        [0.0, 1.0, 0.0, 1.0],
        1e-5,
    );
    // Decal outside [0, 1] is transparent.
    assert_eq!(
        sample_gradient_stops(&stops, 1.2, TileMode::Decal, GradientInterpolation::Unpremul),
        [0.0; 4]
    );
}

#[test]
fn two_point_conical_and_sweep_gradients() {
    // Concentric two-point conical: r0 = 10, r1 = 30 at origin.
    let conc = GradientKind::TwoPointConical {
        start: [0.0, 0.0],
        start_radius: 10.0,
        end: [0.0, 0.0],
        end_radius: 30.0,
    };
    assert!((conc.eval_t([20.0, 0.0]).unwrap() - 0.5).abs() < 1e-5);
    assert!((conc.eval_t([10.0, 0.0]).unwrap() - 0.0).abs() < 1e-5);
    assert!((conc.eval_t([30.0, 0.0]).unwrap() - 1.0).abs() < 1e-5);

    // Non-overlapping cone pointing +X: points far behind -X are outside the cone.
    let cone = GradientKind::TwoPointConical {
        start: [0.0, 0.0],
        start_radius: 0.0,
        end: [20.0, 0.0],
        end_radius: 10.0,
    };
    assert_eq!(cone.eval_t([-5.0, 0.0]), None);
    assert!(cone.eval_t([20.0, 0.0]).unwrap() > 0.5);

    // Degenerate |a| == 0 (|c1 - c0| == |r1 - r0|).
    let tangent = GradientKind::TwoPointConical {
        start: [0.0, 0.0],
        start_radius: 0.0,
        end: [10.0, 0.0],
        end_radius: 10.0,
    };
    assert!((tangent.eval_t([20.0, 0.0]).unwrap() - 1.0).abs() < 1e-5);
    assert_eq!(tangent.eval_t([-5.0, 0.0]), None);

    // Sweep gradient: 0° = +X, 90° = +Y, 180° = -X, 270° = -Y.
    let sweep = GradientKind::Sweep {
        center: [10.0, 10.0],
        start_angle_deg: 0.0,
        end_angle_deg: 360.0,
    };
    assert!((sweep.eval_t([20.0, 10.0]).unwrap() - 0.0).abs() < 1e-5);
    assert!((sweep.eval_t([10.0, 20.0]).unwrap() - 0.25).abs() < 1e-5);
    assert!((sweep.eval_t([0.0, 10.0]).unwrap() - 0.5).abs() < 1e-5);
    assert!((sweep.eval_t([10.0, 0.0]).unwrap() - 0.75).abs() < 1e-5);
}

#[test]
fn color_filters_and_compose_shader() {
    let lighting = ColorFilter::Lighting { mul: [0.5, 1.0, 0.0], add: [0.1, 0.0, 0.25] };
    // Premul (0.4, 0.2, 0.4, 0.5) -> straight (0.8, 0.4, 0.8, 0.5) -> (0.5, 0.4, 0.25, 0.5) -> premul (0.25, 0.2, 0.125, 0.5).
    approx(lighting.apply_premul([0.4, 0.2, 0.4, 0.5], true), [0.25, 0.2, 0.125, 0.5], 1e-5);

    let blend = ColorFilter::Blend { color: [1.0, 0.0, 0.0, 1.0], mode: BlendMode::SrcIn };
    approx(blend.apply_premul([0.0, 0.5, 0.0, 0.5], true), [0.5, 0.0, 0.0, 0.5], 1e-5);

    let composed = ColorFilter::Matrix(ColorMatrix::invert(1.0)).then(blend);
    let mut steps = Vec::new();
    composed.flatten_into(&mut steps);
    assert_eq!(steps.len(), 2);
    assert!(matches!(steps[0], ColorFilterStep::Matrix(_)));
    assert!(matches!(steps[1], ColorFilterStep::Blend { .. }));

    let s = PaintShader::Compose {
        dst: Box::new(PaintShader::Color([0.0, 0.0, 1.0, 1.0])),
        src: Box::new(PaintShader::Color([0.5, 0.0, 0.0, 0.5])),
        mode: BlendMode::Normal,
    };
    approx(s.eval_premul([0.0, 0.0], &[], true), [0.5, 0.0, 0.5, 1.0], 1e-5);

    let stop = GradientStop::from_color(0.0, Color::WHITE, true);
    approx(stop.color, [1.0, 1.0, 1.0, 1.0], 1e-5);
}
