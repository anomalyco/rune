use super::*;
use crate::Color;
use crate::shape::{Op, Shape};

fn square(x: f32, y: f32, s: f32) -> [[f32; 2]; 4] {
    [[x, y], [x + s, y], [x + s, y + s], [x, y + s]]
}

/// Land with a lake, wound the same way, so the rules differ in the lake.
fn land() -> Path {
    Path::new().polygon(square(0.0, 0.0, 100.0)).polygon(square(40.0, 40.0, 20.0))
}

#[test]
fn contains_misses_holes_under_even_odd() {
    let area = Area::new(&land(), FillRule::EvenOdd);
    assert!(area.contains([10.0, 10.0]));
    assert!(!area.contains([50.0, 50.0]), "a point in the lake misses");
    assert!(!area.contains([150.0, 50.0]));
    let nonzero = Area::new(&land(), FillRule::NonZero);
    assert!(nonzero.contains([50.0, 50.0]), "same-winding nesting fills under NonZero");
}

#[test]
fn contains_misses_opposite_wound_hole_under_nonzero() {
    let mut lake = square(40.0, 40.0, 20.0);
    lake.reverse();
    let area = Area::new(&Path::new().polygon(square(0.0, 0.0, 100.0)).polygon(lake), FillRule::NonZero);
    assert!(area.contains([10.0, 90.0]));
    assert!(!area.contains([50.0, 50.0]));
}

#[test]
fn contains_follows_the_rule_on_a_crossing_star() {
    let star: Vec<[f32; 2]> = (0..5)
        .map(|i| {
            let a = (i * 2) as f32 * std::f32::consts::TAU / 5.0 - std::f32::consts::FRAC_PI_2;
            [100.0 + 80.0 * a.cos(), 100.0 + 80.0 * a.sin()]
        })
        .collect();
    let path = Path::new().polygon(star);
    assert!(Area::new(&path, FillRule::NonZero).contains([100.0, 100.0]));
    assert!(!Area::new(&path, FillRule::EvenOdd).contains([100.0, 100.0]));
}

#[test]
fn triangles_match_a_path_fill_and_clones_share_them() {
    let area = Area::new(&land(), FillRule::EvenOdd);
    let (verts, tris) = area.triangles();
    let contours: Vec<Vec<[f32; 2]>> = vec![square(0.0, 0.0, 100.0).to_vec(), square(40.0, 40.0, 20.0).to_vec()];
    let (v, t) = crate::shape::triangulate_compound(&contours, FillRule::EvenOdd);
    assert_eq!((verts, tris), (v.as_slice(), t.as_slice()));
    let copy = area.clone();
    assert!(copy.shares(&area));
    assert_eq!(copy, Area::new(&land(), FillRule::EvenOdd));
    assert_ne!(area, Area::new(&land(), FillRule::NonZero));
}

#[test]
fn fill_area_draws_the_area_and_skips_empty_ones() {
    let area = Area::new(&land(), FillRule::EvenOdd);
    let shape = Shape::new().fill_area(&area, Color::WHITE);
    let [Op::FillArea { area: drawn, .. }] = shape.ops.as_slice() else { panic!("one FillArea op") };
    assert!(drawn.shares(&area));
    let faded = shape.drawn(0.5);
    assert!(matches!(faded.ops.as_slice(), [Op::FillArea { area: a, .. }] if a.shares(&area)));

    let empty = Area::new(&Path::new().polygon([[0.0, 0.0], [1.0, 1.0]]), FillRule::NonZero);
    assert!(empty.is_empty());
    assert!(!empty.contains([0.5, 0.5]));
    assert!(Shape::new().fill_area(&empty, Color::WHITE).is_empty());
}

#[test]
fn polygon_replaces_a_dangling_move_to_and_ignores_short_input() {
    let p = Path::new().move_to([5.0, 5.0]).polygon(square(0.0, 0.0, 10.0));
    assert_eq!(p, Path::new().polygon(square(0.0, 0.0, 10.0)));
    assert_eq!(Path::new().polygon([[1.0, 1.0]]), Path::new());
    assert_eq!(Area::new(&p, FillRule::NonZero).bounds(), Some([0.0, 0.0, 10.0, 10.0]));
}

#[test]
fn from_rounded_rect_matches_bounds_sanitizes_radii_and_rejects_degenerate() {
    let sharp = Area::from_rounded_rect([10.0, 20.0, 30.0, 40.0], [0.0; 4], FillRule::NonZero);
    assert!(!sharp.is_empty());
    assert_eq!(sharp.rule(), FillRule::NonZero);
    assert_eq!(sharp.rounded_rect(), Some(([10.0, 20.0, 30.0, 40.0], [0.0; 4])));
    assert_eq!(sharp.vertex_count(), 4);
    assert_eq!(sharp.bounds(), Some([10.0, 20.0, 40.0, 60.0]));
    assert_eq!(sharp.triangles().1.len(), 2);
    assert!(sharp.retained_bytes() > 0);
    assert!(sharp.contains([25.0, 40.0]));
    assert!(!sharp.contains([5.0, 40.0]));

    let rounded = Area::from_rounded_rect(
        [0.0, 0.0, 40.0, 20.0],
        [6.0, -3.0, f32::NAN, f32::INFINITY],
        FillRule::EvenOdd,
    );
    assert_eq!(rounded.rule(), FillRule::EvenOdd);
    assert_eq!(rounded.rounded_rect(), Some(([0.0, 0.0, 40.0, 20.0], [6.0, 0.0, 0.0, 0.0])));
    assert!(rounded.vertex_count() > 4);
    assert!(!rounded.triangles().1.is_empty());
    assert!(rounded.contains([20.0, 10.0]));
    assert!(!rounded.contains([0.1, 0.1]));

    assert_eq!(sharp.clone().ptr_id(), sharp.ptr_id());
    assert_ne!(rounded.ptr_id(), sharp.ptr_id());

    for bad in [
        [0.0, 0.0, 0.0, 10.0],
        [0.0, 0.0, 10.0, -2.0],
        [f32::NAN, 0.0, 10.0, 10.0],
        [0.0, 0.0, f32::INFINITY, 10.0],
        [3e38, 0.0, 2e38, 10.0],
    ] {
        let empty = Area::from_rounded_rect(bad, [4.0; 4], FillRule::NonZero);
        assert!(empty.is_empty(), "expected empty Area for {bad:?}");
        assert!(empty.rounded_rect().is_none());
        assert_eq!(empty.vertex_count(), 0);
    }
}

#[test]
fn transformed_and_rotated_share_triangle_slice_and_flip_reflections() {
    let base = Area::from_rounded_rect([0.0, 0.0, 20.0, 10.0], [4.0; 4], FillRule::NonZero);
    let base_tris = base.triangles().1;
    let base_ptr = base_tris.as_ptr();
    assert!(!base_tris.is_empty());

    let ident = base.transformed([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    assert!(ident.shares(&base));
    assert!(ident.rounded_rect().is_some());

    let moved = base.transformed([0.0, 1.0, -1.0, 0.0, 50.0, 10.0]);
    assert!(!moved.shares(&base));
    assert!(moved.rounded_rect().is_none());
    assert_eq!(moved.triangles().1.as_ptr(), base_ptr);
    assert_eq!(moved.triangles().1, base_tris);

    let rotated = base.rotated(std::f32::consts::FRAC_PI_4, [10.0, 5.0]);
    assert!(rotated.rounded_rect().is_none());
    assert_eq!(rotated.triangles().1.as_ptr(), base_ptr);

    let flipped = base.transformed([-1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    assert!(flipped.rounded_rect().is_none());
    assert_ne!(flipped.triangles().1.as_ptr(), base_ptr);
    assert_eq!(flipped.triangles().1.len(), base_tris.len());
    for (&([a, b, c], aa), &(idx_f, aa_f)) in base_tris.iter().zip(flipped.triangles().1) {
        assert_eq!(idx_f, [a, c, b]);
        assert_eq!(aa_f, (aa & 0b010) | ((aa & 0b001) << 2) | ((aa & 0b100) >> 2));
    }

    for bad in [[0.0; 6], [f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]] {
        let empty = base.transformed(bad);
        assert!(empty.is_empty());
        assert!(empty.rounded_rect().is_none());
    }
}
