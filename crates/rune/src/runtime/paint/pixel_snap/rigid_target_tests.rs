//! Unit and runtime tests for target-locked `RigidGlide` (`rigid_glide_targeted`), late
//! half-pixel retarget convergence, observer-independent user-scroll detection, and one-shot
//! `give_way` final-step `AnchorShift` scoping.

use super::{Glides, RIGID_EPS};
use crate::el::{GrowthSpec, ScrollSpec};
use crate::{Color, Cx, El, Env, Runtime, WheelEvent, col, el, row, text};
use rune_motion::NodeId;

#[test]
fn rigid_glide_target_locked_hold_corr_aligns_before_settle() {
    let id = NodeId(104);
    let mut g = Glides::default();
    g.begin_frame(0.0, [800.0, 600.0]);
    let (_, gl0) = g.rigid_glide_targeted(id, [0.0, -1592.5], [false, false], [false, false], [false, false], [None, None], true);
    assert_eq!(gl0, [false, false]);

    // Commit frame (delta = 0): holds starting +0.50 px phase with zero frame-0 jump.
    g.begin_frame(1.0 / 60.0, [800.0, 600.0]);
    let (c1, gl1) = g.rigid_glide_targeted(id, [0.0, -1592.5], [false, true], [false, false], [false, true], [None, Some(-1168.51)], true);
    assert_eq!(gl1, [false, true]);
    assert!((c1[1] - 0.5).abs() < 1e-4, "frame-0 must hold +0.50 px phase: {c1:?}");

    // Early travel blends smoothly toward resting target phase (-0.49 px).
    g.begin_frame(2.0 / 60.0, [800.0, 600.0]);
    let (c2, _) = g.rigid_glide_targeted(id, [0.0, -1592.0], [false, true], [false, false], [false, true], [None, Some(-1168.51)], true);
    assert!(c2[1] < 0.5 && c2[1] > -0.49, "mid-release must blend toward target phase: {c2:?}");

    // Active motion finishes aligning before settle.
    g.begin_frame(3.0 / 60.0, [800.0, 600.0]);
    let (c3, _) = g.rigid_glide_targeted(id, [0.0, -1168.51], [false, true], [false, false], [false, true], [None, Some(-1168.51)], true);
    assert!((c3[1] - (-0.49)).abs() < 1e-3, "must reach target -0.49 px during motion: {c3:?}");

    // Settle frame (moving_hint flips true -> false) lands directly at Rest with zero Settling drift.
    g.begin_frame(4.0 / 60.0, [800.0, 600.0]);
    let (_, gl4) = g.rigid_glide_targeted(id, [0.0, -1168.51], [false, false], [false, false], [false, false], [None, None], true);
    assert_eq!(gl4, [false, false]);
    assert!(!g.easing(), "target-locked hold_corr must land directly at Rest without RIGID_SETTLE");
}

#[test]
fn rigid_glide_late_retarget_across_half_pixel_converges_without_settling() {
    // Late retarget from -10.53125 px (round=-11, corr=-0.46875) across the -10.5 half-pixel
    // boundary to -10.5 px (round=-10, corr=+0.50) with only 0.03125 px of remaining travel.
    // Must converge to +0.50 px BEFORE moving_hint flips false so settling lands at Rest directly.
    for same_frame_land in [false, true] {
        let id = NodeId(if same_frame_land { 106 } else { 105 });
        let mut g = Glides::default();
        g.begin_frame(0.0, [800.0, 600.0]);
        let (_, gl0) = g.rigid_glide_targeted(id, [0.0, -10.53125], [false, false], [false, false], [false, false], [None, None], true);
        assert_eq!(gl0, [false, false]);

        // Active target-locked motion currently aligned to -10.53125 px (corr = -0.46875).
        g.begin_frame(1.0 / 60.0, [800.0, 600.0]);
        let (c1, gl1) = g.rigid_glide_targeted(id, [0.0, -10.53125], [false, true], [false, false], [false, true], [None, Some(-10.53125)], true);
        assert_eq!(gl1, [false, true]);
        assert!((c1[1] - (-0.46875)).abs() < 1e-4, "expected -0.46875 px: {c1:?}");

        if same_frame_land {
            // Retarget and move to -10.515625 (1/64 px shy of -10.5), then settle simultaneously
            // with moving_hint -> false at -10.5 (reflow_only = true, matching scroll_pose.rs).
            g.begin_frame(2.0 / 60.0, [800.0, 600.0]);
            let (c2, gl2) = g.rigid_glide_targeted(id, [0.0, -10.515625], [false, true], [false, false], [false, true], [None, Some(-10.5)], true);
            assert_eq!(gl2, [false, true]);
            assert!((c2[1] - 0.5).abs() < RIGID_EPS, "must align to +0.50 px by halfway step before settle: {c2:?}");

            g.begin_frame(3.0 / 60.0, [800.0, 600.0]);
            let (_, gl3) = g.rigid_glide_targeted(id, [0.0, -10.5], [false, false], [false, true], [false, false], [None, None], true);
            assert_eq!(gl3, [false, false]);
            assert!(!g.easing(), "late retarget settling on -10.5 must land at Rest without RIGID_SETTLE");
        } else {
            // Multi-step late retarget: retarget frame (delta=0) holds -0.46875, then moves to -10.5.
            g.begin_frame(2.0 / 60.0, [800.0, 600.0]);
            let (c2, _) = g.rigid_glide_targeted(id, [0.0, -10.53125], [false, true], [false, false], [false, true], [None, Some(-10.5)], true);
            assert!((c2[1] - (-0.46875)).abs() < 1e-4, "zero-delta retarget frame must not jump: {c2:?}");

            g.begin_frame(3.0 / 60.0, [800.0, 600.0]);
            let (c3, gl3) = g.rigid_glide_targeted(id, [0.0, -10.5], [false, true], [false, false], [false, true], [None, Some(-10.5)], true);
            assert_eq!(gl3, [false, true]);
            assert!((c3[1] - 0.5).abs() < RIGID_EPS, "arrival at -10.5 must equal +0.50 px: {c3:?}");
            assert!(((-10.5 + c3[1]) - (-10.0)).abs() < RIGID_EPS, "raw + corr must equal round(-10.5) = -10.0");

            g.begin_frame(4.0 / 60.0, [800.0, 600.0]);
            let (_, gl4) = g.rigid_glide_targeted(id, [0.0, -10.5], [false, false], [false, false], [false, false], [None, None], true);
            assert_eq!(gl4, [false, false]);
            assert!(!g.easing(), "late retarget must transition directly to Rest without RIGID_SETTLE");
        }
    }
}

#[test]
fn observer_less_wheel_scroll_interrupts_hold_corr_and_clears_after_step() {
    // Viewport has NO `on_scroll_offset` observer and NO `scroll_chrome`, so `ModeEvent::Take`
    // never runs and `hand.source` is never drained. Verify observer-independent `user_direct` /
    // `user_scrolling` both clears after an old wheel scroll AND immediately drops `hold_corr_y`
    // when a live wheel scroll interrupts an active fold collapse.
    #[derive(Clone, Copy)]
    struct State {
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col().key("fold").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0))
            .child(row().key("hdr").w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0).child(text("Header").color(Color::BLACK)));
        if s.open {
            fold = fold.child(el().key("body").w_full().h(600.0));
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(500.0),
            fold,
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 320.0).scroll(ScrollSpec::stick_bottom()).child(stack)
    }

    let mut rt = Runtime::new(State { open: true }, view, (300.0, 320.0), Env::new(true, 1.25));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    rt.pointer_move(150.0, 160.0);

    // 1. Historical wheel scroll up (leaving unpinned slack < fold travel for give_way) on an
    //    observer-less viewport leaves `hand.source` latched as `Direct` forever, yet after idle
    //    frames `user_hand_moving()` must be false so a later unpinned give_way collapse still
    //    enables `hold_corr_y` and `target_y_end`.
    rt.wheel_event(WheelEvent::new(0.0, 20.0).at(150.0, 160.0).notch(true));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }

    rt.update(|s, tx| {
        s.open = false;
        tx.keep_on_screen("hdr");
    });
    rt.frame(1.0 / 60.0);

    let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let scroll_id = rt.tree.nodes[scroll_idx].id;
    let st = rt.core().scroll.scrolls.get(&scroll_id).unwrap();
    assert!(!st.pinned(), "scrolled-up viewport must be unpinned for give_way target-lock");
    assert_eq!(st.mode.hand().source, crate::ScrollSource::Direct, "observer-less viewport keeps latched hand.source");
    assert!(!st.user_hand_moving(), "old wheel scroll on observer-less viewport must clear user_hand_moving");
    let (y_driven, _, hold_corr_y, target_y_end) = rt.core().debug_scroll_rigid_motion_y(scroll_idx, st);
    assert!(y_driven && hold_corr_y && target_y_end, "unpinned give_way after historical wheel must target-lock hold_corr_y");

    // 2. Live non-gliding wheel notch during active collapse must immediately drop `hold_corr_y`
    //    and `target_y_end` even without `ScrollMode::Wheel` or any scroll observer.
    rt.wheel_event(WheelEvent::new(0.0, 24.0).at(150.0, 160.0).notch(true));
    let st = rt.core().scroll.scrolls.get(&scroll_id).unwrap();
    assert!(st.user_hand_moving(), "live wheel notch must mark user_hand_moving immediately");
    let (_, _, hold_corr_after_wheel, target_after_wheel) = rt.core().debug_scroll_rigid_motion_y(scroll_idx, st);
    assert!(!hold_corr_after_wheel && !target_after_wheel, "live wheel interruption must disable hold_corr_y and target_y_end");

    // 3. Pinned collapse (`st.pinned() == true`) keeps `hold_corr_y == true` and `target_y_end == false`
    //    so `from_corr` stays locked while `SnapPhase` anchors the pinned tail.
    let mut rt_pin = Runtime::new(State { open: true }, view, (300.0, 320.0), Env::new(true, 1.25));
    rt_pin.set_system_reduced_motion(false);
    rt_pin.frame(0.0);
    rt_pin.frame(1.0 / 60.0);
    rt_pin.update(|s, tx| {
        s.open = false;
        tx.keep_on_screen("hdr");
    });
    rt_pin.frame(1.0 / 60.0);
    let pin_idx = rt_pin.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let pin_id = rt_pin.tree.nodes[pin_idx].id;
    let st_pin = rt_pin.core().scroll.scrolls.get(&pin_id).unwrap();
    assert!(st_pin.pinned());
    let (py_driven, _, phold_corr_y, ptarget_y_end) = rt_pin.core().debug_scroll_rigid_motion_y(pin_idx, st_pin);
    assert!(py_driven && phold_corr_y && !ptarget_y_end, "pinned collapse must hold from_corr without target_y_end");
}

#[test]
fn give_way_final_step_clears_just_finished_give_for_subsequent_stationary_anchor() {
    // After `give_way` completes its final descent step (`lower_hold(..., finished = true)`),
    // `follow_keeps` must skip `AnchorShift` on that final descent pass and immediately clear
    // `just_finished_give` so any subsequent stationary anchor shift while another animation
    // keeps the hold alive still feeds `SnapPhase::AnchorShift`.
    #[derive(Clone, Copy)]
    struct State {
        open: bool,
        sibling_h: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col().key("fold").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0))
            .child(row().key("hdr").w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0).child(text("Header").color(Color::BLACK)));
        if s.open {
            fold = fold.child(el().key("body").w_full().h(600.0));
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("above").w_full().h(s.sibling_h),
            fold,
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 320.0).scroll(ScrollSpec::stick_bottom()).child(stack)
    }

    let mut rt = Runtime::new(State { open: true, sibling_h: 500.0 }, view, (300.0, 320.0), Env::new(true, 1.25));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.update(|s, tx| {
        s.open = false;
        tx.keep_on_screen("hdr");
    });
    rt.frame(1.0 / 60.0);

    let fold_id = rt.tree.nodes.iter().find(|n| n.named("fold")).unwrap().id;
    let scroll_id = rt.tree.nodes.iter().find(|n| n.named("scroll")).unwrap().id;
    assert!(rt.core().motion.grows.get(&fold_id).is_some_and(|g| g.give.is_some()), "fold must start with give_way");

    // Simulate the final give_way step clearing `g.give` right before `lower_hold(..., finished = true)`.
    rt.core_mut().motion.grows.get_mut(&fold_id).unwrap().give = None;
    rt.core_mut().lower_hold(fold_id, 1.2, true);
    assert!(
        rt.core().scroll.requests.keeps().any(|k| k.hold.as_ref().is_some_and(|h| h.just_finished_give)),
        "final give_way step must set just_finished_give"
    );

    let phase_before = rt.core().scroll.scrolls.get(&scroll_id).unwrap().snap_phase.current_phase();
    let moved_final = rt.core_mut().follow_keeps();
    assert!(moved_final, "final give_way descent must move scroll offset");
    let _ = rt.core_mut().build();
    assert!(
        rt.core().scroll.requests.keeps().all(|k| k.hold.as_ref().is_none_or(|h| !h.just_finished_give)),
        "follow_keeps must clear just_finished_give immediately after consuming the final step"
    );
    let phase_after_final_give = rt.core().scroll.scrolls.get(&scroll_id).unwrap().snap_phase.current_phase();
    assert_eq!(phase_before, phase_after_final_give, "final give_way descent must not mutate SnapPhase");

    // Subsequent stationary anchor compensation on the same Keep must resume recording AnchorShift.
    for k in rt.core_mut().scroll.requests.keeps_mut() {
        k.was -= 1.2;
    }
    let moved_stationary = rt.core_mut().follow_keeps();
    assert!(moved_stationary, "subsequent stationary compensation must move scroll offset");
    let _ = rt.core_mut().build();
    let phase_after_stationary = rt.core().scroll.scrolls.get(&scroll_id).unwrap().snap_phase.current_phase();
    let wrapped_diff = ((phase_after_stationary - phase_after_final_give + 0.5).rem_euclid(1.0) - 0.5).abs();
    assert!(
        wrapped_diff > 0.25,
        "subsequent stationary compensation after give_way cleared must shift SnapPhase (1.2 pt @ 1.25x = 1.5 px): {phase_after_final_give} -> {phase_after_stationary}"
    );
}
