//! A delayed exit (`Scene::remove_delayed`) holds a present node whole at rest, then plays its
//! removal effect on the exit curve as if removed when the delay ended.
use rune_motion::prelude::*;
use rune_motion::Phase;

const HZ: f64 = 120.0;
const RISE: f32 = 12.0;

fn spec() -> NodeSpec {
    NodeSpec::new(Rect::new(0.0, 0.0, 100.0, 40.0))
        .transition(Transition::offset(0.0, RISE).combined(Transition::opacity()))
}

fn scene() -> Scene {
    let mut s = Scene::new();
    s.set_pixel_scale(8.0);
    s.frame_at(0.0);
    s
}

#[test]
fn holds_whole_then_matches_plain_remove_frame_for_frame() {
    let mut s = scene();
    let delayed = NodeId(1);
    let plain = NodeId(2);
    s.insert(delayed, spec(), Mount::Initial);
    s.insert(plain, spec(), Mount::Initial);
    s.frame_at(0.0);

    s.remove_delayed(delayed, 0.25);

    let mut t = 0.0;
    while t < 0.25 - 1e-9 {
        let out = s.frame_at(t);
        assert!(out.exited.is_empty(), "t={t}: not exited yet");
        let p = s.presented(delayed).expect("delayed node stays drawn while waiting");
        assert_eq!(p.phase, Phase::Exiting { generation: 1 }, "t={t}: phase is exiting");
        assert_eq!((p.rect.y, p.opacity), (0.0, 1.0), "t={t}: stays whole at rest");
        assert!(
            (s.store().waiting_until().expect("waiting_until reported") - 0.25).abs() < 1e-6,
            "t={t}: due at 0.25"
        );
        t += 1.0 / HZ;
    }

    s.set_time(0.25);
    s.remove(plain);
    let mut saw_moving = false;
    for step in 0..180 {
        let now = 0.25 + step as f64 / HZ;
        let out = s.frame_at(now);
        assert_eq!(
            out.exited.contains(&delayed),
            out.exited.contains(&plain),
            "t={now}: delayed and plain exits retire on the same frame"
        );
        match (s.presented(delayed), s.presented(plain)) {
            (Some(a), Some(b)) => {
                assert!((a.rect.y - b.rect.y).abs() < 1e-5, "t={now}: y {} vs {}", a.rect.y, b.rect.y);
                assert!((a.opacity - b.opacity).abs() < 1e-5, "t={now}: opacity {} vs {}", a.opacity, b.opacity);
                assert!((a.transform.scale.x - b.transform.scale.x).abs() < 1e-5, "t={now}: scale mismatch");
                saw_moving |= a.opacity < 0.9;
            }
            (None, None) => break,
            (a, b) => panic!("t={now}: presence diverged: delayed={a:?} plain={b:?}"),
        }
    }
    assert!(saw_moving, "exit actually played");
    assert!(!s.contains(delayed) && !s.contains(plain), "both nodes retired");
    assert_eq!(s.store().waiting_until(), None);
}

#[test]
fn only_waiting_reports_waiting_until_and_clears_when_exit_starts() {
    let mut s = scene();
    let id = NodeId(1);
    s.insert(id, spec(), Mount::Initial);
    s.frame_at(0.0);

    s.remove_delayed(id, 0.25);
    s.frame_at(0.1);
    assert!((s.store().waiting_until().unwrap() - 0.25).abs() < 1e-6);
    s.frame_at(0.26);
    assert_eq!(s.store().waiting_until(), None, "the exit moves");
    assert!(!s.frame_at(2.0).animating, "settled after exit finishes");
    assert!(!s.contains(id));
}

#[test]
fn node_clock_stretches_the_exit_delay() {
    let mut s = scene();
    let id = NodeId(1);
    s.insert(id, spec(), Mount::Initial);
    s.frame_at(0.0);

    s.set_time_scale(id, 0.5);
    s.remove_delayed(id, 0.3);
    s.frame_at(0.1);
    assert!((s.store().waiting_until().unwrap() - 0.6).abs() < 1e-6, "0.3 s at half speed");
    s.frame_at(0.59);
    let held = s.presented(id).unwrap();
    assert_eq!((held.rect.y, held.opacity), (0.0, 1.0), "still waiting at 0.59 s");
    s.frame_at(0.7);
    let leaving = s.presented(id).unwrap();
    assert!(leaving.opacity < 1.0 && leaving.rect.y > 0.0, "leaving after 0.6 s");
}

#[test]
fn reduce_motion_keeps_delay_and_only_fades() {
    let mut s = scene();
    s.set_reduced_motion(true);
    let id = NodeId(1);
    s.insert(id, spec(), Mount::Initial);
    s.frame_at(0.0);

    s.remove_delayed(id, 0.3);
    let mut gone = None;
    let mut t = 0.0;
    while t <= 1.0 + 1e-9 {
        let exited = s.frame_at(t).exited.contains(&id);
        if let Some(p) = s.presented(id) {
            assert_eq!(p.rect.y, 0.0, "t={t}: nothing travels under Reduce Motion");
            if t < 0.3 - 1e-9 {
                assert_eq!(p.opacity, 1.0, "t={t}: the fade waits");
            }
        }
        if exited {
            gone = Some(t);
            break;
        }
        t += 1.0 / HZ;
    }
    let gone = gone.expect("exits after the delay");
    assert!(gone > 0.3 && gone < 0.6, "short fade ends after delay: {gone}");
}

#[test]
fn reinsert_while_waiting_cancels_exit_cleanly() {
    let mut s = scene();
    let id = NodeId(1);
    s.insert(id, spec(), Mount::Initial);
    s.frame_at(0.0);

    s.remove_delayed(id, 0.25);
    s.frame_at(0.1);
    assert_eq!(s.phase(id), Some(Phase::Exiting { generation: 1 }));
    assert!((s.store().waiting_until().unwrap() - 0.25).abs() < 1e-6);

    s.insert(id, spec(), Mount::Animated);
    assert_eq!(s.phase(id), Some(Phase::Present), "revived while waiting lands present");
    assert!(s.exiting().is_empty());
    assert_eq!(s.store().waiting_until(), None);

    for t in [0.11, 0.25, 0.5] {
        let out = s.frame_at(t);
        assert!(!out.animating, "t={t}: nothing animates after cancelling waiting exit");
        assert!(out.exited.is_empty(), "t={t}: cancelled exit never runs");
        let p = s.presented(id).unwrap();
        assert_eq!((p.rect.y, p.opacity, p.phase), (0.0, 1.0, Phase::Present));
    }
}

#[test]
fn removing_while_entering_ignores_exit_delay() {
    let mut s = scene();
    let delayed = NodeId(1);
    let plain = NodeId(2);
    s.insert(delayed, spec(), Mount::Animated);
    s.insert(plain, spec(), Mount::Animated);
    s.frame_at(0.05);
    let before = s.presented(delayed).unwrap().opacity;
    assert!(before > 0.0 && before < 1.0, "mid-entrance: {before}");
    assert!((s.presented(plain).unwrap().opacity - before).abs() < 1e-6);

    s.remove_delayed(delayed, 0.3);
    s.remove(plain);
    assert_eq!(s.store().waiting_until(), None, "mid-entrance removal ignores exit_delay");
    assert_eq!(s.phase(delayed), Some(Phase::Exiting { generation: 1 }));
    assert_eq!(s.phase(plain), Some(Phase::Exiting { generation: 1 }));

    // Skipping the exit delay matches plain `remove` frame for frame, preserving incoming spring
    // velocity through the brief C1 turnaround (~20 ms) before fading monotonically to retirement
    // well ahead of the skipped 0.3 s delay.
    let mut prev_opacity = before;
    let mut turning_down = false;
    let mut fell_below_before = None;
    let mut retired_at = None;
    for step in 0..180 {
        let now = 0.05 + step as f64 / HZ;
        let (delayed_exited, plain_exited) = {
            let out = s.frame_at(now);
            (out.exited.contains(&delayed), out.exited.contains(&plain))
        };
        assert_eq!(
            delayed_exited,
            plain_exited,
            "t={now}: delayed and plain mid-entrance exits retire on the same frame"
        );
        match (s.presented(delayed), s.presented(plain)) {
            (Some(a), Some(b)) => {
                assert_eq!(a.phase, b.phase, "t={now}: phase mismatch");
                assert!((a.rect.y - b.rect.y).abs() < 1e-5, "t={now}: y {} vs {}", a.rect.y, b.rect.y);
                assert!((a.opacity - b.opacity).abs() < 1e-5, "t={now}: opacity {} vs {}", a.opacity, b.opacity);
                assert!((a.transform.scale.x - b.transform.scale.x).abs() < 1e-5, "t={now}: scale mismatch");
                if step > 0 {
                    if a.opacity < prev_opacity {
                        turning_down = true;
                    } else if turning_down {
                        assert!(
                            a.opacity <= prev_opacity + 1e-6,
                            "t={now}: opacity climbed back from {prev_opacity} to {} after turnaround",
                            a.opacity
                        );
                    }
                    if fell_below_before.is_none() && a.opacity < before - 1e-3 {
                        fell_below_before = Some(now);
                    }
                }
                prev_opacity = a.opacity;
            }
            (None, None) => {
                assert!(
                    delayed_exited && plain_exited,
                    "t={now}: retirement frame reports both nodes in exited"
                );
                retired_at = Some(now);
                break;
            }
            (a, b) => panic!("t={now}: presence diverged: delayed={a:?} plain={b:?}"),
        }
    }
    assert!(turning_down, "exiting spring reversed cleanly past C1 turnaround");
    let fell_below = fell_below_before.expect("opacity dropped below mid-entrance snapshot");
    assert!(fell_below < 0.15, "dropped below removal opacity promptly after turnaround: {fell_below}");
    let retired = retired_at.expect("both mid-entrance exits retired");
    assert!(retired < 0.05 + 0.3, "retired before the skipped 0.3 s delay would have ended: {retired}");
    assert!(!s.contains(delayed) && !s.contains(plain), "both nodes retired");
    assert_eq!(s.store().waiting_until(), None);

    let mut s = scene();
    let unseen = NodeId(3);
    s.insert_delayed(unseen, spec(), Mount::Animated, 0.3);
    s.frame_at(0.1);
    s.remove_delayed(unseen, 0.3);
    assert!(s.frame_at(0.11).exited.contains(&unseen), "unseen waiting entrance unmounts at once");
}

#[test]
fn non_positive_and_non_finite_delays_start_immediately() {
    for bad in [0.0, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut s = scene();
        let id = NodeId(1);
        s.insert(id, spec(), Mount::Initial);
        s.frame_at(0.0);
        s.remove_delayed(id, bad);
        assert_eq!(s.store().waiting_until(), None, "delay {bad:?} must not wait");
        s.frame_at(0.05);
        assert!(s.presented(id).unwrap().opacity < 1.0, "delay {bad:?} starts exiting at once");
    }
}

#[test]
fn staggered_list_of_five_leaves_in_order() {
    let mut s = scene();
    for i in 0..5 {
        s.insert(NodeId(i + 1), spec(), Mount::Initial);
    }
    s.frame_at(0.0);

    let stagger = Stagger::new(0.05);
    for i in 0..5 {
        s.remove_delayed(NodeId(i + 1), stagger.delay(i as usize, 5));
    }

    let mut starts = [None; 5];
    let mut t = 0.0;
    while t < 1.5 {
        s.frame_at(t);
        for (i, start) in starts.iter_mut().enumerate() {
            if let Some(p) = s.presented(NodeId(i as u64 + 1)) {
                let offset = 1.0 - p.rect.y / RISE;
                assert!((offset - p.opacity).abs() < 2e-3, "row {i} t={t}: {offset} vs {}", p.opacity);
                if p.opacity < 1.0 && start.is_none() {
                    *start = Some(t);
                }
            }
        }
        t += 1.0 / HZ;
    }

    let starts = starts.map(Option::unwrap);
    for (i, w) in starts.windows(2).enumerate() {
        assert!((w[1] - w[0] - 0.05).abs() < 1.5 / HZ, "row {} leaves 50 ms after row {i}: {starts:?}", i + 1);
    }
    for i in 0..5 {
        assert!(!s.contains(NodeId(i + 1)), "row {i} retired");
    }
    assert_eq!(s.store().waiting_until(), None);
}

#[test]
fn split_opacity_motion_honors_exit_delay_and_cancels_on_reinsert() {
    let mut s = scene();
    let id = NodeId(1);
    s.set_transition_opacity_motion(id, Curve::linear(0.2), Curve::linear(0.2));
    s.insert(id, spec(), Mount::Initial);
    s.frame_at(0.0);

    s.remove_delayed(id, 0.2);
    s.frame_at(0.1);
    assert!((s.store().waiting_until().unwrap() - 0.2).abs() < 1e-6);
    assert_eq!(s.presented(id).unwrap().opacity, 1.0);

    // Re-inserting while both spatial and opacity tracks wait cancels both cleanly.
    s.insert(id, spec(), Mount::Animated);
    assert_eq!(s.phase(id), Some(Phase::Present));
    assert_eq!(s.store().waiting_until(), None);
    assert!(!s.frame_at(0.11).animating);
    assert!(!s.frame_at(0.5).animating);

    // Removing again plays both tracks after the delay.
    s.remove_delayed(id, 0.2);
    s.frame_at(0.69);
    let held = s.presented(id).unwrap();
    assert_eq!((held.rect.y, held.opacity), (0.0, 1.0));
    s.frame_at(0.8);
    let mid = s.presented(id).unwrap();
    assert!(mid.rect.y > 0.0 && (mid.opacity - 0.5).abs() < 0.05, "mid exit: {mid:?}");
    s.frame_at(1.2);
    assert!(!s.contains(id));
}