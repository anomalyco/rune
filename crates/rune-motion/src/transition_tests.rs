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

#[test]
fn fade_last_sets_removal_window_and_clamps_edge_inputs() {
    let t = Transition::move_edge(Edge::Leading).fade_last(0.01);
    assert_eq!(t.insertion.opacity_window, (0.0, 1.0));
    assert_eq!(t.removal.opacity_window, (0.0, 0.01));
    let rem = t.removal.kit_rules(true);
    assert_eq!(rem.opacity, 0.0);
    assert_eq!(rem.opacity_window, (0.0, 0.01));

    for (input, expected) in [
        (0.0, (0.0, MIN_OPACITY_WINDOW)),
        (-0.5, (0.0, MIN_OPACITY_WINDOW)),
        (f32::NEG_INFINITY, (0.0, MIN_OPACITY_WINDOW)),
        (1e-6, (0.0, MIN_OPACITY_WINDOW)),
        (0.25, (0.0, 0.25)),
        (1.0, (0.0, 1.0)),
        (2.5, (0.0, 1.0)),
        (f32::INFINITY, (0.0, 1.0)),
        (f32::NAN, (0.0, 1.0)),
    ] {
        let built = Transition::move_edge(Edge::Leading).fade_last(input);
        assert_eq!(built.removal.opacity_window, expected, "input {input}");
        let ruled = built.removal.kit_rules(true);
        assert_eq!(ruled.opacity_window, expected, "kit_rules for input {input}");
        assert_eq!(ruled.opacity, 0.0);
    }

    let combined = Transition::move_edge(Edge::Leading).fade_last(0.01).combined(Transition::offset(8.0, 0.0));
    assert_eq!(combined.removal.opacity_window, (0.0, 0.01));
    let asym = Transition::asymmetric(Transition::opacity(), Transition::slide().fade_last(0.02));
    assert_eq!(asym.removal.opacity_window, (0.0, 0.02));
}
