use super::*;
use std::collections::hash_map::DefaultHasher;
use std::f32::consts::{FRAC_PI_2, PI};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

#[test]
fn normalization_sorts_clamps_caps_and_rejects_invalid() {
    assert!(Gradient::linear(0.0, []).is_empty());
    assert!(Gradient::linear(f32::NAN, [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(Gradient::linear(f32::INFINITY, [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(Gradient::linear(0.0, [(f32::NAN, RED)]).is_empty());

    let single = Gradient::linear(0.0, [(0.3, RED)]);
    assert_eq!(single.stops(), &[(0.0, RED), (1.0, RED)]);

    let unsorted = Gradient::linear(0.0, [(1.5, BLUE), (-0.2, RED), (f32::NAN, GREEN), (0.5, GREEN)]);
    assert_eq!(unsorted.stops(), &[(0.0, RED), (0.5, GREEN), (1.0, BLUE)]);

    let many: Vec<(f32, Color)> = (0..24).map(|i| (i as f32 / 23.0, RED)).collect();
    assert_eq!(Gradient::linear(0.0, many).stops().len(), MAX_GRADIENT_STOPS);
}

#[test]
fn css_angle_conventions_match_to_top_to_right_and_to_bottom() {
    let bounds = [10.0, 20.0, 100.0, 40.0];

    // 0 rad = to top: bottom edge is stop 0, top edge is stop 1.
    let to_top = Gradient::linear(0.0, [(0.0, RED), (0.5, GREEN), (1.0, BLUE)]);
    let bottom = to_top.sample_box([60.0, 60.0], bounds, false);
    let mid = to_top.sample_box([60.0, 40.0], bounds, false);
    let top = to_top.sample_box([60.0, 20.0], bounds, false);
    assert!((bottom[0] - 1.0).abs() < 1e-4 && bottom[2].abs() < 1e-4);
    assert!((mid[1] - 1.0).abs() < 1e-4);
    assert!((top[2] - 1.0).abs() < 1e-4 && top[0].abs() < 1e-4);

    // Horizontal (PI/2 = to right): left edge is RED, right edge is BLUE.
    let horiz = Gradient::horizontal(RED, BLUE);
    assert!((horiz.angle() - FRAC_PI_2).abs() < 1e-6);
    let left = horiz.sample_box([10.0, 40.0], bounds, false);
    let right = horiz.sample_box([110.0, 40.0], bounds, false);
    assert!((left[0] - 1.0).abs() < 1e-4 && left[2].abs() < 1e-4);
    assert!((right[2] - 1.0).abs() < 1e-4 && right[0].abs() < 1e-4);

    // Vertical (PI = to bottom): top edge is RED, bottom edge is BLUE.
    let vert = Gradient::vertical(RED, BLUE);
    assert!((vert.angle() - PI).abs() < 1e-6);
    let v_top = vert.sample_box([60.0, 20.0], bounds, false);
    let v_bot = vert.sample_box([60.0, 60.0], bounds, false);
    assert!((v_top[0] - 1.0).abs() < 1e-4);
    assert!((v_bot[2] - 1.0).abs() < 1e-4);

    // linear_deg(90.0) matches horizontal.
    let deg = Gradient::linear_deg(90.0, [(0.0, RED), (1.0, BLUE)]);
    assert_eq!(deg.sample_box([10.0, 40.0], bounds, true), horiz.sample_box([10.0, 40.0], bounds, true));
}

#[test]
fn mirror_x_reverses_horizontal_ramp_and_hash_matches_eq() {
    let mut g = Gradient::horizontal(RED, BLUE);
    g.mirror_x();
    let bounds = [0.0, 0.0, 100.0, 20.0];
    let left = g.sample_box([0.0, 10.0], bounds, false);
    let right = g.sample_box([100.0, 10.0], bounds, false);
    assert!((left[2] - 1.0).abs() < 1e-4 && left[0].abs() < 1e-4);
    assert!((right[0] - 1.0).abs() < 1e-4 && right[2].abs() < 1e-4);

    let a = Gradient::linear(-0.0, [(-0.0, RED), (1.0, BLUE)]);
    let b = Gradient::linear(0.0, [(0.0, RED), (1.0, BLUE)]);
    assert_eq!(a, b);
    let hash_of = |x: &Gradient| {
        let mut h = DefaultHasher::new();
        x.hash(&mut h);
        h.finish()
    };
    assert_eq!(hash_of(&a), hash_of(&b));
}

#[test]
fn premultiplied_transparent_stop_interpolates_without_dark_fringe() {
    let g = Gradient::horizontal(RED, BLUE.alpha(0.0));
    let mid = g.sample(0.5, false);
    assert!((mid[0] - 0.5).abs() < 1e-5);
    assert!(mid[1].abs() < 1e-5);
    assert!(mid[2].abs() < 1e-5);
    assert!((mid[3] - 0.5).abs() < 1e-5);
}
