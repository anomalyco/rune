//! Regression tests for phased trackpad hover hold and O(group_nodes) indexed `fill_candidates`.

use super::*;
use crate::runtime::node_lists::NodeLists;
use crate::{GesturePhase, WheelEvent};

/// Two hundred 20-point rows in a 200-point viewport; only every 20th row carries `group_motion`,
/// `hover_group_shared`, or `group_scale` so `NodeLists::hover_group_members` stays sparse.
fn trackpad_rows(_: &Vec<(usize, bool)>, _: &mut Cx<Vec<(usize, bool)>>) -> El {
    let fade = rune_motion::Curve::tween(0.12, rune_motion::Easing::EASE_OUT);
    let rows = col().key("rows").w_full().children((0..200).map(|k| {
        let mut badge = el()
            .key(format!("a{k}"))
            .size(10.0, 10.0)
            .fill(Color::WHITE)
            .group_opacity(0.0, 1.0);
        if k % 20 == 0 {
            badge = badge.group_motion(fade, fade).group_scale(1.04);
        }
        let mut row = crate::row()
            .key(format!("r{k}"))
            .w_full()
            .h(20.0)
            .hover_group()
            .on_hover_change(move |s: &mut Vec<(usize, bool)>, inside, _| s.push((k, inside)))
            .child(badge);
        if k % 20 == 1 {
            row = row.hover_group_shared("shared-row");
        }
        row
    }));
    col()
        .size(200.0, 200.0)
        .child(
            col()
                .key("scroll")
                .size(200.0, 200.0)
                .scroll(crate::ScrollSpec { stick_bottom: false })
                .child(rows),
        )
}

#[test]
fn phased_trackpad_and_momentum_scroll_hold_hover_and_index_group_members() {
    let mut rt = Runtime::new(Vec::new(), trackpad_rows, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Verify `NodeLists::hover_group_members` indexes only group_motion / hover_share /
    //    group_scale nodes (20 nodes out of 400+ total nodes) and hits `fresh_node_lists` in O(1).
    let lists = rt.core_mut().node_lists();
    assert_eq!(*lists, NodeLists::of(&rt.tree.nodes));
    assert_eq!(lists.hover_group_members.len(), 20, "10 group_motion/scale + 10 hover_share");
    assert!(rt.tree.nodes.len() > 400);
    assert!(rt.tree.fresh_node_lists(rt.commit.commit_gen()).is_some());
    drop(lists);

    // 2. Place pointer at rest over row 5.
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state, [(5, true)]);

    // 3. Active phased trackpad scroll (`Began` + `Moved`): row 5 leaves as it scrolls off the
    //    pointer while zero intermediate rows fire `on_hover_change(..., true)` mid-scroll.
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 110.0).phase(GesturePhase::Began).precise(true));
    rt.frame(1.0 / 60.0);
    for _ in 0..8 {
        rt.wheel_event(WheelEvent::new(0.0, -20.0).at(100.0, 110.0).phase(GesturePhase::Moved).precise(true));
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.pointer.hover_hold().held(), "active phased trackpad scroll must hold hover entries");
    assert_eq!(rt.state, [(5, true), (5, false)], "no intermediate row hover churn during phased scroll");

    // 4. Finger lift (`Ended`) -> OS momentum (`Began` + `Moved`): stays held seamlessly across lift.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 110.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(1.0 / 60.0);
    assert!(rt.pointer.hover_hold().held(), "brief gap before OS momentum keeps hover held");
    rt.wheel_event(WheelEvent::new(0.0, -20.0).at(100.0, 110.0).phase(GesturePhase::Began).precise(true));
    rt.frame(1.0 / 60.0);
    for _ in 0..5 {
        rt.wheel_event(WheelEvent::new(0.0, -20.0).at(100.0, 110.0).phase(GesturePhase::Moved).precise(true));
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.pointer.hover_hold().held(), "OS momentum phase must keep hover held");
    assert_eq!(rt.state, [(5, true), (5, false)], "still zero intermediate row hover churn during OS momentum");

    // 5. OS momentum ends (`Ended`) and settle window elapses: hover resolves ONCE to the final row.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 110.0).phase(GesturePhase::Ended).precise(true));
    let due = rt.wake_deadline().expect("settle wake armed at end of momentum");
    rt.frame((due - rt.clock).max(0.0));
    rt.frame(1.0 / 60.0);
    assert!(!rt.pointer.hover_hold().held(), "settle wake after momentum end must release hover hold");
    let offset = rt.scroll.scrolls.values().next().unwrap().offset as f32;
    let under = ((offset + 110.0) / 20.0) as usize;
    assert_eq!(
        rt.state,
        [(5, true), (5, false), (under, true)],
        "hover must resolve once directly to row {under} after momentum settles"
    );
}

#[test]
fn moving_pointer_during_phased_trackpad_scroll_resyncs_hover_immediately() {
    let mut rt = Runtime::new(Vec::new(), trackpad_rows, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state, [(5, true)]);

    rt.wheel_event(WheelEvent::new(0.0, -100.0).at(100.0, 110.0).phase(GesturePhase::Began).precise(true));
    rt.frame(1.0 / 60.0);
    assert!(rt.pointer.hover_hold().held());
    assert_eq!(rt.state, [(5, true)]);

    // Moving the pointer explicitly releases the hold even mid-gesture.
    rt.pointer_move(100.0, 112.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.pointer.hover_hold().held());
    assert!(rt.state.contains(&(10, true)), "moved pointer must hover row 10: {:?}", rt.state);

    // End the released gesture, start a new phased scroll at t = 1.88 s, hold fingers still past
    // `HAND_HOLD` (0.10 s) to t = 2.0 s (where `(2.0_f64 + 0.05) - 2.0 < 0.05` by 1 ULP in IEEE-754
    // `f64`), and lift fingers without OS momentum: `wheel_phased_hover_hold_due` bridges the
    // >100 ms finger pause and clears cleanly to `None` at exact `due` without a 0-delay wake spin.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 112.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(0.12);
    rt.frame(1.88 - rt.clock);
    assert!(!rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released());

    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(100.0, 112.0).phase(GesturePhase::Began).precise(true));
    rt.frame(0.0);
    rt.frame(2.0 - rt.clock);
    assert_eq!(rt.clock, 2.0);
    assert!(rt.pointer.hover_hold().held(), "phased gesture hold bridges >100 ms slow-finger pause");
    assert!(!rt.state.contains(&(13, true)));

    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 112.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(0.0);
    let due = rt.core().scroll.wheel_phased_hover_hold_due(rt.clock).expect("50 ms momentum bridge armed");
    assert!(rt.pointer.hover_hold().held());

    // Wake at the exact `due` timestamp (not overshooting).
    rt.frame(due - rt.clock);
    assert_eq!(rt.clock, due);
    assert_eq!(
        rt.core().scroll.wheel_phased_hover_hold_due(due),
        None,
        "waking at exact `due` must clear phased_hover_hold_due without a 0-delay re-wake"
    );
    assert!(!rt.pointer.hover_hold().held(), "exact `due` wake releases hover hold cleanly");
    rt.frame(0.0);
    assert!(
        rt.state.contains(&(10, false)) && rt.state.contains(&(13, true)),
        "hover must re-sync cleanly to row 13 at exact deadline: {:?}",
        rt.state
    );
}

#[test]
fn phased_hover_hold_wake_within_slack_and_scaled_time_never_spins_zero_dt() {
    for scale in [1.0_f32, 0.3, 1.7] {
        let mut rt = Runtime::new(Vec::new(), trackpad_rows, (200.0, 200.0), Env::new(true, 1.0));
        rt.time_scale = scale;
        rt.frame(0.0);
        rt.pointer_move(100.0, 110.0);
        rt.frame(1.0 / 120.0);
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state, [(5, true)]);

        rt.wheel_event(
            WheelEvent::new(0.0, -60.0)
                .at(100.0, 110.0)
                .phase(GesturePhase::Began)
                .precise(true),
        );
        rt.frame(0.0);
        // Pause fingers past HAND_HOLD (0.10 s) so only phased_carrying holds hover, then lift.
        rt.frame(0.14);
        rt.wheel_event(
            WheelEvent::new(0.0, 0.0)
                .at(100.0, 110.0)
                .phase(GesturePhase::Ended)
                .precise(true),
        );
        rt.frame(0.0);
        let due = rt
            .core()
            .scroll
            .wheel_phased_hover_hold_due(rt.clock)
            .expect("momentum-gap hover hold armed");
        assert!(rt.core().scroll.wheel_phased_carrying(rt.clock));

        // Verify `now = due - 1e-9` (within 1e-6 slack) releases cleanly with zero re-wake spin.
        let slightly_early = due - 1e-9;
        assert_eq!(rt.core().scroll.wheel_phased_hover_hold_due(slightly_early), None);
        assert!(!rt.core().scroll.wheel_phased_carrying(slightly_early));

        // Step to the scheduled `wake_deadline()` (which round-tripped through `wake_for_clock`
        // and `time_scale`) or `slightly_early`, whichever comes first, and confirm hover releases
        // in one wake without leaving a 0-dt wake pending.
        let wake = rt.wake_deadline().expect("wake_for_clock armed");
        let target = wake.min(slightly_early);
        rt.frame((target - rt.clock).max(0.0));
        assert_eq!(
            rt.core().scroll.wheel_phased_hover_hold_due(rt.clock),
            None,
            "scale={scale}: phased_hover_hold_due must clear on wake"
        );
        assert!(
            !rt.core().scroll.wheel_phased_carrying(rt.clock),
            "scale={scale}: phased_carrying must clear on wake"
        );
        assert!(
            !rt.pointer.hover_hold().held(),
            "scale={scale}: hover hold must release without a second wake"
        );
    }
}