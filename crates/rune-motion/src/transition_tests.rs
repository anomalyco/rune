use super::*;

#[test]
fn kit_rules_repairs_an_invalid_opacity_window() {
    let window = |w: (f32, f32)| Effect { opacity: 0.0, opacity_window: w, ..Effect::IDENTITY }.kit_rules(false).opacity_window;
    assert_eq!(window((f32::NAN, 1.0)), (0.0, 1.0));
    assert_eq!(window((0.2, f32::INFINITY)), (0.0, 1.0));
    assert_eq!(window((-0.5, 1.5)), (0.0, 1.0));
    assert_eq!(window((0.8, 0.2)), (0.0, 1.0));
    assert_eq!(window((0.5, 0.5)), (0.0, 1.0));
    assert_eq!(window((0.3, 0.9)), (0.3, 0.9));
}

#[test]
fn a_fade_window_without_a_fade_shows_nothing() {
    assert!(Effect { opacity_window: (0.45, 1.0), ..Effect::IDENTITY }.shows_nothing());
    assert!(!Effect { opacity: 0.0, opacity_window: (0.45, 1.0), ..Effect::IDENTITY }.shows_nothing());
}
