use rune_core::Color;

use crate::{
    Area, ClipOp, FillRule, LineCap, Op, Path, Shape, StrokeStyle, triangulate_compound_in_bounds,
};

fn point_in_tri(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let cross = |u: [f32; 2], v: [f32; 2], w: [f32; 2]| {
        (v[0] - u[0]) * (w[1] - u[1]) - (v[1] - u[1]) * (w[0] - u[0])
    };
    let d1 = cross(a, b, p);
    let d2 = cross(b, c, p);
    let d3 = cross(c, a, p);
    let has_neg = d1 < -1e-5 || d2 < -1e-5 || d3 < -1e-5;
    let has_pos = d1 > 1e-5 || d2 > 1e-5 || d3 > 1e-5;
    !(has_neg && has_pos)
}

fn mesh_contains(verts: &[[f32; 2]], tris: &[([usize; 3], u32)], p: [f32; 2]) -> bool {
    tris.iter().any(|&([i, j, k], _)| point_in_tri(p, verts[i], verts[j], verts[k]))
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<[f32; 2]> {
    vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

#[test]
fn fill_rule_helpers_and_clip_op_default() {
    assert_eq!(ClipOp::default(), ClipOp::Intersect);
    assert!(!FillRule::NonZero.is_inverse());
    assert!(!FillRule::EvenOdd.is_inverse());
    assert!(FillRule::InverseNonZero.is_inverse());
    assert!(FillRule::InverseEvenOdd.is_inverse());
    assert_eq!(FillRule::InverseNonZero.non_inverse(), FillRule::NonZero);
    assert_eq!(FillRule::InverseEvenOdd.non_inverse(), FillRule::EvenOdd);
    assert_eq!(FillRule::NonZero.inverted(), FillRule::InverseNonZero);
    assert_eq!(FillRule::InverseEvenOdd.inverted(), FillRule::EvenOdd);
    assert!(FillRule::InverseEvenOdd.is_even_odd());
    assert!(!FillRule::InverseNonZero.is_even_odd());
}

#[test]
fn inverse_triangulation_handles_empty_single_same_winding_and_ring() {
    let bounds = [0.0, 0.0, 100.0, 100.0];

    // Empty path with inverse fill covers the entire bounds.
    let (ev, et) = triangulate_compound_in_bounds(&[], FillRule::InverseNonZero, bounds);
    assert!(mesh_contains(&ev, &et, [50.0, 50.0]));
    assert!(!Shape::new().fill_path_with(&Path::new(), FillRule::InverseNonZero, Color::WHITE).is_empty());
    assert!(Shape::new().fill_path_with(&Path::new(), FillRule::NonZero, Color::WHITE).is_empty());

    // Two concentric same-winding (CCW) squares: center has winding +2.
    let concentric = vec![rect(20.0, 20.0, 80.0, 80.0), rect(40.0, 40.0, 60.0, 60.0)];

    // InverseNonZero: outside filled, ring empty, center (wn=+2) empty.
    let (vnz, tnz) = triangulate_compound_in_bounds(&concentric, FillRule::InverseNonZero, bounds);
    assert!(mesh_contains(&vnz, &tnz, [5.0, 5.0]));
    assert!(!mesh_contains(&vnz, &tnz, [30.0, 30.0]));
    assert!(!mesh_contains(&vnz, &tnz, [50.0, 50.0]));

    // InverseEvenOdd: outside filled, ring empty, center (wn=+2, even) filled as an island.
    let (veo, teo) = triangulate_compound_in_bounds(&concentric, FillRule::InverseEvenOdd, bounds);
    assert!(mesh_contains(&veo, &teo, [5.0, 5.0]));
    assert!(!mesh_contains(&veo, &teo, [30.0, 30.0]));
    assert!(mesh_contains(&veo, &teo, [50.0, 50.0]));

    // Area::contains matches inverse rules inside, in hole, and outside bounds.
    let path = Path::new().polygon(rect(20.0, 20.0, 80.0, 80.0)).polygon(rect(40.0, 40.0, 60.0, 60.0));
    let a_nz = Area::new(&path, FillRule::InverseNonZero);
    assert!(a_nz.contains([5.0, 5.0]));
    assert!(!a_nz.contains([30.0, 30.0]));
    assert!(!a_nz.contains([50.0, 50.0]));
    assert!(!a_nz.contains([f32::NAN, 5.0]));
    let a_eo = Area::new(&path, FillRule::InverseEvenOdd);
    assert!(a_eo.contains([5.0, 5.0]));
    assert!(!a_eo.contains([30.0, 30.0]));
    assert!(a_eo.contains([50.0, 50.0]));
    assert!(Area::new(&Path::new(), FillRule::InverseNonZero).contains([10.0, 10.0]));
}

#[test]
fn hairline_stroke_style_and_shape_builders() {
    let pts = [[0.0, 0.0], [20.0, 0.0], [20.0, 10.0]];
    assert!(Shape::new().stroke_styled(pts, false, 0.0, StrokeStyle::new(), Color::WHITE).is_empty());
    let s = Shape::new().hairline(pts, false, Color::WHITE);
    assert_eq!(s.ops.len(), 1);
    match &s.ops[0] {
        Op::StrokeStyled(st) => {
            assert!(st.style.is_hairline());
            assert_eq!(st.style.cap(), LineCap::Butt);
            assert_eq!(st.width, 0.0);
        }
        other => panic!("expected Op::StrokeStyled, got {other:?}"),
    }
    let dashed = StrokeStyle::hairline().with_dash_array([4.0, 2.0]).scaled(2.0);
    assert!(dashed.is_hairline());
    let p = Path::new().move_to([0.0, 0.0]).line_to([10.0, 10.0]);
    assert_eq!(Shape::new().hairline_path(&p, Color::WHITE).ops.len(), 1);
    assert_eq!(Shape::new().hairline_path_styled(&p, &StrokeStyle::new(), Color::WHITE).ops.len(), 1);
}
