use super::{LayerScrollFadeBlurDraw, ScrollFadeBlurEdge};

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn eval_sigma_matches_quadratic_curve_on_all_four_edges() {
    let edge = ScrollFadeBlurEdge {
        strip_width_px: 20.0,
        sigma_edge_px: 4.0,
    };
    let draw = LayerScrollFadeBlurDraw::new(0, [10.0, 20.0, 110.0, 120.0], [edge; 4])
        .expect("active blur");

    // Left edge (0): x0 = 10, inward = +x
    assert!(approx(draw.eval_sigma(0, [10.0, 50.0]), 4.0, 1e-5));
    assert!(approx(draw.eval_sigma(0, [20.0, 50.0]), 1.0, 1e-5));
    assert!(approx(draw.eval_sigma(0, [30.0, 50.0]), 0.0, 1e-5));
    assert!(approx(draw.eval_sigma(0, [60.0, 50.0]), 0.0, 1e-5));

    // Top edge (1): y0 = 20, inward = +y
    assert!(approx(draw.eval_sigma(1, [50.0, 20.0]), 4.0, 1e-5));
    assert!(approx(draw.eval_sigma(1, [50.0, 30.0]), 1.0, 1e-5));
    assert!(approx(draw.eval_sigma(1, [50.0, 40.0]), 0.0, 1e-5));

    // Right edge (2): x1 = 110, inward = -x
    assert!(approx(draw.eval_sigma(2, [110.0, 50.0]), 4.0, 1e-5));
    assert!(approx(draw.eval_sigma(2, [100.0, 50.0]), 1.0, 1e-5));
    assert!(approx(draw.eval_sigma(2, [90.0, 50.0]), 0.0, 1e-5));

    // Bottom edge (3): y1 = 120, inward = -y
    assert!(approx(draw.eval_sigma(3, [50.0, 120.0]), 4.0, 1e-5));
    assert!(approx(draw.eval_sigma(3, [50.0, 110.0]), 1.0, 1e-5));
    assert!(approx(draw.eval_sigma(3, [50.0, 100.0]), 0.0, 1e-5));
}

#[test]
fn eval_sigma_returns_zero_for_inactive_and_out_of_bounds_edges() {
    let active = ScrollFadeBlurEdge {
        strip_width_px: 20.0,
        sigma_edge_px: 4.0,
    };
    let draw = LayerScrollFadeBlurDraw::new(
        0,
        [0.0, 0.0, 100.0, 100.0],
        [
            active,
            ScrollFadeBlurEdge::default(),
            active,
            ScrollFadeBlurEdge::default(),
        ],
    )
    .expect("active blur");

    assert_eq!(draw.eval_sigma(1, [50.0, 0.0]), 0.0);
    assert_eq!(draw.eval_sigma(3, [50.0, 100.0]), 0.0);
    assert_eq!(draw.eval_sigma(4, [0.0, 0.0]), 0.0);
    assert_eq!(draw.eval_sigma(5, [50.0, 50.0]), 0.0);
    assert_eq!(draw.eval_sigma(usize::MAX, [0.0, 0.0]), 0.0);
}
