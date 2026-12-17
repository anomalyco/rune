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

#[test]
fn kit_rules_normalizes_non_finite_fields_before_clamping() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let raw = Effect {
            opacity: bad,
            scale: bad,
            anchor: Vec2::new(bad, bad),
            offset: Vec2::new(bad, 0.0),
            offset_fraction: Vec2::new(0.0, bad),
            blur: 2.0,
            reveal: Some(Reveal { edge: Edge::Top, feather: bad }),
            small_scale: false,
            draw: bad,
            opacity_window: (bad, bad),
        };
        let ruled = raw.kit_rules(false);
        assert_eq!(ruled.opacity, 1.0, "bad={bad:?}");
        assert_eq!(ruled.scale, 1.0, "bad={bad:?}");
        assert_eq!(ruled.anchor, Vec2::new(0.5, 0.5), "bad={bad:?}");
        assert_eq!(ruled.offset, Vec2::ZERO, "bad={bad:?}");
        assert_eq!(ruled.offset_fraction, Vec2::ZERO, "bad={bad:?}");
        assert_eq!(ruled.blur, 2.0, "non-finite offset must normalize before travels()");
        assert_eq!(ruled.draw, 1.0, "bad={bad:?}");
        assert_eq!(ruled.reveal.unwrap().feather, 0.0, "bad={bad:?}");
        assert_eq!(ruled.opacity_window, (0.0, 1.0), "bad={bad:?}");
        assert_eq!(Effect { blur: bad, ..Effect::IDENTITY }.kit_rules(false).blur, 0.0);
        assert_eq!(Effect { opacity: bad, ..Effect::IDENTITY }.kit_rules(true).opacity, 0.0);
    }
    assert_eq!(Effect { scale: 0.2, small_scale: true, ..Effect::IDENTITY }.kit_rules(false).scale, SMALL_SCALE_FLOOR);
}

#[test]
fn combined_guards_zero_times_non_finite_against_nan() {
    let zero = Effect { opacity: 0.0, scale: 0.0, draw: 0.0, ..Effect::IDENTITY };
    for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        let other = Effect { opacity: bad, scale: bad, draw: bad, ..Effect::IDENTITY };
        for combined in [zero.combined(other), other.combined(zero)] {
            assert_eq!(combined.opacity, 0.0, "bad={bad:?}");
            assert_eq!(combined.scale, 0.0, "bad={bad:?}");
            assert_eq!(combined.draw, 0.0, "bad={bad:?}");
            let ruled = combined.kit_rules(false);
            assert_eq!(ruled.opacity, 0.0);
            assert_eq!(ruled.scale, 0.9);
            assert_eq!(ruled.draw, 0.0);
        }
    }
    assert_eq!(Effect::opacity(0.5).combined(Effect::opacity(f32::INFINITY)).opacity, 0.5);
}
