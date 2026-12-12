use rune_motion::prelude::*;
use rune_motion::{Choreography, MotionEvent, PhaseAnimator, Prop, PropClass, When, stagger};

#[test]
fn stagger_delays_ripple_from_the_origin() {
    let d: Vec<f32> = (0..5).map(|i| stagger(i, 5, 0.1, StaggerFrom::First)).collect();
    assert_eq!(d, vec![0.0, 0.1, 0.2, 0.3, 0.4]);
    let d: Vec<f32> = (0..5).map(|i| stagger(i, 5, 0.1, StaggerFrom::Last)).collect();
    assert_eq!(d, vec![0.4, 0.3, 0.2, 0.1, 0.0]);
    let d: Vec<f32> = (0..5).map(|i| stagger(i, 5, 0.1, StaggerFrom::Center)).collect();
    assert!((d[0] - 0.2).abs() < 1e-6 && d[2] == 0.0 && (d[4] - 0.2).abs() < 1e-6);
    let eased = Stagger::new(0.1).ease(Easing::EASE_IN);
    // Eased stagger keeps the ends and bunches the start.
    assert!(eased.delay(0, 5) == 0.0 && (eased.delay(4, 5) - 0.4).abs() < 1e-5);
    assert!(eased.delay(1, 5) < 0.1);
}

#[test]
fn sequence_starts_on_arrival_not_on_physical_rest() {
    let mut store = AnimationStore::new();
    let (a, b, c) = (NodeId(1), NodeId(2), NodeId(3));
    for n in [a, b, c] {
        store.set(n, prop::OPACITY, 0.0);
    }
    let mut ch = Choreography::new();
    let s1 = ch.step(Cue::now(), |s| {
        s.animate(a, prop::OPACITY, 1.0, motion::SETTLE);
    });
    let s2 = ch.step(Cue::arrived(s1).after(0.05), |s| {
        s.animate(b, prop::OPACITY, 1.0, motion::SETTLE);
    });
    let s3 = ch.step(Cue::settled(s2).not_before(1.5), |s| {
        s.animate(c, prop::OPACITY, 1.0, motion::SNAP);
    });
    let mut t = 0.0;
    while t < 4.0 {
        store.set_time(t);
        ch.tick(&mut store);
        store.tick();
        t += 1.0 / 120.0;
    }
    // Step 2 is scheduled exactly at s1's logical arrival (its 0.3 s duration) + 0.05.
    assert!((ch.start_time(s2).unwrap() - 0.35).abs() < 1e-6, "{:?}", ch.start_time(s2));
    // Step 3 waits for physical rest *and* the guard.
    assert!(ch.start_time(s3).unwrap() >= 1.5);
    assert!(ch.is_done(&store));
    for n in [a, b, c] {
        assert_eq!(store.get(n, prop::OPACITY), Some(1.0));
    }
}

#[test]
fn choreography_stagger_cascades_items() {
    let mut store = AnimationStore::new();
    let ids: Vec<NodeId> = (0..4).map(NodeId).collect();
    for &n in &ids {
        store.set(n, prop::OFFSET, Vec2::new(0.0, 12.0));
    }
    let mut ch = Choreography::new();
    let steps = ch.stagger(Cue::now(), Stagger::new(0.04), ids.clone(), |s, n| {
        s.animate(n, prop::OFFSET, Vec2::ZERO, motion::SETTLE);
    });
    store.set_time(0.0);
    ch.tick(&mut store);
    for (i, s) in steps.iter().enumerate() {
        assert!((ch.start_time(*s).unwrap() - 0.04 * i as f64).abs() < 1e-6);
    }
    store.tick_at(0.05);
    let y: Vec<f32> = ids.iter().map(|&n| store.get(n, prop::OFFSET).unwrap().y).collect();
    assert!(y[0] < y[1] && y[1] < y[2] && y[2] == 12.0 && y[3] == 12.0, "{y:?}");
}

#[test]
fn phase_animator_cycles_and_holds_under_reduced_motion() {
    let pulse = |store: &mut AnimationStore, reduced: bool| {
        store.set_reduced_motion(reduced);
        let n = NodeId(1);
        let mut ph = PhaseAnimator::new()
            .phase(|p| {
                p.animate(n, prop::SCALE, 1.0, motion::SETTLE);
            })
            .phase(|p| {
                p.animate(n, prop::SCALE, 1.04, motion::SETTLE);
            })
            .advance_on(When::Arrived);
        let mut phases = Vec::new();
        let mut t = 0.0;
        while t < 2.0 {
            store.set_time(t);
            ph.tick(store);
            store.tick();
            phases.push(ph.current());
            t += 1.0 / 120.0;
        }
        phases
    };
    let phases = pulse(&mut AnimationStore::new(), false);
    let switches = phases.windows(2).filter(|w| w[0] != w[1]).count();
    // 0.3 s per phase for 2 s ≈ 6 switches.
    assert!((5..=7).contains(&switches), "{switches}");
    let held = pulse(&mut AnimationStore::new(), true);
    assert!(held.iter().all(|&p| p == 0));
}

#[test]
fn a_cue_on_a_frozen_step_waits_and_scaled_steps_keep_one_clock() {
    // A frozen first step: the second waits for its arrival instead of never running.
    let mut store = AnimationStore::new();
    let (a, b) = (NodeId(1), NodeId(2));
    for n in [a, b] {
        store.set(n, prop::OPACITY, 0.0);
    }
    store.set_node_time_scale(a, 0.0);
    let mut ch = Choreography::new();
    let s1 = ch.step(Cue::now(), |s| {
        s.animate(a, prop::OPACITY, 1.0, motion::SETTLE);
    });
    let s2 = ch.step(Cue::arrived(s1), |s| {
        s.animate(b, prop::OPACITY, 1.0, motion::SETTLE);
    });
    for i in 0..=480 {
        store.set_time(i as f64 / 120.0);
        if i == 120 {
            store.set_node_time_scale(a, 1.0);
        }
        ch.tick(&mut store);
        store.tick();
        if i == 119 {
            assert_eq!(ch.start_time(s2), None, "waits while its cue is frozen");
        }
    }
    // Resumed at 1 s, `a` arrives 0.3 s later.
    assert!((ch.start_time(s2).unwrap() - 1.3).abs() < 1e-3, "{:?}", ch.start_time(s2));
    assert_eq!(store.get(b, prop::OPACITY), Some(1.0));

    // Both at half speed: `b` starts when `a` arrives, 0.6 s in, and runs on the same curve.
    let mut store = AnimationStore::new();
    for n in [a, b] {
        store.set(n, prop::OPACITY, 0.0);
        store.set_node_time_scale(n, 0.5);
    }
    let mut ch = Choreography::new();
    let s1 = ch.step(Cue::now(), |s| {
        s.animate(a, prop::OPACITY, 1.0, motion::SETTLE);
    });
    ch.step(Cue::arrived(s1), |s| {
        s.animate(b, prop::OPACITY, 1.0, motion::SETTLE);
    });
    let (mut a_at, mut b_at) = (0.0, 0.0);
    for i in 0..=120 {
        store.set_time(i as f64 / 120.0);
        ch.tick(&mut store);
        store.tick();
        if i == 24 {
            a_at = store.get(a, prop::OPACITY).unwrap();
        }
        if i == 96 {
            b_at = store.get(b, prop::OPACITY).unwrap();
        }
    }
    assert!(a_at > 0.05 && (a_at - b_at).abs() < 1e-3, "b at 0.8 s {b_at} vs a at 0.2 s {a_at}");
}

#[test]
fn a_once_phase_animator_waits_for_rest_and_stops_on_its_last_phase() {
    let n = NodeId(1);
    let mut store = AnimationStore::new();
    let mut ph = PhaseAnimator::new()
        .phase(|p| {
            p.animate(n, prop::SCALE, 1.0, motion::SETTLE);
        })
        .phase(|p| {
            p.animate(n, prop::SCALE, 1.04, motion::SETTLE);
        })
        .phase(|p| {
            p.animate(n, prop::SCALE, 0.98, motion::SETTLE);
        })
        .advance_on(When::Settled)
        .hold(0.1)
        .once();
    let (mut phases, mut moving) = (Vec::new(), Vec::new());
    for i in 0..=600 {
        store.set_time(i as f64 / 120.0);
        ph.tick(&mut store);
        store.tick();
        phases.push(ph.current());
        moving.push(store.is_animating(n, prop::SCALE));
    }
    let switches: Vec<usize> = (1..phases.len()).filter(|&i| phases[i] != phases[i - 1]).collect();
    assert_eq!(switches.len(), 1, "phase 1 starts on the first tick, then one switch: {switches:?}");
    let k = switches[0];
    assert_eq!(phases[k], 2);
    // `When::Settled` plus the hold: the track was at rest for 0.1 s before the switch.
    assert!(moving[..k - 12].iter().any(|&m| m) && moving[k - 12..k].iter().all(|&m| !m), "{moving:?}");
    assert_eq!(store.get(n, prop::SCALE), Some(0.98));
    assert_eq!(store.active_len(), 0, "a finished one-shot starts nothing more");
}

#[test]
fn a_phase_started_frozen_advances_after_resuming() {
    let mut store = AnimationStore::new();
    let n = NodeId(1);
    store.set_node_time_scale(n, 0.0);
    let mut ph = PhaseAnimator::new()
        .phase(|p| {
            p.animate(n, prop::SCALE, 1.0, motion::SETTLE);
        })
        .phase(|p| {
            p.animate(n, prop::SCALE, 1.04, motion::SETTLE);
        });
    let mut phases = Vec::new();
    for i in 0..=480 {
        store.set_time(i as f64 / 120.0);
        if i == 120 {
            store.set_node_time_scale(n, 1.0);
        }
        ph.tick(&mut store);
        store.tick();
        phases.push(ph.current());
    }
    let switches = |p: &[usize]| p.windows(2).filter(|w| w[0] != w[1]).count();
    assert_eq!(switches(&phases[1..120]), 0, "frozen in its first animated phase");
    // 0.3 s per phase for 3 s ≈ 10 switches.
    assert!(switches(&phases[120..]) >= 8, "{}", switches(&phases[120..]));
}

#[test]
fn choreography_first_use_syncs_scene_across_properties_and_follow_up_steps() {
    const CUSTOM: Prop<f32> = Prop::custom(64, PropClass::Other);
    let node = NodeId(42);
    let mut scene = Scene::new();
    scene.insert(node, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    scene.frame_at(0.0);

    let mut sequence = Choreography::new();
    let s1 = sequence.step(Cue::now(), |ops| {
        ops.animate(node, prop::SCALE, 1.5, Spring::new(0.2, 0.0))
            .animate(node, prop::OPACITY, 0.4, Spring::new(0.2, 0.0))
            .animate(node, prop::OFFSET, Vec2::new(14.0, -6.0), Curve::ease_in_out(0.2))
            .animate(node, prop::ROTATION, 0.75, Curve::linear(0.15))
            .animate(node, prop::BLUR, 4.0, Curve::Instant)
            .animate(node, CUSTOM, 3.25, Spring::new(0.2, 0.0));
    });

    scene.set_time(0.1);
    sequence.tick(scene.store_mut());
    assert_eq!(scene.store().active_len(), 0, "first-use ops set dormant tracks");
    {
        let out = scene.frame();
        assert!(out.changed.iter().any(|p| p.node == node), "first-use choreography must report changed node");
    }
    assert!(scene.paint_changed().contains(&node), "first-use choreography must mark paint_changed");
    for prop_id in [prop::SCALE.id, prop::OPACITY.id, prop::OFFSET.id, prop::ROTATION.id, prop::BLUR.id, CUSTOM.id] {
        let touches = scene.store().touched().filter(|&(n, p)| n == node && p == prop_id).count();
        assert_eq!(touches, 1, "first-use property {prop_id:?} must be touched exactly once");
    }
    assert_eq!(scene.store().get(node, prop::SCALE), Some(1.5));
    assert_eq!(scene.store().get(node, CUSTOM), Some(3.25));

    let first = scene.presented(node).expect("node presented after first-use choreography");
    assert_eq!(first.transform.scale, Vec2::new(1.5, 1.5));
    assert_eq!(first.opacity, 0.4);
    assert_eq!(first.rect, Rect::new(14.0, -6.0, 20.0, 20.0));
    assert_eq!(first.transform.rotate, 0.75);
    assert_eq!(first.blur, 4.0);

    // Follow-up step added after first-use animates smoothly from the presented pose.
    let s2 = sequence.step(Cue::arrived(s1).after(0.2), |ops| {
        ops.animate(node, prop::SCALE, 2.0, Spring::new(0.2, 0.0))
            .animate(node, prop::OFFSET, Vec2::new(24.0, 10.0), Curve::linear(0.2));
    });
    scene.set_time(0.2);
    sequence.tick(scene.store_mut());
    assert!(sequence.start_time(s2).is_some());
    scene.frame();

    scene.set_time(0.4);
    sequence.tick(scene.store_mut());
    scene.frame();
    let mid = scene.presented(node).unwrap();
    assert!(mid.transform.scale.x > 1.5 && mid.transform.scale.x < 2.0, "mid-spring scale: {}", mid.transform.scale.x);
    assert!(mid.rect.x > 14.0 && mid.rect.x < 24.0, "mid-tween offset x: {}", mid.rect.x);

    scene.frame_at(2.0);
    assert!(sequence.is_done(scene.store()));
    let done = scene.presented(node).unwrap();
    assert!((done.transform.scale.x - 2.0).abs() < 1e-3, "final scale: {}", done.transform.scale.x);
    assert_eq!(done.rect, Rect::new(24.0, 10.0, 20.0, 20.0));
}

#[test]
fn choreography_first_use_handles_completion_delay_impulse_and_frozen_clock() {
    let token_node = NodeId(10);
    let delayed_node = NodeId(11);
    let op_delayed_node = NodeId(14);
    let impulse_node = NodeId(12);
    let frozen_node = NodeId(13);

    let mut scene = Scene::new();
    for id in [token_node, delayed_node, op_delayed_node, impulse_node, frozen_node] {
        scene.insert(id, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    }
    scene.set_time_scale(frozen_node, 0.0);
    scene.frame_at(0.0);

    let mut ch = Choreography::new();
    ch.step(Cue::now(), |ops| {
        ops.animate(token_node, prop::SCALE, 1.5, Spring::new(0.2, 0.0).completion(77))
            .animate(
                impulse_node,
                prop::SCALE,
                1.5,
                Spring::new(0.2, 0.0).velocity(Velocity::Uniform(6.0)),
            )
            .animate(
                op_delayed_node,
                prop::SCALE,
                1.35,
                Spring::new(0.2, 0.0).delay(0.5),
            )
            .animate(frozen_node, prop::SCALE, 1.75, Spring::new(0.2, 0.0));
    });
    let delayed_step = ch.step(Cue::at(0.5), |ops| {
        ops.animate(delayed_node, prop::SCALE, 1.25, Spring::new(0.2, 0.0));
    });

    scene.set_time(0.1);
    ch.tick(scene.store_mut());
    {
        let out = scene.frame();
        assert!(
            out.events.contains(&MotionEvent::Completed {
                token: 77,
                node: token_node,
                prop: prop::SCALE.id,
                finished: true,
            }),
            "first-use completion token fires immediately: {:?}",
            out.events
        );
    }
    assert_eq!(
        scene.store().touched().filter(|&(n, p)| n == impulse_node && p == prop::SCALE.id).count(),
        1,
        "first-use velocity impulse is touched once without duplicate set_touched entry"
    );
    assert_eq!(scene.presented(token_node).unwrap().transform.scale.x, 1.5);
    assert_eq!(scene.presented(frozen_node).unwrap().transform.scale.x, 1.75);

    // Delayed first-use cues scheduled for 0.6 s must NOT publish early at 0.1 s or 0.59 s.
    assert!(ch.start_time(delayed_step).is_none());
    assert_eq!(scene.store().get(delayed_node, prop::SCALE), None);
    assert_eq!(scene.presented(delayed_node).unwrap().transform.scale.x, 1.0);
    assert_eq!(scene.store().get(op_delayed_node, prop::SCALE), None);
    assert_eq!(scene.presented(op_delayed_node).unwrap().transform.scale.x, 1.0);
    assert!(!ch.is_done(scene.store()));

    // Impulse animates away from 1.5 while delayed first-use cues remain untouched.
    scene.set_time(0.13);
    ch.tick(scene.store_mut());
    scene.frame();
    assert!(
        scene.presented(impulse_node).unwrap().transform.scale.x > 1.54,
        "velocity impulse visibly overshoots: {}",
        scene.presented(impulse_node).unwrap().transform.scale.x
    );
    assert_eq!(scene.presented(delayed_node).unwrap().transform.scale.x, 1.0);
    assert_eq!(scene.presented(op_delayed_node).unwrap().transform.scale.x, 1.0);

    // Just before the 0.6 s deadline: still untouched in both store and scene.
    scene.set_time(0.59);
    ch.tick(scene.store_mut());
    scene.frame();
    assert_eq!(scene.store().get(delayed_node, prop::SCALE), None);
    assert_eq!(scene.presented(delayed_node).unwrap().transform.scale.x, 1.0);
    assert_eq!(scene.store().get(op_delayed_node, prop::SCALE), None);
    assert_eq!(scene.presented(op_delayed_node).unwrap().transform.scale.x, 1.0);
    assert!(!ch.is_done(scene.store()));

    // At the 0.6 s deadline: both delayed first-use cues fire and sync to Scene immediately.
    scene.set_time(0.6);
    ch.tick(scene.store_mut());
    scene.frame();
    assert!(ch.start_time(delayed_step).is_some());
    assert_eq!(scene.store().get(delayed_node, prop::SCALE), Some(1.25));
    assert_eq!(scene.presented(delayed_node).unwrap().transform.scale.x, 1.25);
    assert_eq!(scene.store().get(op_delayed_node, prop::SCALE), Some(1.35));
    assert_eq!(scene.presented(op_delayed_node).unwrap().transform.scale.x, 1.35);

    scene.set_time(2.0);
    ch.tick(scene.store_mut());
    scene.frame();
    assert!(ch.is_done(scene.store()));
    assert!((scene.presented(impulse_node).unwrap().transform.scale.x - 1.5).abs() < 1e-3);
}

#[test]
fn seeded_store_track_survives_idle_shrink_to_live_and_springs_mid_flight() {
    let node = NodeId(30);
    let mut scene = Scene::new();
    scene.insert(node, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 20.0)), Mount::Initial);
    scene.store_mut().set(node, prop::SCALE, 1.0);
    scene.frame_at(0.0);

    // Idle compaction must not retire an explicitly seeded store track at base 1.0.
    scene.shrink_to_live();
    assert_eq!(scene.store().get(node, prop::SCALE), Some(1.0));

    let mut ch = Choreography::new();
    ch.step(Cue::now(), |ops| {
        ops.animate(node, prop::SCALE, 1.5, Spring::new(0.2, 0.0));
    });
    scene.set_time(0.1);
    ch.tick(scene.store_mut());
    scene.frame();

    scene.frame_at(0.15);
    let mid = scene.presented(node).unwrap().transform.scale.x;
    assert!(mid > 1.05 && mid < 1.45, "seeded scale must spring smoothly mid-flight, got {mid}");

    scene.frame_at(2.0);
    assert!(ch.is_done(scene.store()));
    assert!((scene.presented(node).unwrap().transform.scale.x - 1.5).abs() < 1e-3);
}

#[test]
fn phase_animator_and_reduced_motion_keyframes_first_use_sync_scene() {
    let phased = NodeId(20);
    let keyframed = NodeId(21);
    let mut scene = Scene::new();
    scene.insert(phased, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    scene.insert(keyframed, NodeSpec::new(Rect::new(0.0, 30.0, 20.0, 20.0)), Mount::Initial);
    scene.frame_at(0.0);

    // Phase 0 sets OPACITY; phase 1 introduces SCALE for the first time via `set == false`.
    let mut ph = PhaseAnimator::new()
        .phase(|ops| {
            ops.animate(phased, prop::OPACITY, 1.0, motion::SETTLE);
        })
        .phase(|ops| {
            ops.animate(phased, prop::OPACITY, 0.5, motion::SETTLE)
                .animate(phased, prop::SCALE, 1.4, motion::SETTLE);
        })
        .once();

    scene.set_time(0.1);
    ph.tick(scene.store_mut());
    scene.frame();
    assert_eq!(scene.presented(phased).unwrap().transform.scale.x, 1.4);
    scene.frame_at(2.0);
    assert!((scene.presented(phased).unwrap().opacity - 0.5).abs() < 1e-3);
    assert_eq!(scene.presented(phased).unwrap().transform.scale.x, 1.4);

    // Reduced-motion keyframes whose first and final values match still sync a brand-new track.
    scene.set_reduced_motion(true);
    let pulse = Keyframes::new().linear(1.5, 0.1).linear(1.5, 0.1);
    assert!(scene.store_mut().play_keyframes(keyframed, prop::SCALE, &pulse).is_some());
    scene.frame_at(2.1);
    assert_eq!(scene.store().get(keyframed, prop::SCALE), Some(1.5));
    assert_eq!(scene.presented(keyframed).unwrap().transform.scale.x, 1.5);
}
