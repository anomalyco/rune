use super::*;

#[cfg(target_pointer_width = "64")]
#[test]
fn op_and_shape_sizes_stay_locked() {
    assert_eq!(std::mem::size_of::<Op>(), 112);
    assert_eq!(std::mem::size_of::<Shape>(), 40);
}

#[test]
fn geometry_key_separates_fill_rule_tolerance_and_normalizes_negative_zero() {
    let a = DiagramPathSpec::polygon(&[[0.0, 0.0], [20.0, 0.0], [20.0, 10.0], [0.0, 10.0]]);
    let b = DiagramPathSpec::polygon(&[[-0.0, 0.0], [20.0, -0.0], [20.0, 10.0], [0.0, 10.0]]);
    assert_eq!(a.key(), b.key(), "-0.0 and +0.0 must share one geometry key");

    let even_odd = a.clone().with_fill_rule(FillRule::EvenOdd);
    assert_ne!(a.key(), even_odd.key());

    let tighter = a.clone().with_tolerance(0.005);
    assert_ne!(a.key(), tighter.key());

    // Paint category metadata does not alter the geometry key.
    let grad = a.clone().with_paint_kind(DiagramPaintKind::Gradient);
    assert_eq!(a.key(), grad.key());
}

#[test]
fn preflight_rejects_every_unsupported_construct_with_typed_reason() {
    let budget = PathBudget::DEFAULT;
    let uniform = DiagramPathTransform::Uniform2D { scale: 2.0 };
    let base = DiagramPathSpec::ellipse([0.0, 0.0], 20.0, 12.0);
    assert_eq!(base.classify_preflight(uniform, &budget), Ok(2.0));

    assert_eq!(
        base.clone().with_fill_rule(FillRule::EvenOdd).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::UnsupportedFillRule),
    );
    assert_eq!(
        base.clone().with_stroked(true).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::StrokedPath),
    );
    assert_eq!(
        base.clone().with_paint_kind(DiagramPaintKind::Gradient).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::UnsupportedPaint),
    );
    assert_eq!(
        base.clone().with_paint_kind(DiagramPaintKind::Pattern).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::UnsupportedPaint),
    );
    assert_eq!(
        base.clone().with_clip_or_mask(true).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::UnsupportedClipOrMask),
    );
    assert_eq!(
        base.clone().with_anti_alias(false).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::AliasedFillRequested),
    );
    assert_eq!(
        base.classify_preflight(DiagramPathTransform::Rotated, &budget),
        Err(PathFallbackReason::NonUniformOrProjectiveTransform),
    );
    assert_eq!(
        base.classify_preflight(DiagramPathTransform::Projective, &budget),
        Err(PathFallbackReason::NonUniformOrProjectiveTransform),
    );
    assert_eq!(
        base.classify_preflight(DiagramPathTransform::NonUniform { scale_x: 1.0, scale_y: 2.0 }, &budget),
        Err(PathFallbackReason::NonUniformOrProjectiveTransform),
    );
    assert_eq!(
        base.classify_preflight(DiagramPathTransform::Uniform2D { scale: 0.0 }, &budget),
        Err(PathFallbackReason::NonUniformOrProjectiveTransform),
    );
    assert_eq!(
        base.clone().with_tolerance(0.0).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::NonFiniteGeometry),
    );
    assert_eq!(
        base.clone().with_tolerance(f32::NAN).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::NonFiniteGeometry),
    );
    assert_eq!(
        DiagramPathSpec::new(vec![
            PathCommand::MoveTo([0.0, 0.0]),
            PathCommand::LineTo([10.0, 0.0]),
            PathCommand::LineTo([10.0, 10.0]),
        ])
        .classify_preflight(uniform, &budget),
        Err(PathFallbackReason::OpenContour),
    );
    assert_eq!(
        DiagramPathSpec::new(vec![
            PathCommand::MoveTo([0.0, 0.0]),
            PathCommand::LineTo([10.0, 0.0]),
            PathCommand::MoveTo([20.0, 0.0]),
            PathCommand::LineTo([30.0, 10.0]),
            PathCommand::Close,
        ])
        .classify_preflight(uniform, &budget),
        Err(PathFallbackReason::OpenContour),
    );
    assert_eq!(
        DiagramPathSpec::new(vec![PathCommand::LineTo([10.0, 10.0]), PathCommand::Close])
            .classify_preflight(uniform, &budget),
        Err(PathFallbackReason::OpenContour),
    );
    assert_eq!(
        DiagramPathSpec::new(Vec::new()).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::EmptyPath),
    );
    assert_eq!(
        DiagramPathSpec::polygon(&[[0.0, 0.0], [10.0, 0.0]]).classify_preflight(uniform, &budget),
        Err(PathFallbackReason::EmptyPath),
    );
    assert_eq!(
        DiagramPathSpec::new(vec![
            PathCommand::MoveTo([0.0, f32::INFINITY]),
            PathCommand::LineTo([10.0, 0.0]),
            PathCommand::LineTo([10.0, 10.0]),
            PathCommand::Close,
        ])
        .classify_preflight(uniform, &budget),
        Err(PathFallbackReason::NonFiniteGeometry),
    );
}

#[test]
fn rounded_rect_omits_zero_length_edges_for_stadium_and_circle() {
    let pill = DiagramPathSpec::rounded_rect([0.0, 0.0, 100.0, 40.0], 20.0);
    let lines = pill.commands().iter().filter(|c| matches!(c, PathCommand::LineTo(_))).count();
    let cubics = pill.commands().iter().filter(|c| matches!(c, PathCommand::CubicTo(..))).count();
    assert_eq!(lines, 2, "stadium keeps top and bottom straight sides only");
    assert_eq!(cubics, 4);

    let circle = DiagramPathSpec::rounded_rect([0.0, 0.0, 40.0, 40.0], 20.0);
    let lines = circle.commands().iter().filter(|c| matches!(c, PathCommand::LineTo(_))).count();
    let cubics = circle.commands().iter().filter(|c| matches!(c, PathCommand::CubicTo(..))).count();
    assert_eq!(lines, 0, "circle omits all degenerate straight edges");
    assert_eq!(cubics, 4);
}

#[test]
fn budget_clamps_record_texels_to_16_bit_offset_ceiling() {
    let huge = PathBudget::DEFAULT.with_max_record_texels(1_000_000);
    assert_eq!(huge.effective_max_record_texels(), u16::MAX as usize);
    let small = PathBudget::DEFAULT.with_max_record_texels(512);
    assert_eq!(small.effective_max_record_texels(), 512);
}

#[test]
fn shape_fill_diagram_path_supports_trim_rotate_and_svg_export() {
    let spec = DiagramPathSpec::ellipse([0.0, 0.0], 20.0, 10.0);
    let shape = Shape::new().fill_diagram_path_at(spec.clone(), [30.0, 15.0], Color::WHITE, PathBudget::DEFAULT);
    assert!(!shape.overlaps());
    let [Op::FillDiagram { budget, .. }] = shape.ops.as_slice() else {
        panic!("expected single FillDiagram op");
    };
    assert!(budget.is_none(), "default budget must not heap-allocate");

    let faded = shape.drawn(0.5);
    let [Op::FillDiagram { spec: faded_spec, color, .. }] = faded.ops.as_slice() else {
        panic!("expected FillDiagram after drawn");
    };
    assert!(faded_spec.ptr_eq(&spec), "drawn shares immutable geometry Arc");
    assert!((color.a - 0.5).abs() < 1.0e-5);

    let rotated = shape.rotated(std::f32::consts::FRAC_PI_2, [30.0, 15.0]);
    let [Op::FillDiagram { spec: rot_spec, offset: rot_off, .. }] = rotated.ops.as_slice() else {
        panic!("expected FillDiagram after rotated");
    };
    assert!((rot_off[0] - 30.0).abs() < 1.0e-4 && (rot_off[1] - 15.0).abs() < 1.0e-4);
    let b = rot_spec.bounds().expect("rotated bounds");
    assert!((b[2] - b[0] - 20.0).abs() < 1.0e-3 && (b[3] - b[1] - 40.0).abs() < 1.0e-3);

    let mut d = String::new();
    spec.write_svg_path_data(&mut d, [30.0, 15.0]);
    assert!(d.starts_with('M') && d.contains('C') && d.ends_with('Z'), "{d}");

    let flat = spec.flatten_contours();
    assert_eq!(flat.len(), 1);
    assert!(flat[0].len() >= 12);
}

#[test]
fn transform_classification_distinguishes_uniform_and_non_uniform() {
    assert!(matches!(
        DiagramPathTransform::from_scale_and_turn([2.0, 2.0], false),
        DiagramPathTransform::Uniform2D { scale } if (scale - 2.0).abs() < 1.0e-6,
    ));
    assert!(matches!(
        DiagramPathTransform::from_scale_and_turn([2.0, 2.5], false),
        DiagramPathTransform::NonUniform { .. },
    ));
    assert_eq!(
        DiagramPathTransform::from_scale_and_turn([2.0, 2.0], true),
        DiagramPathTransform::Rotated,
    );
}
#[test]
fn svg_path_data_guards_non_finite_and_grammar_and_trims_zeros() {
    let tri = DiagramPathSpec::polygon(&[[-0.0, -0.0001], [12.5, 30.0], [1.2349, 2.1]]);
    let mut d = String::new();
    tri.write_svg_path_data(&mut d, [0.0, 0.0]);
    assert_eq!(d, "M0,0L12.5,30L1.235,2.1Z");

    // Non-finite offset leaves `out` untouched.
    let mut bad_off = String::from("keep");
    tri.write_svg_path_data(&mut bad_off, [f32::NAN, 0.0]);
    tri.write_svg_path_data(&mut bad_off, [f32::INFINITY, 1.0]);
    assert_eq!(bad_off, "keep");

    // Shifted f32 overflow leaves `out` untouched.
    let huge = DiagramPathSpec::polygon(&[[f32::MAX, 0.0], [1.0, 0.0], [0.0, 1.0]]);
    let mut ovf = String::new();
    huge.write_svg_path_data(&mut ovf, [f32::MAX, 0.0]);
    assert!(ovf.is_empty());

    // Non-finite MoveTo must not emit orphaned LineTo/Close commands.
    let non_finite_move = DiagramPathSpec::new(vec![
        PathCommand::MoveTo([f32::NAN, 0.0]),
        PathCommand::LineTo([10.0, 0.0]),
        PathCommand::LineTo([10.0, 10.0]),
        PathCommand::Close,
    ]);
    let mut out = String::new();
    non_finite_move.write_svg_path_data(&mut out, [0.0, 0.0]);
    assert!(out.is_empty());

    // Missing leading MoveTo emits nothing.
    let orphan = DiagramPathSpec::new(vec![PathCommand::LineTo([10.0, 0.0]), PathCommand::Close]);
    orphan.write_svg_path_data(&mut out, [0.0, 0.0]);
    assert!(out.is_empty());
}
