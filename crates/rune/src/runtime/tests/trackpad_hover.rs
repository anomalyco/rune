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

    // 3. Active phased trackpad scroll (`Began` + `Moved`): hover stays held on row 5, zero
    //    intermediate rows fire `on_hover_change` while sliding under the stationary pointer.
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 110.0).phase(GesturePhase::Began).precise(true));
    rt.frame(1.0 / 60.0);
    for _ in 0..8 {
        rt.wheel_event(WheelEvent::new(0.0, -20.0).at(100.0, 110.0).phase(GesturePhase::Moved).precise(true));
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.pointer.hover_hold().held(), "active phased trackpad scroll must hold hover");
    assert_eq!(rt.state, [(5, true)], "no intermediate row hover churn during phased scroll");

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
    assert_eq!(rt.state, [(5, true)], "still zero intermediate row hover churn during OS momentum");

    // 5. OS momentum ends (`Ended`): hover resolves ONCE to the row now under the pointer.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 110.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.pointer.hover_hold().held(), "momentum end must release hover hold immediately");
    let offset = rt.scroll.scrolls.values().next().unwrap().offset as f32;
    let under = ((offset + 110.0) / 20.0) as usize;
    assert_eq!(
        rt.state,
        [(5, true), (5, false), (under, true)],
        "hover must resolve once directly to row {under} after momentum ends"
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

    // Settle the released gesture, then advance to t = 2.0 s (where `(2.0_f64 + 0.05) - 2.0 < 0.05`
    // by 1 ULP in IEEE-754 `f64`) and lift fingers without OS momentum: waking at the exact
    // `wheel_phased_hover_hold_due` deadline must clear the deadline to `None` immediately (no
    // 0-delay wake spin) and re-sync hover cleanly to row 13 under the stationary pointer.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 112.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(0.06);
    rt.frame(2.0 - rt.clock);
    assert!(!rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released());

    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(100.0, 112.0).phase(GesturePhase::Began).precise(true));
    rt.frame(0.0);
    assert!(rt.pointer.hover_hold().held(), "stationary pointer holds hover on row 10 during new phased scroll");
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