use rune_motion::prelude::*;
use rune_motion::{CubicBezier, Effect, Phase, PropClass, REDUCED_FADE, StepPosition};

fn box_spec(x: f32, y: f32, w: f32, h: f32) -> NodeSpec {
    NodeSpec::new(Rect::new(x, y, w, h))
}

fn assert_near(actual: f32, expected: f32, tol: f32, msg: &str) {
    assert!((actual - expected).abs() <= tol, "{msg}: actual={actual}, expected={expected}, tol={tol}");
}

#[test]
fn anim_defaults_do_not_preserve_reduced_easing() {
    assert!(!Anim::INSTANT.preserve_reduced_easing);
    assert!(!Anim::new(Curve::tween(0.18, Easing::EASE_OUT)).preserve_reduced_easing);
    assert!(!Curve::tween_proportional(0.12, Easing::EASE_OUT).preserve_reduced_easing);
    let opted = Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing();
    assert!(opted.preserve_reduced_easing);
    assert_eq!(opted.curve, Curve::tween(0.18, Easing::EASE_OUT));
    assert_eq!(opted.delay, 0.0);
    assert_eq!(opted.blend, Blend::Auto);
}

#[test]
fn default_prop_class_reduce_is_unchanged() {
    for class in [PropClass::Opacity, PropClass::Color, PropClass::Presence] {
        assert_eq!(class.reduce(Curve::Instant), Curve::Instant);
        assert_eq!(class.reduce(Curve::tween(0.0, Easing::EASE_OUT)), Curve::Instant);
        assert_eq!(class.reduce(Curve::tween(-0.1, Easing::EASE_OUT)), Curve::Instant);
        assert_eq!(class.reduce(Curve::tween(f32::NAN, Easing::EASE_OUT)), Curve::Instant);
        assert_eq!(class.reduce(Curve::Spring(Spring::NONE)), Curve::Instant);
        assert_eq!(class.reduce(Curve::Spring(Spring::SMOOTH)), REDUCED_FADE);
        assert_eq!(class.reduce(Curve::tween(0.08, Easing::EASE_OUT)), Curve::ease_in_out(0.08));
        assert_eq!(class.reduce(Curve::tween(0.18, Easing::EASE_OUT)), REDUCED_FADE);
        assert_eq!(class.reduce(Curve::tween(0.50, Easing::EASE_OUT)), REDUCED_FADE);
        assert_eq!(class.reduce(Curve::tween(f32::INFINITY, Easing::LINEAR)), REDUCED_FADE);
        assert_eq!(class.reduce(Curve::Hermite { duration: 0.1, end_velocity: 2.0 }), Curve::ease_in_out(0.1));
        assert_eq!(class.reduce(Curve::Hermite { duration: 0.4, end_velocity: 2.0 }), REDUCED_FADE);
        assert_eq!(class.reduce(Curve::Decay(Decay::IOS_NORMAL)), Curve::Decay(Decay::IOS_NORMAL));
    }
    for class in [PropClass::Spatial, PropClass::Scale, PropClass::Rotation, PropClass::Shape, PropClass::Blur] {
        assert_eq!(class.reduce(Curve::tween(0.18, Easing::EASE_OUT)), Curve::Instant);
        assert_eq!(class.reduce(Curve::Spring(Spring::SMOOTH)), Curve::Instant);
    }
    for class in [PropClass::Gesture, PropClass::Other] {
        let c = Curve::tween(0.4, Easing::EASE_OUT);
        assert_eq!(class.reduce(c), c);
    }
}

#[test]
fn easing_is_monotonic_unit_accepts_smooth_unit_curves_and_rejects_overshoot_steps_and_dips() {
    let monotonic = [
        Easing::LINEAR,
        Easing::EASE,
        Easing::EASE_IN,
        Easing::EASE_OUT,
        Easing::EASE_IN_OUT,
        Easing::ENTER,
        Easing::EXIT,
        Easing::DRAW_ON,
        Easing::cubic(0.16, 1.0, 0.3, 1.0),
        // Exact tangent y'(0.5) == 0: monotonic on [0, 1].
        Easing::cubic(0.2, 1.0, 0.8, 0.0),
        // Control point y1 > 1 that still has strictly positive derivative y'(t) > 0 everywhere.
        Easing::cubic(0.2, 1.05, 0.4, 0.6),
        Easing::Piecewise(&[]),
        Easing::Piecewise(&[[0.0, 0.0], [0.25, 0.6], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [0.5, 0.5], [0.5, 0.5], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.2, 0.0], [0.8, 1.0]]),
    ];
    for e in monotonic {
        assert!(e.is_monotonic_unit(), "expected monotonic: {e:?}");
        let mut prev = e.eval(0.0);
        assert_near(prev, 0.0, 1e-6, "starts at 0");
        for i in 1..=200 {
            let x = i as f32 / 200.0;
            let y = e.eval(x);
            assert!(y >= prev - 1e-5, "non-monotonic sample for {e:?} at x={x}: {y} < {prev}");
            assert!((-1e-5..=1.0 + 1e-5).contains(&y), "out of [0, 1] for {e:?} at x={x}: {y}");
            prev = y;
        }
        assert_near(prev, 1.0, 1e-6, "ends at 1");
    }

    let rejected = [
        Easing::OVERSHOOT,
        Easing::cubic(0.2, 1.01, 0.8, 1.0),
        Easing::cubic(0.6, -0.28, 0.735, 0.045),
        Easing::cubic(0.2, 0.0, 0.4, 1.2),
        Easing::cubic(0.2, 1.2, 0.8, 0.0),
        Easing::cubic(0.2, 1.5, 0.8, -0.5),
        Easing::CubicBezier(CubicBezier { x1: -0.1, y1: 0.0, x2: 0.5, y2: 1.0 }),
        Easing::CubicBezier(CubicBezier { x1: 0.2, y1: 0.0, x2: 1.1, y2: 1.0 }),
        Easing::CubicBezier(CubicBezier { x1: f32::NAN, y1: 0.0, x2: 0.5, y2: 1.0 }),
        Easing::CubicBezier(CubicBezier { x1: 0.2, y1: f32::INFINITY, x2: 0.5, y2: 1.0 }),
        Easing::Steps(4, StepPosition::Start),
        Easing::Steps(4, StepPosition::End),
        Easing::Steps(4, StepPosition::None),
        Easing::Steps(4, StepPosition::Both),
        Easing::Piecewise(&[[0.0, 0.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [0.5, 1.2], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [0.5, -0.1], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [0.3, 0.7], [0.6, 0.5], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.5, 0.0], [0.5, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.2], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [1.0, 0.8]]),
        Easing::Piecewise(&[[-0.2, 0.0], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [1.2, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [0.7, 0.5], [0.4, 0.8], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [0.5, f32::NAN], [1.0, 1.0]]),
    ];
    for e in rejected {
        assert!(!e.is_monotonic_unit(), "expected rejection: {e:?}");
    }
}

#[test]
fn reduce_preserving_easing_caps_duration_guards_easing_and_reduces_other_classes() {
    for class in [PropClass::Opacity, PropClass::Presence] {
        assert_eq!(class.reduce_preserving_easing(Curve::Instant), Curve::Instant);
        assert_eq!(class.reduce_preserving_easing(Curve::tween(0.0, Easing::EASE_OUT)), Curve::Instant);
        assert_eq!(class.reduce_preserving_easing(Curve::tween(-0.2, Easing::EASE_OUT)), Curve::Instant);
        assert_eq!(class.reduce_preserving_easing(Curve::tween(f32::NAN, Easing::EASE_OUT)), Curve::Instant);
        assert_eq!(class.reduce_preserving_easing(Curve::Spring(Spring::NONE)), Curve::Instant);

        // Monotonic tweens keep their easing and cap duration at 0.18 s.
        assert_eq!(
            class.reduce_preserving_easing(Curve::tween(0.10, Easing::EASE_OUT)),
            Curve::tween(0.10, Easing::EASE_OUT)
        );
        assert_eq!(
            class.reduce_preserving_easing(Curve::tween(0.18, Easing::EASE_OUT)),
            Curve::tween(0.18, Easing::EASE_OUT)
        );
        assert_eq!(
            class.reduce_preserving_easing(Curve::tween(0.50, Easing::EASE_OUT)),
            Curve::tween(0.18, Easing::EASE_OUT)
        );
        assert_eq!(
            class.reduce_preserving_easing(Curve::tween(f32::INFINITY, Easing::LINEAR)),
            Curve::tween(0.18, Easing::LINEAR)
        );

        // Non-monotonic / stepped easings fall back to EASE_IN_OUT (still capping duration).
        assert_eq!(
            class.reduce_preserving_easing(Curve::tween(0.12, Easing::OVERSHOOT)),
            Curve::ease_in_out(0.12)
        );
        assert_eq!(
            class.reduce_preserving_easing(Curve::tween(0.50, Easing::OVERSHOOT)),
            REDUCED_FADE
        );
        assert_eq!(
            class.reduce_preserving_easing(Curve::tween(0.14, Easing::Steps(4, StepPosition::End))),
            Curve::ease_in_out(0.14)
        );

        // Non-tween curves match default `reduce`.
        assert_eq!(class.reduce_preserving_easing(Curve::Spring(Spring::SMOOTH)), REDUCED_FADE);
        assert_eq!(
            class.reduce_preserving_easing(Curve::Hermite { duration: 0.1, end_velocity: 1.0 }),
            Curve::ease_in_out(0.1)
        );
        assert_eq!(
            class.reduce_preserving_easing(Curve::Decay(Decay::IOS_FAST)),
            Curve::Decay(Decay::IOS_FAST)
        );
    }

    // Color still rewrites to EASE_IN_OUT.
    assert_eq!(
        PropClass::Color.reduce_preserving_easing(Curve::tween(0.12, Easing::EASE_OUT)),
        Curve::ease_in_out(0.12)
    );
    assert_eq!(
        PropClass::Color.reduce_preserving_easing(Curve::tween(0.40, Easing::EASE_OUT)),
        REDUCED_FADE
    );

    // Spatial / transform / shape / blur still jump immediately.
    for class in [PropClass::Spatial, PropClass::Scale, PropClass::Rotation, PropClass::Shape, PropClass::Blur] {
        assert_eq!(class.reduce_preserving_easing(Curve::tween(0.18, Easing::EASE_OUT)), Curve::Instant);
        assert_eq!(class.reduce_preserving_easing(Curve::linear(0.10)), Curve::Instant);
    }

    // Gesture / Other pass through untouched.
    for class in [PropClass::Gesture, PropClass::Other] {
        let c = Curve::tween(0.45, Easing::OVERSHOOT);
        assert_eq!(class.reduce_preserving_easing(c), c);
    }
}

#[test]
fn effect_is_opacity_only_classification() {
    assert!(Effect::opacity(0.0).is_opacity_only());
    assert!(Effect::opacity(0.4).is_opacity_only());
    assert!(Effect { opacity: 0.0, anchor: Vec2::new(0.0, 1.0), small_scale: true, ..Effect::IDENTITY }.is_opacity_only());
    assert!(!Effect::IDENTITY.is_opacity_only());
    assert!(!Effect { opacity: f32::NAN, ..Effect::IDENTITY }.is_opacity_only());
    assert!(!Transition::scale(0.96).insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::offset(0.0, 8.0).combined(Transition::opacity()).insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::move_edge(Edge::Top).insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::push(Edge::Bottom).insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::roll(Edge::Top).insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::slide().insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::blur(2.0).insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::blur_replace().insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::reveal(Edge::Leading).insertion.kit_rules(false).is_opacity_only());
    assert!(!Transition::draw().insertion.kit_rules(false).is_opacity_only());
}

#[test]
fn issue_3912_opacity_only_entrance_keeps_opt_in_easing_under_reduce_motion() {
    let mut s = Scene::new();
    s.set_reduced_motion(true);
    s.frame_at(0.0);

    let default_id = NodeId(1);
    let opt_in_id = NodeId(2);
    let sibling_spatial_id = NodeId(3);

    s.insert(sibling_spatial_id, box_spec(0.0, 0.0, 40.0, 40.0), Mount::Initial);
    s.frame_at(0.0);

    // Default behavior (no opt-in): 180 ms EASE_OUT rewrites to 180 ms EASE_IN_OUT.
    s.set_transition_motion(default_id, Curve::tween(0.18, Easing::EASE_OUT), Anim::INSTANT);
    s.insert(default_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);

    // Opt-in behavior: 180 ms EASE_OUT stays 180 ms EASE_OUT for opacity-only entrance.
    s.set_transition_motion(
        opt_in_id,
        Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing(),
        Anim::INSTANT,
    );
    s.insert(opt_in_id, box_spec(50.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);

    // Sibling spatial/transform animation in the same commit still snaps instantly even with opt-in.
    s.set_frame(
        sibling_spatial_id,
        Rect::new(120.0, 40.0, 80.0, 40.0),
        LayoutAnim::new(Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing()),
    );
    s.animate(sibling_spatial_id, prop::SCALE, 1.25, Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing());
    s.animate(sibling_spatial_id, prop::ROTATION, 0.5, Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing());

    s.frame_at(0.0);
    let sib = s.presented(sibling_spatial_id).unwrap();
    assert_eq!(sib.rect, Rect::new(120.0, 40.0, 80.0, 40.0));
    assert_near(sib.transform.scale.x, 1.25, 1e-6, "sibling scale.x snaps under reduce motion");
    assert_near(sib.transform.scale.y, 1.25, 1e-6, "sibling scale.y snaps under reduce motion");
    assert_near(sib.transform.rotate, 0.5, 1e-6, "sibling rotation snaps under reduce motion");

    // Quarter-way (45 ms): EASE_OUT (~0.409) vs EASE_IN_OUT (~0.129).
    s.frame_at(0.045);
    assert_near(s.presented(default_id).unwrap().opacity, Easing::EASE_IN_OUT.eval(0.25), 1e-3, "default 25%");
    assert_near(s.presented(opt_in_id).unwrap().opacity, Easing::EASE_OUT.eval(0.25), 1e-3, "opt-in 25%");

    // Halfway (90 ms): EASE_OUT (~0.684) vs EASE_IN_OUT (0.500).
    s.frame_at(0.09);
    assert_near(s.presented(default_id).unwrap().opacity, Easing::EASE_IN_OUT.eval(0.5), 1e-3, "default 50%");
    assert_near(s.presented(opt_in_id).unwrap().opacity, Easing::EASE_OUT.eval(0.5), 1e-3, "opt-in 50%");

    // Settled by 180 ms.
    s.frame_at(0.181);
    assert_near(s.presented(default_id).unwrap().opacity, 1.0, 1e-4, "default settled");
    assert_near(s.presented(opt_in_id).unwrap().opacity, 1.0, 1e-4, "opt-in settled");
    assert_eq!(s.phase(opt_in_id), Some(Phase::Present));

    // Exit stays instant as requested.
    s.remove(opt_in_id);
    s.frame_at(0.182);
    assert!(!s.contains(opt_in_id));
}

#[test]
fn scene_caps_long_duration_keeps_short_duration_and_supports_delay_and_partial_opacity() {
    let mut s = Scene::new();
    s.set_reduced_motion(true);
    s.frame_at(0.0);

    let long_id = NodeId(10);
    s.set_transition_motion(long_id, Curve::tween(0.60, Easing::EASE_OUT).preserve_reduced_easing(), Anim::INSTANT);
    s.insert(long_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);

    let short_id = NodeId(11);
    s.set_transition_motion(short_id, Curve::tween(0.10, Easing::EASE_OUT).preserve_reduced_easing(), Anim::INSTANT);
    s.insert(short_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);

    let partial_id = NodeId(12);
    let partial_tr = Transition { insertion: Effect::opacity(0.2), ..Transition::opacity() };
    s.set_transition_motion(partial_id, Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing(), Anim::INSTANT);
    s.insert(partial_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(partial_tr), Mount::Animated);

    let delayed_id = NodeId(13);
    s.set_transition_motion(
        delayed_id,
        Curve::tween(0.10, Easing::EASE_OUT).preserve_reduced_easing(),
        Anim::INSTANT,
    );
    s.insert_delayed(delayed_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated, 0.05);

    s.frame_at(0.05);
    assert_near(s.presented(short_id).unwrap().opacity, Easing::EASE_OUT.eval(0.5), 1e-3, "short 50% at 50 ms");
    assert_near(s.presented(delayed_id).unwrap().opacity, 0.0, 1e-4, "delayed still waiting at 50 ms");

    s.frame_at(0.09);
    assert_near(s.presented(long_id).unwrap().opacity, Easing::EASE_OUT.eval(0.5), 1e-3, "long capped to 180 ms");
    let expected_partial = 0.2 + 0.8 * Easing::EASE_OUT.eval(0.5);
    assert_near(s.presented(partial_id).unwrap().opacity, expected_partial, 1e-3, "partial fade uses EASE_OUT");

    s.frame_at(0.10);
    assert_near(s.presented(short_id).unwrap().opacity, 1.0, 1e-4, "short settled at 100 ms");
    assert_near(s.presented(delayed_id).unwrap().opacity, Easing::EASE_OUT.eval(0.5), 1e-3, "delayed 50% at 100 ms");

    s.frame_at(0.181);
    assert_eq!(s.phase(long_id), Some(Phase::Present));
    assert_eq!(s.phase(delayed_id), Some(Phase::Present));
}

#[test]
fn scene_rejects_opt_in_easing_for_non_opacity_transitions_exits_overshoot_and_match_geometry() {
    let mut s = Scene::new();
    s.set_reduced_motion(true);
    s.frame_at(0.0);

    // Non-opacity-only entrances fall back to EASE_IN_OUT (and strip non-opacity fx).
    let non_opacity = [
        (NodeId(20), Transition::scale(0.95)),
        (NodeId(21), Transition::offset(0.0, 12.0).combined(Transition::opacity())),
        (NodeId(22), Transition::blur(2.0)),
        (NodeId(23), Transition::blur_replace()),
        (NodeId(24), Transition::push(Edge::Bottom)),
        (NodeId(25), Transition::reveal(Edge::Top).combined(Transition::opacity())),
        (NodeId(26), Transition::draw().combined(Transition::opacity())),
    ];
    for (id, tr) in non_opacity {
        s.set_transition_motion(id, Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing(), Anim::INSTANT);
        s.insert(id, box_spec(0.0, 0.0, 40.0, 40.0).transition(tr), Mount::Animated);
    }

    // Non-monotonic and stepped easings on opacity-only entrances fall back to EASE_IN_OUT.
    let overshoot_id = NodeId(27);
    s.set_transition_motion(overshoot_id, Curve::tween(0.18, Easing::OVERSHOOT).preserve_reduced_easing(), Anim::INSTANT);
    s.insert(overshoot_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);

    let steps_id = NodeId(28);
    s.set_transition_motion(
        steps_id,
        Curve::tween(0.18, Easing::Steps(4, StepPosition::End)).preserve_reduced_easing(),
        Anim::INSTANT,
    );
    s.insert(steps_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);

    // Exits always use EASE_IN_OUT even when opt-in is set on the exit anim.
    let exit_id = NodeId(29);
    s.insert(exit_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Initial);
    s.set_transition_motion(
        exit_id,
        Anim::INSTANT,
        Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing(),
    );
    s.remove(exit_id);

    // Matched-geometry fallback crossfade always uses EASE_IN_OUT.
    let match_from = NodeId(30);
    let match_to = NodeId(31);
    s.insert(match_from, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Initial);
    s.set_transition_motion(match_to, Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing(), Anim::INSTANT);
    s.insert(match_to, box_spec(100.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Initial);
    s.frame_at(0.0);
    s.match_geometry(match_from, match_to, LayoutAnim::new(Curve::tween(0.3, Easing::EASE_OUT)));

    s.frame_at(0.045);
    let expected_in_out_25 = Easing::EASE_IN_OUT.eval(0.25);
    for (id, _) in non_opacity {
        let p = s.presented(id).unwrap();
        assert_near(p.opacity, expected_in_out_25, 1e-3, "non-opacity entrance uses EASE_IN_OUT");
        assert_near(p.transform.scale.x, 1.0, 1e-6, "non-opacity scale.x stripped");
        assert_near(p.transform.scale.y, 1.0, 1e-6, "non-opacity scale.y stripped");
        assert_eq!(p.rect, Rect::new(0.0, 0.0, 40.0, 40.0), "non-opacity offset stripped");
        assert_near(p.blur, 0.0, 1e-6, "non-opacity blur stripped");
    }
    assert_near(s.presented(overshoot_id).unwrap().opacity, expected_in_out_25, 1e-3, "overshoot falls back");
    assert_near(s.presented(steps_id).unwrap().opacity, expected_in_out_25, 1e-3, "steps falls back");
    assert_near(s.presented(exit_id).unwrap().opacity, 1.0 - expected_in_out_25, 1e-3, "exit uses EASE_IN_OUT");
    assert_near(s.presented(match_to).unwrap().opacity, expected_in_out_25, 1e-3, "match fallback uses EASE_IN_OUT");
}

#[test]
fn scene_asymmetric_reenter_revive_and_normal_mode() {
    let mut s = Scene::new();
    s.set_reduced_motion(true);
    s.frame_at(0.0);

    // Asymmetric: opacity-only insertion + spatial removal -> enter preserves easing, exit uses EASE_IN_OUT.
    let asym_id = NodeId(40);
    let asym = Transition::asymmetric(Transition::opacity(), Transition::slide());
    s.set_transition_motion(
        asym_id,
        Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing(),
        Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing(),
    );
    s.insert(asym_id, box_spec(0.0, 0.0, 40.0, 40.0).transition(asym), Mount::Animated);
    s.frame_at(0.09);
    assert_near(s.presented(asym_id).unwrap().opacity, Easing::EASE_OUT.eval(0.5), 1e-3, "asym enter uses EASE_OUT");
    s.frame_at(0.20);
    assert_eq!(s.phase(asym_id), Some(Phase::Present));

    // Reenter on opacity-only insertion also preserves easing.
    s.reenter(asym_id);
    s.frame_at(0.29);
    assert_near(s.presented(asym_id).unwrap().opacity, Easing::EASE_OUT.eval(0.5), 1e-3, "reenter uses EASE_OUT");
    s.frame_at(0.40);

    // Exit uses EASE_IN_OUT.
    s.remove(asym_id);
    s.frame_at(0.445);
    assert_near(
        s.presented(asym_id).unwrap().opacity,
        1.0 - Easing::EASE_IN_OUT.eval(0.25),
        1e-3,
        "asym exit uses EASE_IN_OUT",
    );

    // Revive mid-exit: opacity-only preserves EASE_OUT while non-opacity falls back to EASE_IN_OUT.
    let spatial_revive = NodeId(41);
    let opacity_revive = NodeId(43);
    s.insert(spatial_revive, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::scale(0.95)), Mount::Initial);
    s.insert(opacity_revive, box_spec(50.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Initial);
    s.set_transition_motion(
        spatial_revive,
        Curve::tween(0.18, Easing::EASE_OUT).merge().velocity(Velocity::Zero).preserve_reduced_easing(),
        Curve::tween(0.18, Easing::EASE_IN_OUT),
    );
    s.set_transition_motion(
        opacity_revive,
        Curve::tween(0.18, Easing::EASE_OUT).merge().velocity(Velocity::Zero).preserve_reduced_easing(),
        Curve::tween(0.18, Easing::EASE_IN_OUT),
    );
    s.frame_at(0.50);
    s.remove(spatial_revive);
    s.remove(opacity_revive);
    s.frame_at(0.59); // halfway out -> opacity 0.5
    assert_near(s.presented(spatial_revive).unwrap().opacity, 0.5, 1e-3, "spatial halfway exiting");
    assert_near(s.presented(opacity_revive).unwrap().opacity, 0.5, 1e-3, "opacity halfway exiting");
    s.insert(spatial_revive, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::scale(0.95)), Mount::Animated);
    s.insert(opacity_revive, box_spec(50.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);
    s.frame_at(0.68); // +0.09 s = 50% of 0.18 s merged revive from 0.5 -> 1.0
    assert_near(
        s.presented(spatial_revive).unwrap().opacity,
        0.5 + 0.5 * Easing::EASE_IN_OUT.eval(0.5),
        1e-3,
        "spatial revive uses EASE_IN_OUT",
    );
    assert_near(
        s.presented(opacity_revive).unwrap().opacity,
        0.5 + 0.5 * Easing::EASE_OUT.eval(0.5),
        1e-3,
        "opacity-only revive preserves EASE_OUT",
    );

    // Normal mode (reduced_motion = false): opt-in flag is a no-op; duration & overshoot stay intact.
    let mut normal = Scene::new();
    normal.frame_at(0.0);
    let nid = NodeId(42);
    normal.set_transition_motion(nid, Curve::tween(0.50, Easing::EASE_OUT).preserve_reduced_easing(), Anim::INSTANT);
    normal.insert(nid, box_spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);
    normal.frame_at(0.25);
    assert_eq!(normal.phase(nid), Some(Phase::Entering));
    assert_near(normal.presented(nid).unwrap().opacity, Easing::EASE_OUT.eval(0.5), 1e-3, "normal mode un-capped");
}

#[test]
fn store_opacity_preserves_monotonic_easing_and_piecewise_while_leaving_defaults_intact() {
    let mut store = AnimationStore::new();
    store.set_reduced_motion(true);

    let a = NodeId(1);
    let b = NodeId(2);
    let c = NodeId(3);
    let d = NodeId(4);
    store.set(a, prop::OPACITY, 0.0);
    store.set(b, prop::OPACITY, 0.0);
    store.set(c, prop::OPACITY, 0.0);
    store.set(d, prop::FILL, Color::hex(0x000000));

    // Default opacity tween -> EASE_IN_OUT.
    store.animate(a, prop::OPACITY, 1.0, Curve::tween(0.18, Easing::EASE_OUT));
    // Opt-in opacity tween with monotonic proportional easing -> keeps EASE_OUT, capped at 0.18 s.
    let id_b = store.animate(
        b,
        prop::OPACITY,
        1.0,
        Curve::tween_proportional(0.40, Easing::EASE_OUT).preserve_reduced_easing(),
    );
    assert_near(store.logical_end(id_b).unwrap() as f32, 0.18, 1e-4, "store caps duration at 0.18 s");
    // Opt-in monotonic piecewise easing -> preserved.
    let pw = Easing::Piecewise(&[[0.0, 0.0], [0.25, 0.7], [1.0, 1.0]]);
    store.animate(c, prop::OPACITY, 1.0, Curve::tween(0.16, pw).preserve_reduced_easing());
    // Color with opt-in -> still rewritten to EASE_IN_OUT.
    store.animate(d, prop::FILL, Color::hex(0xffffff), Curve::tween(0.18, Easing::EASE_OUT).preserve_reduced_easing());

    store.tick_at(0.04);
    assert_near(store.get(c, prop::OPACITY).unwrap(), 0.7, 1e-3, "monotonic piecewise preserved at 25%");

    store.tick_at(0.045);
    assert_near(store.get(a, prop::OPACITY).unwrap(), Easing::EASE_IN_OUT.eval(0.25), 1e-3, "default opacity");
    assert_near(store.get(b, prop::OPACITY).unwrap(), Easing::EASE_OUT.eval(0.25), 1e-3, "opt-in opacity");

    // Color lane blends in OKLab using EASE_IN_OUT(0.25) (~0.129), not EASE_OUT(0.25) (~0.409).
    let fill = store.get(d, prop::FILL).unwrap();
    let expected_l = Easing::EASE_IN_OUT.eval(0.25);
    let actual_l = rune_motion::linear_to_oklab(rune_motion::srgb_decode(fill.r), rune_motion::srgb_decode(fill.g), rune_motion::srgb_decode(fill.b))[0];
    assert_near(actual_l, expected_l, 2e-2, "color still uses EASE_IN_OUT");
}
