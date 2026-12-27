use super::slant_contains;

#[test]
fn slant_contains_guards_non_finite_and_degenerate_boxes() {
    for edges in [
        [0.0, 0.0, -1.0, 10.0],
        [0.0, 0.0, 10.0, -1.0],
        [0.0, 0.0, f32::INFINITY, f32::INFINITY],
        [f32::NEG_INFINITY, 0.0, f32::INFINITY, 10.0],
        [0.0, 0.0, f32::NAN, 10.0],
        [0.0, 0.0, 10.0, f32::NAN],
    ] {
        assert!(!slant_contains(edges, 0.5, 5.0, 5.0), "edges={edges:?}");
    }

    // Valid slanted parallelogram: top-left corner lies outside, centre lies inside.
    let box_edges = [0.0, 0.0, 100.0, 40.0];
    assert!(slant_contains(box_edges, 0.5, 50.0, 20.0));
    assert!(!slant_contains(box_edges, 0.5, 2.0, 2.0));
}
