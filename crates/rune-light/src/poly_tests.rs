#![forbid(unsafe_code)]

use crate::{FLAG_GI_HINT, FLAG_OCCLUDER, FLAG_POLYGON, FLAG_RING, Light, PolygonBuffer, Prim, cpu};

#[test]
fn polygon_buffer_handles_winding_duplicates_and_degenerate_inputs() {
    let mut buf = PolygonBuffer::new();
    assert!(buf.is_empty());

    // Degenerate / non-finite inputs leave the buffer untouched and yield empty polygon prims.
    for bad in [
        &[][..],
        &[[0.0, 0.0], [10.0, 0.0]][..],
        &[[0.0, 0.0], [10.0, 0.0], [0.0, 0.0]][..],
        &[[0.0, 0.0], [f32::NAN, 10.0], [10.0, 0.0]][..],
        &[[0.0, 0.0], [f32::INFINITY, 10.0], [10.0, 0.0]][..],
        &[[-f32::MAX, 0.0], [f32::MAX, 0.0], [0.0, 10.0]][..],
    ] {
        let p = buf.push_polygon(bad).raised(10.0);
        assert_eq!(p.flags() & FLAG_POLYGON, FLAG_POLYGON);
        assert_eq!(p.radii[1], 0.0);
        assert!(buf.is_empty());
        assert_eq!(cpu::field_with_polygons(&[p], &buf, [1.0, 1.0])[0], 1e4);
    }

    // Explicit closing vertex and consecutive duplicates collapse to 4 edges.
    let cw = buf
        .push_polygon(&[
            [10.0, 10.0],
            [10.0, 10.0],
            [30.0, 10.0],
            [30.0, 30.0],
            [10.0, 30.0],
            [10.0, 10.0],
        ])
        .raised(8.0);
    assert_eq!(buf.len(), 4);
    assert_eq!(cw.rect, [10.0, 10.0, 20.0, 20.0]);
    assert_eq!(cw.radii, [0.0, 4.0, 0.0, 0.0]);

    // Reversed (CCW) winding produces the exact same signed distance.
    let ccw = buf
        .push_polygon(&[[10.0, 10.0], [10.0, 30.0], [30.0, 30.0], [30.0, 10.0]])
        .raised(8.0);
    assert_eq!(buf.len(), 8);
    assert_eq!(ccw.radii, [4.0, 4.0, 0.0, 0.0]);

    for (pt, want) in [([20.0, 20.0], -10.0), ([15.0, 20.0], -5.0), ([35.0, 20.0], 5.0), ([33.0, 34.0], 5.0)] {
        let d_cw = cpu::field_with_polygons(&[cw], &buf, pt)[0];
        let d_ccw = cpu::field_with_polygons(&[ccw], &buf, pt)[0];
        assert!((d_cw - want).abs() < 1e-5, "cw at {pt:?}: got {d_cw}, want {want}");
        assert!((d_ccw - want).abs() < 1e-5, "ccw at {pt:?}: got {d_ccw}, want {want}");
    }

    // Missing polygon buffer safely ignores the polygon primitive instead of indexing OOB.
    assert_eq!(cpu::field(&[cw], [20.0, 20.0])[0], 1e4);

    // `gi_hint` preserves the polygon shape flag.
    let hint = cw.gi_hint();
    assert_eq!(hint.flags(), FLAG_GI_HINT | FLAG_POLYGON);
    assert_eq!(hint.flags() & FLAG_OCCLUDER, 0);

    buf.clear();
    assert!(buf.is_empty());
}

#[test]
fn concave_polygon_and_even_odd_hole_sdf_and_shadows() {
    let mut buf = PolygonBuffer::new();
    // L-shape covering [0..40, 0..40] minus [20..40, 0..20].
    let l_shape = buf
        .push_polygon(&[[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [40.0, 20.0], [40.0, 40.0], [0.0, 40.0]])
        .raised(20.0);
    assert!((cpu::field_with_polygons(&[l_shape], &buf, [10.0, 10.0])[0] + 10.0).abs() < 1e-5);
    assert!((cpu::field_with_polygons(&[l_shape], &buf, [30.0, 30.0])[0] + 10.0).abs() < 1e-5);
    // Inside the concave pocket (inside AABB, outside polygon).
    assert!((cpu::field_with_polygons(&[l_shape], &buf, [30.0, 10.0])[0] - 10.0).abs() < 1e-5);

    // Square frame (outer [0..40] with inner hole [10..30]).
    let outer = [[0.0, 0.0], [40.0, 0.0], [40.0, 40.0], [0.0, 40.0]];
    let hole = [[10.0, 10.0], [30.0, 10.0], [30.0, 30.0], [10.0, 30.0]];
    let frame = buf.push_contours(&[&outer, &hole]).raised(20.0);
    assert!((cpu::field_with_polygons(&[frame], &buf, [20.0, 20.0])[0] - 10.0).abs() < 1e-5);
    assert!((cpu::field_with_polygons(&[frame], &buf, [5.0, 20.0])[0] + 5.0).abs() < 1e-5);
    assert!((cpu::field_with_polygons(&[frame], &buf, [46.0, 20.0])[0] - 6.0).abs() < 1e-5);

    // A low light inside the hole illuminates the hole and is blocked outside the frame.
    let lamp = Light::point(20.0, 20.0, 10.0).radius(1.0);
    assert_eq!(cpu::estimate_with_polygons(&[frame], &buf, &lamp, [25.0, 20.0, 0.5]), 1.0);
    assert_eq!(cpu::estimate_with_polygons(&[frame], &buf, &lamp, [60.0, 20.0, 0.5]), 0.0);
    assert_eq!(cpu::ground_truth_with_polygons(&[frame], &buf, &lamp, [25.0, 20.0, 0.5], 4), 1.0);
    assert_eq!(cpu::ground_truth_with_polygons(&[frame], &buf, &lamp, [60.0, 20.0, 0.5], 4), 0.0);
}

#[test]
fn rotated_rect_circle_and_ring_sdf() {
    let mut buf = PolygonBuffer::new();
    let diamond = buf.push_rotated_rect(50.0, 50.0, 20.0, 20.0, std::f32::consts::FRAC_PI_4).raised(10.0);
    let half_diag = 10.0 * std::f32::consts::SQRT_2;
    assert!((cpu::field_with_polygons(&[diamond], &buf, [50.0, 50.0])[0] + 10.0).abs() < 1e-4);
    assert!((cpu::field_with_polygons(&[diamond], &buf, [50.0 + half_diag, 50.0])[0]).abs() < 1e-4);
    // Corner of the AABB is outside the 45-degree rotated square.
    let corner_d = cpu::field_with_polygons(&[diamond], &buf, [50.0 + 10.0, 50.0 + 10.0])[0];
    assert!((corner_d - (half_diag - 10.0)).abs() < 1e-4, "got {corner_d}");

    let bad_rot = buf.push_rotated_rect(0.0, 0.0, -5.0, 10.0, 0.0);
    assert_eq!(bad_rot.radii[1], 0.0);

    let circle = Prim::circle(50.0, 50.0, 15.0).raised(6.0);
    assert!((cpu::field(&[circle], [50.0, 50.0])[0] + 15.0).abs() < 1e-5);
    assert!((cpu::field(&[circle], [70.0, 50.0])[0] - 5.0).abs() < 1e-5);

    let ring = Prim::ring(50.0, 50.0, 10.0, 20.0).raised(12.0);
    assert_eq!(ring.flags() & FLAG_RING, FLAG_RING);
    assert_eq!(ring.gi_hint().flags(), FLAG_GI_HINT | FLAG_RING);
    assert!((cpu::field(&[ring], [50.0, 50.0])[0] - 10.0).abs() < 1e-5);
    assert!((cpu::field(&[ring], [65.0, 50.0])[0] + 5.0).abs() < 1e-5);
    assert!((cpu::field(&[ring], [75.0, 50.0])[0] - 5.0).abs() < 1e-5);

    // Zero inner radius collapses to a solid circle; inverted radii yield an empty ring.
    let solid = Prim::ring(50.0, 50.0, 0.0, 15.0).raised(6.0);
    assert_eq!(solid.flags() & FLAG_RING, 0);
    assert!((cpu::field(&[solid], [50.0, 50.0])[0] + 15.0).abs() < 1e-5);

    let empty = Prim::ring(50.0, 50.0, 20.0, 10.0).raised(6.0);
    assert_eq!(cpu::field(&[empty], [50.0, 50.0])[0], 1e4);
}
