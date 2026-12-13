use rune::{Color, Cx, El, Env, Runtime, Spring, col, el};

const DT: f64 = 1.0 / 120.0;

struct Card {
    streaming: bool,
    width: f32,
    goal: f32,
    instant: bool,
}

fn view(s: &Card, _: &mut Cx<Card>) -> El {
    let spring = Spring::new(0.4, 0.0);
    let fit = |e: El| {
        if s.instant { e.instant_changes() } else if s.streaming { e.reflow_motion(spring) } else { e }
    };
    let goal = s.goal;
    // The port has its own pose spring but its layout never changes.
    let port = el().key("port").size(160.0, 30.0).shape_between_morph(
        [], goal, spring, |a, b, t| a + (b - a) * t,
        move |_, pose, shape| shape.rect([0.0, 0.0, pose.copied().unwrap_or(goal), 6.0], Color::WHITE),
    );
    col().child(col().key("strip").size(480.0, 80.0).scroll_x()
        .child(fit(el().key("canvas").size(s.width, 40.0))))
        .child(fit(port))
}

fn turning() -> Runtime<Card> {
    turning_with(view)
}

fn turning_with(view: fn(&Card, &mut Cx<Card>) -> El) -> Runtime<Card> {
    let card = Card { streaming: true, width: 640.0, goal: 20.0, instant: false };
    let mut rt = Runtime::new(card, view, (480.0, 150.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_x("strip", 80.0));
    rt.frame(DT);
    rt.update(|s, tx| { tx.instant(); s.width = 300.0; s.goal = 120.0; });
    for _ in 0..4 { assert!(rt.frame(DT)); }
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 80.0);
    assert!((21.0..119.0).contains(&port(&rt)));
    rt
}

fn port(rt: &Runtime<Card>) -> f32 {
    rt.instances().iter().find(|i| i.fill[3] == 1.0).unwrap().rect[2]
}

fn close_during_turn(check: impl Fn(&Runtime<Card>, &Runtime<Card>)) {
    let mut reference = turning();
    let mut closing = turning();
    for k in 0..180 {
        if k < 8 { closing.update(|s, tx| { s.streaming = false; tx.instant(); }); }
        let moving = reference.frame(DT);
        let more = closing.frame(DT);
        check(&closing, &reference);
        assert_eq!(more, moving);
        if !moving {
            assert!(!closing.frame(DT));
            return;
        }
    }
    panic!("turn never landed");
}

#[test]
fn closing_stream_keeps_the_moving_scroll_limit() {
    close_during_turn(|rt, reference| {
        assert_eq!(rt.scroll_offset_f64("strip"), reference.scroll_offset_f64("strip"));
        assert_eq!(rt.scroll_max_f64("strip"), reference.scroll_max_f64("strip"));
    });
}

#[test]
fn closing_stream_keeps_the_port_on_its_original_trajectory() {
    close_during_turn(|rt, reference| assert_eq!(port(rt), port(reference)));
}

#[test]
fn a_new_ordinary_resize_and_pose_do_not_inherit_the_reflow() {
    let mut rt = turning();
    rt.update(|s, tx| { s.streaming = false; tx.instant(); });
    rt.frame(DT);
    rt.update(|s, tx| { s.width = 900.0; s.goal = 60.0; tx.scroll_to_x("strip", 400.0); });
    rt.frame(DT);
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 400.0);
    assert_ne!(port(&rt), 60.0);
    rt.update(|_, tx| tx.instant());
    rt.frame(DT);
    assert_eq!(port(&rt), 60.0);
}

#[test]
fn a_quiet_change_of_goal_or_explicit_landing_stops_the_port() {
    for mode in ["changed", "settle", "instant", "reduced"] {
        let mut rt = turning();
        if mode == "reduced" { rt.set_system_reduced_motion(true); }
        rt.update(|s, tx| {
            s.streaming = false;
            tx.instant();
            match mode {
                "changed" => s.goal = 60.0,
                "settle" => tx.settle(),
                "instant" => s.instant = true,
                _ => {}
            }
        });
        let moving = rt.frame(DT);
        if mode == "changed" {
            assert_eq!(port(&rt), 60.0);
            assert!(moving, "the frame still has the same goal");
        } else {
            assert_eq!(port(&rt), 120.0, "{mode}");
            assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 0.0, "{mode}");
            assert!(!moving, "{mode}");
        }
    }
}

#[test]
fn unrelated_commits_in_a_growth_row_keep_the_turn_after_close() {
    let mut reference = turning();
    let mut row = turning_with(|s, cx| view(s, cx).growth(rune::GrowthSpec::default()));
    row.update(|s, tx| { s.streaming = false; tx.instant(); });
    for k in 0..180 {
        if k > 0 { row.update(|_, _| {}); }
        let moving = reference.frame(DT);
        let more = row.frame(DT);
        assert_eq!(row.scroll_offset_f64("strip"), reference.scroll_offset_f64("strip"), "frame {k}");
        assert_eq!(row.scroll_max_f64("strip"), reference.scroll_max_f64("strip"), "frame {k}");
        assert_eq!(port(&row), port(&reference), "frame {k}");
        if !moving {
            assert!(!more && !row.frame(DT));
            return;
        }
    }
    panic!("turn never landed");
}

#[test]
fn hiding_a_turn_lands_the_frame_and_port_together() {
    let mut rt = turning_with(|s, cx| view(s, cx).hidden(!s.streaming));
    rt.update(|s, tx| { s.streaming = false; tx.instant(); });
    assert!(!rt.frame(DT), "hidden turn kept waking");
    rt.update(|s, tx| { s.streaming = true; tx.instant(); });
    assert!(!rt.frame(DT));
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 0.0);
    assert_eq!(port(&rt), 120.0);
}

#[test]
fn a_turn_out_of_sight_before_and_after_the_commit_lands() {
    let mut rt = turning_with(|s, cx| view(s, cx).reflow_motion(Spring::SMOOTH)
        .opacity(if s.streaming { 1.0 } else { 0.0 }));
    rt.update(|s, tx| { s.streaming = false; tx.instant(); });
    rt.frame(DT);
    rt.update(|_, tx| tx.instant());
    assert!(!rt.frame(DT), "unseen turn kept waking");
    assert_eq!(rt.scroll_max_f64("strip").unwrap().0, 0.0);
}

#[test]
fn a_new_sibling_stays_with_the_moving_edge_after_close() {
    let mut rt = Runtime::new((false, true), |&(added, live): &(bool, bool), _| {
        let fit = |e: El| if live { e.reflow_motion(Spring::SMOOTH) } else { e };
        let first = fit(el().key("before").size(100.0, if added { 40.0 } else { 80.0 }));
        let next = added.then(|| fit(el().key("next").size(100.0, 40.0).offset(1.0, 0.0)));
        col().growth(rune::GrowthSpec::default()).child(col().key("row").streaming(live).child(first).children(next))
    }, (200.0, 160.0), Env::new(true, 2.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    rt.update(|s, _| s.0 = true);
    for tick in 0..90 {
        if tick == 3 { rt.update(|s, tx| { s.1 = false; tx.instant(); }); }
        if tick == 4 { rt.update(|_, _| {}); }
        rt.frame(DT);
        let nodes = rt.elements();
        let rect = |key: &str| nodes.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        let a = rect("before");
        let b = rect("next");
        if tick == 3 { assert!(a[3] > 45.0); }
        assert!((a[1] + a[3] - b[1]).abs() < 0.5, "tick {tick}: {a:?}, {b:?}");
    }
}
