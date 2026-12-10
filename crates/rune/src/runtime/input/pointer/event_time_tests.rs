//! Per-event timestamps on [`Drag::time`] and [`WheelEvent::time`] across headless and live
//! clocks, including multiple events coalesced into a single frame (`#4545`).

use std::time::Duration;

use crate::el::{Drag, El, Phase, col, el};
use crate::{Cx, Env, GesturePhase, Key, KeyEvent, Mods, PointerButton, Runtime, SwipeEdge, TouchPhase, WheelEvent};

fn assert_time_near(actual: f64, expected: f64, context: &str) {
    assert!(
        actual.is_finite() && (actual - expected).abs() <= 1e-9,
        "{context}: expected time {expected}, got {actual}",
    );
}

#[test]
fn headless_touch_drag_preserves_distinct_per_event_times_in_one_frame() {
    #[derive(Default)]
    struct Log {
        events: Vec<(Phase, f32, f64, f64, bool, bool)>,
    }

    fn view(_: &Log, _: &mut Cx<Log>) -> El {
        el().key("pad").size(300.0, 300.0).on_drag(|s: &mut Log, d: &mut Drag, tx| {
            s.events.push((d.phase, d.x, d.time(), tx.clock(), tx.input_time().is_some(), d.cancelled()));
        })
    }

    let mut rt = Runtime::new(Log::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Exact #4545 headless repro: four touch phases batched before a single frame.
    rt.touch(1, TouchPhase::Started, 100.0, 100.0, 0.000);
    rt.touch(1, TouchPhase::Moved, 140.0, 100.0, 0.016);
    rt.touch(1, TouchPhase::Moved, 220.0, 100.0, 0.032);
    rt.touch(1, TouchPhase::Ended, 220.0, 100.0, 0.040);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.events.len(), 4);
    let expected = [
        (Phase::Down, 100.0, 0.000),
        (Phase::Move, 140.0, 0.016),
        (Phase::Move, 220.0, 0.032),
        (Phase::Up, 220.0, 0.040),
    ];
    for (idx, (&(phase, x, time, clock, has_input_time, cancelled), &(ep, ex, et))) in
        rt.state.events.iter().zip(&expected).enumerate()
    {
        assert_eq!((phase, x), (ep, ex), "event {idx} phase/x");
        assert_time_near(time, et, &format!("event {idx} Drag::time"));
        assert_time_near(clock, 1.0 / 60.0, "all batched events share Tx::clock");
        assert!(!has_input_time, "headless touch keeps Tx::input_time None");
        assert!(!cancelled, "normal touch end is not cancelled");
    }

    // Arbitrary non-zero steady epoch + cancelled touch end preserve exact caller seconds.
    rt.update(|s, _| s.events.clear());
    let t0 = 1234.5;
    rt.touch(2, TouchPhase::Started, 100.0, 100.0, t0);
    rt.touch(2, TouchPhase::Moved, 140.0, 100.0, t0 + 0.012);
    rt.touch(2, TouchPhase::Cancelled, 140.0, 100.0, t0 + 0.025);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.events.len(), 3);
    assert_time_near(rt.state.events[0].2, t0, "epoch Down");
    assert_time_near(rt.state.events[1].2, t0 + 0.012, "epoch Move");
    assert_time_near(rt.state.events[2].2, t0 + 0.025, "epoch Cancelled Up");
    assert!(rt.state.events[2].5, "TouchPhase::Cancelled sets Drag::cancelled()");
}

#[test]
fn headless_mouse_drag_and_live_input_scope_keep_per_event_times() {
    #[derive(Default)]
    struct Log {
        events: Vec<(Phase, f64)>,
    }

    fn view(_: &Log, _: &mut Cx<Log>) -> El {
        el().key("pad").size(300.0, 300.0).on_drag(|s: &mut Log, d: &mut Drag, _| {
            s.events.push((d.phase, d.time()));
        })
    }

    // 1. Headless mouse drag follows the runtime virtual clock at each input call.
    let mut rt = Runtime::new(Log::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(20.0, 20.0);
    rt.frame(0.016);
    rt.pointer_move(40.0, 20.0);
    rt.frame(0.024);
    rt.pointer_up(40.0, 20.0);
    rt.frame(0.0);

    assert_eq!(rt.state.events.len(), 3);
    assert_eq!(rt.state.events[0].0, Phase::Down);
    assert_time_near(rt.state.events[0].1, 0.0, "mouse Down at virtual 0.0");
    assert_eq!(rt.state.events[1].0, Phase::Move);
    assert_time_near(rt.state.events[1].1, 0.016, "mouse Move at virtual 0.016");
    assert_eq!(rt.state.events[2].0, Phase::Up);
    assert_time_near(rt.state.events[2].1, 0.040, "mouse Up at virtual 0.040");

    // 2. Live window (`wall_start` + `input::time::scope`): multiple moves batched into one frame
    //    (e.g. 120 Hz digitizer/mouse on a 60 Hz display) each retain their own window-clock time.
    rt.update(|s, _| s.events.clear());
    let wall_start = crate::time::now();
    rt.wall_start = Some(wall_start);
    let [t0, t1, t2, t3] = [2, 10, 18, 26].map(|ms| wall_start + Duration::from_millis(ms));
    {
        let _input = crate::input::time::scope(Some(t0));
        rt.pointer_down(20.0, 20.0);
    }
    {
        let _input = crate::input::time::scope(Some(t1));
        rt.pointer_move(40.0, 20.0);
    }
    {
        let _input = crate::input::time::scope(Some(t2));
        rt.pointer_move(60.0, 20.0);
    }
    {
        let _input = crate::input::time::scope(Some(t3));
        rt.pointer_up(60.0, 20.0);
    }
    rt.frame(0.0);

    assert_eq!(rt.state.events.len(), 4);
    for (idx, (expected_phase, expected_s)) in [
        (Phase::Down, 0.002),
        (Phase::Move, 0.010),
        (Phase::Move, 0.018),
        (Phase::Up, 0.026),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(rt.state.events[idx].0, expected_phase);
        assert_time_near(rt.state.events[idx].1, expected_s, &format!("live event {idx}"));
    }
}

#[test]
fn edge_drag_claims_drag_axis_and_secondary_button_preserve_event_times() {
    #[derive(Default)]
    struct S {
        edge: Vec<(Phase, f64, bool)>,
        child: Vec<(Phase, f64, bool)>,
        claimed: Vec<(Phase, f64, bool)>,
        secondary: Vec<(PointerButton, Phase, f64)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .size(300.0, 300.0)
            .on_edge_drag(SwipeEdge::Left, 20.0, |s: &mut S, d: &mut Drag, _| {
                s.edge.push((d.phase, d.time(), d.cancelled()));
            })
            .child(
                col()
                    .key("claimer")
                    .size(300.0, 150.0)
                    .claims_drag_axis(true)
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        s.claimed.push((d.phase, d.time(), d.cancelled()));
                    })
                    .child(
                        el().key("vdrag")
                            .size(300.0, 150.0)
                            .touch_drag_axis(false)
                            .on_drag(|s: &mut S, d: &mut Drag, _| {
                                s.child.push((d.phase, d.time(), d.cancelled()));
                            }),
                    ),
            )
            .child(
                el().key("sec")
                    .size(300.0, 150.0)
                    .pointer_buttons([PointerButton::Secondary])
                    .on_drag(|s: &mut S, d: &mut Drag, tx| {
                        s.secondary.push((tx.button(), d.phase, d.time()));
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Edge drag: Down preserves origin touch time (50.0), Move/Up get their own event times.
    rt.touch(1, TouchPhase::Started, 5.0, 50.0, 50.0);
    rt.touch(1, TouchPhase::Moved, 8.0, 50.0, 50.100);
    rt.touch(1, TouchPhase::Moved, 40.0, 50.0, 50.116);
    rt.touch(1, TouchPhase::Ended, 40.0, 50.0, 50.132);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.edge.len(), 3);
    assert_eq!(rt.state.edge[0].0, Phase::Down);
    assert_time_near(rt.state.edge[0].1, 50.0, "edge Down keeps origin down_time");
    assert_eq!(rt.state.edge[1].0, Phase::Move);
    assert_time_near(rt.state.edge[1].1, 50.116, "edge Move");
    assert_eq!((rt.state.edge[2].0, rt.state.edge[2].2), (Phase::Up, false));
    assert_time_near(rt.state.edge[2].1, 50.132, "edge Up");

    // Cancelled edge drag carries the cancel touch timestamp.
    rt.update(|s, _| s.edge.clear());
    rt.touch(2, TouchPhase::Started, 5.0, 50.0, 60.0);
    rt.touch(2, TouchPhase::Moved, 40.0, 50.0, 60.016);
    rt.touch(2, TouchPhase::Cancelled, 40.0, 50.0, 60.032);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.edge.last().unwrap().0, rt.state.edge.last().unwrap().2), (Phase::Up, true));
    assert_time_near(rt.state.edge.last().unwrap().1, 60.032, "edge Cancelled Up");

    // 2. claims_drag_axis handoff: child's cancelled Up gets handoff time (10.016), claiming
    //    ancestor's Down preserves original press time (10.000), Move/Up get their own times.
    rt.update(|s, _| {
        s.child.clear();
        s.claimed.clear();
    });
    rt.touch(3, TouchPhase::Started, 100.0, 50.0, 10.000);
    rt.touch(3, TouchPhase::Moved, 140.0, 50.0, 10.016);
    rt.touch(3, TouchPhase::Moved, 180.0, 50.0, 10.032);
    rt.touch(3, TouchPhase::Ended, 180.0, 50.0, 10.048);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.child.len(), 2);
    assert_eq!((rt.state.child[0].0, rt.state.child[0].2), (Phase::Down, false));
    assert_time_near(rt.state.child[0].1, 10.000, "child Down");
    assert_eq!((rt.state.child[1].0, rt.state.child[1].2), (Phase::Up, true));
    assert_time_near(rt.state.child[1].1, 10.016, "child cancelled Up on claim");

    assert_eq!(rt.state.claimed.len(), 4);
    assert_eq!(rt.state.claimed[0].0, Phase::Down);
    assert_time_near(rt.state.claimed[0].1, 10.000, "claimer Down preserves press time");
    assert_eq!(rt.state.claimed[1].0, Phase::Move);
    assert_time_near(rt.state.claimed[1].1, 10.016, "claimer first Move");
    assert_eq!(rt.state.claimed[2].0, Phase::Move);
    assert_time_near(rt.state.claimed[2].1, 10.032, "claimer second Move");
    assert_eq!((rt.state.claimed[3].0, rt.state.claimed[3].2), (Phase::Up, false));
    assert_time_near(rt.state.claimed[3].1, 10.048, "claimer Up");

    // 3. Secondary button drag follows the virtual clock.
    let base = rt.clock;
    rt.secondary_down(100.0, 200.0);
    rt.frame(0.020);
    rt.pointer_move(120.0, 210.0);
    rt.frame(0.030);
    rt.secondary_up(120.0, 210.0);
    rt.frame(0.0);

    assert_eq!(rt.state.secondary.len(), 3);
    assert_eq!((rt.state.secondary[0].0, rt.state.secondary[0].1), (PointerButton::Secondary, Phase::Down));
    assert_time_near(rt.state.secondary[0].2, base, "secondary Down");
    assert_time_near(rt.state.secondary[1].2, base + 0.020, "secondary Move");
    assert_time_near(rt.state.secondary[2].2, base + 0.050, "secondary Up");
}

#[test]
fn drag_repeat_and_escape_cancel_extrapolate_touch_epoch_monotonically() {
    #[derive(Default)]
    struct S {
        repeats: Vec<f64>,
        cancel: Option<(f64, bool, bool)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad").size(200.0, 200.0).on_drag(|s: &mut S, d: &mut Drag, tx| {
            if d.phase == Phase::Move {
                if tx.drag_repeat() {
                    s.repeats.push(d.time());
                }
                tx.drag_repeat_after(Duration::from_millis(32));
            } else if d.phase == Phase::Up && d.cancelled() {
                s.cancel = Some((d.time(), d.cancelled(), d.escaped()));
            }
        })
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 20.0, 100.0, 900.000);
    rt.touch(1, TouchPhase::Moved, 40.0, 100.0, 900.016);
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(0.016);
    }

    assert!(rt.state.repeats.len() >= 2, "expected repeats, got {:?}", rt.state.repeats);
    assert!(
        rt.state.repeats[0] > 900.016,
        "repeat must extrapolate on touch epoch (900.x), got {}",
        rt.state.repeats[0],
    );
    assert!(
        rt.state.repeats.windows(2).all(|w| w[1] > w[0]),
        "repeat times must strictly increase: {:?}",
        rt.state.repeats,
    );

    let last_repeat = *rt.state.repeats.last().unwrap();
    rt.frame(0.016);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    let (cancel_t, cancelled, escaped) = rt.state.cancel.expect("Escape must cancel active touch drag");
    assert!(cancelled && escaped);
    assert!(cancel_t >= last_repeat, "Escape cancel time {cancel_t} must stay on touch epoch >= {last_repeat}");
}

#[test]
fn wheel_event_preserves_explicit_time_auto_stamps_clocks_and_touch_pan() {
    #[derive(Default)]
    struct S {
        seen: Vec<WheelEvent>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("canvas").size(300.0, 300.0).on_wheel(|s: &mut S, ev: WheelEvent, _| {
            s.seen.push(ev);
            true
        })
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(1.0);

    // 1. Explicit finite timestamps (including 0.0 when clock == 1.0) are preserved across a batch.
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(50.0, 50.0).time(Some(0.0)));
    rt.wheel_event(WheelEvent::new(0.0, -20.0).at(50.0, 50.0).time(Some(1.008)));
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(50.0, 50.0).time(Some(1.016)));
    // 2. Unset (`None`), `wheel_xy`, and non-finite timestamps fall back to the virtual clock (1.0).
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(50.0, 50.0));
    rt.wheel_xy(50.0, 50.0, 0.0, -50.0);
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(50.0, 50.0).time(Some(f64::NAN)));
    rt.wheel_event(WheelEvent::new(0.0, -70.0).at(50.0, 50.0).time(Some(f64::INFINITY)));
    rt.frame(0.016);

    let times: Vec<f64> = rt.state.seen.iter().map(|e| e.time.expect("dispatched wheel must be stamped")).collect();
    assert_eq!(times.len(), 7);
    for (idx, expected) in [0.0, 1.008, 1.016, 1.0, 1.0, 1.0, 1.0].into_iter().enumerate() {
        assert_time_near(times[idx], expected, &format!("headless wheel {idx}"));
    }

    // 3. Two-finger touchscreen pan stamps emitted `WheelEvent`s from `Runtime::touch`'s `time`.
    rt.update(|s, _| s.seen.clear());
    rt.touch(1, TouchPhase::Started, 110.0, 150.0, 20.00);
    rt.touch(2, TouchPhase::Started, 190.0, 150.0, 20.01);
    rt.touch(1, TouchPhase::Moved, 130.0, 150.0, 20.04);
    rt.touch(2, TouchPhase::Moved, 210.0, 150.0, 20.05);
    rt.touch(2, TouchPhase::Ended, 210.0, 150.0, 20.06);
    rt.touch(1, TouchPhase::Ended, 130.0, 150.0, 20.07);
    rt.frame(1.0 / 60.0);

    let first = rt.state.seen.first().expect("touch wheel Began");
    let last = rt.state.seen.last().expect("touch wheel Ended");
    assert_eq!(first.phase, GesturePhase::Began);
    assert_time_near(first.time.expect("Began time"), 20.04, "touch wheel Began");
    assert!(
        rt.state.seen.iter().any(|w| w.phase == GesturePhase::Moved && w.time.is_some_and(|t| (t - 20.05).abs() <= 1e-9)),
        "expected Moved touch wheel at 20.05, got {:?}",
        rt.state.seen,
    );
    assert_eq!(last.phase, GesturePhase::Ended);
    assert_time_near(last.time.expect("Ended time"), 20.06, "touch wheel Ended");
    assert!(rt.state.seen.iter().all(|w| w.touch && w.time.is_some()));

    // 4. Live window (`wall_start` + `input::time::scope`): coalesced wheel deltas keep distinct times.
    rt.update(|s, _| s.seen.clear());
    let wall_start = crate::time::now();
    rt.wall_start = Some(wall_start);
    let [t1, t2] = [8, 16].map(|ms| wall_start + Duration::from_millis(ms));
    {
        let _input = crate::input::time::scope(Some(t1));
        rt.wheel_event(WheelEvent::new(0.0, -12.0).at(50.0, 50.0).precise(true));
    }
    {
        let _input = crate::input::time::scope(Some(t2));
        rt.wheel_event(WheelEvent::new(0.0, -18.0).at(50.0, 50.0).precise(true));
    }
    rt.frame(0.0);

    assert_eq!(rt.state.seen.len(), 2);
    assert_time_near(rt.state.seen[0].time.expect("live wheel 0"), 0.008, "live wheel 0");
    assert_time_near(rt.state.seen[1].time.expect("live wheel 1"), 0.016, "live wheel 1");
}

#[test]
fn non_finite_touch_time_falls_back_to_runtime_clock_and_sizes_hold() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);

    fn view(_: &Vec<f64>, _: &mut Cx<Vec<f64>>) -> El {
        el().key("pad").size(200.0, 200.0).on_drag(|s: &mut Vec<f64>, d: &mut Drag, _| s.push(d.time()))
    }

    let mut rt = Runtime::new(Vec::new(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.25);
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, f64::NAN);
    rt.touch(1, TouchPhase::Ended, 50.0, 50.0, f64::INFINITY);
    rt.frame(0.0);

    assert_eq!(rt.state.len(), 2);
    assert_time_near(rt.state[0], 0.25, "NaN touch Down falls back to virtual clock");
    assert_time_near(rt.state[1], 0.25, "infinite touch Up falls back to virtual clock");
}

#[test]
fn touch_drag_lift_skips_zero_delta_move_and_reports_moved_lift() {
    #[derive(Default)]
    struct Log {
        events: Vec<(Phase, f32, f64)>,
    }

    fn view(_: &Log, _: &mut Cx<Log>) -> El {
        el().key("pad")
            .size(300.0, 300.0)
            .touch_drags_at_once()
            .on_drag(|s: &mut Log, d: &mut Drag, _| {
                s.events.push((d.phase, d.x, d.time()));
            })
    }

    let mut rt = Runtime::new(Log::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Stationary touch_drags_at_once tap lifts at origin without a zero-delta Move.
    rt.touch(1, TouchPhase::Started, 100.0, 100.0, 1.000);
    rt.touch(1, TouchPhase::Ended, 100.0, 100.0, 1.020);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.events.len(), 2);
    assert_eq!((rt.state.events[0].0, rt.state.events[0].1), (Phase::Down, 100.0));
    assert_time_near(rt.state.events[0].2, 1.000, "stationary Down");
    assert_eq!((rt.state.events[1].0, rt.state.events[1].1), (Phase::Up, 100.0));
    assert_time_near(rt.state.events[1].2, 1.020, "stationary Up");

    // 2. Lifting a dragging finger at a new coordinate still reports Move before Up.
    rt.update(|s, _| s.events.clear());
    rt.touch(2, TouchPhase::Started, 100.0, 100.0, 2.000);
    rt.touch(2, TouchPhase::Moved, 140.0, 100.0, 2.016);
    rt.touch(2, TouchPhase::Ended, 160.0, 100.0, 2.032);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.events.len(), 4);
    let expected = [
        (Phase::Down, 100.0, 2.000),
        (Phase::Move, 140.0, 2.016),
        (Phase::Move, 160.0, 2.032),
        (Phase::Up, 160.0, 2.032),
    ];
    for (idx, (&(phase, x, time), &(ep, ex, et))) in rt.state.events.iter().zip(&expected).enumerate() {
        assert_eq!((phase, x), (ep, ex), "moved-lift event {idx} phase/x");
        assert_time_near(time, et, &format!("moved-lift event {idx} Drag::time"));
    }
}
