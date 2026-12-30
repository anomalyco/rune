use super::*;
use crate::transition::{Edge, Transition};

fn roll() -> Transition {
    let t = Transition::roll(Edge::Top);
    Transition { insertion: t.insertion.kit_rules(false), removal: t.removal.kit_rules(true), ..t }
}

fn opacity(state: &Presence, p: f32) -> f32 {
    let (at0, at1) = state.pair();
    lerp_fx(at0, at1, p)[0]
}

fn retires(acts: Acts) -> bool {
    acts.into_iter().any(|a| matches!(a, Act::Retire))
}

#[test]
fn roll_exit_mid_entrance_keeps_opacity_continuous() {
    let t = roll();
    let mut state = Presence::LANDED;
    let mut generation = 0;
    step(&mut state, &mut generation, Event::Mount { ins: t.insertion, animate: true, entrance: Anim::INSTANT, fx_entrance: None });
    for p in [0.2, 0.5, 0.7, 0.95] {
        let mut s = state;
        let before = opacity(&s, p);
        step(&mut s, &mut generation, Event::Exit { p, p_fx: p, rem: t.removal, exit: Anim::INSTANT, fx_exit: None });
        assert!(s.exiting());
        let after = opacity(&s, p);
        assert!((after - before).abs() < 1e-4, "p {p}: {before} -> {after}");
    }
}

#[test]
fn roll_revive_mid_exit_keeps_opacity_continuous() {
    let t = roll();
    let mut state = Presence::LANDED;
    let mut generation = 0;
    step(&mut state, &mut generation, Event::Mount { ins: t.insertion, animate: false, entrance: Anim::INSTANT, fx_entrance: None });
    step(&mut state, &mut generation, Event::Exit { p: 1.0, p_fx: 1.0, rem: t.removal, exit: Anim::INSTANT, fx_exit: None });
    for p in [0.35, 0.6, 0.9] {
        let mut s = state;
        let before = opacity(&s, p);
        step(&mut s, &mut generation, Event::Revive { p, p_fx: p, ins: t.insertion, entrance: Anim::INSTANT, fx_entrance: None });
        assert!(s.entering());
        let after = opacity(&s, p);
        assert!((after - before).abs() < 1e-4, "p {p}: {before} -> {after}");
    }
}

#[test]
fn faded_retires_a_roll_exit_once_its_window_has_closed() {
    let t = roll();
    let mut state = Presence::LANDED;
    let mut generation = 0;
    step(&mut state, &mut generation, Event::Mount { ins: t.insertion, animate: false, entrance: Anim::INSTANT, fx_entrance: None });
    step(&mut state, &mut generation, Event::Exit { p: 1.0, p_fx: 1.0, rem: t.removal, exit: Anim::INSTANT, fx_exit: None });
    assert!(retires(step(&mut state, &mut generation, Event::Faded { p: 0.29 })));
    assert!(!retires(step(&mut state, &mut generation, Event::Faded { p: 0.6 })));
}

#[test]
fn reduced_sample_keeps_a_stationary_crossfade_whole() {
    let t = roll();
    let ins = fx_of(&t.insertion);
    let rem = fx_of(&t.removal);
    for p in [0.0, 0.1, 0.3, 0.5, 0.8, 1.0] {
        let incoming = sample_fx(&ins, &FX_ID, p, true);
        let outgoing = sample_fx(&rem, &FX_ID, 1.0 - p, true);
        assert!((incoming[0] + outgoing[0] - 1.0).abs() < 1e-6, "p {p}");
        assert_eq!(&incoming[1..], &FX_ID[1..]);
    }
}

#[test]
fn lerp_fx_is_exact_at_both_ends() {
    let mut a = FX_ID;
    a[0] = 0.0;
    for (lo, hi) in [(0.45, 1.0), (0.0, 0.3), (1.0, 1.0), (0.5, 0.5)] {
        a[9] = lo;
        a[10] = hi;
        assert_eq!(lerp_fx(&a, &FX_ID, 0.0)[0], 0.0, "({lo}, {hi})");
        assert_eq!(lerp_fx(&a, &FX_ID, 1.0)[0], 1.0, "({lo}, {hi})");
    }
    a[9] = 0.45;
    a[10] = 1.0;
    assert_eq!(lerp_fx(&a, &FX_ID, 0.4)[0], 0.0);
}

#[test]
fn move_edge_fade_last_stays_opaque_across_travel_and_fades_at_end() {
    let t = Transition::move_edge(Edge::Leading).fade_last(0.01);
    let ins = t.insertion.kit_rules(false);
    let rem = t.removal.kit_rules(true);

    let mut state = Presence::LANDED;
    let mut generation = 0;
    step(&mut state, &mut generation, Event::Mount { ins, animate: false, entrance: Anim::INSTANT, fx_entrance: None });
    step(&mut state, &mut generation, Event::Exit { p: 1.0, p_fx: 1.0, rem, exit: Anim::INSTANT, fx_exit: None });

    for p in [1.0, 0.9, 0.5, 0.1, 0.02, 0.01] {
        assert_eq!(opacity(&state, p), 1.0, "expected full opacity across travel at p={p}");
        assert!(!retires(step(&mut state, &mut generation, Event::Faded { p })), "must not retire at p={p}");
    }

    let mut prev = 1.0;
    for p in [0.009, 0.007, 0.005, 0.003, 0.001, 0.0] {
        let op = opacity(&state, p);
        assert!(op.is_finite() && (0.0..=1.0).contains(&op), "invalid opacity {op} at p={p}");
        assert!(op < prev, "expected strictly decreasing opacity over final sliver at p={p}: {op} vs {prev}");
        prev = op;
    }
    assert!((opacity(&state, 0.005) - 0.5).abs() < 1e-6);
    assert_eq!(opacity(&state, 0.0), 0.0);
    assert!(retires(step(&mut state, &mut generation, Event::Faded { p: 0.0 })));
}

#[test]
fn fade_last_edge_inputs_never_produce_nan_or_divide_by_zero() {
    for fraction in [0.0, -0.5, -10.0, 1e-6, 0.01, 1.0, 2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let rem = Transition::move_edge(Edge::Leading).fade_last(fraction).removal.kit_rules(true);
        let at0 = fx_of(&rem);
        for p in [0.0, 0.0005, 0.001, 0.005, 0.01, 0.5, 1.0] {
            let op = lerp_fx(&at0, &FX_ID, p)[0];
            assert!(op.is_finite() && (0.0..=1.0).contains(&op), "fraction={fraction}, p={p}, op={op}");
        }
        assert_eq!(lerp_fx(&at0, &FX_ID, 0.0)[0], 0.0, "fraction={fraction} at p=0");
        assert_eq!(lerp_fx(&at0, &FX_ID, 1.0)[0], 1.0, "fraction={fraction} at p=1");
        if fraction <= 0.0 {
            assert_eq!(lerp_fx(&at0, &FX_ID, 0.01)[0], 1.0, "fraction={fraction} stays opaque across travel");
            assert_eq!(lerp_fx(&at0, &FX_ID, 0.5)[0], 1.0, "fraction={fraction} stays opaque at midpoint");
        }
    }
}

#[test]
fn scene_move_edge_fade_last_keeps_exit_opaque_until_leaving_footprint() {
    let mut scene = Scene::new();
    let pane = NodeId(1);
    let rect = Rect::new(0.0, 0.0, 200.0, 400.0);
    scene.set_transition_motion(
        pane,
        Curve::tween(0.2, crate::Easing::LINEAR),
        Curve::tween(0.2, crate::Easing::LINEAR),
    );
    scene.insert(
        pane,
        NodeSpec::new(rect).transition(Transition::move_edge(Edge::Leading).fade_last(0.01)),
        Mount::Initial,
    );
    scene.frame_at(0.0);

    scene.remove(pane);
    for t in [0.05, 0.10, 0.15, 0.19] {
        let out = scene.frame_at(t);
        let p = out.changed.iter().find(|n| n.node == pane).expect("pane presented while sliding out");
        assert_eq!(p.opacity, 1.0, "pane must stay fully opaque while travelling at t={t}");
        assert!(p.rect.x < 0.0, "pane must be translating out through leading edge at t={t}");
        assert!(out.exited.is_empty(), "pane must not exit before leaving its footprint at t={t}");
    }

    // Inside the final 1% of the 0.2s linear tween (0.198..0.200), opacity drops smoothly.
    let out = scene.frame_at(0.199);
    let p = out.changed.iter().find(|n| n.node == pane).expect("pane still fading in final sliver");
    assert!(p.opacity > 0.0 && p.opacity < 1.0, "expected partial fade in final sliver, got {}", p.opacity);

    let out = scene.frame_at(0.201);
    assert_eq!(out.exited, &[pane]);
}

#[test]
fn split_presence_exit_and_revive_keep_spatial_and_effects_continuous() {
    let t = Transition::blur_replace();
    let ins = t.insertion.kit_rules(false);
    let rem = t.removal.kit_rules(true);
    let mut state = Presence::LANDED;
    let mut generation = 0;
    step(
        &mut state,
        &mut generation,
        Event::Mount { ins, animate: true, entrance: Anim::INSTANT, fx_entrance: Some(Anim::INSTANT) },
    );
    for (p, p_fx) in [(0.25, 0.9), (0.8, 0.3), (0.5, 1.0), (1.0, 0.4)] {
        let mut s = state;
        let (a, b) = s.pair();
        let before = lerp_fx_split(a, b, p, p_fx);
        step(
            &mut s,
            &mut generation,
            Event::Exit { p, p_fx, rem, exit: Anim::INSTANT, fx_exit: Some(Anim::INSTANT) },
        );
        assert!(s.exiting());
        let (a2, b2) = s.pair();
        let after = lerp_fx_split(a2, b2, p, p_fx);
        for k in [0, 1, 6] {
            assert!((after[k] - before[k]).abs() < 1e-4, "exit ({p},{p_fx}) lane {k}: {} -> {}", before[k], after[k]);
        }
        // Revive mid-exit at divergent progress values.
        let (rp, rp_fx) = (0.7, 0.25);
        let before_rev = lerp_fx_split(a2, b2, rp, rp_fx);
        step(
            &mut s,
            &mut generation,
            Event::Revive { p: rp, p_fx: rp_fx, ins, entrance: Anim::INSTANT, fx_entrance: Some(Anim::INSTANT) },
        );
        assert!(s.entering());
        let (a3, b3) = s.pair();
        let after_rev = lerp_fx_split(a3, b3, rp, rp_fx);
        for k in [0, 1, 6] {
            assert!(
                (after_rev[k] - before_rev[k]).abs() < 1e-4,
                "revive ({rp},{rp_fx}) lane {k}: {} -> {}",
                before_rev[k],
                after_rev[k]
            );
        }
    }
}

#[test]
fn interrupted_push_and_slide_entrance_do_not_shoot_backward() {
    let n = NodeId(7);
    let dt = 1.0 / 120.0;
    for (label, transition, enters_from_positive) in [
        ("push(Trailing)", Transition::push(Edge::Trailing), true),
        ("slide()", Transition::slide(), false),
    ] {
        for frames in [1, 2, 4, 8, 16] {
            let mut s = Scene::new();
            s.insert(NodeId(1), NodeSpec::new(Rect::new(0.0, 0.0, 800.0, 600.0)), Mount::Initial);
            s.frame_at(0.0);
            s.insert(
                n,
                NodeSpec::new(Rect::new(0.0, 0.0, 320.0, 200.0)).transition(transition),
                Mount::Animated,
            );
            let mut t = 0.0;
            let mut at = if enters_from_positive { 320.0 } else { -320.0 };
            for _ in 0..frames {
                t += dt;
                let out = s.frame_at(t);
                if let Some(p) = out.changed.iter().find(|p| p.node == n) {
                    at = p.rect.x;
                }
            }
            s.remove(n);
            let mut furthest = at;
            for _ in 0..400 {
                t += dt;
                let out = s.frame_at(t);
                if let Some(p) = out.changed.iter().find(|p| p.node == n) {
                    furthest = if enters_from_positive { furthest.max(p.rect.x) } else { furthest.min(p.rect.x) };
                }
                if out.exited.contains(&n) {
                    break;
                }
            }
            if enters_from_positive {
                assert!(
                    furthest <= at + 1.0,
                    "{label} removed after {frames} frames at x={at:.2} shot backward to {furthest:.2}"
                );
            } else {
                assert!(
                    furthest >= at - 1.0,
                    "{label} removed after {frames} frames at x={at:.2} shot backward to {furthest:.2}"
                );
            }
        }
    }
}

#[test]
fn velocity_scale_preserves_symmetric_and_bounds_asymmetric_pairs() {
    let mut ins = FX_ID;
    ins[4] = 1.0;
    // Symmetric transition keeps velocity unchanged.
    assert_eq!(spatial_velocity_scale(&ins, &FX_ID, &ins, &FX_ID, true), 1.0);
    // Asymmetric push at p = 0.05: d_old = -1, d_new = +39 -> -1/39.
    let mut rem = FX_ID;
    rem[4] = -1.0;
    let mut at1 = FX_ID;
    at1[4] = 38.0;
    let s = spatial_velocity_scale(&ins, &FX_ID, &rem, &at1, true);
    assert!((s - (-1.0 / 39.0)).abs() < 1e-6, "got {s}");
    // Orthogonal exit starts from rest instead of injecting velocity on the new axis.
    let mut ortho_rem = FX_ID;
    ortho_rem[5] = 1.0;
    let mut ortho_at1 = FX_ID;
    ortho_at1[4] = 19.0;
    ortho_at1[5] = -19.0;
    assert_eq!(spatial_velocity_scale(&ins, &FX_ID, &ortho_rem, &ortho_at1, true), 0.0);
}

#[test]
fn revive_near_exit_start_keeps_identity_lanes_and_velocity() {
    let fade = Transition::default();
    let ins = fade.insertion.kit_rules(false);
    let rem = fade.removal.kit_rules(true);
    for p in [0.999_f32, 0.9995, 0.9999, 1.0, 1.01] {
        let (mut state, mut generation) = (Presence::LANDED, 0);
        step(
            &mut state,
            &mut generation,
            Event::Exit { p: 1.0, p_fx: 1.0, rem, exit: Anim::INSTANT, fx_exit: None },
        );
        let acts = step(
            &mut state,
            &mut generation,
            Event::Revive { p, p_fx: p, ins, entrance: Anim::INSTANT, fx_entrance: None },
        );
        let (at0, at1) = state.pair();
        assert_eq!(*at1, FX_ID, "p={p}: at1 must remain identity");
        for k in SPATIAL_LANES {
            assert_eq!(at0[k], FX_ID[k], "p={p}: spatial lane {k} drifted from identity");
        }
        let vel_scale = acts.into_iter().find_map(|a| match a {
            Act::RunScaled { vel_scale, .. } => Some(vel_scale),
            _ => None,
        });
        if p <= 1.0 {
            assert_eq!(vel_scale, Some(1.0), "p={p}: plain fade must keep inherited velocity");
        }
    }

    // Split effects curve where opacity is still resting at 1.0 near the start of exit.
    let slide = Transition::move_edge(Edge::Leading).fade_last(0.01);
    let (mut state, mut generation) = (Presence::LANDED, 0);
    step(
        &mut state,
        &mut generation,
        Event::Exit {
            p: 1.0,
            p_fx: 1.0,
            rem: slide.removal.kit_rules(true),
            exit: Anim::INSTANT,
            fx_exit: Some(Anim::INSTANT),
        },
    );
    step(
        &mut state,
        &mut generation,
        Event::Revive {
            p: 0.9995,
            p_fx: 0.9995,
            ins: slide.insertion.kit_rules(false),
            entrance: Anim::INSTANT,
            fx_entrance: Some(Anim::INSTANT),
        },
    );
    let at0 = state.pair().0;
    assert_eq!(at0[0], 1.0, "opaque exit revived near start must not invent a fade");
    assert_eq!(at0[1], 1.0, "non-scaling exit revived near start must keep unit scale");
    assert_eq!(at0[8], 1.0, "non-drawing exit revived near start must keep unit draw");

    // Scaling exit revived inside the `1e-3` floor stays bounded between its endpoint and 1.0.
    let scaled = Transition::scale(0.9);
    let (mut state, mut generation) = (Presence::LANDED, 0);
    step(
        &mut state,
        &mut generation,
        Event::Exit {
            p: 1.0,
            p_fx: 1.0,
            rem: scaled.removal.kit_rules(true),
            exit: Anim::INSTANT,
            fx_exit: None,
        },
    );
    step(
        &mut state,
        &mut generation,
        Event::Revive {
            p: 0.9995,
            p_fx: 0.9995,
            ins: scaled.insertion.kit_rules(false),
            entrance: Anim::INSTANT,
            fx_entrance: None,
        },
    );
    let scale_at0 = state.pair().0[1];
    assert!((0.9..=1.0).contains(&scale_at0), "expected bounded scale, got {scale_at0}");
    assert!((scale_at0 - 0.95).abs() < 1e-4, "expected ~0.95, got {scale_at0}");
}
