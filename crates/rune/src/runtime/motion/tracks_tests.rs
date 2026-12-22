use crate::{Beat, Easing, Sequence};

const RISE: &[Beat] = &[
    Beat::new(0.0).opacity(0.0).translate(0.0, 4.0).rotate(-0.4),
    Beat::new(0.2).easing(Easing::LINEAR),
];

fn row(reduced: &bool, cx: &mut crate::Cx<bool>) -> crate::El {
    if *reduced { cx.reduced_motion(true); }
    crate::el().size(300.0, 300.0).child(
        crate::el().key("row").absolute(100.0, 100.0).size(100.0, 20.0).fill(crate::Color::WHITE)
            .offset(2.0, 0.0).sequence(Sequence::new(RISE)),
    )
}

#[test]
fn a_sequence_translates_and_turns_its_element_then_rests_in_place() {
    let mut rt = crate::Runtime::new(false, row, (300.0, 300.0), crate::Env::new(true, 1.0));
    let pose = |rt: &crate::Runtime<bool>| {
        let p = rt.presented_pose("row").unwrap();
        (p.rotation(), rt.elements().into_iter().find(|e| e.key.as_deref() == Some("row")).unwrap().rect)
    };
    // The first frame already draws the first beat, so the row doesn't flash at rest.
    rt.frame(0.0);
    let (turn, rect) = pose(&rt);
    assert!((turn + 0.4).abs() < 1e-3, "first turn {turn}");
    assert!((rect[1] + rect[3] * 0.5 - 114.0).abs() < 0.5, "first {rect:?}");
    rt.frame(0.1);
    // Halfway: 2pt up from its offset place and half the turn left, on top of `El::offset`.
    let (turn, rect) = pose(&rt);
    assert!((turn + 0.2).abs() < 1e-3, "turn {turn}");
    let centre = [rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5];
    assert!((centre[0] - 152.0).abs() < 0.5 && (centre[1] - 112.0).abs() < 0.5, "centre {centre:?} of {rect:?}");
    for _ in 0..4 { rt.frame(0.1); }
    let (turn, rect) = pose(&rt);
    assert_eq!(turn, 0.0);
    assert_eq!(rect, [102.0, 100.0, 100.0, 20.0]);
}

#[test]
fn reduce_motion_lands_a_moving_sequence_at_its_last_beat() {
    let mut rt = crate::Runtime::new(true, row, (300.0, 300.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.presented_pose("row").unwrap().rotation(), 0.0);
    assert_eq!(rt.elements().into_iter().find(|e| e.key.as_deref() == Some("row")).unwrap().rect, [102.0, 100.0, 100.0, 20.0]);
}

struct Turn {
    rotate: f32,
    pan: crate::Live<[f32; 2]>,
    angle: crate::Live<f32>,
}

fn turned(s: &Turn, _: &mut crate::Cx<Turn>) -> crate::El {
    crate::el().size(300.0, 300.0)
        .child(crate::el().key("turned").absolute(100.0, 100.0).size(100.0, 20.0).fill(crate::Color::WHITE)
            .rotate(s.rotate).rotate_motion(crate::Curve::tween(0.2, Easing::LINEAR)).sequence(Sequence::new(RISE)))
        .child(crate::el().key("bound").absolute(100.0, 200.0).size(100.0, 20.0).fill(crate::Color::WHITE)
            .live_offset(&s.pan).live_rotation(&s.angle).sequence(Sequence::new(RISE)))
}

#[test]
fn after_a_moving_sequence_el_rotate_springs_on_its_motion_and_live_bindings_keep_their_channels() {
    let state = Turn { rotate: 0.0, pan: crate::Live::new([0.0; 2]), angle: crate::Live::new(0.3) };
    let mut rt = crate::Runtime::new(state, turned, (300.0, 300.0), crate::Env::new(true, 1.0));
    let rect = |rt: &crate::Runtime<Turn>, k: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).unwrap().rect;
    rt.frame(0.0);
    // Live bindings own their channels while the sequence plays: no sequence turn or lift.
    rt.frame(0.1);
    assert!((rt.presented_pose("bound").unwrap().rotation() - 0.3).abs() < 1e-5);
    assert!(rt.state.pan.set([5.0, 0.0]));
    rt.frame(1.0 / 120.0);
    let bound = rect(&rt, "bound");
    let centre = [bound[0] + bound[2] * 0.5, bound[1] + bound[3] * 0.5];
    assert!((centre[0] - 155.0).abs() < 0.5 && (centre[1] - 210.0).abs() < 0.5, "live offset kept: {centre:?}");
    for _ in 0..40 { rt.frame(1.0 / 60.0); }
    assert!(!rt.animating, "a finished sequence writes nothing more");
    assert_eq!(rt.presented_pose("turned").unwrap().rotation(), 0.0);
    // A later `El::rotate` change springs on `rotate_motion` instead of snapping.
    rt.update(|s, _| s.rotate = 0.5);
    rt.frame(0.0);
    rt.frame(0.1);
    let mid = rt.presented_pose("turned").unwrap().rotation();
    assert!(mid > 0.1 && mid < 0.4, "rotate tweens: {mid}");
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!((rt.presented_pose("turned").unwrap().rotation() - 0.5).abs() < 1e-5);
    assert!((rt.presented_pose("bound").unwrap().rotation() - 0.3).abs() < 1e-5);
    assert!(!rt.animating);
}

const SETTLE_UP: &[Beat] = &[Beat::new(0.0), Beat::new(0.2).translate(0.0, -3.0).rotate(0.2).easing(Easing::LINEAR)];

fn lifted(_: &u32, _: &mut crate::Cx<u32>) -> crate::El {
    crate::el().size(300.0, 300.0).child(
        crate::el().key("lifted").absolute(100.0, 100.0).size(20.0, 20.0).fill(crate::Color::WHITE)
            .sequence(Sequence::new(SETTLE_UP)),
    )
}

#[test]
fn a_finished_sequence_keeps_its_last_moved_pose_across_commits() {
    let mut rt = crate::Runtime::new(0u32, lifted, (300.0, 300.0), crate::Env::new(true, 1.0));
    let centre = |rt: &crate::Runtime<u32>| {
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("lifted")).unwrap().rect;
        [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]
    };
    rt.frame(0.0);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    rt.update(|s, _| *s += 1);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    let c = centre(&rt);
    assert!((c[0] - 110.0).abs() < 0.05 && (c[1] - 107.0).abs() < 0.05, "held lifted: {c:?}");
    assert!((rt.presented_pose("lifted").unwrap().rotation() - 0.2).abs() < 1e-5);
    assert!(!rt.animating);
}

struct Shift {
    offset: f32,
    rotate: f32,
    on: bool,
}

const SWAY: &[Beat] = &[
    Beat::new(0.0),
    Beat::new(0.25).translate(6.0, 0.0).rotate(0.3).easing(Easing::LINEAR),
    Beat::new(0.5).easing(Easing::LINEAR),
];

fn shifted(s: &Shift, _: &mut crate::Cx<Shift>) -> crate::El {
    let delayed = crate::el().key("delayed").absolute(100.0, 100.0).size(20.0, 20.0).fill(crate::Color::WHITE)
        .offset(s.offset, 0.0).rotate(s.rotate).sequence(Sequence::new(RISE).delay(1.0));
    let mut swaying = crate::el().key("swaying").absolute(100.0, 200.0).size(20.0, 20.0).fill(crate::Color::WHITE)
        .offset(s.offset, 0.0).rotate(s.rotate);
    if s.on {
        swaying = swaying.sequence(Sequence::new(SWAY).repeating());
    }
    crate::el().size(300.0, 300.0).child(delayed).child(swaying)
}

fn centre_of(rt: &crate::Runtime<Shift>, k: &str) -> [f32; 2] {
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).unwrap().rect;
    [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]
}

#[test]
fn a_delayed_one_shot_holds_its_first_beat_and_offset_changes_land_there_at_once() {
    let mut rt = crate::Runtime::new(Shift { offset: 0.0, rotate: 0.0, on: true }, shifted, (300.0, 300.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.2);
    // Waiting: the first beat (4 pt down, turned -0.4) on top of `El::offset`.
    let c = centre_of(&rt, "delayed");
    assert!((c[0] - 110.0).abs() < 0.05 && (c[1] - 114.0).abs() < 0.05, "waiting {c:?}");
    rt.update(|s, _| { s.offset = 10.0; s.rotate = 0.1; });
    rt.frame(1.0 / 120.0);
    let c = centre_of(&rt, "delayed");
    assert!((c[0] - 120.0).abs() < 0.05 && (c[1] - 114.0).abs() < 0.05, "lands at once {c:?}");
    assert!((rt.presented_pose("delayed").unwrap().rotation() + 0.3).abs() < 1e-5);
    // Then it plays and rests on its last beat over the new offset and rotation.
    for _ in 0..90 { rt.frame(1.0 / 60.0); }
    let c = centre_of(&rt, "delayed");
    assert!((c[0] - 120.0).abs() < 0.05 && (c[1] - 110.0).abs() < 0.05, "rests {c:?}");
    assert!((rt.presented_pose("delayed").unwrap().rotation() - 0.1).abs() < 1e-5);
}

#[test]
fn dropping_a_repeating_moving_sequence_springs_exactly_home_and_sleeps() {
    let mut rt = crate::Runtime::new(Shift { offset: 2.0, rotate: 0.05, on: true }, shifted, (300.0, 300.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..12 { rt.frame(1.0 / 60.0); }
    let swung = centre_of(&rt, "swaying");
    assert!(swung[0] > 113.0, "swaying {swung:?}");
    rt.update(|s, _| s.on = false);
    for _ in 0..240 { rt.frame(1.0 / 60.0); }
    let c = centre_of(&rt, "swaying");
    assert!((c[0] - 112.0).abs() < 1e-3 && (c[1] - 210.0).abs() < 1e-3, "home {c:?}");
    assert_eq!(rt.presented_pose("swaying").unwrap().rotation(), 0.05);
    assert!(!rt.animating);
}

#[test]
fn a_releasing_moving_sequence_returns_offset_and_rotate_to_element_rest_and_sleeps() {
    const FLOURISH: &[Beat] = &[
        Beat::new(0.0).translate(-6.0, 2.0).rotate(-0.4),
        Beat::new(0.2).translate(10.0, -4.0).rotate(std::f32::consts::PI).easing(Easing::LINEAR),
    ];
    struct Icon {
        play: u32,
        offset: [f32; 2],
        rotate: f32,
        delay: f64,
        reduced: bool,
        tick: u32,
    }
    fn view(s: &Icon, cx: &mut crate::Cx<Icon>) -> crate::El {
        if s.reduced { cx.reduced_motion(true); }
        let _ = s.tick;
        let mut seq = Sequence::new(FLOURISH).release();
        if s.delay > 0.0 { seq = seq.delay(s.delay); }
        crate::el().size(300.0, 300.0).child(
            crate::el().key(format!("icon-{}", s.play)).absolute(100.0, 100.0).size(20.0, 20.0)
                .fill(crate::Color::WHITE).transition(crate::Transition::none())
                .offset(s.offset[0], s.offset[1])
                .rotate(s.rotate).rotate_motion(crate::Curve::tween(0.2, Easing::LINEAR))
                .sequence(seq),
        )
    }
    let pose = |rt: &crate::Runtime<Icon>, play: u32| {
        let k = format!("icon-{play}");
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k.as_str())).unwrap().rect;
        let centre = [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5];
        (centre, rt.presented_pose(&k).unwrap().rotation())
    };
    let mut rt = crate::Runtime::new(
        Icon { play: 0, offset: [4.0, -3.0], rotate: 0.25, delay: 0.0, reduced: false, tick: 0 },
        view, (300.0, 300.0), crate::Env::new(true, 1.0),
    );
    // Starts on beat 0 on top of the element's own offset (4, -3) and rotation 0.25.
    assert!(rt.frame(0.0));
    let (c, rot) = pose(&rt, 0);
    assert!((c[0] - 108.0).abs() < 0.05 && (c[1] - 109.0).abs() < 0.05, "start {c:?}");
    assert!((rot - (0.25 - 0.4)).abs() < 1e-4, "start rot {rot}");
    // Mid-play (t = 0.1): translate (2, -1), rotate (PI - 0.4) / 2.
    assert!(rt.frame(0.1));
    let (c, rot) = pose(&rt, 0);
    assert!((c[0] - 116.0).abs() < 0.05 && (c[1] - 106.0).abs() < 0.05, "mid {c:?}");
    assert!((rot - (0.25 + (std::f32::consts::PI - 0.4) * 0.5)).abs() < 1e-3, "mid rot {rot}");
    // Unrelated commit on the exact ending frame must still snap cleanly to rest, never unwind.
    rt.update(|s, _| s.tick += 1);
    assert!(!rt.frame(0.1), "ending frame sleeps immediately");
    assert!(!rt.animating);
    assert_eq!(rt.wake_deadline(), None);
    let (c, rot) = pose(&rt, 0);
    assert!((c[0] - 114.0).abs() < 0.05 && (c[1] - 107.0).abs() < 0.05, "rest {c:?}");
    assert!((rot - 0.25).abs() < 1e-5, "rest rot {rot}");
    // Later unrelated commits keep the element at its own pose and asleep.
    rt.update(|s, _| s.tick += 1);
    assert!(!rt.frame(1.0 / 60.0));
    let (c, rot) = pose(&rt, 0);
    assert!((c[0] - 114.0).abs() < 0.05 && (c[1] - 107.0).abs() < 0.05);
    assert!((rot - 0.25).abs() < 1e-5);
    // A later `El::rotate` change still tweens on `rotate_motion` from the resting angle.
    rt.update(|s, _| s.rotate = 0.75);
    rt.frame(0.0);
    rt.frame(0.1);
    let (_, mid_rot) = pose(&rt, 0);
    assert!(mid_rot > 0.35 && mid_rot < 0.65, "rotate tweens after release: {mid_rot}");
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!((pose(&rt, 0).1 - 0.75).abs() < 1e-5);
    assert!(!rt.animating);
    // Changing the key replays the flourish over the new resting rotation, then releases back.
    rt.update(|s, _| s.play = 1);
    assert!(rt.frame(0.0));
    assert!((pose(&rt, 1).1 - (0.75 - 0.4)).abs() < 1e-4);
    assert!(!rt.frame(0.25));
    assert!(!rt.animating);
    let (c, rot) = pose(&rt, 1);
    assert!((c[0] - 114.0).abs() < 0.05 && (c[1] - 107.0).abs() < 0.05);
    assert!((rot - 0.75).abs() < 1e-5);
    // Delayed release keeps the element's own pose during the delay, then plays and releases.
    let mut delayed = crate::Runtime::new(
        Icon { play: 0, offset: [4.0, -3.0], rotate: 0.25, delay: 0.5, reduced: false, tick: 0 },
        view, (300.0, 300.0), crate::Env::new(true, 1.0),
    );
    assert!(!delayed.frame(0.0));
    assert_eq!(delayed.wake_deadline(), Some(0.5));
    let (c, rot) = pose(&delayed, 0);
    assert!((c[0] - 114.0).abs() < 0.05 && (c[1] - 107.0).abs() < 0.05, "delay rest {c:?}");
    assert!((rot - 0.25).abs() < 1e-5, "delay rest rot {rot}");
    assert!(delayed.frame(0.5));
    assert!((pose(&delayed, 0).1 - (0.25 - 0.4)).abs() < 1e-4);
    assert!(!delayed.frame(0.2));
    assert!(!delayed.animating);
    assert!((pose(&delayed, 0).1 - 0.25).abs() < 1e-5);
    // Reduce Motion rests immediately at the element's own pose and sleeps.
    let mut reduced = crate::Runtime::new(
        Icon { play: 0, offset: [4.0, -3.0], rotate: 0.25, delay: 0.0, reduced: true, tick: 0 },
        view, (300.0, 300.0), crate::Env::new(true, 1.0),
    );
    assert!(!reduced.frame(0.0));
    let (c, rot) = pose(&reduced, 0);
    assert!((c[0] - 114.0).abs() < 0.05 && (c[1] - 107.0).abs() < 0.05);
    assert!((rot - 0.25).abs() < 1e-5);
    assert_eq!(reduced.wake_deadline(), None);
}

#[test]
fn airborne_launch_flight_inh_and_growth_settled_callback_hold_invariants() {
    use crate::{Cx, El, GrowthSpec, ScrollSpec, col, el, text};

    struct LaunchGrow {
        sent: bool,
        settled_calls: usize,
    }

    fn view(s: &LaunchGrow, _: &mut Cx<LaunchGrow>) -> El {
        let mut list = col().key("list").growth(GrowthSpec::default()).w_full();
        list = list.child(el().key("row-0").h(24.0).w_full().child(text("zero")));
        if s.sent {
            list = list.child(
                el().key("Bubble")
                    .pixel_snap(false)
                    .h(36.0)
                    .w_full()
                    .on_growth_settled(|s: &mut LaunchGrow| s.settled_calls += 1)
                    .child(text("launched message")),
            );
        }
        col()
            .size(240.0, 180.0)
            .child(
                col().key("viewport")
                    .size(240.0, 120.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(list),
            )
            .child(el().key("Composer").size(240.0, 32.0).child(text("draft")))
    }

    let mut rt = crate::Runtime::new(
        LaunchGrow { sent: false, settled_calls: 0 },
        view,
        (240.0, 180.0),
        crate::Env::new(true, 2.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.sent = true;
        tx.launch("Composer", "Bubble");
    });
    assert!(rt.frame(1.0 / 120.0), "launch + growth starts animating");
    assert!(!rt.motion.flying.is_empty(), "launched Bubble is airborne");
    assert!(rt.core_mut().prepare_subtree_capture("viewport").is_ok());
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(rt.motion.flying.is_empty(), "launched Bubble settled");
    assert_eq!(rt.state.settled_calls, 1, "on_growth_settled fires exactly once when growth settles");
}

#[test]
fn settled_growth_stack_skips_cold_step_and_rearms_on_mutations() {
    use crate::{Color, Cx, El, GrowthSpec, col, el};

    struct State {
        rows: Vec<(&'static str, f32)>,
        width: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stack = col().key("stack").w(s.width).growth(GrowthSpec::default());
        for &(k, h) in &s.rows {
            stack = stack.child(el().key(k).w_full().h(h).fill(Color::WHITE));
        }
        el().size(320.0, 320.0).child(stack)
    }

    let node_id = |rt: &crate::Runtime<State>, key: &str| {
        rt.tree.iter_nodes().find(|n| n.named(key)).expect(key).id
    };
    let settle = |rt: &mut crate::Runtime<State>| {
        for _ in 0..360 {
            if !rt.frame(1.0 / 60.0) && !rt.motion.growth_active() {
                break;
            }
        }
        assert!(!rt.motion.growth_active(), "settled stack must clear growth_active");
    };

    let mut rt = crate::Runtime::new(
        State { rows: vec![("r1", 32.0)], width: 240.0 },
        view,
        (320.0, 320.0),
        crate::Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    settle(&mut rt);

    let stack_id = node_id(&rt, "stack");
    let r1_id = node_id(&rt, "r1");
    assert!(!rt.motion.stacks.is_empty());
    let h_before = rt.motion.grows[&r1_id].h;
    let cold0 = super::growth::step_growth_cold_calls();
    assert!(!rt.core_mut().step_growth(1.0 / 60.0));
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(
        super::growth::step_growth_cold_calls(),
        cold0,
        "settled growth stack must skip step_growth_cold"
    );
    assert_eq!(rt.motion.grows[&r1_id].h, h_before);

    // 1. Adding a row re-arms growth_active and settles to the new row's height.
    rt.update(|s, tx| {
        s.rows.push(("r2", 40.0));
        tx.animated();
    });
    rt.frame(0.0);
    assert!(rt.motion.growth_active(), "adding a row must re-arm growth_active");
    let r2_id = node_id(&rt, "r2");
    settle(&mut rt);
    assert!((rt.motion.grows[&r2_id].h - 40.0).abs() < 1e-4);

    // 2. Retargeting height re-arms growth_active and reaches the new target.
    rt.update(|s, tx| {
        s.rows[0].1 = 64.0;
        tx.animated();
    });
    rt.frame(0.0);
    assert!(rt.motion.growth_active(), "retargeting height must re-arm growth_active");
    settle(&mut rt);
    assert!((rt.motion.grows[&r1_id].h - 64.0).abs() < 1e-4);

    // 3. Removing a row enters `closing` and keeps growth_active until retired.
    rt.update(|s, tx| {
        s.rows.pop();
        tx.animated();
    });
    rt.frame(0.0);
    assert!(!rt.motion.stacks[&stack_id].closing.is_empty());
    assert!(rt.motion.growth_active(), "closing row must re-arm growth_active");
    settle(&mut rt);
    assert!(rt.motion.stacks[&stack_id].closing.is_empty());
    assert!(!rt.motion.grows.contains_key(&r2_id));

    // 4. Width + height change populates `pending_heights` and stays active until applied.
    rt.update(|s, tx| {
        s.width = 180.0;
        s.rows[0].1 = 80.0;
        tx.animated();
    });
    rt.frame(0.0);
    assert_eq!(rt.motion.stacks[&stack_id].pending_heights.get(&r1_id).copied(), Some(80.0));
    assert!(rt.motion.growth_active(), "pending_heights must re-arm growth_active");
    settle(&mut rt);
    assert!(rt.motion.stacks[&stack_id].pending_heights.is_empty());
    assert!((rt.motion.grows[&r1_id].h - 80.0).abs() < 1e-4);
}

#[test]
fn growth_settled_prefix_advances_clamps_and_matches_full_scan() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, col, el};

    #[derive(Clone)]
    struct State {
        rows: Vec<(&'static str, f32)>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let stack = col().key("stack").w(240.0).growth(GrowthSpec::default()).children(
            s.rows.iter().map(|&(k, h)| el().key(k).w_full().h(h).fill(Color::WHITE)),
        );
        el().size(320.0, 480.0).child(stack)
    }

    let make = || {
        let mut rt = Runtime::new(
            State { rows: vec![("r0", 32.0), ("r1", 32.0), ("r2", 32.0), ("r3", 32.0), ("r4", 32.0), ("r5", 32.0)] },
            view,
            (320.0, 480.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt
    };
    let mut rt = make();
    let mut full = make();
    let node_id = |r: &Runtime<State>, key: &str| r.tree.iter_nodes().find(|n| n.named(key)).expect(key).id;
    let node_ix = |r: &Runtime<State>, key: &str| r.tree.find_slot(|n| n.named(key)).expect(key);
    let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    let assert_eq_growth = |a: &Runtime<State>, b: &Runtime<State>, stack_id, label: &str| {
        let sa = &a.motion.stacks[&stack_id];
        let sb = &b.motion.stacks[&stack_id];
        assert_eq!(sa.order, sb.order, "{label}: order");
        assert_eq!(sa.settled_prefix, sb.settled_prefix, "{label}: settled_prefix");
        for id in &sa.order {
            let ga = a.motion.grows[id];
            let gb = b.motion.grows[id];
            assert_eq!(
                (ga.h.to_bits(), ga.v.to_bits(), ga.target.to_bits(), ga.mask.to_bits()),
                (gb.h.to_bits(), gb.v.to_bits(), gb.target.to_bits(), gb.mask.to_bits()),
                "{label}: track {id:?}",
            );
        }
        assert_eq!(bits(&a.paint.row_dy), bits(&b.paint.row_dy), "{label}: row_dy");
        assert_eq!(bits(&a.paint.row_h), bits(&b.paint.row_h), "{label}: row_h");
        assert_eq!(bits(&a.paint.row_mask), bits(&b.paint.row_mask), "{label}: row_mask");
    };
    let step_pair = |a: &mut Runtime<State>, b: &mut Runtime<State>, dt: f64| {
        let will_step = b.motion.growth_active() || b.commit.dirty;
        for s in b.motion.stacks.values_mut() {
            if will_step {
                s.invalidate_prefixes();
            } else {
                s.invalidate_place_prefix();
            }
        }
        let ma = a.frame(dt);
        let mb = b.frame(dt);
        assert_eq!(ma, mb, "frame moving mismatch");
        ma
    };
    let settle_pair = |a: &mut Runtime<State>, b: &mut Runtime<State>, stack_id, label: &str| {
        for i in 0..360 {
            let m = step_pair(a, b, 1.0 / 60.0);
            assert_eq_growth(a, b, stack_id, &format!("{label}#{i}"));
            if !m && !a.motion.growth_active() {
                break;
            }
        }
        assert!(!a.motion.growth_active(), "{label}: did not settle");
    };

    step_pair(&mut rt, &mut full, 0.0);
    let stack_id = node_id(&rt, "stack");
    settle_pair(&mut rt, &mut full, stack_id, "init");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 6);
    assert!(!rt.tree.has_ride_bottom);

    // 1. Append preserves settled_prefix and elides settled row_h entries while r6 animates.
    for r in [&mut rt, &mut full] {
        r.update(|s, tx| { s.rows.push(("r6", 40.0)); tx.animated(); });
    }
    step_pair(&mut rt, &mut full, 0.0);
    step_pair(&mut rt, &mut full, 1.0 / 60.0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 6);
    assert_eq!(rt.motion.stacks[&stack_id].place_prefix, 6);
    assert!(rt.paint.row_h_at(node_ix(&rt, "r0")) < 0.0, "settled prefix row_h must stay elided");
    assert!(rt.paint.row_h_at(node_ix(&rt, "r6")) >= 0.0, "growing tail row_h must be written");
    assert_eq_growth(&rt, &full, stack_id, "append");
    settle_pair(&mut rt, &mut full, stack_id, "append-settle");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 7);

    // 2. Middle re-target clamps settled_prefix to the touched index.
    for r in [&mut rt, &mut full] {
        r.update(|s, tx| { s.rows[3].1 = 64.0; tx.animated(); });
    }
    step_pair(&mut rt, &mut full, 0.0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 3);
    assert_eq_growth(&rt, &full, stack_id, "mid-retarget");
    settle_pair(&mut rt, &mut full, stack_id, "mid-settle");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 7);

    // 3. Prepend clamps settled_prefix to 0.
    for r in [&mut rt, &mut full] {
        r.update(|s, tx| { s.rows.insert(0, ("r_pre", 28.0)); tx.animated(); });
    }
    step_pair(&mut rt, &mut full, 0.0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 0);
    assert_eq_growth(&rt, &full, stack_id, "prepend");
    settle_pair(&mut rt, &mut full, stack_id, "prepend-settle");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 8);

    // 4. Removing r4 (index 5) enters closing and clamps settled_prefix to 5.
    for r in [&mut rt, &mut full] {
        r.update(|s, tx| { s.rows.remove(5); tx.animated(); });
    }
    step_pair(&mut rt, &mut full, 0.0);
    assert!(!rt.motion.stacks[&stack_id].closing.is_empty());
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 5);
    assert_eq_growth(&rt, &full, stack_id, "closing");
    settle_pair(&mut rt, &mut full, stack_id, "closing-settle");
    assert!(rt.motion.stacks[&stack_id].closing.is_empty());
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 7);
}

#[test]
fn growth_place_prefix_invalidates_on_land_frame_instant_set_frame_and_live_rect() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Live, Runtime, col, el};
    use rune_motion::{LayoutAnim, Rect};

    const DT: f64 = 1.0 / 120.0;

    struct State {
        rows: Vec<(&'static str, f32)>,
        r1_rect: Option<Live<[f32; 4]>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let stack = col().key("stack").w(240.0).growth(GrowthSpec::default()).children(
            s.rows.iter().map(|&(k, h)| {
                let mut row = el().key(k).w_full().h(h).fill(Color::WHITE);
                if k == "r1"
                    && let Some(live) = &s.r1_rect
                {
                    row = row.live_rect(live);
                }
                row
            }),
        );
        el().size(320.0, 480.0).child(stack)
    }

    let node_id = |r: &Runtime<State>, key: &str| r.tree.iter_nodes().find(|n| n.named(key)).expect(key).id;
    let node_ix = |r: &Runtime<State>, key: &str| r.tree.find_slot(|n| n.named(key)).expect(key);
    let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    let step_pair = |a: &mut Runtime<State>, b: &mut Runtime<State>, dt: f64| {
        let will_step = b.motion.growth_active() || b.commit.dirty;
        for s in b.motion.stacks.values_mut() {
            if will_step {
                s.invalidate_prefixes();
            } else {
                s.invalidate_place_prefix();
            }
        }
        assert_eq!(a.frame(dt), b.frame(dt), "frame moving mismatch");
    };
    let assert_place_eq = |a: &Runtime<State>, b: &Runtime<State>, stack_id, label: &str| {
        assert_eq!(a.motion.stacks[&stack_id].place_prefix, b.motion.stacks[&stack_id].place_prefix, "{label}: place_prefix");
        assert_eq!(bits(&a.paint.row_dy), bits(&b.paint.row_dy), "{label}: row_dy");
        assert_eq!(bits(&a.paint.row_h), bits(&b.paint.row_h), "{label}: row_h");
        assert_eq!(bits(&a.paint.row_mask), bits(&b.paint.row_mask), "{label}: row_mask");
    };

    for scale in [1.0_f32, 1.0520834_f32] {
        // 1. Direct `land_frame` and `LayoutAnim::INSTANT` `set_frame` on resting prefix rows.
        let make = |with_live: bool| {
            let mut rt = Runtime::new(
                State {
                    rows: vec![("r0", 32.0), ("r1", 32.0), ("r2", 32.0), ("r3", 32.0), ("r4", 32.0)],
                    r1_rect: with_live.then(|| Live::new([0.0, 32.0, 240.0, 32.0])),
                },
                view,
                (320.0, 480.0),
                Env::new(true, scale),
            );
            rt.set_system_reduced_motion(false);
            rt
        };
        let (mut rt, mut full) = (make(false), make(false));
        step_pair(&mut rt, &mut full, 0.0);
        for _ in 0..10 {
            step_pair(&mut rt, &mut full, DT);
            if !rt.motion.growth_active() {
                break;
            }
        }
        for r in [&mut rt, &mut full] {
            r.update(|s, tx| { s.rows.push(("r5", 40.0)); tx.animated(); });
        }
        step_pair(&mut rt, &mut full, 0.0);
        step_pair(&mut rt, &mut full, DT);
        let stack_id = node_id(&rt, "stack");
        let (r0_ix, r1_ix, r2_ix) = (node_ix(&rt, "r0"), node_ix(&rt, "r1"), node_ix(&rt, "r2"));
        let (r1_id, r2_id) = (node_id(&rt, "r1"), node_id(&rt, "r2"));
        assert_eq!(rt.motion.stacks[&stack_id].place_prefix, 5, "scale={scale}: warm prefix");
        assert!(rt.paint.row_h_at(r2_ix) < 0.0, "scale={scale}: r2 initially elided");

        let g0 = rt.scene.frame_land_gen();
        for r in [&mut rt, &mut full] {
            r.core_mut().ensure_scene_mounted_id(r2_id);
            r.scene.land_frame(r2_id, Rect::new(0.0, 64.0, 240.0, 50.0));
        }
        assert!(rt.scene.frame_land_gen() > g0, "scale={scale}: land_frame must bump frame_land_gen");
        step_pair(&mut rt, &mut full, DT);
        assert_eq!(rt.motion.stacks[&stack_id].place_prefix, 2, "scale={scale}: land_frame clamps prefix");
        assert!(rt.paint.row_h_at(r1_ix) < 0.0);
        assert_eq!(rt.paint.row_h_at(r2_ix), 32.0, "scale={scale}: r2 row_h restored");
        assert_place_eq(&rt, &full, stack_id, &format!("scale={scale} land_frame"));

        let g1 = rt.scene.frame_land_gen();
        for r in [&mut rt, &mut full] {
            r.scene.set_frame(r2_id, Rect::new(0.0, 64.0, 240.0, 32.0), LayoutAnim::INSTANT);
        }
        assert!(rt.scene.frame_land_gen() > g1, "scale={scale}: instant set_frame restore bumps gen");
        step_pair(&mut rt, &mut full, DT);
        assert_eq!(rt.motion.stacks[&stack_id].place_prefix, 5, "scale={scale}: prefix recovers");
        assert!(rt.paint.row_h_at(r2_ix) < 0.0);
        assert_place_eq(&rt, &full, stack_id, &format!("scale={scale} restore"));

        let g2 = rt.scene.frame_land_gen();
        for r in [&mut rt, &mut full] {
            r.core_mut().ensure_scene_mounted_id(r1_id);
            r.scene.set_frame(r1_id, Rect::new(0.0, 32.0, 240.0, 48.0), LayoutAnim::INSTANT);
        }
        assert!(rt.scene.frame_land_gen() > g2, "scale={scale}: instant set_frame bumps gen");
        step_pair(&mut rt, &mut full, DT);
        step_pair(&mut rt, &mut full, DT);
        assert_eq!(rt.motion.stacks[&stack_id].place_prefix, 1, "scale={scale}: set_frame clamps prefix");
        assert!(rt.paint.row_h_at(r0_ix) < 0.0);
        assert_eq!(rt.paint.row_h_at(r1_ix), 32.0);
        assert_place_eq(&rt, &full, stack_id, &format!("scale={scale} set_frame"));

        // 2. `El::live_rect` rows are excluded from `elide_row` and bump `frame_land_gen` on snap.
        let (mut lrt, mut lfull) = (make(true), make(true));
        step_pair(&mut lrt, &mut lfull, 0.0);
        for _ in 0..10 {
            step_pair(&mut lrt, &mut lfull, DT);
            if !lrt.motion.growth_active() {
                break;
            }
        }
        for r in [&mut lrt, &mut lfull] {
            r.update(|s, tx| { s.rows.push(("r5", 40.0)); tx.animated(); });
        }
        step_pair(&mut lrt, &mut lfull, 0.0);
        step_pair(&mut lrt, &mut lfull, DT);
        let lstack = node_id(&lrt, "stack");
        let (lr0_ix, lr1_ix) = (node_ix(&lrt, "r0"), node_ix(&lrt, "r1"));
        assert!(lrt.tree.node(lr1_ix).has_live_rect());
        assert_eq!(lrt.motion.stacks[&lstack].place_prefix, 1, "scale={scale}: live_rect stops elision");
        assert!(lrt.paint.row_h_at(lr0_ix) < 0.0);
        assert_eq!(lrt.paint.row_h_at(lr1_ix), 32.0);
        let gl = lrt.scene.frame_land_gen();
        for r in [&mut lrt, &mut lfull] {
            r.state.r1_rect.as_ref().unwrap().snap([0.0, 32.0, 240.0, 52.0]);
        }
        step_pair(&mut lrt, &mut lfull, DT);
        assert!(lrt.scene.frame_land_gen() > gl, "scale={scale}: live_rect snap bumps frame_land_gen");
        assert_eq!(lrt.motion.stacks[&lstack].place_prefix, 1);
        assert_eq!(lrt.paint.row_h_at(lr1_ix), 32.0);
        assert_place_eq(&lrt, &lfull, lstack, &format!("scale={scale} live_rect"));
    }
}

#[test]
fn growth_settled_prefix_h_cache_matches_full_sum_and_invalidates() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, col, el};
    use rune_runtime::runtime::types::RowMargin;

    #[derive(Clone)]
    struct State {
        rows: Vec<(&'static str, f32)>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let stack = col().key("stack").w(240.0).gap(6.0).growth(GrowthSpec::default()).children(
            s.rows.iter().map(|&(k, h)| el().key(k).w_full().h(h).fill(Color::WHITE)),
        );
        el().size(320.0, 480.0).child(stack)
    }

    let mut rt = Runtime::new(
        State {
            rows: vec![
                ("r0", 33.3),
                ("r1", 17.7),
                ("r2", 24.1),
                ("r3", 41.9),
                ("r4", 19.3),
                ("r5", 28.6),
            ],
        },
        view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let stack_id = rt.tree.iter_nodes().find(|n| n.named("stack")).unwrap().id;

    let assert_h_parity = |r: &Runtime<State>, label: &str| {
        let st = &r.motion.stacks[&stack_id];
        let cached = super::MotionState::stack_presented_h(st, &st.order, &r.motion.grows);
        // Cloned `Vec` has a distinct pointer, forcing the uncached full sum.
        let cloned_order = st.order.clone();
        let full = super::MotionState::stack_presented_h(st, &cloned_order, &r.motion.grows);
        assert_eq!(cached.to_bits(), full.to_bits(), "{label}: cached={cached} != full={full}");
        assert!(st.settled_prefix_h_len <= st.settled_prefix, "{label}: len > settled_prefix");
    };
    let settle = |r: &mut Runtime<State>, label: &str| {
        for i in 0..360 {
            let m = r.frame(1.0 / 60.0);
            assert_h_parity(r, &format!("{label}#{i}"));
            if !m && !r.motion.growth_active() {
                break;
            }
        }
        assert!(!r.motion.growth_active(), "{label}: did not settle");
    };

    settle(&mut rt, "init");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 6);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 6);
    let init_prefix_h = rt.motion.stacks[&stack_id].settled_prefix_h;

    // 1. Append preserves cached prefix sum while the new tail row animates.
    rt.update(|s, tx| { s.rows.push(("r6", 40.2)); tx.animated(); });
    rt.frame(0.0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 6);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 6);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h.to_bits(), init_prefix_h.to_bits());
    assert_h_parity(&rt, "append-frame0");
    settle(&mut rt, "append");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 7);

    // 2. Middle re-target clamps settled prefix and rebuilds the shorter cached prefix sum.
    rt.update(|s, tx| { s.rows[3].1 = 64.7; tx.animated(); });
    rt.frame(0.0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 3);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 3);
    assert_h_parity(&rt, "mid-retarget");
    settle(&mut rt, "mid");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 7);

    // 3. Prepend clamps settled prefix to 0 and clears cached sum.
    rt.update(|s, tx| { s.rows.insert(0, ("r_pre", 28.4)); tx.animated(); });
    rt.frame(0.0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h.to_bits(), 0.0_f64.to_bits());
    assert_h_parity(&rt, "prepend");
    settle(&mut rt, "prepend-settle");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 8);

    // 4. Remove enters closing (bypasses cache), then settles back to a valid cached prefix.
    rt.update(|s, tx| { s.rows.remove(5); tx.animated(); });
    rt.frame(0.0);
    assert!(!rt.motion.stacks[&stack_id].closing.is_empty());
    assert_h_parity(&rt, "closing");
    settle(&mut rt, "closing-settle");
    assert!(rt.motion.stacks[&stack_id].closing.is_empty());
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 7);

    // 5. `mark_growth_active()` resets the cached prefix immediately, and stepping rebuilds it.
    rt.motion.mark_growth_active();
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix, 0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 0);
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h.to_bits(), 0.0_f64.to_bits());
    assert_h_parity(&rt, "after-mark-active");
    settle(&mut rt, "rebuild-after-mark-active");
    assert_eq!(rt.motion.stacks[&stack_id].settled_prefix_h_len, 7);

    // 6. Subslice order, non-empty margins, and non-empty nested_deficits bypass cache cleanly.
    let mut probe = rt.motion.stacks[&stack_id].clone();
    let sub_h = super::MotionState::stack_presented_h(&probe, &probe.order[..3], &rt.motion.grows);
    let sub_clone = probe.order[..3].to_vec();
    assert_eq!(
        sub_h.to_bits(),
        super::MotionState::stack_presented_h(&probe, &sub_clone, &rt.motion.grows).to_bits(),
    );
    let r0_id = probe.order[0];
    probe.margins.insert(r0_id, RowMargin::settled(4.0, 2.0));
    let m_order = probe.order.clone();
    assert_eq!(
        super::MotionState::stack_presented_h(&probe, &probe.order, &rt.motion.grows).to_bits(),
        super::MotionState::stack_presented_h(&probe, &m_order, &rt.motion.grows).to_bits(),
    );
    probe.margins.clear();
    probe.nested_deficits.insert(r0_id, 5.5);
    assert_eq!(
        super::MotionState::stack_presented_h(&probe, &probe.order, &rt.motion.grows).to_bits(),
        super::MotionState::stack_presented_h(&probe, &m_order, &rt.motion.grows).to_bits(),
    );
}
